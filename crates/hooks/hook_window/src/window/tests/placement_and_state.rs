use super::*;

#[test]
fn dev_broadcast_interface_delivers_nonempty_paths_to_ansi_and_unicode_windows() {
    use std::cell::RefCell;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExA, CreateWindowExW, DefWindowProcA, DefWindowProcW, DestroyWindow,
        DispatchMessageW, GetMessageW, MSG, PostMessageW, RegisterClassA, RegisterClassW,
        WNDCLASSA, WNDCLASSW,
    };
    const WM_QUIT_TEST: u32 = 0x8001;
    type BroadcastEvent = (bool, usize, u32, [u8; 16], Vec<u8>);
    thread_local! {
        static GOT: RefCell<Vec<BroadcastEvent>> = const { RefCell::new(Vec::new()) };
    }
    // SAFETY: Caller ensures `l` is either 0 or points to a valid `DEV_BROADCAST_DEVICEINTERFACE` header.
    unsafe fn record(unicode: bool, w: usize, l: isize) {
        let mut guid = [0u8; 16];
        let mut dtype = 0u32;
        let mut name = Vec::new();
        if l != 0 {
            let p = l as *const u8;
            // SAFETY: Caller guaranteed `l` points to a readable broadcast header.
            let size = u32::from_le_bytes(unsafe { *(p as *const [u8; 4]) }) as usize;
            // SAFETY: `size >= 28` for `DEV_BROADCAST_DEVICEINTERFACE`.
            dtype = u32::from_le_bytes(unsafe { *(p.add(4) as *const [u8; 4]) });
            // SAFETY: `size >= 28` includes the 16-byte class GUID at offset 12.
            guid = unsafe { *(p.add(12) as *const [u8; 16]) };
            if size > 28 {
                // SAFETY: `p[28..size]` holds the interface name bytes per `dbcc_size`.
                name = unsafe { std::slice::from_raw_parts(p.add(28), size - 28) }.to_vec();
            }
        }
        GOT.with(|g| g.borrow_mut().push((unicode, w, dtype, guid, name)));
    }
    unsafe extern "system" fn proc_a(h: HWND, m: u32, w: usize, l: isize) -> isize {
        if m == WM_DEVICECHANGE {
            // SAFETY: `WM_DEVICECHANGE` delivers a valid broadcast pointer or 0 in `l`.
            unsafe { record(false, w, l) };
            return 1;
        }
        // SAFETY: Forwards unhandled messages to `DefWindowProcA`.
        unsafe { DefWindowProcA(h, m, w, l) }
    }
    unsafe extern "system" fn proc_w(h: HWND, m: u32, w: usize, l: isize) -> isize {
        if m == WM_DEVICECHANGE {
            // SAFETY: `WM_DEVICECHANGE` delivers a valid broadcast pointer or 0 in `l`.
            unsafe { record(true, w, l) };
            return 1;
        }
        // SAFETY: Forwards unhandled messages to `DefWindowProcW`.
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
    // SAFETY: `WNDCLASSA` is all-scalar/pointer POD so zero-initialization is valid.
    let mut wca: WNDCLASSA = unsafe { std::mem::zeroed() };
    wca.lpfnWndProc = Some(proc_a);
    wca.lpszClassName = cls_a.as_ptr();
    // SAFETY: `wca` is initialized with a NUL-terminated ANSI class name.
    unsafe { RegisterClassA(&wca) };
    // SAFETY: `WNDCLASSW` is all-scalar/pointer POD so zero-initialization is valid.
    let mut wcw: WNDCLASSW = unsafe { std::mem::zeroed() };
    wcw.lpfnWndProc = Some(proc_w);
    wcw.lpszClassName = cls_w.as_ptr();
    // SAFETY: `wcw` is initialized with a NUL-terminated UTF-16 class name.
    unsafe { RegisterClassW(&wcw) };
    // SAFETY: Creates the ANSI test window using the registered `PeerPartyDevChgTestA` class.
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
    // SAFETY: Creates the Unicode test window using the registered `PeerPartyDevChgTestW` class.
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
        // SAFETY: Posts the quit sentinel to the test thread's message loop.
        unsafe { PostMessageW(hw_raw as HWND, WM_QUIT_TEST, 0, 0) };
        res
    });
    // SAFETY: `MSG` is all-scalar POD so zero-initialization is valid.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: Pumps messages on the test thread until `WM_QUIT_TEST` arrives.
    while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
        if msg.message == WM_QUIT_TEST {
            break;
        }
        // SAFETY: Dispatches the message dequeued from this thread's queue.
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
    // SAFETY: Destroys the test windows created above.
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

#[test]
fn lookup_mode_list_returns_mode_and_len_without_cloning_vec() {
    let mut lists = std::collections::VecDeque::new();
    lists.push_back(((true, 0, r"\\.\display1".to_string()), vec![10, 25, 40]));
    lists.push_back(((false, 2, r"\\.\display1".to_string()), vec![7]));

    assert_eq!(
        display::lookup_mode_list(&lists, true, 0, r"\\.\display1", 1),
        Some((Some(25), 3))
    );
    assert_eq!(
        display::lookup_mode_list(&lists, true, 0, r"\\.\display1", 3),
        Some((None, 3))
    );
    assert_eq!(
        display::lookup_mode_list(&lists, false, 2, r"\\.\display1", 0),
        Some((Some(7), 1))
    );
    assert_eq!(
        display::lookup_mode_list(&lists, true, 2, r"\\.\display1", 0),
        None
    );
}

#[test]
fn classify_caller_path_uses_cached_system_prefixes() {
    let sys32 = r"c:\windows\system32\";
    let syswow64 = r"c:\windows\syswow64\";
    assert!(
        display::classify_caller_path(
            r"c:\windows\system32\driverstore\filerepository\nv\nvoglv64.dll",
            sys32,
            syswow64
        ) == display::Caller::Driver
    );
    assert!(
        display::classify_caller_path(r"c:\windows\system32\opengl32.dll", sys32, syswow64)
            == display::Caller::Passed
    );
    assert!(
        display::classify_caller_path(r"c:\windows\syswow64\user32.dll", sys32, syswow64)
            == display::Caller::Passed
    );
    assert!(
        display::classify_caller_path(r"c:\games\app\game.exe", sys32, syswow64)
            == display::Caller::Other
    );
}

#[test]
fn dialog_class_constant_matches_utf16_32770() {
    let expected: Vec<u16> = "#32770".encode_utf16().collect();
    assert_eq!(placement::DIALOG_CLASS.as_slice(), expected.as_slice());
}
