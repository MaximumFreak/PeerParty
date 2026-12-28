//! Controller parsing, thread lifecycle, and basic seating tests.

use super::hid::*;
use super::*;

#[path = "tests_ext.rs"]
mod ext_tests;
#[path = "tests_seats.rs"]
mod seats_tests;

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
    // SAFETY: Caller passes a valid writable `STATE_LEN`-byte buffer for XInputGetState.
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
        // SAFETY: Output pointers refer to valid stack-allocated HANDLE locals.
        let created = unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), 0) };
        assert_ne!(created, 0);
        let (rh, t) = (r as usize, threads.clone());
        // Blocked in a read nothing ever answers, like a quiet controller's.
        assert!(threads.spawn("test-blocked", move || {
            while !t.stopping() {
                let (mut buf, mut got) = ([0u8; 8], 0u32);
                // SAFETY: `rh` stays open until after `stop_all` joins this thread;
                // `buf` and `got` are valid writable stack locals.
                let ok = unsafe {
                    windows_sys::Win32::Storage::FileSystem::ReadFile(
                        rh as _,
                        buf.as_mut_ptr(),
                        8,
                        &mut got,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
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
    // SAFETY: All reader threads using the pipe handles have exited and been joined.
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
            // SAFETY: Caller passes a valid writable `STATE_LEN`-byte buffer for XInputGetState.
            unsafe {
                (&mut *s)[4..6]
                    .copy_from_slice(&FAKE_SLOT0_BUTTONS.load(Ordering::Relaxed).to_le_bytes());
            };
            0
        }
        1 => {
            // SAFETY: Caller passes a valid writable `STATE_LEN`-byte buffer for XInputGetState.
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
    // SAFETY: Caller passes a valid writable `STATE_LEN`-byte buffer for XInputGetState.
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
            // SAFETY: Caller passes a valid writable `STATE_LEN`-byte buffer for XInputGetState.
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
