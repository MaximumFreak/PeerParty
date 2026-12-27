use egui::{Pos2, Rect};

/// Cardinal direction for D-pad / stick spatial focus moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDir {
    /// Move focus upward.
    Up,
    /// Move focus downward.
    Down,
    /// Move focus left.
    Left,
    /// Move focus right.
    Right,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct NavNode {
    pub(super) id: egui::Id,
    pub(super) rect: Rect,
    pub(super) scope: egui::Id,
    pub(super) trapped: bool,
    pub(super) is_popup: bool,
    pub(super) locks_horizontal: bool,
    pub(super) locks_vertical: bool,
    pub(super) order: u32,
}

/// Distance from `v` to the closed interval `[lo, hi]` (0.0 if `v` lies inside).
#[inline]
pub(super) fn dist_to_span(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo {
        lo - v
    } else if v > hi {
        v - hi
    } else {
        0.0
    }
}

pub(super) fn pick_in_list(
    nodes: &[NavNode],
    cur: NavNode,
    dir: NavDir,
    anchor: Pos2,
) -> Option<NavNode> {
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
pub(super) fn pick_bridged_horizontal(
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
