use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};

use peerparty_core::sync::traced::Mutex;

use super::{method_of, real};
use crate::log;
use crate::steam::obj::{call_real, unwrap};
use crate::sys::vtable::vmethod;

/// Steam Input's XInput slot for controller `input` (`GetGamepadIndexForController`,
/// -1 for one that isn't an XInput controller): a stand-in's real object's own method,
/// else steam_api's flat function, found beside the hooked read `sibling`.
pub(super) fn gamepad_index(this: usize, sibling: &str, input: u64) -> Option<i32> {
    if unsafe { crate::steam::obj::real_method(this, "GetGamepadIndexForController") }.is_some() {
        return Some(call_real!(
            this,
            "GetGamepadIndexForController",
            fn(u64) -> i32,
            -1,
            input
        ));
    }
    let flat = format!(
        "{}GetGamepadIndexForController",
        &sibling[..sibling.len() - method_of(sibling).len()]
    );
    let f = flat_beside(sibling, &flat)?;
    let f: unsafe extern "C" fn(usize, u64) -> i32 = unsafe { std::mem::transmute(f) };
    Some(unsafe { f(unwrap(this), input) })
}

/// steam_api's flat function `want`, from the module the real `sibling` is in.
pub(super) fn flat_beside(sibling: &str, want: &str) -> Option<usize> {
    static FOUND: Mutex<Vec<(String, Option<usize>)>> =
        Mutex::new("steam.lan.input.found", Vec::new());
    if let Some((_, f)) = crate::sys::lock(&FOUND).iter().find(|(n, _)| n == want) {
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
        if unsafe { GetModuleHandleExW(flags, at as *const u16, &mut m) } == 0 {
            return None;
        }
        let name = CString::new(want).ok()?;
        unsafe { GetProcAddress(m, name.as_ptr().cast()) }.map(|f| f as usize)
    });
    let mut found = crate::sys::lock(&FOUND);
    if found.len() < 8 {
        found.push((want.to_string(), f));
    }
    f
}

/// Steam Input's connected controller handles (up to 16, `STEAM_INPUT_MAX_COUNT`),
/// read through the real object's own `GetConnectedControllers` or the sibling flat export.
pub(super) fn connected_handles(this: usize, sibling: &str) -> Vec<u64> {
    let mut handles = [0u64; 16];
    let n = if unsafe { crate::steam::obj::real_method(this, "GetConnectedControllers") }.is_some()
    {
        call_real!(
            this,
            "GetConnectedControllers",
            fn(*mut u64) -> i32,
            0,
            handles.as_mut_ptr()
        )
    } else {
        let flat = format!(
            "{}GetConnectedControllers",
            &sibling[..sibling.len() - method_of(sibling).len()]
        );
        let Some(f) = real(&flat).or_else(|| flat_beside(sibling, &flat)) else {
            return Vec::new();
        };
        let f: unsafe extern "C" fn(usize, *mut u64) -> i32 = unsafe { std::mem::transmute(f) };
        unsafe { f(unwrap(this), handles.as_mut_ptr()) }
    };
    let n = usize::try_from(n).unwrap_or(0).min(handles.len());
    handles[..n].to_vec()
}

/// Filters `handles_out[..n]` in place so a split-screen copy only sees its own Steam
/// Input controller handle(s).
pub(super) fn filter_connected(this: usize, sibling: &str, handles_out: *mut u64, n: i32) -> i32 {
    if handles_out.is_null() || n <= 0 {
        return n;
    }
    let count = (n as usize).min(16);
    let Some(all) = (unsafe { crate::sys::ffi::read_unaligned_vec(handles_out, count, 16) }) else {
        return n;
    };
    let mut kept = 0usize;
    for &handle in &all {
        if crate::input::steam_input_visible(handle, |h| gamepad_index(this, sibling, h), &all) {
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
    let f: unsafe extern "C" fn(usize, u64, u64) -> u16 = unsafe { std::mem::transmute(f) };
    // The real object: a stand-in's methods would gate the read a second time.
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
            unsafe { std::ptr::write_bytes(out, 0, 16) };
        }
        return out;
    };
    let f: unsafe extern "C" fn(*mut u8, usize, u64, u64) -> *mut u8 =
        unsafe { std::mem::transmute(f) };
    let r = unsafe { f(out, unwrap(this), input, action) };
    if !r.is_null() && held(this, name, input) {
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
            unsafe { std::ptr::write_bytes(out, 0, 2) };
            out
        } else {
            r
        };
        // bState, then bActive (kept).
        if !r.is_null() && held(this, "SteamAPI_ISteamInput_GetDigitalActionData", input) {
            unsafe { *r = 0 };
        }
        r
    }
}

vmethod! {
    fn v_input_analog(this: usize, out: *mut u8, input: u64, action: u64) -> *mut u8 {
        let r = call_real!(this, "GetAnalogActionData", fn(*mut u8, u64, u64) -> *mut u8, std::ptr::null_mut(), out, input, action);
        let r = if r.is_null() && !out.is_null() {
            unsafe { std::ptr::write_bytes(out, 0, 16) };
            out
        } else {
            r
        };
        if !r.is_null() && held(this, "SteamAPI_ISteamInput_GetAnalogActionData", input) {
            unsafe { std::ptr::write_bytes(r.add(4), 0, 8) };
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn input_connected(this: usize, handles_out: *mut u64) -> i32 {
        let Some(f) = real("SteamAPI_ISteamInput_GetConnectedControllers") else { return 0 };
        let f: unsafe extern "C" fn(usize, *mut u64) -> i32 = unsafe { std::mem::transmute(f) };
        let n = unsafe { f(unwrap(this), handles_out) };
        filter_connected(this, "SteamAPI_ISteamInput_GetConnectedControllers", handles_out, n)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn controller_connected(this: usize, handles_out: *mut u64) -> i32 {
        let Some(f) = real("SteamAPI_ISteamController_GetConnectedControllers") else { return 0 };
        let f: unsafe extern "C" fn(usize, *mut u64) -> i32 = unsafe { std::mem::transmute(f) };
        let n = unsafe { f(unwrap(this), handles_out) };
        filter_connected(this, "SteamAPI_ISteamController_GetConnectedControllers", handles_out, n)
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "C" fn input_digital(this: usize, input: u64, action: u64) -> u16 {
        digital("SteamAPI_ISteamInput_GetDigitalActionData", this, input, action)
    }
}

crate::sys::ffi::ffi_fn! {
    pub unsafe extern "C" fn input_analog(out: *mut u8, this: usize, input: u64, action: u64) -> *mut u8 {
        analog("SteamAPI_ISteamInput_GetAnalogActionData", out, this, input, action)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn controller_digital(this: usize, input: u64, action: u64) -> u16 {
        digital("SteamAPI_ISteamController_GetDigitalActionData", this, input, action)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn controller_analog(out: *mut u8, this: usize, input: u64, action: u64) -> *mut u8 {
        analog("SteamAPI_ISteamController_GetAnalogActionData", out, this, input, action)
    }
}
