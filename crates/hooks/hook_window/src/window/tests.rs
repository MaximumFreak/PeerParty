use super::*;
use peerparty_protocol::session::InstanceId;

mod focus_and_input;
mod placement_and_state;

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

#[test]
fn spoof_desktop_rect_only_patches_desktop_hwnd_when_screen_active() {
    const DESKTOP: isize = 0x10010;
    const GAME: isize = 0x20020;

    let r = spoof_desktop_rect(DESKTOP, DESKTOP, Some((1720, 1440))).expect("desktop rect");
    assert_eq!((r.left, r.top, r.right, r.bottom), (0, 0, 1720, 1440));

    assert!(spoof_desktop_rect(GAME, DESKTOP, Some((1720, 1440))).is_none());
    assert!(spoof_desktop_rect(0, DESKTOP, Some((1720, 1440))).is_none());
    assert!(spoof_desktop_rect(DESKTOP, 0, Some((1720, 1440))).is_none());
    assert!(spoof_desktop_rect(DESKTOP, DESKTOP, None).is_none());
}

#[test]
fn patch_display_config_modes_updates_source_and_desktop_image_only() {
    let mut source = DisplayConfigModeInfo {
        info_type: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
        id: 0,
        adapter_id_low: 1,
        adapter_id_high: 0,
        payload: [0u8; 48],
    };
    source.payload[0..4].copy_from_slice(&3440u32.to_ne_bytes());
    source.payload[4..8].copy_from_slice(&1440u32.to_ne_bytes());
    source.payload[8..12].copy_from_slice(&4u32.to_ne_bytes()); // pixelFormat = 32BPP
    source.payload[12..16].copy_from_slice(&1920i32.to_ne_bytes());
    source.payload[16..20].copy_from_slice(&1080i32.to_ne_bytes());

    let target = DisplayConfigModeInfo {
        info_type: 2, // DISPLAYCONFIG_MODE_INFO_TYPE_TARGET
        id: 4353,
        adapter_id_low: 1,
        adapter_id_high: 0,
        payload: [0xABu8; 48],
    };

    let mut desktop_img = DisplayConfigModeInfo {
        info_type: DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE,
        id: 2,
        adapter_id_low: 1,
        adapter_id_high: 0,
        payload: [0u8; 48],
    };
    desktop_img.payload[0..4].copy_from_slice(&3440i32.to_ne_bytes());
    desktop_img.payload[4..8].copy_from_slice(&1440i32.to_ne_bytes());

    let mut modes = [source, target, desktop_img];
    patch_display_config_modes(&mut modes, 1720, 1440);

    // Source mode width/height updated, pixelFormat preserved, position zeroed.
    assert_eq!(
        u32::from_ne_bytes(modes[0].payload[0..4].try_into().unwrap()),
        1720
    );
    assert_eq!(
        u32::from_ne_bytes(modes[0].payload[4..8].try_into().unwrap()),
        1440
    );
    assert_eq!(
        u32::from_ne_bytes(modes[0].payload[8..12].try_into().unwrap()),
        4
    );
    assert_eq!(
        i32::from_ne_bytes(modes[0].payload[12..16].try_into().unwrap()),
        0
    );
    assert_eq!(
        i32::from_ne_bytes(modes[0].payload[16..20].try_into().unwrap()),
        0
    );

    // Target mode untouched.
    assert_eq!(modes[1].payload, target.payload);

    // Desktop image source size + region + clip updated to (0, 0, 1720, 1440).
    assert_eq!(
        i32::from_ne_bytes(modes[2].payload[0..4].try_into().unwrap()),
        1720
    );
    assert_eq!(
        i32::from_ne_bytes(modes[2].payload[4..8].try_into().unwrap()),
        1440
    );
    for base in [8usize, 24usize] {
        assert_eq!(
            i32::from_ne_bytes(modes[2].payload[base..base + 4].try_into().unwrap()),
            0
        );
        assert_eq!(
            i32::from_ne_bytes(modes[2].payload[base + 4..base + 8].try_into().unwrap()),
            0
        );
        assert_eq!(
            i32::from_ne_bytes(modes[2].payload[base + 8..base + 12].try_into().unwrap()),
            1720
        );
        assert_eq!(
            i32::from_ne_bytes(modes[2].payload[base + 12..base + 16].try_into().unwrap()),
            1440
        );
    }
}
