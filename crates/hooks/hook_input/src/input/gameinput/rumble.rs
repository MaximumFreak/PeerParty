//! GameInput `SetRumbleState` gating and unhooked `GetCurrentReading` call helper.

use std::sync::atomic::Ordering;

use super::super::{Policy, arm, release};
use super::abi::{Current, IID_DEVICE_V0, IID_DEVICE_V4, Rumble, identity, query};
use super::state::{DETOURS, STATE};
use crate::log;

/// Calls the real `IGameInput::GetCurrentReading` on `gi` (bypassing our detour).
pub(super) fn call_current(gi: usize, kind: u32, device: usize, out: &mut usize) -> i32 {
    // SAFETY: `gi` is a live `IGameInput` pointer with `GetCurrentReading` at vtable slot 4.
    let addr = unsafe { *(*(gi as *const *const usize)).add(4) };
    let i = DETOURS.current.addrs.lock().iter().position(|a| *a == addr);
    match i.and_then(|i| DETOURS.current.hooks.get(i).and_then(|s| s.get())) {
        // SAFETY: Calls the real `GetCurrentReading` trampoline with valid stack out-pointer.
        Some(h) => unsafe { h.call(gi, kind, device, out) },
        // SAFETY: Slot 4 of `IGameInput` matches `Current`.
        None => unsafe { std::mem::transmute::<usize, Current>(addr)(gi, kind, device, out) },
    }
}

/// Hooks `SetRumbleState` on both v0 (slot 10) and v4 (slot 47) when supported by `dev`
/// (`arm` deduplicates identical addresses).
pub(super) fn hook_rumble(dev: usize) {
    if DETOURS.rumble_tried.load(Ordering::Relaxed) {
        return;
    }
    let mut targets = [0usize; 2];
    let mut count = 0usize;
    // SAFETY: Queries `dev` for `IGameInputDevice` v0.
    if let Some(d) = unsafe { query(dev, &IID_DEVICE_V0) } {
        if let Some(slot) = targets.get_mut(count) {
            // SAFETY: Slot 10 on v0 `IGameInputDevice` is `SetRumbleState`.
            *slot = unsafe { *(*(d as *const *const usize)).add(10) };
            count += 1;
        }
        // SAFETY: `d` is a live `IGameInputDevice` returned by `query`.
        unsafe { release(d) };
    }
    // SAFETY: Queries `dev` for `IGameInputDevice` v4.
    if let Some(d) = unsafe { query(dev, &IID_DEVICE_V4) } {
        if let Some(slot) = targets.get_mut(count) {
            // SAFETY: Slot 47 on v4 `IGameInputDevice` is `SetRumbleState`.
            *slot = unsafe { *(*(d as *const *const usize)).add(47) };
            count += 1;
        }
        // SAFETY: `d` is a live `IGameInputDevice` v4 returned by `query`.
        unsafe { release(d) };
    }
    if count == 0 {
        return;
    }
    if !DETOURS.rumble_tried.swap(true, Ordering::Relaxed) {
        let mut armed = 0;
        for &at in targets.iter().take(count) {
            if at != 0 {
                armed += arm(
                    &DETOURS.rumble,
                    at,
                    per_slot!(Rumble, [0, 1], rumble, (this: usize, params: *const u8) -> ()),
                    "IGameInputDevice::SetRumbleState",
                );
            }
        }
        if armed > 0 {
            log!(
                "input: GameInput rumble hooked (in split screen it reaches this copy's own controller alone)"
            );
        }
    }
}

/// Effective `GameInputRumbleParams` pointer: `NULL` stops all motors while `BlockAll`
/// (overlay open).
pub(in crate::input) fn effective_rumble_params(params: *const u8, blocked: bool) -> *const u8 {
    if blocked { std::ptr::null() } else { params }
}

/// Rumble in split screen: another player's device keeps still.
fn rumble(i: usize, this: usize, params: *const u8) {
    let Some(h) = DETOURS.rumble.hooks.get(i).and_then(|s| s.get()) else {
        return;
    };
    if matches!(super::super::topology(), Policy::Virtual(_)) {
        let stamp = super::super::seat_stamp();
        let own = identity(this).is_some_and(|id| {
            crate::input::lock_state(&STATE.own, "input.gameinput.own").is_own(stamp, id)
        });
        if !own {
            crate::log_throttled!(1, |_| {
                log!(
                    "input: GameInput rumble on a device that isn't this copy's own controller: held back"
                );
            });
            return;
        }
    }
    let effective = effective_rumble_params(params, super::super::policy() == Policy::BlockAll);
    // SAFETY: Forwards `SetRumbleState` with either the original params pointer or null to stop motors.
    unsafe { h.call(this, effective) }
}
