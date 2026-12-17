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
        return unsafe { h.call(this, kind, device, out) };
    }
    if let Some(snap) = filtered(kind) {
        return own_current(h, this, kind, device, out, &snap);
    }
    if !should_hold(kind) {
        if let Some(snap) = filtered_kbm(kind) {
            return own_kbm_current(h, this, kind, device, out, &snap);
        }
        let hr = unsafe { h.call(this, kind, device, out) };
        if hr >= 0 && unsafe { *out } != 0 {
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
            unsafe { add_ref(r) };
            unsafe { *out = r };
            return 0;
        }
        held.epoch
    };
    let hr = unsafe { h.call(this, kind, device, out) };
    if hr >= 0 && unsafe { *out } != 0 && should_hold(kind) {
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
        unsafe { *out = 0 };
        return NOT_FOUND;
    }
    let hr = unsafe { h.call(this, kind, device, out) };
    if hr < 0 || unsafe { *out } == 0 {
        return hr;
    }
    let mut r = unsafe { *out };
    unsafe { *out = 0 };
    if own_reading(r, snap) {
        unsafe { *out = r };
        return hr;
    }
    if !has_previous(this) || !(any_own_known() || any_own_pad_active(snap)) {
        release(r);
        return NOT_FOUND;
    }
    // IGameInput::GetPreviousReading (slot 6 on v0..v3): (this, reference, kind, device, out).
    let previous: Next = unsafe { std::mem::transmute(*(*(this as *const *const usize)).add(6)) };
    for _ in 0..WALK {
        let mut p = 0usize;
        let found = unsafe { previous(this, r, kind, device, &mut p) } >= 0 && p != 0;
        release(r);
        if !found {
            return NOT_FOUND;
        }
        if own_reading(p, snap) {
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
        unsafe { *out = 0 };
        return NOT_FOUND;
    }
    let hr = unsafe { h.call(this, kind, device, out) };
    if hr < 0 || unsafe { *out } == 0 {
        return hr;
    }
    let mut r = unsafe { *out };
    unsafe { *out = 0 };
    if own_kbm_reading(r, kind, snap) {
        unsafe { *out = r };
        return hr;
    }
    if !has_previous(this) {
        release(r);
        return NOT_FOUND;
    }
    let previous: Next = unsafe { std::mem::transmute(*(*(this as *const *const usize)).add(6)) };
    for _ in 0..WALK {
        let mut p = 0usize;
        let found = unsafe { previous(this, r, kind, device, &mut p) } >= 0 && p != 0;
        release(r);
        if !found {
            return NOT_FOUND;
        }
        if own_kbm_reading(p, kind, snap) {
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
        return unsafe { h.call(this, reference, kind, device, out) };
    }
    if let Some(snap) = filtered(kind) {
        if device != 0
            && all_own_known(&snap)
            && identity(device).is_some_and(|id| !is_own_device(id))
        {
            unsafe { *out = 0 };
            return NOT_FOUND;
        }
        // The next reading of the copy's own device: the others' are stepped over.
        let mut at = reference;
        let mut taken = 0usize;
        for _ in 0..WALK {
            let mut r = 0usize;
            let hr = unsafe { h.call(this, at, kind, device, &mut r) };
            if taken != 0 {
                release(taken);
            }
            if hr < 0 || r == 0 {
                unsafe { *out = 0 };
                return if hr < 0 { hr } else { NOT_FOUND };
            }
            if own_reading(r, &snap) {
                unsafe { *out = r };
                return hr;
            }
            at = r;
            taken = r;
        }
        if taken != 0 {
            release(taken);
        }
        unsafe { *out = 0 };
        return NOT_FOUND;
    }
    if should_hold(kind) {
        unsafe { *out = 0 };
        return NOT_FOUND;
    }
    if let Some(snap) = filtered_kbm(kind) {
        if device != 0 && !own_kbm_device(device, kind, &snap) {
            unsafe { *out = 0 };
            return NOT_FOUND;
        }
        let mut at = reference;
        let mut taken = 0usize;
        for _ in 0..WALK {
            let mut r = 0usize;
            let hr = unsafe { h.call(this, at, kind, device, &mut r) };
            if taken != 0 {
                release(taken);
            }
            if hr < 0 || r == 0 {
                unsafe { *out = 0 };
                return if hr < 0 { hr } else { NOT_FOUND };
            }
            if own_kbm_reading(r, kind, &snap) {
                unsafe { *out = r };
                return hr;
            }
            at = r;
            taken = r;
        }
        if taken != 0 {
            release(taken);
        }
        unsafe { *out = 0 };
        return NOT_FOUND;
    }
    let hr = unsafe { h.call(this, reference, kind, device, out) };
    if hr >= 0 && unsafe { *out } != 0 {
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
        let r = unsafe { &*(relay as *const Relay) };
        if !passes(r.kind, reading) {
            return;
        }
        note_reached(r.kind, reading, false);
        let f: CallbackV0 = unsafe { std::mem::transmute(r.callback) };
        unsafe { f(token, r.context, reading, overrun) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn relay(token: u64, relay: usize, reading: usize) {
        let r = unsafe { &*(relay as *const Relay) };
        if !passes(r.kind, reading) {
            return;
        }
        note_reached(r.kind, reading, false);
        let f: Callback = unsafe { std::mem::transmute(r.callback) };
        unsafe { f(token, r.context, reading) }
    }
}
