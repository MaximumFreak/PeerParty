use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Rect, RichText, Sense, Stroke, vec2};

use super::chrome::take_panel_focus;
use super::players_rows::{draw_warn_card, peer_detail};
use super::{ShellAction, ShellSessionView, ShellUi};
use crate::embedded::SnackTone;
use peerparty_launcher_input::pad;
use peerparty_launcher_rt::store::Prefs;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
use peerparty_launcher_ui_kit::shell_chrome;
use peerparty_launcher_ui_kit::theme::{
    self, ACCENT, ACCENT_HI, BAD, GOOD, TEXT, TEXT2, TEXT3, WARN,
};
use peerparty_launcher_ui_kit::widgets;

impl<A: crate::embedded::EmbeddedApp> ShellUi<A> {
    pub(super) fn draw_players_panel(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        pad_style: pad::Style,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) -> Option<(Prefs, Prefs)> {
        // Resolve the active local copy for Command Centre actions (`Act as`).
        let copy_count = view.copies.len().max(view.players.len()).max(1);
        if !self.players_tab.active_copy_synced || self.players_tab.active_copy >= copy_count {
            self.players_tab.active_copy = view.focus_copy.min(copy_count - 1);
            self.players_tab.active_copy_synced = true;
        }
        if view
            .players
            .get(self.players_tab.active_copy)
            .is_some_and(|p| p.gone)
        {
            if let Some(live_p) = view.players.iter().find(|p| !p.gone) {
                self.players_tab.active_copy = live_p.index;
            }
        }
        let active_copy = self.players_tab.active_copy;
        let game = view.copy_state(active_copy);

        // 1. Header: title, live lobby / room / game subtitle, and Close Session.
        ui.push_id("players-header", |ui| {
            widgets::action_row(
                ui,
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if let Some(c) = &mut self.confirm_close {
                        c.btn_id = None;
                    }
                    let has_urgent =
                        self.gamebar_tip || view.firewall.is_some() || !view.invites.is_empty();
                    let no_live_players = !view.players.iter().any(|p| !p.gone);
                    ui.push_id("players-close-btn", |ui| {
                        if view.closing {
                            let fr =
                                shell_chrome::danger_button_resp(ui, t!("shell.force_close"), true);
                            if !has_urgent && no_live_players {
                                take_panel_focus(&fr, &mut self.focus_panel, true);
                            }
                            if fr.clicked() {
                                actions.push(ShellAction::CloseSession);
                            }
                        } else {
                            let confirming = self.confirm_close.is_some();
                            let lbl = if confirming {
                                t!("shell.confirm_close_all")
                            } else {
                                t!("shell.close_session")
                            };
                            let r = shell_chrome::danger_button_resp(ui, lbl, confirming);
                            if !has_urgent && no_live_players && !confirming {
                                take_panel_focus(&r, &mut self.focus_panel, true);
                            }
                            if let Some(c) = &mut self.confirm_close {
                                c.btn_id = Some(r.id);
                                if self.input.last_nav_was_pad && widgets::is_focused(&r) {
                                    widgets::paint_hold_confirm_overlay(
                                        ui,
                                        r.rect,
                                        7.0,
                                        self.close_hold.progress(Instant::now()),
                                        pad_style,
                                    );
                                }
                            }
                            if ui.is_enabled() && r.clicked() {
                                if self.confirm_close.is_some() {
                                    actions.push(ShellAction::CloseSession);
                                    self.confirm_close = None;
                                } else {
                                    self.confirm_close = Some(super::CloseConfirm {
                                        focus: widgets::nav_mode(),
                                        btn_id: None,
                                    });
                                }
                            }
                            if let Some(c) = &mut self.confirm_close {
                                let mut cancelled = false;
                                ui.push_id("players-close-cancel", |ui| {
                                    let cancel = shell_chrome::pill_button_resp(
                                        ui,
                                        t!("common.cancel"),
                                        false,
                                    );
                                    if std::mem::take(&mut c.focus) {
                                        cancel.request_focus();
                                    }
                                    if cancel.clicked() {
                                        cancelled = true;
                                    }
                                });
                                if cancelled {
                                    self.confirm_close = None;
                                }
                            }
                        }
                    });
                },
                |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new(t!("together.title"))
                                .font(theme::strong(18.0))
                                .color(TEXT),
                        );
                        let sub = if let Some(l) =
                            game.lobby.as_ref().filter(|l| l.kind != "photon.room")
                        {
                            let mut s = t!(
                                "overlay.in_lobby",
                                n = l.members.len(),
                                max = l.max.max(l.members.len() as u32)
                            );
                            if let Some(kind) = peerparty_launcher_overlay::lobby_kind(&l.kind) {
                                s.push_str(&format!(" · {kind}"));
                            }
                            s
                        } else if let Some(l) =
                            game.lobby.as_ref().filter(|l| l.kind == "photon.room")
                        {
                            if l.max > 0 {
                                t!(
                                    "overlay.in_room_max",
                                    code = l.id,
                                    n = l.members.len(),
                                    max = l.max
                                )
                            } else {
                                t!("overlay.in_room", code = l.id, n = l.members.len())
                            }
                        } else {
                            t!("shell.players_sub").to_string()
                        };
                        let sub_col = if game.lobby.is_some() { GOOD } else { TEXT3 };
                        ui.add(
                            egui::Label::new(
                                RichText::new(sub).font(theme::font(11.5)).color(sub_col),
                            )
                            .wrap(),
                        );
                    });
                },
            );
        });
        ui.add_space(10.0);

        // 2. Urgent alerts & notices (Game Bar tip, Firewall, Unreachable LAN, Version mismatch, Layers off, Blocked Undo).
        // Wrapped in one unconditional `push_id` so appearing/disappearing alerts never shift
        // parent auto-IDs for the sections below.
        ui.push_id("players-alerts", |ui| {
            if self.gamebar_tip {
                ui.push_id("players-gamebar-tip", |ui| {
                    let mut dismissed = false;
                    draw_warn_card(
                        ui,
                        Icon::Warning,
                        WARN,
                        t!("shell.gamebar_title"),
                        t!("shell.gamebar_body"),
                        |ui| {
                            let dr = shell_chrome::pill_button_resp(ui, t!("shell.dismiss"), false);
                            take_panel_focus(&dr, &mut self.focus_panel, true);
                            if dr.clicked() {
                                dismissed = true;
                            }
                        },
                    );
                    if dismissed {
                        self.gamebar_tip = false;
                    }
                });
                ui.add_space(8.0);
            }

            if let Some(fw) = &view.firewall {
                ui.push_id("players-firewall", |ui| {
                    let mut fix_choice = None;
                    draw_warn_card(ui, Icon::Shield, WARN, &fw.title, &fw.detail, |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if shell_chrome::pill_button(ui, t!("overlay.fix_public"), false) {
                            fix_choice = Some(true);
                        }
                        let fr = shell_chrome::pill_button_resp(ui, t!("common.fix"), true);
                        take_panel_focus(&fr, &mut self.focus_panel, true);
                        if fr.clicked() {
                            fix_choice = Some(false);
                        }
                    });
                    if let Some(public) = fix_choice {
                        actions.push(ShellAction::FixFirewall(public));
                        self.show_toast(t!("shell.firewall_fixing"), ACCENT_HI);
                    }
                });
                ui.add_space(8.0);
            }

            if let Some(n) = game.lan_unreachable.filter(|&n| n > 0) {
                ui.push_id("players-unreachable", |ui| {
                    draw_warn_card(
                        ui,
                        Icon::Warning,
                        WARN,
                        &t!("overlay.unreachable", n = n),
                        t!("overlay.unreachable_detail"),
                        |_| {},
                    );
                });
                ui.add_space(8.0);
            }

            if game.other_version > 0 {
                ui.push_id("players-version", |ui| {
                    draw_warn_card(
                        ui,
                        Icon::Warning,
                        WARN,
                        &peerparty_launcher_overlay::other_version_title(game),
                        &peerparty_launcher_overlay::other_version_detail(game),
                        |_| {},
                    );
                });
                ui.add_space(8.0);
            }

            for layer in &game.layers_off {
                ui.push_id(("players-layer-off", layer), |ui| {
                    let (title, detail) = peerparty_launcher_overlay::layer_off_text(layer);
                    draw_warn_card(ui, Icon::Warning, WARN, &title, &detail, |_| {});
                });
                ui.add_space(8.0);
            }

            if let Some((ci, id, name, at)) = self.players_tab.blocked_undo.clone() {
                if at.elapsed() < Duration::from_secs(30) {
                    ui.push_id("players-blocked-undo", |ui| {
                        let mut undo = false;
                        draw_warn_card(
                            ui,
                            Icon::Shield,
                            WARN,
                            &t!("overlay.blocked_now", name = name),
                            t!("overlay.blocked_now_detail"),
                            |ui| {
                                if shell_chrome::pill_button(ui, t!("overlay.undo"), true) {
                                    undo = true;
                                }
                            },
                        );
                        if undo {
                            actions.push(ShellAction::UnblockPeer {
                                copy_idx: ci,
                                peer_id: id,
                            });
                            self.players_tab.blocked_undo = None;
                            self.show_toast(t!("shell.peer_unblocked", name = name), GOOD);
                        }
                    });
                    ui.add_space(8.0);
                } else {
                    self.players_tab.blocked_undo = None;
                }
            }
        });

        // 3. Invites & Room Codes across ALL local copies (only shown when non-empty).
        let mut photon_rooms: Vec<(usize, &peerparty_launcher_overlay::LobbyInfo)> = Vec::new();
        if view.copies.is_empty() {
            if let Some(l) = game.lobby.as_ref().filter(|l| l.kind == "photon.room") {
                photon_rooms.push((active_copy, l));
            }
        } else {
            for (ci, cs) in view.copies.iter().enumerate() {
                if let Some(l) = cs.lobby.as_ref().filter(|l| l.kind == "photon.room")
                    && !photon_rooms.iter().any(|(_, existing)| existing.id == l.id)
                {
                    photon_rooms.push((ci, l));
                }
            }
        }
        let show_invite_block = !game.can_invite
            && match &game.invite_block {
                Some(peerparty_protocol::ipc::InviteBlock::HostFirst) => false,
                Some(_) => true,
                None => !game.invite_note.is_empty(),
            };
        ui.push_id("players-invites", |ui| {
            if !view.invites.is_empty() || !photon_rooms.is_empty() || show_invite_block {
                shell_chrome::section_card(
                    ui,
                    Some(t!("shell.invites_and_codes")),
                    Some(Icon::Bell),
                    |ui| {
                        for (ci, l) in &photon_rooms {
                            let members: Vec<String> = l
                                .members
                                .iter()
                                .map(|(_, n, owner)| {
                                    if *owner {
                                        t!("overlay.host_name", name = n)
                                    } else {
                                        n.clone()
                                    }
                                })
                                .collect();
                            let base_title = if l.max > 0 {
                                t!(
                                    "overlay.in_room_max",
                                    code = l.id,
                                    n = l.members.len(),
                                    max = l.max
                                )
                            } else {
                                t!("overlay.in_room", code = l.id, n = l.members.len())
                            };
                            let title = if view.total_players > 1 {
                                format!("P{} · {base_title}", ci + 1)
                            } else {
                                base_title
                            };
                            let mut copy_code = None;
                            let row_out = egui::Frame::new()
                                .fill(ACCENT.gamma_multiply(0.12))
                                .stroke(Stroke::new(1.0, ACCENT.gamma_multiply(0.45)))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(egui::Margin::symmetric(10, 7))
                                .show(ui, |ui| {
                                    widgets::action_row(
                                        ui,
                                        |ui| {
                                            let cr = shell_chrome::pill_button_resp(
                                                ui,
                                                t!("overlay.copy_code"),
                                                true,
                                            );
                                            take_panel_focus(&cr, &mut self.focus_panel, true);
                                            if cr.clicked() {
                                                copy_code = Some(l.id.clone());
                                            }
                                        },
                                        |ui| {
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 1.0;
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(title)
                                                            .font(theme::strong(12.5))
                                                            .color(TEXT),
                                                    )
                                                    .truncate(),
                                                );
                                                if !members.is_empty() {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(members.join(", "))
                                                                .font(theme::font(11.0))
                                                                .color(TEXT2),
                                                        )
                                                        .wrap(),
                                                    );
                                                }
                                            });
                                        },
                                    );
                                });
                            let rr = row_out.response.rect;
                            let top_hi = Rect::from_min_size(
                                rr.min + vec2(8.0, 1.0),
                                vec2((rr.width() - 16.0).max(0.0), 1.0),
                            );
                            ui.painter()
                                .rect_filled(top_hi, 0.5, Color32::from_white_alpha(20));
                            if let Some(code) = copy_code {
                                ui.ctx().copy_text(code.clone());
                                self.show_toast(t!("shell.room_copied", code = code), GOOD);
                            }
                            ui.add_space(4.0);
                        }

                        for inv in &view.invites {
                            let is_code = !inv.code.is_empty();
                            let sender_name = if inv.name.is_empty() {
                                inv.from.as_str()
                            } else {
                                inv.name.as_str()
                            };
                            let base_title = if is_code {
                                t!("overlay.code_from", name = sender_name, code = inv.code)
                            } else {
                                peerparty_launcher_overlay::invite_text(sender_name, &inv.kind)
                            };
                            let title = if view.total_players > 1 {
                                format!("{base_title} → P{}", inv.copy_idx + 1)
                            } else {
                                base_title
                            };
                            let target_game = view.copy_state(inv.copy_idx);
                            let detail = if is_code {
                                t!("overlay.code_answer").to_string()
                            } else {
                                target_game
                                    .peers
                                    .iter()
                                    .find(|p| !inv.from.is_empty() && p.id == inv.from)
                                    .map_or_else(
                                        || t!("overlay.invite_answer").to_string(),
                                        |p| peer_detail(target_game, p, true),
                                    )
                            };
                            let row_out = egui::Frame::new()
                                .fill(GOOD.gamma_multiply(0.11))
                                .stroke(Stroke::new(1.0, GOOD.gamma_multiply(0.42)))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(egui::Margin::symmetric(10, 7))
                                .show(ui, |ui| {
                                    widgets::action_row(
                                        ui,
                                        |ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            if shell_chrome::pill_button(
                                                ui,
                                                if is_code {
                                                    t!("overlay.dismiss")
                                                } else {
                                                    t!("shell.decline")
                                                },
                                                false,
                                            ) {
                                                actions.push(ShellAction::DeclineInvite(
                                                    inv.copy_idx,
                                                    inv.seq,
                                                ));
                                            }
                                            let ar = shell_chrome::pill_button_resp(
                                                ui,
                                                if is_code {
                                                    t!("overlay.type_code")
                                                } else {
                                                    t!("shell.accept")
                                                },
                                                true,
                                            );
                                            take_panel_focus(&ar, &mut self.focus_panel, true);
                                            if ar.clicked() {
                                                actions.push(ShellAction::AcceptInvite(
                                                    inv.copy_idx,
                                                    inv.seq,
                                                ));
                                                if is_code || view.total_players <= 1 {
                                                    *ask_close_shell = true;
                                                } else {
                                                    self.show_toast(
                                                        t!(
                                                            "shell.invite_accepted",
                                                            n = inv.copy_idx + 1
                                                        ),
                                                        GOOD,
                                                    );
                                                }
                                            }
                                        },
                                        |ui| {
                                            let (bar, _) = ui.allocate_exact_size(
                                                vec2(3.0, 22.0),
                                                Sense::hover(),
                                            );
                                            ui.painter().rect_filled(bar, 1.5, GOOD);
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 1.0;
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(title)
                                                            .font(theme::strong(12.5))
                                                            .color(TEXT),
                                                    )
                                                    .truncate(),
                                                );
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(detail)
                                                            .font(theme::font(10.5))
                                                            .color(TEXT2),
                                                    )
                                                    .truncate(),
                                                );
                                            });
                                        },
                                    );
                                });
                            let rr = row_out.response.rect;
                            let top_hi = Rect::from_min_size(
                                rr.min + vec2(8.0, 1.0),
                                vec2((rr.width() - 16.0).max(0.0), 1.0),
                            );
                            ui.painter()
                                .rect_filled(top_hi, 0.5, Color32::from_white_alpha(20));
                            ui.add_space(4.0);
                        }

                        if show_invite_block {
                            widgets::note(ui, Icon::Info, TEXT3, &game.why_no_invite());
                        }
                    },
                );
                ui.add_space(8.0);
            }
        });

        // Partition `active_game.peers` cleanly into our 4 buckets, matching local copies
        // onto our split-screen `view.players` rows so no local player ever appears twice.
        let (player_peers, extra_local_players) =
            partition_local_peers(game, &view.players, &view.copies, active_copy);
        let local_servers: Vec<&peerparty_launcher_overlay::Peer> = game
            .peers
            .iter()
            .filter(|p| p.server && (p.this_pc || p.via.is_empty() || p.via == "lan"))
            .collect();
        let online_players: Vec<&peerparty_launcher_overlay::Peer> = game
            .peers
            .iter()
            .filter(|p| !p.this_pc && !p.server && (p.via == "room" || p.public()))
            .collect();
        let online_servers: Vec<&peerparty_launcher_overlay::Peer> = game
            .peers
            .iter()
            .filter(|p| p.server && !p.this_pc && (p.via == "room" || p.public()))
            .collect();

        // 4a. Local Players (Command Centre: unified P1..PN + any extra this-PC / LAN players; hidden if empty).
        if !view.players.is_empty() || !extra_local_players.is_empty() {
            shell_chrome::section_card(
                ui,
                Some(t!("shell.local_players")),
                Some(Icon::People),
                |ui| {
                    let live_local_count = view.players.iter().filter(|p| !p.gone).count();
                    #[cfg(unix)]
                    let show_screen_audio = view.monitor_count >= 2;
                    #[cfg(not(unix))]
                    let show_screen_audio = false;
                    if live_local_count > 1 || show_screen_audio {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                            if live_local_count > 1 {
                                ui.label(
                                    RichText::new(t!("shell.control_as"))
                                        .font(theme::strong(11.0))
                                        .color(TEXT3),
                                );
                                for p in view.players.iter().filter(|p| !p.gone) {
                                    let is_active = p.index == active_copy;
                                    let lbl = format!("P{} {}", p.index + 1, p.name);
                                    if shell_chrome::pill_button(ui, &lbl, is_active) && !is_active
                                    {
                                        self.players_tab.active_copy = p.index;
                                        self.players_tab.expanded_peer = None;
                                        self.players_tab.block_armed = None;
                                        self.cache.dirty = true;
                                    }
                                }
                            }
                            #[cfg(unix)]
                            if show_screen_audio {
                                let lbl = if view.audio_per_display {
                                    t!("shell.screen_audio_on")
                                } else {
                                    t!("shell.screen_audio_off")
                                };
                                if shell_chrome::pill_button(ui, lbl, view.audio_per_display) {
                                    actions.push(ShellAction::SetAudioPerDisplay(
                                        !view.audio_per_display,
                                    ));
                                }
                            }
                        });
                        ui.add_space(6.0);
                    }

                    for (pl, matched_peer) in view.players.iter().zip(player_peers.iter()) {
                        ui.push_id(("local-player", pl.index), |ui| {
                            self.draw_local_player_row(
                                ui,
                                view,
                                active_copy,
                                game,
                                pl,
                                *matched_peer,
                                actions,
                                ask_close_shell,
                            );
                        });
                    }

                    if !extra_local_players.is_empty() {
                        if !view.players.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(t!("overlay.net_home").to_uppercase())
                                    .font(theme::strong(10.5))
                                    .color(TEXT3),
                            );
                            ui.add_space(3.0);
                        }
                        for peer in &extra_local_players {
                            ui.push_id(("local-peer", &peer.id), |ui| {
                                self.draw_peer_row(
                                    ui,
                                    active_copy,
                                    view.total_players,
                                    game,
                                    peer,
                                    actions,
                                    ask_close_shell,
                                );
                            });
                        }
                    }
                },
            );
            ui.add_space(8.0);
        }

        // 4b. Local Servers (only shown if non-empty).
        if !local_servers.is_empty() {
            shell_chrome::section_card(
                ui,
                Some(t!("shell.local_servers")),
                Some(Icon::Home),
                |ui| {
                    for peer in &local_servers {
                        ui.push_id(("local-srv", &peer.id), |ui| {
                            self.draw_peer_row(
                                ui,
                                active_copy,
                                view.total_players,
                                game,
                                peer,
                                actions,
                                ask_close_shell,
                            );
                        });
                    }
                },
            );
            ui.add_space(8.0);
        }

        // 4c. Online Players (only shown if non-empty).
        if !online_players.is_empty() {
            shell_chrome::section_card(
                ui,
                Some(t!("shell.online_players")),
                Some(Icon::Globe),
                |ui| {
                    for peer in &online_players {
                        ui.push_id(("online-peer", &peer.id), |ui| {
                            self.draw_peer_row(
                                ui,
                                active_copy,
                                view.total_players,
                                game,
                                peer,
                                actions,
                                ask_close_shell,
                            );
                        });
                    }
                },
            );
            ui.add_space(8.0);
        }

        // 4d. Online Servers (only shown if non-empty).
        if !online_servers.is_empty() {
            shell_chrome::section_card(
                ui,
                Some(t!("shell.online_servers")),
                Some(Icon::Globe),
                |ui| {
                    for peer in &online_servers {
                        ui.push_id(("online-srv", &peer.id), |ui| {
                            self.draw_peer_row(
                                ui,
                                active_copy,
                                view.total_players,
                                game,
                                peer,
                                actions,
                                ask_close_shell,
                            );
                        });
                    }
                },
            );
            ui.add_space(8.0);
        }

        // 5. Room Codes, Public Sessions, Invites & Voice, Internet Play, and Player Names (full `together.rs` cards).
        let reveal_a = self.launch_reveal_alpha();
        let updated_prefs = ui
            .push_id("players-together-sections", |ui| {
                if reveal_a < 0.999 {
                    ui.multiply_opacity(reveal_a);
                }
                ui.add_space(14.0);
                ui.label(
                    RichText::new(t!("shell.room_and_settings").to_uppercase())
                        .font(theme::strong(11.0))
                        .color(TEXT3),
                );
                ui.add_space(6.0);
                self.ensure_app().draw_together_embedded_sections(ui)
            })
            .inner;
        if let Some((msg, tone)) = self.app.as_deref_mut().and_then(A::take_embedded_snack) {
            let (col, icon) = match tone {
                SnackTone::Ok => (GOOD, Icon::Check),
                SnackTone::Error => (BAD, Icon::Warning),
                SnackTone::PadConnected => (GOOD, Icon::Gamepad),
                SnackTone::PadDisconnected => (WARN, Icon::Gamepad),
            };
            self.show_toast_with_icon(msg, col, icon);
        }
        ui.add_space(12.0);
        updated_prefs
    }
}

/// Matches `game.peers` onto local split-screen `players` rows (by exact `me_id` even when
/// isolated Proton prefixes report `this_pc: false`, or by `this_pc` + IP/name fallback),
/// returning `(matched_per_player, remaining_network_players)` with zero duplicates.
pub(super) fn partition_local_peers<'a>(
    game: &'a peerparty_launcher_overlay::GameState,
    players: &[super::ShellPlayerRow],
    copies: &[peerparty_launcher_overlay::GameState],
    active_copy: usize,
) -> (
    Vec<Option<&'a peerparty_launcher_overlay::Peer>>,
    Vec<&'a peerparty_launcher_overlay::Peer>,
) {
    let mut matched_peer_ids: Vec<String> = Vec::new();
    let mut player_peers: Vec<Option<&'a peerparty_launcher_overlay::Peer>> =
        Vec::with_capacity(players.len());
    for pl in players {
        if pl.index == active_copy {
            player_peers.push(None);
            continue;
        }
        let cs = copies.get(pl.index);
        let found = game.peers.iter().find(|p| {
            !p.server
                && !matched_peer_ids.contains(&p.id)
                && (cs.is_some_and(|c| !c.me_id.is_empty() && p.id == c.me_id)
                    || (p.this_pc
                        && (cs.is_some_and(|c| !c.me_ip.is_empty() && p.ip == c.me_ip)
                            || cs.is_some_and(|c| !c.me.is_empty() && p.name == c.me)
                            || p.name == pl.name)))
        });
        if let Some(p) = found {
            matched_peer_ids.push(p.id.clone());
        }
        player_peers.push(found);
    }
    let extra_local_players: Vec<&'a peerparty_launcher_overlay::Peer> = game
        .peers
        .iter()
        .filter(|p| {
            !p.server
                && !matched_peer_ids.contains(&p.id)
                && (p.this_pc || p.via.is_empty() || p.via == "lan")
        })
        .collect();
    (player_peers, extra_local_players)
}
