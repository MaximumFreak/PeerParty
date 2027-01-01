use egui::{
    self, Color32, CornerRadius, Margin, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2,
    pos2, vec2,
};

use super::super::fx;
use super::super::icons::Icon;
use super::super::theme::{self, ACCENT, ACCENT_HI, CARD, CARD_HI, TEXT, TEXT2, TEXT3};
use super::ring;

/// A card: a raised surface holding a group of settings or a section.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    card_with(ui, None, add)
}

/// A card lit by `light` from near its top left (a section's own colour).
pub fn card_with<R>(ui: &mut Ui, light: Option<Color32>, add: impl FnOnce(&mut Ui) -> R) -> R {
    let bg = ui.painter().add(egui::Shape::Noop);
    let out = egui::Frame::new()
        .corner_radius(CornerRadius::same(theme::R_LG))
        .inner_margin(Margin::same(18))
        .show(ui, add);
    let rect = out.response.rect;
    let r = theme::R_LG as f32;
    let mut shapes = Vec::with_capacity(if light.is_some() { 6 } else { 5 });
    shapes.push(
        egui::Shadow {
            offset: [0, 6],
            blur: 22,
            spread: 0,
            color: Color32::from_black_alpha(70),
        }
        .as_shape(rect, r)
        .into(),
    );
    shapes.push(egui::Shape::rect_filled(rect, r, CARD));
    if let Some(c) = light {
        let at = pos2(rect.left() + rect.width() * 0.18, rect.top() + 2.0);
        shapes.push(fx::spotlight_shape(
            rect,
            r,
            at,
            rect.width().max(rect.height()) * 0.75,
            c.gamma_multiply(0.14),
        ));
    }
    shapes.push(fx::gradient_shape(
        rect,
        r,
        true,
        &[
            (0.0, Color32::from_white_alpha(14)),
            (0.28, Color32::TRANSPARENT),
        ],
    ));
    let top_hi = Rect::from_min_size(
        rect.min + vec2(r, 1.0),
        vec2((rect.width() - 2.0 * r).max(0.0), 1.0),
    );
    shapes.push(egui::Shape::rect_filled(
        top_hi,
        0.5,
        Color32::from_white_alpha(22),
    ));
    shapes.push(egui::Shape::rect_stroke(
        rect,
        r,
        Stroke::new(1.0, theme::line()),
        StrokeKind::Inside,
    ));
    ui.painter().set(bg, egui::Shape::Vec(shapes));
    out.inner
}

/// A row with trailing controls on the right and truncating/wrapping content on the left.
/// Trailing controls are allocated first via `right_to_left` so long labels or paths on
/// the left never clip or push buttons off-screen.
pub fn action_row<R>(
    ui: &mut Ui,
    right: impl FnOnce(&mut Ui) -> R,
    left: impl FnOnce(&mut Ui),
) -> R {
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let out = right(ui);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_max_width(ui.available_width().max(0.0));
                left(ui);
            });
            out
        })
        .inner
    })
    .inner
}

/// A setting: its name and what it does on the left, its control on the right.
pub fn setting<R>(ui: &mut Ui, title: &str, detail: &str, control: impl FnOnce(&mut Ui) -> R) -> R {
    ui.horizontal(|ui| {
        let ctl_w = 260.0f32.min(ui.available_width() * 0.45);
        let text_w = (ui.available_width() - ctl_w - 16.0).max(120.0);
        ui.vertical(|ui| {
            ui.set_width(text_w);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(title)
                        .font(theme::strong(14.5))
                        .color(TEXT),
                )
                .wrap(),
            );
            if !detail.is_empty() {
                ui.add_space(-4.0);
                ui.add(
                    egui::Label::new(egui::RichText::new(detail).size(12.5).color(TEXT2)).wrap(),
                );
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.push_id(("setting", title), |ui| control(ui)).inner
        })
        .inner
    })
    .inner
}

/// A child ui reaching `pad` past the content column on the left and right (into the
/// page's margin), for a scroll area whose cards' shadows and glows would otherwise be
/// cut off at its edge. What's in it adds the same room back to line up.
pub fn bleed<R>(ui: &mut Ui, pad: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let col = ui.available_rect_before_wrap();
    let rect = Rect::from_min_max(
        pos2(col.left() - pad, col.top()),
        pos2(col.right() + pad, col.bottom()),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), add)
        .inner
}

/// A hairline between settings in a card.
pub fn divider(ui: &mut Ui) {
    ui.add_space(4.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, theme::line());
    ui.add_space(4.0);
}

/// A card's title row: an icon in a lit tile, a title, a line under it.
pub fn card_title(ui: &mut Ui, icon: Icon, color: Color32, title: &str, sub: &str) {
    ui.horizontal(|ui| {
        let (tile, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
        let p = ui.painter();
        fx::glow(p, tile, 11.0, color.gamma_multiply(0.22), 12.0);
        fx::gradient(
            p,
            tile,
            11.0,
            true,
            &[
                (0.0, color.gamma_multiply(0.42)),
                (1.0, color.gamma_multiply(0.18)),
            ],
        );
        let hi = Rect::from_min_size(
            tile.min + vec2(10.0, 1.0),
            vec2((tile.width() - 20.0).max(0.0), 1.0),
        );
        p.rect_filled(hi, 0.5, Color32::from_white_alpha(44));
        p.rect_stroke(
            tile,
            11.0,
            Stroke::new(1.0, color.gamma_multiply(0.5)),
            StrokeKind::Inside,
        );
        icon.paint(p, tile.center(), 18.0, Color32::WHITE);
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.add_space(1.0);
            ui.label(
                egui::RichText::new(title)
                    .font(theme::strong(17.0))
                    .color(TEXT),
            );
            if !sub.is_empty() {
                ui.add_space(-6.0);
                ui.add(egui::Label::new(egui::RichText::new(sub).size(12.5).color(TEXT2)).wrap());
            }
        });
    });
    ui.add_space(6.0);
}

/// A small label above a group ("ONLINE SERVICES").
pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(
        egui::RichText::new(title.to_uppercase())
            .font(theme::strong(11.5))
            .color(TEXT3),
    );
    ui.add_space(2.0);
}

/// A page's title and what it's for.
pub fn page_title(ui: &mut Ui, title: &str, sub: &str) {
    ui.label(
        egui::RichText::new(title)
            .font(theme::strong(28.0))
            .color(TEXT),
    );
    if !sub.is_empty() {
        ui.add_space(-4.0);
        ui.add(egui::Label::new(egui::RichText::new(sub).size(14.0).color(TEXT2)).wrap());
    }
    ui.add_space(14.0);
}

const MAX_LAYOUT_GALLEY_CACHE: usize = 128;

#[derive(Clone, PartialEq, Eq, Hash)]
struct LayoutGalleyKey {
    text_hash: u64,
    text_len: usize,
    font_family: egui::FontFamily,
    size_bits: u32,
    max_w_bits: Option<u32>,
    ppp_bits: u32,
    lang: &'static str,
    font_gen: u64,
}

fn hash_str(s: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}

fn cached_layout_galley(
    p: &egui::Painter,
    text: &str,
    font: egui::FontId,
    max_w: Option<f32>,
) -> std::sync::Arc<egui::Galley> {
    use std::collections::HashMap;
    let key = LayoutGalleyKey {
        text_hash: hash_str(text),
        text_len: text.len(),
        font_family: font.family.clone(),
        size_bits: font.size.to_bits(),
        max_w_bits: max_w.map(f32::to_bits),
        ppp_bits: p.ctx().pixels_per_point().to_bits(),
        lang: peerparty_rt::i18n::code(),
        font_gen: theme::font_gen(),
    };
    let cache_id = egui::Id::unique("ui-kit-layout-galleys");
    if let Some(gal) = p.ctx().data_mut(|d| {
        let map = d
            .get_temp_mut_or_insert_with::<HashMap<LayoutGalleyKey, std::sync::Arc<egui::Galley>>>(
                cache_id,
                HashMap::new,
            );
        map.get(&key).cloned()
    }) {
        return gal;
    }
    let gal = if let Some(w) = max_w {
        let mut job =
            egui::text::LayoutJob::simple_singleline(text.to_string(), font, Color32::PLACEHOLDER);
        job.wrap = egui::text::TextWrapping::truncate_at_width(w);
        p.layout_job(job)
    } else {
        p.layout_no_wrap(text.to_string(), font, Color32::PLACEHOLDER)
    };
    let cached = std::sync::Arc::clone(&gal);
    p.ctx().data_mut(|d| {
        let map = d
            .get_temp_mut_or_insert_with::<HashMap<LayoutGalleyKey, std::sync::Arc<egui::Galley>>>(
                cache_id,
                HashMap::new,
            );
        if map.len() >= MAX_LAYOUT_GALLEY_CACHE {
            map.clear();
        }
        map.insert(key, cached);
    });
    gal
}

/// A filter pill with an optional count.
pub fn chip(ui: &mut Ui, label: &str, count: Option<usize>, selected: bool) -> Response {
    let enabled = ui.is_enabled();
    let g = cached_layout_galley(ui.painter(), label, theme::strong(13.0), None);
    let cg = count.map(|n| {
        let text = n.to_string();
        cached_layout_galley(ui.painter(), &text, theme::font(12.0), None)
    });
    let w = g.size().x + 26.0 + cg.as_ref().map_or(0.0, |c| c.size().x + 8.0);
    let id = ui.make_persistent_id(("chip", label));
    let (rect, _) = ui.allocate_exact_size(vec2(w, 30.0), Sense::hover());
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let resp = ui.interact(rect, id, sense);
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    let t = theme::anim(ui.ctx(), resp.id.with("sel"), selected);
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("hot"),
        enabled && (resp.hovered() || super::is_focused(&resp)),
    );
    let press = theme::anim(
        ui.ctx(),
        resp.id.with("down"),
        enabled && resp.is_pointer_button_down_on(),
    );
    let p = ui.painter();
    let r = rect.height() / 2.0;
    if t > 0.01 {
        if enabled {
            fx::glow(
                p,
                rect,
                r,
                ACCENT.gamma_multiply(0.22 * t * (1.0 - 0.35 * press)),
                9.0,
            );
            fx::gradient(
                p,
                rect,
                r,
                true,
                &[
                    (0.0, theme::mix(CARD_HI, ACCENT, 0.5).gamma_multiply(t)),
                    (1.0, theme::mix(CARD_HI, ACCENT, 0.3).gamma_multiply(t)),
                ],
            );
            let hi = Rect::from_min_size(
                rect.min + vec2(r * 0.85, 1.0),
                vec2((rect.width() - r * 1.7).max(0.0), 1.0),
            );
            p.rect_filled(
                hi,
                0.5,
                Color32::from_white_alpha((38.0 * t * (1.0 - 0.4 * press)) as u8),
            );
            p.rect_stroke(
                rect,
                r,
                Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.5 * t)),
                StrokeKind::Inside,
            );
        } else {
            p.rect_filled(rect, r, CARD_HI);
            p.rect_stroke(rect, r, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
        }
    } else {
        let base = theme::mix(CARD, CARD_HI, hot);
        p.rect_filled(rect, r, theme::mix(base, CARD, 0.4 * press));
        if enabled && hot > 0.01 {
            let hi = Rect::from_min_size(
                rect.min + vec2(r * 0.85, 1.0),
                vec2((rect.width() - r * 1.7).max(0.0), 1.0),
            );
            p.rect_filled(hi, 0.5, Color32::from_white_alpha((18.0 * hot) as u8));
        }
        p.rect_stroke(
            rect,
            r,
            Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), hot)),
            StrokeKind::Inside,
        );
    }
    let y_off = 0.6 * press;
    let x = rect.left() + 13.0;
    let gw = g.size().x;
    let fg = if enabled {
        theme::mix(TEXT2, Color32::WHITE, t.max(0.55 * hot))
    } else {
        TEXT3
    };
    p.galley(pos2(x, rect.center().y - g.size().y / 2.0 + y_off), g, fg);
    if let Some(c) = cg {
        p.galley(
            pos2(x + gw + 8.0, rect.center().y - c.size().y / 2.0 + y_off),
            c,
            if enabled {
                theme::mix(TEXT3, TEXT2, t.max(0.4 * hot))
            } else {
                TEXT3
            },
        );
    }
    ring(ui, &resp, r);
    resp
}

/// A small coloured label ("Steam", "Running").
pub fn badge(p: &egui::Painter, at: Pos2, text: &str, color: Color32, solid: bool) -> Rect {
    badge_capped(p, at, text, color, solid, f32::INFINITY)
}

/// Like `badge`, truncating the label cleanly if it would exceed `max_w` points.
pub fn badge_capped(
    p: &egui::Painter,
    at: Pos2,
    text: &str,
    color: Color32,
    solid: bool,
    max_w: f32,
) -> Rect {
    let g = cached_layout_galley(
        p,
        text,
        theme::strong(11.0),
        max_w.is_finite().then(|| (max_w - 14.0).max(20.0)),
    );
    let r = Rect::from_min_size(at, vec2((g.size().x + 14.0).min(max_w), 20.0));
    if solid {
        p.rect_filled(r, 10.0, Color32::from_black_alpha(170));
        p.rect_stroke(
            r,
            10.0,
            Stroke::new(1.0, Color32::from_white_alpha(22)),
            StrokeKind::Inside,
        );
    } else {
        p.rect_filled(r, 10.0, color.gamma_multiply(0.18));
        p.rect_stroke(
            r,
            10.0,
            Stroke::new(1.0, color.gamma_multiply(0.45)),
            StrokeKind::Inside,
        );
    }
    p.with_clip_rect(r.shrink2(vec2(6.0, 0.0))).galley(
        pos2(r.left() + 7.0, r.center().y - g.size().y / 2.0),
        g,
        if solid {
            theme::TEXT
        } else {
            theme::mix(color, Color32::WHITE, 0.35)
        },
    );
    r
}

/// A line of text with an icon before it (a status, a note).
pub fn note(ui: &mut Ui, icon: Icon, color: Color32, text: &str) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
        icon.paint(ui.painter(), r.center(), 14.0, color);
        ui.add(
            egui::Label::new(
                egui::RichText::new(text)
                    .size(13.0)
                    .color(if color == TEXT3 {
                        TEXT2
                    } else {
                        theme::mix(color, TEXT, 0.4)
                    }),
            )
            .wrap(),
        );
    });
}

/// A glassmorphic loading spinner with a subtle track and tapered comet arc when
/// animations are enabled, falling back to a calm static 3-dot indicator (zero
/// continuous repaints) when `theme::effects()` is off.
pub fn spinner(ui: &mut Ui, size: f32, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let p = ui.painter();
    let c = rect.center();
    let r = (size * 0.5 - 1.5).max(2.0);
    let sw = (size * 0.125).clamp(1.6, 2.4);
    p.circle_stroke(c, r, Stroke::new(sw, Color32::from_white_alpha(20)));
    if theme::effects() {
        let t = ui.input(|i| i.time) as f32;
        let head = t * 5.2;
        let sweep = std::f32::consts::TAU * 0.68;
        const SEGS: usize = 20;
        let half_w = sw * 0.5;
        let mut mesh = egui::Mesh::default();
        for k in 0..=SEGS {
            let frac = k as f32 / SEGS as f32;
            let a = head - sweep * (1.0 - frac);
            let dir = vec2(a.cos(), a.sin());
            let col = color.gamma_multiply(frac.powf(1.6));
            mesh.colored_vertex(c + dir * (r - half_w), col);
            mesh.colored_vertex(c + dir * (r + half_w), col);
            if k > 0 {
                let base = (k as u32 - 1) * 2;
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base + 1, base + 3, base + 2);
            }
        }
        p.add(egui::Shape::mesh(mesh));
        let tip = c + vec2(head.cos(), head.sin()) * r;
        fx::light(p, tip, Vec2::splat(sw * 3.0), color.gamma_multiply(0.45));
        p.circle_filled(tip, sw * 0.55, theme::mix(color, Color32::WHITE, 0.35));
        ui.ctx().request_repaint();
    } else {
        for deg in [-90.0f32, 30.0, 150.0] {
            let a = deg.to_radians();
            p.circle_filled(c + vec2(a.cos(), a.sin()) * r, sw * 0.65, color);
        }
    }
    resp
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn layout_galley_cache_hits_and_invalidates_on_width_and_ppp() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut first = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let a = cached_layout_galley(p, "Steam", theme::strong(11.0), None);
            let b = cached_layout_galley(p, "Steam", theme::strong(11.0), None);
            assert!(Arc::ptr_eq(&a, &b));

            let capped1 = cached_layout_galley(p, "Steam", theme::strong(11.0), Some(40.0));
            let capped2 = cached_layout_galley(p, "Steam", theme::strong(11.0), Some(40.0));
            assert!(Arc::ptr_eq(&capped1, &capped2));
            assert!(!Arc::ptr_eq(&a, &capped1));

            let other_font = cached_layout_galley(p, "Steam", egui::FontId::monospace(11.0), None);
            assert!(!Arc::ptr_eq(&a, &other_font));

            let _ = chip(ui, "All", Some(4), true);
            let _ = badge_capped(ui.painter(), pos2(0.0, 0.0), "Steam", ACCENT, false, 64.0);
            first = Some(a);
        })
        .textures_delta
        .clear();

        ctx.set_pixels_per_point(1.5);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let dpi = cached_layout_galley(ui.painter(), "Steam", theme::strong(11.0), None);
            assert!(first.as_ref().is_some_and(|g| !Arc::ptr_eq(g, &dpi)));
        })
        .textures_delta
        .clear();
    }
}
