//! `Gamepad`, `UINavigationController`, `ArcadeStick`, `FlightStick`, and `RacingWheel`
//! reading/vibration hooks and button/reading packing helpers.

use std::sync::atomic::Ordering;

use peerparty_protocol::input_shm::VirtualPad;

use super::super::{GLOBALS, Policy, first_use, policy, real_xinput_vibrate, seat_stamp, topology};
use super::abi::{GamepadReading, Vibration};
use super::state::{STATE, assign_multi_gamepad, nav_one, own_pad, own_pad_at, stamp, the_one};
use crate::log;
use crate::sys::detour::DetourSlot;

/// Converts XInput `wButtons` to `Windows.Gaming.Input.GamepadButtons` (GameInput's
/// `GameInputGamepadButtons` are the same bits).
pub fn wgi_buttons(xinput: u16) -> u32 {
    if xinput == 0 {
        return 0;
    }
    let mut out = 0u32;
    if xinput & 0x0010 != 0 {
        out |= 0x0001; // Start -> Menu
    }
    if xinput & 0x0020 != 0 {
        out |= 0x0002; // Back -> View
    }
    if xinput & 0x1000 != 0 {
        out |= 0x0004; // A
    }
    if xinput & 0x2000 != 0 {
        out |= 0x0008; // B
    }
    if xinput & 0x4000 != 0 {
        out |= 0x0010; // X
    }
    if xinput & 0x8000 != 0 {
        out |= 0x0020; // Y
    }
    if xinput & 0x0001 != 0 {
        out |= 0x0040; // DPadUp
    }
    if xinput & 0x0002 != 0 {
        out |= 0x0080; // DPadDown
    }
    if xinput & 0x0004 != 0 {
        out |= 0x0100; // DPadLeft
    }
    if xinput & 0x0008 != 0 {
        out |= 0x0200; // DPadRight
    }
    if xinput & 0x0100 != 0 {
        out |= 0x0400; // LeftShoulder
    }
    if xinput & 0x0200 != 0 {
        out |= 0x0800; // RightShoulder
    }
    if xinput & 0x0040 != 0 {
        out |= 0x1000; // LeftThumbstick
    }
    if xinput & 0x0080 != 0 {
        out |= 0x2000; // RightThumbstick
    }
    out
}

/// Writes `VirtualPad` into a 64-byte `Windows.Gaming.Input.GamepadReading` (bytes 8..64,
/// leaving `Timestamp` at 0..8 intact).
/// Layout: `u64 Timestamp` (0), `u32 Buttons` (8), 4B pad (12), `f64 LeftTrigger` (16),
/// `f64 RightTrigger` (24), `f64 LeftThumbstickX` (32), `f64 LeftThumbstickY` (40),
/// `f64 RightThumbstickX` (48), `f64 RightThumbstickY` (56).
pub(super) fn pack_wgi_gamepad(pad: &VirtualPad, out: &mut [u8; 64]) {
    out[8..64].fill(0);
    if !pad.connected {
        return;
    }
    let btns = wgi_buttons(pad.xinput_buttons());
    out[8..12].copy_from_slice(&btns.to_le_bytes());
    let lt = f64::from(pad.left_trigger) / 255.0;
    let rt = f64::from(pad.right_trigger) / 255.0;
    let lx = (f64::from(pad.thumb_lx) / 32767.0).clamp(-1.0, 1.0);
    let ly = (f64::from(pad.thumb_ly) / 32767.0).clamp(-1.0, 1.0);
    let rx = (f64::from(pad.thumb_rx) / 32767.0).clamp(-1.0, 1.0);
    let ry = (f64::from(pad.thumb_ry) / 32767.0).clamp(-1.0, 1.0);
    for (i, v) in [lt, rt, lx, ly, rx, ry].into_iter().enumerate() {
        if let Some(dst) = out.get_mut(16 + i * 8..24 + i * 8) {
            dst.copy_from_slice(&v.to_le_bytes());
        }
    }
}

/// XInput buttons as UI navigation's (required, optional): Menu, View, Accept (A),
/// Cancel (B), the d-pad; Context1/2 (X, Y), PageUp/Down (the shoulders).
pub(super) fn nav_buttons(b: u16) -> (u32, u32) {
    if b == 0 {
        return (0, 0);
    }
    let mut req = 0u32;
    if b & 0x0010 != 0 {
        req |= 1; // Menu
    }
    if b & 0x0020 != 0 {
        req |= 2; // View
    }
    if b & 0x1000 != 0 {
        req |= 4; // Accept (A)
    }
    if b & 0x2000 != 0 {
        req |= 8; // Cancel (B)
    }
    if b & 0x0001 != 0 {
        req |= 16; // DPadUp
    }
    if b & 0x0002 != 0 {
        req |= 32; // DPadDown
    }
    if b & 0x0004 != 0 {
        req |= 64; // DPadLeft
    }
    if b & 0x0008 != 0 {
        req |= 128; // DPadRight
    }
    let mut opt = 0u32;
    if b & 0x4000 != 0 {
        opt |= 1; // Context1 (X)
    }
    if b & 0x8000 != 0 {
        opt |= 2; // Context2 (Y)
    }
    if b & 0x0100 != 0 {
        opt |= 16; // PageUp (LeftShoulder)
    }
    if b & 0x0200 != 0 {
        opt |= 32; // PageDown (RightShoulder)
    }
    (req, opt)
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn gamepad_reading(this: usize, out: *mut u8) -> i32 {
        let Some(h) = STATE.detours.gamepad.get() else { return -1 };
        // SAFETY: Forwards the caller's `IGamepad::GetCurrentReading` arguments verbatim.
        let hr = unsafe { h.call(this, out) };
        if hr < 0 || out.is_null() {
            return hr;
        }
        match policy() {
            Policy::PassThrough => {}
            Policy::BlockAll => {
                // GamepadReading: Timestamp (u64, kept), Buttons (u32), pad, six doubles.
                // SAFETY: `out` is a non-null writable 64-byte `GamepadReading` buffer.
                unsafe { std::ptr::write_bytes(out.add(8), 0, 56) };
            }
            Policy::Virtual(snap) => {
                STATE.counters.reads.fetch_add(1, Ordering::Relaxed);
                first_use(
                    &GLOBALS.api_usage.wgi,
                    "Windows.Gaming.Input gamepads (its own controllers, the others at rest)",
                );
                // SAFETY: `out` is a non-null writable 64-byte `GamepadReading` buffer.
                let buf = unsafe { &mut *(out as *mut [u8; 64]) };
                let count = snap.effective_pad_count();
                let pad = if count > 1 {
                    match assign_multi_gamepad(this, count) {
                        Some(port) => own_pad_at(&snap, port),
                        None => VirtualPad::default(),
                    }
                } else {
                    let real_buttons = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
                    match STATE.gamepads.is(this) {
                        Some(false) => VirtualPad::default(),
                        Some(true) => {
                            let own = own_pad(&snap);
                            let own_btns = wgi_buttons(own.xinput_buttons());
                            if real_buttons != 0 || own_btns != 0 {
                                STATE.gamepads.learn(this, real_buttons, own_btns);
                            }
                            own
                        }
                        None => {
                            let one = the_one(this, std::time::Instant::now());
                            if !one && real_buttons == 0 {
                                VirtualPad::default()
                            } else {
                                let own = own_pad(&snap);
                                if real_buttons != 0 {
                                    STATE.gamepads.learn(
                                        this,
                                        real_buttons,
                                        wgi_buttons(own.xinput_buttons()),
                                    );
                                }
                                if STATE.gamepads.is(this).unwrap_or(one) {
                                    own
                                } else {
                                    VirtualPad::default()
                                }
                            }
                        }
                    }
                };
                let real_ts = u64::from_le_bytes([
                    buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
                ]);
                buf[0..8].copy_from_slice(&stamp(this, &pad, real_ts).to_le_bytes());
                pack_wgi_gamepad(&pad, buf);
            }
        }
        hr
    }
}

/// Effective vibration to forward to a COM gamepad: zeroed while `BlockAll` (overlay open).
pub(in crate::input) fn effective_vibration(v: Vibration, blocked: bool) -> Vibration {
    if blocked { Vibration::default() } else { v }
}

/// Whether an unlearnt WGI gamepad COM pointer `this` may fall back to shaking this copy's
/// XInput slot: allowed if no gamepad has claimed `STATE.one`, or if `this` is `STATE.one`.
pub(in crate::input) fn allow_unlearnt_vibration(this: usize, claimed_one: Option<usize>) -> bool {
    claimed_one.is_none_or(|other| other == this)
}

crate::sys::ffi::ffi_fn! {
    /// `Gamepad.Vibration = ...` in split screen: the copy's own controller shakes, no
    /// other: its physical gamepad once learnt, else its XInput slot (a virtual pad's
    /// player has nothing to shake).
    pub(super) unsafe extern "system" fn put_vibration(this: usize, v: Vibration) -> i32 {
        let Some(h) = STATE.detours.vibration.get() else { return 0 };
        let pol = policy();
        let blocked = pol == Policy::BlockAll;
        let snap = match pol {
            Policy::Virtual(snap) => snap,
            Policy::BlockAll => match topology() {
                Policy::Virtual(snap) => snap,
                _ => {
                    // SAFETY: Forwards the caller's `IGamepad::put_Vibration` arguments to the real method.
                    return unsafe { h.call(this, effective_vibration(v, blocked)) };
                }
            },
            Policy::PassThrough => {
                // SAFETY: Forwards the caller's `IGamepad::put_Vibration` arguments to the real method.
                return unsafe { h.call(this, effective_vibration(v, blocked)) };
            }
        };
        let motor = |x: f64| (x.clamp(0.0, 1.0) * 65535.0) as u16;
        if snap.effective_pad_count() > 1 {
            let port = {
                let g = super::super::lock_state(&STATE.multi_gamepads, "wgi::multi_gamepads");
                if g.0 == seat_stamp() {
                    g.1.iter().find(|(p, _, _)| *p == this).map(|(_, port, _)| *port)
                } else {
                    None
                }
            };
            if let Some(port) = port
                && let Some(pad) = snap.pad_at(port)
                && let Some(k) = pad.xinput_slot.filter(|_| pad.connected)
            {
                if blocked {
                    super::super::xinput::stop_rumble_slot(k.into());
                } else {
                    real_xinput_vibrate(k.into(), motor(v.left), motor(v.right));
                }
            }
            return 0;
        }
        match STATE.gamepads.is(this) {
            // SAFETY: `this` is learnt as this copy's own gamepad; forwards vibration to the real method.
            Some(true) => return unsafe { h.call(this, effective_vibration(v, blocked)) },
            // Explicitly another player's gamepad: never overwrite this copy's rumble.
            Some(false) => return 0,
            None => {}
        }
        let claimed_one = {
            let g = super::super::lock_state(&STATE.one, "wgi::one");
            g.map(|(other, _)| other)
        };
        if !allow_unlearnt_vibration(this, claimed_one) {
            return 0;
        }
        if let Some(k) = snap.pad.xinput_slot.filter(|_| snap.pad.connected) {
            if blocked {
                super::super::xinput::stop_rumble_slot(k.into());
            } else {
                real_xinput_vibrate(k.into(), motor(v.left), motor(v.right));
            }
        }
        crate::log_throttled!(1, |_| {
            log!("input: Windows.Gaming.Input vibration on a gamepad not learnt as this copy's: sent to its own XInput controller instead, if it has one");
        });
        0
    }
}

crate::sys::ffi::ffi_fn! {
    /// UINavigationReading: Timestamp (u64), RequiredButtons (u32), OptionalButtons (u32).
    /// The copy's own controller navigates (its physical one once learnt, else the first
    /// read, from the copy's controller); the others read no buttons.
    pub(super) unsafe extern "system" fn nav_reading(this: usize, out: *mut u8) -> i32 {
        let Some(h) = STATE.detours.nav.get() else { return -1 };
        // SAFETY: Forwards the caller's `IUINavigationController::GetCurrentReading` arguments verbatim.
        let hr = unsafe { h.call(this, out) };
        if hr < 0 || out.is_null() {
            return hr;
        }
        match policy() {
            Policy::PassThrough => {}
            // SAFETY: `out` is a non-null writable 16-byte `UINavigationReading` buffer.
            Policy::BlockAll => unsafe { std::ptr::write_bytes(out.add(8), 0, 8) },
            Policy::Virtual(snap) => {
                // SAFETY: `out` is a non-null writable 16-byte `UINavigationReading` buffer.
                let buf = unsafe { &mut *(out as *mut [u8; 16]) };
                let real_req = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
                let real_opt = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
                let real_mask = (real_req & 0xffff) | (real_opt << 16);
                let (req, opt) = if !snap.pad.connected {
                    (0, 0)
                } else {
                    match STATE.navs.is(this) {
                        Some(false) => (0, 0),
                        Some(true) => {
                            let own = nav_buttons(own_pad(&snap).xinput_buttons());
                            let own_mask = (own.0 & 0xffff) | (own.1 << 16);
                            if real_mask != 0 || own_mask != 0 {
                                STATE.navs.learn(this, real_mask, own_mask);
                            }
                            own
                        }
                        None => {
                            let one = nav_one(this, std::time::Instant::now());
                            if !one && real_mask == 0 {
                                (0, 0)
                            } else {
                                let own = nav_buttons(own_pad(&snap).xinput_buttons());
                                if real_mask != 0 {
                                    STATE.navs.learn(
                                        this,
                                        real_mask,
                                        (own.0 & 0xffff) | (own.1 << 16),
                                    );
                                }
                                if STATE.navs.is(this).unwrap_or(one) {
                                    own
                                } else {
                                    (0, 0)
                                }
                            }
                        }
                    }
                };
                buf[8..12].copy_from_slice(&req.to_le_bytes());
                buf[12..16].copy_from_slice(&opt.to_le_bytes());
            }
        }
        hr
    }
}

/// A reading of a specialised controller class (arcade stick, flight stick, racing wheel):
/// at rest while the overlay has the controllers (`BlockAll`), or in split screen when
/// this copy doesn't own a wheel or native HID controller; passes through for a copy
/// that was assigned one.
fn at_rest(
    slot: &DetourSlot<GamepadReading>,
    this: usize,
    out: *mut u8,
    is_wheel: bool,
    rest: impl FnOnce(*mut u8),
) -> i32 {
    slot.call_or(-1, |h| {
        // SAFETY: Forwards the caller's `GetCurrentReading` arguments verbatim to the real COM method.
        let hr = unsafe { h.call(this, out) };
        if hr >= 0 && !out.is_null() {
            let hold = match policy() {
                Policy::PassThrough => false,
                Policy::BlockAll => true,
                Policy::Virtual(snap) => {
                    if is_wheel && snap.wheel.connected {
                        false
                    } else {
                        !(snap.pad.connected && snap.pad.hid_key != 0)
                    }
                }
            };
            if hold {
                first_use(
                    &GLOBALS.api_usage.wgi_other,
                    "Windows.Gaming.Input arcade sticks, flight sticks or wheels (held at rest when not assigned to this copy)",
                );
                rest(out);
            }
        }
        hr
    })
}

crate::sys::ffi::ffi_fn! {
    /// ArcadeStickReading: Timestamp, Buttons.
    pub(super) unsafe extern "system" fn arcade_reading(this: usize, out: *mut u8) -> i32 {
        // SAFETY: `o` is a non-null writable `ArcadeStickReading` buffer of at least 12 bytes.
        at_rest(&STATE.detours.arcade, this, out, false, |o| unsafe {
            std::ptr::write_bytes(o.add(8), 0, 4);
        })
    }
}

crate::sys::ffi::ffi_fn! {
    /// FlightStickReading: Timestamp, Buttons, HatSwitch (0: centre), Roll, Pitch, Yaw,
    /// Throttle (doubles; 0 is centred, and the throttle closed).
    pub(super) unsafe extern "system" fn flight_reading(this: usize, out: *mut u8) -> i32 {
        // SAFETY: `o` is a non-null writable `FlightStickReading` buffer of at least 48 bytes.
        at_rest(&STATE.detours.flight, this, out, false, |o| unsafe {
            std::ptr::write_bytes(o.add(8), 0, 40);
        })
    }
}

crate::sys::ffi::ffi_fn! {
    /// RacingWheelReading: Timestamp, Buttons, PatternShifterGear (kept), Wheel, Throttle,
    /// Brake, Clutch, Handbrake (doubles: wheel centred, pedals up).
    pub(super) unsafe extern "system" fn wheel_reading(this: usize, out: *mut u8) -> i32 {
        // SAFETY: `o` is a non-null writable `RacingWheelReading` buffer of at least 56 bytes.
        at_rest(&STATE.detours.wheel, this, out, true, |o| unsafe {
            std::ptr::write_bytes(o.add(8), 0, 4);
            std::ptr::write_bytes(o.add(16), 0, 40);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wgi_buttons_and_nav_buttons_match_reference_tables_for_all_u16() {
        const WGI_MAP: [(u16, u32); 14] = [
            (0x0010, 0x0001),
            (0x0020, 0x0002),
            (0x1000, 0x0004),
            (0x2000, 0x0008),
            (0x4000, 0x0010),
            (0x8000, 0x0020),
            (0x0001, 0x0040),
            (0x0002, 0x0080),
            (0x0004, 0x0100),
            (0x0008, 0x0200),
            (0x0100, 0x0400),
            (0x0200, 0x0800),
            (0x0040, 0x1000),
            (0x0080, 0x2000),
        ];
        const REQ_MAP: [(u16, u32); 8] = [
            (0x0010, 1),
            (0x0020, 2),
            (0x1000, 4),
            (0x2000, 8),
            (0x0001, 16),
            (0x0002, 32),
            (0x0004, 64),
            (0x0008, 128),
        ];
        const OPT_MAP: [(u16, u32); 4] = [(0x4000, 1), (0x8000, 2), (0x0100, 16), (0x0200, 32)];
        let fold = |b: u16, map: &[(u16, u32)]| {
            map.iter()
                .filter(|(x, _)| b & x != 0)
                .fold(0u32, |acc, (_, w)| acc | w)
        };
        for b in 0..=u16::MAX {
            assert_eq!(wgi_buttons(b), fold(b, &WGI_MAP), "wgi_buttons({b:#06x})");
            assert_eq!(
                nav_buttons(b),
                (fold(b, &REQ_MAP), fold(b, &OPT_MAP)),
                "nav_buttons({b:#06x})"
            );
        }
    }
}
