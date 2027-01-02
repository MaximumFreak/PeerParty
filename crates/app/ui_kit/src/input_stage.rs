//! Shared Input Stage model queries, KBM label resolution, pane stepping, and egui
//! drawing primitives used by both the pre-launch Input Stage modal and
//! the in-game zoom-out Inputs tab (`peerparty_shell_ui`).

use std::collections::HashMap;

use egui::{self, Color32, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};
use peerparty_input::input_hub::{KbmDeviceInfo, KbmKind};
use peerparty_input::pad::{self, DevicePin};
use peerparty_input::stage::StageDevice;
use peerparty_rt::launch_types::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding,
};
use peerparty_rt::t;

use crate::fx;
use crate::icons::Icon;
use crate::theme::{self, ACCENT, ACCENT_HI, CARD, CARD_HI, GOOD, TEXT, TEXT3};

/// Returns the instance index owning a pinned keyboard or mouse, if any.
pub fn owner_of_kbm(profiles: &[InstanceInputs], kind: KbmKind, key: u64) -> Option<usize> {
    profiles.iter().position(|p| match kind {
        KbmKind::Keyboard => p.keyboard == KbmDeviceBinding::Pinned(key),
        KbmKind::Mouse => p.mouse == KbmDeviceBinding::Pinned(key),
    })
}

/// Returns `(instance_idx, pad_port_idx)` for a pinned controller token, if any.
pub fn owner_of_pad(profiles: &[InstanceInputs], token: &str) -> Option<(usize, usize)> {
    let pin = DevicePin::parse(token)?;
    for (i, p) in profiles.iter().enumerate() {
        if let Some(port) = p
            .pads
            .iter()
            .position(|b| *b == PadPortBinding::Pinned(pin))
        {
            return Some((i, port));
        }
    }
    None
}

/// Returns `(instance_idx, optional_pad_port_idx)` owning a `StageDevice`, if any.
pub fn owner_of_device(
    profiles: &[InstanceInputs],
    dev: &StageDevice,
) -> Option<(usize, Option<usize>)> {
    match dev {
        StageDevice::Keyboard { key, .. } => {
            owner_of_kbm(profiles, KbmKind::Keyboard, *key).map(|i| (i, None))
        }
        StageDevice::Mouse { key, .. } => {
            owner_of_kbm(profiles, KbmKind::Mouse, *key).map(|i| (i, None))
        }
        StageDevice::Pad { pin, .. } => {
            for (i, p) in profiles.iter().enumerate() {
                if let Some(port) = p
                    .pads
                    .iter()
                    .position(|b| *b == PadPortBinding::Pinned(*pin))
                {
                    return Some((i, Some(port)));
                }
            }
            None
        }
    }
}

/// Chooses the best initial target pane when picking up `dev` via controller/keyboard:
/// prefers the first non-WatchOnly visible pane not already pinning a device of the same
/// kind (skipping `dev`'s current owner), then wraps past the current owner.
pub fn next_unassigned_pane(
    profiles: &[InstanceInputs],
    dev: &StageDevice,
    count: usize,
    pane_rects: &[(usize, Rect)],
) -> usize {
    let total = count.max(1);
    let cur_owner = owner_of_device(profiles, dev).map(|(i, _)| i);
    let len = if !pane_rects.is_empty() {
        pane_rects.len()
    } else {
        total
    };
    let pane_at = |pos: usize| {
        if !pane_rects.is_empty() {
            pane_rects.get(pos).map_or(pos, |&(idx, _)| idx)
        } else {
            pos
        }
    };
    for pos in 0..len {
        let i = pane_at(pos);
        if cur_owner == Some(i) {
            continue;
        }
        let Some(p) = profiles.get(i) else { return i };
        if p.mode == InstanceInputMode::WatchOnly {
            continue;
        }
        let free_for_kind = match dev {
            StageDevice::Keyboard { .. } => !matches!(p.keyboard, KbmDeviceBinding::Pinned(_)),
            StageDevice::Mouse { .. } => !matches!(p.mouse, KbmDeviceBinding::Pinned(_)),
            StageDevice::Pad { .. } => !p
                .pads
                .iter()
                .any(|b| matches!(b, PadPortBinding::Pinned(_))),
        };
        if free_for_kind {
            return i;
        }
    }
    if let Some(o) = cur_owner
        && let Some(pos) = (0..len).position(|pos| pane_at(pos) == o)
    {
        return pane_at((pos + 1) % len);
    }
    pane_at(0)
}

/// Moves the controller target highlight spatially across visible panes in `pane_rects`,
/// falling back to cyclic stepping when no pane lies in the requested direction.
pub fn step_target_pane(
    current: usize,
    dir: u32,
    pane_rects: &[(usize, Rect)],
    count: usize,
) -> usize {
    let total = count.max(1);
    if let [only] = pane_rects {
        return only.0;
    }
    if let [first, ..] = pane_rects
        && pane_rects.len() >= 2
    {
        let cur_idx = if pane_rects.iter().any(|(i, _)| *i == current) {
            current
        } else {
            first.0
        };
        if let Some((_, cur_r)) = pane_rects.iter().find(|(i, _)| *i == cur_idx) {
            let c = cur_r.center();
            let want_vec = if dir & pad::RIGHT != 0 {
                vec2(1.0, 0.0)
            } else if dir & pad::LEFT != 0 {
                vec2(-1.0, 0.0)
            } else if dir & pad::DOWN != 0 {
                vec2(0.0, 1.0)
            } else {
                vec2(0.0, -1.0)
            };
            let mut best: Option<(usize, f32)> = None;
            for &(idx, r) in pane_rects {
                if idx == cur_idx {
                    continue;
                }
                let d = r.center() - c;
                let primary = d.x * want_vec.x + d.y * want_vec.y;
                if primary <= 4.0 {
                    continue;
                }
                let cross = (d.x * want_vec.y - d.y * want_vec.x).abs();
                let score = primary + cross * 2.2;
                if best.is_none_or(|(_, b)| score < b) {
                    best = Some((idx, score));
                }
            }
            if let Some((idx, _)) = best {
                return idx;
            }
            if let Some(pos) = pane_rects.iter().position(|(i, _)| *i == cur_idx) {
                let next_pos = if dir & (pad::RIGHT | pad::DOWN) != 0 {
                    (pos + 1) % pane_rects.len()
                } else {
                    (pos + pane_rects.len() - 1) % pane_rects.len()
                };
                if let Some(&(idx, _)) = pane_rects.get(next_pos) {
                    return idx;
                }
            }
        }
    }
    if dir & (pad::RIGHT | pad::DOWN) != 0 {
        (current + 1) % total
    } else {
        (current + total - 1) % total
    }
}

/// Formats a short hex fallback name for an offline keyboard or mouse.
pub fn kbm_fallback_label(key: u64, kind: KbmKind) -> String {
    let short = key >> 48;
    match kind {
        KbmKind::Keyboard => format!("Keyboard #{short:04x}"),
        KbmKind::Mouse => format!("Mouse #{short:04x}"),
    }
}

/// Resolves a keyboard/mouse label: live device list -> remembered friendly names -> hex fallback.
pub fn kbm_label(
    key: u64,
    kind: KbmKind,
    kbm: &[KbmDeviceInfo],
    names: &HashMap<String, String>,
) -> String {
    if let Some(dev) = kbm.iter().find(|d| d.key == key && d.kind == kind) {
        return dev.label.clone();
    }
    if names.is_empty() {
        return kbm_fallback_label(key, kind);
    }
    let prefix = match kind {
        KbmKind::Keyboard => b"kb:".as_slice(),
        KbmKind::Mouse => b"mouse:".as_slice(),
    };
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = [0u8; 24];
    let plen = prefix.len();
    if let Some(dst) = buf.get_mut(..plen) {
        dst.copy_from_slice(prefix);
    } else {
        return kbm_fallback_label(key, kind);
    }
    for i in 0..16 {
        if let (Some(dst), Some(&ch)) = (
            buf.get_mut(plen + i),
            HEX.get(((key >> ((15 - i) * 4)) & 0xf) as usize),
        ) {
            *dst = ch;
        }
    }
    if let Some(slice) = buf.get(..plen + 16)
        && let Ok(tok) = std::str::from_utf8(slice)
        && let Some(label) = names.get(tok)
    {
        return label.clone();
    }
    kbm_fallback_label(key, kind)
}

/// Resolves `(label, is_active)` for a keyboard or mouse from the live device list.
pub fn kbm_info_for(key: u64, kind: KbmKind, kbm: &[KbmDeviceInfo]) -> (String, bool) {
    if let Some(dev) = kbm.iter().find(|d| d.key == key && d.kind == kind) {
        return (dev.label.clone(), dev.active);
    }
    (kbm_fallback_label(key, kind), false)
}

/// Formats the secondary badge string for a keyboard/mouse row, prepending live activity.
pub fn kbm_activity_sub_badge(dev: &KbmDeviceInfo) -> String {
    if dev.active && !dev.last_activity.is_empty() {
        format!("{} · {}", dev.last_activity, dev.badge)
    } else {
        dev.badge.clone()
    }
}

/// Returns the vector icon and human-readable label for a `StageDevice`.
pub fn stage_device_icon_and_label(dev: &StageDevice) -> (Icon, &str) {
    match dev {
        StageDevice::Keyboard { label, .. } => (Icon::Keyboard, label.as_str()),
        StageDevice::Mouse { label, .. } => (Icon::Mouse, label.as_str()),
        StageDevice::Pad { label, .. } => (Icon::Gamepad, label.as_str()),
    }
}

/// Arranges dimmed-pane device chips into centered horizontal wrapped rows when the pane
/// is wide enough (`avail_w >= 320.0`) and at least two chips fit side-by-side comfortably;
/// otherwise falls back to a centered vertical stack (1 chip per row).
pub fn layout_pane_chips(widths: &[f32], avail_w: f32, gap: f32) -> Vec<Vec<(usize, f32)>> {
    if widths.is_empty() {
        return Vec::new();
    }
    let use_horizontal =
        avail_w >= 320.0 && matches!(widths, [w0, w1, ..] if *w0 + gap + *w1 <= avail_w);
    if !use_horizontal {
        return widths
            .iter()
            .enumerate()
            .map(|(idx, &w)| vec![(idx, w.min(avail_w))])
            .collect();
    }
    let mut rows: Vec<Vec<(usize, f32)>> = Vec::new();
    let mut cur: Vec<(usize, f32)> = Vec::new();
    let mut cur_w = 0.0f32;
    for (idx, &raw_w) in widths.iter().enumerate() {
        let w = raw_w.min(avail_w);
        let needed = if cur.is_empty() { w } else { cur_w + gap + w };
        if !cur.is_empty() && needed > avail_w {
            rows.push(cur);
            cur = vec![(idx, w)];
            cur_w = w;
        } else {
            cur.push((idx, w));
            cur_w = needed;
        }
    }
    if !cur.is_empty() {
        rows.push(cur);
    }
    rows
}

/// Computed geometry for the bottom-right `P1..PN` quick-assign mini-buttons on a device card.
pub struct QuickAssignLayout {
    /// Leftmost X coordinate occupied by the quick-assign pills.
    pub pills_left: f32,
    /// Font size selected for pill labels based on player count.
    pub pill_font: f32,
    /// `(player_index, pill_rect)` pairs for hit-testing and drawing.
    pub rects: Vec<(usize, Rect)>,
}

/// Computes the right-aligned 1- or 2-row grid of `P1..PN` quick-assign mini-button rects.
/// Pass `compact = true` for the pre-launch dock and `compact = false` for the in-game sidebar.
pub fn layout_quick_assign_pills(
    card_rect: Rect,
    player_count: usize,
    compact: bool,
) -> QuickAssignLayout {
    let (pill_w, pill_gap, pill_font) = if player_count <= 4 {
        (if compact { 22.0 } else { 24.0 }, 3.0, 9.5)
    } else if player_count <= 6 {
        if compact {
            (19.0, 2.0, 9.0)
        } else {
            (21.0, 2.5, 9.0)
        }
    } else {
        (20.0, 2.0, 8.5)
    };
    let pill_h = if compact { 15.0 } else { 16.0 };
    let bottom_margin = if compact { 4.0 } else { 5.0 };
    let rows = if player_count > 8 { 2 } else { 1 };
    let per_row = player_count.div_ceil(rows).max(1);
    let pills_total_w = if player_count > 0 {
        per_row as f32 * pill_w + (per_row - 1) as f32 * pill_gap
    } else {
        0.0
    };
    let pills_left = card_rect.right() - 8.0 - pills_total_w;
    let mut rects = Vec::with_capacity(player_count);
    for r in 0..rows {
        let row_start = r * per_row;
        let row_end = (row_start + per_row).min(player_count);
        let row_y =
            card_rect.bottom() - pill_h - bottom_margin - ((rows - 1 - r) as f32) * (pill_h + 2.0);
        let mut px = card_rect.right() - 8.0;
        for i in (row_start..row_end).rev() {
            px -= pill_w;
            let pr = Rect::from_min_size(pos2(px, row_y), vec2(pill_w, pill_h));
            rects.push((i, pr));
            px -= pill_gap;
        }
    }
    QuickAssignLayout {
        pills_left,
        pill_font,
        rects,
    }
}

/// Visual state for painting a shared device card background/border/glow.
#[derive(Clone, Copy)]
pub struct DeviceCardFrame {
    /// Whether the device is currently receiving live input.
    pub active: bool,
    /// Whether the card is currently selected.
    pub selected: bool,
    /// Whether the card is dimmed (e.g. while dragging or unassigned).
    pub dimmed: bool,
    /// Hover/focus animation factor in `0.0..=1.0`.
    pub hot: f32,
    /// Border stroke width when `active` or `selected`.
    pub active_border_w: f32,
}

/// Paints the shared rounded device card surface, glow, top sheen, and border.
pub fn paint_device_card_frame(p: &egui::Painter, rect: Rect, frame: DeviceCardFrame) {
    if frame.active {
        fx::glow(p, rect, 9.0, GOOD.gamma_multiply(0.28), 10.0);
    } else if frame.selected {
        fx::glow(p, rect, 9.0, ACCENT.gamma_multiply(0.26), 9.0);
    }
    let bg = if frame.dimmed {
        CARD.gamma_multiply(0.55)
    } else if frame.selected {
        ACCENT.gamma_multiply(0.19)
    } else {
        theme::mix(CARD, CARD_HI, frame.hot)
    };
    let border = if frame.active {
        GOOD
    } else if frame.selected {
        ACCENT_HI
    } else {
        theme::mix(theme::line(), theme::line_strong(), frame.hot)
    };
    p.rect_filled(rect, 9.0, bg);
    crate::fx::paint_top_hairline(p, rect, 9.0, (10.0 + 13.0 * frame.hot) as u8);
    p.rect_stroke(
        rect,
        9.0,
        Stroke::new(
            if frame.active || frame.selected {
                frame.active_border_w
            } else {
                1.0
            },
            border,
        ),
        StrokeKind::Inside,
    );
}

const MAX_STAGE_GALLEY_CACHE: usize = 128;

#[derive(Clone, PartialEq, Eq, Hash)]
struct StageGalleyKey {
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

fn cached_stage_galley(
    p: &egui::Painter,
    text: &str,
    font: egui::FontId,
    max_w: Option<f32>,
) -> std::sync::Arc<egui::Galley> {
    let key = StageGalleyKey {
        text_hash: hash_str(text),
        text_len: text.len(),
        font_family: font.family.clone(),
        size_bits: font.size.to_bits(),
        max_w_bits: max_w.map(f32::to_bits),
        ppp_bits: p.ctx().pixels_per_point().to_bits(),
        lang: peerparty_rt::i18n::code(),
        font_gen: theme::font_gen(),
    };
    let cache_id = egui::Id::unique("ui-kit-input-stage-galleys");
    if let Some(gal) = p.ctx().data_mut(|d| {
        let map = d
            .get_temp_mut_or_insert_with::<HashMap<StageGalleyKey, std::sync::Arc<egui::Galley>>>(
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
            .get_temp_mut_or_insert_with::<HashMap<StageGalleyKey, std::sync::Arc<egui::Galley>>>(
                cache_id,
                HashMap::new,
            );
        if map.len() >= MAX_STAGE_GALLEY_CACHE {
            map.clear();
        }
        map.insert(key, cached);
    });
    gal
}

/// Paints the top-right owner badge (`P1`, `P1·2`, or `Free`) on a device card and returns its rect.
pub fn paint_owner_badge(
    p: &egui::Painter,
    card_rect: Rect,
    owner: Option<(usize, Option<usize>)>,
    player_colors: &[Color32],
) -> Rect {
    let (owner_text, owner_col) = match owner {
        Some((idx, Some(port))) => (
            std::borrow::Cow::Owned(format!("P{}·{}", idx + 1, port + 1)),
            player_colors
                .get(idx % player_colors.len().max(1))
                .copied()
                .unwrap_or(ACCENT_HI),
        ),
        Some((idx, None)) => (
            theme::player_label(idx),
            player_colors
                .get(idx % player_colors.len().max(1))
                .copied()
                .unwrap_or(ACCENT_HI),
        ),
        None => (std::borrow::Cow::Borrowed(t!("input_stage.free")), TEXT3),
    };
    let ogal = cached_stage_galley(p, &owner_text, theme::strong(10.5), None);
    let ow = ogal.size().x + 10.0;
    let orect = Rect::from_min_size(
        pos2(card_rect.right() - ow - 8.0, card_rect.top() + 7.0),
        vec2(ow, 17.0),
    );
    p.rect_filled(orect, 5.0, owner_col.gamma_multiply(0.16));
    p.galley(
        pos2(orect.left() + 5.0, orect.center().y - ogal.size().y * 0.5),
        ogal,
        owner_col,
    );
    orect
}

/// Paints single-line text clipped and truncated with an ellipsis inside `rect`.
pub fn paint_truncated_text(
    p: &egui::Painter,
    rect: Rect,
    text: &str,
    font: egui::FontId,
    color: Color32,
) {
    let gal = cached_stage_galley(p, text, font, Some(rect.width()));
    p.with_clip_rect(rect).galley(
        pos2(rect.left(), rect.center().y - gal.size().y * 0.5),
        gal,
        color,
    );
}

/// Parameters for painting one `P1..PN` quick-assign mini-pill.
#[derive(Clone, Copy)]
pub struct QuickAssignPillDraw {
    /// Zero-based player slot index.
    pub player_idx: usize,
    /// Accent color assigned to the player slot.
    pub player_col: Color32,
    /// Whether this player currently owns the device.
    pub is_owner: bool,
    /// Hover/focus animation factor in `0.0..=1.0`.
    pub hot: f32,
    /// Label font size in points.
    pub font_size: f32,
    /// Corner radius in points.
    pub radius: f32,
    /// Whether to draw an outline stroke when `is_owner` is true.
    pub stroke_owner: bool,
}

/// Paints one `P1..PN` quick-assign mini-pill.
pub fn paint_quick_assign_pill(p: &egui::Painter, rect: Rect, draw: QuickAssignPillDraw) {
    let fill = if draw.is_owner {
        draw.player_col.gamma_multiply(0.34 + 0.11 * draw.hot)
    } else {
        theme::mix(
            Color32::from_white_alpha(11),
            draw.player_col.gamma_multiply(0.25),
            draw.hot,
        )
    };
    p.rect_filled(rect, draw.radius, fill);
    if draw.is_owner && draw.stroke_owner {
        p.rect_stroke(
            rect,
            draw.radius,
            Stroke::new(1.0, draw.player_col.gamma_multiply(0.75)),
            StrokeKind::Inside,
        );
    }
    let label = theme::player_label(draw.player_idx);
    let gal = cached_stage_galley(p, &label, theme::strong(draw.font_size), None);
    let fg = if draw.is_owner {
        draw.player_col
    } else {
        theme::mix(TEXT3, draw.player_col, draw.hot)
    };
    p.galley(rect.center() - gal.size() * 0.5, gal, fg);
}

/// Paints a 6-dot drag grip handle centered at `center`.
pub fn draw_drag_grip(p: &egui::Painter, center: Pos2, color: Color32) {
    let dx = 2.4;
    let dy = 3.8;
    for row in [-1.0, 0.0, 1.0] {
        for col in [-0.5, 0.5] {
            p.circle_filled(center + vec2(col * dx * 2.0, row * dy), 1.15, color);
        }
    }
}

/// Paints a translucent rounded drop-zone pill with a dashed border.
pub fn draw_dashed_pill(p: &egui::Painter, rect: Rect, radius: f32, color: Color32) {
    let bg = Color32::from_rgba_unmultiplied(18, 24, 36, 120);
    p.rect_filled(rect, radius, bg);
    let st = Stroke::new(1.1, color);
    let dash = 6.0;
    let gap = 4.0;
    let step = dash + gap;
    let mut x = rect.left() + radius;
    while x < rect.right() - radius {
        let x2 = (x + dash).min(rect.right() - radius);
        p.line_segment([pos2(x, rect.top()), pos2(x2, rect.top())], st);
        p.line_segment([pos2(x, rect.bottom()), pos2(x2, rect.bottom())], st);
        x += step;
    }
    let mut y = rect.top() + radius;
    while y < rect.bottom() - radius {
        let y2 = (y + dash).min(rect.bottom() - radius);
        p.line_segment([pos2(rect.left(), y), pos2(rect.left(), y2)], st);
        p.line_segment([pos2(rect.right(), y), pos2(rect.right(), y2)], st);
        y += step;
    }
}

/// Paints a floating drag-and-drop ghost card centered at `center` with optional target badge.
pub fn draw_drag_ghost_card(
    p: &egui::Painter,
    center: Pos2,
    dev: &StageDevice,
    badge: Option<(&str, Color32)>,
    show_glow: bool,
    scale: f32,
    alpha: f32,
) {
    let (icon, label) = stage_device_icon_and_label(dev);
    let accent = badge.map_or(ACCENT_HI, |(_, c)| c);
    let text_col = TEXT.gamma_multiply(alpha);
    let ngal = cached_stage_galley(p, label, theme::strong(12.0), None);
    let badge_gal =
        badge.map(|(txt, c)| (cached_stage_galley(p, txt, theme::strong(11.0), None), c));
    let badge_w = badge_gal.as_ref().map_or(0.0, |(g, _)| g.size().x + 18.0);
    let w = (36.0 + ngal.size().x.min(180.0) + badge_w + 14.0) * scale;
    let h = 34.0 * scale;
    let rect = Rect::from_center_size(center, vec2(w, h));
    if show_glow {
        fx::shadow(p, rect, 10.0, 26, 8, (150.0 * alpha) as u8);
        fx::glow(p, rect, 10.0, accent.gamma_multiply(0.28 * alpha), 12.0);
    }
    p.rect_filled(rect, 10.0, CARD_HI.gamma_multiply(alpha));
    p.rect_stroke(
        rect,
        10.0,
        Stroke::new(1.5, accent.gamma_multiply(0.9 * alpha)),
        StrokeKind::Inside,
    );
    icon.paint(
        p,
        pos2(rect.left() + 18.0 * scale, rect.center().y),
        14.0 * scale,
        accent.gamma_multiply(alpha),
    );
    let text_clip = Rect::from_min_max(
        pos2(rect.left() + 32.0 * scale, rect.top()),
        pos2(
            (rect.right() - badge_w - 8.0).max(rect.left() + 48.0),
            rect.bottom(),
        ),
    );
    p.with_clip_rect(text_clip).galley(
        pos2(text_clip.left(), rect.center().y - ngal.size().y * 0.5),
        ngal,
        text_col,
    );
    if let Some((bgal, bcol)) = badge_gal {
        let bw = bgal.size().x + 12.0;
        let br = Rect::from_min_size(
            pos2(rect.right() - bw - 6.0, rect.center().y - 10.0),
            vec2(bw, 20.0),
        );
        p.rect_filled(br, 6.0, bcol.gamma_multiply(alpha));
        p.galley(
            br.center() - bgal.size() * 0.5,
            bgal,
            Color32::WHITE.gamma_multiply(alpha),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_kbm(key: u64, kind: KbmKind, label: &str, active: bool, last: &str) -> KbmDeviceInfo {
        let prefix = match kind {
            KbmKind::Keyboard => "kb",
            KbmKind::Mouse => "mouse",
        };
        KbmDeviceInfo {
            key,
            token: format!("{prefix}:{key:016x}"),
            kind,
            label: label.into(),
            badge: "USB".into(),
            active,
            last_activity: last.into(),
        }
    }

    #[test]
    fn owner_of_device_kbm_and_pad_lookup() {
        let profiles = vec![
            InstanceInputs {
                keyboard: KbmDeviceBinding::Pinned(0x11),
                mouse: KbmDeviceBinding::None,
                pads: vec![
                    PadPortBinding::AnyPad,
                    PadPortBinding::Pinned(DevicePin::XInput(2)),
                ],
                mode: InstanceInputMode::Custom,
            },
            InstanceInputs {
                keyboard: KbmDeviceBinding::Shared,
                mouse: KbmDeviceBinding::Pinned(0x22),
                pads: Vec::new(),
                mode: InstanceInputMode::Custom,
            },
        ];

        assert_eq!(owner_of_kbm(&profiles, KbmKind::Keyboard, 0x11), Some(0));
        assert_eq!(owner_of_kbm(&profiles, KbmKind::Mouse, 0x22), Some(1));
        assert_eq!(owner_of_kbm(&profiles, KbmKind::Mouse, 0x11), None);
        assert_eq!(owner_of_pad(&profiles, "xi:2"), Some((0, 1)));
        assert_eq!(owner_of_pad(&profiles, "xi:0"), None);
        assert_eq!(owner_of_pad(&profiles, "not-a-pin"), None);

        let kb = StageDevice::Keyboard {
            key: 0x11,
            label: "KB".into(),
        };
        let ms = StageDevice::Mouse {
            key: 0x22,
            label: "Mouse".into(),
        };
        let pad = StageDevice::Pad {
            pin: DevicePin::XInput(2),
            token: "xi:2".into(),
            label: "Pad".into(),
        };
        assert_eq!(owner_of_device(&profiles, &kb), Some((0, None)));
        assert_eq!(owner_of_device(&profiles, &ms), Some((1, None)));
        assert_eq!(owner_of_device(&profiles, &pad), Some((0, Some(1))));
    }

    #[test]
    fn next_unassigned_pane_skips_watch_only_and_occupied_panes() {
        let kb = StageDevice::Keyboard {
            key: 0x10,
            label: "KB".into(),
        };
        let profiles = vec![
            InstanceInputs {
                keyboard: KbmDeviceBinding::Pinned(0x10),
                ..InstanceInputs::auto()
            },
            InstanceInputs {
                mode: InstanceInputMode::WatchOnly,
                ..InstanceInputs::auto()
            },
            InstanceInputs {
                keyboard: KbmDeviceBinding::Pinned(0x99),
                ..InstanceInputs::auto()
            },
            InstanceInputs::auto(),
        ];
        // P1 owns `kb`, P2 is WatchOnly, P3 already pins another keyboard -> pick P4 (index 3).
        assert_eq!(next_unassigned_pane(&profiles, &kb, 4, &[]), 3);

        // When all visible panes are occupied, wraps to the pane after current owner.
        let panes = vec![
            (0, Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0))),
            (2, Rect::from_min_size(pos2(100.0, 0.0), vec2(100.0, 100.0))),
        ];
        assert_eq!(next_unassigned_pane(&profiles, &kb, 4, &panes), 2);
    }

    #[test]
    fn step_target_pane_navigates_grid_and_wraps() {
        let panes = vec![
            (0, Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0))),
            (1, Rect::from_min_size(pos2(120.0, 0.0), vec2(100.0, 100.0))),
            (2, Rect::from_min_size(pos2(0.0, 120.0), vec2(100.0, 100.0))),
            (
                3,
                Rect::from_min_size(pos2(120.0, 120.0), vec2(100.0, 100.0)),
            ),
        ];
        assert_eq!(step_target_pane(0, pad::RIGHT, &panes, 4), 1);
        assert_eq!(step_target_pane(0, pad::DOWN, &panes, 4), 2);
        assert_eq!(step_target_pane(3, pad::LEFT, &panes, 4), 2);
        assert_eq!(step_target_pane(3, pad::UP, &panes, 4), 1);
        // Past the last pane wraps to the first.
        assert_eq!(step_target_pane(3, pad::RIGHT, &panes, 4), 0);
        // Single visible pane stays put.
        assert_eq!(step_target_pane(0, pad::RIGHT, &panes[1..2], 4), 1);
    }

    #[test]
    fn kbm_label_and_info_resolution_fallback_order() {
        let live = vec![test_kbm(0x1234, KbmKind::Keyboard, "Live KB", true, "W")];
        let mut names = HashMap::new();
        names.insert("mouse:00000000deadbeef".into(), "Saved Mouse".into());

        assert_eq!(
            kbm_label(0x1234, KbmKind::Keyboard, &live, &names),
            "Live KB"
        );
        assert_eq!(
            kbm_label(0xdeadbeef, KbmKind::Mouse, &live, &names),
            "Saved Mouse"
        );
        assert_eq!(
            kbm_label(0xabcd_0000_0000_0001, KbmKind::Keyboard, &live, &names),
            "Keyboard #abcd"
        );

        assert_eq!(
            kbm_info_for(0x1234, KbmKind::Keyboard, &live),
            ("Live KB".into(), true)
        );
        assert_eq!(
            kbm_info_for(0xbeef_0000_0000_0002, KbmKind::Mouse, &live),
            ("Mouse #beef".into(), false)
        );
    }

    #[test]
    fn kbm_activity_sub_badge_and_device_icon_helpers() {
        let active = test_kbm(0x1, KbmKind::Keyboard, "KB", true, "Space");
        let idle = test_kbm(0x2, KbmKind::Mouse, "M", false, "LMB");
        assert_eq!(kbm_activity_sub_badge(&active), "Space · USB");
        assert_eq!(kbm_activity_sub_badge(&idle), "USB");

        let kb = StageDevice::Keyboard {
            key: 1,
            label: "Desk KB".into(),
        };
        let (icon, lbl) = stage_device_icon_and_label(&kb);
        assert!(matches!(icon, Icon::Keyboard));
        assert_eq!(lbl, "Desk KB");
    }

    #[test]
    fn layout_pane_chips_switches_between_rows_and_stack() {
        assert!(layout_pane_chips(&[], 400.0, 8.0).is_empty());
        assert_eq!(
            layout_pane_chips(&[180.0, 160.0], 520.0, 8.0),
            vec![vec![(0, 180.0), (1, 160.0)]]
        );
        assert_eq!(
            layout_pane_chips(&[180.0, 170.0, 190.0], 400.0, 8.0),
            vec![vec![(0, 180.0), (1, 170.0)], vec![(2, 190.0)]]
        );
        assert_eq!(
            layout_pane_chips(&[120.0, 120.0], 280.0, 8.0),
            vec![vec![(0, 120.0)], vec![(1, 120.0)]]
        );
    }

    #[test]
    fn layout_quick_assign_pills_single_and_two_row_geometry() {
        let card = Rect::from_min_size(pos2(0.0, 0.0), vec2(260.0, 64.0));
        let four = layout_quick_assign_pills(card, 4, true);
        assert_eq!(four.rects.len(), 4);
        assert!(four.pills_left > 0.0 && four.pills_left < card.right());
        // All 4 pills share one row in single-row mode.
        let y0 = four.rects[0].1.min.y;
        assert!(four.rects.iter().all(|(_, r)| (r.min.y - y0).abs() < 0.01));

        // 10 players wraps into 2 distinct rows (5 per row).
        let ten = layout_quick_assign_pills(card, 10, false);
        assert_eq!(ten.rects.len(), 10);
        let row0_y = ten.rects[0].1.min.y;
        let row1_y = ten.rects[5].1.min.y;
        assert!(row0_y < row1_y);
    }

    #[test]
    fn stage_galley_cache_keys_font_width_and_ignores_alpha() {
        use std::sync::Arc;
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut p_before = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let a = cached_stage_galley(p, "P1", theme::strong(10.5), None);
            let b = cached_stage_galley(p, "P1", theme::strong(10.5), None);
            assert!(Arc::ptr_eq(&a, &b));

            let other_size = cached_stage_galley(p, "P1", theme::strong(12.0), None);
            assert!(!Arc::ptr_eq(&a, &other_size));

            let other_fam = cached_stage_galley(p, "P1", egui::FontId::monospace(10.5), None);
            assert!(!Arc::ptr_eq(&a, &other_fam));

            let t1 = cached_stage_galley(p, "Long label", theme::strong(12.0), Some(60.0));
            let t2 = cached_stage_galley(p, "Long label", theme::strong(12.0), Some(60.0));
            let t_wide = cached_stage_galley(p, "Long label", theme::strong(12.0), Some(120.0));
            assert!(Arc::ptr_eq(&t1, &t2));
            assert!(!Arc::ptr_eq(&t1, &t_wide));

            let dev = StageDevice::Keyboard {
                key: 1,
                label: "Desk KB".into(),
            };
            draw_drag_ghost_card(
                p,
                pos2(50.0, 50.0),
                &dev,
                Some(("P1", ACCENT_HI)),
                false,
                1.0,
                0.5,
            );
            let g_half = cached_stage_galley(p, "Desk KB", theme::strong(12.0), None);
            draw_drag_ghost_card(
                p,
                pos2(50.0, 50.0),
                &dev,
                Some(("P1", ACCENT_HI)),
                false,
                1.0,
                1.0,
            );
            let g_full = cached_stage_galley(p, "Desk KB", theme::strong(12.0), None);
            assert!(Arc::ptr_eq(&g_half, &g_full));
            p_before = Some(g_full);
        })
        .textures_delta
        .clear();

        ctx.set_pixels_per_point(2.0);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let g_dpi = cached_stage_galley(ui.painter(), "Desk KB", theme::strong(12.0), None);
            assert!(p_before.as_ref().is_some_and(|g| !Arc::ptr_eq(g, &g_dpi)));
        })
        .textures_delta
        .clear();
    }
}
