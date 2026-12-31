//! AccelByte Session v1 Game Session and Party REST handlers.

use crate::https::Request;
use crate::util::json::Json;

use super::super::auth::{local_identity, note_namespace, peer_from_user_id};
use super::super::lobby_ws::{forget_joined_lobby, generate_join_code};
use super::super::{GAME_SESSION_NS, NOTIF_SOCK, PARTY_NS};
use super::{
    create_lan_session, join_by_code, join_lan_sync, json_error, lobby_to_game_session_json,
    lobby_to_party_json, my_joined_lobbies, require_leader, search_lan_sync, session_resp_json,
    set_lobby_attr, update_lan_session,
};

// --- Game Session v1 Handlers ---------------------------------------------------------------

/// `POST /session/v1/public/namespaces/{ns}/gamesession`.
pub fn create_game_session(ns: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    match create_lan_session(GAME_SESSION_NS, 8, req) {
        Some(lobby) => (201, lobby_to_game_session_json(ns, &lobby).to_string()),
        None => json_error(503, 20000, "LAN engine unavailable"),
    }
}

/// `POST /session/v1/public/namespaces/{ns}/gamesessions` (query public sessions).
pub fn query_game_sessions(ns: &str) -> (u16, String) {
    note_namespace(ns);
    let lobbies = search_lan_sync(GAME_SESSION_NS);
    let data: Vec<Json> = lobbies
        .iter()
        .map(|l| lobby_to_game_session_json(ns, l))
        .collect();
    (
        200,
        Json::obj(vec![
            ("data", Json::Arr(data)),
            ("paging", Json::obj(vec![])),
        ])
        .to_string(),
    )
}

/// `GET /session/v1/public/namespaces/{ns}/users/me/gamesessions`.
pub fn my_game_sessions(ns: &str) -> (u16, String) {
    note_namespace(ns);
    let data: Vec<Json> = my_joined_lobbies(GAME_SESSION_NS)
        .iter()
        .map(|l| lobby_to_game_session_json(ns, l))
        .collect();
    (
        200,
        Json::obj(vec![
            ("data", Json::Arr(data)),
            ("paging", Json::obj(vec![])),
        ])
        .to_string(),
    )
}

/// `GET /session/v1/public/namespaces/{ns}/gamesessions/{sessionId}`.
pub fn get_game_session(ns: &str, session_id: &str) -> (u16, String) {
    note_namespace(ns);
    if let Some(lobby) = crate::net::lan().and_then(|lan| lan.lobby(session_id))
        && lobby.namespace == GAME_SESSION_NS
    {
        return (200, lobby_to_game_session_json(ns, &lobby).to_string());
    }
    let found = search_lan_sync(GAME_SESSION_NS);
    if let Some(lobby) = found.into_iter().find(|l| l.id == session_id) {
        return (200, lobby_to_game_session_json(ns, &lobby).to_string());
    }
    json_error(404, 20041, "game session not found")
}

/// `PUT/PATCH /session/v1/public/namespaces/{ns}/gamesessions/{sessionId}`.
pub fn update_game_session(
    ns: &str,
    session_id: &str,
    req: &Request,
    patch: bool,
) -> (u16, String) {
    note_namespace(ns);
    match update_lan_session(session_id, GAME_SESSION_NS, req, patch) {
        Ok(lobby) => (200, lobby_to_game_session_json(ns, &lobby).to_string()),
        Err(err) => err,
    }
}

/// `DELETE /session/v1/public/namespaces/{ns}/gamesessions/{sessionId}` or `.../leave`.
pub fn leave_game_session(ns: &str, session_id: &str) -> (u16, String) {
    note_namespace(ns);
    forget_joined_lobby(false, session_id);
    if let Some(lan) = crate::net::lan()
        && let Err(e) = lan.leave(session_id)
    {
        crate::log!("accelbyte session: lan.leave({session_id}) failed: {e:?}");
    }
    (204, String::new())
}

/// `POST /session/v1/public/namespaces/{ns}/gamesessions/{sessionId}/join`.
pub fn join_game_session(ns: &str, session_id: &str) -> (u16, String) {
    note_namespace(ns);
    match join_lan_sync(GAME_SESSION_NS, session_id) {
        Some(lobby) => (200, lobby_to_game_session_json(ns, &lobby).to_string()),
        None => json_error(404, 20041, "game session not found"),
    }
}

/// `POST /session/v1/public/namespaces/{ns}/gamesessions/join/code`.
pub fn join_game_session_by_code(ns: &str, req: &Request) -> (u16, String) {
    join_by_code(ns, GAME_SESSION_NS, false, req)
}

/// `POST /session/v1/public/namespaces/{ns}/gamesessions/{sessionId}/invite`.
pub fn invite_session(ns: &str, session_id: &str, is_party: bool, req: &Request) -> (u16, String) {
    note_namespace(ns);
    let target_uid = std::str::from_utf8(&req.body)
        .ok()
        .and_then(Json::parse)
        .and_then(|j| {
            j.get_str("userID")
                .or_else(|| j.get_str("userId"))
                .map(str::to_string)
        })
        .unwrap_or_default();
    let (me_uid, _) = local_identity();
    if let Some(lan) = crate::net::lan() {
        let Some(lobby) = lan.lobby(session_id) else {
            return json_error(404, 20041, "session not found");
        };
        let me = lan.me();
        if lobby.owner != me && lobby.member(me).is_none() {
            return json_error(403, 20013, "only session members may invite");
        }
    }
    if let Some(peer) = peer_from_user_id(&target_uid)
        && let Some(lan) = crate::net::lan()
    {
        let topic = if is_party {
            "OnPartyInvited"
        } else {
            "OnSessionInvited"
        };
        let id_field = if is_party { "PartyID" } else { "SessionID" };
        let notif = Json::obj(vec![
            ("topic", Json::str(topic)),
            (
                "payload",
                Json::obj(vec![
                    (id_field, Json::str(session_id)),
                    ("SenderID", Json::str(&me_uid)),
                    ("Namespace", Json::str(ns)),
                ]),
            ),
        ])
        .to_string();
        let res = lan.send(
            peer,
            NOTIF_SOCK,
            0,
            notif.as_bytes(),
            peerparty_core::SendOpts::RELIABLE,
        );
        if !matches!(
            res,
            peerparty_core::SendResult::Sent | peerparty_core::SendResult::Held
        ) {
            crate::log!("accelbyte session: lan.send invite returned {res:?}");
        }
    }
    (204, String::new())
}

/// `DELETE .../kick` for both game sessions and parties.
pub fn kick_member(ns: &str, session_id: &str, member_id: &str) -> (u16, String) {
    note_namespace(ns);
    let (lan, _) = match require_leader(session_id, None) {
        Ok(pair) => pair,
        Err(err) => return err,
    };
    if let Some(peer) = peer_from_user_id(member_id)
        && let Err(e) = lan.kick(session_id, peer)
    {
        crate::log!("accelbyte session: lan.kick({session_id}) failed: {e:?}");
    }
    (204, String::new())
}

/// `POST .../leader` for both game sessions and parties.
pub fn promote_leader(ns: &str, session_id: &str, is_party: bool, req: &Request) -> (u16, String) {
    note_namespace(ns);
    let expected_ns = if is_party { PARTY_NS } else { GAME_SESSION_NS };
    let (lan, _) = match require_leader(session_id, Some(expected_ns)) {
        Ok(pair) => pair,
        Err(err) => return err,
    };
    let target_uid = std::str::from_utf8(&req.body)
        .ok()
        .and_then(Json::parse)
        .and_then(|j| {
            j.get_str("leaderID")
                .or_else(|| j.get_str("leaderId"))
                .map(str::to_string)
        })
        .unwrap_or_default();
    if let Some(peer) = peer_from_user_id(&target_uid)
        && let Err(e) = lan.promote(session_id, peer)
    {
        crate::log!("accelbyte session: lan.promote({session_id}) failed: {e:?}");
        return json_error(500, 20000, "failed to promote session leader");
    }
    match lan.lobby(session_id) {
        Some(lobby) => (200, session_resp_json(ns, &lobby, is_party)),
        None => json_error(404, 20041, "session not found"),
    }
}

/// `POST/DELETE .../code` for both game sessions and parties.
pub fn manage_join_code(ns: &str, session_id: &str, is_party: bool, revoke: bool) -> (u16, String) {
    note_namespace(ns);
    let expected_ns = if is_party { PARTY_NS } else { GAME_SESSION_NS };
    let (lan, mut lobby) = match require_leader(session_id, Some(expected_ns)) {
        Ok(pair) => pair,
        Err(err) => return err,
    };
    let code = if revoke {
        String::new()
    } else {
        generate_join_code()
    };
    set_lobby_attr(&mut lobby, "code", code, true);
    if let Err(e) = lan.update(session_id, Some(&lobby), &[], &[]) {
        crate::log!("accelbyte session: lan.update code({session_id}) failed: {e:?}");
        return json_error(500, 20000, "join code update failed");
    }
    if revoke {
        (204, String::new())
    } else {
        (200, session_resp_json(ns, &lobby, is_party))
    }
}

// --- Party v1 Handlers ----------------------------------------------------------------------

/// `POST /session/v1/public/namespaces/{ns}/party`.
pub fn create_party(ns: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    match create_lan_session(PARTY_NS, 4, req) {
        Some(lobby) => (201, lobby_to_party_json(ns, &lobby).to_string()),
        None => json_error(503, 20000, "LAN engine unavailable"),
    }
}

/// `GET /session/v1/public/namespaces/{ns}/users/me/parties`.
pub fn my_parties(ns: &str) -> (u16, String) {
    note_namespace(ns);
    let data: Vec<Json> = my_joined_lobbies(PARTY_NS)
        .iter()
        .map(|l| lobby_to_party_json(ns, l))
        .collect();
    (
        200,
        Json::obj(vec![
            ("data", Json::Arr(data)),
            ("paging", Json::obj(vec![])),
        ])
        .to_string(),
    )
}

/// `GET /session/v1/public/namespaces/{ns}/parties/{partyId}`.
pub fn get_party(ns: &str, party_id: &str) -> (u16, String) {
    note_namespace(ns);
    if let Some(lobby) = crate::net::lan().and_then(|lan| lan.lobby(party_id))
        && lobby.namespace == PARTY_NS
    {
        return (200, lobby_to_party_json(ns, &lobby).to_string());
    }
    let found = search_lan_sync(PARTY_NS);
    if let Some(lobby) = found.into_iter().find(|l| l.id == party_id) {
        return (200, lobby_to_party_json(ns, &lobby).to_string());
    }
    json_error(404, 20041, "party not found")
}

/// `PUT/PATCH /session/v1/public/namespaces/{ns}/parties/{partyId}`.
pub fn update_party(ns: &str, party_id: &str, req: &Request, patch: bool) -> (u16, String) {
    note_namespace(ns);
    match update_lan_session(party_id, PARTY_NS, req, patch) {
        Ok(lobby) => (200, lobby_to_party_json(ns, &lobby).to_string()),
        Err(err) => err,
    }
}

/// `POST /session/v1/public/namespaces/{ns}/parties/{partyId}/users/me/join`.
pub fn join_party(ns: &str, party_id: &str) -> (u16, String) {
    note_namespace(ns);
    match join_lan_sync(PARTY_NS, party_id) {
        Some(lobby) => (200, lobby_to_party_json(ns, &lobby).to_string()),
        None => json_error(404, 20041, "party not found"),
    }
}

/// `POST /session/v1/public/namespaces/{ns}/parties/users/me/join/code`.
pub fn join_party_by_code(ns: &str, req: &Request) -> (u16, String) {
    join_by_code(ns, PARTY_NS, true, req)
}

/// `DELETE /session/v1/public/namespaces/{ns}/parties/{partyId}/users/me/leave`.
pub fn leave_party(ns: &str, party_id: &str) -> (u16, String) {
    note_namespace(ns);
    forget_joined_lobby(true, party_id);
    if let Some(lan) = crate::net::lan()
        && let Err(e) = lan.leave(party_id)
    {
        crate::log!("accelbyte session: lan.leave party({party_id}) failed: {e:?}");
    }
    (204, String::new())
}
