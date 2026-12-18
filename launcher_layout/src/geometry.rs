use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2, pos2};
use peerparty_protocol::session::{
    LayoutPreset, NORM_MIN, NORM_SCALE, NormRect, PaneRect, PaneSlot,
};

use super::*;

pub(super) fn preset_list(
    count: usize,
    monitors: usize,
) -> Vec<(&'static str, LayoutPreset, Option<&'static str>)> {
    let mut list = Vec::new();
    if monitors >= 2 && count >= 2 {
        list.push((
            t!("game.layout_monitors"),
            LayoutPreset::MultiMonitor,
            Some(t!("studio.tip_multi_monitor")),
        ));
    }
    if count == 3 {
        list.push((t!("game.layout_top2"), LayoutPreset::TopTwo, None));
        list.push((t!("game.layout_bottom2"), LayoutPreset::BottomTwo, None));
    }
    list.push((t!("game.layout_horizontal"), LayoutPreset::Horizontal, None));
    list.push((t!("game.layout_vertical"), LayoutPreset::Vertical, None));
    if count >= 3 {
        list.push((t!("game.layout_grid"), LayoutPreset::Grid2x2, None));
    }
    list.push((
        t!("studio.preset_pip"),
        LayoutPreset::Slots(LayoutPreset::pip_slots(count)),
        Some(t!("studio.tip_pip")),
    ));
    list
}

pub fn slot_monitor(slot: &PaneSlot, mon_count: usize) -> usize {
    usize::from(slot.monitor).min(mon_count.max(1) - 1)
}

/// Moves `pane` to `target_mon` and cleanly re-tiles panes on both the source and
/// destination monitors so neither is left with an orphan half-screen gap.
pub fn move_pane_to_monitor(
    slots: &mut [PaneSlot],
    pane: usize,
    target_mon: usize,
    mon_count: usize,
) {
    if pane >= slots.len() || mon_count <= 1 {
        return;
    }
    let old_mon = slot_monitor(&slots[pane], mon_count);
    let target_mon = target_mon.min(mon_count - 1);
    if old_mon == target_mon {
        return;
    }
    slots[pane].monitor = target_mon as u8;
    for mon in [old_mon, target_mon] {
        let idxs: Vec<usize> = (0..slots.len())
            .filter(|&i| slot_monitor(&slots[i], mon_count) == mon)
            .collect();
        if idxs.is_empty() {
            continue;
        }
        let tiled = match idxs.len() {
            1 => vec![PaneSlot::new(NormRect::FULL)],
            2 => LayoutPreset::Horizontal.to_slots(2),
            n => LayoutPreset::Grid2x2.to_slots(n),
        };
        for (slot_idx, cell) in idxs.into_iter().zip(tiled) {
            slots[slot_idx].rect = cell.rect;
            slots[slot_idx].z = cell.z;
            slots[slot_idx].keep_picture = false;
        }
    }
}

/// Spatial pane navigation on `cur`'s monitor: picks the nearest pane on the same monitor
/// in direction `(dx, dy)` (where `dx` or `dy` is ±1), falling back to cyclic next/prev
/// on that monitor when no pane lies strictly in that direction.
pub(super) fn select_pane_dir(
    slots: &[PaneSlot],
    cur: usize,
    dx: i32,
    dy: i32,
    mon_count: usize,
) -> Option<usize> {
    let n = slots.len();
    if n <= 1 || cur >= n {
        return None;
    }
    let cur_mon = slot_monitor(&slots[cur], mon_count);
    let same_mon: Vec<usize> = (0..n)
        .filter(|&i| slot_monitor(&slots[i], mon_count) == cur_mon)
        .collect();
    if same_mon.len() <= 1 {
        return None;
    }
    let c = slots[cur].rect;
    let cx = f32::from(c.x) + f32::from(c.w) * 0.5;
    let cy = f32::from(c.y) + f32::from(c.h) * 0.5;
    let mut best: Option<(usize, f32)> = None;
    for &i in &same_mon {
        if i == cur {
            continue;
        }
        let s = &slots[i];
        let ox = f32::from(s.rect.x) + f32::from(s.rect.w) * 0.5;
        let oy = f32::from(s.rect.y) + f32::from(s.rect.h) * 0.5;
        let vx = ox - cx;
        let vy = oy - cy;
        let along = vx * dx as f32 + vy * dy as f32;
        if along <= 10.0 {
            continue;
        }
        let perp = (vx * dy as f32 - vy * dx as f32).abs();
        let score = along + perp * 2.5;
        if best.is_none_or(|(_, b)| score < b) {
            best = Some((i, score));
        }
    }
    if let Some((i, _)) = best {
        return Some(i);
    }
    // Wrap around cleanly among panes on the same monitor so D-Pad always moves in a 1D strip.
    let pos = same_mon.iter().position(|&i| i == cur).unwrap_or(0);
    let step = if dx > 0 || dy > 0 {
        1
    } else {
        same_mon.len() - 1
    };
    Some(same_mon[(pos + step) % same_mon.len()])
}

/// Resizes `pane` by one controller step in `(dx, dy)`: slides a shared interior divider
/// on `pane`'s monitor when `pane` borders one on that axis (keeping zero gaps between
/// tiled panes without disturbing other monitors), else adjusts `pane`'s own width/height
/// directly (for PiP / free-form panes).
pub(super) fn resize_pane_step(
    slots: &mut [PaneSlot],
    pane: usize,
    dx: i32,
    dy: i32,
    snap: bool,
    fine: bool,
    pictures: &[Option<(u32, u32)>],
    screen: (u32, u32),
    mon_count: usize,
) -> bool {
    if pane >= slots.len() {
        return false;
    }
    let pane_mon = slot_monitor(&slots[pane], mon_count);
    let step = if fine { PAD_STEP_FINE } else { PAD_STEP_COARSE };
    let mut changed = false;
    let try_axis = |slots: &mut [PaneSlot], axis: Axis, dir: i32| -> bool {
        if dir == 0 {
            return false;
        }
        let divs = find_shared_dividers_on(slots, pane_mon, mon_count);
        // Prefer a shared divider bordered by this pane (right/bottom edge first, then left/top).
        let on_neg = divs
            .iter()
            .find(|d| d.axis == axis && d.neg.contains(&pane))
            .cloned();
        let on_pos = divs
            .iter()
            .find(|d| d.axis == axis && d.pos_panes.contains(&pane))
            .cloned();
        if let Some(d) = on_neg.or(on_pos) {
            let before = slots.to_vec();
            let mut min_pos = NORM_MIN;
            let mut max_pos = NORM_SCALE - NORM_MIN;
            for &i in &d.neg {
                let base = match axis {
                    Axis::Vertical => slots[i].rect.x,
                    Axis::Horizontal => slots[i].rect.y,
                };
                min_pos = min_pos.max(base.saturating_add(NORM_MIN));
            }
            for &i in &d.pos_panes {
                let far = match axis {
                    Axis::Vertical => slots[i].rect.right(),
                    Axis::Horizontal => slots[i].rect.bottom(),
                };
                max_pos = max_pos.min(far.saturating_sub(NORM_MIN));
            }
            if min_pos > max_pos {
                return false;
            }
            let raw = (i32::from(d.pos) + dir * step).clamp(i32::from(min_pos), i32::from(max_pos))
                as u16;
            let target = step_snap(d.pos, raw, dir, snap).clamp(min_pos, max_pos);
            if target == d.pos {
                return false;
            }
            for &i in &d.neg {
                match axis {
                    Axis::Vertical => {
                        slots[i].rect.w = target.saturating_sub(slots[i].rect.x).max(NORM_MIN)
                    }
                    Axis::Horizontal => {
                        slots[i].rect.h = target.saturating_sub(slots[i].rect.y).max(NORM_MIN)
                    }
                }
            }
            for &i in &d.pos_panes {
                match axis {
                    Axis::Vertical => {
                        let far = slots[i].rect.right();
                        slots[i].rect.x = target;
                        slots[i].rect.w = far.saturating_sub(target).max(NORM_MIN);
                    }
                    Axis::Horizontal => {
                        let far = slots[i].rect.bottom();
                        slots[i].rect.y = target;
                        slots[i].rect.h = far.saturating_sub(target).max(NORM_MIN);
                    }
                }
            }
            relock_divider(&before, slots, &d, pictures, screen);
            return true;
        }
        // Standalone / floating pane (e.g. PiP): grow/shrink the pane directly.
        let r = slots[pane].rect;
        let next = match axis {
            Axis::Vertical => {
                let nw = (i32::from(r.w) + dir * step)
                    .clamp(i32::from(NORM_MIN), i32::from(NORM_SCALE))
                    as u16;
                let nx = r.x.min(NORM_SCALE - nw);
                NormRect::clamped(nx, r.y, nw, r.h)
            }
            Axis::Horizontal => {
                let nh = (i32::from(r.h) + dir * step)
                    .clamp(i32::from(NORM_MIN), i32::from(NORM_SCALE))
                    as u16;
                let ny = r.y.min(NORM_SCALE - nh);
                NormRect::clamped(r.x, ny, r.w, nh)
            }
        };
        // A pane that keeps its picture's shape grows as its picture: the other way
        // from its middle, else from one side, never onto another pane.
        let next = match locked_aspect(&slots[pane], pictures.get(pane).copied().flatten()) {
            Some(a) => {
                let edges = match axis {
                    Axis::Vertical => Edges {
                        right: true,
                        ..Default::default()
                    },
                    Axis::Horizontal => Edges {
                        bottom: true,
                        ..Default::default()
                    },
                };
                let f = keep_aspect(r, next, edges, a, screen);
                let options = match axis {
                    Axis::Vertical => [
                        f,
                        NormRect::clamped(f.x, r.y, f.w, f.h),
                        NormRect::clamped(f.x, r.bottom().saturating_sub(f.h), f.w, f.h),
                    ],
                    Axis::Horizontal => [
                        f,
                        NormRect::clamped(r.x, f.y, f.w, f.h),
                        NormRect::clamped(r.right().saturating_sub(f.w), f.y, f.w, f.h),
                    ],
                };
                let clear = |c: NormRect| {
                    (0..slots.len()).all(|j| {
                        j == pane
                            || slot_monitor(&slots[j], mon_count) != pane_mon
                            || !rects_overlap(c, slots[j].rect)
                            || rects_overlap(r, slots[j].rect)
                    })
                };
                match options.into_iter().find(|c| clear(*c)) {
                    Some(c) => c,
                    None => return false,
                }
            }
            None => next,
        };
        if next != r {
            slots[pane].rect = next;
            return true;
        }
        false
    };
    changed |= try_axis(slots, Axis::Vertical, dx);
    changed |= try_axis(slots, Axis::Horizontal, dy);
    changed
}

/// Snaps a stepped divider move onto clean landmarks (`1/4`, `1/3`, `1/2`, `2/3`, `3/4`)
/// when a step crosses or lands near one, without getting stuck on the current stop.
pub(super) fn step_snap(from: u16, to: u16, dir: i32, snap: bool) -> u16 {
    if !snap {
        return to;
    }
    let lo = from.min(to);
    let hi = from.max(to);
    for &stop in &SNAP_STOPS {
        if stop == from {
            continue;
        }
        if (dir > 0 && stop > lo && stop <= hi) || (dir < 0 && stop >= lo && stop < hi) {
            return stop;
        }
    }
    snap_value(to, &[], true)
}

/// Moves `pane`'s rectangle by `(mx, my)` normalized units, clamped inside the screen.
pub(super) fn move_rect_by(
    slots: &[PaneSlot],
    pane: usize,
    start: NormRect,
    mx: i32,
    my: i32,
    snap: bool,
    mon_count: usize,
) -> NormRect {
    let max_x = i32::from(NORM_SCALE - start.w);
    let max_y = i32::from(NORM_SCALE - start.h);
    let mut x = (i32::from(start.x) + mx).clamp(0, max_x) as u16;
    let mut y = (i32::from(start.y) + my).clamp(0, max_y) as u16;
    if snap {
        let vx = peer_edges(slots, pane, Axis::Vertical, mon_count);
        let vy = peer_edges(slots, pane, Axis::Horizontal, mon_count);
        // Smaller snap radius for continuous analog movement so it doesn't feel sticky.
        let near = |v: u16, extra: &[u16]| -> Option<u16> {
            SNAP_STOPS
                .iter()
                .chain(extra.iter())
                .copied()
                .min_by_key(|&s| v.abs_diff(s))
                .filter(|&s| v.abs_diff(s) <= 90)
        };
        if let Some(sx) = near(x, &vx) {
            x = sx.min(NORM_SCALE - start.w);
        } else if let Some(sr) = near(x + start.w, &vx)
            && sr >= start.w
        {
            x = sr - start.w;
        }
        if let Some(sy) = near(y, &vy) {
            y = sy.min(NORM_SCALE - start.h);
        } else if let Some(sb) = near(y + start.h, &vy)
            && sb >= start.h
        {
            y = sb - start.h;
        }
    }
    NormRect::clamped(x, y, start.w, start.h)
}

pub(super) fn swap_slot_rects(slots: &mut [PaneSlot], a: usize, b: usize) {
    if a == b || a >= slots.len() || b >= slots.len() {
        return;
    }
    let a_rect = slots[a].rect;
    let a_z = slots[a].z;
    slots[a].rect = slots[b].rect;
    slots[a].z = slots[b].z;
    slots[b].rect = a_rect;
    slots[b].z = a_z;
}

/// Swaps `pane` with the next pane in screen reading order on its monitor (top-to-bottom,
/// left-to-right). When `pane` is the sole pane on its monitor in a multi-monitor setup,
/// swaps its full monitor placement `(monitor, rect, z)` with the next pane across monitors.
/// Returns `pane`'s resulting monitor index.
pub(super) fn swap_next_visual(slots: &mut [PaneSlot], pane: usize, mon_count: usize) -> usize {
    if slots.len() <= 1 || pane >= slots.len() {
        return slots.get(pane).map_or(0, |s| slot_monitor(s, mon_count));
    }
    let pane_mon = slot_monitor(&slots[pane], mon_count);
    let mut same_mon: Vec<usize> = (0..slots.len())
        .filter(|&i| slot_monitor(&slots[i], mon_count) == pane_mon)
        .collect();
    if same_mon.len() > 1 {
        same_mon.sort_by_key(|&i| (slots[i].rect.y / 500, slots[i].rect.x, i));
        let pos = same_mon.iter().position(|&i| i == pane).unwrap_or(0);
        let other = same_mon[(pos + 1) % same_mon.len()];
        swap_slot_rects(slots, pane, other);
        return pane_mon;
    }
    let mut order: Vec<usize> = (0..slots.len()).collect();
    order.sort_by_key(|&i| {
        (
            slot_monitor(&slots[i], mon_count),
            slots[i].rect.y / 500,
            slots[i].rect.x,
            i,
        )
    });
    let pos = order.iter().position(|&i| i == pane).unwrap_or(0);
    let other = order[(pos + 1) % order.len()];
    if other != pane {
        let a_mon = slots[pane].monitor;
        slots[pane].monitor = slots[other].monitor;
        slots[other].monitor = a_mon;
        swap_slot_rects(slots, pane, other);
    }
    slot_monitor(&slots[pane], mon_count)
}

// ---- the game's picture in its pane ----

/// A rectangle of the screen in pixels as a `NormRect`, its edges rounded the way
/// `NormRect::to_pane_rect` rounds them back.
pub(super) fn px_to_norm(r: PaneRect, screen: (u32, u32)) -> NormRect {
    let n = |v: i64, total: u32| -> u16 {
        let total = u64::from(total.max(1));
        ((v.max(0) as u64 * u64::from(NORM_SCALE) + total / 2) / total).min(u64::from(NORM_SCALE))
            as u16
    };
    let (x0, y0) = (n(r.x.into(), screen.0), n(r.y.into(), screen.1));
    let x1 = n(i64::from(r.x) + i64::from(r.width), screen.0);
    let y1 = n(i64::from(r.y) + i64::from(r.height), screen.1);
    NormRect::clamped(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
}

/// Where pane `slot`'s picture is when the game's frames (`picture`: their size) leave
/// black bars in it: drawn to fit (`PaneFit::Fit`), and of another shape than the pane.
/// None when the picture fills its pane, or its size isn't known yet.
pub(super) fn picture_rect(
    slot: &PaneSlot,
    picture: Option<(u32, u32)>,
    screen: (u32, u32),
) -> Option<NormRect> {
    let (w, h) = picture.filter(|&(w, h)| w > 0 && h > 0)?;
    if slot.fit != PaneFit::Fit || screen.0 == 0 || screen.1 == 0 {
        return None;
    }
    let pane = slot.rect.to_pane_rect(screen.0, screen.1);
    let drawn = peerparty_launcher_gfx::geometry::fit_aspect(pane, w, h);
    (drawn != pane)
        .then(|| px_to_norm(drawn, screen))
        .filter(|r| *r != slot.rect)
}

/// The picture's shape (width over height, in pixels) pane `slot` keeps, when it keeps
/// one (`PaneSlot::keep_picture`) and its game's picture size is known.
pub(super) fn locked_aspect(slot: &PaneSlot, picture: Option<(u32, u32)>) -> Option<f32> {
    if !slot.keep_picture || slot.fit != PaneFit::Fit {
        return None;
    }
    picture
        .filter(|&(w, h)| w > 0 && h > 0)
        .map(|(w, h)| w as f32 / h as f32)
}

/// After divider `d` moved (`start` to `next`): each pane on it that keeps its picture's
/// shape is its picture again in its new room, flush against the divider (the pictures
/// on both sides stay together) and where its middle was along it. Moved as cells, those
/// panes got black bars and their pictures slid away from the divider.
pub(super) fn relock_divider(
    start: &[PaneSlot],
    next: &mut [PaneSlot],
    d: &SharedDivider,
    pictures: &[Option<(u32, u32)>],
    screen: (u32, u32),
) {
    for (panes, before) in [(&d.neg, true), (&d.pos_panes, false)] {
        for &i in panes {
            let (Some(s), Some(a)) = (
                start.get(i),
                next.get(i)
                    .and_then(|n| locked_aspect(n, pictures.get(i).copied().flatten())),
            ) else {
                continue;
            };
            let cell = next[i].rect;
            let edges = match (d.axis, before) {
                (Axis::Vertical, true) => Edges {
                    right: true,
                    ..Default::default()
                },
                (Axis::Vertical, false) => Edges {
                    left: true,
                    ..Default::default()
                },
                (Axis::Horizontal, true) => Edges {
                    bottom: true,
                    ..Default::default()
                },
                (Axis::Horizontal, false) => Edges {
                    top: true,
                    ..Default::default()
                },
            };
            let mut r = keep_aspect(s.rect, cell, edges, a, screen);
            match (d.axis, before) {
                (Axis::Vertical, true) => r.x = cell.right().saturating_sub(r.w),
                (Axis::Vertical, false) => r.x = cell.x,
                (Axis::Horizontal, true) => r.y = cell.bottom().saturating_sub(r.h),
                (Axis::Horizontal, false) => r.y = cell.y,
            }
            next[i].rect = NormRect::clamped(r.x, r.y, r.w, r.h);
        }
    }
}

/// `slots` with each pane where `shown` says (its picture, when it has bars), for
/// grabbing panes by what's seen of them.
pub(super) fn shown_slots(slots: &[PaneSlot], shown: &[NormRect]) -> Vec<PaneSlot> {
    slots
        .iter()
        .zip(shown)
        .map(|(s, r)| PaneSlot { rect: *r, ..*s })
        .collect()
}

/// `next`, a resize of `start` by `edges`, made `aspect` (width over height, in pixels)
/// again: the side or corner dragged sets the size, the opposite side stays where it was
/// (for a side, the middle of the other way too), and the whole stays on the screen.
pub(super) fn keep_aspect(
    start: NormRect,
    next: NormRect,
    edges: Edges,
    aspect: f32,
    screen: (u32, u32),
) -> NormRect {
    if !aspect.is_finite() || aspect <= 0.0 || screen.0 == 0 || screen.1 == 0 {
        return next;
    }
    // Width over height in the screen's units, which aren't square.
    let r = aspect * screen.1 as f32 / screen.0 as f32;
    let (sides, ends) = (edges.left || edges.right, edges.top || edges.bottom);
    let (mut w, mut h) = (f32::from(next.w), f32::from(next.h));
    if sides && !ends {
        h = w / r;
    } else if ends && !sides {
        w = h * r;
    } else if (w / f32::from(start.w.max(1)) - 1.0).abs()
        >= (h / f32::from(start.h.max(1)) - 1.0).abs()
    {
        h = w / r;
    } else {
        w = h * r;
    }
    let max = f32::from(NORM_SCALE);
    let (cx, cy) = (
        f32::from(start.x) + f32::from(start.w) / 2.0,
        f32::from(start.y) + f32::from(start.h) / 2.0,
    );
    let room_w = if edges.left {
        f32::from(start.right())
    } else if edges.right {
        max - f32::from(start.x)
    } else {
        2.0 * cx.min(max - cx)
    };
    let room_h = if edges.top {
        f32::from(start.bottom())
    } else if edges.bottom {
        max - f32::from(start.y)
    } else {
        2.0 * cy.min(max - cy)
    };
    let shrink = (room_w / w).min(room_h / h).min(1.0);
    (w, h) = (w * shrink, h * shrink);
    let min = f32::from(NORM_MIN);
    let grow = (min / w).max(min / h).max(1.0);
    (w, h) = (w * grow, h * grow);
    let x = if edges.left {
        f32::from(start.right()) - w
    } else if edges.right {
        f32::from(start.x)
    } else {
        cx - w / 2.0
    };
    let y = if edges.top {
        f32::from(start.bottom()) - h
    } else if edges.bottom {
        f32::from(start.y)
    } else {
        cy - h / 2.0
    };
    NormRect::clamped(
        x.round().max(0.0) as u16,
        y.round().max(0.0) as u16,
        w.round() as u16,
        h.round() as u16,
    )
}

/// Best non-overlapping arrangement of the panes on `active_mon` for the biggest pictures
/// on `screen`, each pane then trimmed to its picture (panes on other monitors and all
/// other slot settings are preserved). None before any picture on `active_mon` is known.
pub(super) fn fit_pictures_on(
    slots: &[PaneSlot],
    pictures: &[Option<(u32, u32)>],
    screen: (u32, u32),
    active_mon: usize,
    mon_count: usize,
) -> Option<Vec<PaneSlot>> {
    let mc = mon_count.max(1);
    let target_mon = active_mon.min(mc - 1);
    let on_mon: Vec<usize> = slots
        .iter()
        .enumerate()
        .filter_map(|(i, s)| (slot_monitor(s, mc) == target_mon).then_some(i))
        .collect();
    let k = on_mon.len();
    if k == 0
        || screen.0 == 0
        || screen.1 == 0
        || !on_mon
            .iter()
            .any(|&i| pictures.get(i).copied().flatten().is_some())
    {
        return None;
    }
    let mut best: Option<(u64, Vec<PaneSlot>)> = None;
    for (_, preset, _) in preset_list(k, 1) {
        let cells = preset.to_slots(k);
        if cells.len() != k
            || (0..k).any(|i| (i + 1..k).any(|j| rects_overlap(cells[i].rect, cells[j].rect)))
        {
            continue;
        }
        let mut area = 0u64;
        let mut out = slots.to_vec();
        for (&idx, cell) in on_mon.iter().zip(cells.iter()) {
            let pane = cell.rect.to_pane_rect(screen.0, screen.1);
            let drawn = match pictures
                .get(idx)
                .copied()
                .flatten()
                .filter(|&(w, h)| w > 0 && h > 0)
            {
                Some((w, h)) => peerparty_launcher_gfx::geometry::fit_aspect(pane, w, h),
                None => pane,
            };
            area += u64::from(drawn.width) * u64::from(drawn.height);
            let keep_picture = pictures.get(idx).copied().flatten().is_some();
            out[idx] = PaneSlot {
                rect: px_to_norm(drawn, screen),
                fit: PaneFit::Fit,
                keep_picture,
                ..slots[idx]
            };
        }
        if best.as_ref().is_none_or(|(a, _)| area > *a) {
            best = Some((area, out));
        }
    }
    best.map(|(_, s)| s)
}

#[cfg(test)]
pub(super) fn fit_pictures(
    slots: &[PaneSlot],
    pictures: &[Option<(u32, u32)>],
    screen: (u32, u32),
) -> Option<Vec<PaneSlot>> {
    fit_pictures_on(slots, pictures, screen, 0, 1)
}

/// A pane's black bars (`pane` around its `picture`), as the empty room they are:
/// hatched, with the pane's outline dashed around them.
pub(super) fn paint_bars(p: &egui::Painter, pane: Rect, picture: Rect, color: Color32) {
    let bars = [
        Rect::from_min_max(pane.min, pos2(pane.right(), picture.top())),
        Rect::from_min_max(pos2(pane.left(), picture.bottom()), pane.max),
        Rect::from_min_max(
            pos2(pane.left(), picture.top()),
            pos2(picture.left(), picture.bottom()),
        ),
        Rect::from_min_max(
            pos2(picture.right(), picture.top()),
            pos2(pane.right(), picture.bottom()),
        ),
    ];
    let hatch = Stroke::new(1.0, color.gamma_multiply(0.22));
    for bar in bars
        .into_iter()
        .filter(|b| b.width() >= 1.0 && b.height() >= 1.0)
    {
        p.rect_filled(bar, 0.0, Color32::from_rgba_premultiplied(0, 0, 0, 120));
        let clipped = p.with_clip_rect(bar);
        let mut x = bar.left() - bar.height();
        while x < bar.right() {
            clipped.line_segment(
                [pos2(x, bar.bottom()), pos2(x + bar.height(), bar.top())],
                hatch,
            );
            x += 14.0;
        }
    }
    let r = pane.shrink(1.0);
    let corners = [
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
        r.left_top(),
    ];
    p.extend(egui::Shape::dashed_line(
        &corners,
        Stroke::new(1.0, color.gamma_multiply(0.45)),
        6.0,
        5.0,
    ));
}

pub(super) fn norm_to_egui(r: NormRect, screen: Vec2) -> Rect {
    let s = f32::from(NORM_SCALE);
    let x0 = f32::from(r.x) / s * screen.x;
    let y0 = f32::from(r.y) / s * screen.y;
    let x1 = f32::from(r.right()) / s * screen.x;
    let y1 = f32::from(r.bottom()) / s * screen.y;
    Rect::from_min_max(pos2(x0, y0), pos2(x1, y1))
}

pub(super) fn divider_egui_rect(d: &SharedDivider, screen: Vec2, thickness: f32) -> Rect {
    let s = f32::from(NORM_SCALE);
    let half = thickness * 0.5;
    match d.axis {
        Axis::Vertical => {
            let x = f32::from(d.pos) / s * screen.x;
            let y0 = f32::from(d.span.0) / s * screen.y;
            let y1 = f32::from(d.span.1) / s * screen.y;
            Rect::from_min_max(
                pos2(x - half, y0 + 8.0),
                pos2(x + half, (y1 - 8.0).max(y0 + 12.0)),
            )
        }
        Axis::Horizontal => {
            let y = f32::from(d.pos) / s * screen.y;
            let x0 = f32::from(d.span.0) / s * screen.x;
            let x1 = f32::from(d.span.1) / s * screen.x;
            Rect::from_min_max(
                pos2(x0 + 8.0, y - half),
                pos2((x1 - 8.0).max(x0 + 12.0), y + half),
            )
        }
    }
}

pub(super) fn hit_divider(dividers: &[SharedDivider], pt: Pos2, screen: Vec2) -> Option<usize> {
    dividers
        .iter()
        .position(|d| divider_egui_rect(d, screen, 18.0).contains(pt))
}

/// Finds shared interior vertical & horizontal seams between panes on `monitor`.
pub(super) fn find_shared_dividers_on(
    slots: &[PaneSlot],
    monitor: usize,
    mon_count: usize,
) -> Vec<SharedDivider> {
    let mut out = Vec::new();
    let mut v_candidates: Vec<u16> = Vec::new();
    let mut h_candidates: Vec<u16> = Vec::new();
    let here = |s: &PaneSlot| slot_monitor(s, mon_count) == monitor;
    for s in slots.iter().filter(|s| here(s)) {
        let r = s.rect.right();
        let b = s.rect.bottom();
        if r > SEAM_TOL
            && r < NORM_SCALE - SEAM_TOL
            && !v_candidates.iter().any(|&c| c.abs_diff(r) <= SEAM_TOL)
        {
            v_candidates.push(r);
        }
        if b > SEAM_TOL
            && b < NORM_SCALE - SEAM_TOL
            && !h_candidates.iter().any(|&c| c.abs_diff(b) <= SEAM_TOL)
        {
            h_candidates.push(b);
        }
    }
    for pos in v_candidates {
        let neg: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter(|(_, s)| here(s) && s.rect.right().abs_diff(pos) <= SEAM_TOL)
            .map(|(i, _)| i)
            .collect();
        let pos_panes: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter(|(_, s)| here(s) && s.rect.x.abs_diff(pos) <= SEAM_TOL)
            .map(|(i, _)| i)
            .collect();
        let touches = neg.iter().any(|&a| {
            pos_panes.iter().any(|&b| {
                a != b
                    && slots[a].rect.y < slots[b].rect.bottom()
                    && slots[b].rect.y < slots[a].rect.bottom()
            })
        });
        if touches {
            let (mut y0, mut y1) = (NORM_SCALE, 0u16);
            for &i in neg.iter().chain(&pos_panes) {
                y0 = y0.min(slots[i].rect.y);
                y1 = y1.max(slots[i].rect.bottom());
            }
            if y1 > y0 {
                out.push(SharedDivider {
                    axis: Axis::Vertical,
                    pos,
                    span: (y0, y1),
                    neg,
                    pos_panes,
                });
            }
        }
    }
    for pos in h_candidates {
        let neg: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter(|(_, s)| here(s) && s.rect.bottom().abs_diff(pos) <= SEAM_TOL)
            .map(|(i, _)| i)
            .collect();
        let pos_panes: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter(|(_, s)| here(s) && s.rect.y.abs_diff(pos) <= SEAM_TOL)
            .map(|(i, _)| i)
            .collect();
        let touches = neg.iter().any(|&a| {
            pos_panes.iter().any(|&b| {
                a != b
                    && slots[a].rect.x < slots[b].rect.right()
                    && slots[b].rect.x < slots[a].rect.right()
            })
        });
        if touches {
            let (mut x0, mut x1) = (NORM_SCALE, 0u16);
            for &i in neg.iter().chain(&pos_panes) {
                x0 = x0.min(slots[i].rect.x);
                x1 = x1.max(slots[i].rect.right());
            }
            if x1 > x0 {
                out.push(SharedDivider {
                    axis: Axis::Horizontal,
                    pos,
                    span: (x0, x1),
                    neg,
                    pos_panes,
                });
            }
        }
    }
    out
}

/// Finds shared interior vertical & horizontal seams between panes so dragging a divider
/// resizes both sides simultaneously with zero gaps.
#[cfg(test)]
pub(super) fn find_shared_dividers(slots: &[PaneSlot]) -> Vec<SharedDivider> {
    find_shared_dividers_on(slots, 0, 1)
}

pub(super) fn snap_value(v: u16, extra: &[u16], enabled: bool) -> u16 {
    if !enabled {
        return v;
    }
    let mut best = v;
    let mut best_d = SNAP_RADIUS + 1;
    for &stop in SNAP_STOPS.iter().chain(extra.iter()) {
        let d = v.abs_diff(stop);
        if d < best_d {
            best_d = d;
            best = stop;
        }
    }
    best
}

pub(super) fn apply_divider_drag(
    start_slots: &[PaneSlot],
    d: &SharedDivider,
    pt: Pos2,
    screen: Vec2,
    snap: bool,
) -> Vec<PaneSlot> {
    let raw = match d.axis {
        Axis::Vertical => {
            ((pt.x / screen.x.max(1.0)).clamp(0.0, 1.0) * f32::from(NORM_SCALE)).round() as u16
        }
        Axis::Horizontal => {
            ((pt.y / screen.y.max(1.0)).clamp(0.0, 1.0) * f32::from(NORM_SCALE)).round() as u16
        }
    };
    let mut min_pos = NORM_MIN;
    let mut max_pos = NORM_SCALE - NORM_MIN;
    for &i in &d.neg {
        let base = match d.axis {
            Axis::Vertical => start_slots[i].rect.x,
            Axis::Horizontal => start_slots[i].rect.y,
        };
        min_pos = min_pos.max(base.saturating_add(NORM_MIN));
    }
    for &i in &d.pos_panes {
        let far = match d.axis {
            Axis::Vertical => start_slots[i].rect.right(),
            Axis::Horizontal => start_slots[i].rect.bottom(),
        };
        max_pos = max_pos.min(far.saturating_sub(NORM_MIN));
    }
    if min_pos > max_pos {
        return start_slots.to_vec();
    }
    let target = snap_value(raw, &[], snap).clamp(min_pos, max_pos);
    let mut next = start_slots.to_vec();
    for &i in &d.neg {
        match d.axis {
            Axis::Vertical => next[i].rect.w = target.saturating_sub(next[i].rect.x).max(NORM_MIN),
            Axis::Horizontal => {
                next[i].rect.h = target.saturating_sub(next[i].rect.y).max(NORM_MIN)
            }
        }
    }
    for &i in &d.pos_panes {
        match d.axis {
            Axis::Vertical => {
                let far = start_slots[i].rect.right();
                next[i].rect.x = target;
                next[i].rect.w = far.saturating_sub(target).max(NORM_MIN);
            }
            Axis::Horizontal => {
                let far = start_slots[i].rect.bottom();
                next[i].rect.y = target;
                next[i].rect.h = far.saturating_sub(target).max(NORM_MIN);
            }
        }
    }
    next
}

pub(super) fn hit_pane_edges_on(
    slots: &[PaneSlot],
    monitor: usize,
    mon_count: usize,
    pt: Pos2,
    screen: Vec2,
) -> Option<(usize, Edges)> {
    let mut order: Vec<usize> = (0..slots.len())
        .filter(|&i| slot_monitor(&slots[i], mon_count) == monitor)
        .collect();
    order.sort_by_key(|&i| (slots[i].z, i));
    for i in order.into_iter().rev() {
        let r = norm_to_egui(slots[i].rect, screen);
        if !r.expand(6.0).contains(pt) {
            continue;
        }
        let edge_m = 12.0;
        let corner_m = 20.0;
        let mut e = Edges {
            left: (pt.x - r.left()).abs() <= edge_m,
            right: (pt.x - r.right()).abs() <= edge_m,
            top: (pt.y - r.top()).abs() <= edge_m,
            bottom: (pt.y - r.bottom()).abs() <= edge_m,
        };
        // Generous corner grabs.
        if (pt.x - r.left()).abs() <= corner_m && (pt.y - r.top()).abs() <= corner_m {
            (e.left, e.top) = (true, true);
        } else if (pt.x - r.right()).abs() <= corner_m && (pt.y - r.top()).abs() <= corner_m {
            (e.right, e.top) = (true, true);
        } else if (pt.x - r.left()).abs() <= corner_m && (pt.y - r.bottom()).abs() <= corner_m {
            (e.left, e.bottom) = (true, true);
        } else if (pt.x - r.right()).abs() <= corner_m && (pt.y - r.bottom()).abs() <= corner_m {
            (e.right, e.bottom) = (true, true);
        }
        return Some((i, e));
    }
    None
}

pub(super) fn peer_edges(
    slots: &[PaneSlot],
    skip: usize,
    axis: Axis,
    mon_count: usize,
) -> Vec<u16> {
    let skip_mon = slots.get(skip).map_or(0, |s| slot_monitor(s, mon_count));
    let mut out = Vec::new();
    for (i, s) in slots.iter().enumerate() {
        if i == skip || slot_monitor(s, mon_count) != skip_mon {
            continue;
        }
        match axis {
            Axis::Vertical => {
                out.push(s.rect.x);
                out.push(s.rect.right());
            }
            Axis::Horizontal => {
                out.push(s.rect.y);
                out.push(s.rect.bottom());
            }
        }
    }
    out
}

pub(super) fn apply_resize_drag(
    slots: &[PaneSlot],
    pane: usize,
    start: NormRect,
    edges: Edges,
    delta: Vec2,
    screen: Vec2,
    snap: bool,
    mon_count: usize,
) -> NormRect {
    let dx = (delta.x / screen.x.max(1.0) * f32::from(NORM_SCALE)).round() as i32;
    let dy = (delta.y / screen.y.max(1.0) * f32::from(NORM_SCALE)).round() as i32;
    let vx = peer_edges(slots, pane, Axis::Vertical, mon_count);
    let vy = peer_edges(slots, pane, Axis::Horizontal, mon_count);
    let mut x0 = i32::from(start.x);
    let mut x1 = i32::from(start.right());
    let mut y0 = i32::from(start.y);
    let mut y1 = i32::from(start.bottom());
    let min = i32::from(NORM_MIN);
    let max = i32::from(NORM_SCALE);
    if edges.left {
        let raw = (x0 + dx).clamp(0, x1 - min) as u16;
        x0 = i32::from(snap_value(raw, &vx, snap)).min(x1 - min);
    }
    if edges.right {
        let raw = (x1 + dx).clamp(x0 + min, max) as u16;
        x1 = i32::from(snap_value(raw, &vx, snap)).max(x0 + min);
    }
    if edges.top {
        let raw = (y0 + dy).clamp(0, y1 - min) as u16;
        y0 = i32::from(snap_value(raw, &vy, snap)).min(y1 - min);
    }
    if edges.bottom {
        let raw = (y1 + dy).clamp(y0 + min, max) as u16;
        y1 = i32::from(snap_value(raw, &vy, snap)).max(y0 + min);
    }
    NormRect::clamped(x0 as u16, y0 as u16, (x1 - x0) as u16, (y1 - y0) as u16)
}

pub(super) fn apply_move_drag(
    slots: &[PaneSlot],
    pane: usize,
    start: NormRect,
    delta: Vec2,
    screen: Vec2,
    snap: bool,
    mon_count: usize,
) -> NormRect {
    let dx = (delta.x / screen.x.max(1.0) * f32::from(NORM_SCALE)).round() as i32;
    let dy = (delta.y / screen.y.max(1.0) * f32::from(NORM_SCALE)).round() as i32;
    let max_x = i32::from(NORM_SCALE - start.w);
    let max_y = i32::from(NORM_SCALE - start.h);
    let mut x = (i32::from(start.x) + dx).clamp(0, max_x) as u16;
    let mut y = (i32::from(start.y) + dy).clamp(0, max_y) as u16;
    if snap {
        let vx = peer_edges(slots, pane, Axis::Vertical, mon_count);
        let vy = peer_edges(slots, pane, Axis::Horizontal, mon_count);
        let sx = snap_value(x, &vx, true);
        if sx != x {
            x = sx.min(NORM_SCALE - start.w);
        } else {
            let sr = snap_value(x + start.w, &vx, true);
            if sr != x + start.w && sr >= start.w {
                x = sr - start.w;
            }
        }
        let sy = snap_value(y, &vy, true);
        if sy != y {
            y = sy.min(NORM_SCALE - start.h);
        } else {
            let sb = snap_value(y + start.h, &vy, true);
            if sb != y + start.h && sb >= start.h {
                y = sb - start.h;
            }
        }
    }
    NormRect::clamped(x, y, start.w, start.h)
}

pub(super) fn find_swap_target(
    slots: &[PaneSlot],
    dragging: usize,
    start_rect: NormRect,
    pt: Pos2,
    screen: Vec2,
    mon_count: usize,
) -> Option<usize> {
    let drag_mon = slots
        .get(dragging)
        .map_or(0, |s| slot_monitor(s, mon_count));
    let drag_area = rect_area(start_rect);
    let mut order: Vec<usize> = (0..slots.len())
        .filter(|&i| i != dragging && slot_monitor(&slots[i], mon_count) == drag_mon)
        .collect();
    order.sort_by_key(|&i| (slots[i].z, i));
    order.into_iter().rev().find(|&i| {
        // A floating PiP pane dragged over the larger background pane it already sat on top
        // of should move freely rather than snapping into a swap with the background.
        if rects_overlap(start_rect, slots[i].rect) && drag_area < rect_area(slots[i].rect) {
            return false;
        }
        let r = norm_to_egui(slots[i].rect, screen);
        // Center 65% of the other pane acts as a clear swap drop zone.
        let inner = Rect::from_center_size(r.center(), r.size() * 0.65);
        inner.contains(pt)
    })
}

/// Raises `pane` above every other pane on its monitor in Z-order (compactly re-indexed
/// 0..N per monitor), while keeping smaller floating PiP panes that sit completely inside
/// `pane` above it so clicking the background pane never hides PiP windows behind it.
pub(super) fn bring_to_front(slots: &mut [PaneSlot], pane: usize, mon_count: usize) {
    if slots.len() <= 1 || pane >= slots.len() {
        return;
    }
    let pane_mon = slot_monitor(&slots[pane], mon_count);
    // Keep Z=0 on non-overlapping tiled panes unless panes on the same monitor overlap.
    let overlaps = (0..slots.len()).any(|j| {
        j != pane
            && slot_monitor(&slots[j], mon_count) == pane_mon
            && rects_overlap(slots[pane].rect, slots[j].rect)
    });
    if !overlaps {
        return;
    }
    let pane_rect = slots[pane].rect;
    let pane_area = rect_area(pane_rect);
    let mut ord: Vec<usize> = (0..slots.len())
        .filter(|&i| slot_monitor(&slots[i], mon_count) == pane_mon)
        .collect();
    ord.sort_by_key(|&i| {
        let enclosed_pip = i != pane
            && rect_contains(pane_rect, slots[i].rect)
            && rect_area(slots[i].rect) < pane_area;
        let bucket = if enclosed_pip {
            2u8
        } else if i == pane {
            1
        } else {
            0
        };
        (bucket, slots[i].z, i)
    });
    for (rank, i) in ord.into_iter().enumerate() {
        slots[i].z = rank as u8;
    }
}

pub(super) fn rect_area(r: NormRect) -> u32 {
    u32::from(r.w) * u32::from(r.h)
}

pub(super) fn rect_contains(outer: NormRect, inner: NormRect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.right() >= inner.right()
        && outer.bottom() >= inner.bottom()
}

pub(super) fn rects_overlap(a: NormRect, b: NormRect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}
