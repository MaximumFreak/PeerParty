//! Settings for every game, in sections: General (language, the window, lighting),
//! Overlay, Library (the folders games are found in), Advanced (online services,
//! troubleshooting) and About. Who can join you is Play together's.

use eframe::egui::{self, RichText};

pub use super::settings_help::sdk_name;
use super::settings_help::{differs_from_recommended, overlay, reset_to_recommended, undo_reset};
use super::{App, Category, first_focus};
use crate::types::ShellTab;
use peerparty_rt::store::sdk_modes;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, TEXT, TEXT2, TEXT3};
use peerparty_ui_kit::widgets::{self, Kind};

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
        Self::ALL
            .get((i + d).rem_euclid(Self::ALL.len() as i32) as usize)
            .copied()
            .unwrap_or(self)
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

pub use peerparty_rt::game_state::{layer_off_effect, layers};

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

impl App {
    pub(super) fn settings_page(&mut self, ui: &mut egui::Ui) {
        let mut dirty = false;
        ui.add_space(24.0);
        widgets::page_title(ui, t!("settings.title"), t!("settings.sub"));
        let show_bumpers = self.nav.pad_mode && !self.shell.embedded_live_session;
        let g_style = self.glyph_style();
        ui.horizontal_wrapped(|ui| {
            if show_bumpers {
                let gw = peerparty_ui_kit::icons::glyph_width(peerparty_ui_kit::icons::Glyph::Lb);
                let (gr, _) = ui.allocate_exact_size(egui::vec2(gw, 28.0), egui::Sense::hover());
                peerparty_ui_kit::icons::glyph_alpha(
                    ui.painter(),
                    gr.center(),
                    peerparty_ui_kit::icons::Glyph::Lb,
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
                let gw = peerparty_ui_kit::icons::glyph_width(peerparty_ui_kit::icons::Glyph::Rb);
                let (gr, _) = ui.allocate_exact_size(egui::vec2(gw, 28.0), egui::Sense::hover());
                peerparty_ui_kit::icons::glyph_alpha(
                    ui.painter(),
                    gr.center(),
                    peerparty_ui_kit::icons::Glyph::Rb,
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
                                Tab::General => dirty |= self.general(ui),
                                Tab::Overlay => {
                                    dirty |= overlay(
                                        ui,
                                        &mut self.settings.prefs,
                                        &mut self.nav.focus_first,
                                        &mut self.nav.recording,
                                    );
                                }
                                Tab::Library => dirty |= self.library_settings(ui),
                                Tab::Advanced => dirty |= self.advanced_settings(ui),
                                Tab::Help => self.help_settings(ui),
                                Tab::About => self.about(ui),
                            }
                            ui.add_space(30.0);
                        });
                });
        });
        if dirty {
            self.save_settings();
        }
    }

    fn general(&mut self, ui: &mut egui::Ui) -> bool {
        let ctx = ui.ctx().clone();
        let mut dirty = false;
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            let p = &mut self.settings.prefs;
            let focus = &mut self.nav.focus_first;
            widgets::setting(
                ui,
                t!("settings.language"),
                t!("settings.language_sub"),
                |ui| {
                    std::thread_local! {
                        static LANG_LABELS: std::cell::RefCell<(&'static str, Vec<&'static str>)> =
                            const { std::cell::RefCell::new(("", Vec::new())) };
                    }
                    let mut i = peerparty_rt::i18n::LANGS
                        .iter()
                        .position(|l| l.0 == p.language)
                        .map_or(0, |i| i + 1);
                    let cur_lang = peerparty_rt::i18n::code();
                    let r = LANG_LABELS.with(|cell| {
                        let mut cache = cell.borrow_mut();
                        if cache.0 != cur_lang || cache.1.is_empty() {
                            cache.0 = cur_lang;
                            cache.1.clear();
                            cache.1.reserve(1 + peerparty_rt::i18n::LANGS.len());
                            cache.1.push(t!("settings.language_auto"));
                            cache
                                .1
                                .extend(peerparty_rt::i18n::LANGS.iter().map(|l| l.1));
                        }
                        widgets::stepper(ui, "lang", &cache.1, &mut i, 240.0)
                    });
                    first_focus(&r, focus);
                    if r.changed() {
                        p.language = if i == 0 {
                            String::new()
                        } else {
                            i.checked_sub(1)
                                .and_then(|idx| peerparty_rt::i18n::LANGS.get(idx))
                                .map(|l| l.0.to_string())
                                .unwrap_or_default()
                        };
                        peerparty_rt::i18n::set(&p.language);
                        theme::install_fonts(&ctx);
                        ctx.request_repaint();
                        dirty = true;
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
                    if widgets::switch(ui, &mut p.ui.effects).changed() {
                        theme::set_effects(p.ui.effects);
                        theme::apply(&ctx);
                        dirty = true;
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
                            if widgets::switch(ui, &mut p.ui.haptics).changed() {
                                changed = p.ui.haptics;
                                dirty = true;
                            }
                        },
                    );
                    changed
                };
                if haptics_changed && self.nav.pad_mode && !self.shell.embedded_live_session {
                    self.nav.pads.pulse(peerparty_input::pad::Haptic::Tick);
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
                        dirty |= widgets::switch(ui, &mut p.ui.audio_per_display).changed();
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
                    ) && *after != v
                    {
                        *after = v.to_string();
                        dirty = true;
                    }
                },
            );
        });
        if self.steamos.show_settings_card {
            ui.add_space(12.0);
            self.steamos_settings_card(ui);
        }
        dirty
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
                peerparty_ui_kit::fx::dot(ui.painter(), r.center(), 3.6, dot_col);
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

    fn library_settings(&mut self, ui: &mut egui::Ui) -> bool {
        let mut remove = None;
        let mut add = false;
        let mut rescan = false;
        let mut dirty = false;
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
                peerparty_ui_kit::fx::paint_top_hairline(ui.painter(), rr, 8.0, 14);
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
            dirty = true;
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
            self.open_view(ShellTab::Library, false);
        }
        dirty
    }

    fn advanced_settings(&mut self, ui: &mut egui::Ui) -> bool {
        let mut setup = false;
        let mut reset = false;
        let mut undo = false;
        let mut logs = false;
        let mut dirty = false;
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
                    let cur = p.modes.get(sdk).map_or(default, String::as_str);
                    let labels = mode_labels(sdk);
                    let mut i = mode_values().iter().position(|m| *m == cur).unwrap_or(0);
                    let r = widgets::stepper(ui, sdk, &labels, &mut i, 250.0);
                    if n == 0 {
                        first_focus(&r, focus);
                    }
                    if r.changed()
                        && let Some(&val) = mode_values().get(i)
                    {
                        if val == default {
                            dirty |= p.modes.remove(sdk).is_some();
                        } else {
                            dirty |= p.modes.insert(sdk.to_string(), val.to_string()).as_deref()
                                != Some(val);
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
                    dirty |= widgets::switch(ui, &mut p.steam_saves).changed();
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
            theme::set_effects(self.settings.prefs.ui.effects);
            self.say(t!("settings.reset_done"), true);
            dirty = true;
        }
        if undo && let Some(before) = self.settings_sync.reset_undo.take() {
            undo_reset(&mut self.settings.prefs, &before);
            theme::set_effects(self.settings.prefs.ui.effects);
            dirty = true;
        }
        dirty
    }

    fn about(&mut self, ui: &mut egui::Ui) {
        let mut data = false;
        let mut portable = None;
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(46.0, 46.0), egui::Sense::hover());
                peerparty_ui_kit::shared::brand_mark(ui.painter(), r);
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
            if peerparty_rt::portable::mode() != peerparty_rt::portable::Mode::Named {
                ui.add_space(4.0);
                widgets::divider(ui);
                let was = peerparty_rt::portable::mode() == peerparty_rt::portable::Mode::Portable;
                let mut on = was;
                let focus = &mut self.nav.focus_first;
                widgets::setting(
                    ui,
                    t!("settings.portable"),
                    &t!(
                        "settings.portable_sub",
                        folder = peerparty_rt::portable::FOLDER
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
            let dir = peerparty_rt::store::data_dir();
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
        use peerparty_rt::portable::SwitchError;
        if !self.sessions.sessions.is_empty() || !self.sessions.pending.is_empty() {
            eprintln!("peerparty: portable: games are running from the window: nothing moved");
            self.say(t!("settings.portable_close_games"), false);
            return;
        }
        self.save_settings();
        match peerparty_rt::portable::switch(on) {
            Ok(dir) => match peerparty_rt::portable::restart() {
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
                self.say(t!("settings.portable_in_use", program = program), false);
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
