//! Seat assignment, twinning, pinning, WGI overflow, and pre-seating tests.

use super::*;

/// A keyboard player's seat takes no controller; one that has been playing with the
/// keyboard (`Later`) takes one only once the others are held.
#[test]
fn controllers_take_the_open_seats_in_order() {
    let (_g, mut pads) = fake_session();
    pads.set_open(vec![Open::Later, Open::No, Open::Yes]);
    set_x(0, 0x1000);
    poll(&mut pads);
    assert_eq!(
        pads.newly_seated,
        [(2, "XInput slot 0".to_string())],
        "past the keyboard players, to player 3"
    );
    set_x(1, 0x2000);
    poll(&mut pads);
    assert_eq!(
        pads.newly_seated,
        [(0, "XInput slot 1".to_string())],
        "the one who was on the keyboard takes the next"
    );
    set_x(2, 0x4000);
    poll(&mut pads);
    assert!(pads.newly_seated.is_empty(), "no seat left");
    assert_eq!(pads.per, [EAST, 0, SOUTH]);
    assert_eq!(
        pads.spare, WEST,
        "the seatless one works the focused overlay"
    );
    assert!(
        pads.notes
            .iter()
            .any(|n| n.contains("no player's seat is open")),
        "{:?}",
        pads.notes
    );
    // A seat closed lets its controller go.
    pads.set_open(vec![Open::No, Open::No, Open::Yes]);
    assert_eq!(
        names(&pads),
        [None, None, Some("XInput slot 0".to_string())]
    );
}

/// One pad read twice (a remapper's virtual Xbox pad and the real one) takes one
/// seat; the twin takes it over when the first goes away.
#[test]
fn one_pad_seen_twice_takes_one_seat() {
    let (_g, mut pads) = fake_session();
    pads.set_open(vec![Open::Yes, Open::Yes]);
    let (ds4, _alive) = add_hid(&pads, "hid-ds4", 7);
    set_x(0, 0x1000);
    publish_hid_state(
        &ds4,
        State {
            buttons: SOUTH,
            ..Default::default()
        },
    );
    poll(&mut pads);
    assert_eq!(
        names(&pads),
        [Some("XInput slot 0".to_string()), None],
        "one seat, not two"
    );
    assert!(
        pads.notes.iter().any(|n| n.contains("one pad seen twice")),
        "{:?}",
        pads.notes
    );
    assert!(pads.spare == 0, "the twin works nothing of its own");
    set_x(0, 0);
    publish_hid_state(&ds4, State::default());
    poll(&mut pads);
    // The real one's press a poll behind the virtual one's is the same pad's too.
    set_x(0, 0x2000);
    poll(&mut pads);
    publish_hid_state(
        &ds4,
        State {
            buttons: EAST,
            ..Default::default()
        },
    );
    poll(&mut pads);
    assert_eq!(names(&pads), [Some("XInput slot 0".to_string()), None]);
    // The remapper closes: its pad goes, the real one keeps the seat.
    set_x(0, u32::MAX);
    poll(&mut pads);
    assert_eq!(names(&pads), [Some("HID 054c:09cc".to_string()), None]);
    assert!(
        pads.notes.iter().any(|n| n.contains("keeps its seat 0")),
        "{:?}",
        pads.notes
    );
}

/// Two players (an XInput pad and a HID pad) who happened to press the same button at
/// once: the second is taken for the first's pad seen twice until their inputs differ,
/// then takes a seat. Two separate XInput slots pressed at once are never twinned.
#[test]
fn a_twin_that_disagrees_is_a_controller_of_its_own() {
    let (_g, mut pads) = fake_session();
    pads.set_open(vec![Open::Yes, Open::Yes]);
    let (hid, _alive) = add_hid(&pads, "hid-twin-check", 99);
    set_x(0, 0x1000);
    publish_hid_state(
        &hid,
        State {
            buttons: SOUTH,
            ..Default::default()
        },
    );
    poll(&mut pads);
    assert_eq!(names(&pads), [Some("XInput slot 0".to_string()), None]);
    set_x(0, 0);
    publish_hid_state(
        &hid,
        State {
            buttons: EAST,
            ..Default::default()
        },
    );
    let mut told = false;
    for _ in 0..TWIN_DISAGREES {
        poll(&mut pads);
        told |= pads.notes.iter().any(|n| n.contains("after all"));
    }
    assert!(told);
    publish_hid_state(&hid, State::default());
    poll(&mut pads);
    publish_hid_state(
        &hid,
        State {
            buttons: EAST,
            ..Default::default()
        },
    );
    poll(&mut pads);
    assert_eq!(
        names(&pads),
        [
            Some("XInput slot 0".to_string()),
            Some("HID 054c:09cc".to_string())
        ]
    );
}

/// Two distinct XInput slots pressing the same button at the exact same poll both
/// claim their own seats (never falsely twinned), and exact-count Auto seats pre-seat
/// at boot.
#[test]
fn distinct_xinput_slots_never_twin_and_exact_auto_pre_seats() {
    let (_g, mut pads) = fake_session();
    pads.set_open(vec![Open::Yes, Open::Yes]);
    set_x(0, 0x1000);
    set_x(1, 0x1000);
    poll(&mut pads);
    assert_eq!(
        names(&pads),
        [
            Some("XInput slot 0".to_string()),
            Some("XInput slot 1".to_string())
        ]
    );
    // Exact-count Auto pre-seating at boot (3 pads for 3 Auto seats).
    let mut pads3 = Pads::new();
    pads3.xinput = Some(fake_pads);
    pads3.wgi = WgiPads::empty();
    pads3.last_scan = Some(Instant::now());
    pads3.scanned.store(true, Ordering::Relaxed);
    pads3.set_open(vec![Open::Yes, Open::Yes, Open::Yes]);
    set_x(0, 0);
    set_x(1, 0);
    set_x(2, 0);
    poll(&mut pads3);
    assert_eq!(
        names(&pads3),
        [
            Some("XInput slot 0".into()),
            Some("XInput slot 1".into()),
            Some("XInput slot 2".into())
        ]
    );
    // Analog-only remapper twin (stick pushed, no buttons) is suppressed as a twin,
    // and a drifting stick never blocks a fresh button press from claiming a seat.
    let mut pads4 = Pads::new();
    pads4.xinput = Some(fake_pads);
    pads4.wgi = WgiPads::empty();
    pads4.last_scan = Some(Instant::now());
    pads4.set_open(vec![Open::Yes, Open::Yes]);
    let (h, _a) = add_hid(&pads4, "hid-drift", 55);
    publish_hid_state(
        &h,
        State {
            lx: 0.7,
            ..Default::default()
        },
    );
    set_x(0, u32::MAX);
    set_x(1, u32::MAX);
    set_x(2, u32::MAX);
    // Suppose seat 0 is temporarily closed while stick is already drifted, then opens:
    // a fresh button press still claims seat 0 even though `used` stayed true.
    pads4.set_open(vec![Open::No, Open::No]);
    poll(&mut pads4);
    pads4.set_open(vec![Open::Yes, Open::No]);
    publish_hid_state(
        &h,
        State {
            lx: 0.7,
            buttons: SOUTH,
            ..Default::default()
        },
    );
    poll(&mut pads4);
    assert_eq!(names(&pads4)[0], Some("HID 054c:09cc".into()));
}

/// A HID pad is found again by its serial after coming back on another path; a seat
/// whose controller is away goes to a new one only when no other seat is free.
#[test]
fn seats_follow_serials_and_are_reused_last() {
    let (_g, mut pads) = fake_session();
    pads.set_open(vec![Open::Yes, Open::Yes]);
    let (a, a_alive) = add_hid(&pads, "usb-path-a", 42);
    publish_hid_state(
        &a,
        State {
            buttons: NORTH,
            ..Default::default()
        },
    );
    poll(&mut pads);
    assert_eq!(pads.newly_seated, [(0, "HID 054c:09cc".to_string())]);
    // Unplugged, back over Bluetooth on another path.
    a_alive.store(false, Ordering::Relaxed);
    poll(&mut pads);
    assert_eq!(names(&pads), [None, None]);
    let (b, b_alive) = add_hid(&pads, "bt-path-b", 42);
    publish_hid_state(
        &b,
        State {
            buttons: NORTH,
            ..Default::default()
        },
    );
    poll(&mut pads);
    assert!(pads.newly_seated.is_empty(), "{:?}", pads.newly_seated);
    assert_eq!(
        names(&pads),
        [Some("HID 054c:09cc".to_string()), None],
        "its own seat again"
    );
    // Player 1's pad away and player 2 seated: a third pad takes player 1's seat.
    set_x(0, 0x1000);
    poll(&mut pads);
    assert_eq!(pads.newly_seated, [(1, "XInput slot 0".to_string())]);
    b_alive.store(false, Ordering::Relaxed);
    poll(&mut pads);
    set_x(1, 0x2000);
    poll(&mut pads);
    assert_eq!(pads.newly_seated, [(0, "XInput slot 1".to_string())]);
    assert!(
        pads.notes
            .iter()
            .any(|n| n.contains("is away, so XInput slot 1 takes it")),
        "{:?}",
        pads.notes
    );
}

/// The overlay swaps two players' controllers, or frees one's for the next pressed.
#[test]
fn seats_swap_and_free() {
    let (_g, mut pads) = fake_session();
    pads.set_open(vec![Open::Yes, Open::Yes]);
    set_x(0, 0x1000);
    poll(&mut pads);
    set_x(1, 0x2000);
    poll(&mut pads);
    pads.swap(0, 1);
    poll(&mut pads);
    assert_eq!(
        names(&pads),
        [
            Some("XInput slot 1".to_string()),
            Some("XInput slot 0".to_string())
        ]
    );
    assert_eq!(pads.per, [EAST, SOUTH]);
    let info = pads.seat_info();
    assert_eq!(
        info[0].as_ref().map(|i| (i.name.as_str(), i.here)),
        Some(("XInput slot 1", true))
    );
    pads.free(1);
    assert_eq!(pads.seat_info()[1], None);
    set_x(0, 0);
    poll(&mut pads);
    set_x(0, 0x1000);
    poll(&mut pads);
    assert_eq!(
        pads.newly_seated,
        [(1, "XInput slot 0".to_string())],
        "the next one pressed takes it"
    );
}

/// Generic pads' triggers: one axis each, or both on one; the Switch Pro's simple
/// Bluetooth report has its sticks after the hat.
#[test]
fn generic_triggers_and_switch_sticks() {
    let near = |a: f32, b: f32| (a - b).abs() < 0.01;
    let r = Some(Range::new(0, 1023, 10));
    assert!(
        near(pulled_by(0, r), 0.0) && near(pulled_by(1023, r), 1.0) && near(pulled_by(512, r), 0.5)
    );
    assert!(near(pulled_by(255, None), 1.0) && near(pulled_by(65535, None), 1.0));
    assert_eq!(shared_triggers(0.8), (0.8, 0.0));
    assert_eq!(shared_triggers(-0.5), (0.0, 0.5));
    let mut r = vec![0x3f, 0, 0, 8];
    for v in [0xFFFFu16, 0x8000, 0x0000, 0x8000] {
        r.extend_from_slice(&v.to_le_bytes());
    }
    let s = parse_known(0x057e, 0x2009, &r).unwrap();
    assert!(
        near(s.lx, 1.0) && near(s.ly, 0.0) && near(s.rx, -1.0) && near(s.ry, 0.0),
        "{s:?}"
    );
}

#[test]
fn device_pins_and_kind_classification() {
    assert_eq!(DevicePin::parse("xinput:0"), Some(DevicePin::XInput(0)));
    assert_eq!(DevicePin::parse("xinput:3"), Some(DevicePin::XInput(3)));
    assert_eq!(DevicePin::parse("xinput:4"), None);
    let w = DevicePin::Wgi(0x0123_4567_89ab_cdef);
    assert_eq!(DevicePin::parse(&w.to_token()), Some(w));
    let h = DevicePin::Hid(0xfedc_ba98_7654_3210);
    assert_eq!(DevicePin::parse(&h.to_token()), Some(h));
    assert_eq!(DevicePin::parse("wgi:0"), None);
    assert_eq!(
        classify_kind(0x02, 0x02, "", false, false),
        DeviceKind::Wheel
    );
    assert_eq!(
        classify_kind(0x02, 0x01, "", false, false),
        DeviceKind::FlightStick
    );
    assert_eq!(
        classify_kind(0x01, 0x04, "G29 Driving Force Racing Wheel", false, false),
        DeviceKind::Wheel
    );
    assert_eq!(
        classify_kind(0x01, 0x04, "HOTAS Warthog", false, false),
        DeviceKind::FlightStick
    );
    assert_eq!(
        classify_kind(0x01, 0x05, "Wireless Controller", false, false),
        DeviceKind::Gamepad
    );
    assert!(
        is_supported_hid_usage(0x01, 0x08)
            && is_supported_hid_usage(0x02, 0x02)
            && !is_supported_hid_usage(0x01, 0x06)
    );
}

/// Pinned devices bind immediately without pressing a button and stay protected from
/// unpinned controllers; unambiguous explicit `Controller` seats pre-seat once scanned.
#[test]
fn pinned_and_explicit_seats_pre_seat_at_boot() {
    let (_g, mut pads) = fake_session();
    pads.scanned.store(true, Ordering::Relaxed);
    pads.set_open(vec![Open::No, Open::Yes, Open::Yes]);
    pads.set_pins(vec![None, Some(DevicePin::XInput(1)), None]);
    pads.set_explicit_pads(vec![false, true, true]);
    set_x(0, 0);
    set_x(1, 0);
    poll(&mut pads);
    assert_eq!(
        names(&pads),
        [
            None,
            Some("XInput slot 1".into()),
            Some("XInput slot 0".into())
        ]
    );
    // A pinned seat rejects other controllers even when its pinned pad is unplugged.
    let mut pads2 = Pads::new();
    pads2.xinput = Some(fake_pads);
    pads2.wgi = WgiPads::empty();
    pads2.last_scan = Some(Instant::now());
    pads2.scanned.store(true, Ordering::Relaxed);
    pads2.set_open(vec![Open::Yes, Open::Yes]);
    pads2.set_pins(vec![Some(DevicePin::XInput(2)), None]);
    set_x(0, 0x1000);
    set_x(1, u32::MAX);
    poll(&mut pads2);
    assert_eq!(
        names(&pads2),
        [None, Some("XInput slot 0".into())],
        "unpinned pad skips pinned seat 0"
    );
}

/// More than 4 Xbox controllers: slots 0..3 use XInput while #5+ route through WGI
/// as virtual pads, and WGI mirrors of XInput 0..3 are suppressed as twins.
#[test]
fn more_than_four_xbox_controllers_route_via_wgi() {
    let (_g, mut pads) = fake_session();
    pads.set_open(vec![Open::Yes; 6]);
    for s in 0..4 {
        set_x(s, 0);
    }
    let make_wgi = |id: u64, buttons: u32| WgiPad {
        id,
        vid: 0x045E,
        pid: 0x0B12,
        product: Arc::from(format!("Xbox Pad {id}")),
        state: State {
            buttons,
            ..Default::default()
        },
    };
    // 6 Xbox controllers total: 4 visible in XInput + all 6 in WGI.
    pads.wgi.set_fake(vec![
        make_wgi(1, 0),
        make_wgi(2, 0),
        make_wgi(3, 0),
        make_wgi(4, 0),
        make_wgi(5, SOUTH),
        make_wgi(6, EAST),
    ]);
    poll(&mut pads);
    // Controllers #5 and #6 claim seats 0 and 1 via WGI (`xinput: None` -> VirtualPad).
    let r = pads.readings();
    assert_eq!(
        r[0].as_ref().map(|x| (x.xinput.is_none(), x.state.buttons)),
        Some((true, SOUTH))
    );
    assert_eq!(
        r[1].as_ref().map(|x| (x.xinput.is_none(), x.state.buttons)),
        Some((true, EAST))
    );
    // Pressing A on XInput slot 0 + its WGI mirror #1 at the same moment claims ONE seat, not two.
    set_x(0, 0x1000);
    pads.wgi.set_fake(vec![
        make_wgi(1, SOUTH),
        make_wgi(2, 0),
        make_wgi(3, 0),
        make_wgi(4, 0),
        make_wgi(5, 0),
        make_wgi(6, 0),
    ]);
    poll(&mut pads);
    assert_eq!(names(&pads)[2], Some("XInput slot 0".into()));
    assert_eq!(
        names(&pads)[3],
        None,
        "WGI mirror of XInput slot 0 suppressed as twin"
    );
    // Device list exposes XInput 1..4 plus Extended #5 and #6 (no duplicates).
    let list = pads.device_list();
    assert_eq!(list.len(), 6, "{list:?}");
    assert!(
        list.iter()
            .any(|d| d.id == "xinput:0" && d.badge == "XInput 1")
    );
    assert!(
        list.iter()
            .any(|d| d.id == DevicePin::Wgi(5).to_token() && d.badge == "Extended #5")
    );
    assert!(
        list.iter()
            .any(|d| d.id == DevicePin::Wgi(6).to_token() && d.badge == "Extended #6")
    );
}

#[test]
fn tentative_auto_preseat_migrates_until_confirmed_and_defers_when_ambiguous() {
    // 1 pad + 2 Auto seats: Seat 0 gets tentative pre-seat (no boot toast), Seat 1 stays empty.
    let (_g, mut pads) = fake_session();
    pads.scanned.store(true, Ordering::Release);
    pads.set_open(vec![Open::Yes, Open::Yes]);
    set_x(0, 0);
    poll(&mut pads);
    assert_eq!(names(&pads), [Some("XInput slot 0".into()), None]);
    assert!(pads.is_tentative(0), "partial Auto pre-seat is tentative");
    assert!(
        pads.newly_seated.is_empty(),
        "tentative pre-seat suppresses boot toast"
    );
    assert!(pads.has_any_physical_pad());

    // KB/M on Seat 0 migrates the untouched tentative pad to Seat 1.
    let moved = pads.migrate_tentative(0);
    assert_eq!(moved, Some((1, "XInput slot 0".into())));
    assert_eq!(names(&pads), [None, Some("XInput slot 0".into())]);
    assert!(!pads.is_tentative(0));
    assert!(pads.is_tentative(1));

    // First real button press confirms Seat 1 and emits newly_confirmed; migration is then refused.
    set_x(0, 0x1000);
    poll(&mut pads);
    assert!(
        !pads.is_tentative(1),
        "first real input confirms tentative seat"
    );
    assert_eq!(pads.newly_confirmed, [(1, "XInput slot 0".into())]);
    assert_eq!(
        pads.migrate_tentative(1),
        None,
        "confirmed seat resists migration"
    );
}

#[test]
fn three_pads_with_two_auto_seats_defers_to_standby() {
    let (_g, mut pads) = fake_session();
    pads.scanned.store(true, Ordering::Release);
    pads.set_open(vec![Open::Yes, Open::Yes]);
    set_x(0, 0);
    set_x(1, 0);
    set_x(2, 0);
    poll(&mut pads);
    assert_eq!(
        names(&pads),
        [None, None],
        "3 pads > 2 Auto seats must not guess"
    );
    assert!(pads.has_any_physical_pad());
}

#[test]
fn closed_pinned_seat_releases_controller_to_claim_remaining_seats() {
    let (_g, mut pads) = fake_session();
    pads.scanned.store(true, Ordering::Release);
    pads.set_pins(vec![Some(DevicePin::XInput(0)), Some(DevicePin::XInput(1))]);
    pads.set_open(vec![Open::Yes, Open::Yes]);
    set_x(0, 0);
    poll(&mut pads);
    assert_eq!(names(&pads), [Some("XInput slot 0".into()), None]);

    // Player 1 exits (seat 0 closes). Its pin must no longer lock XInput slot 0 out
    // from claiming Player 2's offline-pinned seat on button press.
    pads.set_open(vec![Open::No, Open::Yes]);
    poll(&mut pads);
    assert_eq!(names(&pads), [None, None]);

    set_x(0, 0x1000);
    poll(&mut pads);
    assert_eq!(names(&pads), [None, Some("XInput slot 0".into())]);
}

#[test]
fn swap_swaps_explicit_pads_alongside_seats_and_pins() {
    let (_g, mut pads) = fake_session();
    pads.seats = vec![Some(Seat::XInput(0)), Some(Seat::XInput(1))];
    pads.pins = vec![Some(DevicePin::XInput(0)), Some(DevicePin::XInput(1))];
    pads.explicit_pads = vec![true, false];
    pads.swap(0, 1);
    assert_eq!(pads.explicit_pads, vec![false, true]);
    assert_eq!(
        pads.pins,
        vec![Some(DevicePin::XInput(1)), Some(DevicePin::XInput(0))]
    );
}

#[test]
fn seat_style_and_is_seat_confirmed_match_seat_info() {
    let (_g, mut pads) = fake_session();
    pads.scanned.store(true, Ordering::Release);
    pads.set_open(vec![Open::Yes, Open::Yes, Open::Yes]);
    set_x(0, 0);
    set_x(1, 0);
    poll(&mut pads);

    // Seat 0 confirmed, seat 1 tentative, seat 2 empty, seat 3 unknown controller.
    pads.seats = vec![
        Some(Seat::XInput(0)),
        Some(Seat::XInput(1)),
        None,
        Some(Seat::XInput(99)),
    ];
    pads.tentative = vec![false, true, false, false];
    let info = pads.seat_info();
    for k in 0..=4 {
        let expected_style = info.get(k).and_then(|s| s.as_ref()).map(|s| s.style);
        let expected_confirmed = info.get(k).is_some_and(Option::is_some) && !pads.is_tentative(k);
        assert_eq!(pads.seat_style(k), expected_style);
        assert_eq!(pads.is_seat_confirmed(k), expected_confirmed);
    }
    assert!(pads.is_seat_confirmed(0));
    assert!(!pads.is_seat_confirmed(1));
    assert!(!pads.is_seat_confirmed(2));
    assert!(!pads.is_seat_confirmed(3));
    assert!(!pads.is_seat_confirmed(4));
}
