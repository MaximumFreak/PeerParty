//! Unit tests for `cursor`.

use super::*;
use peerparty_protocol::input_shm::{InputMode, VirtualMouse};

fn snap(cursor: (i32, i32), totals: (i32, i32)) -> InputSnapshot {
    InputSnapshot {
        mode: InputMode::Virtual,
        mouse: VirtualMouse {
            active: true,
            cursor_x: cursor.0,
            cursor_y: cursor.1,
            delta_x: totals.0,
            delta_y: totals.1,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// An aiming game puts its cursor in the middle each frame and reads the mouse's
/// motion from there; once it stops, the cursor returns to the live pointer (even
/// if a clip rect is active, as strategy/ARPG games confine visible cursors).
#[test]
fn a_game_that_recentres_reads_the_motion() {
    let t0 = Instant::now();
    let mut own = Own::default();
    assert_eq!(
        classify_set_cursor_pos(None, false, t0),
        (false, true),
        "first call is a one-shot warp"
    );
    assert_eq!(
        classify_set_cursor_pos(Some(t0), false, t0 + Duration::from_millis(16)),
        (true, true),
        "second frame call is recentering"
    );
    assert_eq!(
        classify_set_cursor_pos(
            Some(t0),
            false,
            t0 + RECENTER_WINDOW + Duration::from_millis(1)
        ),
        (false, true),
        "far-apart call is a one-shot warp"
    );
    // Synchronous burst (e.g. SDL3 WIN_SetCursorPos issuing 3 calls < 2ms apart)
    // must preserve existing recentering state without advancing last_set.
    assert_eq!(
        classify_set_cursor_pos(Some(t0), false, t0 + Duration::from_micros(50)),
        (false, false),
        "one-shot warp burst stays non-recentering"
    );
    assert_eq!(
        classify_set_cursor_pos(Some(t0), true, t0 + Duration::from_micros(50)),
        (true, false),
        "burst during active recentering preserves recentering"
    );
    assert_eq!(
        classify_set_cursor_pos(Some(t0), false, t0 + Duration::from_millis(16)),
        (true, true),
        "next-frame call enters recentering and advances last_set"
    );

    assert_eq!(
        position_with_live(&snap((10, 20), (100, 100)), None, &mut own, t0).0,
        (10, 20),
        "the session's mouse"
    );
    own.recentering = true;
    own.anchor = Some(Anchor {
        x: 640,
        y: 360,
        base: None,
        at: t0,
    });
    assert_eq!(
        position_with_live(&snap((10, 20), (100, 100)), None, &mut own, t0).0,
        (640, 360),
        "from where it put it"
    );
    assert_eq!(
        position_with_live(&snap((15, 20), (107, 95)), None, &mut own, t0).0,
        (647, 355),
        "moved by the motion since"
    );
    own.anchor = Some(Anchor {
        x: 640,
        y: 360,
        base: Some((107, 95)),
        at: t0,
    });
    assert_eq!(
        position_with_live(&snap((15, 20), (107, 95)), None, &mut own, t0).0,
        (640, 360)
    );
    let later = t0 + HELD_FOR + Duration::from_millis(1);
    // Even with a clip rect set, stopping recentering returns to live/session coords clamped to clip.
    own.clip = Some(RECT {
        left: 600,
        top: 300,
        right: 700,
        bottom: 400,
    });
    let (pos, expired) = position_with_live(
        &snap((15, 20), (200, 95)),
        Some((650, 350)),
        &mut own,
        later,
    );
    assert!(expired && !own.recentering);
    assert_eq!(pos, (650, 350), "live pointer inside clip");
    let (clamped, _) = position_with_live(&snap((15, 20), (0, 0)), Some((10, 20)), &mut own, later);
    assert_eq!(clamped, (600, 300), "live pointer clamped to clip");
}

/// A clip rect of the window's size off the window (where the game thinks its window
/// is) is moved onto it; one inside it, or of another size, is the game's.
#[test]
fn a_clip_off_the_window_of_its_size_is_moved_onto_it() {
    let r = |left, top, right, bottom| RECT {
        left,
        top,
        right,
        bottom,
    };
    let client = r(1720, 0, 3440, 1440);
    let s = shifted_clip(r(0, 0, 1720, 1440), client).unwrap();
    assert_eq!((s.left, s.top, s.right, s.bottom), (1720, 0, 3440, 1440));
    assert!(
        shifted_clip(r(1800, 100, 1900, 200), client).is_none(),
        "inside the window"
    );
    assert!(
        shifted_clip(r(0, 0, 800, 600), client).is_none(),
        "another size"
    );
    assert!(
        shifted_clip(r(1720, 0, 3440, 1440), client).is_none(),
        "already the window"
    );
}

/// 1x1 `ClipCursor` pointer locks (e.g. `winit`'s `CursorGrabMode::Locked`) are
/// detected as pointer locks; out-of-pane locks (including those derived from
/// `OFF_WINDOW = (-32000, -32000)` on an unentered pane) anchor to the pane center
/// instead of clamping to `(0, 0)`, while in-pane 1x1 locks stay at their lock point.
#[test]
fn pointer_lock_clip_centers_off_window_and_preserves_in_pane() {
    let r = |left, top, right, bottom| RECT {
        left,
        top,
        right,
        bottom,
    };
    let client = r(1720, 0, 3440, 1440);

    // Detection of 1x1 and 0-area pointer locks vs normal/inverted rects.
    assert!(is_pointer_lock_clip(r(2000, 400, 2001, 401)));
    assert!(is_pointer_lock_clip(r(2000, 400, 2000, 400)));
    assert!(!is_pointer_lock_clip(r(2000, 400, 2002, 401)));
    assert!(!is_pointer_lock_clip(r(2000, 400, 1999, 400)));
    assert!(!is_pointer_lock_clip(client));

    // OFF_WINDOW 1x1 lock from an unentered pane anchors to pane center.
    let (ox, oy) = super::super::kbm::OFF_WINDOW;
    let off_lock = r(ox, oy, ox + 1, oy + 1);
    let (fitted, pointer_lock, repositioned) = fit_clip_rect(off_lock, client);
    assert!(pointer_lock);
    assert!(repositioned);
    assert_eq!(
        (fitted.left, fitted.top, fitted.right, fitted.bottom),
        (2580, 720, 2581, 721)
    );
    let norm = normalize_clip_in_client(fitted, client).expect("valid client");
    assert!(
        (norm[0] - 0.5).abs() < 1e-4 && (norm[1] - 0.5).abs() < 1e-4,
        "centered lock normalizes near 0.5, not top-left: {norm:?}"
    );
    assert_eq!(clamp_clip((0, 0), Some(fitted)), (2580, 720));

    // In-pane 1x1 lock preserves the requested lock point and still marks pointer_lock.
    let in_pane = r(2150, 360, 2151, 361);
    let (fitted_in, pointer_lock_in, repositioned_in) = fit_clip_rect(in_pane, client);
    assert!(pointer_lock_in);
    assert!(!repositioned_in);
    assert_eq!(
        (
            fitted_in.left,
            fitted_in.top,
            fitted_in.right,
            fitted_in.bottom
        ),
        (2150, 360, 2151, 361)
    );
    let norm_in = normalize_clip_in_client(fitted_in, client).expect("valid client");
    assert!((norm_in[0] - 0.25).abs() < 1e-4);
    assert!((norm_in[1] - 0.25).abs() < 1e-4);

    // Full-window off-pane clip is shifted without setting pointer_lock.
    let (shifted, is_lock, was_moved) = fit_clip_rect(r(0, 0, 1720, 1440), client);
    assert!(!is_lock);
    assert!(was_moved);
    assert_eq!(
        (shifted.left, shifted.top, shifted.right, shifted.bottom),
        (1720, 0, 3440, 1440)
    );
}

#[test]
fn wine_one_shot_warp_updates_fast_mouse_without_calling_real_set_cursor_pos() {
    // Windows: virtual cursor updates FastMouseBlock; live OS front compositor calls real SetCursorPos.
    assert!(should_update_fast_mouse_on_warp(true, false));
    assert!(!should_update_fast_mouse_on_warp(false, false));
    assert!(should_call_real_set_cursor_pos(false, true, true, false));
    assert!(!should_call_real_set_cursor_pos(true, true, true, false));
    assert!(!should_call_real_set_cursor_pos(false, false, true, false));
    assert!(!should_call_real_set_cursor_pos(false, true, false, false));

    // Wine: always updates FastMouseBlock and never calls Wine's flickering SetCursorPos.
    assert!(should_update_fast_mouse_on_warp(false, true));
    assert!(should_update_fast_mouse_on_warp(true, true));
    assert!(!should_call_real_set_cursor_pos(false, true, true, true));
    assert!(!should_call_real_set_cursor_pos(true, true, true, true));

    // Virtual-cursor mode stores client-relative coordinates in FastMouseBlock.
    assert_eq!(
        fast_mouse_warp_coords(true, (1200, 300), Some((240, 300))),
        Some((240, 300))
    );
    assert_eq!(fast_mouse_warp_coords(true, (1200, 300), None), None);

    // Non-virtual-cursor mode (single-mouse Wine) stores screen coordinates directly,
    // matching the host's screen-space FastMouseBlock contract for panes not at (0, 0).
    assert_eq!(
        fast_mouse_warp_coords(false, (1200, 300), Some((240, 300))),
        Some((1200, 300))
    );
    assert_eq!(
        fast_mouse_warp_coords(false, (1200, 300), None),
        Some((1200, 300))
    );
}

#[test]
fn show_cursor_tracks_display_count() {
    let mut c = 0;
    assert_eq!(step_show_count(&mut c, false), (-1, true));
    assert_eq!(step_show_count(&mut c, false), (-2, true));
    assert_eq!(step_show_count(&mut c, true), (-1, true));
    assert_eq!(step_show_count(&mut c, true), (0, false));
    assert_eq!(step_show_count(&mut c, true), (1, false));
}

#[test]
fn cursor_info_is_windows_layout() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        (
            std::mem::size_of::<CursorInfo>(),
            std::mem::offset_of!(CursorInfo, pos)
        ),
        (24, 16)
    );
    #[cfg(target_pointer_width = "32")]
    assert_eq!(
        (
            std::mem::size_of::<CursorInfo>(),
            std::mem::offset_of!(CursorInfo, pos)
        ),
        (20, 12)
    );
}

#[test]
fn capture_cursor_bitmap_reads_standard_arrow() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDC_ARROW, LoadCursorW};
    // SAFETY: Loading the standard system cursor `IDC_ARROW` with null instance.
    let cur = unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) } as isize;
    assert_ne!(cur, 0);
    let (w, h, _hx, _hy, pixels) =
        capture_cursor_bitmap(cur).expect("captures system arrow cursor");
    assert!((16..=64).contains(&w) && (16..=64).contains(&h), "{w}x{h}");
    assert_eq!(pixels.len(), (w * h * 4) as usize);
    assert!(
        pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0),
        "at least some visible pixels"
    );
}

#[test]
fn forwarded_mouse_move_recentering_uses_anchor_relative_pos_and_packs_i16() {
    let snap = |cursor: (i32, i32), delta: (i32, i32)| InputSnapshot {
        mouse: peerparty_protocol::input_shm::VirtualMouse {
            active: true,
            cursor_x: cursor.0,
            cursor_y: cursor.1,
            delta_x: delta.0,
            delta_y: delta.1,
            ..Default::default()
        },
        ..Default::default()
    };
    let t0 = Instant::now();

    // Non-recentering returns (None, false) so on_forwarded_mouse_move uses live/virtual path.
    let mut own = Own::default();
    assert_eq!(
        recentered_move_screen_pos(&snap((50, 60), (10, 20)), &mut own, t0),
        (None, false)
    );

    // Active recentering returns anchor-relative screen coords matching GetCursorPos.
    own.recentering = true;
    own.anchor = Some(Anchor {
        x: 1920 + 640,
        y: 360,
        base: Some((100, 200)),
        at: t0,
    });
    assert_eq!(
        recentered_move_screen_pos(&snap((10, 20), (112, 195)), &mut own, t0),
        (Some((1920 + 652, 355)), false)
    );
    assert!(own.recentering);

    // Expired recentering clears own.recentering and signals (None, true).
    let later = t0 + HELD_FOR + Duration::from_millis(1);
    assert_eq!(
        recentered_move_screen_pos(&snap((10, 20), (130, 190)), &mut own, later),
        (None, true)
    );
    assert!(!own.recentering);

    // pack_mouse_lparam packs signed 16-bit client coordinates and clamps out-of-range values.
    let lp = pack_mouse_lparam(652, 355);
    assert_eq!((lp as u16 as i16, (lp >> 16) as u16 as i16), (652, 355));
    let neg = pack_mouse_lparam(-12, -34);
    assert_eq!((neg as u16 as i16, (neg >> 16) as u16 as i16), (-12, -34));
    let clamped = pack_mouse_lparam(50_000, -50_000);
    assert_eq!(
        (clamped as u16 as i16, (clamped >> 16) as u16 as i16),
        (i16::MAX, i16::MIN)
    );
}

#[test]
fn reset_anchor_base_prevents_delta_jump_after_inactive_motion() {
    let _turn = crate::overlay::test_turn();
    let t0 = Instant::now();
    {
        let mut own = crate::sys::lock(&STATE.own);
        own.recentering = true;
        own.anchor = Some(Anchor {
            x: 640,
            y: 360,
            base: Some((100, 200)),
            at: t0,
        });
        STATE.recentering.store(true, Ordering::Relaxed);
    }

    // Simulates overlay open / BlockAll / pane deactivation clearing the baseline.
    reset_anchor_base();

    // Accumulated delta while inactive (100 -> 450, 200 -> 50) must re-latch at (450, 50)
    // and report the anchor position (640, 360) instead of jumping by (+350, -150).
    let snap = InputSnapshot {
        mouse: peerparty_protocol::input_shm::VirtualMouse {
            active: true,
            delta_x: 450,
            delta_y: 50,
            ..Default::default()
        },
        ..Default::default()
    };
    let pos = {
        let mut own = crate::sys::lock(&STATE.own);
        assert!(own.recentering);
        assert_eq!(own.anchor.as_ref().and_then(|a| a.base), None);
        let res = recentered_move_screen_pos(&snap, &mut own, t0);
        own.recentering = false;
        own.anchor = None;
        STATE.recentering.store(false, Ordering::Relaxed);
        res
    };
    assert_eq!(pos, (Some((640, 360)), false));
}

#[test]
fn physical_cursor_pos_conversion_skips_errors_null_hwnd_and_off_window() {
    assert!(should_convert_physical_cursor_pos(1, (640, 360), true));
    assert!(!should_convert_physical_cursor_pos(0, (640, 360), true));
    assert!(!should_convert_physical_cursor_pos(1, (640, 360), false));
    assert!(!should_convert_physical_cursor_pos(
        1,
        super::super::kbm::OFF_WINDOW,
        true
    ));
}

#[test]
fn get_cursor_info_applies_virtual_visibility_and_shape() {
    // Host cursor hidden (flags=0), copy visible (show_count=0) with default shape:
    // sets CURSOR_SHOWING and preserves the OS cursor handle.
    assert_eq!(
        apply_virtual_cursor_info(0, 0x1234, 0x9999, 0, false, false, 0),
        (CURSOR_SHOWING, 0x1234)
    );
    // Host cursor hidden via SetCursor(NULL) (flags=0, hCursor=0), copy visible with
    // default shape: sets CURSOR_SHOWING and supplies the default arrow handle so
    // callers never observe CURSOR_SHOWING with a null hCursor.
    assert_eq!(
        apply_virtual_cursor_info(0, 0, 0x9999, 0, false, false, 0),
        (CURSOR_SHOWING, 0x9999)
    );
    // Copy explicitly set a custom cursor handle: replaces OS handle.
    assert_eq!(
        apply_virtual_cursor_info(0, 0x1234, 0x9999, 0, true, false, 0x5678),
        (CURSOR_SHOWING, 0x5678)
    );
    // Host cursor showing, copy hid via ShowCursor(FALSE) (show_count < 0):
    // clears CURSOR_SHOWING while preserving non-CURSOR_SHOWING flags.
    assert_eq!(
        apply_virtual_cursor_info(CURSOR_SHOWING | 2, 0x1234, 0x9999, -1, false, false, 0),
        (2, 0x1234)
    );
    // Copy set a custom cursor handle and also hid via ShowCursor(FALSE):
    // clears CURSOR_SHOWING and preserves the copy's own handle instead of leaking OS handle.
    assert_eq!(
        apply_virtual_cursor_info(CURSOR_SHOWING, 0x1234, 0x9999, -1, true, false, 0x5678),
        (0, 0x5678)
    );
    // Copy hid via SetCursor(NULL): clears CURSOR_SHOWING and zeroes hCursor.
    assert_eq!(
        apply_virtual_cursor_info(CURSOR_SHOWING, 0x1234, 0x9999, 0, true, true, 0),
        (0, 0)
    );
}
