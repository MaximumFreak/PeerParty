//! PROS / Hydra 5 Presence (parties & matchmake game sessions), Friends, and
//! AsyncMessaging services backed by PeerParty's LAN engine (`PARTY_NS`, `SESSION_NS`,
//! `CHAT_SOCK`, `INVITE_SOCK`).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, JoinResult, Lan, Lobby, Member, PeerId, Permission, Query, Value};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::uuid;
use crate::util::time::unix_now;

use super::auth::{local_identity, peer_from_user_id, peer_user_id};
use super::pb::{
    PbReader, PbWriter, WIRE_LEN, WIRE_VARINT, encode_nullable_string, encode_timestamp,
};
use super::push_ws::{
    PUSH_MSG_MESSAGING_USER_UPDATE, PUSH_MSG_PRESENCE_PARTY_UPDATE,
    PUSH_MSG_PRESENCE_SESSION_UPDATE, broadcast_push, ensure_pump, generate_join_code,
    joined_parties, joined_sessions, local_user_data, note_joined_party, note_joined_session,
    note_left_party, note_left_session, register_join_waiter, register_search_waiter,
    set_local_dynamic_data, set_local_static_data,
};
use super::{CHAT_SOCK, INVITE_SOCK, PARTY_NS, SESSION_NS};

const SEARCH_TIMEOUT: Duration = Duration::from_millis(600);
const JOIN_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_CHAT_CHANNELS: usize = 32;
const MAX_MESSAGES_PER_CHANNEL: usize = 64;
const MAX_CHAT_TEXT_LEN: usize = 2048;
const MAX_CHANNEL_NAME_LEN: usize = 128;

/// `MemberState::ACTIVE = 1`.
const MEMBER_STATE_ACTIVE: i32 = 1;
/// `MatchmakeState::GAME = 2`.
const MATCHMAKE_STATE_GAME: i32 = 2;
/// `PresenceSessionType::UNMANAGED = 2`.
const SESSION_TYPE_UNMANAGED: i32 = 2;
/// `FriendState::ONLINE = 2`.
const FRIEND_STATE_ONLINE: i32 = 2;
/// `PresencePartyMemberUpdateType::UPDATE = 1` / `PresenceSessionMemberUpdateType::UPDATE = 1`.
const MEMBER_UPDATE_UPSERT: i32 = 1;

#[derive(Clone)]
struct ChatMsg {
    sender: String,
    text: String,
    created_at: i64,
}

#[derive(Default)]
struct SocialState {
    channels: HashMap<String, Vec<ChatMsg>>,
    joined_channels: HashSet<String>,
    friends: HashSet<String>,
}

fn social() -> &'static Mutex<SocialState> {
    static STATE: OnceLock<Mutex<SocialState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("pros.social", SocialState::default()))
}

fn attr_str<'a>(lobby: &'a Lobby, key: &str) -> &'a str {
    lobby
        .attrs
        .iter()
        .find(|a| a.key == key)
        .and_then(|a| match &a.value {
            Value::Str(s) => Some(s.as_str()),
            _ => None,
        })
        .unwrap_or("")
}

fn set_attr(lobby: &mut Lobby, key: &str, val: String) {
    if let Some(existing) = lobby.attrs.iter_mut().find(|a| a.key == key) {
        existing.value = Value::Str(val);
    } else {
        lobby.attrs.push(Attr {
            key: key.to_string(),
            value: Value::Str(val),
            public: true,
        });
    }
}

fn member_attr_str<'a>(m: &'a Member, key: &str) -> &'a str {
    m.attrs
        .iter()
        .find(|a| a.key == key)
        .and_then(|a| match &a.value {
            Value::Str(s) => Some(s.as_str()),
            _ => None,
        })
        .unwrap_or("")
}

fn encode_long_op_status(correlation_id: &str, user_id: &str, error_code: i32) -> Vec<u8> {
    let mut res = PbWriter::new();
    if error_code != 0 {
        res.write_i32(1, error_code);
    }
    let mut st = PbWriter::new();
    st.write_string(1, correlation_id);
    st.write_string(2, user_id);
    st.write_message_always(3, &res.into_bytes());
    st.into_bytes()
}

fn encode_session_member(lobby: &Lobby, m: &Member, idx: i32) -> Vec<u8> {
    let uid = peer_user_id(m.id);
    let mut w = PbWriter::new();
    w.write_string(1, &uid);
    w.write_bool(2, m.id == lobby.owner);
    w.write_string(3, member_attr_str(m, "data"));
    w.write_string(4, member_attr_str(m, "static_data"));
    w.write_i32(6, idx);
    w.write_i32(10, MEMBER_STATE_ACTIVE);
    w.into_bytes()
}

fn encode_party_member(lobby: &Lobby, m: &Member) -> Vec<u8> {
    let uid = peer_user_id(m.id);
    let mut w = PbWriter::new();
    w.write_string(1, &uid);
    w.write_bool(2, m.id == lobby.owner);
    w.write_string(3, member_attr_str(m, "data"));
    w.write_string(4, member_attr_str(m, "static_data"));
    w.into_bytes()
}

fn encode_session_settings(lobby: &Lobby) -> Vec<u8> {
    let mut w = PbWriter::new();
    w.write_bool(1, true); // jip
    w.write_i32(2, lobby.max_members.max(1) as i32);
    w.into_bytes()
}

fn encode_party_settings(lobby: &Lobby) -> Vec<u8> {
    let mut w = PbWriter::new();
    w.write_bool(1, lobby.permission == Permission::Public);
    w.write_i32(2, lobby.max_members.max(1) as i32);
    w.into_bytes()
}

/// Encodes `GameSessionData` from a PeerParty `Lobby`.
pub fn encode_game_session_data(lobby: &Lobby) -> Vec<u8> {
    let mut w = PbWriter::new();
    w.write_string(1, &lobby.id);
    w.write_message_always(2, &encode_session_settings(lobby));
    let data = attr_str(lobby, "data");
    if !data.is_empty() {
        w.write_string(4, data);
    }
    for (idx, m) in lobby.members.iter().enumerate() {
        w.write_message_always(5, &encode_session_member(lobby, m, idx as i32));
    }
    let code = attr_str(lobby, "code");
    if !code.is_empty() {
        w.write_string(6, code);
    }
    w.write_string(7, "lan-local");
    w.into_bytes()
}

/// Encodes `PresenceSessionUpdate` for Push WebSocket delivery.
pub fn encode_session_update(lobby: &Lobby, correlation_id: Option<&str>) -> Vec<u8> {
    let (me_uid, _) = local_identity();

    let mut sid = PbWriter::new();
    sid.write_string(1, &lobby.id);

    let mut gd = PbWriter::new();
    let playlist = attr_str(lobby, "playlist_id");
    if !playlist.is_empty() {
        gd.write_message_always(1, &encode_nullable_string(playlist));
    }
    gd.write_message_always(3, &encode_session_settings(lobby));
    let data = attr_str(lobby, "data");
    if !data.is_empty() {
        gd.write_message_always(4, &encode_nullable_string(data));
    }
    for (idx, m) in lobby.members.iter().enumerate() {
        let mut mu = PbWriter::new();
        mu.write_i32(2, MEMBER_UPDATE_UPSERT);
        mu.write_message_always(3, &encode_session_member(lobby, m, idx as i32));
        gd.write_message_always(5, &mu.into_bytes());
    }
    gd.write_i32(7, SESSION_TYPE_UNMANAGED);
    let code = attr_str(lobby, "code");
    if !code.is_empty() {
        gd.write_message_always(10, &encode_nullable_string(code));
    }
    gd.write_string(11, "lan-local");

    let mut upd = PbWriter::new();
    upd.write_message_always(1, &sid.into_bytes());
    upd.write_i32(2, MATCHMAKE_STATE_GAME);
    upd.write_message_always(4, &gd.into_bytes());
    if let Some(corr) = correlation_id {
        upd.write_message_always(5, &encode_long_op_status(corr, &me_uid, 0));
    }
    upd.into_bytes()
}

/// Encodes `PresencePartyUpdate` for Push WebSocket delivery.
pub fn encode_party_update(lobby: &Lobby, correlation_id: Option<&str>) -> Vec<u8> {
    let (me_uid, _) = local_identity();

    let mut pid = PbWriter::new();
    pid.write_string(2, &lobby.id);

    let mut upd = PbWriter::new();
    upd.write_message_always(2, &pid.into_bytes());
    let data = attr_str(lobby, "data");
    if !data.is_empty() {
        upd.write_message_always(3, &encode_nullable_string(data));
    }
    upd.write_message_always(4, &encode_party_settings(lobby));
    for m in &lobby.members {
        let mut mu = PbWriter::new();
        mu.write_i32(1, MEMBER_UPDATE_UPSERT);
        mu.write_message_always(2, &encode_party_member(lobby, m));
        upd.write_message_always(5, &mu.into_bytes());
    }
    let code = attr_str(lobby, "code");
    if !code.is_empty() {
        upd.write_message_always(6, &encode_nullable_string(code));
    }
    if let Some(corr) = correlation_id {
        upd.write_message_always(7, &encode_long_op_status(corr, &me_uid, 0));
    }
    upd.into_bytes()
}

/// Encodes `PresenceUserUpdate` for Push WebSocket delivery when a LAN peer joins/leaves.
pub fn encode_user_presence_update(peer: PeerId, online: bool) -> Vec<u8> {
    let uid = peer_user_id(peer);
    let mut data = PbWriter::new();
    data.write_string(1, &uid);
    data.write_bool(3, online);
    data.write_bool(4, online);

    let mut upd = PbWriter::new();
    upd.write_message_always(1, &data.into_bytes());
    upd.into_bytes()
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
) -> Lobby {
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
    let created = lan.create_lobby(lobby.clone()).unwrap_or(lobby);
    if ns == PARTY_NS {
        note_joined_party(&created.id);
    } else {
        note_joined_session(&created.id);
    }
    created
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

fn extract_string_field(body: &[u8], field: u32) -> String {
    let mut r = PbReader::new(body);
    while let Some((f, wire)) = r.next_tag() {
        if f == field && wire == WIRE_LEN {
            return r.read_string().unwrap_or_default();
        }
        if r.skip(wire).is_none() {
            break;
        }
    }
    String::new()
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
    let online_peers: HashSet<String> = crate::net::lan()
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

    let active_session = crate::net::lan()
        .and_then(|lan| joined_sessions().into_iter().find_map(|id| lan.lobby(&id)));

    let mut resp = PbWriter::new();
    for uid in requested {
        let is_online = online_peers.contains(&uid);
        let mut up = PbWriter::new();
        up.write_string(1, &uid);
        if is_online
            && let Some(ref lobby) = active_session
            && lobby.members.iter().any(|m| peer_user_id(m.id) == uid)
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
    if let Some(lan) = crate::net::lan() {
        let lobby = create_lan_lobby(lan, PARTY_NS, max_players, "", &data, &member_data);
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

fn set_member_attr(attrs: &mut Vec<Attr>, key: &str, val: String) {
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
        if method == "PartySetData" {
            let val = extract_string_field(body, 2);
            set_attr(&mut lobby, "data", val);
            let _ = lan.update(&id, Some(&lobby), &[], &[]);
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
            let _ = lan.update(&id, None, &member_attrs, &[]);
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
            let _ = lan.update(&id, Some(&lobby), &[], &[]);
        }
        let upd = encode_party_update(&lobby, Some(&corr));
        broadcast_push(PUSH_MSG_PRESENCE_PARTY_UPDATE, Some(&upd));
    }
    correlation_response(&corr)
}

fn handle_party_send_invite(body: &[u8]) -> Vec<u8> {
    let target_uid = extract_string_field(body, 2);
    if let Some(peer) = peer_from_user_id(&target_uid)
        && let Some(lan) = crate::net::lan()
        && let Some((id, _)) = active_lobby(lan, PARTY_NS)
    {
        let _ = lan.send(peer, INVITE_SOCK, 0, id.as_bytes(), true, true, true);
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
    if let Some(lan) = crate::net::lan() {
        let lobby = create_lan_lobby(lan, SESSION_NS, max_players, &playlist_id, "", "");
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
        if method == "MatchmakeSessionSetData" {
            let val = extract_string_field(body, 2);
            set_attr(&mut lobby, "data", val);
            let _ = lan.update(&id, Some(&lobby), &[], &[]);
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
            let _ = lan.update(&id, None, &member_attrs, &[]);
        } else if method == "MatchmakeSessionSetSettings" {
            let (_jip, max_players) = parse_settings_update(body);
            if let Some(max_p) = max_players {
                lobby.max_members = max_p;
            }
            let _ = lan.update(&id, Some(&lobby), &[], &[]);
        }
        let upd = encode_session_update(&lobby, Some(&corr));
        broadcast_push(PUSH_MSG_PRESENCE_SESSION_UPDATE, Some(&upd));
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
        Some(create_lan_lobby(
            lan,
            SESSION_NS,
            4,
            &extract_string_field(body, 2),
            "",
            "",
        ))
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

/// Handles `Hydra.Api.Friends.FriendServiceApi/*`.
pub fn handle_friends(method: &str, body: &[u8]) -> Vec<u8> {
    ensure_pump();
    match method {
        "Connect" | "GetFriends" => {
            let now = unix_now();
            let mut peer_ids: Vec<String> = crate::net::lan()
                .map(|lan| {
                    lan.peers()
                        .into_iter()
                        .map(|(id, _)| peer_user_id(id))
                        .collect()
                })
                .unwrap_or_default();
            {
                let st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
                for f in &st.friends {
                    if !peer_ids.contains(f) {
                        peer_ids.push(f.clone());
                    }
                }
            }
            let mut resp = PbWriter::new();
            for uid in peer_ids {
                let mut f = PbWriter::new();
                f.write_message_always(1, &encode_timestamp(now));
                f.write_string(2, &uid);
                f.write_i32(4, FRIEND_STATE_ONLINE);
                f.write_message_always(6, &encode_timestamp(now));
                resp.write_message_always(1, &f.into_bytes());
            }
            resp.into_bytes()
        }
        "SendFriendRequest" | "AcceptFriendRequest" => {
            let uid = extract_string_field(body, 2);
            if !uid.is_empty() {
                let mut st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
                if st.friends.len() < 256 {
                    st.friends.insert(uid);
                }
            }
            Vec::new()
        }
        "RemoveFriend" => {
            let uid = extract_string_field(body, 2);
            lock_ordered(social(), LockLevel::SdkState, "pros.social")
                .friends
                .remove(&uid);
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn encode_channel_history(channel_name: &str, msgs: &[ChatMsg]) -> Vec<u8> {
    let mut ch = PbWriter::new();
    ch.write_string(1, channel_name);

    let mut ch_info = PbWriter::new();
    ch_info.write_message_always(1, &ch.into_bytes());
    ch_info.write_i64(2, msgs.len() as i64);

    let mut hist = PbWriter::new();
    hist.write_message_always(1, &ch_info.into_bytes());
    for m in msgs {
        let mut cm = PbWriter::new();
        cm.write_string(1, &m.text);
        let mut cu = PbWriter::new();
        cu.write_string(1, &m.sender);
        let mut info = PbWriter::new();
        info.write_message_always(1, &cm.into_bytes());
        info.write_message_always(2, &cu.into_bytes());
        info.write_message_always(3, &encode_timestamp(m.created_at));
        hist.write_message_always(2, &info.into_bytes());
    }
    hist.into_bytes()
}

/// Ingests an incoming LAN chat packet (`channel\0text`) into channel history and
/// pushes a `MESSAGING_USER_UPDATE` notification over Push WebSocket.
pub fn ingest_lan_chat(from: PeerId, raw: &[u8]) {
    let Some(sep) = raw.iter().position(|&b| b == 0) else {
        return;
    };
    let channel = String::from_utf8_lossy(&raw[..sep]).into_owned();
    let text = String::from_utf8_lossy(&raw[sep + 1..]).into_owned();
    if channel.is_empty() || channel.len() > MAX_CHANNEL_NAME_LEN || text.len() > MAX_CHAT_TEXT_LEN
    {
        return;
    }
    let msg = ChatMsg {
        sender: peer_user_id(from),
        text,
        created_at: unix_now(),
    };
    let hist_bytes = {
        let mut st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
        if st.channels.len() >= MAX_CHAT_CHANNELS && !st.channels.contains_key(&channel) {
            return;
        }
        let list = st.channels.entry(channel.clone()).or_default();
        if list.len() >= MAX_MESSAGES_PER_CHANNEL {
            list.remove(0);
        }
        list.push(msg.clone());
        encode_channel_history(&channel, &[msg])
    };
    broadcast_push(PUSH_MSG_MESSAGING_USER_UPDATE, Some(&hist_bytes));
}

/// Handles `Hydra.Api.Messaging.AsyncMessagingApi/*`.
pub fn handle_messaging(method: &str, body: &[u8]) -> Vec<u8> {
    ensure_pump();
    match method {
        "JoinChannel" => {
            let channel = extract_string_field(body, 2);
            let valid = !channel.is_empty() && channel.len() <= MAX_CHANNEL_NAME_LEN;
            let msgs = {
                let mut st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
                if valid && st.joined_channels.len() < MAX_CHAT_CHANNELS {
                    st.joined_channels.insert(channel.clone());
                }
                if valid {
                    st.channels.get(&channel).cloned().unwrap_or_default()
                } else {
                    Vec::new()
                }
            };
            let mut resp = PbWriter::new();
            if valid {
                resp.write_message_always(1, &encode_channel_history(&channel, &msgs));
            }
            resp.into_bytes()
        }
        "LeaveChannel" => {
            let channel = extract_string_field(body, 2);
            lock_ordered(social(), LockLevel::SdkState, "pros.social")
                .joined_channels
                .remove(&channel);
            Vec::new()
        }
        "SendMessage" => {
            let channel = extract_string_field(body, 2);
            let text = extract_string_field(body, 3);
            if !channel.is_empty()
                && channel.len() <= MAX_CHANNEL_NAME_LEN
                && text.len() <= MAX_CHAT_TEXT_LEN
            {
                let (me_uid, _) = local_identity();
                let msg = ChatMsg {
                    sender: me_uid,
                    text: text.clone(),
                    created_at: unix_now(),
                };
                {
                    let mut st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
                    if st.channels.len() < MAX_CHAT_CHANNELS || st.channels.contains_key(&channel) {
                        let list = st.channels.entry(channel.clone()).or_default();
                        if list.len() >= MAX_MESSAGES_PER_CHANNEL {
                            list.remove(0);
                        }
                        list.push(msg);
                    }
                }
                if let Some(lan) = crate::net::lan() {
                    let mut wire = Vec::with_capacity(channel.len() + 1 + text.len());
                    wire.extend_from_slice(channel.as_bytes());
                    wire.push(0);
                    wire.extend_from_slice(text.as_bytes());
                    for (peer_id, _) in lan.peers() {
                        let _ = lan.send(peer_id, CHAT_SOCK, 0, &wire, true, true, true);
                    }
                }
            }
            Vec::new()
        }
        "ReceiveMessages" => {
            let st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
            let mut resp = PbWriter::new();
            for ch in &st.joined_channels {
                if let Some(msgs) = st.channels.get(ch) {
                    resp.write_message_always(1, &encode_channel_history(ch, msgs));
                }
            }
            resp.into_bytes()
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pros::pb::decode_nullable_string;

    #[test]
    fn encodes_session_and_party_updates_with_join_code() {
        let mut lobby = Lobby::new(SESSION_NS);
        lobby.id = "sess-1".to_string();
        lobby.owner = PeerId([1; 16]);
        lobby.max_members = 4;
        lobby.attrs.push(Attr {
            key: "code".into(),
            value: Value::Str("ABC123".into()),
            public: true,
        });
        lobby.members.push(Member {
            id: PeerId([1; 16]),
            attrs: Vec::new(),
        });

        let sess_upd = encode_session_update(&lobby, Some("corr-1"));
        assert!(!sess_upd.is_empty());

        let party_upd = encode_party_update(&lobby, Some("corr-2"));
        assert!(!party_upd.is_empty());

        let gs = encode_game_session_data(&lobby);
        let mut r = PbReader::new(&gs);
        let mut id = String::new();
        let mut code = String::new();
        while let Some((f, w)) = r.next_tag() {
            match (f, w) {
                (1, WIRE_LEN) => id = r.read_string().unwrap(),
                (6, WIRE_LEN) => code = r.read_string().unwrap(),
                _ => {
                    r.skip(w);
                }
            }
        }
        assert_eq!(id, "sess-1");
        assert_eq!(code, "ABC123");
    }

    #[test]
    fn nullable_string_round_trip_matches_hydra_wire() {
        let enc = encode_nullable_string("payload-json");
        assert_eq!(
            decode_nullable_string(&enc).as_deref(),
            Some("payload-json")
        );
    }

    #[test]
    fn messaging_join_and_receive_round_trip() {
        ingest_lan_chat(PeerId([9; 16]), b"lobby-1\0hello lan");
        let mut join_req = PbWriter::new();
        join_req.write_string(2, "lobby-1");
        let resp = handle_messaging("JoinChannel", &join_req.into_bytes());
        assert!(!resp.is_empty());

        // Oversized channel names are ignored rather than stored.
        let huge_ch = "x".repeat(MAX_CHANNEL_NAME_LEN + 1);
        let mut raw = huge_ch.as_bytes().to_vec();
        raw.push(0);
        raw.extend_from_slice(b"hi");
        ingest_lan_chat(PeerId([9; 16]), &raw);
        let st = lock_ordered(social(), LockLevel::SdkState, "pros.social");
        assert!(!st.channels.contains_key(&huge_ch));
    }

    #[test]
    fn parses_settings_update_and_preserves_static_member_data() {
        let mut settings = PbWriter::new();
        settings.write_bool(1, true);
        settings.write_i32(2, 8);
        let mut req = PbWriter::new();
        req.write_message_always(2, &settings.into_bytes());
        assert_eq!(
            parse_settings_update(&req.into_bytes()),
            (Some(true), Some(8))
        );

        let mut attrs = vec![Attr {
            key: "static_data".into(),
            value: Value::Str("keep-me".into()),
            public: true,
        }];
        set_member_attr(&mut attrs, "data", "dynamic-1".into());
        assert_eq!(attrs.len(), 2);
        assert!(attrs.iter().any(|a| a.key == "static_data"));
        set_member_attr(&mut attrs, "data", "dynamic-2".into());
        assert_eq!(attrs.len(), 2);
    }
}
