use std::sync::atomic::Ordering;

use peerparty_protocol::input_shm::{InputSnapshot, VirtualKeyboard, VirtualMouse, VirtualPad};

use super::abi::{
    DISCL_BACKGROUND, DISCL_EXCLUSIVE, DISCL_FOREGROUND, DISCL_NONEXCLUSIVE, DISCL_NOWINKEY,
    DataFormat, ObjFormat,
};
use super::binding::{Joy, bound_port, joystick};
use super::device_hooks::{background_level, shared_level};
use super::format::{is_keyboard_format, is_mouse_format, parse_format, standard_joystick};
use super::hooks::{allow_dinput_carrier_anchor, is_enum_joystick_candidate};
use super::pack::{
    apply_keyboard_state, buttons_down, emit_joystick_events, emit_pinned_keyboard_events,
    emit_pinned_mouse_events, keep_events, middle, pack, pack_keyboard, pack_mouse_state,
};
use super::state::{
    COUNTERS, Dev, Kind, MouseLast, Obj, STATE, What, allow_standby_guid, probe_dev,
};
use crate::input::{device, guid};

#[test]
fn dinput_joysticks_read_centred() {
    assert_eq!(middle(0, 65535), 32767);
    assert_eq!(middle(-1000, 1000), 0);
    assert_eq!(middle(i32::MIN, i32::MAX), 0);
    for size in [80u32, 272] {
        let f = standard_joystick(size).unwrap();
        let mut ranges = vec![None; f.objs.len()];
        ranges[0] = Some((0, 65535));
        ranges[1] = Some((0, 65535));
        ranges[3] = Some((-1000, 1000));
        ranges[4] = Some((-5, -5 + 2));
        let mut s = vec![0xAAu8; size as usize];
        pack(&f, &ranges, &mut s, None);
        let int = |o: usize| i32::from_le_bytes(s[o..o + 4].try_into().unwrap());
        assert_eq!([int(0), int(4), int(12), int(16)], [32767, 32767, 0, -4]);
        assert_eq!(
            int(8),
            32767,
            "an axis with no range asked: the default one's middle"
        );
        assert!((0..4).all(|k| int(32 + k * 4) == -1), "hats centred");
        assert!(s[48..].iter().all(|b| *b == 0), "buttons up, the rest 0");
    }
}

#[test]
fn a_virtual_pad_packs_into_any_format() {
    let pad = VirtualPad {
        connected: true,
        buttons: 0x1000 | 0x0001 | 0x0008, // A + D-pad Up-Right
        left_trigger: 200,
        right_trigger: 50,
        thumb_lx: 32767,
        thumb_ly: 32767,
        thumb_rx: -32767,
        ..Default::default()
    };
    let f = standard_joystick(80).unwrap();
    let mut ranges = vec![None; f.objs.len()];
    ranges[3] = Some((-1000, 1000));
    let mut di = vec![0u8; 80];
    pack(&f, &ranges, &mut di, Some(&pad));
    let int = |o: usize| i32::from_le_bytes(di[o..o + 4].try_into().unwrap());
    assert_eq!(int(0), 65535, "LX right");
    assert_eq!(int(4), 0, "LY up (inverted in DI)");
    assert_eq!(int(12), -1000, "RX left");
    assert_eq!(int(32), 4500, "NE POV hat");
    assert_eq!((di[48], di[49]), (0x80, 0), "A down, B up");
    assert_eq!(buttons_down(&f, &di), 1);

    // A format of the game's own: buttons first, then an axis named by type alone,
    // then the Y axis by GUID, a hat at the end.
    let y = guid(
        0xA36D02E1,
        0xC9F3,
        0x11CF,
        [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00],
    );
    let pov = guid(
        0xA36D02F2,
        0xC9F3,
        0x11CF,
        [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00],
    );
    let objs = [
        ObjFormat {
            guid: std::ptr::null(),
            ofs: 0,
            ty: 0x0C | 0x00FF_FF00,
            flags: 0,
        },
        ObjFormat {
            guid: std::ptr::null(),
            ofs: 1,
            ty: 0x0C | 0x00FF_FF00,
            flags: 0,
        },
        ObjFormat {
            guid: std::ptr::null(),
            ofs: 4,
            ty: 0x03 | 0x00FF_FF00,
            flags: 0,
        },
        ObjFormat {
            guid: &y,
            ofs: 8,
            ty: 0x03 | 0x00FF_FF00,
            flags: 0,
        },
        ObjFormat {
            guid: &pov,
            ofs: 12,
            ty: 0x10 | 0x00FF_FF00,
            flags: 0,
        },
        ObjFormat {
            guid: std::ptr::null(),
            ofs: 30,
            ty: 0x03,
            flags: 0,
        },
    ];
    let df = DataFormat {
        size: 24 + size_of::<usize>() as u32,
        obj_size: size_of::<ObjFormat>() as u32,
        flags: 1,
        data_size: 16,
        num_objs: objs.len() as u32,
        objs: objs.as_ptr(),
    };
    let f = parse_format(&df).unwrap();
    assert_eq!(
        f.objs,
        vec![
            Obj {
                ofs: 0,
                what: What::Button(0),
            },
            Obj {
                ofs: 1,
                what: What::Button(1),
            },
            Obj {
                ofs: 4,
                what: What::Axis(0),
            },
            Obj {
                ofs: 8,
                what: What::Axis(1),
            },
            Obj {
                ofs: 12,
                what: What::Pov(0),
            },
        ],
        "the axis past the data's end is left out"
    );
    let mut s = vec![0u8; 16];
    pack(&f, &[None; 5], &mut s, Some(&pad));
    assert_eq!((s[0], s[1]), (0x80, 0));
    assert_eq!(i32::from_le_bytes(s[4..8].try_into().unwrap()), 65535);
    assert_eq!(u32::from_le_bytes(s[12..16].try_into().unwrap()), 4500);
}

#[test]
fn buffered_events_are_filtered_in_place() {
    // Three keyboard events of 24 bytes: A down, A up, B down.
    let mut buf = vec![0u8; 72];
    for (i, (ofs, v)) in [(0x1Eu32, 0x80u32), (0x1E, 0), (0x30, 0x80)]
        .into_iter()
        .enumerate()
    {
        buf[i * 24..i * 24 + 4].copy_from_slice(&ofs.to_le_bytes());
        buf[i * 24 + 4..i * 24 + 8].copy_from_slice(&v.to_le_bytes());
        buf[i * 24 + 12] = i as u8;
    }
    let kept = keep_events(buf.as_mut_ptr(), 24, 3, |_, v| v & 0x80 == 0);
    assert_eq!(kept, 1, "the release alone");
    assert_eq!(
        (u32::from_le_bytes(buf[0..4].try_into().unwrap()), buf[12]),
        (0x1E, 1)
    );
}

/// DirectInput's foreground access becomes background access in a split-screen
/// copy; a keyboard or mouse can't stay exclusive there.
#[test]
fn dinput_asks_for_the_background() {
    assert_eq!(
        background_level(DISCL_EXCLUSIVE | DISCL_FOREGROUND, false),
        DISCL_EXCLUSIVE | DISCL_BACKGROUND,
        "a joystick keeps exclusive (force feedback needs it)"
    );
    assert_eq!(
        background_level(DISCL_EXCLUSIVE | DISCL_FOREGROUND | DISCL_NOWINKEY, true),
        DISCL_NONEXCLUSIVE | DISCL_BACKGROUND
    );
    assert_eq!(
        background_level(DISCL_NONEXCLUSIVE | DISCL_FOREGROUND, true),
        DISCL_NONEXCLUSIVE | DISCL_BACKGROUND
    );
    assert_eq!(
        background_level(DISCL_NONEXCLUSIVE | DISCL_BACKGROUND, true),
        DISCL_NONEXCLUSIVE | DISCL_BACKGROUND,
        "background already"
    );
    assert_eq!(
        shared_level(DISCL_EXCLUSIVE | DISCL_BACKGROUND),
        DISCL_NONEXCLUSIVE | DISCL_BACKGROUND,
        "another player's joystick is shared"
    );
}

#[test]
fn extended_keys_get_their_dinput_codes() {
    let mut kb = VirtualKeyboard {
        active: true,
        ..Default::default()
    };
    for vk in [0x25u8, 0xA3, 0x20, 0x13] {
        kb.set(vk, true); // Left, right Ctrl, Space, Pause
    }
    let mut s = [0u8; 256];
    pack_keyboard(&mut s, &kb);
    let down: Vec<usize> = (0..256).filter(|i| s[*i] != 0).collect();
    // DIK_SPACE 0x39, DIK_RCONTROL 0x9D, DIK_PAUSE 0xC5, DIK_LEFT 0xCB.
    assert_eq!(down, vec![0x39, 0x9D, 0xC5, 0xCB]);
}

#[test]
fn keyboard_state_preserves_focused_buffer_and_clears_unfocused() {
    let mut kb = VirtualKeyboard {
        active: true,
        ..Default::default()
    };
    kb.set(0x20, true); // Space -> DIK_SPACE (0x39)

    // Custom-sized keyboard buffer stays intact while focused, cleared when unfocused.
    let mut custom = [0u8; 64];
    custom[7] = 0x80;
    apply_keyboard_state(&mut custom, &kb);
    assert_eq!(custom[7], 0x80);
    apply_keyboard_state(&mut custom, &VirtualKeyboard::default());
    assert_eq!(custom[7], 0);

    // Standard 256-byte buffer keeps DirectInput's own pressed keys without overwriting.
    let mut standard = [0u8; 256];
    standard[0x11] = 0x80;
    apply_keyboard_state(&mut standard, &kb);
    assert_eq!(standard[0x11], 0x80);
    assert_eq!(standard[0x39], 0);

    // Empty 256-byte buffer falls back to virtual keyboard state.
    let mut empty = [0u8; 256];
    apply_keyboard_state(&mut empty, &kb);
    assert_eq!(empty[0x39], 0x80);

    // Dedicated pinned keyboard (`device_key != 0`) replaces the buffer completely so
    // keys pressed on other keyboards never leak through.
    let mut pinned_kb = VirtualKeyboard {
        active: true,
        device_key: 0xdeadbeef,
        ..Default::default()
    };
    pinned_kb.set(0x20, true);
    let mut other_kb_buf = [0u8; 256];
    other_kb_buf[0x11] = 0x80; // W held on someone else's keyboard
    apply_keyboard_state(&mut other_kb_buf, &pinned_kb);
    assert_eq!(other_kb_buf[0x11], 0, "other keyboard's key is cleared");
    assert_eq!(
        other_kb_buf[0x39], 0x80,
        "only pinned keyboard's key is reported"
    );

    // Pinned DirectInput mouse packs incremental delta and buttons.
    let m1 = VirtualMouse {
        active: true,
        delta_x: 10,
        delta_y: -5,
        wheel_delta: 120,
        buttons: 0b00101, // left + middle
        device_key: 0x1234,
        ..Default::default()
    };
    let mut mbuf = [0u8; 20];
    let prev = pack_mouse_state(&mut mbuf, &m1, None);
    assert_eq!(
        i32::from_le_bytes(mbuf[0..4].try_into().unwrap()),
        0,
        "first poll establishes baseline"
    );
    assert_eq!(mbuf[12], 0x80);
    assert_eq!(mbuf[13], 0);
    assert_eq!(mbuf[14], 0x80);
    let m2 = VirtualMouse {
        delta_x: 25,
        delta_y: -15,
        wheel_delta: 240,
        ..m1
    };
    let _ = pack_mouse_state(&mut mbuf, &m2, Some(prev));
    assert_eq!(i32::from_le_bytes(mbuf[0..4].try_into().unwrap()), 15);
    assert_eq!(i32::from_le_bytes(mbuf[4..8].try_into().unwrap()), -10);
    assert_eq!(i32::from_le_bytes(mbuf[8..12].try_into().unwrap()), 120);
}

#[test]
fn the_first_joystick_read_carries_the_pad_until_the_right_one_shows() {
    // `STATE` is process-wide and `bound_port` drops its bindings when the seat stamp moves,
    // which the seat tests in `input` do: take turns with them.
    let _turn = crate::overlay::test_turn();
    STATE.reset();
    let one = |own_down| {
        vec![(
            0,
            VirtualPad {
                connected: true,
                ..Default::default()
            },
            own_down,
        )]
    };
    assert!(bound_port(0xA, &one(0), 0).is_some(), "the first one read");
    assert!(bound_port(0xB, &one(0), 0).is_none());
    assert!(
        bound_port(0xB, &one(2), 1).is_none(),
        "its buttons don't match the controller's"
    );
    assert!(
        bound_port(0xB, &one(2), 2).is_some(),
        "its buttons went down with the controller's: learnt"
    );
    assert!(bound_port(0xA, &one(1), 1).is_none(), "learnt holds");
    // Multi-pad: 2 controllers in one copy bind to 2 distinct DirectInput joysticks; a 3rd rests.
    STATE.reset();
    let p0 = VirtualPad {
        connected: true,
        buttons: 0x1000,
        ..Default::default()
    };
    let p1 = VirtualPad {
        connected: true,
        buttons: 0x2000,
        ..Default::default()
    };
    let two = vec![(0, p0, 1), (1, p1, 1)];
    assert_eq!(bound_port(0xA, &two, 0), Some(p0));
    assert_eq!(bound_port(0xB, &two, 0), Some(p1));
    assert_eq!(bound_port(0xC, &two, 0), None, "third joystick rests");
    STATE.reset();
}

#[test]
fn standby_carrier_rests_unseated_then_carries_claimed_pad() {
    // `STATE` is process-wide and `bound_port` drops its bindings when the seat stamp moves,
    // which the seat tests in `input` do: take turns with them.
    let _turn = crate::overlay::test_turn();
    STATE.reset();
    let dev_ptr = 0xDEAD_BEEFusize;
    STATE.standby_dev.store(dev_ptr, Ordering::Relaxed);
    let d = Dev {
        this: dev_ptr,
        kind: Kind::Joystick,
        dev_type: 0x15,
        hid: Some(device::Hid {
            vid: 0x045e,
            pid: 0x028e,
            key: 0,
            inst: 0x1111,
            controller: true,
        }),
        xinput_side: true,
        format: None,
        ranges: None,
        last: None,
        last_mouse: None,
    };
    let standby = InputSnapshot {
        mode: peerparty_protocol::input_shm::InputMode::Virtual,
        flags: peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY,
        ..Default::default()
    };
    assert_eq!(
        joystick(&d, &standby, 0),
        Joy::Rest,
        "unseated standby carrier reads at rest"
    );

    // Once another controller (e.g. virtual/HID pad) claims the seat, the already-opened
    // standby carrier binds as `Joy::Pad(port 0)`.
    let pad = VirtualPad {
        connected: true,
        buttons: 0x1000,
        xinput_slot: None,
        hid_key: 0x2222,
        ..Default::default()
    };
    let claimed = InputSnapshot {
        mode: peerparty_protocol::input_shm::InputMode::Virtual,
        ..Default::default()
    }
    .with_pads(&[pad]);
    assert_eq!(joystick(&d, &claimed, 0), Joy::Pad(pad));

    STATE.reset();
}

#[test]
fn state_reset_clears_runtime_state_and_counters() {
    let _turn = crate::overlay::test_turn();
    STATE.reset();
    STATE.standby_dev.store(0x1234, Ordering::Relaxed);
    assert!(allow_standby_guid(&[7u8; 16]));
    COUNTERS.held.store(9, Ordering::Relaxed);
    COUNTERS.reads.store(4, Ordering::Relaxed);
    STATE.log_once.state_kb.store(true, Ordering::Relaxed);
    STATE.reset();

    assert_eq!(STATE.standby_dev.load(Ordering::Relaxed), 0);
    assert!(STATE.standby_guid.lock().is_none());
    assert!(STATE.devs.lock().is_empty());
    assert!(STATE.bound.lock().entries.is_empty());
    assert_eq!(COUNTERS.held.load(Ordering::Relaxed), 0);
    assert_eq!(COUNTERS.reads.load(Ordering::Relaxed), 0);
    assert!(!STATE.log_once.state_kb.load(Ordering::Relaxed));
}

#[test]
fn parse_format_rejects_overflowing_offset_and_saturates_povs() {
    let mut pov_guid = [0u8; 16];
    pov_guid[0..4].copy_from_slice(&0xA36D_02F2u32.to_le_bytes());
    let mut objs = vec![ObjFormat {
        guid: &pov_guid,
        ofs: u32::MAX - 1,
        ty: 0,
        flags: 0,
    }];
    for i in 0..260u32 {
        objs.push(ObjFormat {
            guid: &pov_guid,
            ofs: i * 4,
            ty: 0,
            flags: 0,
        });
    }
    let df = DataFormat {
        size: size_of::<DataFormat>() as u32,
        obj_size: size_of::<ObjFormat>() as u32,
        flags: 0,
        data_size: 260 * 4,
        num_objs: objs.len() as u32,
        objs: objs.as_ptr(),
    };
    let f = parse_format(&df).unwrap();
    assert!(
        !f.objs.iter().any(|o| o.ofs == u32::MAX - 1),
        "overflowing offset must be rejected"
    );
    assert_eq!(f.objs.len(), 260);
}

#[test]
fn parse_format_deduplicates_dijoystate2_axis_blocks() {
    let mk_guid = |d1: u32| {
        let mut g = [0u8; 16];
        g[0..4].copy_from_slice(&d1.to_le_bytes());
        g
    };
    let axis_guids = [
        mk_guid(0xA36D_02E0), // X
        mk_guid(0xA36D_02E1), // Y
        mk_guid(0xA36D_02E2), // Z
        mk_guid(0xA36D_02F4), // Rx
        mk_guid(0xA36D_02F5), // Ry
        mk_guid(0xA36D_02E3), // Rz
        mk_guid(0xA36D_02E4), // Slider 0
        mk_guid(0xA36D_02E4), // Slider 1
    ];
    let pov_guid = mk_guid(0xA36D_02F2);
    let btn_guid = mk_guid(0xA36D_02F0);

    let mut objs = Vec::new();
    // Position (0..32), velocity (176..208), acceleration (208..240), force (240..272).
    for base in [0u32, 176, 208, 240] {
        for (i, g) in axis_guids.iter().enumerate() {
            objs.push(ObjFormat {
                guid: g,
                ofs: base + (i as u32) * 4,
                ty: 0x03 | 0x00FF_FF00,
                flags: 0,
            });
        }
    }
    objs.push(ObjFormat {
        guid: &pov_guid,
        ofs: 32,
        ty: 0x10 | 0x00FF_FF00,
        flags: 0,
    });
    objs.push(ObjFormat {
        guid: &btn_guid,
        ofs: 48,
        ty: 0x0C | 0x00FF_FF00,
        flags: 0,
    });

    let df = DataFormat {
        size: size_of::<DataFormat>() as u32,
        obj_size: size_of::<ObjFormat>() as u32,
        flags: 1,
        data_size: 272,
        num_objs: objs.len() as u32,
        objs: objs.as_ptr(),
    };
    let f = parse_format(&df).unwrap();
    let axes: Vec<(u32, u8)> = f
        .objs
        .iter()
        .filter_map(|o| match o.what {
            What::Axis(n) => Some((o.ofs, n)),
            _ => None,
        })
        .collect();
    assert_eq!(
        axes,
        vec![
            (0, 0),
            (4, 1),
            (8, 2),
            (12, 3),
            (16, 4),
            (20, 5),
            (24, 6),
            (28, 7),
        ],
        "only the first (position) block of DIJOYSTATE2 axes should be recorded"
    );
    assert!(f.objs.iter().any(|o| o.ofs == 32 && o.what == What::Pov(0)));
    assert!(
        f.objs
            .iter()
            .any(|o| o.ofs == 48 && o.what == What::Button(0))
    );
}

#[test]
fn xinput_side_own_joystick_serves_live_pad_while_non_xinput_stays_own() {
    let _turn = crate::overlay::test_turn();
    STATE.reset();
    let pad = VirtualPad {
        connected: true,
        buttons: 0x1000,
        xinput_slot: Some(0),
        hid_key: 0xAAAA,
        ..Default::default()
    };
    let snap = InputSnapshot {
        mode: peerparty_protocol::input_shm::InputMode::Virtual,
        ..Default::default()
    }
    .with_pads(&[pad]);

    let ig_dev = Dev {
        this: 0x1000,
        kind: Kind::Joystick,
        dev_type: 0x15,
        hid: Some(device::Hid {
            vid: 0x045e,
            pid: 0x0b12,
            key: 0,
            inst: 0xAAAA,
            controller: true,
        }),
        xinput_side: true,
        format: None,
        ranges: None,
        last: None,
        last_mouse: None,
    };
    STATE.devs.lock().push(ig_dev.clone());
    assert_eq!(
        joystick(&ig_dev, &snap, 0),
        Joy::Pad(pad),
        "XInput-side &IG_ joystick must serve live XInput/SHM pad even when background HID is silent"
    );

    // An unrelated device without a HID key must not also claim port 0 when ig_dev already owns it.
    let spurious = Dev {
        this: 0x2000,
        kind: Kind::Joystick,
        dev_type: 0x11,
        hid: None,
        xinput_side: false,
        format: None,
        ranges: None,
        last: None,
        last_mouse: None,
    };
    assert_eq!(
        joystick(&spurious, &snap, 0),
        Joy::Rest,
        "spurious joystick must not duplicate a port already owned by another open DirectInput joystick"
    );

    // Non-XInput native HID controllers (e.g. DualSense / wheel) still return Joy::Own.
    let native_pad = VirtualPad {
        connected: true,
        buttons: 0x1000,
        xinput_slot: None,
        hid_key: 0xBBBB,
        ..Default::default()
    };
    let native_snap = InputSnapshot {
        mode: peerparty_protocol::input_shm::InputMode::Virtual,
        ..Default::default()
    }
    .with_pads(&[native_pad]);
    let native_dev = Dev {
        this: 0x3000,
        kind: Kind::Joystick,
        dev_type: 0x15,
        hid: Some(device::Hid {
            vid: 0x054c,
            pid: 0x0ce6,
            key: 0xBBBB,
            inst: 0xCCCC,
            controller: true,
        }),
        xinput_side: false,
        format: None,
        ranges: None,
        last: None,
        last_mouse: None,
    };
    assert_eq!(joystick(&native_dev, &native_snap, 0), Joy::Own);

    STATE.reset();
}

#[test]
fn mouse_and_keyboard_data_formats_are_recognized() {
    let x = guid(
        0xA36D02E0,
        0xC9F3,
        0x11CF,
        [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00],
    );
    let y = guid(
        0xA36D02E1,
        0xC9F3,
        0x11CF,
        [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00],
    );
    let z = guid(
        0xA36D02E2,
        0xC9F3,
        0x11CF,
        [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00],
    );
    let objs = [
        ObjFormat {
            guid: &x,
            ofs: 0,
            ty: 0x03 | 0x00FF_FF00,
            flags: 0,
        },
        ObjFormat {
            guid: &y,
            ofs: 4,
            ty: 0x03 | 0x00FF_FF00,
            flags: 0,
        },
        ObjFormat {
            guid: &z,
            ofs: 8,
            ty: 0x03 | 0x00FF_FF00,
            flags: 0,
        },
        ObjFormat {
            guid: std::ptr::null(),
            ofs: 12,
            ty: 0x0C | 0x00FF_FF00,
            flags: 0,
        },
        ObjFormat {
            guid: std::ptr::null(),
            ofs: 13,
            ty: 0x0C | 0x00FF_FF00,
            flags: 0,
        },
        ObjFormat {
            guid: std::ptr::null(),
            ofs: 14,
            ty: 0x0C | 0x00FF_FF00,
            flags: 0,
        },
        ObjFormat {
            guid: std::ptr::null(),
            ofs: 15,
            ty: 0x0C | 0x00FF_FF00,
            flags: 0,
        },
    ];
    let mouse_df = DataFormat {
        size: 24 + size_of::<usize>() as u32,
        obj_size: size_of::<ObjFormat>() as u32,
        flags: 2, // DIDF_RELAXIS
        data_size: 16,
        num_objs: objs.len() as u32,
        objs: objs.as_ptr(),
    };
    let parsed_mouse = parse_format(&mouse_df).unwrap();
    assert!(is_mouse_format(&mouse_df, &parsed_mouse));

    // Same layout with DIDF_ABSAXIS is not a relative mouse format.
    let abs_df = DataFormat {
        flags: 1, // DIDF_ABSAXIS
        ..mouse_df
    };
    assert!(!is_mouse_format(&abs_df, &parsed_mouse));
    assert!(!is_mouse_format(&mouse_df, &standard_joystick(80).unwrap()));

    let kb_objs: Vec<ObjFormat> = (0..256u32)
        .map(|i| ObjFormat {
            guid: std::ptr::null(),
            ofs: i,
            ty: 0x0C | 0x00FF_FF00,
            flags: 0,
        })
        .collect();
    let kb_df = DataFormat {
        size: 24 + size_of::<usize>() as u32,
        obj_size: size_of::<ObjFormat>() as u32,
        flags: 2,
        data_size: 256,
        num_objs: 256,
        objs: kb_objs.as_ptr(),
    };
    assert!(is_keyboard_format(&parse_format(&kb_df).unwrap()));
}

#[test]
fn probe_dev_does_not_cache_temporary_device_in_state_devs() {
    let _turn = crate::overlay::test_turn();
    STATE.reset();

    #[repr(C)]
    struct FakeDev {
        _vtable: *const [usize; 6],
    }
    unsafe extern "system" fn get_caps(_: usize, caps: *mut [u32; 11]) -> i32 {
        unsafe {
            (*caps)[2] = 0x14; // DI8DEVTYPE_JOYSTICK
        }
        0
    }
    unsafe extern "system" fn get_prop(_: usize, _: usize, _: *mut u8) -> i32 {
        -1
    }
    let vtable: [usize; 6] = [
        0,
        0,
        0,
        get_caps as *const () as usize,
        0,
        get_prop as *const () as usize,
    ];
    let fake = FakeDev { _vtable: &vtable };
    let ptr = std::ptr::from_ref(&fake) as usize;
    let info = probe_dev(ptr);
    assert_eq!(info.this, ptr);
    assert_eq!(info.kind, Kind::Joystick);
    assert!(
        !STATE.devs.lock().iter().any(|d| d.this == ptr),
        "temporary enumeration probes must not leave zombie entries in STATE.devs"
    );
}

#[test]
fn enum_joystick_candidate_covers_legacy_and_generic_controllers() {
    // DirectInput 8 controllers, legacy DIDEVTYPE_JOYSTICK (0x04), and generic
    // DI8DEVTYPE_DEVICE (0x11) / DIDEVTYPE_DEVICE (0x01) must all be probed.
    for ty in [
        0x04u32, 0x01, 0x11, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1B, 0x1C,
    ] {
        assert!(
            is_enum_joystick_candidate(ty | 0x0001_0000),
            "dev_type {ty:#x} must be probed by EnumDevices"
        );
    }
    // Keyboards and mice must not be treated as joystick candidates.
    for ty in [0x02u32, 0x03, 0x12, 0x13, 0x1A] {
        assert!(
            !is_enum_joystick_candidate(ty),
            "dev_type {ty:#x} must not be probed as a joystick"
        );
    }
}

#[test]
fn pinned_keyboard_events_flush_releases_without_leaking_real_buffer() {
    let mut seq = 10u32;
    let mut next_seq = || {
        seq += 1;
        seq
    };
    let mut buf = [0u8; 4 * 20];
    // Press DIK_W (0x11) and DIK_SPACE (0x39) while active.
    let mut active_now = [0u8; 256];
    active_now[0x11] = 0x80;
    active_now[0x39] = 0x80;
    let (w, last) = unsafe {
        emit_pinned_keyboard_events(
            buf.as_mut_ptr(),
            20,
            4,
            &active_now,
            None,
            100,
            &mut next_seq,
        )
    };
    assert_eq!(w, 2);
    assert_eq!(last[0x11], 0x80);
    assert_eq!(last[0x39], 0x80);

    // Pre-fill buffer with another player's key-up event (DIK_A = 0x1E, value = 0)
    // to verify unfocused/blocked pinned mode overwrites it and flushes only held keys.
    buf[0..4].copy_from_slice(&0x1Eu32.to_le_bytes());
    buf[4..8].copy_from_slice(&0u32.to_le_bytes());
    let (w, released) = unsafe {
        emit_pinned_keyboard_events(
            buf.as_mut_ptr(),
            20,
            4,
            &[0u8; 256],
            Some(&last),
            200,
            &mut next_seq,
        )
    };
    assert_eq!(w, 2);
    assert_eq!(released[0x11], 0);
    assert_eq!(released[0x39], 0);
    let e0_ofs = u32::from_le_bytes(buf[0..4].try_into().unwrap());
    let e0_val = u32::from_le_bytes(buf[4..8].try_into().unwrap());
    let e1_ofs = u32::from_le_bytes(buf[20..24].try_into().unwrap());
    let e1_val = u32::from_le_bytes(buf[24..28].try_into().unwrap());
    assert_eq!((e0_ofs, e0_val), (0x11, 0));
    assert_eq!((e1_ofs, e1_val), (0x39, 0));

    // Subsequent inactive read emits 0 events (no leakage from other players' keyboards).
    let (w, _) = unsafe {
        emit_pinned_keyboard_events(
            buf.as_mut_ptr(),
            20,
            4,
            &[0u8; 256],
            Some(&released),
            300,
            &mut next_seq,
        )
    };
    assert_eq!(w, 0);
}

#[test]
fn pinned_mouse_events_flush_buttons_and_sync_deltas_without_jump() {
    let mut seq = 1u32;
    let mut next_seq = || {
        seq += 1;
        seq
    };
    let mut buf = [0u8; 8 * 20];
    // Establish baseline and press LMB (bit 0) + RMB (bit 1).
    let (w, last) = unsafe {
        emit_pinned_mouse_events(
            buf.as_mut_ptr(),
            20,
            8,
            Some((10, 20, 0, 0b11)),
            None,
            Some(MouseLast {
                deltas: Some((10, 20, 0)),
                buttons: 0,
            }),
            100,
            &mut next_seq,
        )
    };
    assert_eq!(w, 2);
    assert_eq!(
        last,
        MouseLast {
            deltas: Some((10, 20, 0)),
            buttons: 0b11,
        }
    );

    // Lose focus while mouse moves from (10, 20) -> (510, 620) with live SHM counters:
    // must emit button-up events for LMB + RMB and sync delta baseline to (510, 620).
    let (w, last) = unsafe {
        emit_pinned_mouse_events(
            buf.as_mut_ptr(),
            20,
            8,
            None,
            Some((510, 620, 120)),
            Some(last),
            200,
            &mut next_seq,
        )
    };
    assert_eq!(w, 2);
    assert_eq!(
        last,
        MouseLast {
            deltas: Some((510, 620, 120)),
            buttons: 0,
        }
    );
    let e0_ofs = u32::from_le_bytes(buf[0..4].try_into().unwrap());
    let e0_val = u32::from_le_bytes(buf[4..8].try_into().unwrap());
    let e1_ofs = u32::from_le_bytes(buf[20..24].try_into().unwrap());
    let e1_val = u32::from_le_bytes(buf[24..28].try_into().unwrap());
    assert_eq!((e0_ofs, e0_val), (12, 0));
    assert_eq!((e1_ofs, e1_val), (13, 0));

    // Re-activating at (515, 620, 120) must emit only dx=+5 (no +505 jump).
    let (w, last) = unsafe {
        emit_pinned_mouse_events(
            buf.as_mut_ptr(),
            20,
            8,
            Some((515, 620, 120, 0)),
            None,
            Some(last),
            300,
            &mut next_seq,
        )
    };
    assert_eq!(w, 1);
    assert_eq!(
        last,
        MouseLast {
            deltas: Some((515, 620, 120)),
            buttons: 0,
        }
    );
    let dx_ofs = u32::from_le_bytes(buf[0..4].try_into().unwrap());
    let dx_val = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as i32;
    assert_eq!((dx_ofs, dx_val), (0, 5));
}

#[test]
fn pinned_mouse_block_all_flushes_buttons_and_rebaselines_without_jump() {
    let mut seq = 1u32;
    let mut next_seq = || {
        seq += 1;
        seq
    };
    let mut buf = [0u8; 4 * 20];
    let held = MouseLast {
        deltas: Some((1000, -2000, 120)),
        buttons: 0b11,
    };

    // Entering Policy::BlockAll with room=1 flushes one button at a time and invalidates deltas.
    let (w, after_one) = unsafe {
        emit_pinned_mouse_events(
            buf.as_mut_ptr(),
            20,
            1,
            None,
            None,
            Some(held),
            100,
            &mut next_seq,
        )
    };
    assert_eq!(w, 1);
    assert_eq!(
        after_one,
        MouseLast {
            deltas: None,
            buttons: 0b10,
        }
    );
    let (w, after_two) = unsafe {
        emit_pinned_mouse_events(
            buf.as_mut_ptr(),
            20,
            4,
            None,
            None,
            Some(after_one),
            101,
            &mut next_seq,
        )
    };
    assert_eq!(w, 1);
    assert_eq!(
        after_two,
        MouseLast {
            deltas: None,
            buttons: 0,
        }
    );

    // Resuming at large cumulative counters must produce zero delta jump while still
    // reporting a newly pressed button.
    let (w, resumed) = unsafe {
        emit_pinned_mouse_events(
            buf.as_mut_ptr(),
            20,
            4,
            Some((50_000, -40_000, 360, 0b01)),
            None,
            Some(after_two),
            200,
            &mut next_seq,
        )
    };
    assert_eq!(w, 1);
    assert_eq!(
        resumed,
        MouseLast {
            deltas: Some((50_000, -40_000, 360)),
            buttons: 0b01,
        }
    );
    let e0_ofs = u32::from_le_bytes(buf[0..4].try_into().unwrap());
    let e0_val = u32::from_le_bytes(buf[4..8].try_into().unwrap());
    assert_eq!((e0_ofs, e0_val), (12, 0x80));

    // GetDeviceState after BlockAll invalidation also produces (0, 0, 0) instead of jumping.
    let mut state_buf = [0u8; 20];
    let m = VirtualMouse {
        active: true,
        delta_x: 50_000,
        delta_y: -40_000,
        wheel_delta: 360,
        buttons: 0b01,
        device_key: 0x1234,
        ..Default::default()
    };
    let next = pack_mouse_state(&mut state_buf, &m, Some(after_two));
    assert_eq!(i32::from_le_bytes(state_buf[0..4].try_into().unwrap()), 0);
    assert_eq!(i32::from_le_bytes(state_buf[4..8].try_into().unwrap()), 0);
    assert_eq!(i32::from_le_bytes(state_buf[8..12].try_into().unwrap()), 0);
    assert_eq!(state_buf[12], 0x80);
    assert_eq!(
        next,
        MouseLast {
            deltas: Some((50_000, -40_000, 360)),
            buttons: 0b01,
        }
    );
}

#[test]
fn wine_standby_suppresses_non_ig_dinput_carrier_when_xinput_standby_active() {
    // Carrier not needed -> never exposed.
    assert!(!allow_dinput_carrier_anchor(false, true, false, false));
    assert!(!allow_dinput_carrier_anchor(false, false, true, false));

    // Windows: only &IG_ (xinput_side) devices serve as DirectInput standby carriers.
    assert!(allow_dinput_carrier_anchor(true, true, false, false));
    assert!(allow_dinput_carrier_anchor(true, true, false, true));
    assert!(!allow_dinput_carrier_anchor(true, false, false, false));

    // Wine: non-&IG_ fallback carrier stays enabled for DirectInput-only games
    // (xinput_standby_active == false) but is suppressed once XInput standby is active
    // so dual-API engines don't register a duplicate DirectInput joystick.
    assert!(allow_dinput_carrier_anchor(true, false, true, false));
    assert!(!allow_dinput_carrier_anchor(true, false, true, true));
    // Wine with a real &IG_ path still allows the carrier (deduplicated via IG_).
    assert!(allow_dinput_carrier_anchor(true, true, true, true));
}

#[test]
fn buffered_joystick_emits_release_events_on_transition_to_rest() {
    let f = standard_joystick(80).expect("standard DIJOYSTATE format");
    let mut seq = 1u32;
    let mut next_seq = || {
        let s = seq;
        seq += 1;
        s
    };

    // Press button A (0x1000) and deflect left stick X to full right.
    let pressed = VirtualPad {
        connected: true,
        buttons: 0x1000,
        thumb_lx: i16::MAX,
        ..Default::default()
    };
    let mut buf = [0u8; 20 * 16];
    let (w, after_press) = unsafe {
        emit_joystick_events(
            buf.as_mut_ptr(),
            20,
            16,
            &f,
            &[],
            Some(&pressed),
            None,
            100,
            &mut next_seq,
        )
    };
    assert!(w >= 2, "expected X axis + button 0 press events");
    assert_eq!(after_press[48], 0x80, "button 0 should be recorded down");

    // Transition to rest (overlay open or pad disconnect) must emit release events
    // and return the rest state so subsequent polls emit 0 events.
    let mut rest_buf = [0u8; 20 * 16];
    let (w_rest, after_rest) = unsafe {
        emit_joystick_events(
            rest_buf.as_mut_ptr(),
            20,
            16,
            &f,
            &[],
            None,
            Some(&after_press),
            200,
            &mut next_seq,
        )
    };
    assert!(w_rest >= 2, "expected X axis centre + button 0 release");
    let mut emitted = Vec::new();
    for idx in 0..w_rest as usize {
        let base = idx * 20;
        let ofs = u32::from_le_bytes(rest_buf[base..base + 4].try_into().unwrap());
        let val = u32::from_le_bytes(rest_buf[base + 4..base + 8].try_into().unwrap());
        emitted.push((ofs, val));
    }
    assert!(emitted.contains(&(0, 32767)), "X axis should recenter");
    assert!(emitted.contains(&(48, 0)), "button 0 should release");

    let (w_again, _) = unsafe {
        emit_joystick_events(
            rest_buf.as_mut_ptr(),
            20,
            16,
            &f,
            &[],
            None,
            Some(&after_rest),
            300,
            &mut next_seq,
        )
    };
    assert_eq!(w_again, 0, "subsequent rest poll should emit no duplicates");
}
