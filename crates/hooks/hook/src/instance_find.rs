//! Process-enumeration and `FindWindow(Ex)` isolation helpers for `instance.rs`.

use windows_sys::Win32::System::Threading::GetCurrentProcessId;

use crate::log;
use crate::sys::pe::Export;
use crate::sys::win::LastErrorGuard;

use super::{FindWindowA, FindWindowExA, FindWindowExW, FindWindowW, HOOKS, arm, hook_one};

/// Says whether other copies of this program are running, at the start: a copy that
/// stops early while one is has likely met its own single-instance check.
pub(super) fn log_other_copies() {
    let Some(mine) = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
    else {
        return;
    };
    // SAFETY: `GetCurrentProcessId` is always safe to call.
    let me = unsafe { GetCurrentProcessId() };
    let mut others = Vec::new();
    crate::config::modes::for_each_process(|pid, name| {
        if pid != me && name.eq_ignore_ascii_case(&mine) && same_program(pid) {
            others.push(pid);
        }
        others.len() < 16
    });
    if others.is_empty() {
        log!("instance: no other copy of {mine} is running");
    } else {
        let pids: Vec<String> = others.iter().map(u32::to_string).collect();
        log!(
            "instance: {} other cop{} of {mine} running (pid {}); named objects this copy finds already there are logged as `instance ... already there`",
            others.len(),
            if others.len() == 1 { "y is" } else { "ies are" },
            pids.join(", ")
        );
    }
}

/// Whether process `pid` runs this program (the same file).
fn same_program(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    // SAFETY: Opens a query-only handle to `pid`; checked for null before use.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return false;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `h` is non-null, `buf` has capacity `len` UTF-16 code units.
    let ok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) } != 0;
    // SAFETY: `h` is a valid handle owned by this function.
    unsafe { CloseHandle(h) };
    if !ok {
        return false;
    }
    static MINE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let Some(mine) = MINE
        .get_or_init(|| {
            std::env::current_exe()
                .ok()
                .map(|p| p.to_string_lossy().to_ascii_lowercase())
        })
        .as_deref()
    else {
        return false;
    };
    let mut theirs = String::from_utf16_lossy(buf.get(..len as usize).unwrap_or(&buf));
    theirs.make_ascii_lowercase();
    theirs == mine
}

// ---- FindWindow ----

/// Hooks user32's FindWindow(Ex)W/A.
pub fn attach_user32(exports: &[Export]) -> usize {
    let mut n = 0;
    n += hook_one(exports, "FindWindowW", |addr| {
        arm(
            &HOOKS.find_w,
            // SAFETY: `addr` is the `FindWindowW` export matching `FindWindowW`'s signature.
            unsafe { std::mem::transmute::<*const (), FindWindowW>(addr) },
            detour_find_w,
            "FindWindowW",
        )
    });
    n += hook_one(exports, "FindWindowA", |addr| {
        arm(
            &HOOKS.find_a,
            // SAFETY: `addr` is the `FindWindowA` export matching `FindWindowA`'s signature.
            unsafe { std::mem::transmute::<*const (), FindWindowA>(addr) },
            detour_find_a,
            "FindWindowA",
        )
    });
    n += hook_one(exports, "FindWindowExW", |addr| {
        arm(
            &HOOKS.find_ex_w,
            // SAFETY: `addr` is the `FindWindowExW` export matching `FindWindowExW`'s signature.
            unsafe { std::mem::transmute::<*const (), FindWindowExW>(addr) },
            detour_find_ex_w,
            "FindWindowExW",
        )
    });
    n += hook_one(exports, "FindWindowExA", |addr| {
        arm(
            &HOOKS.find_ex_a,
            // SAFETY: `addr` is the `FindWindowExA` export matching `FindWindowExA`'s signature.
            unsafe { std::mem::transmute::<*const (), FindWindowExA>(addr) },
            detour_find_ex_a,
            "FindWindowExA",
        )
    });
    n
}

/// Whether a window belongs to another running copy of this program.
fn other_copy(hwnd: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if hwnd == 0 {
        return false;
    }
    let _err = LastErrorGuard::new();
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid stack out-pointer; `hwnd` is non-zero.
    unsafe { GetWindowThreadProcessId(hwnd as _, &mut pid) };
    // SAFETY: `GetCurrentProcessId` is always safe to call.
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return false;
    }
    let same = same_program(pid);
    if same {
        log!("instance FindWindow: a window of the other copy (pid {pid}) is passed over");
    }
    same
}

/// The first match past the other copy's windows: FindWindow(Ex) asked again from after
/// each one passed over (a top-level search is FindWindowEx with no parent).
fn skip_others(first: isize, mut next: impl FnMut(isize) -> isize) -> isize {
    let mut w = first;
    for _ in 0..64 {
        if !other_copy(w) {
            return w;
        }
        w = next(w);
    }
    0
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find_w(class: *const u16, title: *const u16) -> isize {
        let Some(hook) = HOOKS.find_w.get() else { return 0 };
        // SAFETY: Forwards caller-provided pointers directly to the real `FindWindowW`.
        let first = unsafe { hook.call(class, title) };
        match HOOKS.find_ex_w.get() {
            // SAFETY: Forwards caller-provided pointers directly to the real `FindWindowExW`.
            Some(ex) => skip_others(first, |after| unsafe { ex.call(0, after, class, title) }),
            None if other_copy(first) => 0,
            None => first,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find_a(class: *const u8, title: *const u8) -> isize {
        let Some(hook) = HOOKS.find_a.get() else { return 0 };
        // SAFETY: Forwards caller-provided pointers directly to the real `FindWindowA`.
        let first = unsafe { hook.call(class, title) };
        match HOOKS.find_ex_a.get() {
            // SAFETY: Forwards caller-provided pointers directly to the real `FindWindowExA`.
            Some(ex) => skip_others(first, |after| unsafe { ex.call(0, after, class, title) }),
            None if other_copy(first) => 0,
            None => first,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find_ex_w(parent: isize, after: isize, class: *const u16, title: *const u16) -> isize {
        let Some(hook) = HOOKS.find_ex_w.get() else { return 0 };
        // SAFETY: Forwards caller-provided pointers directly to the real `FindWindowExW`.
        let first = unsafe { hook.call(parent, after, class, title) };
        // SAFETY: Forwards caller-provided pointers directly to the real `FindWindowExW`.
        skip_others(first, |after| unsafe { hook.call(parent, after, class, title) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_find_ex_a(parent: isize, after: isize, class: *const u8, title: *const u8) -> isize {
        let Some(hook) = HOOKS.find_ex_a.get() else { return 0 };
        // SAFETY: Forwards caller-provided pointers directly to the real `FindWindowExA`.
        let first = unsafe { hook.call(parent, after, class, title) };
        // SAFETY: Forwards caller-provided pointers directly to the real `FindWindowExA`.
        skip_others(first, |after| unsafe { hook.call(parent, after, class, title) })
    }
}
