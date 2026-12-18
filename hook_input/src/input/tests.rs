use super::kbm::*;
use super::raw::*;
use super::seat::*;
use super::xinput::*;
use super::*;
use peerparty_protocol::input_shm::{VirtualKeyboard, VirtualMouse};

/// The 30 s summary tells when the game asked for its controller 0 before its seat
/// got a controller and not since; not when it asked since, never asked, or the seat
/// is new or empty.
#[test]
fn a_game_that_stopped_asking_for_its_controller_is_told() {
    assert_eq!(pad0_unasked(true, 22_000, 4_500, 35_000), Some((13, 18)));
    assert_eq!(
        pad0_unasked(true, 22_000, 22_400, 35_000),
        None,
        "asked since"
    );
    assert_eq!(
        pad0_unasked(true, 22_000, 0, 35_000),
        None,
        "never asked: read some other way"
    );
    assert_eq!(
        pad0_unasked(true, 22_000, 4_500, 24_000),
        None,
        "the seat is new"
    );
    assert_eq!(
        pad0_unasked(false, 22_000, 4_500, 35_000),
        None,
        "no controller"
    );
    assert_eq!(pad0_unasked(true, 0, 4_500, 35_000), None, "no seat yet");
}

/// The press that took the seat reaches the game's first reads of its controller,
/// held a few reads and frames, then the controller reads as it is.
#[test]
fn the_press_that_took_the_seat_reaches_the_game() {
    let _turn = crate::overlay::test_turn();
    note_seat(
        &VirtualPad {
            connected: false,
            ..Default::default()
        },
        0,
        false,
    );
    note_seat(
        &VirtualPad {
            connected: true,
            xinput_slot: Some(2),
            buttons: 0x1000,
            ..Default::default()
        },
        INPUT_FLAG_CLAIM_PRESS,
        true,
    );
    // The game reads the controller once the press is over: buttons up, packet 7.
    let read = || {
        let mut s = [0u8; 16];
        s[..4].copy_from_slice(&7u32.to_le_bytes());
        replay_opening(s.as_mut_ptr());
        (
            u32::from_le_bytes(s[..4].try_into().unwrap()),
            u16::from_le_bytes([s[4], s[5]]),
        )
    };
    let first = read();
    assert_eq!(first.1, 0x1000, "the press is given");
    assert_ne!(first.0, 7, "as a packet of its own");
    read();
    read();
    std::thread::sleep(std::time::Duration::from_millis(OPENING_HOLD_MS + 20));
    assert_eq!(read().1, 0x1000, "held for its time");
    assert_eq!(read(), (7, 0), "then the controller as it is");
}

#[test]
fn note_seat_replays_only_on_claim_press_and_blocks_when_pad_held() {
    let _turn = crate::overlay::test_turn();
    note_seat(
        &VirtualPad {
            connected: false,
            ..Default::default()
        },
        0,
        false,
    );
    // Seat change without INPUT_FLAG_CLAIM_PRESS (e.g. overlay swap or pre-seating) never replays.
    note_seat(
        &VirtualPad {
            connected: true,
            xinput_slot: Some(1),
            buttons: 0x1000,
            ..Default::default()
        },
        0,
        true,
    );
    assert_eq!(SEAT.opening.load(Ordering::Relaxed), 0);
    // Seat change with INPUT_FLAG_CLAIM_PRESS latches SEAT.opening.
    note_seat(
        &VirtualPad {
            connected: true,
            xinput_slot: Some(2),
            buttons: 0x2000,
            ..Default::default()
        },
        INPUT_FLAG_CLAIM_PRESS,
        true,
    );
    assert_eq!(SEAT.opening.load(Ordering::Relaxed), 0x2000);
    // INPUT_FLAG_PAD_HELD suppresses SEAT.opening, updates seat (including pinned KBM keys),
    // and yields Policy::BlockAll.
    let held_snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: INPUT_FLAG_CLAIM_PRESS | INPUT_FLAG_PAD_HELD,
        pad: VirtualPad {
            connected: true,
            xinput_slot: Some(3),
            hid_key: 0x55,
            buttons: 0x1000,
            ..Default::default()
        },
        keyboard: peerparty_protocol::input_shm::VirtualKeyboard {
            device_key: 0xAAAA_1111,
            ..Default::default()
        },
        mouse: peerparty_protocol::input_shm::VirtualMouse {
            device_key: 0xBBBB_2222,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(virtual_policy(held_snap), Policy::BlockAll);
    assert_eq!(SEAT.opening.load(Ordering::Relaxed), 0);
    assert_eq!(SEAT.slot.load(Ordering::Relaxed), 4);
    assert_eq!(SEAT.key.load(Ordering::Relaxed), 0x55);
    assert_eq!(SEAT.kb_device_key.load(Ordering::Relaxed), 0xAAAA_1111);
    assert_eq!(SEAT.mouse_device_key.load(Ordering::Relaxed), 0xBBBB_2222);
    // Releasing PAD_HELD returns Policy::Virtual with the same seat.
    let live_snap = InputSnapshot {
        flags: 0,
        ..held_snap
    };
    assert_eq!(virtual_policy(live_snap), Policy::Virtual(live_snap));
    SEAT.opening.store(0, Ordering::Relaxed);
    SEAT.kb_device_key.store(0, Ordering::Relaxed);
    SEAT.mouse_device_key.store(0, Ordering::Relaxed);
}

#[test]
fn shm_fallback_latches_only_on_sustained_mismatch() {
    let dead = AtomicU64::new(0);
    // Single-tick mismatch starts the timer without latching.
    assert!(!should_latch_shm_fallback(false, true, 100, &dead));
    assert_eq!(dead.load(Ordering::Relaxed), 100);
    assert!(!should_latch_shm_fallback(false, true, 149, &dead));
    // Sustained >= 50 ms mismatch latches.
    assert!(should_latch_shm_fallback(false, true, 150, &dead));
    // Active real input resets the timer.
    assert!(!should_latch_shm_fallback(true, true, 160, &dead));
    assert_eq!(dead.load(Ordering::Relaxed), 0);
    // Idle SHM also resets the timer.
    assert!(!should_latch_shm_fallback(false, true, 200, &dead));
    assert!(!should_latch_shm_fallback(false, false, 230, &dead));
    assert_eq!(dead.load(Ordering::Relaxed), 0);
    // Guide-only (0x0400) on non-Ex XInputGetState is not active and never latches.
    let guide_only = VirtualPad {
        connected: true,
        buttons: u32::from(XINPUT_GUIDE_BIT),
        ..Default::default()
    };
    assert!(!virtual_pad_active(&guide_only, false));
    assert!(virtual_pad_active(&guide_only, true));
    assert!(!should_latch_shm_fallback(
        false,
        virtual_pad_active(&guide_only, false),
        300,
        &dead
    ));
    assert!(!should_latch_shm_fallback(
        false,
        virtual_pad_active(&guide_only, false),
        400,
        &dead
    ));
    // Packing masks 0x0400 on non-Ex and preserves it on Ex.
    let combo = VirtualPad {
        connected: true,
        buttons: 0x1000 | u32::from(XINPUT_GUIDE_BIT),
        ..Default::default()
    };
    let (mut non_ex, mut ex) = ([0u8; 16], [0u8; 16]);
    pack_xinput_state_for_slot(&combo, false, 0, &mut non_ex);
    pack_xinput_state_for_slot(&combo, true, 10, &mut ex);
    assert_eq!(
        u32::from_le_bytes([ex[0], ex[1], ex[2], ex[3]]),
        combo.packet_number.wrapping_add(10)
    );
    assert_eq!(u16::from_le_bytes([non_ex[4], non_ex[5]]), 0x1000);
    assert_eq!(u16::from_le_bytes([ex[4], ex[5]]), 0x1400);
}

fn load(name: &str) {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(wide.as_ptr()) };
}

pub(super) static GAMEINPUT_TESTS: Mutex<()> = Mutex::new("input.test.gameinput", ());

/// `GetAsyncKeyState`'s low bit is a press since the last call; `GetKeyState`'s
/// flips at each press.
#[test]
fn key_state_low_bits_follow_presses() {
    let seen = AtomicBool::new(false);
    assert_eq!(
        (
            pressed_since(true, &seen),
            pressed_since(true, &seen),
            pressed_since(false, &seen),
            pressed_since(true, &seen)
        ),
        (1, 0, 0, 1)
    );
    let (seen, toggled) = (AtomicBool::new(false), AtomicBool::new(false));
    let t: Vec<i16> = [true, true, false, true, false]
        .iter()
        .map(|d| toggle_on_press(*d, &seen, &toggled))
        .collect();
    assert_eq!(t, [1, 1, 1, 0, 0]);
}

/// A copy without the keyboard and mouse gets their releases alone.
#[test]
fn a_copy_without_the_keyboard_still_sees_keys_let_go() {
    let key = |flags: u16| {
        let mut r = vec![0u8; RAW_HEADER + 16];
        r[RAW_HEADER + 2..RAW_HEADER + 4].copy_from_slice(&flags.to_le_bytes());
        r
    };
    assert!(
        releases_only(RIM_TYPEKEYBOARD, &mut key(RI_KEY_BREAK)),
        "a key up"
    );
    assert!(
        !releases_only(RIM_TYPEKEYBOARD, &mut key(0)),
        "a key down is held back"
    );
    assert!(!releases_only(RIM_TYPEKEYBOARD, &mut [0u8; 8]), "too short");
    let mouse = |flags: u16, buttons: u16, dx: i32| {
        let mut r = vec![0u8; RAW_HEADER + 24];
        let m = RAW_HEADER;
        r[m..m + 2].copy_from_slice(&flags.to_le_bytes());
        r[m + 4..m + 6].copy_from_slice(&buttons.to_le_bytes());
        r[m + 6..m + 8].copy_from_slice(&120u16.to_le_bytes());
        r[m + 12..m + 16].copy_from_slice(&dx.to_le_bytes());
        r
    };
    // Left up and right down, with motion: the left up alone, no motion.
    let mut r = mouse(0, 0x0002 | 0x0004, 40);
    assert!(releases_only(RIM_TYPEMOUSE, &mut r));
    let m = RAW_HEADER;
    assert_eq!(u16::from_le_bytes([r[m + 4], r[m + 5]]), 0x0002);
    assert_eq!(
        &r[m + 6..m + 20],
        &[0u8; 14],
        "no wheel data, buttons or motion"
    );
    let mut r = mouse(0, 0x0001, 5);
    assert!(
        releases_only(RIM_TYPEMOUSE, &mut r),
        "a press goes as nothing"
    );
    assert_eq!(&r[m + 4..m + 20], &[0u8; 16], "no press, no motion");
    let mut r = mouse(0, 0, 5);
    assert!(
        releases_only(RIM_TYPEMOUSE, &mut r),
        "motion alone goes as nothing"
    );
    assert_eq!(&r[m + 12..m + 16], &[0u8; 4]);
    assert!(
        !releases_only(RIM_TYPEMOUSE, &mut mouse(MOUSE_MOVE_ABSOLUTE, 0x0002, 5)),
        "an absolute mouse would jump"
    );
    assert!(!releases_only(RIM_TYPEHID, &mut [0u8; 64]));
}

#[test]
fn raw_header_inputsink_is_rewritten_to_foreground() {
    for (header, off) in [(16usize, 12usize), (24, 16)] {
        let mut r = vec![0u8; header + 16];
        r[off] = 1; // RIM_INPUTSINK
        assert!(spoof_raw_foreground(&mut r, header));
        assert_eq!(r[off], 0, "RIM_INPUT for {header}-byte header");
        assert!(!spoof_raw_foreground(&mut r, header), "already RIM_INPUT");
    }
    assert!(
        !spoof_raw_foreground(&mut [1u8; 8], 16),
        "short buffer ignored"
    );
}

/// A 32-bit game on 64-bit Windows gets its batches with 64-bit headers on 8-byte
/// boundaries; one dropped report moves the next up to where it would start.
#[test]
fn batches_keep_their_layout() {
    for (header, align) in [(24usize, 8usize), (16, 4)] {
        // Three keyboard reports of `header + 16 + 2` bytes (not a multiple of 8):
        // the middle one's a key down to drop.
        let len = header + 18;
        let step = (len + align - 1) & !(align - 1);
        let mut buf = vec![0u8; step * 3 + 64];
        // Starting on an aligned address, as Windows hands it.
        let at = buf.as_ptr().align_offset(8);
        for i in 0..3 {
            let r = at + i * step;
            buf[r..r + 4].copy_from_slice(&RIM_TYPEKEYBOARD.to_le_bytes());
            buf[r + 4..r + 8].copy_from_slice(&(len as u32).to_le_bytes());
            buf[r + header + 2] = if i == 1 { 0 } else { RI_KEY_BREAK as u8 };
            buf[r + header + 6] = 0x41 + i as u8;
        }
        let room = buf.len() - at;
        let kept = unsafe {
            filter_batch(
                buf.as_mut_ptr().add(at),
                room,
                3,
                (header, align),
                |r, h| r[h + 2] & RI_KEY_BREAK as u8 != 0,
            )
        };
        assert_eq!(kept, 2);
        assert_eq!(
            (buf[at + header + 6], buf[at + step + header + 6]),
            (0x41, 0x43),
            "the third moved up to the second's place"
        );
    }
}

#[test]
fn xinput_packs_virtual_pad() {
    let pad = VirtualPad {
        connected: true,
        buttons: 0x1000 | 0x0001 | 0x0008, // A + D-pad Up-Right
        left_trigger: 200,
        right_trigger: 50,
        thumb_lx: 32767,
        thumb_ly: 32767,
        thumb_rx: -32767,
        thumb_ry: 0,
        packet_number: 42,
        ..Default::default()
    };
    let mut xi = [0u8; 16];
    pack_xinput_state(&pad, &mut xi);
    assert_eq!(u32::from_le_bytes(xi[0..4].try_into().unwrap()), 42);
    assert_eq!(u16::from_le_bytes(xi[4..6].try_into().unwrap()), 0x1009);
    assert_eq!((xi[6], xi[7]), (200, 50));
    assert_eq!(i16::from_le_bytes(xi[8..10].try_into().unwrap()), 32767);
    assert_eq!(i16::from_le_bytes(xi[12..14].try_into().unwrap()), -32767);
}

/// A split-screen copy's first controller is the real slot its controller is, or
/// the virtual pad; its other controllers aren't there.
#[test]
fn xinput_calls_go_to_the_copys_own_controller() {
    // TEST_POLICY is the whole process's: the other tests that set it take turns too.
    let _turn = crate::overlay::test_turn();
    let _reset = PolicyReset;
    let snap = |connected, xinput_slot| InputSnapshot {
        mode: InputMode::Virtual,
        pad: VirtualPad {
            connected,
            xinput_slot,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(route(0, &snap(true, Some(2))), Route::Real(2));
    assert_eq!(route(1, &snap(true, Some(2))), Route::Absent);
    assert_eq!(route(0, &snap(true, None)), Route::Virtual);
    assert_eq!(
        route(0, &snap(false, Some(2))),
        Route::Absent,
        "its controller is gone"
    );
    let hid_snap = InputSnapshot {
        mode: InputMode::Virtual,
        pad: VirtualPad {
            connected: true,
            xinput_slot: None,
            hid_key: 0xbeef,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        route_with(0, &hid_snap, 0),
        Route::Virtual,
        "HID pad not read natively falls back to virtual XInput"
    );
    assert_eq!(
        route_with(0, &hid_snap, 0xbeef),
        Route::Absent,
        "HID pad read natively yields in XInput"
    );
    assert_eq!(
        route_with(0, &hid_snap, 0xcafe),
        Route::Virtual,
        "another HID key does not suppress this one"
    );
    let mut caps = [0u8; 20];
    virtual_capabilities(&mut caps);
    assert_eq!(
        (caps[0], caps[1], u16::from_le_bytes([caps[4], caps[5]])),
        (1, 1, 0xF3FF)
    );
    // Vibration from a virtual pad shakes nobody's controller; a real slot gets it.
    load("xinput1_4.dll");
    hook_xinput("xinput1_4.dll");
    let m = module("xinput1_4.dll").unwrap();
    let set: SetState =
        unsafe { std::mem::transmute(proc_addr(m, c"XInputSetState".as_ptr().cast()).unwrap()) };
    let mut v = [0u8; 4];
    *test_policy().lock() = Some(Policy::Virtual(snap(true, None)));
    let virtual_rc = unsafe { set(0, v.as_mut_ptr()) };
    let other_rc = unsafe { set(1, v.as_mut_ptr()) };
    *test_policy().lock() = None;
    assert_eq!((virtual_rc, other_rc), (0, ERROR_DEVICE_NOT_CONNECTED));
    // A wrapper DLL (xinput1_3) forwarding a remapped slot (> 0) into hooked xinput1_4
    // must pass through instead of being rejected by `pad != 0`.
    load("xinput1_3.dll");
    hook_xinput("xinput1_3.dll");
    if let Some(m13) = module("xinput1_3.dll")
        && let Some(a13) = proc_addr(m13, c"XInputGetState".as_ptr().cast())
    {
        let get13: GetState = unsafe { std::mem::transmute(a13) };
        let get14: GetState = unsafe {
            std::mem::transmute(proc_addr(m, c"XInputGetState".as_ptr().cast()).unwrap())
        };
        for slot in 0..4u32 {
            let mut direct = [0u8; 16];
            let expected = {
                let _g = XInputCall::enter();
                unsafe { get14(slot, direct.as_mut_ptr()) }
            };
            *test_policy().lock() = Some(Policy::Virtual(snap(true, Some(slot as u8))));
            let mut routed = [0u8; 16];
            let got = unsafe { get13(0, routed.as_mut_ptr()) };
            *test_policy().lock() = None;
            assert_eq!(got, expected, "xinput1_3 controller 0 -> real slot {slot}");
        }
    }
}

#[test]
fn virtual_kbm_async_key_state() {
    let mut kb = VirtualKeyboard {
        active: true,
        ..Default::default()
    };
    kb.set(0x57, true); // 'W'
    let snap = InputSnapshot {
        mode: InputMode::Virtual,
        keyboard: kb,
        mouse: VirtualMouse {
            active: true,
            buttons: MOUSE_LEFT | MOUSE_X2,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(virtual_async_key_state(0x57, &snap), i16::MIN);
    assert_eq!(virtual_async_key_state(0x41, &snap), 0);
    assert_eq!(virtual_async_key_state(0x01, &snap), i16::MIN);
    assert_eq!(virtual_async_key_state(0x02, &snap), 0);
    assert_eq!(virtual_async_key_state(0x06, &snap), i16::MIN);
}

#[test]
fn gameinput_readings_hold_still() {
    let _turn = crate::overlay::test_turn();
    let _turn = GAMEINPUT_TESTS.lock();
    load("GameInput.dll");
    let Some(m) = module("gameinput.dll") else {
        return;
    };
    gameinput::install();
    assert!(
        gameinput::reads_hooked() >= 2,
        "every version's reads hooked"
    );
    let create: unsafe extern "system" fn(*mut usize) -> i32 =
        unsafe { std::mem::transmute(proc_addr(m, c"GameInputCreate".as_ptr().cast()).unwrap()) };
    let mut gi = 0usize;
    assert!(unsafe { create(&mut gi) } >= 0);
    let vt = unsafe { *(gi as *const *const usize) };
    let current: unsafe extern "system" fn(usize, u32, usize, *mut usize) -> i32 =
        unsafe { std::mem::transmute(*vt.add(4)) };
    let next: unsafe extern "system" fn(usize, usize, u32, usize, *mut usize) -> i32 =
        unsafe { std::mem::transmute(*vt.add(5)) };
    crate::overlay::set_visible_for_test(true);
    let kind = 0;
    let (mut a, mut b, mut c) = (0usize, 0usize, 1usize);
    let ha = unsafe { current(gi, kind, 0, &mut a) };
    let hb = unsafe { current(gi, kind, 0, &mut b) };
    let hc = unsafe { next(gi, a, kind, 0, &mut c) };
    crate::overlay::set_visible_for_test(false);
    gameinput::hidden();
    eprintln!("GameInput: current {ha:#x} {hb:#x}, next {hc:#x}");
    if ha >= 0 {
        assert_eq!(a, b, "the same reading while the overlay shows");
        assert_eq!(c, 0);
    }
}

/// A built `RAWINPUT` report of `kind` (16-byte header) with `bytes` at `at` in its body.
fn raw_report(kind: u32, at: usize, bytes: &[u8]) -> Vec<u8> {
    let header = 16;
    let mut r = vec![0u8; header + 24];
    r[..4].copy_from_slice(&kind.to_le_bytes());
    r[header + at..header + at + bytes.len()].copy_from_slice(bytes);
    r
}

/// Zeroes the held-raw counts and what reached the game, for a test of `keep_raw`.
fn reset_raw_counts() {
    take_reached();
    for c in [
        &GLOBALS.overlay_hold.held_raw,
        &GLOBALS.overlay_hold.held_raw_keys,
        &GLOBALS.overlay_hold.held_raw_mouse,
    ] {
        c.store(0, Ordering::Relaxed);
    }
}

/// Nothing raw reached the game: the overlay's hold took every press and motion out.
fn assert_no_raw_reached() {
    let line = take_reached();
    assert!(
        line.contains(" 0 raw-input keyboard reports, 0 raw-input mouse reports"),
        "{line}"
    );
}

/// `reports` read as one batch while the overlay shows: the buffer, where the reports
/// start in it, their size and how many `filter_batch` kept.
fn read_batch_while_shown(reports: &[Vec<u8>]) -> (Vec<u8>, usize, usize, u32) {
    let (header, align) = (16usize, 4usize);
    let len = reports[0].len();
    let mut buf = vec![0u8; len * reports.len() + 64];
    let at = buf.as_ptr().align_offset(8);
    for (i, r) in reports.iter().enumerate() {
        let o = at + i * len;
        buf[o..o + len].copy_from_slice(r);
        buf[o + 4..o + 8].copy_from_slice(&(len as u32).to_le_bytes());
    }
    let room = buf.len() - at;
    reset_raw_counts();
    crate::overlay::set_visible_for_test(true);
    let kept = unsafe {
        filter_batch(
            buf.as_mut_ptr().add(at),
            room,
            reports.len() as u32,
            (header, align),
            keep_raw,
        )
    };
    crate::overlay::set_visible_for_test(false);
    (buf, at, len, kept)
}

/// While the overlay shows in a copy not in split screen, a raw-input key press (the
/// prefixed ones too), mouse move, wheel turn or button press is held back and counted
/// apart; only a release goes through (a mouse report as its releases alone), and an
/// absolute mouse report is held whole. Nothing reaches the game. Hidden, or with only
/// the controller hold on (`BlockAll` after the overlay closed on a held button), every
/// report passes as it is and nothing counts.
#[test]
fn raw_keyboard_and_mouse_held_while_shown() {
    let _turn = crate::overlay::test_turn();
    let header = 16;
    let key = |flags: u16| raw_report(RIM_TYPEKEYBOARD, 2, &flags.to_le_bytes());
    let moved = raw_report(RIM_TYPEMOUSE, 12, &5i32.to_le_bytes());
    let wheel = raw_report(RIM_TYPEMOUSE, 4, &0x0400u16.to_le_bytes());
    let click = raw_report(RIM_TYPEMOUSE, 4, &1u16.to_le_bytes());
    let button_up = raw_report(RIM_TYPEMOUSE, 4, &MOUSE_UPS.to_le_bytes());
    let mut drag_end = raw_report(RIM_TYPEMOUSE, 4, &(MOUSE_UPS & 0x0002 | 1).to_le_bytes());
    drag_end[header + 12..header + 16].copy_from_slice(&7i32.to_le_bytes());
    let absolute = raw_report(RIM_TYPEMOUSE, 0, &MOUSE_MOVE_ABSOLUTE.to_le_bytes());
    // The report with its motion, wheel and presses taken out, `ups` left.
    let emptied = |r: &Vec<u8>, ups: u16| {
        let mut e = r.clone();
        e[header + 4..header + 20].fill(0);
        e[header + 4..header + 6].copy_from_slice(&ups.to_le_bytes());
        e
    };
    // (report, kept, what the game gets, [keyboard, mouse] counts); key flags: 1 break, 2 E0, 4 E1.
    let cases = [
        (key(0), false, key(0), [1, 0]),
        (key(RI_KEY_BREAK), true, key(RI_KEY_BREAK), [0, 0]),
        (key(2), false, key(2), [1, 0]),
        (key(2 | RI_KEY_BREAK), true, key(2 | RI_KEY_BREAK), [0, 0]),
        (key(4), false, key(4), [1, 0]),
        (key(4 | RI_KEY_BREAK), true, key(4 | RI_KEY_BREAK), [0, 0]),
        (moved.clone(), true, emptied(&moved, 0), [0, 1]),
        (wheel.clone(), true, emptied(&wheel, 0), [0, 1]),
        (click.clone(), true, emptied(&click, 0), [0, 1]),
        (button_up.clone(), true, button_up.clone(), [0, 0]),
        (drag_end.clone(), true, emptied(&drag_end, 0x0002), [0, 1]),
        (absolute.clone(), false, absolute.clone(), [0, 1]),
    ];
    reset_raw_counts();

    // Hidden: with the controller hold on too (the overlay closed with a button still down) as without.
    let _reset = PolicyReset;
    for policy in [None, Some(Policy::BlockAll)] {
        *test_policy().lock() = policy;
        for (report, ..) in &cases {
            let mut c = report.clone();
            assert!(keep_raw(&mut c, header));
            assert_eq!(&c, report, "untouched");
        }
    }
    *test_policy().lock() = None;
    assert_eq!(
        (
            GLOBALS.overlay_hold.held_raw_keys.load(Ordering::Relaxed),
            GLOBALS.overlay_hold.held_raw_mouse.load(Ordering::Relaxed)
        ),
        (0, 0),
        "hidden: nothing held"
    );

    crate::overlay::set_visible_for_test(true);
    for (report, kept, out, held) in &cases {
        let before = [
            GLOBALS.overlay_hold.held_raw_keys.load(Ordering::Relaxed),
            GLOBALS.overlay_hold.held_raw_mouse.load(Ordering::Relaxed),
        ];
        let mut c = report.clone();
        assert_eq!(keep_raw(&mut c, header), *kept, "{report:?}");
        assert_eq!(&c, out, "{report:?}");
        let now = [
            GLOBALS.overlay_hold.held_raw_keys.load(Ordering::Relaxed),
            GLOBALS.overlay_hold.held_raw_mouse.load(Ordering::Relaxed),
        ];
        assert_eq!(
            [
                now[0].wrapping_sub(before[0]),
                now[1].wrapping_sub(before[1])
            ],
            *held,
            "{report:?}"
        );
    }
    assert_eq!(
        GLOBALS.overlay_hold.held_raw.load(Ordering::Relaxed),
        0,
        "not as a controller's"
    );
    crate::overlay::set_visible_for_test(false);
    assert_no_raw_reached();
}

/// A batch read with every kind in it: the key press, the mouse move and the HID report
/// are held, the key release stays, each kind counted once, in its own count.
#[test]
fn raw_batch_of_every_kind_while_shown() {
    let _turn = crate::overlay::test_turn();
    let header = 16;
    let (buf, at, len, kept) = read_batch_while_shown(&[
        raw_report(RIM_TYPEKEYBOARD, 2, &0u16.to_le_bytes()),
        raw_report(RIM_TYPEKEYBOARD, 2, &RI_KEY_BREAK.to_le_bytes()),
        raw_report(RIM_TYPEMOUSE, 12, &5i32.to_le_bytes()),
        raw_report(RIM_TYPEHID, 0, &[0u8; 4]),
    ]);
    // The HID report is from an unknown device: held as a controller's.
    assert_eq!(kept, 2, "the key release and the emptied mouse report stay");
    assert_eq!(
        GLOBALS.overlay_hold.held_raw_keys.load(Ordering::Relaxed),
        1,
        "the key press"
    );
    assert_eq!(
        GLOBALS.overlay_hold.held_raw_mouse.load(Ordering::Relaxed),
        1,
        "the mouse move"
    );
    assert_eq!(
        GLOBALS.overlay_hold.held_raw.load(Ordering::Relaxed),
        1,
        "the HID report"
    );
    let kind_at =
        |i: usize| u32::from_le_bytes(buf[at + i * len..at + i * len + 4].try_into().unwrap());
    assert_eq!(kind_at(0), RIM_TYPEKEYBOARD);
    assert_eq!(
        buf[at + header + 2],
        RI_KEY_BREAK as u8,
        "the release, moved up over the press"
    );
    assert_eq!(kind_at(1), RIM_TYPEMOUSE);
    assert_eq!(
        buf[at + len + header + 4..at + 2 * len],
        [0u8; 20],
        "the move is held, left empty"
    );
    assert_no_raw_reached();
}

/// The batch read (`GetRawInputBuffer`) holds the mouse as the single read does: what is
/// kept moves up to where the next report starts, and every held report is counted.
#[test]
fn raw_mouse_batch_is_held_and_packed() {
    let _turn = crate::overlay::test_turn();
    let header = 16;
    let mut drag_end = raw_report(RIM_TYPEMOUSE, 4, &(0x0002u16 | 1).to_le_bytes());
    drag_end[header + 12..header + 16].copy_from_slice(&7i32.to_le_bytes());
    let mut moved = raw_report(RIM_TYPEMOUSE, 12, &5i32.to_le_bytes());
    moved[header + 4..header + 6].copy_from_slice(&1u16.to_le_bytes());
    let (buf, at, len, kept) = read_batch_while_shown(&[
        moved,
        drag_end,
        raw_report(RIM_TYPEMOUSE, 0, &MOUSE_MOVE_ABSOLUTE.to_le_bytes()),
        raw_report(RIM_TYPEMOUSE, 4, &MOUSE_UPS.to_le_bytes()),
        raw_report(RIM_TYPEKEYBOARD, 2, &0u16.to_le_bytes()),
    ]);
    assert_eq!(
        kept, 3,
        "the absolute report and the key press are taken out"
    );
    assert_eq!(
        GLOBALS.overlay_hold.held_raw_mouse.load(Ordering::Relaxed),
        3,
        "the moved, the released-with-motion and the absolute report"
    );
    assert_eq!(GLOBALS.overlay_hold.held_raw.load(Ordering::Relaxed), 0);
    let body = |i: usize| &buf[at + i * len + header..at + (i + 1) * len];
    assert_eq!(
        body(0)[4..20],
        [0u8; 16],
        "the move with a press is held, left empty"
    );
    assert_eq!(
        u16::from_le_bytes([body(1)[4], body(1)[5]]),
        0x0002,
        "the release alone"
    );
    assert_eq!(body(1)[12..20], [0u8; 8]);
    assert_eq!(
        u16::from_le_bytes([body(2)[4], body(2)[5]]),
        MOUSE_UPS,
        "the plain release, moved up over the absolute one"
    );
    assert_no_raw_reached();
}

/// The hide line names the raw-input keyboard and mouse reports held apart from the
/// other counts, and resets them.
#[test]
fn hide_reports_held_raw_keyboard_and_mouse() {
    let _turn = crate::overlay::test_turn();
    let _turn = GAMEINPUT_TESTS.lock();
    GLOBALS.overlay_hold.held_xinput.store(1, Ordering::Relaxed);
    GLOBALS.overlay_hold.held_raw.store(2, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .held_raw_keys
        .store(4, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .held_raw_mouse
        .store(3, Ordering::Relaxed);
    dinput::COUNTERS.held.store(0, Ordering::Relaxed);
    hid::take_held();
    assert_eq!(
        take_held(),
        "input: held back while the overlay showed: 1 XInput reads, 2 raw-input reports, 4 raw-input keyboard reports, 3 raw-input mouse reports, 0 DirectInput reads, 0 HID reads"
    );
    assert!(
        take_held().contains(
            "0 raw-input reports, 0 raw-input keyboard reports, 0 raw-input mouse reports, "
        ),
        "reset"
    );
}

/// A key held from before the opening never counts; one that went up and down counts
/// once, however long it stays down; a keyboard state counts once at most.
#[test]
fn key_state_counts_a_press_during_the_opening() {
    let _turn = crate::overlay::test_turn();
    take_reached();
    note_key_answer(0, 0x41, i16::MIN);
    assert_eq!(
        GLOBALS.overlay_hold.reached_keys.load(Ordering::Relaxed),
        0,
        "hidden: nothing"
    );
    crate::overlay::set_visible_for_test(true);
    // The hotkey's Shift, down from before the opening.
    for _ in 0..3 {
        note_key_answer(0, 0x10, i16::MIN);
    }
    assert_eq!(GLOBALS.overlay_hold.reached_keys.load(Ordering::Relaxed), 0);
    note_key_answer(0, 0x41, 0);
    note_key_answer(0, 0x41, i16::MIN);
    note_key_answer(0, 0x41, i16::MIN);
    assert_eq!(GLOBALS.overlay_hold.reached_keys.load(Ordering::Relaxed), 1);
    // Another path follows its own answers.
    note_key_answer(1, 0x41, i16::MIN);
    assert_eq!(GLOBALS.overlay_hold.reached_keys.load(Ordering::Relaxed), 1);
    for vk in [0x42, 0x43] {
        assert!(!key_pressed(2, vk, false));
    }
    let pressed = [0x42, 0x43]
        .iter()
        .fold(false, |any, &vk| key_pressed(2, vk, true) | any);
    assert!(pressed);
    crate::overlay::set_visible_for_test(false);
    assert!(take_reached().contains(" 1 key-state presses"));
    // The next opening starts from nothing: the key is held again, not pressed.
    crate::overlay::set_visible_for_test(true);
    note_key_answer(0, 0x41, i16::MIN);
    crate::overlay::set_visible_for_test(false);
    assert!(take_reached().contains(" 0 key-state presses"));
}

/// A cursor answer counts when it differs from the previous one of this opening.
#[test]
fn cursor_counts_a_move_during_the_opening() {
    let _turn = crate::overlay::test_turn();
    take_reached();
    note_cursor_answer(1, 1);
    note_cursor_answer(2, 2);
    crate::overlay::set_visible_for_test(true);
    note_cursor_answer(10, 10);
    note_cursor_answer(10, 10);
    assert_eq!(
        GLOBALS.overlay_hold.reached_cursor.load(Ordering::Relaxed),
        0,
        "the first answer is where it was"
    );
    note_cursor_answer(11, 10);
    note_cursor_answer(11, 10);
    note_cursor_answer(10, 10);
    crate::overlay::set_visible_for_test(false);
    assert!(take_reached().contains(" 2 cursor moves"));
    assert!(take_reached().contains(" 0 cursor moves"), "reset");
}

/// The hide line carries every count, in order, and resets them.
#[test]
fn hide_reports_and_resets_what_reached_the_game() {
    let _turn = crate::overlay::test_turn();
    let _turn = GAMEINPUT_TESTS.lock();
    take_reached();
    GLOBALS
        .overlay_hold
        .reached_raw_keys
        .store(1, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_raw_mouse
        .store(2, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_keys
        .store(3, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_cursor
        .store(4, Ordering::Relaxed);
    assert_eq!(
        take_reached(),
        "input: reached the game while the overlay showed: GameInput 0 keyboard/0 mouse/0 controller readings, 1 raw-input keyboard reports, 2 raw-input mouse reports, 3 key-state presses, 4 cursor moves"
    );
    assert!(take_reached().contains("0 raw-input keyboard reports, 0 raw-input mouse reports, 0 key-state presses, 0 cursor moves"));
}

/// Puts the test policy back when a test ends, failed assertion or not.
struct PolicyReset;
impl Drop for PolicyReset {
    fn drop(&mut self) {
        *test_policy().lock() = None;
    }
}

#[test]
fn xinput_reads_rest_while_the_overlay_shows() {
    let _turn = crate::overlay::test_turn();
    let _reset = PolicyReset;
    load("xinput1_4.dll");
    hook_xinput("xinput1_4.dll");
    let m = module("xinput1_4.dll").unwrap();
    let get: GetState =
        unsafe { std::mem::transmute(proc_addr(m, c"XInputGetState".as_ptr().cast()).unwrap()) };
    // Also test Virtual mode regardless of physical pad presence.
    let vpad = VirtualPad {
        connected: true,
        buttons: 0x2000,
        thumb_lx: 10000,
        packet_number: 9,
        ..Default::default()
    };
    *test_policy().lock() = Some(Policy::Virtual(InputSnapshot {
        mode: InputMode::Virtual,
        pad: vpad,
        ..Default::default()
    }));
    let mut s = [0u8; 16];
    assert_eq!(unsafe { get(0, s.as_mut_ptr()) }, 0);
    assert_eq!(u32::from_le_bytes(s[0..4].try_into().unwrap()), 9);
    assert_eq!(u16::from_le_bytes(s[4..6].try_into().unwrap()), 0x2000);
    assert_eq!(
        unsafe { get(1, s.as_mut_ptr()) },
        ERROR_DEVICE_NOT_CONNECTED,
        "slots 1..3 hidden"
    );
    *test_policy().lock() = None;

    let mut s = [0xAAu8; 16];
    if unsafe { get(0, s.as_mut_ptr()) } != 0 {
        eprintln!("no XInput pad in slot 0: physical BlockAll check skipped");
        return;
    }
    crate::overlay::set_visible_for_test(true);
    let before = GLOBALS.overlay_hold.held_xinput.load(Ordering::Relaxed);
    let mut s = [0xAAu8; 16];
    let rc = unsafe { get(0, s.as_mut_ptr()) };
    crate::overlay::set_visible_for_test(false);
    assert_eq!(rc, 0);
    assert_eq!(
        &s[4..16],
        &[0u8; 12],
        "buttons, triggers and sticks at rest"
    );
    assert!(GLOBALS.overlay_hold.held_xinput.load(Ordering::Relaxed) > before);
}

#[test]
fn focus_gain_suppresses_only_mouse_buttons_and_nests() {
    assert!(!suppress_mouse_button(0x01));
    {
        let _g1 = suppress_focus_click_buttons();
        for vk in [0x01, 0x02, 0x04, 0x05, 0x06] {
            assert!(
                suppress_mouse_button(vk),
                "mouse vk 0x{vk:x} suppressed during focus gain"
            );
        }
        assert!(!suppress_mouse_button(0x10), "keyboard shift unaffected");
        assert!(!suppress_mouse_button(0x41), "keyboard A unaffected");
        {
            let _g2 = suppress_focus_click_buttons();
            assert!(suppress_mouse_button(0x01));
        }
        assert!(suppress_mouse_button(0x01), "outer guard still active");
    }
    assert!(!suppress_mouse_button(0x01), "restored after drop");
}

#[test]
fn steam_input_native_mode_and_xinput_capabilities_ex() {
    let _turn = crate::overlay::test_turn();
    let _reset = PolicyReset;
    let snap = |connected, xinput_slot| InputSnapshot {
        mode: InputMode::Virtual,
        pad: VirtualPad {
            connected,
            xinput_slot,
            ..Default::default()
        },
        ..Default::default()
    };
    // XInput slot match vs native action mode (`-1`) fallback by connected handle index.
    *test_policy().lock() = Some(Policy::Virtual(snap(true, Some(1))));
    let handles = [0x101u64, 0x102u64, 0x103u64];
    assert!(!steam_input_held(0x102, |_| Some(1), || handles.to_vec()));
    assert!(steam_input_held(0x101, |_| Some(0), || handles.to_vec()));
    // Native Steam Input (`-1`): selects handles[1] instead of blocking all controllers.
    assert!(!steam_input_held(0x102, |_| Some(-1), || handles.to_vec()));
    assert!(steam_input_held(0x101, |_| Some(-1), || handles.to_vec()));
    assert!(steam_input_visible(0x102, |_| Some(-1), &handles));
    assert!(!steam_input_visible(0x101, |_| Some(-1), &handles));
    // Disconnected seat hides and holds all Steam Input handles.
    *test_policy().lock() = Some(Policy::Virtual(snap(false, None)));
    assert!(steam_input_held(0x101, |_| Some(-1), || handles.to_vec()));
    assert!(!steam_input_visible(0x101, |_| Some(-1), &handles));
    // XInputGetCapabilitiesEx (ordinal 108) routes virtual pad on 0 and hides 1..3.
    load("xinput1_4.dll");
    hook_xinput("xinput1_4.dll");
    let m = module("xinput1_4.dll").unwrap();
    if let Some(a) = proc_addr(m, 108 as *const u8) {
        let caps_ex: GetCapabilitiesEx = unsafe { std::mem::transmute(a) };
        *test_policy().lock() = Some(Policy::Virtual(snap(true, None)));
        let mut out = [0u8; 32];
        assert_eq!(unsafe { caps_ex(1, 0, 0, out.as_mut_ptr()) }, 0);
        assert_eq!(u16::from_le_bytes([out[20], out[21]]), 0x045E);
        assert_eq!(u16::from_le_bytes([out[22], out[23]]), 0x028E);
        assert_eq!(
            unsafe { caps_ex(1, 1, 0, out.as_mut_ptr()) },
            ERROR_DEVICE_NOT_CONNECTED
        );
    }
    *test_policy().lock() = None;
}

#[test]
fn seat_change_classification_and_caps_log_tags() {
    assert_eq!(
        classify_seat_change((false, 0, 0), (true, 1, 0x10)),
        (true, false)
    );
    assert_eq!(
        classify_seat_change((true, 1, 0x10), (false, 0, 0)),
        (false, true)
    );
    assert_eq!(
        classify_seat_change((false, 0, 0), (false, 0, 0)),
        (false, true)
    );
    assert_eq!(
        classify_seat_change((true, 1, 0x10), (true, 2, 0x20)),
        (true, true)
    );
    assert_eq!(
        classify_seat_change((true, 0, 0x10), (true, 0, 0x20)),
        (true, true)
    );
    assert_eq!(
        classify_seat_change((true, 1, 0), (true, 1, 0x10)),
        (true, false)
    );
    assert_eq!(
        classify_seat_change((true, 1, 0x10), (true, 1, 0x10)),
        (true, false)
    );
    assert_ne!(
        caps_log_tag(Route::Absent, ERROR_DEVICE_NOT_CONNECTED),
        caps_log_tag(Route::Real(0), 0)
    );
    assert_ne!(
        caps_log_tag(Route::Real(0), 0),
        caps_log_tag(Route::Real(1), 0)
    );
    assert_ne!(
        caps_log_tag(Route::Real(0), 0),
        caps_log_tag(Route::Virtual, 0)
    );
    assert_ne!(
        caps_log_tag(Route::Virtual, 0),
        caps_log_tag(Route::Standby, 0)
    );
}

#[test]
fn route_standby_transitions_and_ig_anchor_selection() {
    let mut standby_snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY,
        ..Default::default()
    };
    assert_eq!(route_with(0, &standby_snap, 0), Route::Standby);
    assert_eq!(
        route_with(1, &standby_snap, 0),
        Route::Absent,
        "Standby only anchors port 0"
    );

    // Transition Standby -> Real XInput slot 1.
    standby_snap.pad = VirtualPad {
        connected: true,
        xinput_slot: Some(1),
        ..Default::default()
    };
    assert_eq!(route_with(0, &standby_snap, 0), Route::Real(1));

    // Transition Standby -> Native HID controller yields XInput once own_hid matches.
    standby_snap.pad = VirtualPad {
        connected: true,
        xinput_slot: None,
        hid_key: 0x1234,
        ..Default::default()
    };
    assert_eq!(route_with(0, &standby_snap, 0), Route::Virtual);
    assert_eq!(route_with(0, &standby_snap, 0x1234), Route::Absent);

    // Without standby flag, unseated port 0 is Absent.
    let plain = InputSnapshot {
        mode: InputMode::Virtual,
        ..Default::default()
    };
    assert_eq!(route_with(0, &plain, 0), Route::Absent);

    // Anchor selection prefers `&IG_00` over `&IG_01` and unindexed `&IG_`.
    assert_eq!(
        pick_standby_ig_anchor(&[(0x20, Some(1)), (0x10, Some(0)), (0x30, None)]),
        Some(0x10)
    );
    assert_eq!(
        pick_standby_ig_anchor(&[(0x30, None), (0x20, Some(2))]),
        Some(0x20)
    );
    assert_eq!(pick_standby_ig_anchor(&[]), None);
}

#[test]
fn wgi_installs_with_a_pad() {
    load("Windows.Gaming.Input.dll");
    wgi::install();
    // Its hooks go in on another thread: up to 1.5 s for both, no longer than needed.
    let until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    while wgi::hooked() < 2 && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    eprintln!("Windows.Gaming.Input: {} hooked", wgi::hooked());
}

#[test]
fn overlay_hotkey_mask_suppresses_claimed_shift_chords_only() {
    let _turn = crate::overlay::test_turn();
    set_overlay_hotkeys(&[0x09, 0x72]); // VK_TAB, VK_F3
    assert!(suppress_key_state_hotkey(0x09, || true));
    assert!(suppress_key_state_hotkey(0x72, || true));
    assert!(
        !suppress_key_state_hotkey(0x09, || false),
        "plain Tab passes"
    );
    assert!(
        !suppress_key_state_hotkey(0x10, || panic!(
            "shift probe must not run for unclaimed key"
        )),
        "Shift itself passes"
    );
    assert!(
        !suppress_key_state_hotkey(0x41, || panic!(
            "shift probe must not run for unclaimed key"
        )),
        "unclaimed Shift+A passes"
    );

    // Raw Input: press with Shift down is dropped, matching release is dropped even if
    // Shift was released first, and a subsequent plain Tab press/release passes.
    assert!(suppress_raw_keyboard_hotkey(0x09, false, || true));
    assert!(suppress_raw_keyboard_hotkey(0x09, true, || panic!(
        "shift probe must not run on key release"
    )));
    assert!(!suppress_raw_keyboard_hotkey(0x09, true, || panic!(
        "shift probe must not run on key release"
    )));
    assert!(!suppress_raw_keyboard_hotkey(0x09, false, || false));
    assert!(!suppress_raw_keyboard_hotkey(0x41, false, || panic!(
        "shift probe must not run for unclaimed key"
    )));

    // Clearing hotkeys restores pass-through immediately without probing Shift.
    set_overlay_hotkeys(&[]);
    assert!(!suppress_key_state_hotkey(0x09, || panic!(
        "shift probe must not run when hotkeys are empty"
    )));
    assert!(!suppress_raw_keyboard_hotkey(0x09, false, || panic!(
        "shift probe must not run when hotkeys are empty"
    )));
}

#[test]
fn note_seat_snap_preserves_standby_flag_for_block_all() {
    let _turn = crate::overlay::test_turn();
    let standby_snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY,
        ..Default::default()
    };
    note_seat_snap(&standby_snap, standby_snap.flags);
    assert_eq!(
        SEAT.flags.load(Ordering::Relaxed),
        peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY
    );

    let active_snap = InputSnapshot {
        mode: InputMode::Virtual,
        flags: 0,
        pad: VirtualPad {
            connected: true,
            xinput_slot: None,
            hid_key: 0,
            ..Default::default()
        },
        ..Default::default()
    };
    note_seat_snap(&active_snap, active_snap.flags);
    assert_eq!(SEAT.flags.load(Ordering::Relaxed), 0);
}

#[test]
fn typed_state_structs_track_and_drain_diagnostics() {
    let _turn = crate::overlay::test_turn();
    let usage = state::InputApiUsage::new();
    assert!(!usage.xinput.load(Ordering::Relaxed));
    assert!(!usage.steam_input.load(Ordering::Relaxed));
    usage.xinput.store(true, Ordering::Relaxed);
    assert!(usage.xinput.load(Ordering::Relaxed));
    assert!(!usage.raw_hid.load(Ordering::Relaxed));

    let xi = state::XInputRuntimeState::new();
    xi.calls.store(10, Ordering::Relaxed);
    xi.ok.store(7, Ordering::Relaxed);
    xi.err.store(1, Ordering::Relaxed);
    xi.active.store(3, Ordering::Relaxed);
    xi.absent.store(2, Ordering::Relaxed);
    xi.standby.store(4, Ordering::Relaxed);
    xi.reentrant.store(1, Ordering::Relaxed);
    xi.absent_by_pad[2].store(5, Ordering::Relaxed);
    let diag = xi.take_diagnostics();
    assert_eq!(
        (
            diag.calls,
            diag.ok,
            diag.err,
            diag.active,
            diag.absent,
            diag.standby,
            diag.reentrant,
            diag.absent_by_pad,
        ),
        (10, 7, 1, 3, 2, 4, 1, [0, 0, 5, 0])
    );
    let after = xi.take_diagnostics();
    assert_eq!(after.calls, 0);
    assert_eq!(after.absent_by_pad, [0, 0, 0, 0]);

    let raw = state::RawCounters::new();
    raw.raw_hid_kept.store(6, Ordering::Relaxed);
    raw.raw_hid_dropped.store(2, Ordering::Relaxed);
    raw.raw_list_probes.store(3, Ordering::Relaxed);
    raw.winmm_probes.store(4, Ordering::Relaxed);
    raw.standby_raw_handle.store(0x1234, Ordering::Relaxed);
    assert_eq!(raw.take_diagnostics(), (6, 2, 3, 4));
    assert_eq!(raw.take_diagnostics(), (0, 0, 0, 0));
    assert_eq!(raw.clear_standby_handle(), 0x1234);
    assert_eq!(raw.clear_standby_handle(), 0);
}

#[test]
fn reset_transient_state_clears_all_overlay_and_session_latches() {
    let _turn = crate::overlay::test_turn();
    let _gi_turn = GAMEINPUT_TESTS.lock();

    // Populate overlay hold/reached counters & edge detectors.
    GLOBALS.overlay_hold.held_xinput.store(3, Ordering::Relaxed);
    GLOBALS.overlay_hold.held_raw.store(4, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .held_raw_keys
        .store(5, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .held_raw_mouse
        .store(6, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_raw_keys
        .store(7, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_raw_mouse
        .store(8, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_keys
        .store(9, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_cursor
        .store(10, Ordering::Relaxed);
    GLOBALS.overlay_hold.key_seen_up[0][0x41].store(true, Ordering::Relaxed);
    GLOBALS
        .overlay_hold
        .reached_cursor_at
        .store(0x0001_0002, Ordering::Relaxed);

    // Populate overlay hotkey config + suppression latches.
    set_overlay_hotkeys(&[0x09]);
    assert!(suppress_raw_keyboard_hotkey(0x09, false, || true));
    assert!(GLOBALS.overlay_hotkeys.suppress_msg(0x0100, 0x09, || true));

    // Populate virtual KBM down/toggle and last cursor state.
    kbm::KBM_STATE.async_down[0x57].store(true, Ordering::Relaxed);
    kbm::KBM_STATE.state_down[0x57].store(true, Ordering::Relaxed);
    kbm::KBM_STATE.toggled[0x57].store(true, Ordering::Relaxed);
    remember_cursor(120, 240);

    // Populate seat transient state.
    SEAT.shm_pad_held.store(true, Ordering::Relaxed);
    SEAT.opening.store(0x1000, Ordering::Relaxed);
    SEAT.opening_first_ms.store(99, Ordering::Relaxed);
    SEAT.opening_reads.store(2, Ordering::Relaxed);

    // Populate XInput fallback/standby latches & Raw standby handle.
    GLOBALS.xinput.use_shm[0].store(true, Ordering::Relaxed);
    GLOBALS.xinput.phys_use_shm[1].store(true, Ordering::Relaxed);
    GLOBALS.xinput.shm_pkt_offset[0].store(42, Ordering::Relaxed);
    GLOBALS.xinput.dead_since_ms[0].store(1234, Ordering::Relaxed);
    GLOBALS.xinput.was_standby.store(true, Ordering::Relaxed);
    GLOBALS.xinput.last_pkt[0].store(77, Ordering::Relaxed);
    GLOBALS
        .xinput
        .rumble_active
        .store(0b0101, Ordering::Relaxed);
    GLOBALS
        .raw_counters
        .standby_raw_handle
        .store(0x5555, Ordering::Relaxed);
    device::set_standby_anchor(Some(device::Hid {
        vid: 0x045e,
        pid: 0x028e,
        key: 0,
        inst: 0x1001,
        controller: true,
    }));

    // Single centralized reset boundary.
    let epoch_before = GLOBALS.session.reset_epoch();
    reset_transient_state();
    assert_eq!(GLOBALS.session.reset_epoch(), epoch_before + 1);

    assert_eq!(GLOBALS.overlay_hold.take_held(), (0, 0, 0, 0));
    assert_eq!(GLOBALS.overlay_hold.take_reached(), (0, 0, 0, 0));
    assert!(!GLOBALS.overlay_hold.key_seen_up[0][0x41].load(Ordering::Relaxed));
    assert_eq!(
        GLOBALS
            .overlay_hold
            .reached_cursor_at
            .load(Ordering::Relaxed),
        u64::MAX
    );

    // Configured hotkeys stay claimed, while key-down suppression latches are cleared.
    assert!(is_overlay_hotkey(0x09));
    assert!(!suppress_raw_keyboard_hotkey(0x09, true, || false));
    assert!(!GLOBALS.overlay_hotkeys.suppress_msg(0x0101, 0x09, || false));
    set_overlay_hotkeys(&[]);

    assert!(!kbm::KBM_STATE.async_down[0x57].load(Ordering::Relaxed));
    assert!(!kbm::KBM_STATE.state_down[0x57].load(Ordering::Relaxed));
    assert!(!kbm::KBM_STATE.toggled[0x57].load(Ordering::Relaxed));
    assert_eq!(kbm::KBM_STATE.last_cursor.load(Ordering::Relaxed), u64::MAX);

    assert!(!SEAT.shm_pad_held.load(Ordering::Relaxed));
    assert_eq!(SEAT.opening.load(Ordering::Relaxed), 0);
    assert_eq!(SEAT.opening_first_ms.load(Ordering::Relaxed), 0);
    assert_eq!(SEAT.opening_reads.load(Ordering::Relaxed), 0);

    assert!(!GLOBALS.xinput.use_shm[0].load(Ordering::Relaxed));
    assert!(!GLOBALS.xinput.phys_use_shm[1].load(Ordering::Relaxed));
    assert_eq!(GLOBALS.xinput.shm_pkt_offset[0].load(Ordering::Relaxed), 0);
    assert_eq!(GLOBALS.xinput.dead_since_ms[0].load(Ordering::Relaxed), 0);
    assert!(!GLOBALS.xinput.was_standby.load(Ordering::Relaxed));
    assert_eq!(GLOBALS.xinput.last_pkt[0].load(Ordering::Relaxed), 0);
    assert_eq!(GLOBALS.xinput.rumble_active.load(Ordering::Relaxed), 0);
    assert_eq!(
        GLOBALS
            .raw_counters
            .standby_raw_handle
            .load(Ordering::Relaxed),
        0
    );
    assert!(device::standby_anchor().is_none());
}

#[test]
fn session_lifecycle_only_resets_transient_state_on_new_generation_or_detach() {
    let lifecycle = SessionLifecycle::new();
    let kbm = kbm::KbmState::new();
    let mut reset = 0u32;
    let mut installed = 0u32;

    assert!(!lifecycle.is_active());
    assert_eq!(lifecycle.shm_generation(), 0);
    assert_eq!(lifecycle.reset_epoch(), 0);

    // Failed attach must not activate, reset, or install.
    assert!(!lifecycle.on_attach(shm::AttachOutcome::Failed, || reset += 1, || installed += 1,));
    assert!(!lifecycle.is_active());
    assert_eq!((reset, installed), (0, 0));

    // Initial attach (0 -> 1) resets transient state once and installs hooks.
    assert!(lifecycle.on_attach(
        shm::AttachOutcome::AttachedNew { generation: 1 },
        || {
            kbm.reset_transient();
            reset += 1;
        },
        || installed += 1,
    ));
    assert!(lifecycle.is_active());
    assert_eq!(lifecycle.shm_generation(), 1);
    assert_eq!(lifecycle.reset_epoch(), 1);
    assert_eq!((reset, installed), (1, 1));

    // Simulate live KBM cursor & held key state during generation 1.
    kbm.async_down[0x57].store(true, Ordering::Relaxed);
    kbm.last_cursor.store(0x00F0_0078, Ordering::Relaxed);

    // Idempotent re-attach of generation 1 (e.g. HostMsg::InputShm matching PEERPARTY_INPUT_SHM
    // or IPC reconnect) must still ensure hooks are installed without wiping live KBM state.
    assert!(!lifecycle.on_attach(
        shm::AttachOutcome::AlreadyAttached { generation: 1 },
        || {
            kbm.reset_transient();
            reset += 1;
        },
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 1);
    assert_eq!(lifecycle.reset_epoch(), 1);
    assert_eq!((reset, installed), (1, 2));
    assert!(kbm.async_down[0x57].load(Ordering::Relaxed));
    assert_eq!(kbm.last_cursor.load(Ordering::Relaxed), 0x00F0_0078);

    // Attaching a genuinely new SHM generation (1 -> 2) deterministically wipes transient state.
    assert!(lifecycle.on_attach(
        shm::AttachOutcome::AttachedNew { generation: 2 },
        || {
            kbm.reset_transient();
            reset += 1;
        },
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 2);
    assert_eq!(lifecycle.reset_epoch(), 2);
    assert_eq!((reset, installed), (2, 3));
    assert!(!kbm.async_down[0x57].load(Ordering::Relaxed));
    assert_eq!(kbm.last_cursor.load(Ordering::Relaxed), u64::MAX);

    // Explicit detach (1 -> 0) resets transient state once; repeated detach is a no-op.
    kbm.async_down[0x41].store(true, Ordering::Relaxed);
    assert!(lifecycle.on_detach(|| {
        kbm.reset_transient();
        reset += 1;
    }));
    assert!(!lifecycle.is_active());
    assert_eq!(lifecycle.shm_generation(), 0);
    assert_eq!(lifecycle.reset_epoch(), 3);
    assert_eq!(reset, 3);
    assert!(!kbm.async_down[0x41].load(Ordering::Relaxed));

    assert!(!lifecycle.on_detach(|| reset += 1));
    assert_eq!(reset, 3);
}

#[test]
fn session_lifecycle_handles_concurrent_already_attached_and_stale_generation() {
    let lifecycle = SessionLifecycle::new();
    let mut reset = 0u32;
    let mut installed = 0u32;

    // Race at startup: an idempotent AlreadyAttached(1) reaching on_attach before
    // AttachedNew(1) must not advance shm_generation and suppress the initial reset.
    assert!(!lifecycle.on_attach(
        shm::AttachOutcome::AlreadyAttached { generation: 1 },
        || reset += 1,
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 0);
    assert_eq!((reset, installed), (0, 1));

    assert!(lifecycle.on_attach(
        shm::AttachOutcome::AttachedNew { generation: 1 },
        || reset += 1,
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 1);
    assert_eq!(lifecycle.reset_epoch(), 1);
    assert_eq!((reset, installed), (1, 2));

    // Out-of-order AttachedNew(3) followed by stale AttachedNew(2) must stay monotonic
    // at generation 3 and must not trigger a stale reset.
    assert!(lifecycle.on_attach(
        shm::AttachOutcome::AttachedNew { generation: 3 },
        || reset += 1,
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 3);
    assert_eq!(lifecycle.reset_epoch(), 2);
    assert_eq!((reset, installed), (2, 3));

    assert!(!lifecycle.on_attach(
        shm::AttachOutcome::AttachedNew { generation: 2 },
        || reset += 1,
        || installed += 1,
    ));
    assert_eq!(lifecycle.shm_generation(), 3);
    assert_eq!(lifecycle.reset_epoch(), 2);
    assert_eq!((reset, installed), (2, 4));
}

#[test]
fn detour_slot_and_slots_unarmed_fallbacks_never_panic() {
    type DummyFn = unsafe extern "system" fn(u32) -> i32;
    unsafe extern "system" fn dummy(_: u32) -> i32 {
        1
    }

    let slot: DetourSlot<DummyFn> = DetourSlot::new();
    assert!(!slot.is_armed());
    assert!(slot.get().is_none());
    assert_eq!(slot.call_or(-7, |_| 1), -7);
    assert_eq!(slot.call_or_default(|_| 42), 0);
    // Null target address is safely rejected by `try_arm_at` without arming.
    assert_eq!(arm_detour(&slot, 0, dummy as DummyFn, "test::null"), 0);
    assert!(!slot.is_armed());

    let slots: Slots<DummyFn, 2> = Slots::new();
    assert!(
        slots
            .hooks
            .iter()
            .all(|h| !h.is_armed() && h.get().is_none())
    );
}

#[cfg(debug_assertions)]
#[test]
fn lock_state_tracks_video_input_level_and_releases_on_drop() {
    let m = Mutex::new("input.test.m", 123u32);
    assert!(!crate::sys::lock_order::is_held(LockLevel::Input));
    {
        let mut g = lock_state(&m, "test::state");
        assert!(crate::sys::lock_order::is_held(LockLevel::Input));
        *g = 456;
    }
    assert!(!crate::sys::lock_order::is_held(LockLevel::Input));
    assert_eq!(*m.lock(), 456);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "lock reentrancy")]
fn lock_state_rejects_same_level_reentrancy() {
    let a = Mutex::new("input.test.a", 1u32);
    let b = Mutex::new("input.test.b", 2u32);
    let _ga = lock_state(&a, "test::outer");
    let _gb = lock_state(&b, "test::inner");
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "callout under lock")]
fn lock_state_rejects_callout_under_lock() {
    let m = Mutex::new("input.test.m", 1u32);
    let _g = lock_state(&m, "test::held");
    crate::sys::lock_order::assert_no_locks_held("test::callout");
}

#[cfg(windows)]
#[test]
fn last_error_guard_preserves_thread_last_error() {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};

    unsafe { SetLastError(0x1337) };
    {
        let guard = crate::sys::win::LastErrorGuard::new();
        assert_eq!(guard.saved(), 0x1337);
        unsafe { SetLastError(0xBEEF) };
    }
    assert_eq!(unsafe { GetLastError() }, 0x1337);
}

#[test]
fn blocked_raw_mouse_data_zeroes_payload_instead_of_returning_error() {
    let len = RAW_HEADER + RAWMOUSE_SIZE;
    let mut mouse = vec![0u8; len];
    mouse[0..4].copy_from_slice(&RIM_TYPEMOUSE.to_le_bytes());
    let m = RAW_HEADER;
    mouse[m..m + 2].copy_from_slice(&MOUSE_MOVE_ABSOLUTE.to_le_bytes());
    mouse[m + 4..m + 6].copy_from_slice(&0x0001u16.to_le_bytes());
    mouse[m + 6..m + 8].copy_from_slice(&120u16.to_le_bytes());
    mouse[m + 8..m + 12].copy_from_slice(&0xFFFFu32.to_le_bytes());
    mouse[m + 12..m + 16].copy_from_slice(&42i32.to_le_bytes());
    mouse[m + 16..m + 20].copy_from_slice(&(-17i32).to_le_bytes());
    mouse[m + 20..m + 24].copy_from_slice(&0xCAFEu32.to_le_bytes());

    // Kept mouse report is returned unchanged.
    let mut kept_mouse = mouse.clone();
    assert_eq!(
        finalize_raw_input_data(&mut kept_mouse, RAW_HEADER, len as u32, true),
        len as u32
    );
    assert_eq!(kept_mouse, mouse);

    // Blocked mouse report zeroes RAWMOUSE and returns rc instead of u32::MAX.
    let rc = finalize_raw_input_data(&mut mouse, RAW_HEADER, len as u32, false);
    assert_eq!(rc, len as u32);
    assert_eq!(&mouse[m..m + RAWMOUSE_SIZE], &[0u8; RAWMOUSE_SIZE]);

    // Truncated blocked mouse report still returns u32::MAX safely.
    let mut short_mouse = vec![0u8; RAW_HEADER + 8];
    short_mouse[0..4].copy_from_slice(&RIM_TYPEMOUSE.to_le_bytes());
    assert_eq!(
        finalize_raw_input_data(&mut short_mouse, RAW_HEADER, (RAW_HEADER + 8) as u32, false),
        u32::MAX
    );

    // Blocked keyboard and HID reports still return u32::MAX.
    for kind in [RIM_TYPEKEYBOARD, RIM_TYPEHID] {
        let mut other = vec![0x5Au8; len];
        other[0..4].copy_from_slice(&kind.to_le_bytes());
        assert_eq!(
            finalize_raw_input_data(&mut other, RAW_HEADER, len as u32, false),
            u32::MAX
        );
    }
}

#[test]
fn block_all_packet_number_bumps_once_and_avoids_return_collision() {
    use std::sync::atomic::AtomicU8;

    let last_pkt = AtomicU32::new(41);
    let bump = AtomicU8::new(0);
    let offset = AtomicU32::new(0);

    // First blocked poll advances dwPacketNumber so packet-gated games read rest state.
    let rest_pkt = block_all_packet_number(&last_pkt, &bump, None);
    assert_eq!(rest_pkt, 42);
    // Subsequent blocked polls keep the latched packet number stable.
    assert_eq!(block_all_packet_number(&last_pkt, &bump, None), 42);

    // Leaving BlockAll advances the port offset past the bumped rest packet so neither
    // a held button (raw=41) nor the very next press (raw=42) collides with rest_pkt (42).
    leave_block_all(&bump, &offset);
    assert_eq!(offset.load(Ordering::Relaxed), 2);
    assert_ne!(41u32.wrapping_add(offset.load(Ordering::Relaxed)), rest_pkt);
    assert_ne!(42u32.wrapping_add(offset.load(Ordering::Relaxed)), rest_pkt);
    // Repeated leave_block_all while inactive is a no-op.
    leave_block_all(&bump, &offset);
    assert_eq!(offset.load(Ordering::Relaxed), 2);

    // u32::MAX wraparound skips 0 (rest_pkt == 1) and leaves an offset of +3 so
    // raw=u32::MAX -> 2 and raw=0 -> 3 both stay distinct from rest_pkt (1).
    let wrap_pkt = AtomicU32::new(u32::MAX);
    let wrap_bump = AtomicU8::new(0);
    let wrap_offset = AtomicU32::new(0);
    assert_eq!(block_all_packet_number(&wrap_pkt, &wrap_bump, None), 1);
    leave_block_all(&wrap_bump, &wrap_offset);
    assert_eq!(wrap_offset.load(Ordering::Relaxed), 3);
    assert_eq!(
        u32::MAX.wrapping_add(wrap_offset.load(Ordering::Relaxed)),
        2
    );
    assert_eq!(0u32.wrapping_add(wrap_offset.load(Ordering::Relaxed)), 3);

    // Cold PassThrough entry (last_pkt == 0) uses the real pad's current packet number.
    let cold_pkt = AtomicU32::new(0);
    let cold_bump = AtomicU8::new(0);
    let cold_offset = AtomicU32::new(0);
    assert_eq!(block_all_packet_number(&cold_pkt, &cold_bump, Some(7)), 8);
    assert_eq!(block_all_packet_number(&cold_pkt, &cold_bump, Some(7)), 8);
    leave_block_all(&cold_bump, &cold_offset);
    assert_eq!(8u32.wrapping_add(cold_offset.load(Ordering::Relaxed)), 10);
}

#[test]
fn xinput_unowned_rumble_mask_tracks_seat_swaps_and_disconnects() {
    use xinput::{owned_xinput_mask, unowned_rumble_mask};

    let pad = |slot: Option<u8>, connected: bool| VirtualPad {
        connected,
        xinput_slot: slot,
        ..Default::default()
    };

    // Single pad on slot 1: only slot 1 is owned.
    let mut snap = InputSnapshot {
        pad: pad(Some(1), true),
        ..Default::default()
    };
    let owned = owned_xinput_mask(Some(&snap));
    assert_eq!(owned, 0b0010);
    // Active rumble on slot 1 stays untouched; active rumble on old slot 0 is stopped.
    assert_eq!(unowned_rumble_mask(0b0010, owned), 0);
    assert_eq!(unowned_rumble_mask(0b0011, owned), 0b0001);

    // Seat swap from slot 1 to slot 2: old slot 1 must be stopped.
    snap.pad = pad(Some(2), true);
    let swapped = owned_xinput_mask(Some(&snap));
    assert_eq!(swapped, 0b0100);
    assert_eq!(unowned_rumble_mask(0b0010, swapped), 0b0010);

    // Unseat / disconnect (Standby or KBM): every active physical slot is stopped.
    snap.pad = pad(Some(2), false);
    assert_eq!(owned_xinput_mask(Some(&snap)), 0);
    assert_eq!(unowned_rumble_mask(0b0101, 0), 0b0101);
    assert_eq!(owned_xinput_mask(None), 0);

    // Multi-pad: ports 0 and 1 on slots 0 and 3; removing port 1 stops only slot 3.
    let mut multi = InputSnapshot {
        pad_count: 2,
        ..Default::default()
    };
    multi.pads[0] = pad(Some(0), true);
    multi.pads[1] = pad(Some(3), true);
    assert_eq!(owned_xinput_mask(Some(&multi)), 0b1001);
    multi.pads[1] = pad(Some(3), false);
    assert_eq!(
        unowned_rumble_mask(0b1001, owned_xinput_mask(Some(&multi))),
        0b1000
    );

    // Multi-pad beyond 4 ports: an XInput slot on port >= 4 still counts as owned.
    let mut five = InputSnapshot {
        pad_count: 5,
        ..Default::default()
    };
    five.pads[0] = pad(None, true);
    five.pads[4] = pad(Some(2), true);
    assert_eq!(owned_xinput_mask(Some(&five)), 0b0100);
    assert_eq!(
        unowned_rumble_mask(0b0100, owned_xinput_mask(Some(&five))),
        0
    );

    // Out-of-range upper bits in active_mask are masked to slots 0..4.
    assert_eq!(unowned_rumble_mask(0xFF, 0b0011), 0b1100);
}
