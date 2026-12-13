//! A game's panel: its picture lit in its own colour, Play, who can join, and what's
//! particular to this game, the rarely needed parts folded away.

use std::time::Duration;

use eframe::egui::{self, Color32, CornerRadius, Rect, Sense, Vec2, pos2, vec2};

use super::icons::Icon;
use super::scan::Source;
use super::settings::{layers, mode_labels, mode_values, sdk_name};
use super::store::{GameOptions, sdk_modes};
use super::theme::{self, ACCENT, ACCENT_HI, TEXT, TEXT2, TEXT3};
use super::widgets::{self, Kind};
use super::{Action, App, View, first_focus, fx, mainexe, store};
use crate::t;

/// How long the Play button's spark lasts.
const SPARK: Duration = Duration::from_millis(900);
/// The panel's compact 2:3 header thumbnail (keeps Play and split-screen controls above the fold).
const POSTER: Vec2 = vec2(76.0, 114.0);

impl App {
    pub(super) fn details(&mut self, ui: &mut egui::Ui, key: String) {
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
                    && self.input_stage.is_none()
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
                        // Compact horizontal header: 2:3 thumbnail on the left, title and detected SDKs
                        // or worked-before summary beside it, Close pinned top-right — reclaiming ~180px
                        // above the fold so Play and split-screen controls stay visible without scrolling.
                        let mut need = Vec::new();
                        let compat = self.lib.compat.get(&key);
                        let compat_ac = compat.and_then(|c| c.anticheat.clone());
                        let header_sub = if compat_ac.is_some() {
                            None
                        } else if let Some(lg) = &o.last_good {
                            let sdks = if !lg.sdks.is_empty() {
                                lg.sdks.join(", ")
                            } else {
                                compat.map_or_else(
                                    String::new,
                                    super::compat::CompatInfo::sdk_summary,
                                )
                            };
                            let mut parts = vec![t!("game.worked_before").to_string()];
                            if lg.players >= 2 {
                                parts.push(format!("{}P", lg.players));
                            }
                            if !sdks.is_empty() {
                                parts.push(sdks);
                            }
                            Some(parts.join(" · "))
                        } else {
                            compat
                                .filter(|c| !c.sdks.is_empty())
                                .map(|c| t!("game.compat_sdks", sdks = c.sdk_summary()))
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
                            self.paint_picture(
                                ui,
                                &g,
                                &key,
                                rect,
                                CornerRadius::same(10),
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
                            let top_hi = Rect::from_min_size(
                                rect.min + vec2(10.0, 1.0),
                                vec2((rect.width() - 20.0).max(0.0), 1.0),
                            );
                            p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(38));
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
                                        egui::Label::new(
                                            egui::RichText::new(sub).size(12.0).color(TEXT3),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                            ui.add_space(close_gap);
                            if widgets::icon_button(ui, Icon::Close, t!("game.close")).clicked() {
                                close = true;
                            }
                        });
                        self.request_icons(need);
                        if let Some(ac) = &compat_ac {
                            ui.add_space(10.0);
                            widgets::note(
                                ui,
                                Icon::Shield,
                                theme::WARN,
                                &t!("game.compat_anticheat", file = ac),
                            );
                        }
                        let running = self.sessions.running(&key);
                        ui.add_space(14.0);
                        let net_focus = ui
                            .push_id("game-net", |ui| network_switch(ui, &mut o))
                            .inner;
                        ui.add_space(12.0);
                        ui.push_id("game-play", |ui| {
                            self.play_button(ui, &g, &key, &o, &running, net_focus, &mut actions)
                        });
                        if running.is_empty()
                            && let Some(diag) = self.diag.get(&key)
                            && let (Some(headline), Some(detail)) = (diag.headline(), diag.detail())
                        {
                            ui.add_space(10.0);
                            ui.push_id("game-diag", |ui| {
                                egui::Frame::new()
                                    .fill(theme::WARN.gamma_multiply(0.10))
                                    .stroke(egui::Stroke::new(
                                        1.0,
                                        theme::WARN.gamma_multiply(0.45),
                                    ))
                                    .corner_radius(CornerRadius::same(theme::R_MD))
                                    .inner_margin(egui::Margin::symmetric(12, 10))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal_top(|ui| {
                                            let (r, _) = ui.allocate_exact_size(
                                                vec2(16.0, 18.0),
                                                Sense::hover(),
                                            );
                                            Icon::Warning.paint(
                                                ui.painter(),
                                                r.center(),
                                                15.0,
                                                theme::WARN,
                                            );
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
                                                        egui::RichText::new(detail)
                                                            .size(12.0)
                                                            .color(TEXT2),
                                                    )
                                                    .wrap(),
                                                );
                                            });
                                        });
                                        ui.add_space(8.0);
                                        ui.horizontal_wrapped(|ui| {
                                            if widgets::button(
                                                ui,
                                                None,
                                                t!("diag.upload_logs"),
                                                Kind::Secondary,
                                            )
                                            .clicked()
                                            {
                                                actions.push(Action::UploadLogs);
                                            }
                                            if widgets::button(
                                                ui,
                                                None,
                                                t!("diag.dismiss"),
                                                Kind::Ghost,
                                            )
                                            .clicked()
                                            {
                                                actions.push(Action::DismissDiag(key.clone()));
                                            }
                                        });
                                    });
                            });
                        }
                        ui.add_space(10.0);
                        let xbox = g.source == Source::Xbox;
                        // Alone, as which player: only once another player has saves here.
                        ui.push_id("game-play-as", |ui| {
                            if !xbox
                                && o.players <= 1
                                && (o.play_as >= 2 || self.later_saves(&key, &g, &o))
                            {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(t!("game.play_as_label"))
                                            .size(13.0)
                                            .color(TEXT2),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let max_p = peerparty_protocol::saves::MAX_PLAYERS;
                                            let labels: Vec<String> = (0..max_p)
                                                .map(|s| {
                                                    t!(
                                                        "saves.player",
                                                        n = s + 1,
                                                        name = self.player_name(s)
                                                    )
                                                })
                                                .collect();
                                            let mut i = usize::from(o.play_as.max(1) - 1)
                                                .min(labels.len().saturating_sub(1));
                                            if widgets::stepper(
                                                ui, "play-as", &labels, &mut i, 220.0,
                                            )
                                            .changed()
                                            {
                                                o.play_as = if i == 0 { 0 } else { (i + 1) as u8 };
                                            }
                                        },
                                    );
                                });
                                ui.add_space(6.0);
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
                            if let Some(exe) = self.steam_id_missing(&g, &key) {
                                ui.add_space(10.0);
                                widgets::note(
                                    ui,
                                    Icon::Warning,
                                    theme::WARN,
                                    t!("game.no_steam_id"),
                                );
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
                        });
                        ui.push_id("game-root-hint", |ui| {
                            self.root_program_hint(ui, &g, &key, &mut o)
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
                                    || self.later_saves(&key, &g, &o))
                            {
                                ui.add_space(12.0);
                                self.saves_card(ui, &g, &key, &mut o, &running, &mut actions);
                            }
                        });
                        ui.add_space(12.0);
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
                                    let p = self.settings.prefs.clone();
                                    // Invites and voice travel through PeerParty's network: with Official
                                    // Servers they're off whatever these say.
                                    let net = !o.official_servers;
                                    if !net {
                                        widgets::note(
                                            ui,
                                            Icon::Info,
                                            TEXT3,
                                            t!("game.adv_official"),
                                        );
                                    }
                                    ui.add_enabled_ui(net, |ui| {
                                        tri(
                                            ui,
                                            t!("game.own_auto_accept"),
                                            &mut o.auto_accept,
                                            p.auto_accept,
                                        )
                                    });
                                    tri(ui, t!("game.own_overlay"), &mut o.overlay, p.overlay);
                                    ui.add_enabled_ui(net, |ui| {
                                        tri(ui, t!("game.own_voice"), &mut o.voice, p.voice)
                                    });
                                    tri(
                                        ui,
                                        t!("game.own_saves"),
                                        &mut o.steam_saves,
                                        p.steam_saves,
                                    );
                                },
                            );
                        });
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
                                let hidden = self.hidden(&key);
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
                                    actions.push(Action::Hide(key.clone(), !hidden));
                                }
                            });
                        });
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

    /// For a scanned folder game whose auto-picked program lives in a subfolder while
    /// a non-tool program sits in the folder's root, offer a quiet inline switch without
    /// digging into Advanced. Disappears once an override is picked.
    fn root_program_hint(
        &mut self,
        ui: &mut egui::Ui,
        g: &super::scan::Game,
        key: &str,
        o: &mut GameOptions,
    ) {
        if g.source != Source::Folder || o.exe.is_some() {
            return;
        }
        let Ok(rel) = g.exe.strip_prefix(&g.dir) else {
            return;
        };
        if rel.components().count() < 2 {
            return;
        }
        let need_load = !matches!(&self.lib.root_exes, Some((k, _)) if k == key);
        if need_load {
            self.lib.root_exes = Some((key.to_string(), mainexe::root_programs(&g.dir)));
        }
        let Some(first_root) = self
            .lib
            .root_exes
            .as_ref()
            .and_then(|(_, list)| list.first())
            .cloned()
        else {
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
    fn program_picker(
        &mut self,
        ui: &mut egui::Ui,
        g: &super::scan::Game,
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
        if resp.clicked() {
            // Read each time the list opens, not every frame: it walks the folder.
            let mut list = mainexe::programs(&g.dir);
            for p in [Some(g.exe.clone()), o.exe.clone()]
                .into_iter()
                .flatten()
                .rev()
            {
                if !list.iter().any(|l| store::key_of(l) == store::key_of(&p)) {
                    list.insert(0, p);
                }
            }
            self.lib.programs = Some((key.to_string(), list));
        }
        egui::Popup::menu(&resp).show(|ui| {
            ui.set_min_width(260.0);
            let list = match &self.lib.programs {
                Some((k, list)) if k == key => list.clone(),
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
                    if widgets::menu_item(ui, None, &label, store::key_of(p) == store::key_of(&exe))
                        .clicked()
                    {
                        o.exe = (!found).then(|| p.clone());
                        ui.close();
                    }
                }
            });
            widgets::divider(ui);
            if widgets::menu_item(ui, Some(Icon::Folder), t!("game.program_other"), false).clicked()
            {
                if self.embedded_live_session {
                    self.say(t!("shell.file_dialogs_desktop"), false);
                } else if let Some(p) = rfd::FileDialog::new()
                    .set_directory(&g.dir)
                    .add_filter("Programs", &["exe"])
                    .pick_file()
                {
                    o.exe = (store::key_of(&p) != key).then_some(p);
                }
                ui.close();
            }
        });
    }

    /// Players on this PC: how many, and with two or more how they share it (split
    /// screen's layout, monitor and inputs, or when a second instance starts) and their
    /// names. One player sees the count alone.
    fn local_players(&mut self, ui: &mut egui::Ui, key: &str, o: &mut GameOptions) {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(t!("game.players_here"))
                    .size(13.5)
                    .color(if o.players >= 2 { TEXT } else { TEXT2 }),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let max_n = crate::launch::SplitScreen::MAX_INSTANCES as u8;
                let mut n = o.players.clamp(1, max_n);
                let mut changed = false;
                if n > 4 {
                    // Compact stepper for 5..16 players with quick return to 1..4.
                    if widgets::button(ui, None, "+", Kind::Secondary).clicked() && n < max_n {
                        n += 1;
                        changed = true;
                    }
                    ui.label(
                        egui::RichText::new(format!("{n}"))
                            .font(theme::strong(13.5))
                            .color(ACCENT_HI),
                    );
                    if widgets::button(ui, None, "−", Kind::Secondary).clicked() && n > 1 {
                        n -= 1;
                        changed = true;
                    }
                } else {
                    if widgets::button(ui, None, "+", Kind::Ghost)
                        .on_hover_text("5–16")
                        .clicked()
                    {
                        n = 5;
                        changed = true;
                    }
                    if widgets::segmented(
                        ui,
                        &mut n,
                        &[(1u8, "1"), (2u8, "2"), (3u8, "3"), (4u8, "4")],
                    ) {
                        changed = true;
                    }
                }
                if changed {
                    let was = o.players;
                    o.players = n;
                    if n == 1 {
                        o.split_screen = false;
                        o.split_layout.clear();
                    } else {
                        if was <= 1 || n >= 3 {
                            o.split_screen = true;
                        }
                        if n != 3 && matches!(o.split_layout.as_str(), "top2" | "bottom2") {
                            o.split_layout.clear();
                        }
                    }
                }
            });
        });
        if o.players >= 2 {
            widgets::divider(ui);
            let mut split = o.split_screen;
            stacked(
                ui,
                t!("game.split_screen"),
                t!("game.split_screen_sub"),
                |ui| {
                    if widgets::switch(ui, &mut split).changed() {
                        o.split_screen = split;
                        // Turned on again later, two players start side by side
                        // rather than in the grid three or four had.
                        if !split {
                            o.split_layout.clear();
                        }
                        if !split && o.players > 2 {
                            o.players = 2;
                        }
                    }
                },
            );
            if o.split_screen {
                ui.add_space(8.0);
                label_tip(ui, t!("game.split_layout"), t!("game.split_screen_note"));
                let mut layout = o.effective_split_layout();
                let mut layout_opts: Vec<(&str, &str)> = if o.players == 3 {
                    vec![
                        ("top2", t!("game.layout_top2")),
                        ("bottom2", t!("game.layout_bottom2")),
                        ("horizontal", t!("game.layout_horizontal")),
                        ("grid", t!("game.layout_grid")),
                    ]
                } else {
                    vec![
                        ("horizontal", t!("game.layout_horizontal")),
                        ("vertical", t!("game.layout_vertical")),
                        ("grid", t!("game.layout_grid")),
                    ]
                };
                let monitors = monitors();
                if monitors.len() >= 2 || layout == "monitors" {
                    layout_opts.push(("monitors", t!("game.layout_monitors")));
                }
                if o.has_custom_layout() {
                    layout_opts.push(("custom", t!("game.layout_custom")));
                }
                if choice(
                    ui,
                    "split-layout",
                    &mut layout,
                    &layout_opts,
                    ui.available_width(),
                ) {
                    o.split_layout = layout.to_string();
                }
                // Live Visual Layout & Multi-Monitor Preview: shows every player's pane across
                // connected monitor(s) in the exact anchor order `initial_session_monitors`
                // uses at launch; when >= 2 monitors exist, clicking any player tile moves
                // them to the next monitor and saves the arrangement.
                let player_count = usize::from(
                    o.players
                        .clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8),
                );
                let mon_count = monitors.len().max(1);
                let mon_order = ordered_monitor_indices(monitors.len(), o.split_monitor);
                let preview_preset = if o.effective_split_layout() == "custom" {
                    peerparty_protocol::session::LayoutPreset::parse_slots(&o.split_custom_layout)
                        .map(peerparty_protocol::session::LayoutPreset::Slots)
                        .unwrap_or_else(|| {
                            crate::launch::SplitScreen::layout_named(o.effective_split_layout())
                                .unwrap_or(peerparty_protocol::session::LayoutPreset::Horizontal)
                        })
                } else {
                    crate::launch::SplitScreen::layout_named(o.effective_split_layout())
                        .unwrap_or(peerparty_protocol::session::LayoutPreset::Horizontal)
                };
                let mut preview_slots = preview_preset.to_slots_for(player_count, mon_count);
                let show_mon_count =
                    if preview_slots.iter().any(|s| s.monitor > 0) || layout == "monitors" {
                        mon_count
                    } else {
                        1
                    };
                ui.add_space(6.0);
                let avail_w = ui.available_width();
                let gap = 8.0;
                let mon_w = ((avail_w - gap * (show_mon_count.saturating_sub(1) as f32))
                    / show_mon_count as f32)
                    .max(96.0);
                let mon_h = (mon_w * 9.0 / 16.0).clamp(58.0, 108.0);
                let mut clicked_move: Option<usize> = None;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for m in 0..show_mon_count {
                        let phys_idx = mon_order.get(m).copied().unwrap_or(m);
                        let (mrect, _) =
                            ui.allocate_exact_size(vec2(mon_w, mon_h + 16.0), Sense::hover());
                        let screen_r = Rect::from_min_size(mrect.min, vec2(mon_w, mon_h));
                        let p = ui.painter();
                        p.rect_filled(screen_r, 6.0, theme::FIELD);
                        let top_hi = Rect::from_min_size(
                            screen_r.min + vec2(6.0, 1.0),
                            vec2((screen_r.width() - 12.0).max(0.0), 1.0),
                        );
                        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(18));
                        p.rect_stroke(
                            screen_r,
                            6.0,
                            egui::Stroke::new(1.0, theme::line()),
                            egui::StrokeKind::Inside,
                        );
                        let cap = if let Some(mi) = monitors.get(phys_idx) {
                            format!(
                                "M{} · {}×{}",
                                phys_idx + 1,
                                mi.bounds.width,
                                mi.bounds.height
                            )
                        } else {
                            format!("M{}", phys_idx + 1)
                        };
                        p.text(
                            pos2(screen_r.center().x, screen_r.bottom() + 9.0),
                            egui::Align2::CENTER_CENTER,
                            cap,
                            theme::font(10.5),
                            TEXT3,
                        );
                        let norm = f32::from(peerparty_protocol::session::NORM_SCALE);
                        for (idx, s) in preview_slots.iter().enumerate() {
                            if usize::from(s.monitor).min(mon_count - 1) != m {
                                continue;
                            }
                            let pr = Rect::from_min_max(
                                pos2(
                                    screen_r.left() + f32::from(s.rect.x) / norm * screen_r.width(),
                                    screen_r.top() + f32::from(s.rect.y) / norm * screen_r.height(),
                                ),
                                pos2(
                                    screen_r.left()
                                        + f32::from(s.rect.right()) / norm * screen_r.width(),
                                    screen_r.top()
                                        + f32::from(s.rect.bottom()) / norm * screen_r.height(),
                                ),
                            )
                            .shrink(2.0);
                            let col = crate::host::layout_studio::PLAYER_COLORS
                                [idx % crate::host::layout_studio::PLAYER_COLORS.len()];
                            let id = ui.make_persistent_id(("layout-prev", m, idx));
                            let mut resp = ui.interact(
                                pr,
                                id,
                                if mon_count > 1 {
                                    Sense::click()
                                } else {
                                    Sense::hover()
                                },
                            );
                            if mon_count > 1 {
                                resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                            }
                            let hot = theme::anim(
                                ui.ctx(),
                                id.with("hot"),
                                mon_count > 1 && (resp.hovered() || widgets::is_focused(&resp)),
                            );
                            let fill = col.gamma_multiply(0.22 + 0.16 * hot);
                            p.rect_filled(pr, 4.0, fill);
                            p.rect_stroke(
                                pr,
                                4.0,
                                egui::Stroke::new(1.2 + 0.4 * hot, col),
                                egui::StrokeKind::Inside,
                            );
                            p.text(
                                pr.center(),
                                egui::Align2::CENTER_CENTER,
                                format!("P{}", idx + 1),
                                theme::strong(11.5),
                                TEXT,
                            );
                            widgets::ring(ui, &resp, 4.0);
                            if mon_count > 1 {
                                let next_slot_m = (m + 1) % mon_count;
                                let next_phys =
                                    mon_order.get(next_slot_m).copied().unwrap_or(next_slot_m) + 1;
                                let tip = t!("game.layout_move_tip", p = idx + 1, m = next_phys);
                                if resp.on_hover_text(tip).clicked() {
                                    clicked_move = Some(idx);
                                }
                            }
                        }
                    }
                });
                if let Some(idx) = clicked_move {
                    let cur_m = usize::from(preview_slots[idx].monitor).min(mon_count - 1);
                    let next_m = (cur_m + 1) % mon_count;
                    crate::host::layout_studio::move_pane_to_monitor(
                        &mut preview_slots,
                        idx,
                        next_m,
                        mon_count,
                    );
                    o.split_custom_layout =
                        peerparty_protocol::session::LayoutPreset::format_slots(&preview_slots);
                    o.split_layout = "custom".into();
                }
                #[cfg(unix)]
                if crate::backend::linux::display::in_gamescope() {
                    if monitors.len() >= 2
                        && crate::backend::linux::handoff::can_handoff_to_plasma()
                    {
                        ui.add_space(6.0);
                        widgets::note(
                            ui,
                            Icon::Info,
                            ACCENT_HI,
                            &t!("game.gamescope_handoff_ready", n = monitors.len()),
                        );
                    } else if monitors.len() < 2
                        && let Some(drm_n) = gamescope_hidden_displays()
                    {
                        ui.add_space(6.0);
                        widgets::note(
                            ui,
                            Icon::Info,
                            ACCENT_HI,
                            &t!("game.gamescope_multi_display", n = drm_n),
                        );
                    }
                }
                // Which monitor (primary anchor), once there's more than one.
                if monitors.len() >= 2 || o.split_monitor >= 2 {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(t!("game.monitor"))
                            .size(13.5)
                            .color(TEXT),
                    );
                    let mut labels: Vec<String> = monitors
                        .iter()
                        .enumerate()
                        .map(|(i, m)| {
                            let b = m.bounds;
                            let hz = if m.refresh_hz > 0 {
                                format!(" {}Hz", m.refresh_hz)
                            } else {
                                String::new()
                            };
                            let size = format!("{}×{}{hz}", b.width, b.height);
                            if i == 0 {
                                t!("game.monitor_main", size = size)
                            } else {
                                t!("game.monitor_n", n = i + 1, size = size)
                            }
                        })
                        .collect();
                    // One chosen that isn't plugged in now stays chosen.
                    let want = usize::from(o.split_monitor.max(1));
                    while labels.len() < want {
                        labels.push(t!("game.monitor_gone", n = labels.len() + 1));
                    }
                    let mut i = want - 1;
                    if widgets::stepper(ui, "split-monitor", &labels, &mut i, ui.available_width())
                        .changed()
                    {
                        o.split_monitor = if i == 0 { 0 } else { (i + 1) as u8 };
                    }
                    #[cfg(unix)]
                    {
                        ui.add_space(6.0);
                        let mut per_disp = o
                            .split_audio_per_display
                            .unwrap_or(self.settings.prefs.audio_per_display);
                        stacked(
                            ui,
                            t!("game.audio_per_display"),
                            t!("game.audio_per_display_sub"),
                            |ui| {
                                if widgets::switch(ui, &mut per_disp).changed() {
                                    o.split_audio_per_display = Some(per_disp);
                                }
                            },
                        );
                        if per_disp && let Some(preview) = cached_display_audio_preview() {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(preview).size(11.5).color(TEXT3),
                                )
                                .wrap(),
                            );
                        }
                    }
                }
                widgets::divider(ui);
                self.player_devices(ui, key, o);
                ui.add_space(4.0);
                let kbm_forced = o.has_kbm_player();
                let mut kbm_on = !o.split_no_kbm || kbm_forced;
                ui.add_enabled_ui(!kbm_forced, |ui| {
                    stacked(ui, t!("game.split_kbm"), t!("game.split_kbm_sub"), |ui| {
                        if widgets::switch(ui, &mut kbm_on).changed() {
                            o.split_no_kbm = !kbm_on;
                        }
                    });
                });
            } else {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(t!("game.players_two_note"))
                            .size(12.0)
                            .color(TEXT3),
                    )
                    .wrap(),
                );
                // The label wraps beside the stepper rather than running under it.
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - 168.0).max(80.0);
                    ui.vertical(|ui| {
                        ui.set_width(w);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(t!("game.second_after"))
                                    .size(13.5)
                                    .color(TEXT),
                            )
                            .wrap(),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let opts = store::SECOND_DELAYS;
                        let labels: Vec<String> =
                            opts.iter().map(|s| t!("common.seconds", n = s)).collect();
                        let mut i = opts
                            .iter()
                            .position(|s| *s >= self.settings.second_delay)
                            .unwrap_or(4);
                        if widgets::stepper(ui, "delay", &labels, &mut i, 160.0).changed() {
                            self.settings.second_delay = opts[i];
                            self.save_settings();
                        }
                    });
                });
            }
        }
        // Names: only when more than one player is set on this PC.
        if o.players >= 2 {
            widgets::divider(ui);
            let main = match self.settings.prefs.name.trim() {
                "" => crate::platform::user_name(),
                n => n.to_string(),
            };
            // Players 3..N: split screen alone starts them.
            let max_n = crate::launch::SplitScreen::MAX_INSTANCES as u8;
            let last = if o.uses_split_screen() {
                o.players.clamp(2, max_n)
            } else {
                2
            };
            for n in 2..=last {
                let slot = u32::from(n - 1);
                let saved = self.settings.prefs.local_name(slot).to_string();
                let mut name = saved.clone();
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(t!("game.player_name", n = n))
                            .size(13.0)
                            .color(TEXT2),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let w = ui.available_width().clamp(120.0, 180.0);
                        let field = ui
                            .push_id(("player-name", n), |ui| {
                                widgets::text_field(ui, &mut name, &format!("{main} ({n})"), w, 32)
                            })
                            .inner;
                        if n == 2 {
                            // Your own name stays as it is; only a second instance takes this one.
                            field.on_hover_text(t!("game.other_name_sub"));
                        }
                    });
                });
                if name != saved {
                    self.settings.prefs.set_local_name(slot, name);
                    self.save_settings();
                }
            }
        }
    }

    /// Per-player split-screen input assignment: simple `Auto` by default, with a live
    /// connected-device picker (controllers, extended >4 Xbox pads, racing wheels, flight
    /// sticks), one-click press-to-detect binding, smart multi-KB/M opt-in suggestion,
    /// and a "Configure…" button opening the full visual Input Stage.
    fn player_devices(&mut self, ui: &mut egui::Ui, key: &str, o: &mut GameOptions) {
        if self
            .nav
            .binding_input
            .as_ref()
            .is_some_and(|(bk, _, _)| bk != key)
        {
            self.nav.binding_input = None;
        }
        crate::host::input_hub::ensure_kbm_monitor();
        let devices = self.nav.pads.devices();
        let active_dev = self.nav.pads.active_device();
        let kbm_devs = crate::host::input_hub::list_kbm_devices();
        let kb_count = kbm_devs
            .iter()
            .filter(|d| d.kind == crate::host::input_hub::KbmKind::Keyboard)
            .count();
        let mouse_count = kbm_devs
            .iter()
            .filter(|d| d.kind == crate::host::input_hub::KbmKind::Mouse)
            .count();
        let count = usize::from(
            o.players
                .clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8),
        );
        let game_name = self
            .lib
            .game(key)
            .map_or_else(|| key.to_string(), |g| g.name.clone());
        let mut open_stage = false;

        // Header row 1: title + info tooltip on left, Configure… button on right.
        let cgal = ui.painter().layout_no_wrap(
            t!("game.input_configure").to_string(),
            theme::strong(11.5),
            ACCENT_HI,
        );
        let cfg_w = cgal.size().x + 28.0;
        let title_max_w =
            (ui.available_width() - cfg_w - 18.0 - ui.spacing().item_spacing.x * 3.0).max(80.0);
        let title_nat_w = ui
            .painter()
            .layout_no_wrap(
                t!("game.player_inputs").to_string(),
                theme::font(13.5),
                TEXT,
            )
            .size()
            .x
            + 2.0;
        let title_w = title_nat_w.min(title_max_w);
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                vec2(title_w, 22.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_max_width(title_w);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(t!("game.player_inputs"))
                                .size(13.5)
                                .color(TEXT),
                        )
                        .truncate(),
                    );
                },
            );
            let (ir, iresp) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
            let ihot = theme::anim(ui.ctx(), iresp.id.with("hot"), iresp.hovered());
            Icon::Info.paint(
                ui.painter(),
                ir.center(),
                13.0,
                theme::mix(TEXT3, ACCENT_HI, ihot),
            );
            iresp.on_hover_text(t!("game.inputs_note"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // "Configure…" opens the visual Input Stage (multi-KB/M, split pairs, multi-pad).
                let (cr, cresp) = ui.allocate_exact_size(vec2(cfg_w, 22.0), Sense::click());
                let cresp = cresp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let chot = theme::anim(
                    ui.ctx(),
                    cresp.id.with("hot"),
                    cresp.hovered() || widgets::is_focused(&cresp),
                );
                let cpress = theme::anim(
                    ui.ctx(),
                    cresp.id.with("down"),
                    cresp.is_pointer_button_down_on(),
                );
                let p = ui.painter();
                p.rect_filled(
                    cr,
                    7.0,
                    ACCENT.gamma_multiply(0.12 + 0.14 * chot + 0.08 * cpress),
                );
                let chi = Rect::from_min_size(
                    cr.min + vec2(7.0, 1.0),
                    vec2((cr.width() - 14.0).max(0.0), 1.0),
                );
                p.rect_filled(
                    chi,
                    0.5,
                    Color32::from_white_alpha((22.0 + 18.0 * chot) as u8),
                );
                p.rect_stroke(
                    cr,
                    7.0,
                    egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.35 + 0.35 * chot)),
                    egui::StrokeKind::Inside,
                );
                let cy = cr.center().y + 0.5 * cpress;
                Icon::Sliders.paint(p, pos2(cr.left() + 11.0, cy), 11.0, ACCENT_HI);
                p.galley(
                    pos2(cr.left() + 20.0, cy - cgal.size().y / 2.0),
                    cgal,
                    ACCENT_HI,
                );
                if std::mem::take(&mut self.nav.focus_configure) && widgets::nav_mode() {
                    cresp.request_focus();
                }
                widgets::ring(ui, &cresp, 7.0);
                if cresp.clicked() {
                    open_stage = true;
                }
            });
        });

        // Header row 2: compact live hardware pill (pads + KB + mice) on its own row so it
        // never collides with the title or clips the right edge of the narrow game panel.
        ui.add_space(4.0);
        {
            let any_act = devices.iter().any(|d| d.active) || kbm_devs.iter().any(|d| d.active);
            let mut parts: Vec<String> = Vec::new();
            if !devices.is_empty() {
                parts.push(t!("game.input_count", n = devices.len()));
            }
            if kb_count > 1 {
                parts.push(t!("game.input_kb_count", n = kb_count));
            }
            if mouse_count > 1 {
                parts.push(t!("game.input_mouse_count", n = mouse_count));
            }
            let (dot_col, pill_text, tip) = if parts.is_empty() {
                (
                    TEXT3,
                    t!("game.input_none_found").to_string(),
                    String::new(),
                )
            } else {
                let mut tip_lines: Vec<String> = devices
                    .iter()
                    .map(|d| format!("{} ({})", d.label, d.badge))
                    .collect();
                tip_lines.extend(
                    kbm_devs
                        .iter()
                        .map(|d| format!("{} ({})", d.label, d.badge)),
                );
                (
                    if any_act {
                        theme::GOOD
                    } else {
                        theme::GOOD.gamma_multiply(0.75)
                    },
                    parts.join(" · "),
                    tip_lines.join("\n"),
                )
            };
            let tcol = if parts.is_empty() { TEXT3 } else { TEXT2 };
            let max_pill_w = ui.available_width();
            let mut job =
                egui::text::LayoutJob::simple_singleline(pill_text, theme::font(11.0), tcol);
            job.wrap = egui::text::TextWrapping::truncate_at_width((max_pill_w - 22.0).max(40.0));
            let galley = ui.painter().layout_job(job);
            let pw = (galley.size().x + 22.0).min(max_pill_w);
            let (pr, presp) = ui.allocate_exact_size(vec2(pw, 20.0), Sense::hover());
            let p = ui.painter();
            p.rect_filled(pr, 10.0, theme::FIELD);
            let phi = Rect::from_min_size(
                pr.min + vec2(8.0, 1.0),
                vec2((pr.width() - 16.0).max(0.0), 1.0),
            );
            p.rect_filled(phi, 0.5, Color32::from_white_alpha(14));
            p.rect_stroke(
                pr,
                10.0,
                egui::Stroke::new(1.0, theme::line()),
                egui::StrokeKind::Inside,
            );
            fx::dot(p, pos2(pr.left() + 8.0, pr.center().y), 3.0, dot_col);
            p.with_clip_rect(pr.shrink2(vec2(4.0, 0.0))).galley(
                pos2(pr.left() + 15.0, pr.center().y - galley.size().y / 2.0),
                galley,
                tcol,
            );
            if !tip.is_empty() {
                presp.on_hover_text(tip);
            }
        }

        // Smart Opt-In Suggestion Banner: only shown when every player is still on `Auto`
        // AND >= 2 physical keyboards or >= 2 physical mice are connected. Never auto-splits.
        let all_auto = (0..count).all(|k| o.split_profile(k).is_auto());
        if all_auto && (kb_count >= 2 || mouse_count >= 2) {
            ui.add_space(6.0);
            let ban_out = egui::Frame::new()
                .fill(ACCENT.gamma_multiply(0.10))
                .stroke(egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.32)))
                .corner_radius(egui::CornerRadius::same(9))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                        Icon::Keyboard.paint(ui.painter(), ir.center(), 13.0, ACCENT_HI);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(t!("game.input_multi_banner"))
                                    .size(11.5)
                                    .color(TEXT2),
                            )
                            .wrap(),
                        );
                    });
                    ui.add_space(6.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::button(
                            ui,
                            None,
                            t!("game.input_configure"),
                            widgets::Kind::Secondary,
                        )
                        .clicked()
                        {
                            open_stage = true;
                        }
                    });
                });
            let br = ban_out.response.rect;
            let bhi = Rect::from_min_size(
                br.min + vec2(9.0, 1.0),
                vec2((br.width() - 18.0).max(0.0), 1.0),
            );
            ui.painter()
                .rect_filled(bhi, 0.5, Color32::from_white_alpha(20));
        }
        if open_stage {
            self.nav.binding_input = None;
            ui.ctx().memory_mut(|m| {
                if let Some(id) = m.focused() {
                    self.nav.saved_focus = Some(id);
                    m.surrender_focus(id);
                }
            });
            self.input_stage = Some(super::input_stage::InputStage::open(
                key.to_string(),
                game_name,
                count,
            ));
        }
        ui.add_space(4.0);
        for k in 0..count {
            ui.add_space(4.0);
            let listening = self
                .nav
                .binding_input
                .as_ref()
                .is_some_and(|(bk, slot, _)| bk == key && *slot == k);
            if listening {
                let armed = self.nav.binding_input.as_ref().is_some_and(|(_, _, a)| *a);
                let keys_idle = ui.ctx().input(|i| i.keys_down.is_empty());
                if !armed {
                    if active_dev.is_none() && keys_idle {
                        if let Some((_, _, a)) = self.nav.binding_input.as_mut() {
                            *a = true;
                        }
                    }
                } else if let Some(dev) = active_dev.as_ref() {
                    o.set_split_device(k, &dev.id, Some(&dev.label));
                    self.nav.binding_input = None;
                } else {
                    let esc = ui.ctx().input(|i| i.key_pressed(egui::Key::Escape));
                    let any_key = ui.ctx().input(|i| {
                        i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, repeat: false, key, .. } if *key != egui::Key::Escape))
                    });
                    if esc {
                        self.nav.binding_input = None;
                    } else if any_key {
                        o.set_split_device(k, "kbm", None);
                        self.nav.binding_input = None;
                    }
                }
                ui.horizontal(|ui| {
                    ui.add_sized(
                        vec2(64.0, 32.0),
                        egui::Label::new(
                            egui::RichText::new(t!("game.input_player", n = k + 1))
                                .size(13.0)
                                .color(TEXT),
                        ),
                    );
                    let cancel_gal = ui.painter().layout_no_wrap(
                        t!("game.input_cancel").to_string(),
                        theme::font(12.0),
                        TEXT2,
                    );
                    let cancel_w = (cancel_gal.size().x + 20.0).max(56.0);
                    let pill_w =
                        (ui.available_width() - cancel_w - ui.spacing().item_spacing.x).max(80.0);
                    let (rect, presp) = ui.allocate_exact_size(vec2(pill_w, 32.0), Sense::hover());
                    let p = ui.painter();
                    fx::glow(p, rect, 9.0, ACCENT.gamma_multiply(0.25), 8.0);
                    p.rect_filled(rect, 9.0, ACCENT.gamma_multiply(0.14));
                    p.rect_stroke(
                        rect,
                        9.0,
                        egui::Stroke::new(1.2, ACCENT),
                        egui::StrokeKind::Inside,
                    );
                    let pulse = ((ui.ctx().input(|i| i.time) * 5.0).sin() as f32 * 0.5 + 0.5)
                        .clamp(0.35, 1.0);
                    fx::dot(
                        p,
                        pos2(rect.left() + 14.0, rect.center().y),
                        3.5,
                        ACCENT_HI.gamma_multiply(pulse),
                    );
                    let text_rect = Rect::from_min_max(
                        pos2(rect.left() + 26.0, rect.top()),
                        pos2((rect.right() - 8.0).max(rect.left() + 46.0), rect.bottom()),
                    );
                    let mut job = egui::text::LayoutJob::simple_singleline(
                        t!("game.input_listening").to_string(),
                        theme::strong(12.5),
                        TEXT,
                    );
                    job.wrap =
                        egui::text::TextWrapping::truncate_at_width(text_rect.width().max(20.0));
                    let g = p.layout_job(job);
                    p.with_clip_rect(text_rect).galley(
                        pos2(text_rect.left(), rect.center().y - g.size().y / 2.0),
                        g,
                        TEXT,
                    );
                    presp.on_hover_text(t!("game.input_listening"));
                    let (cr, cresp) = ui.allocate_exact_size(vec2(cancel_w, 32.0), Sense::click());
                    let cresp = cresp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    let chot = theme::anim(
                        ui.ctx(),
                        cresp.id.with("hot"),
                        cresp.hovered() || widgets::is_focused(&cresp),
                    );
                    let cp = ui.painter();
                    cp.rect_filled(cr, 9.0, theme::mix(theme::FIELD, theme::CARD_HI, chot));
                    cp.rect_stroke(
                        cr,
                        9.0,
                        egui::Stroke::new(
                            1.0,
                            theme::mix(theme::line(), theme::line_strong(), chot),
                        ),
                        egui::StrokeKind::Inside,
                    );
                    cp.text(
                        cr.center(),
                        egui::Align2::CENTER_CENTER,
                        t!("game.input_cancel"),
                        theme::font(12.0),
                        theme::mix(TEXT2, TEXT, chot),
                    );
                    widgets::ring(ui, &cresp, 9.0);
                    if cresp.clicked() {
                        self.nav.binding_input = None;
                    }
                });
                continue;
            }

            let cur = o.split_input(k);
            let parsed = crate::launch::SlotInput::named(&cur).unwrap_or_default();
            let (icon_opt, dot_opt, display_label, badge_text, is_offline) = match parsed {
                crate::launch::SlotInput::Auto => (
                    Some(Icon::Bolt),
                    None,
                    t!("game.input_auto").to_string(),
                    String::new(),
                    false,
                ),
                crate::launch::SlotInput::KeyboardMouse => (
                    Some(Icon::Keyboard),
                    None,
                    t!("game.input_kbm").to_string(),
                    String::new(),
                    false,
                ),
                crate::launch::SlotInput::Controller => (
                    Some(Icon::Gamepad),
                    None,
                    t!("game.input_any_pad").to_string(),
                    String::new(),
                    false,
                ),
                crate::launch::SlotInput::Device(_) => match devices.iter().find(|d| d.id == cur) {
                    Some(dev) => {
                        let col = if dev.active {
                            theme::GOOD
                        } else {
                            theme::GOOD.gamma_multiply(0.75)
                        };
                        (None, Some(col), dev.label.clone(), dev.badge.clone(), false)
                    }
                    None => {
                        let saved = o
                            .split_input_names
                            .get(&cur)
                            .cloned()
                            .unwrap_or_else(|| cur.clone());
                        (
                            None,
                            Some(theme::WARN),
                            saved,
                            t!("game.input_offline").to_string(),
                            true,
                        )
                    }
                },
                crate::launch::SlotInput::Custom(ref prof) => {
                    let chips = super::input_stage::profile_chips(
                        prof,
                        &o.split_input_names,
                        &devices,
                        &kbm_devs,
                    );
                    let icon = chips.first().map_or(Icon::Sliders, |c| c.0);
                    let label = chips
                        .into_iter()
                        .map(|c| c.1)
                        .collect::<Vec<_>>()
                        .join(" + ");
                    (Some(icon), None, label, String::new(), false)
                }
            };

            ui.horizontal(|ui| {
                ui.add_sized(vec2(64.0, 32.0), egui::Label::new(egui::RichText::new(t!("game.input_player", n = k + 1)).size(13.0).color(TEXT2)));
                let detect_w = 32.0;
                let picker_w = (ui.available_width() - detect_w - ui.spacing().item_spacing.x).max(100.0);
                let (rect, resp) = ui.allocate_exact_size(vec2(picker_w, 32.0), Sense::click());
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let id = ui.make_persistent_id(("split-device-picker", key, k));
                let popup_id = id.with("popup");
                if resp.clicked() {
                    egui::Popup::toggle_id(ui.ctx(), popup_id);
                }
                let hot_bool = resp.hovered() || widgets::is_focused(&resp) || egui::Popup::is_id_open(ui.ctx(), popup_id);
                let hot = theme::anim(ui.ctx(), id.with("hot"), hot_bool);
                let p = ui.painter();
                p.rect_filled(rect, 9.0, theme::mix(theme::FIELD, theme::CARD_HI, hot));
                let top_hi = Rect::from_min_size(rect.min + vec2(9.0, 1.0), vec2((rect.width() - 18.0).max(0.0), 1.0));
                p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((10.0 + 12.0 * hot) as u8));
                let border = if is_offline { theme::WARN.gamma_multiply(0.45 + 0.25 * hot) } else { theme::mix(theme::line(), theme::line_strong(), hot) };
                p.rect_stroke(rect, 9.0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
                let mut left_x = rect.left() + 10.0;
                if let Some(ic) = icon_opt {
                    let col = if parsed == crate::launch::SlotInput::Auto { ACCENT_HI } else { TEXT2 };
                    ic.paint(p, pos2(left_x + 6.0, rect.center().y), 13.5, col);
                    left_x += 20.0;
                } else if let Some(col) = dot_opt {
                    fx::dot(p, pos2(left_x + 5.0, rect.center().y), 3.5, col);
                    left_x += 16.0;
                }
                // Right side: down chevron + optional mini badge.
                let mut right_x = rect.right() - 14.0;
                let cv = pos2(right_x, rect.center().y);
                let st = egui::Stroke::new(1.5, theme::mix(TEXT3, TEXT, hot));
                p.line_segment([cv + vec2(-3.5, -1.5), cv + vec2(0.0, 2.0)], st);
                p.line_segment([cv + vec2(0.0, 2.0), cv + vec2(3.5, -1.5)], st);
                right_x -= 12.0;
                if !badge_text.is_empty() {
                    let bcol = if is_offline { theme::WARN } else { TEXT3 };
                    let bgal = p.layout_no_wrap(badge_text, theme::font(11.0), bcol);
                    let bw = bgal.size().x + 10.0;
                    if right_x - bw > left_x + 48.0 {
                        let br = Rect::from_min_size(pos2(right_x - bw, rect.center().y - 9.0), vec2(bw, 18.0));
                        p.rect_filled(br, 5.0, if is_offline { theme::WARN.gamma_multiply(0.14) } else { Color32::from_white_alpha(10) });
                        p.galley(pos2(br.left() + 5.0, br.center().y - bgal.size().y / 2.0), bgal, bcol);
                        right_x -= bw + 6.0;
                    }
                }
                let text_rect = Rect::from_min_max(pos2(left_x, rect.top()), pos2(right_x.max(left_x + 12.0), rect.bottom()));
                let mut job = egui::text::LayoutJob::simple_singleline(display_label.clone(), theme::font(13.0), TEXT);
                job.wrap = egui::text::TextWrapping::truncate_at_width(text_rect.width());
                let g = p.layout_job(job);
                let truncated = g.elided || matches!(parsed, crate::launch::SlotInput::Custom(_));
                p.with_clip_rect(text_rect).galley(pos2(text_rect.left(), rect.center().y - g.size().y / 2.0), g, TEXT);
                widgets::ring(ui, &resp, 9.0);
                let resp = if truncated { resp.on_hover_text(&display_label) } else { resp };

                // Dropdown popup with quick modes, live connected devices, and Detect.
                let max_pop_w = (ui.ctx().content_rect().right() - resp.rect.left() - 8.0).max(picker_w);
                let pop_w = picker_w.max(264.0).min(max_pop_w);
                egui::Popup::from_response(&resp)
                    .id(popup_id)
                    .open_memory(None)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .width(pop_w)
                    .show(|ui| {
                        ui.set_min_width(pop_w - 8.0);
                        let mut quick = |token: &str, icon: Icon, label: &str, sub: &str| {
                            let selected = cur == token;
                            if device_menu_row(ui, Some(icon), None, label, "", selected, None).on_hover_text(sub).clicked() {
                                o.set_split_device(k, token, None);
                                ui.close();
                            }
                        };
                        quick("auto", Icon::Bolt, t!("game.input_auto"), t!("game.input_auto_sub"));
                        quick("kbm", Icon::Keyboard, t!("game.input_kbm"), t!("game.input_kbm_sub"));
                        quick("pad", Icon::Gamepad, t!("game.input_any_pad"), t!("game.input_any_pad_sub"));
                        widgets::divider(ui);
                        ui.label(egui::RichText::new(t!("game.input_connected")).size(11.5).color(TEXT3));
                        if devices.is_empty() {
                            ui.add_space(2.0);
                            ui.label(egui::RichText::new(t!("game.input_none_found")).size(12.5).color(TEXT3));
                            ui.add_space(2.0);
                        } else {
                            widgets::vscroll().max_height(220.0).show(ui, |ui| {
                                for dev in &devices {
                                    let owns_dev = |slot: usize| {
                                        o.split_input(slot) == dev.id
                                            || o.split_profile(slot).pads.iter().any(|p| {
                                                matches!(p, crate::launch::PadPortBinding::Pinned(pin) if pin.to_token() == dev.id)
                                            })
                                    };
                                    let selected = owns_dev(k);
                                    let other_owner = (0..count).find(|&j| j != k && owns_dev(j)).map(|j| t!("game.input_assigned_to", n = j + 1));
                                    let dot = if dev.active { theme::GOOD } else { theme::GOOD.gamma_multiply(0.55) };
                                    if device_menu_row(ui, None, Some(dot), &dev.label, &dev.badge, selected, other_owner.as_deref()).clicked() {
                                        o.set_split_device(k, &dev.id, Some(&dev.label));
                                        ui.close();
                                    }
                                }
                            });
                        }
                        widgets::divider(ui);
                        if device_menu_row(ui, Some(Icon::Search), None, t!("game.input_detect"), "", false, None).clicked() {
                            self.nav.binding_input = Some((key.to_string(), k, false));
                            ui.close();
                        }
                    });

                // Compact live-detect target button beside the dropdown.
                let (dr, dresp) = ui.allocate_exact_size(vec2(detect_w, 32.0), Sense::click());
                let dresp = dresp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let dhot = theme::anim(ui.ctx(), dresp.id.with("hot"), dresp.hovered() || widgets::is_focused(&dresp));
                let dp = ui.painter();
                dp.rect_filled(dr, 9.0, theme::mix(theme::FIELD, theme::CARD_HI, dhot));
                let top_hi = Rect::from_min_size(dr.min + vec2(9.0, 1.0), vec2((dr.width() - 18.0).max(0.0), 1.0));
                dp.rect_filled(top_hi, 0.5, Color32::from_white_alpha((10.0 + 12.0 * dhot) as u8));
                dp.rect_stroke(dr, 9.0, egui::Stroke::new(1.0, theme::mix(theme::line(), ACCENT.gamma_multiply(0.65), dhot)), egui::StrokeKind::Inside);
                let col = theme::mix(TEXT2, ACCENT_HI, dhot);
                let c = dr.center();
                dp.circle_stroke(c, 5.5, egui::Stroke::new(1.4, col));
                dp.circle_filled(c, 2.0, col);
                widgets::ring(ui, &dresp, 9.0);
                if dresp.on_hover_text(t!("game.input_detect_tip")).clicked() {
                    self.nav.binding_input = Some((key.to_string(), k, false));
                }
            });
        }
    }

    fn play_button(
        &mut self,
        ui: &mut egui::Ui,
        g: &super::scan::Game,
        key: &str,
        o: &GameOptions,
        running: &[u8],
        fallback_focus: egui::Id,
        actions: &mut Vec<Action>,
    ) {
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
            let label: String = match (o.uses_split_screen() && !xbox, o.players >= 2 && !xbox) {
                // The two-player start's second copy is waiting: Play starts it now.
                _ if waiting.is_some() => {
                    let (player, left) = waiting.unwrap_or_default();
                    t!("game.start_now", player = player, n = left)
                }
                (true, _) => {
                    let n = o
                        .players
                        .clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8);
                    if is_one_player_per_monitor(o, monitors().len().max(1)) {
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
                let s = (1.0 - t).powi(2) * (t * 10.0).min(1.0);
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

    /// The program, when this is a Steam game (a `steam_api` in its folder) whose app id
    /// can't be found (steamid.rs), so Steam won't know which game it is. Not for Epic's
    /// or GOG's copies, which can carry an unused `steam_api` from the Steam version.
    /// Runs off the UI thread so large game folders never stall opening the panel; the id
    /// is rechecked every few seconds while the panel shows, so adding a steam_appid.txt
    /// clears the note.
    fn steam_id_missing(&mut self, g: &super::scan::Game, key: &str) -> Option<std::path::PathBuf> {
        if matches!(g.source, Source::Xbox | Source::Epic | Source::Gog) {
            return None;
        }
        let exe = self
            .settings
            .options(key)
            .exe
            .unwrap_or_else(|| g.exe.clone());
        let now = std::time::Instant::now();
        let fresh = |at: std::time::Instant| at.elapsed() < Duration::from_secs(5);
        if !self.checks.steam_ids.contains_key(&exe) {
            let (tx, rx) = std::sync::mpsc::channel();
            let exe_bg = exe.clone();
            let dir_bg = g.dir.clone();
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                // Skip walking the game folder when the Steam library manifest or an
                // adjacent steam_appid.txt already supplies the app id.
                let res = if crate::steamid::quick_app_id(&exe_bg).is_some() {
                    (crate::steamid::Game::none(), false)
                } else {
                    let look = crate::steamid::Game::look(&exe_bg, Some(&dir_bg));
                    let missing = look.missing(&exe_bg);
                    (look, missing)
                };
                let _ = tx.send(res);
                ctx.request_repaint();
            });
            self.checks
                .steam_ids
                .insert(exe, super::SteamIdState::Checking(rx));
            return None;
        }
        let mut transition = None;
        let result = match self.checks.steam_ids.get_mut(&exe) {
            Some(super::SteamIdState::Checking(rx)) => match rx.try_recv() {
                Ok((look, missing)) => {
                    transition = Some((look, missing));
                    missing.then_some(exe.clone())
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(_) => {
                    transition = Some((crate::steamid::Game::none(), false));
                    None
                }
            },
            Some(super::SteamIdState::Ready {
                look,
                missing,
                at,
                recheck,
            }) => {
                if let Some(rx) = recheck {
                    match rx.try_recv() {
                        Ok(m) => {
                            *missing = m;
                            *at = now;
                            *recheck = None;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => {}
                        Err(_) => {
                            *at = now;
                            *recheck = None;
                        }
                    }
                }
                if look.uses_steam && !fresh(*at) && recheck.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let look_bg = look.clone();
                    let exe_bg = exe.clone();
                    let ctx = self.ctx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(look_bg.missing(&exe_bg));
                        ctx.request_repaint();
                    });
                    *recheck = Some(rx);
                }
                (*missing).then_some(exe.clone())
            }
            None => None,
        };
        if let Some((look, missing)) = transition {
            self.checks.steam_ids.insert(
                exe,
                super::SteamIdState::Ready {
                    look,
                    missing,
                    at: now,
                    recheck: None,
                },
            );
        }
        result
    }

    /// Who can play with you in this game: people on this network (unless the firewall
    /// keeps them out, fixed here), friends with your room code, anyone online. `compact`:
    /// one line saying so, when nothing needs fixing.
    fn who_can_join(
        &mut self,
        ui: &mut egui::Ui,
        key: &str,
        compact: bool,
        actions: &mut Vec<Action>,
    ) {
        let fw = self.firewall_for(key);
        let prefs = self.settings.prefs.clone();
        let mut open_together = false;
        // Not "Windows will ask the first time": that's every game not yet played, and
        // players on one PC don't go through the firewall.
        let trouble = fw.as_ref().is_some_and(|(v, _)| v.blocked());
        if compact && !trouble {
            widgets::card(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(r, 8.0, theme::GOOD.gamma_multiply(0.14));
                    let hi = Rect::from_min_size(
                        r.min + vec2(7.0, 1.0),
                        vec2((r.width() - 14.0).max(0.0), 1.0),
                    );
                    p.rect_filled(hi, 0.5, Color32::from_white_alpha(24));
                    p.rect_stroke(
                        r,
                        8.0,
                        egui::Stroke::new(1.0, theme::GOOD.gamma_multiply(0.28)),
                        egui::StrokeKind::Inside,
                    );
                    Icon::People.paint(
                        p,
                        r.center(),
                        14.0,
                        theme::mix(theme::GOOD, Color32::WHITE, 0.25),
                    );
                    ui.vertical(|ui| {
                        ui.set_width((ui.available_width() - 44.0).max(60.0));
                        ui.add_space(-1.0);
                        ui.label(egui::RichText::new(t!("join.title")).size(13.5).color(TEXT));
                        ui.add_space(-7.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(super::together::summary(&prefs))
                                    .size(12.0)
                                    .color(TEXT2),
                            )
                            .truncate(),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::ChevronRight, t!("join.change")).clicked()
                        {
                            open_together = true;
                        }
                    });
                });
            });
            if open_together {
                self.open_view(View::Together, false);
            }
            return;
        }
        widgets::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new(t!("join.title"))
                    .font(theme::strong(15.0))
                    .color(TEXT),
            );
            ui.add_space(2.0);
            let (home_color, home_status) = match &fw {
                Some((v, _)) if v.blocked() => (theme::WARN, t!("join.blocked").to_string()),
                Some((v, _)) if !v.allowed => (theme::WARN, t!("join.not_allowed_yet").to_string()),
                _ => (theme::GOOD, t!("join.always_on").to_string()),
            };
            join_row(ui, Icon::Home, t!("join.home"), &home_status, home_color);
            if let Some((v, exe)) = &fw {
                if v.blocked() || !v.allowed {
                    let text = v.warning().or_else(|| v.note()).unwrap_or_default();
                    ui.add(
                        egui::Label::new(egui::RichText::new(text).size(12.0).color(TEXT2)).wrap(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        let label = if v.blocked() {
                            t!("common.fix")
                        } else {
                            t!("join.allow_now")
                        };
                        if ui
                            .add_enabled(self.checks.fixing.is_none(), |ui: &mut egui::Ui| {
                                widgets::button(ui, Some(Icon::Shield), label, Kind::Secondary)
                            })
                            .on_hover_text(t!("join.fix_tip"))
                            .clicked()
                        {
                            actions.push(Action::FixFirewall(exe.clone(), self.checks.fw_public));
                        }
                        widgets::switch(ui, &mut self.checks.fw_public)
                            .on_hover_text(t!("join.public_too_tip"));
                        ui.label(
                            egui::RichText::new(t!("join.public_too"))
                                .size(12.5)
                                .color(TEXT2),
                        );
                    });
                    if v.public && !self.checks.fw_public {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(t!("join.public_network"))
                                    .size(12.0)
                                    .color(TEXT3),
                            )
                            .wrap(),
                        );
                    }
                }
            }
            let paused = !prefs.internet;
            let room = peerparty_core::inet::RoomCode::parse(prefs.room.trim());
            let (room_text, room_color) = match &room {
                Some(_) if paused => (t!("join.paused").to_string(), TEXT3),
                Some(c) => (t!("join.room", room = c.fingerprint()), theme::GOOD),
                None => (t!("join.no_room").to_string(), TEXT3),
            };
            join_row(ui, Icon::People, t!("join.friends"), &room_text, room_color);
            let (pub_text, pub_color) = match (prefs.public, paused) {
                (true, true) => (t!("join.paused"), TEXT3),
                (true, false) => (t!("common.on"), theme::GOOD),
                _ => (t!("common.off"), TEXT3),
            };
            join_row(ui, Icon::Globe, t!("join.anyone"), pub_text, pub_color);
            ui.add_space(4.0);
            if widgets::button(ui, Some(Icon::ChevronRight), t!("join.change"), Kind::Ghost)
                .clicked()
            {
                open_together = true;
            }
        });
        if open_together {
            self.open_view(View::Together, false);
        }
    }

    fn advanced(
        &mut self,
        ui: &mut egui::Ui,
        g: &super::scan::Game,
        key: &str,
        o: &mut GameOptions,
        actions: &mut Vec<Action>,
    ) {
        // The network switch above is the one control over PeerParty's networking: with
        // Official Servers every service is on its own servers and every networking part
        // off (launch.rs `official_env`), so those settings show what they'd be, greyed.
        let net = !o.official_servers;
        widgets::section(ui, t!("settings.services"));
        if !net {
            widgets::note(ui, Icon::Info, TEXT3, t!("game.adv_official"));
        }
        for (sdk, label, default) in sdk_modes() {
            let global = self
                .settings
                .prefs
                .modes
                .get(sdk)
                .cloned()
                .unwrap_or_else(|| default.to_string());
            let mut labels = vec![t!(
                "common.default_value",
                value =
                    mode_labels(sdk)[mode_values().iter().position(|m| *m == global).unwrap_or(0)]
            )];
            labels.extend(mode_labels(sdk).iter().map(|s| s.to_string()));
            let cur = o.modes.get(sdk).cloned().unwrap_or_default();
            let mut i = if cur.is_empty() {
                0
            } else {
                1 + mode_values().iter().position(|m| *m == cur).unwrap_or(0)
            };
            // A service whose part is turned off below is left alone whatever its mode
            // (`PEERPARTY_SKIP` wins in the hook): its mode is greyed and says why.
            let part_off = service_part_off(sdk, &o.skip);
            ui.label(egui::RichText::new(sdk_name(sdk, label)).size(13.0).color(
                if net && part_off.is_none() {
                    TEXT2
                } else {
                    TEXT3
                },
            ));
            let resp = ui
                .add_enabled_ui(net && part_off.is_none(), |ui| {
                    widgets::stepper(ui, ("mode", sdk), &labels, &mut i, ui.available_width())
                })
                .inner;
            let resp = match part_off {
                Some(why) if net => resp.on_disabled_hover_text(why),
                _ => resp,
            };
            if resp.changed() {
                if i == 0 {
                    o.modes.remove(sdk);
                } else {
                    o.modes
                        .insert(sdk.to_string(), mode_values()[i - 1].to_string());
                }
            }
        }
        widgets::section(ui, t!("game.adv_layers"));
        ui.add(
            egui::Label::new(
                egui::RichText::new(t!("game.adv_layers_sub"))
                    .size(12.0)
                    .color(TEXT3),
            )
            .wrap(),
        );
        // Each switch is on while its layer is (the default): off puts it on the game's
        // skip list (`PEERPARTY_SKIP`). With Official Servers the networking ones are off
        // anyway (shown greyed); the local ones still count.
        for (layer, what) in layers() {
            let enabled = net || !peerparty_protocol::catalog::is_network_layer(layer);
            let mut on = !o.skip.iter().any(|s| s.eq_ignore_ascii_case(layer));
            let changed = ui
                .add_enabled_ui(enabled, |ui| {
                    ui.horizontal(|ui| {
                        let c = widgets::switch(ui, &mut on).changed();
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(what).size(13.0).color(if enabled {
                                    TEXT2
                                } else {
                                    TEXT3
                                }),
                            )
                            .wrap(),
                        );
                        c
                    })
                    .inner
                })
                .inner;
            if changed {
                o.skip.retain(|s| !s.eq_ignore_ascii_case(layer));
                if !on {
                    o.skip.push(layer.to_string());
                }
            }
        }
        if o.uses_split_screen() && g.source != Source::Xbox {
            advanced_split(ui, o);
        }
        widgets::section(ui, t!("game.adv_program"));
        let exe = o.exe.clone().unwrap_or_else(|| g.exe.clone());
        ui.add(
            egui::Label::new(
                egui::RichText::new(exe.display().to_string())
                    .monospace()
                    .size(12.0)
                    .color(TEXT2),
            )
            .wrap(),
        );
        ui.horizontal_wrapped(|ui| {
            self.program_picker(ui, g, key, o);
            if o.exe.is_some()
                && widgets::button(ui, None, t!("game.adv_use_found"), Kind::Ghost).clicked()
            {
                o.exe = None;
            }
            if widgets::button(
                ui,
                Some(Icon::Folder),
                t!("game.adv_open_folder"),
                Kind::Ghost,
            )
            .clicked()
            {
                actions.push(Action::Reveal(g.dir.clone()));
            }
        });
        ui.label(
            egui::RichText::new(t!("game.adv_args"))
                .size(13.0)
                .color(TEXT2),
        );
        widgets::text_field(
            ui,
            &mut o.args,
            t!("game.adv_args_hint"),
            ui.available_width(),
            1000,
        );
        ui.label(
            egui::RichText::new(t!("game.adv_game_key"))
                .size(13.0)
                .color(TEXT2),
        );
        widgets::text_field(
            ui,
            &mut o.game_key,
            t!("game.adv_game_key_hint"),
            ui.available_width(),
            120,
        )
        .on_hover_text(t!("game.adv_game_key_tip"));
        widgets::section(ui, t!("game.adv_command"));
        // The whole command, as a prompt runs it: peerparty.exe's own path, and each
        // argument quoted the way peerparty reads it back. Shown read-only (it can be
        // selected and copied, not typed into: the options above change it).
        let quote = |a: &str| {
            if a.is_empty() || a.contains([' ', '\t', '"']) {
                crate::crt_quote(a)
            } else {
                a.to_string()
            }
        };
        let mut cmd = vec![quote(&self.sessions.peerparty.to_string_lossy())];
        cmd.extend(self.command(g, o).iter().map(|a| quote(a)));
        let text = cmd.join(" ");
        let cmd_r = ui.add(
            egui::TextEdit::multiline(&mut text.as_str())
                .font(egui::TextStyle::Monospace)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .background_color(theme::FIELD),
        );
        if cmd_r.has_focus() && widgets::pad_mode(ui.ctx()) {
            ui.memory_mut(|m| m.set_focus_lock_filter(cmd_r.id, egui::EventFilter::default()));
        }
        widgets::scroll_focused_into_view(ui, &cmd_r);
        ui.horizontal_wrapped(|ui| {
            if widgets::button(ui, Some(Icon::Copy), t!("common.copy"), Kind::Secondary).clicked() {
                ui.ctx().copy_text(text.clone());
                self.say(t!("snack.copied"), true);
            }
            if widgets::button(ui, None, t!("game.save_bat"), Kind::Secondary).clicked() {
                actions.push(Action::MakeBat(key.to_string()));
            }
        });
    }
}

/// Split screen's rarely needed parts: frame pacing, start stagger and how the window
/// shows the copies (`PEERPARTY_COMPOSITOR`).
fn advanced_split(ui: &mut egui::Ui, o: &mut GameOptions) {
    widgets::section(ui, t!("game.adv_split"));
    let mut sync = !o.split_no_sync;
    let sync_changed = ui
        .horizontal(|ui| {
            let c = widgets::switch(ui, &mut sync).changed();
            ui.add(
                egui::Label::new(
                    egui::RichText::new(t!("game.adv_sync"))
                        .size(13.0)
                        .color(TEXT2),
                )
                .wrap(),
            );
            c
        })
        .inner;
    if sync_changed {
        o.split_no_sync = !sync;
        if o.split_no_sync && o.split_fps.sync_divisor() > 1 {
            o.split_fps = crate::launch::FpsCap::Display;
        }
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_sync_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    ui.add_space(6.0);
    ui.label(
        egui::RichText::new(t!("game.adv_fps"))
            .size(13.0)
            .color(TEXT2),
    );
    use crate::launch::FpsCap;
    let fps_vals: [FpsCap; 8] = [
        FpsCap::Display,
        FpsCap::Divisor(2),
        FpsCap::Divisor(3),
        FpsCap::Fixed(30),
        FpsCap::Fixed(40),
        FpsCap::Fixed(60),
        FpsCap::Fixed(90),
        FpsCap::Fixed(120),
    ];
    let fps_labels: Vec<String> = vec![
        t!("game.adv_fps_display").to_string(),
        t!("game.adv_fps_div", d = 2),
        t!("game.adv_fps_div", d = 3),
        t!("game.adv_fps_n", n = 30),
        t!("game.adv_fps_n", n = 40),
        t!("game.adv_fps_n", n = 60),
        t!("game.adv_fps_n", n = 90),
        t!("game.adv_fps_n", n = 120),
    ];
    let mut fi = fps_vals.iter().position(|&v| v == o.split_fps).unwrap_or(0);
    if widgets::stepper(ui, "split-fps", &fps_labels, &mut fi, ui.available_width()).changed() {
        o.split_fps = fps_vals[fi];
        if o.split_fps.sync_divisor() > 1 {
            o.split_no_sync = false;
        }
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_fps_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    ui.add_space(6.0);
    ui.label(
        egui::RichText::new(t!("game.adv_render_scale"))
            .size(13.0)
            .color(TEXT2),
    );
    let scale_vals: [u8; 8] = [
        peerparty_protocol::session::RENDER_SCALE_AUTO,
        100,
        85,
        75,
        67,
        50,
        40,
        33,
    ];
    let scale_labels: Vec<String> = vec![
        t!("shell.fps_auto").to_string(),
        t!("game.adv_render_scale_native").to_string(),
        "85%".into(),
        "75%".into(),
        "67%".into(),
        "50%".into(),
        "40%".into(),
        "33%".into(),
    ];
    let cur_scale = o.effective_split_render_scale();
    let mut rsci = scale_vals.iter().position(|&v| v == cur_scale).unwrap_or(1);
    if widgets::stepper(
        ui,
        "split-render-scale",
        &scale_labels,
        &mut rsci,
        ui.available_width(),
    )
    .changed()
    {
        o.split_render_scale = scale_vals[rsci];
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_render_scale_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    ui.add_space(6.0);
    let mut upscale = !o.split_no_upscale;
    let upscale_changed = ui
        .horizontal(|ui| {
            let c = widgets::switch(ui, &mut upscale).changed();
            ui.add(
                egui::Label::new(
                    egui::RichText::new(t!("game.adv_upscale"))
                        .size(13.0)
                        .color(TEXT2),
                )
                .wrap(),
            );
            c
        })
        .inner;
    if upscale_changed {
        o.split_no_upscale = !upscale;
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_upscale_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    ui.add_space(6.0);
    let mut vram = !o.split_no_vram_budget;
    let vram_changed = ui
        .horizontal(|ui| {
            let c = widgets::switch(ui, &mut vram).changed();
            ui.add(
                egui::Label::new(
                    egui::RichText::new(t!("game.adv_vram_budget"))
                        .size(13.0)
                        .color(TEXT2),
                )
                .wrap(),
            );
            c
        })
        .inner;
    if vram_changed {
        o.split_no_vram_budget = !vram;
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_vram_budget_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    ui.add_space(6.0);
    let mut cpu_bal = !o.split_no_cpu_balance;
    let cpu_changed = ui
        .horizontal(|ui| {
            let c = widgets::switch(ui, &mut cpu_bal).changed();
            ui.add(
                egui::Label::new(
                    egui::RichText::new(t!("game.adv_cpu_balance"))
                        .size(13.0)
                        .color(TEXT2),
                )
                .wrap(),
            );
            c
        })
        .inner;
    if cpu_changed {
        o.split_no_cpu_balance = !cpu_bal;
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_cpu_balance_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    ui.add_space(6.0);
    ui.label(
        egui::RichText::new(t!("game.adv_stagger"))
            .size(13.0)
            .color(TEXT2),
    );
    let stagger_vals = ["", "0", "5", "10", "15", "20", "30"];
    let stagger_labels: Vec<String> = vec![
        t!("game.adv_stagger_smart").to_string(),
        t!("game.adv_stagger_none").to_string(),
        t!("common.seconds", n = 5),
        t!("common.seconds", n = 10),
        t!("common.seconds", n = 15),
        t!("common.seconds", n = 20),
        t!("common.seconds", n = 30),
    ];
    let mut si = stagger_vals
        .iter()
        .position(|v| *v == o.split_stagger)
        .unwrap_or(0);
    if widgets::stepper(
        ui,
        "split-stagger",
        &stagger_labels,
        &mut si,
        ui.available_width(),
    )
    .changed()
    {
        o.split_stagger = stagger_vals[si].to_string();
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_stagger_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    ui.add_space(6.0);
    ui.label(
        egui::RichText::new(t!("game.adv_compositor"))
            .size(13.0)
            .color(TEXT2),
    );
    let mut how = match o.compositor.as_str() {
        "dwm" => "dwm",
        "pixels" => "pixels",
        _ => "",
    };
    let opts = [
        ("", t!("game.adv_compositor_frames")),
        ("dwm", t!("game.adv_compositor_windows")),
        ("pixels", t!("game.adv_compositor_pixels")),
    ];
    ui.push_id("compositor", |ui| {
        if widgets::segmented(ui, &mut how, &opts) {
            o.compositor = how.to_string();
        }
    });
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_compositor_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    screen_methods(ui, o);
}

/// A split-screen fitting method's name on the game page (`catalog::SCREEN_METHODS`).
fn screen_method_label(id: &str) -> &'static str {
    match id {
        "guess" => t!("game.screen_guess"),
        "learned" => t!("game.screen_learned"),
        "unity" => t!("game.screen_unity"),
        "unity_setres" => t!("game.screen_unity_setres"),
        "unreal" => t!("game.screen_unreal"),
        "options_txt" => t!("game.screen_options_txt"),
        "modes" => t!("game.screen_modes"),
        "screen_size" => t!("game.screen_screen_size"),
        "windowed" => t!("game.screen_windowed"),
        "swapchain_fit" => t!("game.screen_swapchain_fit"),
        "exclusive_fit" => t!("game.screen_exclusive_fit"),
        "frame_fit" => t!("game.screen_frame_fit"),
        "display_change" => t!("game.screen_display_change"),
        "dpi" => t!("game.screen_dpi"),
        _ => "",
    }
}

/// Split screen's ways of fitting the game's resolution, window and mouse to its pane,
/// each with a switch (all on by default; off puts it in `screen_off`), to find which a
/// game needs by trying them one at a time.
fn screen_methods(ui: &mut egui::Ui, o: &mut GameOptions) {
    widgets::section(ui, t!("game.screen_title"));
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.screen_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    ui.add_space(4.0);
    for &id in peerparty_protocol::catalog::SCREEN_METHODS {
        let mut on = !o.screen_off.iter().any(|s| s.eq_ignore_ascii_case(id));
        let changed = ui
            .horizontal(|ui| {
                let c = widgets::switch(ui, &mut on).changed();
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(screen_method_label(id))
                            .size(13.0)
                            .color(if on { TEXT2 } else { TEXT3 }),
                    )
                    .wrap(),
                );
                c
            })
            .inner;
        if changed {
            o.screen_off.retain(|s| !s.eq_ignore_ascii_case(id));
            if !on {
                o.screen_off.push(id.to_string());
            }
        }
    }
    if !o.screen_off.is_empty() {
        ui.add_space(4.0);
        if widgets::button(ui, None, t!("game.screen_all_on"), Kind::Ghost).clicked() {
            o.screen_off.clear();
        }
    }
}

/// The game page's network switch, where the source label was: PeerParty Network (the
/// default) or Official Servers, the game's own online services with PeerParty's
/// networking off. A line under it says what the choice means.
fn network_switch(ui: &mut egui::Ui, o: &mut GameOptions) -> egui::Id {
    let options = [
        (
            false,
            Icon::People,
            t!("game.net_peerparty"),
            t!("game.net_peerparty_sub"),
        ),
        (
            true,
            Icon::Globe,
            t!("game.net_official"),
            t!("game.net_official_sub"),
        ),
    ];
    let focus_id = ui
        .make_persistent_id("game-network")
        .with(usize::from(o.official_servers));
    widgets::segmented_wide(ui, "game-network", &mut o.official_servers, &options);
    ui.add_space(5.0);
    let sub = if o.official_servers {
        t!("game.net_official_sub")
    } else {
        t!("game.net_peerparty_sub")
    };
    ui.vertical_centered(|ui| {
        ui.add(egui::Label::new(egui::RichText::new(sub).size(12.0).color(TEXT3)).wrap());
    });
    focus_id
}

/// In place of who can join, with Official Servers: online play is the game's own.
fn official_card(ui: &mut egui::Ui) {
    widgets::card(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
            let p = ui.painter();
            p.rect_filled(r, 8.0, ACCENT.gamma_multiply(0.16));
            let hi = Rect::from_min_size(
                r.min + vec2(7.0, 1.0),
                vec2((r.width() - 14.0).max(0.0), 1.0),
            );
            p.rect_filled(hi, 0.5, Color32::from_white_alpha(28));
            p.rect_stroke(
                r,
                8.0,
                egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.32)),
                egui::StrokeKind::Inside,
            );
            Icon::Globe.paint(p, r.center(), 14.0, ACCENT_HI);
            ui.vertical(|ui| {
                ui.add_space(-1.0);
                ui.label(
                    egui::RichText::new(t!("game.net_official"))
                        .size(13.5)
                        .color(TEXT),
                );
                ui.add_space(-7.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(t!("game.net_official_note"))
                            .size(12.0)
                            .color(TEXT2),
                    )
                    .wrap(),
                );
            });
        });
    });
}

/// Why a service's mode doesn't count: its part of PeerParty is turned off for the game
/// (what that costs, as the overlay says it), else None.
fn service_part_off(sdk: &str, skip: &[String]) -> Option<&'static str> {
    let layer = peerparty_protocol::catalog::sdk_entry(sdk)?.layer?;
    if !skip.iter().any(|s| s.eq_ignore_ascii_case(layer)) {
        return None;
    }
    super::settings::layer_off_effect(layer).or(Some(t!("game.adv_part_off")))
}

/// Anything under a game's Advanced that differs from the recommended.
fn advanced_changed(o: &GameOptions) -> bool {
    !o.modes.is_empty()
        || !o.skip.is_empty()
        || !o.screen_off.is_empty()
        || !o.game_key.is_empty()
        || o.exe.is_some()
        || !o.args.trim().is_empty()
        || !o.compositor.is_empty()
        || !o.split_stagger.is_empty()
        || o.split_no_sync
        || o.effective_split_render_scale() != GameOptions::default().effective_split_render_scale()
        || o.split_no_upscale
        || o.split_fps != crate::launch::FpsCap::Display
        || o.split_no_vram_budget
        || o.split_no_cpu_balance
}

/// This PC's monitors, as `--monitor` numbers them, looked at every few seconds (one
/// plugged in while the page shows is listed soon after).
///
/// Inside SteamOS Gaming Mode (Gamescope), when 2+ physical DRM displays are connected
/// and `steamos-session-select` is available, surfaces the physical DRM displays (with
/// EDID friendly names) so players can configure multi-monitor split-screen directly in
/// Gaming Mode and trigger an automatic one-button handoff on Play.
fn monitors() -> Vec<crate::host::MonitorInfo> {
    type Seen = Option<(std::time::Instant, Vec<crate::host::MonitorInfo>)>;
    static SEEN: peerparty_core::sync::Mutex<Seen> = peerparty_core::sync::Mutex::new(None);
    let mut seen = SEEN.lock();
    match seen.as_ref() {
        Some((at, v)) if at.elapsed() < Duration::from_secs(3) => v.clone(),
        _ => {
            #[allow(unused_mut)]
            let mut v = crate::host::MonitorBounds::all_info();
            #[cfg(unix)]
            if v.len() < 2
                && crate::backend::linux::display::in_gamescope()
                && crate::backend::linux::handoff::can_handoff_to_plasma()
            {
                let drm = crate::backend::linux::display::connected_drm_displays();
                if drm.len() >= 2 {
                    let mut x = 0i32;
                    v = drm
                        .into_iter()
                        .enumerate()
                        .map(|(i, d)| {
                            let label = d.display_label();
                            let b = crate::host::MonitorBounds {
                                x,
                                y: 0,
                                width: d.width,
                                height: d.height,
                                dpi: 96,
                            };
                            x = x.saturating_add(d.width as i32);
                            crate::host::MonitorInfo {
                                bounds: b,
                                name: label,
                                refresh_hz: d.refresh_hz,
                                primary: i == 0,
                            }
                        })
                        .collect();
                }
            }
            *seen = Some((std::time::Instant::now(), v.clone()));
            v
        }
    }
}

/// When running inside SteamOS Gaming Mode (Gamescope) with 2+ physically connected
/// displays, returns the DRM display count (cached for 3s) so Game Options can explain
/// why Gamescope only exposes 1 virtual screen.
#[cfg(unix)]
fn cached_display_audio_preview() -> Option<String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    type Cache = Option<(std::time::Instant, String)>;
    static CACHE: peerparty_core::sync::Mutex<Cache> = peerparty_core::sync::Mutex::new(None);
    static REFRESHING: AtomicBool = AtomicBool::new(false);

    let (cached, stale) = {
        let g = CACHE.lock();
        match g.as_ref() {
            Some((at, s)) => (Some(s.clone()), at.elapsed() >= Duration::from_secs(5)),
            None => (None, true),
        }
    };
    if stale && !REFRESHING.swap(true, Ordering::AcqRel) {
        let _ = std::thread::Builder::new()
            .name("peerparty-audio-preview".into())
            .spawn(|| {
                let snap = crate::backend::linux::audio_map::resolve_live_snapshot();
                let parts: Vec<String> = snap
                    .routes
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        let target = r
                            .sink_index
                            .and_then(|idx| snap.sinks.iter().find(|s| s.index == idx))
                            .map(crate::backend::linux::audio_map::short_sink_label)
                            .unwrap_or_else(|| t!("game.audio_no_device").to_string());
                        format!("M{} ({}) → {target}", i + 1, r.connector)
                    })
                    .collect();
                let line = parts.join(" · ");
                if !line.is_empty() {
                    *CACHE.lock() = Some((std::time::Instant::now(), line));
                }
                REFRESHING.store(false, Ordering::Release);
            });
    }
    cached
}

#[cfg(unix)]
fn gamescope_hidden_displays() -> Option<usize> {
    if !crate::backend::linux::display::in_gamescope() {
        return None;
    }
    type Seen = Option<(std::time::Instant, usize)>;
    static SEEN: peerparty_core::sync::Mutex<Seen> = peerparty_core::sync::Mutex::new(None);
    let mut seen = SEEN.lock();
    let n = match seen.as_ref() {
        Some((at, n)) if at.elapsed() < Duration::from_secs(3) => *n,
        _ => {
            let n = crate::backend::linux::display::connected_drm_count();
            *seen = Some((std::time::Instant::now(), n));
            n
        }
    };
    (n >= 2).then_some(n)
}

/// One row in the split-screen device picker popup: optional icon or status dot, label,
/// optional badge and current-owner pill (`P2`), plus checkmark when selected.
fn device_menu_row(
    ui: &mut egui::Ui,
    icon: Option<Icon>,
    dot: Option<Color32>,
    label: &str,
    badge: &str,
    selected: bool,
    owner: Option<&str>,
) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("hot"),
        resp.hovered() || widgets::is_focused(&resp),
    );
    let sel = theme::anim(ui.ctx(), resp.id.with("sel"), selected);
    let press = theme::anim(
        ui.ctx(),
        resp.id.with("down"),
        resp.is_pointer_button_down_on(),
    );
    let p = ui.painter();
    if sel > 0.01 {
        p.rect_filled(
            rect,
            7.0,
            ACCENT.gamma_multiply((0.18 + 0.08 * hot + 0.06 * press) * sel),
        );
        let top_hi = Rect::from_min_size(
            rect.min + vec2(7.0, 1.0),
            vec2((rect.width() - 14.0).max(0.0), 1.0),
        );
        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((26.0 * sel) as u8));
        p.rect_stroke(
            rect,
            7.0,
            egui::Stroke::new(1.0, ACCENT_HI.gamma_multiply((0.36 + 0.20 * hot) * sel)),
            egui::StrokeKind::Inside,
        );
    } else if hot > 0.01 || press > 0.01 {
        p.rect_filled(
            rect,
            7.0,
            Color32::from_white_alpha((14.0 * hot + 10.0 * press) as u8),
        );
    }
    let cy = rect.center().y + 0.6 * press;
    let mut left_x = rect.left() + 8.0;
    if let Some(ic) = icon {
        ic.paint(
            p,
            pos2(left_x + 6.0, cy),
            13.5,
            if selected {
                ACCENT_HI
            } else {
                theme::mix(TEXT2, TEXT, hot)
            },
        );
        left_x += 20.0;
    } else if let Some(col) = dot {
        fx::dot(p, pos2(left_x + 5.0, cy), 3.5, col);
        left_x += 16.0;
    }
    let mut right_x = rect.right() - 8.0;
    if selected {
        Icon::Check.paint(p, pos2(right_x - 6.0, cy), 13.0, ACCENT_HI);
        right_x -= 18.0;
    }
    if let Some(own) = owner {
        let g = p.layout_no_wrap(own.to_string(), theme::strong(10.5), ACCENT_HI);
        let bw = g.size().x + 10.0;
        let br = Rect::from_min_size(pos2(right_x - bw, cy - 8.5), vec2(bw, 17.0));
        p.rect_filled(br, 5.0, ACCENT.gamma_multiply(0.18));
        p.galley(
            pos2(br.left() + 5.0, br.center().y - g.size().y / 2.0),
            g,
            ACCENT_HI,
        );
        right_x -= bw + 5.0;
    }
    if !badge.is_empty() {
        let g = p.layout_no_wrap(badge.to_string(), theme::font(11.0), TEXT3);
        let bw = g.size().x + 10.0;
        if right_x - bw > left_x + 48.0 {
            let br = Rect::from_min_size(pos2(right_x - bw, cy - 8.5), vec2(bw, 17.0));
            p.rect_filled(br, 5.0, Color32::from_white_alpha(10));
            p.galley(
                pos2(br.left() + 5.0, br.center().y - g.size().y / 2.0),
                g,
                TEXT3,
            );
            right_x -= bw + 5.0;
        }
    }
    let fg = theme::mix(theme::mix(TEXT2, TEXT, hot.max(0.75)), Color32::WHITE, sel);
    let text_rect = Rect::from_min_max(
        pos2(left_x, rect.top()),
        pos2(right_x.max(left_x + 16.0), rect.bottom()),
    );
    let font = if selected {
        theme::strong(13.0)
    } else {
        theme::font(13.0)
    };
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_string(), font, fg);
    job.wrap = egui::text::TextWrapping::truncate_at_width(text_rect.width());
    let g = p.layout_job(job);
    let elided = g.elided;
    p.with_clip_rect(text_rect)
        .galley(pos2(text_rect.left(), cy - g.size().y / 2.0), g, fg);
    widgets::ring(ui, &resp, 7.0);
    if elided {
        resp.on_hover_text(label)
    } else {
        resp
    }
}

/// A line of "who can join": an icon, who, and how it stands.
fn join_row(ui: &mut egui::Ui, icon: Icon, who: &str, status: &str, color: Color32) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
        let p = ui.painter();
        p.rect_filled(r, 8.0, color.gamma_multiply(0.14));
        let hi = Rect::from_min_size(
            r.min + vec2(7.0, 1.0),
            vec2((r.width() - 14.0).max(0.0), 1.0),
        );
        p.rect_filled(hi, 0.5, Color32::from_white_alpha(24));
        p.rect_stroke(
            r,
            8.0,
            egui::Stroke::new(1.0, color.gamma_multiply(0.28)),
            egui::StrokeKind::Inside,
        );
        icon.paint(p, r.center(), 14.0, theme::mix(color, Color32::WHITE, 0.25));
        ui.vertical(|ui| {
            ui.add_space(-1.0);
            ui.label(egui::RichText::new(who).size(13.5).color(TEXT));
            ui.add_space(-7.0);
            ui.label(
                egui::RichText::new(status)
                    .size(12.0)
                    .color(if color == TEXT3 {
                        TEXT3
                    } else {
                        theme::mix(color, TEXT, 0.3)
                    }),
            );
        });
    });
}

/// A label with an info mark after it whose tooltip says more, for what would otherwise
/// be a paragraph under the control.
fn label_tip(ui: &mut egui::Ui, text: &str, tip: &str) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(text).size(13.5).color(TEXT));
        let (r, resp) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
        let hot = theme::anim(ui.ctx(), resp.id.with("hot"), resp.hovered());
        Icon::Info.paint(
            ui.painter(),
            r.center(),
            13.0,
            theme::mix(TEXT3, ACCENT_HI, hot),
        );
        resp.on_hover_text(tip);
    });
}

/// How wide `widgets::segmented` draws these options.
fn segmented_width<T>(ui: &egui::Ui, options: &[(T, &str)]) -> f32 {
    let font = theme::strong(13.0);
    options
        .iter()
        .map(|(_, l)| {
            ui.painter()
                .layout_no_wrap(l.to_string(), font.clone(), TEXT)
                .size()
                .x
                + 26.0
        })
        .sum::<f32>()
        + 6.0
}

/// One of a few options: side by side where they fit in `width`, else a stepper (three
/// players' layouts and a custom one don't fit a row). Returns whether it changed.
pub(super) fn choice<T: PartialEq + Clone>(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut T,
    options: &[(T, &str)],
    width: f32,
) -> bool {
    if segmented_width(ui, options) <= width {
        return ui
            .push_id(id, |ui| widgets::segmented(ui, value, options))
            .inner;
    }
    let labels: Vec<String> = options.iter().map(|(_, l)| l.to_string()).collect();
    let mut i = options.iter().position(|(v, _)| v == value).unwrap_or(0);
    if widgets::stepper(ui, id, &labels, &mut i, width).changed() {
        *value = options[i].0.clone();
        return true;
    }
    false
}

/// A setting for a narrow column: the name over its control.
pub(super) fn stacked(
    ui: &mut egui::Ui,
    title: &str,
    detail: &str,
    control: impl FnOnce(&mut egui::Ui),
) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let w = ui.available_width() - 56.0;
        ui.vertical(|ui| {
            ui.set_width(w);
            ui.add(egui::Label::new(egui::RichText::new(title).size(13.5).color(TEXT)).wrap());
            if !detail.is_empty() {
                ui.add_space(-6.0);
                ui.add(
                    egui::Label::new(egui::RichText::new(detail).size(12.0).color(TEXT3)).wrap(),
                );
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control);
    });
}

/// A game's own answer to a setting for every game: the default (what that is now),
/// on, or off.
fn tri(ui: &mut egui::Ui, label: &str, v: &mut Option<bool>, global: bool) {
    ui.add_space(4.0);
    ui.label(egui::RichText::new(label).size(13.5).color(TEXT));
    let def = t!(
        "common.default_value",
        value = if global {
            t!("common.on")
        } else {
            t!("common.off")
        }
    );
    ui.push_id(label, |ui| {
        widgets::segmented(
            ui,
            v,
            &[
                (None, def.as_str()),
                (Some(true), t!("common.on")),
                (Some(false), t!("common.off")),
            ],
        );
    });
}

/// A folding section: a header row (icon, title, a line, a dot when something in it
/// differs from the recommended) that opens what's under it.
pub(super) fn fold(
    ui: &mut egui::Ui,
    id: &str,
    icon: Icon,
    title: &str,
    sub: &str,
    changed: bool,
    add: impl FnOnce(&mut egui::Ui),
) {
    let id = ui.make_persistent_id(id);
    let mut state =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        state.toggle(ui);
    }
    let open = state.openness(ui.ctx());
    let hot = theme::anim(
        ui.ctx(),
        id.with("hot"),
        resp.hovered() || widgets::is_focused(&resp),
    );
    let press = theme::anim(ui.ctx(), id.with("down"), resp.is_pointer_button_down_on());
    let p = ui.painter();
    let fill = theme::mix(
        theme::mix(theme::CARD, theme::CARD_HI, hot.max(open * 0.45)),
        theme::CARD,
        0.35 * press,
    );
    p.rect_filled(rect, 12.0, fill);
    let top_hi = Rect::from_min_size(
        rect.min + vec2(12.0, 1.0),
        vec2((rect.width() - 24.0).max(0.0), 1.0),
    );
    p.rect_filled(
        top_hi,
        0.5,
        Color32::from_white_alpha((16.0 + 12.0 * hot.max(open * 0.5)) as u8),
    );
    p.rect_stroke(
        rect,
        12.0,
        egui::Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), hot)),
        egui::StrokeKind::Inside,
    );
    let dy = 0.8 * press;
    icon.paint(
        p,
        pos2(rect.left() + 22.0, rect.center().y + dy),
        16.0,
        theme::mix(TEXT2, TEXT, hot),
    );
    let room = (rect.width() - 44.0 - if changed { 52.0 } else { 36.0 }).max(0.0);
    let mut tjob =
        egui::text::LayoutJob::simple_singleline(title.to_string(), theme::strong(14.0), TEXT);
    tjob.wrap = egui::text::TextWrapping::truncate_at_width(room);
    let tg = p.layout_job(tjob);
    p.galley(
        pos2(
            rect.left() + 44.0,
            rect.center().y - 8.0 - tg.size().y / 2.0 + dy,
        ),
        tg,
        TEXT,
    );
    let mut job =
        egui::text::LayoutJob::simple_singleline(sub.to_string(), theme::font(12.0), TEXT3);
    job.wrap = egui::text::TextWrapping::truncate_at_width(room);
    let g = p.layout_job(job);
    p.galley(
        pos2(rect.left() + 44.0, rect.center().y + 2.0 + dy),
        g,
        TEXT3,
    );
    if changed {
        let c = pos2(rect.right() - 40.0, rect.center().y + dy);
        p.circle_filled(c, 7.0, ACCENT.gamma_multiply(0.22));
        fx::dot(p, c, 3.5, ACCENT_HI);
    }
    // The chevron turns down as it opens.
    let c = pos2(rect.right() - 20.0, rect.center().y + dy);
    let a = open * std::f32::consts::FRAC_PI_2;
    let rot = |v: Vec2| vec2(v.x * a.cos() - v.y * a.sin(), v.x * a.sin() + v.y * a.cos());
    let st = egui::Stroke::new(1.6, theme::mix(TEXT2, TEXT, hot));
    p.line_segment([c + rot(vec2(-2.5, -5.0)), c + rot(vec2(2.5, 0.0))], st);
    p.line_segment([c + rot(vec2(2.5, 0.0)), c + rot(vec2(-2.5, 5.0))], st);
    widgets::ring(ui, &resp, 12.0);
    state.show_body_unindented(ui, |ui| {
        ui.add_space(6.0);
        egui::Frame::new()
            .inner_margin(egui::Margin {
                left: 6,
                right: 6,
                top: 0,
                bottom: 8,
            })
            .show(ui, add);
    });
}

/// Maps session monitor slot indices (`0..count`) to 0-based indices into `monitors()`,
/// matching `host::session_launch::initial_session_monitors(Some(split_monitor))` where
/// the chosen 1-based anchor monitor moves to index 0 and the rest keep their order.
fn ordered_monitor_indices(count: usize, split_monitor: u8) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    let anchor = usize::from(split_monitor)
        .checked_sub(1)
        .filter(|&i| i < count)
        .unwrap_or(0);
    let mut out = Vec::with_capacity(count);
    out.push(anchor);
    for i in 0..count {
        if i != anchor {
            out.push(i);
        }
    }
    out
}

/// True when a multi-player managed session places every active player on their
/// own dedicated monitor (no monitor is split between 2+ players).
fn is_one_player_per_monitor(o: &GameOptions, mon_count: usize) -> bool {
    let player_count = usize::from(
        o.players
            .clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8),
    );
    if mon_count < player_count {
        return false;
    }
    let preset = if o.effective_split_layout() == "custom" {
        peerparty_protocol::session::LayoutPreset::parse_slots(&o.split_custom_layout)
            .map(peerparty_protocol::session::LayoutPreset::Slots)
            .unwrap_or_else(|| {
                crate::launch::SplitScreen::layout_named(o.effective_split_layout())
                    .unwrap_or(peerparty_protocol::session::LayoutPreset::Horizontal)
            })
    } else {
        crate::launch::SplitScreen::layout_named(o.effective_split_layout())
            .unwrap_or(peerparty_protocol::session::LayoutPreset::Horizontal)
    };
    let slots = preset.to_slots_for(player_count, mon_count);
    if slots.len() < player_count {
        return false;
    }
    let mut seen_monitors = std::collections::HashSet::with_capacity(player_count);
    slots
        .iter()
        .take(player_count)
        .all(|s| seen_monitors.insert(s.monitor))
}

#[cfg(test)]
mod tests {
    use super::{GameOptions, is_one_player_per_monitor, ordered_monitor_indices};

    #[test]
    fn ordered_monitor_indices_matches_session_anchor() {
        assert_eq!(ordered_monitor_indices(0, 0), Vec::<usize>::new());
        assert_eq!(ordered_monitor_indices(2, 0), vec![0, 1]);
        assert_eq!(ordered_monitor_indices(2, 1), vec![0, 1]);
        assert_eq!(ordered_monitor_indices(2, 2), vec![1, 0]);
        assert_eq!(ordered_monitor_indices(3, 2), vec![1, 0, 2]);
        assert_eq!(ordered_monitor_indices(3, 3), vec![2, 0, 1]);
        assert_eq!(ordered_monitor_indices(2, 5), vec![0, 1]);
    }

    #[test]
    fn one_player_per_monitor_detects_dedicated_screens() {
        let mut o = GameOptions {
            players: 2,
            split_layout: "monitors".into(),
            ..GameOptions::default()
        };
        assert!(is_one_player_per_monitor(&o, 2));
        assert!(!is_one_player_per_monitor(&o, 1));

        o.players = 3;
        assert!(!is_one_player_per_monitor(&o, 2));
        assert!(is_one_player_per_monitor(&o, 3));

        o.players = 2;
        o.split_layout = "horizontal".into();
        assert!(!is_one_player_per_monitor(&o, 2));
    }
}
