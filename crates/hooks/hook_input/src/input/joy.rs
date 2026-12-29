//! Windows' oldest joystick calls (winmm.dll's `joyGetPos`, `joyGetPosEx`,
//! `joyGetDevCaps`), which some older games still poll. They number joysticks, with no
//! way to tell which device each is, so in a split-screen copy joystick 0 is the copy's
//! controller (the virtual pad) and the others aren't there; while the overlay has the
//! controllers they read at rest. Hooked by export when winmm.dll is there: nothing in it
//! is called from a load notification.

use std::sync::atomic::{AtomicBool, Ordering};

use peerparty_protocol::input_shm::{InputSnapshot, VirtualPad};

use super::{Policy, arm_detour, module, proc_addr};
use crate::log;
use crate::sys::detour::DetourSlot;

type GetPosEx = unsafe extern "system" fn(u32, *mut u32) -> u32;
type GetPos = unsafe extern "system" fn(u32, *mut u32) -> u32;
type GetDevCaps = unsafe extern "system" fn(usize, *mut u8, u32) -> u32;

struct JoyDetours {
    pos_ex: DetourSlot<GetPosEx>,
    pos: DetourSlot<GetPos>,
    caps_w: DetourSlot<GetDevCaps>,
    caps_a: DetourSlot<GetDevCaps>,
}

impl JoyDetours {
    const fn new() -> Self {
        Self {
            pos_ex: DetourSlot::new(),
            pos: DetourSlot::new(),
            caps_w: DetourSlot::new(),
            caps_a: DetourSlot::new(),
        }
    }
}

static DETOURS: JoyDetours = JoyDetours::new();

const JOYERR_NOERROR: u32 = 0;
const JOYERR_UNPLUGGED: u32 = 167;
/// `JOY_POVCENTERED`.
const POV_CENTRED: u32 = 0xFFFF;

pub(super) fn module_loaded() -> usize {
    let Some(m) = module("winmm.dll") else {
        return 0;
    };
    let mut n = 0;
    if let Some(a) = proc_addr(m, c"joyGetPosEx".as_ptr().cast()) {
        n += arm_detour(&DETOURS.pos_ex, a, get_pos_ex as GetPosEx, "joyGetPosEx");
    }
    if let Some(a) = proc_addr(m, c"joyGetPos".as_ptr().cast()) {
        n += arm_detour(&DETOURS.pos, a, get_pos as GetPos, "joyGetPos");
    }
    if let Some(a) = proc_addr(m, c"joyGetDevCapsW".as_ptr().cast()) {
        n += arm_detour(&DETOURS.caps_w, a, caps_w as GetDevCaps, "joyGetDevCapsW");
    }
    if let Some(a) = proc_addr(m, c"joyGetDevCapsA".as_ptr().cast()) {
        n += arm_detour(&DETOURS.caps_a, a, caps_a as GetDevCaps, "joyGetDevCapsA");
    }
    n
}

/// What joystick `id` is now: as it is, the virtual pad, at rest, or not there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Joy {
    Real,
    Pad(VirtualPad),
    Rest,
    Absent,
}

fn which_for(id: u32, snap: &InputSnapshot, pol: &Policy) -> Joy {
    match (snap.pad_at(id as usize).filter(|p| p.connected), pol) {
        (Some(pad), Policy::Virtual(_)) => Joy::Pad(*pad),
        // The overlay has the controllers: the copy's own at rest.
        (Some(_), _) => Joy::Rest,
        (None, _) if id == 0 && !snap.any_pad_connected() && snap.is_pad_standby() => Joy::Rest,
        _ => Joy::Absent,
    }
}

fn which(id: u32) -> Joy {
    match super::topology() {
        Policy::PassThrough => Joy::Real,
        Policy::BlockAll => Joy::Rest,
        Policy::Virtual(snap) => {
            super::GLOBALS
                .raw_counters
                .winmm_probes
                .fetch_add(1, Ordering::Relaxed);
            super::first_use(
                &super::GLOBALS.api_usage.winmm,
                "winmm joysticks (this copy's assigned controllers, the others aren't there)",
            );
            let joy = which_for(id, &snap, &super::policy());
            if joy == Joy::Rest && id == 0 && !snap.any_pad_connected() && snap.is_pad_standby() {
                static TOLD: AtomicBool = AtomicBool::new(false);
                if !TOLD.swap(true, Ordering::Relaxed) {
                    log!(
                        "input: winmm joystick 0 serving cloaked standby pad at rest until a controller claims this seat"
                    );
                }
            }
            joy
        }
    }
}

/// A 0..65535 axis from a -1..1 value.
fn axis(norm: f64) -> u32 {
    ((norm.clamp(-1.0, 1.0) + 1.0) * 32767.5).round() as u32
}

/// `JOYINFOEX`'s words from `dwXpos` on: X, Y, Z, R, U, V, buttons, button number, POV.
pub(super) fn pack_ex(pad: Option<&VirtualPad>) -> [u32; 9] {
    let Some(p) = pad else {
        return [32767, 32767, 32767, 32767, 32767, 32767, 0, 0, POV_CENTRED];
    };
    let b = p.xinput_buttons();
    const ORDER: [u16; 10] = [
        0x1000, 0x2000, 0x4000, 0x8000, 0x0100, 0x0200, 0x0020, 0x0010, 0x0040, 0x0080,
    ];
    let buttons = ORDER
        .iter()
        .enumerate()
        .filter(|(_, m)| b & **m != 0)
        .fold(0u32, |acc, (i, _)| acc | (1 << i));
    let pov = match (b & 1 != 0, b & 2 != 0, b & 4 != 0, b & 8 != 0) {
        (true, false, false, false) => 0,
        (true, false, false, true) => 4500,
        (false, false, false, true) => 9000,
        (false, true, false, true) => 13500,
        (false, true, false, false) => 18000,
        (false, true, true, false) => 22500,
        (false, false, true, false) => 27000,
        (true, false, true, false) => 31500,
        _ => POV_CENTRED,
    };
    [
        axis(f64::from(p.thumb_lx) / 32767.0),
        axis(-f64::from(p.thumb_ly) / 32767.0),
        axis((f64::from(p.left_trigger) - f64::from(p.right_trigger)) / 255.0),
        axis(f64::from(p.thumb_rx) / 32767.0),
        axis(-f64::from(p.thumb_ry) / 32767.0),
        32767,
        buttons,
        buttons.count_ones(),
        pov,
    ]
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_pos_ex(id: u32, info: *mut u32) -> u32 {
        let Some(h) = DETOURS.pos_ex.get() else { return JOYERR_UNPLUGGED };
        let joy = which(id);
        match joy {
            // SAFETY: Forwards the caller's `joyGetPosEx` arguments verbatim to the real entry point.
            Joy::Real => unsafe { h.call(id, info) },
            Joy::Absent => JOYERR_UNPLUGGED,
            Joy::Rest | Joy::Pad(_) => {
                // JOYINFOEX: dwSize, dwFlags, then the words `pack_ex` fills.
                // SAFETY: Caller passes a valid `JOYINFOEX*` (or null); if null or too small, forward verbatim.
                if info.is_null() || unsafe { *info } < 52 {
                    // SAFETY: Forwards the caller's `joyGetPosEx` arguments verbatim.
                    return unsafe { h.call(id, info) };
                }
                let words = pack_ex(match &joy {
                    Joy::Pad(p) => Some(p),
                    _ => None,
                });
                for (i, w) in words.into_iter().enumerate() {
                    // SAFETY: `*info >= 52` guarantees indices `2..11` (bytes `8..44`) are within `JOYINFOEX`.
                    unsafe { *info.add(2 + i) = w };
                }
                JOYERR_NOERROR
            }
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_pos(id: u32, info: *mut u32) -> u32 {
        let Some(h) = DETOURS.pos.get() else { return JOYERR_UNPLUGGED };
        let joy = which(id);
        match joy {
            // SAFETY: Forwards the caller's `joyGetPos` arguments verbatim to the real entry point.
            Joy::Real => unsafe { h.call(id, info) },
            Joy::Absent => JOYERR_UNPLUGGED,
            Joy::Rest | Joy::Pad(_) => {
                if info.is_null() {
                    // SAFETY: Forwards the null pointer to the real `joyGetPos` for its standard error code.
                    return unsafe { h.call(id, info) };
                }
                let w = pack_ex(match &joy {
                    Joy::Pad(p) => Some(p),
                    _ => None,
                });
                // JOYINFO: X, Y, Z, buttons (the first four).
                for (i, v) in [w[0], w[1], w[2], w[6] & 0xF].into_iter().enumerate() {
                    // SAFETY: Non-null `info` points to a writable `JOYINFO` (4 `u32` words).
                    unsafe { *info.add(i) = v };
                }
                JOYERR_NOERROR
            }
        }
    }
}

/// Fills a minimal standard `JOYCAPSW` (728 B) or `JOYCAPSA` (404 B) structure for a
/// standby gamepad when Windows currently has no physical joystick at slot 0.
fn fill_standby_caps(out: *mut u8, size: u32, wide: bool) -> bool {
    // JOYCAPSA: wMid(0), wPid(2), szPname[32](4..36), wXmin..wZmax(36..60), wNumButtons(60),
    // wPeriodMin(64), wPeriodMax(68), wRmin..wVmax(72..96), wCaps(96), wMaxAxes(100),
    // wNumAxes(104), wMaxButtons(108), ... (total 404).
    // JOYCAPSW: szPname is [u16; 32] (4..68), so numeric fields shift by +32 (total 728).
    let (min_size, base) = if wide {
        (728usize, 68usize)
    } else {
        (404usize, 36usize)
    };
    if out.is_null() || (size as usize) < min_size {
        return false;
    }
    // SAFETY: Caller passes a writable `JOYCAPS` buffer of at least `size` bytes (`size >= min_size`).
    let buf = unsafe { std::slice::from_raw_parts_mut(out, size as usize) };
    buf.fill(0);
    // Microsoft Xbox 360 Controller VID/PID.
    if let Some(dst) = buf.get_mut(0..2) {
        dst.copy_from_slice(&0x045Eu16.to_le_bytes());
    }
    if let Some(dst) = buf.get_mut(2..4) {
        dst.copy_from_slice(&0x028Eu16.to_le_bytes());
    }
    let name = b"Controller (XBOX 360 For Windows)";
    if wide {
        for (i, &b) in name.iter().take(31).enumerate() {
            if let Some(dst) = buf.get_mut(4 + i * 2..6 + i * 2) {
                dst.copy_from_slice(&u16::from(b).to_le_bytes());
            }
        }
    } else {
        for (i, &b) in name.iter().take(31).enumerate() {
            if let Some(dst) = buf.get_mut(4 + i) {
                *dst = b;
            }
        }
    }
    let put = |buf: &mut [u8], off: usize, val: u32| {
        if let Some(dst) = buf.get_mut(off..off + 4) {
            dst.copy_from_slice(&val.to_le_bytes());
        }
    };
    // X, Y, Z min/max = 0..65535
    for axis in 0..3 {
        put(buf, base + axis * 8, 0);
        put(buf, base + axis * 8 + 4, 65535);
    }
    put(buf, base + 24, 10); // wNumButtons
    put(buf, base + 28, 10); // wPeriodMin
    put(buf, base + 32, 1000); // wPeriodMax
    // R, U, V min/max = 0..65535
    for axis in 0..3 {
        put(buf, base + 36 + axis * 8, 0);
        put(buf, base + 36 + axis * 8 + 4, 65535);
    }
    // JOYCAPS_HASZ | JOYCAPS_HASR | JOYCAPS_HASU | JOYCAPS_HASPOV | JOYCAPS_POV4DIR
    put(buf, base + 60, 0x01 | 0x02 | 0x04 | 0x10 | 0x20);
    put(buf, base + 64, 6); // wMaxAxes
    put(buf, base + 68, 5); // wNumAxes
    put(buf, base + 72, 32); // wMaxButtons
    true
}

fn caps_id(id: usize) -> Option<u32> {
    u32::try_from(id).ok()
}

/// `joyGetDevCaps`' first argument is a `UINT_PTR` id (`WAVE_MAPPER`-style -1 asks for
/// the joystick control panel's: left alone).
fn caps(slot: &DetourSlot<GetDevCaps>, id: usize, caps: *mut u8, size: u32, wide: bool) -> u32 {
    slot.call_or(JOYERR_UNPLUGGED, |h| {
        if id != usize::MAX {
            let Some(id_u32) = caps_id(id) else {
                return JOYERR_UNPLUGGED;
            };
            let joy = which(id_u32);
            if joy == Joy::Absent {
                return JOYERR_UNPLUGGED;
            }
            // SAFETY: Forwards the caller's `joyGetDevCaps` arguments verbatim to the real entry point.
            let rc = unsafe { h.call(id, caps, size) };
            if rc != JOYERR_NOERROR
                && matches!(joy, Joy::Rest | Joy::Pad(_))
                && fill_standby_caps(caps, size, wide)
            {
                return JOYERR_NOERROR;
            }
            return rc;
        }
        // SAFETY: Forwards the `UINT_PTR(-1)` control-panel query verbatim to the real entry point.
        unsafe { h.call(id, caps, size) }
    })
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn caps_w(id: usize, out: *mut u8, size: u32) -> u32 {
        caps(&DETOURS.caps_w, id, out, size, true)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn caps_a(id: usize, out: *mut u8, size: u32) -> u32 {
        caps(&DETOURS.caps_a, id, out, size, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_winmm_joystick_reads_the_pad() {
        assert_eq!(
            pack_ex(None),
            [32767, 32767, 32767, 32767, 32767, 32767, 0, 0, POV_CENTRED]
        );
        let pad = VirtualPad {
            connected: true,
            buttons: 0x1000 | 0x2000 | 0x0008,
            thumb_lx: 32767,
            thumb_ly: 32767,
            ..Default::default()
        };
        let w = pack_ex(Some(&pad));
        assert_eq!((w[0], w[1]), (65535, 0), "right, and up (Y grows down)");
        assert_eq!(
            (w[6], w[7], w[8]),
            (0b11, 2, 9000),
            "A and B, the d-pad right"
        );
    }

    #[test]
    fn winmm_standby_reports_port_zero_at_rest() {
        let standby = InputSnapshot {
            mode: peerparty_protocol::input_shm::InputMode::Virtual,
            flags: peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY,
            ..Default::default()
        };
        let pol = Policy::Virtual(standby);
        assert_eq!(which_for(0, &standby, &pol), Joy::Rest);
        assert_eq!(which_for(1, &standby, &pol), Joy::Absent);
        let plain = InputSnapshot {
            mode: peerparty_protocol::input_shm::InputMode::Virtual,
            ..Default::default()
        };
        assert_eq!(which_for(0, &plain, &Policy::Virtual(plain)), Joy::Absent);
    }

    #[test]
    fn caps_id_rejects_out_of_range_values() {
        assert_eq!(caps_id(0), Some(0));
        assert_eq!(caps_id(u32::MAX as usize), Some(u32::MAX));
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(caps_id(0x1_0000_0000), None);
            assert_eq!(caps_id(usize::MAX), None);
        }
    }
}
