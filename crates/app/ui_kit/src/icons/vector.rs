use eframe::egui::{Color32, CornerRadius, Painter, Pos2, Rect, Stroke, Vec2, vec2};

use super::Icon;

/// Crisp geometric vector glyphs for Linux / SteamOS (where Segoe Fluent Icons isn't
/// present): every icon renders as a recognizable, pixel-balanced mark.
pub(super) fn paint_vector(icon: Icon, p: &Painter, c: Pos2, size: f32, color: Color32) {
    let s = size * 0.42;
    let sw = (size / 10.5).clamp(1.25, 2.2);
    let st = Stroke::new(sw, color);
    let thin = Stroke::new((sw * 0.85).max(1.1), color);
    if !paint_vector_basic(icon, p, c, s, sw, st, thin, color) {
        paint_vector_extra(icon, p, c, s, sw, st, thin, color);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "vector icon sub-painter shares precomputed center, scale, strokes, and color"
)]
fn paint_vector_basic(
    icon: Icon,
    p: &Painter,
    c: Pos2,
    s: f32,
    sw: f32,
    st: Stroke,
    thin: Stroke,
    color: Color32,
) -> bool {
    match icon {
        Icon::Close => {
            p.line_segment(
                [c + vec2(-s * 0.85, -s * 0.85), c + vec2(s * 0.85, s * 0.85)],
                st,
            );
            p.line_segment(
                [c + vec2(-s * 0.85, s * 0.85), c + vec2(s * 0.85, -s * 0.85)],
                st,
            );
        }
        Icon::Add => {
            p.line_segment([c + vec2(-s, 0.0), c + vec2(s, 0.0)], st);
            p.line_segment([c + vec2(0.0, -s), c + vec2(0.0, s)], st);
        }
        Icon::Play => {
            let pts = vec![
                c + vec2(-s * 0.65, -s * 0.92),
                c + vec2(s * 0.95, 0.0),
                c + vec2(-s * 0.65, s * 0.92),
            ];
            p.add(eframe::egui::Shape::convex_polygon(
                pts,
                color,
                Stroke::NONE,
            ));
        }
        Icon::Check => {
            let pts = vec![
                c + vec2(-s * 0.9, s * 0.05),
                c + vec2(-s * 0.25, s * 0.72),
                c + vec2(s * 0.95, -s * 0.68),
            ];
            p.add(eframe::egui::Shape::line(pts, st));
        }
        Icon::ChevronRight => {
            let pts = vec![
                c + vec2(-s * 0.35, -s * 0.85),
                c + vec2(s * 0.48, 0.0),
                c + vec2(-s * 0.35, s * 0.85),
            ];
            p.add(eframe::egui::Shape::line(pts, st));
        }
        Icon::Back => {
            p.line_segment([c + vec2(-s * 0.85, 0.0), c + vec2(s * 0.9, 0.0)], st);
            let head = vec![
                c + vec2(-s * 0.2, -s * 0.68),
                c + vec2(-s * 0.88, 0.0),
                c + vec2(-s * 0.2, s * 0.68),
            ];
            p.add(eframe::egui::Shape::line(head, st));
        }
        Icon::Warning => {
            let pts = vec![
                c + vec2(0.0, -s * 0.95),
                c + vec2(s, s * 0.85),
                c + vec2(-s, s * 0.85),
                c + vec2(0.0, -s * 0.95),
            ];
            p.add(eframe::egui::Shape::line(pts, st));
            p.line_segment([c + vec2(0.0, -s * 0.25), c + vec2(0.0, s * 0.28)], st);
            p.circle_filled(c + vec2(0.0, s * 0.56), (sw * 0.62).max(1.0), color);
        }
        Icon::Mouse => {
            let r = Rect::from_center_size(c, vec2(s * 1.35, s * 1.95));
            p.rect_stroke(
                r,
                CornerRadius::same((s * 0.65).max(3.0) as u8),
                st,
                eframe::egui::StrokeKind::Middle,
            );
            p.line_segment([c + vec2(0.0, -s * 0.65), c + vec2(0.0, -s * 0.1)], st);
        }
        Icon::Library => {
            // Three vertical books/shelves.
            let w = s * 0.44;
            let h = s * 1.65;
            for ox in [-s * 0.68, 0.0] {
                let r = Rect::from_center_size(c + vec2(ox, 0.0), vec2(w, h));
                p.rect_stroke(r, 1.5, thin, eframe::egui::StrokeKind::Middle);
            }
            p.line_segment(
                [c + vec2(s * 0.48, -s * 0.78), c + vec2(s * 0.88, s * 0.82)],
                st,
            );
        }
        Icon::People => {
            // Front person + secondary silhouette to the right.
            p.circle_stroke(c + vec2(-s * 0.28, -s * 0.42), s * 0.36, thin);
            let arc1 = vec![
                c + vec2(-s * 0.92, s * 0.82),
                c + vec2(-s * 0.76, s * 0.3),
                c + vec2(-s * 0.28, s * 0.18),
                c + vec2(s * 0.2, s * 0.3),
                c + vec2(s * 0.36, s * 0.82),
            ];
            p.add(eframe::egui::Shape::line(arc1, thin));
            p.circle_stroke(c + vec2(s * 0.46, -s * 0.32), s * 0.26, thin);
            let arc2 = vec![
                c + vec2(s * 0.42, s * 0.22),
                c + vec2(s * 0.8, s * 0.34),
                c + vec2(s * 0.94, s * 0.76),
            ];
            p.add(eframe::egui::Shape::line(arc2, thin));
        }
        Icon::Person => {
            p.circle_stroke(c + vec2(0.0, -s * 0.42), s * 0.4, st);
            let arc = vec![
                c + vec2(-s * 0.78, s * 0.84),
                c + vec2(-s * 0.56, s * 0.32),
                c + vec2(0.0, s * 0.18),
                c + vec2(s * 0.56, s * 0.32),
                c + vec2(s * 0.78, s * 0.84),
            ];
            p.add(eframe::egui::Shape::line(arc, st));
        }
        Icon::Globe => {
            let rad = s * 0.92;
            p.circle_stroke(c, rad, thin);
            p.line_segment([c + vec2(-rad, 0.0), c + vec2(rad, 0.0)], thin);
            p.line_segment([c + vec2(0.0, -rad), c + vec2(0.0, rad)], thin);
            let rx = rad * 0.48;
            let mut left_m = Vec::with_capacity(9);
            let mut right_m = Vec::with_capacity(9);
            for i in 0..=8 {
                let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * (i as f32 / 8.0);
                left_m.push(c + vec2(-a.cos() * rx, a.sin() * rad));
                right_m.push(c + vec2(a.cos() * rx, a.sin() * rad));
            }
            p.add(eframe::egui::Shape::line(left_m, thin));
            p.add(eframe::egui::Shape::line(right_m, thin));
        }
        Icon::Home => {
            let roof = vec![
                c + vec2(-s * 0.96, -s * 0.05),
                c + vec2(0.0, -s * 0.92),
                c + vec2(s * 0.96, -s * 0.05),
            ];
            p.add(eframe::egui::Shape::line(roof, st));
            let body = vec![
                c + vec2(-s * 0.68, -s * 0.12),
                c + vec2(-s * 0.68, s * 0.85),
                c + vec2(s * 0.68, s * 0.85),
                c + vec2(s * 0.68, -s * 0.12),
            ];
            p.add(eframe::egui::Shape::line(body, st));
        }
        Icon::Settings => {
            p.circle_stroke(c, s * 0.34, thin);
            p.circle_stroke(c, s * 0.72, thin);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                let dir = vec2(a.cos(), a.sin());
                p.line_segment([c + dir * (s * 0.72), c + dir * (s * 1.02)], st);
            }
        }
        Icon::Search => {
            let oc = c + vec2(-s * 0.18, -s * 0.18);
            p.circle_stroke(oc, s * 0.62, st);
            p.line_segment(
                [oc + vec2(s * 0.44, s * 0.44), c + vec2(s * 0.92, s * 0.92)],
                st,
            );
        }
        Icon::Grid => {
            let cell = s * 0.72;
            let off = s * 0.48;
            for (ox, oy) in [(-off, -off), (off, -off), (-off, off), (off, off)] {
                p.rect_stroke(
                    Rect::from_center_size(c + vec2(ox, oy), Vec2::splat(cell)),
                    1.5,
                    thin,
                    eframe::egui::StrokeKind::Middle,
                );
            }
        }
        Icon::List => {
            for oy in [-s * 0.62, 0.0, s * 0.62] {
                p.circle_filled(c + vec2(-s * 0.75, oy), (sw * 0.65).max(1.1), color);
                p.line_segment([c + vec2(-s * 0.35, oy), c + vec2(s * 0.92, oy)], st);
            }
        }
        Icon::Refresh => {
            let rad = s * 0.78;
            let mut arc = Vec::with_capacity(13);
            for i in 0..=12 {
                let a = -0.35 + (std::f32::consts::TAU * 0.78) * (i as f32 / 12.0);
                arc.push(c + vec2(a.cos() * rad, a.sin() * rad));
            }
            p.add(eframe::egui::Shape::line(arc, st));
            let tip = c + vec2((-0.35f32).cos() * rad, (-0.35f32).sin() * rad);
            p.line_segment([tip, tip + vec2(-s * 0.45, -s * 0.12)], st);
            p.line_segment([tip, tip + vec2(s * 0.08, -s * 0.48)], st);
        }
        Icon::Folder => {
            let pts = vec![
                c + vec2(-s * 0.94, -s * 0.68),
                c + vec2(-s * 0.22, -s * 0.68),
                c + vec2(0.0, -s * 0.4),
                c + vec2(s * 0.94, -s * 0.4),
                c + vec2(s * 0.94, s * 0.74),
                c + vec2(-s * 0.94, s * 0.74),
                c + vec2(-s * 0.94, -s * 0.68),
            ];
            p.add(eframe::egui::Shape::line(pts, st));
        }
        _ => return false,
    }
    true
}

#[expect(
    clippy::too_many_arguments,
    reason = "vector icon sub-painter shares precomputed center, scale, strokes, and color"
)]
fn paint_vector_extra(
    icon: Icon,
    p: &Painter,
    c: Pos2,
    s: f32,
    sw: f32,
    st: Stroke,
    thin: Stroke,
    color: Color32,
) {
    match icon {
        Icon::Shield => {
            let pts = vec![
                c + vec2(0.0, -s * 0.96),
                c + vec2(s * 0.82, -s * 0.58),
                c + vec2(s * 0.72, s * 0.26),
                c + vec2(0.0, s * 0.96),
                c + vec2(-s * 0.72, s * 0.26),
                c + vec2(-s * 0.82, -s * 0.58),
                c + vec2(0.0, -s * 0.96),
            ];
            p.add(eframe::egui::Shape::line(pts, st));
        }
        Icon::Gamepad => {
            let body = Rect::from_center_size(c, vec2(s * 2.05, s * 1.28));
            p.rect_stroke(
                body,
                CornerRadius::same((s * 0.58).max(3.0) as u8),
                st,
                eframe::egui::StrokeKind::Middle,
            );
            // Left d-pad plus.
            let dp = c + vec2(-s * 0.48, 0.0);
            p.line_segment([dp + vec2(-s * 0.24, 0.0), dp + vec2(s * 0.24, 0.0)], thin);
            p.line_segment([dp + vec2(0.0, -s * 0.24), dp + vec2(0.0, s * 0.24)], thin);
            // Right face buttons.
            let dot_r = (sw * 0.65).max(1.0);
            p.circle_filled(c + vec2(s * 0.38, s * 0.16), dot_r, color);
            p.circle_filled(c + vec2(s * 0.62, -s * 0.16), dot_r, color);
        }
        Icon::Mic => {
            let cap = Rect::from_center_size(c + vec2(0.0, -s * 0.26), vec2(s * 0.72, s * 1.05));
            p.rect_stroke(
                cap,
                CornerRadius::same((s * 0.36).max(2.0) as u8),
                st,
                eframe::egui::StrokeKind::Middle,
            );
            let cradle = vec![
                c + vec2(-s * 0.66, -s * 0.05),
                c + vec2(-s * 0.52, s * 0.44),
                c + vec2(0.0, s * 0.56),
                c + vec2(s * 0.52, s * 0.44),
                c + vec2(s * 0.66, -s * 0.05),
            ];
            p.add(eframe::egui::Shape::line(cradle, thin));
            p.line_segment([c + vec2(0.0, s * 0.56), c + vec2(0.0, s * 0.94)], st);
            p.line_segment(
                [c + vec2(-s * 0.36, s * 0.94), c + vec2(s * 0.36, s * 0.94)],
                st,
            );
        }
        Icon::Info => {
            p.circle_stroke(c, s * 0.92, thin);
            p.circle_filled(c + vec2(0.0, -s * 0.42), (sw * 0.65).max(1.0), color);
            p.line_segment([c + vec2(0.0, -s * 0.08), c + vec2(0.0, s * 0.5)], st);
        }
        Icon::Lock => {
            let body = Rect::from_center_size(c + vec2(0.0, s * 0.28), vec2(s * 1.44, s * 1.1));
            p.rect_stroke(body, 2.0, st, eframe::egui::StrokeKind::Middle);
            let shackle = vec![
                c + vec2(-s * 0.42, -s * 0.27),
                c + vec2(-s * 0.42, -s * 0.68),
                c + vec2(0.0, -s * 0.92),
                c + vec2(s * 0.42, -s * 0.68),
                c + vec2(s * 0.42, -s * 0.27),
            ];
            p.add(eframe::egui::Shape::line(shackle, st));
        }
        Icon::Copy => {
            let front =
                Rect::from_center_size(c + vec2(s * 0.18, s * 0.18), vec2(s * 1.15, s * 1.32));
            p.rect_stroke(front, 2.0, thin, eframe::egui::StrokeKind::Middle);
            let back = vec![
                c + vec2(-s * 0.38, s * 0.48),
                c + vec2(-s * 0.78, s * 0.48),
                c + vec2(-s * 0.78, -s * 0.84),
                c + vec2(s * 0.34, -s * 0.84),
                c + vec2(s * 0.34, -s * 0.48),
            ];
            p.add(eframe::egui::Shape::line(back, thin));
        }
        Icon::Link => {
            let left = Rect::from_center_size(c + vec2(-s * 0.42, 0.0), vec2(s * 0.95, s * 0.64));
            let right = Rect::from_center_size(c + vec2(s * 0.42, 0.0), vec2(s * 0.95, s * 0.64));
            let rad = (s * 0.32).max(2.0) as u8;
            p.rect_stroke(
                left,
                CornerRadius::same(rad),
                thin,
                eframe::egui::StrokeKind::Middle,
            );
            p.rect_stroke(
                right,
                CornerRadius::same(rad),
                thin,
                eframe::egui::StrokeKind::Middle,
            );
            p.line_segment([c + vec2(-s * 0.22, 0.0), c + vec2(s * 0.22, 0.0)], st);
        }
        Icon::Hidden => {
            let top = vec![
                c + vec2(-s * 0.95, 0.0),
                c + vec2(0.0, -s * 0.66),
                c + vec2(s * 0.95, 0.0),
            ];
            let bot = vec![
                c + vec2(-s * 0.95, 0.0),
                c + vec2(0.0, s * 0.66),
                c + vec2(s * 0.95, 0.0),
            ];
            p.add(eframe::egui::Shape::line(top, thin));
            p.add(eframe::egui::Shape::line(bot, thin));
            p.circle_stroke(c, s * 0.28, thin);
            p.line_segment(
                [c + vec2(-s * 0.85, s * 0.85), c + vec2(s * 0.85, -s * 0.85)],
                st,
            );
        }
        Icon::Bolt => {
            let pts = vec![
                c + vec2(s * 0.16, -s * 0.96),
                c + vec2(-s * 0.66, s * 0.06),
                c + vec2(0.0, s * 0.06),
                c + vec2(-s * 0.18, s * 0.96),
                c + vec2(s * 0.68, -s * 0.08),
                c + vec2(0.0, -s * 0.08),
                c + vec2(s * 0.16, -s * 0.96),
            ];
            p.add(eframe::egui::Shape::line(pts, st));
        }
        other => paint_vector_tail(other, p, c, s, sw, st, thin, color),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "vector icon sub-painter shares precomputed center, scale, strokes, and color"
)]
fn paint_vector_tail(
    icon: Icon,
    p: &Painter,
    c: Pos2,
    s: f32,
    sw: f32,
    st: Stroke,
    thin: Stroke,
    color: Color32,
) {
    match icon {
        Icon::Keyboard => {
            let r = Rect::from_center_size(c, vec2(s * 2.0, s * 1.24));
            p.rect_stroke(r, 2.0, st, eframe::egui::StrokeKind::Middle);
            for ox in [-s * 0.56, -s * 0.18, s * 0.18, s * 0.56] {
                p.circle_filled(c + vec2(ox, -s * 0.2), (sw * 0.55).max(0.9), color);
            }
            p.line_segment(
                [c + vec2(-s * 0.48, s * 0.28), c + vec2(s * 0.48, s * 0.28)],
                thin,
            );
        }
        Icon::Brush => {
            p.line_segment(
                [c + vec2(s * 0.86, -s * 0.86), c + vec2(-s * 0.12, s * 0.12)],
                st,
            );
            let tip = vec![
                c + vec2(-s * 0.12, s * 0.12),
                c + vec2(-s * 0.58, s * 0.28),
                c + vec2(-s * 0.88, s * 0.88),
                c + vec2(-s * 0.28, s * 0.58),
                c + vec2(-s * 0.12, s * 0.12),
            ];
            p.add(eframe::egui::Shape::line(tip, thin));
        }
        Icon::Sliders => {
            for (oy, kx) in [(-s * 0.6, -s * 0.28), (0.0, s * 0.34), (s * 0.6, -s * 0.1)] {
                p.line_segment([c + vec2(-s * 0.92, oy), c + vec2(s * 0.92, oy)], thin);
                p.circle_filled(c + vec2(kx, oy), (sw * 1.25).max(2.0), color);
            }
        }
        Icon::Bell => {
            let dome = vec![
                c + vec2(-s * 0.74, s * 0.48),
                c + vec2(-s * 0.56, -s * 0.34),
                c + vec2(0.0, -s * 0.84),
                c + vec2(s * 0.56, -s * 0.34),
                c + vec2(s * 0.74, s * 0.48),
                c + vec2(-s * 0.74, s * 0.48),
            ];
            p.add(eframe::egui::Shape::line(dome, st));
            p.circle_filled(c + vec2(0.0, s * 0.8), (sw * 0.8).max(1.2), color);
        }
        Icon::Wifi => {
            let base = c + vec2(0.0, s * 0.62);
            p.circle_filled(base, (sw * 0.85).max(1.3), color);
            for rad in [s * 0.58, s * 1.05, s * 1.48] {
                let mut arc = Vec::with_capacity(9);
                for i in 0..=8 {
                    let a = -std::f32::consts::FRAC_PI_4 * 3.0
                        + (std::f32::consts::FRAC_PI_2) * (i as f32 / 8.0);
                    arc.push(base + vec2(a.cos() * rad, a.sin() * rad));
                }
                p.add(eframe::egui::Shape::line(arc, thin));
            }
        }
        Icon::Paste => {
            let board = Rect::from_center_size(c + vec2(0.0, s * 0.14), vec2(s * 1.38, s * 1.56));
            p.rect_stroke(board, 2.0, thin, eframe::egui::StrokeKind::Middle);
            let clip = Rect::from_center_size(c + vec2(0.0, -s * 0.68), vec2(s * 0.72, s * 0.38));
            p.rect_stroke(clip, 1.5, thin, eframe::egui::StrokeKind::Middle);
        }
        Icon::Leave => {
            let door = vec![
                c + vec2(s * 0.12, -s * 0.84),
                c + vec2(-s * 0.82, -s * 0.84),
                c + vec2(-s * 0.82, s * 0.84),
                c + vec2(s * 0.12, s * 0.84),
            ];
            p.add(eframe::egui::Shape::line(door, st));
            p.line_segment([c + vec2(-s * 0.18, 0.0), c + vec2(s * 0.9, 0.0)], st);
            let head = vec![
                c + vec2(s * 0.42, -s * 0.44),
                c + vec2(s * 0.9, 0.0),
                c + vec2(s * 0.42, s * 0.44),
            ];
            p.add(eframe::egui::Shape::line(head, st));
        }
        Icon::Help => {
            p.circle_stroke(c, s * 0.92, thin);
            let q = vec![
                c + vec2(-s * 0.28, -s * 0.34),
                c + vec2(0.0, -s * 0.52),
                c + vec2(s * 0.3, -s * 0.32),
                c + vec2(s * 0.24, -s * 0.05),
                c + vec2(0.0, s * 0.12),
                c + vec2(0.0, s * 0.26),
            ];
            p.add(eframe::egui::Shape::line(q, thin));
            p.circle_filled(c + vec2(0.0, s * 0.54), (sw * 0.65).max(1.0), color);
        }
        Icon::Code => {
            let left = vec![
                c + vec2(-s * 0.34, -s * 0.62),
                c + vec2(-s * 0.94, 0.0),
                c + vec2(-s * 0.34, s * 0.62),
            ];
            let right = vec![
                c + vec2(s * 0.34, -s * 0.62),
                c + vec2(s * 0.94, 0.0),
                c + vec2(s * 0.34, s * 0.62),
            ];
            p.add(eframe::egui::Shape::line(left, st));
            p.add(eframe::egui::Shape::line(right, st));
            p.line_segment(
                [c + vec2(s * 0.14, -s * 0.72), c + vec2(-s * 0.14, s * 0.72)],
                thin,
            );
        }
        Icon::Open => {
            let box_pts = vec![
                c + vec2(s * 0.08, -s * 0.76),
                c + vec2(-s * 0.84, -s * 0.76),
                c + vec2(-s * 0.84, s * 0.84),
                c + vec2(s * 0.76, s * 0.84),
                c + vec2(s * 0.76, -s * 0.08),
            ];
            p.add(eframe::egui::Shape::line(box_pts, thin));
            p.line_segment(
                [c + vec2(-s * 0.05, s * 0.05), c + vec2(s * 0.88, -s * 0.88)],
                st,
            );
            let head = vec![
                c + vec2(s * 0.32, -s * 0.88),
                c + vec2(s * 0.88, -s * 0.88),
                c + vec2(s * 0.88, -s * 0.32),
            ];
            p.add(eframe::egui::Shape::line(head, st));
        }
        _ => {}
    }
}
