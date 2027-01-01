use std::time::Instant;

use peerparty_protocol::ipc::HostMsg;

use super::Overlay;
use crate::{
    Action, BLOCK_ARMED, BLOCK_UNDO, BlockState, Cmd, Page, PageRef, Row, Tone, sdk_label,
};
use peerparty_input::pad::Style;
use peerparty_rt::store::Prefs;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;

impl Overlay {
    /// Network: this PC's own IP & problems (the firewall fixed here), the home network,
    /// internet play and its switch.
    pub(super) fn network_rows_into(&self, rows: &mut Vec<Row>) {
        let st = &self.state;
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
    }

    /// Connection details: per kind of internet play, the router, port forwarding and
    /// finding players; and the game's services PeerParty answers for. Each player's
    /// ping is on their own row and page.
    pub(super) fn details_rows_into(&self, rows: &mut Vec<Row>) {
        let st = &self.state;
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
            let mut labels = String::new();
            for (i, s) in st.sdks.iter().enumerate() {
                if i > 0 {
                    labels.push_str(", ");
                }
                labels.push_str(sdk_label(s));
            }
            rows.push(Row::info(labels, "").icon(Icon::Link, Tone::Plain));
        }
        rows.push(Row::note(t!("overlay.no_addresses")));
    }

    /// One player's page: who and where they are, how they're connected, and only what
    /// can be done with them (no Invite or Join once they're with you, no Invite for a
    /// server or where the game can't).
    pub(super) fn profile_rows_into(&self, id: &str, rows: &mut Vec<Row>, now: Instant) {
        let st = &self.state;
        let Some((i, p)) = st.peers.iter().enumerate().find(|(_, p)| p.id == id) else {
            rows.push(Row::info(t!("overlay.left"), ""));
            return;
        };
        rows.push(Row::info(p.name.clone(), self.peer_detail(p)));
        let mut conn = p.connection();
        if let Some(ping) = self.ping_of(p) {
            conn.push_str("  \u{b7}  ");
            conn.push_str(&ping);
        }
        if let Some(ip) = self.ip_to_type(p) {
            conn.push_str(&t!("overlay.d_ip_to_type", ip = ip));
        }
        rows.push(Row::info(t!("overlay.connection"), conn));
        if st.voice.in_use && !p.server {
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
            && let Some(addr) = self.peer_connect_addr(p)
        {
            let detail = if p.ports.len() > 1
                && let Some(summary) = p.ports_summary()
            {
                format!(
                    "{} · {}",
                    t!("overlay.peer_ip_detail"),
                    t!("overlay.open_ports", ports = summary)
                )
            } else {
                t!("overlay.peer_ip_detail").to_string()
            };
            rows.push(
                Row::action(
                    t!("overlay.peer_ip", ip = addr),
                    detail,
                    Action::CopyPeerIp(i),
                    t!("overlay.copy_ip"),
                )
                .icon(Icon::Link, Tone::Plain),
            );
        }
        if p.public() {
            let armed = matches!(&self.block_state, BlockState::Armed { id, at } if id == &p.id && now.saturating_duration_since(*at) < BLOCK_ARMED);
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
                id: std::borrow::Cow::Borrowed("block"),
                ..row.icon(Icon::Shield, Tone::Warn)
            });
        }
    }

    pub(crate) fn rows_into_at(&self, out: &mut Vec<Row>, now: Instant) {
        out.clear();
        match &self.page {
            Page::SplitScreen => self.split_rows_into(out),
            Page::Players => self.player_rows_into(out, now),
            Page::Network => self.network_rows_into(out),
            Page::Details => self.details_rows_into(out),
            Page::Profile(id) => self.profile_rows_into(id, out, now),
        }
    }

    #[cfg(test)]
    pub(crate) fn rows(&self) -> Vec<Row> {
        let mut out = Vec::new();
        self.rows_into_at(&mut out, Instant::now());
        out
    }

    pub(crate) fn act(&mut self, a: Action, prefs: &mut Prefs, out: &mut Vec<Cmd>) {
        let st = &self.state;
        let msg = Cmd::Hook;
        match a {
            Action::InviteAll => out.push(msg(HostMsg::Invite { to: None })),
            Action::CopyCode => {
                if let Some(l) = st.lobby.as_ref().filter(|l| l.kind == "photon.room") {
                    out.push(msg(HostMsg::Copy { text: l.id.clone() }));
                }
            }
            Action::CopyMyIp | Action::CopyMyStandIn | Action::CopyPeerIp(_) => {
                let ip = match a {
                    Action::CopyMyIp => (!st.me_ip.is_empty()).then(|| st.me_ip.clone()),
                    Action::CopyMyStandIn => {
                        (!st.me_stand_in.is_empty()).then(|| st.me_stand_in.clone())
                    }
                    Action::CopyPeerIp(i) => {
                        st.peers.get(i).and_then(|p| self.peer_connect_addr(p))
                    }
                    _ => None,
                };
                if let Some(ip) = ip {
                    out.push(msg(HostMsg::Copy { text: ip.clone() }));
                    self.notice = Some((
                        t!("overlay.copied_ip", ip = ip),
                        Instant::now() + std::time::Duration::from_secs(3),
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
                let on = !self.state.voice.mic_on;
                self.state.voice.mic_on = on;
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

    pub(crate) fn glyph_style(&self, prefs: &Prefs) -> Style {
        match prefs.glyphs.as_str() {
            "xbox" => Style::Xbox,
            "playstation" => Style::PlayStation,
            "nintendo" => Style::Nintendo,
            _ => self.style,
        }
    }

    /// Where B goes from a page: a sub-page back to its tab, a tab closes.
    pub(crate) fn parent(&self) -> Option<Page> {
        match self.page {
            Page::Profile(_) => Some(Page::Players),
            Page::Details => Some(Page::Network),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GameState;

    #[test]
    fn block_undo_and_armed_respect_explicit_now() {
        let mut o = Overlay::new("Sample".into());
        let at = Instant::now();
        o.block_state = BlockState::Blocked {
            id: "p1".into(),
            name: "Player 1".into(),
            at,
        };
        let mut rows = Vec::new();
        o.rows_into_at(&mut rows, at);
        assert!(rows.iter().any(|r| r.main == Action::Unblock));
        o.rows_into_at(&mut rows, at + BLOCK_UNDO);
        assert!(!rows.iter().any(|r| r.main == Action::Unblock));

        let st = GameState::from_json(&serde_json::json!({
            "t": "state",
            "me": {"id": "me", "name": "Me"},
            "peers": [{"id": "p1", "name": "Player 1", "via": "public", "same_build": true}]
        }));
        o.state = st;
        o.page = Page::Profile("p1".into());
        o.block_state = BlockState::Armed {
            id: "p1".into(),
            at,
        };
        o.rows_into_at(&mut rows, at);
        assert!(
            rows.iter()
                .any(|r| r.id == "block" && r.main_label == t!("overlay.block_again"))
        );
        o.rows_into_at(&mut rows, at + BLOCK_ARMED);
        assert!(
            rows.iter()
                .any(|r| r.id == "block" && r.main_label == t!("overlay.block_button"))
        );
    }
}
