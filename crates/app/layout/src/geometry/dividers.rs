use egui::{Pos2, Rect, Vec2};
use peerparty_protocol::session::{NORM_MIN, NORM_SCALE, NormRect, PaneSlot};

use super::{norm_to_egui, slot_monitor};
use crate::{Axis, Edges, SEAM_TOL, SNAP_RADIUS, SNAP_STOPS, SharedDivider};

struct AxisAccess {
    neg_edge: fn(&NormRect) -> u16,
    pos_edge: fn(&NormRect) -> u16,
    perp_start: fn(&NormRect) -> u16,
    perp_end: fn(&NormRect) -> u16,
}

fn collect_axis_dividers(
    out: &mut Vec<SharedDivider>,
    slots: &[PaneSlot],
    here: impl Fn(&PaneSlot) -> bool,
    candidates: Vec<u16>,
    axis: Axis,
) {
    let a = match axis {
        Axis::Vertical => AxisAccess {
            neg_edge: |r| r.right(),
            pos_edge: |r| r.x,
            perp_start: |r| r.y,
            perp_end: |r| r.bottom(),
        },
        Axis::Horizontal => AxisAccess {
            neg_edge: |r| r.bottom(),
            pos_edge: |r| r.y,
            perp_start: |r| r.x,
            perp_end: |r| r.right(),
        },
    };
    for pos in candidates {
        let neg: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter(|(_, s)| here(s) && (a.neg_edge)(&s.rect).abs_diff(pos) <= SEAM_TOL)
            .map(|(i, _)| i)
            .collect();
        let pos_panes: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter(|(_, s)| here(s) && (a.pos_edge)(&s.rect).abs_diff(pos) <= SEAM_TOL)
            .map(|(i, _)| i)
            .collect();
        let touches = neg.iter().any(|&i| {
            let Some(si) = slots.get(i) else {
                return false;
            };
            pos_panes.iter().any(|&j| {
                i != j
                    && slots.get(j).is_some_and(|sj| {
                        (a.perp_start)(&si.rect) < (a.perp_end)(&sj.rect)
                            && (a.perp_start)(&sj.rect) < (a.perp_end)(&si.rect)
                    })
            })
        });
        if touches {
            let (mut s0, mut s1) = (NORM_SCALE, 0u16);
            for &i in neg.iter().chain(&pos_panes) {
                if let Some(si) = slots.get(i) {
                    s0 = s0.min((a.perp_start)(&si.rect));
                    s1 = s1.max((a.perp_end)(&si.rect));
                }
            }
            if s1 > s0 {
                out.push(SharedDivider {
                    axis,
                    pos,
                    span: (s0, s1),
                    neg,
                    pos_panes,
                });
            }
        }
    }
}

/// Finds shared interior vertical & horizontal seams between panes on `monitor`.
pub(crate) fn find_shared_dividers_on(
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
    collect_axis_dividers(&mut out, slots, here, v_candidates, Axis::Vertical);
    collect_axis_dividers(&mut out, slots, here, h_candidates, Axis::Horizontal);
    out
}

/// Finds shared interior vertical & horizontal seams between panes so dragging a divider
/// resizes both sides simultaneously with zero gaps.
#[cfg(test)]
pub(crate) fn find_shared_dividers(slots: &[PaneSlot]) -> Vec<SharedDivider> {
    find_shared_dividers_on(slots, 0, 1)
}

pub(crate) fn snap_value(v: u16, extra: &[u16], enabled: bool) -> u16 {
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

pub(super) fn divider_bounds(slots: &[PaneSlot], d: &SharedDivider) -> Option<(u16, u16)> {
    let mut min_pos = NORM_MIN;
    let mut max_pos = NORM_SCALE - NORM_MIN;
    for &i in &d.neg {
        if let Some(slot) = slots.get(i) {
            let base = match d.axis {
                Axis::Vertical => slot.rect.x,
                Axis::Horizontal => slot.rect.y,
            };
            min_pos = min_pos.max(base.saturating_add(NORM_MIN));
        }
    }
    for &i in &d.pos_panes {
        if let Some(slot) = slots.get(i) {
            let far = match d.axis {
                Axis::Vertical => slot.rect.right(),
                Axis::Horizontal => slot.rect.bottom(),
            };
            max_pos = max_pos.min(far.saturating_sub(NORM_MIN));
        }
    }
    (min_pos <= max_pos).then_some((min_pos, max_pos))
}

pub(super) fn move_divider(slots: &mut [PaneSlot], d: &SharedDivider, target: u16) {
    for &i in &d.neg {
        if let Some(slot) = slots.get_mut(i) {
            match d.axis {
                Axis::Vertical => slot.rect.w = target.saturating_sub(slot.rect.x).max(NORM_MIN),
                Axis::Horizontal => {
                    slot.rect.h = target.saturating_sub(slot.rect.y).max(NORM_MIN);
                }
            }
        }
    }
    for &i in &d.pos_panes {
        if let Some(slot) = slots.get_mut(i) {
            match d.axis {
                Axis::Vertical => {
                    let far = slot.rect.right();
                    slot.rect.x = target;
                    slot.rect.w = far.saturating_sub(target).max(NORM_MIN);
                }
                Axis::Horizontal => {
                    let far = slot.rect.bottom();
                    slot.rect.y = target;
                    slot.rect.h = far.saturating_sub(target).max(NORM_MIN);
                }
            }
        }
    }
}

pub(crate) fn apply_divider_drag(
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
    let Some((min_pos, max_pos)) = divider_bounds(start_slots, d) else {
        return start_slots.to_vec();
    };
    let target = snap_value(raw, &[], snap).clamp(min_pos, max_pos);
    let mut next = start_slots.to_vec();
    move_divider(&mut next, d, target);
    next
}

pub(crate) fn hit_pane_edges_on(
    slots: &[PaneSlot],
    monitor: usize,
    mon_count: usize,
    pt: Pos2,
    screen: Vec2,
) -> Option<(usize, Edges)> {
    let i = slots
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            slot_monitor(s, mon_count) == monitor
                && norm_to_egui(s.rect, screen).expand(6.0).contains(pt)
        })
        .max_by_key(|&(i, s)| (s.z, i))
        .map(|(i, _)| i)?;
    let r = norm_to_egui(slots.get(i)?.rect, screen);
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
    Some((i, e))
}

pub(crate) fn peer_edges(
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

pub(crate) struct ResizeDragArgs {
    pub(crate) pane: usize,
    pub(crate) start: NormRect,
    pub(crate) edges: Edges,
    pub(crate) delta: Vec2,
    pub(crate) screen: Vec2,
    pub(crate) snap: bool,
    pub(crate) mon_count: usize,
}

pub(crate) fn apply_resize_drag(slots: &[PaneSlot], args: ResizeDragArgs) -> NormRect {
    let ResizeDragArgs {
        pane,
        start,
        edges,
        delta,
        screen,
        snap,
        mon_count,
    } = args;
    let dx = (delta.x / screen.x.max(1.0) * f32::from(NORM_SCALE)).round() as i32;
    let dy = (delta.y / screen.y.max(1.0) * f32::from(NORM_SCALE)).round() as i32;
    let vx = if snap && (edges.left || edges.right) {
        peer_edges(slots, pane, Axis::Vertical, mon_count)
    } else {
        Vec::new()
    };
    let vy = if snap && (edges.top || edges.bottom) {
        peer_edges(slots, pane, Axis::Horizontal, mon_count)
    } else {
        Vec::new()
    };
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

pub(crate) fn apply_move_drag(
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

pub(crate) fn find_swap_target(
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
    (0..slots.len())
        .filter(|&i| {
            let Some(si) = slots.get(i) else {
                return false;
            };
            if i == dragging || slot_monitor(si, mon_count) != drag_mon {
                return false;
            }
            // A floating PiP pane dragged over the larger background pane it already sat on top
            // of should move freely rather than snapping into a swap with the background.
            if rects_overlap(start_rect, si.rect) && drag_area < rect_area(si.rect) {
                return false;
            }
            let r = norm_to_egui(si.rect, screen);
            // Center 65% of the other pane acts as a clear swap drop zone.
            let inner = Rect::from_center_size(r.center(), r.size() * 0.65);
            inner.contains(pt)
        })
        .max_by_key(|&i| (slots.get(i).map_or(0, |s| s.z), i))
}

/// Raises `pane` above every other pane on its monitor in Z-order (compactly re-indexed
/// 0..N per monitor), while keeping smaller floating PiP panes that sit completely inside
/// `pane` above it so clicking the background pane never hides PiP windows behind it.
pub(crate) fn bring_to_front(slots: &mut [PaneSlot], pane: usize, mon_count: usize) {
    if slots.len() <= 1 {
        return;
    }
    let Some(pane_slot) = slots.get(pane) else {
        return;
    };
    let pane_mon = slot_monitor(pane_slot, mon_count);
    let pane_rect = pane_slot.rect;
    // Keep Z=0 on non-overlapping tiled panes unless panes on the same monitor overlap.
    let overlaps = slots.iter().enumerate().any(|(j, sj)| {
        j != pane && slot_monitor(sj, mon_count) == pane_mon && rects_overlap(pane_rect, sj.rect)
    });
    if !overlaps {
        return;
    }
    let pane_area = rect_area(pane_rect);
    let mut ord: Vec<usize> = slots
        .iter()
        .enumerate()
        .filter_map(|(i, si)| (slot_monitor(si, mon_count) == pane_mon).then_some(i))
        .collect();
    ord.sort_by_key(|&i| {
        let Some(si) = slots.get(i) else {
            return (0u8, 0u8, i);
        };
        let enclosed_pip =
            i != pane && rect_contains(pane_rect, si.rect) && rect_area(si.rect) < pane_area;
        let bucket = if enclosed_pip {
            2u8
        } else if i == pane {
            1
        } else {
            0
        };
        (bucket, si.z, i)
    });
    for (rank, i) in ord.into_iter().enumerate() {
        if let Some(si) = slots.get_mut(i) {
            si.z = rank as u8;
        }
    }
}

pub(crate) fn rect_area(r: NormRect) -> u32 {
    u32::from(r.w) * u32::from(r.h)
}

pub(crate) fn rect_contains(outer: NormRect, inner: NormRect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.right() >= inner.right()
        && outer.bottom() >= inner.bottom()
}

pub(crate) fn rects_overlap(a: NormRect, b: NormRect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(x: u16, y: u16, w: u16, h: u16, z: u8, monitor: u8) -> PaneSlot {
        PaneSlot {
            z,
            monitor,
            ..PaneSlot::new(NormRect::clamped(x, y, w, h))
        }
    }

    fn ref_hit_pane(
        slots: &[PaneSlot],
        monitor: usize,
        mon_count: usize,
        pt: Pos2,
        screen: Vec2,
    ) -> Option<usize> {
        let mut order: Vec<usize> = (0..slots.len())
            .filter(|&i| slot_monitor(&slots[i], mon_count) == monitor)
            .collect();
        order.sort_by_key(|&i| (slots[i].z, i));
        order
            .into_iter()
            .rev()
            .find(|&i| norm_to_egui(slots[i].rect, screen).expand(6.0).contains(pt))
    }

    fn ref_swap_target(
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
            if rects_overlap(start_rect, slots[i].rect) && drag_area < rect_area(slots[i].rect) {
                return false;
            }
            let r = norm_to_egui(slots[i].rect, screen);
            let inner = Rect::from_center_size(r.center(), r.size() * 0.65);
            inner.contains(pt)
        })
    }

    #[test]
    fn hit_pane_edges_on_matches_legacy_sort_and_find() {
        let screen = Vec2::new(1000.0, 1000.0);
        let center = Pos2::new(500.0, 500.0);
        let cases: Vec<Vec<PaneSlot>> = vec![
            // Empty.
            vec![],
            // Single match.
            vec![slot(0, 0, NORM_SCALE, NORM_SCALE, 0, 0)],
            // Multiple overlapping with distinct z (middle index has highest z).
            vec![
                slot(0, 0, NORM_SCALE, NORM_SCALE, 1, 0),
                slot(2000, 2000, 6000, 6000, 5, 0),
                slot(2000, 2000, 6000, 6000, 3, 0),
                slot(0, 0, NORM_SCALE, NORM_SCALE, 9, 1),
            ],
            // Multiple overlapping with tied z (highest index wins).
            vec![
                slot(2000, 2000, 6000, 6000, 4, 0),
                slot(2000, 2000, 6000, 6000, 4, 0),
                slot(2000, 2000, 6000, 6000, 4, 0),
            ],
        ];
        for slots in &cases {
            let got = hit_pane_edges_on(slots, 0, 2, center, screen).map(|(i, _)| i);
            let expected = ref_hit_pane(slots, 0, 2, center, screen);
            assert_eq!(got, expected);
        }
        // Outside all panes returns None.
        let outside = [slot(0, 0, 1000, 1000, 0, 0)];
        assert_eq!(
            hit_pane_edges_on(&outside, 0, 1, Pos2::new(900.0, 900.0), screen),
            None
        );
    }

    #[test]
    fn find_swap_target_matches_legacy_sort_and_find() {
        let screen = Vec2::new(1000.0, 1000.0);
        let center = Pos2::new(500.0, 500.0);
        let full = NormRect::clamped(0, 0, NORM_SCALE, NORM_SCALE);
        let pip = NormRect::clamped(2500, 2500, 3000, 3000);
        let cases: Vec<(Vec<PaneSlot>, usize, NormRect)> = vec![
            (vec![], 0, full),
            (vec![slot(0, 0, NORM_SCALE, NORM_SCALE, 0, 0)], 0, full),
            // Overlapping targets with distinct z (skipping dragging index 0).
            (
                vec![
                    slot(0, 0, NORM_SCALE, NORM_SCALE, 9, 0),
                    slot(2000, 2000, 6000, 6000, 2, 0),
                    slot(2000, 2000, 6000, 6000, 7, 0),
                    slot(2000, 2000, 6000, 6000, 4, 0),
                ],
                0,
                full,
            ),
            // Tied z (highest index wins).
            (
                vec![
                    slot(0, 0, NORM_SCALE, NORM_SCALE, 0, 0),
                    slot(2000, 2000, 6000, 6000, 5, 0),
                    slot(2000, 2000, 6000, 6000, 5, 0),
                ],
                0,
                full,
            ),
            // Floating PiP over larger background pane must skip background pane.
            (
                vec![
                    slot(2500, 2500, 3000, 3000, 5, 0),
                    slot(0, 0, NORM_SCALE, NORM_SCALE, 1, 0),
                ],
                0,
                pip,
            ),
        ];
        for (slots, dragging, start_rect) in &cases {
            let got = find_swap_target(slots, *dragging, *start_rect, center, screen, 2);
            let expected = ref_swap_target(slots, *dragging, *start_rect, center, screen, 2);
            assert_eq!(got, expected);
        }
    }
}
