//! A split-screen copy's saved screen size is its pane's. Unity keeps the resolution a
//! game last ran at in the registry (`Screenmanager Resolution Width_h…`, `…Height_h…`,
//! and for windowed mode `Screenmanager Resolution Window Width_h…` / `…Height_h…`, the
//! same names in every Unity game) and starts at it: a copy that last ran in a pane of
//! another shape, or a later player whose own registry starts empty, would otherwise draw
//! a frame of the wrong size inside its window. Here:
//!
//! - reads of those values answer the pane's width and height (window.rs `virtual_size`),
//!   `Screenmanager Resolution Use Native_h…` answers 0 so the engine uses those dimensions,
//!   and the saved fullscreen mode (`Screenmanager Fullscreen mode_h…`, older engines'
//!   `Screenmanager Is Fullscreen mode_h…`) answers windowed: a copy that last ran
//!   fullscreen would start by taking the whole monitor,
//! - a split-screen copy's writes of `Screenmanager …` values don't happen, so playing
//!   in split screen leaves the single-window settings as they were. The engine's record
//!   of the build's defaults (`… Default_h…`) is written as usual: it's the build's, not
//!   a setting, and without it the engine never reads the saved size at all (a later
//!   player's key starts with player 1's, saves/registry.rs `seed_build_defaults`), and
//! - a game that applies its own saved resolution after start-up (`Screen.SetResolution`)
//!   gets the pane's size instead of a smaller default (a larger one the engine already
//!   clamps to the pane, but a fresh save's small default would shrink the frame and leave
//!   later render targets mismatched): Unity registers that call by name through
//!   `il2cpp_add_internal_call` / `mono_add_internal_call`, which `swap_lookup` wraps.
//!
//! kernelbase's registry calls are hooked (advapi32's forward there), only in a copy
//! that has a pane.

use peerparty_core::sync::traced::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::sys::pe::Export;
use crate::sys::win::LastErrorGuard;

type QueryW =
    unsafe extern "system" fn(isize, *const u16, *mut u32, *mut u32, *mut u8, *mut u32) -> i32;
type QueryA =
    unsafe extern "system" fn(isize, *const u8, *mut u32, *mut u32, *mut u8, *mut u32) -> i32;
type GetValueW = unsafe extern "system" fn(
    isize,
    *const u16,
    *const u16,
    u32,
    *mut u32,
    *mut u8,
    *mut u32,
) -> i32;
type EnumW = unsafe extern "system" fn(
    isize,
    u32,
    *mut u16,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut u8,
    *mut u32,
) -> i32;
type SetW = unsafe extern "system" fn(isize, *const u16, u32, u32, *const u8, u32) -> i32;
type SetA = unsafe extern "system" fn(isize, *const u8, u32, u32, *const u8, u32) -> i32;

/// Armed `kernelbase` registry detours (`DetourSlot`, write-once at attach, lock-free on read).
struct ScreenPrefsHooks {
    query_w: DetourSlot<QueryW>,
    query_a: DetourSlot<QueryA>,
    get_w: DetourSlot<GetValueW>,
    enum_w: DetourSlot<EnumW>,
    set_w: DetourSlot<SetW>,
    set_a: DetourSlot<SetA>,
}

impl ScreenPrefsHooks {
    const fn new() -> Self {
        Self {
            query_w: DetourSlot::new(),
            query_a: DetourSlot::new(),
            get_w: DetourSlot::new(),
            enum_w: DetourSlot::new(),
            set_w: DetourSlot::new(),
            set_a: DetourSlot::new(),
        }
    }
}

/// Consolidated runtime state for Unity screen-preference registry overrides and
/// `Screen.SetResolution` internal-call wrapping.
///
/// Lock discipline:
/// - `told_missing` is a leaf traced mutex (`LockLevel::Window`) acquired only briefly
///   to deduplicate missing-value logs; never hold it across registry or Win32 calls.
/// - All one-shot log flags (`told_*`, `Relaxed`) and captured Unity function pointers
///   (`real_*`, `Acquire`/`Release`) are lock-free atomics.
struct ScreenPrefsState {
    told_read: AtomicBool,
    told_write: AtomicBool,
    told_mode: AtomicBool,
    told_none: AtomicBool,
    told_missing: Mutex<Vec<String>>,
    real_add_il2cpp: AtomicUsize,
    real_add_mono: AtomicUsize,
    real_set_resolution: AtomicUsize,
}

impl ScreenPrefsState {
    const fn new() -> Self {
        Self {
            told_read: AtomicBool::new(false),
            told_write: AtomicBool::new(false),
            told_mode: AtomicBool::new(false),
            told_none: AtomicBool::new(false),
            told_missing: Mutex::new("screen_prefs.told_missing", Vec::new()),
            real_add_il2cpp: AtomicUsize::new(0),
            real_add_mono: AtomicUsize::new(0),
            real_set_resolution: AtomicUsize::new(0),
        }
    }
}

static HOOKS: ScreenPrefsHooks = ScreenPrefsHooks::new();
static STATE: ScreenPrefsState = ScreenPrefsState::new();

const REG_DWORD: u32 = 4;
const ERROR_SUCCESS: i32 = 0;

/// Which saved screen value a registry value name is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Width,
    Height,
    /// Whether the engine should take the display's native size instead of the saved one.
    UseNative,
    /// The fullscreen mode (0 exclusive, 1 fullscreen window, 2 maximized, 3 windowed).
    FullscreenMode,
    /// Older engines' fullscreen switch (1 fullscreen).
    IsFullscreen,
    /// The engine's record of the build's defaults (`… Default_h…`): when it differs from
    /// the build's, or is missing, the saved size is taken as stale and not read.
    Default,
    /// Another of the engine's screen settings (window position, stereo...).
    Other,
}

/// Pure helper: the saved screen value `name` (no NUL) names, if it is one. The
/// "Default" ones are the build's defaults, not what the player last ran at.
pub fn screen_value(name: &str) -> Option<Screen> {
    let rest = name.strip_prefix("Screenmanager ")?;
    if rest.contains(" Default_h") {
        return Some(Screen::Default);
    }
    Some(
        if rest.starts_with("Resolution Width_h") || rest.starts_with("Resolution Window Width_h") {
            Screen::Width
        } else if rest.starts_with("Resolution Height_h")
            || rest.starts_with("Resolution Window Height_h")
        {
            Screen::Height
        } else if rest.starts_with("Resolution Use Native_h") {
            Screen::UseNative
        } else if rest.starts_with("Fullscreen mode_h") {
            Screen::FullscreenMode
        } else if rest.starts_with("Is Fullscreen mode_h") {
            Screen::IsFullscreen
        } else {
            Screen::Other
        },
    )
}

fn name_w(p: *const u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut buf = [0u16; 256];
    for (i, slot) in buf.iter_mut().enumerate() {
        // SAFETY: `p` is a non-null NUL-terminated UTF-16 registry value name from the caller.
        let c = unsafe { *p.add(i) };
        if c == 0 {
            return Some(String::from_utf16_lossy(buf.get(..i).unwrap_or(&buf)));
        }
        *slot = c;
    }
    None
}

fn name_a(p: *const u8) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut buf = [0u8; 256];
    for (i, slot) in buf.iter_mut().enumerate() {
        // SAFETY: `p` is a non-null NUL-terminated ANSI registry value name from the caller.
        let c = unsafe { *p.add(i) };
        if c == 0 {
            return Some(String::from_utf8_lossy(buf.get(..i).unwrap_or(&buf)).into_owned());
        }
        *slot = c;
    }
    None
}

/// The pane's value for saved screen value `which`.
fn pane_value_for(which: Screen, pane: Option<(u32, u32)>) -> Option<u32> {
    let (w, h) = pane?;
    match which {
        Screen::Width => Some(w),
        Screen::Height => Some(h),
        // Use the patched saved dimensions instead of letting the engine query native size.
        Screen::UseNative => Some(0),
        // Windowed: a pane is a window.
        Screen::FullscreenMode => Some(3),
        Screen::IsFullscreen => Some(0),
        Screen::Default | Screen::Other => None,
    }
}

fn pane_value(which: Screen) -> Option<u32> {
    pane_value_for(which, unity_pane())
}

/// The pane's size while Unity's saved screen values are answered with it (`unity`).
fn unity_pane() -> Option<(u32, u32)> {
    crate::window::virtual_size().filter(|_| crate::config::screen_on("unity"))
}

/// A read of value `name` succeeded with `data` (`len` bytes of type `kind`): the pane's
/// size goes in its place when it's the saved width or height.
fn patch(name: Option<&str>, kind: *const u32, data: *mut u8, len: *const u32) {
    let Some(which) = name.and_then(screen_value) else {
        return;
    };
    let Some(v) = pane_value(which) else { return };
    if data.is_null()
        || len.is_null()
        // SAFETY: `len` was just checked non-null and points to the Win32 output byte count.
        || (unsafe { *len } as usize) < size_of::<u32>()
        // SAFETY: `kind` is only dereferenced when non-null and points to the Win32 output type.
        || (!kind.is_null() && unsafe { *kind } != REG_DWORD)
    {
        return;
    }
    // SAFETY: `data` is non-null with `*len >= size_of::<u32>()` and caller verified `ERROR_SUCCESS`
    // (and `REG_DWORD` when `kind` is non-null).
    let saved = unsafe { (data as *const u32).read_unaligned() };
    // SAFETY: `data` is non-null and writable for at least `size_of::<u32>()` bytes.
    unsafe { (data as *mut u32).write_unaligned(v) };
    if saved != v {
        match which {
            Screen::FullscreenMode | Screen::IsFullscreen => {
                if !STATE.told_mode.swap(true, Ordering::Relaxed) {
                    log!(
                        "window: the game's saved fullscreen setting ({saved}) reads as windowed: a pane is a window"
                    );
                }
            }
            Screen::Width | Screen::Height if !STATE.told_read.swap(true, Ordering::Relaxed) => {
                log!(
                    "window: the game's saved resolution ({saved} on one side) reads as its pane's {:?}",
                    crate::window::virtual_size().unwrap_or_default()
                );
            }
            _ => {}
        }
    }
}

/// Whether a write of value `name` doesn't happen (a split-screen copy's screen settings,
/// not the build's defaults).
fn skip_write(name: Option<&str>) -> bool {
    let Some(n) = name else { return false };
    if !screen_value(n).is_some_and(|s| s != Screen::Default) || unity_pane().is_none() {
        return false;
    }
    if !STATE.told_write.swap(true, Ordering::Relaxed) {
        log!(
            "window: the game's screen settings aren't saved from split screen (the single-window ones stay; first: {n})"
        );
    }
    true
}

/// A read of value `name` that found none: the pane's value is answered for a saved
/// screen value all the same (a later player's own registry starts empty, and the
/// engine's default is the build's size or the whole monitor). Handles existence probes
/// (`data == null`, `len == null`) as well as size and value queries. `rc` otherwise.
fn missing_with(
    name: Option<String>,
    pane: Option<(u32, u32)>,
    kind: *mut u32,
    data: *mut u8,
    len: *mut u32,
    rc: i32,
) -> i32 {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_MORE_DATA: i32 = 234;
    if rc != ERROR_FILE_NOT_FOUND {
        return rc;
    }
    let Some(which) = name.as_deref().and_then(screen_value) else {
        return rc;
    };
    let Some(v) = pane_value_for(which, pane) else {
        if which == Screen::Default && !STATE.told_none.swap(true, Ordering::Relaxed) {
            log!(
                "window: the game has no record of the build's screen defaults ({}): the engine may start at the build's size, not its pane's",
                name.unwrap_or_default()
            );
        }
        return rc;
    };
    if !kind.is_null() {
        // SAFETY: `kind` was just checked non-null and is a Win32 output pointer.
        unsafe { *kind = REG_DWORD };
    }
    if len.is_null() {
        return if data.is_null() { ERROR_SUCCESS } else { rc };
    }
    // SAFETY: `len` was just checked non-null and points to the caller's buffer size.
    let room = unsafe { *len };
    // SAFETY: `len` was just checked non-null and receives the required byte size.
    unsafe { *len = 4 };
    if data.is_null() {
        return ERROR_SUCCESS;
    }
    if room < 4 {
        return ERROR_MORE_DATA;
    }
    // SAFETY: `data` is non-null and `room >= 4` bytes are available for writing.
    unsafe { (data as *mut u32).write_unaligned(v) };
    // Each value once: which ones the engine asks for tells how it picks its size.
    let name = name.unwrap_or_default();
    let first = {
        let mut told = lock_ordered(
            &STATE.told_missing,
            LockLevel::Window,
            "screen_prefs.told_missing",
        );
        told.len() < 8 && !told.contains(&name) && {
            told.push(name.clone());
            true
        }
    };
    if first {
        log!(
            "window: the game has no saved screen setting {name} yet; it reads as its pane's ({v})"
        );
    }
    ERROR_SUCCESS
}

fn missing(name: Option<String>, kind: *mut u32, data: *mut u8, len: *mut u32, rc: i32) -> i32 {
    missing_with(name, unity_pane(), kind, data, len, rc)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query_w(key: isize, name: *const u16, reserved: *mut u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32 {
        // SAFETY: Forwarding caller arguments to the original `RegQueryValueExW`.
        let rc = HOOKS.query_w.call_or(2, |real| unsafe { real.call(key, name, reserved, kind, data, len) });
        let _err = LastErrorGuard::new();
        if rc == ERROR_SUCCESS && !data.is_null() {
            let val_name = name_w(name);
            patch(val_name.as_deref(), kind, data, len);
            // SAFETY: Pointers come from the succeeded `RegQueryValueExW` call.
            unsafe {
                crate::saves::screen_learn::reg_read(key, None, val_name, kind, data, len);
            }
            return rc;
        }
        if rc == 2 {
            missing(name_w(name), kind, data, len, rc)
        } else {
            rc
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query_a(key: isize, name: *const u8, reserved: *mut u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32 {
        // SAFETY: Forwarding caller arguments to the original `RegQueryValueExA`.
        let rc = HOOKS.query_a.call_or(2, |real| unsafe { real.call(key, name, reserved, kind, data, len) });
        let _err = LastErrorGuard::new();
        if rc == ERROR_SUCCESS && !data.is_null() {
            let val_name = name_a(name);
            patch(val_name.as_deref(), kind, data, len);
            // SAFETY: Pointers come from the succeeded `RegQueryValueExA` call.
            unsafe {
                crate::saves::screen_learn::reg_read(key, None, val_name, kind, data, len);
            }
            return rc;
        }
        if rc == 2 {
            missing(name_a(name), kind, data, len, rc)
        } else {
            rc
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_w(key: isize, sub: *const u16, name: *const u16, flags: u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32 {
        // Route to the player's own key (with read-through fallback for unowned
        // installer keys that player 1 never wrote) via saves/registry.rs.
        let (rc, eff_key, eff_sub) = crate::saves::registry::get_value_w_with(key, sub, |k, s| {
            // SAFETY: Forwarding caller/redirected arguments to the original `RegGetValueW`.
            HOOKS.get_w.call_or(2, |real| unsafe { real.call(k, s, name, flags, kind, data, len) })
        });
        let _err = LastErrorGuard::new();
        if rc == ERROR_SUCCESS && !data.is_null() {
            let sub_ptr = eff_sub.as_ref().map_or(sub, Vec::as_ptr);
            let val_name = name_w(name);
            patch(val_name.as_deref(), kind, data, len);
            // SAFETY: Pointers come from the succeeded `RegGetValueW` call.
            unsafe {
                crate::saves::screen_learn::reg_read(
                    eff_key,
                    name_w(sub_ptr),
                    val_name,
                    kind,
                    data,
                    len,
                );
            }
            return rc;
        }
        if rc == 2 {
            missing(name_w(name), kind, data, len, rc)
        } else {
            rc
        }
    }
}

/// Whether RegGetValueW has this module's detour (saves/registry.rs then leaves it).
pub fn get_value_hooked() -> bool {
    HOOKS.get_w.is_armed()
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn enum_w(key: isize, i: u32, name: *mut u16, name_len: *mut u32, reserved: *mut u32, kind: *mut u32, data: *mut u8, len: *mut u32) -> i32 {
        // SAFETY: Forwarding caller arguments to the original `RegEnumValueW`.
        let rc = HOOKS.enum_w.call_or(259, |real| unsafe { real.call(key, i, name, name_len, reserved, kind, data, len) });
        let _err = LastErrorGuard::new();
        if rc == ERROR_SUCCESS && !data.is_null() {
            let val_name = name_w(name);
            patch(val_name.as_deref(), kind, data, len);
            // SAFETY: Pointers come from the succeeded `RegEnumValueW` call.
            unsafe {
                crate::saves::screen_learn::reg_read(key, None, val_name, kind, data, len);
            }
        }
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_w(key: isize, name: *const u16, reserved: u32, kind: u32, data: *const u8, len: u32) -> i32 {
        let skip = {
            let _err = LastErrorGuard::new();
            let val_name = name_w(name);
            skip_write(val_name.as_deref()) || crate::saves::screen_learn::reg_skip_write(key, val_name)
        };
        if skip {
            return ERROR_SUCCESS;
        }
        // SAFETY: Forwarding caller arguments to the original `RegSetValueExW`.
        HOOKS.set_w.call_or(5, |real| unsafe { real.call(key, name, reserved, kind, data, len) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_a(key: isize, name: *const u8, reserved: u32, kind: u32, data: *const u8, len: u32) -> i32 {
        let skip = {
            let _err = LastErrorGuard::new();
            let val_name = name_a(name);
            skip_write(val_name.as_deref()) || crate::saves::screen_learn::reg_skip_write(key, val_name)
        };
        if skip {
            return ERROR_SUCCESS;
        }
        // SAFETY: Forwarding caller arguments to the original `RegSetValueExA`.
        HOOKS.set_a.call_or(5, |real| unsafe { real.call(key, name, reserved, kind, data, len) })
    }
}

/// Hooks kernelbase's registry value calls, in a copy with a pane.
pub fn attach_kernelbase(exports: &[Export]) -> usize {
    if crate::window::virtual_size().is_none() {
        return 0;
    }
    use crate::sys::detour::hook_one;
    let mut n = 0;
    n += hook_one(exports, "screen", "RegQueryValueExW", |a| {
        HOOKS.query_w.arm(
            // SAFETY: `RegQueryValueExW` export matches the `QueryW` signature.
            unsafe { std::mem::transmute::<*const (), QueryW>(a) },
            query_w,
            "screen",
            "RegQueryValueExW",
        )
    });
    n += hook_one(exports, "screen", "RegQueryValueExA", |a| {
        HOOKS.query_a.arm(
            // SAFETY: `RegQueryValueExA` export matches the `QueryA` signature.
            unsafe { std::mem::transmute::<*const (), QueryA>(a) },
            query_a,
            "screen",
            "RegQueryValueExA",
        )
    });
    n += hook_one(exports, "screen", "RegGetValueW", |a| {
        HOOKS.get_w.arm(
            // SAFETY: `RegGetValueW` export matches the `GetValueW` signature.
            unsafe { std::mem::transmute::<*const (), GetValueW>(a) },
            get_w,
            "screen",
            "RegGetValueW",
        )
    });
    n += hook_one(exports, "screen", "RegEnumValueW", |a| {
        HOOKS.enum_w.arm(
            // SAFETY: `RegEnumValueW` export matches the `EnumW` signature.
            unsafe { std::mem::transmute::<*const (), EnumW>(a) },
            enum_w,
            "screen",
            "RegEnumValueW",
        )
    });
    n += hook_one(exports, "screen", "RegSetValueExW", |a| {
        HOOKS.set_w.arm(
            // SAFETY: `RegSetValueExW` export matches the `SetW` signature.
            unsafe { std::mem::transmute::<*const (), SetW>(a) },
            set_w,
            "screen",
            "RegSetValueExW",
        )
    });
    n += hook_one(exports, "screen", "RegSetValueExA", |a| {
        HOOKS.set_a.arm(
            // SAFETY: `RegSetValueExA` export matches the `SetA` signature.
            unsafe { std::mem::transmute::<*const (), SetA>(a) },
            set_a,
            "screen",
            "RegSetValueExA",
        )
    });
    n
}

/// A scripting runtime's call that registers an engine function by name.
type AddInternalCall = unsafe extern "C" fn(*const u8, usize);
/// `Screen.SetResolution`'s engine function: width and height, then the mode and the
/// refresh rate (or pointer to a RefreshRate struct) as they came.
type SetResolution = unsafe extern "C" fn(i32, i32, usize, usize);

/// Pure helper: whether `name` is Unity's `Screen.SetResolution` internal call.
pub fn is_set_resolution(name: &str) -> bool {
    matches!(
        name,
        "UnityEngine.Screen::SetResolution_Injected" | "UnityEngine.Screen::SetResolution"
    ) || name.starts_with("UnityEngine.Screen::SetResolution(")
}

/// Pure helper: the `(width, height)` passed to `Screen.SetResolution` for a copy in a
/// pane. Replaces any positive size with the pane's exact virtual size so a fresh save's
/// smaller default matches the pane just like a larger saved resolution that the engine
/// already clamps down.
pub fn pane_resolution(w: i32, h: i32, pane: Option<(u32, u32)>) -> (i32, i32) {
    if w <= 0 || h <= 0 {
        return (w, h);
    }
    let Some((pw, ph)) = pane.filter(|&(pw, ph)| pw > 0 && ph > 0) else {
        return (w, h);
    };
    (
        pw.min(i32::MAX as u32) as i32,
        ph.min(i32::MAX as u32) as i32,
    )
}

/// Called from `sys::swap`'s `GetProcAddress` detours: in a copy with a pane, wraps
/// Unity's `il2cpp_add_internal_call` / `mono_add_internal_call` lookups so
/// `Screen.SetResolution` receives the pane's size.
pub fn swap_lookup(name: *const u8, addr: usize) -> usize {
    if addr == 0
        || (name as usize) <= 0xffff
        || crate::window::virtual_size().is_none()
        || !crate::config::screen_on("unity_setres")
    {
        return addr;
    }
    wrap_lookup(name, addr)
}

/// `swap_lookup`'s answer once a pane is known: the wrapper for a registration call
/// found at `addr` (noted as the real one), else `addr`.
fn wrap_lookup(name: *const u8, addr: usize) -> usize {
    let Some(name_str) = crate::sys::read::cstr(name as usize) else {
        return addr;
    };
    let (slot, wrapper, label): (&AtomicUsize, AddInternalCall, &str) = match name_str.as_str() {
        "il2cpp_add_internal_call" => (
            &STATE.real_add_il2cpp,
            add_il2cpp,
            "il2cpp_add_internal_call",
        ),
        "mono_add_internal_call" => (&STATE.real_add_mono, add_mono, "mono_add_internal_call"),
        _ => return addr,
    };
    let (answer, first) = note_real(
        slot,
        addr,
        &[
            wrapper as usize,
            add_il2cpp as AddInternalCall as usize,
            add_mono as AddInternalCall as usize,
        ],
    );
    if first {
        log!("window: the engine looks up {label}: Screen.SetResolution will be the pane's size");
    }
    answer
}

/// Pure helper: notes `addr` in `slot` as the real registration call and answers the
/// wrapper (`ours[0]`); says whether it's the first real one noted. One lookup can come
/// through here twice: when another module had redirected GetProcAddress before us, its
/// redirect asks GetProcAddress itself, which comes here first and answers the wrapper,
/// so the outer pass gets one of `ours` back as `addr`. That's never taken for the real
/// call, or the wrapper would call itself until the stack ran out.
fn note_real(slot: &AtomicUsize, addr: usize, ours: &[usize]) -> (usize, bool) {
    let first = ours.first().copied().unwrap_or(0);
    if ours.contains(&addr) {
        return (first, false);
    }
    let prev = slot.swap(addr, Ordering::Release);
    (first, prev == 0)
}

/// Wraps `Screen.SetResolution` when registered through `il2cpp_add_internal_call` or
/// `mono_add_internal_call` and forwards to the real registration function.
///
/// # Safety
///
/// `name` must be null or a valid NUL-terminated ASCII string pointer, and any non-zero `real`
/// must be a valid `AddInternalCall` function pointer.
unsafe fn register_call(real: usize, name: *const u8, mut f: usize) {
    if real == 0 {
        return;
    }
    if !name.is_null()
        && f != 0
        && let Some(n) = crate::sys::read::cstr(name as usize)
        && is_set_resolution(&n)
    {
        let ours = set_resolution as SetResolution as usize;
        let (wrapped, first) = note_real(&STATE.real_set_resolution, f, &[ours]);
        if first {
            log!("window: the engine registers {n}: the size the game asks for is its pane's");
        }
        f = wrapped;
    }
    // Never call a wrapper as the real call (it would call itself); noted above too.
    if real == add_il2cpp as AddInternalCall as usize
        || real == add_mono as AddInternalCall as usize
    {
        return;
    }
    // SAFETY: Caller guarantees non-zero `real` is a valid `AddInternalCall` pointer.
    let real: AddInternalCall = unsafe { std::mem::transmute(real) };
    // SAFETY: Forwarding `name` and `f` to the real registration function.
    unsafe { real(name, f) };
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn add_il2cpp(name: *const u8, f: usize) {
        // SAFETY: `real_add_il2cpp` was captured from the runtime's export lookup.
        unsafe { register_call(STATE.real_add_il2cpp.load(Ordering::Acquire), name, f) };
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn add_mono(name: *const u8, f: usize) {
        // SAFETY: `real_add_mono` was captured from the runtime's export lookup.
        unsafe { register_call(STATE.real_add_mono.load(Ordering::Acquire), name, f) };
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn set_resolution(w: i32, h: i32, mode: usize, rate: usize) {
        let real = STATE.real_set_resolution.load(Ordering::Acquire);
        if real == 0 {
            return;
        }
        let (rw, rh) = pane_resolution(w, h, crate::window::virtual_size().filter(|_| crate::config::screen_on("unity_setres")));
        if (rw, rh) != (w, h) {
            let m = mode as u32;
            crate::log_throttled!(3, |n| {
                log!("window: the game asks for {w}x{h} (mode {m}): its pane's {rw}x{rh} instead (call {n})");
            });
        }
        // SAFETY: `real` was captured from the engine's `Screen.SetResolution` registration.
        let real: SetResolution = unsafe { std::mem::transmute(real) };
        // SAFETY: Forwarding `(rw, rh, mode, rate)` to the real `Screen.SetResolution`.
        unsafe { real(rw, rh, mode, rate) };
    }
}

#[cfg(test)]
#[path = "screen_prefs_tests.rs"]
mod tests;
