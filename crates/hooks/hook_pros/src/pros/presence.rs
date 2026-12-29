//! PROS / Hydra 5 Presence (parties & matchmake game sessions), Friends, and
//! AsyncMessaging services backed by PeerParty's LAN engine (`PARTY_NS`, `SESSION_NS`,
//! `CHAT_SOCK`, `INVITE_SOCK`).

use std::collections::HashSet;
use std::time::Duration;

use peerparty_core::{Attr, JoinResult, Lan, Lobby, Member, Permission, Query, Value};

use crate::util::encoding::uuid;

use super::auth::{local_identity, peer_from_user_id, peer_user_id};
use super::pb::{PbReader, PbWriter, WIRE_LEN, WIRE_VARINT};
use super::push_ws::{
    PUSH_MSG_PRESENCE_PARTY_UPDATE, PUSH_MSG_PRESENCE_SESSION_UPDATE, broadcast_push, ensure_pump,
    generate_join_code, joined_parties, joined_sessions, local_user_data, note_joined_party,
    note_joined_session, note_left_party, note_left_session, register_join_waiter,
    register_search_waiter, set_local_dynamic_data, set_local_static_data,
};
use super::{INVITE_SOCK, PARTY_NS, SESSION_NS};

#[path = "presence_social.rs"]
mod social_mod;
#[path = "presence_wire.rs"]
mod wire;

use social_mod::extract_string_field;
pub use social_mod::{handle_friends, handle_messaging, ingest_lan_chat};
use wire::{attr_str, encode_session_settings};
pub use wire::{
    encode_game_session_data, encode_party_update, encode_session_update,
    encode_user_presence_update,
};

const SEARCH_TIMEOUT: Duration = Duration::from_millis(600);
const JOIN_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_ATTR_BYTES: usize = 4096;

fn set_attr_in(attrs: &mut Vec<Attr>, key: &str, val: String) {
    let val = super::push_ws::cap_utf8(val, MAX_ATTR_BYTES);
    if let Some(existing) = attrs.iter_mut().find(|a| a.key == key) {
        existing.value = Value::Str(val);
    } else {
        attrs.push(Attr {
            key: key.to_string(),
            value: Value::Str(val),
            public: true,
        });
    }
}

fn set_attr(lobby: &mut Lobby, key: &str, val: String) {
    set_attr_in(&mut lobby.attrs, key, val);
}

fn search_lobbies(lan: &Lan, ns: &str) -> Vec<Lobby> {
    ensure_pump();
    let sid = lan.search(Query::new(ns));
    let waiter = register_search_waiter(sid);
    waiter.recv_timeout(SEARCH_TIMEOUT).unwrap_or_default()
}

fn join_lobby_sync(lan: &Lan, ns: &str, lobby_id: &str) -> Option<Lobby> {
    if let Some(existing) = lan.lobby(lobby_id) {
        return Some(existing);
    }
    ensure_pump();
    let waiter = register_join_waiter(lobby_id);
    if lan.join_by_id(ns, lobby_id).is_err() {
        return None;
    }
    match waiter.recv_timeout(JOIN_TIMEOUT) {
        Ok(JoinResult::Ok) => lan.lobby(lobby_id),
        _ => None,
    }
}

fn create_lan_lobby(
    lan: &Lan,
    ns: &str,
    max_players: u32,
    playlist_id: &str,
    data: &str,
    member_data: &str,
) -> Option<Lobby> {
    let id = uuid();
    let code = generate_join_code();
    let mut lobby = Lobby::new(ns);
    lobby.id = id;
    lobby.owner = lan.me();
    lobby.max_members = max_players.clamp(2, 64);
    lobby.permission = Permission::Public;
    lobby.join_by_id = true;
    lobby.attrs = vec![
        Attr {
            key: "code".into(),
            value: Value::Str(code),
            public: true,
        },
        Attr {
            key: "data".into(),
            value: Value::Str(data.to_string()),
            public: true,
        },
    ];
    if !playlist_id.is_empty() {
        lobby.attrs.push(Attr {
            key: "playlist_id".into(),
            value: Value::Str(playlist_id.to_string()),
            public: true,
        });
    }
    let mut m_attrs = Vec::new();
    if !member_data.is_empty() {
        m_attrs.push(Attr {
            key: "data".into(),
            value: Value::Str(member_data.to_string()),
            public: true,
        });
    }
    let (static_d, _) = local_user_data();
    if !static_d.is_empty() {
        m_attrs.push(Attr {
            key: "static_data".into(),
            value: Value::Str(static_d),
            public: true,
        });
    }
    lobby.members = vec![Member {
        id: lan.me(),
        attrs: m_attrs,
    }];
    let created = match lan.create_lobby(lobby) {
        Ok(l) => l,
        Err(e) => {
            crate::log!("pros: create_lan_lobby failed for {ns}: {e:?}");
            return None;
        }
    };
    if ns == PARTY_NS {
        note_joined_party(&created.id);
    } else {
        note_joined_session(&created.id);
    }
    Some(created)
}

fn find_lobby_by_code(lan: &Lan, ns: &str, code: &str) -> Option<Lobby> {
    let target = code.trim();
    if target.is_empty() {
        return None;
    }
    search_lobbies(lan, ns)
        .into_iter()
        .find(|l| attr_str(l, "code").eq_ignore_ascii_case(target))
}

fn correlation_response(corr: &str) -> Vec<u8> {
    let mut w = PbWriter::new();
    w.write_string(1, corr);
    w.into_bytes()
}

/// Handles `Hydra.Api.Presence.PresenceApi/*`.
pub fn handle_presence(method: &str, body: &[u8]) -> Vec<u8> {
    ensure_pump();
    match method {
        "Connect" => {
            let static_prop = extract_string_field(body, 4);
            if !static_prop.is_empty() {
                set_local_static_data(static_prop);
            }
            Vec::new()
        }
        "Disconnect" => Vec::new(),
        "SetUserData" => {
            let data = extract_string_field(body, 2);
            set_local_dynamic_data(data);
            Vec::new()
        }
        "SetUserStaticData" => {
            let data = extract_string_field(body, 2);
            set_local_static_data(data);
            Vec::new()
        }
        "GetUsersPresence" => handle_get_users_presence(body),
        "PartyCreate" => handle_party_create(body),
        "PartyJoin" => handle_party_join(body),
        "PartyUseJoinCode" => handle_party_use_join_code(body),
        "PartyLeave" => handle_party_leave(),
        "PartySetData" | "PartySetMemberData" | "PartySetSettings" => {
            handle_party_update(method, body)
        }
        "PartySendInvite" => handle_party_send_invite(body),
        "PartyKickMember" => handle_kick(PARTY_NS, body),
        "PartySetOwner" => handle_set_owner(PARTY_NS, body),
        "MatchmakeSessionCreate" => handle_session_create(body),
        "MatchmakeSessionJoin" => handle_session_join(body),
        "MatchmakeSessionUseJoinCode" => handle_session_use_join_code(body),
        "MatchmakeSessionLeave" | "MatchmakeStop" => handle_session_leave(),
        "MatchmakeSessionSetData"
        | "MatchmakeSessionSetMemberData"
        | "MatchmakeSessionSetSettings" => handle_session_update(method, body),
        "MatchmakeSessionKickMember" => handle_kick(SESSION_NS, body),
        "MatchmakeSessionSetOwner" => handle_set_owner(SESSION_NS, body),
        "MatchmakeSessionGetInfo" => handle_session_get_info(body),
        "MatchmakeBrowseSessions" => handle_browse_sessions(),
        "MatchmakeQuickMatch" => handle_quick_match(body),
        _ => Vec::new(),
    }
}

fn handle_get_users_presence(body: &[u8]) -> Vec<u8> {
    let mut requested: Vec<String> = Vec::new();
    let mut r = PbReader::new(body);
    while let Some((f, wire)) = r.next_tag() {
        if f == 2 && wire == WIRE_LEN {
            if let Some(u) = r.read_string() {
                requested.push(u);
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }

    let (me_uid, _) = local_identity();
    let lan = crate::net::lan();
    let online_peers: HashSet<String> = lan
        .as_ref()
        .map(|lan| {
            let mut set: HashSet<String> = lan
                .peers()
                .into_iter()
                .map(|(id, _)| peer_user_id(id))
                .collect();
            set.insert(me_uid.clone());
            set
        })
        .unwrap_or_else(|| {
            let mut s = HashSet::new();
            s.insert(me_uid.clone());
            s
        });

    let active_session = lan
        .as_ref()
        .and_then(|lan| joined_sessions().into_iter().find_map(|id| lan.lobby(&id)));
    let active_members: Option<HashSet<String>> = active_session
        .as_ref()
        .map(|lobby| lobby.members.iter().map(|m| peer_user_id(m.id)).collect());

    let mut resp = PbWriter::new();
    for uid in requested {
        let is_online = online_peers.contains(&uid);
        let mut up = PbWriter::new();
        up.write_string(1, &uid);
        if is_online
            && let Some(ref lobby) = active_session
            && active_members.as_ref().is_some_and(|m| m.contains(&uid))
        {
            up.write_message_always(2, &encode_game_session_data(lobby));
        }
        up.write_bool(3, is_online);
        up.write_bool(4, is_online);
        resp.write_message_always(1, &up.into_bytes());
    }
    resp.into_bytes()
}

fn handle_party_create(body: &[u8]) -> Vec<u8> {
    let mut max_players = 4u32;
    let mut data = String::new();
    let mut member_data = String::new();

    let mut r = PbReader::new(body);
    while let Some((f, wire)) = r.next_tag() {
        if f == 2 && wire == WIRE_LEN {
            if let Some(pb) = r.read_bytes() {
                let mut pr = PbReader::new(pb);
                while let Some((pf, pw)) = pr.next_tag() {
                    match (pf, pw) {
                        (1, WIRE_LEN) => {
                            if let Some(sb) = pr.read_bytes() {
                                let mut sr = PbReader::new(sb);
                                while let Some((sf, sw)) = sr.next_tag() {
                                    if sf == 2 && sw == WIRE_VARINT {
                                        if let Some(v) = sr.read_i32()
                                            && v > 0
                                        {
                                            max_players = v as u32;
                                        }
                                    } else if sr.skip(sw).is_none() {
                                        break;
                                    }
                                }
                            }
                        }
                        (2, WIRE_LEN) => {
                            if let Some(s) = pr.read_string() {
                                data = s;
                            }
                        }
                        (3, WIRE_LEN) => {
                            if let Some(s) = pr.read_string() {
                                member_data = s;
                            }
                        }
                        _ => {
                            if pr.skip(pw).is_none() {
                                break;
                            }
                        }
                    }
                }
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }

    let corr = uuid();
    if let Some(lan) = crate::net::lan()
        && let Some(lobby) = create_lan_lobby(lan, PARTY_NS, max_players, "", &data, &member_data)
    {
        let upd = encode_party_update(&lobby, Some(&corr));
        broadcast_push(PUSH_MSG_PRESENCE_PARTY_UPDATE, Some(&upd));
    }
    correlation_response(&corr)
}

fn handle_party_join(body: &[u8]) -> Vec<u8> {
    let party_id = extract_string_field(body, 2);
    let corr = uuid();
    if let Some(lan) = crate::net::lan()
        && !party_id.is_empty()
        && let Some(lobby) = join_lobby_sync(lan, PARTY_NS, &party_id)
    {
        note_joined_party(&lobby.id);
        let upd = encode_party_update(&lobby, Some(&corr));
        broadcast_push(PUSH_MSG_PRESENCE_PARTY_UPDATE, Some(&upd));
    }
    correlation_response(&corr)
}

fn handle_party_use_join_code(body: &[u8]) -> Vec<u8> {
    let code = extract_string_field(body, 2);
    let corr = uuid();
    if let Some(lan) = crate::net::lan()
        && let Some(found) = find_lobby_by_code(lan, PARTY_NS, &code)
        && let Some(lobby) = join_lobby_sync(lan, PARTY_NS, &found.id)
    {
        note_joined_party(&lobby.id);
        let upd = encode_party_update(&lobby, Some(&corr));
        broadcast_push(PUSH_MSG_PRESENCE_PARTY_UPDATE, Some(&upd));
    }
    correlation_response(&corr)
}

fn handle_party_leave() -> Vec<u8> {
    let corr = uuid();
    if let Some(lan) = crate::net::lan() {
        for id in joined_parties() {
            let _ = lan.leave(&id);
            note_left_party(&id);
        }
    }
    correlation_response(&corr)
}

use self::set_attr_in as set_member_attr;

/// Parses a Hydra party/session settings submessage (`1: bool flag; 2: int32 max_members`)
/// from field 2 of `PartySetSettingsRequest` / `MatchmakeSessionSetSettingsRequest`.
fn parse_settings_update(body: &[u8]) -> (Option<bool>, Option<u32>) {
    let mut flag = None;
    let mut max_players = None;
    let mut r = PbReader::new(body);
    while let Some((f, wire)) = r.next_tag() {
        if f == 2 && wire == WIRE_LEN {
            if let Some(sb) = r.read_bytes() {
                let mut sr = PbReader::new(sb);
                while let Some((sf, sw)) = sr.next_tag() {
                    match (sf, sw) {
                        (1, WIRE_VARINT) => {
                            if let Some(v) = sr.read_varint() {
                                flag = Some(v != 0);
                            }
                        }
                        (2, WIRE_VARINT) => {
                            if let Some(v) = sr.read_i32()
                                && v > 0
                            {
                                max_players = Some((v as u32).clamp(2, 64));
                            }
                        }
                        _ => {
                            if sr.skip(sw).is_none() {
                                break;
                            }
                        }
                    }
                }
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }
    (flag, max_players)
}

fn active_lobby(lan: &Lan, ns: &str) -> Option<(String, Lobby)> {
    let ids = if ns == PARTY_NS {
        joined_parties()
    } else {
        joined_sessions()
    };
    ids.into_iter()
        .find_map(|id| lan.lobby(&id).map(|lobby| (id, lobby)))
}

fn handle_party_update(method: &str, body: &[u8]) -> Vec<u8> {
    let corr = uuid();
    if let Some(lan) = crate::net::lan()
        && let Some((id, mut lobby)) = active_lobby(lan, PARTY_NS)
    {
        let updated = if method == "PartySetData" {
            let val = extract_string_field(body, 2);
            set_attr(&mut lobby, "data", val);
            Some(lan.update(&id, Some(&lobby), &[], &[]))
        } else if method == "PartySetMemberData" {
            let val = extract_string_field(body, 2);
            let me = lan.me();
            let member_attrs = if let Some(m) = lobby.members.iter_mut().find(|m| m.id == me) {
                set_member_attr(&mut m.attrs, "data", val);
                m.attrs.clone()
            } else {
                vec![Attr {
                    key: "data".into(),
                    value: Value::Str(val),
                    public: true,
                }]
            };
            Some(lan.update(&id, None, &member_attrs, &[]))
        } else if method == "PartySetSettings" {
            let (is_public, max_players) = parse_settings_update(body);
            if let Some(pub_flag) = is_public {
                lobby.permission = if pub_flag {
                    Permission::Public
                } else {
                    Permission::InviteOnly
                };
            }
            if let Some(max_p) = max_players {
                lobby.max_members = max_p;
            }
            Some(lan.update(&id, Some(&lobby), &[], &[]))
        } else {
            None
        };
        if let Some(res) = updated {
            match res {
                Ok(()) => {
                    let upd = encode_party_update(&lobby, Some(&corr));
                    broadcast_push(PUSH_MSG_PRESENCE_PARTY_UPDATE, Some(&upd));
                }
                Err(e) => crate::log!("pros: {method} update failed for party {id}: {e:?}"),
            }
        }
    }
    correlation_response(&corr)
}

fn handle_party_send_invite(body: &[u8]) -> Vec<u8> {
    let target_uid = extract_string_field(body, 2);
    if let Some(peer) = peer_from_user_id(&target_uid)
        && let Some(lan) = crate::net::lan()
        && let Some((id, _)) = active_lobby(lan, PARTY_NS)
    {
        let _ = lan.send(
            peer,
            INVITE_SOCK,
            0,
            id.as_bytes(),
            peerparty_core::SendOpts::RELIABLE,
        );
    }
    Vec::new()
}

fn handle_session_create(body: &[u8]) -> Vec<u8> {
    let mut playlist_id = String::new();
    let mut max_players = 4u32;

    let mut r = PbReader::new(body);
    while let Some((f, wire)) = r.next_tag() {
        if f == 2 && wire == WIRE_LEN {
            if let Some(ob) = r.read_bytes() {
                let mut or = PbReader::new(ob);
                while let Some((of, ow)) = or.next_tag() {
                    match (of, ow) {
                        (1, WIRE_LEN) => {
                            if let Some(sb) = or.read_bytes() {
                                playlist_id = extract_string_field(sb, 1);
                            }
                        }
                        (2, WIRE_LEN) => {
                            if let Some(sb) = or.read_bytes() {
                                let mut sr = PbReader::new(sb);
                                while let Some((sf, sw)) = sr.next_tag() {
                                    if sf == 2 && sw == WIRE_VARINT {
                                        if let Some(v) = sr.read_i32()
                                            && v > 0
                                        {
                                            max_players = v as u32;
                                        }
                                    } else if sr.skip(sw).is_none() {
                                        break;
                                    }
                                }
                            }
                        }
                        _ => {
                            if or.skip(ow).is_none() {
                                break;
                            }
                        }
                    }
                }
            }
        } else if r.skip(wire).is_none() {
            break;
        }
    }

    let corr = uuid();
    if let Some(lan) = crate::net::lan()
        && let Some(lobby) = create_lan_lobby(lan, SESSION_NS, max_players, &playlist_id, "", "")
    {
        let upd = encode_session_update(&lobby, Some(&corr));
        broadcast_push(PUSH_MSG_PRESENCE_SESSION_UPDATE, Some(&upd));
    }
    correlation_response(&corr)
}

fn handle_session_join(body: &[u8]) -> Vec<u8> {
    let session_id = extract_string_field(body, 2);
    let corr = uuid();
    if let Some(lan) = crate::net::lan()
        && !session_id.is_empty()
        && let Some(lobby) = join_lobby_sync(lan, SESSION_NS, &session_id)
    {
        note_joined_session(&lobby.id);
        let upd = encode_session_update(&lobby, Some(&corr));
        broadcast_push(PUSH_MSG_PRESENCE_SESSION_UPDATE, Some(&upd));
    }
    correlation_response(&corr)
}

fn handle_session_use_join_code(body: &[u8]) -> Vec<u8> {
    let code = extract_string_field(body, 2);
    let corr = uuid();
    if let Some(lan) = crate::net::lan()
        && let Some(found) = find_lobby_by_code(lan, SESSION_NS, &code)
        && let Some(lobby) = join_lobby_sync(lan, SESSION_NS, &found.id)
    {
        note_joined_session(&lobby.id);
        let upd = encode_session_update(&lobby, Some(&corr));
        broadcast_push(PUSH_MSG_PRESENCE_SESSION_UPDATE, Some(&upd));
    }
    correlation_response(&corr)
}

fn handle_session_leave() -> Vec<u8> {
    let corr = uuid();
    if let Some(lan) = crate::net::lan() {
        for id in joined_sessions() {
            let _ = lan.leave(&id);
            note_left_session(&id);
        }
    }
    correlation_response(&corr)
}

fn handle_session_update(method: &str, body: &[u8]) -> Vec<u8> {
    let corr = uuid();
    if let Some(lan) = crate::net::lan()
        && let Some((id, mut lobby)) = active_lobby(lan, SESSION_NS)
    {
        let updated = if method == "MatchmakeSessionSetData" {
            let val = extract_string_field(body, 2);
            set_attr(&mut lobby, "data", val);
            Some(lan.update(&id, Some(&lobby), &[], &[]))
        } else if method == "MatchmakeSessionSetMemberData" {
            let val = extract_string_field(body, 2);
            let me = lan.me();
            let member_attrs = if let Some(m) = lobby.members.iter_mut().find(|m| m.id == me) {
                set_member_attr(&mut m.attrs, "data", val);
                m.attrs.clone()
            } else {
                vec![Attr {
                    key: "data".into(),
                    value: Value::Str(val),
                    public: true,
                }]
            };
            Some(lan.update(&id, None, &member_attrs, &[]))
        } else if method == "MatchmakeSessionSetSettings" {
            let (_jip, max_players) = parse_settings_update(body);
            if let Some(max_p) = max_players {
                lobby.max_members = max_p;
            }
            Some(lan.update(&id, Some(&lobby), &[], &[]))
        } else {
            None
        };
        if let Some(res) = updated {
            match res {
                Ok(()) => {
                    let upd = encode_session_update(&lobby, Some(&corr));
                    broadcast_push(PUSH_MSG_PRESENCE_SESSION_UPDATE, Some(&upd));
                }
                Err(e) => crate::log!("pros: {method} update failed for session {id}: {e:?}"),
            }
        }
    }
    correlation_response(&corr)
}

fn handle_session_get_info(body: &[u8]) -> Vec<u8> {
    let session_id = extract_string_field(body, 2);
    let Some(lan) = crate::net::lan() else {
        return Vec::new();
    };
    let found = lan.lobby(&session_id).or_else(|| {
        search_lobbies(lan, SESSION_NS)
            .into_iter()
            .find(|l| l.id == session_id)
    });
    let Some(lobby) = found else {
        return Vec::new();
    };
    let mut w = PbWriter::new();
    w.write_bool(1, lobby.members.len() < lobby.max_members as usize);
    w.write_message_always(2, &encode_game_session_data(&lobby));
    w.into_bytes()
}

fn handle_browse_sessions() -> Vec<u8> {
    let Some(lan) = crate::net::lan() else {
        return Vec::new();
    };
    let mut resp = PbWriter::new();
    for lobby in search_lobbies(lan, SESSION_NS) {
        let mut entry = PbWriter::new();
        entry.write_string(1, &lobby.id);
        entry.write_message_always(2, &encode_session_settings(&lobby));
        let data = attr_str(&lobby, "data");
        if !data.is_empty() {
            entry.write_string(4, data);
        }
        entry.write_i32(5, lobby.members.len() as i32);
        resp.write_message_always(1, &entry.into_bytes());
    }
    resp.into_bytes()
}

fn handle_quick_match(body: &[u8]) -> Vec<u8> {
    let corr = uuid();
    let Some(lan) = crate::net::lan() else {
        return correlation_response(&corr);
    };
    let existing = search_lobbies(lan, SESSION_NS)
        .into_iter()
        .find(|l| l.members.len() < l.max_members as usize);
    let lobby = if let Some(found) = existing {
        join_lobby_sync(lan, SESSION_NS, &found.id)
    } else {
        create_lan_lobby(lan, SESSION_NS, 4, &extract_string_field(body, 2), "", "")
    };
    if let Some(l) = lobby {
        note_joined_session(&l.id);
        let upd = encode_session_update(&l, Some(&corr));
        broadcast_push(PUSH_MSG_PRESENCE_SESSION_UPDATE, Some(&upd));
    }
    correlation_response(&corr)
}

fn handle_kick(ns: &str, body: &[u8]) -> Vec<u8> {
    let target_uid = extract_string_field(body, 2);
    if let Some(peer) = peer_from_user_id(&target_uid)
        && let Some(lan) = crate::net::lan()
        && let Some((id, _)) = active_lobby(lan, ns)
    {
        let _ = lan.kick(&id, peer);
    }
    Vec::new()
}

fn handle_set_owner(ns: &str, body: &[u8]) -> Vec<u8> {
    let target_uid = extract_string_field(body, 2);
    if let Some(peer) = peer_from_user_id(&target_uid)
        && let Some(lan) = crate::net::lan()
        && let Some((id, _)) = active_lobby(lan, ns)
    {
        let _ = lan.promote(&id, peer);
    }
    Vec::new()
}

#[cfg(test)]
#[path = "presence_tests.rs"]
mod tests;
