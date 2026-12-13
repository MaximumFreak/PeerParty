//! The window's controls, drawn in its own look. Each takes keyboard focus like egui's
//! own widgets, so Tab, the arrow keys and Enter (and the controller, which the window
//! turns into those keys) reach all of them; the focus ring shows only while the
//! keyboard or a controller is what's being used.

use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, EventFilter, Key, Margin, Pos2, Rect, Response, Sense,
    Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};

use super::fx;
use super::icons::{self, Glyph, Icon};
use super::nav::{self, NavFlags};
use super::theme::{self, ACCENT, ACCENT_HI, CARD, CARD_HI, FIELD, TEXT, TEXT2, TEXT3, VIOLET};
use peerparty_launcher_input::pad;

static NAV: AtomicBool = AtomicBool::new(false);

/// The keyboard or a controller is what's in use (focus rings show).
pub fn nav_mode() -> bool {
    NAV.load(Ordering::Relaxed)
}

pub fn set_nav_mode(on: bool) {
    NAV.store(on, Ordering::Relaxed);
}

const PAD_MODE_KEY: &str = "peerparty-nav-pad-mode";

/// A controller is the active navigation device for `ctx` (as opposed to a physical keyboard or pointer).
pub fn pad_mode(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<bool>(egui::Id::unique(PAD_MODE_KEY))
            .unwrap_or(false)
    })
}

pub fn set_pad_mode(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(PAD_MODE_KEY), on));
}

fn focused(r: &Response) -> bool {
    r.has_focus() && nav_mode()
}

/// Whether `r` currently owns keyboard or controller focus (in nav mode).
pub fn is_focused(r: &Response) -> bool {
    focused(r)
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

/// Ensures a newly focused control is scrolled comfortably into view while navigating
/// by controller or keyboard, even when `egui`'s directional `end_pass()` focus move
/// does not report `r.gained_focus()` or the control starts outside the visible viewport.
pub fn scroll_focused_into_view(ui: &Ui, r: &Response) {
    nav::register(ui, r);
    if !focused(r) {
        return;
    }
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

/// The ring for a focused control. Automatically registers the control in spatial
/// navigation and scrolls newly focused controls into view with generous bloom margin.
pub fn ring(ui: &Ui, r: &Response, radius: f32) {
    nav::register(ui, r);
    ring_only(ui, r, radius);
}

/// Paints the focus ring without registering `r` in D-pad spatial navigation (for
/// controls like window Minimize/Maximize/Close that should remain Tab/mouse-only).
pub fn ring_only(ui: &Ui, r: &Response, radius: f32) {
    if focused(r) {
        if !r.sense.senses_click() {
            fx::focus_ring(ui.painter(), r.rect, radius);
            return;
        }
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
        fx::focus_ring(ui.painter(), r.rect, radius);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

/// A button: an optional icon, a label.
pub fn button(ui: &mut Ui, icon: Option<Icon>, label: &str, kind: Kind) -> Response {
    let font = theme::strong(14.0);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, TEXT);
    let icon_w = if icon.is_some() {
        if label.is_empty() { 16.0 } else { 24.0 }
    } else {
        0.0
    };
    let w = galley.size().x + icon_w + if label.is_empty() { 18.0 } else { 30.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::click());
    let resp = if ui.is_enabled() {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    paint_button(ui, &resp, rect, icon, galley, kind, 8.0);
    resp
}

fn fit_wide_label(
    ui: &Ui,
    icon: Option<Icon>,
    label: &str,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let room = width - if icon.is_some() { 24.0 } else { 0.0 } - 20.0;
    let mut size = 14.0;
    loop {
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_string(), theme::strong(size), TEXT);
        if galley.size().x <= room || size <= 11.0 {
            break galley;
        }
        size -= 0.5;
    }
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
        let top_hi = Rect::from_min_size(
            rect.min + vec2(r, 1.0),
            vec2((rect.width() - 2.0 * r).max(0.0), 1.0),
        );
        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(40));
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
    nav::register(ui, resp);
    scroll_focused_into_view(ui, resp);
    if !ui.is_rect_visible(rect) {
        return;
    }
    let enabled = ui.is_enabled();
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("hot"),
        enabled && (resp.hovered() || focused(resp)),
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
                let top_hi = Rect::from_min_size(
                    rect.min + vec2(r, 1.0),
                    vec2((rect.width() - 2.0 * r).max(0.0), 1.0),
                );
                p.rect_filled(
                    top_hi,
                    0.5,
                    Color32::from_white_alpha((16.0 + 10.0 * hot) as u8),
                );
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
    ring(ui, resp, r);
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
        enabled && (resp.hovered() || focused(&resp)),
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
    let hot = enabled && (resp.hovered() || focused(&resp));
    super::shared::paint_switch(ui.painter(), rect, t, hot, enabled);
    ring(ui, &resp, rect.height() / 2.0);
    resp
}

/// Options side by side, one chosen. Each is its own focus stop. Returns whether the
/// choice changed.
pub fn segmented<T: PartialEq + Clone>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let mut changed = false;
    let enabled = ui.is_enabled();
    let font = theme::strong(13.0);
    let widths: Vec<f32> = options
        .iter()
        .map(|(_, l)| {
            ui.painter()
                .layout_no_wrap(l.to_string(), font.clone(), TEXT)
                .size()
                .x
                + 26.0
        })
        .collect();
    let total: f32 = widths.iter().sum::<f32>() + 6.0;
    let (track, track_resp) = ui.allocate_exact_size(vec2(total, 32.0), Sense::hover());
    let p = ui.painter().clone();
    p.rect_filled(track, 9.0, FIELD);
    p.rect_stroke(
        track,
        9.0,
        Stroke::new(1.0, theme::line()),
        StrokeKind::Inside,
    );

    // Compute segment rects first so the active illuminated pill can slide smoothly.
    let mut rects = Vec::with_capacity(options.len());
    let mut x = track.left() + 3.0;
    for &w in &widths {
        rects.push(Rect::from_min_size(
            pos2(x, track.top() + 3.0),
            vec2(w, track.height() - 6.0),
        ));
        x += w;
    }
    if let Some(picked) = options.iter().position(|(v, _)| *v == *value) {
        let target = rects[picked];
        let seg_id = track_resp.id.with("seg-pill");
        let dt = if theme::effects() { 0.18 } else { 0.0 };
        let rel_x =
            ui.ctx()
                .animate_value_with_time(seg_id.with("x"), target.min.x - track.left(), dt);
        let pw = ui
            .ctx()
            .animate_value_with_time(seg_id.with("w"), target.width(), dt);
        let pill = Rect::from_min_size(
            pos2(track.left() + rel_x, target.min.y),
            vec2(pw, target.height()),
        );
        if enabled {
            fx::glow(&p, pill, 7.0, ACCENT.gamma_multiply(0.22), 7.0);
            fx::gradient(
                &p,
                pill,
                7.0,
                true,
                &[
                    (0.0, theme::mix(CARD_HI, ACCENT, 0.58)),
                    (1.0, theme::mix(CARD_HI, ACCENT, 0.36)),
                ],
            );
            let hi = Rect::from_min_size(
                pill.min + vec2(6.0, 1.0),
                vec2((pill.width() - 12.0).max(0.0), 1.0),
            );
            p.rect_filled(hi, 0.5, Color32::from_white_alpha(48));
        } else {
            p.rect_filled(pill, 7.0, CARD_HI);
        }
    }

    for ((v, label), r) in options.iter().zip(rects) {
        let id = ui.scope_id().with(("seg", label));
        let mut resp = ui.interact(r, id, Sense::click());
        if enabled {
            resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() && *value != *v {
            *value = v.clone();
            changed = true;
        }
        let sel = *value == *v;
        let t = theme::anim(ui.ctx(), id.with("sel"), sel);
        if !sel && enabled && resp.hovered() {
            p.rect_filled(r, 7.0, Color32::from_white_alpha(12));
        }
        let fg = if enabled {
            theme::mix(TEXT2, Color32::WHITE, t)
        } else {
            TEXT3
        };
        p.text(r.center(), Align2::CENTER_CENTER, *label, font.clone(), fg);
        ring(ui, &resp, 7.0);
    }
    changed
}

/// A choice between a few options across the whole width, each with an icon and a tip:
/// a lit pill slides to the one picked. Bigger than `segmented`, for a choice that
/// changes what Play does (the game page's network). True when it changed.
pub fn segmented_wide<T: PartialEq + Clone>(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut T,
    options: &[(T, Icon, &str, &str)],
) -> bool {
    const HEIGHT: f32 = 40.0;
    const PAD: f32 = 3.0;
    const R: f32 = 12.0;
    let enabled = ui.is_enabled();
    let n = options.len().max(1);
    let id = ui.make_persistent_id(id_salt);
    let (track, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::hover());
    let p = ui.painter().clone();
    p.rect_filled(track, R, FIELD);
    p.rect_stroke(
        track,
        R,
        Stroke::new(1.0, theme::line()),
        StrokeKind::Inside,
    );
    let w = (track.width() - 2.0 * PAD) / n as f32;
    let slot = |i: f32| {
        Rect::from_min_size(
            pos2(track.left() + PAD + i * w, track.top() + PAD),
            vec2(w, HEIGHT - 2.0 * PAD),
        )
    };
    // The pill, easing from the last pick to this one.
    let picked = options.iter().position(|(v, ..)| *v == *value).unwrap_or(0);
    let at = ui.ctx().animate_value_with_time(
        id.with("pill"),
        picked as f32,
        if theme::effects() { 0.2 } else { 0.0 },
    );
    let pill = slot(at);
    if enabled {
        fx::glow(&p, pill, R - PAD, ACCENT.gamma_multiply(0.22), 9.0);
        fx::gradient(
            &p,
            pill,
            R - PAD,
            false,
            &[
                (0.0, theme::mix(CARD_HI, ACCENT, 0.6)),
                (1.0, theme::mix(CARD_HI, VIOLET, 0.55)),
            ],
        );
        fx::gradient(
            &p,
            pill.shrink(1.0),
            R - PAD - 1.0,
            true,
            &[
                (0.0, Color32::from_white_alpha(34)),
                (0.6, Color32::TRANSPARENT),
            ],
        );
        let hi = Rect::from_min_size(
            pill.min + vec2(R - PAD, 1.0),
            vec2((pill.width() - 2.0 * (R - PAD)).max(0.0), 1.0),
        );
        p.rect_filled(hi, 0.5, Color32::from_white_alpha(48));
    } else {
        p.rect_filled(pill, R - PAD, CARD_HI);
    }
    let mut changed = false;
    for (i, (v, icon, label, tip)) in options.iter().enumerate() {
        let r = slot(i as f32);
        let mut resp = ui.interact(r, id.with(i), Sense::click());
        if enabled {
            resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() && *value != *v {
            *value = v.clone();
            changed = true;
        }
        let lit = theme::anim(ui.ctx(), id.with(("lit", i)), *value == *v);
        let hot = theme::anim(
            ui.ctx(),
            id.with(("hot", i)),
            enabled && (resp.hovered() || focused(&resp)),
        );
        if enabled && hot > 0.0 && lit < 1.0 {
            p.rect_filled(
                r,
                R - PAD,
                Color32::from_white_alpha((12.0 * hot * (1.0 - lit)) as u8),
            );
        }
        let color = if enabled {
            theme::mix(theme::mix(TEXT2, TEXT, hot), Color32::WHITE, lit)
        } else {
            TEXT3
        };
        // A long label (a longer language) is set smaller, down to 11 points.
        let room = w - 22.0 - 16.0;
        let mut size = 13.5;
        let galley = loop {
            let g = p.layout_no_wrap(label.to_string(), theme::strong(size), color);
            if g.size().x <= room || size <= 11.0 {
                break g;
            }
            size -= 0.5;
        };
        let x = r.center().x - (22.0 + galley.size().x.min(room)) / 2.0;
        icon.paint(&p, pos2(x + 7.0, r.center().y), 14.0, color);
        p.with_clip_rect(r).galley(
            pos2(x + 22.0, r.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
        ring(ui, &resp, R - PAD);
        if !tip.is_empty() {
            resp.on_hover_text(*tip);
        }
    }
    changed
}

/// A value picked from a list: left / right (or the arrows) step through it, a click
/// opens the whole list. The response says whether it changed.
pub fn stepper(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    labels: &[String],
    index: &mut usize,
    width: f32,
) -> Response {
    let n = labels.len().max(1);
    let before = *index;
    let enabled = ui.is_enabled();
    let id = ui.make_persistent_id(("stepper", &id_salt));
    let (rect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
    let mut resp = ui.interact(rect, id, Sense::click());
    if enabled {
        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    nav::register_with(
        ui,
        &resp,
        NavFlags {
            locks_horizontal: true,
            locks_vertical: false,
        },
    );
    if resp.has_focus() {
        // Left / right change the value here instead of moving the focus.
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                resp.id,
                EventFilter {
                    horizontal_arrows: true,
                    ..Default::default()
                },
            )
        });
        let (l, r) = ui.input(|i| {
            (
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
            )
        });
        if l {
            *index = (*index + n - 1) % n;
        }
        if r {
            *index = (*index + 1) % n;
        }
    }
    let left = Rect::from_min_size(rect.min, vec2(30.0, rect.height()));
    let right = Rect::from_min_size(
        pos2(rect.right() - 30.0, rect.top()),
        vec2(30.0, rect.height()),
    );
    let ptr = resp.interact_pointer_pos();
    let mut open_list = false;
    if resp.clicked() {
        match ptr {
            Some(p) if left.contains(p) => *index = (*index + n - 1) % n,
            Some(p) if right.contains(p) => *index = (*index + 1) % n,
            Some(_) => open_list = true,
            None => *index = (*index + 1) % n,
        }
    }
    let hot = theme::anim(
        ui.ctx(),
        id.with("hot"),
        enabled && (resp.hovered() || focused(&resp)),
    );
    let press = theme::anim(
        ui.ctx(),
        id.with("down"),
        enabled && resp.is_pointer_button_down_on(),
    );
    let ph = resp.hover_pos();
    let l_hot = theme::anim(
        ui.ctx(),
        id.with("lh"),
        enabled && ph.is_some_and(|q| left.contains(q)),
    );
    let r_hot = theme::anim(
        ui.ctx(),
        id.with("rh"),
        enabled && ph.is_some_and(|q| right.contains(q)),
    );
    let p = ui.painter();
    p.rect_filled(
        rect,
        9.0,
        if enabled {
            theme::mix(FIELD, CARD_HI, hot)
        } else {
            FIELD
        },
    );
    if enabled {
        if l_hot > 0.01 {
            p.rect_filled(
                left.shrink(2.0),
                7.0,
                Color32::from_white_alpha((16.0 * l_hot) as u8),
            );
        }
        if r_hot > 0.01 {
            p.rect_filled(
                right.shrink(2.0),
                7.0,
                Color32::from_white_alpha((16.0 * r_hot) as u8),
            );
        }
        let top_hi = Rect::from_min_size(
            rect.min + vec2(9.0, 1.0),
            vec2((rect.width() - 18.0).max(0.0), 1.0),
        );
        p.rect_filled(
            top_hi,
            0.5,
            Color32::from_white_alpha((10.0 + 12.0 * hot) as u8),
        );
    }
    p.rect_stroke(
        rect,
        9.0,
        Stroke::new(
            1.0,
            if enabled {
                theme::mix(theme::line(), theme::line_strong(), hot)
            } else {
                theme::line()
            },
        ),
        StrokeKind::Inside,
    );
    let arrow = |c: Pos2, dir: f32, lit: f32, accent: bool| {
        let s = 4.0;
        let col = if !enabled {
            TEXT3
        } else if accent {
            ACCENT_HI
        } else {
            theme::mix(TEXT3, TEXT, lit)
        };
        p.line_segment(
            [c + vec2(dir * -s * 0.5, -s), c + vec2(dir * s * 0.5, 0.0)],
            Stroke::new(1.6, col),
        );
        p.line_segment(
            [c + vec2(dir * s * 0.5, 0.0), c + vec2(dir * -s * 0.5, s)],
            Stroke::new(1.6, col),
        );
    };
    let y_off = 0.6 * press;
    let nav_focused = focused(&resp);
    let l_lit = if nav_focused { 1.0 } else { l_hot };
    let r_lit = if nav_focused { 1.0 } else { r_hot };
    arrow(
        left.center() + vec2(0.0, if l_hot > 0.5 { y_off } else { 0.0 }),
        -1.0,
        l_lit,
        nav_focused,
    );
    arrow(
        right.center() + vec2(0.0, if r_hot > 0.5 { y_off } else { 0.0 }),
        1.0,
        r_lit,
        nav_focused,
    );
    let label = labels.get(*index).map(String::as_str).unwrap_or("");
    let text_col = if enabled { TEXT } else { TEXT3 };
    let text_rect = rect.shrink2(vec2(32.0, 0.0));
    let galley = p.layout(
        label.to_string(),
        theme::font(13.5),
        text_col,
        text_rect.width(),
    );
    let at = pos2(
        text_rect.center().x - galley.size().x / 2.0,
        rect.center().y - galley.size().y / 2.0
            + if l_hot < 0.5 && r_hot < 0.5 {
                y_off
            } else {
                0.0
            },
    );
    p.with_clip_rect(text_rect).galley(at, galley, text_col);
    ring(ui, &resp, 9.0);
    let popup_id = id.with("list");
    let focus_selected_on_open = open_list && nav_mode();
    if open_list {
        egui::Popup::open_id(ui.ctx(), popup_id);
    }
    egui::Popup::from_response(&resp)
        .id(popup_id)
        .open_memory(None)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .width(width)
        .show(|ui| {
            vscroll().max_height(320.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for (i, l) in labels.iter().enumerate() {
                    let item = menu_item(ui, None, l, i == *index);
                    if focus_selected_on_open && i == *index {
                        item.request_focus();
                        item.scroll_to_me(Some(egui::Align::Center));
                    }
                    if item.clicked() {
                        *index = i;
                        ui.close();
                    }
                }
            });
        });
    if *index != before {
        mark_value_changed(ui.ctx());
        resp.mark_changed();
    }
    resp
}

/// Vertical `ScrollArea` with drag-to-scroll always enabled so touchscreens (including
/// Steam Deck / Gamescope, where touch can arrive as pointer drag without `Event::Touch`)
/// can scroll smoothly with momentum.
pub fn vscroll() -> egui::ScrollArea {
    egui::ScrollArea::vertical().scroll_source(egui::scroll_area::ScrollSource {
        scroll_bar: true,
        drag: egui::scroll_area::DragScroll::Always,
        mouse_wheel: true,
    })
}

/// A bespoke glassmorphic popup/dropdown menu item with optional leading icon, active
/// checkmark, smooth hover/selection transitions, focus ring, and clean truncation.
pub fn menu_item(ui: &mut Ui, icon: Option<Icon>, label: &str, selected: bool) -> Response {
    let enabled = ui.is_enabled();
    let w = ui.available_width().max(80.0);
    let (rect, mut resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
    if enabled {
        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let mut elided = false;
    nav::register(ui, &resp);
    scroll_focused_into_view(ui, &resp);
    if ui.is_rect_visible(rect) {
        let hot = theme::anim(
            ui.ctx(),
            resp.id.with("hot"),
            enabled && (resp.hovered() || focused(&resp)),
        );
        let sel = theme::anim(ui.ctx(), resp.id.with("sel"), selected);
        let press = theme::anim(
            ui.ctx(),
            resp.id.with("down"),
            enabled && resp.is_pointer_button_down_on(),
        );
        let p = ui.painter();
        let r = 7.0;
        if sel > 0.01 {
            p.rect_filled(rect, r, ACCENT.gamma_multiply((0.18 + 0.08 * hot) * sel));
            let top_hi = Rect::from_min_size(
                rect.min + vec2(r, 1.0),
                vec2((rect.width() - 2.0 * r).max(0.0), 1.0),
            );
            p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((26.0 * sel) as u8));
            p.rect_stroke(
                rect,
                r,
                Stroke::new(1.0, ACCENT_HI.gamma_multiply((0.36 + 0.20 * hot) * sel)),
                StrokeKind::Inside,
            );
        } else if hot > 0.01 || press > 0.01 {
            p.rect_filled(
                rect,
                r,
                Color32::from_white_alpha((14.0 * hot + 10.0 * press) as u8),
            );
        }
        let y = rect.center().y + 0.6 * press;
        let mut x = rect.left() + 10.0;
        let fg = if !enabled {
            TEXT3
        } else {
            theme::mix(theme::mix(TEXT2, TEXT, hot), Color32::WHITE, sel)
        };
        if let Some(ic) = icon {
            let ic_col = if !enabled {
                TEXT3
            } else if selected {
                ACCENT_HI
            } else {
                fg
            };
            ic.paint(p, pos2(x + 7.0, y), 14.0, ic_col);
            x += 22.0;
        }
        let right_pad = if selected { 26.0 } else { 10.0 };
        let text_w = (rect.right() - right_pad - x).max(12.0);
        let font = if selected {
            theme::strong(13.5)
        } else {
            theme::font(13.5)
        };
        let mut job = egui::text::LayoutJob::simple_singleline(label.to_string(), font, fg);
        job.wrap = egui::text::TextWrapping::truncate_at_width(text_w);
        let g = p.layout_job(job);
        elided = g.elided;
        let text_clip = Rect::from_min_max(
            pos2(x, rect.top()),
            pos2((rect.right() - right_pad).max(x), rect.bottom()),
        );
        p.with_clip_rect(text_clip)
            .galley(pos2(x, y - g.size().y / 2.0), g, fg);
        if selected {
            Icon::Check.paint(
                p,
                pos2(rect.right() - 14.0, y),
                13.0,
                if enabled { ACCENT_HI } else { TEXT3 },
            );
        }
        ring(ui, &resp, r);
    }
    if elided {
        resp.on_hover_text(label)
    } else {
        resp
    }
}

/// A one-line text field in the window's look.
pub fn text_field(
    ui: &mut Ui,
    value: &mut String,
    hint: &str,
    width: f32,
    limit: usize,
) -> Response {
    let r = ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(egui::RichText::new(hint).color(TEXT3))
            .char_limit(limit)
            .desired_width(width)
            .margin(Margin::symmetric(10, 7))
            .background_color(FIELD),
    );
    let enabled = ui.is_enabled();
    let foc = theme::anim(ui.ctx(), r.id.with("foc"), enabled && r.has_focus());
    let hot = theme::anim(ui.ctx(), r.id.with("hot"), enabled && r.hovered());
    if hot > 0.01 {
        ui.painter().rect_stroke(
            r.rect,
            6.0,
            Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), hot)),
            StrokeKind::Inside,
        );
    }
    if foc > 0.01 {
        fx::glow(
            ui.painter(),
            r.rect,
            6.0,
            ACCENT.gamma_multiply(0.26 * foc),
            8.0,
        );
        ui.painter().rect_stroke(
            r.rect,
            6.0,
            Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.62 * foc)),
            StrokeKind::Inside,
        );
    }
    if r.has_focus() && pad_mode(ui.ctx()) {
        // Release egui's horizontal-arrow lock while navigating by controller so D-pad
        // Left/Right moves between adjacent fields instead of trapping focus in the caret.
        ui.memory_mut(|m| m.set_focus_lock_filter(r.id, EventFilter::default()));
    }
    nav::register_with(
        ui,
        &r,
        NavFlags {
            locks_horizontal: !pad_mode(ui.ctx()),
            locks_vertical: false,
        },
    );
    scroll_focused_into_view(ui, &r);
    r
}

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
    let mut shapes = vec![
        egui::Shadow {
            offset: [0, 6],
            blur: 22,
            spread: 0,
            color: Color32::from_black_alpha(70),
        }
        .as_shape(rect, r)
        .into(),
        egui::Shape::rect_filled(rect, r, CARD),
    ];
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
        let mut out = None;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            out = Some(right(ui));
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_max_width(ui.available_width().max(0.0));
                left(ui);
            });
        });
        out.unwrap()
    })
    .inner
}

/// A setting: its name and what it does on the left, its control on the right.
pub fn setting<R>(ui: &mut Ui, title: &str, detail: &str, control: impl FnOnce(&mut Ui) -> R) -> R {
    let mut out = None;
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
            out = Some(ui.push_id(("setting", title), |ui| control(ui)).inner);
        });
    });
    out.unwrap()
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

/// A filter pill with an optional count.
pub fn chip(ui: &mut Ui, label: &str, count: Option<usize>, selected: bool) -> Response {
    let enabled = ui.is_enabled();
    let font = theme::strong(13.0);
    let g = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, Color32::PLACEHOLDER);
    let cg = count.map(|n| {
        ui.painter()
            .layout_no_wrap(n.to_string(), theme::font(12.0), Color32::PLACEHOLDER)
    });
    let w = g.size().x + 26.0 + cg.as_ref().map_or(0.0, |c| c.size().x + 8.0);
    let id = ui.make_persistent_id(("chip", label));
    let (rect, _) = ui.allocate_exact_size(vec2(w, 30.0), Sense::hover());
    let resp = ui.interact(rect, id, Sense::click());
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    let t = theme::anim(ui.ctx(), resp.id.with("sel"), selected);
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("hot"),
        enabled && (resp.hovered() || focused(&resp)),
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
    let g = if max_w.is_finite() {
        let mut job = egui::text::LayoutJob::simple_singleline(
            text.to_string(),
            theme::strong(11.0),
            Color32::WHITE,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width((max_w - 14.0).max(20.0));
        p.layout_job(job)
    } else {
        p.layout_no_wrap(text.to_string(), theme::strong(11.0), Color32::WHITE)
    };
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
        let mut prev = c + vec2((head - sweep).cos(), (head - sweep).sin()) * r;
        for k in 1..=SEGS {
            let frac = k as f32 / SEGS as f32;
            let a = head - sweep * (1.0 - frac);
            let cur = c + vec2(a.cos(), a.sin()) * r;
            p.line_segment(
                [prev, cur],
                Stroke::new(sw, color.gamma_multiply(frac.powf(1.6))),
            );
            prev = cur;
        }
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
