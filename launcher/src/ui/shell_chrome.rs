//! Unified Shell Chrome shared between out-of-game (idle) and in-game (zoom-out overlay)
//! modes so PeerParty feels like one continuous, cohesive interface.

use eframe::egui::{self, Color32, CornerRadius, Margin, Rect, Response, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::host::pad::Style;
use crate::t;
use crate::ui::fx;
use crate::ui::icons::{self, Glyph, Icon};
use crate::ui::shared;
use crate::ui::theme::{self, ACCENT, ACCENT_HI, BAD, CARD, CARD_HI, FIELD, GOOD, R_MD, SIDEBAR, TEXT, TEXT2, TEXT3, VIOLET, WARN};
use crate::ui::widgets;

pub const TOP_BAR_H: f32 = 52.0;
pub const BOTTOM_BAR_H: f32 = 34.0;

/// Paints the unified 52px top bar backdrop with subtle ambient lighting and a bottom hairline.
pub fn top_bar_backdrop(ui: &egui::Ui, rect: Rect, alpha: u8) {
    let p = ui.painter();
    let fill = Color32::from_rgba_unmultiplied(SIDEBAR.r(), SIDEBAR.g(), SIDEBAR.b(), alpha);
    p.rect_filled(rect, 0.0, fill);
    if alpha >= 180 {
        fx::light(p, rect.left_top() + vec2(90.0, 26.0), vec2(340.0, 92.0), ACCENT.gamma_multiply(0.11));
        fx::light(p, rect.right_top() + vec2(-120.0, 26.0), vec2(260.0, 84.0), theme::VIOLET.gamma_multiply(0.06));
    }
    p.rect_filled(Rect::from_min_max(pos2(rect.left(), rect.bottom() - 1.0), rect.right_bottom()), 0.0, theme::line());
}

/// Renders the left-side PeerParty brand mark + title (with a live green indicator
/// badged onto the mark when in-session so its width stays pixel-identical between idle
/// and active sessions and navigation tabs never shift).
pub fn brand_header(ui: &mut egui::Ui, title: &str, live_session: bool) {
    let (mr, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
    shared::brand_mark(ui.painter(), mr);
    if live_session {
        let dot = mr.right_bottom() - vec2(3.5, 3.5);
        ui.painter().circle_filled(dot, 5.2, SIDEBAR);
        fx::dot(ui.painter(), dot, 3.6, GOOD);
    }
    let display = if title.is_empty() { "PeerParty" } else { title };
    ui.add(egui::Label::new(RichText::new(display).font(theme::strong(15.5)).color(TEXT)).truncate());
}

/// Tracks a horizontal row of top-bar tabs so the active glassmorphic pill and glowing
/// bottom accent bar glide smoothly between tabs on switch (matching `widgets::segmented`).
pub struct TabStrip {
    id: egui::Id,
    bg_slot: egui::layers::ShapeIdx,
    origin_x: Option<f32>,
    active_rect: Option<Rect>,
}

impl TabStrip {
    /// Reserves a background painter slot before laying out `tab_pill_in_strip` items.
    pub fn begin(ui: &mut egui::Ui, id_salt: impl std::hash::Hash + std::fmt::Debug) -> Self {
        Self {
            id: ui.make_persistent_id(id_salt),
            bg_slot: ui.painter().add(egui::Shape::Noop),
            origin_x: None,
            active_rect: None,
        }
    }

    /// Paints the smoothly sliding active tab pill behind the tab labels and its glowing
    /// bottom accent bar in front.
    pub fn finish(self, ui: &mut egui::Ui) {
        let (Some(origin_x), Some(target)) = (self.origin_x, self.active_rect) else {
            return;
        };
        let dt = if theme::effects() { 0.16 } else { 0.0 };
        let rel_x = ui.ctx().animate_value_with_time(self.id.with("x"), target.min.x - origin_x, dt);
        let pw = ui.ctx().animate_value_with_time(self.id.with("w"), target.width(), dt);
        let pill = Rect::from_min_size(pos2(origin_x + rel_x, target.min.y), vec2(pw.max(0.0), target.height()));
        let radius = CornerRadius::same(8);
        let top_hi = Rect::from_min_size(pill.min + vec2(6.0, 1.0), vec2((pill.width() - 12.0).max(0.0), 1.0));
        let bg_shapes = vec![
            egui::Shape::rect_filled(pill, radius, ACCENT.gamma_multiply(0.24)),
            egui::Shape::rect_stroke(pill, radius, Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.55)), StrokeKind::Inside),
            egui::Shape::rect_filled(top_hi, 0.5, Color32::from_white_alpha(44)),
        ];
        ui.painter().set(self.bg_slot, egui::Shape::Vec(bg_shapes));

        let p = ui.painter();
        let ind_w = (pill.width() - 18.0).clamp(12.0, 28.0);
        let ind = Rect::from_center_size(pos2(pill.center().x, pill.bottom() - 2.0), vec2(ind_w, 2.5));
        fx::glow(p, ind, 1.25, ACCENT.gamma_multiply(0.55), 6.0);
        p.rect_filled(ind, 1.25, ACCENT_HI);
    }
}

/// Renders a unified top-bar navigation tab pill inside a [`TabStrip`] whose active
/// glassmorphic highlight glides smoothly between tabs.
pub fn tab_pill_in_strip(
    ui: &mut egui::Ui,
    strip: &mut TabStrip,
    icon: Option<Icon>,
    label: &str,
    badge: Option<&str>,
    warn_badge: bool,
    active: bool,
) -> Response {
    let resp = tab_pill_inner(ui, icon, label, badge, warn_badge, active);
    strip.origin_x.get_or_insert(resp.rect.min.x);
    if active {
        strip.active_rect = Some(resp.rect);
    }
    resp
}

fn tab_pill_inner(
    ui: &mut egui::Ui,
    icon: Option<Icon>,
    label: &str,
    badge: Option<&str>,
    warn_badge: bool,
    active: bool,
) -> Response {
    let id = ui.make_persistent_id(("shell-tab-pill", label));
    let enabled = ui.is_enabled();
    let preliminary_fg = if !enabled && !active {
        TEXT3
    } else if active {
        Color32::WHITE
    } else if warn_badge && badge.is_some() {
        WARN
    } else {
        TEXT2
    };
    let label_gal = ui.painter().layout_no_wrap(label.to_string(), theme::strong(12.5), preliminary_fg);
    let badge_gal = badge.map(|b| {
        let col = if !enabled && !active {
            TEXT3
        } else if active {
            Color32::WHITE
        } else if warn_badge {
            WARN
        } else {
            TEXT2
        };
        ui.painter().layout_no_wrap(b.to_string(), theme::strong(10.5), col)
    });
    let icon_w = if icon.is_some() { 18.0 } else { 0.0 };
    let badge_w = badge_gal.as_ref().map_or(0.0, |g| g.size().x + 14.0);
    let pad_x = 11.0;
    let w = pad_x * 2.0 + icon_w + label_gal.size().x + badge_w;
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, _) = ui.allocate_exact_size(vec2(w, 32.0), Sense::hover());
    let resp = ui.interact(rect, id, sense);
    let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let hov = theme::anim(ui.ctx(), id.with("h"), enabled && (resp.hovered() || widgets::is_focused(&resp)));
    let press = theme::anim(ui.ctx(), id.with("d"), enabled && resp.is_pointer_button_down_on());

    let p = ui.painter();
    let radius = CornerRadius::same(8);
    if !active && (hov > 0.01 || press > 0.01) {
        p.rect_filled(rect, radius, CARD_HI.gamma_multiply((hov * 0.85 + press * 0.15).min(1.0)));
        p.rect_stroke(rect, radius, Stroke::new(1.0, theme::line_strong().gamma_multiply(hov)), StrokeKind::Inside);
    }

    let mut x = rect.left() + pad_x;
    let y = rect.center().y + 0.6 * press;
    let fg = if enabled && !active && hov > 0.01 && !(warn_badge && badge.is_some()) {
        theme::mix(preliminary_fg, TEXT, hov)
    } else {
        preliminary_fg
    };
    if let Some(ic) = icon {
        ic.paint(p, pos2(x + 6.5, y), 13.5, if active { ACCENT_HI } else { fg });
        x += icon_w;
    }
    let label_gal = if fg == preliminary_fg {
        label_gal
    } else {
        ui.painter().layout_no_wrap(label.to_string(), theme::strong(12.5), fg)
    };
    p.galley(pos2(x, y - label_gal.size().y * 0.5), label_gal, fg);
    if let Some(bg) = badge_gal {
        let bx = rect.right() - pad_x - bg.size().x - 8.0;
        let br = Rect::from_min_size(pos2(bx, y - 8.5), vec2(bg.size().x + 8.0, 17.0));
        let bfill = if active {
            ACCENT.gamma_multiply(0.35)
        } else if warn_badge {
            WARN.gamma_multiply(0.18)
        } else {
            CARD_HI
        };
        p.rect_filled(br, CornerRadius::same(6), bfill);
        p.galley(br.center() - bg.size() * 0.5, bg, Color32::WHITE);
    }
    if enabled {
        widgets::ring(ui, &resp, 8.0);
    }
    resp
}

/// Renders a vertical subtle separator inside the top bar (separating session tabs from
/// global launcher tabs).
pub fn top_bar_divider(ui: &mut egui::Ui) {
    top_bar_divider_h(ui, 22.0);
}

/// Renders a vertical subtle separator of height `h` for compact horizontal toolbars or text bars.
pub fn top_bar_divider_h(ui: &mut egui::Ui, h: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(9.0, h), Sense::hover());
    ui.painter().rect_filled(Rect::from_center_size(r.center(), vec2(1.0, (h - 4.0).max(8.0))), 0.0, theme::line_strong());
}

/// Renders a sleek capsule status pill on the right of the top bar (e.g. `2P · 60 FPS`,
/// `Room AB12`, or `v1.5.4`).
pub fn status_pill(ui: &mut egui::Ui, text: &str, dot: Option<Color32>, clickable: bool) -> Response {
    let gal = ui.painter().layout_no_wrap(text.to_string(), theme::strong(11.5), TEXT);
    let dot_w = if dot.is_some() { 12.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(gal.size().x + dot_w + 18.0, 26.0), if clickable { Sense::click() } else { Sense::hover() });
    let resp = if clickable { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let hot = if clickable { theme::anim(ui.ctx(), resp.id.with("h"), resp.hovered() || widgets::is_focused(&resp)) } else { 0.0 };
    let press = if clickable { theme::anim(ui.ctx(), resp.id.with("d"), resp.is_pointer_button_down_on()) } else { 0.0 };
    let fill = theme::mix(theme::mix(CARD, CARD_HI, hot), CARD, 0.35 * press);
    let base_border = if clickable && dot == Some(GOOD) { GOOD.gamma_multiply(0.55) } else { theme::line() };
    let border = theme::mix(base_border, theme::line_strong(), hot);
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(13), fill);
    let top_hi = Rect::from_min_size(rect.min + vec2(10.0, 1.0), vec2((rect.width() - 20.0).max(0.0), 1.0));
    p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((14.0 + 10.0 * hot * (1.0 - 0.4 * press)) as u8));
    p.rect_stroke(rect, CornerRadius::same(13), Stroke::new(1.0, border), StrokeKind::Inside);
    let mut x = rect.left() + 9.0;
    let y = rect.center().y + 0.6 * press;
    if let Some(col) = dot {
        fx::dot(p, pos2(x + 3.0, y), 3.2, col);
        x += dot_w;
    }
    p.galley(pos2(x, y - gal.size().y * 0.5), gal, TEXT);
    if clickable {
        widgets::ring(ui, &resp, 13.0);
    }
    resp
}

/// Measures the exact rendered pixel width of a [`status_pill`] using `egui`'s font galley.
pub fn status_pill_width(ui: &egui::Ui, text: &str, has_dot: bool) -> f32 {
    let gal = ui.painter().layout_no_wrap(text.to_string(), theme::strong(11.5), TEXT);
    (gal.size().x + if has_dot { 12.0 } else { 0.0 } + 18.0).ceil()
}

/// Measures the exact rendered pixel width of a [`gamepad_pill`] using `egui`'s font galley.
pub fn gamepad_pill_width(ui: &egui::Ui, count: usize) -> f32 {
    let gal = ui.painter().layout_no_wrap(count.to_string(), theme::strong(11.5), TEXT);
    (15.0 + gal.size().x + 18.0).ceil()
}

/// Decides which right-side idle top-bar pills fit in `avail_w` (after window controls)
/// using exact measured `egui` galley widths so 1280×800 handhelds, CJK, verbose locales,
/// and `PEERPARTY_UI_SCALE` never clip or hide pills prematurely.
/// Priority: interactive Room pill > Gamepad count pill > informational Version pill.
/// Returns `(show_version, show_gamepad, show_room)`.
pub fn fit_idle_top_bar_pills(avail_w: f32, ver_w: f32, pad_w: Option<f32>, room_w: Option<f32>, gap: f32) -> (bool, bool, bool) {
    let mut rem = avail_w;
    let mut placed = false;
    let mut take = |w: f32| -> bool {
        let need = if placed { w + gap } else { w };
        if rem >= need {
            rem -= need;
            placed = true;
            true
        } else {
            false
        }
    };
    let show_room = room_w.is_some_and(&mut take);
    let show_gamepad = pad_w.is_some_and(&mut take);
    let show_version = take(ver_w);
    (show_version, show_gamepad, show_room)
}

/// Formats the in-session top-bar status pill (`"{game} · 2P · 60 FPS"` or compact
/// `"2P · 60 FPS"`) using actual measured `egui` galley widths so CJK titles, verbose
/// locales, and `PEERPARTY_UI_SCALE` never overflow or crowd the 6 session tabs.
/// Returns `None` if even the compact core pill exceeds `max_pill_w`.
pub fn fit_session_status(ui: &egui::Ui, game_name: &str, player_count: usize, avg_fps: f32, max_pill_w: f32) -> Option<String> {
    let core = if avg_fps >= 1.0 {
        format!("{player_count}P · {avg_fps:.0} FPS")
    } else {
        format!("{player_count}P")
    };
    if status_pill_width(ui, &core, true) > max_pill_w {
        return None;
    }
    let trimmed = game_name.trim();
    if trimmed.is_empty() {
        return Some(core);
    }
    let full = format!("{trimmed} · {core}");
    if status_pill_width(ui, &full, true) <= max_pill_w {
        return Some(full);
    }
    // Binary-search the longest Unicode prefix + "…" that fits within `max_pill_w`.
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() < 4 {
        return Some(core);
    }
    let mut lo = 4usize;
    let mut hi = chars.len().saturating_sub(1);
    let mut best: Option<String> = None;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let prefix: String = chars[..mid].iter().collect();
        let prefix = prefix.trim_end();
        if prefix.is_empty() {
            lo = mid + 1;
            continue;
        }
        let cand = format!("{prefix}… · {core}");
        if status_pill_width(ui, &cand, true) <= max_pill_w {
            best = Some(cand);
            lo = mid + 1;
        } else {
            if mid == 0 {
                break;
            }
            hi = mid - 1;
        }
    }
    Some(best.unwrap_or(core))
}

/// Renders a compact capsule showing the number of connected controllers in the top bar.
pub fn gamepad_pill(ui: &mut egui::Ui, count: usize, pad_active: bool) -> Response {
    let label = count.to_string();
    let fg = if pad_active { TEXT } else { TEXT2 };
    let gal = ui.painter().layout_no_wrap(label, theme::strong(11.5), fg);
    let icon_w = 15.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(icon_w + gal.size().x + 18.0, 26.0), Sense::hover());
    let p = ui.painter();
    let fill = if pad_active { theme::mix(CARD, ACCENT, 0.14) } else { CARD };
    let border = if pad_active { ACCENT_HI.gamma_multiply(0.45) } else { theme::line() };
    p.rect_filled(rect, CornerRadius::same(13), fill);
    let top_hi = Rect::from_min_size(rect.min + vec2(10.0, 1.0), vec2((rect.width() - 20.0).max(0.0), 1.0));
    p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(if pad_active { 24 } else { 14 }));
    p.rect_stroke(rect, CornerRadius::same(13), Stroke::new(1.0, border), StrokeKind::Inside);
    let icon_col = if pad_active { ACCENT_HI } else { TEXT2 };
    Icon::Gamepad.paint(p, pos2(rect.left() + 14.0, rect.center().y), 12.5, icon_col);
    p.galley(pos2(rect.left() + 24.0, rect.center().y - gal.size().y * 0.5), gal, fg);
    resp
}

/// Actions emitted by the custom integrated title-bar window controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowChromeAction {
    Minimize,
    ToggleMaximize,
    Close,
}

/// Renders sleek native-style Minimize, Maximize/Restore, and Close controls inside a
/// `right_to_left` top-bar layout (so Close sits at the far right edge).
pub fn window_controls(ui: &mut egui::Ui, maximized: bool) -> Option<WindowChromeAction> {
    let mut act = None;
    let btn_size = vec2(36.0, 30.0);
    let radius = CornerRadius::same(7);

    // 1. Close (far right)
    let (r, _) = ui.allocate_exact_size(btn_size, Sense::hover());
    let resp = ui.interact(r, ui.make_persistent_id("win-close"), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t!("shell.win_close"));
    let hov = theme::anim(ui.ctx(), resp.id.with("h"), resp.hovered() || widgets::is_focused(&resp));
    let press = theme::anim(ui.ctx(), resp.id.with("d"), resp.is_pointer_button_down_on());
    let p = ui.painter();
    if hov > 0.01 || press > 0.01 {
        let fill = theme::mix(BAD.gamma_multiply(0.88 * hov), BAD, press);
        p.rect_filled(r, radius, fill);
    }
    let c = r.center() + vec2(0.0, 0.6 * press);
    let fg = theme::mix(TEXT2, Color32::WHITE, hov.max(press));
    let d = 4.5;
    p.line_segment([pos2(c.x - d, c.y - d), pos2(c.x + d, c.y + d)], Stroke::new(1.4, fg));
    p.line_segment([pos2(c.x + d, c.y - d), pos2(c.x - d, c.y + d)], Stroke::new(1.4, fg));
    widgets::ring_only(ui, &resp, 7.0);
    if resp.clicked() {
        act = Some(WindowChromeAction::Close);
    }

    // 2. Maximize / Restore
    let (r, _) = ui.allocate_exact_size(btn_size, Sense::hover());
    let resp = ui.interact(r, ui.make_persistent_id("win-max"), Sense::click());
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(if maximized { t!("shell.win_restore") } else { t!("shell.win_maximize") });
    let hov = theme::anim(ui.ctx(), resp.id.with("h"), resp.hovered() || widgets::is_focused(&resp));
    let press = theme::anim(ui.ctx(), resp.id.with("d"), resp.is_pointer_button_down_on());
    let p = ui.painter();
    if hov > 0.01 || press > 0.01 {
        p.rect_filled(r, radius, theme::mix(CARD_HI, theme::CARD_HOVER, press).gamma_multiply(hov.max(press)));
    }
    let c = r.center() + vec2(0.0, 0.6 * press);
    let fg = theme::mix(TEXT2, TEXT, hov.max(press));
    if maximized {
        // Overlapping double-square restore glyph
        let front = Rect::from_center_size(c + vec2(-1.2, 1.2), vec2(8.0, 8.0));
        let back = Rect::from_center_size(c + vec2(1.2, -1.2), vec2(8.0, 8.0));
        p.line_segment([pos2(back.left(), back.top()), pos2(back.right(), back.top())], Stroke::new(1.3, fg));
        p.line_segment([pos2(back.right(), back.top()), pos2(back.right(), back.bottom())], Stroke::new(1.3, fg));
        p.rect_stroke(front, 1.5, Stroke::new(1.3, fg), StrokeKind::Middle);
    } else {
        p.rect_stroke(Rect::from_center_size(c, vec2(9.0, 9.0)), 1.5, Stroke::new(1.3, fg), StrokeKind::Middle);
    }
    widgets::ring_only(ui, &resp, 7.0);
    if resp.clicked() {
        act = Some(WindowChromeAction::ToggleMaximize);
    }

    // 3. Minimize
    let (r, _) = ui.allocate_exact_size(btn_size, Sense::hover());
    let resp = ui.interact(r, ui.make_persistent_id("win-min"), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t!("shell.win_minimize"));
    let hov = theme::anim(ui.ctx(), resp.id.with("h"), resp.hovered() || widgets::is_focused(&resp));
    let press = theme::anim(ui.ctx(), resp.id.with("d"), resp.is_pointer_button_down_on());
    let p = ui.painter();
    if hov > 0.01 || press > 0.01 {
        p.rect_filled(r, radius, theme::mix(CARD_HI, theme::CARD_HOVER, press).gamma_multiply(hov.max(press)));
    }
    let c = r.center() + vec2(0.0, 0.6 * press);
    let fg = theme::mix(TEXT2, TEXT, hov.max(press));
    p.line_segment([pos2(c.x - 5.0, c.y + 0.5), pos2(c.x + 5.0, c.y + 0.5)], Stroke::new(1.4, fg));
    widgets::ring_only(ui, &resp, 7.0);
    if resp.clicked() {
        act = Some(WindowChromeAction::Minimize);
    }

    act
}

/// Renders the primary luminous `▶ Resume` CTA button in the in-game top bar.
pub fn resume_button(ui: &mut egui::Ui, label: &str) -> Response {
    let gal = ui.painter().layout_no_wrap(label.to_string(), theme::strong(12.5), Color32::WHITE);
    let id = ui.make_persistent_id(("shell-resume", label));
    let (rect, _) = ui.allocate_exact_size(vec2(gal.size().x + 24.0, 32.0), Sense::hover());
    let resp = ui.interact(rect, id, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hot = theme::anim(ui.ctx(), resp.id.with("h"), resp.hovered() || widgets::is_focused(&resp));
    let press = theme::anim(ui.ctx(), resp.id.with("d"), resp.is_pointer_button_down_on());
    let p = ui.painter();
    fx::glow(p, rect, 8.0, ACCENT.gamma_multiply((0.20 + 0.25 * hot) * (1.0 - 0.35 * press)), (9.0 + 6.0 * hot) * (1.0 - 0.4 * press));
    let a = theme::mix(theme::mix(ACCENT, ACCENT_HI, 0.32 * hot), theme::BG, 0.14 * press);
    let b = theme::mix(theme::mix(theme::mix(ACCENT, VIOLET, 0.45), ACCENT_HI, 0.2 * hot), theme::BG, 0.14 * press);
    fx::gradient(p, rect, 8.0, false, &[(0.0, a), (1.0, b)]);
    let top_hi = Rect::from_min_size(rect.min + vec2(4.0, 1.0), vec2((rect.width() - 8.0).max(0.0), 1.0));
    p.rect_filled(top_hi, 1.0, Color32::from_white_alpha((76.0 * (1.0 - 0.45 * press)) as u8));
    p.galley(rect.center() - gal.size() * 0.5 + vec2(0.0, 0.8 * press), gal, Color32::WHITE);
    widgets::ring(ui, &resp, 8.0);
    resp
}

/// Renders a refined elevated card with an optional icon + section title header,
/// matching `widgets::card_with`'s glass sheen, subtle shadow, and specular top hairline.
pub fn section_card(ui: &mut egui::Ui, title: Option<&str>, icon: Option<Icon>, body: impl FnOnce(&mut egui::Ui)) {
    let draw = |ui: &mut egui::Ui| {
        let bg = ui.painter().add(egui::Shape::Noop);
        let out = egui::Frame::new()
            .corner_radius(CornerRadius::same(R_MD))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if let Some(title) = title {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if let Some(ic) = icon {
                            let (r, _) = ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
                            ic.paint(ui.painter(), r.center(), 13.5, TEXT2);
                        }
                        ui.label(RichText::new(title).font(theme::strong(12.5)).color(TEXT2));
                    });
                    ui.add_space(6.0);
                }
                body(ui);
            });
        let rect = out.response.rect;
        let r = R_MD as f32;
        let top_hi = Rect::from_min_size(rect.min + vec2(r, 1.0), vec2((rect.width() - 2.0 * r).max(0.0), 1.0));
        let shapes = vec![
            egui::Shadow { offset: [0, 3], blur: 12, spread: 0, color: Color32::from_black_alpha(46) }.as_shape(rect, r).into(),
            egui::Shape::rect_filled(rect, r, CARD),
            fx::gradient_shape(rect, r, true, &[(0.0, Color32::from_white_alpha(12)), (0.28, Color32::TRANSPARENT)]),
            egui::Shape::rect_filled(top_hi, 0.5, Color32::from_white_alpha(20)),
            egui::Shape::rect_stroke(rect, r, Stroke::new(1.0, theme::line()), StrokeKind::Inside),
        ];
        ui.painter().set(bg, egui::Shape::Vec(shapes));
    };
    if let Some(title) = title {
        ui.push_id(("section-card", title), draw);
    } else {
        draw(ui);
    }
}

/// Compact pill toggle button unified with `widgets.rs` hover/press physics, specular
/// highlights, disabled states, and keyboard/gamepad focus rings.
pub fn pill_button(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    let resp = pill_button_resp(ui, label, active);
    ui.is_enabled() && resp.clicked()
}

/// Like `pill_button`, returning the full `Response` so callers can request focus or attach tooltips.
pub fn pill_button_resp(ui: &mut egui::Ui, label: &str, active: bool) -> Response {
    let enabled = ui.is_enabled();
    let gal = ui.painter().layout_no_wrap(label.to_string(), theme::strong(11.5), TEXT);
    let (rect, resp) = ui.allocate_exact_size(vec2(gal.size().x + 18.0, 26.0), if enabled { Sense::click() } else { Sense::hover() });
    let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    if enabled {
        crate::ui::nav::register(ui, &resp);
        widgets::scroll_focused_into_view(ui, &resp);
    }
    if ui.is_rect_visible(rect) {
        let hot = theme::anim(ui.ctx(), resp.id.with("h"), enabled && (resp.hovered() || widgets::is_focused(&resp)));
        let press = theme::anim(ui.ctx(), resp.id.with("d"), enabled && resp.is_pointer_button_down_on());
        let p = ui.painter();
        let r = 7.0;
        let fg = if !enabled {
            p.rect_filled(rect, r, CARD_HI);
            p.rect_stroke(rect, r, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
            TEXT3
        } else if active {
            fx::glow(p, rect, r, ACCENT.gamma_multiply((0.18 + 0.22 * hot) * (1.0 - 0.35 * press)), 7.0 + 4.0 * hot);
            let a = theme::mix(theme::mix(ACCENT, ACCENT_HI, 0.30 * hot), theme::BG, 0.14 * press);
            let b = theme::mix(theme::mix(theme::mix(ACCENT, VIOLET, 0.40), ACCENT_HI, 0.18 * hot), theme::BG, 0.14 * press);
            fx::gradient(p, rect, r, false, &[(0.0, a), (1.0, b)]);
            let top_hi = Rect::from_min_size(rect.min + vec2(4.0, 1.0), vec2((rect.width() - 8.0).max(0.0), 1.0));
            p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((58.0 * (1.0 - 0.45 * press)) as u8));
            Color32::WHITE
        } else {
            let base = theme::mix(CARD_HI, theme::CARD_HOVER, hot);
            p.rect_filled(rect, r, theme::mix(base, CARD, 0.35 * press));
            let top_hi = Rect::from_min_size(rect.min + vec2(4.0, 1.0), vec2((rect.width() - 8.0).max(0.0), 1.0));
            p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((14.0 + 10.0 * hot) as u8));
            p.rect_stroke(rect, r, Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), hot)), StrokeKind::Inside);
            theme::mix(TEXT2, TEXT, hot.max(0.65))
        };
        let gal = if fg == TEXT { gal } else { p.layout_no_wrap(label.to_string(), theme::strong(11.5), fg) };
        p.galley(rect.center() - gal.size() * 0.5 + vec2(0.0, 0.6 * press), gal, fg);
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
    let gal = ui.painter().layout_no_wrap(label.to_string(), theme::strong(12.0), TEXT);
    let (rect, resp) = ui.allocate_exact_size(vec2(gal.size().x + 20.0, 28.0), if enabled { Sense::click() } else { Sense::hover() });
    let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    if enabled {
        crate::ui::nav::register(ui, &resp);
        widgets::scroll_focused_into_view(ui, &resp);
    }
    if ui.is_rect_visible(rect) {
        let hot = theme::anim(ui.ctx(), resp.id.with("h"), enabled && (resp.hovered() || widgets::is_focused(&resp)));
        let press = theme::anim(ui.ctx(), resp.id.with("d"), enabled && resp.is_pointer_button_down_on());
        let p = ui.painter();
        let r = 7.0;
        let fg = if !enabled {
            p.rect_stroke(rect, r, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
            TEXT3
        } else if armed {
            fx::glow(p, rect, r, BAD.gamma_multiply((0.24 + 0.24 * hot) * (1.0 - 0.35 * press)), 8.0 + 4.0 * hot);
            let fill = theme::mix(theme::mix(BAD, Color32::WHITE, 0.12 * hot), theme::BG, 0.16 * press);
            p.rect_filled(rect, r, fill);
            let top_hi = Rect::from_min_size(rect.min + vec2(4.0, 1.0), vec2((rect.width() - 8.0).max(0.0), 1.0));
            p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((64.0 * (1.0 - 0.45 * press)) as u8));
            Color32::WHITE
        } else {
            p.rect_filled(rect, r, BAD.gamma_multiply(0.12 + 0.12 * hot + 0.12 * press));
            p.rect_stroke(rect, r, Stroke::new(1.0, BAD.gamma_multiply(0.45 + 0.38 * hot)), StrokeKind::Inside);
            theme::mix(BAD, Color32::WHITE, 0.15 * hot)
        };
        let gal = if fg == TEXT { gal } else { p.layout_no_wrap(label.to_string(), theme::strong(12.0), fg) };
        p.galley(rect.center() - gal.size() * 0.5 + vec2(0.0, 0.6 * press), gal, fg);
        if enabled {
            widgets::ring_only(ui, &resp, r);
        }
    }
    resp
}

/// Sleek rounded telemetry meter bar with smooth animated fill and specular highlight.
pub fn meter_bar(ui: &mut egui::Ui, label: &str, value: &str, frac: f32, color: Color32) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).font(theme::font(11.5)).color(TEXT2));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(value).font(theme::strong(11.5)).color(TEXT));
        });
    });
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 7.0), Sense::hover());
    let anim_frac = ui.ctx().animate_value_with_time(resp.id.with(label), frac.clamp(0.0, 1.0), if theme::effects() { 0.22 } else { 0.0 });
    let p = ui.painter();
    p.rect_filled(r, 3.5, FIELD);
    p.rect_stroke(r, 3.5, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
    let fill_w = (r.width() * anim_frac).max(0.0);
    if fill_w > 1.0 {
        let fill = Rect::from_min_size(r.min, vec2(fill_w, r.height()));
        if color == WARN || color == BAD {
            fx::glow(p, fill, 3.5, color.gamma_multiply(0.28), 6.0);
        }
        p.rect_filled(fill, 3.5, color);
        let hi = Rect::from_min_size(fill.min + vec2(2.0, 1.0), vec2((fill.width() - 4.0).max(0.0), 1.0));
        p.rect_filled(hi, 0.5, Color32::from_white_alpha(52));
    }
}

/// Compact 60-sample FPS sparkline with target reference hairline, smooth filled area,
/// live endpoint indicator, and interactive pointer-hover OR gamepad/keyboard Left/Right
/// sample scrubbing. `sample_secs` is the interval between consecutive samples.
pub fn sparkline(ui: &mut egui::Ui, samples: &[f32], target_fps: f32, sample_secs: f32, color: Color32, height: f32) -> Response {
    let sense = if samples.len() >= 2 { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), sense);
    let resp = if samples.len() >= 2 { resp.on_hover_cursor(egui::CursorIcon::Crosshair) } else { resp };
    crate::ui::nav::register_with(ui, &resp, crate::ui::nav::NavFlags { locks_horizontal: samples.len() >= 2, locks_vertical: false });
    widgets::scroll_focused_into_view(ui, &resp);
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let focused = widgets::is_focused(&resp);
    let p = ui.painter();
    p.rect_filled(rect, 6.0, FIELD);
    p.rect_stroke(
        rect,
        6.0,
        Stroke::new(1.0, if resp.hovered() || focused { theme::line_strong() } else { theme::line() }),
        StrokeKind::Inside,
    );

    if samples.len() < 2 {
        let mid_y = rect.center().y;
        p.line_segment([pos2(rect.left() + 8.0, mid_y), pos2(rect.right() - 8.0, mid_y)], Stroke::new(1.0, Color32::from_white_alpha(16)));
        return resp;
    }

    let n = samples.len();
    let scrub_id = resp.id.with("scrub");
    if resp.gained_focus() {
        ui.ctx().data_mut(|d| d.insert_temp(scrub_id, 0usize));
    } else if resp.lost_focus() {
        ui.ctx().data_mut(|d| d.remove_temp::<usize>(scrub_id));
    }
    if resp.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
        let (left, right, home, end) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::Home),
                i.key_pressed(egui::Key::End),
            )
        });
        let prev_ago = ui.ctx().data(|d| d.get_temp::<usize>(scrub_id)).unwrap_or(0).min(n - 1);
        let mut ago = prev_ago;
        if home {
            ago = n - 1;
        } else if end {
            ago = 0;
        } else {
            if left {
                ago = (ago + 1).min(n - 1);
            }
            if right {
                ago = ago.saturating_sub(1);
            }
        }
        if ago != prev_ago {
            widgets::mark_value_changed(ui.ctx());
        }
        ui.ctx().data_mut(|d| d.insert_temp(scrub_id, ago));
    }

    let target = target_fps.max(30.0);
    let max_sample = samples.iter().copied().fold(0.0f32, f32::max);
    let min_sample = samples.iter().copied().fold(f32::INFINITY, f32::min);
    let y_max = (max_sample * 1.12).max(target * 1.08).max(30.0);
    let inner = rect.shrink2(vec2(4.0, 4.0));
    let dx = inner.width() / (n.saturating_sub(1).max(1) as f32);

    // Subtle target-FPS reference hairline.
    let target_y = (inner.bottom() - (target / y_max).clamp(0.0, 1.0) * inner.height()).clamp(inner.top(), inner.bottom());
    p.line_segment([pos2(inner.left(), target_y), pos2(inner.right(), target_y)], Stroke::new(1.0, Color32::from_white_alpha(20)));

    let mut pts = Vec::with_capacity(n);
    for (i, &fps) in samples.iter().enumerate() {
        let x = inner.left() + i as f32 * dx;
        let y = (inner.bottom() - (fps / y_max).clamp(0.0, 1.0) * inner.height()).clamp(inner.top(), inner.bottom());
        pts.push(pos2(x, y));
    }

    // Translucent area fill rendered as convex trapezoids per segment (zero concave artifacts).
    let fill_col = color.gamma_multiply(0.18);
    for w in pts.windows(2) {
        let quad = vec![w[0], w[1], pos2(w[1].x, inner.bottom()), pos2(w[0].x, inner.bottom())];
        p.add(egui::Shape::convex_polygon(quad, fill_col, Stroke::NONE));
    }
    let hover_idx = resp
        .hover_pos()
        .filter(|pos| rect.contains(*pos))
        .map(|pos| (((pos.x - inner.left()) / dx.max(0.001)).round() as isize).clamp(0, (n - 1) as isize) as usize);
    let inspect_idx = hover_idx.or_else(|| {
        focused.then(|| {
            let ago = ui.ctx().data(|d| d.get_temp::<usize>(scrub_id)).unwrap_or(0).min(n - 1);
            n - 1 - ago
        })
    });
    let inspect_pt = inspect_idx.map(|idx| pts[idx]);
    let last_pt = pts.last().copied();
    p.add(egui::epaint::PathShape::line(pts, Stroke::new(1.6, color)));

    let dot_color_for = |fps: f32| {
        if fps < target * 0.65 {
            BAD
        } else if fps < target * 0.85 {
            WARN
        } else {
            color
        }
    };

    if let Some(last_pt) = last_pt {
        let last_fps = *samples.last().unwrap_or(&0.0);
        let dot_col = dot_color_for(last_fps);
        p.circle_filled(last_pt, 4.5, dot_col.gamma_multiply(0.28));
        p.circle_filled(last_pt, 2.5, dot_col);
    }

    if let (Some(idx), Some(pt)) = (inspect_idx, inspect_pt) {
        let fps = samples[idx];
        let dot_col = dot_color_for(fps);
        p.line_segment([pos2(pt.x, inner.top()), pos2(pt.x, inner.bottom())], Stroke::new(1.0, Color32::from_white_alpha(72)));
        p.circle_filled(pt, 5.5, dot_col.gamma_multiply(0.32));
        p.circle_filled(pt, 3.0, dot_col);
        p.circle_stroke(pt, 3.0, Stroke::new(1.0, Color32::WHITE));

        // Floating tooltip on the Tooltip layer so it never clips outside the 30px sparkline.
        // Gate on `ui.opacity()` so the tooltip doesn't pop in at 100% alpha during panel fades.
        if ui.opacity() > 0.85 {
            let step = sample_secs.max(0.05);
            let ago = if idx + 1 >= n {
                t!("shell.now").to_string()
            } else {
                format!("-{:.1}s", (n - 1 - idx) as f32 * step)
            };
            let label = if fps >= 0.5 {
                format!("{fps:.0} FPS · {:.1} ms · {ago}", 1000.0 / fps)
            } else {
                format!("0 FPS · {ago}")
            };
            let tp = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, resp.id.with("spark-tip")));
            let gal = tp.layout_no_wrap(label, theme::strong(10.5), TEXT);
            let screen = ui.ctx().content_rect();
            let tip_w = gal.size().x + 14.0;
            let tip_h = gal.size().y + 8.0;
            let tx = (pt.x - tip_w * 0.5).clamp(screen.left() + 6.0, (screen.right() - tip_w - 6.0).max(screen.left() + 6.0));
            let ty = if rect.top() - tip_h - 6.0 >= screen.top() + 4.0 {
                rect.top() - tip_h - 6.0
            } else {
                rect.bottom() + 6.0
            };
            let tr = Rect::from_min_size(pos2(tx, ty), vec2(tip_w, tip_h));
            tp.add(egui::Shadow { offset: [0, 3], blur: 10, spread: 0, color: Color32::from_black_alpha(120) }.as_shape(tr, 6.0));
            tp.rect_filled(tr, 6.0, CARD);
            tp.rect_stroke(tr, 6.0, Stroke::new(1.0, dot_col.gamma_multiply(0.75)), StrokeKind::Inside);
            tp.galley(tr.center() - gal.size() * 0.5, gal, TEXT);
        }
    } else if min_sample.is_finite() {
        let stat = format!("{min_sample:.0}–{max_sample:.0}");
        let gal = p.layout_no_wrap(stat, theme::font(9.5), TEXT2);
        let pill = Rect::from_min_size(pos2(inner.right() - gal.size().x - 8.0, inner.top()), vec2(gal.size().x + 6.0, gal.size().y + 2.0));
        p.rect_filled(pill, 3.0, Color32::from_rgba_unmultiplied(FIELD.r(), FIELD.g(), FIELD.b(), 200));
        p.galley(pill.center() - gal.size() * 0.5, gal, TEXT2);
    }

    widgets::ring(ui, &resp, 6.0);
    resp
}

/// Unified 34px bottom hint bar showing keycaps / controller glyphs on the left and a subtle
/// status readout on the right. Returns the number of hints that fit without clipping.
pub fn bottom_hint_bar(ui: &mut egui::Ui, hints: &[(Option<Glyph>, &str, &str)], style: Style, right: &str) -> usize {
    let r = ui.max_rect();
    let p = ui.painter();
    p.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(SIDEBAR.r(), SIDEBAR.g(), SIDEBAR.b(), 238));
    p.rect_filled(Rect::from_min_max(r.left_top(), pos2(r.right(), r.top() + 1.0)), 0.0, theme::line());

    let y = r.center().y;
    let right_gal = if !right.is_empty() && r.width() >= 540.0 {
        Some(p.layout_no_wrap(right.to_string(), theme::font(11.5), TEXT3))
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
        let lg = p.layout_no_wrap(label.to_string(), theme::font(11.5), TEXT2);
        let key_w = if let Some(g) = glyph {
            icons::glyph_width(g) + 6.0
        } else if !keycap.is_empty() {
            p.layout_no_wrap(keycap.to_string(), theme::strong(10.5), TEXT).size().x + 16.0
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
        } else if !keycap.is_empty() {
            let kg = p.layout_no_wrap(keycap.to_string(), theme::strong(10.5), TEXT);
            let kr = Rect::from_min_size(pos2(x, y - 9.0), vec2(kg.size().x + 10.0, 18.0));
            p.rect_filled(kr.translate(vec2(0.0, 1.0)), CornerRadius::same(4), Color32::from_black_alpha(70));
            p.rect_filled(kr, CornerRadius::same(4), CARD_HI);
            let khi = Rect::from_min_size(kr.min + vec2(3.0, 1.0), vec2((kr.width() - 6.0).max(0.0), 1.0));
            p.rect_filled(khi, 0.5, Color32::from_white_alpha(26));
            p.rect_stroke(kr, CornerRadius::same(4), Stroke::new(1.0, theme::line_strong()), StrokeKind::Inside);
            p.galley(kr.center() - kg.size() * 0.5, kg, TEXT);
            x = kr.right() + 6.0;
        }
        p.galley(pos2(x, y - lg.size().y * 0.5), lg.clone(), TEXT2);
        x += lg.size().x + 18.0;
        shown += 1;
    }

    if let Some(rg) = right_gal {
        p.galley(pos2(r.right() - 18.0 - rg.size().x, y - rg.size().y * 0.5), rg, TEXT3);
    }
    shown
}

/// Resolves the launching stage preview slots from `--layout` in `args`, falling back
/// to the default split-screen preset for `player_count`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn launching_slots_from_args(args: &[String], player_count: usize) -> Vec<peerparty_protocol::session::PaneSlot> {
    let count = player_count.max(1);
    let layout_arg = args
        .windows(2)
        .find(|w| w[0] == "--layout")
        .map(|w| w[1].as_str())
        .or_else(|| args.iter().find_map(|a| a.strip_prefix("--layout=")));
    let preset = layout_arg
        .and_then(crate::launch::SplitScreen::layout_named)
        .unwrap_or_else(|| match count {
            1 => peerparty_protocol::session::LayoutPreset::Single,
            2 => peerparty_protocol::session::LayoutPreset::Horizontal,
            3 => peerparty_protocol::session::LayoutPreset::TopTwo,
            _ => peerparty_protocol::session::LayoutPreset::Grid2x2,
        });
    let monitors = match &preset {
        peerparty_protocol::session::LayoutPreset::MultiMonitor => count,
        peerparty_protocol::session::LayoutPreset::Slots(s) => {
            s.iter().map(|slot| usize::from(slot.monitor) + 1).max().unwrap_or(1)
        }
        _ => 1,
    };
    preset.to_slots_for(count, monitors)
}

/// Whether `--stagger` in `args` leaves copies 1..N queued until copy 0 is ready
/// (true by default for 2+ players unless `--stagger 0` / `--stagger=0` is passed).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn launching_is_staggered(args: &[String], player_count: usize) -> bool {
    if player_count <= 1 {
        return false;
    }
    let stagger_arg = args
        .windows(2)
        .find(|w| w[0] == "--stagger")
        .map(|w| w[1].as_str())
        .or_else(|| args.iter().find_map(|a| a.strip_prefix("--stagger=")));
    !matches!(stagger_arg.map(str::trim), Some("0"))
}

/// Renders the seamless "Launching Session" view inside the desktop GPU shell window
/// while split-screen hooks extract and game copies boot — matching `ShellUi`'s `Session`
/// tab pixel-for-pixel so the transition into the live compositor has zero vanish or flash.
/// Returns `(cancelled, chrome_action, drag_rect)`.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub fn draw_launching_shell(
    ui: &mut egui::Ui,
    screen: egui::Vec2,
    game_name: &str,
    player_count: usize,
    slots: &[peerparty_protocol::session::PaneSlot],
    staggered: bool,
    lib_count: usize,
    maximized: bool,
    show_window_controls: bool,
) -> (bool, Option<WindowChromeAction>, Option<Rect>) {
    let mut cancelled = false;
    let mut chrome_action = None;
    let mut titlebar_drag_rect = None;
    let bg_p = ui.ctx().layer_painter(egui::LayerId::background());
    bg_p.rect_filled(Rect::from_min_size(egui::Pos2::ZERO, screen), 0.0, theme::BG);

    // 1. Identical 52px unified top bar with Library / Players / Settings pinned
    // on the left in their exact idle positions and live session tabs to their right.
    let lib_badge = (lib_count > 0).then(|| lib_count.to_string());
    egui::Area::new(egui::Id::unique("launching-top-bar"))
        .order(egui::Order::Foreground)
        .fade_in(false)
        .fixed_pos(egui::Pos2::ZERO)
        .show(ui.ctx(), |ui| {
            ui.set_min_size(vec2(screen.x, TOP_BAR_H));
            ui.set_max_size(vec2(screen.x, TOP_BAR_H));
            let bar_rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(screen.x, TOP_BAR_H));
            top_bar_backdrop(ui, bar_rect, 248);
            egui::Frame::new().inner_margin(Margin::symmetric(16, 0)).show(ui, |ui| {
                ui.set_min_height(TOP_BAR_H);
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    brand_header(ui, "PeerParty", true);
                    ui.add_space(10.0);
                    // Dedicated salt so the active Players pill starts settled on Players instead
                    // of sliding from Library on the reused launcher `egui::Context` and snapping
                    // when `ShellUi` takes over.
                    let mut tab_strip = TabStrip::begin(ui, "launching-top-tabs");
                    for (idx, (icon, label)) in [
                        (Icon::Library, t!("nav.library")),
                        (Icon::People, t!("nav.together")),
                        (Icon::Settings, t!("nav.settings")),
                        (Icon::Grid, t!("shell.tab_layout")),
                        (Icon::Gamepad, t!("shell.tab_inputs")),
                        (Icon::Bolt, t!("shell.tab_performance")),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if idx == 3 {
                            top_bar_divider(ui);
                        }
                        let badge = if idx == 0 { lib_badge.as_deref() } else { None };
                        let _ = tab_pill_in_strip(ui, &mut tab_strip, Some(icon), label, badge, false, idx == 1);
                    }
                    tab_strip.finish(ui);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if show_window_controls {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            chrome_action = window_controls(ui, maximized);
                            ui.add_space(6.0);
                        } else {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            // Mirror `ShellUi`'s right-side Resume CTA slot at full visual parity
                            // so neither the button contrast nor the status pill jumps on handoff.
                            let _ = resume_button(ui, t!("shell.resume"));
                        }
                        if let Some(pill) = fit_session_status(ui, game_name, player_count, 0.0, ui.available_width()) {
                            status_pill(ui, &pill, Some(GOOD), false);
                        }
                        if show_window_controls {
                            let mut drag_rect = ui.available_rect_before_wrap();
                            drag_rect.min.y = bar_rect.min.y;
                            drag_rect.max.y = bar_rect.max.y;
                            if drag_rect.width() > 4.0 {
                                titlebar_drag_rect = Some(drag_rect);
                            }
                        }
                    });
                });
            });
        });

    // 2. Framed Live Stage preview on the left (exact `compute_stage_rect` + dark split-screen
    // placeholder panes + bottom status pill matching `ShellUi`'s `Players` tab).
    let stage = crate::host::shell_ui::compute_stage_rect(screen, crate::host::shell_ui::ShellTab::Players, 1.0);
    let count = player_count.max(1);
    let fallback_slots;
    let preview_slots = if slots.is_empty() {
        fallback_slots = launching_slots_from_args(&[], count);
        fallback_slots.as_slice()
    } else {
        slots
    };
    if stage.width() > 60.0 && stage.height() > 40.0 {
        for (i, slot) in preview_slots.iter().enumerate() {
            if slot.monitor != 0 {
                continue;
            }
            let mapped = crate::host::shell_ui::map_slot_to_stage(slot, stage);
            if mapped.width() < 24.0 || mapped.height() < 16.0 {
                continue;
            }
            let card = mapped.shrink(2.0);
            let fill = Color32::from_rgba_unmultiplied(16, 20, 30, 238);
            bg_p.rect_filled(card, 6.0, fill);
            bg_p.rect_stroke(card, 6.0, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
            let waiting = staggered && i > 0;
            let (lbl, col) = if waiting {
                (t!("shell.pane_waiting", n = i + 1), TEXT3)
            } else {
                (t!("shell.pane_starting", n = i + 1), TEXT2)
            };
            let max_w = (card.width() - 16.0).max(20.0);
            let mut font_px = (card.height() * 0.065).clamp(10.0, 15.0);
            let mut gal = bg_p.layout_no_wrap(lbl.clone(), theme::strong(font_px), col);
            if gal.size().x > max_w {
                font_px = (font_px * (max_w / gal.size().x.max(1.0))).clamp(9.0, 15.0);
                gal = bg_p.layout(lbl, theme::strong(font_px), col, max_w);
            }
            let clipped = bg_p.with_clip_rect(card);
            clipped.galley(card.center() - gal.size() * 0.5, gal, col);
        }
    }
    bg_p.rect_stroke(stage.expand(4.0), CornerRadius::same(13), Stroke::new(3.0, ACCENT.gamma_multiply(0.18)), StrokeKind::Outside);
    bg_p.rect_stroke(stage.expand(1.5), CornerRadius::same(10), Stroke::new(1.8, ACCENT.gamma_multiply(0.62)), StrokeKind::Outside);
    if stage.width() > 180.0 {
        let pill_bg = Color32::from_rgba_unmultiplied(18, 22, 32, 238);
        let lbl = t!("shell.starting_players", game = game_name, live = 0, total = count);
        let gal = bg_p.layout_no_wrap(lbl, theme::strong(12.5), TEXT);
        let pr = Rect::from_center_size(pos2(stage.center().x, stage.bottom() - 28.0), gal.size() + vec2(28.0, 16.0));
        fx::shadow(&bg_p, pr, 10.0, 18, 6, 110);
        bg_p.rect_filled(pr, 10.0, pill_bg);
        let top_hi = Rect::from_min_size(pr.min + vec2(10.0, 1.0), vec2((pr.width() - 20.0).max(0.0), 1.0));
        bg_p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(26));
        bg_p.rect_stroke(pr, 10.0, Stroke::new(1.2, ACCENT), StrokeKind::Inside);
        bg_p.galley(pr.center() - gal.size() * 0.5, gal, TEXT);
    }

    // 3. Matching right-side Players panel (identical width, outer ScrollArea, spacing,
    // player rows, and bottom action row as `ShellUi::draw_players_panel`).
    let pad = (screen.x * 0.022).clamp(16.0, 32.0);
    let panel_w = (screen.x * 0.48).clamp(440.0, 680.0);
    let panel_rect = Rect::from_min_max(
        pos2(screen.x - panel_w - pad, TOP_BAR_H + 16.0),
        pos2(screen.x - pad, screen.y - BOTTOM_BAR_H - 14.0),
    );
    egui::Area::new(egui::Id::unique("launching-side-panel"))
        .order(egui::Order::Middle)
        .fade_in(false)
        .fixed_pos(panel_rect.min)
        .show(ui.ctx(), |ui| {
            ui.set_min_size(panel_rect.size());
            ui.set_max_size(panel_rect.size());
            fx::shadow(ui.painter(), panel_rect, 14.0, 24, 8, 110);
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(theme::SURFACE.r(), theme::SURFACE.g(), theme::SURFACE.b(), 246))
                .stroke(Stroke::new(1.0, theme::line_strong()))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    let top_hi = Rect::from_min_size(panel_rect.min + vec2(14.0, 1.0), vec2((panel_rect.width() - 28.0).max(0.0), 1.0));
                    ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(26));
                    super::widgets::vscroll().auto_shrink([false, false]).show(ui, |ui| {
                        ui.label(RichText::new(t!("together.title")).font(theme::strong(18.0)).color(TEXT));
                        ui.label(RichText::new(t!("shell.launching_panel_sub")).font(theme::font(11.5)).color(TEXT3));
                        ui.add_space(10.0);
                        section_card(ui, Some(t!("shell.local_players")), Some(Icon::People), |ui| {
                            let colors = crate::host::layout_studio::PLAYER_COLORS;
                            for i in 0..count {
                                let col = colors[i % colors.len()];
                                let row_out = egui::Frame::new()
                                    .fill(CARD_HI.gamma_multiply(0.58))
                                    .stroke(Stroke::new(1.0, theme::line()))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(10, 7))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let (bar, _) = ui.allocate_exact_size(vec2(3.5, 22.0), Sense::hover());
                                            ui.painter().rect_filled(bar, 2.0, col);
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 1.0;
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 5.0;
                                                    ui.label(RichText::new(format!("P{}", i + 1)).font(theme::strong(12.5)).color(col));
                                                    ui.add(egui::Label::new(RichText::new(t!("overlay.player_n", n = i + 1)).font(theme::strong(12.5)).color(TEXT)).truncate());
                                                });
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 5.0;
                                                    widgets::spinner(ui, 10.5, col);
                                                    ui.add(egui::Label::new(RichText::new(t!("studio.starting")).font(theme::font(10.5)).color(ACCENT_HI)).truncate());
                                                });
                                            });
                                        });
                                    });
                                let rr = row_out.response.rect;
                                let rhi = Rect::from_min_size(rr.min + vec2(8.0, 1.0), vec2((rr.width() - 16.0).max(0.0), 1.0));
                                ui.painter().rect_filled(rhi, 0.5, Color32::from_white_alpha(14));
                                ui.add_space(4.0);
                            }
                        });
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if danger_button(ui, t!("shell.cancel_launch"), false) {
                                    cancelled = true;
                                }
                            });
                        });
                    });
                });
        });

    // 4. Identical 34px bottom hint bar.
    egui::Area::new(egui::Id::unique("launching-bottom-bar"))
        .order(egui::Order::Foreground)
        .fade_in(false)
        .fixed_pos(pos2(0.0, screen.y - BOTTOM_BAR_H))
        .show(ui.ctx(), |ui| {
            ui.set_min_size(vec2(screen.x, BOTTOM_BAR_H));
            ui.set_max_size(vec2(screen.x, BOTTOM_BAR_H));
            let hints = [
                (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                (None, "Shift+Tab", t!("shell.hint_resume")),
                (None, "Esc", t!("shell.hint_resume")),
            ];
            bottom_hint_bar(ui, &hints, Style::Xbox, &format!("PeerParty {}", crate::update::current_version_tag()));
        });

    (cancelled, chrome_action, titlebar_drag_rect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::session::LayoutPreset;

    #[test]
    fn launching_slots_from_args_uses_configured_layout_and_fallbacks() {
        let vertical = launching_slots_from_args(&["--layout".into(), "vertical".into()], 2);
        assert_eq!(vertical, LayoutPreset::Vertical.to_slots_for(2, 1));

        let eq_form = launching_slots_from_args(&["--layout=bottom2".into()], 3);
        assert_eq!(eq_form, LayoutPreset::BottomTwo.to_slots_for(3, 1));

        let expected_custom = LayoutPreset::Vertical.to_slots_for(2, 1);
        let formatted = LayoutPreset::format_slots(&expected_custom);
        let custom = launching_slots_from_args(&["--layout".into(), formatted], 2);
        assert_eq!(custom, expected_custom);

        let multi = launching_slots_from_args(&["--layout".into(), "monitors".into()], 2);
        assert_eq!(multi, LayoutPreset::MultiMonitor.to_slots_for(2, 2));

        let fallback_2p = launching_slots_from_args(&[], 2);
        assert_eq!(fallback_2p, LayoutPreset::Horizontal.to_slots_for(2, 1));

        let fallback_4p = launching_slots_from_args(&["--layout".into(), "unknown".into()], 4);
        assert_eq!(fallback_4p, LayoutPreset::Grid2x2.to_slots_for(4, 1));
    }

    #[test]
    fn launching_is_staggered_matches_stagger_flag() {
        assert!(!launching_is_staggered(&[], 1));
        assert!(launching_is_staggered(&[], 2));
        assert!(launching_is_staggered(&["--stagger".into(), "smart".into()], 2));
        assert!(launching_is_staggered(&["--stagger".into(), "3".into()], 2));
        assert!(!launching_is_staggered(&["--stagger".into(), "0".into()], 2));
        assert!(!launching_is_staggered(&["--stagger=0".into()], 4));
    }

    #[test]
    fn fit_idle_top_bar_pills_prioritize_room_and_gamepad_on_narrow_viewports() {
        // Measured widths: ver=64, pad=44, room=110, gap=6.
        // Wide desktop: all three fit (110 + 6 + 44 + 6 + 64 = 230).
        assert_eq!(fit_idle_top_bar_pills(260.0, 64.0, Some(44.0), Some(110.0), 6.0), (true, true, true));
        // 1280×800 couch zoom in verbose locale: drop version first, keep gamepad + room (160).
        assert_eq!(fit_idle_top_bar_pills(190.0, 64.0, Some(44.0), Some(110.0), 6.0), (false, true, true));
        // Very cramped: keep only the interactive room pill.
        assert_eq!(fit_idle_top_bar_pills(120.0, 64.0, Some(44.0), Some(110.0), 6.0), (false, false, true));
        // No room, pads connected: keep gamepad + version when moderate, drop version when tight.
        assert_eq!(fit_idle_top_bar_pills(120.0, 64.0, Some(44.0), None, 6.0), (true, true, false));
        assert_eq!(fit_idle_top_bar_pills(80.0, 64.0, Some(44.0), None, 6.0), (false, true, false));
        // Ultra-cramped (< 44px): drop all right-side pills rather than overlapping tabs.
        assert_eq!(fit_idle_top_bar_pills(40.0, 64.0, Some(44.0), Some(110.0), 6.0), (false, false, false));
    }

    #[test]
    fn fit_session_status_measures_galley_width_for_long_and_cjk_titles() {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            // Wide budget keeps full short title.
            let full = fit_session_status(ui, "Short", 2, 60.0, 400.0).unwrap();
            assert_eq!(full, "Short · 2P · 60 FPS");
            let no_fps = fit_session_status(ui, "Short", 2, 0.0, 400.0).unwrap();
            assert_eq!(no_fps, "Short · 2P");

            // Long title is truncated to fit exact pixel budget with ellipsis.
            let long = "Super Long Split-Screen Adventure Edition";
            let budget = 220.0;
            let fitted = fit_session_status(ui, long, 4, 59.6, budget).unwrap();
            assert!(fitted.contains('…'), "expected ellipsis truncation, got {fitted}");
            assert!(fitted.ends_with(" · 4P · 60 FPS"), "got {fitted}");
            assert!(status_pill_width(ui, &fitted, true) <= budget + 0.5);

            // CJK wide-glyph title also respects exact pixel budget.
            let cjk = "スーパーマルチプレイヤースプリットスクリーン大冒険";
            let cjk_fit = fit_session_status(ui, cjk, 2, 60.0, 210.0).unwrap();
            assert!(status_pill_width(ui, &cjk_fit, true) <= 210.5, "CJK pill overflowed: {cjk_fit}");

            // Tight budget falls back cleanly to core "2P · 60 FPS", and ultra-tiny returns None.
            let core_w = status_pill_width(ui, "2P · 60 FPS", true);
            assert_eq!(fit_session_status(ui, long, 2, 60.0, core_w + 4.0).as_deref(), Some("2P · 60 FPS"));
            assert_eq!(fit_session_status(ui, long, 2, 60.0, core_w - 10.0), None);
        });
        out.textures_delta.clear();
    }
}
