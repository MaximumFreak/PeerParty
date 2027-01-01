use std::borrow::Cow;
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};

use peerparty_core::sync::traced::Mutex;

use super::{method_of, real};
use crate::log;
use crate::steam::abi::{call_real, unwrap};
use crate::sys::vtable::vmethod;

/// Steam Input's XInput slot for controller `input` (`GetGamepadIndexForController`,
/// -1 for one that isn't an XInput controller): a stand-in's real object's own method,
/// else steam_api's flat function, found beside the hooked read `sibling`.
pub(super) fn gamepad_index(this: usize, sibling: &str, input: u64) -> Option<i32> {
    // SAFETY: `real_method` checks whether `this` is a wrapped stand-in with a real vtable entry.
    if unsafe { crate::steam::abi::real_method(this, "GetGamepadIndexForController") }.is_some() {
        return Some(call_real!(
            this,
            "GetGamepadIndexForController",
            fn(u64) -> i32,
            -1,
            input
        ));
    }
    let prefix = sibling.strip_suffix(method_of(sibling)).unwrap_or("");
    let flat: Cow<'_, str> = match prefix {
        "SteamAPI_ISteamInput_" => {
            Cow::Borrowed("SteamAPI_ISteamInput_GetGamepadIndexForController")
        }
        "SteamAPI_ISteamController_" => {
            Cow::Borrowed("SteamAPI_ISteamController_GetGamepadIndexForController")
        }
        _ => Cow::Owned(format!("{prefix}GetGamepadIndexForController")),
    };
    let f = flat_beside(sibling, &flat)?;
    // SAFETY: `f` is the resolved `GetGamepadIndexForController` flat export.
    let f: unsafe extern "C" fn(usize, u64) -> i32 = unsafe { std::mem::transmute(f) };
    // SAFETY: Passes the unwrapped interface pointer and controller handle to the real export.
    Some(unsafe { f(unwrap(this), input) })
}

/// steam_api's flat function `want`, from the module the real `sibling` is in.
pub(super) fn flat_beside(sibling: &str, want: &str) -> Option<usize> {
    static FOUND: Mutex<Vec<(String, Option<usize>)>> =
        Mutex::new("steam.lan.input.found", Vec::new());
    if let Some((_, f)) = crate::steam::lock_sdk(&FOUND, "steam.lan.input.found")
        .iter()
        .find(|(n, _)| n == want)
    {
        return *f;
    }
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleHandleExW, GetProcAddress,
    };
    let f = real(sibling).and_then(|at| {
        let mut m = std::ptr::null_mut();
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        // SAFETY: `at` is a live export address from `REAL`; `m` is a valid out-pointer.
        if unsafe { GetModuleHandleExW(flags, at as *const u16, &mut m) } == 0 {
            return None;
        }
        let name = CString::new(want).ok()?;
        // SAFETY: `m` is a valid module handle and `name` is NUL-terminated.
        unsafe { GetProcAddress(m, name.as_ptr().cast()) }.map(|f| f as usize)
    });
    let mut found = crate::steam::lock_sdk(&FOUND, "steam.lan.input.found");
    if found.len() < 8 {
        found.push((want.to_string(), f));
    }
    f
}

/// Steam Input's connected controller handles (up to 16, `STEAM_INPUT_MAX_COUNT`),
/// read through the real object's own `GetConnectedControllers` or the sibling flat export.
pub(super) fn connected_handles(this: usize, sibling: &str) -> Vec<u64> {
    let mut handles = [0u64; 16];
    // SAFETY: `real_method` checks whether `this` is a wrapped stand-in with a real vtable entry.
    let n = if unsafe { crate::steam::abi::real_method(this, "GetConnectedControllers") }.is_some()
    {
        call_real!(
            this,
            "GetConnectedControllers",
            fn(*mut u64) -> i32,
            0,
            handles.as_mut_ptr()
        )
    } else {
        let prefix = sibling.strip_suffix(method_of(sibling)).unwrap_or("");
        let flat: Cow<'_, str> = match prefix {
            "SteamAPI_ISteamInput_" => {
                Cow::Borrowed("SteamAPI_ISteamInput_GetConnectedControllers")
            }
            "SteamAPI_ISteamController_" => {
                Cow::Borrowed("SteamAPI_ISteamController_GetConnectedControllers")
            }
            _ => Cow::Owned(format!("{prefix}GetConnectedControllers")),
        };
        let Some(f) = real(&flat).or_else(|| flat_beside(sibling, &flat)) else {
            return Vec::new();
        };
        // SAFETY: `f` is the resolved `GetConnectedControllers` flat export.
        let f: unsafe extern "C" fn(usize, *mut u64) -> i32 = unsafe { std::mem::transmute(f) };
        // SAFETY: `handles` is writable for `STEAM_INPUT_MAX_COUNT` (16) `u64` entries.
        unsafe { f(unwrap(this), handles.as_mut_ptr()) }
    };
    let n = usize::try_from(n).unwrap_or(0).min(handles.len());
    handles.get(..n).unwrap_or(&[]).to_vec()
}

/// Filters `handles_out[..n]` in place so a split-screen copy only sees its own Steam
/// Input controller handle(s).
pub(super) fn filter_connected(this: usize, sibling: &str, handles_out: *mut u64, n: i32) -> i32 {
    if handles_out.is_null() || n <= 0 {
        return n;
    }
    let count = (n as usize).min(16);
    // SAFETY: `read_unaligned_vec` rejects null pointers and caps the read at 16 handles.
    let Some(all) = (unsafe { crate::sys::ffi::read_unaligned_vec(handles_out, count, 16) }) else {
        return n;
    };
    let mut kept = 0usize;
    for &handle in &all {
        if crate::input::steam_input_visible(handle, |h| gamepad_index(this, sibling, h), &all) {
            // SAFETY: `kept < count <= n`, so `handles_out.add(kept)` is inside the caller's buffer.
            unsafe { handles_out.add(kept).write_unaligned(handle) };
            kept += 1;
        }
    }
    if kept < count {
        static FILTERED_TOLD: AtomicBool = AtomicBool::new(false);
        if !FILTERED_TOLD.swap(true, Ordering::Relaxed) {
            log!(
                "input: Steam Input GetConnectedControllers kept {kept} of {count} controllers for this copy"
            );
        }
    }
    kept as i32
}

/// Whether controller `input`'s actions read at rest now (`input::steam_input_held`).
pub(super) fn held(this: usize, sibling: &str, input: u64) -> bool {
    crate::input::steam_input_held(
        input,
        |h| gamepad_index(this, sibling, h),
        || connected_handles(this, sibling),
    )
}

/// `InputDigitalActionData_t { bool bState; bool bActive; }`: two bytes, returned in a
/// register. While the overlay shows, the button reads released (still active); in a
/// split-screen copy, so does every controller's but its own.
pub(super) fn digital(name: &str, this: usize, input: u64, action: u64) -> u16 {
    let Some(f) = real(name) else { return 0 };
    // SAFETY: `f` is the resolved `GetDigitalActionData` flat export.
    let f: unsafe extern "C" fn(usize, u64, u64) -> u16 = unsafe { std::mem::transmute(f) };
    // The real object: a stand-in's methods would gate the read a second time.
    // SAFETY: Passes the unwrapped interface pointer and action handles to the real export.
    let r = unsafe { f(unwrap(this), input, action) };
    if held(this, name, input) {
        r & 0xFF00
    } else {
        r
    }
}

/// `InputAnalogActionData_t { EInputSourceMode eMode; float x; float y; bool bActive; }`:
/// bigger than a register, so returned through a hidden pointer (first, before `this`).
/// While the overlay shows, x and y read 0 (mode and active kept).
pub(super) fn analog(name: &str, out: *mut u8, this: usize, input: u64, action: u64) -> *mut u8 {
    let Some(f) = real(name) else {
        // No real one to ask: at rest, as the C++ path answers (`v_input_analog`).
        if !out.is_null() {
            // SAFETY: Non-null `out` is the caller's 16-byte `InputAnalogActionData_t` return slot.
            unsafe { std::ptr::write_bytes(out, 0, 16) };
        }
        return out;
    };
    // SAFETY: `f` is the resolved `GetAnalogActionData` flat export.
    let f: unsafe extern "C" fn(*mut u8, usize, u64, u64) -> *mut u8 =
        unsafe { std::mem::transmute(f) };
    // SAFETY: Forwards the hidden return pointer, unwrapped object, and action handles to the real export.
    let r = unsafe { f(out, unwrap(this), input, action) };
    if !r.is_null() && held(this, name, input) {
        // SAFETY: Non-null `r` points to the 16-byte `InputAnalogActionData_t`; bytes 4..12 are `x` and `y`.
        unsafe { std::ptr::write_bytes(r.add(4), 0, 8) };
    }
    r
}

/// ISteamInput's and ISteamController's C++ action reads, held at rest while the
/// overlay shows, as the flat ones are (`digital`, `analog`). A C++ method returns a
/// struct through a hidden pointer after `this`, whatever its size.
pub fn input() -> Vec<(&'static str, usize)> {
    vec![
        (
            "GetConnectedControllers",
            v_input_connected as *const () as usize,
        ),
        (
            "GetDigitalActionData",
            v_input_digital as *const () as usize,
        ),
        ("GetAnalogActionData", v_input_analog as *const () as usize),
    ]
}

vmethod! {
    fn v_input_connected(this: usize, handles_out: *mut u64) -> i32 {
        let n = call_real!(this, "GetConnectedControllers", fn(*mut u64) -> i32, 0, handles_out);
        filter_connected(this, "SteamAPI_ISteamInput_GetConnectedControllers", handles_out, n)
    }
}

vmethod! {
    fn v_input_digital(this: usize, out: *mut u8, input: u64, action: u64) -> *mut u8 {
        let r = call_real!(this, "GetDigitalActionData", fn(*mut u8, u64, u64) -> *mut u8, std::ptr::null_mut(), out, input, action);
        let r = if r.is_null() && !out.is_null() {
            // No such method: nothing pressed, not active.
            // SAFETY: Non-null `out` is the caller's 2-byte `InputDigitalActionData_t` return slot.
            unsafe { std::ptr::write_bytes(out, 0, 2) };
            out
        } else {
            r
        };
        // bState, then bActive (kept).
        if !r.is_null() && held(this, "SteamAPI_ISteamInput_GetDigitalActionData", input) {
            // SAFETY: Non-null `r` points to the returned `InputDigitalActionData_t` (`bState` at offset 0).
            unsafe { *r = 0 };
        }
        r
    }
}

vmethod! {
    fn v_input_analog(this: usize, out: *mut u8, input: u64, action: u64) -> *mut u8 {
        let r = call_real!(this, "GetAnalogActionData", fn(*mut u8, u64, u64) -> *mut u8, std::ptr::null_mut(), out, input, action);
        let r = if r.is_null() && !out.is_null() {
            // SAFETY: Non-null `out` is the caller's 16-byte `InputAnalogActionData_t` return slot.
            unsafe { std::ptr::write_bytes(out, 0, 16) };
            out
        } else {
            r
        };
        if !r.is_null() && held(this, "SteamAPI_ISteamInput_GetAnalogActionData", input) {
            // SAFETY: Non-null `r` points to the 16-byte `InputAnalogActionData_t`; bytes 4..12 are `x` and `y`.
            unsafe { std::ptr::write_bytes(r.add(4), 0, 8) };
        }
        r
    }
}

macro_rules! input_iface_shims {
    (
        connected: $vis_c:vis $connected:ident => $exp_c:literal,
        digital: $vis_d:vis $digital:ident => $exp_d:literal,
        analog: $vis_a:vis $analog:ident => $exp_a:literal $(,)?
    ) => {
        crate::sys::ffi::ffi_fn! {
            $vis_c unsafe extern "C" fn $connected(this: usize, handles_out: *mut u64) -> i32 {
                let Some(f) = real($exp_c) else { return 0 };
                // SAFETY: `f` is the resolved `GetConnectedControllers` flat export.
                let f: unsafe extern "C" fn(usize, *mut u64) -> i32 = unsafe { std::mem::transmute(f) };
                // SAFETY: Forwards the unwrapped interface pointer and caller buffer to the real export.
                let n = unsafe { f(unwrap(this), handles_out) };
                filter_connected(this, $exp_c, handles_out, n)
            }
        }

        crate::sys::ffi::ffi_fn! {
            /// Shim for `GetDigitalActionData` that applies LAN input filtering.
            ///
            /// # Safety
            /// `this` must be a valid interface pointer (or wrapped proxy) for the target export.
            $vis_d unsafe extern "C" fn $digital(this: usize, input: u64, action: u64) -> u16 {
                digital($exp_d, this, input, action)
            }
        }

        crate::sys::ffi::ffi_fn! {
            /// Shim for `GetAnalogActionData` that applies LAN input filtering.
            ///
            /// # Safety
            /// `this` must be a valid interface pointer (or wrapped proxy) and `out` must be writable.
            $vis_a unsafe extern "C" fn $analog(out: *mut u8, this: usize, input: u64, action: u64) -> *mut u8 {
                analog($exp_a, out, this, input, action)
            }
        }
    };
}

input_iface_shims! {
    connected: pub(super) input_connected => "SteamAPI_ISteamInput_GetConnectedControllers",
    digital: pub input_digital => "SteamAPI_ISteamInput_GetDigitalActionData",
    analog: pub input_analog => "SteamAPI_ISteamInput_GetAnalogActionData",
}

input_iface_shims! {
    connected: pub(super) controller_connected => "SteamAPI_ISteamController_GetConnectedControllers",
    digital: pub(super) controller_digital => "SteamAPI_ISteamController_GetDigitalActionData",
    analog: pub(super) controller_analog => "SteamAPI_ISteamController_GetAnalogActionData",
}
