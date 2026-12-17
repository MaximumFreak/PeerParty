use std::time::Instant;

use peerparty_protocol::ipc::HostMsg;

use super::*;
use peerparty_launcher_input::pad::Style;
use peerparty_launcher_rt::store::Prefs;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;

impl Overlay {
    /// Problems that keep other players out: the firewall (fixed from here), players on
    /// this network we can't reach.
    pub(super) fn problems(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(fw) = &self.firewall {
            rows.push(
                Row::action(
                    fw.title.clone(),
                    fw.detail.clone(),
                    Action::FixFirewall(false),
                    t!("common.fix"),
                )
                .second(Action::FixFirewall(true), t!("overlay.fix_public"))
                .icon(Icon::Shield, Tone::Warn),
            );
        }
        if let Some(n) = self.state.lan_unreachable.filter(|&n| n > 0) {
            rows.push(
                Row::info(
                    t!("overlay.unreachable", n = n),
                    t!("overlay.unreachable_detail"),
                )
                .icon(Icon::Warning, Tone::Warn),
            );
        }
        if self.state.other_version > 0 {
            rows.push(
                Row::info(
                    other_version_title(&self.state),
                    other_version_detail(&self.state),
                )
                .icon(Icon::Warning, Tone::Warn),
            );
        }
        rows.extend(self.state.layers_off.iter().map(|l| {
            let (title, detail) = layer_off_text(l);
            Row {
                id: format!("layer off {l}"),
                ..Row::info(title, detail).icon(Icon::Warning, Tone::Warn)
            }
        }));
        rows
    }

    /// The tabs: Players and Network, with Split screen first in a split-screen session
    /// of two or more players.
    pub(super) fn tabs(&self) -> Vec<Page> {
        let mut tabs = vec![Page::Players, Page::Network];
        if self.split() {
            tabs.insert(0, Page::SplitScreen);
        }
        tabs
    }

    /// A split-screen session of two or more players on this PC.
    pub(super) fn split(&self) -> bool {
        self.seats.as_ref().is_some_and(|s| s.players.len() > 1)
    }

    /// Where the overlay opens when nothing asked for a page: Split screen in a
    /// split-screen session with no invite waiting, else Players.
    pub fn landing(&self) -> Page {
        if self.split() && self.state.pending.is_empty() {
            Page::SplitScreen
        } else {
            Page::Players
        }
    }

    /// What keeps players out, at the top of Players so it's seen on opening: the one
    /// problem itself (the firewall's with Fix), or the first with a way to the rest on
    /// Network.
    pub(super) fn alert(&self) -> Option<Row> {
        let mut problems = self.problems();
        if problems.len() <= 1 {
            return problems.pop();
        }
        let first = problems.remove(0);
        Some(if first.selectable {
            first.third(Action::Open(PageRef::Network), t!("overlay.tab_network"))
        } else {
            Row {
                main: Action::Open(PageRef::Network),
                main_label: t!("overlay.open"),
                selectable: true,
                detail: t!("overlay.more_problems").into(),
                ..first
            }
        })
    }

    /// Invite everyone on your network: a button when the game has somewhere to invite to
    /// and there's someone on the network to invite (or the game asked to invite);
    /// otherwise why not, when that's worth knowing (a turned-off layer, an official
    /// service, ...). "Host or join a game first" goes without saying.
    pub(super) fn invite_all(&self) -> Option<Row> {
        let st = &self.state;
        if st.can_invite {
            let anyone = st
                .peers
                .iter()
                .any(|p| !p.server && !p.with_me && (p.via.is_empty() || p.via == "lan"));
            if !anyone && !self.invite_mode() {
                return None;
            }
            let room = st.lobby.as_ref().is_some_and(|l| l.kind == "photon.room");
            let detail = if self.invite_mode() {
                t!("overlay.invite_asked")
            } else if room {
                t!("overlay.invite_code_detail")
            } else {
                t!("overlay.invite_all_detail")
            };
            return Some(
                Row::action(
                    t!("overlay.invite_all"),
                    detail,
                    Action::InviteAll,
                    t!("overlay.invite"),
                )
                .icon(Icon::People, Tone::Plain),
            );
        }
        let worth = match &st.invite_block {
            Some(InviteBlock::HostFirst) => false,
            Some(_) => true,
            None => !st.invite_note.is_empty(),
        };
        (worth || self.invite_mode()).then(|| {
            Row::info(t!("overlay.invite_all"), st.why_no_invite()).icon(Icon::People, Tone::Plain)
        })
    }

    /// Types the room code on the clipboard into the game: closes the overlay first.
    pub(super) fn paste_row(&self) -> Row {
        Row::action(
            t!("overlay.paste_code"),
            t!("overlay.paste_code_detail"),
            Action::PasteCode,
            t!("overlay.paste"),
        )
        .icon(Icon::Link, Tone::Plain)
    }

    /// The Photon room the game is in: its code to copy, and who's in it.
    pub(super) fn room_row(&self, l: &LobbyInfo) -> Row {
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
        let title = if l.max > 0 {
            t!(
                "overlay.in_room_max",
                code = l.id,
                n = l.members.len(),
                max = l.max
            )
        } else {
            t!("overlay.in_room", code = l.id, n = l.members.len())
        };
        Row::action(
            title,
            members.join(", "),
            Action::CopyCode,
            t!("overlay.copy_code"),
        )
        .icon(Icon::Gamepad, Tone::Plain)
    }

    /// The line under the Players tab: the lobby the game is in, its size and service.
    /// A Photon room has a row of its own instead (its code to copy).
    pub(super) fn caption(&self) -> Option<String> {
        if self.page != Page::Players {
            return None;
        }
        let l = self
            .state
            .lobby
            .as_ref()
            .filter(|l| l.kind != "photon.room")?;
        let mut text = t!(
            "overlay.in_lobby",
            n = l.members.len(),
            max = l.max.max(l.members.len() as u32)
        );
        if let Some(kind) = lobby_kind(&l.kind) {
            text.push_str(&format!("  \u{b7}  {kind}"));
        }
        Some(text)
    }

    /// A player's round trip over the internet, as the hook measured it for the tunnel
    /// of that name.
    pub(super) fn ping_of(&self, p: &Peer) -> Option<String> {
        if !(p.public() || p.via == "room") {
            return None;
        }
        let (_, rtt, _, _, v6) = self
            .state
            .internet
            .iter()
            .filter(|n| n.mode == p.via)
            .flat_map(|n| &n.peers)
            .find(|x| x.0 == p.name)?;
        let ping = t!("overlay.d_ping", ms = (*rtt)?);
        Some(if *v6 {
            t!("overlay.d_ipv6", ping = ping)
        } else {
            ping
        })
    }

    /// The stand-in or virtual LAN address a game that asks for an IP reaches an internet player at.
    pub(super) fn ip_to_type(&self, p: &Peer) -> Option<String> {
        if !(p.public() || p.via == "room") {
            return None;
        }
        let (.., address, _) = self
            .state
            .internet
            .iter()
            .filter(|n| n.mode == p.via)
            .flat_map(|n| &n.peers)
            .find(|x| x.0 == p.name)?;
        (!address.is_empty() && address != "hidden").then(|| address.clone())
    }

    /// The routable IP a player can type in-game to reach `p` (never a public internet IP).
    pub(super) fn peer_connect_ip(&self, p: &Peer) -> Option<String> {
        p.shown_ip().or_else(|| self.ip_to_type(p))
    }

    /// A player's line under their name: what they're doing, where they play from, their
    /// routable IP (if any), their ping over the internet, and a different version of the game.
    pub(super) fn peer_detail(&self, p: &Peer) -> String {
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
            parts.extend(self.ip_to_type(p));
        } else if p.via == "room" {
            parts.push(t!("overlay.your_room").to_string());
            parts.extend(self.ip_to_type(p));
        } else if let Some(ip) = p.shown_ip() {
            parts.push(ip);
        }
        parts.extend(self.ping_of(p));
        if !p.same_build && !p.server {
            parts.push(t!("overlay.other_version").to_string());
        }
        parts.join("  \u{b7}  ")
    }

    /// A player's one row, with the same buttons wherever it is: A does the likely thing
    /// (join them; copy their IP in Official Servers mode; invite them when the game asked;
    /// their voice once they're with you), X invites them here, Y their details.
    pub(super) fn peer_row(&self, i: usize) -> Row {
        let st = &self.state;
        let p = &st.peers[i];
        let (name, detail) = (p.name.clone(), self.peer_detail(p));
        let details = (Action::Profile(i), t!("overlay.details"));
        let r = if p.server {
            // Join asks the game to join the server (the hook's steamgs.rs).
            let r = Row::action(name, detail, Action::Join(i), t!("overlay.join"));
            if p.public() {
                r.third(details.0, details.1)
            } else {
                r
            }
        } else if st.official_servers {
            if self.peer_connect_ip(p).is_some() {
                Row::action(name, detail, Action::CopyPeerIp(i), t!("overlay.copy_ip"))
                    .third(details.0, details.1)
            } else {
                Row::action(name, detail, details.0, details.1)
            }
        } else if self.invite_mode() {
            Row::action(name, detail, Action::Invite(i), t!("overlay.invite"))
                .third(details.0, details.1)
        } else if p.with_me && st.voice_in_use {
            Row::action(
                name,
                detail,
                Action::ToggleMute(i),
                if p.muted {
                    t!("overlay.unmute")
                } else {
                    t!("overlay.mute")
                },
            )
            .third(details.0, details.1)
        } else if p.with_me {
            Row::action(name, detail, details.0, details.1)
        } else {
            let r = Row::action(name, detail, Action::Join(i), t!("overlay.join"))
                .third(details.0, details.1);
            if st.can_invite {
                r.second(Action::Invite(i), t!("overlay.invite"))
            } else {
                r
            }
        };
        let icon = if p.this_pc && !p.server {
            Icon::Gamepad
        } else if p.public() {
            Icon::Globe
        } else if p.via == "room" {
            Icon::People
        } else {
            Icon::Home
        };
        Row {
            id: format!("peer {}", p.id),
            ..r.icon(icon, if p.with_me { Tone::Good } else { Tone::Plain })
        }
    }

    /// Players: what keeps them out, what there is to do now (a room code, inviting
    /// everyone, undoing a block, your microphone), then everyone once: invites first,
    /// then this PC's other copies, your network, the internet, dedicated servers.
    pub(super) fn player_rows(&self) -> Vec<Row> {
        let st = &self.state;
        let in_real_lobby = st.lobby.as_ref().is_some_and(|l| l.kind != "photon.room");
        let mut rows: Vec<Row> = self.alert().into_iter().collect();
        if !self.split() && (self.can_open_full_menu || self.monitor_label.is_some()) {
            if self.can_open_full_menu {
                rows.push(self.full_menu_row());
            }
            rows.push(self.audio_row());
        }
        if self.players_mode == PlayersMode::FriendAdd {
            rows.push(
                Row::info(t!("overlay.friend_add"), t!("overlay.friend_add_detail"))
                    .icon(Icon::People, Tone::Good),
            );
        }
        if let Some(l) = st.lobby.as_ref().filter(|l| l.kind == "photon.room") {
            rows.push(self.room_row(l));
        }
        rows.extend(self.invite_all());
        if let BlockState::Blocked { name, at, .. } = &self.block_state
            && at.elapsed() < BLOCK_UNDO
        {
            rows.push(
                Row::action(
                    t!("overlay.blocked_now", name = name),
                    t!("overlay.blocked_now_detail"),
                    Action::Unblock,
                    t!("overlay.undo"),
                )
                .icon(Icon::Shield, Tone::Warn),
            );
        }
        if st.voice_in_use {
            rows.push(
                Row::toggle(
                    t!("overlay.mic"),
                    t!("overlay.mic_detail"),
                    st.mic_on,
                    Action::ToggleMic,
                )
                .icon(Icon::Mic, Tone::Plain),
            );
        }
        // Who sent a real invite is listed with it, not again below. A room-code row
        // stays visible until overwritten or dismissed and has no Details/Mute buttons,
        // so its sender stays in the player list too.
        let mut listed = Vec::new();
        if !st.pending.is_empty() {
            rows.push(Row::header(t!("overlay.sec_invites")));
        }
        for (k, inv) in st.pending.iter().enumerate() {
            let from = st
                .peers
                .iter()
                .position(|p| !inv.from.is_empty() && p.id == inv.from);
            if inv.code.is_empty() {
                listed.extend(from);
            }
            let row = if !inv.code.is_empty() {
                Row::action(
                    t!("overlay.code_from", name = inv.name, code = inv.code),
                    t!("overlay.code_answer"),
                    Action::Accept(k),
                    t!("overlay.type_code"),
                )
                .second(Action::Decline(k), t!("overlay.dismiss"))
            } else {
                let detail = from.map_or_else(
                    || t!("overlay.invite_answer").to_string(),
                    |i| self.peer_detail(&st.peers[i]),
                );
                let r = Row::action(
                    invite_text(&inv.name, &inv.kind),
                    detail,
                    Action::Accept(k),
                    t!("overlay.accept"),
                )
                .second(Action::Decline(k), t!("overlay.decline"));
                // Their details too: a stranger sending invites can be blocked from there.
                match from {
                    Some(i) => r.third(Action::Profile(i), t!("overlay.details")),
                    None => r,
                }
            };
            rows.push(Row {
                id: format!("invite {}", inv.id),
                ..row.icon(Icon::Bell, Tone::Good)
            });
        }
        // Typing a copied room code isn't relevant while inviting friends or while
        // already in a real SDK lobby, and sits below waiting invites so accepting an
        // invite or received code comes first.
        if st.codes && !self.invite_mode() && !in_real_lobby {
            rows.push(self.paste_row());
        }
        let groups: [(&str, fn(&Peer) -> bool); 4] = [
            (t!("overlay.net_pc"), |p| p.this_pc && !p.server),
            (t!("overlay.net_home"), |p| {
                !p.this_pc && !p.server && (p.via.is_empty() || p.via == "lan")
            }),
            (t!("overlay.net_internet"), |p| {
                !p.this_pc && !p.server && (p.via == "room" || p.public())
            }),
            (t!("overlay.sec_servers"), |p| p.server),
        ];
        for (title, belongs) in groups {
            // A server can't be invited anywhere.
            let members: Vec<usize> = (0..st.peers.len())
                .filter(|&i| {
                    belongs(&st.peers[i])
                        && !listed.contains(&i)
                        && !(st.peers[i].server && self.invite_mode())
                })
                .collect();
            if members.is_empty() {
                continue;
            }
            rows.push(Row::header(title));
            rows.extend(members.into_iter().map(|i| self.peer_row(i)));
        }
        if st.peers.is_empty() && st.pending.is_empty() {
            rows.push(Row::info(
                t!("overlay.no_players"),
                t!("overlay.no_players_detail"),
            ));
        }
        rows
    }

    /// One-press toggle for this pane's game audio (WASAPI mute via `AudioMixer`).
    pub(super) fn audio_row(&self) -> Row {
        let state = if self.audio_muted {
            t!("studio.muted")
        } else {
            t!("common.on")
        };
        let title = format!("{}: {state}", t!("studio.sound"));
        let tone = if self.audio_muted {
            Tone::Warn
        } else {
            Tone::Good
        };
        let detail = match &self.audio_output {
            Some(out) if !out.is_empty() => format!(
                "{} · {}",
                t!("shell.audio_output_detail", device = out),
                t!("studio.tip_mute")
            ),
            _ => t!("studio.tip_mute").to_string(),
        };
        Row {
            id: "game_audio".into(),
            value: state.into(),
            main: Action::ToggleGameAudioMute,
            main_label: t!("overlay.change"),
            selectable: true,
            ..Row::info(title, detail).icon(Icon::Bell, tone)
        }
    }

    /// One-press escape hatch to the full Unified Shell (`ShellUi`) in composited sessions.
    pub(super) fn full_menu_row(&self) -> Row {
        Row {
            id: "full_menu".into(),
            ..Row::action(
                "Full Menu",
                "Layout · Perf · Library · Settings",
                Action::OpenFullMenu,
                t!("overlay.open"),
            )
            .icon(Icon::Grid, Tone::Plain)
        }
    }

    /// A split-screen session's players on this PC: Full Menu, Game Audio, Layout Studio,
    /// each player's controller (Swap, Free), and who has the keyboard and mouse.
    pub(super) fn split_rows(&self) -> Vec<Row> {
        let Some(s) = self.seats.as_ref().filter(|s| s.players.len() > 1) else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        if self.can_open_full_menu {
            rows.push(self.full_menu_row());
        }
        rows.push(self.audio_row());
        rows.push(
            Row::action(
                t!("overlay.arrange_panes"),
                t!("overlay.arrange_panes_detail"),
                Action::ArrangePanes,
                t!("overlay.open"),
            )
            .icon(Icon::Sliders, Tone::Plain),
        );
        rows.push(Row::header(t!("overlay.sec_controllers")));
        for (k, p) in s.players.iter().enumerate() {
            let title = if k == s.me {
                t!("overlay.player_you", n = k + 1)
            } else {
                t!("overlay.player_n", n = k + 1)
            };
            let mut row = if p.can_swap {
                Row::action(
                    title,
                    p.detail.clone(),
                    Action::SwapSeat(k),
                    t!("overlay.seat_swap"),
                )
            } else if p.can_free {
                Row::action(
                    title,
                    p.detail.clone(),
                    Action::FreeSeat(k),
                    t!("overlay.seat_free"),
                )
            } else if p.can_add_pad {
                Row::action(
                    title,
                    p.detail.clone(),
                    Action::AddPadSlot(k),
                    t!("overlay.seat_add_pad"),
                )
            } else {
                Row::info(title, p.detail.clone())
            };
            if p.can_swap && p.can_free {
                row = row.second(Action::FreeSeat(k), t!("overlay.seat_free"));
                if p.can_add_pad {
                    row = row.third(Action::AddPadSlot(k), t!("overlay.seat_add_pad"));
                }
            } else if (p.can_swap || p.can_free) && p.can_add_pad {
                row = row.second(Action::AddPadSlot(k), t!("overlay.seat_add_pad"));
            }
            rows.push(Row {
                id: format!("seat {k}"),
                ..row.icon(Icon::Gamepad, Tone::Plain)
            });
        }
        rows.push(Row::header(t!("overlay.seat_kbm")));
        let kbm_val = match s.keyboard {
            Some(k) => t!("overlay.player_n", n = k + 1),
            None => t!("common.off").to_string(),
        };
        rows.push(
            Row::setting(
                t!("overlay.keyboard_to"),
                t!("overlay.keyboard_to_detail"),
                kbm_val,
                Action::KeyboardStep(1),
                (Action::KeyboardStep(-1), Action::KeyboardStep(1)),
            )
            .icon(Icon::Keyboard, Tone::Plain),
        );
        if !self.state.me_ip.is_empty() {
            rows.push(
                Row::action(
                    t!("overlay.your_ip", ip = self.state.me_ip),
                    t!("overlay.your_ip_detail"),
                    Action::CopyMyIp,
                    t!("overlay.copy_ip"),
                )
                .icon(Icon::Link, Tone::Plain),
            );
        }
        rows
    }

    /// Network: this PC's own IP & problems (the firewall fixed here), the home network,
    /// internet play and its switch.
    pub(super) fn network_rows(&self) -> Vec<Row> {
        let st = &self.state;
        let mut rows = Vec::new();
        let problems = self.problems();
        if !problems.is_empty() || st.lan_unreachable.is_some() || !st.me_ip.is_empty() {
            rows.push(Row::header(t!("overlay.net_pc")));
        }
        if !st.me_ip.is_empty() {
            rows.push(
                Row::action(
                    t!("overlay.your_ip", ip = st.me_ip),
                    t!("overlay.your_ip_detail"),
                    Action::CopyMyIp,
                    t!("overlay.copy_ip"),
                )
                .icon(Icon::Link, Tone::Plain),
            );
        }
        if problems.is_empty() && st.lan_unreachable.is_some() {
            rows.push(
                Row::info(t!("overlay.net_fw_ok"), t!("overlay.net_fw_ok_detail"))
                    .icon(Icon::Shield, Tone::Good),
            );
        }
        rows.extend(problems);
        rows.push(Row::header(t!("overlay.net_home")));
        let near = st
            .peers
            .iter()
            .filter(|p| p.via.is_empty() || p.via == "lan")
            .count();
        rows.push(
            Row::info(
                t!("overlay.net_near", n = near),
                t!("overlay.net_near_detail"),
            )
            .icon(Icon::Home, if near > 0 { Tone::Good } else { Tone::Plain }),
        );
        rows.push(Row::header(t!("overlay.net_internet")));
        // The switch has no left / right value, so those still switch pages from it.
        if !st.internet_configured {
            rows.push(
                Row::info(t!("overlay.net_unset"), t!("overlay.net_unset_detail"))
                    .icon(Icon::Globe, Tone::Plain),
            );
        } else {
            rows.push(
                Row::toggle(
                    t!("overlay.net_switch"),
                    if st.internet_on {
                        t!("overlay.net_switch_on")
                    } else {
                        t!("overlay.net_switch_off")
                    },
                    st.internet_on,
                    Action::ToggleInternet,
                )
                .icon(
                    Icon::Globe,
                    if st.internet_on {
                        Tone::Good
                    } else {
                        Tone::Plain
                    },
                ),
            );
        }
        if st.internet_on && !st.me_stand_in.is_empty() && st.me_stand_in != st.me_ip {
            rows.push(
                Row::action(
                    t!("overlay.your_internet_ip", ip = st.me_stand_in),
                    t!("overlay.your_internet_ip_detail"),
                    Action::CopyMyStandIn,
                    t!("overlay.copy_ip"),
                )
                .icon(Icon::Globe, Tone::Plain),
            );
        }
        if st.internet_on {
            for n in &st.internet {
                let title = if n.mode == "public" {
                    t!("overlay.net_public", n = n.peers.len())
                } else if !n.room.is_empty() {
                    format!(
                        "{}  \u{b7}  {}",
                        t!("overlay.net_room", n = n.peers.len()),
                        t!("together.room_name", room = n.room)
                    )
                } else {
                    t!("overlay.net_room", n = n.peers.len())
                };
                let detail = if n.online {
                    t!(
                        "overlay.net_online",
                        nat = if n.nat.is_empty() {
                            t!("overlay.unknown").to_string()
                        } else {
                            n.nat.clone()
                        }
                    )
                } else {
                    t!("overlay.net_looking").to_string()
                };
                rows.push(Row::info(title, detail).icon(
                    if n.mode == "public" {
                        Icon::Globe
                    } else {
                        Icon::People
                    },
                    if n.online { Tone::Good } else { Tone::Plain },
                ));
            }
        }
        if !st.internet.is_empty() || !st.sdks.is_empty() {
            rows.push(
                Row::action(
                    t!("overlay.details_title"),
                    t!("overlay.details_sub"),
                    Action::Open(PageRef::Details),
                    t!("overlay.open"),
                )
                .icon(Icon::Info, Tone::Plain),
            );
        }
        rows.push(Row::note(t!("overlay.no_addresses")));
        rows
    }

    /// Connection details: per kind of internet play, the router, port forwarding and
    /// finding players; and the game's services PeerParty answers for. Each player's
    /// ping is on their own row and page.
    pub(super) fn details_rows(&self) -> Vec<Row> {
        let st = &self.state;
        let mut rows = Vec::new();
        for n in &st.internet {
            let header = if n.mode == "public" {
                t!("overlay.via_public").to_string()
            } else if !n.room.is_empty() {
                format!(
                    "{}  \u{b7}  {}",
                    t!("overlay.via_room"),
                    t!("together.room_name", room = n.room)
                )
            } else {
                t!("overlay.via_room").to_string()
            };
            rows.push(Row::header(header));
            rows.push(Row::info(
                t!("overlay.d_router"),
                if n.nat.is_empty() {
                    t!("overlay.unknown").to_string()
                } else {
                    n.nat.clone()
                },
            ));
            rows.push(Row::info(
                t!("overlay.d_ports"),
                if n.port_map.is_empty() {
                    t!("overlay.d_ports_none").to_string()
                } else {
                    n.port_map.clone()
                },
            ));
            rows.push(Row::info(
                t!("overlay.d_dht"),
                t!("overlay.d_dht_detail", nodes = n.dht_nodes, found = n.found),
            ));
            if n.blocked > 0 {
                rows.push(Row::info(t!("overlay.d_blocked"), n.blocked.to_string()));
            }
        }
        if !st.sdks.is_empty() {
            rows.push(Row::header(t!("overlay.through")));
            rows.push(
                Row::info(
                    st.sdks
                        .iter()
                        .map(|s| sdk_label(s))
                        .collect::<Vec<_>>()
                        .join(", "),
                    "",
                )
                .icon(Icon::Link, Tone::Plain),
            );
        }
        rows.push(Row::note(t!("overlay.no_addresses")));
        rows
    }

    /// One player's page: who and where they are, how they're connected, and only what
    /// can be done with them (no Invite or Join once they're with you, no Invite for a
    /// server or where the game can't).
    pub(super) fn profile_rows(&self, id: &str) -> Vec<Row> {
        let st = &self.state;
        let Some((i, p)) = st.peers.iter().enumerate().find(|(_, p)| p.id == id) else {
            return vec![Row::info(t!("overlay.left"), "")];
        };
        let mut rows = vec![Row::info(p.name.clone(), self.peer_detail(p))];
        let mut conn = p.connection();
        if let Some(ping) = self.ping_of(p) {
            conn.push_str(&format!("  \u{b7}  {ping}"));
        }
        if let Some(ip) = self.ip_to_type(p) {
            conn.push_str(&t!("overlay.d_ip_to_type", ip = ip));
        }
        rows.push(Row::info(t!("overlay.connection"), conn));
        if st.voice_in_use && !p.server {
            rows.push(
                Row::toggle(
                    t!("overlay.mute_them"),
                    t!("overlay.mute_them_detail"),
                    p.muted,
                    Action::ToggleMute(i),
                )
                .icon(Icon::Mic, Tone::Plain),
            );
        }
        if !p.with_me && !p.server && st.can_invite {
            rows.push(
                Row::action(
                    t!("overlay.invite_to_yours"),
                    "",
                    Action::Invite(i),
                    t!("overlay.invite"),
                )
                .icon(Icon::People, Tone::Plain),
            );
        }
        if !p.with_me && !st.official_servers {
            rows.push(
                Row::action(
                    t!("overlay.join_theirs"),
                    "",
                    Action::Join(i),
                    t!("overlay.join"),
                )
                .icon(Icon::Play, Tone::Plain),
            );
        }
        if !p.with_me
            && let Some(ip) = self.peer_connect_ip(p)
        {
            rows.push(
                Row::action(
                    t!("overlay.peer_ip", ip = ip),
                    t!("overlay.peer_ip_detail"),
                    Action::CopyPeerIp(i),
                    t!("overlay.copy_ip"),
                )
                .icon(Icon::Link, Tone::Plain),
            );
        }
        if p.public() {
            let armed = matches!(&self.block_state, BlockState::Armed { id, at } if id == &p.id && at.elapsed() < BLOCK_ARMED);
            let row = if armed {
                Row::action(
                    t!("overlay.block_sure", name = p.name),
                    t!("overlay.block_detail"),
                    Action::Block(i),
                    t!("overlay.block_again"),
                )
            } else {
                Row::action(
                    t!("overlay.block"),
                    t!("overlay.block_detail"),
                    Action::Block(i),
                    t!("overlay.block_button"),
                )
            };
            rows.push(Row {
                id: "block".into(),
                ..row.icon(Icon::Shield, Tone::Warn)
            });
        }
        rows
    }

    pub(super) fn rows(&self) -> Vec<Row> {
        match &self.page {
            Page::SplitScreen => self.split_rows(),
            Page::Players => self.player_rows(),
            Page::Network => self.network_rows(),
            Page::Details => self.details_rows(),
            Page::Profile(id) => self.profile_rows(id),
        }
    }

    pub(super) fn act(&mut self, a: Action, prefs: &mut Prefs, out: &mut Vec<Cmd>) {
        let st = &self.state;
        let msg = Cmd::Hook;
        match a {
            Action::InviteAll => out.push(msg(HostMsg::Invite { to: None })),
            Action::CopyCode => {
                if let Some(l) = st.lobby.as_ref().filter(|l| l.kind == "photon.room") {
                    out.push(msg(HostMsg::Copy { text: l.id.clone() }));
                }
            }
            Action::CopyMyIp => {
                if !st.me_ip.is_empty() {
                    let ip = st.me_ip.clone();
                    out.push(msg(HostMsg::Copy { text: ip.clone() }));
                    self.notice = Some((
                        t!("overlay.copied_ip", ip = ip),
                        Instant::now() + Duration::from_secs(3),
                    ));
                }
            }
            Action::CopyMyStandIn => {
                if !st.me_stand_in.is_empty() {
                    let ip = st.me_stand_in.clone();
                    out.push(msg(HostMsg::Copy { text: ip.clone() }));
                    self.notice = Some((
                        t!("overlay.copied_ip", ip = ip),
                        Instant::now() + Duration::from_secs(3),
                    ));
                }
            }
            Action::CopyPeerIp(i) => {
                if let Some(ip) = st.peers.get(i).and_then(|p| self.peer_connect_ip(p)) {
                    out.push(msg(HostMsg::Copy { text: ip.clone() }));
                    self.notice = Some((
                        t!("overlay.copied_ip", ip = ip),
                        Instant::now() + Duration::from_secs(3),
                    ));
                }
            }
            Action::PasteCode => {
                out.push(msg(HostMsg::Paste));
                out.push(Cmd::Close);
            }
            Action::Invite(i) => {
                if let Some(p) = st.peers.get(i) {
                    out.push(msg(HostMsg::Invite {
                        to: Some(p.id.clone()),
                    }));
                }
            }
            Action::Join(i) => {
                if let Some(p) = st.peers.get(i) {
                    out.push(msg(HostMsg::Join { peer: p.id.clone() }));
                    out.push(Cmd::Close);
                }
            }
            Action::Profile(i) => {
                if let Some(p) = st.peers.get(i) {
                    let id = p.id.clone();
                    self.open(Page::Profile(id), false);
                }
            }
            // Two presses: the first asks, the second (within BLOCK_ARMED) blocks.
            Action::Block(i) => {
                if let Some(p) = st.peers.get(i).filter(|p| p.public()) {
                    let armed = matches!(&self.block_state, BlockState::Armed { id, at } if id == &p.id && at.elapsed() < BLOCK_ARMED);
                    if armed {
                        out.push(msg(HostMsg::Block { peer: p.id.clone() }));
                        self.block_state = BlockState::Blocked {
                            id: p.id.clone(),
                            name: p.name.clone(),
                            at: Instant::now(),
                        };
                        self.open(Page::Players, false);
                    } else {
                        self.block_state = BlockState::Armed {
                            id: p.id.clone(),
                            at: Instant::now(),
                        };
                    }
                }
            }
            Action::ToggleMic => {
                let on = !self.state.mic_on;
                self.state.mic_on = on;
                out.push(msg(HostMsg::Mic { on }));
            }
            Action::ToggleMute(i) => {
                if let Some(p) = self.state.peers.get_mut(i) {
                    p.muted = !p.muted;
                    out.push(msg(HostMsg::Mute {
                        peer: p.id.clone(),
                        on: p.muted,
                    }));
                }
            }
            Action::Unblock => {
                if let BlockState::Blocked { id, at, .. } =
                    std::mem::replace(&mut self.block_state, BlockState::Idle)
                    && at.elapsed() < BLOCK_UNDO
                {
                    out.push(msg(HostMsg::Unblock { peer: id }));
                }
            }
            Action::Accept(i) => {
                if let Some(p) = st.pending.get(i) {
                    out.push(msg(HostMsg::Accept { id: p.id }));
                    out.push(Cmd::Close);
                }
            }
            Action::Decline(i) => {
                if let Some(p) = st.pending.get(i) {
                    out.push(msg(HostMsg::Decline { id: p.id }));
                }
            }
            Action::Open(to) => {
                let page = match to {
                    PageRef::Network => Page::Network,
                    PageRef::Details => Page::Details,
                };
                self.open(page, false);
            }
            Action::ToggleInternet => {
                // Flips what the game reports (an environment value may differ from the
                // saved setting), saves it for next time, and switches the running game.
                let on = !st.internet_on;
                prefs.internet = on;
                out.push(Cmd::Prefs);
                out.push(msg(HostMsg::Set {
                    key: "internet".into(),
                    value: if on { "on" } else { "off" }.into(),
                }));
                self.state.internet_on = on;
            }
            Action::SwapSeat(k) => out.push(Cmd::SwapSeat(k)),
            Action::FreeSeat(k) => out.push(Cmd::FreeSeat(k)),
            Action::AddPadSlot(k) => out.push(Cmd::AddPadSlot(k)),
            Action::KeyboardStep(d) => out.push(Cmd::KeyboardStep(d)),
            Action::ArrangePanes => out.push(Cmd::OpenLayoutStudio),
            Action::ToggleGameAudioMute => {
                self.audio_muted = !self.audio_muted;
                out.push(Cmd::ToggleGameAudioMute);
            }
            Action::OpenFullMenu => out.push(Cmd::OpenFullMenu),
            Action::FixFirewall(public) => out.push(Cmd::FixFirewall(public)),
            Action::None => {}
        }
    }

    pub(super) fn glyph_style(&self, prefs: &Prefs) -> Style {
        match prefs.glyphs.as_str() {
            "xbox" => Style::Xbox,
            "playstation" => Style::PlayStation,
            "nintendo" => Style::Nintendo,
            _ => self.style,
        }
    }

    /// Where B goes from a page: a sub-page back to its tab, a tab closes.
    pub(super) fn parent(&self) -> Option<Page> {
        match self.page {
            Page::Profile(_) => Some(Page::Players),
            Page::Details => Some(Page::Network),
            _ => None,
        }
    }
}
