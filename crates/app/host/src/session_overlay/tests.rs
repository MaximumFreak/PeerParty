use eframe::egui;

use super::super::*;
use super::input::map_desktop_pos_to_pane;
use super::unix_toast_hud::{
    UnixToastHudRenderer, blend_canvas_into_monitor_rgba, blit_canvas_into_monitor_rgba,
    unix_monitor_allows_toast, unix_monitor_toast_key, unix_monitor_toast_key_with_hud,
};
use peerparty_overlay as ui;

#[test]
fn map_desktop_pos_to_pane_handles_secondary_monitor_offset_and_dpi() {
    let r = Rect {
        left: 1920,
        top: 100,
        right: 2880,
        bottom: 1180,
    };
    let screen = egui::vec2(640.0, 720.0);
    // 960x1080 pane at ppp=1.5 -> 640x720 logical points.
    let pos = map_desktop_pos_to_pane(1920 + 480, 100 + 540, r, (960, 1080), 1.5, screen);
    assert!((pos.x - 320.0).abs() < 0.01);
    assert!((pos.y - 360.0).abs() < 0.01);
    // Out-of-pane coordinates clamp cleanly inside the pane's screen bounds.
    let clamped = map_desktop_pos_to_pane(0, 5000, r, (960, 1080), 1.5, screen);
    assert_eq!(clamped, egui::pos2(0.0, 719.0));
}

#[test]
fn blit_canvas_into_monitor_rgba_swizzles_bgra_and_clips_bounds() {
    let mut canvas = peerparty_gfx::raster::Canvas::new(2, 2);
    // BGRA u32: 0xAA_RR_GG_BB
    canvas.px = vec![0xFF_11_22_33, 0x80_44_55_66, 0xCC_77_88_99, 0x40_AA_BB_CC];
    let mut dst = vec![0u8; 4 * 3 * 4];
    // Blit at (3, 1) so right column clips cleanly against mon_w=4.
    blit_canvas_into_monitor_rgba(&mut dst, 4, 3, &canvas, 3, 1);
    let p0 = (4 + 3) * 4;
    assert_eq!(&dst[p0..p0 + 4], &[0x11, 0x22, 0x33, 0xFF]);
    let p1 = (2 * 4 + 3) * 4;
    assert_eq!(&dst[p1..p1 + 4], &[0x77, 0x88, 0x99, 0xCC]);
    // Untouched pixel stays transparent.
    assert_eq!(&dst[0..4], &[0, 0, 0, 0]);
}

#[test]
fn unix_monitor_allows_toast_suppresses_only_monitors_with_active_overlays() {
    // ShellUi on Monitor 0 suppresses Monitor 0 but allows cross-monitor toasts on Monitor 1.
    assert!(!unix_monitor_allows_toast(0, Some(0), None, None));
    assert!(unix_monitor_allows_toast(1, Some(0), None, None));
    // Standalone LayoutStudio on Monitor 1 suppresses Monitor 1 only.
    assert!(unix_monitor_allows_toast(0, None, Some(1), None));
    assert!(!unix_monitor_allows_toast(1, None, Some(1), None));
    // Compact Overlay on Monitor 1 suppresses Monitor 1.
    assert!(!unix_monitor_allows_toast(
        1,
        None,
        None,
        Some(OverlayOwner::Pane(1))
    ));
    // With no overlays open, toasts are allowed.
    assert!(unix_monitor_allows_toast(0, None, None, None));
}

#[test]
fn unix_monitor_toast_key_tracks_changes_and_expiry() {
    let pane = peerparty_protocol::session::PaneRect {
        x: 0,
        y: 0,
        width: 960,
        height: 1080,
    };
    assert_eq!(unix_monitor_toast_key(1920, 1080, 1.0, &[]), None);
    assert_eq!(
        unix_monitor_toast_key(
            0,
            1080,
            1.0,
            &[(1, pane, vec![("VSync updated".into(), "On".into())])]
        ),
        None
    );
    let k1 = unix_monitor_toast_key(
        1920,
        1080,
        1.0,
        &[(1, pane, vec![("VSync updated".into(), "On".into())])],
    );
    let k2 = unix_monitor_toast_key(
        1920,
        1080,
        1.0,
        &[(1, pane, vec![("VSync updated".into(), "On".into())])],
    );
    let k3 = unix_monitor_toast_key(
        1920,
        1080,
        1.0,
        &[(1, pane, vec![("VSync updated".into(), "Off".into())])],
    );
    assert!(k1.is_some());
    assert_eq!(k1, k2);
    assert_ne!(k1, k3);
    let k_gpu = unix_monitor_toast_key_with_hud(1920, 1080, 1.0, &[], Some((1, 2, 1)), true);
    let k_cpu = unix_monitor_toast_key_with_hud(1920, 1080, 1.0, &[], Some((1, 2, 1)), false);
    assert!(k_gpu.is_some() && k_cpu.is_some());
    assert_ne!(
        k_gpu, k_cpu,
        "switching between GPU egui and CPU fallback must invalidate toast key"
    );
}

#[test]
fn unix_toast_hud_renderer_tessellates_hud_and_toasts_with_cached_textures() {
    let mut renderer = UnixToastHudRenderer::default();
    let pane0 = peerparty_protocol::session::PaneRect {
        x: 0,
        y: 0,
        width: 960,
        height: 1080,
    };
    let pane1 = peerparty_protocol::session::PaneRect {
        x: 960,
        y: 0,
        width: 960,
        height: 1080,
    };
    let snap = perf::PerfSnapshot {
        copies: vec![perf::CopyPerf {
            index: 0,
            name: "Player 1".into(),
            pid: 1001,
            gone: false,
            fps: 60.0,
            frame_ms: 16.6,
            fps_1pct_low: 57.5,
            frame_ms_p99: 17.4,
            pacing_jitter_ms: 0.3,
            has_ring_perf: true,
            cpu_pct: 22.0,
            gpu_pct: Some(55.0),
            vram_mib: Some(2048),
            ram_mib: 3072,
            threads: 16,
            capture: perf::CaptureKind::GpuShared,
            api: "vulkan".into(),
            viewport: (960, 1080),
            render_scale: 100,
            monitor: 0,
            monitor_hz: 60,
            fps_history: vec![60.0, 59.8, 60.0],
            frame_ms_history: vec![16.6, 16.7, 16.6],
        }],
        ..Default::default()
    };
    let mut ov = ui::Overlay::new("Test".into());
    ov.toast("Controller connected", "Assigned to Player 2");

    // First render emits tessellated HUD + toast shapes and uploads the initial font atlas.
    let (layer1, mut delta1, raw_non_empty1) = renderer.render_monitor(
        super::unix_toast_hud::ToastMonitorFrame {
            mon_w: 1920,
            mon_h: 1080,
            scale: 1.0,
            time: 1.0,
            hud_panes: &[(0, pane0)],
            perf_snap: Some(&snap),
            pane_fps_caps: &[None],
            global_cap: 0,
            sync: StudioSync::Full,
            hud_mode: perf::PerfHudMode::Full,
            show_graph: true,
            upscale: true,
            toast_panes: &[(1, pane1)],
            need_snapshot: true,
        },
        |_, ui| ov.toasts_frame(ui),
    );
    let d1_non_empty = !delta1.is_empty();
    delta1.clear();
    assert!(
        layer1.as_ref().is_some_and(|l| !l.shapes.is_empty()),
        "initial GPU HUD+toast layer has shapes"
    );
    assert!(
        d1_non_empty && raw_non_empty1,
        "initial render uploads font atlas"
    );

    // Second pass lets egui's deferred `set_fonts` atlas settle; subsequent steady-state
    // ticks on an already-seeded monitor must emit zero texture uploads.
    let (_, mut settle_delta, _) = renderer.render_monitor(
        super::unix_toast_hud::ToastMonitorFrame {
            mon_w: 1920,
            mon_h: 1080,
            scale: 1.0,
            time: 1.25,
            hud_panes: &[(0, pane0)],
            perf_snap: Some(&snap),
            pane_fps_caps: &[None],
            global_cap: 0,
            sync: StudioSync::Full,
            hud_mode: perf::PerfHudMode::Full,
            show_graph: true,
            upscale: true,
            toast_panes: &[(1, pane1)],
            need_snapshot: false,
        },
        |_, ui| ov.toasts_frame(ui),
    );
    settle_delta.clear();

    let (layer2, mut delta2, raw_non_empty2) = renderer.render_monitor(
        super::unix_toast_hud::ToastMonitorFrame {
            mon_w: 1920,
            mon_h: 1080,
            scale: 1.0,
            time: 1.5,
            hud_panes: &[(0, pane0)],
            perf_snap: Some(&snap),
            pane_fps_caps: &[None],
            global_cap: 0,
            sync: StudioSync::Full,
            hud_mode: perf::PerfHudMode::Full,
            show_graph: true,
            upscale: true,
            toast_panes: &[(1, pane1)],
            need_snapshot: false,
        },
        |_, ui| ov.toasts_frame(ui),
    );
    let d2_empty = delta2.is_empty();
    delta2.clear();
    assert!(layer2.as_ref().is_some_and(|l| !l.shapes.is_empty()));
    assert!(
        d2_empty && !raw_non_empty2,
        "steady-state tick emits zero texture uploads"
    );

    // Requesting a snapshot (new/recreated monitor) re-emits the cached font atlas cleanly.
    let (layer3, mut delta3, _) = renderer.render_monitor(
        super::unix_toast_hud::ToastMonitorFrame {
            mon_w: 1920,
            mon_h: 1080,
            scale: 1.0,
            time: 2.0,
            hud_panes: &[(0, pane0)],
            perf_snap: Some(&snap),
            pane_fps_caps: &[None],
            global_cap: 0,
            sync: StudioSync::Full,
            hud_mode: perf::PerfHudMode::Compact,
            show_graph: false,
            upscale: true,
            toast_panes: &[],
            need_snapshot: true,
        },
        |_, _| None,
    );
    let d3_non_empty = !delta3.is_empty();
    delta3.clear();
    assert!(layer3.as_ref().is_some_and(|l| !l.shapes.is_empty()));
    assert!(
        d3_non_empty,
        "snapshot request re-emits canonical font atlas"
    );

    // Empty HUD + no active toasts produces None cleanly.
    let (empty_layer, mut empty_delta, _) = renderer.render_monitor(
        super::unix_toast_hud::ToastMonitorFrame {
            mon_w: 1920,
            mon_h: 1080,
            scale: 1.0,
            time: 2.5,
            hud_panes: &[],
            perf_snap: None,
            pane_fps_caps: &[],
            global_cap: 0,
            sync: StudioSync::Full,
            hud_mode: perf::PerfHudMode::Off,
            show_graph: false,
            upscale: true,
            toast_panes: &[],
            need_snapshot: false,
        },
        |_, _| None,
    );
    assert!(empty_layer.is_none());
    assert!(empty_delta.is_empty());
    empty_delta.clear();
}

#[test]
fn blend_canvas_into_monitor_rgba_preserves_underlying_pixels_and_blends_alpha() {
    let mut dst = vec![0u8; 2 * 2 * 4];
    // Pre-fill pixel (0, 0) with opaque blue RGBA.
    dst[0..4].copy_from_slice(&[0, 0, 200, 255]);
    let mut canvas = peerparty_gfx::raster::Canvas::new(2, 1);
    // Pixel 0: fully transparent (should preserve underlying blue).
    // Pixel 1: opaque red in BGRA u32 (0xFF_E0_10_20).
    canvas.px = vec![0x00_00_00_00, 0xFF_E0_10_20];
    blend_canvas_into_monitor_rgba(&mut dst, 2, 2, &canvas, 0, 0);
    assert_eq!(&dst[0..4], &[0, 0, 200, 255]);
    assert_eq!(&dst[4..8], &[0xE0, 0x10, 0x20, 255]);
    // Semi-transparent white (premultiplied ~50% alpha: 0x80_80_80_80) over pixel (0, 0).
    let mut half = peerparty_gfx::raster::Canvas::new(1, 1);
    half.px = vec![0x80_80_80_80];
    blend_canvas_into_monitor_rgba(&mut dst, 2, 2, &half, 0, 0);
    assert_eq!(dst[0], 0x80);
    assert_eq!(dst[1], 0x80);
    assert!(dst[2] > 200);
    assert_eq!(dst[3], 255);
}
