//! Shared row context and argument structs for `players` and `players_rows`.

use std::borrow::Cow;

use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, vec2};

use super::{ShellPlayerRow, ShellSessionView};
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, R_MD, TEXT2};
use peerparty_ui_kit::widgets;

pub(super) struct LocalRowCtx<'a> {
    pub(super) view: &'a ShellSessionView,
    pub(super) active_copy: usize,
    pub(super) active_game: &'a peerparty_rt::game_state::GameState,
    pub(super) pl: &'a ShellPlayerRow,
    pub(super) col: Color32,
    pub(super) is_active: bool,
    pub(super) is_starting: bool,
    pub(super) matched_peer: Option<&'a peerparty_rt::game_state::Peer>,
    pub(super) expanded: bool,
    pub(super) has_own_ip: bool,
    pub(super) local_ip: Option<Cow<'a, str>>,
    pub(super) internet_ip: Option<&'a str>,
}

pub(super) struct LocalPlayerRowArgs<'a> {
    pub(super) view: &'a ShellSessionView,
    pub(super) active_copy: usize,
    pub(super) active_game: &'a peerparty_rt::game_state::GameState,
    pub(super) pl: &'a ShellPlayerRow,
    pub(super) matched_peer: Option<&'a peerparty_rt::game_state::Peer>,
}

pub(super) struct PeerRowArgs<'a> {
    pub(super) active_copy: usize,
    pub(super) total_players: usize,
    pub(super) game: &'a peerparty_rt::game_state::GameState,
    pub(super) peer: &'a peerparty_rt::game_state::Peer,
}

pub(super) fn draw_warn_card(
    ui: &mut egui::Ui,
    icon: Icon,
    color: Color32,
    title: &str,
    body: &str,
    right: impl FnOnce(&mut egui::Ui),
) {
    let out = egui::Frame::new()
        .fill(color.gamma_multiply(0.13))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.55)))
        .corner_radius(CornerRadius::same(R_MD))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            widgets::action_row(ui, right, |ui| {
                let (ir, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                icon.paint(ui.painter(), ir.center(), 13.5, color);
                ui.add(
                    egui::Label::new(RichText::new(title).font(theme::strong(12.0)).color(color))
                        .wrap(),
                );
            });
            if !body.is_empty() {
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(RichText::new(body).font(theme::font(11.0)).color(TEXT2))
                        .wrap(),
                );
            }
        });
    let r = out.response.rect;
    peerparty_ui_kit::fx::paint_top_hairline(ui.painter(), r, R_MD as f32, 20);
}
