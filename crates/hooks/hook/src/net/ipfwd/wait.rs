use super::hooks::HOOKS;
use super::pending::PENDING;

const WAIT_FAILED: u32 = 0xFFFF_FFFF;

/// The handles a wait that returned `r` found signalled: all of them for a wait-all, the
/// one it names otherwise (WAIT_OBJECT_0 + i). Read in place: no copy.
///
/// # Safety
/// If `handles` is non-null and `n <= 64`, `handles` must be readable for `n` `usize` entries for lifetime `'a`.
pub(super) unsafe fn signalled<'a>(
    r: u32,
    n: u32,
    handles: *const usize,
    all: bool,
) -> &'a [usize] {
    if handles.is_null() || r >= n || n > 64 {
        return &[];
    }
    // SAFETY: Caller guarantees `handles` is readable for `n` elements when non-null and `n <= 64`.
    let hs = unsafe { std::slice::from_raw_parts(handles, n as usize) };
    if all {
        hs
    } else {
        hs.get(r as usize..r as usize + 1).unwrap_or(&[])
    }
}

/// After a wait: fixes what finished, keeping the thread's last error.
fn after_wait(handles: &[usize]) {
    if handles.is_empty() || !PENDING.handles_may_match(handles) {
        return;
    }
    let _err = crate::sys::win::LastErrorGuard::new();
    PENDING.completed_by_events(handles);
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_wait_one(h: usize, ms: u32) -> u32 {
        let Some(real) = HOOKS.wait_one.get() else {
            return WAIT_FAILED;
        };
        // SAFETY: Forwarding original `WaitForSingleObject` arguments to the hooked real function.
        let r = unsafe { real.call(h, ms) };
        if r == 0 && PENDING.waits_matter() {
            after_wait(&[h]);
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_wait_one_ex(
        h: usize,
        ms: u32,
        alertable: i32,
    ) -> u32 {
        let Some(real) = HOOKS.wait_one_ex.get() else {
            return WAIT_FAILED;
        };
        // SAFETY: Forwarding original `WaitForSingleObjectEx` arguments to the hooked real function.
        let r = unsafe { real.call(h, ms, alertable) };
        if r == 0 && PENDING.waits_matter() {
            after_wait(&[h]);
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_wait_many(
        n: u32,
        handles: *const usize,
        all: i32,
        ms: u32,
    ) -> u32 {
        let Some(real) = HOOKS.wait_many.get() else {
            return WAIT_FAILED;
        };
        // SAFETY: Forwarding original `WaitForMultipleObjects` arguments to the hooked real function.
        let r = unsafe { real.call(n, handles, all, ms) };
        if PENDING.waits_matter() {
            // SAFETY: Caller passed `handles` valid for `n` entries to `WaitForMultipleObjects`.
            after_wait(unsafe { signalled(r, n, handles, all != 0) });
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_wait_many_ex(
        n: u32,
        handles: *const usize,
        all: i32,
        ms: u32,
        alertable: i32,
    ) -> u32 {
        let Some(real) = HOOKS.wait_many_ex.get() else {
            return WAIT_FAILED;
        };
        // SAFETY: Forwarding original `WaitForMultipleObjectsEx` arguments to the hooked real function.
        let r = unsafe { real.call(n, handles, all, ms, alertable) };
        if PENDING.waits_matter() {
            // SAFETY: Caller passed `handles` valid for `n` entries to `WaitForMultipleObjectsEx`.
            after_wait(unsafe { signalled(r, n, handles, all != 0) });
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_wsa_wait(
        n: u32,
        events: *const usize,
        all: i32,
        ms: u32,
        alertable: i32,
    ) -> u32 {
        let Some(real) = HOOKS.wsa_wait.get() else {
            return WAIT_FAILED;
        };
        // SAFETY: Forwarding original `WSAWaitForMultipleEvents` arguments to the hooked real function.
        let r = unsafe { real.call(n, events, all, ms, alertable) };
        if PENDING.waits_matter() {
            // SAFETY: Caller passed `events` valid for `n` entries to `WSAWaitForMultipleEvents`.
            after_wait(unsafe { signalled(r, n, events, all != 0) });
        }
        r
    }
}
