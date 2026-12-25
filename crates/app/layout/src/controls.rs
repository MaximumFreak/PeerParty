use eframe::egui::{self, Color32, Rect, Stroke, pos2, vec2};
use peerparty_protocol::session::{NORM_SCALE, PaneSlot};

use super::geometry::*;
use super::*;
use peerparty_input::pad;
use peerparty_ui_kit::fx;
use peerparty_ui_kit::icons::{self, Glyph, Icon};
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, TEXT, TEXT2, WARN};
use peerparty_ui_kit::widgets;

pub(super) fn inline_glyph(ui: &mut egui::Ui, g: Glyph, style: pad::Style) {
    let w = icons::glyph_width(g);
    let (rect, _) = ui.allocate_exact_size(vec2(w, 22.0), egui::Sense::hover());
    icons::glyph(ui.painter(), rect.center(), g, style);
}

pub(super) fn pad_hint_item(ui: &mut egui::Ui, g: Glyph, label: &str, style: pad::Style) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        let w = icons::glyph_width(g);
        let (rect, _) = ui.allocate_exact_size(vec2(w, 20.0), egui::Sense::hover());
        icons::glyph(ui.painter(), rect.center(), g, style);
        ui.label(
            egui::RichText::new(label)
                .font(theme::font(12.0))
                .color(TEXT),
        );
    });
}

pub(super) fn pad_hint_pair(ui: &mut egui::Ui, a: Glyph, b: Glyph, label: &str, style: pad::Style) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (ra, _) =
            ui.allocate_exact_size(vec2(icons::glyph_width(a), 20.0), egui::Sense::hover());
        icons::glyph(ui.painter(), ra.center(), a, style);
        let (rb, _) =
            ui.allocate_exact_size(vec2(icons::glyph_width(b), 20.0), egui::Sense::hover());
        icons::glyph(ui.painter(), rb.center(), b, style);
        ui.label(
            egui::RichText::new(label)
                .font(theme::font(12.0))
                .color(TEXT),
        );
    });
}

pub(super) fn pill_button(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    primary: bool,
    glyph: Option<Glyph>,
    style: pad::Style,
    tip: Option<&str>,
) -> bool {
    pill_button_inner(
        ui, None, label, active, primary, false, false, glyph, style, tip,
    )
}

#[expect(clippy::too_many_arguments, reason = "egui pill button helper")]
pub(super) fn pill_button_icon(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    active: bool,
    primary: bool,
    glyph: Option<Glyph>,
    style: pad::Style,
    tip: Option<&str>,
) -> bool {
    pill_button_inner(
        ui,
        Some(icon),
        label,
        active,
        primary,
        false,
        false,
        glyph,
        style,
        tip,
    )
}

#[expect(clippy::too_many_arguments, reason = "egui pill button helper")]
pub(super) fn pill_button_focused(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    primary: bool,
    focused: bool,
    glyph: Option<Glyph>,
    style: pad::Style,
    tip: Option<&str>,
) -> bool {
    pill_button_inner(
        ui, None, label, active, primary, false, focused, glyph, style, tip,
    )
}

#[expect(clippy::too_many_arguments, reason = "egui pill button helper")]
pub(super) fn pill_button_warn(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    warn: bool,
    focused: bool,
    glyph: Option<Glyph>,
    style: pad::Style,
    tip: Option<&str>,
) -> bool {
    pill_button_inner(
        ui, None, label, active, false, warn, focused, glyph, style, tip,
    )
}

#[expect(clippy::too_many_arguments, reason = "egui pill button helper")]
pub(super) fn pill_button_inner(
    ui: &mut egui::Ui,
    icon: Option<Icon>,
    label: &str,
    active: bool,
    primary: bool,
    warn: bool,
    pad_focused: bool,
    glyph: Option<Glyph>,
    style: pad::Style,
    tip: Option<&str>,
) -> bool {
    let base_fill = if primary {
        ACCENT
    } else if active {
        BTN_ACTIVE
    } else {
        BTN_BG
    };
    let hover_fill = if primary {
        ACCENT_HI
    } else if active {
        theme::mix(BTN_ACTIVE, ACCENT_HI, 0.25)
    } else {
        BTN_HOV
    };
    let base_fg = if warn {
        WARN
    } else if primary || active {
        TEXT
    } else {
        TEXT2
    };
    let gal =
        ui.painter()
            .layout_no_wrap(label.to_string(), theme::strong(12.0), Color32::PLACEHOLDER);
    let gw = glyph.map(|gl| icons::glyph_width(gl) + 5.0).unwrap_or(0.0);
    let iw = if icon.is_some() {
        14.0 + if label.is_empty() { 0.0 } else { 4.0 }
    } else {
        0.0
    };
    let size = vec2(gal.size().x + gw + iw + 16.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hov = theme::anim(
        ui.ctx(),
        resp.id.with("h"),
        resp.hovered() || widgets::is_focused(&resp) || pad_focused,
    );
    let press = theme::anim(
        ui.ctx(),
        resp.id.with("d"),
        resp.is_pointer_button_down_on(),
    );
    let draw_rect = rect.translate(vec2(0.0, 0.6 * press));
    let bg = theme::mix(base_fill, hover_fill, hov);
    let p = ui.painter();
    if primary || warn || (active && hov > 0.01) {
        let glow_col = if warn { WARN } else { ACCENT };
        let glow_a = if primary {
            0.26 + 0.14 * hov
        } else if warn {
            0.22
        } else {
            0.22 * hov
        };
        fx::glow(p, draw_rect, 7.0, glow_col.gamma_multiply(glow_a), 8.0);
    }
    p.rect_filled(draw_rect, 7.0, bg);
    if primary || active || hov > 0.05 {
        let hi_a = if primary {
            48.0
        } else if active {
            32.0
        } else {
            22.0 * hov
        } as u8;
        paint_specular_top(p, draw_rect, 7.0, hi_a);
    }
    if warn {
        p.rect_stroke(
            draw_rect,
            7.0,
            Stroke::new(1.0, WARN.gamma_multiply(0.85)),
            egui::StrokeKind::Inside,
        );
    } else if active || primary {
        p.rect_stroke(
            draw_rect,
            7.0,
            Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.6 + 0.25 * hov)),
            egui::StrokeKind::Inside,
        );
    } else if hov > 0.01 {
        p.rect_stroke(
            draw_rect,
            7.0,
            Stroke::new(1.0, theme::line_strong().gamma_multiply(hov)),
            egui::StrokeKind::Inside,
        );
    }
    let fg = if !primary && !active && !warn && hov > 0.01 {
        theme::mix(base_fg, TEXT, hov)
    } else {
        base_fg
    };
    let mut x = draw_rect.left() + 8.0;
    if let Some(gl) = glyph {
        let w = icons::glyph_width(gl);
        icons::glyph(p, pos2(x + w * 0.5, draw_rect.center().y), gl, style);
        x += w + 5.0;
    }
    if let Some(ic) = icon {
        ic.paint(p, pos2(x + 7.0, draw_rect.center().y), 13.0, fg);
        x += 18.0;
    }
    p.galley(pos2(x, draw_rect.center().y - gal.size().y / 2.0), gal, fg);
    if pad_focused {
        fx::focus_ring(p, draw_rect, 7.0);
    }
    widgets::ring(ui, &resp, 7.0);
    let resp = match tip {
        Some(text) => resp.on_hover_text(text),
        None => resp,
    };
    resp.clicked()
}

pub(super) fn paint_specular_top(p: &egui::Painter, r: Rect, radius: f32, alpha: u8) {
    if alpha == 0 || r.width() <= radius * 2.0 {
        return;
    }
    let inset = radius.min(r.width() * 0.25);
    let top_hi = Rect::from_min_size(
        r.min + vec2(inset, 1.0),
        vec2((r.width() - inset * 2.0).max(0.0), 1.0),
    );
    p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(alpha));
}

pub(super) fn edges_cursor(e: Edges) -> egui::CursorIcon {
    match (e.left, e.right, e.top, e.bottom) {
        (true, false, true, false) | (false, true, false, true) => egui::CursorIcon::ResizeNwSe,
        (false, true, true, false) | (true, false, false, true) => egui::CursorIcon::ResizeNeSw,
        (true, _, _, _) | (_, true, _, _) => egui::CursorIcon::ResizeHorizontal,
        (_, _, true, _) | (_, _, _, true) => egui::CursorIcon::ResizeVertical,
        _ => egui::CursorIcon::Move,
    }
}

/// Draws subtle glowing magnetic snap guide lines across `canvas` whenever an active
/// divider, resize, or move drag aligns with a `SNAP_STOPS` landmark (`25%`, `33%`,
/// `50%`, `67%`, `75%`) or another pane's edge on the same monitor.
pub(super) fn paint_snap_guides(
    p: &egui::Painter,
    slots: &[PaneSlot],
    drag: &Option<DragMode>,
    canvas: Rect,
    active_mon: usize,
    mon_count: usize,
) {
    let mut xs: Vec<u16> = Vec::new();
    let mut ys: Vec<u16> = Vec::new();
    let push_if_snapped = |val: u16, peers: &[u16], out: &mut Vec<u16>| {
        if val == 0 || val == NORM_SCALE {
            return;
        }
        if (SNAP_STOPS.contains(&val) || peers.contains(&val)) && !out.contains(&val) {
            out.push(val);
        }
    };
    match drag {
        Some(DragMode::Divider { divider, .. }) => {
            if let Some(&i) = divider.neg.first()
                && i < slots.len()
            {
                match divider.axis {
                    Axis::Vertical => push_if_snapped(slots[i].rect.right(), &[], &mut xs),
                    Axis::Horizontal => push_if_snapped(slots[i].rect.bottom(), &[], &mut ys),
                }
            }
        }
        Some(DragMode::Resize { pane, edges, .. }) => {
            if let Some(s) = slots.get(*pane)
                && slot_monitor(s, mon_count) == active_mon
            {
                if edges.left || edges.right {
                    let vx = peer_edges(slots, *pane, Axis::Vertical, mon_count);
                    if edges.left {
                        push_if_snapped(s.rect.x, &vx, &mut xs);
                    }
                    if edges.right {
                        push_if_snapped(s.rect.right(), &vx, &mut xs);
                    }
                }
                if edges.top || edges.bottom {
                    let vy = peer_edges(slots, *pane, Axis::Horizontal, mon_count);
                    if edges.top {
                        push_if_snapped(s.rect.y, &vy, &mut ys);
                    }
                    if edges.bottom {
                        push_if_snapped(s.rect.bottom(), &vy, &mut ys);
                    }
                }
            }
        }
        Some(DragMode::Move { pane, .. }) => {
            if let Some(s) = slots.get(*pane)
                && slot_monitor(s, mon_count) == active_mon
            {
                let vx = peer_edges(slots, *pane, Axis::Vertical, mon_count);
                let vy = peer_edges(slots, *pane, Axis::Horizontal, mon_count);
                push_if_snapped(s.rect.x, &vx, &mut xs);
                push_if_snapped(s.rect.right(), &vx, &mut xs);
                push_if_snapped(s.rect.y, &vy, &mut ys);
                push_if_snapped(s.rect.bottom(), &vy, &mut ys);
            }
        }
        None => return,
    }
    let s = f32::from(NORM_SCALE);
    let show_glow = theme::effects();
    let glow_stroke = Stroke::new(3.0, ACCENT.gamma_multiply(0.28));
    let line_stroke = Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.85));
    for x in xs {
        let px = canvas.left() + f32::from(x) / s * canvas.width();
        let pts = [pos2(px, canvas.top()), pos2(px, canvas.bottom())];
        if show_glow {
            p.line_segment(pts, glow_stroke);
        }
        p.extend(egui::Shape::dashed_line(&pts, line_stroke, 6.0, 4.0));
    }
    for y in ys {
        let py = canvas.top() + f32::from(y) / s * canvas.height();
        let pts = [pos2(canvas.left(), py), pos2(canvas.right(), py)];
        if show_glow {
            p.line_segment(pts, glow_stroke);
        }
        p.extend(egui::Shape::dashed_line(&pts, line_stroke, 6.0, 4.0));
    }
}

pub(super) fn paint_corner_handles(p: &egui::Painter, r: Rect, color: Color32, len: f32) {
    let s = Stroke::new(3.0, color);
    let r = r.shrink(2.0);
    let len = len.min(r.width() * 0.25).min(r.height() * 0.25);
    // Top-left
    p.line_segment([r.left_top(), pos2(r.left() + len, r.top())], s);
    p.line_segment([r.left_top(), pos2(r.left(), r.top() + len)], s);
    // Top-right
    p.line_segment([r.right_top(), pos2(r.right() - len, r.top())], s);
    p.line_segment([r.right_top(), pos2(r.right(), r.top() + len)], s);
    // Bottom-left
    p.line_segment([r.left_bottom(), pos2(r.left() + len, r.bottom())], s);
    p.line_segment([r.left_bottom(), pos2(r.left(), r.bottom() - len)], s);
    // Bottom-right
    p.line_segment([r.right_bottom(), pos2(r.right() - len, r.bottom())], s);
    p.line_segment([r.right_bottom(), pos2(r.right(), r.bottom() - len)], s);
}
