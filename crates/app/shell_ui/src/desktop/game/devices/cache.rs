//! Temp-storage `Arc<egui::Galley>` caches for per-player device picker rows and the live
//! hardware summary pill.

use std::sync::Arc;

use eframe::egui::{self, Color32};
use peerparty_rt::t;
use peerparty_ui_kit::theme;

struct CachedHwPillGalley {
    ppp_bits: u32,
    lang: &'static str,
    max_pill_w_bits: u32,
    pads: usize,
    kb: usize,
    mouse: usize,
    galley: Arc<egui::Galley>,
}

pub(super) struct CachedPickerGalleys {
    ppp_bits: u32,
    text_w_bits: u32,
    label: String,
    pub(super) badge: String,
    pub(super) badge_gal: Option<Arc<egui::Galley>>,
    pub(super) label_gal: Arc<egui::Galley>,
}

pub(super) struct PickerCacheEntry<'a> {
    pub(super) ppp_bits: u32,
    pub(super) text_w_bits: u32,
    pub(super) label: &'a str,
    pub(super) badge: &'a str,
    pub(super) badge_gal: Option<Arc<egui::Galley>>,
    pub(super) label_gal: Arc<egui::Galley>,
}

pub(super) fn hw_pill_galley(
    ctx: &egui::Context,
    painter: &egui::Painter,
    max_pill_w: f32,
    pads: usize,
    kb: usize,
    mouse: usize,
) -> Arc<egui::Galley> {
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let max_pill_w_bits = max_pill_w.to_bits();
    let cache_id = egui::Id::unique("player-devices-hw-pill-galley");
    if let Some(hit) = ctx.data(|d| d.get_temp::<Arc<CachedHwPillGalley>>(cache_id))
        && hit.ppp_bits == ppp_bits
        && hit.lang == lang
        && hit.max_pill_w_bits == max_pill_w_bits
        && (hit.pads, hit.kb, hit.mouse) == (pads, kb, mouse)
    {
        return Arc::clone(&hit.galley);
    }
    let mut parts: Vec<String> = Vec::new();
    if pads > 0 {
        parts.push(t!("game.input_count", n = pads));
    }
    if kb > 1 {
        parts.push(t!("game.input_kb_count", n = kb));
    }
    if mouse > 1 {
        parts.push(t!("game.input_mouse_count", n = mouse));
    }
    let pill_text = if parts.is_empty() {
        t!("game.input_none_found").to_string()
    } else {
        parts.join(" · ")
    };
    let mut job = egui::text::LayoutJob::simple_singleline(
        pill_text,
        theme::font(11.0),
        Color32::PLACEHOLDER,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width((max_pill_w - 22.0).max(40.0));
    let galley = painter.layout_job(job);
    let entry = Arc::new(CachedHwPillGalley {
        ppp_bits,
        lang,
        max_pill_w_bits,
        pads,
        kb,
        mouse,
        galley: Arc::clone(&galley),
    });
    ctx.data_mut(|d| d.insert_temp(cache_id, entry));
    galley
}

pub(super) fn load_picker_cache(
    ctx: &egui::Context,
    cache_id: egui::Id,
) -> Option<Arc<CachedPickerGalleys>> {
    ctx.data(|d| d.get_temp::<Arc<CachedPickerGalleys>>(cache_id))
}

pub(super) fn badge_galley(
    cached: Option<&Arc<CachedPickerGalleys>>,
    painter: &egui::Painter,
    ppp_bits: u32,
    badge: &str,
) -> (Arc<egui::Galley>, bool) {
    if let Some(hit) = cached
        && hit.ppp_bits == ppp_bits
        && hit.badge == badge
        && let Some(bg) = hit.badge_gal.as_ref()
    {
        return (Arc::clone(bg), false);
    }
    (
        painter.layout_no_wrap(badge.to_owned(), theme::font(11.0), Color32::PLACEHOLDER),
        true,
    )
}

pub(super) fn label_galley(
    cached: Option<&Arc<CachedPickerGalleys>>,
    painter: &egui::Painter,
    ppp_bits: u32,
    text_w: f32,
    label: &str,
) -> (Arc<egui::Galley>, bool) {
    let text_w_bits = text_w.to_bits();
    if let Some(hit) = cached
        && hit.ppp_bits == ppp_bits
        && hit.text_w_bits == text_w_bits
        && hit.label == label
    {
        return (Arc::clone(&hit.label_gal), false);
    }
    let mut job = egui::text::LayoutJob::simple_singleline(
        label.to_owned(),
        theme::font(13.0),
        Color32::PLACEHOLDER,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(text_w);
    (painter.layout_job(job), true)
}

pub(super) fn store_picker_cache(
    ctx: &egui::Context,
    cache_id: egui::Id,
    entry: PickerCacheEntry<'_>,
) {
    let cached = Arc::new(CachedPickerGalleys {
        ppp_bits: entry.ppp_bits,
        text_w_bits: entry.text_w_bits,
        label: entry.label.to_owned(),
        badge: entry.badge.to_owned(),
        badge_gal: entry.badge_gal,
        label_gal: entry.label_gal,
    });
    ctx.data_mut(|d| d.insert_temp(cache_id, cached));
}
