use super::*;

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
    // SAFETY: `at <= buf.len()` and `room == buf.len() - at`, so `buf.as_mut_ptr().add(at)`
    // points to `room` writable bytes containing `reports.len()` packed reports.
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
fn keep_raw_batch_report_fetches_full_policy_lazily_for_hid_only() {
    let mut fetches = 0usize;
    let mut hid_pol = None;
    let mut kb = [0u8; RAW_HEADER + 8];
    if let Some(d) = kb.get_mut(..4) {
        d.copy_from_slice(&RIM_TYPEKEYBOARD.to_le_bytes());
    }
    let _ = super::super::raw::keep_raw_batch_report(
        &mut kb,
        RAW_HEADER,
        &kbm::KbmPolicy::PassThrough,
        &mut hid_pol,
        || {
            fetches += 1;
            Policy::PassThrough
        },
    );
    let mut mouse = [0u8; RAW_HEADER + 20];
    if let Some(d) = mouse.get_mut(..4) {
        d.copy_from_slice(&RIM_TYPEMOUSE.to_le_bytes());
    }
    let _ = super::super::raw::keep_raw_batch_report(
        &mut mouse,
        RAW_HEADER,
        &kbm::KbmPolicy::PassThrough,
        &mut hid_pol,
        || {
            fetches += 1;
            Policy::PassThrough
        },
    );
    assert_eq!(fetches, 0);

    let mut hid = [0u8; RAW_HEADER + 8];
    if let Some(d) = hid.get_mut(..4) {
        d.copy_from_slice(&RIM_TYPEHID.to_le_bytes());
    }
    let _ = super::super::raw::keep_raw_batch_report(
        &mut hid,
        RAW_HEADER,
        &kbm::KbmPolicy::PassThrough,
        &mut hid_pol,
        || {
            fetches += 1;
            Policy::PassThrough
        },
    );
    let _ = super::super::raw::keep_raw_batch_report(
        &mut hid,
        RAW_HEADER,
        &kbm::KbmPolicy::PassThrough,
        &mut hid_pol,
        || {
            fetches += 1;
            Policy::PassThrough
        },
    );
    assert_eq!(fetches, 1);
}
