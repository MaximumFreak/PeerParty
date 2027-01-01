//! SHM block round-trip, hub publishing, standby, and direct-mouse tests.

use super::*;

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
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 mapping name.
    let map = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, wide.as_ptr()) };
    assert!(!map.is_null());
    // SAFETY: `map` is a valid file mapping handle for at least `INPUT_BLOCK_SIZE` bytes.
    let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, INPUT_BLOCK_SIZE) };
    // SAFETY: `view.Value` points to the mapped `INPUT_BLOCK_SIZE`-byte `InputHeader`.
    let reader = unsafe { InputHeader::from_raw(view.Value.cast(), INPUT_BLOCK_SIZE) }.unwrap();
    round_trip(&mut block, reader);
    // SAFETY: `view` and `map` are valid handles owned by this test and no longer aliased.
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
            let word = unsafe {
                &*(reader as *const InputHeader as *const std::sync::atomic::AtomicU32).add(i)
            };
            word.store(v, std::sync::atomic::Ordering::Relaxed);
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
    let no_held = [false; 4];
    hub.publish_session(
        &mut instances,
        (&[false; 4], &no_held),
        (None, None, PaneProjection::default(), &[]),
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
            InputMode::Virtual
        ]
    );
    hub.publish_session(
        &mut instances,
        (&[true; 4], &no_held),
        (None, None, PaneProjection::default(), &[]),
    );
    assert!(
        instances[..3]
            .iter()
            .all(|i| i.input.as_ref().unwrap().header().mode() == InputMode::BlockAll)
    );
    hub.publish_session(
        &mut instances,
        (&[false; 4], &no_held),
        (None, None, PaneProjection::default(), &[]),
    );
    assert_eq!(
        instances[2].input.as_ref().unwrap().header().mode(),
        InputMode::Virtual,
        "closed again"
    );
    // One player's overlay open holds back that copy alone.
    hub.publish_session(
        &mut instances,
        (&[false, false, true, false], &no_held),
        (None, None, PaneProjection::default(), &[]),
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
        (&[true, false, false, false], &no_held),
        (None, None, PaneProjection::default(), &[]),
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
        (&[false], &[true]),
        (None, None, PaneProjection::default(), &[]),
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
    st.engine.routing = std::sync::Arc::new(DirectRouting {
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
    let kbm = peerparty_rt::launch_types::SlotInput::KeyboardMouse.to_profile();
    let any_pad = peerparty_rt::launch_types::SlotInput::Controller.to_profile();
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
