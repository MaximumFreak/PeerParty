use super::*;

const TEST_MSG: u32 = 0x0400 + 0x2d1;

thread_local! {
    /// What the test class's procedure calls on (0: Windows' default), and how often
    /// it and the subclass procedure saw `TEST_MSG`.
    static CLASS_PREV: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    static CLASS_SEEN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static SUB_PREV: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    static SUB_SEEN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn call_on(prev: isize, h: HWND, m: u32, w: usize, l: isize) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CallWindowProcW, DefWindowProcW, WNDPROC};
    if prev == 0 {
        // SAFETY: Forwards message to `DefWindowProcW` when no previous procedure is set.
        return unsafe { DefWindowProcW(h, m, w, l) };
    }
    // SAFETY: `prev` is a test `WNDPROC` saved by the test harness.
    unsafe { CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(prev), h, m, w, l) }
}

// A class procedure that subclasses the way SDL2 does: what it found in the window
// after creating it, if not itself, is called after it for every message.
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn class_proc(h: HWND, m: u32, w: usize, l: isize) -> isize {
        if m == TEST_MSG {
            CLASS_SEEN.with(|c| c.set(c.get() + 1));
        }
        call_on(CLASS_PREV.with(|c| c.get()), h, m, w, l)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn sub_proc(h: HWND, m: u32, w: usize, l: isize) -> isize {
        if m == TEST_MSG {
            SUB_SEEN.with(|c| c.set(c.get() + 1));
        }
        call_on(SUB_PREV.with(|c| c.get()), h, m, w, l)
    }
}

fn class_window() -> HWND {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, RegisterClassW, WNDCLASSW};
    static CLASS: Once = Once::new();
    let name = wide("PeerPartyTestChain");
    CLASS.call_once(|| {
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(class_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            // SAFETY: NULL returns the current module handle.
            hInstance: unsafe {
                windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null())
            },
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: name.as_ptr(),
        };
        // SAFETY: `wc` is fully initialized with a NUL-terminated static class name.
        assert_ne!(unsafe { RegisterClassW(&wc) }, 0);
    });
    CLASS_PREV.with(|c| c.set(0));
    CLASS_SEEN.with(|c| c.set(0));
    SUB_PREV.with(|c| c.set(0));
    SUB_SEEN.with(|c| c.set(0));
    // SAFETY: Creates a hidden test window using the registered `PeerPartyTestChain` class.
    let h = unsafe {
        CreateWindowExW(
            0,
            name.as_ptr(),
            name.as_ptr(),
            WS_POPUP,
            0,
            0,
            64,
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!h.is_null());
    h
}

fn send_test(h: HWND) {
    // SAFETY: Sends the test-only scalar message to the test window `h`.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(h, TEST_MSG, 7, 9) };
}

/// A window wrapped behind another is posted the focus gain, in the order the session
/// posts it; the window in front isn't.
#[test]
fn a_window_wrapped_behind_another_is_told_it_is_active() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW};
    let h = class_window();
    let mut posted = Vec::new();
    let drain = |posted: &mut Vec<(u32, usize)>| {
        // SAFETY: `MSG` is all-scalar POD so zero-initialization is valid.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: Pumps queued messages for the live test window `h`.
        while unsafe { PeekMessageW(&mut msg, h, 0, 0, PM_REMOVE) } != 0 {
            if matches!(
                msg.message,
                WM_ACTIVATEAPP | WM_NCACTIVATE | WM_ACTIVATE | WM_SETFOCUS
            ) {
                posted.push((msg.message, msg.wParam));
            }
        }
    };
    drain(&mut posted);
    posted.clear();
    assert_eq!(
        post_active_unless_front(h as usize, h as usize),
        None,
        "the window in front has the focus already"
    );
    drain(&mut posted);
    assert!(posted.is_empty());
    assert_eq!(post_active_unless_front(h as usize, 0), Some(true));
    drain(&mut posted);
    assert_eq!(
        posted,
        [
            (WM_ACTIVATEAPP, 1),
            (WM_NCACTIVATE, 1),
            (WM_ACTIVATE, 1),
            (WM_SETFOCUS, 0),
        ]
    );
    // SAFETY: Destroys the test window created by `class_window`.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
}

/// A window wrapped before it's shown isn't posted the focus gain then (its engine may
/// still be setting up, pumping messages while hidden): it's posted it once, as it's
/// shown.
#[test]
fn a_window_wrapped_while_hidden_is_told_it_is_active_once_shown() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, ShowWindow,
    };
    let h = class_window();
    // A shown window's paint comes back until it's handled, so the rest is dispatched.
    let drain = |posted: &mut Vec<(u32, usize)>| {
        // SAFETY: `MSG` is all-scalar POD so zero-initialization is valid.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        for _ in 0..1000 {
            // SAFETY: Pumps queued messages for the live test window `h`.
            if unsafe { PeekMessageW(&mut msg, h, 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            if matches!(
                msg.message,
                WM_ACTIVATEAPP | WM_NCACTIVATE | WM_ACTIVATE | WM_SETFOCUS
            ) {
                posted.push((msg.message, msg.wParam));
            } else {
                // SAFETY: Dispatches the message dequeued from this thread's queue.
                unsafe { DispatchMessageW(&msg) };
            }
        }
    };
    let mut posted = Vec::new();
    drain(&mut posted);
    posted.clear();
    // SAFETY: `IsWindowVisible` accepts any `HWND` handle safely.
    assert_eq!(unsafe { IsWindowVisible(h) }, 0, "made hidden");
    keep_focus(h as usize);
    // What wrapping does with the focus kept (not on in tests).
    tell_active_now_or_once_shown(h as usize);
    send_test(h);
    drain(&mut posted);
    assert!(posted.is_empty(), "nothing while it's hidden: {posted:?}");
    // SAFETY: Shows the test window without activating it.
    unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
    send_test(h);
    drain(&mut posted);
    assert_eq!(
        posted,
        [
            (WM_ACTIVATEAPP, 1),
            (WM_NCACTIVATE, 1),
            (WM_ACTIVATE, 1),
            (WM_SETFOCUS, 0),
        ],
        "once, as it's shown"
    );
    posted.clear();
    send_test(h);
    drain(&mut posted);
    assert!(posted.is_empty(), "only once");
    assert!(
        !owe_active_until_shown(h as usize),
        "a shown window is told at once"
    );
    // SAFETY: Destroys the test window created by `class_window`.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
}

/// The game reading its wrapped window's procedure gets its own class procedure, so a
/// class procedure that subclasses whatever isn't itself leaves it be, and each
/// message reaches it once.
#[test]
fn a_wrapped_window_shows_the_game_its_own_procedure() {
    let h = class_window();
    keep_focus(h as usize);
    // SAFETY: `h` is a live Unicode window owned by this test thread.
    assert_eq!(unsafe { real_proc(h, true) }, wrapper());
    let seen = proc_seen_by_game(h as isize, true).unwrap();
    assert_eq!(seen, class_proc as Proc as usize as isize);
    send_test(h);
    assert_eq!(CLASS_SEEN.with(|c| c.get()), 1);
    // SAFETY: Destroys the test window created by `class_window`.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
    assert!(!is_wrapped_for_test(h as usize));
}

/// A procedure the game sets on its wrapped window goes behind the wrapper, and the one
/// it's told it replaced is the one it read: every procedure sees each message once.
#[test]
fn a_procedure_the_game_sets_goes_behind_the_wrapper() {
    let h = class_window();
    keep_focus(h as usize);
    let prev = proc_set_by_game(h as isize, true, sub_proc as Proc as usize as isize).unwrap();
    assert_eq!(prev, class_proc as Proc as usize as isize);
    SUB_PREV.with(|c| c.set(prev));
    assert_eq!(
        // SAFETY: `h` is a live Unicode window owned by this test thread.
        unsafe { real_proc(h, true) },
        wrapper(),
        "the wrapper stays in front"
    );
    assert_eq!(
        proc_seen_by_game(h as isize, true),
        Some(sub_proc as Proc as usize as isize)
    );
    send_test(h);
    assert_eq!(
        (SUB_SEEN.with(|c| c.get()), CLASS_SEEN.with(|c| c.get())),
        (1, 1)
    );
    // SAFETY: Destroys the test window created by `class_window`.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
}

/// A class procedure that took the wrapper as its previous one past the hooks hands
/// every message back to it: the wrapper answers with Windows' default instead of
/// going round until the stack runs out.
#[test]
fn a_procedure_handing_messages_back_to_the_wrapper_does_not_loop() {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW;
    let h = class_window();
    keep_focus(h as usize);
    // What a class procedure that subclasses finds and does, with no hooks in this
    // test process.
    // SAFETY: `h` is a live Unicode window owned by this test thread.
    let found = unsafe { real_proc(h, true) };
    assert_eq!(found, wrapper());
    CLASS_PREV.with(|c| c.set(found));
    // SAFETY: `class_proc` is a valid Unicode `WNDPROC` matching `h`'s ABI.
    unsafe { SetWindowLongPtrW(h, GWLP_WNDPROC, class_proc as Proc as usize as _) };
    send_test(h);
    assert_eq!(
        CLASS_SEEN.with(|c| c.get()),
        2,
        "once from Windows, once from the wrapper"
    );
    // SAFETY: Destroys the test window created by `class_window`.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
}

/// Reading or setting a wrapped window's procedure through the other character set's
/// calls lets Windows handle its conversion handle while keeping the focus wrapper in
/// the chain (so DirectInput reading `GWLP_WNDPROC` via W on an ANSI window doesn't
/// strip focus suppression).
#[test]
fn the_other_character_set_keeps_the_wrapper_in_place() {
    let h = class_window();
    keep_focus(h as usize);
    assert_eq!(proc_seen_by_game(h as isize, false), None);
    assert!(is_wrapped_for_test(h as usize));
    // SAFETY: `h` is a live Unicode window owned by this test thread.
    assert_eq!(unsafe { real_proc(h, true) }, wrapper());
    send_test(h);
    assert_eq!(CLASS_SEEN.with(|c| c.get()), 1);
    // SAFETY: Destroys the test window created by `class_window`.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
    assert!(!is_wrapped_for_test(h as usize));
}

#[test]
fn raw_input_devices_get_inputsink() {
    let mut kb = RawInputDevice {
        usage_page: 1,
        usage: 6,
        flags: 0,
        hwnd_target: 0x100,
    };
    assert!(upgrade_raw_input_device(&mut kb, 0x200));
    assert_eq!(kb.flags, RIDEV_INPUTSINK);
    assert_eq!(kb.hwnd_target, 0x100);
    // Null target adopts fallback HWND so RIDEV_INPUTSINK is valid.
    let mut ms = RawInputDevice {
        usage_page: 1,
        usage: 2,
        flags: 0,
        hwnd_target: 0,
    };
    assert!(upgrade_raw_input_device(&mut ms, 0x200));
    assert_eq!((ms.flags, ms.hwnd_target), (RIDEV_INPUTSINK, 0x200));
    // Controllers too: a background pane's copy reads its own.
    for usage in [4, 5, 8] {
        let mut pad = RawInputDevice {
            usage_page: 1,
            usage,
            flags: 0,
            hwnd_target: 0x100,
        };
        assert!(upgrade_raw_input_device(&mut pad, 0x200), "usage {usage}");
        assert_eq!(pad.flags, RIDEV_INPUTSINK);
    }
    // INPUTSINK can't go beside CAPTUREMOUSE or EXINPUTSINK: those go.
    let mut cap = RawInputDevice {
        usage_page: 1,
        usage: 2,
        flags: RIDEV_CAPTUREMOUSE | 0x30,
        hwnd_target: 0x100,
    };
    assert!(upgrade_raw_input_device(&mut cap, 0x200));
    assert_eq!(cap.flags, RIDEV_INPUTSINK | 0x30);
    let mut ex = RawInputDevice {
        usage_page: 1,
        usage: 6,
        flags: RIDEV_EXINPUTSINK,
        hwnd_target: 0x100,
    };
    assert!(upgrade_raw_input_device(&mut ex, 0x200));
    assert_eq!(ex.flags, RIDEV_INPUTSINK);
    // Removals and other devices are left alone.
    let mut rem = RawInputDevice {
        usage_page: 1,
        usage: 6,
        flags: RIDEV_REMOVE,
        hwnd_target: 0,
    };
    assert!(!upgrade_raw_input_device(&mut rem, 0x200));
    let mut consumer = RawInputDevice {
        usage_page: 0x0C,
        usage: 1,
        flags: 0,
        hwnd_target: 0x100,
    };
    assert!(!upgrade_raw_input_device(&mut consumer, 0x200));
}

#[test]
fn forwarded_key_mark_is_stripped_for_game_wndproc() {
    let base = 0x001E_0001_isize;
    let marked = base | peerparty_protocol::session::FORWARDED_KEY;
    assert_eq!(clean_forwarded_key_lparam(WM_KEYDOWN, marked, true), base);
    assert_eq!(clean_forwarded_key_lparam(WM_KEYUP, marked, true), base);
    assert_eq!(
        clean_forwarded_key_lparam(WM_SYSKEYDOWN, marked, true),
        base
    );
    assert_eq!(clean_forwarded_key_lparam(WM_SYSKEYUP, marked, true), base);
    // Untouched when not spoofing or on non-key messages (e.g. WM_CHAR).
    assert_eq!(
        clean_forwarded_key_lparam(WM_KEYDOWN, marked, false),
        marked
    );
    assert_eq!(clean_forwarded_key_lparam(0x0102, marked, true), marked);
}

#[test]
fn wm_input_inputsink_is_rewritten_to_foreground_when_spoofing() {
    assert_eq!(
        spoof_raw_input_wparam(WM_INPUT, RIM_INPUTSINK, true),
        RIM_INPUT
    );
    assert_eq!(spoof_raw_input_wparam(WM_INPUT, RIM_INPUT, true), RIM_INPUT);
    assert_eq!(
        spoof_raw_input_wparam(WM_INPUT, 0x0300 | RIM_INPUTSINK, true),
        0x0300 | RIM_INPUT
    );
    assert_eq!(
        spoof_raw_input_wparam(WM_INPUT, RIM_INPUTSINK, false),
        RIM_INPUTSINK
    );
    assert_eq!(
        spoof_raw_input_wparam(WM_KEYDOWN, RIM_INPUTSINK, true),
        RIM_INPUTSINK
    );
}

#[test]
fn forwarded_win_input_helpers_pack_mouse_and_key_messages() {
    use peerparty_protocol::input_shm::{
        MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2,
    };
    assert_eq!(mk_wparam(0), 0);
    assert_eq!(
        mk_wparam(MOUSE_LEFT | MOUSE_RIGHT | MOUSE_MIDDLE | MOUSE_X1 | MOUSE_X2),
        0x0073
    );
    assert_eq!(point_lparam(320, 400), ((320u32) | (400u32 << 16)) as isize);
    assert_eq!(
        point_lparam(-5, -10),
        (((-5i16 as u16) as u32) | (((-10i16 as u16) as u32) << 16)) as isize
    );
    assert_eq!(mouse_button_msg(MOUSE_LEFT, true), Some((0x0201, 0)));
    assert_eq!(mouse_button_msg(MOUSE_LEFT, false), Some((0x0202, 0)));
    assert_eq!(mouse_button_msg(MOUSE_RIGHT, true), Some((0x0204, 0)));
    assert_eq!(mouse_button_msg(MOUSE_X1, true), Some((0x020B, 1 << 16)));
    assert_eq!(mouse_button_msg(MOUSE_X2, false), Some((0x020C, 2 << 16)));
    assert_eq!(mouse_button_msg(0, true), None);

    // Key down/up lparam must not set FORWARDED_KEY so TranslateMessage still emits WM_CHAR.
    assert_eq!(key_wparam(0xA0), 0x10);
    assert_eq!(key_wparam(0xA3), 0x11);
    assert_eq!(key_wparam(0xA5), 0x12);
    assert_eq!(key_wparam(0x41), 0x41);
    let down = key_lparam(0x41, 0x1E, true);
    assert_eq!(down & peerparty_protocol::session::FORWARDED_KEY, 0);
    assert_eq!((down >> 16) & 0xff, 0x1E);
    let up = key_lparam(0x41, 0x1E, false);
    assert_ne!(up & (1isize << 30), 0);
    assert_ne!(up & (1isize << 31), 0);
    // Extended navigation key (Left Arrow = 0x25) sets bit 24.
    assert_ne!(key_lparam(0x25, 0x4B, true) & (1isize << 24), 0);
}

#[test]
fn raw_input_count_query_accepts_win32_insufficient_buffer() {
    // Windows returns (UINT)-1 with ERROR_INSUFFICIENT_BUFFER (122) and writes count > 0.
    assert!(raw_input_count_ok(u32::MAX, 3, 122));
    // Non-u32::MAX with count > 0 is also accepted.
    assert!(raw_input_count_ok(0, 2, 0));
    // Zero devices or real errors are rejected.
    assert!(!raw_input_count_ok(0, 0, 0));
    assert!(!raw_input_count_ok(u32::MAX, 0, 122));
    assert!(!raw_input_count_ok(u32::MAX, 3, 87));
}

#[test]
fn forwarded_input_clamps_out_of_range_i16_values() {
    assert_eq!(clamp_i16(120), 120);
    assert_eq!(clamp_i16(-120), -120);
    assert_eq!(clamp_i16(i32::MAX), i16::MAX);
    assert_eq!(clamp_i16(i32::MIN), i16::MIN);
    let lp = point_lparam(50_000, -50_000);
    assert_eq!(lp as u16 as i16, i16::MAX);
    assert_eq!((lp >> 16) as u16 as i16, i16::MIN);
}

#[test]
fn finish_wrap_old_preserves_concurrent_wndproc_update() {
    let wrap: isize = 0x7000;
    let p1: isize = 0x1000;
    let p2: isize = 0x2000;
    let mut wrapped = vec![focus::Wrapped {
        hwnd: 0x42,
        old: p1 as usize,
        unicode: true,
        owed_active: false,
    }];

    // Pre-install race: another thread changed WndProc from p1 -> p2 before set_real_proc,
    // so Windows returns was = p2 while wrapped.old is still p1.
    assert!(focus::finish_wrap_old(&mut wrapped, 0x42, p1, p2, wrap));
    assert_eq!(wrapped[0].old, p2 as usize);

    // Post-install race: proc_set_by_game already updated wrapped.old from p1 -> p2 after
    // set_real_proc installed wrap (returning was = p1); finish_wrap_old must not clobber p2.
    assert!(focus::finish_wrap_old(&mut wrapped, 0x42, p1, p1, wrap));
    assert_eq!(wrapped[0].old, p2 as usize);

    // Failure or self-wrap removes the entry cleanly.
    assert!(!focus::finish_wrap_old(&mut wrapped, 0x42, p2, 0, wrap));
    assert!(wrapped.is_empty());
}

#[test]
fn synth_setcursor_skips_unchanged_mousemove_and_suppressed_cursor() {
    let hwnd = 0x1234usize;
    let lp1 = 0x0010_0020isize;
    let lp2 = 0x0011_0020isize;
    assert!(focus::should_synth_setcursor(
        WM_MOUSEMOVE,
        hwnd,
        lp1,
        false,
        None
    ));
    assert!(!focus::should_synth_setcursor(
        WM_MOUSEMOVE,
        hwnd,
        lp1,
        false,
        Some((hwnd, lp1))
    ));
    assert!(focus::should_synth_setcursor(
        WM_MOUSEMOVE,
        hwnd,
        lp2,
        false,
        Some((hwnd, lp1))
    ));
    assert!(!focus::should_synth_setcursor(
        WM_MOUSEMOVE,
        hwnd,
        lp2,
        true,
        None
    ));
    // Mouse button messages still synthesize even if position matches the prior move.
    assert!(focus::should_synth_setcursor(
        0x0201,
        hwnd,
        lp1,
        true,
        Some((hwnd, lp1))
    ));
}
