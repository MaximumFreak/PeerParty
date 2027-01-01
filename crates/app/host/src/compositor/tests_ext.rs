use super::tests::HD;
use super::*;
use peerparty_protocol::session::{InstanceId, InstanceSpec};

#[cfg(unix)]
#[test]
fn unix_pane_projection_and_cursor_screen_map_multi_monitor_coordinates() {
    use peerparty_protocol::input_shm::{POINTER_COMPOSITOR_FRONT, POINTER_LIVE_OS};

    let _guard = peerparty_display::unix::input::TEST_LOCK.lock();
    let m0 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let m1 = MonitorBounds {
        x: 1280,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 144,
    };
    let c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1], 2);

    let p0 = c.pane_projection(0, true, true);
    assert_eq!(
        (p0.dest_x, p0.dest_y, p0.dest_w, p0.dest_h),
        (0, 0, 1280, 800)
    );
    assert_eq!(p0.flags, POINTER_LIVE_OS | POINTER_COMPOSITOR_FRONT);

    let p1 = c.pane_projection(1, true, false);
    assert_eq!(
        (p1.dest_x, p1.dest_y, p1.dest_w, p1.dest_h),
        (1280, 0, 1920, 1080)
    );
    assert_eq!(p1.flags, POINTER_LIVE_OS);

    // Desktop cursor on Monitor 1 at (1280 + 400, 300) maps to screen coords (1680, 300)
    // for Pane 1 (positioned at screen_pane(1) = (1280, 0)), matching Proton's GetWindowRect.
    peerparty_display::unix::input::record_cursor_pos(1680, 300);
    assert_eq!(c.cursor_screen(1), Some((1680, 300)));
    // Out-of-bounds desktop cursor for Monitor 0 clamps cleanly to Monitor 0's right edge.
    assert_eq!(c.cursor_screen(0), Some((1279, 300)));

    // Single-monitor horizontal split: Pane 1 sits at screen_pane(1) = (960, 0),
    // so desktop cursor (1200, 300) maps to screen coords (1200, 300) rather than
    // client-relative (240, 300).
    let split = CompositorWindow::new_multi(
        LayoutPreset::Horizontal,
        vec![MonitorBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            dpi: 96,
        }],
        2,
    );
    peerparty_display::unix::input::record_cursor_pos(1200, 300);
    assert_eq!(split.cursor_screen(1), Some((1200, 300)));
    assert_eq!(split.cursor_screen(0), Some((959, 300)));

    // Negative-origin secondary monitor (placed left of Monitor 0) preserves signed screen coords.
    let left_m1 = MonitorBounds {
        x: -1280,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let neg = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, left_m1], 2);
    peerparty_display::unix::input::record_cursor_pos(-900, 200);
    assert_eq!(neg.cursor_screen(1), Some((-900, 200)));
}

#[test]
fn reconcile_monitors_info_marks_reused_outputs_recreated_on_identity_change() {
    // 1. 2-monitor undock where Monitor 0 (HDMI-A-1) disconnects and eDP-1 promotes to index 0:
    //    remap is [None, Some(0)], so outputs[0] changes physical identity and must be marked
    //    in recreated_outputs so SessionHost invalidates stale overlay ownership & re-snapshots.
    let tv = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let deck = MonitorBounds {
        x: 1920,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let mut c2 = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![tv, deck], 2);
    c2.seed_monitor_names(&[
        MonitorInfo {
            bounds: tv,
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: true,
        },
        MonitorInfo {
            bounds: deck,
            name: "eDP-1".into(),
            refresh_hz: 90,
            primary: false,
        },
    ]);
    let deck_only = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    assert!(c2.reconcile_monitors_info(vec![MonitorInfo {
        bounds: deck_only,
        name: "eDP-1".into(),
        refresh_hz: 90,
        primary: true,
    }]));
    assert_eq!(c2.take_monitor_remap(), Some(vec![None, Some(0)]));
    let rec2 = c2.take_recreated_outputs();
    assert!(
        rec2.contains(&0),
        "reused Monitor 0 output must be marked recreated on identity change: {rec2:?}"
    );
    assert!(
        rec2.contains(&1),
        "vanished Monitor 1 output must be marked recreated: {rec2:?}"
    );

    // 2. 3-monitor middle disconnect with OS auto-compaction into identical (x, y, w, h):
    //    M2 compacts from (3840, 0) into M1's exact (1920, 0, 1920, 1080) bounds. Even though
    //    geom_shifted is false at index 1, identity changed (remap = [Some(0), None, Some(1)]),
    //    so outputs[1] must be torn down & marked recreated while outputs[0] stays untouched.
    let m0 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let m1 = MonitorBounds {
        x: 1920,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let m2 = MonitorBounds {
        x: 3840,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let mut c3 = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1, m2], 3);
    c3.seed_monitor_names(&[
        MonitorInfo {
            bounds: m0,
            name: "DP-1".into(),
            refresh_hz: 60,
            primary: true,
        },
        MonitorInfo {
            bounds: m1,
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: false,
        },
        MonitorInfo {
            bounds: m2,
            name: "DP-2".into(),
            refresh_hz: 120,
            primary: false,
        },
    ]);
    assert!(c3.reconcile_monitors_info(vec![
        MonitorInfo {
            bounds: m0,
            name: "DP-1".into(),
            refresh_hz: 60,
            primary: true
        },
        MonitorInfo {
            bounds: m1,
            name: "DP-2".into(),
            refresh_hz: 120,
            primary: false
        },
    ]));
    assert_eq!(c3.take_monitor_remap(), Some(vec![Some(0), None, Some(1)]));
    let rec3 = c3.take_recreated_outputs();
    assert!(
        !rec3.contains(&0),
        "unchanged Monitor 0 must not be marked recreated: {rec3:?}"
    );
    assert!(
        rec3.contains(&1),
        "compacted index 1 with new physical monitor must be recreated: {rec3:?}"
    );
    assert!(
        rec3.contains(&2),
        "vanished index 2 must be marked recreated: {rec3:?}"
    );
}

#[test]
fn pane_refresh_hz_tracks_mixed_hz_pane_moves_and_inplace_updates() {
    use peerparty_protocol::session::NormRect;

    let deck = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let tv = MonitorBounds {
        x: 1280,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let mut c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![deck, tv], 2);
    c.seed_monitor_names(&[
        MonitorInfo {
            bounds: deck,
            name: "eDP-1".into(),
            refresh_hz: 90,
            primary: true,
        },
        MonitorInfo {
            bounds: tv,
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: false,
        },
    ]);

    assert_eq!(c.pane_refresh_hz(0), 90);
    assert_eq!(c.pane_refresh_hz(1), 60);
    assert!(!c.take_refresh_hz_changed());

    // Moving Pane 0 onto Monitor 1 updates its hosting refresh rate to 60 Hz.
    let mut s0 = PaneSlot::new(NormRect {
        x: 0,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s0.monitor = 1;
    let mut s1 = PaneSlot::new(NormRect {
        x: 5_000,
        y: 0,
        w: 5_000,
        h: 10_000,
    });
    s1.monitor = 1;
    c.set_layout(LayoutPreset::Slots(vec![s0, s1]));
    assert_eq!(c.pane_refresh_hz(0), 60);
    assert_eq!(c.pane_refresh_hz(1), 60);

    // In-place refresh-rate change (e.g. Steam Deck QAM 90 Hz -> 40 Hz or Windows
    // display Hz switch) flags `take_refresh_hz_changed()` without recreating outputs
    // or returning a topology change.
    assert!(!c.reconcile_monitors_info(vec![
        MonitorInfo {
            bounds: deck,
            name: "eDP-1".into(),
            refresh_hz: 40,
            primary: true
        },
        MonitorInfo {
            bounds: tv,
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: false
        },
    ]));
    assert_eq!(c.monitor_refresh_hz(0), 40);
    assert!(
        c.take_refresh_hz_changed(),
        "in-place Hz change must flag refresh_hz_changed"
    );
    assert!(
        !c.take_refresh_hz_changed(),
        "take_refresh_hz_changed drains flag"
    );

    // Identical refresh rates are a no-op.
    assert!(!c.reconcile_monitors_info(vec![
        MonitorInfo {
            bounds: deck,
            name: "eDP-1".into(),
            refresh_hz: 40,
            primary: true
        },
        MonitorInfo {
            bounds: tv,
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: false
        },
    ]));
    assert!(!c.take_refresh_hz_changed());
}

#[test]
fn per_player_resolution_scale_overrides_virtual_size_independently() {
    let mut c = CompositorWindow::new(LayoutPreset::Horizontal, HD, 2);
    assert_eq!(c.pane_render_scale(0), 100);
    assert_eq!(c.pane_render_scale(1), 100);
    assert_eq!(c.virtual_size(0), Some((960, 1080)));
    assert_eq!(c.virtual_size(1), Some((960, 1080)));

    // Global scale applies to both players when no per-player override is set.
    c.set_quality(75, true);
    assert_eq!(c.pane_render_scale(0), 75);
    assert_eq!(c.pane_render_scale(1), 75);
    assert_eq!(c.virtual_size(0), Some((720, 810)));
    assert_eq!(c.virtual_size(1), Some((720, 810)));

    // Setting P1 to 100% and P2 to 50% scales each player's virtual resolution independently.
    c.set_pane_render_scale(0, Some(100));
    c.set_pane_render_scale(1, Some(50));
    assert_eq!(c.pane_render_scale_override(0), Some(100));
    assert_eq!(c.pane_render_scale_override(1), Some(50));
    assert_eq!(c.virtual_size(0), Some((960, 1080)));
    assert_eq!(c.virtual_size(1), Some((480, 540)));

    // 0 normalizes to native 100% (matching set_quality and resolve_render_scale_for),
    // while RENDER_SCALE_AUTO is preserved verbatim.
    c.set_pane_render_scale(0, Some(0));
    assert_eq!(c.pane_render_scale_override(0), Some(100));
    assert_eq!(c.pane_render_scale(0), 100);
    c.set_pane_render_scale(0, Some(peerparty_protocol::session::RENDER_SCALE_AUTO));
    assert_eq!(
        c.pane_render_scale_override(0),
        Some(peerparty_protocol::session::RENDER_SCALE_AUTO)
    );

    // Clearing P1 restores global 75%; clearing all resets both to global.
    c.set_pane_render_scale(0, None);
    assert_eq!(c.pane_render_scale(0), 75);
    assert_eq!(c.pane_render_scale(1), 50);
    c.clear_pane_render_scales();
    assert_eq!(c.pane_render_scale(0), 75);
    assert_eq!(c.pane_render_scale(1), 75);
}

#[cfg(unix)]
#[test]
fn unix_map_pane_client_maps_p2_clicks_and_rejects_out_of_pane_clicks() {
    let deck = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let c = CompositorWindow::new(LayoutPreset::Horizontal, deck, 2);
    // P1 pane is [0..640, 0..800], P2 pane is [640..1280, 0..800].
    assert_eq!(
        c.map_unix_pane_client(0, 0, 320, 400, true),
        Some((320, 400))
    );
    assert_eq!(
        c.map_unix_pane_client(1, 0, 960, 400, true),
        Some((320, 400))
    );
    assert_eq!(c.map_unix_pane_client(1, 0, 640, 0, true), Some((0, 0)));
    // Clicking inside P1's pane must not pass `require_on_frames` for P2.
    assert_eq!(c.map_unix_pane_client(1, 0, 320, 400, true), None);
    // Hover/motion without `require_on_frames` clamps cleanly to P2's left edge.
    assert_eq!(
        c.map_unix_pane_client(1, 0, 320, 400, false),
        Some((0, 400))
    );
    // Wrong monitor returns None.
    assert_eq!(c.map_unix_pane_client(1, 1, 960, 400, true), None);
}

#[test]
fn compute_fit_rotated_aspect_crops_internal_letterbox_and_zooms_on_fill() {
    use peerparty_protocol::session::VirtualAspect;
    // 2P side-by-side pane on 1280x800: 640x800 pane receiving a 640x800 frame that
    // internally letterboxes a 16:9 image (640x360 active region, 220px black bars top/bottom).
    let pane = PaneRect {
        x: 0,
        y: 0,
        width: 640,
        height: 800,
    };
    let ratio_16_9 = VirtualAspect::Ratio { num: 16, den: 9 };

    // Auto (MatchPane) leaves full UVs untouched when src == pane.
    let (dest_auto, uv_auto) =
        compute_fit_rotated_aspect(pane, 640, 800, PaneFit::Fill, 0, VirtualAspect::MatchPane);
    assert_eq!(dest_auto, pane);
    assert_eq!(uv_auto, [0.0, 0.0, 1.0, 1.0]);

    // Ratio 16:9 + Scale Fit: crops out the internal letterbox bars in UV (v in 0.275..0.725)
    // and places the 16:9 picture centered at 640x360 inside the 640x800 pane.
    let (dest_fit, uv_fit) =
        compute_fit_rotated_aspect(pane, 640, 800, PaneFit::Fit, 0, ratio_16_9);
    assert_eq!(
        dest_fit,
        PaneRect {
            x: 0,
            y: 220,
            width: 640,
            height: 360
        }
    );
    assert!((uv_fit[0] - 0.0).abs() < 1e-4);
    assert!((uv_fit[1] - 0.275).abs() < 1e-4);
    assert!((uv_fit[2] - 1.0).abs() < 1e-4);
    assert!((uv_fit[3] - 0.725).abs() < 1e-4);

    // Ratio 16:9 + Scale Crop (Fill): zooms the 640x360 active picture to fill the 640x800
    // pane edge-to-edge by cropping left/right equally (u in 0.275..0.725, v in 0.275..0.725).
    let (dest_fill, uv_fill) =
        compute_fit_rotated_aspect(pane, 640, 800, PaneFit::Fill, 0, ratio_16_9);
    assert_eq!(dest_fill, pane);
    assert!((uv_fill[0] - 0.275).abs() < 1e-4);
    assert!((uv_fill[1] - 0.275).abs() < 1e-4);
    assert!((uv_fill[2] - 0.725).abs() < 1e-4);
    assert!((uv_fill[3] - 0.725).abs() < 1e-4);

    // Mouse click at the center of the zoomed pane maps to the center of the 640x800 source.
    assert_eq!(
        map_point_to_source_uv_rotated(320, 400, dest_fill, uv_fill, 640, 800, 0),
        Some((320, 400))
    );
    // Top-left corner of the zoomed pane maps to the top-left of the cropped active region.
    assert_eq!(
        map_point_to_source_uv_rotated(0, 0, dest_fill, uv_fill, 640, 800, 0),
        Some((176, 220))
    );

    // Ratio 16:9 + Scale Stretch: stretches the 640x360 active region to fill 640x800.
    let (dest_stretch, uv_stretch) =
        compute_fit_rotated_aspect(pane, 640, 800, PaneFit::Stretch, 0, ratio_16_9);
    assert_eq!(dest_stretch, pane);
    assert!((uv_stretch[0] - 0.0).abs() < 1e-4);
    assert!((uv_stretch[1] - 0.275).abs() < 1e-4);
    assert!((uv_stretch[2] - 1.0).abs() < 1e-4);
    assert!((uv_stretch[3] - 0.725).abs() < 1e-4);

    // When the game already honors the 16:9 virtual resize (640x360), no extra vertical crop occurs.
    let (dest_native, uv_native) =
        compute_fit_rotated_aspect(pane, 640, 360, PaneFit::Fill, 0, ratio_16_9);
    assert_eq!(dest_native, pane);
    assert!((uv_native[0] - 0.275).abs() < 1e-4);
    assert!((uv_native[1] - 0.0).abs() < 1e-4);
    assert!((uv_native[2] - 0.725).abs() < 1e-4);
    assert!((uv_native[3] - 1.0).abs() < 1e-4);
}

#[test]
fn shared_stage_preview_routing_tracks_host_and_target_across_monitors() {
    let mon0 = HD;
    let mon1 = MonitorBounds { x: 1920, ..HD };
    let mon2 = MonitorBounds { x: 3840, ..HD };
    let mut c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![mon0, mon1, mon2], 3);
    let instances: Vec<InstanceConn> = (0..3)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();

    // Initially no monitor is previewing another.
    for m in 0..3 {
        assert!(!c.is_previewing_other_monitor(m));
        assert_eq!(c.stage_target_monitor(m), m);
        assert_eq!(c.preview_host_for(m), None);
    }

    // Monitor 0 previews Monitor 2.
    c.set_stage_monitor_on(0, Some(2), &instances);
    assert!(c.is_previewing_other_monitor(0));
    assert!(!c.is_previewing_other_monitor(1));
    assert!(!c.is_previewing_other_monitor(2));
    assert_eq!(c.stage_target_monitor(0), 2);
    assert_eq!(c.stage_target_monitor(1), 1);
    assert_eq!(c.stage_target_monitor(2), 2);
    assert_eq!(c.preview_host_for(2), Some(0));
    assert_eq!(c.preview_host_for(0), None);
    assert_eq!(c.preview_host_for(1), None);

    // Switching preview host from Monitor 0 to Monitor 1 previewing Monitor 0 updates both.
    c.set_stage_monitor_on(1, Some(0), &instances);
    assert!(!c.is_previewing_other_monitor(0));
    assert!(c.is_previewing_other_monitor(1));
    assert_eq!(c.stage_target_monitor(0), 0);
    assert_eq!(c.stage_target_monitor(1), 0);
    assert_eq!(c.preview_host_for(0), Some(1));
    assert_eq!(c.preview_host_for(2), None);

    // Selecting self (Some(1) on host 1) or None clears the stage preview cleanly.
    c.set_stage_monitor_on(1, Some(1), &instances);
    assert_eq!(c.stage_monitor(), None);
    for m in 0..3 {
        assert!(!c.is_previewing_other_monitor(m));
        assert_eq!(c.stage_target_monitor(m), m);
        assert_eq!(c.preview_host_for(m), None);
    }
}

#[test]
fn shared_click_focus_respects_monitor_permissions_and_live_state() {
    let mon0 = HD;
    let mon1 = MonitorBounds { x: 1920, ..HD };
    let c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![mon0, mon1], 2);
    let mut instances: Vec<InstanceConn> = (0..2)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();

    // Clicking P2 on Monitor 1 switches focus from P1 when mouse forwarding and click-focus allow it.
    assert_eq!(
        c.try_click_focus(1, (500, 500), 0, true, &[true, true], &instances),
        Some(1)
    );
    // Clicking already-focused pane is a no-op.
    assert_eq!(
        c.try_click_focus(0, (500, 500), 0, true, &[true, true], &instances),
        None
    );
    // Disabled mouse forwarding or disallowed click-focus blocks the switch.
    assert_eq!(
        c.try_click_focus(1, (500, 500), 0, false, &[true, true], &instances),
        None
    );
    assert_eq!(
        c.try_click_focus(1, (500, 500), 0, true, &[true, false], &instances),
        None
    );
    // Out-of-bounds monitor or dead instance never takes focus.
    assert_eq!(
        c.try_click_focus(2, (500, 500), 0, true, &[true, true], &instances),
        None
    );
    instances[1].mark_gone();
    assert_eq!(
        c.try_click_focus(1, (500, 500), 0, true, &[true, true], &instances),
        None
    );
}

#[cfg(unix)]
#[test]
fn unix_forward_input_releases_held_keys_and_buttons_when_forwarding_pauses() {
    let mut c = CompositorWindow::new_multi(LayoutPreset::Single, vec![HD], 1);
    let instances = vec![InstanceConn::detached(InstanceSpec::solo(InstanceId(0), 0))];
    c.platform.unix_pressed_keys.push((0x57, 0)); // VK_W
    c.platform
        .unix_pressed_buttons
        .push((peerparty_protocol::input_shm::MOUSE_LEFT, 0, 100, 100));

    // Pausing keyboard forwarding drains held keys even with no queued events, while
    // leaving held mouse buttons intact.
    assert_eq!(c.forward_input(0, false, true, &[true], &instances), None);
    assert!(c.platform.unix_pressed_keys.is_empty());
    assert_eq!(c.platform.unix_pressed_buttons.len(), 1);

    // Pausing mouse forwarding drains held mouse buttons even with no queued events.
    assert_eq!(c.forward_input(0, true, false, &[true], &instances), None);
    assert!(c.platform.unix_pressed_buttons.is_empty());
}
