//! Unified Shell Chrome shared between out-of-game (idle) and in-game (zoom-out overlay)
//! modes so PeerParty feels like one continuous, cohesive interface.

use egui::{
    self, Color32, CornerRadius, Margin, Rect, Response, RichText, Sense, Stroke, StrokeKind, pos2,
    vec2,
};

mod controls;
mod telemetry;

pub use self::controls::{
    ToastSpec, bottom_hint_bar, danger_button, danger_button_resp, draw_toast_pill, pill_button,
    pill_button_resp,
};
pub use self::telemetry::{meter_bar, sparkline};

use crate::fx;
use crate::icons::Icon;
use crate::shared;
use crate::theme::{
    self, ACCENT, ACCENT_HI, BAD, CARD, CARD_HI, GOOD, R_MD, SIDEBAR, TEXT, TEXT2, TEXT3, VIOLET,
    WARN,
};
use crate::widgets;
use peerparty_rt::t;

/// Standard height (in logical points) of the unified top navigation bar.
pub const TOP_BAR_H: f32 = 52.0;
pub use crate::shared::{BOTTOM_BAR_H, top_bar_divider, top_bar_divider_h};

/// Paints the unified 52px top bar backdrop with subtle ambient lighting and a bottom hairline.
pub fn top_bar_backdrop(ui: &egui::Ui, rect: Rect, alpha: u8) {
    let p = ui.painter();
    let fill = Color32::from_rgba_unmultiplied(SIDEBAR.r(), SIDEBAR.g(), SIDEBAR.b(), alpha);
    p.rect_filled(rect, 0.0, fill);
    if alpha >= 180 {
        fx::light(
            p,
            rect.left_top() + vec2(90.0, 26.0),
            vec2(340.0, 92.0),
            ACCENT.gamma_multiply(0.11),
        );
        fx::light(
            p,
            rect.right_top() + vec2(-120.0, 26.0),
            vec2(260.0, 84.0),
            theme::VIOLET.gamma_multiply(0.06),
        );
    }
    p.rect_filled(
        Rect::from_min_max(pos2(rect.left(), rect.bottom() - 1.0), rect.right_bottom()),
        0.0,
        theme::line(),
    );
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
    ui.add(
        egui::Label::new(RichText::new(display).font(theme::strong(15.5)).color(TEXT)).truncate(),
    );
}

/// Tracks a horizontal row of top-bar tabs so the active glassmorphic pill and glowing
/// bottom accent bar glide smoothly between tabs on switch (matching `widgets::segmented`).
pub struct TabStrip {
    id: egui::Id,
    bg_fill: egui::layers::ShapeIdx,
    bg_stroke: egui::layers::ShapeIdx,
    bg_top_hi: egui::layers::ShapeIdx,
    origin_x: Option<f32>,
    active_rect: Option<Rect>,
}

impl TabStrip {
    /// Reserves background painter slots before laying out `tab_pill_in_strip` items.
    pub fn begin(ui: &mut egui::Ui, id_salt: impl std::hash::Hash + std::fmt::Debug) -> Self {
        let p = ui.painter();
        Self {
            id: ui.make_persistent_id(id_salt),
            bg_fill: p.add(egui::Shape::Noop),
            bg_stroke: p.add(egui::Shape::Noop),
            bg_top_hi: p.add(egui::Shape::Noop),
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
        let rel_x =
            ui.ctx()
                .animate_value_with_time(self.id.with("x"), target.min.x - origin_x, dt);
        let pw = ui
            .ctx()
            .animate_value_with_time(self.id.with("w"), target.width(), dt);
        let pill = Rect::from_min_size(
            pos2(origin_x + rel_x, target.min.y),
            vec2(pw.max(0.0), target.height()),
        );
        let radius = CornerRadius::same(8);
        let top_hi = Rect::from_min_size(
            pill.min + vec2(6.0, 1.0),
            vec2((pill.width() - 12.0).max(0.0), 1.0),
        );
        let p = ui.painter();
        p.set(
            self.bg_fill,
            egui::Shape::rect_filled(pill, radius, ACCENT.gamma_multiply(0.24)),
        );
        p.set(
            self.bg_stroke,
            egui::Shape::rect_stroke(
                pill,
                radius,
                Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.55)),
                StrokeKind::Inside,
            ),
        );
        p.set(
            self.bg_top_hi,
            egui::Shape::rect_filled(top_hi, 0.5, Color32::from_white_alpha(44)),
        );

        let ind_w = (pill.width() - 18.0).clamp(12.0, 28.0);
        let ind =
            Rect::from_center_size(pos2(pill.center().x, pill.bottom() - 2.0), vec2(ind_w, 2.5));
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

const MAX_TAB_GALLEY_CACHE: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TabGalleyKey {
    text_hash: u64,
    text_len: usize,
    size_bits: u32,
    ppp_bits: u32,
    lang: &'static str,
    font_gen: u64,
}

fn cached_tab_galley(ui: &egui::Ui, text: &str, size: f32) -> std::sync::Arc<egui::Galley> {
    use std::collections::HashMap;
    let key = TabGalleyKey {
        text_hash: hash_str(text),
        text_len: text.len(),
        size_bits: size.to_bits(),
        ppp_bits: ui.ctx().pixels_per_point().to_bits(),
        lang: peerparty_rt::i18n::code(),
        font_gen: theme::font_gen(),
    };
    let cache_id = egui::Id::unique("ui-kit-tab-pill-galleys");
    if let Some(gal) = ui.ctx().data_mut(|d| {
        let map = d
            .get_temp_mut_or_insert_with::<HashMap<TabGalleyKey, std::sync::Arc<egui::Galley>>>(
                cache_id,
                HashMap::new,
            );
        map.get(&key).cloned()
    }) {
        return gal;
    }
    let gal =
        ui.painter()
            .layout_no_wrap(text.to_string(), theme::strong(size), Color32::PLACEHOLDER);
    let cached = std::sync::Arc::clone(&gal);
    ui.ctx().data_mut(|d| {
        let map = d
            .get_temp_mut_or_insert_with::<HashMap<TabGalleyKey, std::sync::Arc<egui::Galley>>>(
                cache_id,
                HashMap::new,
            );
        if map.len() >= MAX_TAB_GALLEY_CACHE {
            map.clear();
        }
        map.insert(key, cached);
    });
    gal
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
    let label_gal = cached_tab_galley(ui, label, 12.5);
    let badge_gal = badge.map(|b| cached_tab_galley(ui, b, 10.5));
    let icon_w = if icon.is_some() { 18.0 } else { 0.0 };
    let badge_w = badge_gal.as_ref().map_or(0.0, |g| g.size().x + 14.0);
    let pad_x = 11.0;
    let w = pad_x * 2.0 + icon_w + label_gal.size().x + badge_w;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, _) = ui.allocate_exact_size(vec2(w, 32.0), Sense::hover());
    let resp = ui.interact(rect, id, sense);
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    let hov = theme::anim(
        ui.ctx(),
        id.with("h"),
        enabled && (resp.hovered() || widgets::is_focused(&resp)),
    );
    let press = theme::anim(
        ui.ctx(),
        id.with("d"),
        enabled && resp.is_pointer_button_down_on(),
    );

    let p = ui.painter();
    let radius = CornerRadius::same(8);
    if !active && (hov > 0.01 || press > 0.01) {
        p.rect_filled(
            rect,
            radius,
            CARD_HI.gamma_multiply((hov * 0.85 + press * 0.15).min(1.0)),
        );
        p.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0, theme::line_strong().gamma_multiply(hov)),
            StrokeKind::Inside,
        );
    }

    let mut x = rect.left() + pad_x;
    let y = rect.center().y + 0.6 * press;
    let fg = if enabled && !active && hov > 0.01 && !(warn_badge && badge.is_some()) {
        theme::mix(preliminary_fg, TEXT, hov)
    } else {
        preliminary_fg
    };
    if let Some(ic) = icon {
        ic.paint(
            p,
            pos2(x + 6.5, y),
            13.5,
            if active { ACCENT_HI } else { fg },
        );
        x += icon_w;
    }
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
        let badge_fg = if !enabled && !active {
            TEXT3
        } else if active {
            Color32::WHITE
        } else if warn_badge {
            WARN
        } else {
            TEXT2
        };
        p.rect_filled(br, CornerRadius::same(6), bfill);
        p.galley(br.center() - bg.size() * 0.5, bg, badge_fg);
    }
    if enabled {
        widgets::ring(ui, &resp, 8.0);
    }
    resp
}

/// Pre-shaped top-bar pill galley and its exact measured width, avoiding duplicate
/// text layout and `String` allocations when fitting pills before rendering.
pub struct PreparedPill {
    width: f32,
    gal: std::sync::Arc<egui::Galley>,
    dot_w: f32,
}

impl PreparedPill {
    /// Exact measured width in logical points (rounded up to whole pixels).
    pub fn width(&self) -> f32 {
        self.width
    }
}

/// Shapes a [`status_pill`] label once and returns its measured width alongside the galley.
pub fn prepare_status_pill(ui: &egui::Ui, text: &str, has_dot: bool) -> PreparedPill {
    let gal = cached_tab_galley(ui, text, 11.5);
    let dot_w = if has_dot { 12.0 } else { 0.0 };
    let width = (gal.size().x + dot_w + 18.0).ceil();
    PreparedPill { width, gal, dot_w }
}

/// Renders a sleek capsule status pill on the right of the top bar (e.g. `2P · 60 FPS`,
/// `Room AB12`, or `v1.5.4`).
pub fn status_pill(
    ui: &mut egui::Ui,
    text: &str,
    dot: Option<Color32>,
    clickable: bool,
) -> Response {
    let pill = prepare_status_pill(ui, text, dot.is_some());
    status_pill_prepared(ui, pill, dot, clickable)
}

/// Renders a [`status_pill`] from a pre-shaped [`PreparedPill`].
pub fn status_pill_prepared(
    ui: &mut egui::Ui,
    pill: PreparedPill,
    dot: Option<Color32>,
    clickable: bool,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(
        vec2(pill.gal.size().x + pill.dot_w + 18.0, 26.0),
        if clickable {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let resp = if clickable {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    let hot = if clickable {
        theme::anim(
            ui.ctx(),
            resp.id.with("h"),
            resp.hovered() || widgets::is_focused(&resp),
        )
    } else {
        0.0
    };
    let press = if clickable {
        theme::anim(
            ui.ctx(),
            resp.id.with("d"),
            resp.is_pointer_button_down_on(),
        )
    } else {
        0.0
    };
    let fill = theme::mix(theme::mix(CARD, CARD_HI, hot), CARD, 0.35 * press);
    let base_border = if clickable && dot == Some(GOOD) {
        GOOD.gamma_multiply(0.55)
    } else {
        theme::line()
    };
    let border = theme::mix(base_border, theme::line_strong(), hot);
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(13), fill);
    fx::paint_top_hairline(
        p,
        rect,
        10.0,
        (14.0 + 10.0 * hot * (1.0 - 0.4 * press)) as u8,
    );
    p.rect_stroke(
        rect,
        CornerRadius::same(13),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    let mut x = rect.left() + 9.0;
    let y = rect.center().y + 0.6 * press;
    if let Some(col) = dot {
        fx::dot(p, pos2(x + 3.0, y), 3.2, col);
        x += pill.dot_w;
    }
    p.galley(pos2(x, y - pill.gal.size().y * 0.5), pill.gal, TEXT);
    if clickable {
        widgets::ring(ui, &resp, 13.0);
    }
    resp
}

/// Measures the exact rendered pixel width of a [`status_pill`] using `egui`'s font galley.
pub fn status_pill_width(ui: &egui::Ui, text: &str, has_dot: bool) -> f32 {
    prepare_status_pill(ui, text, has_dot).width
}

const SMALL_COUNT_STRS: [&str; 65] = [
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16",
    "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "28", "29", "30", "31", "32",
    "33", "34", "35", "36", "37", "38", "39", "40", "41", "42", "43", "44", "45", "46", "47", "48",
    "49", "50", "51", "52", "53", "54", "55", "56", "57", "58", "59", "60", "61", "62", "63", "64",
];

/// Formats a small badge or pill count without allocating for `0..=64`.
pub fn format_small_count(n: usize) -> std::borrow::Cow<'static, str> {
    if let Some(&s) = SMALL_COUNT_STRS.get(n) {
        std::borrow::Cow::Borrowed(s)
    } else {
        std::borrow::Cow::Owned(n.to_string())
    }
}

/// Shapes a [`gamepad_pill`] count once and returns its measured width alongside the galley.
pub fn prepare_gamepad_pill(ui: &egui::Ui, count: usize, _pad_active: bool) -> PreparedPill {
    let count_str = format_small_count(count);
    let gal = cached_tab_galley(ui, &count_str, 11.5);
    let width = (15.0 + gal.size().x + 18.0).ceil();
    PreparedPill {
        width,
        gal,
        dot_w: 15.0,
    }
}

/// Measures the exact rendered pixel width of a [`gamepad_pill`] using `egui`'s font galley.
pub fn gamepad_pill_width(ui: &egui::Ui, count: usize) -> f32 {
    prepare_gamepad_pill(ui, count, false).width
}

/// Decides which right-side idle top-bar pills fit in `avail_w` (after window controls)
/// using exact measured `egui` galley widths so 1280×800 handhelds, CJK, verbose locales,
/// and `PEERPARTY_UI_SCALE` never clip or hide pills prematurely.
/// Priority: interactive Room pill > Gamepad count pill > informational Version pill.
/// Returns `(show_version, show_gamepad, show_room)`.
pub fn fit_idle_top_bar_pills(
    avail_w: f32,
    ver_w: f32,
    pad_w: Option<f32>,
    room_w: Option<f32>,
    gap: f32,
) -> (bool, bool, bool) {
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

#[derive(Clone, PartialEq)]
struct SessionStatusCache {
    key: (u64, usize, usize, u32, u32, u32, &'static str),
    result: Option<String>,
}

fn snap_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn hash_str(s: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}

/// Formats the in-session top-bar status pill (`"{game} · 2P · 60 FPS"` or compact
/// `"2P · 60 FPS"`) using actual measured `egui` galley widths so CJK titles, verbose
/// locales, and `PEERPARTY_UI_SCALE` never overflow or crowd the 6 session tabs.
/// Returns `None` if even the compact core pill exceeds `max_pill_w`.
pub fn fit_session_status(
    ui: &egui::Ui,
    game_name: &str,
    player_count: usize,
    avg_fps: f32,
    max_pill_w: f32,
) -> Option<String> {
    let trimmed = game_name.trim();
    let fps_key = if avg_fps >= 1.0 {
        avg_fps.round().clamp(1.0, u32::MAX as f32) as u32
    } else {
        0
    };
    let key = (
        hash_str(trimmed),
        trimmed.len(),
        player_count,
        fps_key,
        max_pill_w.to_bits(),
        ui.ctx().pixels_per_point().to_bits(),
        peerparty_rt::i18n::code(),
    );
    let cache_id = egui::Id::unique("ui-kit-session-status-cache");
    if let Some(cached) = ui
        .ctx()
        .data(|d| d.get_temp::<SessionStatusCache>(cache_id))
        && cached.key == key
    {
        return cached.result;
    }

    let result = compute_session_status(ui, trimmed, player_count, avg_fps, max_pill_w);
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            cache_id,
            SessionStatusCache {
                key,
                result: result.clone(),
            },
        );
    });
    result
}

fn compute_session_status(
    ui: &egui::Ui,
    trimmed: &str,
    player_count: usize,
    avg_fps: f32,
    max_pill_w: f32,
) -> Option<String> {
    let core = if avg_fps >= 1.0 {
        format!("{player_count}P · {avg_fps:.0} FPS")
    } else {
        format!("{player_count}P")
    };
    if status_pill_width(ui, &core, true) > max_pill_w {
        return None;
    }
    if trimmed.is_empty() {
        return Some(core);
    }
    let full = format!("{trimmed} · {core}");
    if status_pill_width(ui, &full, true) <= max_pill_w {
        return Some(full);
    }
    // Binary-search the longest Unicode prefix + "…" that fits within `max_pill_w`.
    if trimmed.chars().count() < 4 {
        return Some(core);
    }
    let mut lo = 1usize;
    let mut hi = trimmed.len().saturating_sub(1);
    let mut best_prefix_end: Option<usize> = None;
    let mut cand = String::with_capacity(trimmed.len() + core.len() + 8);
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let boundary = snap_char_boundary(trimmed, mid);
        let Some(raw_prefix) = trimmed.get(..boundary) else {
            break;
        };
        let prefix = raw_prefix.trim_end();
        if prefix.is_empty() || prefix.chars().count() < 4 {
            lo = mid.saturating_add(1);
            continue;
        }
        cand.clear();
        cand.push_str(prefix);
        cand.push_str("… · ");
        cand.push_str(&core);
        if status_pill_width(ui, &cand, true) <= max_pill_w {
            best_prefix_end = Some(prefix.len());
            lo = mid.saturating_add(1);
        } else if boundary == 0 {
            lo = mid.saturating_add(1);
        } else {
            hi = boundary - 1;
        }
    }
    if let Some(end) = best_prefix_end
        && let Some(prefix) = trimmed.get(..end)
    {
        cand.clear();
        cand.push_str(prefix);
        cand.push_str("… · ");
        cand.push_str(&core);
        Some(cand)
    } else {
        Some(core)
    }
}

/// Renders a compact capsule showing the number of connected controllers in the top bar.
pub fn gamepad_pill(ui: &mut egui::Ui, count: usize, pad_active: bool) -> Response {
    let pill = prepare_gamepad_pill(ui, count, pad_active);
    gamepad_pill_prepared(ui, pill, pad_active)
}

/// Renders a [`gamepad_pill`] from a pre-shaped [`PreparedPill`].
pub fn gamepad_pill_prepared(ui: &mut egui::Ui, pill: PreparedPill, pad_active: bool) -> Response {
    let fg = if pad_active { TEXT } else { TEXT2 };
    let (rect, resp) = ui.allocate_exact_size(
        vec2(pill.dot_w + pill.gal.size().x + 18.0, 26.0),
        Sense::hover(),
    );
    let p = ui.painter();
    let fill = if pad_active {
        theme::mix(CARD, ACCENT, 0.14)
    } else {
        CARD
    };
    let border = if pad_active {
        ACCENT_HI.gamma_multiply(0.45)
    } else {
        theme::line()
    };
    p.rect_filled(rect, CornerRadius::same(13), fill);
    fx::paint_top_hairline(p, rect, 10.0, if pad_active { 24 } else { 14 });
    p.rect_stroke(
        rect,
        CornerRadius::same(13),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    let icon_col = if pad_active { ACCENT_HI } else { TEXT2 };
    Icon::Gamepad.paint(p, pos2(rect.left() + 14.0, rect.center().y), 12.5, icon_col);
    p.galley(
        pos2(
            rect.left() + 24.0,
            rect.center().y - pill.gal.size().y * 0.5,
        ),
        pill.gal,
        fg,
    );
    resp
}

/// Actions emitted by the custom integrated title-bar window controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowChromeAction {
    /// Minimize the window to the taskbar/dock.
    Minimize,
    /// Toggle between maximized and restored window states.
    ToggleMaximize,
    /// Close the window.
    Close,
}

/// Renders sleek native-style Minimize, Maximize/Restore, and Close controls inside a
/// `right_to_left` top-bar layout (so Close sits at the far right edge).
pub fn window_controls(ui: &mut egui::Ui, maximized: bool) -> Option<WindowChromeAction> {
    let mut act = None;
    let btn_size = vec2(36.0, 30.0);
    let radius = CornerRadius::same(7);
    let mut draw_btn =
        |id: &str,
         tip: &str,
         danger: bool,
         action: WindowChromeAction,
         glyph: &dyn Fn(&egui::Painter, egui::Pos2, Color32)| {
            let (r, _) = ui.allocate_exact_size(btn_size, Sense::hover());
            let resp = ui
                .interact(r, ui.make_persistent_id(id), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(tip);
            let hov = theme::anim(
                ui.ctx(),
                resp.id.with("h"),
                resp.hovered() || widgets::is_focused(&resp),
            );
            let press = theme::anim(
                ui.ctx(),
                resp.id.with("d"),
                resp.is_pointer_button_down_on(),
            );
            let p = ui.painter();
            if hov > 0.01 || press > 0.01 {
                let fill = if danger {
                    theme::mix(BAD.gamma_multiply(0.88 * hov), BAD, press)
                } else {
                    theme::mix(CARD_HI, theme::CARD_HOVER, press).gamma_multiply(hov.max(press))
                };
                p.rect_filled(r, radius, fill);
            }
            let c = r.center() + vec2(0.0, 0.6 * press);
            let fg = theme::mix(
                TEXT2,
                if danger { Color32::WHITE } else { TEXT },
                hov.max(press),
            );
            glyph(p, c, fg);
            widgets::ring_only(ui, &resp, 7.0);
            if resp.clicked() {
                act = Some(action);
            }
        };

    // 1. Close (far right)
    draw_btn(
        "win-close",
        t!("shell.win_close"),
        true,
        WindowChromeAction::Close,
        &|p, c, fg| {
            let d = 4.5;
            p.line_segment(
                [pos2(c.x - d, c.y - d), pos2(c.x + d, c.y + d)],
                Stroke::new(1.4, fg),
            );
            p.line_segment(
                [pos2(c.x + d, c.y - d), pos2(c.x - d, c.y + d)],
                Stroke::new(1.4, fg),
            );
        },
    );

    // 2. Maximize / Restore
    let max_tip = if maximized {
        t!("shell.win_restore")
    } else {
        t!("shell.win_maximize")
    };
    draw_btn(
        "win-max",
        max_tip,
        false,
        WindowChromeAction::ToggleMaximize,
        &|p, c, fg| {
            if maximized {
                // Overlapping double-square restore glyph
                let front = Rect::from_center_size(c + vec2(-1.2, 1.2), vec2(8.0, 8.0));
                let back = Rect::from_center_size(c + vec2(1.2, -1.2), vec2(8.0, 8.0));
                p.line_segment(
                    [
                        pos2(back.left(), back.top()),
                        pos2(back.right(), back.top()),
                    ],
                    Stroke::new(1.3, fg),
                );
                p.line_segment(
                    [
                        pos2(back.right(), back.top()),
                        pos2(back.right(), back.bottom()),
                    ],
                    Stroke::new(1.3, fg),
                );
                p.rect_stroke(front, 1.5, Stroke::new(1.3, fg), StrokeKind::Middle);
            } else {
                p.rect_stroke(
                    Rect::from_center_size(c, vec2(9.0, 9.0)),
                    1.5,
                    Stroke::new(1.3, fg),
                    StrokeKind::Middle,
                );
            }
        },
    );

    // 3. Minimize
    draw_btn(
        "win-min",
        t!("shell.win_minimize"),
        false,
        WindowChromeAction::Minimize,
        &|p, c, fg| {
            p.line_segment(
                [pos2(c.x - 5.0, c.y + 0.5), pos2(c.x + 5.0, c.y + 0.5)],
                Stroke::new(1.4, fg),
            );
        },
    );

    act
}

/// Renders the primary luminous `▶ Resume` CTA button in the in-game top bar.
pub fn resume_button(ui: &mut egui::Ui, label: &str) -> Response {
    let gal = cached_tab_galley(ui, label, 12.5);
    let id = ui.make_persistent_id(("shell-resume", label));
    let (rect, _) = ui.allocate_exact_size(vec2(gal.size().x + 24.0, 32.0), Sense::hover());
    let resp = ui.interact(rect, id, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("h"),
        resp.hovered() || widgets::is_focused(&resp),
    );
    let press = theme::anim(
        ui.ctx(),
        resp.id.with("d"),
        resp.is_pointer_button_down_on(),
    );
    let p = ui.painter();
    fx::glow(
        p,
        rect,
        8.0,
        ACCENT.gamma_multiply((0.20 + 0.25 * hot) * (1.0 - 0.35 * press)),
        (9.0 + 6.0 * hot) * (1.0 - 0.4 * press),
    );
    let a = theme::mix(
        theme::mix(ACCENT, ACCENT_HI, 0.32 * hot),
        theme::BG,
        0.14 * press,
    );
    let b = theme::mix(
        theme::mix(theme::mix(ACCENT, VIOLET, 0.45), ACCENT_HI, 0.2 * hot),
        theme::BG,
        0.14 * press,
    );
    fx::gradient(p, rect, 8.0, false, &[(0.0, a), (1.0, b)]);
    let top_hi = Rect::from_min_size(
        rect.min + vec2(4.0, 1.0),
        vec2((rect.width() - 8.0).max(0.0), 1.0),
    );
    p.rect_filled(
        top_hi,
        1.0,
        Color32::from_white_alpha((76.0 * (1.0 - 0.45 * press)) as u8),
    );
    p.galley(
        rect.center() - gal.size() * 0.5 + vec2(0.0, 0.8 * press),
        gal,
        Color32::WHITE,
    );
    widgets::ring(ui, &resp, 8.0);
    resp
}

/// Renders a refined elevated card with an optional icon + section title header,
/// matching `widgets::card_with`'s glass sheen, subtle shadow, and specular top hairline.
pub fn section_card(
    ui: &mut egui::Ui,
    title: Option<&str>,
    icon: Option<Icon>,
    body: impl FnOnce(&mut egui::Ui),
) {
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
        let top_hi = Rect::from_min_size(
            rect.min + vec2(r, 1.0),
            vec2((rect.width() - 2.0 * r).max(0.0), 1.0),
        );
        let shapes = vec![
            egui::Shadow {
                offset: [0, 3],
                blur: 12,
                spread: 0,
                color: Color32::from_black_alpha(46),
            }
            .as_shape(rect, r)
            .into(),
            egui::Shape::rect_filled(rect, r, CARD),
            fx::gradient_shape(
                rect,
                r,
                true,
                &[
                    (0.0, Color32::from_white_alpha(12)),
                    (0.28, Color32::TRANSPARENT),
                ],
            ),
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn pill_and_resume_galleys_hit_shared_cache_and_invalidate_on_ppp() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut status_gal = None;
        let mut pad_gal = None;
        let mut resume_gal = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let s1 = prepare_status_pill(ui, "2P · 60 FPS", true);
            let s2 = prepare_status_pill(ui, "2P · 60 FPS", true);
            assert!(Arc::ptr_eq(&s1.gal, &s2.gal));
            status_gal = Some(s1.gal);

            let p1 = prepare_gamepad_pill(ui, 2, false);
            let p2 = prepare_gamepad_pill(ui, 2, true);
            assert!(Arc::ptr_eq(&p1.gal, &p2.gal));
            pad_gal = Some(p1.gal);

            let _ = resume_button(ui, "Resume");
            let r1 = cached_tab_galley(ui, "Resume", 12.5);
            let r2 = cached_tab_galley(ui, "Resume", 12.5);
            assert!(Arc::ptr_eq(&r1, &r2));
            resume_gal = Some(r1);
        })
        .textures_delta
        .clear();

        ctx.set_pixels_per_point(1.5);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let s_dpi = prepare_status_pill(ui, "2P · 60 FPS", true);
            let p_dpi = prepare_gamepad_pill(ui, 2, false);
            let r_dpi = cached_tab_galley(ui, "Resume", 12.5);
            assert!(
                status_gal
                    .as_ref()
                    .is_some_and(|g| !Arc::ptr_eq(g, &s_dpi.gal))
            );
            assert!(
                pad_gal
                    .as_ref()
                    .is_some_and(|g| !Arc::ptr_eq(g, &p_dpi.gal))
            );
            assert!(resume_gal.as_ref().is_some_and(|g| !Arc::ptr_eq(g, &r_dpi)));
        })
        .textures_delta
        .clear();
    }
}
