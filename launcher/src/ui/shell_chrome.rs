//! Unified Shell Chrome shared between out-of-game (idle) and in-game (zoom-out overlay)
//! modes so PeerParty feels like one continuous, cohesive interface.

use eframe::egui::{self, Color32, CornerRadius, Margin, Rect, Response, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::host::pad::Style;
use crate::ui::fx;
use crate::ui::icons::{self, Glyph, Icon};
use crate::ui::shared;
use crate::ui::theme::{self, ACCENT, ACCENT_HI, BAD, CARD, CARD_HI, GOOD, R_MD, SIDEBAR, TEXT, TEXT2, TEXT3, VIOLET, WARN};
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
        ui.painter().circle_filled(dot, 3.6, GOOD);
    }
    let display = if title.is_empty() { "PeerParty" } else { title };
    ui.add(egui::Label::new(RichText::new(display).font(theme::strong(15.5)).color(TEXT)).truncate());
}

/// Renders a unified top-bar navigation tab pill with icon, label, optional badge, and smooth
/// active/hover transitions.
pub fn tab_pill(ui: &mut egui::Ui, icon: Option<Icon>, label: &str, badge: Option<&str>, warn_badge: bool, active: bool) -> Response {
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
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), sense);
    let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let hov = theme::anim(ui.ctx(), id.with("h"), enabled && (resp.hovered() || widgets::is_focused(&resp)));
    let act = theme::anim(ui.ctx(), id.with("a"), active);
    let press = theme::anim(ui.ctx(), id.with("d"), enabled && resp.is_pointer_button_down_on());

    let p = ui.painter();
    let radius = CornerRadius::same(8);
    if act > 0.01 {
        let fill = ACCENT.gamma_multiply((0.24 - 0.04 * press) * act);
        p.rect_filled(rect, radius, fill);
        p.rect_stroke(rect, radius, Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.55 * act)), StrokeKind::Inside);
        let top_hi = Rect::from_min_size(rect.min + vec2(6.0, 1.0), vec2((rect.width() - 12.0).max(0.0), 1.0));
        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((44.0 * act) as u8));
        // Luminous bottom accent indicator bar.
        let ind_w = (rect.width() - 18.0).clamp(12.0, 28.0) * act;
        let ind = Rect::from_center_size(pos2(rect.center().x, rect.bottom() - 2.0), vec2(ind_w, 2.5));
        fx::glow(p, ind, 1.25, ACCENT.gamma_multiply(0.55 * act), 6.0);
        p.rect_filled(ind, 1.25, ACCENT_HI.gamma_multiply(act));
    } else if hov > 0.01 || press > 0.01 {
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
    let (r, _) = ui.allocate_exact_size(vec2(9.0, 22.0), Sense::hover());
    ui.painter().rect_filled(Rect::from_center_size(r.center(), vec2(1.0, 18.0)), 0.0, theme::line_strong());
}

/// Renders a sleek capsule status pill on the right of the top bar (e.g. `2P · 60 FPS`,
/// `Room AB12`, or `v1.5.4`).
pub fn status_pill(ui: &mut egui::Ui, text: &str, dot: Option<Color32>, clickable: bool) -> Response {
    let gal = ui.painter().layout_no_wrap(text.to_string(), theme::strong(11.5), TEXT);
    let dot_w = if dot.is_some() { 12.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(gal.size().x + dot_w + 18.0, 26.0), if clickable { Sense::click() } else { Sense::hover() });
    let resp = if clickable { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let hot = if clickable { theme::anim(ui.ctx(), resp.id.with("h"), resp.hovered() || widgets::is_focused(&resp)) } else { 0.0 };
    let fill = theme::mix(CARD, CARD_HI, hot);
    let border = theme::mix(theme::line(), theme::line_strong(), hot);
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(13), fill);
    p.rect_stroke(rect, CornerRadius::same(13), Stroke::new(1.0, border), StrokeKind::Inside);
    let mut x = rect.left() + 9.0;
    if let Some(col) = dot {
        p.circle_filled(pos2(x + 3.0, rect.center().y), 3.2, col);
        x += dot_w;
    }
    p.galley(pos2(x, rect.center().y - gal.size().y * 0.5), gal, TEXT);
    if clickable {
        widgets::ring(ui, &resp, 13.0);
    }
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
    let (r, resp) = ui.allocate_exact_size(btn_size, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Close");
    let hov = theme::anim(ui.ctx(), resp.id.with("h"), resp.hovered() || widgets::is_focused(&resp));
    let down = resp.is_pointer_button_down_on();
    let p = ui.painter();
    if hov > 0.01 {
        let fill = if down { BAD } else { BAD.gamma_multiply(0.88 * hov) };
        p.rect_filled(r, radius, fill);
    }
    let c = r.center();
    let fg = theme::mix(TEXT2, Color32::WHITE, hov);
    let d = 4.5;
    p.line_segment([pos2(c.x - d, c.y - d), pos2(c.x + d, c.y + d)], Stroke::new(1.4, fg));
    p.line_segment([pos2(c.x + d, c.y - d), pos2(c.x - d, c.y + d)], Stroke::new(1.4, fg));
    widgets::ring(ui, &resp, 7.0);
    if resp.clicked() {
        act = Some(WindowChromeAction::Close);
    }

    // 2. Maximize / Restore
    let (r, resp) = ui.allocate_exact_size(btn_size, Sense::click());
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(if maximized { "Restore" } else { "Maximize" });
    let hov = theme::anim(ui.ctx(), resp.id.with("h"), resp.hovered() || widgets::is_focused(&resp));
    let down = resp.is_pointer_button_down_on();
    let p = ui.painter();
    if hov > 0.01 {
        p.rect_filled(r, radius, (if down { theme::CARD_HOVER } else { CARD_HI }).gamma_multiply(hov));
    }
    let c = r.center();
    let fg = theme::mix(TEXT2, TEXT, hov);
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
    widgets::ring(ui, &resp, 7.0);
    if resp.clicked() {
        act = Some(WindowChromeAction::ToggleMaximize);
    }

    // 3. Minimize
    let (r, resp) = ui.allocate_exact_size(btn_size, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Minimize");
    let hov = theme::anim(ui.ctx(), resp.id.with("h"), resp.hovered() || widgets::is_focused(&resp));
    let down = resp.is_pointer_button_down_on();
    let p = ui.painter();
    if hov > 0.01 {
        p.rect_filled(r, radius, (if down { theme::CARD_HOVER } else { CARD_HI }).gamma_multiply(hov));
    }
    let c = r.center();
    let fg = theme::mix(TEXT2, TEXT, hov);
    p.line_segment([pos2(c.x - 5.0, c.y + 0.5), pos2(c.x + 5.0, c.y + 0.5)], Stroke::new(1.4, fg));
    widgets::ring(ui, &resp, 7.0);
    if resp.clicked() {
        act = Some(WindowChromeAction::Minimize);
    }

    act
}

/// Renders the primary luminous `▶ Resume` CTA button in the in-game top bar.
pub fn resume_button(ui: &mut egui::Ui, label: &str) -> Response {
    let gal = ui.painter().layout_no_wrap(label.to_string(), theme::strong(12.5), Color32::WHITE);
    let (rect, resp) = ui.allocate_exact_size(vec2(gal.size().x + 24.0, 32.0), Sense::click());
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

/// Renders a refined elevated card with an optional icon + section title header.
pub fn section_card(ui: &mut egui::Ui, title: Option<&str>, icon: Option<Icon>, body: impl FnOnce(&mut egui::Ui)) {
    let out = egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, theme::line()))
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
    ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(18));
}

/// Compact pill toggle button matching PeerParty's unified design language.
pub fn pill_button(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    let btn = egui::Button::new(RichText::new(label).font(theme::strong(11.5)).color(if active { Color32::WHITE } else { TEXT }))
        .fill(if active { ACCENT } else { CARD_HI })
        .stroke(if active { Stroke::NONE } else { Stroke::new(1.0, theme::line_strong()) })
        .corner_radius(CornerRadius::same(7));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Guarded danger button (e.g. Close Session / Confirm Close All).
pub fn danger_button(ui: &mut egui::Ui, label: &str, armed: bool) -> bool {
    let btn = egui::Button::new(RichText::new(label).font(theme::strong(12.0)).color(if armed { Color32::WHITE } else { BAD }))
        .fill(if armed { BAD } else { BAD.gamma_multiply(0.14) })
        .stroke(Stroke::new(1.0, BAD.gamma_multiply(if armed { 1.0 } else { 0.45 })))
        .corner_radius(CornerRadius::same(7));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Sleek rounded telemetry meter bar.
pub fn meter_bar(ui: &mut egui::Ui, label: &str, value: &str, frac: f32, color: Color32) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).font(theme::font(11.5)).color(TEXT2));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(value).font(theme::strong(11.5)).color(TEXT));
        });
    });
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 7.0), Sense::hover());
    ui.painter().rect_filled(r, 3.5, CARD_HI);
    let fill = Rect::from_min_size(r.min, vec2(r.width() * frac.clamp(0.0, 1.0), r.height()));
    ui.painter().rect_filled(fill, 3.5, color);
}

/// Unified 34px bottom hint bar showing keycaps / controller glyphs on the left and a subtle
/// status readout on the right.
pub fn bottom_hint_bar(ui: &mut egui::Ui, hints: &[(Option<Glyph>, &str, &str)], style: Style, right: &str) {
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
            p.rect_filled(kr, CornerRadius::same(4), CARD_HI);
            p.rect_stroke(kr, CornerRadius::same(4), Stroke::new(1.0, theme::line_strong()), StrokeKind::Inside);
            p.galley(kr.center() - kg.size() * 0.5, kg, TEXT);
            x = kr.right() + 6.0;
        }
        p.galley(pos2(x, y - lg.size().y * 0.5), lg.clone(), TEXT2);
        x += lg.size().x + 18.0;
    }

    if let Some(rg) = right_gal {
        p.galley(pos2(r.right() - 18.0 - rg.size().x, y - rg.size().y * 0.5), rg, TEXT3);
    }
}

/// Renders the seamless "Launching Session" view inside the desktop GPU shell window
/// while split-screen hooks extract and game copies boot — matching `ShellUi`'s `Session`
/// tab pixel-for-pixel so the transition into the live compositor has zero vanish or flash.
/// Returns `(cancelled, chrome_action, drag_rect)`.
#[cfg(windows)]
pub fn draw_launching_shell(
    ui: &mut egui::Ui,
    screen: egui::Vec2,
    game_name: &str,
    player_count: usize,
    lib_count: usize,
    maximized: bool,
    couch: bool,
    elapsed_secs: f32,
) -> (bool, Option<WindowChromeAction>, Option<Rect>) {
    let mut cancelled = false;
    let mut chrome_action = None;
    let mut titlebar_drag_rect = None;
    let bg_p = ui.ctx().layer_painter(egui::LayerId::background());
    bg_p.rect_filled(Rect::from_min_size(egui::Pos2::ZERO, screen), 0.0, theme::BG);
    fx::light(&bg_p, pos2(screen.x * 0.30, screen.y * 0.45), vec2(screen.x * 0.55, screen.y * 0.65), ACCENT.gamma_multiply(0.08));

    // 1. Identical 52px unified top bar with Library / Play Together / Settings pinned
    // on the left in their exact idle positions and live Session tabs to their right.
    let lib_badge = (lib_count > 0).then(|| lib_count.to_string());
    egui::Area::new(egui::Id::unique("launching-top-bar"))
        .order(egui::Order::Foreground)
        .fixed_pos(egui::Pos2::ZERO)
        .show(ui.ctx(), |ui| {
            ui.set_min_size(vec2(screen.x, TOP_BAR_H));
            ui.set_max_size(vec2(screen.x, TOP_BAR_H));
            let bar_rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(screen.x, TOP_BAR_H));
            top_bar_backdrop(ui, bar_rect, 255);
            egui::Frame::new().inner_margin(Margin::symmetric(16, 0)).show(ui, |ui| {
                ui.set_min_height(TOP_BAR_H);
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    brand_header(ui, "PeerParty", true);
                    ui.add_space(10.0);
                    for (idx, (icon, label)) in [
                        (Icon::Library, "Library"),
                        (Icon::Globe, "Play Together"),
                        (Icon::Settings, "Settings"),
                        (Icon::People, "Session"),
                        (Icon::Grid, "Layout"),
                        (Icon::Gamepad, "Inputs"),
                        (Icon::Bolt, "Performance"),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if idx == 3 {
                            top_bar_divider(ui);
                        }
                        let badge = if idx == 0 { lib_badge.as_deref() } else { None };
                        ui.add_enabled_ui(idx == 3, |ui| {
                            let _ = tab_pill(ui, Some(icon), label, badge, false, idx == 3);
                        });
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if !couch {
                            chrome_action = window_controls(ui, maximized);
                            ui.add_space(6.0);
                        }
                        let pill = if game_name.is_empty() {
                            format!("{player_count}P · Starting…")
                        } else {
                            format!("{game_name} · {player_count}P · Starting…")
                        };
                        status_pill(ui, &pill, Some(theme::ACCENT_HI), false);
                        if !couch {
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

    // 2. Framed Live Stage preview on the left (matching `compute_stage_rect(..., Session, 1.0)`).
    let pad = (screen.x * 0.022).clamp(16.0, 32.0);
    let top = TOP_BAR_H + 16.0;
    let bottom = BOTTOM_BAR_H + 14.0;
    let panel_w = (screen.x * 0.36).clamp(350.0, 490.0);
    let avail_w = (screen.x - panel_w - pad * 3.0).max(240.0);
    let avail_h = (screen.y - top - bottom).max(160.0);
    let aspect = (screen.x / screen.y.max(1.0)).max(0.5);
    let (sw, sh) = if avail_w / avail_h > aspect { (avail_h * aspect, avail_h) } else { (avail_w, avail_w / aspect) };
    let stage = Rect::from_min_size(pos2(pad + (avail_w - sw) * 0.5, top + (avail_h - sh) * 0.5), vec2(sw, sh));

    let pulse = if theme::effects() { (elapsed_secs * 2.6).sin() * 0.5 + 0.5 } else { 0.0 };
    bg_p.rect_filled(stage, CornerRadius::same(10), theme::SURFACE);
    bg_p.rect_stroke(stage.expand(4.0), CornerRadius::same(13), Stroke::new(3.0, ACCENT.gamma_multiply(0.16 + 0.10 * pulse)), StrokeKind::Outside);
    bg_p.rect_stroke(stage.expand(1.5), CornerRadius::same(10), Stroke::new(1.8, ACCENT.gamma_multiply(0.58)), StrokeKind::Outside);

    // Pulsing PeerParty centerpiece + status inside the framed stage.
    let center = stage.center();
    bg_p.circle_filled(center - vec2(0.0, 26.0), 42.0 + pulse * 10.0, ACCENT.gamma_multiply(0.10 * (1.0 - pulse * 0.4)));
    bg_p.circle_stroke(center - vec2(0.0, 26.0), 30.0 + pulse * 6.0, Stroke::new(1.6, ACCENT.gamma_multiply(0.45)), );
    shared::brand_mark(&bg_p, Rect::from_center_size(center - vec2(0.0, 26.0), vec2(36.0, 36.0)));

    let wrap_w = (stage.width() - 48.0).max(120.0);
    let stage_p = bg_p.with_clip_rect(stage.shrink(12.0));
    let title_gal = stage_p.layout(format!("Launching {game_name}"), theme::strong(18.0), TEXT, wrap_w);
    let title_y = center.y + 22.0;
    stage_p.galley(pos2(center.x - title_gal.size().x * 0.5, title_y), title_gal.clone(), TEXT);
    let sub_gal = stage_p.layout(
        format!("Preparing {player_count}-player split-screen session — will zoom in once ready"),
        theme::font(12.5),
        TEXT2,
        wrap_w,
    );
    stage_p.galley(pos2(center.x - sub_gal.size().x * 0.5, title_y + title_gal.size().y + 6.0), sub_gal, TEXT2);

    // 3. Matching right-side Session panel.
    let panel_rect = Rect::from_min_max(
        pos2(screen.x - panel_w - pad, TOP_BAR_H + 16.0),
        pos2(screen.x - pad, screen.y - BOTTOM_BAR_H - 14.0),
    );
    egui::Area::new(egui::Id::unique("launching-side-panel"))
        .order(egui::Order::Middle)
        .fixed_pos(panel_rect.min)
        .show(ui.ctx(), |ui| {
            ui.set_min_size(panel_rect.size());
            ui.set_max_size(panel_rect.size());
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(theme::SURFACE.r(), theme::SURFACE.g(), theme::SURFACE.b(), 246))
                .stroke(Stroke::new(1.0, theme::line_strong()))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.label(RichText::new("Session & Players").font(theme::strong(16.0)).color(TEXT));
                    ui.label(RichText::new("Starting game instances and connecting live panes…").font(theme::font(11.5)).color(TEXT3));
                    ui.add_space(12.0);
                    let list_h = (panel_rect.height() - 156.0).max(120.0);
                    egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
                        section_card(ui, Some("Local Players"), Some(Icon::People), |ui| {
                            let colors = crate::host::layout_studio::PLAYER_COLORS;
                            for i in 0..player_count.max(1) {
                                let col = colors[i % colors.len()];
                                egui::Frame::new()
                                    .fill(CARD_HI.gamma_multiply(0.55))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(10, 8))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let (bar, _) = ui.allocate_exact_size(vec2(3.5, 18.0), Sense::hover());
                                            ui.painter().rect_filled(bar, 2.0, col);
                                            ui.label(RichText::new(format!("P{}", i + 1)).font(theme::strong(12.5)).color(col));
                                            ui.label(RichText::new(format!("Player {}", i + 1)).font(theme::strong(12.5)).color(TEXT));
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                ui.label(RichText::new("Starting…").font(theme::font(11.5)).color(theme::ACCENT_HI));
                                            });
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        });
                    });
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if danger_button(ui, "Cancel Launch", false) {
                            cancelled = true;
                        }
                    });
                });
        });

    // 4. Identical 34px bottom hint bar.
    egui::Area::new(egui::Id::unique("launching-bottom-bar"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos2(0.0, screen.y - BOTTOM_BAR_H))
        .show(ui.ctx(), |ui| {
            ui.set_min_size(vec2(screen.x, BOTTOM_BAR_H));
            ui.set_max_size(vec2(screen.x, BOTTOM_BAR_H));
            let hints = [(None, "Starting", "Preparing split-screen session…")];
            bottom_hint_bar(ui, &hints, Style::Xbox, &format!("PeerParty v{}", env!("CARGO_PKG_VERSION")));
        });

    (cancelled, chrome_action, titlebar_drag_rect)
}
