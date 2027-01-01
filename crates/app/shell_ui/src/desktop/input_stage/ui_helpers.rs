//! Small shared button helpers for the Input Stage modal.

use eframe::egui::{self, Color32, Sense, pos2, vec2};

use peerparty_ui_kit::theme::{self, TEXT};
use peerparty_ui_kit::widgets;

pub(super) fn mini_btn_width(ui: &egui::Ui, label: &str) -> f32 {
    ui.painter()
        .layout_no_wrap(label.to_string(), theme::strong(11.0), TEXT)
        .size()
        .x
        + 12.0
}

pub(super) fn mini_btn(ui: &mut egui::Ui, label: &str, color: Color32) -> bool {
    let gal =
        ui.painter()
            .layout_no_wrap(label.to_string(), theme::strong(11.0), Color32::PLACEHOLDER);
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
