//! Main game details panel: header, Play button, diagnostics banner, network switch,
//! who-can-join card, Steam app ID check, root program hint, and folding option sections.

use crate::backend::{CompatInfo, GameEntry as Game, GameSource as Source};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Color32, CornerRadius, Sense, Vec2, pos2, vec2};

use super::advanced::advanced_changed;
use super::details_join::{network_switch, official_card};
use super::players::{is_one_player_per_monitor, monitors};
use super::widgets::{fold, tri};
use crate::desktop::{Action, App, ProgramsState, RootExesState, first_focus};
use peerparty_rt::store::{self, GameOptions};
use peerparty_rt::t;
use peerparty_ui_kit::fx;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT_HI, TEXT, TEXT2, TEXT3};
use peerparty_ui_kit::widgets::{self, Kind};

/// How long the Play button's spark lasts.
const SPARK: Duration = Duration::from_millis(900);
/// The panel's compact 2:3 header thumbnail (keeps Play and split-screen controls above the fold).
const POSTER: Vec2 = vec2(76.0, 114.0);

struct PlayButtonArgs<'a> {
    g: &'a Game,
    key: &'a str,
    o: &'a GameOptions,
    running: &'a [u8],
    fallback_focus: egui::Id,
    actions: &'a mut Vec<Action>,
}

impl App {
    pub(in super::super) fn details(&mut self, ui: &mut egui::Ui, key: String) {
        let Some(g) = self.lib.game(&key).cloned() else {
            self.lib.selected = None;
            return;
        };
        let mut o = self.settings.options(&key);
        let before = o.clone();
        let mut actions = Vec::new();
        let mut close = false;
        let full = ui.max_rect();
        self.lib.details_rect = Some(full);
        let glow = self.icons.glow_of(&g, &key);
        {
            let p = ui.painter();
            fx::light(
                p,
                pos2(full.center().x, full.top() + 90.0),
                vec2(full.width() * 0.85, 240.0),
                glow.gamma_multiply(0.18),
            );
        }
        widgets::vscroll()
            .id_salt("game")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.nav.pad_scroll_y.abs() > 1.0
                    && self.modals.input_stage.is_none()
                    && self.focus_in_details(ui.ctx())
                {
                    let dy = self.nav.pad_scroll_y * ui.input(|i| i.stable_dt).clamp(0.004, 0.05);
                    ui.scroll_with_delta_animation(
                        vec2(0.0, dy),
                        egui::style::ScrollAnimation::none(),
                    );
                }
                egui::Frame::new()
                    .inner_margin(egui::Margin {
                        left: 26,
                        right: 26,
                        top: 20,
                        bottom: 26,
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if self.details_header(ui, &g, &key, &o, glow) {
                            close = true;
                        }
                        let running = self.sessions.running(&key);
                        ui.add_space(14.0);
                        let net_focus = ui
                            .push_id("game-net", |ui| network_switch(ui, &mut o))
                            .inner;
                        ui.add_space(12.0);
                        ui.push_id("game-play", |ui| {
                            self.play_button(
                                ui,
                                PlayButtonArgs {
                                    g: &g,
                                    key: &key,
                                    o: &o,
                                    running: &running,
                                    fallback_focus: net_focus,
                                    actions: &mut actions,
                                },
                            );
                        });
                        if running.is_empty() {
                            self.details_diag_banner(ui, &key, &mut actions);
                        }
                        ui.add_space(10.0);
                        let xbox = g.source == Source::Xbox;
                        // Alone, as which player: only once another player has saves here.
                        ui.push_id("game-play-as", |ui| {
                            if !xbox
                                && o.players <= 1
                                && (o.play_as >= 2 || self.later_saves(ui.ctx(), &key, &g, &o))
                            {
                                self.details_play_as_row(ui, &mut o);
                            }
                        });
                        ui.push_id("game-local-players", |ui| {
                            if !xbox {
                                if o.players >= 2 {
                                    ui.add_space(4.0);
                                    widgets::card(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        self.local_players(ui, &key, &mut o);
                                    });
                                } else {
                                    self.local_players(ui, &key, &mut o);
                                }
                            } else {
                                widgets::note(ui, Icon::Info, TEXT3, t!("game.xbox_one_copy"));
                            }
                        });
                        ui.push_id("game-steam-id", |ui| {
                            self.details_steam_id_warning(ui, &g, &key, &mut actions);
                        });
                        ui.push_id("game-root-hint", |ui| {
                            self.root_program_hint(ui, &g, &key, &mut o);
                        });
                        ui.add_space(12.0);
                        // With players on this PC the panel is about them: who can join shrinks to
                        // a line (unless the firewall needs fixing). With Official Servers nobody
                        // joins through PeerParty: a line says where online play goes instead.
                        ui.push_id("game-who-join", |ui| {
                            if o.official_servers {
                                official_card(ui);
                            } else {
                                self.who_can_join(ui, &key, !xbox && o.players >= 2, &mut actions);
                            }
                        });
                        // Players' saves: where more than one player is in play, or a later
                        // player has saves of its own.
                        ui.push_id("game-saves", |ui| {
                            if !xbox
                                && (o.players >= 2
                                    || o.play_as >= 2
                                    || self.later_saves(ui.ctx(), &key, &g, &o))
                            {
                                ui.add_space(12.0);
                                self.saves_card(ui, &g, &key, &mut o, &running, &mut actions);
                            }
                        });
                        ui.add_space(12.0);
                        self.details_own_settings_fold(ui, &mut o);
                        ui.add_space(6.0);
                        let adv = advanced_changed(&o);
                        ui.push_id("game-adv-sec", |ui| {
                            fold(
                                ui,
                                "game-advanced",
                                Icon::Code,
                                t!("game.adv_title"),
                                t!("game.adv_sub"),
                                adv,
                                |ui| {
                                    self.advanced(ui, &g, &key, &mut o, &mut actions);
                                },
                            );
                        });
                        ui.add_space(14.0);
                        self.details_footer(ui, &g, &key, &o, &mut actions);
                    });
            });
        if close {
            self.lib.selected = None;
        }
        if o != before {
            let exe_changed = o.exe != before.exe;
            if o == GameOptions::default() {
                self.settings.games.remove(&key);
            } else {
                self.settings.games.insert(key.clone(), o);
            }
            self.save_settings();
            if exe_changed {
                self.lib.compat.remove(&key);
                self.lib.compat_queued.remove(&key);
                self.rebuild();
            }
        }
        self.apply(actions);
    }

    /// Compact horizontal header: 2:3 thumbnail on the left, title and detected SDKs or
    /// worked-before summary beside it, Close pinned top-right — reclaiming ~180px above
    /// the fold so Play and split-screen controls stay visible without scrolling.
    fn details_header(
        &mut self,
        ui: &mut egui::Ui,
        g: &Game,
        key: &str,
        o: &GameOptions,
        glow: Color32,
    ) -> bool {
        let mut close = false;
        let mut need = Vec::new();
        let compat_info = self.lib.compat.get(key);
        let compat_ac = compat_info.and_then(|c| c.anticheat.as_deref());
        let header_sub: Option<std::sync::Arc<str>> = if compat_ac.is_some() {
            None
        } else {
            let lang = peerparty_rt::i18n::code();
            let players = o.last_good.as_ref().map(|lg| lg.players);
            let has_lg_sdks = o.last_good.as_ref().is_some_and(|lg| !lg.sdks.is_empty());
            let lg_sdks: &[String] = o
                .last_good
                .as_ref()
                .filter(|lg| !lg.sdks.is_empty())
                .map_or(&[], |lg| lg.sdks.as_slice());
            let cache_id = egui::Id::unique("game-details-header-sub");
            type HeaderSubKey = (String, Option<u8>, bool, Vec<String>, &'static str);
            type HeaderSubCache = Option<(HeaderSubKey, Option<std::sync::Arc<str>>)>;
            let hit = ui.ctx().data_mut(|d| {
                let slot = d.get_temp_mut_or_insert_with::<HeaderSubCache>(cache_id, || None);
                slot.as_ref()
                    .filter(|(k, _)| {
                        let sdks_match = if has_lg_sdks {
                            k.3.as_slice() == lg_sdks
                        } else {
                            compat_info.map_or(k.3.is_empty(), |c| {
                                k.3.len() == c.sdks.len()
                                    && k.3.iter().zip(&c.sdks).all(|(a, b)| a == b.label())
                            })
                        };
                        k.0 == key
                            && k.1 == players
                            && k.2 == has_lg_sdks
                            && k.4 == lang
                            && sdks_match
                    })
                    .map(|(_, v)| v.clone())
            });
            match hit {
                Some(v) => v,
                None => {
                    let built: Option<std::sync::Arc<str>> = if let Some(lg) = &o.last_good {
                        let sdks = if has_lg_sdks {
                            lg.sdks.join(", ")
                        } else {
                            compat_info.map_or_else(String::new, CompatInfo::sdk_summary)
                        };
                        let mut parts = vec![t!("game.worked_before").to_string()];
                        if lg.players >= 2 {
                            parts.push(format!("{}P", lg.players));
                        }
                        if !sdks.is_empty() {
                            parts.push(sdks);
                        }
                        Some(std::sync::Arc::from(parts.join(" · ")))
                    } else {
                        compat_info.filter(|c| !c.sdks.is_empty()).map(|c| {
                            std::sync::Arc::from(t!("game.compat_sdks", sdks = c.sdk_summary()))
                        })
                    };
                    let cache_key: HeaderSubKey = (
                        key.to_string(),
                        players,
                        has_lg_sdks,
                        if has_lg_sdks {
                            lg_sdks.to_vec()
                        } else {
                            compat_info.map_or_else(Vec::new, |c| {
                                c.sdks.iter().map(|s| s.label().to_string()).collect()
                            })
                        },
                        lang,
                    );
                    let ins = built.clone();
                    ui.ctx().data_mut(|d| {
                        let slot =
                            d.get_temp_mut_or_insert_with::<HeaderSubCache>(cache_id, || None);
                        *slot = Some((cache_key, ins));
                    });
                    built
                }
            }
        };
        let avail = ui.available_width();
        let gap = 14.0;
        let close_gap = 8.0;
        let close_w = 34.0;
        let title_w = (avail - POSTER.x - gap - close_gap - close_w).max(80.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (rect, _) = ui.allocate_exact_size(POSTER, Sense::hover());
            let p = ui.painter();
            fx::shadow(p, rect, 10.0, 18, 6, 130);
            fx::glow(p, rect, 10.0, glow.gamma_multiply(0.28), 18.0);
            let (cover_uri, art_uri) = self.lib.entry_media_uris(key);
            self.paint_picture(
                ui,
                g,
                crate::desktop::library::PictureMedia {
                    key,
                    cover_uri: cover_uri.as_deref(),
                    art_uri: art_uri.as_deref(),
                    glow,
                },
                (rect, CornerRadius::same(10)),
                &mut need,
            );
            let p = ui.painter();
            fx::gradient(
                p,
                rect,
                10.0,
                true,
                &[
                    (0.0, Color32::from_white_alpha(18)),
                    (0.28, Color32::TRANSPARENT),
                ],
            );
            peerparty_ui_kit::fx::paint_top_hairline(p, rect, 10.0, 38);
            p.rect_stroke(
                rect,
                10.0,
                egui::Stroke::new(1.0, Color32::from_white_alpha(26)),
                egui::StrokeKind::Inside,
            );
            ui.add_space(gap);
            ui.vertical(|ui| {
                ui.set_width(title_w);
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&g.name)
                            .font(theme::strong(20.0))
                            .color(TEXT),
                    )
                    .wrap(),
                );
                if let Some(sub) = &header_sub {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(egui::RichText::new(sub.as_ref()).size(12.0).color(TEXT3))
                            .wrap(),
                    );
                }
            });
            ui.add_space(close_gap);
            if widgets::icon_button(ui, Icon::Close, t!("game.close")).clicked() {
                close = true;
            }
        });
        if let Some(ac) = &compat_ac {
            ui.add_space(10.0);
            widgets::note(
                ui,
                Icon::Shield,
                theme::WARN,
                &t!("game.compat_anticheat", file = ac),
            );
        }
        self.request_icons(need);
        close
    }

    fn details_diag_banner(&self, ui: &mut egui::Ui, key: &str, actions: &mut Vec<Action>) {
        let Some(diag) = self.diag.results.get(key) else {
            return;
        };
        let (Some(headline), Some(detail)) = (diag.headline(), diag.detail()) else {
            return;
        };
        ui.add_space(10.0);
        ui.push_id("game-diag", |ui| {
            egui::Frame::new()
                .fill(theme::WARN.gamma_multiply(0.10))
                .stroke(egui::Stroke::new(1.0, theme::WARN.gamma_multiply(0.45)))
                .corner_radius(CornerRadius::same(theme::R_MD))
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_top(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                        Icon::Warning.paint(ui.painter(), r.center(), 15.0, theme::WARN);
                        ui.vertical(|ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(headline)
                                        .font(theme::strong(13.0))
                                        .color(TEXT),
                                )
                                .wrap(),
                            );
                            ui.add_space(2.0);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(detail).size(12.0).color(TEXT2),
                                )
                                .wrap(),
                            );
                        });
                    });
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        if widgets::button(ui, None, t!("diag.upload_logs"), Kind::Secondary)
                            .clicked()
                        {
                            actions.push(Action::UploadLogs);
                        }
                        if widgets::button(ui, None, t!("diag.dismiss"), Kind::Ghost).clicked() {
                            actions.push(Action::DismissDiag(key.to_string()));
                        }
                    });
                });
        });
    }

    fn details_play_as_row(&self, ui: &mut egui::Ui, o: &mut GameOptions) {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(t!("game.play_as_label"))
                    .size(13.0)
                    .color(TEXT2),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let max_p = peerparty_protocol::saves::MAX_PLAYERS;
                let labels: Vec<String> = (0..max_p)
                    .map(|s| t!("saves.player", n = s + 1, name = self.player_name(s)))
                    .collect();
                let mut i = usize::from(o.play_as.max(1) - 1).min(labels.len().saturating_sub(1));
                if widgets::stepper(ui, "play-as", &labels, &mut i, 220.0).changed() {
                    o.play_as = if i == 0 { 0 } else { (i + 1) as u8 };
                }
            });
        });
        ui.add_space(6.0);
    }

    fn details_steam_id_warning(
        &mut self,
        ui: &mut egui::Ui,
        g: &Game,
        key: &str,
        actions: &mut Vec<Action>,
    ) {
        if let Some(exe) = self.steam_id_missing(g, key) {
            ui.add_space(10.0);
            widgets::note(ui, Icon::Warning, theme::WARN, t!("game.no_steam_id"));
            ui.horizontal(|ui| {
                ui.add_space(22.0);
                if widgets::button(
                    ui,
                    Some(Icon::Folder),
                    t!("game.no_steam_id_folder"),
                    Kind::Secondary,
                )
                .clicked()
                {
                    actions.push(Action::Reveal(exe));
                }
            });
        }
    }

    fn details_own_settings_fold(&self, ui: &mut egui::Ui, o: &mut GameOptions) {
        let own = o.auto_accept.is_some()
            || o.overlay.is_some()
            || o.voice.is_some()
            || o.steam_saves.is_some();
        ui.push_id("game-own-sec", |ui| {
            fold(
                ui,
                "game-own",
                Icon::Sliders,
                t!("game.own_title"),
                t!("game.own_sub"),
                own,
                |ui| {
                    let (auto_accept, overlay, voice, steam_saves) = (
                        self.settings.prefs.auto_accept,
                        self.settings.prefs.overlay,
                        self.settings.prefs.voice,
                        self.settings.prefs.steam_saves,
                    );
                    // Invites and voice travel through PeerParty's network: with Official
                    // Servers they're off whatever these say.
                    let net = !o.official_servers;
                    if !net {
                        widgets::note(ui, Icon::Info, TEXT3, t!("game.adv_official"));
                    }
                    ui.add_enabled_ui(net, |ui| {
                        tri(
                            ui,
                            t!("game.own_auto_accept"),
                            &mut o.auto_accept,
                            auto_accept,
                        );
                    });
                    tri(ui, t!("game.own_overlay"), &mut o.overlay, overlay);
                    ui.add_enabled_ui(net, |ui| {
                        tri(ui, t!("game.own_voice"), &mut o.voice, voice);
                    });
                    tri(ui, t!("game.own_saves"), &mut o.steam_saves, steam_saves);
                },
            );
        });
    }

    fn details_footer(
        &self,
        ui: &mut egui::Ui,
        g: &Game,
        key: &str,
        o: &GameOptions,
        actions: &mut Vec<Action>,
    ) {
        ui.push_id("game-footer", |ui| {
            ui.horizontal_wrapped(|ui| {
                if widgets::button(
                    ui,
                    Some(Icon::Folder),
                    t!("game.show_in_folder"),
                    Kind::Ghost,
                )
                .clicked()
                {
                    actions.push(Action::Reveal(
                        o.exe.clone().unwrap_or_else(|| g.exe.clone()),
                    ));
                }
                let hidden = self.hidden(key);
                if widgets::button(
                    ui,
                    Some(Icon::Hidden),
                    if hidden {
                        t!("game.unhide")
                    } else {
                        t!("game.hide")
                    },
                    Kind::Ghost,
                )
                .clicked()
                {
                    actions.push(Action::Hide(key.to_string(), !hidden));
                }
            });
        });
    }

    /// For a scanned folder game whose auto-picked program lives in a subfolder while
    /// a non-tool program sits in the folder's root, offer a quiet inline switch without
    /// digging into Advanced. Disappears once an override is picked. Scanned off the UI
    /// thread so sleeping drives or AV scans on PE reads never stall opening the panel.
    fn root_program_hint(&mut self, ui: &mut egui::Ui, g: &Game, key: &str, o: &mut GameOptions) {
        if g.source != Source::Folder || o.exe.is_some() {
            return;
        }
        let Ok(rel) = g.exe.strip_prefix(&g.dir) else {
            return;
        };
        if rel.components().count() < 2 {
            return;
        }
        self.lib.poll_game_scans();
        let matches_key = match &self.lib.root_exes {
            RootExesState::Loading(k, _) | RootExesState::Ready(k, _) => k == key,
            RootExesState::Empty => false,
        };
        if !matches_key {
            let (tx, rx) = std::sync::mpsc::channel();
            let dir_bg = g.dir.clone();
            let ctx = ui.ctx().clone();
            let backend = Arc::clone(&self.backend);
            std::thread::spawn(move || {
                let _ = tx.send(backend.root_programs(&dir_bg));
                ctx.request_repaint();
            });
            self.lib.root_exes = RootExesState::Loading(key.to_string(), rx);
            return;
        }
        let Some(first_root) = (match &self.lib.root_exes {
            RootExesState::Ready(k, list) if k == key => list.first().cloned(),
            _ => None,
        }) else {
            return;
        };
        let picked = rel.display().to_string();
        let root_name = first_root
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        ui.push_id("root-program-hint", |ui| {
            ui.add_space(10.0);
            widgets::note(
                ui,
                Icon::Info,
                TEXT3,
                &t!("game.root_exe_note", picked = picked, root = root_name),
            );
            ui.horizontal_wrapped(|ui| {
                ui.add_space(22.0);
                if widgets::button(
                    ui,
                    None,
                    &t!("game.root_exe_use", name = root_name),
                    Kind::Secondary,
                )
                .clicked()
                {
                    o.exe = Some(first_root);
                }
                self.program_picker(ui, g, key, o);
            });
        });
    }

    /// Advanced's Change…: the programs in the game's folder, best first, and any other.
    /// A game can ship its tools beside it (an editor, a packer), as big as it and loading
    /// the same SDKs, and the library may take one of them for the game.
    pub(super) fn program_picker(
        &mut self,
        ui: &mut egui::Ui,
        g: &Game,
        key: &str,
        o: &mut GameOptions,
    ) {
        let exe = o.exe.clone().unwrap_or_else(|| g.exe.clone());
        let resp = widgets::button(
            ui,
            None,
            &format!("{}  \u{25BE}", t!("game.adv_change")),
            Kind::Secondary,
        )
        .on_hover_text(t!("game.program_tip"));
        if resp.clicked()
            && !matches!(&self.lib.programs, ProgramsState::Loading(k, _, _) if k == key)
        {
            // Walk the game folder off the UI thread while seeding the popup immediately
            // with the known program(s) so opening the menu never stalls on deep folders.
            let mut seed: Vec<PathBuf> = Vec::new();
            for p in [Some(g.exe.clone()), o.exe.clone()].into_iter().flatten() {
                if !seed.iter().any(|l| same_key(l, &p)) {
                    seed.push(p);
                }
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let dir_bg = g.dir.clone();
            let g_exe = g.exe.clone();
            let o_exe = o.exe.clone();
            let ctx = ui.ctx().clone();
            let backend = Arc::clone(&self.backend);
            std::thread::spawn(move || {
                let mut list = backend.list_programs(&dir_bg);
                for p in [Some(g_exe), o_exe].into_iter().flatten().rev() {
                    if !list.iter().any(|l| same_key(l, &p)) {
                        list.insert(0, p);
                    }
                }
                let _ = tx.send(list);
                ctx.request_repaint();
            });
            self.lib.programs = ProgramsState::Loading(key.to_string(), seed, rx);
        }
        self.lib.poll_game_scans();
        egui::Popup::menu(&resp).show(|ui| {
            ui.set_min_width(260.0);
            let list = match &self.lib.programs {
                ProgramsState::Loading(k, list, _) | ProgramsState::Ready(k, list) if k == key => {
                    list.clone()
                }
                _ => Vec::new(),
            };
            widgets::vscroll().max_height(300.0).show(ui, |ui| {
                for p in &list {
                    let rel = p.strip_prefix(&g.dir).unwrap_or(p).display().to_string();
                    let found = store::key_of(p) == key;
                    let label = if found {
                        t!("game.program_found", name = rel)
                    } else {
                        rel
                    };
                    if widgets::menu_item(ui, None, &label, same_key(p, &exe)).clicked() {
                        o.exe = (!found).then(|| p.clone());
                        ui.close();
                    }
                }
            });
            widgets::divider(ui);
            if widgets::menu_item(ui, Some(Icon::Folder), t!("game.program_other"), false).clicked()
            {
                if self.shell.embedded_live_session {
                    self.say(t!("shell.file_dialogs_desktop"), false);
                } else if let Some(p) = self.backend.pick_exe(Some(&g.dir), t!("dialog.programs")) {
                    o.exe = (store::key_of(&p) != key).then_some(p);
                }
                ui.close();
            }
        });
    }

    fn play_button(&mut self, ui: &mut egui::Ui, args: PlayButtonArgs<'_>) {
        let PlayButtonArgs {
            g,
            key,
            o,
            running,
            fallback_focus,
            actions,
        } = args;
        let xbox = g.source == Source::Xbox;
        let waiting = self
            .sessions
            .pending
            .iter()
            .find(|p| p.key == key)
            .map(|p| {
                (
                    p.player,
                    p.at.saturating_duration_since(std::time::Instant::now())
                        .as_secs()
                        + 1,
                )
            });
        let resp = if !running.is_empty() && waiting.is_none() {
            if std::mem::take(&mut self.nav.focus_play) {
                ui.memory_mut(|m| m.request_focus(fallback_focus));
            }
            let label = if running.len() > 1 {
                t!("game.running_n", n = running.len())
            } else {
                t!("game.running").to_string()
            };
            let resp = widgets::wide_status(ui, None, &label, theme::GOOD, 54.0);
            if xbox {
                resp.on_hover_text(t!("game.xbox_running_tip"))
            } else {
                resp
            }
        } else {
            let label: String = if let Some((player, left)) = waiting {
                // The two-player start's second copy is waiting: Play starts it now.
                t!("game.start_now", player = player, n = left)
            } else {
                match (o.uses_split_screen() && !xbox, o.players >= 2 && !xbox) {
                    (true, _) => {
                        let n = o.players.clamp(
                            2,
                            peerparty_rt::launch_types::SplitScreen::MAX_INSTANCES as u8,
                        );
                        if is_one_player_per_monitor(
                            o,
                            monitors(ui.ctx(), &self.backend).len().max(1),
                        ) {
                            t!("game.play_multi_screen", n = n)
                        } else {
                            t!("game.play_split", n = n)
                        }
                    }
                    (false, true) => t!("game.play_two").to_string(),
                    (false, false) if o.play_as >= 2 => t!(
                        "game.play_as",
                        name = self.player_name(u32::from(o.play_as) - 1)
                    ),
                    (false, false) => t!("game.play").to_string(),
                }
            };
            let resp = widgets::wide_button(ui, Some(Icon::Play), &label, Kind::Primary, 54.0);
            first_focus(&resp, &mut self.nav.focus_play);
            if resp.clicked() {
                actions.push(Action::Play(key.to_string()));
            }
            resp
        };
        // The spark: electricity round the button, and a bolt off each end.
        if let Some((at, seed)) = self.sessions.spark {
            let e = at.elapsed();
            if e < SPARK {
                let t = e.as_secs_f32() / SPARK.as_secs_f32();
                let crackle = seed ^ (e.as_millis() as u64 / 45);
                let r = resp.rect;
                let p = ui.painter();
                fx::electric_edge(p, r, 10.0, t, crackle, ACCENT_HI);
                let s = (1.0_f32 - t).powi(2) * (t * 10.0).min(1.0);
                fx::bolt(
                    p,
                    r.left_center(),
                    r.left_center() + vec2(-24.0, -18.0),
                    crackle.wrapping_add(1),
                    s,
                    ACCENT_HI,
                );
                fx::bolt(
                    p,
                    r.right_center(),
                    r.right_center() + vec2(24.0, 16.0),
                    crackle.wrapping_add(2),
                    s,
                    theme::VIOLET,
                );
                fx::glow(p, r, 10.0, ACCENT_HI.gamma_multiply(0.5 * s), 26.0);
                ui.ctx().request_repaint();
            } else {
                self.sessions.spark = None;
            }
        }
    }
}

/// Zero-allocation equality for `store::key_of(a) == store::key_of(b)` on ASCII UTF-8 paths,
/// falling back to `store::key_of` for non-ASCII or non-UTF-8 paths so full Unicode
/// case-folding parity is preserved.
fn same_key(a: &Path, b: &Path) -> bool {
    if let (Some(sa), Some(sb)) = (a.to_str(), b.to_str())
        && sa.is_ascii()
        && sb.is_ascii()
    {
        return sa.eq_ignore_ascii_case(sb);
    }
    store::key_of(a) == store::key_of(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_key_matches_store_key_of_parity() {
        let pairs = [
            (r"C:\Apps\MyApp\App.exe", r"c:\apps\myapp\app.exe"),
            (r"C:\Apps\MyApp\App.exe", "C:/Apps/MyApp/App.exe"),
            ("C:/Apps/A/App.exe", "C:/Apps/B/App.exe"),
            ("C:/Apps/Short.exe", "C:/Apps/MuchLonger.exe"),
            ("", ""),
            ("", "a"),
            ("C:/Apps/Café/App.exe", "c:/apps/café/app.exe"),
            ("C:/Apps/CAFÉ/App.exe", "c:/apps/café/app.exe"),
            ("C:/Apps/İ/App.exe", "c:/apps/i\u{0307}/app.exe"),
            ("C:/Apps/ß/App.exe", "C:/Apps/SS/App.exe"),
            ("C:/Apps/日本語/App.exe", "c:/apps/日本語/app.exe"),
        ];
        for (a, b) in pairs {
            let pa = Path::new(a);
            let pb = Path::new(b);
            assert_eq!(
                same_key(pa, pb),
                store::key_of(pa) == store::key_of(pb),
                "a={a:?}, b={b:?}"
            );
        }
    }
}
