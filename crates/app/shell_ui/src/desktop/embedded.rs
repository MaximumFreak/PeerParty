//! Embedded in-game Library drawer, switch confirmation bar, input-stage modal,
//! and now-playing bar for [`DesktopState`].

use eframe::egui::{self, Color32, Margin, Rect, Sense, pos2, vec2};

use super::*;
use crate::types::LibraryPanelOutcome;
use peerparty_input::input_hub::KbmDeviceInfo;
use peerparty_input::pad::DeviceInfo;
use peerparty_rt::t;
use peerparty_ui_kit::theme::{ACCENT, TEXT};

/// Inputs required to render the embedded Library panel inside the in-game overlay.
pub struct EmbeddedLibraryArgs<'a> {
    /// Display name of the currently running game.
    pub live_game_name: &'a str,
    /// Number of active players in the running session.
    pub live_players: usize,
    /// Smoothed FPS reported for the running session.
    pub live_fps: f32,
    /// Tracks whether the user has confirmed closing the running session.
    pub confirm_close: &'a mut bool,
    /// Currently connected gamepads supplied by `InputHub`.
    pub live_pads: &'a [DeviceInfo],
    /// Currently connected keyboard/mouse devices supplied by `InputHub`.
    pub live_kbm: &'a [KbmDeviceInfo],
}

impl DesktopState {
    /// Renders the embedded Library panel inside the in-game shell overlay.
    pub fn draw_library_embedded(
        &mut self,
        ui: &mut egui::Ui,
        args: EmbeddedLibraryArgs<'_>,
    ) -> LibraryPanelOutcome {
        let EmbeddedLibraryArgs {
            live_game_name,
            live_players,
            live_fps,
            confirm_close,
            live_pads,
            live_kbm,
        } = args;
        if !self.shell.library_scan_started {
            self.shell.library_scan_started = true;
            self.lib.rescan(ui.ctx(), &self.settings, &self.backend);
        }
        let mut outcome = LibraryPanelOutcome::default();
        let ctx = ui.ctx().clone();

        embedded_now_playing_bar(
            ui,
            live_game_name,
            live_players,
            live_fps,
            confirm_close,
            &mut outcome,
        );
        self.embedded_switch_confirm_bar(ui, live_game_name, &mut outcome);
        ui.add_space(6.0);

        let had_stage = self.modals.input_stage.is_some();
        self.embedded_details_drawer(ui, &ctx);
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(Color32::TRANSPARENT)
                    .inner_margin(Margin {
                        left: 0,
                        right: 16,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
                let p = ui.painter();
                let full = ui.clip_rect();
                fx::light(
                    p,
                    pos2(full.left() + full.width() * 0.3, full.top() - 40.0),
                    vec2(full.width() * 0.6, 260.0),
                    ACCENT.gamma_multiply(0.06),
                );
                nav::scope(ui, "shell-library", |ui| self.library(ui));
            });
        nav::bridge_down(&ctx, "shell-top-bar", "shell-library");
        self.embedded_input_stage_modal(&ctx, had_stage, live_pads, live_kbm);
        outcome
    }

    fn embedded_switch_confirm_bar(
        &mut self,
        ui: &mut egui::Ui,
        live_game_name: &str,
        outcome: &mut LibraryPanelOutcome,
    ) {
        ui.push_id("embedded-switch-confirm", |ui| {
            if let Some(req) = self.modals.pending_switch_game.clone() {
                ui.add_space(8.0);
                let sw_out = nav::scope_trapped(ui, "shell-switch-confirm", |ui| {
                    egui::Frame::new()
                        .fill(ACCENT.gamma_multiply(0.14))
                        .stroke(egui::Stroke::new(1.2, ACCENT.gamma_multiply(0.65)))
                        .corner_radius(egui::CornerRadius::same(theme::R_MD))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            widgets::action_row(
                                ui,
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    if shell_chrome::pill_button(ui, t!("common.cancel"), false) {
                                        self.modals.pending_switch_game = None;
                                    }
                                    if shell_chrome::resume_button(ui, t!("shell.switch_game"))
                                        .clicked()
                                    {
                                        outcome.switch_game =
                                            self.modals.pending_switch_game.take();
                                    }
                                },
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(t!(
                                                "shell.switch_confirm",
                                                next = req.name,
                                                current = live_game_name
                                            ))
                                            .font(theme::strong(13.0))
                                            .color(TEXT),
                                        )
                                        .wrap(),
                                    );
                                },
                            );
                        })
                });
                let sr = sw_out.response.rect;
                let shi = Rect::from_min_size(
                    sr.min + vec2(theme::R_MD as f32, 1.0),
                    vec2((sr.width() - 2.0 * theme::R_MD as f32).max(0.0), 1.0),
                );
                ui.painter()
                    .rect_filled(shi, 0.5, Color32::from_white_alpha(24));
            }
        });
    }

    fn embedded_details_drawer(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if let Some(key) = self.lib.selected.clone() {
            nav::bridge_horizontal(ctx, "shell-library", "shell-details");
            let (det_ease, det_slide) = self.details_anim(ctx);
            let wide = ui.available_width() >= 1120.0;
            egui::Panel::right("embedded-game-details")
                .resizable(false)
                .show_separator_line(false)
                .exact_size(if wide { 424.0 } else { 392.0 })
                .frame(
                    egui::Frame::new()
                        .fill(Color32::TRANSPARENT)
                        .inner_margin(Margin {
                            left: (8 + det_slide).max(0),
                            right: (20 - det_slide).max(0),
                            top: 6,
                            bottom: 14,
                        }),
                )
                .show(ui, |ui| {
                    if det_ease < 1.0 {
                        ui.multiply_opacity(det_ease);
                    }
                    let card_out = egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(
                            theme::SURFACE.r(),
                            theme::SURFACE.g(),
                            theme::SURFACE.b(),
                            248,
                        ))
                        .stroke(egui::Stroke::new(1.0, theme::line_strong()))
                        .corner_radius(egui::CornerRadius::same(14))
                        .shadow(egui::Shadow {
                            offset: [0, 4],
                            blur: 12,
                            spread: 0,
                            color: Color32::from_black_alpha(76),
                        })
                        .inner_margin(Margin::ZERO)
                        .show(ui, |ui| {
                            nav::scope(ui, "shell-details", |ui| self.details(ui, key));
                        });
                    let pr = card_out.response.rect;
                    let phi = Rect::from_min_size(
                        pr.min + vec2(14.0, 1.0),
                        vec2((pr.width() - 28.0).max(0.0), 1.0),
                    );
                    ui.painter()
                        .rect_filled(phi, 0.5, Color32::from_white_alpha(26));
                });
        } else {
            self.lib.details_rect = None;
            self.views.details_anim_at = None;
        }
    }

    fn embedded_input_stage_modal(
        &mut self,
        ctx: &egui::Context,
        had_stage: bool,
        live_pads: &[DeviceInfo],
        live_kbm: &[KbmDeviceInfo],
    ) {
        if let Some(mut stage) = self.modals.input_stage.take() {
            if !had_stage && live_pads.is_empty() && live_kbm.is_empty() {
                // Defer painting by 1 frame so SessionHost sees `input_stage_open() == true`
                // and supplies live InputHub pads/KBM before the dock first appears.
                self.modals.input_stage = Some(stage);
                ctx.request_repaint();
            } else {
                stage.pad_scroll_vel = self.nav.pad_scroll_y;
                let key = stage.game_key.clone();
                let mut o = self.settings.options(&key);
                let count = usize::from(o.players.clamp(
                    2,
                    peerparty_rt::launch_types::SplitScreen::MAX_INSTANCES as u8,
                ));
                let names: Vec<String> = (0..count).map(|i| self.player_name(i as u32)).collect();
                let active_pad = live_pads.iter().find(|d| d.active);
                let (closed, changed) = input_stage::show_modal(
                    ctx, &mut stage, &mut o, &names, live_pads, active_pad, live_kbm,
                );
                if changed {
                    self.settings.games.insert(key, o);
                    self.save_settings();
                }
                if closed {
                    if self.nav.pad_mode || widgets::nav_mode(ctx) {
                        self.nav.focus_configure = true;
                    }
                    ctx.request_repaint();
                } else {
                    self.modals.input_stage = Some(stage);
                }
            }
        }
    }
}

fn embedded_now_playing_bar(
    ui: &mut egui::Ui,
    live_game_name: &str,
    live_players: usize,
    live_fps: f32,
    confirm_close: &mut bool,
    outcome: &mut LibraryPanelOutcome,
) {
    let live_out = ui
        .push_id("embedded-now-playing", |ui| {
            nav::scope(ui, "shell-library", |ui| {
                egui::Frame::new()
                    .fill(theme::CARD)
                    .stroke(egui::Stroke::new(1.0, theme::line()))
                    .corner_radius(egui::CornerRadius::same(theme::R_MD))
                    .inner_margin(Margin::symmetric(14, 9))
                    .show(ui, |ui| {
                        widgets::action_row(
                            ui,
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if shell_chrome::resume_button(ui, t!("shell.return_to_game"))
                                    .clicked()
                                {
                                    outcome.resume = true;
                                }
                                let close_lbl = if *confirm_close {
                                    t!("shell.confirm_close_all")
                                } else {
                                    t!("shell.close_session")
                                };
                                let mut armed_now = false;
                                if shell_chrome::danger_button(ui, close_lbl, *confirm_close) {
                                    if *confirm_close {
                                        outcome.close_session = true;
                                        *confirm_close = false;
                                    } else {
                                        *confirm_close = true;
                                        armed_now = widgets::nav_mode(ui.ctx());
                                    }
                                }
                                if *confirm_close {
                                    ui.push_id("embedded-close-cancel", |ui| {
                                        let cancel = shell_chrome::pill_button_resp(
                                            ui,
                                            t!("common.cancel"),
                                            false,
                                        );
                                        if armed_now {
                                            cancel.request_focus();
                                        }
                                        if cancel.clicked() {
                                            *confirm_close = false;
                                        }
                                    });
                                }
                            },
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                let (dr, _) =
                                    ui.allocate_exact_size(vec2(12.0, 14.0), Sense::hover());
                                fx::dot(ui.painter(), dr.center(), 4.2, theme::GOOD);
                                let stat = if live_fps >= 1.0 {
                                    format!("{live_players}P · {:.0} FPS", live_fps)
                                } else {
                                    format!("{live_players}P")
                                };
                                shell_chrome::status_pill(ui, &stat, Some(theme::GOOD), false);
                                let title = if live_game_name.is_empty() {
                                    t!("shell.live_session")
                                } else {
                                    live_game_name
                                };
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(t!("shell.is_live", game = title))
                                            .font(theme::strong(13.5))
                                            .color(TEXT),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                    })
            })
        })
        .inner;
    let lr = live_out.response.rect;
    let lhi = Rect::from_min_size(
        lr.min + vec2(theme::R_MD as f32, 1.0),
        vec2((lr.width() - 2.0 * theme::R_MD as f32).max(0.0), 1.0),
    );
    ui.painter()
        .rect_filled(lhi, 0.5, Color32::from_white_alpha(20));
}
