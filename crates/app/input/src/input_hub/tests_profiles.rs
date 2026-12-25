//! Profile routing, virtual KBM filtering, and per-pane HWND tests.

use super::*;

#[test]
fn route_profile_supports_split_kbm_multi_pad_and_wgi_overflow() {
    use peerparty_rt::launch_types::{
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
        RouteCtx {
            profile: &p1,
            flat_seats: &[0, 2],
            overlay_open: false,
            is_focus: false,
            multi_mouse: false,
            focus_cursor: None,
            focus_pane: PaneProjection::default(),
            idle_pane: PaneProjection::default(),
        },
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
        RouteCtx {
            profile: &p2,
            flat_seats: &[],
            overlay_open: false,
            is_focus: false,
            multi_mouse: true,
            focus_cursor: None,
            focus_pane: PaneProjection::default(),
            idle_pane: PaneProjection::default(),
        },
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
        RouteCtx {
            profile: &normal,
            flat_seats: &[],
            overlay_open: true,
            is_focus: false,
            multi_mouse: false,
            focus_cursor: None,
            focus_pane: PaneProjection::default(),
            idle_pane,
        },
        &d,
    );
    assert_eq!(blocked.mode, InputMode::BlockAll);
    assert_eq!(blocked.pane.compositor_hwnd, 0x0015_0bfa);

    let watch = InstanceInputs {
        mode: InstanceInputMode::WatchOnly,
        ..Default::default()
    };
    let watch_snap = route_profile(
        RouteCtx {
            profile: &watch,
            flat_seats: &[],
            overlay_open: false,
            is_focus: false,
            multi_mouse: false,
            focus_cursor: None,
            focus_pane: PaneProjection::default(),
            idle_pane,
        },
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
    use peerparty_rt::launch_types::PadPortBinding;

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
    use peerparty_rt::launch_types::PadPortBinding;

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

#[test]
fn assign_non_xinput_slots_numbers_only_connected_non_xinput_pads() {
    let mut pads = [
        VirtualPad {
            connected: true,
            xinput_slot: Some(0),
            non_xinput_slot: Some(9), // cleared for XInput pads
            ..Default::default()
        },
        VirtualPad {
            connected: false,
            xinput_slot: None,
            non_xinput_slot: Some(9), // cleared for disconnected pads
            ..Default::default()
        },
        VirtualPad {
            connected: true,
            xinput_slot: None,
            hid_key: 0x1111,
            ..Default::default()
        },
        VirtualPad {
            connected: true,
            xinput_slot: Some(1),
            ..Default::default()
        },
        VirtualPad {
            connected: true,
            xinput_slot: None,
            hid_key: 0x2222,
            ..Default::default()
        },
    ];
    assign_non_xinput_slots(&mut pads);
    assert_eq!(pads[0].non_xinput_slot, None);
    assert_eq!(pads[1].non_xinput_slot, None);
    assert_eq!(pads[2].non_xinput_slot, Some(0));
    assert_eq!(pads[3].non_xinput_slot, None);
    assert_eq!(pads[4].non_xinput_slot, Some(1));
}
