use super::*;

#[test]
fn initial_window_scales_logical_saved_place_for_high_dpi_and_fixes_tiny_values() {
    let mon = peerparty_host::MonitorBounds {
        x: 0,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 192,
    };
    // Fresh launch on 4K @ 200% DPI -> 2560x1600 physical pixels centered, maximized by default.
    let (_, x, y, w, h, max) = compute_initial_window(false, None, mon, 2.0);
    assert_eq!((w, h, max), (2560, 1600, true));
    assert_eq!((x, y), (640, 280));

    // Saved logical 1280x800 on 200% DPI restores to 2560x1600 physical pixels.
    let saved = WindowPlace {
        x: 100.0,
        y: 80.0,
        w: 1280.0,
        h: 800.0,
        maximized: false,
        dpi: Some(192),
    };
    let (_, _, _, sw, sh, _) = compute_initial_window(false, Some(saved), mon, 2.0);
    assert_eq!((sw, sh), (2560, 1600));

    // Corrupted tiny legacy value (< MIN_W) recovers to full default logical size scaled by DPI.
    let tiny = WindowPlace {
        x: 50.0,
        y: 50.0,
        w: 450.0,
        h: 280.0,
        maximized: false,
        dpi: None,
    };
    let (_, _, _, tw, th, _) = compute_initial_window(false, Some(tiny), mon, 2.0);
    assert_eq!((tw, th), (2560, 1600));
}

#[test]
fn initial_window_restores_mixed_dpi_secondary_monitor() {
    // 4K 200% primary + 1080p 100% secondary.
    let mon0 = peerparty_host::MonitorBounds {
        x: 0,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 192,
    };
    let mon1 = peerparty_host::MonitorBounds {
        x: 3840,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let saved = WindowPlace {
        x: 3940.0,
        y: 100.0,
        w: 1280.0,
        h: 800.0,
        maximized: false,
        dpi: Some(96),
    };
    let (_, x, y, w, h, max) =
        compute_initial_window_on(false, Some(saved), &[mon0, mon1], mon0, 2.0);
    assert_eq!((x, y, w, h, max), (3940, 100, 1280, 800, false));

    // Reverse topology: 1080p 100% primary + 4K 200% secondary (saved at physical x=2000 -> wp.x=1000.0, dpi=192).
    let hd = peerparty_host::MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let uhd = peerparty_host::MonitorBounds {
        x: 1920,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 192,
    };
    let saved_uhd = WindowPlace {
        x: 1000.0,
        y: 100.0,
        w: 1280.0,
        h: 800.0,
        maximized: false,
        dpi: Some(192),
    };
    let (_, x2, y2, w2, h2, max2) =
        compute_initial_window_on(false, Some(saved_uhd), &[hd, uhd], hd, 1.0);
    assert_eq!((x2, y2, w2, h2, max2), (2000, 200, 2560, 1600, false));
}

#[test]
fn persistent_window_morphs_to_session_routes_close_and_restores_cleanly() {
    let state = Arc::new(ShellState::default());
    let class = wide("peerparty-shell-test");
    let title = wide("PeerParty");
    // SAFETY: Null module name queries the current process executable handle.
    let module = unsafe { GetModuleHandleW(std::ptr::null()) };
    static REG: std::sync::Once = std::sync::Once::new();
    REG.call_once(|| {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: module,
            lpszClassName: class.as_ptr(),
            // SAFETY: WNDCLASSW is a plain Win32 struct for which all-zeroes is valid.
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: `wc` is initialized with valid static `wnd_proc`, module handle, and NUL-terminated class name.
        unsafe { RegisterClassW(&wc) };
    });
    // SAFETY: Class is registered above; `class`/`title` are NUL-terminated and `state` outlives the window.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            100,
            100,
            1000,
            640,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            module,
            Arc::as_ptr(&state) as *const _,
        )
    };
    assert!(!hwnd.is_null());

    let wdata = Box::into_raw(Box::new(WindowData::new(0)));
    let mut morph = MorphParams {
        bounds: peerparty_host::MonitorBounds {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
            dpi: 96,
        },
        title: wide("Co-op Adventure"),
        icon_big: std::ptr::null_mut(),
        icon_small: std::ptr::null_mut(),
        wdata: wdata.cast(),
        hidden: true,
        out_gpu: None,
        accepted: false,
    };
    // SAFETY: `hwnd` is valid on this thread and `morph` stays alive for the synchronous SendMessageW call.
    unsafe {
        SendMessageW(
            hwnd,
            WM_APP_MORPH_TO_SESSION,
            0,
            &mut morph as *mut MorphParams as LPARAM,
        );
    }
    assert!(morph.accepted);
    assert_eq!(state.mode(), ShellMode::Session);
    // SAFETY: `hwnd` is a valid window owned by this thread.
    let style_in_session = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    assert_eq!(
        style_in_session & WS_CAPTION,
        0,
        "borderless session style strips caption"
    );
    let mut buf = [0u16; 64];
    // SAFETY: `hwnd` is valid and `buf` has capacity `buf.len()` UTF-16 code units.
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) } as usize;
    assert_eq!(String::from_utf16_lossy(&buf[..n]), "Co-op Adventure");

    // WM_CLOSE in Session mode routes to WindowData (ending only the game session),
    // NOT to ShellState::close_requested (which would exit PeerParty).
    // SAFETY: `hwnd` is valid and WM_CLOSE takes no pointer arguments.
    unsafe { SendMessageW(hwnd, WM_CLOSE, 0, 0) };
    assert!(!state.close_requested.load(Ordering::Acquire));

    let mut restore = RestoreParams {
        gpu: None,
        keep_fullscreen: false,
        defer_geometry: false,
    };
    // SAFETY: `restore` outlives the synchronous SendMessageW call; restoring detaches `wdata`,
    // which was allocated with Box::into_raw above, so reclaiming it here is uniquely owned.
    unsafe {
        SendMessageW(
            hwnd,
            WM_APP_RESTORE_TO_SHELL,
            0,
            &mut restore as *mut RestoreParams as LPARAM,
        );
        drop(Box::from_raw(wdata));
    }
    assert_eq!(state.mode(), ShellMode::Idle);
    // SAFETY: `hwnd` is a valid window owned by this thread.
    let style_restored = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    assert_ne!(
        style_restored & WS_CAPTION,
        0,
        "launcher style restores caption"
    );
    // SAFETY: `hwnd` is valid and `buf` has capacity `buf.len()` UTF-16 code units.
    let n2 = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) } as usize;
    assert_eq!(String::from_utf16_lossy(&buf[..n2]), "PeerParty");

    // SAFETY: Clearing GWLP_USERDATA prevents `wnd_proc` from accessing `state` after destruction.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        DestroyWindow(hwnd);
    }
}

#[test]
fn early_morph_flags_match_restore_when_already_visible() {
    let visible = early_morph_swp_flags(true);
    assert_eq!(
        visible,
        SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_NOACTIVATE
    );
    assert_eq!(visible & SWP_SHOWWINDOW, 0);
    let hidden = early_morph_swp_flags(false);
    assert_eq!(hidden, visible | SWP_SHOWWINDOW);

    let (fg_after, fg_flags) = early_morph_swp_target(true, true);
    assert_eq!(fg_after, HWND_TOP);
    assert_eq!(fg_flags, SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_NOACTIVATE);
    let (bg_after, bg_flags) = early_morph_swp_target(true, false);
    assert!(bg_after.is_null());
    assert_eq!(bg_flags, visible);
    let (hid_after, hid_flags) = early_morph_swp_target(false, true);
    assert!(hid_after.is_null());
    assert_eq!(hid_flags, hidden);
}

#[test]
fn clamp_restore_glide_rect_keeps_visible_window_and_rescues_unplugged_monitor() {
    let mon = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let work = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    // Window snapped to Monitor 1's left edge with a 7 px DWM shadow overhang stays exact.
    let snapped = RECT {
        left: -7,
        top: 0,
        right: 993,
        bottom: 640,
    };
    let kept = clamp_restore_glide_rect(snapped, mon, work);
    assert_eq!(
        (kept.left, kept.top, kept.right, kept.bottom),
        (-7, 0, 993, 640)
    );

    // Window from an unplugged Monitor 2 (off-screen to the right) clamps onto Monitor 1's work area.
    let vanished = RECT {
        left: 2100,
        top: 100,
        right: 3100,
        bottom: 740,
    };
    let rescued = clamp_restore_glide_rect(vanished, mon, work);
    assert_eq!(
        (rescued.left, rescued.top, rescued.right, rescued.bottom),
        (920, 100, 1920, 740)
    );

    // Unplugged Monitor 2 window whose 7 px shadow grazed Monitor 1 is still rescued.
    let grazed = RECT {
        left: 1913,
        top: 100,
        right: 2913,
        bottom: 740,
    };
    let rescued_grazed = clamp_restore_glide_rect(grazed, mon, work);
    assert_eq!(
        (
            rescued_grazed.left,
            rescued_grazed.top,
            rescued_grazed.right,
            rescued_grazed.bottom
        ),
        (920, 100, 1920, 740)
    );

    // Oversized window from an unplugged 4K display shrinks to fit a smaller surviving work area.
    let small_mon = RECT {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 720,
    };
    let small_work = RECT {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 680,
    };
    let huge = RECT {
        left: 2000,
        top: 50,
        right: 4400,
        bottom: 1450,
    };
    let shrunk = clamp_restore_glide_rect(huge, small_mon, small_work);
    assert_eq!(
        (shrunk.left, shrunk.top, shrunk.right, shrunk.bottom),
        (0, 0, 1280, 680)
    );

    // Negative-coordinate surviving monitor (left of primary) keeps visible windows and rescues vanished ones.
    let left_mon = RECT {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1080,
    };
    let left_work = RECT {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1040,
    };
    let on_left = RECT {
        left: -1500,
        top: 80,
        right: -500,
        bottom: 720,
    };
    let kept_left = clamp_restore_glide_rect(on_left, left_mon, left_work);
    assert_eq!(
        (
            kept_left.left,
            kept_left.top,
            kept_left.right,
            kept_left.bottom
        ),
        (-1500, 80, -500, 720)
    );
    let off_far_left = RECT {
        left: -3500,
        top: 80,
        right: -2500,
        bottom: 720,
    };
    let rescued_left = clamp_restore_glide_rect(off_far_left, left_mon, left_work);
    assert_eq!(
        (
            rescued_left.left,
            rescued_left.top,
            rescued_left.right,
            rescued_left.bottom
        ),
        (-1920, 80, -920, 720)
    );

    // Degenerate/inverted work area never panics.
    let bad_work = RECT {
        left: 100,
        top: 100,
        right: 100,
        bottom: 50,
    };
    let safe = clamp_restore_glide_rect(vanished, mon, bad_work);
    assert_eq!(
        (safe.left, safe.top, safe.right, safe.bottom),
        (2100, 100, 3100, 740)
    );
}

#[test]
fn resize_border_hittest_identifies_edges_corners_and_interior() {
    let wr = RECT {
        left: 100,
        top: 50,
        right: 1100,
        bottom: 750,
    };
    let border = 6;
    assert_eq!(
        wnd_proc::resize_border_hittest(102, 52, wr, border),
        Some(HTTOPLEFT as isize)
    );
    assert_eq!(
        wnd_proc::resize_border_hittest(1096, 52, wr, border),
        Some(HTTOPRIGHT as isize)
    );
    assert_eq!(
        wnd_proc::resize_border_hittest(102, 746, wr, border),
        Some(HTBOTTOMLEFT as isize)
    );
    assert_eq!(
        wnd_proc::resize_border_hittest(1096, 746, wr, border),
        Some(HTBOTTOMRIGHT as isize)
    );
    assert_eq!(
        wnd_proc::resize_border_hittest(102, 400, wr, border),
        Some(HTLEFT as isize)
    );
    assert_eq!(
        wnd_proc::resize_border_hittest(1096, 400, wr, border),
        Some(HTRIGHT as isize)
    );
    assert_eq!(
        wnd_proc::resize_border_hittest(500, 52, wr, border),
        Some(HTTOP as isize)
    );
    assert_eq!(
        wnd_proc::resize_border_hittest(500, 746, wr, border),
        Some(HTBOTTOM as isize)
    );
    assert_eq!(wnd_proc::resize_border_hittest(500, 400, wr, border), None);
}

#[test]
fn decode_utf16_char_handles_bmp_and_surrogate_pairs() {
    let mut sur = None;
    assert_eq!(
        wnd_proc::decode_utf16_char(&mut sur, b'A' as u16),
        Some('A')
    );
    assert_eq!(sur, None);

    // U+1F3AE GAME CONTROLLER = D83C DFAE
    assert_eq!(wnd_proc::decode_utf16_char(&mut sur, 0xD83C), None);
    assert_eq!(sur, Some(0xD83C));
    assert_eq!(
        wnd_proc::decode_utf16_char(&mut sur, 0xDFAE),
        Some('\u{1F3AE}')
    );
    assert_eq!(sur, None);

    // Lone low surrogate yields None without panicking.
    assert_eq!(wnd_proc::decode_utf16_char(&mut sur, 0xDFAE), None);
    assert_eq!(sur, None);
}

#[test]
fn glide_easing_and_rect_lerp_clamp_to_minimum_dimensions() {
    assert_eq!(session::ease_out_cubic(0.0), 0.0);
    assert_eq!(session::ease_out_cubic(1.0), 1.0);
    assert!((session::ease_out_cubic(0.5) - 0.875).abs() < 1e-6);

    let src = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let dst = RECT {
        left: 200,
        top: 100,
        right: 1400,
        bottom: 900,
    };
    assert_eq!(session::lerp_glide_rect(src, dst, 0.0), (0, 0, 1920, 1080));
    assert_eq!(
        session::lerp_glide_rect(src, dst, 1.0),
        (200, 100, 1200, 800)
    );

    // Tiny destination clamps width/height to MIN_W/MIN_H.
    let tiny = RECT {
        left: 100,
        top: 100,
        right: 300,
        bottom: 200,
    };
    assert_eq!(
        session::lerp_glide_rect(src, tiny, 1.0),
        (100, 100, MIN_W, MIN_H)
    );
}

#[test]
fn compute_idle_wait_ms_bounds_between_1ms_and_250ms_and_infinite_on_none() {
    let now = Instant::now();
    assert_eq!(compute_idle_wait_ms(None, now), u32::MAX);
    assert_eq!(compute_idle_wait_ms(Some(now), now), 1);
    assert_eq!(
        compute_idle_wait_ms(Some(now + Duration::from_millis(42)), now),
        42
    );
    assert_eq!(
        compute_idle_wait_ms(Some(now + Duration::from_secs(10)), now),
        250
    );
}
