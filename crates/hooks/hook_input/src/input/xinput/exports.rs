//! XInput auxiliary export detours: vibration, capabilities, enable, battery,
//! audio device IDs/GUIDs, and keystrokes.

use super::*;

fn note_rumble_state(slot: u32, active: bool) {
    if slot < 4 {
        let bit = 1u8 << slot;
        if active {
            GLOBALS
                .xinput
                .rumble_active
                .fetch_or(bit, Ordering::Relaxed);
        } else {
            GLOBALS
                .xinput
                .rumble_active
                .fetch_and(!bit, Ordering::Relaxed);
        }
    }
}

/// Returns whether the 4-byte `XINPUT_VIBRATION` structure at `v` requests any motor output.
///
/// # Safety
/// If `v` is non-null, it must be valid for reads of at least 4 bytes for the duration of
/// the call.
unsafe fn vibration_is_active(v: *const u8) -> bool {
    if v.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees non-null `v` is readable for 4 bytes.
    let bytes = unsafe { std::slice::from_raw_parts(v, 4) };
    bytes.iter().any(|&b| b != 0)
}

/// Bitmask of physical XInput slots (`0..4`) currently owned by this copy in `snap`.
pub(in crate::input) fn owned_xinput_mask(snap: Option<&InputSnapshot>) -> u8 {
    let Some(snap) = snap else {
        return 0;
    };
    let mut owned = 0u8;
    let count = snap.effective_pad_count();
    for port in 0..count {
        if let Some(vp) = snap.pad_at(port)
            && vp.connected
            && let Some(k) = vp.xinput_slot
            && k < 4
        {
            owned |= 1u8 << k;
        }
    }
    owned
}

/// Physical XInput slots that are currently vibrating (`active_mask`) but no longer
/// owned by this copy (`owned_mask`).
pub(in crate::input) fn unowned_rumble_mask(active_mask: u8, owned_mask: u8) -> u8 {
    (active_mask & 0x0F) & !owned_mask
}

/// Shakes XInput slot `slot`'s motors (`XINPUT_VIBRATION`), through the detour's own way
/// to the real call.
pub(in crate::input) fn real_xinput_vibrate(slot: u32, left: u16, right: u16) {
    let Some(h) = GLOBALS
        .detours
        .xinput
        .set_states
        .hooks
        .iter()
        .find_map(|h| h.get())
    else {
        return;
    };
    let mut v = [0u8; 4];
    v[0..2].copy_from_slice(&left.to_le_bytes());
    v[2..4].copy_from_slice(&right.to_le_bytes());
    let _g = XInputCall::enter();
    // SAFETY: `v` is a valid writable 4-byte stack buffer matching `XINPUT_VIBRATION`.
    let rc = unsafe { h.call(slot, v.as_mut_ptr()) };
    note_rumble_state(slot, rc == 0 && (left | right) != 0);
}

/// Stops active vibration on physical XInput `slot` (`0..4`) if this process last set it
/// to non-zero rumble.
pub(in crate::input) fn stop_rumble_slot(slot: u32) {
    if slot >= 4 || in_xinput() || crate::watch::in_loader() {
        return;
    }
    if GLOBALS.xinput.rumble_active.load(Ordering::Relaxed) & (1u8 << slot) != 0 {
        real_xinput_vibrate(slot, 0, 0);
    }
}

/// Stops active vibration on every physical XInput slot (`0..4`) this process last shook.
pub(in crate::input) fn stop_all_rumble() {
    let mask = GLOBALS.xinput.rumble_active.load(Ordering::Relaxed) & 0x0F;
    if mask == 0 || in_xinput() || crate::watch::in_loader() {
        return;
    }
    for slot in 0..4u32 {
        if mask & (1u8 << slot) != 0 {
            real_xinput_vibrate(slot, 0, 0);
        }
    }
}

/// Stops active vibration on physical XInput slots that are no longer assigned to this
/// copy (e.g. after a seat swap, unseat to Standby, switch to KBM, or controller unplug).
pub(in crate::input) fn stop_unowned_rumble(snap: Option<&InputSnapshot>) {
    let active = GLOBALS.xinput.rumble_active.load(Ordering::Relaxed);
    let to_stop = unowned_rumble_mask(active, owned_xinput_mask(snap));
    if to_stop == 0 || in_xinput() || crate::watch::in_loader() {
        return;
    }
    for slot in 0..4u32 {
        if to_stop & (1u8 << slot) != 0 {
            real_xinput_vibrate(slot, 0, 0);
        }
    }
}

/// Vibration: a split-screen copy's goes to its own controller (none for a virtual pad:
/// it would shake another player's). Suppresses rumble and stops active motors while
/// `Policy::BlockAll` (overlay open), and tracks active slots so motors stop on seat swap
/// or disconnect.
pub(super) fn set_state(i: usize, pad: u32, v: *mut u8) -> u32 {
    let Some(h) = GLOBALS
        .detours
        .xinput
        .set_states
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        // SAFETY: `h` is the live detour target for `XInputSetState`; forwarding the
        // caller's `pad` and `v` preserves the original call contract.
        return unsafe { h.call(pad, v) };
    }
    let pol = pad_policy();
    let blocked = pol == Policy::BlockAll;
    let topo = match pol {
        Policy::BlockAll => seat_or_nothing().map_or(Policy::BlockAll, Policy::Virtual),
        p => p,
    };
    let slot = match topo {
        Policy::Virtual(snap) => match route(pad, &snap) {
            Route::Real(k) => k,
            Route::Virtual => {
                if let Some(ch) = super::super::shm::cursor_channel() {
                    if blocked || v.is_null() {
                        ch.record_virtual_rumble(0, 0);
                    } else {
                        // SAFETY: Caller passes a readable 4-byte `XINPUT_VIBRATION` struct
                        // (`wLeftMotorSpeed: u16`, `wRightMotorSpeed: u16`). Read as bytes so
                        // unaligned game pointers cannot trigger UB.
                        let (left, right) = unsafe {
                            let b = std::slice::from_raw_parts(v, 4);
                            let [b0, b1, b2, b3] = b.first_chunk::<4>().copied().unwrap_or([0; 4]);
                            (u16::from_le_bytes([b0, b1]), u16::from_le_bytes([b2, b3]))
                        };
                        ch.record_virtual_rumble(left, right);
                    }
                }
                return 0;
            }
            Route::Standby => return 0,
            Route::Absent => return ERROR_DEVICE_NOT_CONNECTED,
        },
        _ => pad,
    };
    if blocked {
        if slot >= 4 {
            return ERROR_DEVICE_NOT_CONNECTED;
        }
        stop_rumble_slot(slot);
        return 0;
    }
    // SAFETY: The caller of `XInputSetState` provides either null or a readable
    // 4-byte `XINPUT_VIBRATION` buffer for the duration of the call.
    let active = unsafe { vibration_is_active(v) };
    let _g = XInputCall::enter();
    // SAFETY: `h` is the live detour target for `XInputSetState`; `v` is the caller's buffer.
    let rc = unsafe { h.call(slot, v) };
    note_rumble_state(slot, rc == 0 && active);
    rc
}

/// `XINPUT_CAPABILITIES` for a virtual pad: a gamepad with every button, both triggers
/// and sticks, and vibration.
pub(crate) fn virtual_capabilities(out: &mut [u8; 20]) {
    out.fill(0);
    out[0] = 1; // XINPUT_DEVTYPE_GAMEPAD
    out[1] = 1; // XINPUT_DEVSUBTYPE_GAMEPAD
    out[4..6].copy_from_slice(&0xF3FFu16.to_le_bytes());
    out[6] = 0xFF;
    out[7] = 0xFF;
    for at in [8, 10, 12, 14] {
        if let Some(slot) = out.get_mut(at..at + 2) {
            slot.copy_from_slice(&0xFFC0u16.to_le_bytes());
        }
    }
    out[16..20].copy_from_slice(&[0xFF; 4]);
}

pub(in crate::input) fn caps_log_tag(r: Route, rc: u32) -> u64 {
    let kind: u32 = match r {
        Route::Absent => 0,
        Route::Real(k) => 1 + k,
        Route::Virtual => 10,
        Route::Standby => 11,
    };
    (u64::from(kind) << 32) | u64::from(rc)
}

pub(super) fn capabilities(i: usize, pad: u32, flags: u32, out: *mut u8) -> u32 {
    let Some(h) = GLOBALS
        .detours
        .xinput
        .capabilities
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        // SAFETY: `h` is the live detour target for `XInputGetCapabilities`; forwarding
        // the caller's arguments preserves the original call contract.
        return unsafe { h.call(pad, flags, out) };
    }
    match topology() {
        Policy::Virtual(snap) => {
            let r = route(pad, &snap);
            let rc = match r {
                Route::Real(k) => {
                    let _g = XInputCall::enter();
                    // SAFETY: `h` is the live detour target for `XInputGetCapabilities`.
                    unsafe { h.call(k, flags, out) }
                }
                Route::Virtual | Route::Standby => {
                    prime_xinput14(hook_xinput);
                    if r == Route::Standby {
                        GLOBALS.xinput.was_standby.store(true, Ordering::Relaxed);
                        GLOBALS.xinput.standby.fetch_add(1, Ordering::Relaxed);
                    }
                    if !out.is_null() {
                        let mut caps = [0u8; 20];
                        virtual_capabilities(&mut caps);
                        // SAFETY: Non-null `out` points to a writable 20-byte
                        // `XINPUT_CAPABILITIES` buffer supplied by the caller.
                        unsafe { std::ptr::copy_nonoverlapping(caps.as_ptr(), out, caps.len()) };
                    }
                    0
                }
                Route::Absent => {
                    prime_xinput14(hook_xinput);
                    ERROR_DEVICE_NOT_CONNECTED
                }
            };
            let tag = caps_log_tag(r, rc);
            if pad == 0 && STATE.log_once.last_caps.swap(tag, Ordering::Relaxed) != tag {
                log!("input: XInputGetCapabilities(0) -> {r:?}, rc={rc}");
            }
            rc
        }
        _ => {
            let _g = XInputCall::enter();
            // SAFETY: `h` is the live detour target for `XInputGetCapabilities`.
            unsafe { h.call(pad, flags, out) }
        }
    }
}

/// `XInputGetCapabilitiesEx` (xinput1_4 ordinal 108): 32-byte `XINPUT_CAPABILITIES_EX`
/// (`XINPUT_CAPABILITIES` + VID, PID, version, unk). Routed like `XInputGetCapabilities`
/// so games and input libraries don't see other players' controllers through ordinal 108.
pub(super) fn capabilities_ex(i: usize, reserved: u32, pad: u32, flags: u32, out: *mut u8) -> u32 {
    let Some(h) = GLOBALS
        .detours
        .xinput
        .capabilities_ex
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        // SAFETY: `h` is the live detour target for `XInputGetCapabilitiesEx`; forwarding
        // the caller's arguments preserves the original call contract.
        return unsafe { h.call(reserved, pad, flags, out) };
    }
    match topology() {
        Policy::Virtual(snap) => {
            let r = route(pad, &snap);
            let rc = match r {
                Route::Real(k) => {
                    let _g = XInputCall::enter();
                    // SAFETY: `h` is the live detour target for `XInputGetCapabilitiesEx`.
                    unsafe { h.call(reserved, k, flags, out) }
                }
                Route::Virtual | Route::Standby => {
                    if r == Route::Standby {
                        GLOBALS.xinput.was_standby.store(true, Ordering::Relaxed);
                        GLOBALS.xinput.standby.fetch_add(1, Ordering::Relaxed);
                    }
                    if !out.is_null() {
                        let mut caps_ex = [0u8; 32];
                        let mut caps = [0u8; 20];
                        virtual_capabilities(&mut caps);
                        caps_ex[0..20].copy_from_slice(&caps);
                        caps_ex[20..22].copy_from_slice(&0x045Eu16.to_le_bytes());
                        caps_ex[22..24].copy_from_slice(&0x028Eu16.to_le_bytes());
                        // SAFETY: Non-null `out` points to a writable 32-byte
                        // `XINPUT_CAPABILITIES_EX` buffer supplied by the caller.
                        unsafe {
                            std::ptr::copy_nonoverlapping(caps_ex.as_ptr(), out, caps_ex.len());
                        }
                    }
                    0
                }
                Route::Absent => ERROR_DEVICE_NOT_CONNECTED,
            };
            let tag = caps_log_tag(r, rc);
            if pad == 0 && STATE.log_once.last_caps_ex.swap(tag, Ordering::Relaxed) != tag {
                log!("input: XInputGetCapabilitiesEx(0) -> {r:?}, rc={rc}");
            }
            rc
        }
        _ => {
            let _g = XInputCall::enter();
            // SAFETY: `h` is the live detour target for `XInputGetCapabilitiesEx`.
            unsafe { h.call(reserved, pad, flags, out) }
        }
    }
}

/// `XInputEnable`: split-screen game windows sit behind the compositor, so a game calling
/// `XInputEnable(FALSE)` on focus loss would silently zero every `XInputGetState` read
/// across the process. Ignore `FALSE` in split-screen.
pub(super) fn xinput_enable(i: usize, enable: i32) {
    let Some(h) = GLOBALS
        .detours
        .xinput
        .enables
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
        return;
    };
    if in_xinput() {
        // SAFETY: `h` is the live detour target for `XInputEnable`.
        unsafe { h.call(enable) };
        return;
    }
    if enable == 0 && (shm::attached() || crate::window::focus_spoofed()) {
        if !STATE.log_once.enable_false.swap(true, Ordering::Relaxed) {
            log!(
                "input: game called XInputEnable(FALSE) in split screen: ignored so controllers stay responsive"
            );
        }
        return;
    }
    let _g = XInputCall::enter();
    // SAFETY: `h` is the live detour target for `XInputEnable`.
    unsafe { h.call(enable) };
}

pub(super) fn battery(i: usize, pad: u32, kind: u8, out: *mut u8) -> u32 {
    let Some(h) = GLOBALS
        .detours
        .xinput
        .batteries
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        // SAFETY: `h` is the live detour target for `XInputGetBatteryInformation`.
        return unsafe { h.call(pad, kind, out) };
    }
    match topology() {
        Policy::Virtual(snap) => match route(pad, &snap) {
            Route::Real(k) => {
                let _g = XInputCall::enter();
                // SAFETY: `h` is the live detour target for `XInputGetBatteryInformation`.
                unsafe { h.call(k, kind, out) }
            }
            Route::Virtual | Route::Standby => {
                if !out.is_null() {
                    // SAFETY: Non-null `out` points to a writable 2-byte
                    // `XINPUT_BATTERY_INFORMATION` buffer (wired, full).
                    unsafe { std::ptr::copy_nonoverlapping([1u8, 3].as_ptr(), out, 2) };
                }
                0
            }
            Route::Absent => ERROR_DEVICE_NOT_CONNECTED,
        },
        _ => {
            let _g = XInputCall::enter();
            // SAFETY: `h` is the live detour target for `XInputGetBatteryInformation`.
            unsafe { h.call(pad, kind, out) }
        }
    }
}

/// A controller's headset (its sound devices): a split-screen copy's goes to its own
/// controller's, a virtual pad has none, the others' aren't there.
pub(super) fn audio_ids(
    i: usize,
    pad: u32,
    render: *mut u16,
    render_n: *mut u32,
    capture: *mut u16,
    capture_n: *mut u32,
) -> u32 {
    let Some(h) = GLOBALS
        .detours
        .xinput
        .audio_ids
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        // SAFETY: `h` is the live detour target for `XInputGetAudioDeviceIds`.
        return unsafe { h.call(pad, render, render_n, capture, capture_n) };
    }
    match topology() {
        Policy::Virtual(snap) => match route(pad, &snap) {
            Route::Real(k) => {
                let _g = XInputCall::enter();
                // SAFETY: `h` is the live detour target for `XInputGetAudioDeviceIds`.
                unsafe { h.call(k, render, render_n, capture, capture_n) }
            }
            Route::Virtual | Route::Standby => {
                // No headset: empty ids, counts 0.
                for (s, n) in [(render, render_n), (capture, capture_n)] {
                    // SAFETY: Caller passes null or valid writable `u32` count and
                    // corresponding `u16` buffer pointers per `XInputGetAudioDeviceIds`.
                    if !s.is_null() && !n.is_null() && unsafe { *n } > 0 {
                        // SAFETY: `*n > 0` guarantees `s` has room for at least one `u16` NUL.
                        unsafe { *s = 0 };
                    }
                    if !n.is_null() {
                        // SAFETY: Non-null `n` is a valid writable `u32` out-parameter.
                        unsafe { *n = 0 };
                    }
                }
                0
            }
            Route::Absent => ERROR_DEVICE_NOT_CONNECTED,
        },
        _ => {
            let _g = XInputCall::enter();
            // SAFETY: `h` is the live detour target for `XInputGetAudioDeviceIds`.
            unsafe { h.call(pad, render, render_n, capture, capture_n) }
        }
    }
}

/// `XInputGetDSoundAudioDeviceGuids` (the older XInputs'): as `audio_ids`, GUID_NULL for
/// none.
pub(super) fn dsound_guids(
    i: usize,
    pad: u32,
    render: *mut [u8; 16],
    capture: *mut [u8; 16],
) -> u32 {
    let Some(h) = GLOBALS
        .detours
        .xinput
        .dsound_guids
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    if in_xinput() {
        // SAFETY: `h` is the live detour target for `XInputGetDSoundAudioDeviceGuids`.
        return unsafe { h.call(pad, render, capture) };
    }
    match topology() {
        Policy::Virtual(snap) => match route(pad, &snap) {
            Route::Real(k) => {
                let _g = XInputCall::enter();
                // SAFETY: `h` is the live detour target for `XInputGetDSoundAudioDeviceGuids`.
                unsafe { h.call(k, render, capture) }
            }
            Route::Virtual | Route::Standby => {
                for g in [render, capture] {
                    if !g.is_null() {
                        // SAFETY: Non-null `g` points to a writable 16-byte `GUID` out-parameter.
                        unsafe { *g = [0; 16] };
                    }
                }
                0
            }
            Route::Absent => ERROR_DEVICE_NOT_CONNECTED,
        },
        _ => {
            let _g = XInputCall::enter();
            // SAFETY: `h` is the live detour target for `XInputGetDSoundAudioDeviceGuids`.
            unsafe { h.call(pad, render, capture) }
        }
    }
}

pub(super) fn keystroke_detours() -> [GetKeystroke; 6] {
    per_slot!(GetKeystroke, [0, 1, 2, 3, 4, 5], get_keystroke, (pad: u32, reserved: u32, out: *mut u8) -> u32)
}

pub(super) const ERROR_EMPTY: u32 = 0x10D2;
/// `XUSER_INDEX_ANY`.
pub(super) const ANY_USER: u32 = 0xFF;

pub(super) fn get_keystroke(i: usize, pad: u32, reserved: u32, out: *mut u8) -> u32 {
    let Some(h) = GLOBALS
        .detours
        .xinput
        .keystrokes
        .hooks
        .get(i)
        .and_then(|s| s.get())
    else {
        return ERROR_EMPTY;
    };
    if in_xinput() {
        // SAFETY: `h` is the live detour target for `XInputGetKeystroke`.
        return unsafe { h.call(pad, reserved, out) };
    }
    match pad_policy() {
        Policy::PassThrough => {
            let _g = XInputCall::enter();
            // SAFETY: `h` is the live detour target for `XInputGetKeystroke`.
            unsafe { h.call(pad, reserved, out) }
        }
        Policy::BlockAll => ERROR_EMPTY,
        Policy::Virtual(snap) => {
            if pad == ANY_USER {
                let count = snap.effective_pad_count().min(4) as u32;
                for port in 0..count {
                    if let Route::Real(k) = route(port, &snap) {
                        let rc = {
                            let _g = XInputCall::enter();
                            // SAFETY: `h` is the live detour target for `XInputGetKeystroke`.
                            unsafe { h.call(k, reserved, out) }
                        };
                        if rc == 0 {
                            if !out.is_null() {
                                // SAFETY: On success, `XINPUT_KEYSTROKE` is 8 bytes;
                                // offset 6 is `UserIndex`.
                                unsafe { *out.add(6) = port as u8 };
                            }
                            return 0;
                        }
                    }
                }
                ERROR_EMPTY
            } else {
                match route(pad, &snap) {
                    Route::Real(k) => {
                        let rc = {
                            let _g = XInputCall::enter();
                            // SAFETY: `h` is the live detour target for `XInputGetKeystroke`.
                            unsafe { h.call(k, reserved, out) }
                        };
                        if rc == 0 && !out.is_null() {
                            // SAFETY: On success, `XINPUT_KEYSTROKE` is 8 bytes;
                            // offset 6 is `UserIndex`.
                            unsafe { *out.add(6) = pad as u8 };
                        }
                        rc
                    }
                    Route::Virtual | Route::Standby => ERROR_EMPTY,
                    Route::Absent => ERROR_DEVICE_NOT_CONNECTED,
                }
            }
        }
    }
}
