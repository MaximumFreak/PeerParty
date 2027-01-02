//! Haptics, style switching, Steam Deck handoff, device list sync, and HID correlation tests.

use super::*;

#[test]
fn in_use_non_nav_ignores_dpad_and_left_stick() {
    let idle = State::default();
    assert!(!idle.in_use_non_nav());

    // D-pad directions and Left Stick must NOT trigger in_use_non_nav.
    for dir in [UP, DOWN, LEFT, RIGHT] {
        let s = State {
            buttons: dir,
            ..State::default()
        };
        assert!(s.in_use());
        assert!(
            !s.in_use_non_nav(),
            "D-pad {dir:#x} must not light up UI nav"
        );
    }
    let lstick = State {
        lx: 0.9,
        ly: -0.8,
        ..State::default()
    };
    assert!(lstick.in_use());
    assert!(
        !lstick.in_use_non_nav(),
        "Left stick must not light up UI nav"
    );

    // Face buttons, triggers, and right stick MUST still trigger in_use_non_nav.
    assert!(
        State {
            buttons: SOUTH,
            ..State::default()
        }
        .in_use_non_nav()
    );
    assert!(
        State {
            lt: 0.8,
            ..State::default()
        }
        .in_use_non_nav()
    );
    assert!(
        State {
            rt: 0.8,
            ..State::default()
        }
        .in_use_non_nav()
    );
    assert!(
        State {
            rx: -0.9,
            ..State::default()
        }
        .in_use_non_nav()
    );
    assert!(
        State {
            ry: 0.9,
            ..State::default()
        }
        .in_use_non_nav()
    );
}

#[test]
fn disambiguate_device_labels_numbers_duplicates_only() {
    let mut devs = vec![
        DeviceInfo {
            id: "xinput:0".into(),
            label: "Xbox Controller".into(),
            badge: "XInput 1".into(),
            kind: DeviceKind::Gamepad,
            style: Style::Xbox,
            active: false,
        },
        DeviceInfo {
            id: "hid:054c:0ce6:1".into(),
            label: "DualSense".into(),
            badge: "PlayStation".into(),
            kind: DeviceKind::Gamepad,
            style: Style::PlayStation,
            active: false,
        },
        DeviceInfo {
            id: "xinput:1".into(),
            label: "Xbox Controller".into(),
            badge: "XInput 2".into(),
            kind: DeviceKind::Gamepad,
            style: Style::Xbox,
            active: false,
        },
    ];
    disambiguate_device_labels(&mut devs);
    assert_eq!(devs[0].label, "Xbox Controller #1");
    assert_eq!(devs[1].label, "DualSense");
    assert_eq!(devs[2].label, "Xbox Controller #2");
}

#[test]
fn haptic_params_and_roundtrip() {
    assert_eq!(Haptic::from_u8(Haptic::Tick as u8), Some(Haptic::Tick));
    assert_eq!(Haptic::from_u8(Haptic::Launch as u8), Some(Haptic::Launch));
    assert_eq!(Haptic::from_u8(0), None);
    let (tick_ms, tick_strong, tick_weak) = Haptic::Tick.params();
    let (launch_ms, launch_strong, launch_weak) = Haptic::Launch.params();
    assert!(tick_ms > 0 && tick_weak > 0 && tick_strong == 0);
    assert!(launch_ms > tick_ms && launch_strong > 0 && launch_weak >= tick_weak);
}

#[cfg(windows)]
#[test]
fn xinput_rumble_starts_rate_limits_and_stops_cleanly() {
    use peerparty_base::sync::Mutex as StdMutex;
    static CALLS: StdMutex<Vec<(u32, u16, u16)>> = StdMutex::new(Vec::new());
    unsafe extern "system" fn fake_set(slot: u32, vib: *const XInputVibration) -> u32 {
        // SAFETY: Caller passes a valid readable `XInputVibration` pointer for XInputSetState.
        let v = unsafe { *vib };
        CALLS.lock().push((slot, v.left, v.right));
        0
    }
    CALLS.lock().clear();
    let mut pads = Pads::new();
    pads.xinput_set = Some(fake_set);
    pads.connected[1] = true;
    pads.x_state[1] = State {
        buttons: SOUTH,
        ..State::default()
    };
    pads.rumble(Haptic::Tick);
    // Immediate second Tick within 40 ms is rate-limited.
    pads.rumble(Haptic::Tick);
    // Launch is never rate-limited by Tick.
    pads.rumble(Haptic::Launch);
    // Switching active slot zeroes the previous slot before starting the new slot.
    pads.x_state[1] = State::default();
    pads.connected[2] = true;
    pads.x_state[2] = State {
        buttons: SOUTH,
        ..State::default()
    };
    pads.rumble(Haptic::Launch);
    // Expiring deadline via tick_rumble() zeroes the active motor.
    pads.x_rumble_until = Some((2, Instant::now() - Duration::from_millis(1)));
    pads.tick_rumble();
    // Quick taps from Player 2 after returning to rest still buzz x_last_active (slot 1), not slot 0.
    pads.connected[0] = true;
    pads.x_state[0] = State::default();
    pads.x_state[1] = State::default();
    pads.x_state[2] = State::default();
    pads.x_last_active = Some(1);
    pads.rumble(Haptic::Launch);
    let calls = CALLS.lock().clone();
    assert_eq!(
        calls.len(),
        6,
        "expected Tick(1), Launch(1), Stop(1), Launch(2), TickStop(2), Launch(1): {calls:?}"
    );
    assert_eq!(calls[0], (1, 0, 0x2600));
    assert_eq!(calls[1], (1, 0x1600, 0x3600));
    assert_eq!(calls[2], (1, 0, 0));
    assert_eq!(calls[3], (2, 0x1600, 0x3600));
    assert_eq!(calls[4], (2, 0, 0));
    assert_eq!(calls[5], (1, 0x1600, 0x3600));
    pads.stop_rumble();
    assert!(pads.x_rumble_until.is_none());
}

#[test]
fn style_switches_on_stick_and_trigger_activity_and_rescan_clears_last_scan() {
    let (_g, mut pads) = fake_session();
    let (ps, _ps_alive) = add_hid_styled(&pads, "dev/ps", 0x054c, 0x0ce6, Style::PlayStation, 1);
    let (nin, _nin_alive) = add_hid_styled(&pads, "dev/nin", 0x057e, 0x2009, Style::Nintendo, 2);
    let (xb, _xb_alive) = add_hid_styled(&pads, "dev/xb", 0x045e, 0x028e, Style::Xbox, 3);
    pads.poll();

    // Left stick deflection on PlayStation switches UI glyphs immediately.
    publish_hid_state(
        &ps,
        State {
            ly: 0.85,
            ..State::default()
        },
    );
    pads.poll();
    assert_eq!(pads.style, Style::PlayStation);
    publish_hid_state(&ps, State::default());
    pads.poll();

    // Right stick scroll on Nintendo switches UI glyphs immediately.
    publish_hid_state(
        &nin,
        State {
            ry: -0.75,
            ..State::default()
        },
    );
    pads.poll();
    assert_eq!(pads.style, Style::Nintendo);
    publish_hid_state(&nin, State::default());
    pads.poll();

    // Trigger press on Xbox switches UI glyphs back immediately.
    publish_hid_state(
        &xb,
        State {
            rt: 0.80,
            ..State::default()
        },
    );
    pads.poll();
    assert_eq!(pads.style, Style::Xbox);

    // request_rescan clears last_scan so the next poll immediately re-enumerates devices.
    pads.last_scan = Some(Instant::now());
    pads.request_rescan();
    assert!(pads.last_scan.is_none());
}

#[test]
fn steam_deck_builtin_gets_seat_zero_and_hands_off_to_steam_virtual_pad() {
    let (_g, mut pads) = fake_session();
    // External DualSense enumerates before the built-in Steam Deck controller, and a
    // Steam Input virtual pad (28de:11ff) is already present at boot alongside them.
    let (ps, _ps_alive) =
        add_hid_styled(&pads, "dev/event5", 0x054c, 0x0df2, Style::PlayStation, 1);
    let (_deck, _deck_alive) = add_hid_styled(&pads, "dev/event9", 0x28de, 0x1205, Style::Xbox, 2);
    let (vpad_ps, _vpad_ps_alive) =
        add_hid_styled(&pads, "dev/event11", 0x28de, 0x11ff, Style::Xbox, 3);
    let (vpad_deck, _vpad_deck_alive) =
        add_hid_styled(&pads, "dev/event12", 0x28de, 0x11ff, Style::Xbox, 4);
    pads.scanned.store(true, Ordering::Release);
    pads.set_open(vec![Open::Yes, Open::Yes]);
    pads.poll();

    // Seat 0 (Player 1, built-in screen) gets the Steam Deck; Seat 1 gets the DualSense
    // (Steam Input virtual pads are skipped during boot pre-seating when physical pads exist).
    assert!(
        matches!(pads.seats[0], Some(Seat::Device { ref path, .. }) if path.as_ref() == "dev/event9")
    );
    assert!(
        matches!(pads.seats[1], Some(Seat::Device { ref path, .. }) if path.as_ref() == "dev/event5")
    );

    // DualSense + its Steam Input virtual pad pressing SOUTH together twins vpad_ps to
    // Seat 1 without stealing Seat 0 from the quiet Steam Deck.
    let pressed = State {
        buttons: SOUTH,
        ..State::default()
    };
    publish_hid_state(&ps, pressed);
    publish_hid_state(&vpad_ps, pressed);
    pads.poll();
    assert!(
        matches!(pads.seats[0], Some(Seat::Device { ref path, .. }) if path.as_ref() == "dev/event9")
    );
    assert!(
        matches!(pads.seats[1], Some(Seat::Device { ref path, .. }) if path.as_ref() == "dev/event5")
    );
    publish_hid_state(&ps, State::default());
    publish_hid_state(&vpad_ps, State::default());
    pads.poll();

    // Now the Steam Deck's virtual pad (28de:11ff) sends input while 28de:1205 stays quiet:
    // it seamlessly takes Seat 0 from 28de:1205 while DualSense keeps Seat 1.
    publish_hid_state(&vpad_deck, pressed);
    pads.poll();
    assert!(
        matches!(pads.seats[0], Some(Seat::Device { ref path, .. }) if path.as_ref() == "dev/event12")
    );
    assert!(
        matches!(pads.seats[1], Some(Seat::Device { ref path, .. }) if path.as_ref() == "dev/event5")
    );
}

#[test]
fn steam_deck_only_hands_off_seat_zero_before_taking_empty_seat_one() {
    let (_g, mut pads) = fake_session();
    let (_deck, _deck_alive) = add_hid_styled(&pads, "dev/event9", 0x28de, 0x1205, Style::Xbox, 1);
    let (vpad, _vpad_alive) = add_hid_styled(&pads, "dev/event12", 0x28de, 0x11ff, Style::Xbox, 2);
    pads.scanned.store(true, Ordering::Release);
    pads.set_open(vec![Open::Yes, Open::Yes]);
    pads.poll();

    // Only the physical Deck is tentatively seated on Seat 0; Seat 1 stays open.
    assert!(
        matches!(pads.seats[0], Some(Seat::Device { ref path, .. }) if path.as_ref() == "dev/event9")
    );
    assert!(pads.seats[1].is_none());

    // When Steam Input's virtual pad fires, it replaces the quiet Deck on Seat 0 rather
    // than claiming Seat 1.
    publish_hid_state(
        &vpad,
        State {
            buttons: SOUTH,
            ..State::default()
        },
    );
    pads.poll();
    assert!(
        matches!(pads.seats[0], Some(Seat::Device { ref path, .. }) if path.as_ref() == "dev/event12")
    );
    assert!(pads.seats[1].is_none());
}

#[test]
fn sync_device_list_skips_idle_and_detects_hotplug_and_activity() {
    let (_g, mut pads) = fake_session();
    let mut sig = None;
    let mut cached = Vec::new();
    // Initial empty sync sets the signature without reporting a change.
    assert!(!pads.sync_device_list(&mut sig, &mut cached));
    assert!(sig.is_some());
    assert!(cached.is_empty());

    // Plugging in a HID controller triggers a change; repeated idle ticks do not.
    let (state, alive) =
        add_hid_styled(&pads, "dev/event20", 0x054c, 0x0ce6, Style::PlayStation, 77);
    pads.poll();
    assert!(pads.sync_device_list(&mut sig, &mut cached));
    assert_eq!(cached.len(), 1);
    assert!(!cached[0].active);
    assert!(!pads.sync_device_list(&mut sig, &mut cached));

    // Pressing a button flips `active` and is detected; holding steady does not re-trigger.
    publish_hid_state(
        &state,
        State {
            buttons: SOUTH,
            ..State::default()
        },
    );
    pads.poll();
    assert!(pads.sync_device_list(&mut sig, &mut cached));
    assert!(cached[0].active);
    assert!(!pads.sync_device_list(&mut sig, &mut cached));

    // Unplugging the controller removes it cleanly and refreshes cached HID metadata.
    alive.store(false, Ordering::Release);
    pads.poll();
    assert!(pads.sync_device_list(&mut sig, &mut cached));
    assert!(cached.is_empty());
}

#[test]
fn should_keep_ig_prunes_unplugged_metadata_only_entries() {
    let present = vec!["\\\\?\\hid#vid_045e&pid_028e&ig_00#1".to_string()];
    // Live readable entry stays even if temporarily omitted from a snapshot.
    assert!(hid::should_keep_ig(
        true,
        true,
        "\\\\?\\hid#vid_045e&pid_028e&ig_01#2",
        &present
    ));
    // Dead readable entry is pruned.
    assert!(!hid::should_keep_ig(
        false,
        true,
        "\\\\?\\hid#vid_045e&pid_028e&ig_00#1",
        &present
    ));
    // Metadata-only (!readable) entry stays while still present in hid_paths().
    assert!(hid::should_keep_ig(
        true,
        false,
        "\\\\?\\hid#vid_045e&pid_028e&ig_00#1",
        &present
    ));
    // Metadata-only (!readable) entry is pruned once unplugged (absent from hid_paths()).
    assert!(!hid::should_keep_ig(
        true,
        false,
        "\\\\?\\hid#vid_045e&pid_028e&ig_01#2",
        &present
    ));
}

#[test]
fn publish_hid_state_quantizes_jitter_and_tracks_home_transitions() {
    use std::sync::atomic::AtomicUsize;

    let _lock = TEST_WAKE_LOCK.lock();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    set_input_wake(Some(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    })));

    let state = Mutex::new(State::default());
    let seq0 = input_seq();
    let home0 = home_seq();

    // Sub-LSB analog jitter (< 16/32767) must not wake the session host.
    let jitter = State {
        lx: 0.0001,
        ly: -0.0001,
        ..State::default()
    };
    assert!(!publish_hid_state(&state, jitter));
    assert_eq!(input_seq(), seq0);
    assert_eq!(home_seq(), home0);
    assert_eq!(wakes.load(Ordering::Relaxed), 0);

    // Real button press wakes and bumps input_seq without bumping home_seq.
    let pressed = State {
        buttons: SOUTH,
        ..State::default()
    };
    assert!(publish_hid_state(&state, pressed));
    assert!(input_seq() > seq0);
    assert_eq!(home_seq(), home0);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    // HOME transition bumps both input_seq and home_seq so a full tick runs immediately.
    let seq1 = input_seq();
    let home_down = State {
        buttons: SOUTH | HOME,
        ..State::default()
    };
    assert!(publish_hid_state(&state, home_down));
    assert!(input_seq() > seq1);
    assert!(home_seq() > home0);
    assert_eq!(wakes.load(Ordering::Relaxed), 2);

    set_input_wake(None);
}

#[cfg(windows)]
#[test]
fn correlate_xinput_hid_keeps_identical_pads_tentative_and_swaps_cleanly() {
    let (_g, mut pads) = fake_session();
    let add_ig = |vid: u16, pid: u16, ig_index: Option<u8>, inst_key: u64| {
        let state = Arc::new(Mutex::new(State::default()));
        pads.x_ig.lock().push(IgHid {
            path: format!(
                "\\\\?\\hid#vid_{vid:04x}&pid_{pid:04x}&ig_{:02x}#{inst_key:x}",
                ig_index.unwrap_or(0)
            ),
            vid,
            pid,
            product: String::new(),
            ig_index,
            inst_key,
            state: Arc::clone(&state),
            alive: Arc::new(AtomicBool::new(true)),
            readable: true,
        });
        state
    };

    let ig_xb1 = add_ig(0x045e, 0x0b12, Some(0), 0x1111);
    let ig_360 = add_ig(0x045e, 0x02a1, Some(0), 0x2222);
    add_ig(0x2dc8, 0x310a, Some(8), 0xaaaa);
    let ig_dup_b = add_ig(0x2dc8, 0x310a, Some(9), 0xbbbb);

    pads.connected = [true, true, true, true];
    pads.x_ids = [
        Some((0x045e, 0x0b12)),
        Some((0x2dc8, 0x310a)),
        Some((0x045e, 0x028e)), // wireless receiver PID differs from HID PID 0x02a1
        Some((0x2dc8, 0x310a)),
    ];
    pads.seats = vec![
        Some(Seat::XInput(0)),
        Some(Seat::XInput(2)),
        Some(Seat::XInput(1)),
        Some(Seat::XInput(3)),
    ];
    pads.claim_press = vec![None; 4];

    // Boot correlation: unique device locks immediately; both identical pads stay tentative;
    // mismatched wireless receiver waits for live input.
    pads.correlate_xinput_hid();
    assert_eq!(pads.x_hid_keys[0], 0x1111);
    assert!(pads.x_hid_locked[0], "unique device locks immediately");
    assert_eq!(pads.x_hid_keys[2], 0, "mismatched PID waits for live input");
    assert!(!pads.x_hid_locked[2]);
    assert_eq!(pads.x_hid_keys[1], 0xaaaa);
    assert!(!pads.x_hid_locked[1], "first identical pad stays tentative");
    assert_eq!(pads.x_hid_keys[3], 0xbbbb);
    assert!(
        !pads.x_hid_locked[3],
        "second identical pad must stay tentative until live input verifies"
    );

    // Live input reveals slot 1 is actually 0xbbbb (tentatively given to slot 3):
    // slot 1 locks to 0xbbbb and slot 3 immediately swaps and locks to 0xaaaa with no collision.
    pads.x_state[1].buttons = SOUTH;
    ig_dup_b.lock().buttons = SOUTH;
    pads.correlate_xinput_hid();
    assert_eq!(pads.x_hid_keys[1], 0xbbbb);
    assert!(pads.x_hid_locked[1]);
    assert_eq!(pads.x_hid_keys[3], 0xaaaa);
    assert!(pads.x_hid_locked[3]);
    pads.x_state[1].buttons = 0;
    ig_dup_b.lock().buttons = 0;

    // Live input on both slot 0 (already locked to 0x1111) and slot 2 (0x2222) at once:
    // slot 2 skips slot 0's locked key and locks cleanly to 0x2222 without colliding.
    pads.x_state[0].buttons = SOUTH;
    ig_xb1.lock().buttons = SOUTH;
    pads.x_state[2].buttons = SOUTH;
    ig_360.lock().buttons = SOUTH;
    pads.correlate_xinput_hid();
    assert_eq!(pads.x_hid_keys[0], 0x1111);
    assert_eq!(pads.x_hid_keys[2], 0x2222);
    assert!(pads.x_hid_locked[2]);

    // All 4 readings must carry unique non-zero hid_keys (unique_keys must not zero any).
    let mut out = Vec::new();
    for slot in 0..4u32 {
        out.push(Some(Reading {
            name: format!("XInput slot {slot}"),
            style: Style::Xbox,
            kind: DeviceKind::Gamepad,
            state: State::default(),
            xinput: Some((slot, [0; 12])),
            hid_key: pads.x_hid_keys[slot as usize],
            wgi_id: 0,
            claim_press: false,
        }));
    }
    polling::unique_keys(&mut out);
    let keys: Vec<u64> = out.iter().map(|r| r.as_ref().unwrap().hid_key).collect();
    assert_eq!(keys, vec![0x1111, 0xbbbb, 0x2222, 0xaaaa]);
}

#[test]
fn unique_keys_clears_all_duplicates_in_place() {
    let reading = |hid_key: u64| {
        Some(Reading {
            name: String::new(),
            style: Style::Xbox,
            kind: DeviceKind::Gamepad,
            state: State::default(),
            xinput: None,
            hid_key,
            wgi_id: 0,
            claim_press: false,
        })
    };
    let mut out = vec![
        reading(0x11),
        None,
        reading(0),
        reading(0x22),
        reading(0x11),
        reading(0x33),
        reading(0x22),
        reading(0x22),
        reading(0),
    ];
    polling::unique_keys(&mut out);
    let keys: Vec<Option<u64>> = out.iter().map(|r| r.as_ref().map(|r| r.hid_key)).collect();
    assert_eq!(
        keys,
        vec![
            Some(0),
            None,
            Some(0),
            Some(0),
            Some(0),
            Some(0x33),
            Some(0),
            Some(0),
            Some(0),
        ]
    );
}
