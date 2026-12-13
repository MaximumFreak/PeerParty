//! Interface icons: the system's icon font (Segoe Fluent Icons, or Segoe MDL2 Assets on
//! older Windows, which share these code points), or a plain drawn mark without it.
//!
//! Controller buttons in the style of the pad in use (A / Cross / B on Nintendo's
//! layout...), for the window's and the overlay's button hints.

use eframe::egui::{
    Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, Vec2, vec2,
};

use super::theme;
use peerparty_launcher_input::pad::Style;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Library,
    People,
    Person,
    Globe,
    Home,
    Settings,
    Play,
    Search,
    Add,
    Close,
    Grid,
    List,
    Refresh,
    Folder,
    Check,
    Warning,
    Shield,
    Gamepad,
    Mic,
    Info,
    Lock,
    Copy,
    Link,
    Back,
    ChevronRight,
    Hidden,
    Bolt,
    Keyboard,
    Mouse,
    Brush,
    Sliders,
    Bell,
    Wifi,
    Paste,
    Leave,
    Help,
    Code,
    Open,
}

impl Icon {
    pub fn code(self) -> char {
        let c = match self {
            Icon::Library => 0xE8F1,
            Icon::People => 0xE716,
            Icon::Person => 0xE77B,
            Icon::Globe => 0xE774,
            Icon::Home => 0xE80F,
            Icon::Settings => 0xE713,
            Icon::Play => 0xE768,
            Icon::Search => 0xE721,
            Icon::Add => 0xE710,
            Icon::Close => 0xE711,
            Icon::Grid => 0xE8A9,
            Icon::List => 0xE8FD,
            Icon::Refresh => 0xE72C,
            Icon::Folder => 0xE8B7,
            Icon::Check => 0xE73E,
            Icon::Warning => 0xE7BA,
            Icon::Shield => 0xEA18,
            Icon::Gamepad => 0xE7FC,
            Icon::Mic => 0xE720,
            Icon::Info => 0xE946,
            Icon::Lock => 0xE72E,
            Icon::Copy => 0xE8C8,
            Icon::Link => 0xE71B,
            Icon::Back => 0xE72B,
            Icon::ChevronRight => 0xE76C,
            Icon::Hidden => 0xED1A,
            Icon::Bolt => 0xE945,
            Icon::Keyboard => 0xE765,
            Icon::Mouse => 0xE962,
            Icon::Brush => 0xE771,
            Icon::Sliders => 0xE9E9,
            Icon::Bell => 0xEA8F,
            Icon::Wifi => 0xE701,
            Icon::Paste => 0xE77F,
            Icon::Leave => 0xE89B,
            Icon::Help => 0xE897,
            Icon::Code => 0xE943,
            Icon::Open => 0xE8A7,
        };
        char::from_u32(c).unwrap_or('?')
    }

    /// Draws the icon centred on `c`, `size` points tall.
    pub fn paint(self, p: &Painter, c: Pos2, size: f32, color: Color32) {
        if theme::have_icon_font() {
            p.text(
                c,
                Align2::CENTER_CENTER,
                self.code(),
                FontId::new(size, theme::icons()),
                color,
            );
            return;
        }
        // Crisp geometric vector glyphs for Linux / SteamOS (where Segoe Fluent Icons isn't
        // present): every icon renders as a recognizable, pixel-balanced mark.
        let s = size * 0.42;
        let sw = (size / 10.5).clamp(1.25, 2.2);
        let st = Stroke::new(sw, color);
        let thin = Stroke::new((sw * 0.85).max(1.1), color);
        match self {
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
                let cap =
                    Rect::from_center_size(c + vec2(0.0, -s * 0.26), vec2(s * 0.72, s * 1.05));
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
                let left =
                    Rect::from_center_size(c + vec2(-s * 0.42, 0.0), vec2(s * 0.95, s * 0.64));
                let right =
                    Rect::from_center_size(c + vec2(s * 0.42, 0.0), vec2(s * 0.95, s * 0.64));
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
                let board =
                    Rect::from_center_size(c + vec2(0.0, s * 0.14), vec2(s * 1.38, s * 1.56));
                p.rect_stroke(board, 2.0, thin, eframe::egui::StrokeKind::Middle);
                let clip =
                    Rect::from_center_size(c + vec2(0.0, -s * 0.68), vec2(s * 0.72, s * 0.38));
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
        }
    }
}

/// A controller button.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Glyph {
    South,
    East,
    West,
    North,
    Lb,
    Rb,
    Lt,
    Rt,
    Back,
    Start,
    Dpad,
    LStick,
    RStick,
}

/// Visual width (in points) of `g` when drawn by [`glyph`].
pub fn glyph_width(g: Glyph) -> f32 {
    match g {
        Glyph::Lb | Glyph::Rb | Glyph::Lt | Glyph::Rt => 26.0,
        Glyph::Back | Glyph::Start => 28.0,
        Glyph::LStick | Glyph::RStick => 20.0,
        Glyph::South | Glyph::East | Glyph::West | Glyph::North | Glyph::Dpad => 18.0,
    }
}

/// A controller button in the style of the pad in use, centred on `c`.
pub fn glyph(p: &Painter, c: Pos2, g: Glyph, style: Style) {
    glyph_alpha(p, c, g, style, 1.0);
}

/// Like [`glyph`], fading every layer uniformly by `alpha` (`0.0..=1.0`) for smooth
/// animated pills and transitions.
pub fn glyph_alpha(p: &Painter, c: Pos2, g: Glyph, style: Style, alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.01 {
        return;
    }
    let mul = |col: Color32| col.gamma_multiply(a);
    let r = 9.0;
    let face = |label: &str, fill: Color32| {
        p.circle_filled(c + vec2(0.0, 0.8), r, mul(Color32::from_black_alpha(70)));
        p.circle_filled(c, r, mul(fill));
        p.circle_filled(
            c + vec2(0.0, -r * 0.42),
            r * 0.46,
            mul(Color32::from_white_alpha(24)),
        );
        p.circle_stroke(c, r, Stroke::new(1.0, mul(Color32::from_white_alpha(68))));
        p.text(
            c,
            Align2::CENTER_CENTER,
            label,
            theme::strong(11.0),
            mul(Color32::WHITE),
        );
    };
    let pill_box = |w: f32, fill: Color32| {
        let rect = Rect::from_center_size(c, Vec2::new(w, 16.0));
        p.rect_filled(
            rect.translate(vec2(0.0, 0.8)),
            CornerRadius::same(5),
            mul(Color32::from_black_alpha(65)),
        );
        p.rect_filled(rect, CornerRadius::same(5), mul(fill));
        let top_hi = Rect::from_min_size(
            rect.min + vec2(3.0, 1.0),
            vec2((rect.width() - 6.0).max(0.0), 1.0),
        );
        p.rect_filled(top_hi, 0.5, mul(Color32::from_white_alpha(36)));
        p.rect_stroke(
            rect,
            CornerRadius::same(5),
            Stroke::new(1.0, mul(Color32::from_white_alpha(38))),
            eframe::egui::StrokeKind::Inside,
        );
    };
    let pill = |label: &str, w: f32| {
        pill_box(w, Color32::from_rgb(56, 62, 78));
        p.text(
            c,
            Align2::CENTER_CENTER,
            label,
            theme::strong(9.5),
            mul(theme::TEXT),
        );
    };
    match g {
        Glyph::Lb | Glyph::Rb => {
            let label = match (g, style) {
                (Glyph::Lb, Style::PlayStation) => "L1",
                (Glyph::Rb, Style::PlayStation) => "R1",
                (Glyph::Lb, Style::Nintendo) => "L",
                (Glyph::Rb, Style::Nintendo) => "R",
                (Glyph::Lb, _) => "LB",
                _ => "RB",
            };
            pill(label, 26.0);
        }
        Glyph::Lt | Glyph::Rt => {
            let label = match (g, style) {
                (Glyph::Lt, Style::PlayStation) => "L2",
                (Glyph::Rt, Style::PlayStation) => "R2",
                (Glyph::Lt, Style::Nintendo) => "ZL",
                (Glyph::Rt, Style::Nintendo) => "ZR",
                (Glyph::Lt, _) => "LT",
                _ => "RT",
            };
            pill(label, 26.0);
        }
        Glyph::Back => {
            match style {
                Style::Xbox => {
                    let fill = Color32::from_rgb(56, 62, 78);
                    pill_box(28.0, fill);
                    // Overlapping double-window View icon (Xbox / Steam Deck).
                    let st = Stroke::new(1.25, mul(theme::TEXT));
                    let back = Rect::from_center_size(c + vec2(-1.8, -1.3), vec2(6.5, 5.2));
                    let front = Rect::from_center_size(c + vec2(1.8, 1.5), vec2(6.5, 5.2));
                    p.rect_stroke(back, 1.0, st, eframe::egui::StrokeKind::Middle);
                    p.rect_filled(front, 1.0, mul(fill));
                    p.rect_stroke(front, 1.0, st, eframe::egui::StrokeKind::Middle);
                }
                Style::PlayStation => {
                    // DualSense Create pill: 3-ray sunburst icon on dark-slate capsule.
                    pill_box(28.0, Color32::from_rgb(44, 48, 60));
                    let st = Stroke::new(1.35, mul(theme::TEXT));
                    let base = c + vec2(0.0, 2.8);
                    p.line_segment([base + vec2(-4.4, -1.0), base + vec2(-5.8, -4.4)], st);
                    p.line_segment([base + vec2(0.0, -1.8), base + vec2(0.0, -5.8)], st);
                    p.line_segment([base + vec2(4.4, -1.0), base + vec2(5.8, -4.4)], st);
                }
                Style::Nintendo => {
                    // Switch Minus (−) geometric vector pill.
                    pill_box(28.0, Color32::from_rgb(56, 62, 78));
                    p.line_segment(
                        [c + vec2(-4.5, 0.0), c + vec2(4.5, 0.0)],
                        Stroke::new(1.8, mul(theme::TEXT)),
                    );
                }
            }
        }
        Glyph::Start => {
            match style {
                Style::Xbox => {
                    pill_box(28.0, Color32::from_rgb(56, 62, 78));
                    // Triple-bar Menu icon (Xbox / Steam Deck).
                    let st = Stroke::new(1.35, mul(theme::TEXT));
                    for dy in [-3.0f32, 0.0, 3.0] {
                        p.line_segment([c + vec2(-4.5, dy), c + vec2(4.5, dy)], st);
                    }
                }
                Style::PlayStation => {
                    // DualSense Options pill: crisp triple-bar icon on dark-slate capsule.
                    pill_box(28.0, Color32::from_rgb(44, 48, 60));
                    let st = Stroke::new(1.35, mul(theme::TEXT));
                    for dy in [-3.0f32, 0.0, 3.0] {
                        p.line_segment([c + vec2(-4.2, dy), c + vec2(4.2, dy)], st);
                    }
                }
                Style::Nintendo => {
                    // Switch Plus (+) geometric vector pill.
                    pill_box(28.0, Color32::from_rgb(56, 62, 78));
                    let st = Stroke::new(1.8, mul(theme::TEXT));
                    p.line_segment([c + vec2(-4.5, 0.0), c + vec2(4.5, 0.0)], st);
                    p.line_segment([c + vec2(0.0, -4.5), c + vec2(0.0, 4.5)], st);
                }
            }
        }
        Glyph::Dpad => {
            let col = mul(Color32::from_rgb(180, 188, 206));
            let sh = mul(Color32::from_black_alpha(65));
            p.rect_filled(
                Rect::from_center_size(c + vec2(0.0, 0.8), Vec2::new(14.0, 5.0)),
                CornerRadius::same(1),
                sh,
            );
            p.rect_filled(
                Rect::from_center_size(c + vec2(0.0, 0.8), Vec2::new(5.0, 14.0)),
                CornerRadius::same(1),
                sh,
            );
            p.rect_filled(
                Rect::from_center_size(c, Vec2::new(14.0, 5.0)),
                CornerRadius::same(1),
                col,
            );
            p.rect_filled(
                Rect::from_center_size(c, Vec2::new(5.0, 14.0)),
                CornerRadius::same(1),
                col,
            );
            p.circle_filled(c, 1.6, mul(Color32::from_rgb(36, 40, 50)));
        }
        Glyph::LStick | Glyph::RStick => {
            let label = match (style, g) {
                (Style::Nintendo, Glyph::LStick) => "L",
                (Style::Nintendo, _) => "R",
                (_, Glyph::LStick) => "LS",
                _ => "RS",
            };
            p.circle_filled(c + vec2(0.0, 0.8), 9.5, mul(Color32::from_black_alpha(65)));
            p.circle_filled(c, 9.5, mul(Color32::from_rgb(56, 62, 78)));
            p.circle_stroke(
                c,
                9.5,
                Stroke::new(1.2, mul(Color32::from_rgb(142, 152, 178))),
            );
            p.text(
                c,
                Align2::CENTER_CENTER,
                label,
                theme::strong(9.5),
                mul(theme::TEXT),
            );
        }
        _ => match style {
            Style::Xbox => match g {
                Glyph::South => face("A", Color32::from_rgb(56, 160, 72)),
                Glyph::East => face("B", Color32::from_rgb(200, 60, 60)),
                Glyph::West => face("X", Color32::from_rgb(50, 110, 210)),
                _ => face("Y", Color32::from_rgb(210, 160, 40)),
            },
            Style::Nintendo => {
                let grey = Color32::from_rgb(90, 96, 110);
                match g {
                    Glyph::South => face("B", grey),
                    Glyph::East => face("A", grey),
                    Glyph::West => face("Y", grey),
                    _ => face("X", grey),
                }
            }
            Style::PlayStation => {
                p.circle_filled(c + vec2(0.0, 0.8), r, mul(Color32::from_black_alpha(70)));
                p.circle_filled(c, r, mul(Color32::from_rgb(40, 44, 54)));
                p.circle_filled(
                    c + vec2(0.0, -r * 0.42),
                    r * 0.46,
                    mul(Color32::from_white_alpha(18)),
                );
                p.circle_stroke(c, r, Stroke::new(1.0, mul(Color32::from_white_alpha(56))));
                let s = 4.0;
                match g {
                    Glyph::South => {
                        let col = mul(Color32::from_rgb(120, 160, 230));
                        p.line_segment(
                            [c + Vec2::new(-s, -s), c + Vec2::new(s, s)],
                            Stroke::new(1.6, col),
                        );
                        p.line_segment(
                            [c + Vec2::new(-s, s), c + Vec2::new(s, -s)],
                            Stroke::new(1.6, col),
                        );
                    }
                    Glyph::East => {
                        p.circle_stroke(
                            c,
                            s,
                            Stroke::new(1.6, mul(Color32::from_rgb(230, 100, 110))),
                        );
                    }
                    Glyph::West => {
                        p.rect_stroke(
                            Rect::from_center_size(c, Vec2::splat(s * 2.0)),
                            0.0,
                            Stroke::new(1.6, mul(Color32::from_rgb(220, 130, 200))),
                            eframe::egui::StrokeKind::Middle,
                        );
                    }
                    _ => {
                        let col = mul(Color32::from_rgb(80, 200, 170));
                        let pts = vec![
                            c + vec2(0.0, -s),
                            c + vec2(s, s * 0.8),
                            c + vec2(-s, s * 0.8),
                            c + vec2(0.0, -s),
                        ];
                        p.add(eframe::egui::Shape::line(pts, Stroke::new(1.6, col)));
                    }
                }
            }
        },
    }
}

/// A row of button hints ("A Play", "B Back"), starting at `at` (its left middle).
/// Returns where it ended.
pub fn hints(p: &Painter, at: Pos2, items: &[(Glyph, &str)], style: Style, color: Color32) -> f32 {
    let mut x = at.x;
    for (g, label) in items {
        let w = glyph_width(*g) * 0.5;
        glyph(p, Pos2::new(x + w, at.y), *g, style);
        let t = p.text(
            Pos2::new(x + w * 2.0 + 7.0, at.y),
            Align2::LEFT_CENTER,
            *label,
            theme::font(13.0),
            color,
        );
        x = t.right() + 18.0;
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, epaint::Shape};

    fn assert_shape_alpha_zero(shape: &Shape, ctx: &str) {
        match shape {
            Shape::Noop => {}
            Shape::Vec(v) => {
                for s in v {
                    assert_shape_alpha_zero(s, ctx);
                }
            }
            Shape::Circle(c) => {
                assert_eq!(c.fill.a(), 0, "{ctx}: circle fill alpha non-zero");
                assert_eq!(c.stroke.color.a(), 0, "{ctx}: circle stroke alpha non-zero");
            }
            Shape::Rect(r) => {
                assert_eq!(r.fill.a(), 0, "{ctx}: rect fill alpha non-zero");
                assert_eq!(r.stroke.color.a(), 0, "{ctx}: rect stroke alpha non-zero");
            }
            Shape::LineSegment { stroke, .. } => {
                assert_eq!(
                    stroke.color.a(),
                    0,
                    "{ctx}: line segment stroke alpha non-zero"
                );
            }
            Shape::Path(p) => {
                assert_eq!(p.fill.a(), 0, "{ctx}: path fill alpha non-zero");
                if let egui::epaint::ColorMode::Solid(c) = p.stroke.color {
                    assert_eq!(c.a(), 0, "{ctx}: path stroke alpha non-zero");
                }
            }
            Shape::Text(t) => {
                assert_eq!(
                    t.override_text_color.map_or(0, |c| c.a()),
                    0,
                    "{ctx}: text override alpha non-zero"
                );
                for row in &t.galley.rows {
                    for g in &row.glyphs {
                        assert!(!g.uv_rect.size.x.is_nan());
                    }
                }
                for sec in &t.galley.job.sections {
                    assert_eq!(
                        sec.format.color.a(),
                        0,
                        "{ctx}: text section color alpha non-zero"
                    );
                }
            }
            _ => {}
        }
    }

    #[test]
    fn glyph_alpha_zero_fades_every_glyph_and_style_uniformly() {
        let styles = [Style::Xbox, Style::PlayStation, Style::Nintendo];
        let glyphs = [
            Glyph::South,
            Glyph::East,
            Glyph::West,
            Glyph::North,
            Glyph::Lb,
            Glyph::Rb,
            Glyph::Lt,
            Glyph::Rt,
            Glyph::Back,
            Glyph::Start,
            Glyph::Dpad,
            Glyph::LStick,
            Glyph::RStick,
        ];
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(200.0, 200.0))),
            ..Default::default()
        };
        for style in styles {
            for g in glyphs {
                let mut out = ctx.run_ui(raw.clone(), |ui| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ui, |ui| {
                            glyph_alpha(ui.painter(), Pos2::new(64.0, 64.0), g, style, 0.0);
                        });
                });
                out.textures_delta.clear();
                let label = format!("{style:?}/{g:?}");
                for clipped in &out.shapes {
                    assert_shape_alpha_zero(&clipped.shape, &label);
                }
            }
        }
    }
}
