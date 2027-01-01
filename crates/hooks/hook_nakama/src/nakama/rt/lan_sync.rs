use peerparty_core::{Event, JoinResult, Lan, MemberStatus, PeerId};

use crate::util::encoding::base64;
use crate::util::time::now_iso;

use super::super::auth::local_username;
use super::*;

pub(super) fn presence_json(
    peer: PeerId,
    username: &str,
    session_id: &str,
    status: Option<&str>,
) -> Json {
    let mut fields = vec![
        ("user_id", Json::str(peer_uuid(peer))),
        ("session_id", Json::str(session_id)),
        ("username", Json::str(username)),
        ("persistence", Json::Bool(false)),
    ];
    if let Some(st) = status {
        fields.push(("status", Json::str(st)));
    }
    Json::obj(fields)
}

fn peer_presence_with_name(lan: &Lan, peer: PeerId, my_name: &str) -> Json {
    let owned_name;
    let name = if peer == lan.me() {
        my_name
    } else {
        owned_name = lan.peer_name(peer).unwrap_or_else(|| "Player".to_string());
        &owned_name
    };
    let status = lan.presence_value(peer, "nakama:status");
    let sid = peer_uuid(peer);
    presence_json(peer, name, &sid, status.as_deref())
}

pub(super) fn peer_presence(lan: &Lan, peer: PeerId) -> Json {
    let my_name = if peer == lan.me() {
        local_username()
    } else {
        String::new()
    };
    peer_presence_with_name(lan, peer, &my_name)
}

pub(super) use crate::util::baas::attr_str as lobby_attr_str;

pub(super) fn lobby_to_match_json(lan: &Lan, lobby: &Lobby, my_sid: &str) -> Json {
    let me = lan.me();
    let my_name = local_username();
    let label = lobby_attr_str(lobby, "label").unwrap_or("");
    let presences: Vec<Json> = lobby
        .members
        .iter()
        .map(|m| {
            if m.id == me {
                presence_json(m.id, &my_name, my_sid, None)
            } else {
                peer_presence(lan, m.id)
            }
        })
        .collect();
    let self_p = presence_json(me, &my_name, my_sid, None);
    Json::obj(vec![
        ("match_id", Json::str(&lobby.id)),
        ("authoritative", Json::Bool(false)),
        ("label", Json::str(label)),
        ("size", Json::int(presences.len() as i64)),
        ("presences", Json::Arr(presences)),
        ("self", self_p),
    ])
}

pub(super) fn lobby_to_party_json(lan: &Lan, lobby: &Lobby, my_sid: &str) -> Json {
    let me = lan.me();
    let my_name = local_username();
    let open = lobby.permission == Permission::Public;
    let label = lobby_attr_str(lobby, "label").unwrap_or("");
    let presences: Vec<Json> = lobby
        .members
        .iter()
        .map(|m| {
            if m.id == me {
                presence_json(m.id, &my_name, my_sid, None)
            } else {
                peer_presence(lan, m.id)
            }
        })
        .collect();
    let leader = if lobby.owner == me {
        presence_json(lobby.owner, &my_name, my_sid, None)
    } else {
        peer_presence(lan, lobby.owner)
    };
    let self_p = presence_json(me, &my_name, my_sid, None);
    Json::obj(vec![
        ("party_id", Json::str(&lobby.id)),
        ("open", Json::Bool(open)),
        ("max_size", Json::int(i64::from(lobby.max_members))),
        ("self", self_p),
        ("leader", leader),
        ("presences", Json::Arr(presences)),
        ("label", Json::str(label)),
    ])
}

pub(super) fn push_envelope(tx: &SyncSender<Out>, key: &str, body: Json) {
    let env = Json::obj(vec![(key, body)]).to_string();
    try_send_out(tx, Out::Text(env));
}

fn push_envelope_many<'a>(
    mut txs: impl Iterator<Item = &'a SyncSender<Out>>,
    key: &str,
    body: Json,
) {
    let Some(mut prev_tx) = txs.next() else {
        return;
    };
    let env = Json::obj(vec![(key, body)]).to_string();
    for tx in txs {
        try_send_out(prev_tx, Out::Text(env.clone()));
        prev_tx = tx;
    }
    try_send_out(prev_tx, Out::Text(env));
}

pub(super) fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == MATCH_SOCK || socket == PARTY_SOCK || socket == CHAT_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::PeerJoined(peer) | Event::PresenceChanged(peer) => {
            let pid = peer_uuid(peer);
            let pres = peer_presence(lan, peer);
            let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            for sock in sockets.values() {
                if sock.follow_all_status || sock.following_status.contains(&pid) {
                    push_envelope(
                        &sock.tx,
                        "status_presence_event",
                        Json::obj(vec![("joins", Json::Arr(vec![pres.clone()]))]),
                    );
                }
            }
        }
        Event::PeerLeft(peer) => {
            let pid = peer_uuid(peer);
            let pres = peer_presence(lan, peer);
            let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            for sock in sockets.values() {
                if sock.follow_all_status || sock.following_status.contains(&pid) {
                    push_envelope(
                        &sock.tx,
                        "status_presence_event",
                        Json::obj(vec![("leaves", Json::Arr(vec![pres.clone()]))]),
                    );
                }
            }
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => {
            let pres = peer_presence(lan, member);
            let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            for sock in sockets.values() {
                if sock.matches.contains(&lobby) {
                    let key = if status == MemberStatus::Joined {
                        "joins"
                    } else {
                        "leaves"
                    };
                    push_envelope(
                        &sock.tx,
                        "match_presence_event",
                        Json::obj(vec![
                            ("match_id", Json::str(&lobby)),
                            (key, Json::Arr(vec![pres.clone()])),
                        ]),
                    );
                }
                if sock.parties.contains(&lobby) {
                    if status == MemberStatus::Promoted {
                        push_envelope(
                            &sock.tx,
                            "party_leader",
                            Json::obj(vec![
                                ("party_id", Json::str(&lobby)),
                                ("presence", pres.clone()),
                            ]),
                        );
                    } else {
                        let key = if status == MemberStatus::Joined {
                            "joins"
                        } else {
                            "leaves"
                        };
                        push_envelope(
                            &sock.tx,
                            "party_presence_event",
                            Json::obj(vec![
                                ("party_id", Json::str(&lobby)),
                                (key, Json::Arr(vec![pres.clone()])),
                            ]),
                        );
                    }
                }
            }
        }
        Event::JoinDone { lobby, result } => {
            handle_join_done(lan, &lobby, result);
        }
        Event::SearchDone { search, results } => {
            let ns = lock_ordered(
                &state().pending_searches,
                LockLevel::SdkState,
                "nakama.rt.searches",
            )
            .remove(&search);
            match ns {
                Some(MATCH_NS) => {
                    *lock_ordered(
                        &state().known_matches,
                        LockLevel::SdkState,
                        "nakama.rt.matches",
                    ) = results;
                }
                Some(PARTY_NS) => {
                    *lock_ordered(
                        &state().known_parties,
                        LockLevel::SdkState,
                        "nakama.rt.parties",
                    ) = results;
                }
                Some(MM_NS) => {
                    try_complete_matchmaking(lan, &results);
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn handle_join_done(lan: &Lan, lobby_id: &str, result: JoinResult) {
    let waiters = lock_ordered(
        &state().pending_joins,
        LockLevel::SdkState,
        "nakama.rt.joins",
    )
    .remove(lobby_id)
    .unwrap_or_default();
    if waiters.is_empty() {
        return;
    }

    if result == JoinResult::Ok
        && let Some(lobby) = lan.lobby(lobby_id)
    {
        let mut replies: Vec<(u64, bool, String)> = Vec::with_capacity(waiters.len());
        for w in waiters {
            let (is_party, reply) = match w.kind {
                JoinKind::Match { .. } => (
                    false,
                    reply_with(
                        w.cid.as_deref(),
                        Some(("match", lobby_to_match_json(lan, &lobby, &w.session_id))),
                    ),
                ),
                JoinKind::Party => (
                    true,
                    reply_with(
                        w.cid.as_deref(),
                        Some(("party", lobby_to_party_json(lan, &lobby, &w.session_id))),
                    ),
                ),
            };
            replies.push((w.conn_id, is_party, reply));
        }
        let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        for (conn_id, is_party, reply) in replies {
            if let Some(s) = sockets.get_mut(&conn_id) {
                let set = if is_party {
                    &mut s.parties
                } else {
                    &mut s.matches
                };
                if set.len() < MAX_PER_SOCKET {
                    set.insert(lobby.id.clone());
                }
                try_send_out(&s.tx, Out::Text(reply));
            }
        }
        return;
    }

    let wants_create = result == JoinResult::NotFound
        && waiters.iter().any(|w| {
            matches!(
                w.kind,
                JoinKind::Match {
                    create_on_not_found: true
                }
            )
        });
    let created_match = if wants_create {
        let fresh = make_lobby(
            lobby_id.into(),
            MATCH_NS,
            lan.me(),
            64,
            Permission::Public,
            "",
        );
        match lan.create_lobby(fresh) {
            Ok(l) => Some(l),
            Err(_) => lan.lobby(lobby_id),
        }
    } else {
        None
    };

    let mut replies: Vec<(u64, Option<String>, String)> = Vec::with_capacity(waiters.len());
    for w in waiters {
        match w.kind {
            JoinKind::Match {
                create_on_not_found: true,
            } if created_match.is_some() => {
                if let Some(ref lobby) = created_match {
                    let reply = reply_with(
                        w.cid.as_deref(),
                        Some(("match", lobby_to_match_json(lan, lobby, &w.session_id))),
                    );
                    replies.push((w.conn_id, Some(lobby.id.clone()), reply));
                }
            }
            JoinKind::Match { .. } => {
                replies.push((
                    w.conn_id,
                    None,
                    error_reply(w.cid.as_deref(), 4, "match not found"),
                ));
            }
            JoinKind::Party => {
                replies.push((
                    w.conn_id,
                    None,
                    error_reply(w.cid.as_deref(), 4, "party not found"),
                ));
            }
        }
    }
    let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
    for (conn_id, joined_match, reply) in replies {
        if let Some(s) = sockets.get_mut(&conn_id) {
            if let Some(mid) = joined_match
                && s.matches.len() < MAX_PER_SOCKET
            {
                s.matches.insert(mid);
            }
            try_send_out(&s.tx, Out::Text(reply));
        }
    }
}

pub(super) fn build_matchmaker_matched(
    ticket: &str,
    token: &str,
    users: Vec<Json>,
    self_user: Json,
) -> Json {
    // Nakama's MatchmakerMatched uses `oneof id { match_id; token; }`: relayed matches set
    // only `token` so strict protojson decoders never reject a duplicate oneof arm.
    Json::obj(vec![
        ("ticket", Json::str(ticket)),
        ("token", Json::str(token)),
        ("users", Json::Arr(users)),
        ("self", self_user),
    ])
}

const SMALL_CANDIDATE_DEDUP_LIMIT: usize = 16;

pub(super) fn collect_matchmaker_candidates(
    me: PeerId,
    ticket_lobby_id: &str,
    ticket_query: &str,
    found: &[Lobby],
) -> Vec<(PeerId, String)> {
    let mut candidates: Vec<(PeerId, String)> = Vec::new();
    candidates.push((me, ticket_lobby_id.to_owned()));
    let mut seen: Option<HashSet<PeerId>> =
        (found.len() > SMALL_CANDIDATE_DEDUP_LIMIT).then(|| {
            let mut set = HashSet::with_capacity(found.len() + 1);
            set.insert(me);
            set
        });
    for lob in found {
        if lob.namespace != MM_NS {
            continue;
        }
        let q = lobby_attr_str(lob, "query").unwrap_or("*");
        if ticket_query != "*" && q != "*" && ticket_query != q {
            continue;
        }
        let is_new = match &mut seen {
            Some(set) => set.insert(lob.owner),
            None => !candidates.iter().any(|(p, _)| *p == lob.owner),
        };
        if is_new {
            candidates.push((lob.owner, lob.id.clone()));
        }
    }
    candidates
}

pub(super) fn select_matchmaker_candidates(
    me: PeerId,
    ticket_lobby_id: &str,
    ticket_query: &str,
    min_count: usize,
    max_count: usize,
    found: &[Lobby],
) -> Option<Vec<(PeerId, String)>> {
    let mut candidates = collect_matchmaker_candidates(me, ticket_lobby_id, ticket_query, found);
    if candidates.len() < min_count {
        return None;
    }
    candidates.sort_by_key(|(p, _)| p.0);
    candidates.truncate(max_count.max(min_count));
    if !candidates.iter().any(|(p, _)| *p == me) {
        return None;
    }
    Some(candidates)
}

pub(super) fn try_complete_matchmaking(lan: &Lan, found: &[Lobby]) {
    // Resolve local username before locking `sockets` so we never nest `nakama.profile`
    // (`LockLevel::SdkState`) inside `nakama.rt.sockets` (`LockLevel::SdkState`).
    let my_name = local_username();
    let my_pres = peer_presence_with_name(lan, lan.me(), &my_name);
    let mut matches_to_create: Vec<String> = Vec::new();
    let mut mm_to_leave: Vec<(bool, String)> = Vec::new();
    type PendingMatch = (SyncSender<Out>, String, String, Vec<(PeerId, String)>);
    let mut pending_outbound: Vec<PendingMatch> = Vec::new();

    {
        let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        for sock in sockets.values_mut() {
            let mut completed = Vec::new();
            for (idx, t) in sock.tickets.iter().enumerate() {
                // Collect all peers searching with a compatible query (including ourselves).
                let Some(candidates) = select_matchmaker_candidates(
                    lan.me(),
                    &t.lobby_id,
                    &t.query,
                    t.min_count,
                    t.max_count,
                    found,
                ) else {
                    continue;
                };
                let shared_match_id = candidates
                    .first()
                    .map(|(_, lid)| format!("{lid}.peerparty"))
                    .unwrap_or_else(|| format!("{}.peerparty", uuid()));
                if candidates.first().is_some_and(|(p, _)| *p == lan.me())
                    && !matches_to_create.contains(&shared_match_id)
                {
                    matches_to_create.push(shared_match_id.clone());
                }
                let has_remote = candidates.iter().any(|(p, _)| *p != lan.me());
                pending_outbound.push((
                    sock.tx.clone(),
                    t.ticket.clone(),
                    shared_match_id,
                    candidates,
                ));
                mm_to_leave.push((has_remote, t.lobby_id.clone()));
                completed.push(idx);
            }
            for idx in completed.into_iter().rev() {
                sock.tickets.remove(idx);
            }
        }
    }

    let outbound: Vec<(SyncSender<Out>, Json)> = pending_outbound
        .into_iter()
        .map(|(tx, ticket, shared_match_id, candidates)| {
            let users: Vec<Json> = candidates
                .iter()
                .map(|(p, _)| {
                    Json::obj(vec![
                        ("presence", peer_presence_with_name(lan, *p, &my_name)),
                        ("string_properties", Json::obj(vec![])),
                        ("numeric_properties", Json::obj(vec![])),
                    ])
                })
                .collect();
            let self_user = Json::obj(vec![
                ("presence", my_pres.clone()),
                ("string_properties", Json::obj(vec![])),
                ("numeric_properties", Json::obj(vec![])),
            ]);
            let matched = build_matchmaker_matched(&ticket, &shared_match_id, users, self_user);
            (tx, matched)
        })
        .collect();

    // Create deterministic host match lobbies before notifying sockets so remote peers
    // calling `match_join` with the token immediately find the lobby on LAN.
    for mid in matches_to_create {
        let _ = lan.create_lobby(make_lobby(
            mid,
            MATCH_NS,
            lan.me(),
            64,
            Permission::Public,
            "",
        ));
    }
    for (tx, matched) in outbound {
        push_envelope(&tx, "matchmaker_matched", matched);
    }
    let mut delayed = Vec::new();
    for (has_remote, lid) in mm_to_leave {
        if has_remote {
            delayed.push((Instant::now() + MM_LEAVE_GRACE, lid));
        } else {
            let _ = lan.leave(&lid);
        }
    }
    if !delayed.is_empty() {
        let mut dl = lock_ordered(
            &state().delayed_leaves,
            LockLevel::SdkState,
            "nakama.rt.delayed_leaves",
        );
        let room = super::MAX_DELAYED_LEAVES.saturating_sub(dl.len());
        dl.extend(delayed.into_iter().take(room));
    }
}

/// Wire format for `MATCH_SOCK`: `<match_id>\0<op_code_i64_le><reliable_u8><payload>`
pub(super) fn encode_match_packet(
    match_id: &str,
    op_code: i64,
    reliable: bool,
    payload: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(match_id.len() + 10 + payload.len());
    out.extend_from_slice(match_id.as_bytes());
    out.push(0);
    out.extend_from_slice(&op_code.to_le_bytes());
    out.push(u8::from(reliable));
    out.extend_from_slice(payload);
    out
}

pub(super) fn decode_match_packet(data: &[u8]) -> Option<(&str, i64, bool, &[u8])> {
    let nul = data.iter().position(|&b| b == 0)?;
    let match_id = std::str::from_utf8(data.get(..nul)?).ok()?;
    let rest = data.get(nul + 1..)?;
    if rest.len() < 9 {
        return None;
    }
    let op_bytes: [u8; 8] = rest.get(..8)?.try_into().ok()?;
    let op_code = i64::from_le_bytes(op_bytes);
    let reliable = *rest.get(8)? != 0;
    let payload = rest.get(9..)?;
    if payload.len() > MAX_RELAY_PAYLOAD {
        return None;
    }
    Some((match_id, op_code, reliable, payload))
}

/// Wire format for `PARTY_SOCK`: `<party_id>\0<op_code_i64_le><payload>`
pub(super) fn encode_party_packet(party_id: &str, op_code: i64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(party_id.len() + 9 + payload.len());
    out.extend_from_slice(party_id.as_bytes());
    out.push(0);
    out.extend_from_slice(&op_code.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub(super) fn decode_party_packet(data: &[u8]) -> Option<(&str, i64, &[u8])> {
    let nul = data.iter().position(|&b| b == 0)?;
    let party_id = std::str::from_utf8(data.get(..nul)?).ok()?;
    let rest = data.get(nul + 1..)?;
    if rest.len() < 8 {
        return None;
    }
    let op_bytes: [u8; 8] = rest.get(..8)?.try_into().ok()?;
    let op_code = i64::from_le_bytes(op_bytes);
    let payload = rest.get(8..)?;
    if payload.len() > MAX_RELAY_PAYLOAD {
        return None;
    }
    Some((party_id, op_code, payload))
}

/// Wire format for `CHAT_SOCK`: `<channel_id>\0<message_id>\0<content_json>`
pub(super) fn encode_chat_packet(channel_id: &str, message_id: &str, content: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(channel_id.len() + message_id.len() + content.len() + 2);
    out.extend_from_slice(channel_id.as_bytes());
    out.push(0);
    out.extend_from_slice(message_id.as_bytes());
    out.push(0);
    out.extend_from_slice(content.as_bytes());
    out
}

pub(super) fn decode_chat_packet(data: &[u8]) -> Option<(&str, &str, &str)> {
    let nul1 = data.iter().position(|&b| b == 0)?;
    let channel_id = std::str::from_utf8(data.get(..nul1)?).ok()?;
    let rest1 = data.get(nul1 + 1..)?;
    let nul2 = rest1.iter().position(|&b| b == 0)?;
    let message_id = std::str::from_utf8(rest1.get(..nul2)?).ok()?;
    let content_bytes = rest1.get(nul2 + 1..)?;
    if content_bytes.len() > MAX_RELAY_PAYLOAD {
        return None;
    }
    let content = std::str::from_utf8(content_bytes).ok()?;
    Some((channel_id, message_id, content))
}

pub(super) fn handle_lan_packet(lan: &Lan, peer: PeerId, socket: &str, data: &[u8]) {
    if socket == MATCH_SOCK {
        let Some((match_id, op_code, reliable, payload)) = decode_match_packet(data) else {
            return;
        };
        // Only accept match data from members of the match lobby.
        let is_member = lan
            .lobby(match_id)
            .is_some_and(|l| l.members.iter().any(|m| m.id == peer));
        if !is_member {
            return;
        }
        let msg = Json::obj(vec![
            ("match_id", Json::str(match_id)),
            ("presence", peer_presence(lan, peer)),
            ("op_code", Json::str(op_code.to_string())),
            ("data", Json::str(base64(payload))),
            ("reliable", Json::Bool(reliable)),
        ]);
        let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        push_envelope_many(
            sockets
                .values()
                .filter(|s| s.matches.contains(match_id))
                .map(|s| &s.tx),
            "match_data",
            msg,
        );
    } else if socket == PARTY_SOCK {
        let Some((party_id, op_code, payload)) = decode_party_packet(data) else {
            return;
        };
        let is_member = lan
            .lobby(party_id)
            .is_some_and(|l| l.members.iter().any(|m| m.id == peer));
        if !is_member {
            return;
        }
        let msg = Json::obj(vec![
            ("party_id", Json::str(party_id)),
            ("presence", peer_presence(lan, peer)),
            ("op_code", Json::str(op_code.to_string())),
            ("data", Json::str(base64(payload))),
        ]);
        let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        push_envelope_many(
            sockets
                .values()
                .filter(|s| s.parties.contains(party_id))
                .map(|s| &s.tx),
            "party_data",
            msg,
        );
    } else if socket == CHAT_SOCK {
        let Some((channel_id, message_id, content)) = decode_chat_packet(data) else {
            return;
        };
        if !lan.peer_ids().contains(&peer) {
            return;
        }
        // For lobby/match/party-scoped channels (e.g. `<type>.<lobby_id>`), require the
        // sender to be a current member of that lobby.
        let target_id = channel_id
            .split_once('.')
            .map_or(channel_id, |(_, target)| target);
        if let Some(lobby) = lan.lobby(target_id)
            && !lobby.members.iter().any(|m| m.id == peer)
        {
            return;
        }
        let now = now_iso();
        let sender_name = lan.peer_name(peer).unwrap_or_else(|| "Player".to_string());
        let msg = Json::obj(vec![
            ("channel_id", Json::str(channel_id)),
            ("message_id", Json::str(message_id)),
            ("code", Json::int(0)),
            ("sender_id", Json::str(peer_uuid(peer))),
            ("username", Json::str(sender_name)),
            ("content", Json::str(content)),
            ("create_time", Json::str(&now)),
            ("update_time", Json::str(&now)),
            ("persistent", Json::Bool(false)),
            ("room_name", Json::str(channel_id)),
        ]);
        let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        push_envelope_many(
            sockets
                .values()
                .filter(|s| s.channels.contains(channel_id))
                .map(|s| &s.tx),
            "channel_message",
            msg,
        );
    }
}
