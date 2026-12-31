//! Shared `GetOverlappedResult` / `GetOverlappedResultEx` hook dispatcher.
//!
//! Both `net::ipfwd` (overlapped Winsock receives) and `input::hid` (overlapped HID
//! device reads) need to observe completed overlapped I/O without importing each other.
//! Hooking the two kernelbase entry points once here keeps the dependency graph acyclic.

use crate::sys::detour::{Armed, DetourSlot};
use crate::sys::win::{LastErrorGuard, proc_addr, wide};

fn module(name: &str) -> Option<windows_sys::Win32::Foundation::HMODULE> {
    // SAFETY: `wide(name)` is a NUL-terminated UTF-16 string alive for the duration of the call.
    let m =
        unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(wide(name).as_ptr()) };
    (!m.is_null()).then_some(m)
}

type GetResult = unsafe extern "system" fn(usize, *mut Overlapped, *mut u32, i32) -> i32;
type GetResultEx = unsafe extern "system" fn(usize, *mut Overlapped, *mut u32, u32, i32) -> i32;

pub(crate) use crate::sys::win::Overlapped;

struct OverlappedHooks {
    result: DetourSlot<GetResult>,
    result_ex: DetourSlot<GetResultEx>,
}

impl OverlappedHooks {
    const fn new() -> Self {
        Self {
            result: DetourSlot::new(),
            result_ex: DetourSlot::new(),
        }
    }
}

static HOOKS: OverlappedHooks = OverlappedHooks::new();

/// Hooks `GetOverlappedResult` and `GetOverlappedResultEx` in `kernelbase.dll` once.
/// Returns the number of entry points newly hooked.
pub(crate) fn install() -> usize {
    let Some(kb) = module("kernelbase.dll") else {
        return 0;
    };
    let mut n = 0;
    if let Some(a) = proc_addr(kb, c"GetOverlappedResult") {
        // SAFETY: `a` is the `GetOverlappedResult` export matching `GetResult`.
        n += usize::from(
            unsafe {
                HOOKS.result.try_arm_at(
                    a,
                    get_result as GetResult,
                    "overlapped",
                    "GetOverlappedResult",
                    true,
                )
            } == Armed::Hooked,
        );
    }
    if let Some(a) = proc_addr(kb, c"GetOverlappedResultEx") {
        // SAFETY: `a` is the `GetOverlappedResultEx` export matching `GetResultEx`.
        n += usize::from(
            unsafe {
                HOOKS.result_ex.try_arm_at(
                    a,
                    get_result_ex as GetResultEx,
                    "overlapped",
                    "GetOverlappedResultEx",
                    true,
                )
            } == Armed::Hooked,
        );
    }
    n
}

/// Hands a completed (or failed) result to its watchers, the call's last error kept: a
/// game reads it after a failure (ERROR_IO_INCOMPLETE, ERROR_OPERATION_ABORTED), and what
/// the watchers call may set another.
fn dispatch(h: usize, ol: *mut Overlapped, n: *mut u32, ok: bool) {
    let _err = LastErrorGuard::new();
    crate::net::ipfwd::overlapped_result(ol as usize, ok);
    // SAFETY: Forwards caller-provided overlapped completion pointers from `GetOverlappedResult{,Ex}` to HID dispatch.
    unsafe { crate::input::hid::on_overlapped_result(h, ol, n, ok) };
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_result(h: usize, ol: *mut Overlapped, n: *mut u32, wait: i32) -> i32 {
        // SAFETY: Forwards caller-provided `GetOverlappedResult` arguments unchanged to the original function.
        let ok = HOOKS.result.call_or(0, |hook| unsafe { hook.call(h, ol, n, wait) });
        dispatch(h, ol, n, ok != 0);
        ok
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_result_ex(h: usize, ol: *mut Overlapped, n: *mut u32, ms: u32, alertable: i32) -> i32 {
        // SAFETY: Forwards caller-provided `GetOverlappedResultEx` arguments unchanged to the original function.
        let ok = HOOKS.result_ex.call_or(0, |hook| unsafe { hook.call(h, ol, n, ms, alertable) });
        dispatch(h, ol, n, ok != 0);
        ok
    }
}
