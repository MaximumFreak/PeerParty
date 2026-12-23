//! GameInput reading detours (`GetCurrentReading`, `GetNextReading`) and reading callback relays.

use peerparty_protocol::input_shm::InputSnapshot;

use super::super::release;
use super::abi::{Callback, CallbackV0, Current, NOT_FOUND, Next, add_ref, identity};
use super::device::{
    all_own_known, any_own_known, any_own_pad_active, is_own_device, own_kbm_device,
    own_kbm_reading, own_reading,
};
use super::state::{DETOURS, Relay, STATE};
use super::{filtered, filtered_kbm, note_reached, should_hold};

/// How far back or on a split-screen copy looks for its own device's reading.
const WALK: usize = 64;

pub(super) fn has_previous(this: usize) -> bool {
    // SAFETY: `this` is a live `IGameInput` COM interface pointer whose first word is its vtable pointer.
    let vt = unsafe { *(this as *const usize) };
    DETOURS.prev_vtables.lock().contains(&vt)
}

pub(super) fn current_detours() -> [Current; 8] {
    per_slot!(Current, [0, 1, 2, 3, 4, 5, 6, 7], current, (this: usize, kind: u32, device: usize, out: *mut usize) -> i32)
}

fn current(i: usize, this: usize, kind: u32, device: usize, out: *mut usize) -> i32 {
    let Some(h) = DETOURS.current.hooks[i].get() else {
        return NOT_FOUND;
    };
    if out.is_null() {
        // SAFETY: Forwards the caller's `GetCurrentReading` arguments to the real method.
        return unsafe { h.call(this, kind, device, out) };
    }
    if let Some(snap) = filtered(kind) {
        return own_current(h, this, kind, device, out, &snap);
    }
    if !should_hold(kind) {
        if let Some(snap) = filtered_kbm(kind) {
            return own_kbm_current(h, this, kind, device, out, &snap);
        }
        // SAFETY: Forwards the caller's `GetCurrentReading` arguments to the real method.
        let hr = unsafe { h.call(this, kind, device, out) };
        // SAFETY: `out` is non-null and `GetCurrentReading` succeeded.
        if hr >= 0 && unsafe { *out } != 0 {
            // SAFETY: `out` is non-null and holds the returned reading pointer.
            note_reached(kind, unsafe { *out }, true);
        }
        return hr;
    }
    // The held reading: AddRef'd under the lock (another thread's `hidden` may let it
    // go), the real call made outside it. Capture `epoch` before the real call so a
    // concurrent `hidden()` prevents caching a stale reading without calling `should_hold`
    // (which can re-enter `hidden()` via `virtual_policy`) while holding `STATE.held`.
    let epoch = {
        let held = crate::input::lock_state(&STATE.held, "input.gameinput.held");
        if let Some(r) = held.find(kind, device) {
            // SAFETY: `r` is a live reading retained in `STATE.held` while the lock is held.
            unsafe { add_ref(r) };
            // SAFETY: Checked `out` is non-null; returns the AddRef'd held reading.
            unsafe { *out = r };
            return 0;
        }
        held.epoch
    };
    // SAFETY: Forwards the caller's `GetCurrentReading` arguments to the real method.
    let hr = unsafe { h.call(this, kind, device, out) };
    // SAFETY: `out` is non-null and `GetCurrentReading` succeeded.
    if hr >= 0 && unsafe { *out } != 0 && should_hold(kind) {
        // SAFETY: `out` is non-null and holds a live reading pointer.
        let r = unsafe { *out };
        let mut held = crate::input::lock_state(&STATE.held, "input.gameinput.held");
        held.insert_if_epoch(epoch, kind, device, r);
    }
    hr
}

/// A split-screen copy's current reading of `kind`: the latest one of its own device.
/// Walks `GetPreviousReading` (slot 6 on v0..v3) when another device's reading is newer.
fn own_current(
    h: &retour::GenericDetour<Current>,
    this: usize,
    kind: u32,
    device: usize,
    out: *mut usize,
    snap: &InputSnapshot,
) -> i32 {
    if device != 0 && all_own_known(snap) && identity(device).is_some_and(|id| !is_own_device(id)) {
        // SAFETY: Caller guarantees `out` is non-null.
        unsafe { *out = 0 };
        return NOT_FOUND;
    }
    // SAFETY: Forwards the caller's `GetCurrentReading` arguments to the real method.
    let hr = unsafe { h.call(this, kind, device, out) };
    // SAFETY: `out` is non-null and `GetCurrentReading` succeeded.
    if hr < 0 || unsafe { *out } == 0 {
        return hr;
    }
    // SAFETY: `out` is non-null and holds the returned reading pointer.
    let mut r = unsafe { *out };
    // SAFETY: Clears `out` until a matching reading is found.
    unsafe { *out = 0 };
    if own_reading(r, snap) {
        // SAFETY: Returns the matching reading via non-null `out`.
        unsafe { *out = r };
        return hr;
    }
    if !has_previous(this) || !(any_own_known() || any_own_pad_active(snap)) {
        release(r);
        return NOT_FOUND;
    }
    // IGameInput::GetPreviousReading (slot 6 on v0..v3): (this, reference, kind, device, out).
    // SAFETY: `has_previous(this)` verified vtable slot 6 is `GetPreviousReading`.
    let previous: Next = unsafe { std::mem::transmute(*(*(this as *const *const usize)).add(6)) };
    for _ in 0..WALK {
        let mut p = 0usize;
        // SAFETY: `this` and `r` are live COM pointers and `p` is a writable stack out-pointer.
        let found = unsafe { previous(this, r, kind, device, &mut p) } >= 0 && p != 0;
        release(r);
        if !found {
            return NOT_FOUND;
        }
        if own_reading(p, snap) {
            // SAFETY: Returns the matching reading via non-null `out`.
            unsafe { *out = p };
            return 0;
        }
        r = p;
    }
    release(r);
    NOT_FOUND
}

/// A split-screen copy's current KBM reading when pinned to a physical `device_key`:
/// walks `GetPreviousReading` (slot 6 on v0..v4) when another seat's KBM reading is newer.
fn own_kbm_current(
    h: &retour::GenericDetour<Current>,
    this: usize,
    kind: u32,
    device: usize,
    out: *mut usize,
    snap: &InputSnapshot,
) -> i32 {
    if device != 0 && !own_kbm_device(device, kind, snap) {
        // SAFETY: Caller guarantees `out` is non-null.
        unsafe { *out = 0 };
        return NOT_FOUND;
    }
    // SAFETY: Forwards the caller's `GetCurrentReading` arguments to the real method.
    let hr = unsafe { h.call(this, kind, device, out) };
    // SAFETY: `out` is non-null and `GetCurrentReading` succeeded.
    if hr < 0 || unsafe { *out } == 0 {
        return hr;
    }
    // SAFETY: `out` is non-null and holds the returned reading pointer.
    let mut r = unsafe { *out };
    // SAFETY: Clears `out` until a matching reading is found.
    unsafe { *out = 0 };
    if own_kbm_reading(r, kind, snap) {
        // SAFETY: Returns the matching reading via non-null `out`.
        unsafe { *out = r };
        return hr;
    }
    if !has_previous(this) {
        release(r);
        return NOT_FOUND;
    }
    // SAFETY: `has_previous(this)` verified vtable slot 6 is `GetPreviousReading`.
    let previous: Next = unsafe { std::mem::transmute(*(*(this as *const *const usize)).add(6)) };
    for _ in 0..WALK {
        let mut p = 0usize;
        // SAFETY: `this` and `r` are live COM pointers and `p` is a writable stack out-pointer.
        let found = unsafe { previous(this, r, kind, device, &mut p) } >= 0 && p != 0;
        release(r);
        if !found {
            return NOT_FOUND;
        }
        if own_kbm_reading(p, kind, snap) {
            // SAFETY: Returns the matching reading via non-null `out`.
            unsafe { *out = p };
            return 0;
        }
        r = p;
    }
    release(r);
    NOT_FOUND
}

pub(super) fn next_detours() -> [Next; 8] {
    per_slot!(Next, [0, 1, 2, 3, 4, 5, 6, 7], next, (this: usize, reference: usize, kind: u32, device: usize, out: *mut usize) -> i32)
}

fn next(i: usize, this: usize, reference: usize, kind: u32, device: usize, out: *mut usize) -> i32 {
    let Some(h) = DETOURS.next.hooks[i].get() else {
        return NOT_FOUND;
    };
    if out.is_null() {
        // SAFETY: Forwards the caller's `GetNextReading` arguments to the real method.
        return unsafe { h.call(this, reference, kind, device, out) };
    }
    if let Some(snap) = filtered(kind) {
        if device != 0
            && all_own_known(&snap)
            && identity(device).is_some_and(|id| !is_own_device(id))
        {
            // SAFETY: Checked `out` is non-null.
            unsafe { *out = 0 };
            return NOT_FOUND;
        }
        // The next reading of the copy's own device: the others' are stepped over.
        let mut at = reference;
        let mut taken = 0usize;
        for _ in 0..WALK {
            let mut r = 0usize;
            // SAFETY: Calls the real `GetNextReading` with valid stack out-pointer `r`.
            let hr = unsafe { h.call(this, at, kind, device, &mut r) };
            if taken != 0 {
                release(taken);
            }
            if hr < 0 || r == 0 {
                // SAFETY: Checked `out` is non-null.
                unsafe { *out = 0 };
                return if hr < 0 { hr } else { NOT_FOUND };
            }
            if own_reading(r, &snap) {
                // SAFETY: Checked `out` is non-null.
                unsafe { *out = r };
                return hr;
            }
            at = r;
            taken = r;
        }
        if taken != 0 {
            release(taken);
        }
        // SAFETY: Checked `out` is non-null.
        unsafe { *out = 0 };
        return NOT_FOUND;
    }
    if should_hold(kind) {
        // SAFETY: Checked `out` is non-null.
        unsafe { *out = 0 };
        return NOT_FOUND;
    }
    if let Some(snap) = filtered_kbm(kind) {
        if device != 0 && !own_kbm_device(device, kind, &snap) {
            // SAFETY: Checked `out` is non-null.
            unsafe { *out = 0 };
            return NOT_FOUND;
        }
        let mut at = reference;
        let mut taken = 0usize;
        for _ in 0..WALK {
            let mut r = 0usize;
            // SAFETY: Calls the real `GetNextReading` with valid stack out-pointer `r`.
            let hr = unsafe { h.call(this, at, kind, device, &mut r) };
            if taken != 0 {
                release(taken);
            }
            if hr < 0 || r == 0 {
                // SAFETY: Checked `out` is non-null.
                unsafe { *out = 0 };
                return if hr < 0 { hr } else { NOT_FOUND };
            }
            if own_kbm_reading(r, kind, &snap) {
                // SAFETY: Checked `out` is non-null.
                unsafe { *out = r };
                return hr;
            }
            at = r;
            taken = r;
        }
        if taken != 0 {
            release(taken);
        }
        // SAFETY: Checked `out` is non-null.
        unsafe { *out = 0 };
        return NOT_FOUND;
    }
    // SAFETY: Forwards the caller's `GetNextReading` arguments to the real method.
    let hr = unsafe { h.call(this, reference, kind, device, out) };
    // SAFETY: `out` is non-null and `GetNextReading` succeeded.
    if hr >= 0 && unsafe { *out } != 0 {
        // SAFETY: `out` is non-null and holds the returned reading pointer.
        note_reached(kind, unsafe { *out }, false);
    }
    hr
}

/// Whether a callback's reading of `kind` reaches the game.
fn passes(kind: u32, reading: usize) -> bool {
    if let Some(snap) = filtered(kind) {
        return reading != 0 && own_reading(reading, &snap);
    }
    if should_hold(kind) {
        return false;
    }
    if let Some(snap) = filtered_kbm(kind) {
        return reading != 0 && own_kbm_reading(reading, kind, &snap);
    }
    true
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn relay_v0(
        token: u64,
        relay: usize,
        reading: usize,
        overrun: bool,
    ) {
        // SAFETY: `relay` is the live `Box<Relay>` pointer registered via `relay_for`.
        let r = unsafe { &*(relay as *const Relay) };
        if !passes(r.kind, reading) {
            return;
        }
        note_reached(r.kind, reading, false);
        // SAFETY: `r.callback` is the game's original non-null `CallbackV0` pointer.
        let f: CallbackV0 = unsafe { std::mem::transmute(r.callback) };
        // SAFETY: Forwards the reading callback to the game's original callback.
        unsafe { f(token, r.context, reading, overrun) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn relay(token: u64, relay: usize, reading: usize) {
        // SAFETY: `relay` is the live `Box<Relay>` pointer registered via `relay_for`.
        let r = unsafe { &*(relay as *const Relay) };
        if !passes(r.kind, reading) {
            return;
        }
        note_reached(r.kind, reading, false);
        // SAFETY: `r.callback` is the game's original non-null `Callback` pointer.
        let f: Callback = unsafe { std::mem::transmute(r.callback) };
        // SAFETY: Forwards the reading callback to the game's original callback.
        unsafe { f(token, r.context, reading) }
    }
}
