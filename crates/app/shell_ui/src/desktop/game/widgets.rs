//! Reusable layout and control helpers for the game details panel (also shared with
//! sibling `ui/` modules like `saves.rs`).

use eframe::egui::{self, Color32, Rect, Sense, Vec2, pos2, vec2};

use peerparty_rt::t;
use peerparty_ui_kit::fx;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, TEXT, TEXT2, TEXT3};
use peerparty_ui_kit::widgets;

/// Paints a 28×28 rounded tinted icon badge with top hairline and subtle border.
pub(super) fn icon_badge(
    ui: &mut egui::Ui,
    icon: Icon,
    color: Color32,
    fill_alpha: f32,
    stroke_alpha: f32,
    hi_alpha: u8,
    icon_color: Color32,
) {
    let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 8.0, color.gamma_multiply(fill_alpha));
    let hi = Rect::from_min_size(
        r.min + vec2(7.0, 1.0),
        vec2((r.width() - 14.0).max(0.0), 1.0),
    );
    p.rect_filled(hi, 0.5, Color32::from_white_alpha(hi_alpha));
    p.rect_stroke(
        r,
        8.0,
        egui::Stroke::new(1.0, color.gamma_multiply(stroke_alpha)),
        egui::StrokeKind::Inside,
    );
    icon.paint(p, r.center(), 14.0, icon_color);
}

/// A line of "who can join": an icon, who, and how it stands.
pub(super) fn join_row(ui: &mut egui::Ui, icon: Icon, who: &str, status: &str, color: Color32) {
    ui.horizontal(|ui| {
        icon_badge(
            ui,
            icon,
            color,
            0.14,
            0.28,
            24,
            theme::mix(color, Color32::WHITE, 0.25),
        );
        ui.vertical(|ui| {
            ui.add_space(-1.0);
            ui.label(egui::RichText::new(who).size(13.5).color(TEXT));
            ui.add_space(-7.0);
            ui.label(
                egui::RichText::new(status)
                    .size(12.0)
                    .color(if color == TEXT3 {
                        TEXT3
                    } else {
                        theme::mix(color, TEXT, 0.3)
                    }),
            );
        });
    });
}

/// A label with an info mark after it whose tooltip says more, for what would otherwise
/// be a paragraph under the control.
pub(super) fn label_tip(ui: &mut egui::Ui, text: &str, tip: &str) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(text).size(13.5).color(TEXT));
        let (r, resp) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
        let hot = theme::anim(ui.ctx(), resp.id.with("hot"), resp.hovered());
        Icon::Info.paint(
            ui.painter(),
            r.center(),
            13.0,
            theme::mix(TEXT3, ACCENT_HI, hot),
        );
        resp.on_hover_text(tip);
    });
}

/// How wide `widgets::segmented` draws these options.
fn segmented_width<T>(ui: &egui::Ui, options: &[(T, &str)]) -> f32 {
    let font = theme::strong(13.0);
    options
        .iter()
        .map(|(_, l)| {
            ui.painter()
                .layout_no_wrap(l.to_string(), font.clone(), TEXT)
                .size()
                .x
                + 26.0
        })
        .sum::<f32>()
        + 6.0
}

/// One of a few options: side by side where they fit in `width`, else a stepper (three
/// players' layouts and a custom one don't fit a row). Returns whether it changed.
pub(in super::super) fn choice<T: PartialEq + Clone>(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut T,
    options: &[(T, &str)],
    width: f32,
) -> bool {
    if segmented_width(ui, options) <= width {
        return ui
            .push_id(id, |ui| widgets::segmented(ui, value, options))
            .inner;
    }
    let labels: Vec<String> = options.iter().map(|(_, l)| l.to_string()).collect();
    let mut i = options.iter().position(|(v, _)| v == value).unwrap_or(0);
    if widgets::stepper(ui, id, &labels, &mut i, width).changed()
        && let Some((opt, _)) = options.get(i)
    {
        *value = opt.clone();
        return true;
    }
    false
}

/// A setting for a narrow column: the name over its control.
pub(in super::super) fn stacked(
    ui: &mut egui::Ui,
    title: &str,
    detail: &str,
    control: impl FnOnce(&mut egui::Ui),
) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let w = (ui.available_width() - 56.0).max(0.0);
        ui.vertical(|ui| {
            ui.set_width(w);
            ui.add(egui::Label::new(egui::RichText::new(title).size(13.5).color(TEXT)).wrap());
            if !detail.is_empty() {
                ui.add_space(-6.0);
                ui.add(
                    egui::Label::new(egui::RichText::new(detail).size(12.0).color(TEXT3)).wrap(),
                );
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control);
    });
}

/// A game's own answer to a setting for every game: the default (what that is now),
/// on, or off.
pub(super) fn tri(ui: &mut egui::Ui, label: &str, v: &mut Option<bool>, global: bool) {
    ui.add_space(4.0);
    ui.label(egui::RichText::new(label).size(13.5).color(TEXT));
    let def = t!(
        "common.default_value",
        value = if global {
            t!("common.on")
        } else {
            t!("common.off")
        }
    );
    ui.push_id(label, |ui| {
        widgets::segmented(
            ui,
            v,
            &[
                (None, def.as_str()),
                (Some(true), t!("common.on")),
                (Some(false), t!("common.off")),
            ],
        );
    });
}

pub(in crate::desktop) fn fold_styled(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    icon: Icon,
    title: &str,
    sub: Option<(&str, bool)>,
    compact: bool,
    add: impl FnOnce(&mut egui::Ui),
) {
    let id = ui.make_persistent_id(id_salt);
    let mut state =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
    let (h, radius, base_fill, icon_x, icon_sz, title_sz, title_x, chev_x, body_pad_x, body_pad_b) =
        if compact {
            (34.0, 9.0, theme::FIELD, 16.0, 13.5, 13.0, 32.0, 15.0, 4, 4)
        } else {
            (50.0, 12.0, theme::CARD, 22.0, 16.0, 14.0, 44.0, 20.0, 6, 8)
        };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        state.toggle(ui);
    }
    let open = state.openness(ui.ctx());
    let hot = theme::anim(
        ui.ctx(),
        id.with("hot"),
        resp.hovered() || widgets::is_focused(&resp),
    );
    let press = theme::anim(ui.ctx(), id.with("down"), resp.is_pointer_button_down_on());
    let p = ui.painter();
    let fill = theme::mix(
        theme::mix(base_fill, theme::CARD_HI, hot.max(open * 0.45)),
        base_fill,
        0.35 * press,
    );
    p.rect_filled(rect, radius, fill);
    let hi_base = if compact { 14.0 } else { 16.0 };
    peerparty_ui_kit::fx::paint_top_hairline(
        p,
        rect,
        radius,
        (hi_base + 12.0 * hot.max(open * 0.5)) as u8,
    );
    p.rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), hot)),
        egui::StrokeKind::Inside,
    );
    let dy = if compact { 0.6 } else { 0.8 } * press;
    icon.paint(
        p,
        pos2(rect.left() + icon_x, rect.center().y + dy),
        icon_sz,
        theme::mix(TEXT2, TEXT, hot),
    );
    let changed = sub.is_some_and(|(_, c)| c);
    let right_pad = if compact {
        24.0
    } else if changed {
        52.0
    } else {
        36.0
    };
    let room = (rect.width() - title_x - right_pad).max(0.0);
    let title_color = if compact {
        theme::mix(TEXT2, TEXT, hot.max(open * 0.5).max(0.75))
    } else {
        TEXT
    };
    let mut tjob = egui::text::LayoutJob::simple_singleline(
        title.to_string(),
        theme::strong(title_sz),
        title_color,
    );
    tjob.wrap = egui::text::TextWrapping::truncate_at_width(room);
    let tg = p.layout_job(tjob);
    let title_y = if sub.is_some() {
        rect.center().y - 8.0 - tg.size().y / 2.0 + dy
    } else {
        rect.center().y - tg.size().y * 0.5 + dy
    };
    p.galley(pos2(rect.left() + title_x, title_y), tg, TEXT);
    if let Some((sub_txt, has_dot)) = sub {
        let mut job =
            egui::text::LayoutJob::simple_singleline(sub_txt.to_string(), theme::font(12.0), TEXT3);
        job.wrap = egui::text::TextWrapping::truncate_at_width(room);
        let g = p.layout_job(job);
        p.galley(
            pos2(rect.left() + title_x, rect.center().y + 2.0 + dy),
            g,
            TEXT3,
        );
        if has_dot {
            let c = pos2(rect.right() - 40.0, rect.center().y + dy);
            p.circle_filled(c, 7.0, ACCENT.gamma_multiply(0.22));
            fx::dot(p, c, 3.5, ACCENT_HI);
        }
    }
    // The chevron turns down as it opens.
    let c = pos2(rect.right() - chev_x, rect.center().y + dy);
    let a = open * std::f32::consts::FRAC_PI_2;
    let rot = |v: Vec2| vec2(v.x * a.cos() - v.y * a.sin(), v.x * a.sin() + v.y * a.cos());
    let st = egui::Stroke::new(
        if compact { 1.5 } else { 1.6 },
        theme::mix(TEXT2, TEXT, hot),
    );
    let (cx, cy) = if compact { (2.2, 4.4) } else { (2.5, 5.0) };
    p.line_segment([c + rot(vec2(-cx, -cy)), c + rot(vec2(cx, 0.0))], st);
    p.line_segment([c + rot(vec2(cx, 0.0)), c + rot(vec2(-cx, cy))], st);
    widgets::ring(ui, &resp, radius);
    state.show_body_unindented(ui, |ui| {
        ui.add_space(6.0);
        egui::Frame::new()
            .inner_margin(egui::Margin {
                left: body_pad_x,
                right: body_pad_x,
                top: 0,
                bottom: body_pad_b,
            })
            .show(ui, add);
    });
}

/// A folding section: a header row (icon, title, a line, a dot when something in it
/// differs from the recommended) that opens what's under it.
pub(super) fn fold(
    ui: &mut egui::Ui,
    id: &str,
    icon: Icon,
    title: &str,
    sub: &str,
    changed: bool,
    add: impl FnOnce(&mut egui::Ui),
) {
    fold_styled(ui, id, icon, title, Some((sub, changed)), false, add);
}
