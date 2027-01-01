//! The window's controls, drawn in its own look. Each takes keyboard focus like egui's
//! own widgets, so Tab, the arrow keys and Enter (and the controller, which the window
//! turns into those keys) reach all of them; the focus ring shows only while the
//! keyboard or a controller is what's being used.

mod layout;
mod selectors;

pub use self::layout::{
    action_row, badge, badge_capped, bleed, card, card_title, card_with, chip, divider, note,
    page_title, section, setting, spinner,
};
pub use self::selectors::{menu_item, segmented, segmented_wide, stepper, text_field, vscroll};

use egui::{self, Color32, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use super::fx;
use super::icons::{self, Glyph, Icon};
use super::nav;
use super::theme::{self, ACCENT, ACCENT_HI, CARD, CARD_HI, TEXT, TEXT2, TEXT3, VIOLET};
use peerparty_input::pad;

pub use super::nav::{nav_mode, set_nav_mode};

const PAD_MODE_KEY: &str = "peerparty-nav-pad-mode";

/// A controller is the active navigation device for `ctx` (as opposed to a physical keyboard or pointer).
pub fn pad_mode(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<bool>(egui::Id::unique(PAD_MODE_KEY))
            .unwrap_or(false)
    })
}

/// Records whether a controller is currently the active navigation device for `ctx`.
pub fn set_pad_mode(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(PAD_MODE_KEY), on));
}

/// Whether `r` currently owns keyboard or controller focus (in nav mode).
pub fn is_focused(r: &Response) -> bool {
    r.has_focus() && nav_mode(&r.ctx)
}

/// Whether the currently focused widget is an active `TextEdit` (as opposed to a button,
/// switch, card, or other keyboard-navigable control). Unlike `ctx.egui_wants_keyboard_input()`,
/// this stays `false` when a normal button or card holds focus so controller `A`/`B`/scroll
/// and Steam Deck OSK triggers stay accurate.
pub fn focused_is_text_edit(ctx: &egui::Context) -> bool {
    ctx.memory(|m| m.focused())
        .is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
}

const VALUE_CHANGED_KEY: &str = "peerparty-nav-value-changed";

/// Records that an in-place focused control (such as a `stepper` or `sparkline`) changed
/// its value via directional keys this frame so focus-delta haptics fire a crisp tick even
/// though the focused `egui::Id` did not move.
pub fn mark_value_changed(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(VALUE_CHANGED_KEY), true));
}

/// Consumes and returns whether any focused control changed value this frame.
pub fn take_value_changed(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| {
        let id = egui::Id::unique(VALUE_CHANGED_KEY);
        let v = d.get_temp::<bool>(id).unwrap_or(false);
        if v {
            d.insert_temp(id, false);
        }
        v
    })
}

/// Paints a console-grade hold-to-confirm overlay on a focused destructive confirmation
/// button in controller mode: a left-to-right translucent fill sweep + bottom progress
/// hairline, plus a floating `[A]` badge with a 24-segment radial progress ring at the
/// top-right corner so localized button text is never obscured.
pub fn paint_hold_confirm_overlay(
    ui: &Ui,
    rect: Rect,
    radius: f32,
    progress: f32,
    style: pad::Style,
) {
    let progress = progress.clamp(0.0, 1.0);
    let p = ui.painter();
    if progress > 0.005 {
        let fill_w = (rect.width() * progress).max(radius);
        let fill_rect = Rect::from_min_size(rect.min, vec2(fill_w, rect.height()));
        p.with_clip_rect(rect).rect_filled(
            fill_rect,
            radius,
            Color32::from_white_alpha((44.0 + 36.0 * progress) as u8),
        );
        let bar_rect = Rect::from_min_size(
            pos2(rect.left(), rect.bottom() - 2.5),
            vec2(rect.width() * progress, 2.5),
        );
        p.with_clip_rect(rect)
            .rect_filled(bar_rect, 1.0, Color32::from_white_alpha(230));
        ui.ctx().request_repaint();
    }
    let ring_r = 10.5;
    let content = ui.ctx().content_rect();
    let badge_center = pos2(
        (rect.right() - 2.0)
            .min(content.right() - ring_r - 2.0)
            .max(content.left() + ring_r + 2.0),
        (rect.top() + 3.0).max(content.top() + ring_r + 2.0),
    );
    let fg = ui.ctx().layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("hold-confirm-badge"),
    ));
    if progress > 0.005 {
        let halo_r = Rect::from_center_size(badge_center, Vec2::splat((ring_r + 2.0) * 2.0));
        fx::glow(
            &fg,
            halo_r,
            ring_r + 2.0,
            theme::BAD.gamma_multiply(0.45 * progress),
            10.0,
        );
    }
    fg.circle_filled(
        badge_center,
        ring_r + 1.0,
        Color32::from_rgba_unmultiplied(24, 14, 18, 240),
    );
    fg.circle_stroke(
        badge_center,
        ring_r,
        Stroke::new(2.0, Color32::from_white_alpha(48)),
    );
    if progress > 0.005 {
        let segs = 24usize;
        let steps = ((progress * segs as f32).ceil() as usize).max(2);
        let mut pts = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let frac = (i as f32 / steps as f32) * progress;
            let ang = -std::f32::consts::FRAC_PI_2 + frac * std::f32::consts::TAU;
            pts.push(pos2(
                badge_center.x + ring_r * ang.cos(),
                badge_center.y + ring_r * ang.sin(),
            ));
        }
        fg.add(egui::epaint::PathShape::line(
            pts,
            Stroke::new(2.4, Color32::WHITE),
        ));
    }
    icons::glyph_alpha(&fg, badge_center, Glyph::South, style, 0.95);
}

const LAST_SCROLLED_FOCUS_KEY: &str = "peerparty-nav-last-scrolled-focus";

/// Clears the last-scrolled focus memory (e.g. when focus is cleared or nav mode exits)
/// so returning focus to the same control later scrolls it back into view cleanly.
pub fn reset_focus_scroll(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.insert_temp::<Option<egui::Id>>(egui::Id::unique(LAST_SCROLLED_FOCUS_KEY), None);
    });
}

fn scroll_focused_inner(ui: &Ui, r: &Response) {
    let key = egui::Id::unique(LAST_SCROLLED_FOCUS_KEY);
    let last = ui
        .ctx()
        .data(|d| d.get_temp::<Option<egui::Id>>(key).flatten());
    if last != Some(r.id) || r.gained_focus() {
        ui.ctx().data_mut(|d| d.insert_temp(key, Some(r.id)));
        let slack = (ui.clip_rect().height() - r.rect.height()).max(0.0);
        let pad_y = (slack * 0.35)
            .clamp(0.0, 56.0)
            .max(18.0_f32.min(slack * 0.5));
        ui.scroll_to_rect(r.rect.expand2(vec2(18.0, pad_y)), None);
    }
}

/// Ensures a newly focused control is scrolled comfortably into view while navigating
/// by controller or keyboard, even when `egui`'s directional `end_pass()` focus move
/// does not report `r.gained_focus()` or the control starts outside the visible viewport.
pub fn scroll_focused_into_view(ui: &Ui, r: &Response) {
    nav::register(ui, r);
    if !is_focused(r) {
        return;
    }
    scroll_focused_inner(ui, r);
}

/// The ring for a focused control. Automatically registers the control in spatial
/// navigation and scrolls newly focused controls into view with generous bloom margin.
pub fn ring(ui: &Ui, r: &Response, radius: f32) {
    nav::register(ui, r);
    ring_only(ui, r, radius);
}

/// Paints the focus ring without registering `r` in D-pad spatial navigation (for
/// controls like window Minimize/Maximize/Close that should remain Tab/mouse-only).
pub fn ring_only(ui: &Ui, r: &Response, radius: f32) {
    if is_focused(r) {
        if !r.sense.senses_click() {
            fx::focus_ring(ui.painter(), r.rect, radius);
            return;
        }
        scroll_focused_inner(ui, r);
        fx::focus_ring(ui.painter(), r.rect, radius);
    }
}

/// Visual style variant for [`button`] and [`wide_button`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// High-emphasis filled gradient action button.
    Primary,
    /// Medium-emphasis elevated card button.
    Secondary,
    /// Low-emphasis borderless text/icon button.
    Ghost,
    /// Destructive/warning-tinted button.
    Danger,
}

fn button_total_width(text_w: f32, has_icon: bool, empty_label: bool) -> f32 {
    let icon_w = if has_icon {
        if empty_label { 16.0 } else { 24.0 }
    } else {
        0.0
    };
    text_w + icon_w + if empty_label { 18.0 } else { 30.0 }
}

/// Returns the layout width [`button`] allocates for `has_icon` and `label`.
pub fn button_width(ui: &Ui, has_icon: bool, label: &str) -> f32 {
    let galley = fit_label_galley(ui, label, f32::INFINITY, 14.0);
    button_total_width(galley.size().x, has_icon, label.is_empty())
}

/// A button: an optional icon, a label.
pub fn button(ui: &mut Ui, icon: Option<Icon>, label: &str, kind: Kind) -> Response {
    let galley = fit_label_galley(ui, label, f32::INFINITY, 14.0);
    let w = button_total_width(galley.size().x, icon.is_some(), label.is_empty());
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::click());
    let resp = if ui.is_enabled() {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    paint_button(ui, &resp, rect, icon, galley, kind, 8.0);
    resp
}

const MAX_GALLEY_CACHE: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct WideLabelCacheKey {
    label_hash: u64,
    label_len: usize,
    room_bits: u32,
    max_size_bits: u32,
    ppp_bits: u32,
    lang: &'static str,
    font_gen: u64,
}

pub(super) fn fit_label_galley(
    ui: &Ui,
    label: &str,
    room: f32,
    max_size: f32,
) -> std::sync::Arc<egui::Galley> {
    use std::collections::HashMap;
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    label.hash(&mut hasher);
    let key = WideLabelCacheKey {
        label_hash: hasher.finish(),
        label_len: label.len(),
        room_bits: room.to_bits(),
        max_size_bits: max_size.to_bits(),
        ppp_bits: ui.ctx().pixels_per_point().to_bits(),
        lang: peerparty_rt::i18n::code(),
        font_gen: theme::font_gen(),
    };
    let cache_id = egui::Id::unique("ui-kit-wide-label-galleys");
    if let Some(gal) = ui.ctx().data_mut(|d| {
        d.get_temp_mut_or_insert_with::<HashMap<WideLabelCacheKey, std::sync::Arc<egui::Galley>>>(
            cache_id,
            HashMap::new,
        )
        .get(&key)
        .cloned()
    }) {
        return gal;
    }

    let mut size = max_size;
    let galley = loop {
        let galley = ui.painter().layout_no_wrap(
            label.to_string(),
            theme::strong(size),
            Color32::PLACEHOLDER,
        );
        if galley.size().x <= room || size <= 11.0 {
            break galley;
        }
        size -= 0.5;
    };
    let cached = std::sync::Arc::clone(&galley);
    ui.ctx().data_mut(|d| {
        let map = d
            .get_temp_mut_or_insert_with::<HashMap<WideLabelCacheKey, std::sync::Arc<egui::Galley>>>(
                cache_id,
                HashMap::new,
            );
        if map.len() >= MAX_GALLEY_CACHE {
            map.clear();
        }
        map.insert(key, cached);
    });
    galley
}

fn fit_wide_label(
    ui: &Ui,
    icon: Option<Icon>,
    label: &str,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let room = width - if icon.is_some() { 24.0 } else { 0.0 } - 20.0;
    fit_label_galley(ui, label, room, 14.0)
}

/// A wide button that fills the width it's given. A label too long for it (a longer
/// language in the sidebar) is set smaller, down to 11 points, rather than run past
/// its edges.
pub fn wide_button(
    ui: &mut Ui,
    icon: Option<Icon>,
    label: &str,
    kind: Kind,
    height: f32,
) -> Response {
    let width = ui.available_width();
    let galley = fit_wide_label(ui, icon, label, width);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let resp = if ui.is_enabled() {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    paint_button(ui, &resp, rect, icon, galley, kind, 10.0);
    resp
}

/// A wide, unclickable status bar in the same shape as `wide_button` (e.g., while a game
/// is running).
pub fn wide_status(
    ui: &mut Ui,
    icon: Option<Icon>,
    label: &str,
    color: Color32,
    height: f32,
) -> Response {
    let width = ui.available_width();
    let fit_w = if icon.is_none() && !label.is_empty() {
        (width - 16.0).max(40.0)
    } else {
        width
    };
    let galley = fit_wide_label(ui, icon, label, fit_w);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    if ui.is_rect_visible(rect) {
        let r = 10.0;
        let p = ui.painter();
        fx::glow(p, rect, r, color.gamma_multiply(0.16), 10.0);
        let a = theme::mix(color, theme::BG, 0.55);
        let b = theme::mix(color, theme::BG, 0.66);
        fx::gradient(p, rect, r, false, &[(0.0, a), (1.0, b)]);
        fx::gradient(
            p,
            rect.shrink(1.0),
            r - 1.0,
            true,
            &[
                (0.0, Color32::from_white_alpha(32)),
                (0.5, Color32::TRANSPARENT),
            ],
        );
        fx::paint_top_hairline(p, rect, r, 40);
        p.rect_stroke(
            rect,
            r,
            Stroke::new(1.0, color.gamma_multiply(0.45)),
            StrokeKind::Inside,
        );
        let text = Color32::WHITE;
        let show_dot = icon.is_none() && galley.size().x > 0.0;
        let lead_w = if icon.is_some() {
            if galley.size().x > 0.0 { 24.0 } else { 16.0 }
        } else if show_dot {
            16.0
        } else {
            0.0
        };
        let total = galley.size().x + lead_w;
        let mut x = rect.center().x - total / 2.0;
        let y = rect.center().y;
        if let Some(i) = icon {
            i.paint(p, pos2(x + 8.0, y), 15.0, text);
            x += lead_w;
        } else if show_dot {
            fx::dot(p, pos2(x + 4.0, y), 3.6, color);
            x += lead_w;
        }
        p.with_clip_rect(rect.shrink2(vec2(8.0, 0.0))).galley(
            pos2(x, y - galley.size().y / 2.0),
            galley,
            text,
        );
    }
    resp
}

fn paint_button(
    ui: &Ui,
    resp: &Response,
    rect: Rect,
    icon: Option<Icon>,
    galley: std::sync::Arc<egui::Galley>,
    kind: Kind,
    r: f32,
) {
    scroll_focused_into_view(ui, resp);
    if !ui.is_rect_visible(rect) {
        return;
    }
    let enabled = ui.is_enabled();
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("hot"),
        enabled && (resp.hovered() || is_focused(resp)),
    );
    let press = theme::anim(
        ui.ctx(),
        resp.id.with("down"),
        enabled && resp.is_pointer_button_down_on(),
    );
    let p = ui.painter();
    let (text, lift) = match kind {
        Kind::Primary => {
            if !enabled {
                p.rect_filled(rect, r, CARD_HI);
                p.rect_stroke(rect, r, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
                (TEXT3, 0.0)
            } else {
                let reach = (10.0 + 8.0 * hot) * (1.0 - 0.45 * press);
                fx::glow(
                    p,
                    rect,
                    r,
                    ACCENT.gamma_multiply((0.18 + 0.32 * hot) * (1.0 - 0.3 * press)),
                    reach,
                );
                let a = theme::mix(
                    theme::mix(ACCENT, ACCENT_HI, hot * 0.35),
                    theme::BG,
                    0.14 * press,
                );
                let b = theme::mix(
                    theme::mix(theme::mix(ACCENT, VIOLET, 0.55), ACCENT_HI, hot * 0.2),
                    theme::BG,
                    0.14 * press,
                );
                fx::gradient(p, rect, r, false, &[(0.0, a), (1.0, b)]);
                fx::gradient(
                    p,
                    rect.shrink(1.0),
                    r - 1.0,
                    true,
                    &[
                        (
                            0.0,
                            Color32::from_white_alpha((44.0 * (1.0 - 0.5 * press)) as u8),
                        ),
                        (0.5, Color32::TRANSPARENT),
                    ],
                );
                (Color32::WHITE, -press)
            }
        }
        Kind::Secondary => {
            let base = theme::mix(CARD_HI, theme::CARD_HOVER, hot);
            p.rect_filled(rect, r, theme::mix(base, CARD, 0.35 * press));
            if enabled && let Some(at) = resp.hover_pos() {
                fx::spotlight(
                    p,
                    rect,
                    r,
                    at,
                    rect.width().max(80.0),
                    Color32::from_white_alpha((14.0 * (1.0 - 0.5 * press)) as u8),
                );
            }
            if enabled {
                fx::paint_top_hairline(p, rect, r, (16.0 + 10.0 * hot) as u8);
            }
            p.rect_stroke(
                rect,
                r,
                Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), hot)),
                StrokeKind::Inside,
            );
            (TEXT, -press)
        }
        Kind::Ghost => {
            if hot > 0.0 || press > 0.0 {
                p.rect_filled(
                    rect,
                    r,
                    Color32::from_white_alpha((14.0 * hot + 10.0 * press) as u8),
                );
            }
            (theme::mix(TEXT2, TEXT, hot), -0.8 * press)
        }
        Kind::Danger => {
            if !enabled {
                p.rect_stroke(rect, r, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
                (TEXT3, 0.0)
            } else {
                if hot > 0.0 || press > 0.0 {
                    p.rect_filled(
                        rect,
                        r,
                        theme::BAD.gamma_multiply(0.14 * hot + 0.14 * press),
                    );
                }
                p.rect_stroke(
                    rect,
                    r,
                    Stroke::new(1.0, theme::BAD.gamma_multiply(0.42 + 0.35 * hot)),
                    StrokeKind::Inside,
                );
                (theme::BAD, -press)
            }
        }
    };
    let text = if enabled { text } else { TEXT3 };
    let total = galley.size().x
        + if icon.is_some() {
            if galley.size().x > 0.0 { 24.0 } else { 16.0 }
        } else {
            0.0
        };
    let mut x = rect.center().x - total / 2.0;
    let y = rect.center().y - lift;
    if let Some(i) = icon {
        i.paint(p, pos2(x + 8.0, y), 15.0, text);
        x += if galley.size().x > 0.0 { 24.0 } else { 16.0 };
    }
    p.galley(pos2(x, y - galley.size().y / 2.0), galley, text);
    ring_only(ui, resp, r);
}

/// A square button with only an icon.
pub fn icon_button(ui: &mut Ui, icon: Icon, tip: &str) -> Response {
    let enabled = ui.is_enabled();
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::click());
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("hot"),
        enabled && (resp.hovered() || is_focused(&resp)),
    );
    let press = theme::anim(
        ui.ctx(),
        resp.id.with("down"),
        enabled && resp.is_pointer_button_down_on(),
    );
    let p = ui.painter();
    if hot > 0.0 || press > 0.0 {
        p.rect_filled(
            rect,
            8.0,
            Color32::from_white_alpha((16.0 * hot + 12.0 * press) as u8),
        );
    }
    let col = if enabled {
        theme::mix(TEXT2, TEXT, hot)
    } else {
        TEXT3
    };
    icon.paint(p, rect.center() + vec2(0.0, 0.8 * press), 16.0, col);
    ring(ui, &resp, 8.0);
    if tip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tip)
    }
}

/// An on / off switch.
pub fn switch(ui: &mut Ui, on: &mut bool) -> Response {
    let enabled = ui.is_enabled();
    let (rect, mut resp) = ui.allocate_exact_size(vec2(42.0, 24.0), Sense::click());
    if enabled {
        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = theme::anim(ui.ctx(), resp.id, *on);
    let hot = enabled && (resp.hovered() || is_focused(&resp));
    super::shared::paint_switch(ui.painter(), rect, t, hot, enabled);
    ring(ui, &resp, rect.height() / 2.0);
    resp
}
