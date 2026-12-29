use super::test_info;
#[cfg(unix)]
use std::time::{Duration, Instant};

use crate::geometry::*;
use crate::*;
use egui::{self, pos2};
use peerparty_protocol::session::{NORM_SCALE, NormRect};

#[cfg(unix)]
#[test]
fn take_overlay_pixels_returns_none_while_idle_until_marked_dirty() {
    let mut studio = LayoutStudio::new();
    assert!(studio.take_overlay_pixels().is_none());

    let mut canvas = peerparty_gfx::raster::Canvas::new(2, 2);
    canvas.px.fill(0xFF_11_22_33); // ARGB: A=FF, R=11, G=22, B=33
    let built = LayoutStudio::build_overlay_rgba(&canvas).expect("2x2 overlay");
    assert_eq!((built.width, built.height), (2, 2));
    assert_eq!(&built.rgba[0..4], &[0x11, 0x22, 0x33, 0xFF]);

    studio.overlay_rgba = Some(built);
    studio.overlay_dirty = true;
    assert!(
        studio.take_overlay_pixels().is_some(),
        "first take yields updated overlay"
    );
    assert!(
        studio.take_overlay_pixels().is_none(),
        "idle second take avoids redundant upload"
    );

    studio.mark_dirty();
    assert!(
        studio.take_overlay_pixels().is_some(),
        "mark_dirty re-arms overlay upload"
    );
    assert!(
        studio.take_overlay_pixels().is_none(),
        "subsequent idle take returns None again"
    );

    // Canvas resize via fit() invalidates the cached overlay until the next draw.
    studio.fit(4, 4, 1.0);
    assert!(
        studio.take_overlay_pixels().is_none(),
        "fit invalidates stale cached overlay"
    );
}

#[cfg(unix)]
#[test]
fn off_monitor_esc_does_not_dismiss_layout_studio() {
    struct UnixInputGuard(
        #[expect(dead_code, reason = "holds mutex guard for RAII scope")]
        std::sync::MutexGuard<'static, ()>,
    );
    impl Drop for UnixInputGuard {
        fn drop(&mut self) {
            input::capture(false);
            input::set_capture_monitor(None);
            input::clear_keys();
            let _ = input::take();
        }
    }

    let _guard = UnixInputGuard(input::TEST_LOCK.lock());
    input::clear_keys();
    input::set_capture_monitor(Some(1));
    input::capture(true);
    let _ = input::take();

    let mut studio = LayoutStudio::new();
    let slots = LayoutPreset::MultiMonitor.to_slots_for(2, 2);
    let bounds = ScreenRect {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 720,
    };
    let mut info = test_info(2);
    info.monitor_count = 2;
    studio.open(slots, 1, bounds, 1.0, StudioPad::default());
    studio.last_frame = Instant::now() - FRAME_GAP - Duration::from_millis(1);

    // Esc on unblocked Monitor 0 sets KEYS_DOWN[0x1B] but must not close Monitor 1's LayoutStudio.
    assert!(!input::push_key_on(0, 0x1B, true));
    assert!(desktop::key_down(0x1B));
    assert!(!input::global_esc_down());
    let (actions, layer) = studio.tick_gpu(bounds, 1.0, 1.0, StudioPad::default(), &info);
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        !actions.iter().any(|a| matches!(a, StudioAction::Close)),
        "Monitor 0 Esc must not close LayoutStudio: {actions:?}"
    );
    assert!(studio.active);
    assert!(!input::push_key_on(0, 0x1B, false));

    // Esc on captured Monitor 1 enters QUEUE and closes LayoutStudio.
    studio.last_frame = Instant::now() - FRAME_GAP - Duration::from_millis(1);
    assert!(input::push_key_on(1, 0x1B, true));
    let (actions, layer) = studio.tick_gpu(bounds, 1.0, 1.05, StudioPad::default(), &info);
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        actions.iter().any(|a| matches!(a, StudioAction::Close)),
        "Monitor 1 Esc must close LayoutStudio: {actions:?}"
    );
}

#[cfg(unix)]
#[test]
fn off_monitor_alt_does_not_leak_into_layout_studio() {
    struct UnixInputGuard(
        #[expect(dead_code, reason = "holds mutex guard for RAII scope")]
        std::sync::MutexGuard<'static, ()>,
    );
    impl Drop for UnixInputGuard {
        fn drop(&mut self) {
            input::capture(false);
            input::set_capture_monitor(None);
            input::clear_keys();
            let _ = input::take();
        }
    }

    let _guard = UnixInputGuard(input::TEST_LOCK.lock());
    input::clear_keys();
    input::set_capture_monitor(Some(1));
    input::capture(true);
    let _ = input::take();

    // Monitor 0 holds Alt while Monitor 1 opens LayoutStudio.
    assert!(!input::push_key_on(0, 0xA4, true));
    assert!(input::alt_down());

    let mut studio = LayoutStudio::new();
    let slots = LayoutPreset::MultiMonitor.to_slots_for(2, 2);
    let bounds = ScreenRect {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 720,
    };
    let mut info = test_info(2);
    info.monitor_count = 2;
    studio.open(slots, 1, bounds, 1.0, StudioPad::default());
    assert!(
        !studio.kbm.alt_down,
        "Monitor 0 Alt must not leak into LayoutStudio::open()"
    );

    studio.last_frame = Instant::now() - FRAME_GAP - Duration::from_millis(1);
    let (_, layer) = studio.tick_gpu(bounds, 1.0, 1.0, StudioPad::default(), &info);
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        !studio.kbm.alt_down,
        "Monitor 0 Alt must not leak into LayoutStudio::tick_gpu()"
    );

    // Monitor 1's own Alt key press/release still toggles snapping cleanly.
    studio.last_frame = Instant::now() - FRAME_GAP - Duration::from_millis(1);
    assert!(input::push_key_on(1, 0xA4, true));
    let (_, layer) = studio.tick_gpu(bounds, 1.0, 1.05, StudioPad::default(), &info);
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        studio.kbm.alt_down,
        "Monitor 1 Alt press must set studio.kbm.alt_down"
    );

    studio.last_frame = Instant::now() - FRAME_GAP - Duration::from_millis(1);
    assert!(input::push_key_on(1, 0xA4, false));
    let (_, layer) = studio.tick_gpu(bounds, 1.0, 1.10, StudioPad::default(), &info);
    if let Some((_, mut td)) = layer {
        td.clear();
    }
    assert!(
        !studio.kbm.alt_down,
        "Monitor 1 Alt release must clear studio.kbm.alt_down"
    );
}

#[test]
fn pane_interior_hover_uses_move_cursor_icon() {
    assert_eq!(
        controls::edges_cursor(Edges::default()),
        egui::CursorIcon::Move
    );

    let mut studio = LayoutStudio::new();
    let slots = LayoutPreset::Vertical.to_slots(2);
    let bounds = ScreenRect {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 720,
    };
    let info = test_info(2);
    studio.open(slots, 0, bounds, 1.0, StudioPad::default());
    let ctx = egui::Context::default();
    let screen = egui::vec2(1280.0, 720.0);
    let stage_rect = egui::Rect::from_min_max(egui::pos2(0.0, 62.0), egui::pos2(1280.0, 680.0));
    // Hover inside pane 0's open interior (away from toolbar, footer, center badge, and edges).
    let cursor = egui::pos2(160.0, 200.0);
    let mut actions = Vec::new();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
        events: vec![egui::Event::PointerMoved(cursor)],
        ..Default::default()
    };
    let mut out = ctx.run_ui(raw, |ui| {
        studio.draw_embedded(
            ui,
            EmbeddedDrawArgs {
                screen,
                stage_rect,
                toolbar_y: 62.0,
                info: &info,
                cursor,
                pointer_down: false,
                pressed_now: false,
                released_now: false,
                alt_down: false,
            },
            &mut actions,
        );
    });
    out.textures_delta.clear();
    assert_eq!(
        out.platform_output.cursor_icon,
        egui::CursorIcon::Move,
        "hovering a draggable pane interior should show the Move cursor"
    );
}

#[test]
fn adjust_mode_lb_moves_previous_monitor_on_three_monitors() {
    let mut studio = LayoutStudio::new();
    let slots = LayoutPreset::Horizontal.to_slots(2);
    let bounds = ScreenRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let mut info = test_info(2);
    info.monitor_count = 3;
    studio.open(slots, 0, bounds, 1.0, StudioPad::default());
    studio.pad.using_pad = true;
    studio.pad.mode = PadMode::Adjust;

    // LB from monitor 0 must step backward (-1) to monitor 2 on a 3-monitor setup.
    let mut actions = Vec::new();
    studio.handle_pad(
        StudioPad {
            buttons: pad::LB,
            connected: true,
            ..StudioPad::default()
        },
        &info,
        &mut actions,
    );
    assert_eq!(studio.slots[0].monitor, 2);
    assert_eq!(studio.active_monitor, 2);
    assert!(matches!(actions.last(), Some(StudioAction::Commit(_))));

    // RB from monitor 2 must step forward (+1) back to monitor 0.
    actions.clear();
    studio.handle_pad(StudioPad::default(), &info, &mut actions);
    studio.handle_pad(
        StudioPad {
            buttons: pad::RB,
            connected: true,
            ..StudioPad::default()
        },
        &info,
        &mut actions,
    );
    assert_eq!(studio.slots[0].monitor, 0);
    assert_eq!(studio.active_monitor, 0);
}

#[test]
fn swap_drag_on_letterboxed_pane_preserves_keep_picture() {
    let mut studio = LayoutStudio::new();
    let slots = LayoutPreset::Horizontal.to_slots(2);
    let orig_a = slots[0].rect;
    let orig_b = slots[1].rect;
    studio.slots = slots;
    studio.initial = studio.slots.clone();
    assert!(!studio.slots[0].keep_picture);

    // Simulate mid-drag state of a letterboxed pane (start_rect != pane_rect) hovering over pane 1.
    let pic_rect = NormRect::clamped(0, 1250, 5000, 7500);
    studio.slots[0].rect = NormRect::clamped(4000, 1250, 5000, 7500);
    studio.slots[0].keep_picture = true;
    studio.drag = Some(DragMode::Move {
        pane: 0,
        start_rect: pic_rect,
        anchor: pos2(200.0, 200.0),
        swap_target: Some(1),
        pane_rect: orig_a,
        orig_keep_picture: false,
    });

    let mut actions = Vec::new();
    assert!(studio.finish_drag(&mut actions));
    assert!(studio.drag.is_none());
    assert_eq!(studio.slots[0].rect, orig_b);
    assert_eq!(studio.slots[1].rect, orig_a);
    assert!(
        !studio.slots[0].keep_picture,
        "swap must restore pre-drag keep_picture instead of leaving it locked"
    );
    assert!(matches!(actions.as_slice(), [StudioAction::Commit(_)]));
}

#[test]
fn pad_takeover_during_mouse_drag_commits_and_completes_swap() {
    let mut studio = LayoutStudio::new();
    let slots = LayoutPreset::Horizontal.to_slots(2);
    let orig_a = slots[0].rect;
    let orig_b = slots[1].rect;
    let bounds = ScreenRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let info = test_info(2);
    studio.open(slots, 0, bounds, 1.0, StudioPad::default());
    studio.pad.using_pad = false;
    studio.slots[0].rect = NormRect::clamped(4000, 0, 5000, 10_000);
    studio.drag = Some(DragMode::Move {
        pane: 0,
        start_rect: orig_a,
        anchor: pos2(200.0, 200.0),
        swap_target: Some(1),
        pane_rect: orig_a,
        orig_keep_picture: false,
    });

    let mut actions = Vec::new();
    let close = studio.handle_pad(
        StudioPad {
            buttons: pad::START,
            connected: true,
            ..StudioPad::default()
        },
        &info,
        &mut actions,
    );
    assert!(close);
    assert!(studio.drag.is_none());
    assert_eq!(studio.slots[0].rect, orig_b);
    assert_eq!(studio.slots[1].rect, orig_a);
    assert!(
        actions.iter().any(|a| matches!(a, StudioAction::Commit(_))),
        "switching to controller during an active mouse drag must commit it"
    );
}

#[test]
fn disjoint_panes_on_same_coordinate_do_not_create_shared_divider() {
    // Two floating panes whose edges share x=5000 but whose Y spans [0..3000] and [7000..10000]
    // do not touch at all.
    let v_disjoint = vec![
        PaneSlot::new(NormRect::clamped(0, 0, 5000, 3000)),
        PaneSlot::new(NormRect::clamped(5000, 7000, 5000, 3000)),
    ];
    assert!(
        find_shared_dividers(&v_disjoint).is_empty(),
        "vertically disjoint panes must not create a phantom vertical divider"
    );

    // Two floating panes whose edges share y=5000 but whose X spans [0..3000] and [7000..10000]
    // do not touch at all.
    let h_disjoint = vec![
        PaneSlot::new(NormRect::clamped(0, 0, 3000, 5000)),
        PaneSlot::new(NormRect::clamped(7000, 5000, 3000, 5000)),
    ];
    assert!(
        find_shared_dividers(&h_disjoint).is_empty(),
        "horizontally disjoint panes must not create a phantom horizontal divider"
    );
}

#[test]
fn keep_aspect_ignores_non_finite_or_non_positive_aspect() {
    let screen = (1920, 1080);
    let start = NormRect::clamped(0, 0, 5000, 10000);
    let next = NormRect::clamped(0, 0, 4000, 8000);
    let corner = Edges {
        right: true,
        bottom: true,
        ..Default::default()
    };
    for bad in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 0.0, -1.0] {
        assert_eq!(keep_aspect(start, next, corner, bad, screen), next);
    }
}

#[test]
fn keep_aspect_extreme_ratio_stays_within_room() {
    let screen = (1920, 1080);
    let start = NormRect::clamped(0, 0, 5000, 5000);
    let corner = Edges {
        right: true,
        bottom: true,
        ..Default::default()
    };
    // Very wide aspect ratio where growing `h` to `NORM_MIN` would push `w` past `NORM_SCALE`.
    let wide = keep_aspect(
        start,
        NormRect::clamped(0, 0, 4000, 200),
        corner,
        20.0,
        screen,
    );
    assert!(wide.right() <= NORM_SCALE, "{wide:?}");
    assert!(wide.bottom() <= NORM_SCALE, "{wide:?}");
    assert!(wide.w <= NORM_SCALE, "{wide:?}");
}

#[test]
fn keep_aspect_guards_zero_and_overflowing_dimensions() {
    let screen = (1920, 1080);
    let start = NormRect::clamped(0, 0, 5000, 5000);
    let corner = Edges {
        right: true,
        bottom: true,
        ..Default::default()
    };
    let zero_w = NormRect {
        x: 0,
        y: 0,
        w: 0,
        h: 5000,
    };
    let zero_h = NormRect {
        x: 0,
        y: 0,
        w: 5000,
        h: 0,
    };
    assert_eq!(
        keep_aspect(start, zero_w, corner, 16.0 / 9.0, screen),
        zero_w
    );
    assert_eq!(
        keep_aspect(start, zero_h, corner, 16.0 / 9.0, screen),
        zero_h
    );

    let next = NormRect::clamped(0, 0, 4000, 4000);
    assert_eq!(keep_aspect(start, next, corner, f32::MAX, screen), next);
    assert_eq!(
        keep_aspect(start, next, corner, f32::MIN_POSITIVE, screen),
        next
    );
}

#[test]
fn keep_aspect_returns_next_when_room_is_zero() {
    let screen = (1920, 1080);
    let next = NormRect::clamped(1000, 1000, 4000, 3000);
    let cases = [
        (
            NormRect {
                x: 0,
                y: 1000,
                w: 0,
                h: 3000,
            },
            Edges {
                left: true,
                ..Default::default()
            },
        ),
        (
            NormRect {
                x: NORM_SCALE,
                y: 1000,
                w: 0,
                h: 3000,
            },
            Edges {
                right: true,
                ..Default::default()
            },
        ),
        (
            NormRect {
                x: 1000,
                y: 0,
                w: 3000,
                h: 0,
            },
            Edges {
                top: true,
                ..Default::default()
            },
        ),
        (
            NormRect {
                x: 1000,
                y: NORM_SCALE,
                w: 3000,
                h: 0,
            },
            Edges {
                bottom: true,
                ..Default::default()
            },
        ),
    ];
    for (start, edges) in cases {
        assert_eq!(
            keep_aspect(start, next, edges, 16.0 / 9.0, screen),
            next,
            "zero room for start={start:?} edges={edges:?}"
        );
    }
}
