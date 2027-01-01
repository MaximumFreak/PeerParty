use std::borrow::Cow;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, CornerRadius, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2,
};

use super::players_types::{LocalPlayerRowArgs, LocalRowCtx, PeerRowArgs};
use super::state::take_panel_focus;
use super::{PaneVisualState, ShellAction, ShellUi, TOAST_SHOW_SECS};
use peerparty_rt::t;
use peerparty_ui_kit::theme::{
    self, ACCENT, ACCENT_HI, BG, CARD, CARD_HI, GOOD, R_MD, SURFACE, TEXT, TEXT2, TEXT3, WARN,
};
use peerparty_ui_kit::widgets;
use peerparty_ui_kit::{icons::Icon, shell_chrome};

pub(super) fn photon_room_label(l: &peerparty_rt::game_state::LobbyInfo) -> String {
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
}

impl ShellUi {
    pub(super) fn draw_local_player_row(
        &mut self,
        ui: &mut egui::Ui,
        args: LocalPlayerRowArgs<'_>,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        let LocalPlayerRowArgs {
            view,
            active_copy,
            active_game,
            pl,
            matched_peer,
        } = args;
        let col = crate::input_widgets::player_color(pl.index);
        let is_active = pl.index == active_copy;
        let is_starting = matches!(
            pl.visual_state,
            PaneVisualState::Starting | PaneVisualState::Waiting
        );
        let copy_state = view.copy_state(pl.index);
        let expanded = matched_peer
            .is_some_and(|p| self.players_tab.expanded_peer.as_deref() == Some(p.id.as_str()));
        let has_own_ip = !copy_state.me_ip.is_empty();
        let local_ip = if has_own_ip {
            Some(Cow::Borrowed(copy_state.me_ip.as_str()))
        } else {
            matched_peer
                .and_then(|p| peer_connect_ip(active_game, p))
                .map(Cow::Owned)
        };
        let internet_ip = (copy_state.internet_on
            && !copy_state.me_stand_in.is_empty()
            && Some(copy_state.me_stand_in.as_str()) != local_ip.as_deref())
        .then_some(copy_state.me_stand_in.as_str());

        let row = LocalRowCtx {
            view,
            active_copy,
            active_game,
            pl,
            col,
            is_active,
            is_starting,
            matched_peer,
            expanded,
            has_own_ip,
            local_ip,
            internet_ip,
        };

        let fill = if pl.zoomed {
            ACCENT.gamma_multiply(0.14)
        } else if is_active && view.session.total_players > 1 {
            col.gamma_multiply(0.08)
        } else {
            CARD_HI.gamma_multiply(0.58)
        };
        let stroke_col = if pl.zoomed {
            ACCENT.gamma_multiply(0.65)
        } else if expanded {
            ACCENT.gamma_multiply(0.55)
        } else if is_active && view.session.total_players > 1 {
            col.gamma_multiply(0.42)
        } else {
            theme::line()
        };

        let row_out = egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(1.0, stroke_col))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 7))
            .show(ui, |ui| {
                widgets::action_row(
                    ui,
                    |ui| self.draw_local_player_header_pills(ui, &row, actions),
                    |ui| Self::draw_local_player_identity(ui, &row),
                );
                if !pl.gone && !is_starting {
                    self.draw_local_player_quick_actions(ui, &row, actions, ask_close_shell);
                }
                if expanded && let Some(peer) = matched_peer {
                    self.draw_local_player_expanded(ui, &row, peer, actions);
                }
            });
        let rr = row_out.response.rect;
        peerparty_ui_kit::fx::paint_top_hairline(
            ui.painter(),
            rr,
            8.0,
            if pl.zoomed { 26 } else { 14 },
        );
        ui.add_space(4.0);
    }

    fn draw_local_player_header_pills(
        &mut self,
        ui: &mut egui::Ui,
        row: &LocalRowCtx<'_>,
        actions: &mut Vec<ShellAction>,
    ) {
        ui.spacing_mut().item_spacing.x = 5.0;
        if row.pl.gone {
            return;
        }
        let zr = shell_chrome::pill_button_resp(
            ui,
            if row.pl.zoomed {
                t!("shell.unzoom")
            } else {
                t!("shell.zoom")
            },
            row.pl.zoomed,
        );
        take_panel_focus(&zr, &mut self.focus_panel, true);
        if zr.clicked() {
            actions.push(ShellAction::ToggleZoom(row.pl.index));
        }
        if shell_chrome::pill_button(
            ui,
            if row.pl.muted {
                t!("studio.muted")
            } else {
                t!("studio.sound")
            },
            row.pl.muted,
        ) {
            actions.push(ShellAction::ToggleMute(row.pl.index));
        }
        #[cfg(unix)]
        if row.view.chrome.monitor_count >= 2 || row.view.chrome.audio_sinks.len() > 1 {
            let explicit_label = row
                .view
                .chrome
                .player_audio_labels
                .get(row.pl.index)
                .filter(|s| !s.is_empty())
                .map(String::as_str);
            let out_lbl = explicit_label.unwrap_or_else(|| t!("common.default"));
            let active_route = explicit_label.is_some();
            if shell_chrome::pill_button(
                ui,
                &t!("shell.audio_output_pill", device = out_lbl),
                active_route,
            ) {
                actions.push(ShellAction::CyclePlayerAudioSink(row.pl.index));
            }
        }
        if let Some(peer) = row.matched_peer
            && shell_chrome::pill_button(
                ui,
                if row.expanded {
                    "▴"
                } else {
                    t!("overlay.details")
                },
                row.expanded,
            )
        {
            self.players_tab.expanded_peer = if row.expanded {
                None
            } else {
                Some(peer.id.clone())
            };
        }
    }

    fn draw_local_player_identity(ui: &mut egui::Ui, row: &LocalRowCtx<'_>) {
        let copy_state = row.view.copy_state(row.pl.index);
        let copy_photon = copy_state
            .lobby
            .as_ref()
            .filter(|l| l.kind == "photon.room");
        let (bar, _) = ui.allocate_exact_size(vec2(3.5, 22.0), Sense::hover());
        ui.painter().rect_filled(bar, 2.0, row.col);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(
                    RichText::new(format!("P{}", row.pl.index + 1))
                        .font(theme::strong(12.5))
                        .color(row.col),
                );
                let name: Cow<'_, str> = if row.pl.gone {
                    Cow::Owned(t!("shell.player_closed", name = row.pl.name))
                } else {
                    Cow::Borrowed(row.pl.name.as_str())
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(name)
                            .font(theme::strong(12.5))
                            .color(if row.pl.gone { TEXT3 } else { TEXT }),
                    )
                    .truncate(),
                );
            });
            if row.pl.gone {
                ui.add(
                    egui::Label::new(
                        RichText::new(t!("shell.closed"))
                            .font(theme::font(10.5))
                            .color(TEXT3),
                    )
                    .truncate(),
                );
            } else if row.is_starting {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    widgets::spinner(ui, 10.5, row.col);
                    ui.add(
                        egui::Label::new(
                            RichText::new(t!("studio.starting"))
                                .font(theme::font(10.5))
                                .color(ACCENT_HI),
                        )
                        .truncate(),
                    );
                });
            } else {
                let sub = if let Some(l) = copy_photon {
                    photon_room_label(l)
                } else if let Some(l) = copy_state
                    .lobby
                    .as_ref()
                    .filter(|l| l.kind != "photon.room")
                {
                    let mut s = t!(
                        "overlay.in_lobby",
                        n = l.members.len(),
                        max = l.max.max(l.members.len() as u32)
                    );
                    if let Some(kind) = peerparty_rt::game_state::lobby_kind(&l.kind) {
                        s.push_str(" · ");
                        s.push_str(kind);
                    }
                    s
                } else if let Some(peer) = row.matched_peer {
                    peer_detail(row.active_game, peer, false)
                } else {
                    String::new()
                };
                if !sub.is_empty() {
                    let sub_col = if copy_state.lobby.is_some()
                        || row.matched_peer.is_some_and(|p| p.with_me)
                    {
                        GOOD
                    } else {
                        TEXT3
                    };
                    ui.add(
                        egui::Label::new(RichText::new(sub).font(theme::font(10.5)).color(sub_col))
                            .truncate(),
                    );
                }
            }
        });
    }

    fn draw_local_player_quick_actions(
        &mut self,
        ui: &mut egui::Ui,
        row: &LocalRowCtx<'_>,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        let copy_state = row.view.copy_state(row.pl.index);
        let copy_in_real_lobby = copy_state
            .lobby
            .as_ref()
            .is_some_and(|l| l.kind != "photon.room");
        let copy_photon = copy_state
            .lobby
            .as_ref()
            .filter(|l| l.kind == "photon.room");
        let has_ip = row.local_ip.is_some() || row.internet_ip.is_some();
        let can_copy_photon = copy_photon.is_some();
        let can_type_code = copy_state.codes && !copy_in_real_lobby;
        let can_invite_all = copy_state.can_invite;
        let can_peer_actions = !row.is_active
            && row.matched_peer.is_some_and(|p| {
                if p.with_me {
                    row.active_game.voice.in_use
                } else {
                    !row.active_game.official_servers
                }
            });
        if !(has_ip || can_copy_photon || can_type_code || can_invite_all || can_peer_actions) {
            return;
        }
        ui.add_space(5.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
            let local_tip = if row.has_own_ip {
                t!("overlay.your_ip_detail")
            } else {
                t!("overlay.peer_ip_detail")
            };
            if let Some(ip) = row.local_ip.as_deref()
                && ip_copy_pill(ui, Icon::Link, ip, local_tip, Some(row.col))
            {
                ui.ctx().copy_text(ip.to_string());
                self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
            }
            if let Some(ip) = row.internet_ip
                && ip_copy_pill(
                    ui,
                    Icon::Globe,
                    ip,
                    t!("overlay.your_internet_ip_detail"),
                    Some(ACCENT_HI),
                )
            {
                ui.ctx().copy_text(ip.to_string());
                self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
            }
            if let Some(peer) = row.matched_peer
                && !row.is_active
            {
                if peer.with_me {
                    if row.active_game.voice.in_use
                        && shell_chrome::pill_button(
                            ui,
                            if peer.muted {
                                t!("overlay.unmute")
                            } else {
                                t!("overlay.mute")
                            },
                            peer.muted,
                        )
                    {
                        actions.push(ShellAction::TogglePeerMute {
                            copy_idx: row.active_copy,
                            peer_id: peer.id.clone(),
                            on: !peer.muted,
                        });
                    }
                } else if !row.active_game.official_servers {
                    if shell_chrome::pill_button(ui, t!("shell.join"), true) {
                        actions.push(ShellAction::JoinPeer {
                            copy_idx: row.active_copy,
                            peer_id: peer.id.clone(),
                        });
                        if row.view.session.total_players <= 1 {
                            *ask_close_shell = true;
                        }
                    }
                    if row.active_game.can_invite
                        && shell_chrome::pill_button(ui, t!("shell.invite"), false)
                    {
                        actions.push(ShellAction::InvitePeer {
                            from_copy: row.active_copy,
                            peer_id: peer.id.clone(),
                        });
                        self.show_toast(t!("shell.toast_invited", name = peer.name), GOOD);
                    }
                }
            }
            if can_invite_all && shell_chrome::pill_button(ui, t!("shell.invite_all_short"), false)
            {
                actions.push(ShellAction::InviteAll(row.pl.index));
                self.show_toast(t!("shell.invite_all_sent"), GOOD);
            }
            if let Some(l) = copy_photon
                && shell_chrome::pill_button(ui, &format!("{} {}", t!("common.copy"), l.id), true)
            {
                ui.ctx().copy_text(l.id.clone());
                self.show_toast(t!("shell.room_copied", code = l.id), GOOD);
            }
            if can_type_code && shell_chrome::pill_button(ui, t!("shell.type_code_short"), false) {
                actions.push(ShellAction::PasteCode(row.pl.index));
                *ask_close_shell = true;
            }
        });
    }

    fn draw_local_player_expanded(
        &mut self,
        ui: &mut egui::Ui,
        row: &LocalRowCtx<'_>,
        peer: &peerparty_rt::game_state::Peer,
        actions: &mut Vec<ShellAction>,
    ) {
        let extra_ip = peer_connect_ip(row.active_game, peer).filter(|ip| {
            Some(ip.as_str()) != row.local_ip.as_deref() && Some(ip.as_str()) != row.internet_ip
        });
        ui.add_space(6.0);
        widgets::divider(ui);
        ui.add_space(4.0);
        let conn = peer.connection();
        ui.add(
            egui::Label::new(
                RichText::new(format!("{}: {conn}", t!("overlay.connection")))
                    .font(theme::font(11.0))
                    .color(TEXT2),
            )
            .wrap(),
        );
        if extra_ip.is_some() || row.active_game.voice.in_use {
            ui.add_space(5.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                if let Some(ip) = &extra_ip
                    && ip_copy_pill(
                        ui,
                        Icon::Link,
                        ip,
                        t!("overlay.peer_ip_detail"),
                        Some(row.col),
                    )
                {
                    ui.ctx().copy_text(ip.to_string());
                    self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
                }
                if row.active_game.voice.in_use {
                    let lbl = if peer.muted {
                        t!("overlay.unmute")
                    } else {
                        t!("overlay.mute_them")
                    };
                    if shell_chrome::pill_button(ui, lbl, peer.muted) {
                        actions.push(ShellAction::TogglePeerMute {
                            copy_idx: row.active_copy,
                            peer_id: peer.id.clone(),
                            on: !peer.muted,
                        });
                    }
                }
            });
        }
    }

    pub(super) fn draw_peer_row(
        &mut self,
        ui: &mut egui::Ui,
        args: PeerRowArgs<'_>,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        let PeerRowArgs {
            active_copy,
            total_players,
            game,
            peer,
        } = args;
        let expanded = self.players_tab.expanded_peer.as_deref() == Some(peer.id.as_str());
        let connect_ip = peer_connect_ip(game, peer);
        let detail = peer_detail(game, peer, false);
        let icon = if peer.server {
            Icon::Globe
        } else if peer.this_pc {
            Icon::Gamepad
        } else if peer.public() {
            Icon::Globe
        } else if peer.via == "room" {
            Icon::People
        } else {
            Icon::Home
        };
        let accent = if peer.with_me {
            GOOD
        } else if peer.public() {
            theme::VIOLET
        } else if peer.server {
            ACCENT_HI
        } else {
            TEXT2
        };

        let row_out = egui::Frame::new()
            .fill(if peer.with_me {
                GOOD.gamma_multiply(0.08)
            } else {
                CARD_HI.gamma_multiply(0.55)
            })
            .stroke(Stroke::new(
                1.0,
                if expanded {
                    ACCENT.gamma_multiply(0.6)
                } else if peer.with_me {
                    GOOD.gamma_multiply(0.35)
                } else {
                    theme::line()
                },
            ))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 7))
            .show(ui, |ui| {
                widgets::action_row(
                    ui,
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        if shell_chrome::pill_button(
                            ui,
                            if expanded {
                                "▴"
                            } else {
                                t!("overlay.details")
                            },
                            expanded,
                        ) {
                            self.players_tab.expanded_peer = if expanded {
                                None
                            } else {
                                Some(peer.id.clone())
                            };
                        }
                        if peer.server {
                            if !game.official_servers
                                && shell_chrome::pill_button(ui, t!("overlay.join"), true)
                            {
                                actions.push(ShellAction::JoinPeer {
                                    copy_idx: active_copy,
                                    peer_id: peer.id.clone(),
                                });
                                if total_players <= 1 {
                                    *ask_close_shell = true;
                                }
                            }
                        } else if peer.with_me {
                            if game.voice.in_use
                                && shell_chrome::pill_button(
                                    ui,
                                    if peer.muted {
                                        t!("overlay.unmute")
                                    } else {
                                        t!("overlay.mute")
                                    },
                                    peer.muted,
                                )
                            {
                                actions.push(ShellAction::TogglePeerMute {
                                    copy_idx: active_copy,
                                    peer_id: peer.id.clone(),
                                    on: !peer.muted,
                                });
                            }
                        } else if !game.official_servers {
                            if game.can_invite
                                && shell_chrome::pill_button(ui, t!("shell.invite"), false)
                            {
                                actions.push(ShellAction::InvitePeer {
                                    from_copy: active_copy,
                                    peer_id: peer.id.clone(),
                                });
                                self.show_toast(t!("shell.toast_invited", name = peer.name), GOOD);
                            }
                            if shell_chrome::pill_button(ui, t!("shell.join"), true) {
                                actions.push(ShellAction::JoinPeer {
                                    copy_idx: active_copy,
                                    peer_id: peer.id.clone(),
                                });
                                if total_players <= 1 {
                                    *ask_close_shell = true;
                                }
                            }
                        }
                    },
                    |ui| {
                        let (ir, _) = ui.allocate_exact_size(vec2(16.0, 22.0), Sense::hover());
                        icon.paint(ui.painter(), ir.center(), 13.5, accent);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&peer.name)
                                        .font(theme::strong(12.5))
                                        .color(TEXT),
                                )
                                .truncate(),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(detail)
                                        .font(theme::font(10.5))
                                        .color(if peer.with_me { GOOD } else { TEXT3 }),
                                )
                                .truncate(),
                            );
                        });
                    },
                );

                if let Some(ip) = &connect_ip {
                    let addr = peer.connect_addr(ip);
                    let tip = peer_ip_tooltip(peer);
                    ui.add_space(5.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                        let is_online = peer.public() || peer.via == "room";
                        let ip_icon = if is_online { Icon::Globe } else { Icon::Link };
                        if ip_copy_pill(ui, ip_icon, &addr, &tip, is_online.then_some(ACCENT_HI)) {
                            ui.ctx().copy_text(addr.clone());
                            self.show_toast(t!("overlay.copied_ip", ip = addr), GOOD);
                        }
                    });
                }

                if expanded {
                    ui.add_space(6.0);
                    widgets::divider(ui);
                    ui.add_space(4.0);
                    let mut conn = peer.connection();
                    if let Some(ping) = ping_of(game, peer) {
                        conn.push_str(" · ");
                        conn.push_str(&ping);
                    }
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{}: {conn}", t!("overlay.connection")))
                                .font(theme::font(11.0))
                                .color(TEXT2),
                        )
                        .wrap(),
                    );
                    let has_voice = game.voice.in_use && !peer.server;
                    if has_voice || peer.public() {
                        ui.add_space(5.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                            if has_voice {
                                let lbl = if peer.muted {
                                    t!("overlay.unmute")
                                } else {
                                    t!("overlay.mute_them")
                                };
                                if shell_chrome::pill_button(ui, lbl, peer.muted) {
                                    actions.push(ShellAction::TogglePeerMute {
                                        copy_idx: active_copy,
                                        peer_id: peer.id.clone(),
                                        on: !peer.muted,
                                    });
                                }
                            }
                            if peer.public() {
                                let armed = self.players_tab.block_armed.as_ref().is_some_and(
                                    |(id, at)| {
                                        id == &peer.id && at.elapsed() < Duration::from_secs(5)
                                    },
                                );
                                let lbl = if armed {
                                    t!("overlay.block_again")
                                } else {
                                    t!("overlay.block_button")
                                };
                                if shell_chrome::danger_button(ui, lbl, armed) {
                                    if armed {
                                        actions.push(ShellAction::BlockPeer {
                                            copy_idx: active_copy,
                                            peer_id: peer.id.clone(),
                                        });
                                        self.players_tab.block_armed = None;
                                        self.players_tab.expanded_peer = None;
                                        self.players_tab.blocked_undo = Some((
                                            active_copy,
                                            peer.id.clone(),
                                            peer.name.clone(),
                                            Instant::now(),
                                        ));
                                        self.show_toast(
                                            t!("shell.peer_blocked", name = peer.name),
                                            WARN,
                                        );
                                    } else {
                                        self.players_tab.block_armed =
                                            Some((peer.id.clone(), Instant::now()));
                                    }
                                }
                            }
                        });
                    }
                }
            });
        let rr = row_out.response.rect;
        peerparty_ui_kit::fx::paint_top_hairline(ui.painter(), rr, 8.0, 14);
        ui.add_space(4.0);
    }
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

fn internet_peer<'a>(
    game: &'a peerparty_rt::game_state::GameState,
    p: &peerparty_rt::game_state::Peer,
) -> Option<&'a (String, Option<u64>, u64, String, bool)> {
    if !(p.public() || p.via == "room") {
        return None;
    }
    game.internet
        .iter()
        .filter(|n| n.mode == p.via)
        .flat_map(|n| &n.peers)
        .find(|x| x.0 == p.name)
}

fn ping_of(
    game: &peerparty_rt::game_state::GameState,
    p: &peerparty_rt::game_state::Peer,
) -> Option<String> {
    let (_, rtt, _, _, v6) = internet_peer(game, p)?;
    let ping = t!("overlay.d_ping", ms = (*rtt)?);
    Some(if *v6 {
        t!("overlay.d_ipv6", ping = ping)
    } else {
        ping
    })
}

fn ip_to_type(
    game: &peerparty_rt::game_state::GameState,
    p: &peerparty_rt::game_state::Peer,
) -> Option<String> {
    let (.., address, _) = internet_peer(game, p)?;
    (!address.is_empty() && address != "hidden").then(|| address.clone())
}

fn peer_connect_ip(
    game: &peerparty_rt::game_state::GameState,
    p: &peerparty_rt::game_state::Peer,
) -> Option<String> {
    p.shown_ip().or_else(|| ip_to_type(game, p))
}

fn peer_ip_tooltip(peer: &peerparty_rt::game_state::Peer) -> String {
    let base = t!("overlay.peer_ip_detail");
    match peer.ports_summary().filter(|_| peer.ports.len() > 1) {
        Some(summary) => format!("{base}\n{}", t!("overlay.open_ports", ports = summary)),
        None => base.to_string(),
    }
}

/// Segmented pill displaying a player's IP (or `IP:port`) in monospace alongside a
/// tactile `Copy IP` action cap, matching `pill_button` height (26px) and radius (7px).
pub(super) fn ip_copy_pill(
    ui: &mut egui::Ui,
    icon: Icon,
    ip: &str,
    tooltip: &str,
    tint: Option<Color32>,
) -> bool {
    let p = ui.painter();
    let lay = |s: &str, f| p.layout_no_wrap(s.into(), f, Color32::PLACEHOLDER);
    let ip_gal = lay(ip, egui::FontId::monospace(11.5));
    let (copy_lbl, copied_lbl) = (t!("overlay.copy_ip"), t!("overlay.copied"));
    let ppp = ui.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let cap_id = egui::Id::unique("ip-copy-cap-w");
    let c = ui.ctx();
    let cap_text_w = match c.data(|d| d.get_temp::<(u32, &'static str, f32)>(cap_id)) {
        Some((b, l, w)) if b == ppp && l == lang => w,
        _ => {
            let f = theme::strong(11.5);
            let a = lay(copy_lbl, f.clone()).size().x;
            let w = a.max(lay(copied_lbl, f).size().x);
            c.data_mut(|d| d.insert_temp(cap_id, (ppp, lang, w)));
            w
        }
    };

    let icon_sz = 11.5;
    let left_w = 8.0 + icon_sz + 5.0 + ip_gal.size().x + 9.0;
    let total_w = left_w + 1.0 + 8.0 + icon_sz + 5.0 + cap_text_w + 9.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 26.0), Sense::click());
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip);
    let copied_id = resp.id.with(("copied_at", ip));
    let copy_flash = Duration::from_secs_f32(TOAST_SHOW_SECS);
    if resp.clicked() {
        ui.ctx()
            .data_mut(|d| d.insert_temp(copied_id, Instant::now()));
    }
    let just_copied = ui
        .ctx()
        .data(|d| d.get_temp::<Instant>(copied_id))
        .is_some_and(|at| {
            let elapsed = at.elapsed();
            if elapsed < copy_flash {
                ui.ctx().request_repaint_after(copy_flash - elapsed);
                true
            } else {
                false
            }
        });

    widgets::scroll_focused_into_view(ui, &resp);
    if ui.is_rect_visible(rect) {
        let hot = theme::anim(
            ui.ctx(),
            resp.id.with("h"),
            resp.hovered() || widgets::is_focused(&resp),
        );
        let press = theme::anim(
            ui.ctx(),
            resp.id.with("d"),
            resp.is_pointer_button_down_on(),
        );
        let p = ui.painter();
        let r = 7.0;
        let split_x = rect.left() + left_w;

        // Recessed dark base for the IP readout half.
        p.rect_filled(rect, r, theme::mix(SURFACE, BG, 0.32));

        // Elevated interactive cap on the right half for `Copy IP`.
        let cap_base = theme::mix(CARD_HI, theme::CARD_HOVER, hot);
        let cap_rad = CornerRadius {
            nw: 0,
            sw: 0,
            ne: r as u8,
            se: r as u8,
        };
        p.rect_filled(
            Rect::from_min_max(pos2(split_x, rect.top()), rect.max),
            cap_rad,
            theme::mix(cap_base, CARD, 0.35 * press),
        );

        // Specular top hairline + crisp vertical divider between IP and Copy cap.
        peerparty_ui_kit::fx::paint_top_hairline(p, rect, 4.0, (12.0 + 10.0 * hot) as u8);
        p.line_segment(
            [
                pos2(split_x, rect.top() + 3.0),
                pos2(split_x, rect.bottom() - 3.0),
            ],
            Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), hot)),
        );

        // Outer border gently picks up tint/accent on hover or `GOOD` right after copying.
        let border_col = if just_copied {
            GOOD.gamma_multiply(0.55)
        } else {
            theme::mix(
                theme::line(),
                tint.unwrap_or(ACCENT_HI).gamma_multiply(0.55),
                hot,
            )
        };
        p.rect_stroke(rect, r, Stroke::new(1.0, border_col), StrokeKind::Inside);

        // Left half: icon + monospace IP.
        let cy = rect.center().y;
        icon.paint(
            p,
            pos2(rect.left() + 8.0 + icon_sz * 0.5, cy),
            icon_sz,
            theme::mix(tint.unwrap_or(TEXT3), tint.unwrap_or(ACCENT_HI), hot),
        );
        let ip_pos = pos2(
            rect.left() + 8.0 + icon_sz + 5.0,
            cy - ip_gal.size().y * 0.5,
        );
        p.galley(ip_pos, ip_gal, theme::mix(TEXT2, TEXT, 0.80 + 0.20 * hot));

        // Right half: copy/check icon + `Copy IP` label with subtle press travel.
        let press_y = 0.6 * press;
        let (copy_fg, copy_icon, copy_ic_col, active_lbl) = if just_copied {
            (GOOD, Icon::Check, GOOD, copied_lbl)
        } else {
            (
                theme::mix(TEXT2, TEXT, hot.max(0.75)),
                Icon::Copy,
                theme::mix(TEXT3, tint.unwrap_or(ACCENT_HI), hot),
                copy_lbl,
            )
        };
        copy_icon.paint(
            p,
            pos2(split_x + 1.0 + 8.0 + icon_sz * 0.5, cy + press_y),
            icon_sz,
            copy_ic_col,
        );
        let active_gal =
            p.layout_no_wrap(active_lbl.into(), theme::strong(11.5), Color32::PLACEHOLDER);
        p.galley(
            pos2(
                split_x + 1.0 + 8.0 + icon_sz + 5.0,
                cy - active_gal.size().y * 0.5 + press_y,
            ),
            active_gal,
            copy_fg,
        );

        widgets::ring(ui, &resp, r);
    }

    resp.clicked()
}

pub(super) fn peer_detail(
    game: &peerparty_rt::game_state::GameState,
    p: &peerparty_rt::game_state::Peer,
    include_ip: bool,
) -> String {
    let mut out = String::from(if p.server {
        t!("overlay.dedicated_server")
    } else if p.with_me {
        t!("overlay.in_your_lobby")
    } else if p.status.is_empty() {
        t!("overlay.playing")
    } else {
        p.status.as_str()
    });
    let push = |out: &mut String, s: &str| {
        if !out.is_empty() {
            out.push_str(" · ");
        }
        out.push_str(s);
    };
    if p.public() {
        push(&mut out, t!("overlay.public_player"));
        if include_ip && let Some(ip) = ip_to_type(game, p) {
            push(&mut out, &ip);
        }
    } else if p.via == "room" {
        push(&mut out, t!("overlay.your_room"));
        if include_ip && let Some(ip) = ip_to_type(game, p) {
            push(&mut out, &ip);
        }
    } else if include_ip && let Some(ip) = p.shown_ip() {
        push(&mut out, &ip);
    }
    if let Some(ping) = ping_of(game, p) {
        push(&mut out, &ping);
    }
    if !p.same_build && !p.server {
        push(&mut out, t!("overlay.other_version"));
    }
    out
}

#[cfg(test)]
#[path = "players_rows_tests.rs"]
mod tests;
