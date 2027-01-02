//! Interface icons: the system's icon font (Segoe Fluent Icons, or Segoe MDL2 Assets on
//! older Windows, which share these code points), or a plain drawn mark without it.
//!
//! Controller buttons in the style of the pad in use (A / Cross / B on Nintendo's
//! layout...), for the window's and the overlay's button hints.

use egui::{Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, Vec2, vec2};

mod vector;

use super::theme;
use peerparty_input::pad::Style;

/// Interface icon glyph mapped to Segoe Fluent / MDL2 code points or vector fallbacks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    /// Library / bookshelf icon.
    Library,
    /// Multiple people / players icon.
    People,
    /// Single person icon.
    Person,
    /// Globe / network icon.
    Globe,
    /// Home icon.
    Home,
    /// Settings gear icon.
    Settings,
    /// Play triangle icon.
    Play,
    /// Search magnifying glass icon.
    Search,
    /// Plus / add icon.
    Add,
    /// Close / dismiss cross icon.
    Close,
    /// Grid view icon.
    Grid,
    /// List view icon.
    List,
    /// Refresh / reload arrow icon.
    Refresh,
    /// Folder icon.
    Folder,
    /// Checkmark icon.
    Check,
    /// Warning triangle icon.
    Warning,
    /// Shield / security icon.
    Shield,
    /// Gamepad controller icon.
    Gamepad,
    /// Microphone icon.
    Mic,
    /// Information circle icon.
    Info,
    /// Padlock icon.
    Lock,
    /// Copy to clipboard icon.
    Copy,
    /// Chain link icon.
    Link,
    /// Back arrow icon.
    Back,
    /// Right-pointing chevron icon.
    ChevronRight,
    /// Hidden / eye-off icon.
    Hidden,
    /// Lightning bolt icon.
    Bolt,
    /// Keyboard icon.
    Keyboard,
    /// Mouse icon.
    Mouse,
    /// Brush / appearance icon.
    Brush,
    /// Sliders / tuning icon.
    Sliders,
    /// Notification bell icon.
    Bell,
    /// Wi-Fi signal icon.
    Wifi,
    /// Paste from clipboard icon.
    Paste,
    /// Leave / exit door icon.
    Leave,
    /// Help question circle icon.
    Help,
    /// Code brackets icon.
    Code,
    /// Open external link icon.
    Open,
}

impl Icon {
    /// Returns the Unicode Private Use Area code point for this icon.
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
            let code = self.code();
            let gal: std::sync::Arc<egui::Galley> = crate::galley_cache::cached_map_entry(
                p.ctx(),
                egui::Id::unique("ui-kit-icon-galleys"),
                128,
                (code, size.to_bits()),
                || {
                    p.layout_no_wrap(
                        code.to_string(),
                        FontId::new(size, theme::icons()),
                        Color32::PLACEHOLDER,
                    )
                },
            );
            let half = gal.size() * 0.5;
            p.galley(egui::pos2(c.x - half.x, c.y - half.y), gal, color);
            return;
        }
        vector::paint_vector(self, p, c, size, color);
    }
}

/// A controller button.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Glyph {
    /// Bottom face button (A / Cross / B on Nintendo).
    South,
    /// Right face button (B / Circle / A on Nintendo).
    East,
    /// Left face button (X / Square / Y on Nintendo).
    West,
    /// Top face button (Y / Triangle / X on Nintendo).
    North,
    /// Left bumper / shoulder button.
    Lb,
    /// Right bumper / shoulder button.
    Rb,
    /// Left trigger.
    Lt,
    /// Right trigger.
    Rt,
    /// View / Create / Minus button.
    Back,
    /// Menu / Options / Plus button.
    Start,
    /// Directional pad.
    Dpad,
    /// Left analog stick.
    LStick,
    /// Right analog stick.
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
    match g {
        Glyph::Lb | Glyph::Rb | Glyph::Lt | Glyph::Rt | Glyph::Back | Glyph::Start => {
            glyph_shoulder_or_system(p, c, g, style, a);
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
        _ => glyph_face(p, c, g, style, a),
    }
}

fn glyph_pill_box(p: &Painter, c: Pos2, w: f32, fill: Color32, a: f32) {
    let mul = |col: Color32| col.gamma_multiply(a);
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
        egui::StrokeKind::Inside,
    );
}

fn glyph_shoulder_or_system(p: &Painter, c: Pos2, g: Glyph, style: Style, a: f32) {
    let mul = |col: Color32| col.gamma_multiply(a);
    let pill = |label: &str, w: f32| {
        glyph_pill_box(p, c, w, Color32::from_rgb(56, 62, 78), a);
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
        Glyph::Back => match style {
            Style::Xbox => {
                let fill = Color32::from_rgb(56, 62, 78);
                glyph_pill_box(p, c, 28.0, fill, a);
                // Overlapping double-window View icon (Xbox / Steam Deck).
                let st = Stroke::new(1.25, mul(theme::TEXT));
                let back = Rect::from_center_size(c + vec2(-1.8, -1.3), vec2(6.5, 5.2));
                let front = Rect::from_center_size(c + vec2(1.8, 1.5), vec2(6.5, 5.2));
                p.rect_stroke(back, 1.0, st, egui::StrokeKind::Middle);
                p.rect_filled(front, 1.0, mul(fill));
                p.rect_stroke(front, 1.0, st, egui::StrokeKind::Middle);
            }
            Style::PlayStation => {
                // DualSense Create pill: 3-ray sunburst icon on dark-slate capsule.
                glyph_pill_box(p, c, 28.0, Color32::from_rgb(44, 48, 60), a);
                let st = Stroke::new(1.35, mul(theme::TEXT));
                let base = c + vec2(0.0, 2.8);
                p.line_segment([base + vec2(-4.4, -1.0), base + vec2(-5.8, -4.4)], st);
                p.line_segment([base + vec2(0.0, -1.8), base + vec2(0.0, -5.8)], st);
                p.line_segment([base + vec2(4.4, -1.0), base + vec2(5.8, -4.4)], st);
            }
            Style::Nintendo => {
                // Switch Minus (−) geometric vector pill.
                glyph_pill_box(p, c, 28.0, Color32::from_rgb(56, 62, 78), a);
                p.line_segment(
                    [c + vec2(-4.5, 0.0), c + vec2(4.5, 0.0)],
                    Stroke::new(1.8, mul(theme::TEXT)),
                );
            }
        },
        Glyph::Start => match style {
            Style::Xbox => {
                glyph_pill_box(p, c, 28.0, Color32::from_rgb(56, 62, 78), a);
                // Triple-bar Menu icon (Xbox / Steam Deck).
                let st = Stroke::new(1.35, mul(theme::TEXT));
                for dy in [-3.0f32, 0.0, 3.0] {
                    p.line_segment([c + vec2(-4.5, dy), c + vec2(4.5, dy)], st);
                }
            }
            Style::PlayStation => {
                // DualSense Options pill: crisp triple-bar icon on dark-slate capsule.
                glyph_pill_box(p, c, 28.0, Color32::from_rgb(44, 48, 60), a);
                let st = Stroke::new(1.35, mul(theme::TEXT));
                for dy in [-3.0f32, 0.0, 3.0] {
                    p.line_segment([c + vec2(-4.2, dy), c + vec2(4.2, dy)], st);
                }
            }
            Style::Nintendo => {
                // Switch Plus (+) geometric vector pill.
                glyph_pill_box(p, c, 28.0, Color32::from_rgb(56, 62, 78), a);
                let st = Stroke::new(1.8, mul(theme::TEXT));
                p.line_segment([c + vec2(-4.5, 0.0), c + vec2(4.5, 0.0)], st);
                p.line_segment([c + vec2(0.0, -4.5), c + vec2(0.0, 4.5)], st);
            }
        },
        _ => {}
    }
}

fn glyph_face(p: &Painter, c: Pos2, g: Glyph, style: Style, a: f32) {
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
    match style {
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
                        egui::StrokeKind::Middle,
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
                    p.add(egui::Shape::line(pts, Stroke::new(1.6, col)));
                }
            }
        }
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
    use egui::{self, epaint::Shape};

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
