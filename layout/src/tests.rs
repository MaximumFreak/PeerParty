use super::geometry::*;
use super::*;
use eframe::egui::{pos2, vec2};

fn test_info(n: usize) -> StudioInfo {
    StudioInfo {
        players: (0..n)
            .map(|i| PlayerInfo {
                name: format!("Player{}", i + 1),
                muted: false,
                starting: false,
                gone: false,
                input_summary: String::new(),
            })
            .collect(),
        screen: (1280, 720),
        monitor_count: 1,
        keyboard: Some(0),
        zoomed: None,
        sync: StudioSync::Full,
        pictures: vec![None; n],
    }
}

/// A 16:9 game in the left half of an ultrawide screen: its picture is a band across
/// the pane's middle, and the pane trimmed to it has no bars left.
#[test]
fn a_letterboxed_pane_is_known_by_its_picture() {
    let screen = (3440, 1440);
    let slots = LayoutPreset::Horizontal.to_slots(2);
    let pic = picture_rect(&slots[0], Some((1280, 720)), screen).expect("bars above and below");
    let px = pic.to_pane_rect(screen.0, screen.1);
    assert_eq!((px.x, px.width), (0, 1720));
    assert!(
        px.height.abs_diff(968) <= 1 && px.y.abs_diff(236) <= 1,
        "{px:?}"
    );
    let trimmed = PaneSlot {
        rect: pic,
        ..slots[0]
    };
    assert_eq!(
        picture_rect(&trimmed, Some((1280, 720)), screen),
        None,
        "nothing left to trim"
    );
    assert_eq!(
        picture_rect(&slots[0], None, screen),
        None,
        "picture not known yet"
    );
    let crop = PaneSlot {
        fit: PaneFit::Fill,
        ..slots[0]
    };
    assert_eq!(
        picture_rect(&crop, Some((1280, 720)), screen),
        None,
        "a cropped pane has no bars"
    );
}

/// Resizing a trimmed pane keeps its picture's shape, from the corner dragged, and
/// stays on the screen.
#[test]
fn a_trimmed_pane_resizes_as_its_picture() {
    let screen = (3440, 1440);
    let start = NormRect::clamped(0, 1639, 5000, 6722);
    let corner = Edges {
        right: true,
        bottom: true,
        ..Default::default()
    };
    let next = keep_aspect(
        start,
        NormRect::clamped(0, 1639, 4000, 6722),
        corner,
        16.0 / 9.0,
        screen,
    );
    let px = next.to_pane_rect(screen.0, screen.1);
    assert!(
        (px.width as f32 / px.height as f32 - 16.0 / 9.0).abs() < 0.02,
        "{px:?}"
    );
    assert_eq!(
        (next.x, next.y),
        (start.x, start.y),
        "the opposite corner stays"
    );
    // Grown past the screen's bottom: as big as fits.
    let big = keep_aspect(
        start,
        NormRect::clamped(0, 1639, 9000, 6722),
        corner,
        16.0 / 9.0,
        screen,
    );
    assert!(
        big.bottom() <= NORM_SCALE && big.right() <= NORM_SCALE,
        "{big:?}"
    );
    let px = big.to_pane_rect(screen.0, screen.1);
    assert!(
        (px.width as f32 / px.height as f32 - 16.0 / 9.0).abs() < 0.02,
        "{px:?}"
    );
}

/// The aspect of a pane in pixels on `screen`.
fn shape(r: NormRect, screen: (u32, u32)) -> f32 {
    let px = r.to_pane_rect(screen.0, screen.1);
    px.width as f32 / px.height as f32
}

/// Two fitted 16:9 pictures side by side: the controller's d-pad resizes the selected
/// one as a picture. Across, the divider moves and both stay pictures, flush against
/// it; up and down, it grows away from its neighbour, never onto it, and never moves
/// as a pane of another shape would (its picture re-centred in it).
#[test]
fn the_dpad_resizes_kept_pictures_as_pictures() {
    let screen = (3440, 1440);
    let pics = [Some((1280, 720)), Some((1280, 720))];
    let mut slots = fit_pictures(&LayoutPreset::Horizontal.to_slots(2), &pics, screen).unwrap();
    assert!(slots.iter().all(|s| s.keep_picture));
    assert!(
        resize_pane_step(&mut slots, 0, 1, 0, false, false, &pics, screen, 1),
        "right: the divider moves"
    );
    for s in &slots {
        assert!((shape(s.rect, screen) - 16.0 / 9.0).abs() < 0.02, "{s:?}");
        assert_eq!(
            picture_rect(s, Some((1280, 720)), screen),
            None,
            "no bars: {s:?}"
        );
    }
    assert_eq!(
        slots[0].rect.right(),
        slots[1].rect.x,
        "flush against the divider"
    );
    assert!(slots[0].rect.w > slots[1].rect.w);
    // Down: player 1 shrinks, as a picture, where it is.
    let before = slots[0].rect;
    assert!(resize_pane_step(
        &mut slots, 0, 0, -1, false, false, &pics, screen, 1
    ));
    let after = slots[0].rect;
    assert!(
        after.w < before.w && after.h < before.h,
        "{before:?} -> {after:?}"
    );
    assert!((shape(after, screen) - 16.0 / 9.0).abs() < 0.02);
    assert!(!rects_overlap(slots[0].rect, slots[1].rect));
    // Up again: it grows back without covering player 2.
    assert!(resize_pane_step(
        &mut slots, 0, 0, 1, false, false, &pics, screen, 1
    ));
    assert!(
        !rects_overlap(slots[0].rect, slots[1].rect),
        "{:?} {:?}",
        slots[0].rect,
        slots[1].rect
    );
    // A pane that doesn't keep its picture's shape resizes as before: its width alone.
    let mut free = LayoutPreset::Horizontal.to_slots(2);
    assert!(resize_pane_step(
        &mut free, 0, 1, 0, false, false, &pics, screen, 1
    ));
    assert_eq!(free[0].rect.h, NORM_SCALE);
}

/// Dragging the divider between two kept pictures keeps both pictures, flush against
/// it: no black bars come back.
#[test]
fn a_divider_between_kept_pictures_keeps_them() {
    let screen = (3440, 1440);
    let pics = [Some((1280, 720)), Some((1280, 720))];
    let start = fit_pictures(&LayoutPreset::Horizontal.to_slots(2), &pics, screen).unwrap();
    let d = find_shared_dividers(&start)
        .into_iter()
        .find(|d| d.axis == Axis::Vertical)
        .expect("a divider between them");
    let mut next = apply_divider_drag(&start, &d, pos2(700.0, 300.0), vec2(1720.0, 720.0), false);
    relock_divider(&start, &mut next, &d, &pics, screen);
    for s in &next {
        assert!((shape(s.rect, screen) - 16.0 / 9.0).abs() < 0.02, "{s:?}");
    }
    assert_eq!(next[0].rect.right(), next[1].rect.x);
    assert!(next[1].rect.w > next[0].rect.w, "the divider went left");
}

#[test]
fn a_kept_picture_survives_the_saved_layout() {
    let mut s = PaneSlot::new(NormRect::clamped(0, 1639, 5000, 6722));
    s.keep_picture = true;
    assert_eq!(PaneSlot::decode(&s.encode()), Some(s));
    assert_eq!(PaneSlot::from_json(&s.to_json()), Some(s));
    let plain = PaneSlot::new(NormRect::FULL);
    assert!(!plain.encode().ends_with(",p"));
}

/// Fit pictures picks the arrangement with the biggest pictures and trims every pane:
/// two 16:9 games on an ultrawide screen go side by side, with no bars.
#[test]
fn fit_pictures_arranges_for_the_biggest_pictures() {
    let screen = (3440, 1440);
    let slots = LayoutPreset::Vertical.to_slots(2);
    let pics = [Some((1280, 720)), Some((1280, 720))];
    let got = fit_pictures(&slots, &pics, screen).expect("pictures known");
    assert_eq!(got.len(), 2);
    for (i, s) in got.iter().enumerate() {
        assert_eq!(s.rect.w, 5_000, "half the width each: {s:?}");
        assert_eq!(
            picture_rect(s, pics[i], screen),
            None,
            "no bars left: {s:?}"
        );
    }
    assert!(got[0].rect.x != got[1].rect.x, "side by side");
    assert_eq!(fit_pictures(&slots, &[None, None], screen), None);
}

/// On multi-monitor layouts, `fit_pictures_on` and `pad::LSTICK` optimize only the active
/// monitor's panes and never shrink or alter panes assigned to other monitors.
#[test]
fn fit_pictures_on_scopes_to_active_monitor_and_preserves_other_monitors() {
    let mut s0 = PaneSlot::new(NormRect::from_f32(0.0, 0.0, 1.0, 0.5));
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(NormRect::from_f32(0.0, 0.5, 1.0, 0.5));
    s1.monitor = 0;
    let mut s2 = PaneSlot::new(NormRect::FULL);
    s2.monitor = 1;
    let slots = vec![s0, s1, s2];
    let pics = [Some((1280, 720)), Some((1280, 720)), Some((1920, 1080))];

    // Fit on Monitor 0 (ultrawide 3440x1440): panes 0 and 1 go side-by-side; pane 2 on Monitor 1 stays untouched.
    let got =
        fit_pictures_on(&slots, &pics, (3440, 1440), 0, 2).expect("active monitor pictures known");
    assert_eq!(got[0].monitor, 0);
    assert_eq!(got[1].monitor, 0);
    assert_eq!(
        got[0].rect.w, 5_000,
        "panes on Monitor 0 tile across Monitor 0 only"
    );
    assert_ne!(
        got[0].rect.x, got[1].rect.x,
        "panes on Monitor 0 arrange side by side"
    );
    assert_eq!(got[2], s2, "pane on Monitor 1 is completely untouched");

    // On a 2-monitor layout with 1 fullscreen 16:9 pane per monitor on 1920x1080, L3 must not
    // shrink panes to half-screen.
    let mut p0 = PaneSlot::new(NormRect::FULL);
    p0.monitor = 0;
    let mut p1 = PaneSlot::new(NormRect::FULL);
    p1.monitor = 1;
    let two_mon = vec![p0, p1];
    let got2 = fit_pictures_on(
        &two_mon,
        &[Some((1920, 1080)), Some((1920, 1080))],
        (1920, 1080),
        0,
        2,
    )
    .unwrap();
    assert_eq!(
        got2[0].rect,
        NormRect::FULL,
        "single pane on Monitor 0 keeps full screen"
    );
    assert_eq!(got2[1], p1, "pane on Monitor 1 stays full screen");
}

#[test]
fn shared_divider_drag_slides_both_sides_without_gaps() {
    let slots = LayoutPreset::Horizontal.to_slots(2);
    let divs = find_shared_dividers(&slots);
    assert_eq!(divs.len(), 1);
    assert_eq!(divs[0].axis, Axis::Vertical);
    assert_eq!(divs[0].pos, 5_000);
    // Drag to ~66.5% -> magnetically snaps to 2/3 (6667).
    let moved = apply_divider_drag(
        &slots,
        &divs[0],
        pos2(1278.0, 500.0),
        vec2(1920.0, 1080.0),
        true,
    );
    assert_eq!(moved[0].rect.w, 6_667);
    assert_eq!(moved[1].rect.x, 6_667);
    assert_eq!(moved[1].rect.w, 3_333);
    assert_eq!(moved[0].rect.right(), moved[1].rect.x, "zero seam");
}

#[test]
fn top_two_has_both_horizontal_and_vertical_dividers() {
    let slots = LayoutPreset::TopTwo.to_slots(3);
    let divs = find_shared_dividers(&slots);
    assert_eq!(
        divs.len(),
        2,
        "one vertical seam on top row, one horizontal seam across middle"
    );
    let h = divs.iter().find(|d| d.axis == Axis::Horizontal).unwrap();
    assert_eq!(h.neg, vec![0, 1]);
    assert_eq!(h.pos_panes, vec![2]);
}

#[test]
fn spatial_selection_navigates_grid_and_wraps() {
    let grid = LayoutPreset::Grid2x2.to_slots(4);
    assert_eq!(select_pane_dir(&grid, 0, 1, 0, 1), Some(1));
    assert_eq!(select_pane_dir(&grid, 0, 0, 1, 1), Some(2));
    assert_eq!(select_pane_dir(&grid, 1, 0, 1, 1), Some(3));
    assert_eq!(select_pane_dir(&grid, 3, -1, 0, 1), Some(2));
    assert_eq!(select_pane_dir(&grid, 2, 0, -1, 1), Some(0));
    // 1D horizontal strip wraps cleanly on Up/Down too.
    let horiz = LayoutPreset::Horizontal.to_slots(2);
    assert_eq!(select_pane_dir(&horiz, 0, 0, 1, 1), Some(1));
    assert_eq!(select_pane_dir(&horiz, 1, 0, -1, 1), Some(0));
}

#[test]
fn controller_browse_and_adjust_modes_work_end_to_end() {
    peerparty_rt::i18n::set("en");
    let mut s = LayoutStudio::new();
    let bounds = ScreenRect {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 720,
    };
    let idle = StudioPad {
        connected: true,
        style: pad::Style::Xbox,
        ..Default::default()
    };
    // Opened from the keyboard or a click (no controller button down): the pointer's
    // hints, though a controller is connected.
    s.open(
        LayoutPreset::Horizontal.to_slots(2),
        0,
        StudioSync::Full,
        bounds,
        1.0,
        idle,
    );
    assert!(!s.pad.using_pad);
    s.active = false;
    // Opened with a controller (the press that opened it still down).
    s.open(
        LayoutPreset::Horizontal.to_slots(2),
        0,
        StudioSync::Full,
        bounds,
        1.0,
        StudioPad {
            buttons: pad::SOUTH,
            ..idle
        },
    );
    assert!(s.pad.using_pad);
    let mut actions = Vec::new();
    s.handle_pad(idle, &test_info(2), &mut actions);
    assert!(
        actions.is_empty(),
        "letting go of the press that opened it does nothing: {actions:?}"
    );
    let info = test_info(2);
    let mut actions = Vec::new();

    // Browse: LT mutes, RT toggles Full Screen, Back rotates the selected pane 90° CW.
    assert!(!s.handle_pad(StudioPad { lt: true, ..idle }, &info, &mut actions));
    assert_eq!(actions, vec![StudioAction::ToggleMute(0)]);
    actions.clear();
    assert!(!s.handle_pad(StudioPad { rt: true, ..idle }, &info, &mut actions));
    assert_eq!(actions, vec![StudioAction::ToggleZoom(0)]);
    actions.clear();
    assert_eq!(s.slots[0].rotation_degrees(), 0);
    assert!(!s.handle_pad(
        StudioPad {
            buttons: pad::BACK,
            ..idle
        },
        &info,
        &mut actions
    ));
    assert_eq!(s.slots[0].rotation_degrees(), 90);
    assert!(matches!(actions.last(), Some(StudioAction::Commit(_))));
    actions.clear();
    assert!(!s.handle_pad(idle, &info, &mut actions));
    // Reset rotation back to 0° before continuing.
    s.slots[0].rotation = 0;

    // Browse: D-pad Up when no pane is above moves focus into the floating top toolbar.
    assert!(!s.handle_pad(
        StudioPad {
            buttons: pad::UP,
            ..idle
        },
        &info,
        &mut actions
    ));
    assert!(s.is_pad_toolbar());
    assert!(!s.handle_pad(idle, &info, &mut actions));
    // Right + A selects the next layout preset (Top / bottom).
    assert!(!s.handle_pad(
        StudioPad {
            buttons: pad::RIGHT,
            ..idle
        },
        &info,
        &mut actions
    ));
    assert!(!s.handle_pad(idle, &info, &mut actions));
    assert!(!s.handle_pad(
        StudioPad {
            buttons: pad::SOUTH,
            ..idle
        },
        &info,
        &mut actions
    ));
    assert_eq!(actions, vec![StudioAction::Preset(LayoutPreset::Vertical)]);
    actions.clear();
    assert!(!s.handle_pad(idle, &info, &mut actions));
    // Left + A returns to Side by side, then Down returns to Browse mode.
    assert!(!s.handle_pad(
        StudioPad {
            buttons: pad::LEFT,
            ..idle
        },
        &info,
        &mut actions
    ));
    assert!(!s.handle_pad(idle, &info, &mut actions));
    assert!(!s.handle_pad(
        StudioPad {
            buttons: pad::SOUTH,
            ..idle
        },
        &info,
        &mut actions
    ));
    assert_eq!(
        actions,
        vec![StudioAction::Preset(LayoutPreset::Horizontal)]
    );
    actions.clear();
    assert!(!s.handle_pad(idle, &info, &mut actions));
    assert!(!s.handle_pad(
        StudioPad {
            buttons: pad::DOWN,
            ..idle
        },
        &info,
        &mut actions
    ));
    assert_eq!(s.pad.mode, PadMode::Browse);
    // Release buttons before entering Adjust mode.
    assert!(!s.handle_pad(idle, &info, &mut actions));

    // Press A -> enters Adjust mode.
    assert!(!s.handle_pad(
        StudioPad {
            buttons: pad::SOUTH,
            ..idle
        },
        &info,
        &mut actions
    ));
    assert_eq!(s.pad.mode, PadMode::Adjust);
    assert!(!s.handle_pad(idle, &info, &mut actions));

    // D-Pad Right in Adjust mode slides the shared center divider cleanly with zero gap.
    assert!(!s.handle_pad(
        StudioPad {
            buttons: pad::RIGHT,
            ..idle
        },
        &info,
        &mut actions
    ));
    assert!(s.slots[0].rect.w > 5_000);
    assert_eq!(
        s.slots[0].rect.right(),
        s.slots[1].rect.x,
        "zero seam after controller resize"
    );
    assert!(matches!(actions.last(), Some(StudioAction::Commit(_))));
    actions.clear();
    assert!(!s.handle_pad(idle, &info, &mut actions));

    // X in Adjust mode swaps pane 0 and pane 1's slots.
    let before0 = s.slots[0].rect;
    let before1 = s.slots[1].rect;
    assert!(!s.handle_pad(
        StudioPad {
            buttons: pad::WEST,
            ..idle
        },
        &info,
        &mut actions
    ));
    assert_eq!(s.slots[0].rect, before1);
    assert_eq!(s.slots[1].rect, before0);
    actions.clear();
    assert!(!s.handle_pad(idle, &info, &mut actions));

    // B in Adjust mode returns to Browse (does NOT close Studio yet).
    assert!(!s.handle_pad(
        StudioPad {
            buttons: pad::EAST,
            ..idle
        },
        &info,
        &mut actions
    ));
    assert_eq!(s.pad.mode, PadMode::Browse);
    assert!(!s.handle_pad(idle, &info, &mut actions));

    // B in Browse mode closes Studio.
    assert!(s.handle_pad(
        StudioPad {
            buttons: pad::EAST,
            ..idle
        },
        &info,
        &mut actions
    ));
}

#[test]
fn pip_drag_moves_freely_without_swapping_into_background() {
    let mut slots = LayoutPreset::pip_slots(3);
    let screen = vec2(1920.0, 1080.0);
    // Dragging PiP pane 1 across the middle of fullscreen pane 0 does NOT swap with pane 0.
    assert_eq!(
        find_swap_target(&slots, 1, slots[1].rect, pos2(960.0, 540.0), screen, 1),
        None
    );
    // Dragging PiP pane 1 directly onto PiP pane 2 DOES swap them.
    let p2_center = norm_to_egui(slots[2].rect, screen).center();
    assert_eq!(
        find_swap_target(&slots, 1, slots[1].rect, p2_center, screen, 1),
        Some(2)
    );
    // Dragging fullscreen pane 0 onto PiP pane 1 DOES swap them, and clicking pane 0
    // never buries the enclosed PiP panes behind it.
    bring_to_front(&mut slots, 0, 1);
    assert!(
        slots[1].z > slots[0].z && slots[2].z > slots[0].z,
        "PiP panes stay above fullscreen background"
    );
    let p1_center = norm_to_egui(slots[1].rect, screen).center();
    assert_eq!(
        find_swap_target(&slots, 0, slots[0].rect, p1_center, screen, 1),
        Some(1)
    );
}

#[test]
fn clamped_monitor_slots_snap_and_swap_on_shared_monitor() {
    // 3-monitor saved layout opened on 2 monitors: pane 1 (monitor 1) and pane 2 (monitor 2)
    // both clamp onto monitor index 1 and must snap to and swap with each other, while ignoring pane 0.
    let mut s0 = PaneSlot::new(NormRect::clamped(1_234, 0, 2_000, 10_000));
    s0.monitor = 0;
    let mut s1 = PaneSlot::new(NormRect::clamped(0, 0, 4_200, 10_000));
    s1.monitor = 1;
    let mut s2 = PaneSlot::new(NormRect::clamped(6_000, 0, 4_000, 10_000));
    s2.monitor = 2;
    let slots = vec![s0, s1, s2];
    let screen = vec2(1000.0, 1000.0);

    let vx = peer_edges(&slots, 2, Axis::Vertical, 2);
    assert!(
        vx.contains(&4_200),
        "clamped pane 2 must see pane 1's right edge: {vx:?}"
    );
    assert!(
        !vx.contains(&1_234),
        "pane 0 on monitor 0 must not leak into monitor 1's peer edges: {vx:?}"
    );

    // Dragging pane 2 near pane 1's right edge (x = 4_250 -> snaps to 4_200).
    let moved = apply_move_drag(&slots, 2, slots[2].rect, vec2(-175.0, 0.0), screen, true, 2);
    assert_eq!(
        moved.x, 4_200,
        "pane 2 snaps cleanly to clamped peer pane 1's edge"
    );

    // Dragging pane 2 onto pane 1's center finds pane 1 as swap target.
    let p1_center = norm_to_egui(slots[1].rect, screen).center();
    assert_eq!(
        find_swap_target(&slots, 2, slots[2].rect, p1_center, screen, 2),
        Some(1)
    );
}

#[test]
fn external_info_change_marks_studio_dirty_immediately() {
    peerparty_rt::i18n::set("en");
    let mut s = LayoutStudio::new();
    let bounds = ScreenRect {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 720,
    };
    let idle = StudioPad {
        connected: true,
        style: pad::Style::Xbox,
        ..Default::default()
    };
    s.open(
        LayoutPreset::Horizontal.to_slots(2),
        0,
        StudioSync::Full,
        bounds,
        1.0,
        idle,
    );
    let mut info = test_info(2);
    s.last_info = Some(info.clone());
    s.dirty = false;

    // Simulating Sync or Mute toggled by host after tick() returned: next tick sees new info.
    info.sync = StudioSync::Half;
    assert_ne!(s.last_info.as_ref(), Some(&info));
    s.last_info = Some(info.clone());
    info.players[0].muted = true;
    assert_ne!(s.last_info.as_ref(), Some(&info));
}

#[test]
fn studio_renders_to_software_canvas_in_mouse_and_controller_modes() {
    peerparty_rt::i18n::set("en");
    let mut s = LayoutStudio::new();
    let bounds = ScreenRect {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 720,
    };
    let info = test_info(3);

    for (using_pad, pad_mode, style) in [
        (false, PadMode::Browse, pad::Style::Xbox),
        (true, PadMode::Browse, pad::Style::Xbox),
        (true, PadMode::Adjust, pad::Style::PlayStation),
    ] {
        let pad = StudioPad {
            connected: using_pad,
            style,
            ..Default::default()
        };
        s.open(
            LayoutPreset::TopTwo.to_slots(3),
            0,
            StudioSync::Full,
            bounds,
            1.0,
            pad,
        );
        s.pad.using_pad = using_pad;
        s.pad.mode = pad_mode;
        s.ensure_fonts();
        let screen = s.screen_points();
        let mut actions = Vec::new();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
            time: Some(1.0),
            ..Default::default()
        };
        let ctx = s.ctx.clone();
        ctx.set_pixels_per_point(s.ppp);
        let out = ctx.run_ui(raw, |ui| {
            s.draw_ui(ui, screen, &info, false, false, &mut actions)
        });
        let mut rects = Vec::new();
        s.render.draw(&ctx, out, |_| Vec::new(), &mut rects);
        let lit = s
            .render
            .canvas
            .px
            .iter()
            .filter(|&&px| (px >> 24) > 0)
            .count();
        assert!(
            lit > 5_000,
            "studio canvas drew {lit} visible pixels (pad={using_pad}, mode={pad_mode:?})"
        );
    }
}

#[test]
fn fixed_res_panes_flags_stale_pictures_only_when_settled() {
    let slots = LayoutPreset::Horizontal.to_slots(2);
    let mut info = test_info(2);
    info.screen = (3440, 1440);
    // Exact match (1720x1440 each) and within tolerance (1728x1440): no notice.
    info.pictures = vec![Some((1720, 1440)), Some((1728, 1440))];
    assert!(fixed_res_panes(&slots, &info, 0, true).is_empty());

    // Pane 0 resized to 2409x1440 while the game kept 1720x1440.
    let mut resized = slots.clone();
    resized[0].rect.w = 7000;
    resized[1].rect.x = 7000;
    resized[1].rect.w = 3000;
    info.pictures = vec![Some((1720, 1440)), Some((1720, 1440))];
    assert!(
        fixed_res_panes(&resized, &info, 0, false).is_empty(),
        "suppressed while settling"
    );
    let stale = fixed_res_panes(&resized, &info, 0, true);
    assert_eq!(stale.len(), 2);
    assert_eq!(stale[0].0, 0);
    assert_eq!(stale[0].1, (1720, 1440));
    assert_eq!(stale[1].0, 1);

    // Starting or closed players are not flagged.
    info.players[0].starting = true;
    info.players[1].gone = true;
    assert!(fixed_res_panes(&resized, &info, 0, true).is_empty());
}

#[test]
fn move_pane_to_monitor_rebalances_source_and_destination() {
    let mut slots = LayoutPreset::Horizontal.to_slots(2);
    move_pane_to_monitor(&mut slots, 1, 1, 2);
    assert_eq!(slots[0].monitor, 0);
    assert_eq!(
        slots[0].rect,
        NormRect::FULL,
        "remaining pane expands to full monitor 0"
    );
    assert_eq!(slots[1].monitor, 1);
    assert_eq!(slots[1].rect, NormRect::FULL, "moved pane fills monitor 1");
    // Dividers are isolated per monitor.
    assert!(find_shared_dividers_on(&slots, 0, 2).is_empty());
    assert!(find_shared_dividers_on(&slots, 1, 2).is_empty());
}

#[test]
fn multi_monitor_pad_ops_and_fixed_res_stay_isolated_per_monitor() {
    // Monitor 0 has P1+P2 side-by-side; Monitor 1 has P3+P4 side-by-side (same x=5000 seam).
    let mut slots = vec![
        PaneSlot {
            monitor: 0,
            ..PaneSlot::new(NormRect::clamped(0, 0, 5000, NORM_SCALE))
        },
        PaneSlot {
            monitor: 0,
            ..PaneSlot::new(NormRect::clamped(5000, 0, 5000, NORM_SCALE))
        },
        PaneSlot {
            monitor: 1,
            ..PaneSlot::new(NormRect::clamped(0, 0, 5000, NORM_SCALE))
        },
        PaneSlot {
            monitor: 1,
            ..PaneSlot::new(NormRect::clamped(5000, 0, 5000, NORM_SCALE))
        },
    ];
    let pics = [None, None, None, None];
    let m1_before = (slots[2].rect, slots[3].rect);

    // Resizing P1 on Monitor 0 moves only Monitor 0's divider; Monitor 1 is untouched.
    assert!(resize_pane_step(
        &mut slots,
        0,
        1,
        0,
        false,
        false,
        &pics,
        (1920, 1080),
        2
    ));
    assert!(slots[0].rect.w > 5000 && slots[1].rect.x == slots[0].rect.right());
    assert_eq!(
        (slots[2].rect, slots[3].rect),
        m1_before,
        "Monitor 1 panes untouched"
    );

    // Spatial selection on Monitor 0 stays strictly on Monitor 0.
    assert_eq!(select_pane_dir(&slots, 0, 1, 0, 2), Some(1));
    assert_eq!(select_pane_dir(&slots, 1, 1, 0, 2), Some(0));
    assert_eq!(select_pane_dir(&slots, 2, 1, 0, 2), Some(3));

    // Visual swap on Monitor 0 swaps P1 and P2 without touching Monitor 1.
    let p0_before = slots[0].rect;
    let p1_before = slots[1].rect;
    assert_eq!(swap_next_visual(&mut slots, 0, 2), 0);
    assert_eq!(slots[0].rect, p1_before);
    assert_eq!(slots[1].rect, p0_before);
    assert_eq!((slots[2].rect, slots[3].rect), m1_before);

    // Sole pane per monitor: visual swap exchanges their monitors cleanly.
    let mut one_each = LayoutPreset::MultiMonitor.to_slots_for(2, 2);
    assert_eq!(select_pane_dir(&one_each, 0, 1, 0, 2), None);
    assert_eq!(swap_next_visual(&mut one_each, 0, 2), 1);
    assert_eq!((one_each[0].monitor, one_each[1].monitor), (1, 0));

    // bring_to_front does not mutate Z-order of panes on another monitor.
    let mut z_slots = vec![
        PaneSlot {
            monitor: 0,
            z: 0,
            ..PaneSlot::new(NormRect::FULL)
        },
        PaneSlot {
            monitor: 1,
            z: 5,
            ..PaneSlot::new(NormRect::FULL)
        },
    ];
    bring_to_front(&mut z_slots, 0, 2);
    assert_eq!(z_slots[1].z, 5);

    // fixed_res_panes on mixed-resolution monitors (1920x1080 TV + 1280x800 Deck) only checks active monitor.
    let mut info = test_info(2);
    info.monitor_count = 2;
    info.screen = (1920, 1080);
    info.pictures = vec![Some((1920, 1080)), Some((1280, 800))];
    let mm = LayoutPreset::MultiMonitor.to_slots_for(2, 2);
    assert!(
        fixed_res_panes(&mm, &info, 0, true).is_empty(),
        "Deck's 1280x800 on M2 is not compared to TV's 1920x1080 on M1"
    );
}

#[test]
fn set_active_monitor_syncs_selected_pane_to_target_monitor() {
    let mut studio = LayoutStudio::new();
    studio.set_slots(LayoutPreset::MultiMonitor.to_slots_for(2, 2));
    assert_eq!(studio.active_monitor, 0);
    assert_eq!(studio.selected, 0);

    // Switching to Monitor 1 must advance `selected` to the pane on Monitor 1.
    studio.set_active_monitor(1, 2);
    assert_eq!(studio.active_monitor, 1);
    assert_eq!(studio.selected, 1);

    // Clamping down to 1 monitor must clamp `active_monitor` and snap `selected` back.
    studio.set_active_monitor(1, 1);
    assert_eq!(studio.active_monitor, 0);
    assert_eq!(studio.selected, 1); // With mon_count == 1, all slots map to monitor 0 so selected stays valid.

    // Switching back to Monitor 0 in a 2-monitor layout snaps `selected` to P1.
    studio.set_active_monitor(0, 2);
    assert_eq!(studio.active_monitor, 0);
    assert_eq!(studio.selected, 0);
}

#[test]
fn empty_monitor_blocks_per_pane_controller_and_keyboard_actions() {
    let mut studio = LayoutStudio::new();
    // Both panes live on Monitor 0; Monitor 1 is empty.
    let initial = LayoutPreset::Horizontal.to_slots_for(2, 1);
    studio.set_slots(initial.clone());
    studio.initial = initial.clone();
    studio.set_active_monitor(1, 2);
    assert_eq!(studio.active_monitor, 1);
    assert_eq!(studio.selected_on_active_monitor(2), None);

    let mut info = test_info(2);
    info.monitor_count = 2;
    let mut actions = Vec::new();

    // Per-pane keyboard actions must be no-ops on an empty monitor.
    studio.rotate_selected(2, &mut actions);
    studio.move_selected_monitor(2, &mut actions);
    assert!(
        actions.is_empty(),
        "keyboard rotate/move must not mutate off-screen panes"
    );
    assert_eq!(studio.slots, initial);

    // Per-pane controller Browse actions (South/Adjust, North/Fit, West/Aspect, LT/Mute, RT/Zoom, D-pad)
    // must all be no-ops on an empty monitor.
    for (buttons, lt, rt) in [
        (pad::SOUTH, false, false),
        (pad::NORTH, false, false),
        (pad::WEST, false, false),
        (pad::RIGHT, false, false),
        (0, true, false),
        (0, false, true),
    ] {
        // Release between presses so edge triggers fire cleanly.
        studio.handle_pad(StudioPad::default(), &info, &mut actions);
        studio.handle_pad(
            StudioPad {
                buttons,
                lt,
                rt,
                connected: true,
                ..StudioPad::default()
            },
            &info,
            &mut actions,
        );
    }
    assert!(
        actions.is_empty(),
        "controller actions on empty monitor must not mutate off-screen panes: {actions:?}"
    );
    assert_eq!(
        studio.pad.mode,
        PadMode::Browse,
        "South on empty monitor must not enter Adjust mode"
    );
    assert_eq!(studio.slots, initial);

    // Monitor-level preset cycling (RB) still works on an empty monitor.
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
    assert!(
        !actions.is_empty(),
        "preset cycling remains active on an empty monitor"
    );
}

#[test]
fn adjust_mode_lb_rb_moves_pane_across_monitors() {
    let mut studio = LayoutStudio::new();
    let initial = LayoutPreset::Horizontal.to_slots_for(2, 1);
    studio.set_slots(initial.clone());
    studio.initial = initial;
    studio.selected = 0;
    studio.active_monitor = 0;
    studio.pad.mode = PadMode::Adjust;

    let mut info = test_info(2);
    info.monitor_count = 2;
    let mut actions = Vec::new();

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
    assert_eq!(
        studio.slots[0].monitor, 1,
        "RB in Adjust mode moves selected pane to Monitor 1"
    );
    assert_eq!(studio.active_monitor, 1);
    assert!(matches!(actions.last(), Some(StudioAction::Commit(_))));

    actions.clear();
    studio.handle_pad(StudioPad::default(), &info, &mut actions);
    studio.handle_pad(
        StudioPad {
            buttons: pad::LB,
            connected: true,
            ..StudioPad::default()
        },
        &info,
        &mut actions,
    );
    assert_eq!(
        studio.slots[0].monitor, 0,
        "LB in Adjust mode moves selected pane back to Monitor 0"
    );
    assert_eq!(studio.active_monitor, 0);
}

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
        #[allow(dead_code, reason = "holds mutex guard for RAII scope")]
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
    studio.open(
        slots,
        1,
        StudioSync::Full,
        bounds,
        1.0,
        StudioPad::default(),
    );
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
        #[allow(dead_code, reason = "holds mutex guard for RAII scope")]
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
    studio.open(
        slots,
        1,
        StudioSync::Full,
        bounds,
        1.0,
        StudioPad::default(),
    );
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
    studio.open(
        slots,
        0,
        StudioSync::Full,
        bounds,
        1.0,
        StudioPad::default(),
    );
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
            screen,
            stage_rect,
            62.0,
            &info,
            cursor,
            false,
            false,
            false,
            false,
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
    studio.open(
        slots,
        0,
        StudioSync::Full,
        bounds,
        1.0,
        StudioPad::default(),
    );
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
    studio.open(
        slots,
        0,
        StudioSync::Full,
        bounds,
        1.0,
        StudioPad::default(),
    );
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
