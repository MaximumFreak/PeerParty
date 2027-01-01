use std::borrow::Cow;

use super::*;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;

mod pages;

const SEAT_IDS: [&str; 16] = [
    "seat 0", "seat 1", "seat 2", "seat 3", "seat 4", "seat 5", "seat 6", "seat 7", "seat 8",
    "seat 9", "seat 10", "seat 11", "seat 12", "seat 13", "seat 14", "seat 15",
];

fn seat_row_id(slot: usize) -> Cow<'static, str> {
    SEAT_IDS
        .get(slot)
        .map_or_else(|| Cow::Owned(format!("seat {slot}")), |&s| Cow::Borrowed(s))
}

fn layer_off_row_id(layer: &str) -> Cow<'static, str> {
    match layer {
        "steam" => Cow::Borrowed("layer off steam"),
        "eos" => Cow::Borrowed("layer off eos"),
        "galaxy" => Cow::Borrowed("layer off galaxy"),
        "photon" => Cow::Borrowed("layer off photon"),
        "playfab" => Cow::Borrowed("layer off playfab"),
        "party" => Cow::Borrowed("layer off party"),
        "ugs" => Cow::Borrowed("layer off ugs"),
        "voice" => Cow::Borrowed("layer off voice"),
        "lan" => Cow::Borrowed("layer off lan"),
        "relay" => Cow::Borrowed("layer off relay"),
        "saves" => Cow::Borrowed("layer off saves"),
        "xbox" => Cow::Borrowed("layer off xbox"),
        "discord" => Cow::Borrowed("layer off discord"),
        "vivox" => Cow::Borrowed("layer off vivox"),
        "agora" => Cow::Borrowed("layer off agora"),
        "odin" => Cow::Borrowed("layer off odin"),
        "nakama" => Cow::Borrowed("layer off nakama"),
        other => Cow::Owned(format!("layer off {other}")),
    }
}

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
                id: layer_off_row_id(l),
                ..Row::info(title, detail).icon(Icon::Warning, Tone::Warn)
            }
        }));
        rows
    }

    /// Zero-allocation counterpart to [`Self::problems`].
    pub(crate) fn has_problems(&self) -> bool {
        self.firewall.is_some()
            || self.state.lan_unreachable.is_some_and(|n| n > 0)
            || self.state.other_version > 0
            || !self.state.layers_off.is_empty()
    }

    /// The tabs: Players and Network, with Split screen first in a split-screen session
    /// of two or more players.
    pub(super) fn tabs(&self) -> &'static [Page] {
        const SPLIT_TABS: &[Page] = &[Page::SplitScreen, Page::Players, Page::Network];
        const BASE_TABS: &[Page] = &[Page::Players, Page::Network];
        if self.split() { SPLIT_TABS } else { BASE_TABS }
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
        let mut detail = String::new();
        for (i, (_, n, owner)) in l.members.iter().enumerate() {
            if i > 0 {
                detail.push_str(", ");
            }
            if *owner {
                detail.push_str(&t!("overlay.host_name", name = n));
            } else {
                detail.push_str(n);
            }
        }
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
        Row::action(title, detail, Action::CopyCode, t!("overlay.copy_code"))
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
            text.push_str("  \u{b7}  ");
            text.push_str(kind);
        }
        Some(text)
    }

    fn internet_peer(&self, p: &Peer) -> Option<&(String, Option<u64>, u64, String, bool)> {
        if !(p.public() || p.via == "room") {
            return None;
        }
        // `NetInfo::peers` only carries `(name, rtt_ms, resent, address, ipv6)` on the wire
        // with no unique peer ID, so lookup keys on display name to avoid breaking the wire format.
        self.state
            .internet
            .iter()
            .filter(|n| n.mode == p.via)
            .flat_map(|n| &n.peers)
            .find(|x| x.0 == p.name)
    }

    fn format_ping(rtt: Option<u64>, v6: bool) -> Option<String> {
        let ping = t!("overlay.d_ping", ms = rtt?);
        Some(if v6 {
            t!("overlay.d_ipv6", ping = ping)
        } else {
            ping
        })
    }

    fn format_ip_to_type(address: &str) -> Option<String> {
        (!address.is_empty() && address != "hidden").then(|| address.to_string())
    }

    /// A player's round trip over the internet, as the hook measured it for the tunnel
    /// of that name.
    pub(super) fn ping_of(&self, p: &Peer) -> Option<String> {
        let (_, rtt, _, _, v6) = self.internet_peer(p)?;
        Self::format_ping(*rtt, *v6)
    }

    /// The stand-in or virtual LAN address a game that asks for an IP reaches an internet player at.
    pub(super) fn ip_to_type(&self, p: &Peer) -> Option<String> {
        let (.., address, _) = self.internet_peer(p)?;
        Self::format_ip_to_type(address)
    }

    /// The routable IP a player can type in-game to reach `p` (never a public internet IP).
    pub(super) fn peer_connect_ip(&self, p: &Peer) -> Option<String> {
        p.shown_ip().or_else(|| self.ip_to_type(p))
    }

    /// Direct-connect `IP:port` (when a trusted listening port is published) or bare `IP`.
    pub(super) fn peer_connect_addr(&self, p: &Peer) -> Option<String> {
        self.peer_connect_ip(p).map(|ip| p.connect_addr(&ip))
    }

    /// A player's line under their name: what they're doing, where they play from, their
    /// routable IP (if any), their ping over the internet, and a different version of the game.
    pub(super) fn peer_detail(&self, p: &Peer) -> String {
        let mut out = String::with_capacity(64);
        let push_sep = |buf: &mut String, part: &str| {
            if !part.is_empty() {
                if !buf.is_empty() {
                    buf.push_str("  \u{b7}  ");
                }
                buf.push_str(part);
            }
        };
        if p.server {
            push_sep(&mut out, t!("overlay.dedicated_server"));
        } else if p.with_me {
            push_sep(&mut out, t!("overlay.in_your_lobby"));
        } else if p.status.is_empty() {
            push_sep(&mut out, t!("overlay.playing"));
        } else {
            push_sep(&mut out, &p.status);
        }
        let inet = self.internet_peer(p);
        if p.public() {
            push_sep(&mut out, t!("overlay.public_player"));
            if let Some((.., address, _)) = inet
                && !address.is_empty()
                && address != "hidden"
            {
                push_sep(&mut out, address);
            }
        } else if p.via == "room" {
            push_sep(&mut out, t!("overlay.your_room"));
            if let Some((.., address, _)) = inet
                && !address.is_empty()
                && address != "hidden"
            {
                push_sep(&mut out, address);
            }
        } else if let Some(ip) = p.shown_ip() {
            push_sep(&mut out, &ip);
        }
        if let Some((_, rtt, _, _, v6)) = inet
            && let Some(ping) = Self::format_ping(*rtt, *v6)
        {
            push_sep(&mut out, &ping);
        }
        if !p.same_build && !p.server {
            push_sep(&mut out, t!("overlay.other_version"));
        }
        out
    }

    /// A player's one row, with the same buttons wherever it is: A does the likely thing
    /// (join them; copy their IP in Official Servers mode; invite them when the game asked;
    /// their voice once they're with you), X invites them here, Y their details.
    pub(super) fn peer_row(&self, i: usize) -> Row {
        let st = &self.state;
        let Some(p) = st.peers.get(i) else {
            return Row::info("", "");
        };
        let (name, detail) = (p.name.clone(), self.peer_detail(p));
        let details = (Action::Profile(i), t!("overlay.details"));
        let has_connect_addr = self.peer_connect_addr(p).is_some();
        let r = if p.server {
            // Join asks the game to join the server (the hook's steamgs.rs).
            let r = Row::action(name, detail, Action::Join(i), t!("overlay.join"));
            let r = if has_connect_addr {
                r.second(Action::CopyPeerIp(i), t!("overlay.copy_ip"))
            } else {
                r
            };
            if p.public() {
                r.third(details.0, details.1)
            } else {
                r
            }
        } else if st.official_servers {
            if has_connect_addr {
                Row::action(name, detail, Action::CopyPeerIp(i), t!("overlay.copy_ip"))
                    .third(details.0, details.1)
            } else {
                Row::action(name, detail, details.0, details.1)
            }
        } else if self.invite_mode() {
            Row::action(name, detail, Action::Invite(i), t!("overlay.invite"))
                .third(details.0, details.1)
        } else if p.with_me && st.voice.in_use {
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
            } else if has_connect_addr {
                r.second(Action::CopyPeerIp(i), t!("overlay.copy_ip"))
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
            id: Cow::Owned(format!("peer {}", p.id)),
            ..r.icon(icon, if p.with_me { Tone::Good } else { Tone::Plain })
        }
    }

    /// Players: what keeps them out, what there is to do now (a room code, inviting
    /// everyone, undoing a block, your microphone), then everyone once: invites first,
    /// then this PC's other copies, your network, the internet, dedicated servers.
    pub(super) fn player_rows_into(&self, rows: &mut Vec<Row>, now: std::time::Instant) {
        let st = &self.state;
        let in_real_lobby = st.lobby.as_ref().is_some_and(|l| l.kind != "photon.room");
        rows.extend(self.alert());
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
            && now.saturating_duration_since(*at) < BLOCK_UNDO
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
        if st.voice.in_use {
            rows.push(
                Row::toggle(
                    t!("overlay.mic"),
                    t!("overlay.mic_detail"),
                    st.voice.mic_on,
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
                let detail = from.and_then(|i| st.peers.get(i)).map_or_else(
                    || t!("overlay.invite_answer").to_string(),
                    |p| self.peer_detail(p),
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
                id: Cow::Owned(format!("invite {}", inv.id)),
                ..row.icon(Icon::Bell, Tone::Good)
            });
        }
        // Typing a copied room code isn't relevant while inviting friends or while
        // already in a real SDK lobby, and sits below waiting invites so accepting an
        // invite or received code comes first.
        if st.codes && !self.invite_mode() && !in_real_lobby {
            rows.push(self.paste_row());
        }
        type PeerGroup<'a> = (&'a str, fn(&Peer) -> bool);
        let groups: [PeerGroup<'_>; 4] = [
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
            let mut header_shown = false;
            for (i, p) in st.peers.iter().enumerate() {
                if belongs(p) && !listed.contains(&i) && !(p.server && self.invite_mode()) {
                    if !header_shown {
                        rows.push(Row::header(title));
                        header_shown = true;
                    }
                    rows.push(self.peer_row(i));
                }
            }
        }
        if st.peers.is_empty() && st.pending.is_empty() {
            rows.push(Row::info(
                t!("overlay.no_players"),
                t!("overlay.no_players_detail"),
            ));
        }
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
            id: Cow::Borrowed("game_audio"),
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
            id: Cow::Borrowed("full_menu"),
            ..Row::action(
                t!("overlay.full_menu"),
                if self.single_copy {
                    t!("overlay.full_menu_detail_single")
                } else {
                    t!("overlay.full_menu_detail")
                },
                Action::OpenFullMenu,
                t!("overlay.open"),
            )
            .icon(Icon::Grid, Tone::Plain)
        }
    }

    /// A split-screen session's players on this PC: Full Menu, Game Audio, Layout Studio,
    /// each player's controller (Swap, Free), and who has the keyboard and mouse.
    pub(super) fn split_rows_into(&self, rows: &mut Vec<Row>) {
        let Some(s) = self.seats.as_ref().filter(|s| s.players.len() > 1) else {
            return;
        };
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
                id: seat_row_id(k),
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seat_row_id_matches_format_and_borrows_static_slots() {
        for slot in 0..16 {
            let id = seat_row_id(slot);
            assert!(
                matches!(id, Cow::Borrowed(_)),
                "slot {slot} should be borrowed"
            );
            assert_eq!(id.as_ref(), format!("seat {slot}"));
        }
        let overflow = seat_row_id(16);
        assert!(matches!(overflow, Cow::Owned(_)));
        assert_eq!(overflow.as_ref(), "seat 16");
    }

    #[test]
    fn layer_off_row_id_matches_format_and_borrows_known_layers() {
        for layer in [
            "steam", "eos", "galaxy", "photon", "playfab", "party", "ugs", "voice", "lan", "relay",
            "saves", "xbox", "discord", "vivox", "agora", "odin", "nakama",
        ] {
            let id = layer_off_row_id(layer);
            assert!(
                matches!(id, Cow::Borrowed(_)),
                "layer {layer} should be borrowed"
            );
            assert_eq!(id.as_ref(), format!("layer off {layer}"));
        }
        let custom = layer_off_row_id("custom_layer");
        assert!(matches!(custom, Cow::Owned(_)));
        assert_eq!(custom.as_ref(), "layer off custom_layer");
    }
}
