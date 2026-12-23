//! Protobuf wire encoders for PROS / Hydra 5 Presence updates and session data.

use peerparty_core::{Lobby, Member, PeerId, Permission, Value};

use super::super::auth::{local_identity, peer_user_id};
use super::super::pb::{PbWriter, encode_nullable_string};

/// `MemberState::ACTIVE = 1`.
const MEMBER_STATE_ACTIVE: i32 = 1;
/// `MatchmakeState::GAME = 2`.
const MATCHMAKE_STATE_GAME: i32 = 2;
/// `PresenceSessionType::UNMANAGED = 2`.
const SESSION_TYPE_UNMANAGED: i32 = 2;
/// `PresencePartyMemberUpdateType::UPDATE = 1` / `PresenceSessionMemberUpdateType::UPDATE = 1`.
const MEMBER_UPDATE_UPSERT: i32 = 1;

pub(super) fn attr_str<'a>(lobby: &'a Lobby, key: &str) -> &'a str {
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

pub(super) fn encode_session_settings(lobby: &Lobby) -> Vec<u8> {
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
