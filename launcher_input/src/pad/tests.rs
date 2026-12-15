use super::hid::*;
use super::*;

#[test]
fn known_reports_parse() {
    // DualShock 4 over USB: cross and d-pad right, PS button.
    let mut r = vec![0u8; 64];
    r[0] = 0x01;
    r[1] = 128;
    r[2] = 128;
    r[5] = 0x20 | 2;
    r[7] = 0x01;
    // Right stick full right, R3, L2 all the way.
    r[3] = 255;
    r[4] = 128;
    r[6] = 0x80;
    r[8] = 255;
    let s = parse_known(0x054c, 0x09cc, &r).unwrap();
    assert_eq!(s.buttons, SOUTH | RIGHT | HOME | RSTICK);
    assert!(
        s.rx > 0.99 && s.ry.abs() < 0.01 && s.lt > 0.99 && s.rt == 0.0,
        "{s:?}"
    );
    // DualSense over USB: triggers right after the sticks, buttons from byte 7.
    let mut d = vec![0u8; 64];
    d[0] = 0x01;
    d[1..5].copy_from_slice(&[128, 128, 128, 0]);
    d[6] = 200;
    d[8] = 0x20 | 8;
    let s = parse_known(0x054c, 0x0ce6, &d).unwrap();
    assert_eq!(s.buttons, SOUTH);
    assert!(
        s.ry > 0.99 && s.rt > 0.78 && s.lt == 0.0,
        "right stick up, R2 most of the way: {s:?}"
    );
    // Switch Pro simple report: A (east) and home.
    let s = parse_known(0x057e, 0x2009, &[0x3f, 0x02, 0x10, 0x08]).unwrap();
    assert_eq!(s.buttons, EAST | HOME);
    // Switch Pro full report: the right stick packed as the left is, ZR.
    let mut n = vec![0u8; 13];
    n[0] = 0x30;
    n[3] = 0x80;
    for at in [6, 9] {
        n[at] = 0x00;
        n[at + 1] = 0x08;
        n[at + 2] = 0x80;
    }
    n[9] = 0xFF;
    n[10] = 0x0F;
    let s = parse_known(0x057e, 0x2009, &n).unwrap();
    assert!(s.rx > 0.99 && s.rt == 1.0 && s.lt == 0.0, "{s:?}");
    // XInput: A, start, d-pad up, both sticks and triggers.
    let mut x = [0u8; STATE_LEN];
    x[4..6].copy_from_slice(&(0x1000u16 | 0x0010 | 0x0001 | 0x0080).to_le_bytes());
    x[6] = 255;
    x[12..14].copy_from_slice(&(-32768i16).to_le_bytes());
    x[14..16].copy_from_slice(&16384i16.to_le_bytes());
    let s = from_xinput(&x);
    assert_eq!(s.buttons, SOUTH | START | UP | RSTICK);
    assert!(
        s.rx == -1.0 && (s.ry - 0.5).abs() < 0.01 && s.lt == 1.0 && s.rt == 0.0,
        "{s:?}"
    );
    // Stick folds into the d-pad.
    assert_eq!(
        State {
            ly: -0.9,
            ..Default::default()
        }
        .with_stick(),
        DOWN
    );
}

/// A diagonal push is one direction, the axis pushed further; a held direction
/// lets go only under 0.35, and turning the stick hands over to the next.
#[test]
fn the_stick_is_one_direction_with_hysteresis() {
    let st = |lx: f32, ly: f32| State {
        lx,
        ly,
        ..Default::default()
    };
    assert_eq!(
        st(0.6, -0.8).stick(0),
        DOWN,
        "down and a little right is down"
    );
    assert_eq!(st(0.8, -0.6).stick(0), RIGHT);
    assert_eq!(st(0.0, 0.45).stick(0), 0, "not yet half way");
    assert_eq!(st(0.0, 0.45).stick(UP), UP, "held: still up");
    assert_eq!(st(0.0, 0.3).stick(UP), 0, "let go");
    assert_eq!(
        st(0.7, 0.4).stick(UP),
        UP,
        "turning: up holds while it's past 0.35"
    );
    assert_eq!(st(0.8, 0.2).stick(UP), RIGHT, "then right takes over");
}

/// Generic pads' values read by their descriptor's ranges.
#[test]
fn generic_values_follow_their_ranges() {
    let near = |a: f32, b: f32| (a - b).abs() < 0.01;
    // 8-bit unsigned, the common case: ends and middle.
    let u8r = Some(Range::new(0, 255, 8));
    assert!(near(stick(0, u8r), -1.0) && near(stick(255, u8r), 1.0) && near(stick(128, u8r), 0.0));
    // Signed 16-bit: -1 arrives as 0xFFFF and is centred, not full right.
    let s16 = Some(Range::new(-32768, 32767, 16));
    assert!(
        near(stick(0xFFFF, s16), 0.0)
            && near(stick(0x8000, s16), -1.0)
            && near(stick(0x7FFF, s16), 1.0)
    );
    // 10-bit and 12-bit sticks: their own middle is centred.
    assert!(near(stick(512, Some(Range::new(0, 1023, 10))), 0.0));
    assert!(near(stick(2048, Some(Range::new(0, 4095, 12))), 0.0));
    // 65535 written in two bytes reads back as -1: still 16-bit unsigned.
    let wrapped = Some(Range::new(0, -1, 16));
    assert!(near(stick(32768, wrapped), 0.0) && near(stick(65535, wrapped), 1.0));
    // No range: the old guess.
    assert!(near(stick(128, None), 0.0) && near(stick(32768, None), 0.0));
    // Hat 0-7 with 8 as null, hat 1-8 with 0 as null, and 4-way 0-3.
    let h07 = Some(Range::new(0, 7, 4));
    assert_eq!(
        (
            hat_in(0, h07),
            hat_in(3, h07),
            hat_in(8, h07),
            hat_in(15, h07)
        ),
        (UP, RIGHT | DOWN, 0, 0)
    );
    let h18 = Some(Range::new(1, 8, 4));
    assert_eq!(
        (hat_in(1, h18), hat_in(8, h18), hat_in(0, h18)),
        (UP, LEFT | UP, 0)
    );
    let h03 = Some(Range::new(0, 3, 2));
    assert_eq!((hat_in(1, h03), hat_in(3, h03)), (RIGHT, LEFT));
    assert_eq!((hat_in(2, None), hat_in(258, None)), (RIGHT, 0));
}

/// One XInput pad on slot 0 whose buttons are `FAKE_BUTTONS`.
static FAKE_BUTTONS: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
unsafe extern "system" fn fake_get(pad: u32, s: *mut [u8; STATE_LEN]) -> u32 {
    if pad != 0 {
        return 1167; // ERROR_DEVICE_NOT_CONNECTED
    }
    unsafe { (&mut *s)[4..6].copy_from_slice(&FAKE_BUTTONS.load(Ordering::Relaxed).to_le_bytes()) };
    0
}

/// Threads that end by themselves when asked, and one blocked reading something
/// quiet, all end when stopped; nothing starts afterwards.
#[test]
fn reader_threads_stop_and_are_joined() {
    let threads = Threads::new();
    let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for _ in 0..3 {
        let (t, ran) = (threads.clone(), ran.clone());
        assert!(threads.spawn("test-reader", move || {
            while !t.stopping() {
                std::thread::sleep(Duration::from_millis(1));
            }
            ran.fetch_add(1, Ordering::SeqCst);
        }));
    }
    // A reader that ended by itself is joined when the next one starts.
    assert!(threads.spawn("test-done", || {}));
    #[cfg(windows)]
    let pipe_ends = {
        use windows_sys::Win32::System::Pipes::CreatePipe;
        let (mut r, mut w) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_ne!(
            unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), 0) },
            0
        );
        let (rh, t) = (r as usize, threads.clone());
        // Blocked in a read nothing ever answers, like a quiet controller's.
        assert!(threads.spawn("test-blocked", move || {
            while !t.stopping() {
                let (mut buf, mut got) = ([0u8; 8], 0u32);
                if unsafe {
                    windows_sys::Win32::Storage::FileSystem::ReadFile(
                        rh as _,
                        buf.as_mut_ptr(),
                        8,
                        &mut got,
                        std::ptr::null_mut(),
                    )
                } == 0
                {
                    break;
                }
            }
        }));
        (r, w)
    };
    let t0 = Instant::now();
    assert!(
        threads.stop_all(Duration::from_secs(5)),
        "every thread ended"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "promptly: {:?}",
        t0.elapsed()
    );
    assert_eq!(ran.load(Ordering::SeqCst), 3);
    assert!(threads.handles.lock().is_empty());
    assert!(
        !threads.spawn("too-late", || {}),
        "nothing starts once stopping"
    );
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::Foundation::CloseHandle(pipe_ends.0);
        windows_sys::Win32::Foundation::CloseHandle(pipe_ends.1);
    }
}

/// Dropping `Pads` stops its scan and readers, and waits for them.
#[test]
fn pads_stop_their_threads_when_dropped() {
    let mut pads = Pads::new();
    pads.xinput = None;
    pads.poll();
    assert!(pads.scanner.worker.is_some(), "the first poll scans");
    let threads = pads.threads.clone();
    drop(pads);
    assert!(threads.stopping());
    assert!(threads.handles.lock().is_empty(), "joined");
}

/// Each controller apart, by slot: what a session hands out by index.
#[test]
fn readings_list_each_controller_apart() {
    let mut pads = Pads::new();
    pads.xinput = Some(fake_second);
    pads.last_scan = Some(Instant::now());
    pads.poll();
    let r = pads.readings();
    assert_eq!(r.len(), 1, "{r:?}");
    let r0 = r[0].as_ref().unwrap();
    assert_eq!(
        (r0.name.as_str(), r0.state.buttons, r0.style),
        ("XInput slot 1", SOUTH | UP, Style::Xbox)
    );
}

/// A controller keeps its seat: the first one seen going away leaves seat 0 empty
/// and the second stays on seat 1 (its copy doesn't get the first player's); back,
/// the first takes seat 0 again.
#[test]
fn a_controller_keeps_its_seat_while_another_is_away() {
    let _g = FAKE_LOCK.lock();
    let mut pads = Pads::new();
    pads.xinput = Some(fake_two);
    pads.last_scan = Some(Instant::now());
    let names = |pads: &Pads| {
        pads.readings()
            .iter()
            .map(|r| r.as_ref().map(|r| r.name.clone()))
            .collect::<Vec<_>>()
    };
    let (s0, s1) = (
        Some("XInput slot 0".to_string()),
        Some("XInput slot 1".to_string()),
    );
    FAKE_SLOT0.store(true, Ordering::Relaxed);
    pads.poll();
    assert_eq!(names(&pads), [s0.clone(), s1.clone()]);
    FAKE_SLOT0.store(false, Ordering::Relaxed);
    pads.poll();
    assert_eq!(names(&pads), [None, s1.clone()], "slot 1 keeps seat 1");
    assert_eq!(pads.per, [0, SOUTH], "its buttons on its own seat");
    FAKE_SLOT0.store(true, Ordering::Relaxed);
    pads.tried = [None; 4];
    pads.poll();
    assert_eq!(names(&pads), [s0, s1]);
}

static FAKE_SLOT0: AtomicBool = AtomicBool::new(true);
/// What slot 0 holds (B, unless a test says otherwise).
static FAKE_SLOT0_BUTTONS: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0x2000);
/// The tests that change FAKE_SLOT0 / FAKE_SLOT0_BUTTONS run one at a time.
static FAKE_LOCK: peerparty_base::sync::Mutex<()> = peerparty_base::sync::Mutex::new(());

/// A controller that's plugged in but never used (a controller app's parked virtual
/// pad) takes no seat: the one used after it takes seat 0, and it gets seat 1 only
/// once it's used.
#[test]
fn a_controller_takes_a_seat_when_its_first_used() {
    let _g = FAKE_LOCK.lock();
    let mut pads = Pads::new();
    pads.xinput = Some(fake_two);
    pads.last_scan = Some(Instant::now());
    let names = |pads: &Pads| {
        pads.readings()
            .iter()
            .map(|r| r.as_ref().map(|r| r.name.clone()))
            .collect::<Vec<_>>()
    };
    FAKE_SLOT0.store(true, Ordering::Relaxed);
    FAKE_SLOT0_BUTTONS.store(0, Ordering::Relaxed);
    pads.poll();
    assert_eq!(
        names(&pads),
        [Some("XInput slot 1".to_string())],
        "slot 0 idle: no seat"
    );
    assert_eq!(pads.per, [SOUTH]);
    FAKE_SLOT0_BUTTONS.store(0x2000, Ordering::Relaxed);
    pads.poll();
    FAKE_SLOT0_BUTTONS.store(0, Ordering::Relaxed);
    pads.poll();
    assert_eq!(
        names(&pads),
        [
            Some("XInput slot 1".to_string()),
            Some("XInput slot 0".to_string())
        ],
        "kept once used"
    );
    FAKE_SLOT0_BUTTONS.store(0x2000, Ordering::Relaxed);
}

#[test]
fn claim_press_sets_on_first_use_and_clears_on_release_and_swap() {
    let (_g, mut pads) = fake_session();
    pads.set_open(vec![Open::Yes, Open::Yes]);
    FAKE_PADS[0].store(0x1000, Ordering::Relaxed);
    FAKE_PADS[1].store(0, Ordering::Relaxed);
    poll(&mut pads);
    let r = pads.readings();
    assert!(
        r[0].as_ref().unwrap().claim_press,
        "first_use button press sets claim_press"
    );
    assert!(r[1].is_none());
    // Swapping clears claim_press on both seats even while the button stays held.
    pads.swap(0, 1);
    let r = pads.readings();
    assert!(r[0].is_none());
    assert!(
        !r[1].as_ref().unwrap().claim_press,
        "swap clears claim_press"
    );
    // Second pad claims seat 0 via first_use, then releasing clears claim_press.
    FAKE_PADS[1].store(0x2000, Ordering::Relaxed);
    poll(&mut pads);
    assert!(pads.readings()[0].as_ref().unwrap().claim_press);
    FAKE_PADS[1].store(0, Ordering::Relaxed);
    poll(&mut pads);
    assert!(
        !pads.readings()[0].as_ref().unwrap().claim_press,
        "button release clears claim_press"
    );
}

#[test]
fn resting_sticks_and_triggers_are_not_use() {
    let rest = State {
        lx: 0.1,
        ly: -0.2,
        rx: 0.05,
        ry: 0.0,
        lt: 0.1,
        rt: 0.0,
        buttons: 0,
    };
    assert!(!rest.in_use());
    assert!(State { ly: 0.8, ..rest }.in_use());
    assert!(State { rt: 0.9, ..rest }.in_use());
    assert!(
        State {
            buttons: START,
            ..rest
        }
        .in_use()
    );
}

/// Slot 0 there while `FAKE_SLOT0` says so (holding `FAKE_SLOT0_BUTTONS`), slot 1
/// holding A, nothing on the others.
unsafe extern "system" fn fake_two(pad: u32, s: *mut [u8; STATE_LEN]) -> u32 {
    match pad {
        0 if FAKE_SLOT0.load(Ordering::Relaxed) => {
            unsafe {
                (&mut *s)[4..6]
                    .copy_from_slice(&FAKE_SLOT0_BUTTONS.load(Ordering::Relaxed).to_le_bytes())
            };
            0
        }
        1 => {
            unsafe { (&mut *s)[4..6].copy_from_slice(&0x1000u16.to_le_bytes()) };
            0
        }
        _ => 1167,
    }
}

/// A pad on XInput slot 1 holding A and up, and nothing on the others.
unsafe extern "system" fn fake_second(pad: u32, s: *mut [u8; STATE_LEN]) -> u32 {
    if pad != 1 {
        return 1167;
    }
    unsafe { (&mut *s)[4..6].copy_from_slice(&0x1001u16.to_le_bytes()) };
    0
}

#[test]
fn home_counts_only_after_it_was_seen_up() {
    let mut pads = Pads::new();
    pads.xinput = Some(fake_get);
    pads.last_scan = Some(Instant::now());
    let press = |pads: &mut Pads, buttons: u16| {
        FAKE_BUTTONS.store(buttons, Ordering::Relaxed);
        pads.poll();
        !pads.homes.is_empty()
    };
    // Down the first time the pad is seen (Steam Input's pad arriving): nothing.
    assert!(!press(&mut pads, 0x0400));
    assert!(!press(&mut pads, 0));
    assert!(press(&mut pads, 0x0400));
    assert_eq!(pads.homes, [(Some(0), "XInput slot 0".to_string())]);
    assert_eq!(pads.per, [HOME], "its buttons apart");
    assert!(!press(&mut pads, 0x0400));
    // Still down when the game comes back to the front: nothing until it comes up.
    assert!(!press(&mut pads, 0));
    pads.hold_home();
    assert!(!press(&mut pads, 0x0400));
    assert!(!press(&mut pads, 0));
    assert!(press(&mut pads, 0x0400));
}

/// XInput slots as the tests set them: `u32::MAX` for an empty slot, else its
/// `wButtons`.
static FAKE_PADS: [std::sync::atomic::AtomicU32; 4] =
    [const { std::sync::atomic::AtomicU32::new(u32::MAX) }; 4];
/// The tests that use FAKE_PADS run one at a time.
static FAKE_PADS_LOCK: peerparty_base::sync::Mutex<()> = peerparty_base::sync::Mutex::new(());
unsafe extern "system" fn fake_pads(pad: u32, s: *mut [u8; STATE_LEN]) -> u32 {
    match FAKE_PADS
        .get(pad as usize)
        .map(|b| b.load(Ordering::Relaxed))
    {
        Some(b) if b != u32::MAX => {
            unsafe { (&mut *s)[4..6].copy_from_slice(&(b as u16).to_le_bytes()) };
            0
        }
        _ => 1167,
    }
}

/// Pads reading `FAKE_PADS` (all empty) and the HID devices the test adds.
fn fake_session() -> (std::sync::MutexGuard<'static, ()>, Pads) {
    let g = FAKE_PADS_LOCK.lock();
    for p in &FAKE_PADS {
        p.store(u32::MAX, Ordering::Relaxed);
    }
    let mut pads = Pads::new();
    pads.xinput = Some(fake_pads);
    pads.wgi = WgiPads::empty();
    pads.last_scan = Some(Instant::now());
    (g, pads)
}

/// A poll, with every empty slot tried again (no two-second wait).
fn poll(pads: &mut Pads) {
    pads.tried = [None; 4];
    pads.notes.clear();
    pads.poll();
}

fn set_x(slot: usize, buttons: u32) {
    FAKE_PADS[slot].store(buttons, Ordering::Relaxed);
}

/// A HID device on the list, as the scan adds one: its state and liveness to set.
fn add_hid(pads: &Pads, path: &str, serial_key: u64) -> (Arc<Mutex<State>>, Arc<AtomicBool>) {
    add_hid_styled(pads, path, 0x054c, 0x09cc, Style::PlayStation, serial_key)
}

fn add_hid_styled(
    pads: &Pads,
    path: &str,
    vid: u16,
    pid: u16,
    style: Style,
    serial_key: u64,
) -> (Arc<Mutex<State>>, Arc<AtomicBool>) {
    let (state, alive) = (
        Arc::new(Mutex::new(State::default())),
        Arc::new(AtomicBool::new(true)),
    );
    let h = Hid {
        path: path.into(),
        #[cfg(unix)]
        bus: 0x03,
        vid,
        pid,
        name: Arc::from(format!("HID {vid:04x}:{pid:04x}")),
        product: String::new(),
        style,
        kind: DeviceKind::Gamepad,
        state: state.clone(),
        alive: alive.clone(),
        #[cfg(target_os = "linux")]
        ff: None,
        home: true,
        stick: 0,
        serial_key,
        inst_key: 0,
    };
    pads.hid.lock().push(h);
    (state, alive)
}

fn names(pads: &Pads) -> Vec<Option<String>> {
    pads.readings()
        .iter()
        .map(|r| r.as_ref().map(|r| r.name.clone()))
        .collect()
}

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
    *ds4.lock() = State {
        buttons: SOUTH,
        ..Default::default()
    };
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
    *ds4.lock() = State::default();
    poll(&mut pads);
    // The real one's press a poll behind the virtual one's is the same pad's too.
    set_x(0, 0x2000);
    poll(&mut pads);
    *ds4.lock() = State {
        buttons: EAST,
        ..Default::default()
    };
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
    *hid.lock() = State {
        buttons: SOUTH,
        ..Default::default()
    };
    poll(&mut pads);
    assert_eq!(names(&pads), [Some("XInput slot 0".to_string()), None]);
    set_x(0, 0);
    *hid.lock() = State {
        buttons: EAST,
        ..Default::default()
    };
    let mut told = false;
    for _ in 0..TWIN_DISAGREES {
        poll(&mut pads);
        told |= pads.notes.iter().any(|n| n.contains("after all"));
    }
    assert!(told);
    *hid.lock() = State::default();
    poll(&mut pads);
    *hid.lock() = State {
        buttons: EAST,
        ..Default::default()
    };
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
    *h.lock() = State {
        lx: 0.7,
        ..Default::default()
    };
    set_x(0, u32::MAX);
    set_x(1, u32::MAX);
    set_x(2, u32::MAX);
    // Suppose seat 0 is temporarily closed while stick is already drifted, then opens:
    // a fresh button press still claims seat 0 even though `used` stayed true.
    pads4.set_open(vec![Open::No, Open::No]);
    poll(&mut pads4);
    pads4.set_open(vec![Open::Yes, Open::No]);
    *h.lock() = State {
        lx: 0.7,
        buttons: SOUTH,
        ..Default::default()
    };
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
    *a.lock() = State {
        buttons: NORTH,
        ..Default::default()
    };
    poll(&mut pads);
    assert_eq!(pads.newly_seated, [(0, "HID 054c:09cc".to_string())]);
    // Unplugged, back over Bluetooth on another path.
    a_alive.store(false, Ordering::Relaxed);
    poll(&mut pads);
    assert_eq!(names(&pads), [None, None]);
    let (b, b_alive) = add_hid(&pads, "bt-path-b", 42);
    *b.lock() = State {
        buttons: NORTH,
        ..Default::default()
    };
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
        product: format!("Xbox Pad {id}"),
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
    ps.lock().ly = 0.85;
    pads.poll();
    assert_eq!(pads.style, Style::PlayStation);
    ps.lock().ly = 0.0;
    pads.poll();

    // Right stick scroll on Nintendo switches UI glyphs immediately.
    nin.lock().ry = -0.75;
    pads.poll();
    assert_eq!(pads.style, Style::Nintendo);
    nin.lock().ry = 0.0;
    pads.poll();

    // Trigger press on Xbox switches UI glyphs back immediately.
    xb.lock().rt = 0.80;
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
    ps.lock().buttons = SOUTH;
    vpad_ps.lock().buttons = SOUTH;
    pads.poll();
    assert!(
        matches!(pads.seats[0], Some(Seat::Device { ref path, .. }) if path.as_ref() == "dev/event9")
    );
    assert!(
        matches!(pads.seats[1], Some(Seat::Device { ref path, .. }) if path.as_ref() == "dev/event5")
    );
    ps.lock().buttons = 0;
    vpad_ps.lock().buttons = 0;
    pads.poll();

    // Now the Steam Deck's virtual pad (28de:11ff) sends input while 28de:1205 stays quiet:
    // it seamlessly takes Seat 0 from 28de:1205 while DualSense keeps Seat 1.
    vpad_deck.lock().buttons = SOUTH;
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
    vpad.lock().buttons = SOUTH;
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
    state.lock().buttons = SOUTH;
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
    let ig_dup_a = add_ig(0x2dc8, 0x310a, Some(8), 0xaaaa);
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
    let _ = ig_dup_a;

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
