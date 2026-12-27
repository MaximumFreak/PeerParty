use super::*;

fn raw(kind: u16, code: u16, value: i32) -> Vec<u8> {
    let mut v = vec![0u8; EVENT_SIZE - 8];
    v.extend_from_slice(&kind.to_ne_bytes());
    v.extend_from_slice(&code.to_ne_bytes());
    v.extend_from_slice(&value.to_ne_bytes());
    v
}

#[test]
fn events_come_out_of_a_read_whole() {
    let mut buf = raw(EV_KEY, 0x130, 1);
    buf.extend(raw(EV_SYN, SYN_REPORT, 0));
    buf.extend_from_slice(&[1, 2, 3]);
    let got: Vec<Event> = events(&buf).collect();
    assert_eq!(
        got,
        [
            Event {
                kind: EV_KEY,
                code: 0x130,
                value: 1
            },
            Event {
                kind: EV_SYN,
                code: SYN_REPORT,
                value: 0
            }
        ]
    );
}

/// Buttons, the hat and the stick into the layout, handed out at each report.
#[test]
fn a_packet_becomes_the_layouts_state() {
    let mut t = Translate::new(Ranges::default());
    let feed = |t: &mut Translate, kind, code, value| t.apply(Event { kind, code, value });
    assert!(
        feed(&mut t, EV_KEY, 0x130, 1).is_none(),
        "nothing until the report"
    );
    feed(&mut t, EV_KEY, 0x13c, 1);
    feed(&mut t, EV_ABS, ABS_HAT0X, 1);
    feed(&mut t, EV_ABS, ABS_HAT0Y, -1);
    let s = feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap();
    assert_eq!(s.buttons, SOUTH | HOME | RIGHT | UP);
    // Autorepeat is still down; release lets go.
    feed(&mut t, EV_KEY, 0x130, 2);
    feed(&mut t, EV_KEY, 0x13c, 0);
    feed(&mut t, EV_ABS, ABS_HAT0X, 0);
    feed(&mut t, EV_ABS, ABS_HAT0Y, 0);
    assert_eq!(feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap().buttons, SOUTH);
    // The stick: evdev's down is the layout's down (negative), folding into the d-pad.
    feed(&mut t, EV_ABS, ABS_Y, 32767);
    let s = feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap();
    assert!(s.ly < -0.99 && s.with_stick() & DOWN != 0, "{s:?}");
    // Keys that aren't the layout's are ignored.
    feed(&mut t, EV_KEY, 0x13f, 1);
    assert_eq!(feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap().buttons, SOUTH);
    // The right stick (up positive), the triggers' travel, the stick clicks.
    feed(&mut t, EV_ABS, ABS_RX, 32767);
    feed(&mut t, EV_ABS, ABS_RY, -32768);
    feed(&mut t, EV_ABS, ABS_Z, 255);
    feed(&mut t, EV_KEY, 0x13e, 1);
    let s = feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap();
    assert!(
        s.rx > 0.99 && s.ry > 0.99 && s.lt > 0.99 && s.rt == 0.0,
        "{s:?}"
    );
    assert_eq!(s.buttons, SOUTH | RSTICK);
    // A pad whose triggers are buttons.
    feed(&mut t, EV_KEY, BTN_TR2, 1);
    assert_eq!(feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap().rt, 1.0);
}

/// After the kernel dropped events, nothing stays held whose release may be lost.
#[test]
fn dropped_events_start_again_from_rest() {
    let mut t = Translate::new(Ranges::default());
    t.apply(Event {
        kind: EV_KEY,
        code: 0x131,
        value: 1,
    });
    t.apply(Event {
        kind: EV_SYN,
        code: SYN_REPORT,
        value: 0,
    });
    t.apply(Event {
        kind: EV_SYN,
        code: SYN_DROPPED,
        value: 0,
    });
    t.apply(Event {
        kind: EV_KEY,
        code: 0x130,
        value: 1,
    });
    assert_eq!(
        t.apply(Event {
            kind: EV_SYN,
            code: SYN_REPORT,
            value: 0
        })
        .unwrap()
        .buttons,
        0
    );
}

#[test]
fn axes_follow_their_ranges() {
    let near = |a: f32, b: f32| (a - b).abs() < 0.01;
    let u8r = AbsRange { min: 0, max: 255 };
    assert!(near(u8r.unit(0), -1.0) && near(u8r.unit(255), 1.0) && near(u8r.unit(128), 0.0));
    let s16 = AbsRange {
        min: -32768,
        max: 32767,
    };
    assert!(near(s16.unit(0), 0.0) && near(s16.unit(-32768), -1.0) && near(s16.unit(99_999), 1.0));
    assert_eq!(AbsRange { min: 5, max: 5 }.unit(5), 0.0);
    assert_eq!(
        (button(0x134), button(0x133), button(0x13b), button(0x999)),
        (Some(WEST), Some(NORTH), Some(START), None)
    );
    assert_eq!(
        (button_for(0x133, true), button_for(0x134, true)),
        (Some(WEST), Some(NORTH))
    );
    let mut xt = Translate::with_xbox_labels(Ranges::default(), true);
    xt.apply(Event {
        kind: EV_KEY,
        code: 0x133,
        value: 1,
    });
    assert_eq!(
        xt.apply(Event {
            kind: EV_SYN,
            code: SYN_REPORT,
            value: 0
        })
        .unwrap()
        .buttons,
        WEST
    );
    xt.apply(Event {
        kind: EV_KEY,
        code: 0x133,
        value: 0,
    });
    xt.apply(Event {
        kind: EV_KEY,
        code: 0x134,
        value: 1,
    });
    assert_eq!(
        xt.apply(Event {
            kind: EV_SYN,
            code: SYN_REPORT,
            value: 0
        })
        .unwrap()
        .buttons,
        NORTH
    );
    assert!(uses_xbox_labels(0x06, 0x28de, "Microsoft X-Box 360 pad 0"));
    assert!(uses_xbox_labels(
        0x03,
        0x045e,
        "Microsoft X-Box Series X pad"
    ));
    assert!(!uses_xbox_labels(
        0x03,
        0x28de,
        "Valve Software Steam Deck Controller"
    ));
    assert!(!uses_xbox_labels(
        0x05,
        0x054c,
        "DualSense Wireless Controller"
    ));
    assert!(!uses_xbox_labels(0x05, 0x057e, "Pro Controller"));
    assert!(!uses_xbox_labels(0x03, 0x2dc8, "8BitDo Pro 2"));
    assert!(is_event_node_name("event0"));
    assert!(is_event_node_name("event24"));
    assert!(!is_event_node_name("event"));
    assert!(!is_event_node_name("js0"));
    assert!(!is_event_node_name("mice"));
    assert!(!is_event_node_name("event0a"));
    assert_eq!(event_node_num("/dev/input/event2"), Some(2));
    assert_eq!(event_node_num("/dev/input/event10"), Some(10));
    assert!(event_node_num("/dev/input/event2") < event_node_num("/dev/input/event10"));
    assert_eq!(event_node_num("/dev/input/js0"), None);
    assert!(is_virtual_xbox_pad(0x06, "Microsoft X-Box 360 pad 0"));
    assert!(is_virtual_xbox_pad(0x06, "mIcRoSoFt x-BoX"));
    assert!(is_virtual_xbox_pad(0x06, "Café Microsoft X-Box pad"));
    assert!(!is_virtual_xbox_pad(0x06, "short"));
    assert!(!is_virtual_xbox_pad(0x03, "Microsoft X-Box 360 pad 0"));
    assert!(!is_virtual_xbox_pad(
        0x06,
        "Valve Steam Deck Virtual Gamepad"
    ));
}

#[test]
fn ff_rumble_abi_matches_linux_uapi() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<FfEffect>(), 48);
        assert_eq!(eviocsff_ioctl(), 0x4030_4580);
    }
    let eff = FfEffect::rumble(-1, 16, 0, 0x1800);
    assert_eq!(eff.kind, FF_RUMBLE);
    assert_eq!(eff.id, -1);
    assert_eq!(eff.replay.length, 16);
    // SAFETY: `FfEffect::rumble` initializes the `rumble` union variant.
    let weak = unsafe { eff.u.rumble.weak_magnitude };
    assert_eq!(weak, 0x1800);
    assert_eq!(
        crate::pad::Haptic::from_u8(1),
        Some(crate::pad::Haptic::Tick)
    );
    assert_eq!(
        crate::pad::Haptic::from_u8(2),
        Some(crate::pad::Haptic::Launch)
    );
    assert_eq!(crate::pad::Haptic::from_u8(0), None);
    #[cfg(target_os = "linux")]
    {
        assert!(device::is_fatal_ff_errno(libc::ENODEV));
        assert!(device::is_fatal_ff_errno(libc::ENXIO));
        assert!(device::is_fatal_ff_errno(libc::EBADF));
        assert!(device::is_fatal_ff_errno(libc::EIO));
        assert!(device::is_fatal_ff_errno(libc::EACCES));
        assert!(device::is_fatal_ff_errno(libc::EPERM));
        assert!(device::is_fatal_ff_errno(libc::ENOTTY));
        assert!(device::is_fatal_ff_errno(libc::EOPNOTSUPP));
        assert!(!device::is_fatal_ff_errno(libc::EAGAIN));
        assert!(!device::is_fatal_ff_errno(libc::EINTR));
        assert!(!device::is_fatal_ff_errno(libc::EINVAL));
    }
}

fn pad(path: &str, bus: u16, vid: u16, pid: u16, product: &str) -> PadSummary {
    PadSummary {
        path: path.into(),
        bus,
        vid,
        pid,
        product: product.into(),
    }
}

fn vpad(path: &str, idx: u32) -> PadSummary {
    pad(
        path,
        0x06,
        crate::steamdeck_hid::VALVE_VID,
        crate::steamdeck_hid::STEAM_VIRTUAL_PID,
        &format!("Microsoft X-Box 360 pad {idx}"),
    )
}

#[test]
fn steam_deck_with_one_external_dualsense_suppresses_virtual_mirror() {
    let dualsense = pad(
        "/dev/input/event15",
        0x05,
        0x054c,
        0x0df2,
        "DualSense Edge Wireless Controller",
    );
    let pad0 = vpad("/dev/input/event10", 0);
    let pad1 = vpad("/dev/input/event16", 1);

    assert_eq!(virtual_xbox_pad_index("Microsoft X-Box 360 pad 0"), Some(0));
    assert_eq!(virtual_xbox_pad_index("Microsoft X-Box 360 pad 1"), Some(1));
    assert_eq!(virtual_xbox_pad_index("Microsoft X-Box 360 pad"), None);
    assert!(is_external_physical_pad(0x05, 0x054c, 0x0df2));
    assert!(!is_external_physical_pad(0x03, 0x28de, 0x1205));
    assert!(!is_external_physical_pad(0x06, 0x28de, 0x11ff));

    // Simultaneous scan: physical opened first, then virtuals reconciled -> open pad 0 only.
    let plan = plan_virtual_pads(
        std::slice::from_ref(&dualsense),
        &[pad0.clone(), pad1.clone()],
        true,
        false,
    );
    assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
    assert!(plan.evict_paths.is_empty());

    // Physical-before-virtual hotplug: pad 0 + DualSense already open, pad 1 arrives -> suppressed.
    let plan = plan_virtual_pads(
        &[pad0.clone(), dualsense.clone()],
        std::slice::from_ref(&pad1),
        true,
        false,
    );
    assert!(plan.open_paths.is_empty());
    assert!(plan.evict_paths.is_empty());

    // Virtual-before-physical hotplug: pad 0 + pad 1 already open, DualSense arrives -> evict pad 1.
    let plan = plan_virtual_pads(
        &[pad0.clone(), pad1.clone(), dualsense.clone()],
        &[],
        true,
        false,
    );
    assert!(plan.open_paths.is_empty());
    assert_eq!(plan.evict_paths, vec!["/dev/input/event16"]);

    // Also works when virtual mirror reports 045e:028e instead of 28de:11ff.
    let pad1_ms = pad(
        "/dev/input/event17",
        0x06,
        0x045e,
        0x028e,
        "Microsoft X-Box 360 pad 1",
    );
    let plan = plan_virtual_pads(&[pad0, dualsense], &[pad1_ms], true, false);
    assert!(plan.open_paths.is_empty());
    assert!(plan.evict_paths.is_empty());
}

#[test]
fn steam_deck_with_two_external_controllers_keeps_only_deck_virtual_pad() {
    let dualsense = pad(
        "/dev/input/event15",
        0x05,
        0x054c,
        0x0df2,
        "DualSense Edge Wireless Controller",
    );
    let switch_pro = pad("/dev/input/event16", 0x05, 0x057e, 0x2009, "Pro Controller");
    let pad0 = vpad("/dev/input/event10", 0);
    let pad1 = vpad("/dev/input/event11", 1);
    let pad2 = vpad("/dev/input/event12", 2);

    // All 3 mirrored by Steam Input -> keep pad 0 only (total 3 controllers: pad 0 + 2 physical).
    let plan = plan_virtual_pads(
        &[dualsense.clone(), switch_pro.clone()],
        &[pad0.clone(), pad1.clone(), pad2.clone()],
        true,
        false,
    );
    assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
    assert!(plan.evict_paths.is_empty());

    // Virtual-before-physical: all 3 virtuals open, then 2 physicals arrive -> evict pad 1 and pad 2.
    let plan = plan_virtual_pads(
        &[
            pad0.clone(),
            pad1.clone(),
            pad2,
            dualsense.clone(),
            switch_pro.clone(),
        ],
        &[],
        true,
        false,
    );
    assert!(plan.open_paths.is_empty());
    assert_eq!(
        plan.evict_paths,
        vec!["/dev/input/event11", "/dev/input/event12"]
    );

    // Only 1 of the 2 external pads uses Steam Input (pad 0 + pad 1) -> still keep pad 0, drop pad 1.
    let plan = plan_virtual_pads(
        &[dualsense.clone(), switch_pro.clone()],
        &[pad0.clone(), pad1],
        true,
        false,
    );
    assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
    assert!(plan.evict_paths.is_empty());

    // Neither external pad uses Steam Input (only Deck pad 0 exists) -> keep pad 0.
    let plan = plan_virtual_pads(&[dualsense, switch_pro], &[pad0], true, false);
    assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
    assert!(plan.evict_paths.is_empty());
}

#[test]
fn desktop_linux_with_steam_input_suppresses_virtual_mirrors_without_hiding_standalone_virtuals() {
    let dualsense = pad(
        "/dev/input/event15",
        0x05,
        0x054c,
        0x0df2,
        "DualSense Wireless Controller",
    );
    let pad0 = vpad("/dev/input/event10", 0);
    let pad1 = vpad("/dev/input/event11", 1);

    // Physical-before-virtual: 1 DualSense + Steam Input pad 0 -> suppress pad 0 (1 controller total).
    let plan = plan_virtual_pads(
        std::slice::from_ref(&dualsense),
        std::slice::from_ref(&pad0),
        false,
        false,
    );
    assert!(plan.open_paths.is_empty());
    assert!(plan.evict_paths.is_empty());

    // Virtual-before-physical: pad 0 already open, DualSense arrives -> evict pad 0.
    let plan = plan_virtual_pads(&[pad0.clone(), dualsense.clone()], &[], false, false);
    assert!(plan.open_paths.is_empty());
    assert_eq!(plan.evict_paths, vec!["/dev/input/event10"]);

    // No physical pads, 1 standalone virtual pad (e.g. Remote Play) -> keep pad 0.
    let plan = plan_virtual_pads(&[], std::slice::from_ref(&pad0), false, false);
    assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
    assert!(plan.evict_paths.is_empty());

    // 1 physical DualSense + 2 virtual pads (1 mirror + 1 Remote Play) -> keep 1 virtual pad.
    let plan = plan_virtual_pads(&[dualsense], &[pad0, pad1], false, false);
    assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
    assert!(plan.evict_paths.is_empty());
}

#[test]
fn steam_deck_builtin_only_and_hidraw_handoff_behavior() {
    let pad0 = vpad("/dev/input/event10", 0);
    let pad1 = vpad("/dev/input/event11", 1);
    let hidraw_deck = pad(
        "hidraw:/dev/hidraw3",
        0x03,
        0x28de,
        0x1205,
        "Valve Steam Deck Controller (HID)",
    );
    let dualsense = pad(
        "/dev/input/event15",
        0x05,
        0x054c,
        0x0df2,
        "DualSense Edge Wireless Controller",
    );

    // Steam Deck with ONLY built-in controller and no hidraw fallback -> keep pad 0.
    let plan = plan_virtual_pads(&[], std::slice::from_ref(&pad0), true, false);
    assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
    assert!(plan.evict_paths.is_empty());

    // Direct hidraw active + Steam Input 28de:11ff pad 0 arrives -> suppress pad 0 (hidraw owns Deck).
    let plan = plan_virtual_pads(
        std::slice::from_ref(&hidraw_deck),
        std::slice::from_ref(&pad0),
        true,
        false,
    );
    assert!(plan.open_paths.is_empty());
    assert!(plan.evict_paths.is_empty());

    // Direct hidraw + external DualSense + 2 Steam Input virtual mirrors -> suppress both mirrors.
    let plan = plan_virtual_pads(
        &[hidraw_deck.clone(), dualsense.clone()],
        &[pad0.clone(), pad1],
        true,
        false,
    );
    assert!(plan.open_paths.is_empty());
    assert!(plan.evict_paths.is_empty());

    // If pad 0 was opened before hidraw arrived, evict pad 0 once hidraw is active.
    let plan = plan_virtual_pads(&[pad0, hidraw_deck.clone()], &[], true, false);
    assert!(plan.open_paths.is_empty());
    assert_eq!(plan.evict_paths, vec!["/dev/input/event10"]);

    // Active hidraw + external DualSense + non-Steam 045e:028e virtual mirror -> suppress mirror.
    let non_steam_vpad = pad(
        "/dev/input/event16",
        0x06,
        0x045e,
        0x028e,
        "Microsoft X-Box 360 pad 0",
    );
    let plan = plan_virtual_pads(&[hidraw_deck, dualsense], &[non_steam_vpad], true, false);
    assert!(plan.open_paths.is_empty());
    assert!(plan.evict_paths.is_empty());
}

#[test]
fn steam_deck_with_attached_companion_keeps_extra_virtual_pads_and_suppresses_external_mirrors() {
    let hidraw_deck = pad(
        "hidraw:/dev/hidraw3",
        0x03,
        0x28de,
        0x1205,
        "Valve Steam Deck Controller (HID)",
    );
    let dualsense = pad(
        "/dev/input/event15",
        0x05,
        0x054c,
        0x0df2,
        "DualSense Edge Wireless Controller",
    );
    let pad1 = vpad("/dev/input/event11", 1);
    let pad2 = vpad("/dev/input/event12", 2);

    // Deck hidraw + attached companion (pad 0 already excluded from virtual list) + Remote Play pad 1
    // -> must open pad 1 rather than double-counting hidraw_deck and dropping it.
    let plan = plan_virtual_pads(
        std::slice::from_ref(&hidraw_deck),
        std::slice::from_ref(&pad1),
        true,
        true,
    );
    assert_eq!(plan.open_paths, vec!["/dev/input/event11"]);
    assert!(plan.evict_paths.is_empty());

    // Deck hidraw + attached companion + external DualSense + DualSense mirror (pad 1) -> suppress pad 1.
    let plan = plan_virtual_pads(
        &[hidraw_deck.clone(), dualsense.clone()],
        std::slice::from_ref(&pad1),
        true,
        true,
    );
    assert!(plan.open_paths.is_empty());
    assert!(plan.evict_paths.is_empty());

    // Deck hidraw + attached companion + external DualSense + DualSense mirror (pad 1) + Remote Play (pad 2)
    // -> keep 1 virtual pad (exact 1:1 with the 1 non-physical controller).
    let plan = plan_virtual_pads(&[hidraw_deck, dualsense], &[pad1, pad2], true, true);
    assert_eq!(plan.open_paths, vec!["/dev/input/event11"]);
    assert!(plan.evict_paths.is_empty());
}

#[test]
fn hotplug_reverse_order_and_unplug_recovery() {
    let dualsense = pad(
        "/dev/input/event15",
        0x05,
        0x054c,
        0x0df2,
        "DualSense Edge Wireless Controller",
    );
    let pad1_early = vpad("/dev/input/event10", 1);
    let pad0_late = vpad("/dev/input/event16", 0);

    // If pad 1 somehow opened first on a lower event node alongside DualSense and pad 0 arrives later,
    // converge to keeping pad 0 and evicting pad 1.
    let plan = plan_virtual_pads(
        &[pad1_early.clone(), dualsense],
        std::slice::from_ref(&pad0_late),
        true,
        false,
    );
    assert_eq!(plan.open_paths, vec!["/dev/input/event16"]);
    assert_eq!(plan.evict_paths, vec!["/dev/input/event10"]);

    // After DualSense is unplugged, if a second virtual pad remains in /dev/input, it opens cleanly again.
    let plan = plan_virtual_pads(&[pad0_late], &[pad1_early], true, false);
    assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
    assert!(plan.evict_paths.is_empty());
}

#[test]
fn publish_state_wakes_only_on_actual_state_change() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _lock = crate::pad::TEST_WAKE_LOCK.lock();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    set_input_wake(Some(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    })));

    let state = peerparty_base::sync::Mutex::new(State::default());
    let seq0 = input_seq();

    // Identical state must not bump seq or fire the wake callback.
    assert!(!publish_state(&state, State::default()));
    assert_eq!(input_seq(), seq0);
    assert_eq!(wakes.load(Ordering::Relaxed), 0);

    // Actual state transition must bump seq and fire the wake callback once.
    let pressed = State {
        buttons: SOUTH,
        ..State::default()
    };
    assert!(publish_state(&state, pressed));
    assert!(input_seq() > seq0);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    // Repeating the same pressed state must not wake again.
    let seq1 = input_seq();
    assert!(!publish_state(&state, pressed));
    assert_eq!(input_seq(), seq1);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    set_input_wake(None);
}

#[test]
fn classify_evdev_read_retries_transient_errors_and_stops_on_eof() {
    assert_eq!(classify_evdev_read(Ok(0)), EvdevReadStep::Stop);
    assert_eq!(classify_evdev_read(Ok(24)), EvdevReadStep::Data(24));
    assert_eq!(
        classify_evdev_read(Err(std::io::Error::from(std::io::ErrorKind::Interrupted))),
        EvdevReadStep::Retry
    );
    assert_eq!(
        classify_evdev_read(Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))),
        EvdevReadStep::Retry
    );
    assert_eq!(
        classify_evdev_read(Err(std::io::Error::from(std::io::ErrorKind::NotFound))),
        EvdevReadStep::Stop
    );
}
