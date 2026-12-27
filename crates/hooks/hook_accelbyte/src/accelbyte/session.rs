//! AccelByte Session v1 (Game Sessions & Parties), Match2 v1 (Matchmaking Tickets),
//! and Friends/Presence/Notification REST handlers backed by PeerParty's LAN core.

use std::time::Duration;

use peerparty_core::{Attr, JoinResult, Lobby, Member, Permission, Query, Value};

use crate::https::Request;
use crate::util::encoding::uuid;
use crate::util::json::Json;
use crate::util::time::now_iso;

use super::auth::{form_get, local_identity, note_namespace, peer_from_user_id, peer_user_id};
use super::lobby_ws::{
    MatchTicket, all_friend_ids, ensure_pump, forget_joined_lobby, generate_join_code,
    get_match_ticket, insert_match_ticket, list_match_tickets, local_presence, mutate_friend,
    note_joined_lobby, push_message_notif, register_join_waiter, register_search_waiter,
    remove_match_ticket, tracked_lobbies,
};
use super::{GAME_SESSION_NS, MM_NS, NOTIF_SOCK, PARTY_NS};

/// Maximum time an HTTP join or search call waits for LAN completion.
const LAN_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

fn json_error(status: u16, code: i64, msg: &str) -> (u16, String) {
    (
        status,
        Json::obj(vec![
            ("errorCode", Json::int(code)),
            ("errorMessage", Json::str(msg)),
        ])
        .to_string(),
    )
}

fn permission_from_joinability(raw: &str) -> Permission {
    match raw.to_ascii_uppercase().as_str() {
        "OPEN" => Permission::Public,
        "FRIENDS_OF_MEMBERS" | "FRIENDS_OF_LEADER" | "FRIENDS_OF_FRIENDS" => Permission::Friends,
        "INVITE_ONLY" | "CLOSED" => Permission::InviteOnly,
        _ => Permission::Public,
    }
}

fn joinability_from_permission(p: Permission) -> &'static str {
    match p {
        Permission::Public | Permission::Presence | Permission::Unlisted => "OPEN",
        Permission::Friends => "FRIENDS_OF_MEMBERS",
        Permission::InviteOnly => "INVITE_ONLY",
    }
}

fn lobby_attr_str(lobby: &Lobby, key: &str) -> String {
    lobby.attr(key).map(|a| a.value.text()).unwrap_or_default()
}

fn set_lobby_attr(lobby: &mut Lobby, key: &str, val: String, public: bool) {
    if let Some(existing) = lobby.attrs.iter_mut().find(|a| a.key == key) {
        existing.value = Value::Str(val);
        existing.public = public;
    } else {
        lobby.attrs.push(Attr {
            key: key.to_string(),
            value: Value::Str(val),
            public,
        });
    }
}

fn members_json(lobby: &Lobby, now: &str) -> Vec<Json> {
    lobby
        .members
        .iter()
        .map(|m| {
            let uid = peer_user_id(m.id);
            Json::obj(vec![
                ("id", Json::str(&uid)),
                ("platformID", Json::str("STEAM")),
                ("platformUserID", Json::str(&uid)),
                ("status", Json::str("JOINED")),
                ("statusV2", Json::str("JOINED")),
                ("updatedAt", Json::str(now)),
            ])
        })
        .collect()
}

fn configuration_json(lobby: &Lobby, kind: &str) -> Json {
    let name = lobby_attr_str(lobby, "config_name");
    let cfg_name = if name.is_empty() {
        if kind == "PARTY" {
            "default-party"
        } else {
            "default-session"
        }
    } else {
        name.as_str()
    };
    let joinability = joinability_from_permission(lobby.permission);
    Json::obj(vec![
        ("name", Json::str(cfg_name)),
        ("type", Json::str("P2P")),
        ("joinability", Json::str(joinability)),
        ("minPlayers", Json::int(1)),
        ("maxPlayers", Json::int(lobby.max_members as i64)),
        ("inviteTimeout", Json::int(60)),
        ("inactiveTimeout", Json::int(60)),
        ("autoJoin", Json::Bool(true)),
        ("persistent", Json::Bool(false)),
        ("textChat", Json::Bool(true)),
        ("clientVersion", Json::str("")),
        ("deployment", Json::str("default")),
    ])
}

/// Serializes a PeerParty `Lobby` into AccelByte's `ApimodelsGameSessionResponse`.
pub fn lobby_to_game_session_json(ns: &str, lobby: &Lobby) -> Json {
    let now = now_iso();
    let leader = peer_user_id(lobby.owner);
    let code = lobby_attr_str(lobby, "code");
    let match_pool = lobby_attr_str(lobby, "match_pool");
    let version = lobby_attr_str(lobby, "version").parse::<i64>().unwrap_or(1);
    let attrs_raw = lobby_attr_str(lobby, "attributes_json");
    let attributes = Json::parse(&attrs_raw).unwrap_or_else(|| Json::obj(vec![]));
    let is_full = lobby.members.len() as u32 >= lobby.max_members;

    let ds_info = Json::obj(vec![
        ("CreatedAt", Json::str(&now)),
        ("RequestedAt", Json::str(&now)),
        ("Status", Json::str("AVAILABLE")),
        ("StatusV2", Json::str("AVAILABLE")),
    ]);

    Json::obj(vec![
        ("id", Json::str(&lobby.id)),
        ("namespace", Json::str(ns)),
        ("createdAt", Json::str(&now)),
        ("updatedAt", Json::str(&now)),
        ("createdBy", Json::str(&leader)),
        ("leaderID", Json::str(&leader)),
        ("isActive", Json::Bool(true)),
        ("isFull", Json::Bool(is_full)),
        ("code", Json::str(&code)),
        ("version", Json::int(version)),
        ("matchPool", Json::str(&match_pool)),
        ("backfillTicketID", Json::str("")),
        ("attributes", attributes),
        ("configuration", configuration_json(lobby, "GAME")),
        ("members", Json::Arr(members_json(lobby, &now))),
        ("teams", Json::Arr(vec![])),
        ("ticketIDs", Json::Arr(vec![])),
        ("DSInformation", ds_info),
    ])
}

/// Serializes a PeerParty `Lobby` into AccelByte's `ApimodelsPartySessionResponse`.
pub fn lobby_to_party_json(ns: &str, lobby: &Lobby) -> Json {
    let now = now_iso();
    let leader = peer_user_id(lobby.owner);
    let code = lobby_attr_str(lobby, "code");
    let version = lobby_attr_str(lobby, "version").parse::<i64>().unwrap_or(1);
    let attrs_raw = lobby_attr_str(lobby, "attributes_json");
    let attributes = Json::parse(&attrs_raw).unwrap_or_else(|| Json::obj(vec![]));
    let is_full = lobby.members.len() as u32 >= lobby.max_members;

    Json::obj(vec![
        ("id", Json::str(&lobby.id)),
        ("namespace", Json::str(ns)),
        ("createdAt", Json::str(&now)),
        ("updatedAt", Json::str(&now)),
        ("createdBy", Json::str(&leader)),
        ("leaderID", Json::str(&leader)),
        ("isActive", Json::Bool(true)),
        ("isFull", Json::Bool(is_full)),
        ("code", Json::str(&code)),
        ("version", Json::int(version)),
        ("attributes", attributes),
        ("configuration", configuration_json(lobby, "PARTY")),
        ("members", Json::Arr(members_json(lobby, &now))),
    ])
}

fn search_lan_sync(ns: &str) -> Vec<Lobby> {
    ensure_pump();
    let Some(lan) = crate::net::lan() else {
        return Vec::new();
    };
    let sid = lan.search(Query::new(ns));
    let rx = register_search_waiter(sid);
    rx.recv_timeout(LAN_WAIT_TIMEOUT).unwrap_or_default()
}

fn join_lan_sync(ns: &str, lobby_id: &str) -> Option<Lobby> {
    ensure_pump();
    let lan = crate::net::lan()?;
    if let Some(existing) = lan.lobby(lobby_id) {
        note_joined_lobby(ns == PARTY_NS, &existing.id);
        return Some(existing);
    }
    let rx = register_join_waiter(lobby_id);
    if lan.join_by_id(ns, lobby_id).is_err() {
        return None;
    }
    match rx.recv_timeout(LAN_WAIT_TIMEOUT) {
        Ok(JoinResult::Ok) => {
            let lobby = lan.lobby(lobby_id)?;
            note_joined_lobby(ns == PARTY_NS, &lobby.id);
            Some(lobby)
        }
        _ => None,
    }
}

fn create_lan_session(lan_ns: &str, default_max: u32, req: &Request) -> Option<Lobby> {
    ensure_pump();
    let lan = crate::net::lan()?;
    let body = std::str::from_utf8(&req.body).ok().and_then(Json::parse);
    let max_players = body
        .as_ref()
        .and_then(|j| {
            j.get("maxPlayers")
                .as_i64()
                .or_else(|| j.get("configuration").get("maxPlayers").as_i64())
        })
        .unwrap_or(default_max as i64)
        .clamp(1, 64) as u32;
    let joinability = body
        .as_ref()
        .and_then(|j| {
            j.get_str("joinability")
                .or_else(|| j.get("configuration").get_str("joinability"))
        })
        .unwrap_or("OPEN");
    let config_name = body
        .as_ref()
        .and_then(|j| j.get_str("configurationName"))
        .unwrap_or("");
    let match_pool = body
        .as_ref()
        .and_then(|j| j.get_str("matchPool"))
        .unwrap_or("");
    let attrs_json = body
        .as_ref()
        .map(|j| j.get("attributes"))
        .filter(|a| !a.is_null())
        .map(ToString::to_string)
        .unwrap_or_else(|| "{}".to_string());

    let id = uuid();
    let code = generate_join_code();

    let mut lobby = Lobby::new(lan_ns);
    lobby.id = id;
    lobby.owner = lan.me();
    lobby.max_members = max_players;
    lobby.permission = permission_from_joinability(joinability);
    lobby.join_by_id = true;
    lobby.attrs = vec![
        Attr {
            key: "code".into(),
            value: Value::Str(code),
            public: true,
        },
        Attr {
            key: "version".into(),
            value: Value::Str("1".into()),
            public: true,
        },
        Attr {
            key: "attributes_json".into(),
            value: Value::Str(attrs_json),
            public: true,
        },
    ];
    if !config_name.is_empty() {
        lobby.attrs.push(Attr {
            key: "config_name".into(),
            value: Value::Str(config_name.into()),
            public: true,
        });
    }
    if !match_pool.is_empty() {
        lobby.attrs.push(Attr {
            key: "match_pool".into(),
            value: Value::Str(match_pool.into()),
            public: true,
        });
    }
    lobby.members = vec![Member {
        id: lan.me(),
        attrs: Vec::new(),
    }];
    let created = match lan.create_lobby(lobby) {
        Ok(c) => c,
        Err(e) => {
            crate::log!("accelbyte: create_lobby({lan_ns}) failed: {e:?}");
            return None;
        }
    };
    note_joined_lobby(lan_ns == PARTY_NS, &created.id);
    Some(created)
}

fn update_lan_session(lobby_id: &str, req: &Request, patch_merge: bool) -> Option<Lobby> {
    let lan = crate::net::lan()?;
    let body = std::str::from_utf8(&req.body).ok().and_then(Json::parse);
    let mut lobby = lan.lobby(lobby_id)?;
    if let Some(ref json) = body {
        if let Some(mp) = json.get("maxPlayers").as_i64() {
            lobby.max_members = mp.clamp(1, 64) as u32;
        }
        if let Some(j) = json.get_str("joinability") {
            lobby.permission = permission_from_joinability(j);
        }
        let new_attrs = json.get("attributes");
        if !new_attrs.is_null() {
            let merged = if patch_merge {
                merge_json_objects(&lobby_attr_str(&lobby, "attributes_json"), new_attrs)
            } else {
                new_attrs.to_string()
            };
            set_lobby_attr(&mut lobby, "attributes_json", merged, true);
        }
    }
    let next_ver = lobby_attr_str(&lobby, "version")
        .parse::<i64>()
        .unwrap_or(1)
        + 1;
    set_lobby_attr(&mut lobby, "version", next_ver.to_string(), true);
    if let Err(e) = lan.update(lobby_id, Some(&lobby), &[], &[]) {
        crate::log!("accelbyte session: lan.update({lobby_id}) failed: {e:?}");
        return None;
    }
    Some(lobby)
}

fn merge_json_objects(existing_raw: &str, patch: &Json) -> String {
    let mut base_pairs = match Json::parse(existing_raw) {
        Some(Json::Obj(pairs)) => pairs,
        _ => Vec::new(),
    };
    if let Json::Obj(patch_pairs) = patch {
        for (k, v) in patch_pairs {
            if let Some(slot) = base_pairs.iter_mut().find(|(ek, _)| ek == k) {
                slot.1 = v.clone();
            } else {
                base_pairs.push((k.clone(), v.clone()));
            }
        }
    }
    Json::Obj(base_pairs).to_string()
}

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

/// Collects all local joined lobbies for `lan_ns` (both tracked local IDs—including
/// `INVITE_ONLY` lobbies that `lan.search` omits—and searchable LAN lobbies).
fn my_joined_lobbies(lan_ns: &str) -> Vec<Lobby> {
    let is_party = lan_ns == PARTY_NS;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(lan) = crate::net::lan() {
        let me = lan.me();
        for id in tracked_lobbies(is_party) {
            if let Some(l) = lan.lobby(&id)
                && l.namespace == lan_ns
                && l.member(me).is_some()
            {
                if seen.insert(l.id.clone()) {
                    out.push(l);
                }
            } else {
                forget_joined_lobby(is_party, &id);
            }
        }
        for l in search_lan_sync(lan_ns) {
            if l.member(me).is_some() && seen.insert(l.id.clone()) {
                out.push(l);
            }
        }
    }
    out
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
    if let Some(lobby) = crate::net::lan().and_then(|lan| lan.lobby(session_id)) {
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
    match update_lan_session(session_id, req, patch) {
        Some(lobby) => (200, lobby_to_game_session_json(ns, &lobby).to_string()),
        None => json_error(404, 20041, "game session not found"),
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
    note_namespace(ns);
    let code = std::str::from_utf8(&req.body)
        .ok()
        .and_then(Json::parse)
        .and_then(|j| j.get_str("code").map(str::to_string))
        .unwrap_or_default();
    if code.is_empty() {
        return json_error(400, 20002, "missing join code");
    }
    let found = search_lan_sync(GAME_SESSION_NS);
    let target = found
        .into_iter()
        .find(|l| lobby_attr_str(l, "code").eq_ignore_ascii_case(&code));
    match target.and_then(|l| join_lan_sync(GAME_SESSION_NS, &l.id)) {
        Some(lobby) => (200, lobby_to_game_session_json(ns, &lobby).to_string()),
        None => json_error(404, 20041, "game session code not found"),
    }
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
    if let Some(peer) = peer_from_user_id(member_id)
        && let Some(lan) = crate::net::lan()
        && let Err(e) = lan.kick(session_id, peer)
    {
        crate::log!("accelbyte session: lan.kick({session_id}) failed: {e:?}");
    }
    (204, String::new())
}

/// `POST .../leader` for both game sessions and parties.
pub fn promote_leader(ns: &str, session_id: &str, is_party: bool, req: &Request) -> (u16, String) {
    note_namespace(ns);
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
        && let Some(lan) = crate::net::lan()
        && let Err(e) = lan.promote(session_id, peer)
    {
        crate::log!("accelbyte session: lan.promote({session_id}) failed: {e:?}");
    }
    match crate::net::lan().and_then(|lan| lan.lobby(session_id)) {
        Some(lobby) => {
            let body = if is_party {
                lobby_to_party_json(ns, &lobby).to_string()
            } else {
                lobby_to_game_session_json(ns, &lobby).to_string()
            };
            (200, body)
        }
        None => json_error(404, 20041, "session not found"),
    }
}

/// `POST/DELETE .../code` for both game sessions and parties.
pub fn manage_join_code(ns: &str, session_id: &str, is_party: bool, revoke: bool) -> (u16, String) {
    note_namespace(ns);
    let updated = crate::net::lan().and_then(|lan| {
        let mut lobby = lan.lobby(session_id)?;
        let code = if revoke {
            String::new()
        } else {
            generate_join_code()
        };
        set_lobby_attr(&mut lobby, "code", code, true);
        if let Err(e) = lan.update(session_id, Some(&lobby), &[], &[]) {
            crate::log!("accelbyte session: lan.update code({session_id}) failed: {e:?}");
            return None;
        }
        Some(lobby)
    });
    if revoke {
        return (204, String::new());
    }
    match updated {
        Some(lobby) => {
            let body = if is_party {
                lobby_to_party_json(ns, &lobby).to_string()
            } else {
                lobby_to_game_session_json(ns, &lobby).to_string()
            };
            (200, body)
        }
        None => json_error(404, 20041, "session not found"),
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
    if let Some(lobby) = crate::net::lan().and_then(|lan| lan.lobby(party_id)) {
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
    match update_lan_session(party_id, req, patch) {
        Some(lobby) => (200, lobby_to_party_json(ns, &lobby).to_string()),
        None => json_error(404, 20041, "party not found"),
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
    note_namespace(ns);
    let code = std::str::from_utf8(&req.body)
        .ok()
        .and_then(Json::parse)
        .and_then(|j| j.get_str("code").map(str::to_string))
        .unwrap_or_default();
    if code.is_empty() {
        return json_error(400, 20002, "missing party code");
    }
    let found = search_lan_sync(PARTY_NS);
    let target = found
        .into_iter()
        .find(|l| lobby_attr_str(l, "code").eq_ignore_ascii_case(&code));
    match target.and_then(|l| join_lan_sync(PARTY_NS, &l.id)) {
        Some(lobby) => (200, lobby_to_party_json(ns, &lobby).to_string()),
        None => json_error(404, 20041, "party code not found"),
    }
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

// --- Match2 v1 Handlers ---------------------------------------------------------------------

/// `POST /match2/v1/namespaces/{ns}/match-tickets`.
pub fn create_match_ticket(ns: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    ensure_pump();
    let body = std::str::from_utf8(&req.body).ok().and_then(Json::parse);
    let match_pool = body
        .as_ref()
        .and_then(|j| j.get_str("matchPool"))
        .unwrap_or("default")
        .to_string();
    let attrs_json = body
        .as_ref()
        .map(|j| j.get("attributes"))
        .filter(|a| !a.is_null())
        .map(ToString::to_string)
        .unwrap_or_else(|| "{}".to_string());

    let ticket_id = uuid();
    let lobby_id = uuid();
    let now = now_iso();

    let ticket = MatchTicket {
        ticket_id: ticket_id.clone(),
        match_pool: match_pool.clone(),
        namespace: ns.to_string(),
        lobby_id: lobby_id.clone(),
        created_at: now,
        min_players: 2,
        max_players: 8,
        attributes_json: attrs_json,
        matched_session_id: None,
    };

    if !insert_match_ticket(ticket) {
        return json_error(429, 20002, "too many active match tickets");
    }

    if let Some(lan) = crate::net::lan() {
        let mut lobby = Lobby::new(MM_NS);
        lobby.id = lobby_id;
        lobby.owner = lan.me();
        lobby.max_members = 1;
        lobby.permission = Permission::Public;
        lobby.join_by_id = false;
        lobby.attrs = vec![
            Attr {
                key: "match_pool".into(),
                value: Value::Str(match_pool.clone()),
                public: true,
            },
            Attr {
                key: "ticket_id".into(),
                value: Value::Str(ticket_id.clone()),
                public: true,
            },
        ];
        lobby.members = vec![Member {
            id: lan.me(),
            attrs: Vec::new(),
        }];
        if let Err(e) = lan.create_lobby(lobby) {
            crate::log!("accelbyte session: lan.create_lobby match ticket failed: {e:?}");
        }
    }

    push_message_notif(
        "OnMatchmakingStarted",
        &Json::obj(vec![
            ("TicketID", Json::str(&ticket_id)),
            ("MatchPool", Json::str(&match_pool)),
        ]),
    );

    (
        201,
        Json::obj(vec![
            ("matchTicketID", Json::str(&ticket_id)),
            ("queueTime", Json::int(1)),
        ])
        .to_string(),
    )
}

fn ticket_to_json(t: &MatchTicket) -> Json {
    let attrs = Json::parse(&t.attributes_json).unwrap_or_else(|| Json::obj(vec![]));
    let mut fields = vec![
        ("ticketID", Json::str(&t.ticket_id)),
        ("matchPool", Json::str(&t.match_pool)),
        ("namespace", Json::str(&t.namespace)),
        ("createdAt", Json::str(&t.created_at)),
        ("isActive", Json::Bool(t.matched_session_id.is_none())),
        ("attributes", attrs),
    ];
    if let Some(ref sid) = t.matched_session_id {
        fields.push(("sessionID", Json::str(sid)));
    }
    Json::obj(fields)
}

/// `GET /match2/v1/namespaces/{ns}/match-tickets/me`.
pub fn my_match_tickets(ns: &str) -> (u16, String) {
    note_namespace(ns);
    let data: Vec<Json> = list_match_tickets()
        .into_iter()
        .filter(|t| t.namespace == ns)
        .map(|t| ticket_to_json(&t))
        .collect();
    (200, Json::obj(vec![("data", Json::Arr(data))]).to_string())
}

/// `GET /match2/v1/namespaces/{ns}/match-tickets/{ticketId}`.
pub fn get_match_ticket_http(ns: &str, ticket_id: &str) -> (u16, String) {
    note_namespace(ns);
    match get_match_ticket(ticket_id) {
        Some(t) => (200, ticket_to_json(&t).to_string()),
        None => json_error(404, 20041, "match ticket not found"),
    }
}

/// `DELETE /match2/v1/namespaces/{ns}/match-tickets/{ticketId}`.
pub fn delete_match_ticket_http(ns: &str, ticket_id: &str) -> (u16, String) {
    note_namespace(ns);
    if let Some(t) = remove_match_ticket(ticket_id)
        && let Some(lan) = crate::net::lan()
        && let Err(e) = lan.leave(&t.lobby_id)
    {
        crate::log!(
            "accelbyte session: lan.leave match ticket({}) failed: {e:?}",
            t.lobby_id
        );
    }
    (204, String::new())
}

// --- Friends, Presence, Blocked & Notification REST Handlers --------------------------------

/// `GET/POST/DELETE /friends/namespaces/{ns}/me` and friend request endpoints.
pub fn handle_friends(ns: &str, req: &Request) -> (u16, String) {
    note_namespace(ns);
    if req.method == "POST" {
        if let Ok(body) = std::str::from_utf8(&req.body)
            && let Some(json) = Json::parse(body)
            && let Some(fid) = json
                .get_str("friendId")
                .or_else(|| json.get_str("friendID"))
                .or_else(|| json.get_str("userId"))
        {
            mutate_friend(fid, true);
        }
        return (201, "{}".to_string());
    }
    if req.method == "DELETE" {
        if let Ok(body) = std::str::from_utf8(&req.body)
            && let Some(json) = Json::parse(body)
            && let Some(fid) = json
                .get_str("friendId")
                .or_else(|| json.get_str("friendID"))
        {
            mutate_friend(fid, false);
        }
        return (204, String::new());
    }
    let ids: Vec<Json> = all_friend_ids().into_iter().map(Json::Str).collect();
    (
        200,
        Json::obj(vec![
            ("friendIDs", Json::Arr(ids)),
            ("paging", Json::obj(vec![])),
        ])
        .to_string(),
    )
}

/// `GET /lobby/v1/public/presence/namespaces/{ns}/users/presence?userIds=...`.
pub fn get_users_presence(ns: &str, query: &[(String, String)]) -> (u16, String) {
    note_namespace(ns);
    let (me_uid, _) = local_identity();
    let (my_avail, my_act) = local_presence();
    let now = now_iso();
    let requested: Vec<String> = form_get(query, "userIds")
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(100)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_else(all_friend_ids);

    let data: Vec<Json> = requested
        .into_iter()
        .map(|uid| {
            let (avail, act) = if uid.eq_ignore_ascii_case(&me_uid) {
                (my_avail.as_str(), my_act.as_str())
            } else {
                ("online", "")
            };
            Json::obj(vec![
                ("userID", Json::str(&uid)),
                ("availability", Json::str(avail)),
                ("activity", Json::str(act)),
                ("namespace", Json::str(ns)),
                ("lastSeenAt", Json::str(&now)),
            ])
        })
        .collect();
    let total = data.len() as i64;
    (
        200,
        Json::obj(vec![
            ("data", Json::Arr(data)),
            ("online", Json::int(total)),
            ("busy", Json::int(0)),
            ("invisible", Json::int(0)),
            ("offline", Json::int(0)),
        ])
        .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_core::PeerId;

    #[test]
    fn serializes_game_session_and_party_json() {
        let mut lobby = Lobby::new(GAME_SESSION_NS);
        lobby.id = "sess-123".into();
        lobby.owner = PeerId([0x11; 16]);
        lobby.max_members = 4;
        lobby.permission = Permission::Public;
        lobby.attrs = vec![
            Attr {
                key: "code".into(),
                value: Value::Str("ABC123".into()),
                public: true,
            },
            Attr {
                key: "attributes_json".into(),
                value: Value::Str(r#"{"map":"valley"}"#.into()),
                public: true,
            },
        ];
        lobby.members = vec![Member {
            id: PeerId([0x11; 16]),
            attrs: Vec::new(),
        }];

        let gs = lobby_to_game_session_json("my-game", &lobby);
        assert_eq!(gs.get_str("id"), Some("sess-123"));
        assert_eq!(gs.get_str("code"), Some("ABC123"));
        assert_eq!(gs.get("attributes").get_str("map"), Some("valley"));
        assert_eq!(gs.get("DSInformation").get_str("Status"), Some("AVAILABLE"));
        assert_eq!(gs.get("members").as_arr().len(), 1);

        let party = lobby_to_party_json("my-game", &lobby);
        assert_eq!(party.get_str("id"), Some("sess-123"));
        assert_eq!(party.get("configuration").get_str("type"), Some("P2P"));
    }

    #[test]
    fn merges_patch_attributes_preserving_existing_keys() {
        let patch = Json::parse(r#"{"mode":"coop","slots":4}"#).unwrap();
        let merged = merge_json_objects(r#"{"map":"valley","slots":2}"#, &patch);
        let j = Json::parse(&merged).unwrap();
        assert_eq!(j.get_str("map"), Some("valley"));
        assert_eq!(j.get_str("mode"), Some("coop"));
        assert_eq!(j.get("slots").as_i64(), Some(4));
    }
}
