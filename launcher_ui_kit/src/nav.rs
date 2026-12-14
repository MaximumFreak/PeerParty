//! Console-grade spatial focus navigation shared by the launcher (`ui/`) and the
//! in-game Zoom-Out Shell (`host/shell_ui/`).
//!
//! Replaces egui's erratic global arrow-key distance heuristic with:
//! - **Row-first vertical navigation** with sticky cross-axis anchor memory so moving
//!   up/down steps cleanly row-by-row without skipping misaligned buttons or drifting.
//! - **Same-row horizontal navigation** that stays on the current horizontal band and
//!   never teleports diagonally to unrelated rows when pressing past an edge.
//! - **Scope isolation** (top bar, side panels, game details drawer, modals, and open
//!   popups) so D-pad navigation stays cleanly inside the active surface.
//! - **Nearest-survivor focus recovery** when the currently focused control disappears
//!   (e.g. dismissing an alert, closing a confirmation, or a device/peer disconnecting).

use peerparty_base::sync::Mutex;
use peerparty_launcher_input::pad;
use std::sync::Arc;

use eframe::egui::{self, Pos2, Rect, Response, Ui};

use super::widgets;

/// Bitmask of the four cardinal D-pad / left-stick navigation directions.
pub const DIR_MASK: u32 = pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT;

/// Bitmask of gamepad buttons that wake initial focus when nothing is focused.
pub const NAV_WAKE_MASK: u32 = DIR_MASK | pad::SOUTH;

/// Deadzone threshold for right-stick vertical scrolling.
pub const STICK_SCROLL_DEADZONE: f32 = 0.25;

/// Maximum right-stick scroll velocity in logical pixels per second.
pub const STICK_SCROLL_MAX_SPEED: f32 = 1400.0;

/// Outcome of dispatching gamepad directional and confirm buttons through spatial nav.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PadKeyDispatch {
    /// At least one directional press moved spatial focus directly.
    pub moved: bool,
    /// At least one synthetic key event was emitted to egui.
    pub emitted_key: bool,
}

impl PadKeyDispatch {
    /// Returns `true` if either spatial focus moved or a key event was emitted.
    #[inline]
    pub fn any(self) -> bool {
        self.moved || self.emitted_key
    }
}

/// Extracts newly pressed button bits (`current & !*prev`) and updates `*prev`.
#[inline]
pub fn rising_edges(current: u32, prev: &mut u32) -> u32 {
    let pressed = current & !*prev;
    *prev = current;
    pressed
}

/// Extracts a rising boolean edge (`current && !*prev`) and updates `*prev`.
#[inline]
pub fn rising_edge_bool(current: bool, prev: &mut bool) -> bool {
    let pressed = current && !*prev;
    *prev = current;
    pressed
}

/// Returns `-1` for `LB`, `+1` for `RB`, and `0` when neither (or both) are pressed.
#[inline]
pub fn bumper_delta(buttons: u32) -> i32 {
    i32::from(buttons & pad::RB != 0) - i32::from(buttons & pad::LB != 0)
}

/// Converts directional button bits (`LEFT`/`RIGHT`, `UP`/`DOWN`) into a `(dx, dy)` step vector
/// with each component in `-1..=1`.
#[inline]
pub fn dir_delta(buttons: u32) -> (i32, i32) {
    let dx = i32::from(buttons & pad::RIGHT != 0) - i32::from(buttons & pad::LEFT != 0);
    let dy = i32::from(buttons & pad::DOWN != 0) - i32::from(buttons & pad::UP != 0);
    (dx, dy)
}

/// Steps `current` by `delta` within `0..len` with Euclidean wrap-around.
/// Returns `0` when `len == 0`.
#[inline]
pub fn step_index_wrap(current: usize, len: usize, delta: i32) -> usize {
    if len == 0 {
        return 0;
    }
    let len_i = len as isize;
    let cur = (current % len) as isize;
    let d = (delta as isize).rem_euclid(len_i);
    ((cur + d) % len_i) as usize
}

/// Steps `current` by `delta` within `0..len`, clamping at both ends.
/// Returns `0` when `len == 0`.
#[inline]
pub fn step_index_clamp(current: usize, len: usize, delta: i32) -> usize {
    if len == 0 {
        return 0;
    }
    let max = (len - 1) as isize;
    let cur = current.min(len - 1) as isize;
    cur.saturating_add(delta as isize).clamp(0, max) as usize
}

/// Cycles `current` inside `items` by `delta` with wrap-around (defaulting to index `0` if
/// `current` is absent). Returns `None` only when `items` is empty.
pub fn cycle_slice<'a, T: PartialEq>(items: &'a [T], current: &T, delta: i32) -> Option<&'a T> {
    if items.is_empty() {
        return None;
    }
    let idx = items.iter().position(|x| x == current).unwrap_or(0);
    items.get(step_index_wrap(idx, items.len(), delta))
}

/// Steps a 2D row-major grid selection by directional button bits (`RIGHT`/`LEFT` step by 1,
/// `DOWN`/`UP` step by `cols.max(1)`), clamping to `0..len`. When `current` is `None`, any
/// directional press selects index `0`. Returns `None` when `len == 0` or no direction is set.
pub fn step_grid_index(
    current: Option<usize>,
    len: usize,
    cols: usize,
    buttons: u32,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let row_step = cols.clamp(1, i32::MAX as usize) as i32;
    let delta = if buttons & pad::RIGHT != 0 {
        1
    } else if buttons & pad::LEFT != 0 {
        -1
    } else if buttons & pad::DOWN != 0 {
        row_step
    } else if buttons & pad::UP != 0 {
        -row_step
    } else {
        return None;
    };
    Some(current.map_or(0, |at| step_index_clamp(at, len, delta)))
}

/// Maps a normalized right-stick Y axis (`-1.0..=1.0`) to scroll velocity in logical px/s,
/// applying [`STICK_SCROLL_DEADZONE`] and a `1.5` response curve. Returns `0.0` inside deadzone.
#[inline]
pub fn stick_scroll_velocity(axis: f32) -> f32 {
    if axis.abs() <= STICK_SCROLL_DEADZONE {
        return 0.0;
    }
    let norm =
        ((axis.abs() - STICK_SCROLL_DEADZONE) / (1.0 - STICK_SCROLL_DEADZONE)).clamp(0.0, 1.0);
    axis.signum() * norm.powf(1.5) * STICK_SCROLL_MAX_SPEED
}

/// Pushes a synthetic key press + release pair onto `events` with no modifiers.
pub fn push_key_tap(events: &mut Vec<egui::Event>, key: egui::Key) {
    for pressed in [true, false] {
        events.push(egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
    }
}

/// Dispatches gamepad directional bits through [`step`], invoking `emit_key` with the matching
/// arrow key on `PassThrough`/`Unhandled` and with [`egui::Key::Enter`] when `pad::SOUTH` fires.
pub fn dispatch_pad_keys(
    ctx: &egui::Context,
    fire: u32,
    mut emit_key: impl FnMut(egui::Key),
) -> PadKeyDispatch {
    let mut out = PadKeyDispatch::default();
    for (bit, dir, key) in [
        (pad::UP, NavDir::Up, egui::Key::ArrowUp),
        (pad::DOWN, NavDir::Down, egui::Key::ArrowDown),
        (pad::LEFT, NavDir::Left, egui::Key::ArrowLeft),
        (pad::RIGHT, NavDir::Right, egui::Key::ArrowRight),
    ] {
        if fire & bit != 0 {
            match step(ctx, dir) {
                StepOutcome::Moved(_) => out.moved = true,
                StepOutcome::Blocked => {}
                StepOutcome::PassThrough | StepOutcome::Unhandled => {
                    emit_key(key);
                    out.emitted_key = true;
                }
            }
        }
    }
    if fire & pad::SOUTH != 0 {
        emit_key(egui::Key::Enter);
        out.emitted_key = true;
    }
    out
}

/// Cardinal direction for D-pad / stick spatial focus moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDir {
    Up,
    Down,
    Left,
    Right,
}

/// Optional directional axis locks for controls that consume Left/Right or Up/Down
/// internally (such as `stepper`, `sparkline`, or desktop `TextEdit`).
#[derive(Clone, Copy, Debug, Default)]
pub struct NavFlags {
    pub locks_horizontal: bool,
    pub locks_vertical: bool,
}

/// Outcome of attempting one spatial navigation step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    /// Focus moved to the returned widget ID.
    Moved(egui::Id),
    /// Focus is at the boundary of the current scope/row; swallow the directional key
    /// so egui's built-in heuristic does not jump to an unrelated widget.
    Blocked,
    /// The focused widget consumes this axis (e.g. `stepper` or `sparkline` Left/Right);
    /// forward the corresponding `Key::Arrow*` event to egui.
    PassThrough,
    /// No navigation nodes have been recorded yet; caller may fall back to default keys.
    Unhandled,
}

#[derive(Clone, Copy, Debug)]
struct NavNode {
    id: egui::Id,
    rect: Rect,
    scope: egui::Id,
    trapped: bool,
    is_popup: bool,
    locks_horizontal: bool,
    locks_vertical: bool,
    order: u32,
}

#[derive(Clone, Copy, Debug)]
struct ScopeEntry {
    id: egui::Id,
    trapped: bool,
}

#[derive(Clone, Copy, Debug)]
struct FocusSnapshot {
    id: egui::Id,
    rect: Rect,
    scope: egui::Id,
}

#[derive(Default)]
struct NavState {
    pass_nr: u64,
    prev_nodes: Vec<NavNode>,
    cur_nodes: Vec<NavNode>,
    scope_stack: Vec<ScopeEntry>,
    /// Bidirectional horizontal scope bridges for this pass (e.g. Library <-> Details).
    cur_h_bridges: Vec<(egui::Id, egui::Id)>,
    prev_h_bridges: Vec<(egui::Id, egui::Id)>,
    /// One-way Down scope bridges for this pass (e.g. TopBar -> active panel).
    cur_down_bridges: Vec<(egui::Id, egui::Id)>,
    prev_down_bridges: Vec<(egui::Id, egui::Id)>,
    /// Bidirectional vertical (Up/Down) scope bridges for this pass (e.g. header/footer <-> columns).
    cur_v_bridges: Vec<(egui::Id, egui::Id)>,
    prev_v_bridges: Vec<(egui::Id, egui::Id)>,
    /// Sticky cross-axis anchor for reversible Up/Down and Left/Right movement.
    anchor: Option<Pos2>,
    anchor_for_id: Option<egui::Id>,
    /// Last confirmed focus present in `cur_nodes`, used for nearest-survivor recovery.
    last_focus: Option<FocusSnapshot>,
    /// Focus saved right before entering an open popup so closing it restores focus.
    popup_return_focus: Option<egui::Id>,
}

const NAV_STATE_KEY: &str = "peerparty-spatial-nav-state";

fn state_for(ctx: &egui::Context) -> Arc<Mutex<NavState>> {
    let key = egui::Id::unique(NAV_STATE_KEY);
    if let Some(st) = ctx.data(|d| d.get_temp::<Arc<Mutex<NavState>>>(key)) {
        return st;
    }
    let st = Arc::new(Mutex::new(NavState::default()));
    ctx.data_mut(|d| d.insert_temp(key, st.clone()));
    st
}

fn rotate_if_new_pass(st: &mut NavState, pass_nr: u64) {
    if st.pass_nr != pass_nr {
        st.prev_nodes = std::mem::take(&mut st.cur_nodes);
        st.prev_h_bridges = std::mem::take(&mut st.cur_h_bridges);
        st.prev_down_bridges = std::mem::take(&mut st.cur_down_bridges);
        st.prev_v_bridges = std::mem::take(&mut st.cur_v_bridges);
        st.scope_stack.clear();
        st.pass_nr = pass_nr;
    }
}

/// Runs `add` inside a named navigation scope so D-pad moves stay within this logical
/// panel/column unless bridged explicitly.
pub fn scope<R>(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    run_scope(ui, egui::Id::unique(id_salt), false, add)
}

/// Runs `add` inside a trapped navigation scope (modals, side panels, detail drawers)
/// that D-pad navigation cannot escape.
pub fn scope_trapped<R>(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    run_scope(ui, egui::Id::unique(id_salt), true, add)
}

fn run_scope<R>(
    ui: &mut Ui,
    scope_id: egui::Id,
    trapped: bool,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let st_arc = state_for(ui.ctx());
    let pass_nr = ui.ctx().cumulative_pass_nr();
    {
        let mut st = st_arc.lock();
        rotate_if_new_pass(&mut st, pass_nr);
        st.scope_stack.push(ScopeEntry {
            id: scope_id,
            trapped,
        });
    }
    let out = add(ui);
    {
        let mut st = st_arc.lock();
        if st.scope_stack.last().is_some_and(|e| e.id == scope_id) {
            st.scope_stack.pop();
        }
    }
    out
}

/// Registers a bidirectional Left/Right bridge between two named scopes for this frame
/// (e.g. embedded Library grid <-> Game Details drawer), while Up/Down remains isolated.
pub fn bridge_horizontal(
    ctx: &egui::Context,
    a: impl std::hash::Hash + std::fmt::Debug,
    b: impl std::hash::Hash + std::fmt::Debug,
) {
    let st_arc = state_for(ctx);
    let pass_nr = ctx.cumulative_pass_nr();
    let mut st = st_arc.lock();
    rotate_if_new_pass(&mut st, pass_nr);
    st.cur_h_bridges
        .push((egui::Id::unique(a), egui::Id::unique(b)));
}

/// Registers a one-way Down bridge from `from` scope into `to` scope for this frame
/// (e.g. stepping Down out of a top bar into the active content panel).
pub fn bridge_down(
    ctx: &egui::Context,
    from: impl std::hash::Hash + std::fmt::Debug,
    to: impl std::hash::Hash + std::fmt::Debug,
) {
    let st_arc = state_for(ctx);
    let pass_nr = ctx.cumulative_pass_nr();
    let mut st = st_arc.lock();
    rotate_if_new_pass(&mut st, pass_nr);
    st.cur_down_bridges
        .push((egui::Id::unique(from), egui::Id::unique(to)));
}

/// Registers a bidirectional Up/Down bridge between two named scopes for this frame
/// (e.g. header/footer above/below a 2-column card layout).
pub fn bridge_vertical(
    ctx: &egui::Context,
    a: impl std::hash::Hash + std::fmt::Debug,
    b: impl std::hash::Hash + std::fmt::Debug,
) {
    let st_arc = state_for(ctx);
    let pass_nr = ctx.cumulative_pass_nr();
    let mut st = st_arc.lock();
    rotate_if_new_pass(&mut st, pass_nr);
    st.cur_v_bridges
        .push((egui::Id::unique(a), egui::Id::unique(b)));
}

/// Registers a focusable widget in this frame's spatial navigation graph.
/// Safe to call multiple times for the same widget in a pass (deduplicated by `resp.id`).
pub fn register(ui: &Ui, resp: &Response) {
    register_with(ui, resp, NavFlags::default());
}

/// Registers a focusable widget with explicit directional lock flags.
pub fn register_with(ui: &Ui, resp: &Response, flags: NavFlags) {
    if !ui.is_enabled() {
        return;
    }
    let is_text_edit = egui::TextEdit::load_state(ui.ctx(), resp.id).is_some();
    if !resp.sense.senses_click() && !is_text_edit {
        return;
    }
    if !resp.rect.is_finite() || resp.rect.width() <= 0.0 || resp.rect.height() <= 0.0 {
        return;
    }
    let ctx = ui.ctx();
    let st_arc = state_for(ctx);
    let pass_nr = ctx.cumulative_pass_nr();
    let layer = ui.layer_id();
    let popup_open = egui::Popup::is_any_open(ctx);
    let mut st = st_arc.lock();
    rotate_if_new_pass(&mut st, pass_nr);
    // Modals and top bars push an explicit scope; open popups render in their own
    // Foreground layer with an empty scope stack.
    let is_popup =
        st.scope_stack.is_empty() && layer.order == egui::Order::Foreground && popup_open;
    let (scope, trapped) = if is_popup {
        (layer.id, true)
    } else if let Some(&top) = st.scope_stack.last() {
        (top.id, top.trapped)
    } else {
        (layer.id, false)
    };
    if let Some(existing) = st.cur_nodes.iter_mut().find(|n| n.id == resp.id) {
        existing.rect = resp.rect;
        existing.scope = scope;
        existing.trapped = trapped;
        existing.is_popup = is_popup;
        existing.locks_horizontal |= flags.locks_horizontal;
        existing.locks_vertical |= flags.locks_vertical;
        return;
    }
    let order = st.cur_nodes.len() as u32;
    st.cur_nodes.push(NavNode {
        id: resp.id,
        rect: resp.rect,
        scope,
        trapped,
        is_popup,
        locks_horizontal: flags.locks_horizontal,
        locks_vertical: flags.locks_vertical,
        order,
    });
}

/// Clears sticky anchor and recovery memory (e.g. when leaving nav mode or switching tabs).
pub fn reset(ctx: &egui::Context) {
    let st_arc = state_for(ctx);
    let mut st = st_arc.lock();
    st.anchor = None;
    st.anchor_for_id = None;
    st.last_focus = None;
    st.popup_return_focus = None;
}

/// Steps spatial focus in `dir` using the most recent completed pass's widget layout.
/// When a move succeeds, calls `request_focus` immediately on `ctx`.
pub fn step(ctx: &egui::Context, dir: NavDir) -> StepOutcome {
    let focused = ctx.memory(|m| m.focused());
    let popup_open = egui::Popup::is_any_open(ctx);
    let st_arc = state_for(ctx);
    let mut st = st_arc.lock();

    // Use `cur_nodes` if we're called mid-frame after UI built them, otherwise `prev_nodes`
    // (the standard case when `step` runs in `raw_input_hook` / pre-frame `tick`).
    let use_cur = !st.cur_nodes.is_empty();
    let nodes = if use_cur {
        &st.cur_nodes
    } else {
        &st.prev_nodes
    };
    if nodes.is_empty() {
        return StepOutcome::Unhandled;
    }

    // Open popup handling: if a popup is open and has registered items, enter/trap inside it;
    // otherwise pass through so any non-registered egui popup handles arrow keys safely.
    if popup_open {
        let popup_nodes: Vec<NavNode> = nodes.iter().copied().filter(|n| n.is_popup).collect();
        if popup_nodes.is_empty() {
            return StepOutcome::PassThrough;
        }
        let cur_in_popup =
            focused.and_then(|fid| popup_nodes.iter().find(|n| n.id == fid).copied());
        if let Some(cur) = cur_in_popup {
            let anchor = resolve_anchor(&mut st, cur);
            let next = pick_in_list(&popup_nodes, cur, dir, anchor);
            return commit_move(ctx, &mut st, cur, dir, next);
        } else if matches!(dir, NavDir::Down | NavDir::Up) {
            if focused.is_some() {
                st.popup_return_focus = focused;
            }
            let target = if dir == NavDir::Up {
                popup_nodes.last().copied()
            } else {
                popup_nodes.first().copied()
            };
            if let Some(t) = target {
                st.anchor = Some(t.rect.center());
                st.anchor_for_id = Some(t.id);
                ctx.memory_mut(|m| m.request_focus(t.id));
                return StepOutcome::Moved(t.id);
            }
        }
        return StepOutcome::Blocked;
    }

    let Some(fid) = focused else {
        return StepOutcome::Unhandled;
    };
    let Some(cur) = nodes.iter().find(|n| n.id == fid).copied() else {
        return StepOutcome::Unhandled;
    };

    // Respect axis locks (stepper Left/Right, sparkline Left/Right, desktop TextEdit Left/Right).
    match dir {
        NavDir::Left | NavDir::Right if cur.locks_horizontal => return StepOutcome::PassThrough,
        NavDir::Up | NavDir::Down if cur.locks_vertical => return StepOutcome::PassThrough,
        _ => {}
    }

    let anchor = resolve_anchor(&mut st, cur);
    let nodes = if use_cur {
        &st.cur_nodes
    } else {
        &st.prev_nodes
    };
    let h_bridges = if use_cur {
        &st.cur_h_bridges
    } else {
        &st.prev_h_bridges
    };
    let down_bridges = if use_cur {
        &st.cur_down_bridges
    } else {
        &st.prev_down_bridges
    };
    let v_bridges = if use_cur {
        &st.cur_v_bridges
    } else {
        &st.prev_v_bridges
    };

    // 1. Search strictly within the current scope first.
    let same_scope: Vec<NavNode> = nodes
        .iter()
        .copied()
        .filter(|n| n.scope == cur.scope && !n.is_popup)
        .collect();
    if let Some(next) = pick_in_list(&same_scope, cur, dir, anchor) {
        return commit_move(ctx, &mut st, cur, dir, Some(next));
    }

    // 2. If at the edge of the current scope, check explicit scope bridges (never escape trapped scopes
    //    except via an explicit vertical/horizontal bridge).
    match dir {
        NavDir::Left | NavDir::Right => {
            let bridged_scopes: Vec<egui::Id> = h_bridges
                .iter()
                .filter_map(|&(a, b)| {
                    if a == cur.scope {
                        Some(b)
                    } else if b == cur.scope {
                        Some(a)
                    } else {
                        None
                    }
                })
                .collect();
            if !bridged_scopes.is_empty() {
                let cands: Vec<NavNode> = nodes
                    .iter()
                    .copied()
                    .filter(|n| !n.is_popup && bridged_scopes.contains(&n.scope))
                    .collect();
                if let Some(next) = pick_bridged_horizontal(&cands, cur, dir, anchor) {
                    return commit_move(ctx, &mut st, cur, dir, Some(next));
                }
            }
        }
        NavDir::Down | NavDir::Up => {
            let mut target_scopes: Vec<egui::Id> = v_bridges
                .iter()
                .filter_map(|&(a, b)| {
                    if a == cur.scope {
                        Some(b)
                    } else if b == cur.scope {
                        Some(a)
                    } else {
                        None
                    }
                })
                .collect();
            if dir == NavDir::Down && !cur.trapped {
                target_scopes.extend(
                    down_bridges
                        .iter()
                        .filter_map(|&(from, to)| (from == cur.scope).then_some(to)),
                );
            }
            if !target_scopes.is_empty() {
                let cands: Vec<NavNode> = nodes
                    .iter()
                    .copied()
                    .filter(|n| !n.is_popup && target_scopes.contains(&n.scope))
                    .collect();
                if let Some(next) = pick_in_list(&cands, cur, dir, anchor) {
                    return commit_move(ctx, &mut st, cur, dir, Some(next));
                }
            }
        }
    }

    StepOutcome::Blocked
}

/// Finalizes one frame's navigation state: tracks the active focused widget and recovers
/// focus to the nearest surviving control in the same scope if the focused control vanished.
pub fn end_frame(ctx: &egui::Context) {
    let nav_on = widgets::nav_mode();
    let popup_open = egui::Popup::is_any_open(ctx);
    let focused = ctx.memory(|m| m.focused());
    let st_arc = state_for(ctx);
    let mut st = st_arc.lock();

    if !nav_on {
        st.anchor = None;
        st.anchor_for_id = None;
        st.last_focus = None;
        st.popup_return_focus = None;
        return;
    }

    // If a popup just closed, restore focus to the control that opened it when possible.
    if !popup_open && let Some(ret_id) = st.popup_return_focus.take() {
        let cur_missing = focused.is_none_or(|fid| !st.cur_nodes.iter().any(|n| n.id == fid));
        if cur_missing && let Some(node) = st.cur_nodes.iter().find(|n| n.id == ret_id).copied() {
            st.last_focus = Some(FocusSnapshot {
                id: node.id,
                rect: node.rect,
                scope: node.scope,
            });
            st.anchor = Some(node.rect.center());
            st.anchor_for_id = Some(node.id);
            ctx.memory_mut(|m| m.request_focus(node.id));
            ctx.request_repaint();
            return;
        }
    }

    let Some(fid) = focused else {
        st.last_focus = None;
        st.anchor = None;
        st.anchor_for_id = None;
        return;
    };

    if let Some(node) = st.cur_nodes.iter().find(|n| n.id == fid).copied() {
        if st.anchor_for_id != Some(fid) {
            st.anchor = Some(node.rect.center());
            st.anchor_for_id = Some(fid);
        }
        st.last_focus = Some(FocusSnapshot {
            id: node.id,
            rect: node.rect,
            scope: node.scope,
        });
        return;
    }

    // The previously focused widget disappeared this frame: snap cleanly to the nearest
    // surviving widget in the same scope so focus never drops or teleports to the top.
    if let Some(prev) = st.last_focus
        && prev.id == fid
    {
        let origin = prev.rect.center();
        let best = st
            .cur_nodes
            .iter()
            .copied()
            .filter(|n| n.scope == prev.scope && !n.is_popup)
            .min_by(|a, b| {
                let da = a.rect.center().distance_sq(origin);
                let db = b.rect.center().distance_sq(origin);
                da.total_cmp(&db).then_with(|| a.order.cmp(&b.order))
            });
        if let Some(next) = best {
            st.last_focus = Some(FocusSnapshot {
                id: next.id,
                rect: next.rect,
                scope: next.scope,
            });
            st.anchor = Some(next.rect.center());
            st.anchor_for_id = Some(next.id);
            ctx.memory_mut(|m| m.request_focus(next.id));
            ctx.request_repaint();
        }
    }
}

fn resolve_anchor(st: &mut NavState, cur: NavNode) -> Pos2 {
    if st.anchor_for_id == Some(cur.id)
        && let Some(a) = st.anchor
    {
        a
    } else {
        let c = cur.rect.center();
        st.anchor = Some(c);
        st.anchor_for_id = Some(cur.id);
        c
    }
}

fn commit_move(
    ctx: &egui::Context,
    st: &mut NavState,
    cur: NavNode,
    dir: NavDir,
    next: Option<NavNode>,
) -> StepOutcome {
    let Some(target) = next else {
        return StepOutcome::Blocked;
    };
    let prev_anchor = st.anchor.unwrap_or_else(|| cur.rect.center());
    let tc = target.rect.center();
    // Preserve cross-axis anchor during consecutive moves along the same axis so
    // moving Up/Down through a wide or narrow button stays aligned with the starting column.
    let new_anchor = match dir {
        NavDir::Up | NavDir::Down => Pos2::new(prev_anchor.x, tc.y),
        NavDir::Left | NavDir::Right => Pos2::new(tc.x, prev_anchor.y),
    };
    st.anchor = Some(new_anchor);
    st.anchor_for_id = Some(target.id);
    st.last_focus = Some(FocusSnapshot {
        id: target.id,
        rect: target.rect,
        scope: target.scope,
    });
    ctx.memory_mut(|m| m.request_focus(target.id));
    StepOutcome::Moved(target.id)
}

/// Distance from `v` to the closed interval `[lo, hi]` (0.0 if `v` lies inside).
#[inline]
fn dist_to_span(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo {
        lo - v
    } else if v > hi {
        v - hi
    } else {
        0.0
    }
}

fn pick_in_list(nodes: &[NavNode], cur: NavNode, dir: NavDir, anchor: Pos2) -> Option<NavNode> {
    let mut best: Option<(f32, u32, NavNode)> = None;
    let cr = cur.rect;

    for &cand in nodes {
        if cand.id == cur.id {
            continue;
        }
        let r = cand.rect;
        let score = match dir {
            NavDir::Down => {
                // Strictly below `cur`: never hop sideways onto a sibling in the same row.
                let strictly_below = r.center().y > cr.bottom() - 2.0
                    || (r.top() >= cr.bottom() - 4.0 && r.center().y > cr.center().y + 4.0);
                if !strictly_below {
                    continue;
                }
                let primary_gap = (r.top() - cr.bottom()).max(0.0);
                let cross_edge = dist_to_span(anchor.x, r.left(), r.right());
                let cross_center = (anchor.x - r.center().x).abs();
                // Row-first: strongly prefer the immediately adjacent row so a left-aligned
                // button on the next row is never skipped for a right-aligned switch two rows down.
                primary_gap * 8.0 + cross_edge * 0.35 + cross_center * 0.05
            }
            NavDir::Up => {
                let strictly_above = r.center().y < cr.top() + 2.0
                    || (r.bottom() <= cr.top() + 4.0 && r.center().y < cr.center().y - 4.0);
                if !strictly_above {
                    continue;
                }
                let primary_gap = (cr.top() - r.bottom()).max(0.0);
                let cross_edge = dist_to_span(anchor.x, r.left(), r.right());
                let cross_center = (anchor.x - r.center().x).abs();
                primary_gap * 8.0 + cross_edge * 0.35 + cross_center * 0.05
            }
            NavDir::Right => {
                let strictly_right = r.center().x > cr.right() - 2.0
                    || (r.left() >= cr.right() - 4.0 && r.center().x > cr.center().x + 4.0);
                if !strictly_right {
                    continue;
                }
                // Same horizontal band: prevent pressing Right at the end of a row from
                // teleporting diagonally up or down to a completely different row.
                let y_overlap = cr.bottom().min(r.bottom()) - cr.top().max(r.top());
                let y_near =
                    (r.center().y - cr.center().y).abs() <= (cr.height() + r.height()) * 0.55;
                if y_overlap <= 0.0 && !y_near {
                    continue;
                }
                let primary_gap = (r.left() - cr.right()).max(0.0);
                let cross_edge = dist_to_span(anchor.y, r.top(), r.bottom());
                let cross_center = (anchor.y - r.center().y).abs();
                primary_gap * 6.0 + cross_edge * 2.0 + cross_center * 0.1
            }
            NavDir::Left => {
                let strictly_left = r.center().x < cr.left() + 2.0
                    || (r.right() <= cr.left() + 4.0 && r.center().x < cr.center().x - 4.0);
                if !strictly_left {
                    continue;
                }
                let y_overlap = cr.bottom().min(r.bottom()) - cr.top().max(r.top());
                let y_near =
                    (r.center().y - cr.center().y).abs() <= (cr.height() + r.height()) * 0.55;
                if y_overlap <= 0.0 && !y_near {
                    continue;
                }
                let primary_gap = (cr.left() - r.right()).max(0.0);
                let cross_edge = dist_to_span(anchor.y, r.top(), r.bottom());
                let cross_center = (anchor.y - r.center().y).abs();
                primary_gap * 6.0 + cross_edge * 2.0 + cross_center * 0.1
            }
        };

        let better = match best {
            None => true,
            Some((bs, bo, _)) => {
                score < bs - 0.001 || ((score - bs).abs() <= 0.001 && cand.order < bo)
            }
        };
        if better {
            best = Some((score, cand.order, cand));
        }
    }

    best.map(|(_, _, n)| n)
}

/// Cross-scope horizontal bridge picker (e.g. Library grid <-> Game Details drawer):
/// prefers candidates vertically closest to `anchor.y` in the target direction, without
/// requiring strict single-row overlap so crossing into an adjacent panel always works.
fn pick_bridged_horizontal(
    nodes: &[NavNode],
    cur: NavNode,
    dir: NavDir,
    anchor: Pos2,
) -> Option<NavNode> {
    let mut best: Option<(f32, u32, NavNode)> = None;
    let cr = cur.rect;

    for &cand in nodes {
        let r = cand.rect;
        let ok = match dir {
            NavDir::Right => r.center().x > cr.right() - 2.0,
            NavDir::Left => r.center().x < cr.left() + 2.0,
            _ => false,
        };
        if !ok {
            continue;
        }
        let primary_gap = match dir {
            NavDir::Right => (r.left() - cr.right()).max(0.0),
            NavDir::Left => (cr.left() - r.right()).max(0.0),
            _ => 0.0,
        };
        let cross_edge = dist_to_span(anchor.y, r.top(), r.bottom());
        let cross_center = (anchor.y - r.center().y).abs();
        let score = cross_edge * 4.0 + primary_gap * 1.5 + cross_center * 0.2;
        let better = match best {
            None => true,
            Some((bs, bo, _)) => {
                score < bs - 0.001 || ((score - bs).abs() <= 0.001 && cand.order < bo)
            }
        };
        if better {
            best = Some((score, cand.order, cand));
        }
    }
    best.map(|(_, _, n)| n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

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
}
