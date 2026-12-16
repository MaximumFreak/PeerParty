use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, CornerRadius, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2,
};

use super::chrome::take_panel_focus;
use super::{
    PaneVisualState, ShellAction, ShellPlayerRow, ShellSessionView, ShellUi, TOAST_SHOW_SECS,
};
use peerparty_launcher_layout::PLAYER_COLORS;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
use peerparty_launcher_ui_kit::shell_chrome;
use peerparty_launcher_ui_kit::theme::{
    self, ACCENT, ACCENT_HI, BG, CARD, CARD_HI, GOOD, R_MD, SURFACE, TEXT, TEXT2, TEXT3, WARN,
};
use peerparty_launcher_ui_kit::widgets;

impl ShellUi {
    pub(super) fn draw_local_player_row(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        active_copy: usize,
        active_game: &peerparty_launcher_overlay::GameState,
        pl: &ShellPlayerRow,
        matched_peer: Option<&peerparty_launcher_overlay::Peer>,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        let col = PLAYER_COLORS[pl.index % PLAYER_COLORS.len()];
        let is_active = pl.index == active_copy;
        let is_starting = matches!(
            pl.visual_state,
            PaneVisualState::Starting | PaneVisualState::Waiting
        );
        let copy_state = view.copy_state(pl.index);
        let copy_in_real_lobby = copy_state
            .lobby
            .as_ref()
            .is_some_and(|l| l.kind != "photon.room");
        let copy_photon = copy_state
            .lobby
            .as_ref()
            .filter(|l| l.kind == "photon.room");
        let expanded = matched_peer
            .is_some_and(|p| self.players_tab.expanded_peer.as_deref() == Some(p.id.as_str()));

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
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        if !pl.gone {
                            let zr = shell_chrome::pill_button_resp(
                                ui,
                                if pl.zoomed {
                                    t!("shell.unzoom")
                                } else {
                                    t!("shell.zoom")
                                },
                                pl.zoomed,
                            );
                            take_panel_focus(&zr, &mut self.focus_panel, true);
                            if zr.clicked() {
                                actions.push(ShellAction::ToggleZoom(pl.index));
                            }
                            if shell_chrome::pill_button(
                                ui,
                                if pl.muted {
                                    t!("studio.muted")
                                } else {
                                    t!("studio.sound")
                                },
                                pl.muted,
                            ) {
                                actions.push(ShellAction::ToggleMute(pl.index));
                            }
                            #[cfg(unix)]
                            if view.chrome.monitor_count >= 2 || view.chrome.audio_sinks.len() > 1 {
                                let out_lbl = view
                                    .chrome
                                    .player_audio_labels
                                    .get(pl.index)
                                    .filter(|s| !s.is_empty())
                                    .map(String::as_str)
                                    .unwrap_or("Default");
                                let active_route =
                                    view.chrome.audio_per_display || out_lbl != "Default";
                                if shell_chrome::pill_button(
                                    ui,
                                    &t!("shell.audio_output_pill", device = out_lbl),
                                    active_route,
                                ) {
                                    actions.push(ShellAction::CyclePlayerAudioSink(pl.index));
                                }
                            }
                            if let Some(peer) = matched_peer
                                && shell_chrome::pill_button(
                                    ui,
                                    if expanded {
                                        "▴"
                                    } else {
                                        t!("overlay.details")
                                    },
                                    expanded,
                                )
                            {
                                self.players_tab.expanded_peer = if expanded {
                                    None
                                } else {
                                    Some(peer.id.clone())
                                };
                            }
                        }
                    },
                    |ui| {
                        let (bar, _) = ui.allocate_exact_size(vec2(3.5, 22.0), Sense::hover());
                        ui.painter().rect_filled(bar, 2.0, col);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                ui.label(
                                    RichText::new(format!("P{}", pl.index + 1))
                                        .font(theme::strong(12.5))
                                        .color(col),
                                );
                                let name = if pl.gone {
                                    t!("shell.player_closed", name = pl.name)
                                } else {
                                    pl.name.clone()
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(name)
                                            .font(theme::strong(12.5))
                                            .color(if pl.gone { TEXT3 } else { TEXT }),
                                    )
                                    .truncate(),
                                );
                            });
                            if pl.gone {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(t!("shell.closed"))
                                            .font(theme::font(10.5))
                                            .color(TEXT3),
                                    )
                                    .truncate(),
                                );
                            } else if is_starting {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    widgets::spinner(ui, 10.5, col);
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
                                    if let Some(kind) =
                                        peerparty_launcher_overlay::lobby_kind(&l.kind)
                                    {
                                        s.push_str(&format!(" · {kind}"));
                                    }
                                    s
                                } else if let Some(peer) = matched_peer {
                                    peer_detail(active_game, peer, false)
                                } else {
                                    String::new()
                                };
                                if !sub.is_empty() {
                                    let sub_col = if copy_state.lobby.is_some()
                                        || matched_peer.is_some_and(|p| p.with_me)
                                    {
                                        GOOD
                                    } else {
                                        TEXT3
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(sub)
                                                .font(theme::font(10.5))
                                                .color(sub_col),
                                        )
                                        .truncate(),
                                    );
                                }
                            }
                        });
                    },
                );

                let has_own_ip = !copy_state.me_ip.is_empty();
                let local_ip = if has_own_ip {
                    Some(copy_state.me_ip.clone())
                } else {
                    matched_peer.and_then(|p| peer_connect_ip(active_game, p))
                };
                let internet_ip = (copy_state.internet_on
                    && !copy_state.me_stand_in.is_empty()
                    && Some(copy_state.me_stand_in.as_str()) != local_ip.as_deref())
                .then(|| copy_state.me_stand_in.clone());

                // Command Centre quick actions + inline IP pills for this local player.
                if !pl.gone && !is_starting {
                    let has_ip = local_ip.is_some() || internet_ip.is_some();
                    let can_copy_photon = copy_photon.is_some();
                    let can_type_code = copy_state.codes && !copy_in_real_lobby;
                    let can_invite_all = copy_state.can_invite;
                    let can_peer_actions = !is_active
                        && matched_peer.is_some_and(|p| {
                            if p.with_me {
                                active_game.voice_in_use
                            } else {
                                !active_game.official_servers
                            }
                        });
                    if has_ip
                        || can_copy_photon
                        || can_type_code
                        || can_invite_all
                        || can_peer_actions
                    {
                        ui.add_space(5.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                            let local_tip = if has_own_ip {
                                t!("overlay.your_ip_detail")
                            } else {
                                t!("overlay.peer_ip_detail")
                            };
                            if let Some(ip) = &local_ip
                                && ip_copy_pill(ui, Icon::Link, ip, local_tip, Some(col))
                            {
                                ui.ctx().copy_text(ip.to_string());
                                self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
                            }
                            if let Some(ip) = &internet_ip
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
                            if let Some(peer) = matched_peer
                                && !is_active
                            {
                                if peer.with_me {
                                    if active_game.voice_in_use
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
                                } else if !active_game.official_servers {
                                    if shell_chrome::pill_button(ui, t!("shell.join"), true) {
                                        actions.push(ShellAction::JoinPeer {
                                            copy_idx: active_copy,
                                            peer_id: peer.id.clone(),
                                        });
                                        if view.session.total_players <= 1 {
                                            *ask_close_shell = true;
                                        }
                                    }
                                    if active_game.can_invite
                                        && shell_chrome::pill_button(ui, t!("shell.invite"), false)
                                    {
                                        actions.push(ShellAction::InvitePeer {
                                            from_copy: active_copy,
                                            peer_id: peer.id.clone(),
                                        });
                                        self.show_toast(
                                            t!("shell.toast_invited", name = peer.name),
                                            GOOD,
                                        );
                                    }
                                }
                            }
                            if can_invite_all
                                && shell_chrome::pill_button(
                                    ui,
                                    t!("shell.invite_all_short"),
                                    false,
                                )
                            {
                                actions.push(ShellAction::InviteAll(pl.index));
                                self.show_toast(t!("shell.invite_all_sent"), GOOD);
                            }
                            if let Some(l) = copy_photon
                                && shell_chrome::pill_button(
                                    ui,
                                    &format!("{} {}", t!("common.copy"), l.id),
                                    true,
                                )
                            {
                                ui.ctx().copy_text(l.id.clone());
                                self.show_toast(t!("shell.room_copied", code = l.id), GOOD);
                            }
                            if can_type_code
                                && shell_chrome::pill_button(ui, t!("shell.type_code_short"), false)
                            {
                                actions.push(ShellAction::PasteCode(pl.index));
                                *ask_close_shell = true;
                            }
                        });
                    }
                }

                if expanded && let Some(peer) = matched_peer {
                    let extra_ip = peer_connect_ip(active_game, peer).filter(|ip| {
                        Some(ip.as_str()) != local_ip.as_deref()
                            && Some(ip.as_str()) != internet_ip.as_deref()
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
                    if extra_ip.is_some() || active_game.voice_in_use {
                        ui.add_space(5.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                            if let Some(ip) = &extra_ip
                                && ip_copy_pill(
                                    ui,
                                    Icon::Link,
                                    ip,
                                    t!("overlay.peer_ip_detail"),
                                    Some(col),
                                )
                            {
                                ui.ctx().copy_text(ip.to_string());
                                self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
                            }
                            if active_game.voice_in_use {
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
                        });
                    }
                }
            });
        let rr = row_out.response.rect;
        let top_hi = Rect::from_min_size(
            rr.min + vec2(8.0, 1.0),
            vec2((rr.width() - 16.0).max(0.0), 1.0),
        );
        ui.painter().rect_filled(
            top_hi,
            0.5,
            Color32::from_white_alpha(if pl.zoomed { 26 } else { 14 }),
        );
        ui.add_space(4.0);
    }

    pub(super) fn draw_peer_row(
        &mut self,
        ui: &mut egui::Ui,
        active_copy: usize,
        total_players: usize,
        game: &peerparty_launcher_overlay::GameState,
        peer: &peerparty_launcher_overlay::Peer,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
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
                            if game.voice_in_use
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
                    ui.add_space(5.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                        let is_online = peer.public() || peer.via == "room";
                        let ip_icon = if is_online { Icon::Globe } else { Icon::Link };
                        let ip_tint = if is_online { Some(ACCENT_HI) } else { None };
                        if ip_copy_pill(ui, ip_icon, ip, t!("overlay.peer_ip_detail"), ip_tint) {
                            ui.ctx().copy_text(ip.to_string());
                            self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
                        }
                    });
                }

                if expanded {
                    ui.add_space(6.0);
                    widgets::divider(ui);
                    ui.add_space(4.0);
                    let mut conn = peer.connection();
                    if let Some(ping) = ping_of(game, peer) {
                        conn.push_str(&format!(" · {ping}"));
                    }
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{}: {conn}", t!("overlay.connection")))
                                .font(theme::font(11.0))
                                .color(TEXT2),
                        )
                        .wrap(),
                    );
                    let has_voice = game.voice_in_use && !peer.server;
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
        let top_hi = Rect::from_min_size(
            rr.min + vec2(8.0, 1.0),
            vec2((rr.width() - 16.0).max(0.0), 1.0),
        );
        ui.painter()
            .rect_filled(top_hi, 0.5, Color32::from_white_alpha(14));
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
    let top_hi = Rect::from_min_size(
        r.min + vec2(R_MD as f32, 1.0),
        vec2((r.width() - 2.0 * R_MD as f32).max(0.0), 1.0),
    );
    ui.painter()
        .rect_filled(top_hi, 0.5, Color32::from_white_alpha(20));
}

fn ping_of(
    game: &peerparty_launcher_overlay::GameState,
    p: &peerparty_launcher_overlay::Peer,
) -> Option<String> {
    if !(p.public() || p.via == "room") {
        return None;
    }
    let (_, rtt, _, _, v6) = game
        .internet
        .iter()
        .flat_map(|n| &n.peers)
        .find(|x| x.0 == p.name)?;
    let ping = t!("overlay.d_ping", ms = (*rtt)?);
    Some(if *v6 {
        t!("overlay.d_ipv6", ping = ping)
    } else {
        ping
    })
}

fn ip_to_type(
    game: &peerparty_launcher_overlay::GameState,
    p: &peerparty_launcher_overlay::Peer,
) -> Option<String> {
    let (.., address, _) = game
        .internet
        .iter()
        .flat_map(|n| &n.peers)
        .find(|x| x.0 == p.name)?;
    (!address.is_empty() && address != "hidden").then(|| address.clone())
}

fn peer_connect_ip(
    game: &peerparty_launcher_overlay::GameState,
    p: &peerparty_launcher_overlay::Peer,
) -> Option<String> {
    p.shown_ip().or_else(|| ip_to_type(game, p))
}

/// Segmented pill displaying a player's IP in monospace alongside a tactile `Copy IP`
/// action cap, matching `pill_button` height (26px) and radius (7px).
pub(super) fn ip_copy_pill(
    ui: &mut egui::Ui,
    icon: Icon,
    ip: &str,
    tooltip: &str,
    tint: Option<Color32>,
) -> bool {
    let copy_label = t!("overlay.copy_ip");
    let ip_gal = ui.painter().layout_no_wrap(
        ip.to_string(),
        egui::FontId::monospace(11.5),
        Color32::PLACEHOLDER,
    );
    let copy_gal = ui.painter().layout_no_wrap(
        copy_label.to_string(),
        theme::strong(11.5),
        Color32::PLACEHOLDER,
    );

    let icon_sz = 11.5;
    let left_w = 8.0 + icon_sz + 5.0 + ip_gal.size().x + 9.0;
    let right_w = 8.0 + icon_sz + 5.0 + copy_gal.size().x + 9.0;
    let total_w = left_w + 1.0 + right_w;
    let h = 26.0;

    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, h), Sense::click());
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
        let cap_rect = Rect::from_min_max(pos2(split_x, rect.top()), rect.max);
        let cap_base = theme::mix(CARD_HI, theme::CARD_HOVER, hot);
        let cap_fill = theme::mix(cap_base, CARD, 0.35 * press);
        let cap_rad = CornerRadius {
            nw: 0,
            sw: 0,
            ne: r as u8,
            se: r as u8,
        };
        p.rect_filled(cap_rect, cap_rad, cap_fill);

        // Specular top hairline + crisp vertical divider between IP and Copy cap.
        let top_hi = Rect::from_min_size(
            rect.min + vec2(4.0, 1.0),
            vec2((rect.width() - 8.0).max(0.0), 1.0),
        );
        p.rect_filled(
            top_hi,
            0.5,
            Color32::from_white_alpha((12.0 + 10.0 * hot) as u8),
        );
        let div_col = theme::mix(theme::line(), theme::line_strong(), hot);
        p.line_segment(
            [
                pos2(split_x, rect.top() + 3.0),
                pos2(split_x, rect.bottom() - 3.0),
            ],
            Stroke::new(1.0, div_col),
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
        let ic_col = theme::mix(tint.unwrap_or(TEXT3), tint.unwrap_or(ACCENT_HI), hot);
        icon.paint(
            p,
            pos2(rect.left() + 8.0 + icon_sz * 0.5, cy),
            icon_sz,
            ic_col,
        );
        let ip_col = theme::mix(TEXT2, TEXT, 0.80 + 0.20 * hot);
        p.galley(
            pos2(
                rect.left() + 8.0 + icon_sz + 5.0,
                cy - ip_gal.size().y * 0.5,
            ),
            ip_gal,
            ip_col,
        );

        // Right half: copy/check icon + `Copy IP` label with subtle press travel.
        let press_y = 0.6 * press;
        let copy_fg = if just_copied {
            GOOD
        } else {
            theme::mix(TEXT2, TEXT, hot.max(0.75))
        };
        let copy_icon = if just_copied { Icon::Check } else { Icon::Copy };
        let copy_ic_col = if just_copied {
            GOOD
        } else {
            theme::mix(TEXT3, tint.unwrap_or(ACCENT_HI), hot)
        };
        copy_icon.paint(
            p,
            pos2(split_x + 1.0 + 8.0 + icon_sz * 0.5, cy + press_y),
            icon_sz,
            copy_ic_col,
        );
        p.galley(
            pos2(
                split_x + 1.0 + 8.0 + icon_sz + 5.0,
                cy - copy_gal.size().y * 0.5 + press_y,
            ),
            copy_gal,
            copy_fg,
        );

        widgets::ring(ui, &resp, r);
    }

    resp.clicked()
}

pub(super) fn peer_detail(
    game: &peerparty_launcher_overlay::GameState,
    p: &peerparty_launcher_overlay::Peer,
    include_ip: bool,
) -> String {
    let mut parts = vec![if p.server {
        t!("overlay.dedicated_server").to_string()
    } else if p.with_me {
        t!("overlay.in_your_lobby").to_string()
    } else if p.status.is_empty() {
        t!("overlay.playing").to_string()
    } else {
        p.status.clone()
    }];
    if p.public() {
        parts.push(t!("overlay.public_player").to_string());
        if include_ip {
            parts.extend(ip_to_type(game, p));
        }
    } else if p.via == "room" {
        parts.push(t!("overlay.your_room").to_string());
        if include_ip {
            parts.extend(ip_to_type(game, p));
        }
    } else if include_ip && let Some(ip) = p.shown_ip() {
        parts.push(ip);
    }
    parts.extend(ping_of(game, p));
    if !p.same_build && !p.server {
        parts.push(t!("overlay.other_version").to_string());
    }
    parts.join(" · ")
}
