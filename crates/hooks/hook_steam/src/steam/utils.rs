//! `ISteamUtils` stand-in overrides for PeerParty's polled async calls and overlay check,
//! plus `GetAPICallResult` handoff/logging helpers.

use super::state::{ApiResultFn, STATE, lock_sdk, ours, store_completed};
use crate::log;
use crate::sys::detour::DetourSlot;

/// Writes up to `cub.max(0)` bytes of `data` into `buf` and marks `*failed = false`.
///
/// # Safety
/// If non-null, `buf` must be writable for `cub.max(0)` bytes and `failed` must be writable
/// for one `bool`.
unsafe fn copy_result(data: &[u8], buf: *mut core::ffi::c_void, cub: i32, failed: *mut bool) {
    let n = data.len().min(cub.max(0) as usize);
    // SAFETY: caller guarantees non-null `buf` is writable for `cub.max(0)` bytes (and `n <= cub.max(0)`),
    // and non-null `failed` is writable.
    unsafe {
        if !buf.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), buf as *mut u8, n);
        }
        if !failed.is_null() {
            *failed = false;
        }
    }
}

/// Hands the game PeerParty's completed call `call` (`GetAPICallResult`). Kept when asked
/// for the wrong callback, as Steam does: the game can still ask again with the right one.
///
/// # Safety
/// If non-null, `buf` must be writable for `cub.max(0)` bytes and `failed` must be writable
/// for one `bool`.
pub(super) unsafe fn take_result(
    call: u64,
    buf: *mut core::ffi::c_void,
    cub: i32,
    expected: i32,
    failed: *mut bool,
) -> bool {
    let mut completed = crate::sys::lock(&STATE.completed);
    let std::collections::hash_map::Entry::Occupied(entry) = completed.entry(call) else {
        return false;
    };
    if entry.get().0 != expected {
        if !failed.is_null() {
            // SAFETY: caller guarantees non-null `failed` is writable.
            unsafe { *failed = true };
        }
        return false;
    }
    let (_, data) = entry.remove();
    drop(completed);
    // SAFETY: forwarded from caller's `take_result` contract.
    unsafe { copy_result(&data, buf, cub, failed) };
    true
}

fn pop_injected(call: u64) -> Option<crate::steam::state::Pending> {
    let found = {
        let mut q = crate::sys::lock(&STATE.inject);
        let item = q
            .iter()
            .position(|p| p.call == call)
            .and_then(|i| q.remove(i));
        if item.is_some() {
            STATE
                .atomics
                .inject_n
                .store(q.len(), std::sync::atomic::Ordering::Release);
        }
        item
    }?;
    lock_sdk(&STATE.result_objs, "steam.result_objs").remove(&call);
    Some(found)
}

/// Single-lock combined `polled(call)` + `take_result(call, ...)` for `ISteamUtils::GetAPICallResult`.
/// Checks `STATE.completed` once; only touches `STATE.inject` / `STATE.result_objs` on miss.
///
/// # Safety
/// If non-null, `buf` must be writable for `cub.max(0)` bytes and `failed` must be writable
/// for one `bool`.
pub(super) unsafe fn take_polled_result(
    call: u64,
    buf: *mut core::ffi::c_void,
    cub: i32,
    expected: i32,
    failed: *mut bool,
) -> bool {
    let mut completed = crate::sys::lock(&STATE.completed);
    if let std::collections::hash_map::Entry::Occupied(entry) = completed.entry(call) {
        if entry.get().0 != expected {
            drop(completed);
            if !failed.is_null() {
                // SAFETY: caller guarantees non-null `failed` is writable.
                unsafe { *failed = true };
            }
            return false;
        }
        let (_, data) = entry.remove();
        drop(completed);
        // SAFETY: forwarded from caller's `take_polled_result` contract.
        unsafe { copy_result(&data, buf, cub, failed) };
        return true;
    }
    drop(completed);
    let Some(p) = pop_injected(call) else {
        return false;
    };
    if p.id != expected {
        store_completed(call, p.id, p.data);
        if !failed.is_null() {
            // SAFETY: caller guarantees non-null `failed` is writable.
            unsafe { *failed = true };
        }
        return false;
    }
    // SAFETY: forwarded from caller's `take_polled_result` contract.
    unsafe { copy_result(&p.data, buf, cub, failed) };
    true
}

/// Whether PeerParty's call `call` has completed, for a game that polls ISteamUtils
/// instead of waiting for a callback. A result still queued for the game's dispatch is
/// moved to the completed calls: the game fetches it with `GetAPICallResult`, and its
/// dispatch no longer looks for a CCallResult to hand it to.
pub(super) fn polled(call: u64) -> bool {
    if crate::sys::lock(&STATE.completed).contains_key(&call) {
        return true;
    }
    match pop_injected(call) {
        Some(p) => {
            store_completed(call, p.id, p.data);
            true
        }
        None => false,
    }
}

/// `ESteamAPICallFailure`: none.
const CALL_FAILURE_NONE: i32 = -1;

/// ISteamUtils's methods PeerParty answers for its own calls (`steam/obj` stand-ins),
/// and whether there's an overlay; everything else, and every call of Steam's, stays
/// with Steam.
pub fn utils() -> Vec<(&'static str, usize)> {
    vec![
        ("IsAPICallCompleted", utils_completed as *const () as usize),
        (
            "GetAPICallFailureReason",
            utils_failure as *const () as usize,
        ),
        ("GetAPICallResult", utils_result as *const () as usize),
        (
            "IsOverlayEnabled",
            utils_overlay_enabled as *const () as usize,
        ),
    ]
}

crate::sys::vtable::vmethod! {
    /// A game that checks for Steam's overlay before its invite button or friends list
    /// sees PeerParty's, which answers those (lan.rs `invite_dialog`, `activate_overlay`).
    fn utils_overlay_enabled(this: usize) -> bool {
        let ours = crate::steam::lan::on() && crate::ipc::connected();
        let steams = !ours && crate::steam::obj::call_real!(this, "IsOverlayEnabled", fn() -> bool, false);
        log::throttled_key(("steam-lan IsOverlayEnabled", ours, steams), 1, |_| {
            if ours {
                log!("steam-lan IsOverlayEnabled: yes (PeerParty's overlay answers the game's overlay calls)");
            } else {
                log!("steam-lan IsOverlayEnabled: {steams} (Steam's answer: PeerParty's overlay isn't connected)");
            }
        });
        ours || steams
    }
}

crate::sys::vtable::vmethod! {
    fn utils_completed(this: usize, call: u64, failed: *mut bool) -> bool {
        if !ours(call) {
            return crate::steam::obj::call_real!(this, "IsAPICallCompleted", fn(u64, *mut bool) -> bool, false, call, failed);
        }
        if !failed.is_null() {
            // SAFETY: caller checked `failed` is non-null and Steamworks provides a writable bool out-slot.
            unsafe { *failed = false };
        }
        polled(call)
    }
}

crate::sys::vtable::vmethod! {
    fn utils_failure(this: usize, call: u64) -> i32 {
        if !ours(call) {
            return crate::steam::obj::call_real!(this, "GetAPICallFailureReason", fn(u64) -> i32, CALL_FAILURE_NONE, call);
        }
        CALL_FAILURE_NONE
    }
}

crate::sys::vtable::vmethod! {
    fn utils_result(this: usize, call: u64, buf: *mut core::ffi::c_void, cub: i32, expected: i32, failed: *mut bool) -> bool {
        if !ours(call) {
            let ok = crate::steam::obj::call_real!(
                this,
                "GetAPICallResult",
                fn(u64, *mut core::ffi::c_void, i32, i32, *mut bool) -> bool,
                false,
                call,
                buf,
                cub,
                expected,
                failed
            );
            // SAFETY: `failed` is null-checked before dereferencing; `rewrite_raw` validates bounds before touching `buf`.
            if ok && (failed.is_null() || !unsafe { *failed }) {
                // SAFETY: `buf` is valid for `cub.max(0)` bytes per Steamworks `GetAPICallResult` contract.
                unsafe { crate::steam::own::rewrite_raw(buf as *mut u8, cub.max(0) as usize) };
            }
            return ok;
        }
        // SAFETY: Steamworks caller provides writable `buf` (for `cub.max(0)` bytes) and `failed`.
        unsafe { take_polled_result(call, buf, cub, expected, failed) }
    }
}

/// Forwards a `GetAPICallResult` call to the detoured Steam function, rewriting embedded
/// SteamIDs on success and logging a throttled summary.
///
/// # Safety
/// `buf` must be writable for `cub.max(0)` bytes and `failed` must be null or writable.
#[expect(
    clippy::too_many_arguments,
    reason = "matches Steam GetAPICallResult ABI plus detour slot and label"
)]
pub(super) unsafe fn log_api_result(
    slot: &DetourSlot<ApiResultFn>,
    label: &'static str,
    pipe: i32,
    call: u64,
    buf: *mut core::ffi::c_void,
    cub: i32,
    expected: i32,
    failed: *mut bool,
) -> bool {
    let Some(hook) = slot.get() else { return false };
    // SAFETY: forwarding the original arguments verbatim to the detoured Steam export.
    let ok = unsafe { hook.call(pipe, call, buf, cub, expected, failed) };
    // SAFETY: `failed` is null-checked before reading.
    if ok && (failed.is_null() || !unsafe { *failed }) {
        // SAFETY: `buf` is valid for `cub.max(0)` bytes after a successful Steam `GetAPICallResult`.
        unsafe { crate::steam::own::rewrite_raw(buf as *mut u8, cub.max(0) as usize) };
    }
    // SAFETY: `failed` is null-checked before reading.
    let fail = (!failed.is_null()).then(|| unsafe { *failed });
    log::throttled_key(("callback", label, expected, ok), 4, |n| {
        let fail = match fail {
            Some(true) => "true",
            Some(false) => "false",
            None => "-",
        };
        log!("callback {label} n={n} id={expected} call={call:#x} ok={ok} failed={fail}");
    });
    ok
}
