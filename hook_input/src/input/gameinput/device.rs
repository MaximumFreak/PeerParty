//! GameInput device inspection, ownership learning, and self-correction.

use peerparty_protocol::input_shm::{InputSnapshot, VirtualPad};

use super::super::release;
use super::abi::{
    DEVICE_CONNECTED, GamepadState, IID_DEVICE_V0, IID_READING_V0, add_ref, identity, query,
};
use super::callbacks;
use super::held_kind;
use super::hooks::hook_rumble;
use super::state::{STATE, SeenDevice};
use crate::log;

/// Consecutive mismatched readings before a learnt GameInput device is forgotten and
/// re-learnt (guards against two players pressing the same button at the same moment).
pub(super) const OWN_DISAGREES: u32 = 15;

const ANALOG_LEARN_THRESHOLD: f32 = 0.5;
const ANALOG_MATCH_TOL: f32 = 0.15;

/// A reading's device's identity (its IUnknown), through the v0 reading interface
/// (`GetDevice`, slot 6). None when the reading doesn't answer it.
pub(super) fn device_of(reading: usize) -> Option<usize> {
    let r = unsafe { query(reading, &IID_READING_V0) }?;
    let get: unsafe extern "system" fn(usize, *mut usize) =
        unsafe { std::mem::transmute(*(*(r as *const *const usize)).add(6)) };
    let mut dev = 0usize;
    unsafe { get(r, &mut dev) };
    release(r);
    if dev == 0 {
        return None;
    }
    let id = identity(dev);
    hook_rumble(dev);
    release(dev);
    id
}

/// Whether `device` supports controller input (as opposed to keyboard/mouse only).
/// Reads `IGameInputDevice::GetDeviceInfo` (slot 3 of `IID_DEVICE_V0`, where
/// `supportedInput` is a `u32` at byte offset 104 on both x86 and x64). Defaults to
/// `true` if unknown so a controller is never leaked as keyboard/mouse.
pub(super) fn device_is_controller(device: usize) -> bool {
    let Some(d) = (unsafe { query(device, &IID_DEVICE_V0) }) else {
        return true;
    };
    let get_info: unsafe extern "system" fn(usize) -> *const u8 =
        unsafe { std::mem::transmute(*(*(d as *const *const usize)).add(3)) };
    let info = unsafe { get_info(d) };
    let supported = if !info.is_null() {
        let info_size = unsafe { *(info as *const u16) };
        (info_size >= 108).then(|| unsafe { *(info.add(104) as *const u32) })
    } else {
        None
    };
    release(d);
    supported.is_none_or(held_kind)
}

/// A reading's gamepad state (`GetGamepadState`, slot 22 of the v0 reading); None for a
/// reading that isn't a gamepad's.
pub(super) fn gamepad_state(reading: usize) -> Option<GamepadState> {
    let r = unsafe { query(reading, &IID_READING_V0) }?;
    let get: unsafe extern "system" fn(usize, *mut GamepadState) -> bool =
        unsafe { std::mem::transmute(*(*(r as *const *const usize)).add(22)) };
    let mut s = GamepadState::default();
    let ok = unsafe { get(r, &mut s) };
    release(r);
    ok.then_some(s)
}

pub(super) fn own_pad_at(snap: &InputSnapshot, port: usize) -> VirtualPad {
    super::super::own_pad_at(snap, port).unwrap_or_default()
}

pub(super) fn own_pad(snap: &InputSnapshot) -> VirtualPad {
    own_pad_at(snap, 0)
}

pub(super) fn pad_to_gamepad_state(pad: &VirtualPad) -> GamepadState {
    GamepadState {
        buttons: super::super::wgi::wgi_buttons(pad.xinput_buttons()),
        lt: f32::from(pad.left_trigger) / 255.0,
        rt: f32::from(pad.right_trigger) / 255.0,
        lx: (f32::from(pad.thumb_lx) / 32767.0).clamp(-1.0, 1.0),
        ly: (f32::from(pad.thumb_ly) / 32767.0).clamp(-1.0, 1.0),
        rx: (f32::from(pad.thumb_rx) / 32767.0).clamp(-1.0, 1.0),
        ry: (f32::from(pad.thumb_ry) / 32767.0).clamp(-1.0, 1.0),
    }
}

pub(super) fn pad_active(s: &GamepadState) -> bool {
    s.buttons != 0
        || s.lt > ANALOG_LEARN_THRESHOLD
        || s.rt > ANALOG_LEARN_THRESHOLD
        || s.lx.abs() > ANALOG_LEARN_THRESHOLD
        || s.ly.abs() > ANALOG_LEARN_THRESHOLD
        || s.rx.abs() > ANALOG_LEARN_THRESHOLD
        || s.ry.abs() > ANALOG_LEARN_THRESHOLD
}

/// Whether `got` (from a GameInput reading) matches `want` (the copy's own controller):
/// either matching non-zero buttons, or a decisive stick/trigger deflection (> 0.5) where
/// buttons and all six analog axes agree within tolerance.
pub(super) fn gamepad_matches(want: &GamepadState, got: &GamepadState) -> bool {
    if want.buttons != 0 {
        return got.buttons == want.buttons;
    }
    pad_active(want)
        && got.buttons == 0
        && (want.lt - got.lt).abs() <= ANALOG_MATCH_TOL
        && (want.rt - got.rt).abs() <= ANALOG_MATCH_TOL
        && (want.lx - got.lx).abs() <= ANALOG_MATCH_TOL
        && (want.ly - got.ly).abs() <= ANALOG_MATCH_TOL
        && (want.rx - got.rx).abs() <= ANALOG_MATCH_TOL
        && (want.ry - got.ry).abs() <= ANALOG_MATCH_TOL
}

pub(super) fn own_for_seat() -> Option<usize> {
    let stamp = super::super::seat_stamp();
    crate::input::lock_state(&STATE.own, "input.gameinput.own").primary_for_seat(stamp)
}

/// Learns `dev` as this copy's controller for the current seat (unless another device was
/// already learnt for it) and replays any held device callbacks.
pub(super) fn learn_own(dev: usize, how: &str) -> bool {
    let stamp = super::super::seat_stamp();
    let learned = {
        let mut own = crate::input::lock_state(&STATE.own, "input.gameinput.own");
        if let Some((s, d, _)) = own.primary
            && s == stamp
        {
            return d == dev;
        }
        own.primary = Some((stamp, dev, 0));
        true
    };
    if learned {
        log!(
            "input: GameInput device {dev:#x} is this copy's controller ({how}): its readings reach the game, the others' don't"
        );
        callbacks::replay_device_callbacks(dev);
    }
    true
}

/// Verifies a learnt device `dev` against a live gamepad reading `got` and the copy's
/// expected state `want`: resets disagrees on match, or forgets `own.primary` after
/// `OWN_DISAGREES` consecutive mismatches so a coincidence self-corrects.
pub(super) fn verify_own(dev: usize, want: &GamepadState, got: &GamepadState) -> bool {
    let stamp = super::super::seat_stamp();
    let mut own = crate::input::lock_state(&STATE.own, "input.gameinput.own");
    let Some((s, d, ref mut disagrees)) = own.primary else {
        return false;
    };
    if s != stamp || d != dev {
        return false;
    }
    if (pad_active(want) || pad_active(got)) && !gamepad_matches(want, got) {
        *disagrees += 1;
        if *disagrees >= OWN_DISAGREES {
            own.primary = None;
            drop(own);
            log!(
                "input: GameInput device {dev:#x} disagreed with this copy's controller ({OWN_DISAGREES} reads): forgetting and re-learning"
            );
            return false;
        }
    } else if pad_active(want) {
        *disagrees = 0;
    }
    true
}

/// Whether `reading` is the copy's own device's; learns the device when its buttons or
/// sticks/triggers move with the copy's controller's, and forgets it if it persistently
/// disagrees.
pub(super) fn own_reading(reading: usize, snap: &InputSnapshot) -> bool {
    if !snap.any_pad_connected() {
        return false;
    }
    let Some(dev) = device_of(reading) else {
        crate::log_gap!(
            "input",
            "GameInput readings of this version don't say their device through the interface GameInput.h describes: its controllers read at rest in split screen"
        );
        return false;
    };
    let count = snap.effective_pad_count();
    let want0 = pad_to_gamepad_state(&own_pad_at(snap, 0));
    if let Some(d) = own_for_seat() {
        if d == dev {
            if let Some(got) = gamepad_state(reading) {
                return verify_own(dev, &want0, &got);
            }
            return true;
        }
    } else if pad_active(&want0)
        && gamepad_state(reading).is_some_and(|got| gamepad_matches(&want0, &got))
    {
        let how = if want0.buttons != 0 {
            "its buttons went down with it"
        } else {
            "its stick or trigger moved with it"
        };
        return learn_own(dev, how);
    }
    if count <= 1 {
        return false;
    }
    // Additional ports `1..count`: match already-learned extra devices or learn a free port.
    let stamp = super::super::seat_stamp();
    let got = gamepad_state(reading);
    let mut own = crate::input::lock_state(&STATE.own, "input.gameinput.own");
    own.sync_extra_stamp(stamp);
    if let Some(pos) = own.extra.iter().position(|(_, d, _)| *d == dev) {
        let port = own.extra[pos].0;
        if let Some(g) = got {
            let want = pad_to_gamepad_state(&own_pad_at(snap, port));
            if (pad_active(&want) || pad_active(&g)) && !gamepad_matches(&want, &g) {
                own.extra[pos].2 += 1;
                if own.extra[pos].2 >= OWN_DISAGREES {
                    own.extra.remove(pos);
                    return false;
                }
            } else if pad_active(&want) {
                own.extra[pos].2 = 0;
            }
        }
        return true;
    }
    if let Some(g) = got {
        for port in 1..count {
            if own.extra.iter().any(|(p, _, _)| *p == port) {
                continue;
            }
            let want = pad_to_gamepad_state(&own_pad_at(snap, port));
            if pad_active(&want) && gamepad_matches(&want, &g) {
                own.extra.push((port, dev, 0));
                drop(own);
                log!("input: GameInput device {dev:#x} is this copy's controller port {port}");
                callbacks::replay_device_callbacks(dev);
                return true;
            }
        }
    }
    false
}

/// Whether `dev_id` is any of this copy's learned devices (port 0 or ports 1..7)
/// for the current seat stamp.
pub(super) fn is_own_device(dev_id: usize) -> bool {
    let stamp = super::super::seat_stamp();
    crate::input::lock_state(&STATE.own, "input.gameinput.own").is_own(stamp, dev_id)
}

/// Whether all assigned pad ports for `snap` have been learned for the current seat.
pub(super) fn all_own_known(snap: &InputSnapshot) -> bool {
    let stamp = super::super::seat_stamp();
    STATE
        .own
        .lock()
        .all_known(stamp, snap.effective_pad_count())
}

/// Whether any assigned controller for this copy's current seat is known.
pub(super) fn any_own_known() -> bool {
    let stamp = super::super::seat_stamp();
    crate::input::lock_state(&STATE.own, "input.gameinput.own").any_known(stamp)
}

/// Whether any assigned controller for `snap` currently has active input.
pub(super) fn any_own_pad_active(snap: &InputSnapshot) -> bool {
    let count = snap.effective_pad_count();
    (0..count).any(|p| pad_active(&pad_to_gamepad_state(&own_pad_at(snap, p))))
}

pub(super) fn note_seen_device(dev_id: usize, device: usize, timestamp: u64, status: u32) {
    let mut old_ref = 0usize;
    {
        let mut seen = STATE.seen_devices.lock();
        if status & DEVICE_CONNECTED != 0 {
            if let Some(s) = seen.iter_mut().find(|s| s.id == dev_id) {
                s.timestamp = timestamp;
                s.status = status;
            } else if seen.len() < 32 {
                unsafe { add_ref(device) };
                seen.push(SeenDevice {
                    id: dev_id,
                    device,
                    timestamp,
                    status,
                });
            }
        } else if let Some(k) = seen.iter().position(|s| s.id == dev_id) {
            old_ref = seen.swap_remove(k).device;
        }
    }
    if old_ref != 0 {
        release(old_ref);
    }
}
