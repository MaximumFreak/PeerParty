//! Settings for every game, in sections: General (language, the window, lighting),
//! Overlay, Library (the folders games are found in), Advanced (online services,
//! troubleshooting) and About. Who can join you is Play together's.

use eframe::egui::{self, RichText};

use super::{App, Category, View, first_focus};
use peerparty_launcher_rt::store::{Hotkeys, Prefs, sdk_modes};
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
use peerparty_launcher_ui_kit::theme::{self, TEXT, TEXT2, TEXT3};
use peerparty_launcher_ui_kit::widgets::{self, Kind};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    General,
    Overlay,
    Library,
    Advanced,
    Help,
    About,
}

impl Tab {
    pub(super) const ALL: [Tab; 6] = [
        Tab::General,
        Tab::Overlay,
        Tab::Library,
        Tab::Advanced,
        Tab::Help,
        Tab::About,
    ];

    pub fn step(self, d: i32) -> Tab {
        let i = Self::ALL.iter().position(|t| *t == self).unwrap_or(0) as i32;
        Self::ALL[(i + d).rem_euclid(Self::ALL.len() as i32) as usize]
    }

    fn name(self) -> &'static str {
        match self {
            Tab::General => t!("settings.general"),
            Tab::Overlay => t!("settings.overlay"),
            Tab::Library => t!("settings.library"),
            Tab::Advanced => t!("settings.advanced"),
            Tab::Help => t!("settings.help"),
            Tab::About => t!("settings.about"),
        }
    }
}

#[cfg(test)]
pub use peerparty_launcher_rt::game_state::layer_name;
pub use peerparty_launcher_rt::game_state::{layer_off_effect, layers};

/// The modes a service can be in, in the order the labels list them.
pub fn mode_values() -> [&'static str; 3] {
    ["lan", "auto", "official"]
}

pub fn mode_labels(sdk: &str) -> [&'static str; 3] {
    if sdk == "steamid" {
        [
            t!("mode.steamid_lan"),
            t!("mode.steamid_auto"),
            t!("mode.steamid_official"),
        ]
    } else {
        [t!("mode.lan"), t!("mode.auto"), t!("mode.official")]
    }
}

/// A service's name as the list shows it.
pub fn sdk_name(sdk: &str, label: &'static str) -> &'static str {
    match sdk {
        "steam" => t!("sdk.steam_lobbies"),
        "steamid" => t!("sdk.steam_id"),
        _ => label,
    }
}

impl App {
    pub(super) fn settings_page(&mut self, ui: &mut egui::Ui) {
        let before = self.settings.prefs.clone();
        let (folders_before, after_before) = (
            self.settings.folders.clone(),
            self.settings.after_launch.clone(),
        );
        ui.add_space(24.0);
        widgets::page_title(ui, t!("settings.title"), t!("settings.sub"));
        let show_bumpers = self.nav.pad_mode && !self.shell.embedded_live_session;
        let g_style = self.glyph_style();
        ui.horizontal_wrapped(|ui| {
            if show_bumpers {
                let gw = peerparty_launcher_ui_kit::icons::glyph_width(
                    peerparty_launcher_ui_kit::icons::Glyph::Lb,
                );
                let (gr, _) = ui.allocate_exact_size(egui::vec2(gw, 28.0), egui::Sense::hover());
                peerparty_launcher_ui_kit::icons::glyph_alpha(
                    ui.painter(),
                    gr.center(),
                    peerparty_launcher_ui_kit::icons::Glyph::Lb,
                    g_style,
                    0.85,
                );
            }
            for tab in Tab::ALL {
                let r = widgets::chip(ui, tab.name(), None, self.views.settings_tab == tab);
                if r.clicked() {
                    self.set_settings_tab(tab, false);
                }
            }
            if show_bumpers {
                let gw = peerparty_launcher_ui_kit::icons::glyph_width(
                    peerparty_launcher_ui_kit::icons::Glyph::Rb,
                );
                let (gr, _) = ui.allocate_exact_size(egui::vec2(gw, 28.0), egui::Sense::hover());
                peerparty_launcher_ui_kit::icons::glyph_alpha(
                    ui.painter(),
                    gr.center(),
                    peerparty_launcher_ui_kit::icons::Glyph::Rb,
                    g_style,
                    0.85,
                );
            }
        });
        ui.add_space(14.0);
        let (tab_ease, tab_slide) = if theme::effects() {
            if let Some(at) = self.views.settings_tab_anim_at {
                let t = (at.elapsed().as_secs_f32() / 0.11).clamp(0.0, 1.0);
                if t < 1.0 {
                    ui.ctx().request_repaint();
                } else {
                    self.views.settings_tab_anim_at = None;
                }
                let ease: f32 = 1.0 - (1.0_f32 - t).powi(3);
                (
                    ease,
                    ((1.0 - ease) * 8.0 * self.views.settings_tab_slide_dir).round() as i8,
                )
            } else {
                (1.0, 0)
            }
        } else {
            self.views.settings_tab_anim_at = None;
            (1.0, 0)
        };
        // Room at the sides for the cards' shadows.
        let room = super::together::CARD_ROOM;
        let base_m = room as i8;
        widgets::bleed(ui, room, |ui| {
            widgets::vscroll()
                .id_salt(("settings", self.views.settings_tab as u8))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.nav.pad_scroll_y.abs() > 1.0 {
                        let dy =
                            self.nav.pad_scroll_y * ui.input(|i| i.stable_dt).clamp(0.004, 0.05);
                        ui.scroll_with_delta_animation(
                            egui::vec2(0.0, dy),
                            egui::style::ScrollAnimation::none(),
                        );
                    }
                    egui::Frame::new()
                        .inner_margin(egui::Margin {
                            left: (base_m + tab_slide).max(0),
                            right: (base_m - tab_slide).max(0),
                            top: 0,
                            bottom: 0,
                        })
                        .show(ui, |ui| {
                            if tab_ease < 0.999 {
                                ui.multiply_opacity(tab_ease);
                            }
                            // Never wider than the window (set_max_width can widen a Ui), with a gutter for the scroll bar.
                            ui.set_max_width((ui.available_width() - 26.0).min(860.0));
                            match self.views.settings_tab {
                                Tab::General => self.general(ui),
                                Tab::Overlay => overlay(
                                    ui,
                                    &mut self.settings.prefs,
                                    &mut self.nav.focus_first,
                                    &mut self.nav.recording,
                                ),
                                Tab::Library => self.library_settings(ui),
                                Tab::Advanced => self.advanced_settings(ui),
                                Tab::Help => self.help_settings(ui),
                                Tab::About => self.about(ui),
                            }
                            ui.add_space(30.0);
                        });
                });
        });
        if self.settings.prefs != before
            || self.settings.folders != folders_before
            || self.settings.after_launch != after_before
        {
            self.save_settings();
        }
    }

    fn general(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            let p = &mut self.settings.prefs;
            let focus = &mut self.nav.focus_first;
            widgets::setting(
                ui,
                t!("settings.language"),
                t!("settings.language_sub"),
                |ui| {
                    let mut labels = vec![t!("settings.language_auto").to_string()];
                    labels.extend(
                        peerparty_launcher_rt::i18n::LANGS
                            .iter()
                            .map(|l| l.1.to_string()),
                    );
                    let mut i = peerparty_launcher_rt::i18n::LANGS
                        .iter()
                        .position(|l| l.0 == p.language)
                        .map_or(0, |i| i + 1);
                    let r = widgets::stepper(ui, "lang", &labels, &mut i, 240.0);
                    first_focus(&r, focus);
                    if r.changed() {
                        p.language = if i == 0 {
                            String::new()
                        } else {
                            peerparty_launcher_rt::i18n::LANGS[i - 1].0.to_string()
                        };
                        peerparty_launcher_rt::i18n::set(&p.language);
                        theme::install_fonts(&ctx);
                        ctx.request_repaint();
                    }
                },
            );
            widgets::divider(ui);
            let p = &mut self.settings.prefs;
            widgets::setting(
                ui,
                t!("settings.effects"),
                t!("settings.effects_sub"),
                |ui| {
                    if widgets::switch(ui, &mut p.effects).changed() {
                        theme::set_effects(p.effects);
                        theme::apply(&ctx);
                    }
                },
            );
            widgets::divider(ui);
            {
                let haptics_changed = {
                    let p = &mut self.settings.prefs;
                    let mut changed = false;
                    widgets::setting(
                        ui,
                        t!("settings.haptics"),
                        t!("settings.haptics_sub"),
                        |ui| {
                            if widgets::switch(ui, &mut p.haptics).changed() {
                                changed = p.haptics;
                            }
                        },
                    );
                    changed
                };
                if haptics_changed && self.nav.pad_mode && !self.shell.embedded_live_session {
                    self.nav
                        .pads
                        .pulse(peerparty_launcher_input::pad::Haptic::Tick);
                }
                widgets::divider(ui);
            }
            #[cfg(unix)]
            {
                let p = &mut self.settings.prefs;
                widgets::setting(
                    ui,
                    t!("settings.audio_per_display"),
                    t!("settings.audio_per_display_sub"),
                    |ui| {
                        widgets::switch(ui, &mut p.audio_per_display);
                    },
                );
                widgets::divider(ui);
            }
            let after = &mut self.settings.after_launch;
            widgets::setting(
                ui,
                t!("settings.after_launch"),
                t!("settings.after_launch_sub"),
                |ui| {
                    let mut v = if after == "keep" { "keep" } else { "minimize" };
                    if widgets::segmented(
                        ui,
                        &mut v,
                        &[
                            ("minimize", t!("settings.after_minimize")),
                            ("keep", t!("settings.after_keep")),
                        ],
                    ) {
                        *after = v.to_string();
                    }
                },
            );
        });
        if self.steamos.show_settings_card {
            ui.add_space(12.0);
            self.steamos_settings_card(ui);
        }
    }

    fn steamos_settings_card(&mut self, ui: &mut egui::Ui) {
        let mut install = false;
        let registered = self.steamos.install.is_registered();
        let busy = self.steamos.install.is_installing();
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(
                ui,
                Icon::Gamepad,
                theme::ACCENT,
                t!("steamos.settings_title"),
                t!("steamos.settings_sub"),
            );
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(12.0, 16.0), egui::Sense::hover());
                let dot_col = if registered { theme::GOOD } else { TEXT3 };
                peerparty_launcher_ui_kit::fx::dot(ui.painter(), r.center(), 3.6, dot_col);
                let status_text = if registered {
                    t!("steamos.status_installed")
                } else {
                    t!("steamos.status_not_installed")
                };
                ui.add(
                    egui::Label::new(RichText::new(status_text).color(if registered {
                        TEXT
                    } else {
                        TEXT2
                    }))
                    .wrap(),
                );
            });
            ui.add_space(8.0);
            if busy {
                ui.horizontal(|ui| {
                    widgets::spinner(ui, 14.0, theme::ACCENT_HI);
                    ui.add(
                        egui::Label::new(RichText::new(t!("steamos.installing")).color(TEXT2))
                            .wrap(),
                    );
                });
            } else {
                let (label, kind) = if registered {
                    (t!("steamos.reinstall_button"), Kind::Secondary)
                } else {
                    (t!("steamos.add_button"), Kind::Primary)
                };
                if widgets::button(ui, Some(Icon::Add), label, kind).clicked() {
                    install = true;
                }
            }
        });
        if install {
            self.start_steamos_install();
        }
    }

    fn library_settings(&mut self, ui: &mut egui::Ui) {
        let mut remove = None;
        let mut add = false;
        let mut rescan = false;
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(
                ui,
                Icon::Folder,
                theme::ACCENT,
                t!("settings.folders"),
                t!("settings.folders_sub"),
            );
            for (i, f) in self.settings.folders.iter().enumerate() {
                let row_out = egui::Frame::new()
                    .fill(theme::FIELD)
                    .stroke(egui::Stroke::new(1.0, theme::line()))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        widgets::action_row(
                            ui,
                            |ui| {
                                if widgets::icon_button(
                                    ui,
                                    Icon::Close,
                                    t!("settings.folder_remove"),
                                )
                                .clicked()
                                {
                                    remove = Some(i);
                                }
                            },
                            |ui| {
                                let (ir, _) = ui.allocate_exact_size(
                                    egui::vec2(16.0, 16.0),
                                    egui::Sense::hover(),
                                );
                                Icon::Folder.paint(
                                    ui.painter(),
                                    ir.center(),
                                    14.0,
                                    theme::ACCENT_HI,
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(f.display().to_string()).color(TEXT),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                    });
                let rr = row_out.response.rect;
                let top_hi = egui::Rect::from_min_size(
                    rr.min + egui::vec2(8.0, 1.0),
                    egui::vec2((rr.width() - 16.0).max(0.0), 1.0),
                );
                ui.painter()
                    .rect_filled(top_hi, 0.5, egui::Color32::from_white_alpha(14));
                ui.add_space(4.0);
            }
            if self.settings.folders.is_empty() {
                ui.label(RichText::new(t!("settings.no_folders")).color(TEXT3));
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let r =
                    widgets::button(ui, Some(Icon::Add), t!("library.add_folder"), Kind::Primary);
                first_focus(&r, &mut self.nav.focus_first);
                add = r.clicked();
                rescan = widgets::button(
                    ui,
                    Some(Icon::Refresh),
                    t!("library.rescan"),
                    Kind::Secondary,
                )
                .clicked();
            });
        });
        ui.add_space(12.0);
        let hidden = self.settings.hidden.len();
        let mut show_hidden = false;
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::setting(
                ui,
                &t!("settings.hidden", n = hidden),
                t!("settings.hidden_sub"),
                |ui| {
                    if hidden > 0 {
                        show_hidden = widgets::button(
                            ui,
                            Some(Icon::Hidden),
                            t!("settings.hidden_show"),
                            Kind::Secondary,
                        )
                        .clicked();
                    }
                },
            );
        });
        if let Some(i) = remove {
            self.settings.folders.remove(i);
            self.rescan();
        }
        if add {
            self.add_folder();
        }
        if rescan {
            self.rescan();
            self.say(t!("settings.rescanning"), true);
        }
        if show_hidden {
            self.lib.category = Category::Hidden;
            self.open_view(View::Library, false);
        }
    }

    fn advanced_settings(&mut self, ui: &mut egui::Ui) {
        let mut setup = false;
        let mut reset = false;
        let mut undo = false;
        let mut logs = false;
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(
                ui,
                Icon::Wifi,
                theme::VIOLET,
                t!("settings.services"),
                t!("settings.services_sub"),
            );
            let p = &mut self.settings.prefs;
            for (n, (sdk, label, default)) in sdk_modes().enumerate() {
                if n > 0 {
                    widgets::divider(ui);
                }
                let focus = &mut self.nav.focus_first;
                widgets::setting(ui, sdk_name(sdk, label), "", |ui| {
                    let cur = p
                        .modes
                        .get(sdk)
                        .cloned()
                        .unwrap_or_else(|| default.to_string());
                    let labels: Vec<String> =
                        mode_labels(sdk).iter().map(|s| s.to_string()).collect();
                    let mut i = mode_values().iter().position(|m| *m == cur).unwrap_or(0);
                    let r = widgets::stepper(ui, sdk, &labels, &mut i, 250.0);
                    if n == 0 {
                        first_focus(&r, focus);
                    }
                    if r.changed() {
                        if mode_values()[i] == default {
                            p.modes.remove(sdk);
                        } else {
                            p.modes
                                .insert(sdk.to_string(), mode_values()[i].to_string());
                        }
                    }
                });
            }
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new(t!("settings.services_note"))
                        .size(12.0)
                        .color(TEXT3),
                )
                .wrap(),
            );
            widgets::divider(ui);
            widgets::setting(
                ui,
                t!("settings.steam_saves"),
                t!("settings.steam_saves_sub"),
                |ui| {
                    widgets::switch(ui, &mut p.steam_saves);
                },
            );
        });
        ui.add_space(12.0);
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(ui, Icon::Help, theme::WARN, t!("settings.troubleshoot"), "");
            if !self.backend.linux_in_gamescope() {
                widgets::setting(ui, t!("settings.logs"), t!("settings.logs_sub"), |ui| {
                    logs = widgets::button(
                        ui,
                        Some(Icon::Open),
                        t!("settings.logs_open"),
                        Kind::Secondary,
                    )
                    .clicked();
                });
                widgets::divider(ui);
            }
            widgets::setting(
                ui,
                t!("settings.setup_again"),
                t!("settings.setup_again_sub"),
                |ui| {
                    ui.add_enabled_ui(!self.shell.embedded_live_session, |ui| {
                        setup = widgets::button(
                            ui,
                            Some(Icon::Bolt),
                            t!("settings.setup_again_go"),
                            Kind::Secondary,
                        )
                        .clicked();
                    });
                },
            );
            widgets::divider(ui);
            let changed = differs_from_recommended(&self.settings.prefs);
            // What Reset replaced, while nothing has changed since: one click undoes it.
            if changed {
                self.settings_sync.reset_undo = None;
            }
            let can_undo = self.settings_sync.reset_undo.is_some();
            widgets::setting(
                ui,
                t!("settings.reset"),
                if changed {
                    t!("settings.reset_sub_changed")
                } else {
                    t!("settings.reset_sub")
                },
                |ui| {
                    if can_undo {
                        undo = widgets::button(
                            ui,
                            Some(Icon::Refresh),
                            t!("settings.reset_undo"),
                            Kind::Secondary,
                        )
                        .clicked();
                    } else {
                        ui.add_enabled_ui(changed, |ui| {
                            reset = widgets::button(
                                ui,
                                Some(Icon::Refresh),
                                t!("settings.reset_go"),
                                Kind::Danger,
                            )
                            .clicked();
                        });
                    }
                },
            );
        });
        if logs {
            let dir = self.backend.logs_dir();
            let _ = std::fs::create_dir_all(&dir);
            self.backend.reveal(&dir);
        }
        if setup {
            self.modals.welcome = Some(super::welcome::Welcome::again(
                &self.settings.prefs,
                &*self.backend,
            ));
        }
        if reset {
            self.settings_sync.reset_undo = Some(self.settings.prefs.clone());
            reset_to_recommended(&mut self.settings.prefs);
            theme::set_effects(self.settings.prefs.effects);
            self.say(t!("settings.reset_done"), true);
        }
        if undo && let Some(before) = self.settings_sync.reset_undo.take() {
            undo_reset(&mut self.settings.prefs, &before);
            theme::set_effects(self.settings.prefs.effects);
        }
    }

    fn help_settings(&mut self, ui: &mut egui::Ui) {
        use crate::backend::LogUploadStatus as Status;

        let ctx = ui.ctx().clone();
        let status = self.backend.log_upload_status();
        let status_tag: u8 = match &status {
            None | Some(Status::Idle) => 0,
            Some(Status::RequestingCode) => 1,
            Some(Status::AwaitingAuth { .. }) => 2,
            Some(Status::Uploading { .. }) => 3,
            Some(Status::Done { .. }) => 4,
            Some(Status::Failed(_)) => 5,
        };
        let tag_id = egui::Id::unique("help_upload_status_tag");
        let prev_tag: Option<u8> = ctx.data(|d| d.get_temp(tag_id));
        if prev_tag.is_some_and(|p| p != status_tag) {
            self.nav.focus_first = true;
        }
        ctx.data_mut(|d| d.insert_temp(tag_id, status_tag));

        let mut start_upload = false;
        let mut cancel_upload = false;
        let mut sign_out = false;
        let mut open_logs = false;
        let mut open_url: Option<String> = None;
        let mut copy_text: Option<(String, &'static str)> = None;
        let signed_in = self.backend.log_upload_has_saved_token();

        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(
                ui,
                Icon::Help,
                theme::ACCENT,
                t!("help.upload_title"),
                t!("help.upload_sub"),
            );
            ui.add(
                egui::Label::new(
                    RichText::new(t!("help.upload_privacy"))
                        .size(12.0)
                        .color(TEXT3),
                )
                .wrap(),
            );
            ui.add_space(8.0);

            match &status {
                None | Some(Status::Idle | Status::Failed(_)) => {
                    let log_count = self.backend.log_upload_recent_count();
                    if let Some(Status::Failed(why)) = &status {
                        widgets::note(ui, Icon::Warning, theme::WARN, why.as_str());
                        ui.add_space(6.0);
                    }
                    ui.horizontal(|ui| {
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(12.0, 16.0), egui::Sense::hover());
                        peerparty_launcher_ui_kit::fx::dot(
                            ui.painter(),
                            r.center(),
                            3.6,
                            if log_count > 0 { theme::GOOD } else { TEXT3 },
                        );
                        let summary = if log_count > 0 {
                            t!("help.upload_ready", n = log_count)
                        } else {
                            t!("help.upload_none").to_string()
                        };
                        ui.add(
                            egui::Label::new(RichText::new(summary).color(if log_count > 0 {
                                TEXT
                            } else {
                                TEXT2
                            }))
                            .wrap(),
                        );
                    });
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        let r = ui
                            .add_enabled_ui(log_count > 0, |ui| {
                                widgets::button(
                                    ui,
                                    Some(Icon::Link),
                                    t!("help.upload_button"),
                                    Kind::Primary,
                                )
                            })
                            .inner;
                        if log_count > 0 {
                            first_focus(&r, &mut self.nav.focus_first);
                        }
                        if r.clicked() {
                            start_upload = true;
                        }
                        if !self.backend.linux_in_gamescope() {
                            let open_r = widgets::button(
                                ui,
                                Some(Icon::Folder),
                                t!("settings.logs_open"),
                                Kind::Secondary,
                            );
                            if log_count == 0 {
                                first_focus(&open_r, &mut self.nav.focus_first);
                            }
                            if open_r.clicked() {
                                open_logs = true;
                            }
                        }
                        if signed_in {
                            let out_r = widgets::button(
                                ui,
                                Some(Icon::Leave),
                                t!("help.upload_sign_out"),
                                Kind::Ghost,
                            );
                            if log_count == 0 && self.backend.linux_in_gamescope() {
                                first_focus(&out_r, &mut self.nav.focus_first);
                            }
                            if out_r.clicked() {
                                sign_out = true;
                            }
                        }
                    });
                }
                Some(Status::RequestingCode) => {
                    ui.horizontal(|ui| {
                        widgets::spinner(ui, 14.0, theme::ACCENT_HI);
                        ui.add(
                            egui::Label::new(
                                RichText::new(t!("help.upload_connecting")).color(TEXT2),
                            )
                            .wrap(),
                        );
                    });
                    ui.add_space(8.0);
                    let r = widgets::button(
                        ui,
                        Some(Icon::Close),
                        t!("common.cancel"),
                        Kind::Secondary,
                    );
                    first_focus(&r, &mut self.nav.focus_first);
                    if r.clicked() {
                        cancel_upload = true;
                    }
                }
                Some(Status::AwaitingAuth {
                    user_code,
                    verification_uri,
                }) => {
                    ui.add(
                        egui::Label::new(RichText::new(t!("help.upload_scan_auth")).color(TEXT))
                            .wrap(),
                    );
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        paint_qr(ui, verification_uri.as_str(), 164.0);
                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            egui::Frame::new()
                                .fill(theme::FIELD)
                                .stroke(egui::Stroke::new(1.0, theme::line()))
                                .corner_radius(egui::CornerRadius::same(8))
                                .inner_margin(egui::Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(user_code)
                                            .font(egui::FontId::monospace(24.0))
                                            .strong()
                                            .color(TEXT),
                                    );
                                });
                            ui.add_space(6.0);
                            ui.label(RichText::new(verification_uri).size(12.0).color(TEXT2));
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                widgets::spinner(ui, 14.0, theme::ACCENT_HI);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(t!("help.upload_waiting")).color(TEXT2),
                                    )
                                    .wrap(),
                                );
                            });
                            ui.add_space(8.0);
                            ui.horizontal_wrapped(|ui| {
                                let r = widgets::button(
                                    ui,
                                    Some(Icon::Open),
                                    t!("help.upload_open_github"),
                                    Kind::Primary,
                                );
                                first_focus(&r, &mut self.nav.focus_first);
                                if r.clicked() {
                                    copy_text =
                                        Some((user_code.clone(), t!("help.upload_code_copied")));
                                    open_url = Some(verification_uri.clone());
                                }
                                if widgets::button(
                                    ui,
                                    Some(Icon::Copy),
                                    t!("help.upload_copy_code"),
                                    Kind::Secondary,
                                )
                                .clicked()
                                {
                                    copy_text =
                                        Some((user_code.clone(), t!("help.upload_code_copied")));
                                }
                                if widgets::button(
                                    ui,
                                    Some(Icon::Close),
                                    t!("common.cancel"),
                                    Kind::Ghost,
                                )
                                .clicked()
                                {
                                    cancel_upload = true;
                                }
                            });
                        });
                    });
                }
                Some(Status::Uploading { file_count }) => {
                    ui.horizontal(|ui| {
                        widgets::spinner(ui, 14.0, theme::ACCENT_HI);
                        ui.add(
                            egui::Label::new(
                                RichText::new(t!("help.upload_sending", n = file_count))
                                    .color(TEXT2),
                            )
                            .wrap(),
                        );
                    });
                }
                Some(Status::Done {
                    gist_url,
                    issue_url,
                    file_count,
                }) => {
                    ui.horizontal(|ui| {
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(12.0, 16.0), egui::Sense::hover());
                        peerparty_launcher_ui_kit::fx::dot(
                            ui.painter(),
                            r.center(),
                            3.6,
                            theme::GOOD,
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(t!("help.upload_done", n = file_count)).color(TEXT),
                            )
                            .wrap(),
                        );
                    });
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(t!("help.upload_scan_issue"))
                                .size(12.5)
                                .color(TEXT2),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        paint_qr(ui, issue_url.as_str(), 184.0);
                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            ui.add(
                                egui::Label::new(RichText::new(gist_url).size(12.0).color(TEXT3))
                                    .wrap(),
                            );
                            ui.add_space(8.0);
                            ui.horizontal_wrapped(|ui| {
                                let r = widgets::button(
                                    ui,
                                    Some(Icon::Open),
                                    t!("help.upload_open_issue"),
                                    Kind::Primary,
                                );
                                first_focus(&r, &mut self.nav.focus_first);
                                if r.clicked() {
                                    open_url = Some(issue_url.clone());
                                }
                                if widgets::button(
                                    ui,
                                    Some(Icon::Link),
                                    t!("help.upload_open_gist"),
                                    Kind::Secondary,
                                )
                                .clicked()
                                {
                                    open_url = Some(gist_url.clone());
                                }
                                if widgets::button(
                                    ui,
                                    Some(Icon::Copy),
                                    t!("help.upload_copy_link"),
                                    Kind::Secondary,
                                )
                                .clicked()
                                {
                                    copy_text =
                                        Some((gist_url.clone(), t!("help.upload_link_copied")));
                                }
                                if widgets::button(
                                    ui,
                                    Some(Icon::Refresh),
                                    t!("help.upload_again"),
                                    Kind::Ghost,
                                )
                                .clicked()
                                {
                                    start_upload = true;
                                }
                                if signed_in
                                    && widgets::button(
                                        ui,
                                        Some(Icon::Leave),
                                        t!("help.upload_sign_out"),
                                        Kind::Ghost,
                                    )
                                    .clicked()
                                {
                                    sign_out = true;
                                }
                            });
                        });
                    });
                }
            }
        });

        if start_upload {
            let c = ctx.clone();
            self.backend
                .start_log_upload(Box::new(move || c.request_repaint()));
        }
        if cancel_upload {
            self.backend.cancel_log_upload();
        }
        if sign_out {
            self.backend.sign_out_log_upload();
            self.nav.focus_first = true;
            self.say(t!("help.upload_signed_out"), true);
        }
        if open_logs {
            let dir = self.backend.logs_dir();
            let _ = std::fs::create_dir_all(&dir);
            self.backend.reveal(&dir);
        }
        if let Some(url) = open_url {
            self.backend.open_url(&url);
        }
        if let Some((text, msg)) = copy_text {
            ctx.copy_text(text);
            self.say(msg, true);
        }
    }

    fn about(&mut self, ui: &mut egui::Ui) {
        let mut data = false;
        let mut portable = None;
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(46.0, 46.0), egui::Sense::hover());
                super::brand_mark(ui.painter(), r);
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("PeerParty")
                            .font(theme::strong(20.0))
                            .color(TEXT),
                    );
                    ui.add_space(-6.0);
                    ui.label(
                        RichText::new(t!(
                            "settings.version",
                            version = self.backend.current_version()
                        ))
                        .color(TEXT2),
                    );
                });
            });
            ui.add_space(8.0);
            ui.add(egui::Label::new(RichText::new(t!("settings.about_text")).color(TEXT2)).wrap());
            if !self.backend.linux_in_gamescope() {
                ui.add_space(8.0);
                let r = widgets::button(
                    ui,
                    Some(Icon::Folder),
                    t!("settings.data_folder"),
                    Kind::Secondary,
                );
                first_focus(&r, &mut self.nav.focus_first);
                data = r.clicked();
            }
            // A test run's own folder (PEERPARTY_DATA_DIR) has nothing to switch to.
            if peerparty_launcher_rt::portable::mode()
                != peerparty_launcher_rt::portable::Mode::Named
            {
                ui.add_space(4.0);
                widgets::divider(ui);
                let was = peerparty_launcher_rt::portable::mode()
                    == peerparty_launcher_rt::portable::Mode::Portable;
                let mut on = was;
                let focus = &mut self.nav.focus_first;
                widgets::setting(
                    ui,
                    t!("settings.portable"),
                    &t!(
                        "settings.portable_sub",
                        folder = peerparty_launcher_rt::portable::FOLDER
                    ),
                    |ui| {
                        let r = widgets::switch(ui, &mut on);
                        if self.backend.linux_in_gamescope() {
                            first_focus(&r, focus);
                        }
                    },
                );
                if on != was {
                    portable = Some(on);
                }
            }
        });
        ui.add_space(12.0);
        self.updates_card(ui);
        if data {
            let dir = peerparty_launcher_rt::store::data_dir();
            let _ = std::fs::create_dir_all(&dir);
            self.backend.reveal(&dir);
        }
        if let Some(on) = portable {
            self.switch_portable(ui.ctx(), on);
        }
    }

    /// The portable switch: PeerParty's files move (portable.rs) and the window starts
    /// again, which finds them where they went.
    fn switch_portable(&mut self, ctx: &egui::Context, on: bool) {
        use peerparty_launcher_rt::portable::SwitchError;
        if !self.sessions.sessions.is_empty() || !self.sessions.pending.is_empty() {
            eprintln!("peerparty: portable: games are running from the window: nothing moved");
            self.say(t!("settings.portable_close_games"), false);
            return;
        }
        self.save_settings();
        match peerparty_launcher_rt::portable::switch(on) {
            Ok(dir) => match peerparty_launcher_rt::portable::restart() {
                Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Err(e) => self.say(
                    t!(
                        "settings.portable_restart",
                        folder = dir.display(),
                        error = e
                    ),
                    false,
                ),
            },
            Err(SwitchError::InUse(program)) => {
                self.say(t!("settings.portable_in_use", program = program), false)
            }
            Err(SwitchError::Failed(dir, error)) => self.say(
                t!(
                    "settings.portable_failed",
                    folder = dir.display(),
                    error = error
                ),
                false,
            ),
        }
    }
}

/// Paints a crisp QR code with a standard 4-module white quiet zone.
fn paint_qr(ui: &mut egui::Ui, text: &str, target_size: f32) {
    let Some(qr) = peerparty_launcher_sys::qr::QrCode::encode(text.as_bytes()) else {
        return;
    };
    let n = qr.size();
    let q = 4usize;
    let total = n + q * 2;
    let cell = (target_size / total as f32).floor().max(2.0);
    let side = cell * total as f32;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, egui::CornerRadius::same(4), egui::Color32::WHITE);
    for y in 0..n {
        for x in 0..n {
            if qr.get(x, y) {
                let min = rect.min + egui::vec2((x + q) as f32 * cell, (y + q) as f32 * cell);
                let cell_rect = egui::Rect::from_min_size(min, egui::vec2(cell, cell));
                p.rect_filled(cell_rect, egui::CornerRadius::ZERO, egui::Color32::BLACK);
            }
        }
    }
}

/// Everything about the overlay: whether it shows, its notifications, what opens it
/// (the controller chord recorded here), and how it looks. A game running picks changes
/// up as they're saved.
fn overlay(
    ui: &mut egui::Ui,
    p: &mut Prefs,
    focus: &mut bool,
    recording: &mut Option<(std::time::Instant, u32, std::time::Instant)>,
) {
    widgets::card(ui, |ui| {
        ui.set_width(ui.available_width());
        // Off, invites from the network and the room are accepted by the hook (nothing in
        // the game could answer them): said where it's turned off.
        let sub = if p.overlay {
            t!("settings.overlay_on_sub")
        } else {
            t!("settings.overlay_off_sub")
        };
        widgets::setting(ui, t!("settings.overlay_on"), sub, |ui| {
            let r = widgets::switch(ui, &mut p.overlay);
            first_focus(&r, focus);
        });
        widgets::divider(ui);
        widgets::setting(ui, t!("settings.toasts"), t!("settings.toasts_sub"), |ui| {
            widgets::switch(ui, &mut p.toasts);
        });
    });
    ui.add_space(12.0);
    ui.add_enabled_ui(p.overlay, |ui| {
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(
                ui,
                Icon::Keyboard,
                theme::ACCENT,
                t!("settings.open_with"),
                t!("settings.open_with_sub"),
            );
            let hk: &mut Hotkeys = &mut p.hotkeys;
            let keys = [
                &mut hk.shift_tab,
                &mut hk.shift_f3,
                &mut hk.shift_f1,
                &mut hk.shift_f2,
            ];
            for (k, (label, sub_key)) in keys
                .into_iter()
                .zip(peerparty_launcher_ui_kit::shared::HOTKEY_LABELS)
            {
                widgets::setting(
                    ui,
                    label,
                    peerparty_launcher_rt::i18n::tr_key(sub_key).unwrap_or(""),
                    |ui| {
                        widgets::switch(ui, k);
                    },
                );
                widgets::divider(ui);
            }
            widgets::setting(
                ui,
                t!("settings.key_guide"),
                t!("settings.key_guide_sub"),
                |ui| {
                    widgets::switch(ui, &mut hk.guide);
                },
            );
            widgets::divider(ui);
            let c = hk.chord;
            let chord_text = match *recording {
                Some((_, held, _)) if held != 0 => {
                    t!(
                        "hint.chord_held",
                        buttons = peerparty_launcher_input::pad::names(held)
                    )
                }
                Some(_) => t!("toast.hold_chord").to_string(),
                None if c.count_ones() >= 2 => {
                    t!(
                        "settings.chord_set",
                        buttons = peerparty_launcher_input::pad::names(c)
                    )
                }
                None if peerparty_launcher_rt::shell_state::is_couch_session() => {
                    t!(
                        "settings.chord_set",
                        buttons = peerparty_launcher_input::pad::names(
                            peerparty_launcher_input::pad::BACK
                                | peerparty_launcher_input::pad::START,
                        )
                    )
                }
                None => t!("settings.chord_none").to_string(),
            };
            widgets::setting(ui, t!("settings.chord"), &chord_text, |ui| {
                if recording.is_some() {
                    if widgets::button(ui, None, t!("common.cancel"), Kind::Secondary).clicked() {
                        *recording = None;
                    }
                    return;
                }
                if c.count_ones() >= 2
                    && widgets::button(ui, None, t!("common.clear"), Kind::Ghost).clicked()
                {
                    hk.chord = 0;
                }
                if widgets::button(
                    ui,
                    Some(Icon::Gamepad),
                    t!("settings.chord_record"),
                    Kind::Secondary,
                )
                .clicked()
                {
                    let now = std::time::Instant::now();
                    *recording = Some((now, 0, now));
                }
            });
        });
        ui.add_space(12.0);
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::card_title(ui, Icon::Brush, theme::VIOLET, t!("settings.look"), "");
            widgets::setting(ui, t!("settings.size"), "", |ui| {
                let sizes = peerparty_launcher_ui_kit::shared::OVERLAY_SCALES;
                let labels: Vec<String> =
                    sizes.iter().map(|s| format!("{:.0}%", s * 100.0)).collect();
                let mut i = sizes
                    .iter()
                    .position(|s| (s - p.overlay_scale).abs() < 0.01)
                    .unwrap_or(2);
                if widgets::stepper(ui, "size", &labels, &mut i, 160.0).changed() {
                    p.overlay_scale = sizes[i];
                }
            });
            widgets::divider(ui);
            widgets::setting(ui, t!("settings.glyphs"), t!("settings.glyphs_sub"), |ui| {
                let values = peerparty_launcher_ui_kit::shared::GLYPH_VALUES;
                let labels: Vec<String> = values
                    .iter()
                    .map(|v| peerparty_launcher_ui_kit::shared::glyph_label(v).to_string())
                    .collect();
                let mut i = values.iter().position(|v| *v == p.glyphs).unwrap_or(0);
                if widgets::stepper(ui, "glyphs", &labels, &mut i, 220.0).changed() {
                    p.glyphs = values[i].to_string();
                }
            });
            widgets::divider(ui);
            widgets::setting(ui, t!("settings.draw"), t!("settings.draw_sub"), |ui| {
                let values = ["auto", "window", "ingame"];
                let labels = vec![
                    t!("settings.draw_auto").to_string(),
                    t!("settings.draw_window").to_string(),
                    t!("settings.draw_ingame").to_string(),
                ];
                let mut i = values.iter().position(|v| *v == p.draw).unwrap_or(0);
                if widgets::stepper(ui, "draw", &labels, &mut i, 240.0).changed() {
                    p.draw = values[i].to_string();
                }
            });
        });
    });
}

/// Anything "Reset to recommended" would change.
fn differs_from_recommended(p: &Prefs) -> bool {
    let mut r = p.clone();
    reset_to_recommended(&mut r);
    r != *p
}

/// The recommended answer to everything but who you are and who can join you.
fn reset_to_recommended(p: &mut Prefs) {
    take_resettable(p, &Prefs::default());
}

/// Puts back what "Reset to recommended" changed, from the settings before it.
fn undo_reset(p: &mut Prefs, before: &Prefs) {
    take_resettable(p, before);
}

/// The settings "Reset to recommended" covers, taken from `from`. Only `p` changes:
/// `differs_from_recommended` runs this on a copy every frame, so the effects setting
/// is applied by the buttons that change it.
fn take_resettable(p: &mut Prefs, from: &Prefs) {
    p.modes = from.modes.clone();
    p.hotkeys = from.hotkeys.clone();
    p.overlay = from.overlay;
    p.overlay_scale = from.overlay_scale;
    p.glyphs = from.glyphs.clone();
    p.draw = from.draw.clone();
    p.steam_saves = from.steam_saves;
    p.toasts = from.toasts;
    p.effects = from.effects;
    p.haptics = from.haptics;
    p.perf_hud = from.perf_hud.clone();
    p.perf_hud_graph = from.perf_hud_graph;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reset leaves who you are and who can join alone.
    #[test]
    fn reset_keeps_identity_and_play_together() {
        let mut p = Prefs {
            name: "Kim".into(),
            room: "PP1-x".into(),
            public: true,
            auto_accept: true,
            voice: false,
            overlay_scale: 1.5,
            ..Prefs::default()
        };
        p.modes.insert("eos".into(), "official".into());
        assert!(differs_from_recommended(&p));
        reset_to_recommended(&mut p);
        assert!(!differs_from_recommended(&p));
        assert_eq!(
            (
                p.name.as_str(),
                p.room.as_str(),
                p.public,
                p.auto_accept,
                p.voice
            ),
            ("Kim", "PP1-x", true, true, false)
        );
        assert!(p.modes.is_empty() && p.overlay_scale == 1.0);
    }

    /// The game page lists the catalog's layers in its order, each with its name and
    /// what turning it off costs; the services' modes include every one the hook reads.
    #[test]
    fn layers_and_modes_come_from_the_catalog() {
        let en = peerparty_launcher_rt::i18n::parse(peerparty_launcher_rt::i18n::text(0));
        let ids: Vec<&str> = layers().iter().map(|(id, _)| *id).collect();
        assert_eq!(
            ids,
            [
                "steam",
                "eos",
                "party",
                "pfmp",
                "playfab",
                "galaxy",
                "photon",
                "ugs",
                "rallyhere",
                "vivox",
                "xboxlive",
                "xgameui",
                "invite",
                "padblock",
                "present",
                "ipfwd",
                "vlan",
                "swap",
                "dns"
            ]
        );
        for id in ids {
            let (name, effect) = (format!("layer.{id}"), format!("off.{id}"));
            assert!(
                en.contains_key(name.as_str()) && en.contains_key(effect.as_str()),
                "{id} has its texts in en.txt"
            );
            // In the language in use (other tests may change it meanwhile).
            assert_eq!(
                Some(layer_name(id).as_str()),
                peerparty_launcher_rt::i18n::tr_key(&name)
            );
            assert_eq!(
                layer_off_effect(id),
                peerparty_launcher_rt::i18n::tr_key(&effect)
            );
        }
        // A layer only `PEERPARTY_SKIP` reaches is named as written.
        assert_eq!(layer_name("calls"), "calls");
        assert_eq!(layer_off_effect("calls"), None);
        let modes: Vec<(&str, &str)> = sdk_modes().map(|(id, _, default)| (id, default)).collect();
        assert_eq!(
            modes,
            [
                ("photon", "lan"),
                ("eos", "lan"),
                ("ugs", "lan"),
                ("playfab", "lan"),
                ("rallyhere", "lan"),
                ("nakama", "lan"),
                ("accelbyte", "lan"),
                ("pros", "lan"),
                ("coherence", "lan"),
                ("lootlocker", "lan"),
                ("beamable", "lan"),
                ("normcore", "lan"),
                ("colyseus", "lan"),
                ("pragma", "lan"),
                ("braincloud", "lan"),
                ("hydra", "lan"),
                ("demonware", "lan"),
                ("shift", "lan"),
                ("blaze", "lan"),
                ("ubisoft", "lan"),
                ("gamespy", "lan"),
                ("steam", "lan"),
                ("galaxy", "lan"),
                ("discord", "lan"),
                ("steamid", "auto")
            ]
        );
        assert_eq!(sdk_name("demonware", "Demonware"), "Demonware");
        assert_eq!(
            Prefs::default().mode(&Default::default(), "steamid"),
            "auto"
        );
    }

    /// Undo puts back exactly what Reset changed, the overlay's buttons too.
    #[test]
    fn reset_can_be_undone() {
        let mut p = Prefs {
            overlay_scale: 1.5,
            haptics: false,
            ..Prefs::default()
        };
        p.hotkeys.shift_f3 = !p.hotkeys.shift_f3;
        p.modes.insert("eos".into(), "official".into());
        let before = p.clone();
        reset_to_recommended(&mut p);
        assert!(p != before);
        assert!(p.haptics, "reset should restore haptics to default true");
        undo_reset(&mut p, &before);
        assert!(p == before, "undo didn't put everything back");
    }
}
