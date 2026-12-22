//! LAN event handling and periodic chat inbox pumping for `ISteamMatchmaking`.

use std::time::Instant;

use peerparty_core::{Event, JoinResult, Lobby, MemberStatus, PeerId};

use super::{
    CHAT_MAX, CHAT_SOCKET, DISCONNECTED, ENTER_DOESNT_EXIST, ENTER_ERROR, ENTER_FULL,
    ENTER_NOT_ALLOWED, ENTER_SUCCESS, ENTERED, KEY_SERVER, KICKED, LEFT, LOBBY_CHAT_UPDATE,
    LOBBY_GAME_CREATED, LOBBY_KICKED, LOBBY_MATCH_LIST, LobbyChatUpdateT, LobbyGameCreatedT,
    LobbyKickedT, LobbyMatchListT, STATE, add_chat, core_id, data_update, enter_result,
    finish_search, forget_lobby, lan, leave_other_regular, note_latest, parse_server, remember,
    steam_lobby, text,
};
use crate::log;
use crate::steam::lan::{bytes, publish_presence, steam_id};

/// Resolves a lobby's advertised game server IPv4 address for a remote member (`l.owner != me`)
/// so both `GetLobbyGameServer` and `LobbyGameCreated_t` hand the game a reachable address.
pub(super) fn resolve_server_ip_for_lobby(l: &Lobby, raw_ip: u32, port: u16) -> u32 {
    if port == 0 {
        return raw_ip;
    }
    let Some(lan) = lan() else {
        return raw_ip;
    };
    if l.owner == lan.me() {
        return raw_ip;
    }
    let owner_vlan_ip = crate::net::vlan::active()
        .then(|| crate::net::vlan::vlan_ip_for_peer(l.owner))
        .flatten();
    resolve_lobby_game_server_ip(
        raw_ip,
        port,
        false,
        owner_vlan_ip,
        lan.peer_ip(l.owner),
        lan.game_address(l.owner),
    )
}

// ---- LAN events -> Steam callbacks ----

fn chat_update(lobby: u64, changed: u64, making_change: u64, state: u32) {
    crate::log::throttled_key(
        ("steam-lan chat update", &lobby, &changed, &state),
        2,
        |n| {
            log!(
                "steam-lan LobbyChatUpdate lobby {lobby}: {changed} (by {making_change}) state {state:#x} n={n}"
            )
        },
    );
    crate::steam::inject(
        LOBBY_CHAT_UPDATE,
        bytes(&LobbyChatUpdateT {
            lobby,
            changed,
            making_change,
            state,
        }),
    );
}

/// Runs from the game's Steam dispatch before events: lobby chat that arrived, from
/// members of lobbies we're in (lobbychat.rs).
pub fn tick() {
    let Some(lan) = lan() else { return };
    let mut fresh = Vec::new();
    while let Some(mut p) = lan.receive_where(None, |s| s.starts_with(CHAT_SOCKET)) {
        if let Ok(lobby) = p.socket[CHAT_SOCKET.len()..].parse::<u64>() {
            crate::steam::lan::ids_in(p.peer, &mut p.data);
            fresh.push((lobby, p.peer, p.data));
        }
    }
    let mut inbox =
        std::mem::take(&mut crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").chat_inbox);
    let me = lan.me();
    let heard = inbox.sort(fresh, Instant::now(), CHAT_MAX, |lobby, who| {
        lan.lobby(&core_id(lobby))
            .is_some_and(|l| l.member(me).is_some() && l.member(who).is_some())
    });
    crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").chat_inbox = inbox;
    for (lobby, who, data) in heard {
        add_chat(lobby, steam_id(who), data);
    }
}

pub fn on_event(ev: &Event) {
    let Some(lan) = lan() else { return };
    match ev {
        Event::ChanRequest { peer, socket } if socket.starts_with(CHAT_SOCKET) => {
            lan.accept(*peer, socket);
        }
        Event::SearchDone { search, results } => {
            let mine = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                .search
                .as_ref()
                .is_some_and(|(s, _, _)| s == search);
            if mine {
                let (call, count) = finish_search(results);
                log!("steam-lan RequestLobbyList found {count}");
                let r = bytes(&LobbyMatchListT { count });
                crate::steam::complete(call, LOBBY_MATCH_LIST, r.clone());
                crate::steam::inject(LOBBY_MATCH_LIST, r);
                return;
            }
            let wanted = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                .data_requests
                .remove(search);
            if let Some(lobby) = wanted {
                let found = results.iter().find(|l| steam_lobby(&l.id) == Some(lobby));
                if let Some(l) = found {
                    remember(l);
                }
                data_update(lobby, lobby, found.is_some());
            }
        }
        Event::JoinDone {
            lobby: core,
            result,
        } => {
            let Some(lobby) = steam_lobby(core) else {
                return;
            };
            let call = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                .joins
                .remove(core)
                .unwrap_or(0);
            let response = match result {
                JoinResult::Ok => ENTER_SUCCESS,
                JoinResult::Full => ENTER_FULL,
                JoinResult::NotFound | JoinResult::TimedOut => ENTER_DOESNT_EXIST,
                JoinResult::NotAllowed => ENTER_NOT_ALLOWED,
                #[expect(
                    unreachable_patterns,
                    reason = "fallback for future JoinResult variants"
                )]
                _ => ENTER_ERROR,
            };
            log!("steam-lan JoinLobby {lobby} done: {result:?}");
            if matches!(result, JoinResult::Ok) {
                let roster: Vec<PeerId> = lan
                    .lobby(core)
                    .map(|l| l.members.iter().map(|m| m.id).collect())
                    .unwrap_or_default();
                if !crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").begin_join_enter(
                    lobby,
                    call,
                    lan.me(),
                    roster,
                ) {
                    log!(
                        "steam-lan JoinLobby {lobby}: waiting for initial roster before LobbyEnter"
                    );
                    return;
                }
                note_latest(lobby);
                leave_other_regular(lobby);
            }
            enter_result(lobby, call, response);
        }
        Event::LobbyUpdated { lobby: core } => {
            let Some(lobby) = steam_lobby(core) else {
                return;
            };
            if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").is_pending_enter(lobby) {
                let roster: Vec<PeerId> = lan
                    .lobby(core)
                    .map(|l| l.members.iter().map(|m| m.id).collect())
                    .unwrap_or_default();
                if let Some(call) = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                    .finish_pending_enter(lobby, lan.me(), roster.iter().copied())
                {
                    log!(
                        "steam-lan JoinLobby {lobby}: initial roster ready ({} member(s)); delivering LobbyEnter",
                        roster.len()
                    );
                    note_latest(lobby);
                    leave_other_regular(lobby);
                    enter_result(lobby, call, ENTER_SUCCESS);
                } else {
                    return;
                }
            }
            data_update(lobby, lobby, true);
            // A game server the owner announced since we last looked.
            let Some(l) = lan.lobby(core) else { return };
            if let Some(v) = text(&l, KEY_SERVER) {
                let new = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                    .servers
                    .insert(lobby, v.clone())
                    .as_ref()
                    != Some(&v);
                if let (true, Some((raw_ip, port, server))) = (new, parse_server(&v)) {
                    let ip = resolve_server_ip_for_lobby(&l, raw_ip, port);
                    crate::steam::inject(
                        LOBBY_GAME_CREATED,
                        bytes(&LobbyGameCreatedT {
                            lobby,
                            server,
                            ip,
                            port,
                        }),
                    );
                }
            }
        }
        Event::MemberUpdated {
            lobby: core,
            member,
        } => {
            let Some(lobby) = steam_lobby(core) else {
                return;
            };
            if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").is_pending_enter(lobby) {
                return;
            }
            data_update(lobby, steam_id(*member), true);
        }
        Event::MemberStatus {
            lobby: core,
            member,
            status,
        } => {
            let Some(lobby) = steam_lobby(core) else {
                return;
            };
            let who = steam_id(*member);
            let owner = lan.lobby(core).map_or(who, |l| steam_id(l.owner));
            match status {
                MemberStatus::Joined => {
                    if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").is_pending_enter(lobby) {
                        let roster: Vec<PeerId> = lan
                            .lobby(core)
                            .map(|l| l.members.iter().map(|m| m.id).collect())
                            .unwrap_or_default();
                        if let Some(call) = crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                            .finish_pending_enter(lobby, lan.me(), roster.iter().copied())
                        {
                            log!(
                                "steam-lan JoinLobby {lobby}: initial roster ready ({} member(s)); delivering LobbyEnter",
                                roster.len()
                            );
                            note_latest(lobby);
                            leave_other_regular(lobby);
                            enter_result(lobby, call, ENTER_SUCCESS);
                            return;
                        }
                    }
                    if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s").on_member_joined(
                        lobby,
                        lan.me(),
                        *member,
                    ) {
                        chat_update(lobby, who, who, ENTERED);
                    }
                }
                MemberStatus::Left if *member == lan.me() => {
                    if let Some(call) = forget_lobby(lobby) {
                        enter_result(lobby, call, ENTER_DOESNT_EXIST);
                        return;
                    }
                    chat_update(lobby, who, who, LEFT);
                    publish_presence();
                }
                MemberStatus::Left => {
                    if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                        .on_member_left(lobby, *member)
                    {
                        chat_update(lobby, who, who, LEFT);
                    }
                }
                MemberStatus::Disconnected if *member == lan.me() => {
                    if let Some(call) = forget_lobby(lobby) {
                        enter_result(lobby, call, ENTER_DOESNT_EXIST);
                        return;
                    }
                    chat_update(lobby, who, who, DISCONNECTED);
                    publish_presence();
                }
                MemberStatus::Disconnected => {
                    if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                        .on_member_left(lobby, *member)
                    {
                        chat_update(lobby, who, who, DISCONNECTED);
                    }
                }
                MemberStatus::Kicked if *member == lan.me() => {
                    if let Some(call) = forget_lobby(lobby) {
                        enter_result(lobby, call, ENTER_NOT_ALLOWED);
                        return;
                    }
                    crate::steam::inject(
                        LOBBY_KICKED,
                        bytes(&LobbyKickedT {
                            lobby,
                            admin: owner,
                            disconnected: 0,
                        }),
                    );
                    publish_presence();
                }
                MemberStatus::Kicked => {
                    if crate::steam::lock_sdk(&STATE.inner, "steam.mm.s")
                        .on_member_left(lobby, *member)
                    {
                        chat_update(lobby, who, owner, KICKED);
                    }
                }
                MemberStatus::Promoted => {}
                MemberStatus::Closed => {
                    if let Some(call) = forget_lobby(lobby) {
                        enter_result(lobby, call, ENTER_DOESNT_EXIST);
                        return;
                    }
                    crate::steam::inject(
                        LOBBY_KICKED,
                        bytes(&LobbyKickedT {
                            lobby,
                            admin: 0,
                            disconnected: 1,
                        }),
                    );
                    publish_presence();
                }
            }
            data_update(lobby, lobby, true);
        }
        _ => {}
    }
}

pub(super) fn resolve_lobby_game_server_ip(
    advertised_ip: u32,
    port: u16,
    is_own_lobby: bool,
    owner_vlan_ip: Option<std::net::Ipv4Addr>,
    owner_peer_ip: Option<std::net::IpAddr>,
    owner_game_address: Option<std::net::IpAddr>,
) -> u32 {
    if port == 0 || is_own_lobby {
        return advertised_ip;
    }
    if let Some(vip) = owner_vlan_ip {
        return u32::from(vip);
    }
    let rewrite = advertised_ip == 0
        || std::net::Ipv4Addr::from(advertised_ip).is_loopback()
        || peerparty_core::fwd::is_vlan_ip(std::net::Ipv4Addr::from(advertised_ip))
        || matches!(
            owner_peer_ip,
            Some(std::net::IpAddr::V4(ip)) if peerparty_core::fwd::is_stand_in(ip)
        );
    if rewrite && let Some(std::net::IpAddr::V4(v4)) = owner_game_address {
        return u32::from(v4);
    }
    advertised_ip
}
