//! Pure XInput state conversion and controller routing helpers.

use crate::input::{InputSnapshot, VirtualPad};

/// `XINPUT_STATE`'s bytes as a virtual pad on slot `slot`.
pub(in crate::input) fn pad_of_xinput(slot: u8, s: &[u8; 16]) -> VirtualPad {
    let &[
        p0,
        p1,
        p2,
        p3,
        b0,
        b1,
        lt,
        rt,
        lx0,
        lx1,
        ly0,
        ly1,
        rx0,
        rx1,
        ry0,
        ry1,
    ] = s;
    VirtualPad {
        connected: true,
        buttons: u32::from(u16::from_le_bytes([b0, b1])),
        left_trigger: lt,
        right_trigger: rt,
        thumb_lx: i16::from_le_bytes([lx0, lx1]),
        thumb_ly: i16::from_le_bytes([ly0, ly1]),
        thumb_rx: i16::from_le_bytes([rx0, rx1]),
        thumb_ry: i16::from_le_bytes([ry0, ry1]),
        packet_number: u32::from_le_bytes([p0, p1, p2, p3]),
        xinput_slot: Some(slot),
        non_xinput_slot: None,
        hid_key: 0,
        wgi_id: 0,
    }
}

/// Where a split-screen copy's XInput call for controller `pad` (`0..3`) goes:
/// a real XInput slot (called as it is), a virtual pad (HID or >4 Xbox WGI overflow),
/// a cloaked standby pad at rest (port 0 while unseated with `INPUT_FLAG_PAD_STANDBY`),
/// or absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::input) enum Route {
    Real(u32),
    Virtual,
    Standby,
    Absent,
}

pub(in crate::input) fn route_with(pad: u32, snap: &InputSnapshot, own_hid: u64) -> Route {
    if pad >= 4 {
        return Route::Absent;
    }
    let Some(vp) = snap.pad_at(pad as usize).filter(|p| p.connected) else {
        if pad == 0 && !snap.any_pad_connected() && snap.is_pad_standby() {
            return Route::Standby;
        }
        return Route::Absent;
    };
    match vp.xinput_slot {
        Some(k) => Route::Real(u32::from(k)),
        None if vp.hid_key != 0 && vp.hid_key == own_hid => Route::Absent,
        None => Route::Virtual,
    }
}
