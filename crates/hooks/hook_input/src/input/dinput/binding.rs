//! DirectInput joystick seat binding, XInput-side HID isolation, and ownership routing.

use std::sync::atomic::Ordering;

use peerparty_protocol::input_shm::{InputSnapshot, MAX_PADS_PER_INSTANCE, VirtualPad};

use super::state::{Dev, STATE, has_other_own_joystick, has_other_own_joystick_for_key};
use crate::input::{
    Policy, device, note_own_hid_read, own_hid_read, own_pad_at, seat_stamp, topology,
};
use crate::log;

/// Bitmask of XInput's eleven DirectInput-mapped joystick buttons (`super::pack::BTN_BITS`).
const BTN_MASK: u16 = 0x1000
    | 0x2000
    | 0x4000
    | 0x8000
    | 0x0100
    | 0x0200
    | 0x0020
    | 0x0010
    | 0x0040
    | 0x0080
    | 0x0400;

/// What joystick `d` reads in split screen: its own state (the copy's own HID
/// controller), the virtual pad, or rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Joy {
    Own,
    Pad(VirtualPad),
    Rest,
}

/// Whether `&IG_` (XInput-side) HID controllers can be filtered by `hid_key` under `snap`:
/// true when every connected XInput pad on this copy has its `&IG_` `hid_key` paired (or
/// when this copy has no XInput pads at all).
pub(super) fn xinput_isolated(snap: &InputSnapshot) -> bool {
    if !snap.any_pad_connected() {
        return true;
    }
    (0..snap.effective_pad_count()).all(|i| {
        snap.pad_at(i)
            .filter(|p| p.connected)
            .is_none_or(|p| p.xinput_slot.is_none() || p.hid_key != 0)
    })
}

/// Assigns DirectInput joystick `this` to an eligible controller port in `ports`
/// `(port_idx, VirtualPad, own_down_count)`, returning the bound `VirtualPad` if any.
pub(super) fn bound_port(
    this: usize,
    ports: &[(usize, VirtualPad, u32)],
    real_down: u32,
) -> Option<VirtualPad> {
    if ports.is_empty() {
        return None;
    }
    let stamp = seat_stamp();
    let mut guard = super::super::lock_state(&STATE.bound, "dinput::bound");
    if guard.stamp != stamp {
        guard.stamp = stamp;
        guard.entries.clear();
    }
    // Single-pad fast path: preserves exact live-input re-learning when 1 pad is seated.
    if let &[(port, pad, own_down)] = ports {
        let learnt = own_down > 0 && own_down == real_down;
        match guard.entries.first().copied() {
            Some((d, _, true)) => return (d == this).then_some(pad),
            Some((d, _, false)) if !learnt => return (d == this).then_some(pad),
            Some((d, _, false)) if d == this => {
                log!(
                    "input: DirectInput joystick {this:#x} carries this copy's controller (its buttons went down with the controller's)"
                );
                if let Some(first) = guard.entries.first_mut() {
                    *first = (d, port, true);
                }
                return Some(pad);
            }
            _ => {
                log!(
                    "input: DirectInput joystick {this:#x} carries this copy's controller ({})",
                    if learnt {
                        "its buttons went down with the controller's"
                    } else {
                        "the first one read"
                    }
                );
                guard.entries.clear();
                guard.entries.push((this, port, learnt));
                return Some(pad);
            }
        }
    }
    // Multi-pad path: map each distinct DirectInput joystick to a distinct eligible port.
    if let Some(&(_, port, _)) = guard.entries.iter().find(|(d, _, _)| *d == this) {
        return ports
            .iter()
            .find(|(p, _, _)| *p == port)
            .map(|(_, pad, _)| *pad);
    }
    if let Some(&(port, pad, own_down)) = ports
        .iter()
        .find(|(p, _, _)| !guard.entries.iter().any(|(_, used, _)| used == p))
    {
        let learnt = own_down > 0 && own_down == real_down;
        log!("input: DirectInput joystick {this:#x} bound to this copy's controller port {port}");
        guard.entries.push((this, port, learnt));
        return Some(pad);
    }
    None
}

#[cfg(test)]
pub(super) fn joystick(d: &Dev, snap: &InputSnapshot, real_down: u32) -> Joy {
    joystick_fields(d.this, d.hid, d.xinput_side, snap, real_down)
}

pub(super) fn joystick_fields(
    this: usize,
    hid: Option<device::Hid>,
    xinput_side: bool,
    snap: &InputSnapshot,
    real_down: u32,
) -> Joy {
    if let Some(h) = hid
        && let Some((port, own_key)) = device::own_pad_port(&h, snap)
    {
        if xinput_side {
            // Windows 10/11 suppresses HID/DirectInput reports to background windows for
            // modern Xbox GIP controllers (`xinputhid.sys`), while XInput/SHM still carries
            // live state. Serve this copy's `&IG_` joystick from the matching port's live
            // XInput/virtual pad instead of passing through a potentially silent HID buffer.
            if !STATE.log_once.xinput_side_pad.swap(true, Ordering::Relaxed) {
                log!(
                    "input: DirectInput XInput-side joystick {this:#x} (port {port}, HID {:04x}:{:04x}) served from live XInput/virtual pad",
                    h.vid,
                    h.pid
                );
            }
            return own_pad_at(snap, port).map_or(Joy::Rest, Joy::Pad);
        }
        note_own_hid_read(own_key);
        return Joy::Own;
    }
    let is_standby_carrier = this != 0 && this == STATE.standby_dev.load(Ordering::Relaxed);
    if is_standby_carrier && snap.any_pad_connected() {
        // Yield if the game already opened this copy's real own joystick on another handle.
        if has_other_own_joystick(this, snap) {
            return Joy::Rest;
        }
    }
    let others = !is_standby_carrier
        && hid.is_some_and(|h| device::is_others(&h, snap) && h.placed())
        && (!xinput_side || xinput_isolated(snap));
    if !snap.any_pad_connected() || others {
        return Joy::Rest;
    }
    let (eligible, eligible_len) = collect_eligible(snap, |raw_vp| {
        (raw_vp.xinput_slot.is_none() && own_hid_read(raw_vp.hid_key))
            || (raw_vp.hid_key != 0 && has_other_own_joystick_for_key(this, raw_vp.hid_key))
    });
    match bound_port(this, eligible.get(..eligible_len).unwrap_or(&[]), real_down) {
        Some(pad) => Joy::Pad(pad),
        None => Joy::Rest,
    }
}

fn collect_eligible(
    snap: &InputSnapshot,
    mut skip_port: impl FnMut(&VirtualPad) -> bool,
) -> ([(usize, VirtualPad, u32); MAX_PADS_PER_INSTANCE], usize) {
    let mut eligible = [(0usize, VirtualPad::default(), 0u32); MAX_PADS_PER_INSTANCE];
    let mut len = 0usize;
    for port in 0..snap.effective_pad_count() {
        let Some(slot) = eligible.get_mut(len) else {
            break;
        };
        if let Some(raw_vp) = snap.pad_at(port).filter(|p| p.connected) {
            if skip_port(raw_vp) {
                continue;
            }
            if let Some(pad) = own_pad_at(snap, port) {
                let own_down = (pad.xinput_buttons() & BTN_MASK).count_ones();
                *slot = (port, pad, own_down);
                len += 1;
            }
        }
    }
    (eligible, len)
}

/// Whether device `d` is the split-screen copy's own controller.
pub(super) fn is_own(d: &Dev) -> bool {
    matches!(topology(), Policy::Virtual(snap) if d.hid.is_some_and(|h| device::is_own(&h, &snap)))
}

#[cfg(test)]
mod tests {
    use super::super::pack::BTN_BITS;
    use super::*;

    #[test]
    fn btn_mask_matches_btn_bits_exhaustively() {
        let folded = BTN_BITS.iter().copied().fold(0u16, |acc, m| acc | m);
        assert_eq!(BTN_MASK, folded);
        assert_eq!(BTN_MASK, 0xF7F0);
        for buttons in 0..=u16::MAX {
            let expected = BTN_BITS.iter().filter(|m| buttons & **m != 0).count() as u32;
            let actual = (buttons & BTN_MASK).count_ones();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn collect_eligible_matches_vec_reference() {
        let mut snap = InputSnapshot {
            pad_count: MAX_PADS_PER_INSTANCE as u8,
            ..InputSnapshot::default()
        };
        for (i, slot) in snap.pads.iter_mut().enumerate() {
            slot.connected = i % 2 == 0;
            slot.buttons = if i == 2 {
                0x1000 | 0x0010 | 0x0001
            } else {
                0x2000
            };
            slot.hid_key = (i as u64) + 1;
        }
        let skip = |vp: &VirtualPad| vp.hid_key == 5;
        let (buf, len) = collect_eligible(&snap, skip);
        let mut expected = Vec::new();
        for port in 0..snap.effective_pad_count() {
            if let Some(raw_vp) = snap.pad_at(port).filter(|p| p.connected) {
                if skip(raw_vp) {
                    continue;
                }
                if let Some(pad) = own_pad_at(&snap, port) {
                    let own_down = BTN_BITS
                        .iter()
                        .filter(|m| pad.xinput_buttons() & **m != 0)
                        .count() as u32;
                    expected.push((port, pad, own_down));
                }
            }
        }
        assert_eq!(&buf[..len], expected.as_slice());
        assert_eq!(len, 3);
        assert_eq!(buf[1].2, 2);
    }
}
