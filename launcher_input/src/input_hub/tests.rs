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

/// A block's snapshot is the one the hook reads from the same mapping; an unchanged
/// one isn't published again.
#[cfg(windows)]
fn round_trip(block: &mut InputBlock, reader: &InputHeader) {
    assert!(reader.valid_magic());
    assert_eq!(
        reader.mode(),
        InputMode::Virtual,
        "new split-screen blocks start isolated"
    );
    let s = route(&InputAssignment::Controller { index: 0 }, false, &devices());
    assert!(block.publish(&s));
    assert!(!block.publish(&s), "the same again");
    let got = reader.read_stable().expect("a whole snapshot");
    assert_eq!(InputSnapshot { seq: 0, ..got }, s);
    assert_eq!(got.seq, 2);
    block.publish(&route(&InputAssignment::None, true, &devices()));
    assert_eq!(reader.mode(), InputMode::BlockAll);
}

#[cfg(windows)]
#[test]
fn a_named_input_block_round_trips() {
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_ALL_ACCESS, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
    };
    let mut block = InputBlock::create(std::process::id()).expect("a block");
    let Some(ShmBacking::WinMapping { name }) = ShmBacking::parse(&block.name) else {
        panic!("{}", block.name)
    };
    assert!(name.starts_with(r"Local\peerparty-input-"), "{name}");
    // The hook's end: the mapping opened by its name.
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let map = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, wide.as_ptr()) };
    assert!(!map.is_null());
    let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, INPUT_BLOCK_SIZE) };
    let reader = unsafe { InputHeader::from_raw(view.Value.cast(), INPUT_BLOCK_SIZE) }.unwrap();
    round_trip(&mut block, reader);
    unsafe {
        UnmapViewOfFile(view);
        windows_sys::Win32::Foundation::CloseHandle(map);
    }
}

/// The file a Linux launcher shares with a game under Wine: what's published is in
/// its bytes, and it goes when the block does.
#[test]
fn a_file_input_block_round_trips_and_goes() {
    let mut block =
        InputBlock::create_file(&std::env::temp_dir(), std::process::id()).expect("a file block");
    let Some(ShmBacking::FileMmap { path }) = ShmBacking::parse(&block.name) else {
        panic!("{}", block.name)
    };
    let reader = InputHeader::new();
    // The words as another mapping of the file sees them.
    let copy = |reader: &InputHeader| {
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), MAPPED);
        for (i, w) in bytes[..INPUT_BLOCK_SIZE].chunks(4).enumerate() {
            let v = u32::from_le_bytes(w.try_into().unwrap());
            // SAFETY: InputHeader is INPUT_BLOCK_SIZE bytes of AtomicU32 words.
            unsafe {
                &*(reader as *const InputHeader as *const std::sync::atomic::AtomicU32).add(i)
            }
            .store(v, std::sync::atomic::Ordering::Relaxed);
        }
    };
    copy(&reader);
    assert!(reader.valid_magic());
    let s = route(
        &InputAssignment::KeyboardMouse { device_id: 10 },
        false,
        &devices(),
    );
    assert!(block.publish(&s));
    copy(&reader);
    assert_eq!(
        InputSnapshot {
            seq: 0,
            ..reader.read_stable().unwrap()
        },
        s
    );
    drop(block);
    assert!(!Path::new(&path).exists());
}

/// The hub writes every copy's block from its assignment, and blocks a copy while its
/// overlay is open.
#[test]
fn the_hub_publishes_each_copys_block() {
    let mut hub = InputHub::new();
    let dir = std::env::temp_dir();
    let mut instances: Vec<InstanceConn> = [
        InputAssignment::All,
        InputAssignment::None,
        InputAssignment::Controller { index: 0 },
    ]
    .into_iter()
    .enumerate()
    .map(|(i, a)| {
        let mut spec = InstanceSpec::solo(InstanceId(i as u32), i as u32);
        spec.input_assignment = a;
        let mut inst = InstanceConn::detached(spec);
        inst.input = InputBlock::create_file(&dir, std::process::id());
        inst
    })
    .collect();
    instances.push(InstanceConn::detached(InstanceSpec::solo(InstanceId(3), 3)));
    hub.publish(&mut instances, false);
    let modes: Vec<_> = instances[..3]
        .iter()
        .map(|i| i.input.as_ref().unwrap().header().mode())
        .collect();
    assert_eq!(
        modes,
        [
            InputMode::PassThrough,
            InputMode::BlockAll,
            InputMode::Virtual
        ]
    );
    hub.publish(&mut instances, true);
    assert!(
        instances[..3]
            .iter()
            .all(|i| i.input.as_ref().unwrap().header().mode() == InputMode::BlockAll)
    );
    hub.publish(&mut instances, false);
    assert_eq!(
        instances[2].input.as_ref().unwrap().header().mode(),
        InputMode::Virtual,
        "closed again"
    );
    // One player's overlay open holds back that copy alone.
    let no_held = [false; 4];
    hub.publish_session(
        &mut instances,
        &[false, false, true, false],
        &no_held,
        None,
        None,
        PaneProjection::default(),
        &[],
    );
    let modes: Vec<_> = instances[..3]
        .iter()
        .map(|i| i.input.as_ref().unwrap().header().mode())
        .collect();
    assert_eq!(
        modes,
        [
            InputMode::PassThrough,
            InputMode::BlockAll,
            InputMode::BlockAll
        ]
    );
    hub.publish_session(
        &mut instances,
        &[true, false, false, false],
        &no_held,
        None,
        None,
        PaneProjection::default(),
        &[],
    );
    let modes: Vec<_> = instances[..3]
        .iter()
        .map(|i| i.input.as_ref().unwrap().header().mode())
        .collect();
    assert_eq!(
        modes,
        [InputMode::BlockAll, InputMode::BlockAll, InputMode::Virtual],
        "the others play on"
    );
    // A copy given a keyboard and mouse keeps its mouse's cursor inside its screen.
    hub.pair_mouse(10, 11);
    assert_eq!(hub.pairs.get(&10), Some(&11));
    // Focused controller pane receives combined KBM with mapped cursor; unfocused stays isolated.
    let mut d = devices();
    let (kb, ms) = d.combined_kbm(Some((640, 360)));
    assert!(kb.active && kb.is_down(0x41));
    assert!(ms.active && ms.is_down(MOUSE_LEFT) && (ms.cursor_x, ms.cursor_y) == (640, 360));
    d.mice.clear();
    let (_, ms2) = d.combined_kbm(Some((10, 20)));
    assert!(ms2.active && (ms2.cursor_x, ms2.cursor_y) == (10, 20));
}

/// A copy's block notices when its assigned controller arrives, switches, or leaves,
/// and stays quiet on button presses or overlay open/close.
#[test]
fn pad_arrival_and_overlay_changes_are_told_apart() {
    let dir = std::env::temp_dir();
    let mut block = InputBlock::create_file(&dir, std::process::id()).unwrap();
    let virt = |pad: VirtualPad| InputSnapshot {
        mode: InputMode::Virtual,
        pad,
        ..Default::default()
    };
    let empty = virt(VirtualPad::default());
    assert!(!block.note_pad(&empty), "no controller at start-up");
    assert!(!block.note_pad(&empty));
    let xi1 = VirtualPad {
        connected: true,
        xinput_slot: Some(1),
        ..Default::default()
    };
    assert!(block.note_pad(&virt(xi1)), "controller took its seat");
    let xi1_pressed = VirtualPad {
        buttons: 0x1000,
        packet_number: 2,
        ..xi1
    };
    assert!(
        !block.note_pad(&virt(xi1_pressed)),
        "same controller, different buttons"
    );
    // Overlay opens and closes: not a hot-plug.
    assert!(!block.note_pad(&InputSnapshot {
        mode: InputMode::BlockAll,
        ..Default::default()
    }));
    assert!(
        !block.note_pad(&virt(xi1)),
        "back from overlay with same controller"
    );
    // Switching to a HID pad, then unplugging.
    let hid = VirtualPad {
        connected: true,
        xinput_slot: None,
        hid_key: 42,
        ..Default::default()
    };
    assert!(block.note_pad(&virt(hid)), "switched controller");
    assert!(block.note_pad(&empty), "controller went away");
}

#[test]
fn claim_press_and_pad_held_flags_propagate_cleanly() {
    let mut d = devices();
    d.pads[0].xinput_slot = Some(1);
    d.pads[0].hid_key = 0xabcd;
    d.pads[0].left_trigger = 200;
    d.pads[0].thumb_rx = -12000;
    d.pad_claim_press = vec![true, false];

    let mut s = route(&InputAssignment::Controller { index: 0 }, false, &d);
    assert_eq!(s.flags, INPUT_FLAG_CLAIM_PRESS);
    assert_eq!(s.pad.buttons, 0x1000);

    // Arming pad-held zeros active inputs, clears CLAIM_PRESS, sets PAD_HELD, and preserves identity.
    apply_pad_held(&mut s);
    assert_eq!(s.flags, INPUT_FLAG_PAD_HELD);
    assert!(s.pad.connected);
    assert_eq!(s.pad.xinput_slot, Some(1));
    assert_eq!(s.pad.hid_key, 0xabcd);
    assert_eq!(
        (
            s.pad.buttons,
            s.pad.left_trigger,
            s.pad.right_trigger,
            s.pad.thumb_lx,
            s.pad.thumb_ly,
            s.pad.thumb_rx,
            s.pad.thumb_ry
        ),
        (0, 0, 0, 0, 0, 0, 0)
    );

    // InputBlock::note_pad still sees the controller arrival while PAD_HELD is active.
    let dir = std::env::temp_dir();
    let mut block = InputBlock::create_file(&dir, std::process::id()).unwrap();
    assert!(block.note_pad(&s));

    // publish_session propagates pads_held into INPUT_FLAG_PAD_HELD on Virtual blocks.
    let mut hub = InputHub::new();
    let mut spec = InstanceSpec::solo(InstanceId(0), 0);
    spec.input_assignment = InputAssignment::Controller { index: 0 };
    let mut inst = InstanceConn::detached(spec);
    inst.input = InputBlock::create_file(&dir, std::process::id());
    let mut instances = vec![inst];
    hub.publish_session(
        &mut instances,
        &[false],
        &[true],
        None,
        None,
        PaneProjection::default(),
        &[],
    );
    let got = instances[0]
        .input
        .as_ref()
        .unwrap()
        .header()
        .read_stable()
        .unwrap();
    assert_eq!(got.mode, InputMode::Virtual);
    assert_eq!(got.flags, INPUT_FLAG_PAD_HELD);
}

#[test]
fn route_profile_supports_split_kbm_multi_pad_and_wgi_overflow() {
    use peerparty_launcher_rt::launch_types::{
        InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding,
    };

    let mut d = devices();
    // Add a 3rd pad representing Xbox #5 WGI overflow (`xinput_slot: None, wgi_id != 0`).
    d.pads.push(VirtualPad {
        connected: true,
        buttons: 0x4000,
        xinput_slot: None,
        hid_key: 0,
        wgi_id: 0x5555_0005,
        ..Default::default()
    });
    d.pad_claim_press = vec![false, false, true];

    // Player 1 gets pinned Keyboard #1 ONLY + two controllers (port 0 = pad 0, port 1 = Xbox #5 WGI overflow).
    let p1 = InstanceInputs {
        keyboard: KbmDeviceBinding::Pinned(0xaaaa_1111),
        mouse: KbmDeviceBinding::None,
        pads: vec![PadPortBinding::AnyPad, PadPortBinding::AnyPad],
        mode: InstanceInputMode::default(),
    };
    let s1 = route_profile(
        &p1,
        &[0, 2],
        false,
        false,
        false,
        None,
        PaneProjection::default(),
        PaneProjection::default(),
        &d,
    );
    assert!(s1.keyboard.active);
    assert_eq!(s1.keyboard.device_key, 0xaaaa_1111);
    assert!(!s1.mouse.active);
    assert_eq!(s1.effective_pad_count(), 2);
    assert_eq!(s1.pad_at(0).unwrap().buttons, 0x1000);
    assert_eq!(s1.pad_at(1).unwrap().wgi_id, 0x5555_0005);
    assert!(s1.port_claim_press(1));

    // Player 2 gets pinned Mouse #1 ONLY (split from P1's keyboard!) with virtual cursor active.
    let p2 = InstanceInputs {
        keyboard: KbmDeviceBinding::None,
        mouse: KbmDeviceBinding::Pinned(0xbbbb_2222),
        pads: Vec::new(),
        mode: InstanceInputMode::default(),
    };
    let s2 = route_profile(
        &p2,
        &[],
        false,
        false,
        true,
        None,
        PaneProjection::default(),
        PaneProjection::default(),
        &d,
    );
    assert!(!s2.keyboard.active);
    assert!(s2.mouse.active);
    assert_eq!(s2.mouse.device_key, 0xbbbb_2222);
    assert!(s2.mouse.virtual_cursor);
    assert!(!s2.any_pad_connected());
}

#[test]
fn route_profile_preserves_compositor_hwnd_while_overlay_open_or_watch_only() {
    let d = Devices::default();
    let idle_pane = PaneProjection {
        compositor_hwnd: 0x0015_0bfa,
        ..Default::default()
    };
    let normal = InstanceInputs::default();
    let blocked = route_profile(
        &normal,
        &[],
        true,
        false,
        false,
        None,
        PaneProjection::default(),
        idle_pane,
        &d,
    );
    assert_eq!(blocked.mode, InputMode::BlockAll);
    assert_eq!(blocked.pane.compositor_hwnd, 0x0015_0bfa);

    let watch = InstanceInputs {
        mode: InstanceInputMode::WatchOnly,
        ..Default::default()
    };
    let watch_snap = route_profile(
        &watch,
        &[],
        false,
        false,
        false,
        None,
        PaneProjection::default(),
        idle_pane,
        &d,
    );
    assert_eq!(watch_snap.mode, InputMode::BlockAll);
    assert_eq!(watch_snap.pane.compositor_hwnd, 0x0015_0bfa);
}

#[cfg(windows)]
#[test]
fn virtual_kbm_filter_and_hid_name_combining() {
    // Real hardware paths are kept.
    assert!(!raw::is_virtual_ghost(
        r"\\?\HID#VID_046D&PID_C548&MI_00#b&1478d915&0&0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"
    ));
    assert!(!raw::is_virtual_ghost(
        r"\\?\HID#VID_046D&PID_C548&MI_01&Col01#b&2c3c655a&0&0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}"
    ));
    assert!(!raw::is_virtual_ghost(
        r"\\?\ACPI#PNP0303#4&1a2b3c&0#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"
    ));

    // Root-enumerated, software, RDP, and virtual HID drivers are filtered out.
    assert!(raw::is_virtual_ghost(
        r"\\?\ROOT#FEIZHI_VIRTUAL_KEYBOARD#0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"
    ));
    assert!(raw::is_virtual_ghost(
        r"\??\ROOT#RDP_KBD#0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"
    ));
    assert!(raw::is_virtual_ghost(
        r"\\?\SWD#VIRTUAL_INPUT#0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}"
    ));
    assert!(raw::is_virtual_ghost(
        r"\\?\HID#VMULTI_MOUSE#0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}"
    ));

    // Friendly HID manufacturer + product combining avoids brand duplication.
    assert_eq!(
        raw::combine_hid_name("Logitech", "USB Receiver", KbmKind::Keyboard).as_deref(),
        Some("Logitech USB Receiver")
    );
    assert_eq!(
        raw::combine_hid_name("Logitech", "Logitech G502 HERO", KbmKind::Mouse).as_deref(),
        Some("Logitech G502 HERO")
    );
    assert_eq!(
        raw::combine_hid_name("Logitech, Inc.", "Logitech G502 HERO", KbmKind::Mouse).as_deref(),
        Some("Logitech G502 HERO")
    );
    assert_eq!(
        raw::combine_hid_name("", "USB Receiver", KbmKind::Mouse).as_deref(),
        Some("USB Receiver")
    );
    assert_eq!(
        raw::combine_hid_name("Corsair", "", KbmKind::Keyboard).as_deref(),
        Some("Corsair Keyboard")
    );
    assert_eq!(raw::combine_hid_name("  ", "  ", KbmKind::Keyboard), None);
}

#[cfg(windows)]
#[test]
fn shared_direct_mouse_updates_deltas_without_publish_stepping_them_back() {
    let mut block = InputBlock::create(std::process::id()).expect("input block");
    let mapping = block.mapping();
    let fm = mapping.fast_mouse().expect("fast mouse block");
    let mut s = InputSnapshot {
        mode: InputMode::Virtual,
        mouse: VirtualMouse {
            active: true,
            cursor_x: 100,
            cursor_y: 200,
            delta_x: 10,
            delta_y: 20,
            buttons: MOUSE_LEFT,
            ..Default::default()
        },
        ..Default::default()
    };
    block.set_direct_mouse(true);
    assert!(block.publish(&s));
    assert_eq!(fm.read().unwrap().delta_x, 10);

    // Simulate `peerparty-rawinput` writing fresher raw deltas for the active shared mouse.
    let mut st = raw::ThreadState::default();
    st.routing = std::sync::Arc::new(DirectRouting {
        shared_mouse: Some(DirectMouseTarget {
            mapping: mapping.clone(),
            hwnd: 0,
            client_w: 1280,
            client_h: 720,
            virtual_cursor: false,
            wake_event: None,
            active: true,
        }),
        paused: false,
        ..Default::default()
    });
    raw::direct_mouse(
        &mut st,
        0x1234,
        &[RawEvent::Motion {
            device: 0x1234,
            dx: 5,
            dy: -4,
        }],
    );
    let after_raw = fm.read().unwrap();
    assert_eq!((after_raw.delta_x, after_raw.delta_y), (15, 16));
    assert_eq!(
        (after_raw.cursor_x, after_raw.cursor_y),
        (100, 200),
        "live OS cursor coords untouched"
    );

    // A slightly stale 60 Hz snapshot from `publish()` updates cursor coords without
    // stepping `delta_x`/`delta_y` backward.
    s.mouse.cursor_x = 120;
    s.mouse.cursor_y = 210;
    assert!(block.publish(&s));
    let after_pub = fm.read().unwrap();
    assert_eq!((after_pub.cursor_x, after_pub.cursor_y), (120, 210));
    assert_eq!(
        (after_pub.delta_x, after_pub.delta_y),
        (15, 16),
        "lock-free raw deltas preserved"
    );

    // Deactivating mouse (e.g. focus moved away or overlay opened) writes full reset.
    s.mouse.active = false;
    s.mouse.buttons = 0;
    assert!(block.publish(&s));
    let after_off = fm.read().unwrap();
    assert!(!after_off.active);
    assert_eq!(after_off.buttons, 0);
}

#[test]
fn compute_pad_standby_rules_and_latching() {
    let auto = InstanceInputs::auto();
    let kbm = peerparty_launcher_rt::launch_types::SlotInput::KeyboardMouse.to_profile();
    let any_pad = peerparty_launcher_rt::launch_types::SlotInput::Controller.to_profile();
    let watch = InstanceInputs {
        mode: InstanceInputMode::WatchOnly,
        ..InstanceInputs::auto()
    };

    // 0 physical pads: Auto stays OFF, AnyPad turns ON, KB/M and WatchOnly stay OFF.
    let (mut l_auto, mut l_any, mut l_kbm, mut l_watch) = (false, false, false, false);
    assert!(!compute_pad_standby(&auto, false, false, true, &mut l_auto));
    assert!(compute_pad_standby(
        &any_pad, false, false, true, &mut l_any
    ));
    assert!(!compute_pad_standby(&kbm, false, true, true, &mut l_kbm));
    assert!(!compute_pad_standby(
        &watch,
        false,
        true,
        true,
        &mut l_watch
    ));

    // 1+ physical pads: unseated Auto turns ON and latches so it never unplugs later.
    let mut l_seat1 = false;
    assert!(compute_pad_standby(&auto, false, true, true, &mut l_seat1));
    assert!(l_seat1);
    assert!(
        compute_pad_standby(&auto, false, false, true, &mut l_seat1),
        "latched standby persists"
    );

    // Tentative Auto seat that had a pad connected latches so migrating the pad away
    // transitions quietly to Standby instead of unplugging.
    let mut l_seat0 = false;
    assert!(!compute_pad_standby(&auto, true, true, true, &mut l_seat0));
    assert!(l_seat0);
    assert!(compute_pad_standby(&auto, false, true, true, &mut l_seat0));

    // Escape hatch (`PEERPARTY_PAD_STANDBY=0`) disables Standby everywhere.
    let mut l_off = true;
    assert!(!compute_pad_standby(
        &any_pad, false, true, false, &mut l_off
    ));
    assert!(!l_off);
}

#[test]
fn publish_session_preserves_per_pane_compositor_hwnds() {
    let mut hub = InputHub::new();
    #[cfg(any(windows, unix))]
    {
        hub.raw_started = true;
    }
    let dir = std::env::temp_dir();
    let mut instances: Vec<InstanceConn> = [
        InputAssignment::Controller { index: 0 },
        InputAssignment::Controller { index: 1 },
        InputAssignment::KeyboardMouse {
            device_id: ANY_KEYBOARD,
        },
    ]
    .into_iter()
    .enumerate()
    .map(|(i, a)| {
        let mut spec = InstanceSpec::solo(InstanceId(i as u32), i as u32);
        spec.input_assignment = a;
        let mut inst = InstanceConn::detached(spec);
        inst.input = InputBlock::create_file(&dir, std::process::id());
        inst
    })
    .collect();

    let pane_hwnds = [0x1111_0001u64, 0x2222_0002, 0x3333_0003];
    let focus_pane = PaneProjection {
        dest_x: 10,
        dest_y: 20,
        dest_w: 960,
        dest_h: 540,
        uv_bits: [0; 4],
        compositor_hwnd: 0x1111_0001,
        flags: 3,
    };
    hub.publish_session(
        &mut instances,
        &[false; 3],
        &[false; 3],
        Some(0),
        None,
        focus_pane,
        &pane_hwnds,
    );
    let read_pane = |inst: &InstanceConn| {
        inst.input
            .as_ref()
            .unwrap()
            .header()
            .read_stable()
            .unwrap()
            .pane
    };
    assert_eq!(read_pane(&instances[0]), focus_pane);
    assert_eq!(
        read_pane(&instances[1]),
        PaneProjection {
            compositor_hwnd: 0x2222_0002,
            ..Default::default()
        }
    );
    assert_eq!(
        read_pane(&instances[2]),
        PaneProjection {
            compositor_hwnd: 0x3333_0003,
            ..Default::default()
        }
    );

    // With focus == None (e.g. ShellUi open or pre-loop publish), every pane keeps its own monitor HWND.
    let shell_pane = PaneProjection {
        compositor_hwnd: 0x1111_0001,
        ..Default::default()
    };
    hub.publish_session(
        &mut instances,
        &[false; 3],
        &[false; 3],
        None,
        None,
        shell_pane,
        &pane_hwnds,
    );
    assert_eq!(read_pane(&instances[0]).compositor_hwnd, 0x1111_0001);
    assert_eq!(read_pane(&instances[1]).compositor_hwnd, 0x2222_0002);
    assert_eq!(read_pane(&instances[2]).compositor_hwnd, 0x3333_0003);

    // Zero entries or an empty slice fall back to `focus_pane.compositor_hwnd`.
    let fallback_pane = PaneProjection {
        compositor_hwnd: 0xaaaa_0000,
        ..Default::default()
    };
    hub.publish_session(
        &mut instances,
        &[false; 3],
        &[false; 3],
        None,
        None,
        fallback_pane,
        &[0, 0x2222_0002, 0],
    );
    assert_eq!(read_pane(&instances[0]).compositor_hwnd, 0xaaaa_0000);
    assert_eq!(read_pane(&instances[1]).compositor_hwnd, 0x2222_0002);
    assert_eq!(read_pane(&instances[2]).compositor_hwnd, 0xaaaa_0000);

    let empty_fallback = PaneProjection {
        compositor_hwnd: 0xbbbb_0000,
        ..Default::default()
    };
    hub.publish_session(
        &mut instances,
        &[false; 3],
        &[false; 3],
        None,
        None,
        empty_fallback,
        &[],
    );
    assert_eq!(read_pane(&instances[0]).compositor_hwnd, 0xbbbb_0000);
    assert_eq!(read_pane(&instances[1]).compositor_hwnd, 0xbbbb_0000);
    assert_eq!(read_pane(&instances[2]).compositor_hwnd, 0xbbbb_0000);
}

#[test]
fn publish_profiles_and_kbm_preserve_per_pane_compositor_hwnds() {
    let mut hub = InputHub::new();
    #[cfg(any(windows, unix))]
    {
        hub.raw_started = true;
    }
    let dir = std::env::temp_dir();
    let mut instances: Vec<InstanceConn> = (0..3)
        .map(|i| {
            let spec = InstanceSpec::solo(InstanceId(i as u32), i as u32);
            let mut inst = InstanceConn::detached(spec);
            inst.input = InputBlock::create_file(&dir, std::process::id());
            inst
        })
        .collect();
    let profiles = vec![
        InstanceInputs {
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: Vec::new(),
            mode: InstanceInputMode::default(),
        },
        InstanceInputs {
            keyboard: KbmDeviceBinding::Pinned(0xaaaa_1111),
            mouse: KbmDeviceBinding::Pinned(0xbbbb_2222),
            pads: Vec::new(),
            mode: InstanceInputMode::default(),
        },
        InstanceInputs {
            keyboard: KbmDeviceBinding::None,
            mouse: KbmDeviceBinding::None,
            pads: Vec::new(),
            mode: InstanceInputMode::default(),
        },
    ];
    let seat_map = vec![Vec::new(), Vec::new(), Vec::new()];
    let pane_hwnds = [0x1001u64, 0x2002, 0x3003];
    let read_snap =
        |inst: &InstanceConn| inst.input.as_ref().unwrap().header().read_stable().unwrap();

    // Pane 0 focused: Pane 0 gets full focus projection; Pane 1 (pinned KB/M on secondary
    // monitor) and Pane 2 keep their own monitor HWNDs across both publish paths.
    let focus_pane_0 = PaneProjection {
        dest_x: 0,
        dest_y: 0,
        dest_w: 1920,
        dest_h: 1080,
        uv_bits: [0; 4],
        compositor_hwnd: 0x1001,
        flags: 3,
    };
    hub.publish_session_profiles(
        &mut instances,
        &profiles,
        &seat_map,
        &[false; 3],
        &[false; 3],
        Some(0),
        false,
        None,
        focus_pane_0,
        &pane_hwnds,
    );
    assert_eq!(read_snap(&instances[0]).pane, focus_pane_0);
    assert_eq!(
        read_snap(&instances[1]).pane,
        PaneProjection {
            compositor_hwnd: 0x2002,
            ..Default::default()
        }
    );
    assert_eq!(
        read_snap(&instances[2]).pane,
        PaneProjection {
            compositor_hwnd: 0x3003,
            ..Default::default()
        }
    );

    hub.publish_kbm_profiles(
        &mut instances,
        &profiles,
        Some(0),
        false,
        None,
        focus_pane_0,
        &pane_hwnds,
    );
    assert_eq!(read_snap(&instances[0]).pane, focus_pane_0);
    assert_eq!(
        read_snap(&instances[1]).pane,
        PaneProjection {
            compositor_hwnd: 0x2002,
            ..Default::default()
        }
    );
    assert!(read_snap(&instances[1]).mouse.active);
    assert_eq!(
        read_snap(&instances[2]).pane,
        PaneProjection {
            compositor_hwnd: 0x3003,
            ..Default::default()
        }
    );

    // Pane 1 focused (secondary monitor with pinned KB/M): Pane 0 and Pane 2 keep their own HWNDs.
    let focus_pane_1 = PaneProjection {
        dest_x: 1920,
        dest_y: 0,
        dest_w: 2560,
        dest_h: 1440,
        uv_bits: [0; 4],
        compositor_hwnd: 0x2002,
        flags: 3,
    };
    hub.publish_session_profiles(
        &mut instances,
        &profiles,
        &seat_map,
        &[false; 3],
        &[false; 3],
        Some(1),
        false,
        None,
        focus_pane_1,
        &pane_hwnds,
    );
    assert_eq!(
        read_snap(&instances[0]).pane,
        PaneProjection {
            compositor_hwnd: 0x1001,
            ..Default::default()
        }
    );
    assert_eq!(read_snap(&instances[1]).pane, focus_pane_1);
    assert_eq!(
        read_snap(&instances[2]).pane,
        PaneProjection {
            compositor_hwnd: 0x3003,
            ..Default::default()
        }
    );

    hub.publish_kbm_profiles(
        &mut instances,
        &profiles,
        Some(1),
        false,
        None,
        focus_pane_1,
        &pane_hwnds,
    );
    assert_eq!(
        read_snap(&instances[0]).pane,
        PaneProjection {
            compositor_hwnd: 0x1001,
            ..Default::default()
        }
    );
    assert_eq!(read_snap(&instances[1]).pane, focus_pane_1);
    assert_eq!(
        read_snap(&instances[2]).pane,
        PaneProjection {
            compositor_hwnd: 0x3003,
            ..Default::default()
        }
    );

    // focus == None (e.g. ShellUi open on Monitor 0 blocking Pane 0 while Pane 1 keeps playing):
    // every pane preserves its own monitor HWND in both full and fast KBM publishes.
    let shell_pane = PaneProjection {
        compositor_hwnd: 0x1001,
        ..Default::default()
    };
    hub.publish_session_profiles(
        &mut instances,
        &profiles,
        &seat_map,
        &[true, false, false],
        &[false; 3],
        None,
        false,
        None,
        shell_pane,
        &pane_hwnds,
    );
    assert_eq!(read_snap(&instances[0]).mode, InputMode::BlockAll);
    assert_eq!(
        read_snap(&instances[0]).pane,
        PaneProjection {
            compositor_hwnd: 0x1001,
            ..Default::default()
        }
    );
    assert_eq!(read_snap(&instances[1]).mode, InputMode::Virtual);
    assert_eq!(
        read_snap(&instances[1]).pane,
        PaneProjection {
            compositor_hwnd: 0x2002,
            ..Default::default()
        }
    );
    assert_eq!(
        read_snap(&instances[2]).pane,
        PaneProjection {
            compositor_hwnd: 0x3003,
            ..Default::default()
        }
    );

    hub.publish_kbm_profiles(
        &mut instances,
        &profiles,
        None,
        false,
        None,
        shell_pane,
        &pane_hwnds,
    );
    assert_eq!(read_snap(&instances[0]).mode, InputMode::BlockAll);
    assert_eq!(
        read_snap(&instances[0]).pane,
        PaneProjection {
            compositor_hwnd: 0x1001,
            ..Default::default()
        }
    );
    assert_eq!(
        read_snap(&instances[1]).pane,
        PaneProjection {
            compositor_hwnd: 0x2002,
            ..Default::default()
        }
    );
    assert_eq!(
        read_snap(&instances[2]).pane,
        PaneProjection {
            compositor_hwnd: 0x3003,
            ..Default::default()
        }
    );

    // multi_mouse = true: focused pane uses virtual cursor (idle projection) while every pane keeps its own HWND.
    hub.publish_session_profiles(
        &mut instances,
        &profiles,
        &seat_map,
        &[false; 3],
        &[false; 3],
        Some(0),
        true,
        None,
        focus_pane_0,
        &pane_hwnds,
    );
    assert_eq!(
        read_snap(&instances[0]).pane,
        PaneProjection {
            compositor_hwnd: 0x1001,
            ..Default::default()
        }
    );
    assert_eq!(
        read_snap(&instances[1]).pane,
        PaneProjection {
            compositor_hwnd: 0x2002,
            ..Default::default()
        }
    );
    assert_eq!(
        read_snap(&instances[2]).pane,
        PaneProjection {
            compositor_hwnd: 0x3003,
            ..Default::default()
        }
    );

    hub.publish_kbm_profiles(
        &mut instances,
        &profiles,
        Some(0),
        true,
        None,
        focus_pane_0,
        &pane_hwnds,
    );
    assert_eq!(
        read_snap(&instances[0]).pane,
        PaneProjection {
            compositor_hwnd: 0x1001,
            ..Default::default()
        }
    );
    assert_eq!(
        read_snap(&instances[1]).pane,
        PaneProjection {
            compositor_hwnd: 0x2002,
            ..Default::default()
        }
    );
    assert_eq!(
        read_snap(&instances[2]).pane,
        PaneProjection {
            compositor_hwnd: 0x3003,
            ..Default::default()
        }
    );
}

#[test]
fn block_all_overlay_preserves_standby_flag_for_non_watch_only_copies() {
    use peerparty_launcher_rt::launch_types::PadPortBinding;

    let mut hub = InputHub::new();
    let dir = std::env::temp_dir();
    let mut instances: Vec<InstanceConn> = (0..2)
        .map(|i| {
            let spec = InstanceSpec::solo(InstanceId(i as u32), i as u32);
            let mut inst = InstanceConn::detached(spec);
            inst.input = InputBlock::create_file(&dir, std::process::id());
            inst
        })
        .collect();
    let profiles = vec![
        InstanceInputs {
            mode: InstanceInputMode::default(),
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::AnyPad],
        },
        InstanceInputs {
            mode: InstanceInputMode::WatchOnly,
            keyboard: KbmDeviceBinding::None,
            mouse: KbmDeviceBinding::None,
            pads: vec![],
        },
    ];
    let seat_map = vec![vec![0], vec![]];
    let pane_hwnds = [0x1001u64, 0x2002];
    let read_snap =
        |inst: &InstanceConn| inst.input.as_ref().unwrap().header().read_stable().unwrap();
    hub.publish_session_profiles(
        &mut instances,
        &profiles,
        &seat_map,
        &[true, true],
        &[false, false],
        None,
        false,
        None,
        PaneProjection::default(),
        &pane_hwnds,
    );
    let p0 = read_snap(&instances[0]);
    let p1 = read_snap(&instances[1]);
    assert_eq!(p0.mode, InputMode::BlockAll);
    assert_ne!(
        p0.flags & INPUT_FLAG_PAD_STANDBY,
        0,
        "launching/overlay BlockAll must keep standby flag so startup HID/DirectInput enumeration exposes a cloaked anchor"
    );
    assert_eq!(p1.mode, InputMode::BlockAll);
    assert_eq!(
        p1.flags & INPUT_FLAG_PAD_STANDBY,
        0,
        "WatchOnly copy must not get standby flag"
    );
}

#[test]
fn publish_pads_profiles_updates_virtual_pads_without_clobbering_kbm_or_blocked() {
    use peerparty_launcher_rt::launch_types::PadPortBinding;

    let mut hub = InputHub::new();
    let dir = std::env::temp_dir();
    let mut instances: Vec<InstanceConn> = (0..2)
        .map(|i| {
            let spec = InstanceSpec::solo(InstanceId(i as u32), i as u32);
            let mut inst = InstanceConn::detached(spec);
            inst.input = InputBlock::create_file(&dir, std::process::id());
            inst
        })
        .collect();
    let profiles = vec![
        InstanceInputs {
            mode: InstanceInputMode::default(),
            keyboard: KbmDeviceBinding::Shared,
            mouse: KbmDeviceBinding::Shared,
            pads: vec![PadPortBinding::Auto],
        },
        InstanceInputs {
            mode: InstanceInputMode::default(),
            keyboard: KbmDeviceBinding::None,
            mouse: KbmDeviceBinding::None,
            pads: vec![PadPortBinding::Auto],
        },
    ];
    let seat_map = vec![vec![0], vec![1]];
    let pane_hwnds = [0x1001u64, 0x2002];

    // Establish initial Virtual snapshots (instance 0 open=false, instance 1 open=true -> BlockAll).
    hub.publish_session_profiles(
        &mut instances,
        &profiles,
        &seat_map,
        &[false, true],
        &[false, false],
        Some(0),
        false,
        None,
        PaneProjection {
            compositor_hwnd: 0x1001,
            ..Default::default()
        },
        &pane_hwnds,
    );
    let p0_before = instances[0]
        .input
        .as_ref()
        .unwrap()
        .header()
        .read_stable()
        .unwrap();
    let p1_before = instances[1]
        .input
        .as_ref()
        .unwrap()
        .header()
        .read_stable()
        .unwrap();
    assert_eq!(p0_before.mode, InputMode::Virtual);
    assert_eq!(p1_before.mode, InputMode::BlockAll);

    // Fast pad-only publish must preserve existing pane/KBM metadata on Virtual copies
    // and never touch BlockAll / open / pads_held copies.
    hub.publish_pads_profiles(
        &mut instances,
        &profiles,
        &seat_map,
        &[false, true],
        &[false, false],
    );
    let p0_after = instances[0]
        .input
        .as_ref()
        .unwrap()
        .header()
        .read_stable()
        .unwrap();
    let p1_after = instances[1]
        .input
        .as_ref()
        .unwrap()
        .header()
        .read_stable()
        .unwrap();
    assert_eq!(p0_after.mode, InputMode::Virtual);
    assert_eq!(p0_after.pane, p0_before.pane);
    assert_eq!(p1_after.mode, InputMode::BlockAll);
}
