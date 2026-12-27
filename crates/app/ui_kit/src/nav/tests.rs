use super::pick::pick_in_list;
use super::*;
use egui::{pos2, vec2};

fn make_node(id: &str, x: f32, y: f32, w: f32, h: f32, scope: &str, order: u32) -> NavNode {
    NavNode {
        id: egui::Id::unique(id),
        rect: Rect::from_min_size(pos2(x, y), vec2(w, h)),
        scope: egui::Id::unique(scope),
        trapped: false,
        is_popup: false,
        locks_horizontal: false,
        locks_vertical: false,
        order,
    }
}

#[test]
fn vertical_nav_steps_row_by_row_without_skipping_misaligned_buttons() {
    // Row 1: right-aligned switch (x=698..740, y=100..124)
    // Row 2: left-aligned action button (x=100..220, y=150..184)
    // Row 3: right-aligned switch (x=698..740, y=210..234)
    let n1 = make_node("sw1", 698.0, 100.0, 42.0, 24.0, "s", 0);
    let n2 = make_node("btn", 100.0, 150.0, 120.0, 34.0, "s", 1);
    let n3 = make_node("sw2", 698.0, 210.0, 42.0, 24.0, "s", 2);
    let nodes = [n1, n2, n3];

    let next =
        pick_in_list(&nodes, n1, NavDir::Down, n1.rect.center()).expect("should step to row 2");
    assert_eq!(
        next.id, n2.id,
        "must not skip left-aligned row 2 to reach aligned row 3"
    );

    let next2 = pick_in_list(
        &nodes,
        n2,
        NavDir::Down,
        pos2(n1.rect.center().x, n2.rect.center().y),
    )
    .expect("should step to row 3");
    assert_eq!(next2.id, n3.id);
}

#[test]
fn sticky_cross_axis_keeps_column_reversible_across_wide_rows() {
    let ctx = egui::Context::default();
    widgets::set_nav_mode(true);
    let a_left = make_node("a-left", 100.0, 100.0, 80.0, 30.0, "s", 0);
    let a_right = make_node("a-right", 300.0, 100.0, 80.0, 30.0, "s", 1);
    let wide = make_node("wide", 100.0, 145.0, 280.0, 34.0, "s", 2);
    let b_left = make_node("b-left", 100.0, 195.0, 80.0, 30.0, "s", 3);
    let b_right = make_node("b-right", 300.0, 195.0, 80.0, 30.0, "s", 4);

    {
        let st_arc = state_for(&ctx);
        let mut st = st_arc.lock();
        st.prev_nodes = vec![a_left, a_right, wide, b_left, b_right];
    }
    ctx.memory_mut(|m| m.request_focus(a_right.id));

    assert_eq!(step(&ctx, NavDir::Down), StepOutcome::Moved(wide.id));
    // Moving Down again from wide must land on b_right (sticky X = a_right.center().x), not b_left!
    assert_eq!(step(&ctx, NavDir::Down), StepOutcome::Moved(b_right.id));
    // Moving Up twice must return cleanly to a_right!
    assert_eq!(step(&ctx, NavDir::Up), StepOutcome::Moved(wide.id));
    assert_eq!(step(&ctx, NavDir::Up), StepOutcome::Moved(a_right.id));
}

#[test]
fn horizontal_nav_never_jumps_diagonally_to_other_rows() {
    let row1_a = make_node("r1a", 100.0, 100.0, 80.0, 30.0, "s", 0);
    let row1_b = make_node("r1b", 200.0, 100.0, 80.0, 30.0, "s", 1);
    let row2_far = make_node("r2", 340.0, 160.0, 80.0, 30.0, "s", 2);
    let nodes = [row1_a, row1_b, row2_far];

    assert_eq!(
        pick_in_list(&nodes, row1_a, NavDir::Right, row1_a.rect.center()).map(|n| n.id),
        Some(row1_b.id)
    );
    assert!(
        pick_in_list(&nodes, row1_b, NavDir::Right, row1_b.rect.center()).is_none(),
        "pressing Right at the end of row 1 must not jump diagonally down to row 2"
    );
}

#[test]
fn trapped_scope_never_escapes_to_top_bar() {
    let ctx = egui::Context::default();
    widgets::set_nav_mode(true);
    let top_tab = make_node("top-tab", 100.0, 10.0, 90.0, 32.0, "top", 0);
    let mut panel_btn = make_node("panel-btn", 100.0, 80.0, 120.0, 32.0, "panel", 1);
    panel_btn.trapped = true;

    {
        let st_arc = state_for(&ctx);
        let mut st = st_arc.lock();
        st.prev_nodes = vec![top_tab, panel_btn];
    }
    ctx.memory_mut(|m| m.request_focus(panel_btn.id));

    assert_eq!(
        step(&ctx, NavDir::Up),
        StepOutcome::Blocked,
        "Up from top of trapped panel must not jump to top bar"
    );
}

#[test]
fn vanishing_focused_widget_recovers_to_nearest_survivor() {
    let ctx = egui::Context::default();
    widgets::set_nav_mode(true);
    let top = make_node("top", 100.0, 40.0, 120.0, 30.0, "panel", 0);
    let doomed = make_node("doomed", 100.0, 200.0, 120.0, 30.0, "panel", 1);
    let neighbor = make_node("neighbor", 100.0, 240.0, 120.0, 30.0, "panel", 2);

    // Frame 1: `doomed` is focused and present.
    ctx.memory_mut(|m| m.request_focus(doomed.id));
    {
        let st_arc = state_for(&ctx);
        let mut st = st_arc.lock();
        st.cur_nodes = vec![top, doomed, neighbor];
    }
    end_frame(&ctx);

    // Frame 2: `doomed` disappears; `end_frame` must recover focus to `neighbor` (closest), not `top`.
    {
        let st_arc = state_for(&ctx);
        let mut st = st_arc.lock();
        st.cur_nodes = vec![top, neighbor];
    }
    end_frame(&ctx);
    assert_eq!(ctx.memory(|m| m.focused()), Some(neighbor.id));
}

#[test]
fn rising_edges_and_bool_track_transitions() {
    let mut prev = 0u32;
    assert_eq!(
        rising_edges(pad::SOUTH | pad::UP, &mut prev),
        pad::SOUTH | pad::UP
    );
    assert_eq!(rising_edges(pad::SOUTH | pad::UP, &mut prev), 0);
    assert_eq!(rising_edges(pad::SOUTH | pad::DOWN, &mut prev), pad::DOWN);
    assert_eq!(rising_edges(0, &mut prev), 0);
    assert_eq!(prev, 0);

    let mut prev_b = false;
    assert!(rising_edge_bool(true, &mut prev_b));
    assert!(!rising_edge_bool(true, &mut prev_b));
    assert!(!rising_edge_bool(false, &mut prev_b));
    assert!(rising_edge_bool(true, &mut prev_b));
}

#[test]
fn bumper_and_dir_deltas_handle_single_and_canceling_inputs() {
    assert_eq!(bumper_delta(0), 0);
    assert_eq!(bumper_delta(pad::LB), -1);
    assert_eq!(bumper_delta(pad::RB), 1);
    assert_eq!(bumper_delta(pad::LB | pad::RB), 0);

    assert_eq!(dir_delta(0), (0, 0));
    assert_eq!(dir_delta(pad::LEFT), (-1, 0));
    assert_eq!(dir_delta(pad::RIGHT | pad::DOWN), (1, 1));
    assert_eq!(dir_delta(pad::UP | pad::DOWN), (0, 0));
    assert_eq!(dir_delta(pad::LEFT | pad::RIGHT), (0, 0));
}

#[test]
fn step_index_wrap_and_clamp_cover_edges_and_empty() {
    assert_eq!(step_index_wrap(0, 0, 1), 0);
    assert_eq!(step_index_wrap(0, 4, -1), 3);
    assert_eq!(step_index_wrap(3, 4, 1), 0);
    assert_eq!(step_index_wrap(1, 4, -5), 0);
    assert_eq!(step_index_wrap(0, 3, i32::MIN), 1);

    assert_eq!(step_index_clamp(0, 0, 1), 0);
    assert_eq!(step_index_clamp(0, 4, -1), 0);
    assert_eq!(step_index_clamp(3, 4, 1), 3);
    assert_eq!(step_index_clamp(1, 4, 2), 3);
    assert_eq!(step_index_clamp(2, 4, i32::MIN), 0);
    assert_eq!(step_index_clamp(9, 4, 0), 3);
}

#[test]
fn cycle_slice_wraps_and_defaults_missing_items() {
    let tabs = ["a", "b", "c"];
    assert_eq!(cycle_slice(&tabs, &"a", 1), Some(&"b"));
    assert_eq!(cycle_slice(&tabs, &"a", -1), Some(&"c"));
    assert_eq!(cycle_slice(&tabs, &"c", 1), Some(&"a"));
    assert_eq!(cycle_slice(&tabs, &"missing", 1), Some(&"b"));
    let empty: [&str; 0] = [];
    assert_eq!(cycle_slice(&empty, &"a", 1), None);
}

#[test]
fn step_grid_index_steps_rows_cols_and_clamps() {
    assert_eq!(step_grid_index(None, 0, 3, pad::RIGHT), None);
    assert_eq!(step_grid_index(None, 7, 3, pad::DOWN), Some(0));
    assert_eq!(step_grid_index(Some(1), 7, 3, 0), None);
    assert_eq!(step_grid_index(Some(1), 7, 3, pad::RIGHT), Some(2));
    assert_eq!(step_grid_index(Some(0), 7, 3, pad::LEFT), Some(0));
    assert_eq!(step_grid_index(Some(1), 7, 3, pad::DOWN), Some(4));
    assert_eq!(step_grid_index(Some(5), 7, 3, pad::DOWN), Some(6));
    assert_eq!(step_grid_index(Some(4), 7, 3, pad::UP), Some(1));
    assert_eq!(step_grid_index(Some(1), 7, 3, pad::UP), Some(0));
}

#[test]
fn stick_scroll_velocity_respects_deadzone_and_sign() {
    assert_eq!(stick_scroll_velocity(0.0), 0.0);
    assert_eq!(stick_scroll_velocity(f32::NAN), 0.0);
    assert_eq!(stick_scroll_velocity(f32::INFINITY), 0.0);
    assert_eq!(stick_scroll_velocity(f32::NEG_INFINITY), 0.0);
    assert_eq!(stick_scroll_velocity(0.25), 0.0);
    assert_eq!(stick_scroll_velocity(-0.25), 0.0);
    assert!((stick_scroll_velocity(1.0) - STICK_SCROLL_MAX_SPEED).abs() < 1e-3);
    assert!((stick_scroll_velocity(-1.0) + STICK_SCROLL_MAX_SPEED).abs() < 1e-3);
    assert!(stick_scroll_velocity(0.5) > 0.0);
    assert!(stick_scroll_velocity(-0.5) < 0.0);
}

#[test]
fn push_key_tap_and_dispatch_pad_keys_emit_expected_events() {
    let mut events = Vec::new();
    push_key_tap(&mut events, egui::Key::Escape);
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0],
        egui::Event::Key {
            key: egui::Key::Escape,
            pressed: true,
            ..
        }
    ));
    assert!(matches!(
        events[1],
        egui::Event::Key {
            key: egui::Key::Escape,
            pressed: false,
            ..
        }
    ));

    let ctx = egui::Context::default();
    let mut keys = Vec::new();
    let res = dispatch_pad_keys(&ctx, pad::DOWN | pad::SOUTH, |k| keys.push(k));
    assert!(!res.moved);
    assert!(res.emitted_key);
    assert!(res.any());
    assert_eq!(keys, vec![egui::Key::ArrowDown, egui::Key::Enter]);
}
