//! AccelByte Session v1 (Game Sessions & Parties), Match2 v1 (Matchmaking Tickets),
//! and Friends/Presence/Notification REST handlers backed by PeerParty's LAN core.

use std::borrow::Cow;
use std::time::Duration;

use peerparty_core::{Attr, JoinResult, Lobby, Member, Permission, Query, Value};

use crate::https::Request;
use crate::util::encoding::uuid;
use crate::util::json::Json;
use crate::util::time::now_iso;

use super::PARTY_NS;
use super::auth::{local_identity, note_namespace, peer_user_id};
use super::lobby_ws::{
    ensure_pump, forget_joined_lobby, generate_join_code, note_joined_lobby, register_join_waiter,
    register_search_waiter, tracked_lobbies,
};

mod game_party;
mod match_friends;

pub use game_party::{
    create_game_session, create_party, get_game_session, get_party, invite_session,
    join_game_session, join_game_session_by_code, join_party, join_party_by_code, kick_member,
    leave_game_session, leave_party, manage_join_code, my_game_sessions, my_parties,
    promote_leader, query_game_sessions, update_game_session, update_party,
};
pub use match_friends::{
    create_match_ticket, delete_match_ticket_http, get_match_ticket_http, get_users_presence,
    handle_friends, my_match_tickets,
};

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
    if raw.eq_ignore_ascii_case("OPEN") {
        Permission::Public
    } else if raw.eq_ignore_ascii_case("FRIENDS_OF_MEMBERS")
        || raw.eq_ignore_ascii_case("FRIENDS_OF_LEADER")
        || raw.eq_ignore_ascii_case("FRIENDS_OF_FRIENDS")
    {
        Permission::Friends
    } else if raw.eq_ignore_ascii_case("INVITE_ONLY") || raw.eq_ignore_ascii_case("CLOSED") {
        Permission::InviteOnly
    } else {
        Permission::Public
    }
}

fn joinability_from_permission(p: Permission) -> &'static str {
    match p {
        Permission::Public | Permission::Presence | Permission::Unlisted => "OPEN",
        Permission::Friends => "FRIENDS_OF_MEMBERS",
        Permission::InviteOnly => "INVITE_ONLY",
    }
}

fn lobby_attr_str<'a>(lobby: &'a Lobby, key: &str) -> Option<Cow<'a, str>> {
    lobby.attr(key).map(|a| match &a.value {
        Value::Str(s) => Cow::Borrowed(s.as_str()),
        other => Cow::Owned(other.text()),
    })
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
    let cfg_name = match name.as_deref() {
        Some(s) if !s.is_empty() => s,
        _ if kind == "PARTY" => "default-party",
        _ => "default-session",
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
    let version = lobby_attr_str(lobby, "version")
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1);
    let attrs_raw = lobby_attr_str(lobby, "attributes_json");
    let attributes = attrs_raw
        .as_deref()
        .and_then(Json::parse)
        .unwrap_or_else(|| Json::obj(vec![]));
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
        ("code", Json::str(code.as_deref().unwrap_or(""))),
        ("version", Json::int(version)),
        ("matchPool", Json::str(match_pool.as_deref().unwrap_or(""))),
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
    let version = lobby_attr_str(lobby, "version")
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1);
    let attrs_raw = lobby_attr_str(lobby, "attributes_json");
    let attributes = attrs_raw
        .as_deref()
        .and_then(Json::parse)
        .unwrap_or_else(|| Json::obj(vec![]));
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
        ("code", Json::str(code.as_deref().unwrap_or(""))),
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

fn require_leader(
    session_id: &str,
) -> Result<(&'static peerparty_core::Lan, Lobby), (u16, String)> {
    let lan = crate::net::lan().ok_or_else(|| json_error(503, 20000, "LAN engine unavailable"))?;
    let lobby = lan
        .lobby(session_id)
        .ok_or_else(|| json_error(404, 20041, "session not found"))?;
    if lobby.owner != lan.me()
        && !peer_user_id(lobby.owner).eq_ignore_ascii_case(&local_identity().0)
    {
        return Err(json_error(403, 20013, "not session leader"));
    }
    Ok((lan, lobby))
}

fn update_lan_session(
    lobby_id: &str,
    req: &Request,
    patch_merge: bool,
) -> Result<Lobby, (u16, String)> {
    let (lan, mut lobby) = require_leader(lobby_id)?;
    let body = std::str::from_utf8(&req.body).ok().and_then(Json::parse);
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
                let existing = lobby_attr_str(&lobby, "attributes_json");
                merge_json_objects(existing.as_deref().unwrap_or(""), new_attrs)
            } else {
                new_attrs.to_string()
            };
            set_lobby_attr(&mut lobby, "attributes_json", merged, true);
        }
    }
    let next_ver = lobby_attr_str(&lobby, "version")
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        + 1;
    set_lobby_attr(&mut lobby, "version", next_ver.to_string(), true);
    if let Err(e) = lan.update(lobby_id, Some(&lobby), &[], &[]) {
        crate::log!("accelbyte session: lan.update({lobby_id}) failed: {e:?}");
        return Err(json_error(500, 20000, "session update failed"));
    }
    Ok(lobby)
}

fn merge_json_objects(existing_raw: &str, patch: &Json) -> String {
    const MAX_ATTR_KEYS: usize = 64;
    const MAX_ATTR_BYTES: usize = 64 * 1024;
    let mut base_pairs = match Json::parse(existing_raw) {
        Some(Json::Obj(pairs)) => pairs,
        _ => Vec::new(),
    };
    if let Json::Obj(patch_pairs) = patch {
        for (k, v) in patch_pairs {
            if let Some(slot) = base_pairs.iter_mut().find(|(ek, _)| ek == k) {
                slot.1 = v.clone();
            } else if base_pairs.len() < MAX_ATTR_KEYS {
                base_pairs.push((k.clone(), v.clone()));
            }
        }
    }
    let out = Json::Obj(base_pairs).to_string();
    if out.len() > MAX_ATTR_BYTES {
        existing_raw.to_string()
    } else {
        out
    }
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

fn join_by_code(ns: &str, lan_ns: &str, is_party: bool, req: &Request) -> (u16, String) {
    note_namespace(ns);
    let body = std::str::from_utf8(&req.body).ok().and_then(Json::parse);
    let code = body.as_ref().and_then(|j| j.get_str("code")).unwrap_or("");
    if code.is_empty() {
        return json_error(400, 20002, "missing join code");
    }
    let found = search_lan_sync(lan_ns);
    let target = found
        .into_iter()
        .find(|l| lobby_attr_str(l, "code").is_some_and(|c| c.eq_ignore_ascii_case(code)));
    match target.and_then(|l| join_lan_sync(lan_ns, &l.id)) {
        Some(lobby) => (200, session_resp_json(ns, &lobby, is_party)),
        None => json_error(404, 20041, "join code not found"),
    }
}

fn session_resp_json(ns: &str, lobby: &Lobby, is_party: bool) -> String {
    if is_party {
        lobby_to_party_json(ns, lobby).to_string()
    } else {
        lobby_to_game_session_json(ns, lobby).to_string()
    }
}

#[cfg(test)]
use super::GAME_SESSION_NS;

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
