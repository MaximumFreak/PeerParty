use super::*;
use peerparty_protocol::session::InstanceId;

#[test]
fn monitor_info_ex_a_layout_matches_win32_abi() {
    assert_eq!(std::mem::size_of::<MonitorInfo>(), 40);
    assert_eq!(std::mem::size_of::<MonitorInfoExA>(), 72);
    assert_eq!(std::mem::offset_of!(MonitorInfoExA, sz_device), 40);
    assert_eq!(monitor_device_name(0), None);
}

#[test]
fn a_split_screen_copy_is_never_told_the_mouse_left() {
    assert_eq!(
        track_mouse_flags(TME_LEAVE, true),
        None,
        "nothing left to ask"
    );
    assert_eq!(
        track_mouse_flags(TME_LEAVE | 0x0001, true),
        Some(0x0001),
        "hover stays"
    );
    assert_eq!(
        track_mouse_flags(TME_LEAVE | 0x0010, true),
        None,
        "non-client leave alone"
    );
    assert_eq!(
        track_mouse_flags(TME_LEAVE | TME_CANCEL, true),
        Some(TME_LEAVE | TME_CANCEL)
    );
    assert_eq!(
        track_mouse_flags(TME_LEAVE | TME_QUERY, true),
        Some(TME_LEAVE | TME_QUERY)
    );
    assert_eq!(
        track_mouse_flags(TME_LEAVE, false),
        Some(TME_LEAVE),
        "a copy alone: as asked"
    );
}

#[test]
fn another_window_placed_on_the_screen_a_copy_is_told_of_goes_over_its_pane() {
    let right = PaneRect {
        x: 1720,
        y: 0,
        width: 1720,
        height: 1440,
    };
    // Centred on the 1720x1440 screen the copy is told of: over its own pane.
    assert_eq!(
        pane_place(right, (1720, 1440), 459, 529, 802, 382),
        Some((2179, 529))
    );
    // Already on its pane (a place worked out from the real screen): left there.
    assert_eq!(pane_place(right, (1720, 1440), 2179, 529, 802, 382), None);
    // Not inside the screen it's told of.
    assert_eq!(pane_place(right, (1720, 1440), -10, 0, 802, 382), None);
    assert_eq!(pane_place(right, (1720, 1440), 1000, 0, 802, 382), None);
    // The first pane, at the top left: nothing to move.
    assert_eq!(
        pane_place(
            PaneRect {
                x: 0,
                y: 0,
                width: 1720,
                height: 1440
            },
            (1720, 1440),
            459,
            529,
            802,
            382
        ),
        None
    );
    // A lower pane of a 2x2 grid.
    let lower = PaneRect {
        x: 0,
        y: 720,
        width: 1720,
        height: 720,
    };
    assert_eq!(
        pane_place(lower, (1720, 720), 100, 100, 400, 200),
        Some((100, 820))
    );
    // A pane overlapping the screen it's told of: places can't be told apart.
    let overlap = PaneRect {
        x: 500,
        y: 0,
        width: 1720,
        height: 1440,
    };
    assert_eq!(pane_place(overlap, (1720, 1440), 459, 529, 802, 382), None);
    // A pane on a second monitor, its own first pane included.
    let second = PaneRect {
        x: 3440,
        y: 0,
        width: 1720,
        height: 1440,
    };
    assert_eq!(
        pane_place(second, (1720, 1440), 0, 0, 1720, 1440),
        Some((3440, 0))
    );
}

#[test]
fn dialog_or_splash_dialog_is_kept_over_its_own_pane() {
    let left = PaneRect {
        x: 0,
        y: 0,
        width: 1720,
        height: 1440,
    };
    let right = PaneRect {
        x: 1720,
        y: 0,
        width: 1720,
        height: 1440,
    };
    // Splash dialog centred on the spoofed 1720x1440 screen for pane 2 -> pane 2's centre.
    assert_eq!(
        dialog_pane_place(right, (1720, 1440), 575, 490, 570, 460),
        Some((2295, 490))
    );
    // Already inside pane 2 -> untouched (idempotent).
    assert_eq!(
        dialog_pane_place(right, (1720, 1440), 2295, 490, 570, 460),
        None
    );
    // DS_CENTER on a 3440x1440 monitor straddles the seam at (1435, 490) -> centred in own pane.
    assert_eq!(
        dialog_pane_place(right, (1720, 1440), 1435, 490, 570, 460),
        Some((2295, 490))
    );
    assert_eq!(
        dialog_pane_place(left, (1720, 1440), 1435, 490, 570, 460),
        Some((575, 490))
    );
    // Already inside pane 1 -> untouched.
    assert_eq!(
        dialog_pane_place(left, (1720, 1440), 575, 490, 570, 460),
        None
    );
    // Wider than its pane: clamped to pane's left, then idempotent.
    assert_eq!(
        dialog_pane_place(right, (1720, 1440), 0, 100, 1900, 400),
        Some((1720, 520))
    );
    assert_eq!(
        dialog_pane_place(right, (1720, 1440), 1720, 520, 1900, 400),
        None
    );
    // Zero size: only shifts via pane_place, never invents a centre.
    assert_eq!(dialog_pane_place(left, (1720, 1440), 1800, 0, 0, 0), None);
}

#[test]
fn dialog_class_recognizes_atom_and_string_safely() {
    assert!(is_dialog_class_w(DIALOG_CLASS_ATOM as *const u16));
    assert!(is_dialog_class_a(DIALOG_CLASS_ATOM as *const u8));
    assert!(!is_dialog_class_w(std::ptr::null()));
    assert!(!is_dialog_class_a(std::ptr::null()));
    assert!(!is_dialog_class_w(0x1234 as *const u16));
    assert!(!is_dialog_class_a(0x1234 as *const u8));
    assert!(is_dialog_class_w(wide("#32770").as_ptr()));
    assert!(!is_dialog_class_w(wide("#3277").as_ptr()));
    assert!(!is_dialog_class_w(wide("#327701").as_ptr()));
    assert!(!is_dialog_class_w(wide("A").as_ptr()));
    assert!(is_dialog_class_a(c"#32770".as_ptr().cast()));
    assert!(!is_dialog_class_a(c"#3277".as_ptr().cast()));
    assert!(!is_dialog_class_a(c"#327701".as_ptr().cast()));
    assert!(!is_dialog_class_a(c"A".as_ptr().cast()));
}

#[test]
fn created_window_promotes_over_hidden_helper_but_never_visible_or_drawn() {
    // First window claims an empty primary even while hidden.
    assert!(should_promote_created(0, false, false, 0x10, false, false));
    // A second hidden window does not displace a hidden primary until shown/configured.
    assert!(!should_promote_created(
        0x10, false, false, 0x20, false, false
    ));
    // A visible or actively configured window replaces an earlier hidden helper window.
    assert!(should_promote_created(
        0x10, false, false, 0x20, true, false
    ));
    assert!(should_promote_created(
        0x10, false, false, 0x20, false, true
    ));
    // Never replaces a visible primary or a graphics-confirmed primary.
    assert!(!should_promote_created(0x10, true, false, 0x20, true, true));
    assert!(!should_promote_created(0x10, false, true, 0x20, true, true));
    // Same or null candidate is a no-op.
    assert!(!should_promote_created(
        0x10, false, false, 0x10, true, true
    ));
    assert!(!should_promote_created(0, false, false, 0, true, true));
}

#[test]
fn foreground_call_is_spoofed_only_for_contained_window_with_focus_spoof() {
    assert!(spoof_foreground_call(true, true));
    assert!(!spoof_foreground_call(true, false));
    assert!(!spoof_foreground_call(false, true));
    assert!(!spoof_foreground_call(false, false));
}

#[test]
fn a_window_hidden_or_minimized_leaves_the_front() {
    for cmd in [0, 2, 6, 7, 11] {
        assert!(show_leaves_front(cmd), "{cmd}");
    }
    for cmd in [1, 3, 4, 5, 8, 9, 10] {
        assert!(!show_leaves_front(cmd), "{cmd}");
    }
}

#[test]
fn viewport_prefers_explicit_virtual_size_over_pane() {
    let mut spec = InstanceSpec::solo(InstanceId(0), 0);
    assert_eq!(viewport_of(&spec), None);
    spec.pane = Some(PaneRect {
        x: 0,
        y: 0,
        width: 960,
        height: 1080,
    });
    assert_eq!(viewport_of(&spec), Some((960, 1080)));
    spec.virtual_width = Some(1920);
    spec.virtual_height = Some(1080);
    assert_eq!(viewport_of(&spec), Some((1920, 1080)));
    spec.virtual_width = Some(0);
    assert_eq!(viewport_of(&spec), None, "zero dimension is ignored");
}

#[test]
fn system_metrics_spoof_only_screen_dimensions() {
    assert_eq!(
        spoof_system_metric(SM_CXSCREEN, 2560, Some((960, 540)), false),
        960
    );
    assert_eq!(
        spoof_system_metric(SM_CYSCREEN, 1440, Some((960, 540)), false),
        540
    );
    assert_eq!(
        spoof_system_metric(SM_XVIRTUALSCREEN, -1920, Some((960, 540)), false),
        0
    );
    assert_eq!(
        spoof_system_metric(SM_YVIRTUALSCREEN, -1080, Some((960, 540)), false),
        0
    );
    assert_eq!(
        spoof_system_metric(SM_XVIRTUALSCREEN, -1920, None, false),
        -1920
    );
    assert_eq!(
        spoof_system_metric(SM_YVIRTUALSCREEN, -1080, None, false),
        -1080
    );
    assert_eq!(
        spoof_system_metric(SM_CXVIRTUALSCREEN, 5120, Some((960, 540)), false),
        960
    );
    assert_eq!(
        spoof_system_metric(SM_CYVIRTUALSCREEN, 1440, Some((960, 540)), false),
        540
    );
    assert_eq!(
        spoof_system_metric(5, 1, Some((960, 540)), true),
        1,
        "unrelated metrics stay real"
    );
    assert_eq!(spoof_system_metric(SM_CXSCREEN, 2560, None, true), 2560);
    // SM_SWAPBUTTON spoofs to 0 when virtual mouse/focus spoofing is active, even
    // without a virtual viewport, and stays real otherwise.
    assert_eq!(spoof_system_metric(SM_SWAPBUTTON, 1, None, true), 0);
    assert_eq!(
        spoof_system_metric(SM_SWAPBUTTON, 1, Some((960, 540)), true),
        0
    );
    assert_eq!(
        spoof_system_metric(SM_SWAPBUTTON, 1, Some((960, 540)), false),
        1
    );
    assert_eq!(spoof_system_metric(SM_SWAPBUTTON, 0, None, false), 0);
    // The detours' quick check passes every metric the helper changes.
    for i in 0..200 {
        if spoof_system_metric(i, -7, Some((960, 540)), true) != -7 {
            assert!(spoofed_metric(i), "metric {i}");
        }
    }
}

#[test]
fn focus_spoofing_preserves_own_window_and_masks_loss() {
    assert_eq!(spoof_focus_hwnd(0x100, false, 0x200, true), 0x200);
    assert_eq!(spoof_focus_hwnd(0, false, 0x200, true), 0x200);
    assert_eq!(
        spoof_focus_hwnd(0x300, true, 0x200, true),
        0x300,
        "another window of ours stays focused"
    );
    assert_eq!(
        spoof_focus_hwnd(0x100, false, 0x200, false),
        0x100,
        "off leaves real focus alone"
    );
    assert!(should_suppress_focus_loss(WM_KILLFOCUS, 0, true));
    assert!(should_suppress_focus_loss(WM_ACTIVATE, 0, true));
    assert!(!should_suppress_focus_loss(WM_ACTIVATE, 1, true));
    assert!(should_suppress_focus_loss(WM_ACTIVATEAPP, 0, true));
    assert!(!should_suppress_focus_loss(WM_ACTIVATEAPP, 1, true));
    assert!(should_suppress_focus_loss(WM_CANCELMODE, 0, true));
    assert!(!should_suppress_focus_loss(WM_CANCELMODE, 0, false));
    assert!(!should_suppress_focus_loss(WM_KILLFOCUS, 0, false));
    assert!(focus::should_suppress_focus_click_buttons(
        WM_ACTIVATE,
        1,
        true
    ));
    assert!(!focus::should_suppress_focus_click_buttons(
        WM_ACTIVATE,
        0,
        true
    ));
    assert!(focus::should_suppress_focus_click_buttons(
        WM_SETFOCUS,
        0,
        true
    ));
    assert!(focus::should_suppress_focus_click_buttons(
        WM_NCACTIVATE,
        1,
        true
    ));
    assert!(!focus::should_suppress_focus_click_buttons(
        WM_NCACTIVATE,
        0,
        true
    ));
    assert!(!focus::should_suppress_focus_click_buttons(
        WM_NCACTIVATE,
        1,
        false
    ));
    assert!(should_suppress_capture_changed(
        WM_CAPTURECHANGED,
        0x100,
        false,
        false,
        true
    ));
    assert!(should_suppress_capture_changed(
        WM_CAPTURECHANGED,
        0,
        false,
        true,
        true
    ));
    assert!(!should_suppress_capture_changed(
        WM_CAPTURECHANGED,
        0,
        false,
        false,
        true
    ));
    assert!(!should_suppress_capture_changed(
        WM_CAPTURECHANGED,
        0x100,
        true,
        true,
        true
    ));
    assert!(!should_suppress_capture_changed(
        WM_CAPTURECHANGED,
        0x100,
        false,
        true,
        false
    ));
    assert!(!should_suppress_capture_changed(
        WM_CAPTURECHANGED,
        0,
        false,
        true,
        false
    ));
}

#[test]
fn containment_targets_only_top_level_game_windows() {
    assert!(should_contain_created_window(
        0,
        WS_OVERLAPPEDWINDOW,
        1920,
        1080,
        0
    ));
    assert!(should_contain_created_window(0, WS_POPUP, 1280, 720, 0));
    assert!(should_contain_created_window(
        0,
        WS_OVERLAPPEDWINDOW,
        i32::MIN,
        i32::MIN,
        0
    ));
    assert!(!should_contain_created_window(0, WS_CHILD, 1920, 1080, 0));
    assert!(!should_contain_created_window(
        0,
        WS_OVERLAPPEDWINDOW,
        1920,
        1080,
        0x1234
    ));
    assert!(!should_contain_created_window(
        WS_EX_TOOLWINDOW,
        WS_POPUP,
        1920,
        1080,
        0
    ));
    assert!(!should_contain_created_window(
        0,
        WS_POPUP | WS_DISABLED,
        1280,
        720,
        0
    ));
    assert!(!should_contain_created_window(
        0,
        WS_OVERLAPPEDWINDOW | WS_DISABLED,
        i32::MIN,
        i32::MIN,
        0
    ));
    assert!(!should_contain_created_window(0, WS_POPUP, 64, 64, 0));
}

#[test]
fn create_visible_is_deferred_only_for_contained_top_level_windows_with_live_compositor() {
    assert!(should_defer_create_visible(
        true,
        WS_POPUP | WS_VISIBLE,
        true
    ));
    assert!(
        !should_defer_create_visible(true, WS_POPUP, true),
        "not WS_VISIBLE"
    );
    assert!(
        !should_defer_create_visible(true, WS_CHILD | WS_VISIBLE, true),
        "child window"
    );
    assert!(
        !should_defer_create_visible(true, WS_POPUP | WS_VISIBLE, false),
        "no live compositor"
    );
    assert!(
        !should_defer_create_visible(false, WS_POPUP | WS_VISIBLE, true),
        "not contained"
    );
}

#[test]
fn show_behind_compositor_returns_false_without_live_compositor() {
    assert_eq!(live_compositor_hwnd(), 0);
    assert!(!show_behind_compositor(0x1234));
}

/// The game's own moves, styles and show commands on its window keep it in its pane.
#[test]
fn the_window_stays_in_its_pane() {
    let p = PaneRect {
        x: 960,
        y: 0,
        width: 960,
        height: 1080,
    };
    assert_eq!(
        kept_window_pos(p, 0, 0, 1920, 1080, 0),
        (960, 0, 960, 1080, SWP_NOZORDER_FLAG)
    );
    assert_eq!(
        kept_window_pos(p, 5, 6, 7, 8, SWP_NOMOVE | SWP_NOSIZE),
        (5, 6, 7, 8, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER_FLAG),
        "only the z-order"
    );
    assert_eq!(
        kept_style(GWL_STYLE, WS_OVERLAPPEDWINDOW) & (WS_CAPTION | WS_THICKFRAME | WS_POPUP),
        WS_POPUP
    );
    let ex = kept_style_for(GWL_EXSTYLE, WS_EX_TOPMOST | WS_EX_APPWINDOW, false);
    assert_eq!(
        ex & (WS_EX_TOPMOST | WS_EX_APPWINDOW | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE),
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
    );
    let ex_wine = kept_style_for(GWL_EXSTYLE, WS_EX_TOPMOST, true);
    assert_eq!(
        ex_wine & (WS_EX_TOPMOST | WS_EX_APPWINDOW | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE),
        WS_EX_APPWINDOW | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        "Wine/Proton keeps WS_EX_APPWINDOW so winex11.drv creates a managed window instead of an override_redirect popup"
    );
    assert_eq!(kept_style(-21, 7), 7, "GWLP_USERDATA is the game's");
    assert_eq!(
        (
            kept_show(6),
            kept_show(3),
            kept_show(5),
            kept_show(0),
            kept_show(8)
        ),
        (4, 4, 4, 0, 8)
    );
}

/// A window kept in its pane is told where it is once per burst of moves, and never
/// more than `MOVE_TELLS_PER_SECOND` times a second.
#[test]
fn a_kept_window_is_told_its_place_without_going_round() {
    let t0 = Instant::now();
    let mut t = MoveTell::default();
    assert!(move_tell_due(&mut t, t0));
    assert!(
        !move_tell_due(&mut t, t0 + Duration::from_millis(5)),
        "one is owed: it says where the window is then"
    );
    t.owed = None;
    assert!(
        move_tell_due(&mut t, t0 + Duration::from_millis(10)),
        "handled: the next move is told"
    );
    assert!(
        move_tell_due(&mut t, t0 + MOVE_OWED_FOR + Duration::from_millis(20)),
        "never handled: no longer held back"
    );
    let mut u = MoveTell::default();
    let told = (0..20u64).filter(|i| {
        let due = move_tell_due(&mut u, t0 + Duration::from_millis(i * 10));
        u.owed = None;
        due
    });
    assert_eq!(told.count(), MOVE_TELLS_PER_SECOND as usize);
    assert!(
        move_tell_due(&mut u, t0 + Duration::from_millis(1100)),
        "a second on"
    );
    assert_eq!(move_lparam((1720, 0)), 1720);
    assert_eq!(move_lparam((-8, 30)), ((0xfff8u32) | (30 << 16)) as isize);
}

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
        return unsafe { DefWindowProcW(h, m, w, l) };
    }
    unsafe { CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(prev), h, m, w, l) }
}

/// A class procedure that subclasses the way SDL2 does: what it found in the window
/// after creating it, if not itself, is called after it for every message.
unsafe extern "system" fn class_proc(h: HWND, m: u32, w: usize, l: isize) -> isize {
    if m == TEST_MSG {
        CLASS_SEEN.with(|c| c.set(c.get() + 1));
    }
    call_on(CLASS_PREV.with(|c| c.get()), h, m, w, l)
}

unsafe extern "system" fn sub_proc(h: HWND, m: u32, w: usize, l: isize) -> isize {
    if m == TEST_MSG {
        SUB_SEEN.with(|c| c.set(c.get() + 1));
    }
    call_on(SUB_PREV.with(|c| c.get()), h, m, w, l)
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
            hInstance: unsafe {
                windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null())
            },
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: name.as_ptr(),
        };
        assert_ne!(unsafe { RegisterClassW(&wc) }, 0);
    });
    CLASS_PREV.with(|c| c.set(0));
    CLASS_SEEN.with(|c| c.set(0));
    SUB_PREV.with(|c| c.set(0));
    SUB_SEEN.with(|c| c.set(0));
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
        let mut msg: MSG = unsafe { std::mem::zeroed() };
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
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        for _ in 0..1000 {
            if unsafe { PeekMessageW(&mut msg, h, 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            if matches!(
                msg.message,
                WM_ACTIVATEAPP | WM_NCACTIVATE | WM_ACTIVATE | WM_SETFOCUS
            ) {
                posted.push((msg.message, msg.wParam));
            } else {
                unsafe { DispatchMessageW(&msg) };
            }
        }
    };
    let mut posted = Vec::new();
    drain(&mut posted);
    posted.clear();
    assert_eq!(unsafe { IsWindowVisible(h) }, 0, "made hidden");
    keep_focus(h as usize);
    // What wrapping does with the focus kept (not on in tests).
    tell_active_now_or_once_shown(h as usize);
    send_test(h);
    drain(&mut posted);
    assert!(posted.is_empty(), "nothing while it's hidden: {posted:?}");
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
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
}

/// The game reading its wrapped window's procedure gets its own class procedure, so a
/// class procedure that subclasses whatever isn't itself leaves it be, and each
/// message reaches it once.
#[test]
fn a_wrapped_window_shows_the_game_its_own_procedure() {
    let h = class_window();
    keep_focus(h as usize);
    assert_eq!(unsafe { real_proc(h, true) }, wrapper());
    let seen = proc_seen_by_game(h as isize, true).unwrap();
    assert_eq!(seen, class_proc as Proc as usize as isize);
    send_test(h);
    assert_eq!(CLASS_SEEN.with(|c| c.get()), 1);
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
    let found = unsafe { real_proc(h, true) };
    assert_eq!(found, wrapper());
    CLASS_PREV.with(|c| c.set(found));
    unsafe { SetWindowLongPtrW(h, GWLP_WNDPROC, class_proc as Proc as usize as _) };
    send_test(h);
    assert_eq!(
        CLASS_SEEN.with(|c| c.get()),
        2,
        "once from Windows, once from the wrapper"
    );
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
    assert_eq!(unsafe { real_proc(h, true) }, wrapper());
    send_test(h);
    assert_eq!(CLASS_SEEN.with(|c| c.get()), 1);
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
fn dev_broadcast_interface_delivers_nonempty_paths_to_ansi_and_unicode_windows() {
    use std::cell::RefCell;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExA, CreateWindowExW, DefWindowProcA, DefWindowProcW, DestroyWindow,
        DispatchMessageW, GetMessageW, MSG, PostMessageW, RegisterClassA, RegisterClassW,
        WNDCLASSA, WNDCLASSW,
    };
    const WM_QUIT_TEST: u32 = 0x8001;
    thread_local! {
        static GOT: RefCell<Vec<(bool, usize, u32, [u8; 16], Vec<u8>)>> = const { RefCell::new(Vec::new()) };
    }
    unsafe fn record(unicode: bool, w: usize, l: isize) {
        let mut guid = [0u8; 16];
        let mut dtype = 0u32;
        let mut name = Vec::new();
        if l != 0 {
            let p = l as *const u8;
            let size = u32::from_le_bytes(unsafe { *(p as *const [u8; 4]) }) as usize;
            dtype = u32::from_le_bytes(unsafe { *(p.add(4) as *const [u8; 4]) });
            guid = unsafe { *(p.add(12) as *const [u8; 16]) };
            if size > 28 {
                name = unsafe { std::slice::from_raw_parts(p.add(28), size - 28) }.to_vec();
            }
        }
        GOT.with(|g| g.borrow_mut().push((unicode, w, dtype, guid, name)));
    }
    unsafe extern "system" fn proc_a(h: HWND, m: u32, w: usize, l: isize) -> isize {
        if m == WM_DEVICECHANGE {
            unsafe { record(false, w, l) };
            return 1;
        }
        unsafe { DefWindowProcA(h, m, w, l) }
    }
    unsafe extern "system" fn proc_w(h: HWND, m: u32, w: usize, l: isize) -> isize {
        if m == WM_DEVICECHANGE {
            unsafe { record(true, w, l) };
            return 1;
        }
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    let (synth_buf, is_real) = build_dev_broadcast_w(None);
    assert!(!is_real);
    let custom_str =
        r"\\?\HID#VID_045E&PID_028E&IG_00#7&1234&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
    let custom_u16: Vec<u16> = custom_str.encode_utf16().chain(Some(0)).collect();
    let (real_buf, is_real) = build_dev_broadcast_w(Some(&custom_u16));
    assert!(is_real);

    let cls_a = b"PeerPartyDevChgTestA\0";
    let cls_w: Vec<u16> = "PeerPartyDevChgTestW\0".encode_utf16().collect();
    let mut wca: WNDCLASSA = unsafe { std::mem::zeroed() };
    wca.lpfnWndProc = Some(proc_a);
    wca.lpszClassName = cls_a.as_ptr();
    unsafe { RegisterClassA(&wca) };
    let mut wcw: WNDCLASSW = unsafe { std::mem::zeroed() };
    wcw.lpfnWndProc = Some(proc_w);
    wcw.lpszClassName = cls_w.as_ptr();
    unsafe { RegisterClassW(&wcw) };
    let ha = unsafe {
        CreateWindowExA(
            0,
            cls_a.as_ptr(),
            c"".as_ptr().cast(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    let hw = unsafe {
        CreateWindowExW(
            0,
            cls_w.as_ptr(),
            [0u16].as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!ha.is_null() && !hw.is_null());

    GOT.with(|g| g.borrow_mut().clear());
    let ha_raw = ha as usize;
    let hw_raw = hw as usize;
    let job = DeviceNotifyJob {
        hwnds: vec![ha_raw, hw_raw],
        message_only: 0,
        arrival: Some((real_buf, true)),
        removal: Some((synth_buf, false)),
        raw_notify_hwnds: Vec::new(),
        arrival_raw_handle: None,
        removal_raw_handle: None,
    };
    let sender = std::thread::spawn(move || {
        let res = deliver_device_change(&job);
        unsafe { PostMessageW(hw_raw as HWND, WM_QUIT_TEST, 0, 0) };
        res
    });
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
        if msg.message == WM_QUIT_TEST {
            break;
        }
        unsafe { DispatchMessageW(&msg) };
    }
    let (delivered, failed, last_err) = sender.join().unwrap();
    assert_eq!((delivered, failed, last_err), (2, 0, 0));

    GOT.with(|g| {
        let events = g.borrow();
        // Both ANSI and Unicode windows must receive DEVNODES_CHANGED, REMOVECOMPLETE, and ARRIVAL.
        for unicode in [false, true] {
            assert!(
                events
                    .iter()
                    .any(|e| e.0 == unicode && e.1 == DBT_DEVNODES_CHANGED)
            );
            let rem = events
                .iter()
                .find(|e| e.0 == unicode && e.1 == DBT_DEVICEREMOVECOMPLETE)
                .expect("DBT_DEVICEREMOVECOMPLETE delivered");
            assert_eq!(
                (rem.2, rem.3),
                (DBT_DEVTYP_DEVICEINTERFACE, GUID_DEVINTERFACE_HID)
            );
            let arr = events
                .iter()
                .find(|e| e.0 == unicode && e.1 == DBT_DEVICEARRIVAL)
                .expect("DBT_DEVICEARRIVAL delivered");
            assert_eq!(
                (arr.2, arr.3),
                (DBT_DEVTYP_DEVICEINTERFACE, GUID_DEVINTERFACE_HID)
            );
            if unicode {
                let units: Vec<u16> = arr
                    .4
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| u16::from_le_bytes(c))
                    .collect();
                let n = units.iter().position(|&c| c == 0).expect("wide NUL");
                assert_eq!(String::from_utf16(&units[..n]).unwrap(), custom_str);
            } else {
                let n = arr.4.iter().position(|&b| b == 0).expect("ANSI NUL");
                assert_eq!(std::str::from_utf8(&arr.4[..n]).unwrap(), custom_str);
                // Non-empty even if an ANSI window reads dbcc_name as 16-bit code units.
                assert_ne!(u16::from_le_bytes([arr.4[0], arr.4[1]]), 0);
            }
        }
    });
    unsafe {
        DestroyWindow(ha);
        DestroyWindow(hw);
    }
}

#[test]
fn kept_window_pos_zorder_shows_atomically_behind_live_compositor() {
    let pane = PaneRect {
        x: 0,
        y: 0,
        width: 1720,
        height: 1440,
    };
    let (_, _, _, _, nflags) = kept_window_pos(pane, 0, 0, 1720, 1440, SWP_SHOWWINDOW_FLAG);
    assert_ne!(nflags & SWP_NOZORDER_FLAG, 0);

    // With SWP_SHOWWINDOW and a live compositor, place atomically behind `comp`.
    let (after, flags) = kept_window_pos_zorder(0x100, nflags, 0x999);
    assert_eq!(after, 0x999);
    assert_eq!(flags & SWP_NOZORDER_FLAG, 0);
    assert_ne!(flags & SWP_SHOWWINDOW_FLAG, 0);
    assert_ne!(flags & SWP_NOACTIVATE_FLAG, 0);
    assert_ne!(flags & SWP_NOSENDCHANGING_FLAG, 0);

    // Without a live compositor (or when h == comp), preserve existing behavior.
    assert_eq!(kept_window_pos_zorder(0x100, nflags, 0), (0, nflags));
    assert_eq!(kept_window_pos_zorder(0x999, nflags, 0x999), (0, nflags));

    // Without SWP_SHOWWINDOW, preserve SWP_NOZORDER and after = 0.
    let (_, _, _, _, move_flags) = kept_window_pos(pane, 0, 0, 1720, 1440, 0);
    assert_eq!(
        kept_window_pos_zorder(0x100, move_flags, 0x999),
        (0, move_flags)
    );
}

#[test]
fn helper_windows_sink_behind_compositor_without_sinking_dialogs_or_children() {
    assert!(should_sink_helper_window(
        false,
        false,
        WS_POPUP | WS_VISIBLE,
        true,
        true
    ));
    assert!(
        !should_sink_helper_window(false, true, WS_POPUP | WS_VISIBLE, true, true),
        "dialogs stay over their pane"
    );
    assert!(
        !should_sink_helper_window(false, false, WS_CHILD | WS_VISIBLE, true, true),
        "child windows are never sunk"
    );
    assert!(
        !should_sink_helper_window(true, false, WS_POPUP | WS_VISIBLE, true, true),
        "contained windows use contained path"
    );
    assert!(!should_sink_helper_window(
        false,
        false,
        WS_POPUP | WS_VISIBLE,
        false,
        true
    ));
    assert!(!should_sink_helper_window(
        false,
        false,
        WS_POPUP | WS_VISIBLE,
        true,
        false
    ));

    // Showing a helper window via SetWindowPos sinks it behind `comp`.
    let (after, flags) =
        helper_window_pos_zorder(0x200, 0, SWP_NOZORDER_FLAG | SWP_SHOWWINDOW_FLAG, 0x999);
    assert_eq!(after, 0x999);
    assert_eq!(flags & SWP_NOZORDER_FLAG, 0);
    assert_ne!(flags & SWP_NOACTIVATE_FLAG, 0);
    assert_ne!(flags & SWP_NOSENDCHANGING_FLAG, 0);

    // Raising a helper window (after = HWND_TOP, no SWP_NOZORDER) also sinks behind `comp`.
    let (after2, flags2) = helper_window_pos_zorder(0x200, 0, SWP_NOMOVE | SWP_NOSIZE, 0x999);
    assert_eq!(after2, 0x999);
    assert_eq!(flags2 & SWP_NOZORDER_FLAG, 0);

    // Moving without showing or changing z-order (or hiding) is left untouched.
    assert_eq!(
        helper_window_pos_zorder(0x200, 0, SWP_NOZORDER_FLAG, 0x999),
        (0, SWP_NOZORDER_FLAG)
    );
    assert_eq!(
        helper_window_pos_zorder(0x200, 0, SWP_HIDEWINDOW_FLAG, 0x999),
        (0, SWP_HIDEWINDOW_FLAG)
    );
    assert_eq!(
        helper_window_pos_zorder(0x200, -2, SWP_NOMOVE, 0x999),
        (-2, SWP_NOMOVE)
    );
    assert_eq!(
        helper_window_pos_zorder(0x200, 0, SWP_SHOWWINDOW_FLAG, 0),
        (0, SWP_SHOWWINDOW_FLAG)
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
fn mode_list_key_distinguishes_wide_flags_and_device() {
    let base = mode_list_key(true, 0, r"\\.\display1");
    assert_ne!(base, mode_list_key(false, 0, r"\\.\display1"));
    assert_ne!(base, mode_list_key(true, 2, r"\\.\display1"));
    assert_ne!(base, mode_list_key(true, 4, r"\\.\display1"));
    assert_ne!(base, mode_list_key(true, 0, r"\\.\display2"));
}

#[test]
fn forget_window_clears_raw_devnotify_and_virtual_capture() {
    let hwnd: usize = 0xDEAD_BEEF;
    record_raw_devnotify(
        &[RawInputDevice {
            usage_page: 1,
            usage: 5,
            flags: RIDEV_DEVNOTIFY_FLAG,
            hwnd_target: hwnd as isize,
        }],
        0,
    );
    assert!(STATE.raw_devnotify_hwnds.lock().contains(&hwnd));
    VIRTUAL_CAPTURE.with(|c| c.set(hwnd as isize));

    forget_window(hwnd);

    assert!(!STATE.raw_devnotify_hwnds.lock().contains(&hwnd));
    assert_eq!(VIRTUAL_CAPTURE.with(|c| c.get()), 0);
}

#[test]
fn window_state_reset_for_test_clears_consolidated_state() {
    let local = WindowState::new();
    local.viewport_active.store(true, Ordering::Relaxed);
    local.focus_spoof.store(true, Ordering::Relaxed);
    local.session_slot.store(2, Ordering::Relaxed);
    local.primary_hwnd.store(0x1234, Ordering::Relaxed);
    local.told_show_clamped.store(3, Ordering::Relaxed);
    local.raw_devnotify_hwnds.lock().push(0x5678);
    local.wrapped.lock().push(focus::Wrapped {
        hwnd: 0x1234,
        old: 0x9999,
        unicode: true,
        owed_active: true,
    });

    local.reset_for_test();

    assert!(!local.viewport_active.load(Ordering::Relaxed));
    assert!(!local.focus_spoof.load(Ordering::Relaxed));
    assert_eq!(local.session_slot.load(Ordering::Relaxed), u64::MAX);
    assert_eq!(local.primary_hwnd.load(Ordering::Relaxed), 0);
    assert_eq!(local.told_show_clamped.load(Ordering::Relaxed), 0);
    assert!(local.raw_devnotify_hwnds.lock().is_empty());
    assert!(local.wrapped.lock().is_empty());
}

#[test]
fn session_slot_is_lock_free_under_sdk_state() {
    let local = WindowState::new();
    assert_eq!(local.session_slot(), None);
    local.session_slot.store(1, Ordering::Release);
    assert_eq!(local.session_slot(), None);
    local.focus_spoof.store(true, Ordering::Release);

    let _g = crate::sys::lock_order::enter(LockLevel::SdkState, "test.sdk_state");
    // Must not acquire `LockLevel::Window` (which would panic as a lock-order inversion).
    assert_eq!(local.session_slot(), Some(1));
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
fn enum_display_monitors_clips_virtual_pane_rect() {
    let rect = |l, t, r, b| RECT {
        left: l,
        top: t,
        right: r,
        bottom: b,
    };
    let eq = |a: Option<RECT>, b: Option<(i32, i32, i32, i32)>| {
        a.map(|r| (r.left, r.top, r.right, r.bottom)) == b
    };

    let clipped = |c| display::clipped_pane_monitor_rect(960, 540, c);
    // NULL clip yields full virtual pane rect.
    assert!(eq(clipped(None), Some((0, 0, 960, 540))));
    // Exact zeroed-origin clip (e.g. from patched DEVMODE.dmPosition) intersects the pane.
    assert!(eq(
        clipped(Some(rect(0, 0, 960, 540))),
        Some((0, 0, 960, 540))
    ));
    // Partial overlap returns the intersection rect per Win32 EnumDisplayMonitors semantics.
    assert!(eq(
        clipped(Some(rect(-100, 50, 400, 900))),
        Some((0, 50, 400, 540))
    ));
    // Disjoint and edge-touching clip rects yield None (no fallback to physical monitors).
    assert!(clipped(Some(rect(1920, 0, 3840, 1080))).is_none());
    assert!(clipped(Some(rect(-960, 0, 0, 540))).is_none());
    // Empty and inverted clip rects yield None safely.
    assert!(clipped(Some(rect(100, 100, 100, 200))).is_none());
    assert!(clipped(Some(rect(400, 100, 200, 300))).is_none());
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
fn system_parameters_info_noops_mouse_trails_only_in_pane() {
    assert_eq!(display::SPI_SETMOUSETRAILS, 0x005D);
    assert!(display::should_noop_system_parameters_info(
        display::SPI_SETMOUSETRAILS,
        true
    ));
    assert!(!display::should_noop_system_parameters_info(
        display::SPI_SETMOUSETRAILS,
        false
    ));
    // Non-mouse-trail SPI actions are not no-oped by `should_noop_system_parameters_info`
    // (`SPI_GETWORKAREA` is spoofed separately; other actions forward untouched).
    assert!(!display::should_noop_system_parameters_info(0x0030, true));
    assert!(!display::should_noop_system_parameters_info(0x005E, true));
    assert!(!display::should_noop_system_parameters_info(0, true));
}

#[test]
fn system_parameters_info_spoofs_work_area_to_virtual_pane() {
    assert_eq!(display::SPI_GETWORKAREA, 0x0030);
    let r = display::spoofed_work_area_rect(display::SPI_GETWORKAREA, 0x1000, Some((960, 1080)))
        .expect("SPI_GETWORKAREA with non-null buffer and active screen should spoof");
    assert_eq!((r.left, r.top, r.right, r.bottom), (0, 0, 960, 1080));

    // Null output pointer, inactive screen spoofing, or other actions return None.
    assert!(
        display::spoofed_work_area_rect(display::SPI_GETWORKAREA, 0, Some((960, 1080))).is_none()
    );
    assert!(display::spoofed_work_area_rect(display::SPI_GETWORKAREA, 0x1000, None).is_none());
    assert!(
        display::spoofed_work_area_rect(display::SPI_SETMOUSETRAILS, 0x1000, Some((960, 1080)))
            .is_none()
    );
}

#[test]
fn redraw_window_scopes_null_hwnd_to_live_primary_in_pane() {
    let rect = RECT {
        left: 960,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let rptr = &rect as *const RECT;
    // Redirecting NULL -> primary clears desktop-space rect/region so client coords never clip.
    assert_eq!(
        zorder::scoped_redraw_args(0, true, 0x1234, rptr, 0x99),
        (0x1234, std::ptr::null(), 0)
    );
    // Non-redirected calls preserve hwnd, lprcUpdate, and hrgnUpdate verbatim.
    assert_eq!(
        zorder::scoped_redraw_args(0, true, 0, rptr, 0x99),
        (0, rptr, 0x99)
    );
    assert_eq!(
        zorder::scoped_redraw_args(0, false, 0x1234, rptr, 0x99),
        (0, rptr, 0x99)
    );
    assert_eq!(
        zorder::scoped_redraw_args(0x5678, true, 0x1234, rptr, 0x99),
        (0x5678, rptr, 0x99)
    );
}

#[test]
fn maximize_size_notify_rate_limits_and_packs_lparam() {
    let t0 = Instant::now();
    let mut last = None;
    assert!(zorder::maximize_size_notify_due(&mut last, t0));
    // Immediate re-invocation (e.g. WM_SIZE -> ShowWindow(SW_MAXIMIZE)) is suppressed.
    assert!(!zorder::maximize_size_notify_due(
        &mut last,
        t0 + Duration::from_millis(50)
    ));
    assert!(!zorder::maximize_size_notify_due(
        &mut last,
        t0 + zorder::MAXIMIZE_SIZE_COOLDOWN - Duration::from_millis(1)
    ));
    assert!(zorder::maximize_size_notify_due(
        &mut last,
        t0 + zorder::MAXIMIZE_SIZE_COOLDOWN
    ));

    assert_eq!(
        zorder::size_lparam(960, 1080),
        (960 | (1080 << 16)) as isize
    );
    assert_eq!(zorder::size_lparam(-10, 0), 0);
}

#[test]
fn window_placement_layout_and_sanitization_keep_pane_bounds() {
    assert_eq!(std::mem::size_of::<WindowPlacement>(), 44);
    assert_eq!(
        std::mem::offset_of!(WindowPlacement, rc_normal_position),
        28
    );

    let pane = PaneRect {
        x: 960,
        y: 0,
        width: 960,
        height: 1080,
    };
    let base = WindowPlacement {
        length: 44,
        flags: 2,
        show_cmd: 1,
        pt_min_position: POINT { x: -1, y: -1 },
        pt_max_position: POINT { x: -1, y: -1 },
        rc_normal_position: RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        },
    };
    for clamped in [1u32, 2, 3, 5, 6, 7, 9, 10, 11] {
        let mut wp = base;
        wp.show_cmd = clamped;
        let out = kept_window_placement(wp, pane, None, (0, 0));
        assert_eq!(out.show_cmd, 4, "show_cmd {clamped} -> SW_SHOWNOACTIVATE");
        assert_eq!(
            (
                out.rc_normal_position.left,
                out.rc_normal_position.top,
                out.rc_normal_position.right,
                out.rc_normal_position.bottom,
            ),
            (960, 0, 1920, 1080)
        );
        assert_eq!(out.flags, 2);
        assert_eq!(out.length, 44);
    }
    // Non-activating commands (e.g. SW_HIDE = 0, SW_SHOWNOACTIVATE = 4, SW_SHOWNA = 8) stay as requested.
    for kept in [0u32, 4, 8] {
        let mut wp = base;
        wp.show_cmd = kept;
        let out = kept_window_placement(wp, pane, Some((800, 600)), (0, 0));
        assert_eq!(out.show_cmd, kept);
        assert_eq!(
            (
                out.rc_normal_position.left,
                out.rc_normal_position.top,
                out.rc_normal_position.right,
                out.rc_normal_position.bottom,
            ),
            (960, 0, 1760, 600)
        );
    }
}

#[test]
fn window_placement_converts_screen_and_workspace_coords() {
    let rect = |left, top, right, bottom| RECT {
        left,
        top,
        right,
        bottom,
    };
    let base = WindowPlacement {
        length: 44,
        flags: 0,
        show_cmd: 4,
        pt_min_position: POINT { x: -1, y: -1 },
        pt_max_position: POINT { x: -1, y: -1 },
        rc_normal_position: rect(0, 0, 1920, 1080),
    };

    // Primary monitor with a 32px top bar and 48px left dock: top-level non-tool windows
    // subtract (rcWork.left - rcMonitor.left, rcWork.top - rcMonitor.top) = (48, 32).
    let primary_mon = rect(0, 0, 1920, 1080);
    let primary_work = rect(48, 32, 1920, 1080);
    let offset = workspace_origin_offset(WS_POPUP, 0, primary_mon, primary_work);
    assert_eq!(offset, (48, 32));
    let pane_primary = PaneRect {
        x: 0,
        y: 0,
        width: 960,
        height: 1080,
    };
    let out = kept_window_placement(base, pane_primary, None, offset);
    assert_eq!(
        (
            out.rc_normal_position.left,
            out.rc_normal_position.top,
            out.rc_normal_position.right,
            out.rc_normal_position.bottom,
        ),
        (-48, -32, 912, 1048)
    );

    // Secondary monitor at x=1920 with no taskbar: rcWork == rcMonitor -> offset (0, 0),
    // keeping pane_secondary at x=1920 instead of shifting it onto the primary monitor.
    let secondary_mon = rect(1920, 0, 3840, 1080);
    let secondary_work_none = rect(1920, 0, 3840, 1080);
    assert_eq!(
        workspace_origin_offset(WS_POPUP, 0, secondary_mon, secondary_work_none),
        (0, 0)
    );
    // Secondary monitor with a 40px top panel -> offset (0, 40).
    let secondary_work_top = rect(1920, 40, 3840, 1080);
    let sec_offset = workspace_origin_offset(WS_POPUP, 0, secondary_mon, secondary_work_top);
    assert_eq!(sec_offset, (0, 40));
    let pane_secondary = PaneRect {
        x: 1920,
        y: 0,
        width: 960,
        height: 1080,
    };
    let out_sec = kept_window_placement(base, pane_secondary, None, sec_offset);
    assert_eq!(
        (
            out_sec.rc_normal_position.left,
            out_sec.rc_normal_position.top,
            out_sec.rc_normal_position.right,
            out_sec.rc_normal_position.bottom,
        ),
        (1920, -40, 2880, 1040)
    );

    // WS_EX_TOOLWINDOW and WS_CHILD windows use screen coordinates directly (offset (0, 0)).
    assert_eq!(
        workspace_origin_offset(WS_POPUP, WS_EX_TOOLWINDOW, primary_mon, primary_work),
        (0, 0)
    );
    assert_eq!(
        workspace_origin_offset(WS_CHILD, 0, primary_mon, primary_work),
        (0, 0)
    );
}

#[test]
fn display_affinity_noops_capture_blocking_flags_only_for_contained_windows() {
    assert_eq!(placement::WDA_MONITOR, 0x0000_0001);
    assert_eq!(placement::WDA_EXCLUDEFROMCAPTURE, 0x0000_0011);
    assert!(should_noop_display_affinity(placement::WDA_MONITOR, true));
    assert!(should_noop_display_affinity(
        placement::WDA_EXCLUDEFROMCAPTURE,
        true
    ));
    assert!(!should_noop_display_affinity(0, true));
    assert!(!should_noop_display_affinity(placement::WDA_MONITOR, false));
    assert!(!should_noop_display_affinity(
        placement::WDA_EXCLUDEFROMCAPTURE,
        false
    ));
}
