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

struct CachedHeaderGalleys {
    ppp_bits: u32,
    lang: &'static str,
    configure_gal: Arc<egui::Galley>,
    title_nat_w: f32,
}

pub(super) fn header_galleys(
    ctx: &egui::Context,
    painter: &egui::Painter,
) -> (Arc<egui::Galley>, f32) {
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let cache_id = egui::Id::unique("player-devices-header-galleys");
    if let Some(hit) = ctx.data(|d| d.get_temp::<Arc<CachedHeaderGalleys>>(cache_id))
        && hit.ppp_bits == ppp_bits
        && hit.lang == lang
    {
        return (Arc::clone(&hit.configure_gal), hit.title_nat_w);
    }
    let configure_gal = painter.layout_no_wrap(
        t!("game.input_configure").to_string(),
        theme::strong(11.5),
        Color32::PLACEHOLDER,
    );
    let title_nat_w = painter
        .layout_no_wrap(
            t!("game.player_inputs").to_string(),
            theme::font(13.5),
            Color32::PLACEHOLDER,
        )
        .size()
        .x
        + 2.0;
    ctx.data_mut(|d| {
        d.insert_temp(
            cache_id,
            Arc::new(CachedHeaderGalleys {
                ppp_bits,
                lang,
                configure_gal: Arc::clone(&configure_gal),
                title_nat_w,
            }),
        );
    });
    (configure_gal, title_nat_w)
}

struct CachedCancelGalley {
    ppp_bits: u32,
    lang: &'static str,
    galley: Arc<egui::Galley>,
}

pub(super) fn cancel_galley(ctx: &egui::Context, painter: &egui::Painter) -> Arc<egui::Galley> {
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let cache_id = egui::Id::unique("player-devices-cancel-galley");
    if let Some(hit) = ctx.data(|d| d.get_temp::<Arc<CachedCancelGalley>>(cache_id))
        && hit.ppp_bits == ppp_bits
        && hit.lang == lang
    {
        return Arc::clone(&hit.galley);
    }
    let galley = painter.layout_no_wrap(
        t!("game.input_cancel").to_string(),
        theme::font(12.0),
        Color32::PLACEHOLDER,
    );
    ctx.data_mut(|d| {
        d.insert_temp(
            cache_id,
            Arc::new(CachedCancelGalley {
                ppp_bits,
                lang,
                galley: Arc::clone(&galley),
            }),
        );
    });
    galley
}

struct CachedListeningGalley {
    ppp_bits: u32,
    lang: &'static str,
    max_w_bits: u32,
    galley: Arc<egui::Galley>,
}

pub(super) fn listening_galley(
    ctx: &egui::Context,
    painter: &egui::Painter,
    max_w: f32,
) -> Arc<egui::Galley> {
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let max_w_bits = max_w.to_bits();
    let cache_id = egui::Id::unique("player-devices-listening-galley");
    if let Some(hit) = ctx.data(|d| d.get_temp::<Arc<CachedListeningGalley>>(cache_id))
        && hit.ppp_bits == ppp_bits
        && hit.lang == lang
        && hit.max_w_bits == max_w_bits
    {
        return Arc::clone(&hit.galley);
    }
    let mut job = egui::text::LayoutJob::simple_singleline(
        t!("game.input_listening").to_string(),
        theme::strong(12.5),
        Color32::PLACEHOLDER,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
    let galley = painter.layout_job(job);
    ctx.data_mut(|d| {
        d.insert_temp(
            cache_id,
            Arc::new(CachedListeningGalley {
                ppp_bits,
                lang,
                max_w_bits,
                galley: Arc::clone(&galley),
            }),
        );
    });
    galley
}

struct CachedMenuRowPills {
    ppp_bits: u32,
    lang: &'static str,
    owner: Option<String>,
    badge: String,
    owner_gal: Option<Arc<egui::Galley>>,
    badge_gal: Option<Arc<egui::Galley>>,
}

pub(super) fn menu_row_pill_galleys(
    ctx: &egui::Context,
    painter: &egui::Painter,
    row_id: egui::Id,
    owner: Option<&str>,
    badge: &str,
) -> (Option<Arc<egui::Galley>>, Option<Arc<egui::Galley>>) {
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let cache_id = row_id.with("menu-row-pills");
    if let Some(hit) = ctx.data(|d| d.get_temp::<Arc<CachedMenuRowPills>>(cache_id))
        && hit.ppp_bits == ppp_bits
        && hit.lang == lang
        && hit.owner.as_deref() == owner
        && hit.badge == badge
    {
        return (
            hit.owner_gal.as_ref().map(Arc::clone),
            hit.badge_gal.as_ref().map(Arc::clone),
        );
    }
    let owner_gal = owner.map(|own| {
        painter.layout_no_wrap(own.to_owned(), theme::strong(10.5), Color32::PLACEHOLDER)
    });
    let badge_gal = (!badge.is_empty())
        .then(|| painter.layout_no_wrap(badge.to_owned(), theme::font(11.0), Color32::PLACEHOLDER));
    ctx.data_mut(|d| {
        d.insert_temp(
            cache_id,
            Arc::new(CachedMenuRowPills {
                ppp_bits,
                lang,
                owner: owner.map(str::to_owned),
                badge: badge.to_owned(),
                owner_gal: owner_gal.as_ref().map(Arc::clone),
                badge_gal: badge_gal.as_ref().map(Arc::clone),
            }),
        );
    });
    (owner_gal, badge_gal)
}

struct CachedMenuRowLabel {
    ppp_bits: u32,
    lang: &'static str,
    selected: bool,
    text_w_bits: u32,
    label: String,
    galley: Arc<egui::Galley>,
}

pub(super) fn menu_row_label_galley(
    ctx: &egui::Context,
    painter: &egui::Painter,
    row_id: egui::Id,
    label: &str,
    selected: bool,
    text_w: f32,
) -> Arc<egui::Galley> {
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let text_w_bits = text_w.to_bits();
    let cache_id = row_id.with("menu-row-label");
    if let Some(hit) = ctx.data(|d| d.get_temp::<Arc<CachedMenuRowLabel>>(cache_id))
        && hit.ppp_bits == ppp_bits
        && hit.lang == lang
        && hit.selected == selected
        && hit.text_w_bits == text_w_bits
        && hit.label == label
    {
        return Arc::clone(&hit.galley);
    }
    let font = if selected {
        theme::strong(13.0)
    } else {
        theme::font(13.0)
    };
    let mut job =
        egui::text::LayoutJob::simple_singleline(label.to_owned(), font, Color32::PLACEHOLDER);
    job.wrap = egui::text::TextWrapping::truncate_at_width(text_w);
    let galley = painter.layout_job(job);
    ctx.data_mut(|d| {
        d.insert_temp(
            cache_id,
            Arc::new(CachedMenuRowLabel {
                ppp_bits,
                lang,
                selected,
                text_w_bits,
                label: label.to_owned(),
                galley: Arc::clone(&galley),
            }),
        );
    });
    galley
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_galley_caches_hit_and_invalidate_on_ppp_and_text() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test-device-menu-row");
        let mut h1 = None;
        let mut h2 = None;
        let mut c1 = None;
        let mut c2 = None;
        let mut p1 = None;
        let mut p2 = None;
        let mut l1 = None;
        let mut l2 = None;
        let mut l_diff = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            h1 = Some(header_galleys(ui.ctx(), ui.painter()).0);
            h2 = Some(header_galleys(ui.ctx(), ui.painter()).0);
            c1 = Some(cancel_galley(ui.ctx(), ui.painter()));
            c2 = Some(cancel_galley(ui.ctx(), ui.painter()));
            p1 = menu_row_pill_galleys(ui.ctx(), ui.painter(), id, Some("P2"), "XInput").0;
            p2 = menu_row_pill_galleys(ui.ctx(), ui.painter(), id, Some("P2"), "XInput").0;
            l1 = Some(menu_row_label_galley(
                ui.ctx(),
                ui.painter(),
                id,
                "Controller 1",
                false,
                180.0,
            ));
            l2 = Some(menu_row_label_galley(
                ui.ctx(),
                ui.painter(),
                id,
                "Controller 1",
                false,
                180.0,
            ));
            l_diff = Some(menu_row_label_galley(
                ui.ctx(),
                ui.painter(),
                id,
                "Controller 2",
                false,
                180.0,
            ));
        })
        .textures_delta
        .clear();
        if let (
            Some(a),
            Some(b),
            Some(ca),
            Some(cb),
            Some(pa),
            Some(pb),
            Some(la),
            Some(lb),
            Some(ld),
        ) = (
            h1.as_ref(),
            h2.as_ref(),
            c1.as_ref(),
            c2.as_ref(),
            p1.as_ref(),
            p2.as_ref(),
            l1.as_ref(),
            l2.as_ref(),
            l_diff.as_ref(),
        ) {
            assert!(Arc::ptr_eq(a, b));
            assert!(Arc::ptr_eq(ca, cb));
            assert!(Arc::ptr_eq(pa, pb));
            assert!(Arc::ptr_eq(la, lb));
            assert!(!Arc::ptr_eq(la, ld));
        } else {
            panic!("expected cached device galleys");
        }

        ctx.set_pixels_per_point(2.0);
        let mut h_scaled = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            h_scaled = Some(header_galleys(ui.ctx(), ui.painter()).0);
        })
        .textures_delta
        .clear();
        if let (Some(a), Some(s)) = (h1.as_ref(), h_scaled.as_ref()) {
            assert!(!Arc::ptr_eq(a, s));
        } else {
            panic!("expected scaled header galley");
        }
    }
}
