use super::kbm::*;
use super::raw::*;
use super::seat::*;
use super::xinput::*;
use super::*;
use peerparty_protocol::input_shm::{VirtualKeyboard, VirtualMouse};

mod raw;
mod session;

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
    // SAFETY: `wide` is a NUL-terminated UTF-16 DLL name.
    unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(wide.as_ptr()) };
}

pub(super) static GAMEINPUT_TESTS: Mutex<()> = Mutex::new("input.test.gameinput", ());

/// Puts the test policy back when a test ends, failed assertion or not.
struct PolicyReset;
impl Drop for PolicyReset {
    fn drop(&mut self) {
        *test_policy().lock() = None;
    }
}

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

        // Non-zero upper bytes in WPARAM must not be mistaken for RIM_INPUTSINK (1).
        r[off] = 1;
        r[header - 1] = 0x80;
        assert!(
            !spoof_raw_foreground(&mut r, header),
            "upper non-zero byte ignored for {header}-byte header"
        );
        assert_eq!(r[off], 1, "original byte preserved when not RIM_INPUTSINK");
        assert_eq!(r[header - 1], 0x80);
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
        // SAFETY: `at <= buf.len()` and `room == buf.len() - at`, so the pointer covers `room`
        // writable bytes containing 3 packed reports.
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
    // SAFETY: `XInputSetState` in `xinput1_4.dll` matches the `SetState` system ABI signature.
    let set: SetState =
        unsafe { std::mem::transmute(proc_addr(m, c"XInputSetState".as_ptr().cast()).unwrap()) };
    let mut v = [0u8; 4];
    *test_policy().lock() = Some(Policy::Virtual(snap(true, None)));
    // SAFETY: `v` is a valid 4-byte `XINPUT_VIBRATION` buffer.
    let virtual_rc = unsafe { set(0, v.as_mut_ptr()) };
    // SAFETY: `v` is a valid 4-byte `XINPUT_VIBRATION` buffer.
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
        // SAFETY: `XInputGetState` exports in both DLLs match the `GetState` system ABI signature.
        let get13: GetState = unsafe { std::mem::transmute(a13) };
        // SAFETY: `XInputGetState` in `xinput1_4.dll` matches the `GetState` system ABI signature.
        let get14: GetState = unsafe {
            std::mem::transmute(proc_addr(m, c"XInputGetState".as_ptr().cast()).unwrap())
        };
        for slot in 0..4u32 {
            let mut direct = [0u8; 16];
            let expected = {
                let _g = XInputCall::enter();
                // SAFETY: `direct` is a valid 16-byte writable `XINPUT_STATE` buffer.
                unsafe { get14(slot, direct.as_mut_ptr()) }
            };
            *test_policy().lock() = Some(Policy::Virtual(snap(true, Some(slot as u8))));
            let mut routed = [0u8; 16];
            // SAFETY: `routed` is a valid 16-byte writable `XINPUT_STATE` buffer.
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
    assert_eq!(
        kbm::virtual_kbm_key_state(0x57, &snap.keyboard, &snap.mouse),
        i16::MIN
    );
    assert_eq!(
        kbm::virtual_kbm_key_state(0x41, &snap.keyboard, &snap.mouse),
        0
    );
    assert_eq!(
        kbm::virtual_kbm_key_state(0x01, &snap.keyboard, &snap.mouse),
        i16::MIN
    );
    assert_eq!(
        kbm::virtual_kbm_key_state(0x02, &snap.keyboard, &snap.mouse),
        0
    );
    assert_eq!(
        kbm::virtual_kbm_key_state(0x06, &snap.keyboard, &snap.mouse),
        i16::MIN
    );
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
    // SAFETY: `GameInputCreate` returns an `IGameInput*` COM object via its out-param.
    let create: unsafe extern "system" fn(*mut usize) -> i32 =
        unsafe { std::mem::transmute(proc_addr(m, c"GameInputCreate".as_ptr().cast()).unwrap()) };
    let mut gi = 0usize;
    // SAFETY: `gi` is a valid writable out-pointer.
    let hr = unsafe { create(&mut gi) };
    // Some Windows Server SysWOW64 `GameInput.dll` stubs return `E_NOTIMPL` (0x80004001)
    // with no `GameInputInitialize`, so no `IGameInput` vtable exists to hook.
    const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
    if hr == E_NOTIMPL
        && proc_addr(m, c"GameInputInitialize".as_ptr().cast()).is_none()
        && gameinput::reads_hooked() == 0
    {
        eprintln!("GameInput: GameInputCreate returned E_NOTIMPL (stub DLL); skipping");
        return;
    }
    assert!(
        gameinput::reads_hooked() >= 2,
        "every version's reads hooked"
    );
    assert!(hr >= 0 && gi != 0, "GameInputCreate failed: {hr:#x}");
    // SAFETY: `GameInputCreate` succeeded, so `gi` points to a valid COM object with a vtable.
    let vt = unsafe { *(gi as *const *const usize) };
    // SAFETY: slots 4 and 5 of `IGameInput`'s vtable are `GetCurrentReading` and `GetNextReading`.
    let current: unsafe extern "system" fn(usize, u32, usize, *mut usize) -> i32 =
        unsafe { std::mem::transmute(*vt.add(4)) };
    // SAFETY: slot 5 of `IGameInput`'s vtable is `GetNextReading`.
    let next: unsafe extern "system" fn(usize, usize, u32, usize, *mut usize) -> i32 =
        unsafe { std::mem::transmute(*vt.add(5)) };
    crate::overlay::set_visible_for_test(true);
    let kind = 0;
    let (mut a, mut b, mut c) = (0usize, 0usize, 1usize);
    // SAFETY: `gi` is a live `IGameInput` instance and `a`, `b`, `c` are valid out-pointers.
    let ha = unsafe { current(gi, kind, 0, &mut a) };
    // SAFETY: `gi` is a live `IGameInput` instance and `b` is a valid out-pointer.
    let hb = unsafe { current(gi, kind, 0, &mut b) };
    // SAFETY: `gi` is a live `IGameInput` instance and `c` is a valid out-pointer.
    let hc = unsafe { next(gi, a, kind, 0, &mut c) };
    crate::overlay::set_visible_for_test(false);
    gameinput::hidden();
    eprintln!("GameInput: current {ha:#x} {hb:#x}, next {hc:#x}");
    if ha >= 0 {
        assert_eq!(a, b, "the same reading while the overlay shows");
        assert_eq!(c, 0);
    }
}
