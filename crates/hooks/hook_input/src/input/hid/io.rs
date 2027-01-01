//! Direct HID `ReadFile`/`WriteFile`/`DeviceIoControl`/`ReadFileEx`/`WriteFileEx`
//! detours and overlapped completion handling.

use super::*;

const ERROR_NOT_SUPPORTED: u32 = 50;
const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;
const ERROR_IO_INCOMPLETE: u32 = 996;
const WAIT_TIMEOUT_ERR: u32 = 258;
const WAIT_IO_COMPLETION_ERR: u32 = 192;

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn write_file(h: usize, buf: *const u8, len: u32, written: *mut u32, ol: *mut Overlapped) -> i32 {
        match write_blocked(h) {
            Some(Read::Unplugged) => {
                if !written.is_null() {
                    // SAFETY: Non-null `written` is a writable `u32` out-parameter.
                    unsafe { *written = 0 };
                }
                set_last_error(ERROR_DEVICE_NOT_CONNECTED);
                return 0;
            }
            Some(Read::Standby) => {
                if ol.is_null() {
                    if !written.is_null() {
                        // SAFETY: Non-null `written` is a writable `u32` out-parameter.
                        unsafe { *written = len };
                    }
                    set_last_error(0);
                    return 1;
                }
                if !written.is_null() {
                    // SAFETY: Non-null `written` is a writable `u32` out-parameter.
                    unsafe { *written = 0 };
                }
                // Non-removal error so engines don't discard the standby handle on overlapped writes.
                set_last_error(ERROR_NOT_SUPPORTED);
                return 0;
            }
            _ => {}
        }
        // SAFETY: `real` is the live detour target for `WriteFile`.
        DETOURS.write.call_or_default(|real| unsafe { real.call(h, buf, len, written, ol) })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn write_file_ex(h: usize, buf: *const u8, len: u32, ol: *mut Overlapped, done: Option<Completion>) -> i32 {
        match write_blocked(h) {
            Some(Read::Unplugged) => {
                set_last_error(ERROR_DEVICE_NOT_CONNECTED);
                return 0;
            }
            Some(Read::Standby) => {
                set_last_error(ERROR_NOT_SUPPORTED);
                return 0;
            }
            _ => {}
        }
        // SAFETY: `real` is the live detour target for `WriteFileEx`.
        DETOURS.write_ex.call_or_default(|real| unsafe { real.call(h, buf, len, ol, done) })
    }
}

crate::sys::ffi::ffi_fn! {
    /// HID's own control codes (`FILE_DEVICE_KEYBOARD`, which hid.dll's `HidD_SetOutputReport`
    /// and `HidD_SetFeature` send): judged as writes. A device unplugged for this copy
    /// answers no control code at all (its reports, features and strings read through
    /// `HidD_GetInputReport`, `HidD_GetFeature` and the like are another player's). Every
    /// other handle's codes pass untouched.
    pub(super) unsafe extern "system" fn device_io_control(h: usize, code: u32, inb: *const u8, inl: u32, outb: *mut u8, outl: u32, ret: *mut u32, ol: *mut Overlapped) -> i32 {
        // IOCTL_HID_GET_INPUT_REPORT (0xB01A2): in Standby, serve/overwrite with the neutral
        // resting report (sync or overlapped) so live inputs from another player never leak.
        if code == 0x000B_01A2 && super::super::shm::attached() && known_hid(h) && judge(h) == Read::Standby {
            if ol.is_null() {
                // SAFETY: Caller provides `outb` writable for `outl` bytes to `DeviceIoControl`.
                if let Some(n) = unsafe { serve_standby_rest(h, outb, outl) } {
                    if !ret.is_null() {
                        // SAFETY: Non-null `ret` is a writable `u32` out-parameter.
                        unsafe { *ret = n };
                    }
                    set_last_error(0);
                    return 1;
                }
                if !ret.is_null() {
                    // SAFETY: Non-null `ret` is a writable `u32` out-parameter.
                    unsafe { *ret = 0 };
                }
                set_last_error(ERROR_NOT_SUPPORTED);
                return 0;
            }
            // SAFETY: `real` is the live detour target for `DeviceIoControl`.
            let ok = DETOURS.ioctl.call_or_default(|real| unsafe {
                real.call(h, code, inb, inl, outb, outl, ret, ol)
            });
            let err_guard = LastErrorGuard::new();
            forget(ol);
            if ok != 0 {
                let n = if !ret.is_null() {
                    // SAFETY: Non-null `ret` was populated by the successful `DeviceIoControl`.
                    unsafe { *ret }
                } else {
                    // SAFETY: Non-null `ol` was populated by the successful overlapped ioctl.
                    unsafe { (*ol).internal_high as u32 }
                };
                overwrite_standby_rest(h, outb, n);
            } else if err_guard.saved() == ERROR_IO_PENDING {
                track_pending(ol, h, outb as usize, true);
            }
            drop(err_guard);
            return ok;
        }
        // IOCTL_HID_SET_FEATURE (0xB0191), IOCTL_HID_SET_OUTPUT_REPORT (0xB0195).
        let unplugged = super::super::shm::attached() && ((code >> 16) == 0xB && is_gone(h) && judge(h) == Read::Unplugged);
        if unplugged {
            if !ret.is_null() {
                // SAFETY: Non-null `ret` is a writable `u32` out-parameter.
                unsafe { *ret = 0 };
            }
            set_last_error(ERROR_DEVICE_NOT_CONNECTED);
            return 0;
        }
        if matches!(code, 0x000B_0191 | 0x000B_0195) {
            match write_blocked(h) {
                Some(Read::Unplugged) => {
                    if !ret.is_null() {
                        // SAFETY: Non-null `ret` is a writable `u32` out-parameter.
                        unsafe { *ret = 0 };
                    }
                    set_last_error(ERROR_DEVICE_NOT_CONNECTED);
                    return 0;
                }
                Some(Read::Standby) => {
                    if !ret.is_null() {
                        // SAFETY: Non-null `ret` is a writable `u32` out-parameter.
                        unsafe { *ret = 0 };
                    }
                    if ol.is_null() {
                        set_last_error(0);
                        return 1;
                    }
                    set_last_error(ERROR_NOT_SUPPORTED);
                    return 0;
                }
                _ => {}
            }
        }
        // SAFETY: `real` is the live detour target for `DeviceIoControl`.
        DETOURS.ioctl.call_or_default(|real| unsafe {
            real.call(h, code, inb, inl, outb, outl, ret, ol)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn read_file(h: usize, buf: *mut u8, len: u32, read: *mut u32, ol: *mut Overlapped) -> i32 {
        let Some(real) = DETOURS.read.get() else {
            return 0;
        };
        // Most reads are of files: the policy is only asked when an input block or the
        // overlay could change anything.
        let read_now = if super::super::shm::attached() || crate::overlay::pads_held_back() { judge(h) } else { Read::Real };
        if read_now == Read::Unplugged {
            if !read.is_null() {
                // SAFETY: Non-null `read` is a writable `u32` out-parameter.
                unsafe { *read = 0 };
            }
            set_last_error(ERROR_DEVICE_NOT_CONNECTED);
            return 0;
        }
        if read_now == Read::Standby
            && ol.is_null()
            // SAFETY: Caller provides `buf` writable for `len` bytes to `ReadFile`.
            && let Some(n) = unsafe { serve_standby_rest(h, buf, len) }
        {
            std::thread::sleep(HELD_PACE);
            if !read.is_null() {
                // SAFETY: Non-null `read` is a writable `u32` out-parameter.
                unsafe { *read = n };
            }
            STATE.counters.held_reads.fetch_add(1, Ordering::Relaxed);
            set_last_error(0);
            return 1;
        }
        // Held, with its report in hand, read and waited for (no OVERLAPPED): answered with
        // it, about a report's time later, and no real one is started. An overlapped read
        // isn't answered at once: a loop that reads until a read finds nothing (HIDAPI's
        // `hid_read_timeout(0)` drain) would never end, and the game's thread with it. It is
        // the device's own read, which ends when the device sends its next report, and takes
        // the held report then (`hold`, at once or through `GetOverlappedResult`).
        if read_now == Read::Held
            && ol.is_null()
            && !crate::overlay::hid_reports_fresh()
            // SAFETY: Caller provides `buf` writable for `len` bytes to `ReadFile`.
            && let Some(n) = unsafe { serve_held(h, buf, len) }
        {
            std::thread::sleep(HELD_PACE);
            if !read.is_null() {
                // SAFETY: Non-null `read` is a writable `u32` out-parameter.
                unsafe { *read = n };
            }
            STATE.counters.held_reads.fetch_add(1, Ordering::Relaxed);
            set_last_error(0);
            return 1;
        }
        // SAFETY: `real` is the live detour target for `ReadFile`.
        let ok = unsafe { real.call(h, buf, len, read, ol) };
        let err_guard = LastErrorGuard::new();
        if !ol.is_null() && STATE.pending_any.load(Ordering::Acquire) {
            forget(ol);
        }
        if matches!(read_now, Read::Held | Read::Standby) {
            if ok != 0 {
                let n = if !read.is_null() {
                    // SAFETY: Non-null `read` was populated by the successful `ReadFile`.
                    unsafe { *read }
                } else if !ol.is_null() {
                    // SAFETY: Non-null `ol` was populated by the successful overlapped read.
                    unsafe { (*ol).internal_high as u32 }
                } else {
                    0
                };
                if read_now == Read::Standby {
                    overwrite_standby_rest(h, buf, n);
                } else {
                    hold(h, buf, n);
                }
            } else if err_guard.saved() == ERROR_IO_PENDING && !ol.is_null() {
                track_pending(ol, h, buf as usize, read_now == Read::Standby);
            }
        }
        drop(err_guard);
        ok
    }
}

const MAX_PENDING: usize = 64;

/// Tracks an in-flight overlapped HID read/ioctl so `on_overlapped_result` can overwrite
/// its buffer on completion. Unlike `ex_track`, no caller callback is replaced here, and
/// completions delivered via IOCP/wait or abandoned across `CloseHandle` never call
/// `forget`; evict the oldest entry when full so stale addresses cannot permanently wedge
/// tracking for subsequent standby/held reads.
pub(super) fn track_pending(ol: *mut Overlapped, h: usize, buf: usize, standby: bool) {
    let mut p = lock_state(&STATE.pending, "input.hid.pending");
    p.retain(|(o, _, _, _)| *o != ol as usize);
    if p.len() >= MAX_PENDING {
        p.pop_front();
    }
    p.push_back((ol as usize, h, buf, standby));
    STATE.pending_any.store(true, Ordering::Release);
}

pub(super) fn forget(ol: *mut Overlapped) {
    if !STATE.pending_any.load(Ordering::Acquire) {
        return;
    }
    let mut p = lock_state(&STATE.pending, "input.hid.pending");
    if !p.is_empty() {
        p.retain(|(o, _, _, _)| *o != ol as usize);
        STATE.pending_any.store(!p.is_empty(), Ordering::Release);
    }
}

const MAX_EX_PENDING: usize = 64;

/// Tracks an in-flight `ReadFileEx` read so `held_done` can swap its buffer and forward
/// the caller's completion routine. Returns `false` when the bounded table is full with
/// other live entries so the caller passes the original routine through instead of
/// evicting an already-armed `held_done` entry and dropping its callback.
pub(super) fn ex_track(ol: *mut Overlapped, h: usize, buf: *mut u8, f: Completion) -> bool {
    let mut p = lock_state(&STATE.ex_pending, "input.hid.ex_pending");
    p.retain(|(o, _, _, _)| *o != ol as usize);
    if p.len() >= MAX_EX_PENDING {
        return false;
    }
    p.push_back((ol as usize, h, buf as usize, f as usize));
    STATE.ex_pending_any.store(true, Ordering::Release);
    true
}

pub(super) fn ex_forget(ol: *mut Overlapped) {
    if !STATE.ex_pending_any.load(Ordering::Acquire) {
        return;
    }
    let mut p = lock_state(&STATE.ex_pending, "input.hid.ex_pending");
    if !p.is_empty() {
        p.retain(|(o, _, _, _)| *o != ol as usize);
        STATE.ex_pending_any.store(!p.is_empty(), Ordering::Release);
    }
}

pub(super) fn ex_take(ol: *mut Overlapped) -> Option<(usize, usize, usize, usize)> {
    if !STATE.ex_pending_any.load(Ordering::Acquire) {
        return None;
    }
    let mut p = lock_state(&STATE.ex_pending, "input.hid.ex_pending");
    let entry = p
        .iter()
        .position(|(o, _, _, _)| *o == ol as usize)
        .and_then(|i| p.remove(i));
    if entry.is_some() {
        STATE.ex_pending_any.store(!p.is_empty(), Ordering::Release);
    }
    entry
}

crate::sys::ffi::ffi_fn! {
    /// `ReadFileEx`: the read's completion routine runs as an APC on the reading thread. A
    /// controller unplugged for this copy fails at once; one held still or in cloaked standby
    /// is read as it is, its report swapped for the held/resting one before the game's
    /// routine sees it (`held_done`).
    pub(super) unsafe extern "system" fn read_file_ex(h: usize, buf: *mut u8, len: u32, ol: *mut Overlapped, done: Option<Completion>) -> i32 {
        let Some(real) = DETOURS.read_ex.get() else {
            return 0;
        };
        let read_now = if super::super::shm::attached() || crate::overlay::pads_held_back() { judge(h) } else { Read::Real };
        match (read_now, done) {
            (Read::Unplugged, _) => {
                set_last_error(ERROR_DEVICE_NOT_CONNECTED);
                0
            }
            (Read::Held | Read::Standby, Some(f)) if !ol.is_null() => {
                if !ex_track(ol, h, buf, f) {
                    // Table is full: never evict an already-armed `held_done` entry;
                    // pass the caller's completion routine straight through instead.
                    // SAFETY: `real` is the live detour target for `ReadFileEx`.
                    return unsafe { real.call(h, buf, len, ol, done) };
                }
                // SAFETY: `real` is the live detour target for `ReadFileEx`.
                let ok = unsafe { real.call(h, buf, len, ol, Some(held_done)) };
                if ok == 0 {
                    let _err = LastErrorGuard::new();
                    ex_forget(ol);
                }
                ok
            }
            // SAFETY: `real` is the live detour target for `ReadFileEx`.
            _ => unsafe { real.call(h, buf, len, ol, done) },
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// A held or standby `ReadFileEx` read finished: swap the buffer for the held/resting
    /// report before invoking the game's own completion routine.
    pub(super) unsafe extern "system" fn held_done(err: u32, n: u32, ol: *mut Overlapped) {
        let Some((_, h, buf, f)) = ex_take(ol) else { return };
        if err == 0 {
            match judge(h) {
                Read::Held => {
                    hold(h, buf as *mut u8, n);
                    STATE.counters.held_reads.fetch_add(1, Ordering::Relaxed);
                }
                Read::Standby | Read::Unplugged => {
                    overwrite_standby_rest(h, buf as *mut u8, n);
                    STATE.counters.held_reads.fetch_add(1, Ordering::Relaxed);
                }
                Read::Real => {}
            }
        }
        // SAFETY: `f` was stored verbatim from a valid `Option<Completion>` in `ex_track`.
        let f: Completion = unsafe { std::mem::transmute(f) };
        // SAFETY: Forwarding the OS APC completion arguments to the game's routine.
        unsafe { f(err, n, ol) };
    }
}

fn finished(h: usize, ol: *mut Overlapped, n: *mut u32, standby: bool) {
    let entry = {
        let mut p = lock_state(&STATE.pending, "input.hid.pending");
        let i = p
            .iter()
            .position(|(o, k, _, _)| *o == ol as usize && *k == h);
        let entry = i.and_then(|i| p.swap_remove_back(i));
        if entry.is_some() {
            STATE.pending_any.store(!p.is_empty(), Ordering::Release);
        }
        entry
    };
    if let (Some((_, _, buf, _)), false) = (entry, n.is_null()) {
        // SAFETY: Non-null `n` is a valid `u32` byte count from `GetOverlappedResult(Ex)`.
        let count = unsafe { *n };
        if standby {
            overwrite_standby_rest(h, buf as *mut u8, count);
        } else {
            hold(h, buf as *mut u8, count);
        }
    }
}

/// # Safety
/// Called on `GetOverlappedResult(Ex)`; non-null `ol`/`n` must be valid. Preserves `GetLastError()`.
pub(crate) unsafe fn on_overlapped_result(h: usize, ol: *mut Overlapped, n: *mut u32, ok: bool) {
    if !STATE.pending_any.load(Ordering::Acquire) {
        return;
    }
    let err_guard = LastErrorGuard::new();
    if !ok
        && !ol.is_null()
        && !matches!(
            err_guard.saved(),
            ERROR_IO_INCOMPLETE | WAIT_TIMEOUT_ERR | WAIT_IO_COMPLETION_ERR
        )
    {
        forget(ol);
    }
    if ok && STATE.pending_any.load(Ordering::Acquire) {
        match judge(h) {
            Read::Held => finished(h, ol, n, false),
            Read::Standby | Read::Unplugged => finished(h, ol, n, true),
            Read::Real => {
                // Read while it was held/standby, finished once it isn't: the report is
                // the device's own.
                forget(ol);
            }
        }
    }
    drop(err_guard);
}
