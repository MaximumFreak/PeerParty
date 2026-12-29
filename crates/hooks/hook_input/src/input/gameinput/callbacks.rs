//! GameInput callback registration/unregistration, device callback replay, and background probe.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use peerparty_base::sync::{Condvar, traced::Mutex};

use super::super::{Policy, release};
use super::abi::{
    CONTROLLER_PROBE_KINDS, Callback, CallbackV0, DEVICE_CONNECTED, DEVICE_EVENT_CONNECTED,
    DEVICE_EVENT_DISCONNECTED, DeviceCallback, DeviceCallbackV4, KEYBOARD, MOUSE, NOT_FOUND,
    Register, RegisterDevice, RegisterDeviceV4, RegisterV0, StopCallback, Unregister, UnregisterV0,
    add_ref, identity,
};
use super::device::{
    all_own_known, controller_has_input, device_is_controller, gamepad_matches, gamepad_state,
    is_own_device, learn_own, note_seen_device, own_for_seat, own_kbm_device, own_pad, own_pad_at,
    pad_active, pad_to_gamepad_state,
};
use super::reading::{relay, relay_v0};
use super::rumble::{call_current, hook_rumble};
use super::state::{DETOURS, DeviceRelay, InFlight, Relay, STATE, held_kind, relay_for};
use crate::log;

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn device_relay(
        token: u64,
        relay_ptr: usize,
        device: usize,
        timestamp: u64,
        current_status: u32,
        previous_status: u32,
    ) {
        // SAFETY: `relay_ptr` is the live `Arc<DeviceRelay>` raw pointer passed to `RegisterDeviceCallback`.
        let r = unsafe { &*(relay_ptr as *const DeviceRelay) };
        let _guard = InFlight::enter(r);
        let _ = r.token.compare_exchange(0, token, Ordering::AcqRel, Ordering::Acquire);
        if r.stopped.load(Ordering::Acquire) {
            return;
        }
        // SAFETY: `r.callback` is the game's original non-null `DeviceCallback` pointer.
        let f: DeviceCallback = unsafe { std::mem::transmute(r.callback) };
        let Policy::Virtual(snap) = super::super::topology() else {
            // SAFETY: Forwards the device callback arguments to the game's original callback.
            unsafe { f(token, r.context, device, timestamp, current_status, previous_status) };
            return;
        };
        // Wildcard or KBM callbacks also see keyboards and mice: pass through only when
        // shared KBM (`device_key == 0`) or matching this seat's pinned physical KBM.
        if (r.kind == 0 || r.kind & (KEYBOARD | MOUSE) != 0) && device != 0 && !device_is_controller(device) {
            if own_kbm_device(device, r.kind, &snap) {
                // SAFETY: Forwards allowed KBM device callback to the game's original callback.
                unsafe { f(token, r.context, device, timestamp, current_status, previous_status) };
            }
            return;
        }
        if device == 0 {
            return;
        }
        super::super::first_use(
            &super::super::GLOBALS.api_usage.gameinput,
            "GameInput controllers (its own device's callbacks and readings only)",
        );
        hook_rumble(device);
        let Some(dev_id) = identity(device) else { return };
        note_seen_device(dev_id, device, timestamp, current_status);

        let connected = current_status & DEVICE_CONNECTED != 0;
        if is_own_device(dev_id) {
            if connected {
                r.record_announced(dev_id, device, current_status);
                // SAFETY: Forwards connected event for this copy's own controller.
                unsafe { f(token, r.context, device, timestamp, current_status, previous_status) };
            } else {
                let removed = r.take_announced(dev_id);
                // SAFETY: Forwards disconnected event for this copy's own controller.
                unsafe { f(token, r.context, device, timestamp, current_status, previous_status) };
                if let Some((dev_ref, _)) = removed {
                    release(dev_ref);
                }
            }
        } else if connected {
            let known = all_own_known(&snap);
            let why = if known {
                "isn't this copy's controller"
            } else {
                "waiting to learn this copy's controller"
            };
            log!("input: GameInput controller {dev_id:#x} held back from device callback ({why})");
            if !known {
                wake_probe();
            }
        } else if let Some((dev_ref, _)) = r.take_announced(dev_id) {
            // SAFETY: Forwards disconnect for a previously announced controller.
            unsafe { f(token, r.context, device, timestamp, current_status, previous_status) };
            release(dev_ref);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn device_relay_v4(
        token: u64,
        relay_ptr: usize,
        device_event: u32,
        device: usize,
    ) {
        // SAFETY: `relay_ptr` is the live `Arc<DeviceRelay>` raw pointer passed to `RegisterDeviceCallback` (v4).
        let r = unsafe { &*(relay_ptr as *const DeviceRelay) };
        let _guard = InFlight::enter(r);
        let _ = r.token.compare_exchange(0, token, Ordering::AcqRel, Ordering::Acquire);
        if r.stopped.load(Ordering::Acquire) {
            return;
        }
        // SAFETY: `r.callback` is the game's original non-null `DeviceCallbackV4` pointer.
        let f: DeviceCallbackV4 = unsafe { std::mem::transmute(r.callback) };
        let Policy::Virtual(snap) = super::super::topology() else {
            // SAFETY: Forwards the v4 device callback arguments to the game's original callback.
            unsafe { f(token, r.context, device_event, device) };
            return;
        };
        if (r.kind == 0 || r.kind & (KEYBOARD | MOUSE) != 0) && device != 0 && !device_is_controller(device) {
            if own_kbm_device(device, r.kind, &snap) {
                // SAFETY: Forwards allowed v4 KBM device callback to the game's original callback.
                unsafe { f(token, r.context, device_event, device) };
            }
            return;
        }
        if device == 0 {
            return;
        }
        super::super::first_use(
            &super::super::GLOBALS.api_usage.gameinput,
            "GameInput controllers (its own device's callbacks and readings only)",
        );
        hook_rumble(device);
        let Some(dev_id) = identity(device) else { return };
        match device_event {
            DEVICE_EVENT_CONNECTED => {
                note_seen_device(dev_id, device, 0, DEVICE_CONNECTED);
                if is_own_device(dev_id) {
                    r.record_announced(dev_id, device, DEVICE_CONNECTED);
                    // SAFETY: Forwards v4 connected event for this copy's own controller.
                    unsafe { f(token, r.context, device_event, device) };
                } else {
                    let known = all_own_known(&snap);
                    let why = if known {
                        "isn't this copy's controller"
                    } else {
                        "waiting to learn this copy's controller"
                    };
                    log!(
                        "input: GameInput v4 controller {dev_id:#x} held back from device callback ({why})"
                    );
                    if !known {
                        wake_probe();
                    }
                }
            }
            DEVICE_EVENT_DISCONNECTED => {
                note_seen_device(dev_id, device, 0, 0);
                if is_own_device(dev_id) {
                    let removed = r.take_announced(dev_id);
                    // SAFETY: Forwards v4 disconnected event for this copy's own controller.
                    unsafe { f(token, r.context, device_event, device) };
                    if let Some((dev_ref, _)) = removed {
                        release(dev_ref);
                    }
                } else if let Some((dev_ref, _)) = r.take_announced(dev_id) {
                    // SAFETY: Forwards v4 disconnect for a previously announced controller.
                    unsafe { f(token, r.context, device_event, device) };
                    release(dev_ref);
                }
            }
            _ => {
                // Property update events (keyboard layout, haptic info, XInput index):
                // forward only for this copy's own controller.
                if is_own_device(dev_id) {
                    // SAFETY: Forwards v4 property update event for this copy's own controller.
                    unsafe { f(token, r.context, device_event, device) };
                }
            }
        }
    }
}

/// Replays connected/disconnected notifications for all active device callbacks once
/// `own_id` is learnt (or after a seat swap).
pub(super) fn replay_device_callbacks(own_id: usize) {
    let own_seen = {
        let seen = STATE.seen_devices.lock();
        seen.iter().find(|s| s.id == own_id).map(|s| {
            // SAFETY: `s.device` is retained inside `STATE.seen_devices` while the lock is held.
            unsafe { add_ref(s.device) };
            (s.device, s.timestamp, s.status)
        })
    };
    let relays: Vec<Arc<DeviceRelay>> = STATE
        .device_relays
        .lock()
        .iter()
        .map(|(_, a)| a.clone())
        .collect();
    for r in relays {
        if r.stopped.load(Ordering::Acquire) || !held_kind(r.kind) {
            continue;
        }
        let _guard = InFlight::enter(&r);
        if r.stopped.load(Ordering::Acquire) {
            continue;
        }
        let token = r.token.load(Ordering::Acquire);
        if token == 0 {
            continue;
        }
        // Disconnect any previously announced controller that is no longer this copy's own.
        let stale: Vec<(usize, usize, u32)> = {
            let mut ann = r.announced.lock();
            let mut out = Vec::new();
            let mut k = 0;
            while let Some(&(id, _, _)) = ann.get(k) {
                if id != own_id && !is_own_device(id) {
                    out.push(ann.swap_remove(k));
                } else {
                    k += 1;
                }
            }
            out
        };
        for (old_id, old_dev, old_status) in stale {
            if r.is_v4 {
                // SAFETY: `r.is_v4` guarantees `r.callback` has the `DeviceCallbackV4` signature.
                let f: DeviceCallbackV4 = unsafe { std::mem::transmute(r.callback) };
                log!(
                    "input: GameInput v4 controller {old_id:#x} disconnected from device callback (seat switched to {own_id:#x})"
                );
                // SAFETY: `old_dev` is still AddRef'd until `release(old_dev)` below.
                unsafe { f(token, r.context, DEVICE_EVENT_DISCONNECTED, old_dev) };
            } else if r.status_filter & DEVICE_CONNECTED != 0 {
                // SAFETY: `!r.is_v4` guarantees `r.callback` has the `DeviceCallback` signature.
                let f: DeviceCallback = unsafe { std::mem::transmute(r.callback) };
                log!(
                    "input: GameInput controller {old_id:#x} disconnected from device callback (seat switched to {own_id:#x})"
                );
                // SAFETY: `old_dev` is still AddRef'd until `release(old_dev)` below.
                unsafe {
                    f(
                        token,
                        r.context,
                        old_dev,
                        0,
                        old_status & !DEVICE_CONNECTED,
                        old_status,
                    );
                }
            }
            release(old_dev);
        }
        // Announce this copy's own controller if it is connected and not yet announced.
        if let Some((own_dev, ts, status)) = own_seen
            && !r.stopped.load(Ordering::Acquire)
            && r.record_announced(own_id, own_dev, status)
        {
            log!(
                "input: GameInput controller {own_id:#x} announced to device callback (token {token:#x})"
            );
            if r.is_v4 {
                // SAFETY: `r.is_v4` guarantees `r.callback` has the `DeviceCallbackV4` signature.
                let f: DeviceCallbackV4 = unsafe { std::mem::transmute(r.callback) };
                // SAFETY: `own_dev` is AddRef'd for this function and inside `r.announced`.
                unsafe { f(token, r.context, DEVICE_EVENT_CONNECTED, own_dev) };
            } else {
                // SAFETY: `!r.is_v4` guarantees `r.callback` has the `DeviceCallback` signature.
                let f: DeviceCallback = unsafe { std::mem::transmute(r.callback) };
                // SAFETY: `own_dev` is AddRef'd for this function and inside `r.announced`.
                unsafe {
                    f(
                        token,
                        r.context,
                        own_dev,
                        ts,
                        status,
                        status & !DEVICE_CONNECTED,
                    );
                }
            }
        }
    }
    if let Some((own_dev, _, _)) = own_seen {
        release(own_dev);
    }
}

pub(super) fn wake_probe() {
    if !STATE.probe.started.swap(true, Ordering::AcqRel)
        && let Err(err) = std::thread::Builder::new()
            .name("peerparty-gi-probe".into())
            .spawn(probe_loop)
    {
        STATE.probe.started.store(false, Ordering::Release);
        crate::log!("gameinput: failed to spawn peerparty-gi-probe thread: {err}");
    }
    STATE.probe.notify();
}

/// Probes held controller devices while any assigned port is unknown so games that only
/// poll devices announced via `RegisterDeviceCallback` still learn this copy's controllers
/// as soon as a player presses a button or moves a stick/trigger.
fn probe_loop() {
    loop {
        let seq = STATE.probe.seq();
        let snap = match super::super::topology() {
            Policy::Virtual(s) => Some(s),
            _ => None,
        };
        let should_poll = snap.as_ref().is_some_and(|s| !all_own_known(s))
            && !STATE.device_relays.lock().is_empty()
            && !STATE.seen_devices.lock().is_empty();
        if !should_poll {
            STATE.probe.wait_if_unchanged(seq);
            continue;
        }
        if let Some(snap) = snap {
            let count = snap.effective_pad_count();
            let stamp = super::super::seat_stamp();
            let mut wanted = Vec::new();
            if own_for_seat().is_none() && snap.pad.connected {
                let want = pad_to_gamepad_state(&own_pad(&snap));
                if pad_active(&want) {
                    wanted.push((0usize, want));
                }
            }
            if count > 1 {
                let learned_ports = crate::input::lock_state(&STATE.own, "input.gameinput.own")
                    .learned_extra_ports_for_seat(stamp);
                for port in 1..count {
                    if learned_ports.contains(&port) {
                        continue;
                    }
                    if snap.pad_at(port).is_some_and(|p| p.connected) {
                        let want = pad_to_gamepad_state(&own_pad_at(&snap, port));
                        if pad_active(&want) {
                            wanted.push((port, want));
                        }
                    }
                }
            }
            if !wanted.is_empty() {
                let relay = STATE
                    .device_relays
                    .lock()
                    .iter()
                    .find(|(_, a)| !a.stopped.load(Ordering::Acquire) && a.gi != 0)
                    .map(|(_, a)| a.clone());
                if let Some(r) = relay {
                    let _guard = InFlight::enter(&r);
                    if !r.stopped.load(Ordering::Acquire) {
                        let devs: Vec<(usize, usize)> = {
                            let seen = STATE.seen_devices.lock();
                            seen.iter()
                                .filter(|s| !is_own_device(s.id))
                                .map(|s| {
                                    // SAFETY: `s.device` is live while held inside `STATE.seen_devices`.
                                    unsafe { add_ref(s.device) };
                                    (s.id, s.device)
                                })
                                .collect()
                        };
                        let mut learned = Vec::new();
                        let mut non_gamepad_candidates = Vec::new();
                        // Pass 1: exact gamepad state matches across all held devices so
                        // an idle or latched non-gamepad never steals a seat from a real
                        // gamepad match.
                        for &(dev_id, dev_ptr) in &devs {
                            let mut reading = 0usize;
                            if call_current(r.gi, CONTROLLER_PROBE_KINDS, dev_ptr, &mut reading)
                                >= 0
                                && reading != 0
                            {
                                let got = gamepad_state(reading);
                                let non_gamepad = got.is_none() && controller_has_input(reading);
                                release(reading);
                                if let Some(got) = got {
                                    if let Some(idx) =
                                        wanted.iter().position(|(_, w)| gamepad_matches(w, &got))
                                    {
                                        let (port, want) = wanted.swap_remove(idx);
                                        learned.push((port, dev_id, want.buttons != 0));
                                        if wanted.is_empty() {
                                            break;
                                        }
                                    }
                                } else if non_gamepad {
                                    non_gamepad_candidates.push(dev_id);
                                }
                            }
                        }
                        // Pass 2: assign any remaining unmatched wanted ports to active
                        // non-gamepad controllers (wheels, flight sticks, generic HID).
                        for dev_id in non_gamepad_candidates {
                            if wanted.is_empty() {
                                break;
                            }
                            let (port, want) = wanted.swap_remove(0);
                            learned.push((port, dev_id, want.buttons != 0));
                        }
                        for (_, dev_ptr) in devs {
                            release(dev_ptr);
                        }
                        drop(_guard);
                        if !learned.is_empty() {
                            for (port, dev_id, had_buttons) in learned {
                                if port == 0 {
                                    let how = if had_buttons {
                                        "its buttons matched a held device"
                                    } else {
                                        "its stick or trigger matched a held device"
                                    };
                                    learn_own(dev_id, how);
                                } else if super::super::seat_stamp() == stamp {
                                    let added = {
                                        let mut own = crate::input::lock_state(
                                            &STATE.own,
                                            "input.gameinput.own",
                                        );
                                        own.sync_extra_stamp(stamp);
                                        if !own
                                            .extra
                                            .iter()
                                            .any(|(p, d, _)| *p == port || *d == dev_id)
                                        {
                                            own.extra.push((port, dev_id, 0));
                                            true
                                        } else {
                                            false
                                        }
                                    };
                                    if added {
                                        log!(
                                            "input: GameInput device {dev_id:#x} is this copy's controller port {port} (probed held device)"
                                        );
                                        replay_device_callbacks(dev_id);
                                    }
                                }
                            }
                            continue;
                        }
                    }
                }
            }
        }
        let g = STATE.probe.seq.lock();
        drop(g.wait_timeout(&STATE.probe.cv, std::time::Duration::from_millis(25)));
    }
}

/// A callback registered through a relay: kept by its token, freed when it's
/// unregistered (`unregister`).
fn register_reading(
    kind: u32,
    callback: usize,
    context: usize,
    token: *mut u64,
    label: &str,
    passthrough: impl FnOnce() -> i32,
    with_relay: impl FnOnce(usize) -> i32,
) -> i32 {
    if callback == 0 || token.is_null() {
        return passthrough();
    }
    let r = {
        let mut relays = STATE.relays.lock();
        if relays.len() >= 256 {
            drop(relays);
            return passthrough();
        }
        let r = relay_for(callback, context, kind);
        relays.push((0, r));
        r
    };
    let hr = with_relay(r);
    if hr < 0 {
        {
            let mut relays = STATE.relays.lock();
            if let Some(k) = relays.iter().position(|(_, p)| *p == r) {
                relays.swap_remove(k);
            }
        }
        // SAFETY: Registration failed, so GameInput never retained `r` created by `relay_for`.
        drop(unsafe { Box::from_raw(r as *mut Relay) });
    } else {
        // SAFETY: Checked `token` is non-null above and the registration call succeeded.
        let t = unsafe { *token };
        {
            let mut relays = STATE.relays.lock();
            if let Some(entry) = relays.iter_mut().find(|(_, p)| *p == r) {
                entry.0 = t;
            }
        }
        log!("input: GameInput reading callback ({label}kinds {kind:#x}) gated");
    }
    hr
}

pub(super) fn register_v0_detours() -> [RegisterV0; 2] {
    per_slot!(RegisterV0, [0, 1], register_v0,
        (this: usize, device: usize, kind: u32, threshold: f32, context: usize, callback: usize, token: *mut u64) -> i32)
}

#[expect(
    clippy::too_many_arguments,
    reason = "matches GameInput v0 RegisterReadingCallback COM ABI plus slot index"
)]
fn register_v0(
    i: usize,
    this: usize,
    device: usize,
    kind: u32,
    threshold: f32,
    context: usize,
    callback: usize,
    token: *mut u64,
) -> i32 {
    let Some(h) = DETOURS.register_v0.hooks.get(i).and_then(|s| s.get()) else {
        return NOT_FOUND;
    };
    register_reading(
        kind,
        callback,
        context,
        token,
        "v0, ",
        // SAFETY: Forwards the caller's original `RegisterReadingCallback` (v0) arguments.
        || unsafe { h.call(this, device, kind, threshold, context, callback, token) },
        // SAFETY: Substitutes our `relay_v0` trampoline and `Relay` box pointer as context.
        |r| unsafe {
            h.call(
                this,
                device,
                kind,
                threshold,
                r,
                relay_v0 as CallbackV0 as usize,
                token,
            )
        },
    )
}

pub(super) fn register_detours() -> [Register; 8] {
    per_slot!(Register, [0, 1, 2, 3, 4, 5, 6, 7], register,
        (this: usize, device: usize, kind: u32, context: usize, callback: usize, token: *mut u64) -> i32)
}

fn register(
    i: usize,
    this: usize,
    device: usize,
    kind: u32,
    context: usize,
    callback: usize,
    token: *mut u64,
) -> i32 {
    let Some(h) = DETOURS.register.hooks.get(i).and_then(|s| s.get()) else {
        return NOT_FOUND;
    };
    register_reading(
        kind,
        callback,
        context,
        token,
        "",
        // SAFETY: Forwards the caller's original `RegisterReadingCallback` arguments.
        || unsafe { h.call(this, device, kind, context, callback, token) },
        // SAFETY: Substitutes our `relay` trampoline and `Relay` box pointer as context.
        |r| unsafe { h.call(this, device, kind, r, relay as Callback as usize, token) },
    )
}

pub(super) fn register_device_detours() -> [RegisterDevice; 8] {
    per_slot!(RegisterDevice, [0, 1, 2, 3, 4, 5, 6, 7], register_device,
        (this: usize, device: usize, kind: u32, status_filter: u32, enum_kind: u32, context: usize, callback: usize, token: *mut u64) -> i32)
}

struct DeviceCallbackReg {
    this: usize,
    kind: u32,
    status_filter: u32,
    is_v4: bool,
    callback: usize,
    context: usize,
    token: *mut u64,
}

fn register_device_common(
    reg: DeviceCallbackReg,
    passthrough: impl FnOnce() -> i32,
    with_relay: impl FnOnce(usize) -> i32,
) -> i32 {
    let DeviceCallbackReg {
        this,
        kind,
        status_filter,
        is_v4,
        callback,
        context,
        token,
    } = reg;
    if callback == 0 || STATE.device_relays.lock().len() >= 256 {
        return passthrough();
    }
    if this != 0 {
        // SAFETY: `this` is a live `IGameInput` pointer retained by `DeviceRelay` until drop.
        unsafe { add_ref(this) };
    }
    let arc = Arc::new(DeviceRelay {
        gi: this,
        callback,
        context,
        kind,
        status_filter,
        is_v4,
        token: AtomicU64::new(0),
        stopped: AtomicBool::new(false),
        in_flight: Mutex::new("input.gameinput.in_flight", Vec::new()),
        in_flight_cv: Condvar::new(),
        announced: Mutex::new("input.gameinput.announced", Vec::new()),
    });
    let raw = Arc::into_raw(arc.clone()) as usize;
    {
        let mut relays = STATE.device_relays.lock();
        if relays.len() >= 256 {
            drop(relays);
            // SAFETY: `raw` was never exposed to GameInput; drop it and `arc` (which releases `this`).
            drop(unsafe { Arc::from_raw(raw as *const DeviceRelay) });
            drop(arc);
            return passthrough();
        }
        relays.push((raw, arc.clone()));
    }
    let hr = with_relay(raw);
    if hr < 0 {
        arc.stopped.store(true, Ordering::Release);
        {
            let mut relays = STATE.device_relays.lock();
            if let Some(k) = relays.iter().position(|(p, _)| *p == raw) {
                relays.swap_remove(k);
            }
        }
        arc.wait_idle();
        // SAFETY: `raw` came from `Arc::into_raw` above and registration failed after `wait_idle`.
        drop(unsafe { Arc::from_raw(raw as *const DeviceRelay) });
    } else {
        if !token.is_null() {
            // SAFETY: Checked `token` is non-null and the registration call succeeded.
            let t = unsafe { *token };
            if t != 0 {
                arc.token.store(t, Ordering::Release);
            }
        }
        if held_kind(kind) {
            let mut replayed = false;
            if let Some(dev) = own_for_seat() {
                replay_device_callbacks(dev);
                replayed = true;
            }
            let extra_devs = {
                let stamp = super::super::seat_stamp();
                crate::input::lock_state(&STATE.own, "input.gameinput.own")
                    .extra_devices_for_seat(stamp)
            };
            for dev in extra_devs {
                replay_device_callbacks(dev);
                replayed = true;
            }
            if !replayed && !STATE.seen_devices.lock().is_empty() {
                wake_probe();
            }
        }
        if is_v4 {
            log!("input: GameInput v4 device callback (kinds {kind:#x}) gated");
        } else {
            log!(
                "input: GameInput device callback (kinds {kind:#x}, status {status_filter:#x}) gated"
            );
        }
    }
    hr
}

#[expect(
    clippy::too_many_arguments,
    reason = "matches GameInput RegisterDeviceCallback COM ABI plus slot index"
)]
fn register_device(
    i: usize,
    this: usize,
    device: usize,
    kind: u32,
    status_filter: u32,
    enum_kind: u32,
    context: usize,
    callback: usize,
    token: *mut u64,
) -> i32 {
    let Some(h) = DETOURS.register_device.hooks.get(i).and_then(|s| s.get()) else {
        return NOT_FOUND;
    };
    register_device_common(
        DeviceCallbackReg {
            this,
            kind,
            status_filter,
            is_v4: false,
            callback,
            context,
            token,
        },
        // SAFETY: Forwards the caller's original `RegisterDeviceCallback` arguments.
        || unsafe {
            h.call(
                this,
                device,
                kind,
                status_filter,
                enum_kind,
                context,
                callback,
                token,
            )
        },
        // SAFETY: Substitutes our `device_relay` trampoline and `DeviceRelay` Arc pointer as context.
        |raw| unsafe {
            h.call(
                this,
                device,
                kind,
                status_filter,
                enum_kind,
                raw,
                device_relay as DeviceCallback as usize,
                token,
            )
        },
    )
}

pub(super) fn register_device_v4_detours() -> [RegisterDeviceV4; 4] {
    per_slot!(RegisterDeviceV4, [0, 1, 2, 3], register_device_v4,
        (this: usize, device: usize, kind: u32, context: usize, callback: usize, token: *mut u64) -> i32)
}

fn register_device_v4(
    i: usize,
    this: usize,
    device: usize,
    kind: u32,
    context: usize,
    callback: usize,
    token: *mut u64,
) -> i32 {
    let Some(h) = DETOURS
        .register_device_v4
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
        return NOT_FOUND;
    };
    register_device_common(
        DeviceCallbackReg {
            this,
            kind,
            status_filter: DEVICE_CONNECTED,
            is_v4: true,
            callback,
            context,
            token,
        },
        // SAFETY: Forwards the caller's original `RegisterDeviceCallback` (v4) arguments.
        || unsafe { h.call(this, device, kind, context, callback, token) },
        // SAFETY: Substitutes our `device_relay_v4` trampoline and `DeviceRelay` Arc pointer as context.
        |raw| unsafe {
            h.call(
                this,
                device,
                kind,
                raw,
                device_relay_v4 as DeviceCallbackV4 as usize,
                token,
            )
        },
    )
}

pub(super) fn stop_callback_detours() -> [StopCallback; 8] {
    per_slot!(StopCallback, [0, 1, 2, 3, 4, 5, 6, 7], stop_callback, (this: usize, token: u64) -> ())
}

fn stop_device_relay(token: u64) {
    if token == 0 {
        return;
    }
    let relays = STATE.device_relays.lock();
    for (_, arc) in relays.iter() {
        if arc.token.load(Ordering::Acquire) == token {
            arc.stopped.store(true, Ordering::Release);
        }
    }
}

fn stop_callback(i: usize, this: usize, token: u64) {
    stop_device_relay(token);
    if let Some(h) = DETOURS.stop_callback.hooks.get(i).and_then(|s| s.get()) {
        // SAFETY: Forwards `StopCallback` to the real method.
        unsafe { h.call(this, token) };
    }
}

fn unregister_common(token: u64, call: impl FnOnce() -> bool) -> bool {
    stop_device_relay(token);
    let gone = call();
    unregistered(token, gone);
    gone
}

pub(super) fn unregister_v0_detours() -> [UnregisterV0; 2] {
    per_slot!(UnregisterV0, [0, 1], unregister_v0, (this: usize, token: u64, timeout: u64) -> bool)
}

fn unregister_v0(i: usize, this: usize, token: u64, timeout: u64) -> bool {
    let Some(h) = DETOURS.unregister_v0.hooks.get(i).and_then(|s| s.get()) else {
        return false;
    };
    // SAFETY: Forwards `UnregisterCallback` (v0) to the real method.
    unregister_common(token, || unsafe { h.call(this, token, timeout) })
}

pub(super) fn unregister_detours() -> [Unregister; 8] {
    per_slot!(Unregister, [0, 1, 2, 3, 4, 5, 6, 7], unregister, (this: usize, token: u64) -> bool)
}

fn unregister(i: usize, this: usize, token: u64) -> bool {
    let Some(h) = DETOURS.unregister.hooks.get(i).and_then(|s| s.get()) else {
        return false;
    };
    // SAFETY: Forwards `UnregisterCallback` to the real method.
    unregister_common(token, || unsafe { h.call(this, token) })
}

/// A callback unregistered: once GameInput says it's gone (no call of it is running),
/// its relay is freed. A system-button or other callback's token isn't ours, and isn't found.
pub(super) fn unregistered(token: u64, gone: bool) {
    if !gone || token == 0 {
        return;
    }
    let relay = {
        let mut relays = STATE.relays.lock();
        relays
            .iter()
            .position(|(t, _)| *t == token)
            .map(|k| relays.swap_remove(k).1)
    };
    if let Some(r) = relay {
        // SAFETY: `r` came from `relay_for` and GameInput confirmed the callback is unregistered.
        drop(unsafe { Box::from_raw(r as *mut Relay) });
    }
    let dev_relay = {
        let mut relays = STATE.device_relays.lock();
        relays
            .iter()
            .position(|(_, a)| a.token.load(Ordering::Acquire) == token)
            .map(|k| relays.swap_remove(k))
    };
    if let Some((raw, arc)) = dev_relay {
        arc.stopped.store(true, Ordering::Release);
        arc.wait_idle();
        // SAFETY: `raw` came from `Arc::into_raw` and `wait_idle` completed after unregister.
        drop(unsafe { Arc::from_raw(raw as *const DeviceRelay) });
        drop(arc);
    }
}
