//! Console-grade spatial focus navigation shared by the launcher and the
//! in-game Zoom-Out Shell (`peerparty_shell_ui`).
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
use peerparty_input::pad;
use std::collections::HashMap;
use std::sync::Arc;

use egui::{self, Pos2, Rect, Response, Ui};

mod pick;
#[cfg(test)]
mod tests;

pub use self::pick::NavDir;
use self::pick::{NavNode, pick_bridged_horizontal, pick_in_list};

const NAV_MODE_KEY: &str = "peerparty-nav-mode";

/// The keyboard or a controller is what's in use for `ctx` (focus rings show).
pub fn nav_mode(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<bool>(egui::Id::unique(NAV_MODE_KEY))
            .unwrap_or(false)
    })
}

/// Enables or disables keyboard/controller navigation mode for `ctx` (controls focus-ring visibility).
pub fn set_nav_mode(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(NAV_MODE_KEY), on));
}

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
    if !axis.is_finite() || axis.abs() <= STICK_SCROLL_DEADZONE {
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

/// Optional directional axis locks for controls that consume Left/Right or Up/Down
/// internally (such as `stepper`, `sparkline`, or desktop `TextEdit`).
#[derive(Clone, Copy, Debug, Default)]
pub struct NavFlags {
    /// Whether this control consumes Left/Right directional inputs internally.
    pub locks_horizontal: bool,
    /// Whether this control consumes Up/Down directional inputs internally.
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
    cur_index: HashMap<egui::Id, usize>,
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
        st.cur_index.clear();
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
    if !resp.rect.is_finite() || resp.rect.width() <= 0.0 || resp.rect.height() <= 0.0 {
        return;
    }
    if !resp.sense.senses_click() && egui::TextEdit::load_state(ui.ctx(), resp.id).is_none() {
        return;
    }
    let ctx = ui.ctx();
    let st_arc = state_for(ctx);
    let pass_nr = ctx.cumulative_pass_nr();
    let layer = ui.layer_id();
    let is_popup_layer = egui::Popup::is_id_open(ctx, layer.id);
    let mut st = st_arc.lock();
    rotate_if_new_pass(&mut st, pass_nr);
    // Modals and top bars push an explicit scope; open popups render in their own
    // Foreground layer with an empty scope stack. Match the specific layer ID so
    // non-popup Foreground widgets (such as toast close buttons) are not misclassified.
    let is_popup =
        st.scope_stack.is_empty() && layer.order == egui::Order::Foreground && is_popup_layer;
    let (scope, trapped) = if is_popup {
        (layer.id, true)
    } else if let Some(&top) = st.scope_stack.last() {
        (top.id, top.trapped)
    } else {
        (layer.id, false)
    };
    if let Some(&idx) = st.cur_index.get(&resp.id)
        && let Some(existing) = st.cur_nodes.get_mut(idx)
    {
        existing.rect = resp.rect;
        existing.scope = scope;
        existing.trapped = trapped;
        existing.is_popup = is_popup;
        existing.locks_horizontal |= flags.locks_horizontal;
        existing.locks_vertical |= flags.locks_vertical;
        return;
    }
    let idx = st.cur_nodes.len();
    let order = idx as u32;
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
    st.cur_index.insert(resp.id, idx);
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
    let nav_on = nav_mode(ctx);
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
