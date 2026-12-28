use peerparty_core::{Attr, Lan, Lobby, Member, PeerId, Permission, Query, Value};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{base64_decode, uuid};
use crate::util::json::Json;
use crate::util::time::now_iso;

use super::super::auth::local_username;
use super::lan_sync::{
    encode_chat_packet, encode_match_packet, encode_party_packet, lobby_to_match_json,
    lobby_to_party_json, peer_presence, presence_json, push_envelope,
};
use super::{
    CHAT_SOCK, JoinKind, MATCH_NS, MATCH_SOCK, MAX_PENDING_JOINS, MAX_PER_SOCKET,
    MAX_RELAY_PAYLOAD, MAX_WAITERS_PER_LOBBY, MM_NS, MatchmakerTicket, PARTY_NS, PARTY_SOCK,
    PendingJoin, peer_from_uuid, peer_uuid, register_search, state,
};

/// Parses a protojson `int64` field, which clients may send as either a string or number.
pub(super) fn parse_i64_field(j: &Json, key: &str) -> i64 {
    let v = j.get(key);
    if let Some(n) = v.as_i64() {
        return n;
    }
    v.as_str().and_then(|s| s.parse().ok()).unwrap_or(0)
}

pub(super) fn reply_with(cid: Option<&str>, field: Option<(&str, Json)>) -> String {
    let mut pairs = Vec::with_capacity(2);
    if let Some(c) = cid {
        pairs.push(("cid", Json::str(c)));
    }
    if let Some((k, v)) = field {
        pairs.push((k, v));
    }
    Json::obj(pairs).to_string()
}

pub(super) fn error_reply(cid: Option<&str>, code: i64, message: &str) -> String {
    reply_with(
        cid,
        Some((
            "error",
            Json::obj(vec![
                ("code", Json::int(code)),
                ("message", Json::str(message)),
            ]),
        )),
    )
}

pub(super) fn make_lobby(
    id: String,
    ns: &'static str,
    owner: PeerId,
    max_members: u32,
    permission: Permission,
    label: &str,
) -> Lobby {
    let mut lobby = Lobby::new(ns);
    lobby.id = id;
    lobby.owner = owner;
    lobby.max_members = max_members;
    lobby.permission = permission;
    lobby.join_by_id = true;
    lobby.members.push(Member {
        id: owner,
        attrs: Vec::new(),
    });
    if !label.is_empty() {
        lobby.attrs.push(Attr {
            key: "label".into(),
            value: Value::Str(label.into()),
            public: true,
        });
    }
    lobby
}

fn sanitize_match_name(raw: &str) -> Option<&str> {
    if raw.len() > 64 {
        return None;
    }
    raw.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        .then_some(raw)
}

#[cfg(test)]
fn match_data_targets(me: PeerId, members: &[PeerId], explicit: &[Json]) -> Option<Vec<PeerId>> {
    if !members.contains(&me) {
        return None;
    }
    let targets = if explicit.is_empty() {
        members.iter().copied().filter(|p| *p != me).collect()
    } else {
        explicit
            .iter()
            .filter_map(|p| p.get_str("user_id").and_then(peer_from_uuid))
            .filter(|p| *p != me && members.contains(p))
            .collect()
    };
    Some(targets)
}

fn handle_match_envelope(
    lan: &Lan,
    conn_id: u64,
    session_id: &str,
    cid: Option<&str>,
    env: &Json,
) -> Option<Option<String>> {
    let mc = env.get("match_create");
    if !mc.is_null() {
        let raw_name = mc.get_str("name").unwrap_or_default();
        let name = if raw_name.is_empty() {
            ""
        } else if let Some(valid) = sanitize_match_name(raw_name) {
            valid
        } else {
            return Some(Some(error_reply(cid, 3, "invalid match name")));
        };
        let match_id = if name.is_empty() {
            format!("{}.peerparty", uuid())
        } else {
            format!("{name}.peerparty")
        };
        let lobby = make_lobby(match_id, MATCH_NS, lan.me(), 64, Permission::Public, name);
        let Ok(created) = lan.create_lobby(lobby) else {
            return Some(Some(error_reply(cid, 0, "failed to create match")));
        };
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id)
                && s.matches.len() < MAX_PER_SOCKET
            {
                s.matches.insert(created.id.clone());
            }
        }
        return Some(Some(reply_with(
            cid,
            Some(("match", lobby_to_match_json(lan, &created, session_id))),
        )));
    }

    let mj = env.get("match_join");
    if !mj.is_null() {
        let explicit_id = mj.get_str("match_id").filter(|s| !s.is_empty());
        let is_token = explicit_id.is_none();
        let match_id = explicit_id
            .or_else(|| mj.get_str("token").filter(|s| !s.is_empty()))
            .unwrap_or_default();
        if match_id.is_empty() {
            return Some(Some(error_reply(cid, 3, "match_id or token required")));
        }
        if let Some(lobby) = lan.lobby(match_id)
            && lobby.members.iter().any(|m| m.id == lan.me())
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id)
                && s.matches.len() < MAX_PER_SOCKET
            {
                s.matches.insert(lobby.id.clone());
            }
            drop(sockets);
            return Some(Some(reply_with(
                cid,
                Some(("match", lobby_to_match_json(lan, &lobby, session_id))),
            )));
        }
        if lan.join_by_id(MATCH_NS, match_id).is_ok() {
            let mut joins = lock_ordered(
                &state().pending_joins,
                LockLevel::SdkState,
                "nakama.rt.joins",
            );
            let make_join = || PendingJoin {
                conn_id,
                cid: cid.map(String::from),
                session_id: session_id.to_string(),
                kind: JoinKind::Match {
                    create_on_not_found: is_token,
                },
            };
            if let Some(v) = joins.get_mut(match_id) {
                if v.len() >= MAX_WAITERS_PER_LOBBY {
                    return Some(Some(error_reply(cid, 0, "too many pending joins")));
                }
                v.push(make_join());
                return Some(None);
            }
            if joins.len() < MAX_PENDING_JOINS {
                joins.insert(match_id.into(), vec![make_join()]);
                return Some(None);
            }
            return Some(Some(error_reply(cid, 0, "too many pending joins")));
        }
        if is_token {
            let fresh = make_lobby(
                match_id.into(),
                MATCH_NS,
                lan.me(),
                64,
                Permission::Public,
                "",
            );
            let lobby = lan.create_lobby(fresh.clone()).unwrap_or(fresh);
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id)
                && s.matches.len() < MAX_PER_SOCKET
            {
                s.matches.insert(lobby.id.clone());
            }
            drop(sockets);
            return Some(Some(reply_with(
                cid,
                Some(("match", lobby_to_match_json(lan, &lobby, session_id))),
            )));
        }
        return Some(Some(error_reply(cid, 4, "failed to join match")));
    }

    let ml = env.get("match_leave");
    if !ml.is_null() {
        let match_id = ml.get_str("match_id").unwrap_or_default();
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id) {
                s.matches.remove(match_id);
            }
        }
        let _ = lan.leave(match_id);
        return Some(Some(reply_with(cid, None)));
    }

    let mds = env.get("match_data_send");
    if !mds.is_null() {
        let match_id = mds.get_str("match_id").unwrap_or_default();
        let op_code = parse_i64_field(mds, "op_code");
        let reliable = mds.get("reliable").as_bool().unwrap_or(true);
        let raw_data = mds
            .get_str("data")
            .and_then(base64_decode)
            .unwrap_or_default();
        if raw_data.len() <= MAX_RELAY_PAYLOAD
            && let Some(lobby) = lan.lobby(match_id)
        {
            let me = lan.me();
            if lobby.members.iter().any(|m| m.id == me) {
                let explicit = mds.get("presences").as_arr();
                let pkt = encode_match_packet(match_id, op_code, reliable, &raw_data);
                let opts = peerparty_core::SendOpts::reliable(reliable);
                if explicit.is_empty() {
                    for m in &lobby.members {
                        if m.id != me {
                            let _ = lan.send(m.id, MATCH_SOCK, 0, &pkt, opts);
                        }
                    }
                } else {
                    for p in explicit {
                        if let Some(peer) = p.get_str("user_id").and_then(peer_from_uuid)
                            && peer != me
                            && lobby.members.iter().any(|m| m.id == peer)
                        {
                            let _ = lan.send(peer, MATCH_SOCK, 0, &pkt, opts);
                        }
                    }
                }
            }
        }
        return Some(cid.map(|c| reply_with(Some(c), None)));
    }

    None
}

fn handle_party_envelope(
    lan: &Lan,
    conn_id: u64,
    session_id: &str,
    cid: Option<&str>,
    env: &Json,
) -> Option<Option<String>> {
    let pc = env.get("party_create");
    if !pc.is_null() {
        let open = pc.get("open").as_bool().unwrap_or(true);
        let max_size = pc.get("max_size").as_u64().unwrap_or(8).clamp(1, 64) as u32;
        let label = pc.get_str("label").unwrap_or_default();
        let party_id = format!("{}.peerparty", uuid());
        let perm = if open {
            Permission::Public
        } else {
            Permission::InviteOnly
        };
        let lobby = make_lobby(party_id, PARTY_NS, lan.me(), max_size, perm, label);
        let created = match lan.create_lobby(lobby) {
            Ok(l) => l,
            Err(e) => {
                crate::log!("nakama rt: party_create failed: {e:?}");
                return Some(Some(error_reply(cid, 13, "failed to create party")));
            }
        };
        let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        if let Some(s) = sockets.get_mut(&conn_id)
            && s.parties.len() < MAX_PER_SOCKET
        {
            s.parties.insert(created.id.clone());
        }
        drop(sockets);
        return Some(Some(reply_with(
            cid,
            Some(("party", lobby_to_party_json(lan, &created, session_id))),
        )));
    }

    let pj = env.get("party_join");
    if !pj.is_null() {
        let party_id = pj.get_str("party_id").unwrap_or_default();
        if party_id.is_empty() {
            return Some(Some(error_reply(cid, 3, "party_id required")));
        }
        if let Some(lobby) = lan.lobby(party_id)
            && lobby.members.iter().any(|m| m.id == lan.me())
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id)
                && s.parties.len() < MAX_PER_SOCKET
            {
                s.parties.insert(lobby.id.clone());
            }
            drop(sockets);
            return Some(Some(reply_with(
                cid,
                Some(("party", lobby_to_party_json(lan, &lobby, session_id))),
            )));
        }
        if lan.join_by_id(PARTY_NS, party_id).is_ok() {
            let mut joins = lock_ordered(
                &state().pending_joins,
                LockLevel::SdkState,
                "nakama.rt.joins",
            );
            let make_join = || PendingJoin {
                conn_id,
                cid: cid.map(String::from),
                session_id: session_id.to_string(),
                kind: JoinKind::Party,
            };
            if let Some(v) = joins.get_mut(party_id) {
                if v.len() >= MAX_WAITERS_PER_LOBBY {
                    return Some(Some(error_reply(cid, 0, "too many pending joins")));
                }
                v.push(make_join());
                return Some(None);
            }
            if joins.len() < MAX_PENDING_JOINS {
                joins.insert(party_id.into(), vec![make_join()]);
                return Some(None);
            }
            return Some(Some(error_reply(cid, 0, "too many pending joins")));
        }
        return Some(Some(error_reply(cid, 4, "failed to join party")));
    }

    let pclose = env.get("party_close");
    let pleave = env.get("party_leave");
    if !pleave.is_null() || !pclose.is_null() {
        let close = !pclose.is_null();
        let party_id = if close { pclose } else { pleave }
            .get_str("party_id")
            .unwrap_or_default();
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id) {
                s.parties.remove(party_id);
            }
        }
        let _ = if close {
            lan.destroy(party_id)
        } else {
            lan.leave(party_id)
        };
        return Some(Some(reply_with(cid, None)));
    }

    let ppromote = env.get("party_promote");
    let premove = env.get("party_remove");
    if !ppromote.is_null() || !premove.is_null() {
        let promote = !ppromote.is_null();
        let p = if promote { ppromote } else { premove };
        let party_id = p.get_str("party_id").unwrap_or_default();
        if !lan.is_owner(party_id) {
            return Some(Some(error_reply(cid, 3, "not party leader")));
        }
        if let Some(uid) = p.get("presence").get_str("user_id")
            && let Some(target) = peer_from_uuid(uid)
        {
            let _ = if promote {
                lan.promote(party_id, target)
            } else {
                lan.kick(party_id, target)
            };
        }
        return Some(Some(reply_with(cid, None)));
    }

    if !env.get("party_accept").is_null() {
        return Some(Some(reply_with(cid, None)));
    }

    let pu = env.get("party_update");
    if !pu.is_null() {
        let party_id = pu.get_str("party_id").unwrap_or_default();
        if !lan.is_owner(party_id) {
            return Some(Some(error_reply(cid, 3, "not party leader")));
        }
        if let Some(mut lobby) = lan.lobby(party_id) {
            if let Some(open) = pu.get("open").as_bool() {
                lobby.permission = if open {
                    Permission::Public
                } else {
                    Permission::InviteOnly
                };
            }
            if let Some(label) = pu.get_str("label") {
                lobby.attrs.retain(|a| a.key != "label");
                lobby.attrs.push(Attr {
                    key: "label".into(),
                    value: Value::Str(label.into()),
                    public: true,
                });
            }
            if let Err(e) = lan.update(party_id, Some(&lobby), &[], &[]) {
                crate::log!("nakama rt: party_update failed for {party_id}: {e:?}");
                return Some(Some(error_reply(cid, 13, "failed to update party")));
            }
        }
        return Some(Some(reply_with(cid, None)));
    }

    let pjrl = env.get("party_join_request_list");
    if !pjrl.is_null() {
        let party_id = pjrl.get_str("party_id").unwrap_or_default();
        return Some(Some(reply_with(
            cid,
            Some((
                "party_join_request",
                Json::obj(vec![
                    ("party_id", Json::str(party_id)),
                    ("presences", Json::Arr(Vec::new())),
                ]),
            )),
        )));
    }

    let pds = env.get("party_data_send");
    if !pds.is_null() {
        let party_id = pds.get_str("party_id").unwrap_or_default();
        let op_code = parse_i64_field(pds, "op_code");
        let raw_data = pds
            .get_str("data")
            .and_then(base64_decode)
            .unwrap_or_default();
        if raw_data.len() <= MAX_RELAY_PAYLOAD
            && let Some(lobby) = lan.lobby(party_id)
        {
            let me = lan.me();
            if lobby.members.iter().any(|m| m.id == me) {
                let pkt = encode_party_packet(party_id, op_code, &raw_data);
                for m in &lobby.members {
                    if m.id != me {
                        let _ = lan.send(
                            m.id,
                            PARTY_SOCK,
                            0,
                            &pkt,
                            peerparty_core::SendOpts::RELIABLE,
                        );
                    }
                }
            }
        }
        return Some(cid.map(|c| reply_with(Some(c), None)));
    }

    None
}

fn handle_matchmaker_envelope(
    lan: &Lan,
    conn_id: u64,
    cid: Option<&str>,
    env: &Json,
) -> Option<Option<String>> {
    let mm_add = env.get("matchmaker_add");
    let pmm_add = env.get("party_matchmaker_add");
    if !mm_add.is_null() || !pmm_add.is_null() {
        let is_party = !pmm_add.is_null();
        let mm = if is_party { pmm_add } else { mm_add };
        let min_count = mm.get("min_count").as_u64().unwrap_or(2).clamp(1, 64) as usize;
        let max_count = mm
            .get("max_count")
            .as_u64()
            .unwrap_or(min_count as u64)
            .clamp(min_count as u64, 64) as usize;
        let query = mm.get_str("query").unwrap_or("*").to_string();
        let party_id = mm.get_str("party_id").map(String::from);
        let ticket = uuid();
        let lobby_id = format!("mm-{}", uuid());
        let mut lobby = make_lobby(
            lobby_id.clone(),
            MM_NS,
            lan.me(),
            max_count as u32,
            Permission::Public,
            "",
        );
        lobby.attrs.push(Attr {
            key: "query".into(),
            value: Value::Str(query.clone()),
            public: true,
        });
        let _ = lan.create_lobby(lobby);
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id)
                && s.tickets.len() < MAX_PER_SOCKET
            {
                s.tickets.push(MatchmakerTicket {
                    ticket: ticket.clone(),
                    lobby_id,
                    min_count,
                    max_count,
                    query,
                });
            }
        }
        let sid = lan.search(Query::new(MM_NS));
        register_search(sid, MM_NS);

        if is_party {
            return Some(Some(reply_with(
                cid,
                Some((
                    "party_matchmaker_ticket",
                    Json::obj(vec![
                        ("party_id", Json::str(party_id.unwrap_or_default())),
                        ("ticket", Json::str(ticket)),
                    ]),
                )),
            )));
        }
        return Some(Some(reply_with(
            cid,
            Some((
                "matchmaker_ticket",
                Json::obj(vec![("ticket", Json::str(ticket))]),
            )),
        )));
    }

    let mm_rm = env.get("matchmaker_remove");
    let pmm_rm = env.get("party_matchmaker_remove");
    if !mm_rm.is_null() || !pmm_rm.is_null() {
        let ticket = mm_rm
            .get_str("ticket")
            .or_else(|| pmm_rm.get_str("ticket"))
            .unwrap_or_default();
        let mut to_leave = Vec::new();
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id) {
                s.tickets.retain(|t| {
                    if t.ticket == ticket {
                        to_leave.push(t.lobby_id.clone());
                        false
                    } else {
                        true
                    }
                });
            }
        }
        for lid in to_leave {
            let _ = lan.leave(&lid);
        }
        return Some(Some(reply_with(cid, None)));
    }

    None
}

fn handle_status_envelope(
    lan: &Lan,
    conn_id: u64,
    cid: Option<&str>,
    env: &Json,
) -> Option<Option<String>> {
    let sf = env.get("status_follow");
    if !sf.is_null() {
        let mut resolved_ids: Vec<String> = sf
            .get("user_ids")
            .as_arr()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_ascii_lowercase))
            .collect();
        let initial_len = resolved_ids.len();
        let usernames: Vec<String> = sf
            .get("usernames")
            .as_arr()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_ascii_lowercase))
            .collect();
        let mut presences = Vec::new();
        for (peer, name) in lan.peers() {
            let pid = peer_uuid(peer);
            let want = (initial_len == 0 && usernames.is_empty())
                || resolved_ids[..initial_len].iter().any(|u| u == &pid)
                || usernames.iter().any(|u| u.eq_ignore_ascii_case(&name));
            if want {
                if !usernames.is_empty() && !resolved_ids.contains(&pid) {
                    resolved_ids.push(pid);
                }
                presences.push(peer_presence(lan, peer));
            }
        }
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id) {
                if initial_len == 0 && usernames.is_empty() {
                    s.follow_all_status = true;
                }
                for uid in &resolved_ids {
                    if s.following_status.len() < 256 {
                        s.following_status.insert(uid.clone());
                    }
                }
            }
        }
        return Some(Some(reply_with(
            cid,
            Some((
                "status",
                Json::obj(vec![("presences", Json::Arr(presences))]),
            )),
        )));
    }

    let su = env.get("status_unfollow");
    if !su.is_null() {
        let ids: Vec<String> = su
            .get("user_ids")
            .as_arr()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_ascii_lowercase))
            .collect();
        let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        if let Some(s) = sockets.get_mut(&conn_id) {
            for id in ids {
                s.following_status.remove(&id);
            }
        }
        return Some(Some(reply_with(cid, None)));
    }

    let sup = env.get("status_update");
    if !sup.is_null() {
        let status = sup.get_str("status").unwrap_or_default().to_string();
        crate::net::set_presence("nakama", vec![("nakama:status".into(), status)]);
        return Some(Some(reply_with(cid, None)));
    }

    None
}

fn handle_channel_envelope(
    lan: &Lan,
    conn_id: u64,
    session_id: &str,
    cid: Option<&str>,
    env: &Json,
) -> Option<Option<String>> {
    let cj = env.get("channel_join");
    if !cj.is_null() {
        let target = cj.get_str("target").unwrap_or("default");
        let ch_type = cj.get("type").as_i64().unwrap_or(1);
        let channel_id = format!("{ch_type}.{target}");
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id)
                && s.channels.len() < MAX_PER_SOCKET
            {
                s.channels.insert(channel_id.clone());
            }
        }
        let self_p = presence_json(lan.me(), &local_username(), session_id, None);
        let peers = lan.peers();
        let mut presences = Vec::with_capacity(1 + peers.len());
        presences.push(self_p.clone());
        for (peer, _) in peers {
            presences.push(peer_presence(lan, peer));
        }
        return Some(Some(reply_with(
            cid,
            Some((
                "channel",
                Json::obj(vec![
                    ("id", Json::str(&channel_id)),
                    ("presences", Json::Arr(presences)),
                    ("self", self_p),
                    ("room_name", Json::str(target)),
                ]),
            )),
        )));
    }

    let cl = env.get("channel_leave");
    if !cl.is_null() {
        let channel_id = cl.get_str("channel_id").unwrap_or_default();
        let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        if let Some(s) = sockets.get_mut(&conn_id) {
            s.channels.remove(channel_id);
        }
        return Some(Some(reply_with(cid, None)));
    }

    let cms = env.get("channel_message_send");
    if !cms.is_null() {
        let channel_id = cms.get_str("channel_id").unwrap_or_default();
        let content = cms.get_str("content").unwrap_or("{}");
        let message_id = uuid();
        let now = now_iso();
        let sender_name = local_username();
        if content.len() <= MAX_RELAY_PAYLOAD {
            let pkt = encode_chat_packet(channel_id, &message_id, content);
            for (peer, _) in lan.peers() {
                let _ = lan.send(peer, CHAT_SOCK, 0, &pkt, peerparty_core::SendOpts::RELIABLE);
            }
            let local_msg = Json::obj(vec![
                ("channel_id", Json::str(channel_id)),
                ("message_id", Json::str(&message_id)),
                ("code", Json::int(0)),
                ("sender_id", Json::str(peer_uuid(lan.me()))),
                ("username", Json::str(&sender_name)),
                ("content", Json::str(content)),
                ("create_time", Json::str(&now)),
                ("update_time", Json::str(&now)),
                ("persistent", Json::Bool(false)),
                ("room_name", Json::str(channel_id)),
            ]);
            let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            let mut pending_tx = None;
            for sock in sockets.values() {
                if sock.channels.contains(channel_id)
                    && let Some(prev_tx) = pending_tx.replace(&sock.tx)
                {
                    push_envelope(prev_tx, "channel_message", local_msg.clone());
                }
            }
            if let Some(last_tx) = pending_tx {
                push_envelope(last_tx, "channel_message", local_msg);
            }
        }
        return Some(Some(reply_with(
            cid,
            Some((
                "channel_message_ack",
                Json::obj(vec![
                    ("channel_id", Json::str(channel_id)),
                    ("message_id", Json::str(message_id)),
                    ("code", Json::int(0)),
                    ("username", Json::str(sender_name)),
                    ("create_time", Json::str(&now)),
                    ("update_time", Json::str(&now)),
                    ("persistent", Json::Bool(false)),
                    ("room_name", Json::str(channel_id)),
                ]),
            )),
        )));
    }

    if !env.get("channel_message_update").is_null() || !env.get("channel_message_remove").is_null()
    {
        return Some(Some(reply_with(cid, None)));
    }

    None
}

/// Dispatches one Nakama JSON `Envelope` received on WebSocket `conn_id`.
pub(crate) fn handle_envelope(conn_id: u64, session_id: &str, text: &str) -> Option<String> {
    let env = Json::parse(text)?;
    let cid = env.get_str("cid");

    if !env.get("ping").is_null() {
        return Some(reply_with(cid, Some(("pong", Json::obj(vec![])))));
    }

    let rpc = env.get("rpc");
    if !rpc.is_null() {
        let id = rpc.get_str("id").unwrap_or("?");
        crate::log::gap("nakama", &format!("rt rpc {id}"));
        return Some(error_reply(cid, 6, "RPC function not found"));
    }

    let Some(lan) = crate::net::lan() else {
        return Some(error_reply(cid, 0, "PeerParty LAN is not running"));
    };

    if let Some(res) = handle_match_envelope(lan, conn_id, session_id, cid, &env) {
        return res;
    }
    if let Some(res) = handle_party_envelope(lan, conn_id, session_id, cid, &env) {
        return res;
    }
    if let Some(res) = handle_matchmaker_envelope(lan, conn_id, cid, &env) {
        return res;
    }
    if let Some(res) = handle_status_envelope(lan, conn_id, cid, &env) {
        return res;
    }
    if let Some(res) = handle_channel_envelope(lan, conn_id, session_id, cid, &env) {
        return res;
    }

    crate::log_gap!("nakama", "rt unknown envelope");
    Some(error_reply(cid, 3, "unsupported realtime command"))
}

#[cfg(test)]
mod tests {
    use super::{Json, PeerId, match_data_targets, peer_uuid, sanitize_match_name};

    #[test]
    fn sanitize_match_name_rejects_unsafe_or_overlong_names() {
        assert_eq!(sanitize_match_name("room-1_a"), Some("room-1_a"));
        assert_eq!(sanitize_match_name("../evil"), None);
        assert_eq!(sanitize_match_name("a/b"), None);
        assert_eq!(sanitize_match_name("has space"), None);
        assert_eq!(sanitize_match_name(&"a".repeat(65)), None);
    }

    #[test]
    fn match_data_targets_requires_membership_and_filters_non_members() {
        let me = PeerId([1; 16]);
        let friend = PeerId([2; 16]);
        let outsider = PeerId([3; 16]);
        let members = [me, friend];

        // Non-member sender is rejected.
        assert_eq!(match_data_targets(outsider, &members, &[]), None);

        // Broadcast sends only to other members.
        assert_eq!(match_data_targets(me, &members, &[]), Some(vec![friend]));

        // Explicit list filters out self and non-members.
        let explicit = vec![
            Json::obj(vec![("user_id", Json::str(peer_uuid(me)))]),
            Json::obj(vec![("user_id", Json::str(peer_uuid(friend)))]),
            Json::obj(vec![("user_id", Json::str(peer_uuid(outsider)))]),
        ];
        assert_eq!(
            match_data_targets(me, &members, &explicit),
            Some(vec![friend])
        );
    }

    #[test]
    fn party_data_targets_rejects_non_member() {
        let me = PeerId([10; 16]);
        let member = PeerId([11; 16]);
        let outsider = PeerId([12; 16]);
        let members = [me, member];
        assert_eq!(match_data_targets(outsider, &members, &[]), None);
        assert_eq!(match_data_targets(me, &members, &[]), Some(vec![member]));
    }
}
