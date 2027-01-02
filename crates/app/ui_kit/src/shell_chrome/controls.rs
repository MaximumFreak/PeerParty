use egui::{self, Color32, CornerRadius, Rect, Response, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::fx;
use crate::icons::{self, Glyph, Icon};
use crate::theme::{
    self, ACCENT, ACCENT_HI, BAD, CARD, CARD_HI, SIDEBAR, TEXT, TEXT2, TEXT3, VIOLET,
};
use crate::widgets;
use peerparty_input::pad::Style;

/// Compact pill toggle button unified with `widgets.rs` hover/press physics, specular
/// highlights, disabled states, and keyboard/gamepad focus rings.
pub fn pill_button(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    let resp = pill_button_resp(ui, label, active);
    ui.is_enabled() && resp.clicked()
}

/// Like `pill_button`, returning the full `Response` so callers can request focus or attach tooltips.
pub fn pill_button_resp(ui: &mut egui::Ui, label: &str, active: bool) -> Response {
    let enabled = ui.is_enabled();
    let gal = cached_control_galley(ui.ctx(), ui.painter(), label, 1, theme::strong(11.5));
    let (rect, resp) = ui.allocate_exact_size(
        vec2(gal.size().x + 18.0, 26.0),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    if enabled {
        widgets::scroll_focused_into_view(ui, &resp);
    }
    if ui.is_rect_visible(rect) {
        let hot = theme::anim(
            ui.ctx(),
            resp.id.with("h"),
            enabled && (resp.hovered() || widgets::is_focused(&resp)),
        );
        let press = theme::anim(
            ui.ctx(),
            resp.id.with("d"),
            enabled && resp.is_pointer_button_down_on(),
        );
        let p = ui.painter();
        let r = 7.0;
        let fg = if !enabled {
            p.rect_filled(rect, r, CARD_HI);
            p.rect_stroke(rect, r, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
            TEXT3
        } else if active {
            fx::glow(
                p,
                rect,
                r,
                ACCENT.gamma_multiply((0.18 + 0.22 * hot) * (1.0 - 0.35 * press)),
                7.0 + 4.0 * hot,
            );
            let a = theme::mix(
                theme::mix(ACCENT, ACCENT_HI, 0.30 * hot),
                theme::BG,
                0.14 * press,
            );
            let b = theme::mix(
                theme::mix(theme::mix(ACCENT, VIOLET, 0.40), ACCENT_HI, 0.18 * hot),
                theme::BG,
                0.14 * press,
            );
            fx::gradient(p, rect, r, false, &[(0.0, a), (1.0, b)]);
            fx::paint_top_hairline(p, rect, 4.0, (58.0 * (1.0 - 0.45 * press)) as u8);
            Color32::WHITE
        } else {
            let base = theme::mix(CARD_HI, theme::CARD_HOVER, hot);
            p.rect_filled(rect, r, theme::mix(base, CARD, 0.35 * press));
            fx::paint_top_hairline(p, rect, 4.0, (14.0 + 10.0 * hot) as u8);
            p.rect_stroke(
                rect,
                r,
                Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), hot)),
                StrokeKind::Inside,
            );
            theme::mix(TEXT2, TEXT, hot.max(0.65))
        };
        p.galley(
            rect.center() - gal.size() * 0.5 + vec2(0.0, 0.6 * press),
            gal,
            fg,
        );
        if enabled {
            widgets::ring_only(ui, &resp, r);
        }
    }
    resp
}

/// Guarded danger button (e.g. Close Session / Confirm Close All) unified with `widgets.rs`
/// hover/press physics, glow, disabled states, and keyboard/gamepad focus rings.
pub fn danger_button(ui: &mut egui::Ui, label: &str, armed: bool) -> bool {
    let resp = danger_button_resp(ui, label, armed);
    ui.is_enabled() && resp.clicked()
}

/// Like `danger_button`, returning the full `Response` for focus management.
pub fn danger_button_resp(ui: &mut egui::Ui, label: &str, armed: bool) -> Response {
    let enabled = ui.is_enabled();
    let gal = cached_control_galley(ui.ctx(), ui.painter(), label, 2, theme::strong(12.0));
    let (rect, resp) = ui.allocate_exact_size(
        vec2(gal.size().x + 20.0, 28.0),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    if enabled {
        widgets::scroll_focused_into_view(ui, &resp);
    }
    if ui.is_rect_visible(rect) {
        let hot = theme::anim(
            ui.ctx(),
            resp.id.with("h"),
            enabled && (resp.hovered() || widgets::is_focused(&resp)),
        );
        let press = theme::anim(
            ui.ctx(),
            resp.id.with("d"),
            enabled && resp.is_pointer_button_down_on(),
        );
        let p = ui.painter();
        let r = 7.0;
        let fg = if !enabled {
            p.rect_stroke(rect, r, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
            TEXT3
        } else if armed {
            fx::glow(
                p,
                rect,
                r,
                BAD.gamma_multiply((0.24 + 0.24 * hot) * (1.0 - 0.35 * press)),
                8.0 + 4.0 * hot,
            );
            let fill = theme::mix(
                theme::mix(BAD, Color32::WHITE, 0.12 * hot),
                theme::BG,
                0.16 * press,
            );
            p.rect_filled(rect, r, fill);
            fx::paint_top_hairline(p, rect, 4.0, (64.0 * (1.0 - 0.45 * press)) as u8);
            Color32::WHITE
        } else {
            p.rect_filled(
                rect,
                r,
                BAD.gamma_multiply(0.12 + 0.12 * hot + 0.12 * press),
            );
            p.rect_stroke(
                rect,
                r,
                Stroke::new(1.0, BAD.gamma_multiply(0.45 + 0.38 * hot)),
                StrokeKind::Inside,
            );
            theme::mix(BAD, Color32::WHITE, 0.15 * hot)
        };
        p.galley(
            rect.center() - gal.size() * 0.5 + vec2(0.0, 0.6 * press),
            gal,
            fg,
        );
        if enabled {
            widgets::ring_only(ui, &resp, r);
        }
    }
    resp
}

/// Unified 34px bottom hint bar showing keycaps / controller glyphs on the left and a subtle
/// status readout on the right. Returns the number of hints that fit without clipping.
pub fn bottom_hint_bar(
    ui: &mut egui::Ui,
    hints: &[(Option<Glyph>, &str, &str)],
    style: Style,
    right: &str,
) -> usize {
    let r = ui.max_rect();
    let p = ui.painter();
    p.rect_filled(
        r,
        0.0,
        Color32::from_rgba_unmultiplied(SIDEBAR.r(), SIDEBAR.g(), SIDEBAR.b(), 238),
    );
    p.rect_filled(
        Rect::from_min_max(r.left_top(), pos2(r.right(), r.top() + 1.0)),
        0.0,
        theme::line(),
    );

    let y = r.center().y;
    let right_gal = if !right.is_empty() && r.width() >= 540.0 {
        Some(cached_control_galley(
            ui.ctx(),
            p,
            right,
            3,
            theme::font(11.5),
        ))
    } else {
        None
    };
    let right_edge = match &right_gal {
        Some(rg) => r.right() - 18.0 - rg.size().x - 20.0,
        None => r.right() - 18.0,
    };
    let mut x = r.left() + 18.0;
    let mut shown = 0usize;
    for &(glyph, keycap, label) in hints {
        let lg = cached_control_galley(ui.ctx(), p, label, 3, theme::font(11.5));
        let keycap_gal = if glyph.is_none() && !keycap.is_empty() {
            Some(cached_control_galley(
                ui.ctx(),
                p,
                keycap,
                4,
                theme::strong(10.5),
            ))
        } else {
            None
        };
        let key_w = if let Some(g) = glyph {
            icons::glyph_width(g) + 6.0
        } else if let Some(kg) = &keycap_gal {
            kg.size().x + 16.0
        } else {
            0.0
        };
        if x + key_w + lg.size().x > right_edge {
            break;
        }
        if let Some(g) = glyph {
            let w = icons::glyph_width(g);
            icons::glyph(p, pos2(x + w * 0.5, y), g, style);
            x += w + 6.0;
        } else if let Some(kg) = keycap_gal {
            let kr = Rect::from_min_size(pos2(x, y - 9.0), vec2(kg.size().x + 10.0, 18.0));
            p.rect_filled(
                kr.translate(vec2(0.0, 1.0)),
                CornerRadius::same(4),
                Color32::from_black_alpha(70),
            );
            p.rect_filled(kr, CornerRadius::same(4), CARD_HI);
            let khi = Rect::from_min_size(
                kr.min + vec2(3.0, 1.0),
                vec2((kr.width() - 6.0).max(0.0), 1.0),
            );
            p.rect_filled(khi, 0.5, Color32::from_white_alpha(26));
            p.rect_stroke(
                kr,
                CornerRadius::same(4),
                Stroke::new(1.0, theme::line_strong()),
                StrokeKind::Inside,
            );
            p.galley(kr.center() - kg.size() * 0.5, kg, TEXT);
            x = kr.right() + 6.0;
        }
        let lg_size = lg.size();
        p.galley(pos2(x, y - lg_size.y * 0.5), lg, TEXT2);
        x += lg_size.x + 18.0;
        shown += 1;
    }

    if let Some(rg) = right_gal {
        p.galley(
            pos2(r.right() - 18.0 - rg.size().x, y - rg.size().y * 0.5),
            rg,
            TEXT3,
        );
    }
    shown
}

/// Visual specification for a unified floating shell toast/snackbar pill.
pub struct ToastSpec<'a> {
    /// Message text displayed inside the toast pill.
    pub text: &'a str,
    /// Accent color used for the icon, glow, and border.
    pub color: Color32,
    /// Leading icon drawn before `text`.
    pub icon: Icon,
    /// Opacity multiplier in `0.0..=1.0`.
    pub fade: f32,
    /// Whether clicking the trailing close button dismisses the toast.
    pub dismissible: bool,
    /// Font size (in logical points) for `text`.
    pub font_size: f32,
    /// Whether to render `text` in the semibold font weight.
    pub strong_font: bool,
    /// Unique salt for the foreground egui layer hosting the toast.
    pub layer_salt: &'static str,
}

/// Renders the unified glassmorphic floating toast/snackbar pill shared between idle
/// desktop/couch mode and the in-game zoom-out shell.
///
/// Returns `(pill_rect, dismissed_by_click)`.
pub fn draw_toast_pill(
    ctx: &egui::Context,
    area: Rect,
    bottom_offset: f32,
    y_offset: f32,
    spec: ToastSpec<'_>,
) -> (Rect, bool) {
    let fade = spec.fade.clamp(0.0, 1.0);
    let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique(spec.layer_salt));
    let p = ctx.layer_painter(layer);
    let text_col = TEXT.gamma_multiply(fade);
    let font = if spec.strong_font {
        theme::strong(spec.font_size)
    } else {
        theme::font(spec.font_size)
    };
    let max_w = (area.width() - 120.0).max(180.0);
    let gal = p.layout(spec.text.to_string(), font, text_col, max_w);
    let compact = spec.strong_font;
    let radius = if compact { 10.0 } else { 12.0 };
    let pad_w = if spec.dismissible {
        if compact { 68.0 } else { 80.0 }
    } else if compact {
        42.0
    } else {
        54.0
    };
    let pad_h = if compact { 16.0 } else { 22.0 };
    let w = gal.size().x + pad_w;
    let h = gal.size().y + pad_h;
    let rect = Rect::from_center_size(
        pos2(area.center().x, area.bottom() - bottom_offset + y_offset),
        vec2(w, h),
    );
    fx::shadow(
        &p,
        rect,
        radius,
        if compact { 20 } else { 24 },
        if compact { 6 } else { 8 },
        ((if compact { 125.0 } else { 120.0 }) * fade) as u8,
    );
    fx::glow(
        &p,
        rect,
        radius,
        spec.color.gamma_multiply(0.18 * fade),
        if compact { 12.0 } else { 14.0 },
    );
    p.rect_filled(rect, radius, CARD_HI.gamma_multiply(fade));
    fx::paint_top_hairline(
        &p,
        rect,
        radius,
        ((if compact { 28.0 } else { 26.0 }) * fade) as u8,
    );
    p.rect_stroke(
        rect,
        radius,
        Stroke::new(
            1.0,
            spec.color
                .gamma_multiply((if compact { 0.50 } else { 0.45 }) * fade),
        ),
        StrokeKind::Inside,
    );
    let icon_x = rect.left() + if compact { 16.0 } else { 20.0 };
    let icon_sz = if compact { 13.0 } else { 15.0 };
    spec.icon.paint(
        &p,
        pos2(icon_x, rect.center().y),
        icon_sz,
        spec.color.gamma_multiply(fade),
    );
    let text_x = rect.left() + if compact { 30.0 } else { 38.0 };
    p.galley(
        pos2(text_x, rect.center().y - gal.size().y * 0.5),
        gal,
        text_col,
    );
    if !spec.dismissible {
        return (rect, false);
    }
    let hit = egui::Area::new(egui::Id::unique((spec.layer_salt, "close")))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.min)
        .show(ctx, |ui| {
            let r = ui
                .allocate_rect(rect, Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            widgets::ring(ui, &r, radius);
            r
        })
        .inner;
    let xhot = theme::anim(
        ctx,
        hit.id.with("hot"),
        hit.hovered() || widgets::is_focused(&hit),
    );
    let xpress = theme::anim(ctx, hit.id.with("down"), hit.is_pointer_button_down_on());
    let xc = pos2(rect.right() - 20.0, rect.center().y);
    if xhot > 0.01 {
        p.circle_filled(
            xc,
            11.0,
            Color32::from_white_alpha((22.0 * xhot * fade) as u8),
        );
    }
    let x = theme::mix(TEXT2, TEXT, xhot);
    Icon::Close.paint(
        &p,
        xc + vec2(0.0, 0.6 * xpress),
        12.0,
        x.gamma_multiply(fade),
    );
    (rect, hit.clicked())
}

const MAX_CONTROLS_GALLEY_CACHE: usize = 64;

#[derive(Clone)]
struct ControlsGalleyKey {
    text: String,
    font_bucket: u8,
}

trait ControlsKeyRef {
    fn key(&self) -> (&str, u8);
}

impl ControlsKeyRef for ControlsGalleyKey {
    fn key(&self) -> (&str, u8) {
        (&self.text, self.font_bucket)
    }
}

impl ControlsKeyRef for (&str, u8) {
    fn key(&self) -> (&str, u8) {
        *self
    }
}

impl PartialEq for dyn ControlsKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for dyn ControlsKeyRef + '_ {}

impl std::hash::Hash for dyn ControlsKeyRef + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl PartialEq for ControlsGalleyKey {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for ControlsGalleyKey {}

impl std::hash::Hash for ControlsGalleyKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl<'a> std::borrow::Borrow<dyn ControlsKeyRef + 'a> for ControlsGalleyKey {
    fn borrow(&self) -> &(dyn ControlsKeyRef + 'a) {
        self
    }
}

fn cached_control_galley(
    ctx: &egui::Context,
    painter: &egui::Painter,
    text: &str,
    font_bucket: u8,
    font: egui::FontId,
) -> std::sync::Arc<egui::Galley> {
    let cache_id = egui::Id::unique("ui-kit-controls-galley-cache");
    let probe: (&str, u8) = (text, font_bucket);
    crate::galley_cache::cached_map_entry_borrowed(
        ctx,
        cache_id,
        MAX_CONTROLS_GALLEY_CACHE,
        &probe as &dyn ControlsKeyRef,
        || ControlsGalleyKey {
            text: text.to_owned(),
            font_bucket,
        },
        || painter.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_galley_cache_hits_and_invalidates_on_text_and_ppp() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut g_1x = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let g1 = cached_control_galley(ui.ctx(), p, "Close", 2, theme::strong(12.0));
            let g2 = cached_control_galley(ui.ctx(), p, "Close", 2, theme::strong(12.0));
            assert!(std::sync::Arc::ptr_eq(&g1, &g2));

            let g_diff_text = cached_control_galley(ui.ctx(), p, "Cancel", 2, theme::strong(12.0));
            assert!(!std::sync::Arc::ptr_eq(&g1, &g_diff_text));

            let g_diff_bucket = cached_control_galley(ui.ctx(), p, "Close", 3, theme::font(11.5));
            assert!(!std::sync::Arc::ptr_eq(&g1, &g_diff_bucket));
            g_1x = Some(g1);
        })
        .textures_delta
        .clear();

        ctx.set_pixels_per_point(2.0);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let g_2x = cached_control_galley(ui.ctx(), p, "Close", 2, theme::strong(12.0));
            assert!(
                g_1x.as_ref()
                    .is_some_and(|g| !std::sync::Arc::ptr_eq(g, &g_2x))
            );
        })
        .textures_delta
        .clear();
    }
}
