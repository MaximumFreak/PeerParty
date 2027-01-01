//! Small shared button helpers for the Input Stage modal.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{self, Color32, Sense, pos2, vec2};

use peerparty_ui_kit::theme::{self, TEXT};
use peerparty_ui_kit::widgets;

#[derive(Clone, Default)]
struct MiniBtnGalleyCache {
    ppp_bits: u32,
    entries: HashMap<String, Arc<egui::Galley>>,
}

const MINI_BTN_CACHE_CAP: usize = 64;

fn cached_mini_btn_galley(
    ctx: &egui::Context,
    painter: &egui::Painter,
    label: &str,
) -> Arc<egui::Galley> {
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let id = egui::Id::unique("input-stage-mini-btn-galleys");
    if let Some(hit) = ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_insert_with(id, MiniBtnGalleyCache::default);
        if cache.ppp_bits != ppp_bits {
            cache.ppp_bits = ppp_bits;
            cache.entries.clear();
        }
        cache.entries.get(label).cloned()
    }) {
        return hit;
    }
    let gal = painter.layout_no_wrap(label.to_owned(), theme::strong(11.0), Color32::PLACEHOLDER);
    ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_insert_with(id, MiniBtnGalleyCache::default);
        if cache.ppp_bits != ppp_bits {
            cache.ppp_bits = ppp_bits;
            cache.entries.clear();
        }
        if cache.entries.len() >= MINI_BTN_CACHE_CAP {
            cache.entries.clear();
        }
        cache.entries.insert(label.to_owned(), Arc::clone(&gal));
    });
    gal
}

pub(super) fn mini_btn_width(ui: &egui::Ui, label: &str) -> f32 {
    cached_mini_btn_galley(ui.ctx(), ui.painter(), label)
        .size()
        .x
        + 12.0
}

pub(super) fn mini_btn(ui: &mut egui::Ui, label: &str, color: Color32) -> bool {
    let gal = cached_mini_btn_galley(ui.ctx(), ui.painter(), label);
    let (r, resp) = ui.allocate_exact_size(vec2(gal.size().x + 12.0, 22.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("hot"),
        resp.hovered() || widgets::is_focused(&resp),
    );
    ui.painter()
        .rect_filled(r, 6.0, Color32::from_white_alpha((8.0 + 12.0 * hot) as u8));
    ui.painter().galley(
        pos2(
            r.center().x - gal.size().x / 2.0,
            r.center().y - gal.size().y / 2.0,
        ),
        gal,
        theme::mix(color, TEXT, hot),
    );
    widgets::ring(ui, &resp, 6.0);
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mini_btn_galley_cache_hits_and_invalidates_on_ppp_and_text() {
        let ctx = egui::Context::default();
        let mut first = None;
        let mut second = None;
        let mut other = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            first = Some(cached_mini_btn_galley(ui.ctx(), ui.painter(), "Clear"));
            second = Some(cached_mini_btn_galley(ui.ctx(), ui.painter(), "Clear"));
            other = Some(cached_mini_btn_galley(ui.ctx(), ui.painter(), "Auto"));
        })
        .textures_delta
        .clear();
        if let (Some(a), Some(b), Some(c)) = (first.as_ref(), second.as_ref(), other.as_ref()) {
            assert!(Arc::ptr_eq(a, b));
            assert!(!Arc::ptr_eq(a, c));
        } else {
            panic!("expected cached mini_btn galleys");
        }

        ctx.set_pixels_per_point(2.0);
        let mut scaled = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            scaled = Some(cached_mini_btn_galley(ui.ctx(), ui.painter(), "Clear"));
        })
        .textures_delta
        .clear();
        if let (Some(a), Some(s)) = (first.as_ref(), scaled.as_ref()) {
            assert!(!Arc::ptr_eq(a, s));
        } else {
            panic!("expected scaled mini_btn galley");
        }
    }
}
