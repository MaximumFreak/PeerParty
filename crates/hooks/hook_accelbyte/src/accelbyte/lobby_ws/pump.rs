//! Background `Front::AccelByte` LAN event, packet, and Match2 matchmaking pump.

use std::sync::OnceLock;
use std::time::Instant;

use peerparty_core::{
    Attr, Event, JoinResult, Lan, Lobby, Member, MemberStatus, PeerId, Permission, Query, Value,
};

use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::uuid;
use crate::util::json::Json;
use crate::util::time::now_iso;

use super::super::auth::{active_namespace, peer_user_id};
use super::super::{CHAT_SOCK, GAME_SESSION_NS, MM_NS, NOTIF_SOCK, PARTY_NS, SIG_SOCK};
use super::{
    MAX_PENDING_SEARCHES, MAX_RELAY_PAYLOAD, MM_LEAVE_GRACE, MM_POLL_EVERY, MatchTicket, PUMP_POLL,
    broadcast_raw, encode_lobby_message, generate_join_code, note_joined_lobby, push_message_notif,
    searches, state,
};

/// Ensures the background `Front::AccelByte` LAN pump thread is running.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        crate::net::subscribe(Front::AccelByte);
        if let Err(e) = std::thread::Builder::new()
            .name("peerparty-accelbyte-pump".into())
            .spawn(pump_loop)
        {
            crate::log!("accelbyte: could not start event pump: {e}");
        }
    });
}

fn pump_loop() {
    let mut last_mm_poll = Instant::now();
    loop {
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::AccelByte) {
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) =
                lan.receive_where(None, |s| s == CHAT_SOCK || s == SIG_SOCK || s == NOTIF_SOCK)
            {
                handle_lan_packet(pkt.peer, &pkt.socket, &pkt.data);
            }

            // Flush expired matched MM_NS lobbies outside any SdkState lock.
            let due_leaves: Vec<String> = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                st.take_due_mm_leaves(Instant::now())
            };
            for lid in due_leaves {
                let _ = lan.leave(&lid);
            }

            // Periodically poll MM_NS while Match2 tickets are open.
            if last_mm_poll.elapsed() >= MM_POLL_EVERY {
                last_mm_poll = Instant::now();
                let has_open_ticket = {
                    let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                    st.tickets.values().any(|t| t.matched_session_id.is_none())
                };
                if has_open_ticket {
                    let sid = lan.search(Query::new(MM_NS));
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                    if st.mm_searches.len() < MAX_PENDING_SEARCHES {
                        st.mm_searches.insert(sid);
                    }
                }
            }
        }
        crate::net::wait_events(Front::AccelByte, PUMP_POLL);
    }
}

pub(super) fn party_member_notif_kind(status: MemberStatus) -> Option<&'static str> {
    match status {
        MemberStatus::Joined => Some("partyJoinNotif"),
        MemberStatus::Left | MemberStatus::Disconnected | MemberStatus::Kicked => {
            Some("partyLeaveNotif")
        }
        MemberStatus::Closed | MemberStatus::Promoted => None,
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == CHAT_SOCK || socket == SIG_SOCK || socket == NOTIF_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::JoinDone { lobby, result } => {
            let waiters = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                st.join_waiter_order.retain(|k| k != &lobby);
                st.join_waiters.remove(&lobby)
            };
            if let Some(list) = waiters {
                for (_, tx) in list {
                    let _ = tx.send(result);
                }
            }
            if result == JoinResult::Ok {
                notify_lobby_updated(lan, &lobby);
            }
        }
        Event::SearchDone { search, results } => {
            let is_mm = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                st.mm_searches.remove(&search)
            };
            if is_mm {
                try_complete_matchmaking(lan, &results);
            } else {
                searches().complete(search, results);
            }
        }
        Event::LobbyUpdated { lobby } => {
            notify_lobby_updated(lan, &lobby);
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => {
            notify_lobby_updated(lan, &lobby);
            let uid = peer_user_id(member);
            let is_ws_party = {
                let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                st.ws_party_id.as_deref() == Some(lobby.as_str())
            };
            if is_ws_party && let Some(kind) = party_member_notif_kind(status) {
                let msg = encode_lobby_message(&[("type", kind), ("userId", &uid)]);
                broadcast_raw(msg);
            }
        }
        Event::PeerJoined(peer) | Event::PresenceChanged(peer) => {
            let uid = peer_user_id(peer);
            let now = now_iso();
            let msg = encode_lobby_message(&[
                ("type", "userStatusNotif"),
                ("userID", &uid),
                ("availability", "online"),
                ("activity", ""),
                ("lastSeenAt", &now),
            ]);
            broadcast_raw(msg);
        }
        Event::PeerLeft(peer) => {
            let uid = peer_user_id(peer);
            let now = now_iso();
            let msg = encode_lobby_message(&[
                ("type", "userStatusNotif"),
                ("userID", &uid),
                ("availability", "offline"),
                ("activity", ""),
                ("lastSeenAt", &now),
            ]);
            broadcast_raw(msg);
        }
        _ => {}
    }
}

fn notify_lobby_updated(lan: &Lan, lobby_id: &str) {
    let Some(lobby) = lan.lobby(lobby_id) else {
        return;
    };
    let ns = active_namespace();
    if lobby.namespace == GAME_SESSION_NS {
        let payload = Json::obj(vec![
            ("SessionID", Json::str(&lobby.id)),
            (
                "Session",
                super::super::session::lobby_to_game_session_json(&ns, &lobby),
            ),
        ]);
        push_message_notif("OnSessionMembersChanged", &payload);
    } else if lobby.namespace == PARTY_NS {
        let payload = Json::obj(vec![
            ("PartyID", Json::str(&lobby.id)),
            (
                "Party",
                super::super::session::lobby_to_party_json(&ns, &lobby),
            ),
        ]);
        push_message_notif("OnPartyMembersChanged", &payload);
    }
}

/// Collects and truncates Match2 candidates for `ticket`, returning `None` if fewer than
/// `min_players` are present or if truncation drops the local peer `me`.
pub(super) fn select_matchmaking_peers(
    me: PeerId,
    ticket: &MatchTicket,
    found: &[Lobby],
) -> Option<Vec<(PeerId, String)>> {
    let mut peers: Vec<(PeerId, String)> = Vec::new();
    for l in found {
        if l.namespace != MM_NS {
            continue;
        }
        let pool = l
            .attr("match_pool")
            .map(|a| a.value.text())
            .unwrap_or_default();
        if pool != ticket.match_pool {
            continue;
        }
        let tid = l
            .attr("ticket_id")
            .map(|a| a.value.text())
            .unwrap_or_else(|| l.id.clone());
        if !peers.iter().any(|(p, _)| *p == l.owner) {
            peers.push((l.owner, tid));
        }
    }
    if !peers.iter().any(|(p, _)| *p == me) {
        peers.push((me, ticket.ticket_id.clone()));
    }
    if peers.len() < ticket.min_players.max(1) {
        return None;
    }
    let cap = ticket.max_players.max(2);
    if peers.len() > cap {
        peers.select_nth_unstable_by_key(cap - 1, |(p, _)| p.0);
        peers.truncate(cap);
    }
    if !peers.iter().any(|(p, _)| *p == me) {
        return None;
    }
    peers.sort_by_key(|(p, _)| p.0);
    Some(peers)
}

/// Converges Match2 tickets in `MM_NS` onto a deterministic game session lobby when
/// enough peers sharing the same `matchPool` are present.
fn try_complete_matchmaking(lan: &Lan, found: &[Lobby]) {
    let open_tickets: Vec<MatchTicket> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        st.tickets
            .values()
            .filter(|t| t.matched_session_id.is_none())
            .cloned()
            .collect()
    };
    if open_tickets.is_empty() {
        return;
    }

    let me = lan.me();

    for ticket in open_tickets {
        let Some(peers) = select_matchmaking_peers(me, &ticket, found) else {
            continue;
        };

        let mut hash_input = Vec::with_capacity(14 + ticket.match_pool.len() + peers.len() * 16);
        hash_input.extend_from_slice(b"accelbyte.mm:");
        hash_input.extend_from_slice(ticket.match_pool.as_bytes());
        hash_input.push(b':');
        for (p, _) in &peers {
            hash_input.extend_from_slice(&p.0);
        }
        let session_id =
            crate::util::encoding::hex(&crate::util::crypto::sha256(&hash_input)[..16]);
        let is_host = peers.first().is_some_and(|(p, _)| *p == me);

        // Lowest PeerId proactively creates the matched game session lobby.
        if is_host && lan.lobby(&session_id).is_none() {
            let mut lobby = Lobby::new(GAME_SESSION_NS);
            lobby.id = session_id.clone();
            lobby.owner = me;
            lobby.max_members = ticket.max_players as u32;
            lobby.permission = Permission::Public;
            lobby.join_by_id = true;
            lobby.attrs = vec![
                Attr {
                    key: "match_pool".into(),
                    value: Value::Str(ticket.match_pool.clone()),
                    public: true,
                },
                Attr {
                    key: "code".into(),
                    value: Value::Str(generate_join_code()),
                    public: true,
                },
            ];
            lobby.members = vec![Member {
                id: me,
                attrs: Vec::new(),
            }];
            if let Err(err) = lan.create_lobby(lobby) {
                crate::log!("accelbyte lobby_ws: mm create_lobby({session_id}) failed: {err:?}");
                continue;
            }
            note_joined_lobby(false, &session_id);
        }

        let matched_now = {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
            let leave_lobby = st.tickets.get_mut(&ticket.ticket_id).and_then(|t| {
                if t.matched_session_id.is_some() {
                    None
                } else {
                    t.matched_session_id = Some(session_id.clone());
                    Some(t.lobby_id.clone())
                }
            });
            if let Some(lid) = leave_lobby {
                st.schedule_mm_leave(Instant::now() + MM_LEAVE_GRACE, lid);
                true
            } else {
                false
            }
        };

        if matched_now {
            let ticket_ids: Vec<Json> = peers.iter().map(|(_, tid)| Json::str(tid)).collect();
            let match_payload = Json::obj(vec![
                ("ID", Json::str(&session_id)),
                ("MatchPool", Json::str(&ticket.match_pool)),
                ("Namespace", Json::str(&ticket.namespace)),
                ("Tickets", Json::Arr(ticket_ids)),
                ("CreatedAt", Json::str(now_iso())),
            ]);
            push_message_notif("OnMatchFound", &match_payload);

            if let Some(&(first_peer, _)) = peers.first() {
                let invite_payload = Json::obj(vec![
                    ("SessionID", Json::str(&session_id)),
                    ("SenderID", Json::str(peer_user_id(first_peer))),
                    ("Namespace", Json::str(&ticket.namespace)),
                ]);
                push_message_notif("OnSessionInvited", &invite_payload);
            }
        }
    }
}

pub(super) fn bind_notif_sender(payload: &Json, from_uid: &str) -> Option<Json> {
    let Json::Obj(mut fields) = payload.clone() else {
        return None;
    };
    fields.retain(|(k, _)| k != "SenderID" && k != "senderId");
    fields.push(("SenderID".to_string(), Json::str(from_uid)));
    Some(Json::Obj(fields))
}

pub(super) fn party_ids_for_chat(
    ws_party_id: Option<&str>,
    joined_parties: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut ids = Vec::with_capacity(usize::from(ws_party_id.is_some()) + joined_parties.len());
    if let Some(pid) = ws_party_id {
        ids.push(pid.to_string());
    }
    for pid in joined_parties {
        if ws_party_id != Some(pid.as_str()) {
            ids.push(pid.clone());
        }
    }
    ids
}

pub(super) fn peer_in_any_party(
    party_ids: &[String],
    mut is_member: impl FnMut(&str) -> bool,
) -> bool {
    party_ids.iter().any(|pid| is_member(pid))
}

fn handle_lan_packet(peer: PeerId, sock: &str, data: &[u8]) {
    if data.len() > MAX_RELAY_PAYLOAD {
        return;
    }
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    if !lan.peers().iter().any(|(p, _)| *p == peer) {
        return;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Some(json) = Json::parse(text) else {
        return;
    };
    let from_uid = peer_user_id(peer);
    match sock {
        CHAT_SOCK => {
            let kind = json.get_str("kind").unwrap_or("channel");
            let payload = json.get_str("payload").unwrap_or("");
            let received_at = now_iso();
            let id = uuid();
            match kind {
                "personal" => {
                    let msg = encode_lobby_message(&[
                        ("type", "personalChatNotif"),
                        ("id", &id),
                        ("from", &from_uid),
                        ("payload", payload),
                        ("receivedAt", &received_at),
                    ]);
                    broadcast_raw(msg);
                }
                "party" => {
                    let party_ids = {
                        let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                        party_ids_for_chat(st.ws_party_id.as_deref(), &st.joined_parties)
                    };
                    let in_party = peer_in_any_party(&party_ids, |pid| {
                        lan.lobby(pid).is_some_and(|l| l.member(peer).is_some())
                    });
                    if !in_party {
                        return;
                    }
                    let msg = encode_lobby_message(&[
                        ("type", "partyChatNotif"),
                        ("id", &id),
                        ("from", &from_uid),
                        ("payload", payload),
                        ("receivedAt", &received_at),
                    ]);
                    broadcast_raw(msg);
                }
                _ => {
                    let slug = json.get_str("channelSlug").unwrap_or("default-channel");
                    let msg = encode_lobby_message(&[
                        ("type", "channelChatNotif"),
                        ("from", &from_uid),
                        ("channelSlug", slug),
                        ("payload", payload),
                        ("sentAt", &received_at),
                    ]);
                    broadcast_raw(msg);
                }
            }
        }
        SIG_SOCK => {
            let message = json.get_str("message").unwrap_or("");
            let msg = encode_lobby_message(&[
                ("type", "signalingP2PNotif"),
                ("destinationId", &from_uid),
                ("message", message),
            ]);
            broadcast_raw(msg);
        }
        NOTIF_SOCK => {
            let topic = json.get_str("topic").unwrap_or("OnSessionInvited");
            if !matches!(topic, "OnSessionInvited" | "OnPartyInvited") {
                return;
            }
            let Some(bound) = bind_notif_sender(json.get("payload"), &from_uid) else {
                return;
            };
            push_message_notif(topic, &bound);
        }
        _ => {}
    }
}
