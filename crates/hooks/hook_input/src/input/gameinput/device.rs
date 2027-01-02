//! GameInput device inspection, ownership learning, and self-correction.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use peerparty_base::com::{ComPtr, IUnknown, vcall};
use peerparty_protocol::input_shm::{InputSnapshot, VirtualPad, kbm_device_key};

use super::super::release;
use super::abi::{
    DEVICE_CONNECTED, DEVICE_EVENT_CONNECTED, DEVICE_EVENT_DISCONNECTED, DeviceCallback,
    DeviceCallbackV4, DeviceInfoV1Prefix, GamepadState, IID_DEVICE_V0, IID_DEVICE_V1,
    IID_DEVICE_V4, IID_READING_V0, IID_READING_V4, KEYBOARD, MOUSE, add_ref, identity, query,
};
use super::rumble::hook_rumble;
use super::state::{DeviceRelay, InFlight, MAX_PNP_KEYS, STATE, SeenDevice, held_kind};
use crate::log;

/// Consecutive mismatched readings before a learnt GameInput device is forgotten and
/// re-learnt (guards against two players pressing the same button at the same moment).
pub(super) const OWN_DISAGREES: u32 = 15;

const ANALOG_LEARN_THRESHOLD: f32 = 0.5;
const ANALOG_MATCH_TOL: f32 = 0.15;

/// A reading's `IGameInputDevice` pointer (AddRef'd; caller must `release`), through the
/// v0 reading interface (`GetDevice`, slot 6) or v4 fallback (`GetDevice`, slot 5).
pub(super) fn raw_device_of(reading: usize) -> Option<usize> {
    // SAFETY: Queries `reading` for the v0 or v4 `IGameInputReading` COM interface.
    let (r, slot_idx) = unsafe { query(reading, &IID_READING_V0) }
        .map(|r| (r, 6))
        // SAFETY: Fallback query for v4 `IGameInputReading` COM interface.
        .or_else(|| unsafe { query(reading, &IID_READING_V4) }.map(|r| (r, 5)))?;
    // SAFETY: `r` was returned by `query` with 1 owned reference.
    let r = unsafe { ComPtr::<IUnknown>::from_raw(r) }?;
    let mut dev = 0usize;
    // SAFETY: `r` is a live `IGameInputReading` pointer with `GetDevice` at `slot_idx`.
    vcall!(r.as_raw(), slot_idx, fn(*mut usize) -> (), &mut dev);
    (dev != 0).then_some(dev)
}

/// A reading's device's identity (its IUnknown), through the v0 or v4 reading interface.
#[cfg(test)]
pub(super) fn device_of(reading: usize) -> Option<usize> {
    let dev = raw_device_of(reading)?;
    // SAFETY: `dev` is a live `IGameInputDevice` returned by `raw_device_of`.
    let dev = unsafe { ComPtr::<IUnknown>::from_raw(dev) }?;
    let id = identity(dev.as_raw());
    hook_rumble(dev.as_raw());
    id
}

/// Queries `reading` once for the v0 or v4 `IGameInputReading` interface to fetch both
/// its device identity (`GetDevice` + `identity` + `hook_rumble`) and its `GamepadState`
/// (`GetGamepadState`), halving COM `QueryInterface`/`AddRef`/`Release` overhead per poll.
pub(super) fn device_and_gamepad_state(reading: usize) -> (Option<usize>, Option<GamepadState>) {
    // SAFETY: Queries `reading` for the v0 or v4 `IGameInputReading` COM interface.
    let Some((r, dev_slot, gp_slot)) = unsafe { query(reading, &IID_READING_V0) }
        .map(|r| (r, 6, 22))
        // SAFETY: Fallback query for v4 `IGameInputReading` COM interface.
        .or_else(|| unsafe { query(reading, &IID_READING_V4) }.map(|r| (r, 5, 18)))
    else {
        return (None, None);
    };
    // SAFETY: `r` was returned by `query` with 1 owned reference.
    let Some(r) = (unsafe { ComPtr::<IUnknown>::from_raw(r) }) else {
        return (None, None);
    };
    let mut raw_dev = 0usize;
    // SAFETY: `dev_slot` is `GetDevice` on the matching interface version.
    vcall!(r.as_raw(), dev_slot, fn(*mut usize) -> (), &mut raw_dev);
    let mut s = GamepadState::default();
    // SAFETY: `gp_slot` is `GetGamepadState` on the matching interface version.
    let ok = vcall!(r.as_raw(), gp_slot, fn(*mut GamepadState) -> bool, &mut s,);
    drop(r);
    // SAFETY: `raw_dev` is either 0 or an owned `IGameInputDevice` returned by `GetDevice`.
    let dev = (unsafe { ComPtr::<IUnknown>::from_raw(raw_dev) }).and_then(|d| {
        let id = identity(d.as_raw());
        hook_rumble(d.as_raw());
        id
    });
    (dev, ok.then_some(s))
}

/// `IGameInputReading::GetInputKind` (slot 3 on both v0 and v4).
pub(super) fn reading_input_kind(reading: usize) -> u32 {
    // SAFETY: Queries `reading` for the v0 or v4 `IGameInputReading` interface.
    let Some(r) =
        (unsafe { query(reading, &IID_READING_V0).or_else(|| query(reading, &IID_READING_V4)) })
    else {
        return 0;
    };
    // SAFETY: `r` was returned by `query` with 1 owned reference.
    let Some(r) = (unsafe { ComPtr::<IUnknown>::from_raw(r) }) else {
        return 0;
    };
    // SAFETY: Slot 3 on both v0 and v4 `IGameInputReading` is `GetInputKind`.
    vcall!(r.as_raw(), 3, fn() -> u32)
}

/// `IGameInputDevice`'s supported `GameInputKind` bitmask (v0 `GetDeviceInfo` slot 3, or
/// v4 `GetSupportedInput` slot 12).
pub(super) fn device_supported_input(device: usize) -> Option<u32> {
    // SAFETY: Queries `device` for `IGameInputDevice` v0.
    if let Some(d) = unsafe { query(device, &IID_DEVICE_V0) }
        // SAFETY: `d` was returned by `query` with 1 owned reference.
        && let Some(d) = unsafe { ComPtr::<IUnknown>::from_raw(d) }
    {
        // SAFETY: Slot 3 on v0 `IGameInputDevice` is `GetDeviceInfo`.
        let info = vcall!(d.as_raw(), 3, fn() -> *const u8);
        let supported = if !info.is_null() {
            // SAFETY: `GameInputDeviceInfo` begins with `uint16_t infoSize`.
            let info_size = unsafe { *(info as *const u16) };
            // SAFETY: Checked `info_size >= 108`, so `supportedInput` at offset 104 is in bounds.
            (info_size >= 108).then(|| unsafe { *(info.add(104) as *const u32) })
        } else {
            None
        };
        if supported.is_some() {
            return supported;
        }
    }
    // SAFETY: Queries `device` for `IGameInputDevice` v4.
    if let Some(d) = unsafe { query(device, &IID_DEVICE_V4) }
        // SAFETY: `d` was returned by `query` with 1 owned reference.
        && let Some(d) = unsafe { ComPtr::<IUnknown>::from_raw(d) }
    {
        // SAFETY: Slot 12 on v4 `IGameInputDevice` is `GetSupportedInput`.
        return Some(vcall!(d.as_raw(), 12, fn() -> u32));
    }
    None
}

/// Whether `device` supports controller input (as opposed to keyboard/mouse only).
/// Defaults to `true` if unknown so a controller is never leaked as keyboard/mouse.
pub(super) fn device_is_controller(device: usize) -> bool {
    device_supported_input(device).is_none_or(held_kind)
}

/// Stable `kbm_device_key` derived from an `IGameInputDevice`'s PnP path (`v4::GetPnpPath`
/// slot 19, or `v1::GetDeviceInfo` slot 3 `pnpPath`). Returns `None` on v0-only runtimes
/// or when the device reports no path.
pub(super) fn device_pnp_key(device: usize) -> Option<u64> {
    // SAFETY: Queries `device` for `IGameInputDevice` v4.
    if let Some(d) = unsafe { query(device, &IID_DEVICE_V4) }
        // SAFETY: `d` was returned by `query` with 1 owned reference.
        && let Some(d) = unsafe { ComPtr::<IUnknown>::from_raw(d) }
    {
        let decode = |buf: &[u8], len: u32| {
            let slice = (len > 0).then(|| buf.get(..len as usize)).flatten()?;
            let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            slice
                .get(..end)
                .and_then(|s| std::str::from_utf8(s).ok())
                .map(kbm_device_key)
                .filter(|&k| k != 0)
        };
        let mut buf = [0u8; 512];
        // SAFETY: Slot 19 on v4 `IGameInputDevice` is `GetPnpPath`; `buf` is writable.
        let n = vcall!(
            d.as_raw(),
            19,
            fn(u32, *mut u8) -> u32,
            buf.len() as u32,
            buf.as_mut_ptr(),
        );
        let key = if let Some(k) = decode(&buf, n) {
            Some(k)
        } else if (n as usize) > buf.len() && n <= 4096 {
            let mut big = vec![0u8; n as usize];
            // SAFETY: Slot 19 on v4 `IGameInputDevice` is `GetPnpPath`; `big` has length `n`.
            let n2 = vcall!(d.as_raw(), 19, fn(u32, *mut u8) -> u32, n, big.as_mut_ptr());
            decode(&big, n2)
        } else {
            None
        };
        if key.is_some() {
            return key;
        }
    }
    // SAFETY: Queries `device` for `IGameInputDevice` v1.
    if let Some(d) = unsafe { query(device, &IID_DEVICE_V1) }
        // SAFETY: `d` was returned by `query` with 1 owned reference.
        && let Some(d) = unsafe { ComPtr::<IUnknown>::from_raw(d) }
    {
        let mut info: *const DeviceInfoV1Prefix = std::ptr::null();
        // SAFETY: Slot 3 on v1 `IGameInputDevice` is `GetDeviceInfo`.
        let hr = vcall!(
            d.as_raw(),
            3,
            fn(*mut *const DeviceInfoV1Prefix) -> i32,
            &mut info,
        );
        let key = if hr >= 0 && !info.is_null() {
            // SAFETY: `info` is non-null and points to a valid `GameInputDeviceInfo` prefix.
            let p = unsafe { (*info).pnp_path };
            if !p.is_null() {
                crate::sys::read::utf8(p as usize, 4096)
                    .map(|path| kbm_device_key(&path))
                    .filter(|&k| k != 0)
            } else {
                None
            }
        } else {
            None
        };
        if key.is_some() {
            return key;
        }
    }
    None
}

/// Cached wrapper around `device_pnp_key` keyed by `identity(device)` so high-rate
/// keyboard/mouse readings avoid redundant `QueryInterface`/`GetPnpPath` calls.
/// Checks a small lock-free seqlock slot cache before locking `STATE.pnp_keys`.
/// Entries are evicted FIFO at `MAX_PNP_KEYS` and cleared on disconnect/`devices_changed`.
pub(super) fn cached_device_pnp_key(device: usize) -> Option<u64> {
    let Some(id) = identity(device) else {
        return device_pnp_key(device);
    };
    if let Some(key) = STATE.pnp_keys_fast.get(id) {
        return key;
    }
    {
        let cache = STATE.pnp_keys.lock();
        if let Some((_, key)) = cache.iter().find(|(d, _)| *d == id).copied() {
            STATE.pnp_keys_fast.store(id, key);
            return key;
        }
    }
    let key = device_pnp_key(device);
    let mut cache = STATE.pnp_keys.lock();
    if let Some(entry) = cache.iter_mut().find(|(d, _)| *d == id) {
        entry.1 = key;
    } else {
        if cache.len() >= MAX_PNP_KEYS {
            let (evicted_id, _) = cache.remove(0);
            STATE.pnp_keys_fast.invalidate(evicted_id);
        }
        cache.push((id, key));
    }
    STATE.pnp_keys_fast.store(id, key);
    key
}

/// Whether a non-controller GameInput device `device` belongs to this seat when dedicated
/// per-device KBM keys (`device_key != 0`) are assigned. Shared KBM (`device_key == 0`)
/// always passes here (readings are gated by `should_hold` on active focus).
pub(super) fn own_kbm_device(device: usize, kind_hint: u32, snap: &InputSnapshot) -> bool {
    let supported = match device_supported_input(device) {
        Some(s) if kind_hint != 0 => s & kind_hint,
        Some(s) => s,
        None => kind_hint,
    };
    let check_kb = supported & KEYBOARD != 0 && snap.keyboard.device_key != 0;
    let check_mouse = supported & MOUSE != 0 && snap.mouse.device_key != 0;
    if !check_kb && !check_mouse {
        return true;
    }
    let Some(pnp) = cached_device_pnp_key(device) else {
        return false;
    };
    (check_kb && pnp == snap.keyboard.device_key) || (check_mouse && pnp == snap.mouse.device_key)
}

/// Whether a KBM GameInput reading belongs to this seat's pinned keyboard/mouse.
pub(super) fn own_kbm_reading(reading: usize, kind_hint: u32, snap: &InputSnapshot) -> bool {
    let r_kind = match reading_input_kind(reading) {
        0 => kind_hint,
        k => k,
    };
    let is_kb = r_kind & KEYBOARD != 0;
    let is_mouse = r_kind & MOUSE != 0;
    if (is_kb && !snap.keyboard.active) || (is_mouse && !snap.mouse.active) {
        return false;
    }
    let kb_key = if is_kb { snap.keyboard.device_key } else { 0 };
    let mouse_key = if is_mouse { snap.mouse.device_key } else { 0 };
    if kb_key == 0 && mouse_key == 0 {
        return true;
    }
    let Some(raw_dev) = raw_device_of(reading) else {
        return false;
    };
    let pnp = cached_device_pnp_key(raw_dev);
    // SAFETY: `raw_dev` is a live `IGameInputDevice` returned by `raw_device_of`.
    unsafe { release(raw_dev) };
    (kb_key != 0 && pnp == Some(kb_key)) || (mouse_key != 0 && pnp == Some(mouse_key))
}

/// A reading's gamepad state (`GetGamepadState`, slot 22 of v0 or slot 18 of v4); `None`
/// for a reading that isn't a gamepad's.
pub(super) fn gamepad_state(reading: usize) -> Option<GamepadState> {
    // SAFETY: Queries `reading` for v0 `IGameInputReading`.
    let (r, slot_idx) = unsafe { query(reading, &IID_READING_V0) }
        .map(|r| (r, 22))
        // SAFETY: Fallback query for v4 `IGameInputReading`.
        .or_else(|| unsafe { query(reading, &IID_READING_V4) }.map(|r| (r, 18)))?;
    // SAFETY: `r` was returned by `query` with 1 owned reference.
    let r = unsafe { ComPtr::<IUnknown>::from_raw(r) }?;
    let mut s = GamepadState::default();
    // SAFETY: `slot_idx` is `GetGamepadState` on the matching interface version.
    let ok = vcall!(r.as_raw(), slot_idx, fn(*mut GamepadState) -> bool, &mut s,);
    ok.then_some(s)
}

/// Whether a non-gamepad controller reading (wheel, flight stick, arcade stick, generic
/// HID) has any active digital button press or non-center hat switch, so it can be
/// seat-learned when `GetGamepadState` returns `false`.
pub(super) fn controller_has_input(reading: usize) -> bool {
    // v0: buttonCount=10, buttonState=11, switchCount=12, switchState=13.
    // v4: buttonCount=8, buttonState=9, switchCount=10, switchState=11.
    // SAFETY: Queries `reading` for v0 or v4 `IGameInputReading`.
    let (r, btn_cnt_slot, btn_state_slot, sw_cnt_slot, sw_state_slot) =
        if let Some(r) = unsafe { query(reading, &IID_READING_V0) } {
            (r, 10, 11, 12, 13)
        // SAFETY: Fallback query for v4 `IGameInputReading`.
        } else if let Some(r) = unsafe { query(reading, &IID_READING_V4) } {
            (r, 8, 9, 10, 11)
        } else {
            return false;
        };
    // SAFETY: `r` was returned by `query` with 1 owned reference.
    let Some(r) = (unsafe { ComPtr::<IUnknown>::from_raw(r) }) else {
        return false;
    };
    // SAFETY: `btn_cnt_slot` is `GetControllerButtonCount` on the queried interface version.
    let btn_cnt = (vcall!(r.as_raw(), btn_cnt_slot, fn() -> u32) as usize).min(64);
    if btn_cnt > 0 {
        let mut buttons = [false; 64];
        // SAFETY: `btn_state_slot` is `GetControllerButtonState`; `buttons` is writable for `btn_cnt <= 64`.
        let got = (vcall!(
            r.as_raw(),
            btn_state_slot,
            fn(u32, *mut bool) -> u32,
            btn_cnt as u32,
            buttons.as_mut_ptr(),
        ) as usize)
            .min(btn_cnt);
        if buttons.get(..got).is_some_and(|s| s.iter().any(|&b| b)) {
            return true;
        }
    }
    // SAFETY: `sw_cnt_slot` is `GetControllerSwitchCount`.
    let sw_cnt = (vcall!(r.as_raw(), sw_cnt_slot, fn() -> u32) as usize).min(8);
    if sw_cnt > 0 {
        let mut switches = [0u32; 8];
        // SAFETY: `sw_state_slot` is `GetControllerSwitchState`; `switches` is writable for `sw_cnt <= 8`.
        let got = (vcall!(
            r.as_raw(),
            sw_state_slot,
            fn(u32, *mut u32) -> u32,
            sw_cnt as u32,
            switches.as_mut_ptr(),
        ) as usize)
            .min(sw_cnt);
        if switches
            .get(..got)
            .is_some_and(|s| s.iter().any(|&sw| sw != 0))
        {
            return true;
        }
    }
    false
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
    if let Some(cached) = STATE.own_primary.read_clean(stamp) {
        return cached;
    }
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
        STATE.own_primary.write(stamp, dev);
        true
    };
    if learned {
        log!(
            "input: GameInput device {dev:#x} is this copy's controller ({how}): its readings reach the game, the others' don't"
        );
        replay_device_callbacks(dev);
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
            STATE.own_primary.clear();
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
    let (Some(dev), got) = device_and_gamepad_state(reading) else {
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
            if let Some(g) = got {
                if !pad_active(&want0) && !pad_active(&g) {
                    return true;
                }
                return verify_own(dev, &want0, &g);
            }
            return true;
        }
    } else if pad_active(&want0) {
        if let Some(g) = got {
            if gamepad_matches(&want0, &g) {
                let how = if want0.buttons != 0 {
                    "its buttons went down with it"
                } else {
                    "its stick or trigger moved with it"
                };
                return learn_own(dev, how);
            }
        } else if controller_has_input(reading) {
            return learn_own(dev, "a non-gamepad controller button moved with it");
        }
    }
    if count <= 1 {
        return false;
    }
    // Additional ports `1..count`: match already-learned extra devices or learn a free port.
    let stamp = super::super::seat_stamp();
    let mut own = crate::input::lock_state(&STATE.own, "input.gameinput.own");
    own.sync_extra_stamp(stamp);
    if let Some(pos) = own.extra.iter().position(|(_, d, _)| *d == dev) {
        if let Some((port, _, disagrees)) = own.extra.get_mut(pos) {
            let port = *port;
            if let Some(g) = got {
                let want = pad_to_gamepad_state(&own_pad_at(snap, port));
                if (pad_active(&want) || pad_active(&g)) && !gamepad_matches(&want, &g) {
                    *disagrees += 1;
                    if *disagrees >= OWN_DISAGREES {
                        own.extra.remove(pos);
                        return false;
                    }
                } else if pad_active(&want) {
                    *disagrees = 0;
                }
            }
        }
        return true;
    }
    let non_gamepad_active = got.is_none() && controller_has_input(reading);
    if got.is_some() || non_gamepad_active {
        for port in 1..count {
            if own.extra.iter().any(|(p, _, _)| *p == port) {
                continue;
            }
            let want = pad_to_gamepad_state(&own_pad_at(snap, port));
            let matched = match got {
                Some(g) => pad_active(&want) && gamepad_matches(&want, &g),
                None => pad_active(&want) && non_gamepad_active,
            };
            if matched {
                own.extra.push((port, dev, 0));
                drop(own);
                log!("input: GameInput device {dev:#x} is this copy's controller port {port}");
                replay_device_callbacks(dev);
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
    if STATE.own_primary.read_clean(stamp) == Some(Some(dev_id)) {
        return true;
    }
    crate::input::lock_state(&STATE.own, "input.gameinput.own").is_own(stamp, dev_id)
}

/// Whether all assigned pad ports for `snap` have been learned for the current seat.
pub(super) fn all_own_known(snap: &InputSnapshot) -> bool {
    let stamp = super::super::seat_stamp();
    let count = snap.effective_pad_count();
    match STATE.own_primary.read_clean(stamp) {
        Some(None) => return false,
        Some(Some(_)) if count <= 1 => return true,
        _ => {}
    }
    STATE.own.lock().all_known(stamp, count)
}

/// Whether any assigned controller for this copy's current seat is known.
pub(super) fn any_own_known() -> bool {
    let stamp = super::super::seat_stamp();
    if STATE
        .own_primary
        .read_clean(stamp)
        .is_some_and(|p| p.is_some())
    {
        return true;
    }
    crate::input::lock_state(&STATE.own, "input.gameinput.own").any_known(stamp)
}

/// Whether any assigned controller for `snap` currently has active input.
pub(super) fn any_own_pad_active(snap: &InputSnapshot) -> bool {
    let count = snap.effective_pad_count();
    (0..count).any(|p| pad_active(&pad_to_gamepad_state(&own_pad_at(snap, p))))
}

pub(super) fn note_seen_device(dev_id: usize, device: usize, timestamp: u64, status: u32) {
    let mut old_ref = 0usize;
    let disconnected = status & DEVICE_CONNECTED == 0;
    {
        let mut seen = STATE.seen_devices.lock();
        if !disconnected {
            if let Some(s) = seen.iter_mut().find(|s| s.id == dev_id) {
                s.timestamp = timestamp;
                s.status = status;
            } else if seen.len() < 32 {
                // SAFETY: `device` is a live `IGameInputDevice` pointer retained in `STATE.seen_devices`.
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
    if disconnected {
        STATE.invalidate_pnp_key(dev_id);
    }
    if old_ref != 0 {
        // SAFETY: `old_ref` is a live AddRef'd `IGameInputDevice` removed from `STATE.seen_devices`.
        unsafe { release(old_ref) };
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
            // SAFETY: `old_dev` is a live AddRef'd `IGameInputDevice` removed from `r.announced`.
            unsafe { release(old_dev) };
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
        // SAFETY: `own_dev` was AddRef'd at the top of this function.
        unsafe { release(own_dev) };
    }
}
