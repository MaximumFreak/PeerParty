//! Unit tests for `video::gl`.

use super::*;

#[test]
fn should_bypass_dwm_flush_requires_pacing_and_active_gl() {
    assert!(!should_bypass_dwm_flush(false, false));
    assert!(!should_bypass_dwm_flush(false, true));
    assert!(!should_bypass_dwm_flush(true, false));
    assert!(should_bypass_dwm_flush(true, true));
}

#[test]
fn rect_size_clamps_inverted_and_overflowing_rects() {
    assert_eq!(rect_size(0, 0, 1280, 720), (1280, 720));
    assert_eq!(rect_size(100, 50, 50, 10), (0, 0));
    assert_eq!(rect_size(-10, -20, 10, 20), (20, 40));
    assert_eq!(rect_size(i32::MIN, 0, i32::MAX, 0), (i32::MAX as u32, 0));
}

#[test]
fn swap_guard_resets_reentrancy_flag_on_unwind() {
    let res = std::panic::catch_unwind(|| {
        let _ = swapping(0, || -> i32 { panic!("boom") });
    });
    assert!(res.is_err());
    assert!(
        !IN_SWAP.with(|s| s.get()),
        "IN_SWAP must be cleared even when real swap panics"
    );
}

#[test]
fn should_capture_gl_skips_when_dmabuf_active() {
    assert!(!should_capture_gl(false, false));
    assert!(!should_capture_gl(false, true));
    assert!(should_capture_gl(true, false));
    assert!(!should_capture_gl(true, true));
}

#[test]
fn desired_swap_interval_suppresses_and_restores_vsync() {
    let mut saved = None;
    let mut suppressed = false;
    // Game has VSync on (1) and PeerParty pacing starts -> suppress to 0.
    assert_eq!(
        desired_swap_interval(true, Some(1), &mut saved, &mut suppressed),
        Some(0)
    );
    assert_eq!(saved, Some(1));
    assert!(suppressed);
    // Subsequent frame already at 0 -> no-op.
    assert_eq!(
        desired_swap_interval(true, Some(0), &mut saved, &mut suppressed),
        None
    );
    // Game changes VSync to 2 while pacing is still active -> re-suppress and update saved.
    assert_eq!(
        desired_swap_interval(true, Some(2), &mut saved, &mut suppressed),
        Some(0)
    );
    assert_eq!(saved, Some(2));
    // Pacing stops -> restore 2.
    assert_eq!(
        desired_swap_interval(false, Some(0), &mut saved, &mut suppressed),
        Some(2)
    );
    assert_eq!(saved, None);
    assert!(!suppressed);
    // Further frames with pacing off -> no-op.
    assert_eq!(
        desired_swap_interval(false, Some(2), &mut saved, &mut suppressed),
        None
    );
}

#[test]
fn desired_swap_interval_respects_vsync_off_and_missing_getter() {
    let mut saved = None;
    let mut suppressed = false;
    // Game already has VSync off -> never touch swap interval.
    assert_eq!(
        desired_swap_interval(true, Some(0), &mut saved, &mut suppressed),
        None
    );
    assert!(!suppressed);
    assert_eq!(
        desired_swap_interval(false, Some(0), &mut saved, &mut suppressed),
        None
    );

    // Driver lacks wglGetSwapIntervalEXT -> suppress once, do not spam, do not guess restore.
    assert_eq!(
        desired_swap_interval(true, None, &mut saved, &mut suppressed),
        Some(0)
    );
    assert_eq!(
        desired_swap_interval(true, None, &mut saved, &mut suppressed),
        None
    );
    assert_eq!(
        desired_swap_interval(false, None, &mut saved, &mut suppressed),
        None
    );
    assert!(!suppressed);
}

#[test]
fn check_gl_skip_swap_defaults_on_and_respects_opt_out() {
    assert!(check_gl_skip_swap(None));
    assert!(check_gl_skip_swap(Some("")));
    assert!(check_gl_skip_swap(Some("1")));
    assert!(check_gl_skip_swap(Some("on")));
    assert!(check_gl_skip_swap(Some("true")));
    assert!(check_gl_skip_swap(Some("yes")));
    assert!(!check_gl_skip_swap(Some("0")));
    assert!(!check_gl_skip_swap(Some("false")));
    assert!(!check_gl_skip_swap(Some("off")));
    assert!(!check_gl_skip_swap(Some("no")));
    assert!(!check_gl_skip_swap(Some(" FALSE ")));
}

#[test]
fn should_skip_real_swap_enforces_capture_compositor_pacing_resize_and_keepalive() {
    let dims = Some((1280, 720));
    let base = SkipRealSwapParams {
        skip_enabled: true,
        captured_gpu: true,
        compositor_live: true,
        pacing_wanted: true,
        game_swap_interval: None,
        size: dims,
        last_real_swap_size: dims,
        skipped_since_real: 0,
    };
    // Steady-state captured frame with live compositor and PeerParty pacing -> skip.
    assert!(should_skip_real_swap(base));
    // Opt-out env var -> do not skip.
    assert!(!should_skip_real_swap(SkipRealSwapParams {
        skip_enabled: false,
        ..base
    }));
    // Capture did not succeed this frame (busy slot / readback / Zink) -> do not skip.
    assert!(!should_skip_real_swap(SkipRealSwapParams {
        captured_gpu: false,
        ..base
    }));
    // Compositor not live -> do not skip.
    assert!(!should_skip_real_swap(SkipRealSwapParams {
        compositor_live: false,
        ..base
    }));
    // Pacing off and game VSync on or unknown -> do not skip (prevents 5000 FPS spin).
    assert!(!should_skip_real_swap(SkipRealSwapParams {
        pacing_wanted: false,
        game_swap_interval: Some(1),
        ..base
    }));
    assert!(!should_skip_real_swap(SkipRealSwapParams {
        pacing_wanted: false,
        game_swap_interval: None,
        ..base
    }));
    // Pacing off but game explicitly has VSync off (0) -> safe to skip.
    assert!(should_skip_real_swap(SkipRealSwapParams {
        pacing_wanted: false,
        game_swap_interval: Some(0),
        ..base
    }));
    // First frame (no prior real swap) or resize -> force real swap so ICD reallocates.
    assert!(!should_skip_real_swap(SkipRealSwapParams {
        last_real_swap_size: None,
        ..base
    }));
    assert!(!should_skip_real_swap(SkipRealSwapParams {
        size: Some((1920, 1080)),
        ..base
    }));
    assert!(!should_skip_real_swap(SkipRealSwapParams {
        size: Some((0, 720)),
        last_real_swap_size: Some((0, 720)),
        ..base
    }));
    assert!(!should_skip_real_swap(SkipRealSwapParams {
        size: None,
        ..base
    }));
    // Periodic keepalive: allow skipping frames 1..59, force real swap on 60th.
    assert!(should_skip_real_swap(SkipRealSwapParams {
        skipped_since_real: KEEPALIVE_SWAP_INTERVAL - 2,
        ..base
    }));
    assert!(!should_skip_real_swap(SkipRealSwapParams {
        skipped_since_real: KEEPALIVE_SWAP_INTERVAL - 1,
        ..base
    }));
}

#[test]
fn should_evict_gone_runs_on_miss_or_interval() {
    assert!(should_evict_gone(true, 1));
    assert!(should_evict_gone(true, 7));
    assert!(should_evict_gone(false, 0));
    assert!(!should_evict_gone(false, 1));
    assert!(!should_evict_gone(false, EVICT_CHECK_INTERVAL - 1));
    assert!(should_evict_gone(false, EVICT_CHECK_INTERVAL));
}

#[test]
fn ctx_table_lookup_lru_eviction_and_dead_window_sweep() {
    let mut table = CtxTable::new();
    assert!(table.is_empty());

    // CtxKey prefers hwnd when non-zero, else dc.
    assert_eq!(CtxKey::of(0x10, 0x200), CtxKey::Hwnd(0x200));
    assert_eq!(CtxKey::of(0x10, 0), CtxKey::Dc(0x10));

    // Fill up to MAX_CTX entries.
    for i in 1..=MAX_CTX {
        assert_eq!(table.insert(CtxKey::Hwnd(i), i * 10), None);
    }
    // Touch entry 1 so entry 2 becomes the least recently used.
    assert_eq!(table.get_mut(CtxKey::Hwnd(1)).copied(), Some(10));
    // Inserting a new entry evicts entry 2 (oldest untouched), not entry 1.
    assert_eq!(table.insert(CtxKey::Hwnd(99), 990), Some(20));
    assert!(table.contains(CtxKey::Hwnd(1)));
    assert!(!table.contains(CtxKey::Hwnd(2)));
    assert!(table.contains(CtxKey::Hwnd(99)));

    // Dead-window sweep removes only matching entries.
    let removed = table.remove_where(|v| *v >= 70);
    assert!(removed.contains(&70));
    assert!(removed.contains(&80));
    assert!(removed.contains(&990));
    assert!(!table.contains(CtxKey::Hwnd(99)));
    assert!(table.contains(CtxKey::Hwnd(1)));

    // Direct removal returns the entry once.
    assert_eq!(table.remove(CtxKey::Hwnd(1)), Some(10));
    assert_eq!(table.remove(CtxKey::Hwnd(1)), None);
}

#[test]
fn on_swap_yields_when_higher_layer_api_owns_same_hwnd() {
    use windows_sys::Win32::Graphics::Gdi::{GetDC, ReleaseDC};

    let _turn = super::super::capture::tests::scoped_capture_test();
    let (_map, name) = super::super::capture::tests::session_ring();
    super::super::capture::configure(true, Some(&name), None);

    let win = super::super::com::HiddenWindow::new().expect("hidden test window");
    let hwnd = win.0 as usize;
    // SAFETY: `win.0` is a valid live window handle.
    let dc = unsafe { GetDC(win.0) };
    assert!(!dc.is_null(), "GetDC on hidden window");

    super::super::note_higher_layer_present(hwnd, "d3d11");
    super::super::report_viewport(960, 1080, hwnd, "d3d11");

    let outcome = on_swap(dc as usize);
    assert_eq!(
        outcome,
        SwapOutcome {
            handled: false,
            skip_real: false,
        },
        "OpenGL swap must yield to active D3D11 capture on the same hwnd"
    );
    assert!(
        super::super::capture::published().is_none(),
        "OpenGL must not publish a competing capture generation"
    );
    assert_eq!(
        *crate::sys::lock(&super::super::VIDEO.last_viewport),
        (960, 1080, hwnd, "d3d11"),
        "OpenGL must not overwrite active D3D11 viewport reporting"
    );

    // SAFETY: `dc` was obtained from `GetDC(win.0)` above.
    unsafe { ReleaseDC(win.0, dc) };
    drop(win);
    super::super::window_destroyed(hwnd);
    assert_eq!(
        super::super::higher_layer_presents(hwnd),
        None,
        "destroyed window releases higher-layer suppression"
    );
}

#[test]
fn allow_gl_skip_swap_disables_skipping_when_obs_loaded() {
    assert!(allow_gl_skip_swap(true, false));
    assert!(!allow_gl_skip_swap(true, true));
    assert!(!allow_gl_skip_swap(false, false));
    assert!(!allow_gl_skip_swap(false, true));
}

#[test]
fn should_check_obs_probes_immediately_then_throttles() {
    assert!(should_check_obs(0));
    assert!(!should_check_obs(1));
    assert!(!should_check_obs(OBS_CHECK_INTERVAL - 1));
    assert!(should_check_obs(OBS_CHECK_INTERVAL));
    assert!(!should_check_obs(OBS_CHECK_INTERVAL + 1));
    assert!(should_check_obs(OBS_CHECK_INTERVAL * 2));
}

#[test]
fn teardown_dc_candidate_rejects_destroyed_window_dc() {
    // Destroyed window must never fall back to stale cached DC.
    assert_eq!(teardown_dc_candidate(0x100, 0x10, false, 0), (0, None));
    // Live window prefers fresh GetDC handle and tracks hwnd for ReleaseDC.
    assert_eq!(
        teardown_dc_candidate(0x100, 0x10, true, 0x20),
        (0x20, Some(0x100))
    );
    // Live window falls back to cached DC only when GetDC returned 0.
    assert_eq!(teardown_dc_candidate(0x100, 0x10, true, 0), (0x10, None));
    // Windowless DC (hwnd == 0) uses cached DC directly.
    assert_eq!(teardown_dc_candidate(0, 0x10, false, 0), (0x10, None));
}

#[test]
fn detach_capture_for_context_clears_matching_game_ctx_and_skips_private_ctx() {
    let mk = |dc: usize, hwnd: usize, ctx: usize, capture_ctx: usize| Ctx {
        dc,
        hwnd,
        ctx,
        capture_ctx,
        tex: 0,
        size: (0, 0),
        seq: None,
        capture: Some(None),
        readback: Some(None),
        last_real_swap_size: Some((1280, 720)),
        skipped_since_real: 5,
    };
    let mut table = CtxTable::new();
    table.insert(CtxKey::Hwnd(0x100), mk(0x10, 0x100, 0, 0xAAA));
    table.insert(CtxKey::Hwnd(0x200), mk(0x20, 0x200, 0x999, 0xAAA));
    table.insert(CtxKey::Hwnd(0x300), mk(0x30, 0x300, 0xBBB, 0xBBB));
    table.insert(CtxKey::Hwnd(0x400), mk(0x40, 0x400, 0, 0xCCC));

    // Zero handle is a no-op.
    assert!(detach_capture_for_context(&mut table, 0).is_empty());

    // Deleting game context 0xAAA clears capture_ctx and cached tombstones on both
    // windows that used it, without touching PeerParty's private context or 0xCCC.
    let detached = detach_capture_for_context(&mut table, 0xAAA);
    assert!(detached.is_empty());

    let c1 = table.peek_mut(CtxKey::Hwnd(0x100)).unwrap();
    assert_eq!(c1.capture_ctx, 0);
    assert!(c1.capture.is_none());
    assert!(c1.readback.is_none());

    let c2 = table.peek_mut(CtxKey::Hwnd(0x200)).unwrap();
    assert_eq!(c2.ctx, 0x999);
    assert_eq!(c2.capture_ctx, 0);
    assert!(c2.capture.is_none());
    assert!(c2.readback.is_none());

    // Deleting PeerParty's own private context 0xBBB via hook is ignored.
    let _ = detach_capture_for_context(&mut table, 0xBBB);
    let c3 = table.peek_mut(CtxKey::Hwnd(0x300)).unwrap();
    assert_eq!(c3.capture_ctx, 0xBBB);
    assert!(c3.capture.is_some());

    // Unrelated game context 0xCCC is untouched.
    let c4 = table.peek_mut(CtxKey::Hwnd(0x400)).unwrap();
    assert_eq!(c4.capture_ctx, 0xCCC);
    assert!(c4.capture.is_some());
}
