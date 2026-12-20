use super::geometry::dwm_thumbnail_visible;
use super::*;
use peerparty_launcher_rt::display::in_order;
use peerparty_protocol::ipc::HostMsg;
use peerparty_protocol::session::{InstanceId, InstanceSpec};

fn r(x: i32, y: i32, width: u32, height: u32) -> PaneRect {
    PaneRect {
        x,
        y,
        width,
        height,
    }
}

const HD: MonitorBounds = MonitorBounds {
    x: 0,
    y: 0,
    width: 1920,
    height: 1080,
    dpi: 96,
};

/// `--monitor`'s numbers: the main monitor 1, the rest left to right, then top down.
#[test]
fn monitors_numbered_main_first_then_left_to_right() {
    let at = |x: i32, y: i32| MonitorBounds { x, y, ..HD };
    let found = vec![
        (false, at(1920, 0)),
        (false, at(-1920, 0)),
        (true, at(0, 0)),
        (false, at(0, -1080)),
    ];
    let v = in_order(found);
    assert_eq!(
        v.iter().map(|b| (b.x, b.y)).collect::<Vec<_>>(),
        [(0, 0), (-1920, 0), (0, -1080), (1920, 0)]
    );
    assert!(
        !MonitorBounds::all().is_empty(),
        "always one, the main one at least"
    );
    let (main, why) = MonitorBounds::numbered(Some(99));
    assert_eq!(main, MonitorBounds::all()[0]);
    assert!(why.is_some_and(|w| w.contains("monitor 99")));
    assert_eq!(
        MonitorBounds::numbered(None),
        (MonitorBounds::all()[0], None)
    );
}

#[test]
fn layouts_switch_live() {
    let mut c = CompositorWindow::new(LayoutPreset::Horizontal, HD, 2);
    assert_eq!(c.panes(), [r(0, 0, 960, 1080), r(960, 0, 960, 1080)]);
    c.set_layout(LayoutPreset::Vertical);
    assert_eq!(c.panes(), [r(0, 0, 1920, 540), r(0, 540, 1920, 540)]);
    assert_eq!(c.cycle_layout(), &LayoutPreset::Grid2x2);
    assert_eq!(c.panes(), [r(0, 0, 960, 540), r(960, 0, 960, 540)]);
    assert_eq!(c.cycle_layout(), &LayoutPreset::Horizontal, "round again");
    assert_eq!(c.cycle_layout(), &LayoutPreset::Vertical);
    c.set_layout(LayoutPreset::Custom(vec![
        r(0, 0, 1280, 1080),
        r(1280, 0, 640, 360),
    ]));
    assert_eq!(c.panes()[1], r(1280, 0, 640, 360));
    assert_eq!(
        c.cycle_layout(),
        &LayoutPreset::Horizontal,
        "a custom layout goes on to side by side"
    );
    c.set_layout(LayoutPreset::Single);
    assert_eq!(c.panes(), [r(0, 0, 1920, 1080); 2]);
    c.set_count(3);
    c.set_layout(LayoutPreset::TopTwo);
    assert_eq!(
        c.panes(),
        [r(0, 0, 960, 540), r(960, 0, 960, 540), r(0, 540, 1920, 540)]
    );
    assert_eq!(c.cycle_layout(), &LayoutPreset::BottomTwo);
    assert_eq!(
        c.panes(),
        [
            r(0, 0, 1920, 540),
            r(0, 540, 960, 540),
            r(960, 540, 960, 540)
        ]
    );
    assert_eq!(c.cycle_layout(), &LayoutPreset::Horizontal);
    c.set_count(4);
    c.set_layout(LayoutPreset::Grid2x2);
    assert_eq!(c.panes().len(), 4);
    assert_eq!(c.panes()[3], r(960, 540, 960, 540));
}

/// The focused pane: chosen, kept within the panes, zoomed onto the whole window, and
/// told the whole window while zoomed (the others keep their panes).
#[test]
fn focus_and_zoom() {
    let mut c = CompositorWindow::new(LayoutPreset::Grid2x2, HD, 4);
    assert_eq!(c.focused(), 0);
    assert!(c.focus_pane(3));
    assert!(!c.focus_pane(4), "no fifth pane");
    assert_eq!(c.focused(), 3);
    assert_eq!(c.pane_at(1000, 600), Some(3));
    assert_eq!(c.pane_at(10, 10), Some(0));
    assert_eq!(c.pane_at(1920, 10), None, "right of the window");
    c.set_zoomed(true);
    assert!(c.zoomed());
    assert_eq!(
        c.display_panes(),
        [HIDDEN, HIDDEN, HIDDEN, r(0, 0, 1920, 1080)]
    );
    assert_eq!(c.panes()[3], r(960, 540, 960, 540), "the layout stays");
    assert_eq!(
        c.told_panes()[3],
        r(0, 0, 1920, 1080),
        "the zoomed game is told the whole window"
    );
    assert_eq!(c.told_panes()[0], c.panes()[0], "the others keep theirs");
    assert_eq!(
        c.pane_at(10, 10),
        Some(3),
        "zoomed, the whole window is its"
    );
    c.set_zoomed(false);
    assert_eq!(c.display_panes(), c.panes());
    assert_eq!(c.told_panes(), c.panes());
    c.set_count(2);
    assert_eq!(c.focused(), 1, "the focus stays on a pane there is");
}

/// Panes are physical pixels: a 4K monitor at 200% has twice the 1080p one's, and
/// a monitor left of the main one puts them at negative x on screen.
#[test]
fn panes_follow_the_monitor_and_its_scale() {
    let uhd = MonitorBounds {
        x: -3840,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 192,
    };
    assert_eq!((uhd.scale(), uhd.logical_size()), (2.0, (1920, 1080)));
    let qhd = MonitorBounds {
        x: 0,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 144,
    };
    assert_eq!((qhd.scale(), qhd.logical_size()), (1.5, (1707, 960)));
    assert_eq!(HD.scale(), 1.0);
    let mut c = CompositorWindow::new(LayoutPreset::Horizontal, HD, 2);
    c.set_bounds(uhd);
    assert_eq!(c.panes(), [r(0, 0, 1920, 2160), r(1920, 0, 1920, 2160)]);
    assert_eq!(c.screen_pane(1), Some(r(-1920, 0, 1920, 2160)));
    assert_eq!(c.screen_pane(2), None);
    c.set_bounds(qhd);
    c.set_layout(LayoutPreset::Grid2x2);
    assert_eq!(c.panes()[1], r(1280, 0, 1280, 720));
    assert!(!c.tick(), "no window, nothing of its own changed");
    assert_eq!(c.hwnd(), 0);
}

/// Each copy is told its pane and a virtual screen its size, once; a layout change
/// tells them again, and a copy that ended isn't sent anything.
#[test]
fn copies_are_told_their_panes() {
    let mut instances: Vec<InstanceConn> = (0..2)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();
    let mut c = CompositorWindow::new(
        LayoutPreset::Horizontal,
        MonitorBounds {
            x: 100,
            y: 0,
            width: 1920,
            height: 1080,
            dpi: 120,
        },
        2,
    );
    assert_eq!(c.sync_instances(&mut instances), 2);
    let s = &instances[1].spec;
    assert_eq!(
        (
            s.pane,
            s.virtual_width,
            s.virtual_height,
            s.dpi,
            s.focus_spoof
        ),
        (
            Some(r(1060, 0, 960, 1080)),
            Some(960),
            Some(1080),
            Some(120),
            true
        )
    );
    assert_eq!(c.sync_instances(&mut instances), 0, "nothing changed");
    c.set_layout(LayoutPreset::Vertical);
    instances[0].end();
    assert_eq!(
        c.sync_instances(&mut instances),
        1,
        "the copy still running"
    );
    assert_eq!(
        instances[0].spec.pane,
        Some(r(100, 0, 1920, 540)),
        "the ended one's spec follows anyway"
    );
    assert_eq!(
        HostMsg::Instance(instances[1].spec.clone())
            .to_json()
            .get("spec")
            .get("virtual_height")
            .as_u64(),
        Some(540)
    );
    // A copy alone without compositor capture has no one to hide its focus from.
    let mut one = vec![InstanceConn::detached(InstanceSpec::solo(InstanceId(0), 0))];
    let mut c = CompositorWindow::new(LayoutPreset::Single, HD, 1);
    c.sync_instances(&mut one);
    assert!(!one[0].spec.focus_spoof);
    assert_eq!(one[0].spec.pane, Some(r(0, 0, 1920, 1080)));
    // A copy alone drawn through the compositor sits behind it and needs focus_spoof.
    let mut captured_spec = InstanceSpec::solo(InstanceId(0), 0);
    captured_spec.compositor_capture = true;
    let mut captured = vec![InstanceConn::detached(captured_spec)];
    let mut cc = CompositorWindow::new(LayoutPreset::Single, HD, 1);
    cc.sync_instances(&mut captured);
    assert!(captured[0].spec.focus_spoof);
    assert_eq!(captured[0].spec.pane, Some(r(0, 0, 1920, 1080)));
    // Instances added: a pane each.
    one.push(InstanceConn::detached(InstanceSpec::solo(InstanceId(1), 1)));
    c.set_layout(LayoutPreset::Horizontal);
    c.sync_instances(&mut one);
    assert_eq!(c.panes().len(), 2);
}

#[cfg(windows)]
#[test]
fn a_dialog_box_sits_in_the_middle_of_its_pane() {
    // The right half of a 3440x1440 window, a 300x130 prompt.
    assert_eq!(
        win::dialog_spot(r(1720, 0, 1720, 1440), (300, 130)),
        (1720 + 710, 655)
    );
    // Bigger than its pane: from the pane's top left, never outside it to the left.
    assert_eq!(
        win::dialog_spot(r(100, 50, 200, 100), (300, 130)),
        (100, 50)
    );
}

#[cfg(windows)]
#[test]
fn closing_a_dialog_focuses_next_dialog_or_restores_compositor() {
    const COMP: usize = 0x9999;
    // No dialog closed -> no focus change.
    assert_eq!(
        win::dialog_closed_focus(&[0x10], &[(0, 0x10)], 0, true, COMP),
        None
    );
    // Pane 0's dialog closed while pane 1 still has a dialog open -> focus pane 1's dialog.
    assert_eq!(
        win::dialog_closed_focus(&[0x10, 0x20], &[(1, 0x20)], 0, true, COMP),
        Some((0x20, Some(1)))
    );
    assert_eq!(
        win::dialog_closed_focus(&[0x10, 0x20], &[(1, 0x20)], COMP, false, COMP),
        Some((0x20, Some(1)))
    );
    // Remaining dialog already focused -> no redundant change.
    assert_eq!(
        win::dialog_closed_focus(&[0x10, 0x20], &[(1, 0x20)], 0x20, false, COMP),
        None
    );
    // Last dialog closed with orphaned foreground (NULL / desktop / hidden game) -> compositor.
    assert_eq!(
        win::dialog_closed_focus(&[0x20], &[], 0, true, COMP),
        Some((COMP, None))
    );
    // User deliberately Alt+Tabbed to another app -> never steal focus.
    assert_eq!(
        win::dialog_closed_focus(&[0x20], &[], 0xBEEF, false, COMP),
        None
    );
    assert_eq!(
        win::dialog_closed_focus(&[0x10, 0x20], &[(1, 0x20)], 0xBEEF, false, COMP),
        None
    );
}

#[cfg(windows)]
#[test]
fn empty_panes_say_why() {
    let p = r(0, 0, 100, 100);
    let q = r(100, 0, 100, 100);
    let hidden = r(0, 0, 0, 0);
    use win::PaneState::*;
    // Showing a game, ended, starting, ended while another pane is zoomed, and not
    // started yet.
    let got = win::pane_labels(&[
        (p, Game),
        (q, Closed),
        (p, Starting),
        (hidden, Closed),
        (q, Waiting),
    ]);
    assert_eq!(
        got.iter()
            .map(|(i, rect, _)| (*i, *rect))
            .collect::<Vec<_>>(),
        vec![(1, q), (2, p), (4, q)]
    );
    assert!(
        got[0].2.contains('2') && got[1].2.contains('3') && got[2].2.contains('5'),
        "{got:?}"
    );
    assert_ne!(got[0].2, got[1].2);
    assert_ne!(got[1].2, got[2].2);
}

#[test]
fn thumbnails_preserve_aspect_without_stretching() {
    // Matching aspect fills edge-to-edge.
    let half = r(0, 0, 1720, 1440);
    assert_eq!(fit_aspect(half, 1720, 1440), half);
    // 16:9 inside a tall side-by-side pane: letterboxed vertically, centered.
    let fitted = fit_aspect(r(0, 0, 960, 1080), 1920, 1080);
    assert_eq!(fitted, r(0, 270, 960, 540));
    // 16:9 inside a super-wide top/bottom ultrawide pane (3440x720): pillarboxed horizontally, centered.
    let fitted = fit_aspect(r(0, 720, 3440, 720), 1920, 1080);
    assert_eq!(fitted, r(1080, 720, 1280, 720));
    // Unknown source size falls back to filling the pane.
    assert_eq!(fit_aspect(half, 0, 0), half);
    // Effective source size prefers reported backbuffer viewport, then client, then DWM.
    assert_eq!(
        effective_source_size((1720, 1440), (1720, 1440), Some((1280, 720))),
        (1280, 720)
    );
    assert_eq!(
        effective_source_size((1698, 1097), (1720, 1440), None),
        (1698, 1097)
    );
    assert_eq!(
        effective_source_size((0, 0), (1280, 720), None),
        (1280, 720)
    );
    // Point mapping maps compositor client coords inside a letterboxed thumbnail back to game client coords.
    let letterboxed = r(1720, 236, 1720, 968);
    assert_eq!(
        map_point_to_source(1720, 236, letterboxed, 1280, 720),
        Some((0, 0))
    );
    assert_eq!(
        map_point_to_source(2580, 720, letterboxed, 1280, 720),
        Some((640, 360))
    );
    assert_eq!(
        map_point_to_source(1720, 0, letterboxed, 1280, 720),
        Some((0, 0)),
        "clamped from top bar"
    );

    // Fill mode crops evenly without distortion, and inverse UV mapping lands in the visible middle.
    let (dest, uv) = compute_fit(r(0, 0, 960, 1080), 1920, 1080, PaneFit::Fill);
    assert_eq!(dest, r(0, 0, 960, 1080));
    assert!((uv[0] - 0.25).abs() < 0.001 && (uv[2] - 0.75).abs() < 0.001);
    assert_eq!(uv[1], 0.0);
    assert_eq!(uv[3], 1.0);
    assert_eq!(
        map_point_to_source_uv(0, 0, dest, uv, 1920, 1080),
        Some((480, 0))
    );
    assert_eq!(
        map_point_to_source_uv(480, 540, dest, uv, 1920, 1080),
        Some((960, 540))
    );

    // Z-ordered hit-testing: PiP inset on top of full-screen pane wins hits inside it.
    let mut pip = CompositorWindow::new(LayoutPreset::Slots(LayoutPreset::pip_slots(2)), HD, 2);
    assert_eq!(pip.pane_at(100, 100), Some(0));
    assert_eq!(
        pip.pane_at(1600, 900),
        Some(1),
        "PiP pane on top wins click"
    );
    // Virtual aspect override changes what virtual size the copy is told.
    let mut slots = pip.slots().to_vec();
    slots[0].aspect = peerparty_protocol::session::VirtualAspect::Ratio { num: 4, den: 3 };
    pip.set_layout(LayoutPreset::Slots(slots));
    assert_eq!(pip.virtual_size(0), Some((1440, 1080)));
}

#[test]
fn multi_monitor_splits_panes_across_monitors_with_independent_bounds_and_dpi() {
    let tv = MonitorBounds {
        x: 0,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 192,
    };
    let deck = MonitorBounds {
        x: 3840,
        y: 400,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let mut c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![tv, deck], 3);
    assert_eq!(c.monitors().len(), 2);
    // 3 players across 2 monitors: 2 on TV (side by side), 1 full-screen on Deck.
    assert_eq!(c.pane_monitor(0), 0);
    assert_eq!(c.pane_monitor(1), 0);
    assert_eq!(c.pane_monitor(2), 1);
    assert_eq!(c.panes()[0], r(0, 0, 1920, 2160));
    assert_eq!(c.panes()[1], r(1920, 0, 1920, 2160));
    assert_eq!(c.panes()[2], r(0, 0, 1280, 800));
    assert_eq!(c.screen_pane(2), Some(r(3840, 400, 1280, 800)));
    assert_eq!(c.pane_at_on(0, 2000, 500), Some(1));
    assert_eq!(c.pane_at_on(1, 500, 500), Some(2));
    assert_eq!(c.pane_at_on(1, 2000, 500), None);
    // Syncing instances sends each copy its hosting monitor's screen rect and DPI.
    let mut instances: Vec<InstanceConn> = (0..3)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();
    assert_eq!(c.sync_instances(&mut instances), 3);
    assert_eq!(instances[0].spec.dpi, Some(192));
    assert_eq!(instances[2].spec.dpi, Some(96));
    assert_eq!(instances[2].spec.pane, Some(r(3840, 400, 1280, 800)));
    // Zooming pane 2 fills monitor 1 and hides panes on monitor 0.
    c.focus_pane(2);
    c.set_zoomed(true);
    assert_eq!(c.display_panes(), [HIDDEN, HIDDEN, r(0, 0, 1280, 800)]);
    assert_eq!(c.pane_at_on(0, 500, 500), None);
    assert_eq!(c.pane_at_on(1, 500, 500), Some(2));
    // Cycling layouts includes MultiMonitor when >= 2 monitors are present.
    c.set_zoomed(false);
    c.set_layout(LayoutPreset::Vertical);
    assert_eq!(c.cycle_layout(), &LayoutPreset::Grid2x2);
    assert_eq!(c.cycle_layout(), &LayoutPreset::MultiMonitor);
    assert_eq!(c.cycle_layout(), &LayoutPreset::TopTwo);
    assert_eq!(c.cycle_layout(), &LayoutPreset::BottomTwo);
    assert_eq!(c.cycle_layout(), &LayoutPreset::Horizontal);
}

#[test]
fn dwm_thumbnails_require_explicit_or_failure_allowance_and_hide_during_stage() {
    let pane = r(0, 0, 960, 1080);
    let empty = r(0, 0, 0, 0);
    // Default loading pane (`allow_dwm == false`): never shows a DWM thumbnail.
    assert!(!dwm_thumbnail_visible(false, false, pane));
    assert!(!dwm_thumbnail_visible(false, true, pane));
    // Explicit `PEERPARTY_COMPOSITOR=dwm` or GPU failure (`allow_dwm == true`):
    // visible in fullscreen gameplay iff dest has area.
    assert!(dwm_thumbnail_visible(true, false, pane));
    assert!(!dwm_thumbnail_visible(true, false, empty));
    // Zoomed-out shell (`stage_transform == Some(_)`): always suppressed so DWM
    // thumbnails never composite above DirectComposition shell UI.
    assert!(!dwm_thumbnail_visible(true, true, pane));
    assert!(!dwm_thumbnail_visible(true, true, empty));

    // Explicit DWM mode skips GPU frame capture (`draws_frames == false`).
    let mut c = CompositorWindow::new(LayoutPreset::Horizontal, HD, 2);
    c.set_dwm_mode(true);
    assert!(!c.draws_frames());
    assert!(!c.is_dwm_fallback(0));
}

#[test]
fn egui_texture_cache_snapshot_delta_round_trips_live_textures() {
    use crate::gpu_egui::EguiTextureCache;
    use eframe::egui;
    use std::sync::Arc;

    let mut cache = EguiTextureCache::default();
    let mut delta = egui::TexturesDelta::default();
    let id_atlas = egui::TextureId::Managed(0);
    let id_cover = egui::TextureId::User(7);
    let id_freed = egui::TextureId::User(9);

    let atlas_px = [
        10, 20, 30, 255, 40, 50, 60, 128, 70, 80, 90, 255, 100, 110, 120, 255,
    ];
    let cover_px = [200, 100, 50, 255, 10, 20, 30, 64];
    let freed_px = [1, 2, 3, 255];

    delta.push(
        id_atlas,
        egui::epaint::ImageDelta::full(
            egui::ImageData::Color(Arc::new(egui::ColorImage::from_rgba_premultiplied(
                [2, 2],
                &atlas_px,
            ))),
            egui::TextureOptions::LINEAR,
        ),
    );
    delta.push(
        id_cover,
        egui::epaint::ImageDelta::full(
            egui::ImageData::Color(Arc::new(egui::ColorImage::from_rgba_premultiplied(
                [1, 2],
                &cover_px,
            ))),
            egui::TextureOptions::NEAREST,
        ),
    );
    delta.push(
        id_freed,
        egui::epaint::ImageDelta::full(
            egui::ImageData::Color(Arc::new(egui::ColorImage::from_rgba_premultiplied(
                [1, 1],
                &freed_px,
            ))),
            egui::TextureOptions::LINEAR,
        ),
    );
    cache.apply_delta(delta);

    // Apply a partial update to `id_atlas` and free `id_freed`.
    let mut patch = egui::TexturesDelta::default();
    let patch_px = [99, 88, 77, 255];
    patch.push(
        id_atlas,
        egui::epaint::ImageDelta::partial(
            [1, 0],
            egui::ImageData::Color(Arc::new(egui::ColorImage::from_rgba_premultiplied(
                [1, 1],
                &patch_px,
            ))),
            egui::TextureOptions::LINEAR,
        ),
    );
    patch.free(id_freed);
    cache.apply_delta(patch);

    let snap = cache.snapshot_delta();
    assert!(snap.free.is_empty());
    assert_eq!(snap.set.len(), 2);

    let mut restored = EguiTextureCache::default();
    restored.apply_delta(snap);

    let a = restored.get(&id_atlas).expect("atlas texture restored");
    assert_eq!((a.width, a.height), (2, 2));
    assert_eq!(a.options, egui::TextureOptions::LINEAR);
    assert_eq!(
        a.rgba,
        vec![
            10, 20, 30, 255, 99, 88, 77, 255, 70, 80, 90, 255, 100, 110, 120, 255
        ]
    );

    let b = restored.get(&id_cover).expect("cover texture restored");
    assert_eq!((b.width, b.height), (1, 2));
    assert_eq!(b.options, egui::TextureOptions::NEAREST);
    assert_eq!(b.rgba, cover_px.to_vec());

    assert!(
        restored.get(&id_freed).is_none(),
        "freed texture omitted from snapshot"
    );
}

#[test]
fn stage_monitor_on_transitions_across_multiple_monitors() {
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
        width: 2560,
        height: 1440,
        dpi: 144,
    };
    let m2 = MonitorBounds {
        x: 4480,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let mut c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1, m2], 3);
    let instances: Vec<InstanceConn> = (0..3)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();

    assert_eq!((c.stage_host_monitor, c.stage_monitor), (None, None));

    // Mirror monitor 1 onto monitor 0.
    c.set_stage_monitor_on(0, Some(1), &instances);
    assert_eq!((c.stage_host_monitor, c.stage_monitor), (Some(0), Some(1)));

    // Out-of-range host monitor is a no-op.
    c.set_stage_monitor_on(99, Some(2), &instances);
    assert_eq!((c.stage_host_monitor, c.stage_monitor), (Some(0), Some(1)));

    // Switching host monitor from 0 to 2 restores 0 and mirrors monitor 0 onto monitor 2.
    c.set_stage_monitor_on(2, Some(0), &instances);
    assert_eq!((c.stage_host_monitor, c.stage_monitor), (Some(2), Some(0)));

    // Switching preview on the same host monitor updates preview_mon cleanly.
    c.set_stage_monitor_on(2, Some(1), &instances);
    assert_eq!((c.stage_host_monitor, c.stage_monitor), (Some(2), Some(1)));

    // Passing `Some(host_mon)` clears mirroring and restores host monitor 2.
    c.set_stage_monitor_on(2, Some(2), &instances);
    assert_eq!((c.stage_host_monitor, c.stage_monitor), (None, None));

    // Legacy wrapper routes through monitor 0 and clears on `None`.
    c.set_stage_monitor(Some(2), &instances);
    assert_eq!((c.stage_host_monitor, c.stage_monitor), (Some(0), Some(2)));
    c.set_stage_monitor(None, &instances);
    assert_eq!((c.stage_host_monitor, c.stage_monitor), (None, None));
}

#[test]
fn hwnd_for_monitor_returns_zero_without_outputs() {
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
    let mut c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1], 2);

    assert_eq!(c.hwnd_for_monitor(0), 0);
    assert_eq!(c.hwnd_for_monitor(1), 0);
    assert_eq!(c.hwnd_for_monitor(99), 0);

    // Per-monitor cursor and overlay clear helpers are safe no-ops without live windows.
    c.set_shell_cursor_on(1, None);
    c.clear_overlay_ui(1);
}

#[test]
fn reconcile_monitors_handles_hotplug_undock_and_anchor_preservation() {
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
    let third = MonitorBounds {
        x: 3200,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };

    // Start anchored on TV (index 0) with Deck on index 1, custom slots placing P1 on TV and P2 on Deck.
    let mut s0 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s1.monitor = 1;
    let mut c = CompositorWindow::new_multi(LayoutPreset::Slots(vec![s0, s1]), vec![tv, deck], 2);
    c.set_shell_host_monitor(Some(1));

    // Hotplugging a third display preserves TV as anchor (index 0) and exposes all 3 monitors.
    assert!(c.reconcile_monitors(vec![deck, tv, third]));
    assert_eq!(c.monitors(), &[tv, deck, third]);
    assert!(
        !c.reconcile_monitors(vec![deck, tv, third]),
        "identical topology is a no-op"
    );

    // Undocking back to Deck only rescues both panes onto monitor 0 and re-tiles them side by side.
    // Deck (previously index 1) survived and shifted to index 0, so shell_host_monitor remaps to Some(0).
    assert!(c.reconcile_monitors(vec![deck]));
    assert_eq!(c.monitors(), &[deck]);
    assert_eq!(c.pane_monitor(0), 0);
    assert_eq!(c.pane_monitor(1), 0);
    assert_ne!(
        c.slots()[0].rect,
        c.slots()[1].rect,
        "rescued panes must be re-tiled cleanly"
    );
    assert_eq!(
        c.shell_host_monitor,
        Some(0),
        "surviving shell host monitor remaps to its new index"
    );
}

#[test]
fn reconcile_monitors_remaps_shell_and_stage_monitors_on_middle_unplug() {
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
        dpi: 96,
    };
    let m2 = MonitorBounds {
        x: 3200,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 144,
    };
    let instances: Vec<InstanceConn> = (0..3)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();

    // Case 1: Shell on surviving M2 (index 2) previewing M0, and M1 disconnects -> M2 shifts to index 1.
    let mut c1 = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1, m2], 3);
    c1.set_shell_host_monitor(Some(2));
    c1.set_stage_monitor_on(0, Some(2), &instances);
    assert!(c1.reconcile_monitors(vec![m0, m2]));
    assert_eq!(
        c1.shell_host_monitor,
        Some(1),
        "surviving M2 shell host remaps 2 -> 1"
    );
    assert_eq!(
        (c1.stage_host_monitor, c1.stage_monitor),
        (Some(0), Some(1)),
        "stage preview of surviving M2 remaps 2 -> 1"
    );
    assert_eq!(c1.take_monitor_remap(), Some(vec![Some(0), None, Some(1)]));

    // Case 2: Shell on vanished M1 (index 1) -> M1 disconnects, shell_host_monitor clears instead of hijacking M2.
    let mut c2 = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1, m2], 3);
    c2.set_shell_host_monitor(Some(1));
    assert!(c2.reconcile_monitors(vec![m0, m2]));
    assert_eq!(
        c2.shell_host_monitor, None,
        "vanished M1 shell host clears instead of hijacking shifted M2"
    );
}

#[test]
fn reconcile_monitors_preserves_secondary_outputs_on_dpi_only_change() {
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
        width: 3840,
        height: 2160,
        dpi: 144,
    };
    let mut c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1], 2);

    // DPI-only change (e.g., KDE Desktop Mode global Xft.dpi or Windows secondary scale change)
    // must NOT mark secondary output m > 0 for teardown/recreation.
    let m0_dpi = MonitorBounds { dpi: 120, ..m0 };
    let m1_dpi = MonitorBounds { dpi: 192, ..m1 };
    assert!(c.reconcile_monitors(vec![m0_dpi, m1_dpi]));
    assert!(
        c.take_recreated_outputs().is_empty(),
        "DPI-only change must not recreate secondary outputs"
    );
    assert_eq!(c.monitors()[1].dpi, 192);

    // Actual geometry change on m > 0 still queues recreation.
    let m1_moved = MonitorBounds { x: 1920, ..m1_dpi };
    assert!(c.reconcile_monitors(vec![m0_dpi, m1_moved]));
    assert_eq!(c.take_recreated_outputs(), vec![1]);
}

#[test]
fn reconcile_monitors_clears_stage_preview_and_resets_host_owners_on_disconnect() {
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
        dpi: 96,
    };
    let m2 = MonitorBounds {
        x: 3200,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 144,
    };
    let instances: Vec<InstanceConn> = (0..3)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();

    // 2-monitor case: Shell on Monitor 0 previewing Monitor 1 -> Monitor 1 disconnects.
    let mut c2 = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1], 2);
    c2.pane_owner = vec![Some(0), Some(1)];
    c2.set_stage_monitor_on(0, Some(1), &instances[..2]);
    assert_eq!(
        (c2.stage_host_monitor, c2.stage_monitor),
        (Some(0), Some(1))
    );
    assert!(c2.reconcile_monitors(vec![m0]));
    assert_eq!(
        (c2.stage_host_monitor, c2.stage_monitor),
        (None, None),
        "stage preview cleared instead of (Some(0), Some(0))"
    );
    assert_eq!(
        c2.pane_owner[0], None,
        "stage host monitor pane_owner cleared so live surface reattaches"
    );

    // 3-monitor case: Shell on Monitor 1 previewing Monitor 2 -> Monitor 2 disconnects.
    let mut c3 = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1, m2], 3);
    c3.pane_owner = vec![Some(0), Some(1), Some(2)];
    c3.set_stage_monitor_on(1, Some(2), &instances);
    assert_eq!(
        (c3.stage_host_monitor, c3.stage_monitor),
        (Some(1), Some(2))
    );
    assert!(c3.reconcile_monitors(vec![m0, m1]));
    assert_eq!(
        (c3.stage_host_monitor, c3.stage_monitor),
        (None, None),
        "stage preview cleared instead of desyncing to Some(0)"
    );
    assert_eq!(
        c3.pane_owner[1], None,
        "stage host monitor 1 pane_owner cleared for live surface restore"
    );
}

#[test]
fn reconcile_monitors_ignores_realized_client_bounds_drift() {
    let xrandr_m0 = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let xrandr_m1 = MonitorBounds {
        x: 1280,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    let mut c =
        CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![xrandr_m0, xrandr_m1], 2);

    // Simulate X11 ConfigureNotify / panel-adjusted client_bounds differing from raw XRandR.
    c.monitors[0] = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 760,
        dpi: 96,
    };

    // Polling the unchanged XRandR topology must NOT trigger a window recreate loop.
    assert!(!c.reconcile_monitors(vec![xrandr_m0, xrandr_m1]));
    assert_eq!(
        c.monitors[0].height, 760,
        "realized client bounds preserved when topology is unchanged"
    );
}

#[test]
fn reconcile_monitors_info_preserves_anchor_by_connector_name_when_docked_tv_takes_origin() {
    let deck_undocked = MonitorBounds {
        x: 0,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let deck_shifted = MonitorBounds {
        x: 3840,
        y: 0,
        width: 1280,
        height: 800,
        dpi: 120,
    };
    let tv_4k = MonitorBounds {
        x: 0,
        y: 0,
        width: 3840,
        height: 2160,
        dpi: 192,
    };

    let mut c = CompositorWindow::new_multi(LayoutPreset::Single, vec![deck_undocked], 2);
    c.seed_monitor_names(&[MonitorInfo {
        bounds: deck_undocked,
        name: "eDP-1".into(),
        refresh_hz: 90,
        primary: true,
    }]);

    // Dock Steam Deck to 4K TV that KDE promotes to primary at (0, 0), shifting eDP-1 to (3840, 0) with clamped DPI.
    let docked = vec![
        MonitorInfo {
            bounds: tv_4k,
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: true,
        },
        MonitorInfo {
            bounds: deck_shifted,
            name: "eDP-1".into(),
            refresh_hz: 90,
            primary: false,
        },
    ];
    assert!(c.reconcile_monitors_info(docked));
    assert_eq!(
        c.monitors(),
        &[deck_shifted, tv_4k],
        "eDP-1 remains Monitor 0 despite TV taking (0, 0)"
    );
    assert!(
        !c.take_recreated_outputs().contains(&0),
        "Monitor 0 repositions in place instead of recreating"
    );

    // Duplicate model names (e.g. two identical monitors on Windows) disambiguate by bounds/origin.
    let left = MonitorBounds {
        x: 0,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 96,
    };
    let right = MonitorBounds {
        x: 2560,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 96,
    };
    let mut dup = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![right, left], 2);
    dup.seed_monitor_names(&[
        MonitorInfo {
            bounds: left,
            name: "Dell U2720Q".into(),
            refresh_hz: 60,
            primary: true,
        },
        MonitorInfo {
            bounds: right,
            name: "Dell U2720Q".into(),
            refresh_hz: 60,
            primary: false,
        },
    ]);
    let third = MonitorBounds {
        x: 5120,
        y: 0,
        width: 1920,
        height: 1080,
        dpi: 96,
    };
    assert!(dup.reconcile_monitors_info(vec![
        MonitorInfo {
            bounds: left,
            name: "Dell U2720Q".into(),
            refresh_hz: 60,
            primary: true
        },
        MonitorInfo {
            bounds: right,
            name: "Dell U2720Q".into(),
            refresh_hz: 60,
            primary: false
        },
        MonitorInfo {
            bounds: third,
            name: "HDMI-A-1".into(),
            refresh_hz: 60,
            primary: false
        },
    ]));
    assert_eq!(
        dup.monitors()[0],
        right,
        "duplicate model name disambiguates anchor by exact bounds"
    );
}

#[test]
fn reconcile_monitors_info_remaps_surviving_secondary_monitor_on_middle_disconnect() {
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
        dpi: 96,
    };
    let m2 = MonitorBounds {
        x: 3200,
        y: 0,
        width: 2560,
        height: 1440,
        dpi: 144,
    };

    let mut s0 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s1.monitor = 1;
    let mut s2 = PaneSlot::new(peerparty_protocol::session::NormRect::FULL);
    s2.monitor = 2;

    let mut c =
        CompositorWindow::new_multi(LayoutPreset::Slots(vec![s0, s1, s2]), vec![m0, m1, m2], 3);
    c.seed_monitor_names(&[
        MonitorInfo {
            bounds: m0,
            name: "eDP-1".into(),
            refresh_hz: 90,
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
            name: "DP-1".into(),
            refresh_hz: 120,
            primary: false,
        },
    ]);

    // Disconnect middle monitor (HDMI-A-1): DP-1 shifts from index 2 -> 1.
    // Pane 2 must follow DP-1 to index 1, while Pane 1 (from vanished HDMI-A-1)
    // is rescued onto Monitor 0 and tiled alongside Pane 0.
    let remaining = vec![
        MonitorInfo {
            bounds: m0,
            name: "eDP-1".into(),
            refresh_hz: 90,
            primary: true,
        },
        MonitorInfo {
            bounds: m2,
            name: "DP-1".into(),
            refresh_hz: 120,
            primary: false,
        },
    ];
    assert!(c.reconcile_monitors_info(remaining));
    assert_eq!(c.monitors(), &[m0, m2]);
    assert_eq!(c.pane_monitor(0), 0, "Pane 0 stays on eDP-1 (Monitor 0)");
    assert_eq!(
        c.pane_monitor(1),
        0,
        "Pane 1 from vanished HDMI-A-1 is rescued onto Monitor 0"
    );
    assert_eq!(
        c.pane_monitor(2),
        1,
        "Pane 2 follows surviving DP-1 to its new index 1"
    );
    assert_eq!(
        c.slots()[2].rect,
        peerparty_protocol::session::NormRect::FULL,
        "Pane 2 keeps its full rect on DP-1"
    );
    assert_ne!(
        c.slots()[0].rect,
        c.slots()[1].rect,
        "Monitor 0 re-tiles Pane 0 and rescued Pane 1 cleanly"
    );
}

#[test]
fn sync_instances_keeps_pane_owner_none_when_output_missing() {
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
        width: 1280,
        height: 800,
        dpi: 96,
    };
    let mut c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![m0, m1], 2);
    let mut instances: Vec<InstanceConn> = (0..2)
        .map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i)))
        .collect();

    c.sync_instances(&mut instances);
    assert_eq!(c.pane_owner, vec![None, None]);

    c.pane_owner = vec![Some(1), Some(0)];
    c.sync_instances(&mut instances);
    assert_eq!(c.pane_owner, vec![None, None]);
}

#[cfg(unix)]
#[test]
fn unix_pane_projection_and_cursor_screen_map_multi_monitor_coordinates() {
    use peerparty_protocol::input_shm::{POINTER_COMPOSITOR_FRONT, POINTER_LIVE_OS};

    let _guard = crate::unix::input::TEST_LOCK.lock();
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
    crate::unix::input::record_cursor_pos(1680, 300);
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
    crate::unix::input::record_cursor_pos(1200, 300);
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
    crate::unix::input::record_cursor_pos(-900, 200);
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
    let pane = r(0, 0, 640, 800);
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
    assert_eq!(dest_fit, r(0, 220, 640, 360));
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
        c.try_click_focus(1, 500, 500, 0, true, &[true, true], &instances),
        Some(1)
    );
    // Clicking already-focused pane is a no-op.
    assert_eq!(
        c.try_click_focus(0, 500, 500, 0, true, &[true, true], &instances),
        None
    );
    // Disabled mouse forwarding or disallowed click-focus blocks the switch.
    assert_eq!(
        c.try_click_focus(1, 500, 500, 0, false, &[true, true], &instances),
        None
    );
    assert_eq!(
        c.try_click_focus(1, 500, 500, 0, true, &[true, false], &instances),
        None
    );
    // Out-of-bounds monitor or dead instance never takes focus.
    assert_eq!(
        c.try_click_focus(2, 500, 500, 0, true, &[true, true], &instances),
        None
    );
    instances[1].mark_gone();
    assert_eq!(
        c.try_click_focus(1, 500, 500, 0, true, &[true, true], &instances),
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
