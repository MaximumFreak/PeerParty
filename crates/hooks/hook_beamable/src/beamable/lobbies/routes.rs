use std::collections::BTreeMap;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{random_text, uuid};
use crate::util::json::Json;

use super::super::auth::{error_json, iso_utc, local_identity, unix_secs};
use super::{
    LobbyPlayerRec, LobbyRec, MAX_DATA_ENTRIES, MAX_TAGS, PASSCODE_ALPHABET, discover_all_lobbies,
    emit_lobby_event, find_lobby_by_id, find_lobby_by_passcode, find_lobby_by_player,
    join_lobby_by_rec, parse_tags, publish_lobby_to_lan, remove_player_from_lobby, state,
    sync_lobby_lan_id,
};

fn list_lobbies(query: Option<&str>) -> (u16, String) {
    let params = query.map(crate::util::http::parse_form).unwrap_or_default();
    let skip = crate::util::http::query_one_ignore_case(&params, "Skip")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = crate::util::http::query_one_ignore_case(&params, "Limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 100);
    let match_type = crate::util::http::query_one_ignore_case(&params, "MatchType").unwrap_or("");
    let list: Vec<Json> = discover_all_lobbies()
        .into_iter()
        .filter(|l| l.restriction != "Closed")
        .filter(|l| match_type.is_empty() || l.match_type == match_type)
        .skip(skip)
        .take(limit)
        .map(|l| l.to_json())
        .collect();
    (
        200,
        Json::obj(vec![("results", Json::Arr(list))]).to_string(),
    )
}

fn create_lobby(local_pid: String, parsed: &Json) -> (u16, String) {
    let lobby_id = uuid();
    let now = iso_utc(unix_secs());
    let name: String = parsed
        .get_str("name")
        .unwrap_or("LAN Lobby")
        .chars()
        .take(128)
        .collect();
    let description: String = parsed
        .get_str("description")
        .unwrap_or("")
        .chars()
        .take(512)
        .collect();
    let restriction: String = parsed
        .get_str("restriction")
        .filter(|s| !s.is_empty())
        .unwrap_or("Open")
        .chars()
        .take(64)
        .collect();
    let match_type: String = parsed
        .get_str("matchType")
        .unwrap_or("")
        .chars()
        .take(64)
        .collect();
    let max_players = parsed.get("maxPlayers").as_i64().unwrap_or(8).clamp(1, 100) as i32;
    let passcode_len = parsed
        .get("passcodeLength")
        .as_u64()
        .unwrap_or(if restriction == "Closed" { 6 } else { 0 })
        .clamp(0, 16) as usize;
    let passcode = if passcode_len > 0 {
        random_text(passcode_len, PASSCODE_ALPHABET)
    } else {
        String::new()
    };
    let mut data = BTreeMap::new();
    for (k, v) in parsed.get("data").as_obj() {
        if data.len() < MAX_DATA_ENTRIES {
            data.insert(
                k.clone(),
                v.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string()),
            );
        }
    }
    let host_player = LobbyPlayerRec {
        player_id: local_pid.clone(),
        tags: parse_tags(parsed.get("playerTags").as_arr()),
        joined: now.clone(),
    };
    let mut rec = LobbyRec {
        lobby_id: lobby_id.clone(),
        lan_id: None,
        lan_lobby: None,
        match_type,
        created: now,
        name,
        description,
        host: local_pid,
        players: vec![host_player],
        passcode,
        restriction,
        max_players,
        data,
    };
    if let Err(err) = publish_lobby_to_lan(&mut rec) {
        return (500, error_json(500, "ERR_LAN_SYNC", &err.to_string()));
    }
    let resp = rec.to_json().to_string();
    let evicted = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        st.insert_lobby(lobby_id.clone(), rec)
    };
    super::leave_lan_lobbies(evicted);
    emit_lobby_event("LobbyCreated", &lobby_id);
    (200, resp)
}

fn update_lobby_metadata(id: &str, local_pid: &str, parsed: &Json) -> (u16, String) {
    let mut updated: Option<(LobbyRec, LobbyRec)> = None;
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        if let Some(lobby) = st.lobbies.get_mut(id) {
            if lobby.host != local_pid {
                return (
                    403,
                    error_json(403, "ERR_FORBIDDEN", "only lobby host can update metadata"),
                );
            }
            if let Some(nh) = parsed.get_str("newHost")
                && !nh.is_empty()
                && !lobby.players.iter().any(|p| p.player_id == nh)
            {
                return (
                    400,
                    error_json(400, "ERR_INVALID_INPUT", "newHost must be in lobby"),
                );
            }
            let prev = lobby.clone();
            if let Some(n) = parsed.get_str("name") {
                lobby.name = n.chars().take(128).collect();
            }
            if let Some(d) = parsed.get_str("description") {
                lobby.description = d.chars().take(512).collect();
            }
            if let Some(r) = parsed.get_str("restriction") {
                lobby.restriction = r.chars().take(64).collect();
            }
            if let Some(mt) = parsed.get_str("matchType") {
                lobby.match_type = mt.chars().take(64).collect();
            }
            if let Some(mp) = parsed.get("maxPlayers").as_i64() {
                lobby.max_players = mp.clamp(1, 100) as i32;
            }
            if let Some(nh) = parsed.get_str("newHost")
                && !nh.is_empty()
            {
                lobby.host = nh.to_string();
            }
            for (k, v) in parsed.get("data").get("updates").as_obj() {
                if k.len() > 128 {
                    continue;
                }
                let val_str = v
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string());
                if val_str.len() <= 4096
                    && (lobby.data.len() < MAX_DATA_ENTRIES || lobby.data.contains_key(k))
                {
                    lobby.data.insert(k.clone(), val_str);
                }
            }
            for del in parsed.get("data").get("deletes").as_arr() {
                if let Some(k) = del.as_str() {
                    lobby.data.remove(k);
                }
            }
            updated = Some((prev, lobby.clone()));
        }
    }
    let Some((prev, mut snap)) = updated else {
        return (
            404,
            error_json(404, "ERR_LOBBY_NOT_FOUND", "lobby not found"),
        );
    };
    if let Err(err) = publish_lobby_to_lan(&mut snap) {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        st.lobbies.insert(id.to_string(), prev);
        return (500, error_json(500, "ERR_LAN_SYNC", &err.to_string()));
    }
    sync_lobby_lan_id(id, snap.lan_id.as_deref());
    let resp = snap.to_json().to_string();
    emit_lobby_event("DataChanged", id);
    (200, resp)
}

fn update_lobby_tags(id: &str, local_pid: &str, parsed: &Json, delete: bool) -> (u16, String) {
    let target_pid = parsed
        .get_str("playerId")
        .filter(|s| !s.is_empty())
        .unwrap_or(local_pid)
        .to_string();
    let mut updated: Option<(LobbyRec, LobbyRec)> = None;
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        if let Some(lobby) = st.lobbies.get_mut(id) {
            if target_pid != local_pid && lobby.host != local_pid {
                return (
                    403,
                    error_json(
                        403,
                        "ERR_FORBIDDEN",
                        "only player or lobby host can update tags",
                    ),
                );
            }
            let prev = lobby.clone();
            if let Some(p) = lobby.players.iter_mut().find(|p| p.player_id == target_pid) {
                if delete {
                    for item in parsed.get("tags").as_arr() {
                        if let Some(k) = item.as_str().or_else(|| item.get_str("name")) {
                            p.tags.remove(k);
                        }
                    }
                } else {
                    let replace = parsed.get_bool("replace") == Some(true);
                    let new_tags = parse_tags(parsed.get("tags").as_arr());
                    if replace {
                        p.tags = new_tags;
                    } else {
                        for (k, v) in new_tags {
                            if p.tags.len() < MAX_TAGS || p.tags.contains_key(&k) {
                                p.tags.insert(k, v);
                            }
                        }
                    }
                }
                updated = Some((prev, lobby.clone()));
            }
        }
    }
    let Some((prev, mut snap)) = updated else {
        return (
            404,
            error_json(404, "ERR_LOBBY_NOT_FOUND", "lobby or player not found"),
        );
    };
    if let Err(err) = publish_lobby_to_lan(&mut snap) {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        st.lobbies.insert(id.to_string(), prev);
        return (500, error_json(500, "ERR_LAN_SYNC", &err.to_string()));
    }
    sync_lobby_lan_id(id, snap.lan_id.as_deref());
    let resp = snap.to_json().to_string();
    emit_lobby_event("DataChanged", id);
    (200, resp)
}

/// Handles `/api/lobbies*` and `/api/players/{playerId}/lobbies`.
pub fn handle_lobbies(method: &str, path: &str, body: &str) -> (u16, String) {
    let (tag, _) = local_identity();
    let local_pid = tag.to_string();
    let (clean, query) = match path.split_once('?') {
        Some((c, q)) => (c, Some(q)),
        None => (path, None),
    };
    let clean = clean.trim_end_matches('/');
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body).unwrap_or(Json::Null);

    match (method, segs.as_slice()) {
        ("GET", ["api", "lobbies"]) => list_lobbies(query),
        ("POST", ["api", "lobbies"]) => create_lobby(local_pid, &parsed),
        ("PUT", ["api", "lobbies", "passcode"]) => {
            let code = parsed.get_str("passcode").unwrap_or("").trim();
            if code.is_empty() {
                return (
                    400,
                    error_json(400, "ERR_INVALID_PASSCODE", "passcode is required"),
                );
            }
            let found = find_lobby_by_passcode(code);
            match found {
                Some(target) => {
                    join_lobby_by_rec(target, &local_pid, parse_tags(parsed.get("tags").as_arr()))
                }
                None => (
                    404,
                    error_json(404, "ERR_LOBBY_NOT_FOUND", "no lobby matches passcode"),
                ),
            }
        }
        ("GET", ["api", "lobbies", id]) => find_lobby_by_id(id)
            .map(|l| (200, l.to_json().to_string()))
            .unwrap_or_else(|| {
                (
                    404,
                    error_json(404, "ERR_LOBBY_NOT_FOUND", "lobby not found"),
                )
            }),
        ("PUT", ["api", "lobbies", id]) => {
            let found = find_lobby_by_id(id);
            match found {
                Some(target) => {
                    join_lobby_by_rec(target, &local_pid, parse_tags(parsed.get("tags").as_arr()))
                }
                None => (
                    404,
                    error_json(404, "ERR_LOBBY_NOT_FOUND", "lobby not found"),
                ),
            }
        }
        ("DELETE", ["api", "lobbies", id]) => {
            let target_pid = parsed
                .get_str("playerId")
                .filter(|s| !s.is_empty())
                .unwrap_or(&local_pid)
                .to_string();
            remove_player_from_lobby(id, &local_pid, &target_pid, target_pid != local_pid)
        }
        ("PUT", ["api", "lobbies", id, "metadata"]) => {
            update_lobby_metadata(id, &local_pid, &parsed)
        }
        ("PUT", ["api", "lobbies", id, "tags"]) => {
            update_lobby_tags(id, &local_pid, &parsed, false)
        }
        ("DELETE", ["api", "lobbies", id, "tags"]) => {
            update_lobby_tags(id, &local_pid, &parsed, true)
        }
        ("POST", ["api", "lobbies", id, "server"]) => {
            emit_lobby_event("DataChanged", id);
            (
                200,
                Json::obj(vec![("lobbyId", Json::str(*id))]).to_string(),
            )
        }
        ("GET", ["api", "players", player_id, "lobbies"]) => find_lobby_by_player(player_id)
            .map(|l| (200, l.to_json().to_string()))
            .unwrap_or_else(|| {
                (
                    404,
                    error_json(404, "ERR_LOBBY_NOT_FOUND", "player is not in a lobby"),
                )
            }),
        ("DELETE", ["api", "players", player_id, "lobbies"]) => {
            let lobby_id = {
                let st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
                st.lobbies
                    .values()
                    .find(|l| l.players.iter().any(|p| p.player_id == *player_id))
                    .map(|l| l.lobby_id.clone())
            };
            if let Some(id) = lobby_id {
                let (code, body) =
                    remove_player_from_lobby(&id, &local_pid, player_id, *player_id != local_pid);
                if code == 403 {
                    return (code, body);
                }
            }
            (200, "{}".to_string())
        }
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "lobby endpoint not found"),
        ),
    }
}
