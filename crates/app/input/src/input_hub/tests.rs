//! Input hub core routing and raw KBM translation tests.

use super::routing::*;
use super::shm::*;
use super::*;
use peerparty_protocol::input_shm::{
    INPUT_BLOCK_SIZE, InputHeader, VirtualKeyboard, VirtualMouse, VirtualPad,
};
use peerparty_protocol::input_shm::{MOUSE_LEFT, MOUSE_RIGHT};
use peerparty_protocol::session::{InstanceId, InstanceSpec};
use peerparty_protocol::transport::ShmBacking;
use std::path::Path;

#[path = "tests_profiles.rs"]
mod profile_tests;
#[path = "tests_shm.rs"]
mod shm_tests;

struct InstanceConn {
    spec: InstanceSpec,
    input: Option<InputBlock>,
    gone: bool,
}

impl InstanceConn {
    fn detached(spec: InstanceSpec) -> Self {
        Self {
            spec,
            input: None,
            gone: false,
        }
    }
}

impl InputInstance for InstanceConn {
    fn is_gone(&self) -> bool {
        self.gone
    }
    fn has_input_block(&self) -> bool {
        self.input.is_some()
    }
    fn input_block_mut(&mut self) -> Option<&mut InputBlock> {
        self.input.as_mut()
    }
    fn screen_size(&self) -> Option<(u32, u32)> {
        None
    }
    fn input_assignment(&self) -> InputAssignment {
        self.spec.input_assignment
    }
    fn send_host_msg(&mut self, _msg: &peerparty_protocol::ipc::HostMsg) {}
}

fn devices() -> Devices {
    let mut d = Devices::default();
    d.pads.push(virtual_pad(
        &pad::State {
            buttons: pad::SOUTH,
            lx: 1.0,
            ly: -1.0,
            ..Default::default()
        },
        3,
    ));
    d.pads.push(virtual_pad(
        &pad::State {
            buttons: pad::START | pad::HOME,
            ly: 0.5,
            ..Default::default()
        },
        9,
    ));
    let mut k = VirtualKeyboard::default();
    k.set(0x41, true);
    d.keyboards.insert(10, k);
    d.keyboards.insert(20, VirtualKeyboard::default());
    d.mice.insert(
        11,
        VirtualMouse {
            cursor_x: 5,
            buttons: MOUSE_LEFT,
            ..Default::default()
        },
    );
    d.mice.insert(
        20,
        VirtualMouse {
            cursor_x: 7,
            ..Default::default()
        },
    );
    d.pairs.insert(10, 11);
    d.wheels.insert(
        30,
        VirtualWheel {
            steer: -100,
            throttle: 500,
            ..Default::default()
        },
    );
    d
}

/// Each assignment's copy sees what it names and nothing else; with the overlay open
/// every copy sees nothing.
#[test]
fn each_copy_gets_what_it_was_assigned() {
    let d = devices();
    assert_eq!(
        route(&InputAssignment::All, false, &d),
        InputSnapshot {
            mode: InputMode::PassThrough,
            ..Default::default()
        }
    );
    assert_eq!(
        route(&InputAssignment::None, false, &d),
        InputSnapshot {
            mode: InputMode::BlockAll,
            ..Default::default()
        }
    );
    let p1 = route(&InputAssignment::Controller { index: 1 }, false, &d);
    assert_eq!(p1.mode, InputMode::Virtual);
    assert_eq!(p1.pad, d.pads[1]);
    assert_eq!(
        (
            p1.pad.xinput_buttons(),
            p1.pad.packet_number,
            p1.pad.thumb_ly
        ),
        (0x0010 | 0x0400, 9, 16384)
    );
    assert!(
        !p1.keyboard.active && !p1.mouse.active && !p1.wheel.connected,
        "only its controller"
    );
    let p0 = route(&InputAssignment::Controller { index: 0 }, false, &d);
    assert_eq!(
        (p0.pad.xinput_buttons(), p0.pad.thumb_lx, p0.pad.thumb_ly),
        (0x1000, 32767, -32767)
    );
    let gone = route(&InputAssignment::Controller { index: 7 }, false, &d);
    assert_eq!(
        (gone.mode, gone.pad.connected),
        (InputMode::Virtual, false),
        "a controller that isn't there: none"
    );
    let kbm = route(&InputAssignment::KeyboardMouse { device_id: 10 }, false, &d);
    assert_eq!(kbm.mode, InputMode::Virtual);
    assert!(kbm.keyboard.active && kbm.keyboard.is_down(0x41));
    assert!(
        kbm.mouse.active && kbm.mouse.is_down(MOUSE_LEFT),
        "its paired mouse"
    );
    assert_eq!(kbm.mouse.cursor_x, 5);
    assert!(!kbm.pad.connected, "no controller");
    let unpaired = route(&InputAssignment::KeyboardMouse { device_id: 20 }, false, &d);
    assert_eq!(
        (unpaired.keyboard.is_down(0x41), unpaired.mouse.cursor_x),
        (false, 7),
        "the mouse of the same id"
    );
    let missing = route(&InputAssignment::KeyboardMouse { device_id: 99 }, false, &d);
    assert!(!missing.keyboard.active && !missing.mouse.active);
    let wheel = route(&InputAssignment::Wheel { device_id: 30 }, false, &d);
    assert_eq!(
        (
            wheel.mode,
            wheel.wheel.connected,
            wheel.wheel.steer,
            wheel.wheel.throttle
        ),
        (InputMode::Virtual, true, -100, 500)
    );
    assert!(!wheel.pad.connected && !wheel.keyboard.active);
    assert!(
        !route(&InputAssignment::Wheel { device_id: 31 }, false, &d)
            .wheel
            .connected
    );
    for a in [
        InputAssignment::All,
        InputAssignment::None,
        InputAssignment::Controller { index: 0 },
        InputAssignment::KeyboardMouse { device_id: 10 },
        InputAssignment::Wheel { device_id: 30 },
    ] {
        assert_eq!(
            route(&a, true, &d),
            InputSnapshot {
                mode: InputMode::BlockAll,
                ..Default::default()
            },
            "{a:?} with the overlay open"
        );
    }
}

#[test]
fn logical_buttons_become_xinputs() {
    assert_eq!(xinput_buttons(0), 0);
    assert_eq!(
        xinput_buttons(pad::SOUTH | pad::EAST | pad::WEST | pad::NORTH),
        0xf000
    );
    assert_eq!(
        xinput_buttons(pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT),
        0x000f
    );
    assert_eq!(
        xinput_buttons(pad::LB | pad::RB | pad::BACK | pad::START | pad::HOME),
        0x0100 | 0x0200 | 0x0020 | 0x0010 | 0x0400
    );
    let p = virtual_pad(
        &pad::State {
            lx: -3.0,
            ..Default::default()
        },
        1,
    );
    assert_eq!(
        (p.connected, p.thumb_lx, p.thumb_ly),
        (true, -32767, 0),
        "clamped"
    );
    // A twin-stick shooter aims with the right stick; triggers and stick clicks too.
    let p = virtual_pad(
        &pad::State {
            buttons: pad::LSTICK | pad::RSTICK,
            rx: 1.0,
            ry: -0.5,
            lt: 1.0,
            rt: 0.5,
            ..Default::default()
        },
        2,
    );
    assert_eq!(
        (p.thumb_rx, p.thumb_ry, p.left_trigger, p.right_trigger),
        (32767, -16384, 255, 128)
    );
    assert_eq!(p.xinput_buttons(), 0x0040 | 0x0080);
    // An XInput pad goes over as XInput gave it, with its slot; a HID pad with its key.
    let mut raw = [0u8; 12];
    raw[0..2].copy_from_slice(&(0x1000u16 | 0x0400).to_le_bytes());
    raw[2] = 7;
    raw[8..10].copy_from_slice(&(-123i16).to_le_bytes());
    let r = pad::Reading {
        name: "XInput slot 2".into(),
        style: pad::Style::Xbox,
        kind: pad::DeviceKind::Gamepad,
        state: pad::State::default(),
        xinput: Some((2, raw)),
        hid_key: 0,
        wgi_id: 0,
        claim_press: false,
    };
    let p = reading_pad(&r, 5);
    assert_eq!(
        (
            p.xinput_buttons(),
            p.left_trigger,
            p.thumb_rx,
            p.xinput_slot,
            p.packet_number
        ),
        (0x1400, 7, -123, Some(2), 5)
    );
    let r = pad::Reading {
        name: "HID 054c:09cc".into(),
        style: pad::Style::PlayStation,
        kind: pad::DeviceKind::Gamepad,
        state: pad::State {
            buttons: pad::SOUTH,
            ..Default::default()
        },
        xinput: None,
        hid_key: 99,
        wgi_id: 0,
        claim_press: false,
    };
    let p = reading_pad(&r, 1);
    assert_eq!(
        (p.xinput_buttons(), p.xinput_slot, p.hid_key),
        (0x1000, None, 99)
    );
    let w = pad::Reading {
        name: "HID 046d:c24f".into(),
        style: pad::Style::Xbox,
        kind: pad::DeviceKind::Wheel,
        state: pad::State {
            lx: -0.5,
            lt: 0.5,
            rt: 1.0,
            buttons: pad::SOUTH,
            ..Default::default()
        },
        xinput: None,
        hid_key: 77,
        wgi_id: 0,
        claim_press: false,
    };
    let vw = reading_wheel(&w).expect("wheel reading");
    assert!(
        vw.connected
            && vw.steer < -16000
            && vw.throttle == u16::MAX
            && vw.brake > 32000
            && vw.buttons == 0x1000
    );
}

/// Keyboards and mice stay apart by device; motion and wheel are running totals; a
/// cursor stays inside its copy's screen.
#[test]
fn keyboards_and_mice_stay_apart() {
    let mut k = Kbm::default();
    k.apply(RawEvent::Key {
        device: 1,
        vk: 0x57,
        down: true,
    });
    k.apply(RawEvent::Key {
        device: 2,
        vk: 0x26,
        down: true,
    });
    assert!(k.keyboards[&1].is_down(0x57) && !k.keyboards[&1].is_down(0x26));
    assert!(k.keyboards[&2].is_down(0x26) && !k.keyboards[&2].is_down(0x57));
    k.apply(RawEvent::Key {
        device: 1,
        vk: 0x57,
        down: false,
    });
    assert!(!k.keyboards[&1].is_down(0x57));
    k.set_bounds(5, 100, 50);
    // Motion and the wheel aren't "other" events: only they may skip a host tick.
    let others = k.others;
    for _ in 0..3 {
        k.apply(RawEvent::Motion {
            device: 5,
            dx: 40,
            dy: -10,
        });
    }
    k.apply(RawEvent::Wheel {
        device: 5,
        delta: 0,
    });
    assert_eq!(k.others, others);
    let m = k.mice[&5];
    assert_eq!((m.delta_x, m.delta_y), (120, -30), "the motion, whole");
    assert_eq!((m.cursor_x, m.cursor_y), (99, 0), "the cursor, inside");
    k.apply(RawEvent::Motion {
        device: 6,
        dx: 7,
        dy: 8,
    });
    assert_eq!(
        (k.mice[&6].cursor_x, k.mice[&5].delta_x),
        (7, 120),
        "another mouse"
    );
    k.apply(RawEvent::Buttons {
        device: 5,
        down: MOUSE_LEFT | MOUSE_RIGHT,
        up: 0,
    });
    k.apply(RawEvent::Buttons {
        device: 5,
        down: 0,
        up: MOUSE_LEFT,
    });
    assert_eq!(k.mice[&5].buttons, MOUSE_RIGHT);
    assert_eq!(k.others, others + 2, "button downs and ups");
    k.apply(RawEvent::Wheel {
        device: 5,
        delta: -120,
    });
    k.apply(RawEvent::Wheel {
        device: 5,
        delta: 240,
    });
    assert_eq!(k.mice[&5].wheel_delta, 120);
    // Presses: a key going down once (not its repeats, not a modifier), a button.
    let before = k.presses;
    k.apply(RawEvent::Key {
        device: 1,
        vk: 0x41,
        down: true,
    });
    k.apply(RawEvent::Key {
        device: 1,
        vk: 0x41,
        down: true,
    });
    k.apply(RawEvent::Key {
        device: 1,
        vk: 0xA2,
        down: true,
    });
    k.apply(RawEvent::Buttons {
        device: 5,
        down: MOUSE_LEFT,
        up: 0,
    });
    assert_eq!(k.presses - before, 2);
    k.set_bounds(6, 4, 4);
    assert_eq!(
        (k.mice[&6].cursor_x, k.mice[&6].cursor_y),
        (3, 3),
        "a smaller screen pulls the cursor in"
    );
}

/// Raw input's Shift / Ctrl / Alt read as their side, and as the either-side key
/// while one side is down.
#[cfg(windows)]
#[test]
fn modifiers_have_sides() {
    assert_eq!(
        raw::key_event(1, 0x10, 0x36, 0),
        Some(RawEvent::Key {
            device: 1,
            vk: 0xA1,
            down: true
        })
    );
    assert_eq!(
        raw::key_event(1, 0x11, 0x1D, 2 | 1),
        Some(RawEvent::Key {
            device: 1,
            vk: 0xA3,
            down: false
        })
    );
    assert_eq!(
        raw::key_event(1, 0x12, 0x38, 0),
        Some(RawEvent::Key {
            device: 1,
            vk: 0xA4,
            down: true
        })
    );
    assert_eq!(raw::key_event(1, 0xFF, 0x2A, 0), None);
    let mut k = Kbm::default();
    k.apply(RawEvent::Key {
        device: 1,
        vk: 0xA0,
        down: true,
    });
    k.apply(RawEvent::Key {
        device: 1,
        vk: 0xA1,
        down: true,
    });
    k.apply(RawEvent::Key {
        device: 1,
        vk: 0xA0,
        down: false,
    });
    assert!(
        k.keyboards[&1].is_down(0x10),
        "the right one still holds Shift"
    );
    k.apply(RawEvent::Key {
        device: 1,
        vk: 0xA1,
        down: false,
    });
    assert!(!k.keyboards[&1].is_down(0x10));
    k.apply(RawEvent::Key {
        device: 1,
        vk: 0xA5,
        down: true,
    });
    assert!(k.keyboards[&1].is_down(0x12) && k.keyboards[&1].is_down(0xA5));
}

#[cfg(windows)]
#[test]
fn raw_mouse_reports_read_as_events() {
    use peerparty_protocol::input_shm::{MOUSE_MIDDLE, MOUSE_X2};
    assert_eq!(
        raw::mouse_events(4, 0, 0x0001 | 0x0020 | 0x0100, 0, 3, -2),
        [
            RawEvent::Buttons {
                device: 4,
                down: MOUSE_LEFT | MOUSE_X2,
                up: MOUSE_MIDDLE
            },
            RawEvent::Motion {
                device: 4,
                dx: 3,
                dy: -2
            }
        ]
    );
    assert_eq!(
        raw::mouse_events(4, 0, 0x0400, (-120i16) as u16, 0, 0),
        [RawEvent::Wheel {
            device: 4,
            delta: -120
        }]
    );
    assert!(
        raw::mouse_events(4, 1, 0, 0, 500, 500).is_empty(),
        "absolute positions aren't motion"
    );
    // All three mouse sub-events (buttons + wheel + motion) fit in the stack batch.
    assert_eq!(
        raw::mouse_events(4, 0, 0x0001 | 0x0400, 120u16, 5, -7),
        [
            RawEvent::Buttons {
                device: 4,
                down: MOUSE_LEFT,
                up: 0,
            },
            RawEvent::Wheel {
                device: 4,
                delta: 120,
            },
            RawEvent::Motion {
                device: 4,
                dx: 5,
                dy: -7,
            },
        ]
    );
}

#[test]
fn kbm_release_all_clears_held_keys_and_buttons_but_keeps_counters() {
    let mut kbm = Kbm::default();
    kbm.apply(RawEvent::Key {
        device: 11,
        vk: 0x57, // 'W'
        down: true,
    });
    kbm.apply(RawEvent::Buttons {
        device: 22,
        down: MOUSE_LEFT | MOUSE_RIGHT,
        up: 0,
    });
    assert!(kbm.keyboards.get(&11).is_some_and(|k| k.is_down(0x57)));
    assert_eq!(
        kbm.mice.get(&22).map(|m| m.buttons),
        Some(MOUSE_LEFT | MOUSE_RIGHT)
    );
    let presses_before = kbm.presses;
    let key_presses_before = kbm.key_presses;
    let others_before = kbm.others;

    kbm.release_all();

    assert!(kbm.keyboards.get(&11).is_some_and(|k| !k.is_down(0x57)));
    assert_eq!(kbm.mice.get(&22).map(|m| m.buttons), Some(0));
    assert_eq!(kbm.presses, presses_before);
    assert_eq!(kbm.key_presses, key_presses_before);
    assert_eq!(kbm.others, others_before);
}

#[cfg(windows)]
#[test]
fn raw_device_change_filter_ignores_unrelated_events() {
    assert!(raw::is_relevant_device_change(raw::DBT_DEVNODES_CHANGED));
    assert!(raw::is_relevant_device_change(raw::DBT_DEVICEARRIVAL));
    assert!(raw::is_relevant_device_change(
        raw::DBT_DEVICEREMOVECOMPLETE
    ));
    assert!(!raw::is_relevant_device_change(0));
    assert!(!raw::is_relevant_device_change(0x0018)); // DBT_CONFIGCHANGED
    assert!(!raw::is_relevant_device_change(0x8001)); // DBT_DEVICEQUERYREMOVE
    assert!(!raw::is_relevant_device_change(0x8006)); // DBT_CUSTOMEVENT
}
