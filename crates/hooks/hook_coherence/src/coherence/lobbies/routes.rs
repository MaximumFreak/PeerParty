use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::random_text;
use crate::util::json::Json;
use crate::util::time::unix_now as unix_secs;

use super::super::auth::{error_json, local_identity, peer_from_player_id};
use super::super::rooms::{self, room_to_json};
use super::{
    CHAT_SOCK, CloudAttr, INVITE_SOCK, JOIN_CODE_ALPHABET, LobbyRec, MAX_CHAT_LEN,
    MAX_INVITE_TOKENS, MAX_RESERVATIONS, ReservationRec, SIG_SOCK, apply_attr_patch,
    create_lobby_internal, discover_all_lobbies, eval_filter, find_lobby_by_id,
    find_lobby_by_join_code, join_lobby_internal, publish_lobby_to_lan, resolve_lobby_field, state,
    ws,
};

#[derive(Clone, Copy)]
struct TotalF64(f64);

impl TotalF64 {
    fn new(v: f64) -> Self {
        Self(if v == 0.0 { 0.0 } else { v })
    }
}

impl PartialEq for TotalF64 {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for TotalF64 {}

impl PartialOrd for TotalF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TotalF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

fn sort_lobbies_by_field(matched: &mut [LobbyRec], sort_key: &str, desc: bool) {
    if matched.len() < 2 {
        return;
    }
    if desc {
        matched.sort_by_cached_key(|l| {
            std::cmp::Reverse(
                resolve_lobby_field(l, sort_key)
                    .and_then(|v| v.as_f64())
                    .map(TotalF64::new),
            )
        });
    } else {
        matched.sort_by_cached_key(|l| {
            resolve_lobby_field(l, sort_key)
                .and_then(|v| v.as_f64())
                .map(TotalF64::new)
        });
    }
}

fn handle_search_or_stats(is_stats: bool, parsed: &Json) -> (u16, String) {
    let filter = parsed.get("filter");
    let limit = parsed.get("limit").as_u64().unwrap_or(50).clamp(1, 100) as usize;
    let mut matched: Vec<LobbyRec> = discover_all_lobbies()
        .into_iter()
        .filter(|l| !l.unlisted && !l.closed && eval_filter(l, filter, 0))
        .collect();

    if is_stats {
        let player_total: usize = matched.iter().map(|l| l.players.len()).sum();
        let resp = Json::obj(vec![
            ("lobbies", Json::int(matched.len() as i64)),
            ("players", Json::int(player_total as i64)),
        ]);
        return (200, resp.to_string());
    }

    if let Some(sort_key) = parsed.get("sort").get_str("key") {
        let desc = parsed
            .get("sort")
            .get_str("order")
            .is_some_and(|o| o.eq_ignore_ascii_case("desc"));
        sort_lobbies_by_field(&mut matched, sort_key, desc);
    }

    matched.truncate(limit);
    let arr: Vec<Json> = matched.iter().map(|l| l.to_json(false)).collect();
    (
        200,
        Json::obj(vec![("lobbies", Json::Arr(arr))]).to_string(),
    )
}

fn handle_match(parsed: &Json) -> (u16, String) {
    let filter = parsed.get("filter");
    let found = discover_all_lobbies()
        .into_iter()
        .find(|l| !l.unlisted && !l.closed && l.available_slots() > 0 && eval_filter(l, filter, 0));
    if let Some(target) = found {
        return join_lobby_internal(&target.id, parsed);
    }
    if parsed.get_bool("create_if_none").unwrap_or(false) || !parsed.get("create_options").is_null()
    {
        let opts = if !parsed.get("create_options").is_null() {
            parsed.get("create_options")
        } else {
            parsed
        };
        return match create_lobby_internal(opts) {
            Ok(rec) => (200, rec.to_json(true).to_string()),
            Err(err) => (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string())),
        };
    }
    (404, error_json("ERR_LOBBY_NOT_FOUND", "no matching lobby"))
}

fn handle_join_by_token(resolve_only: bool, parsed: &Json) -> (u16, String) {
    let token = parsed.get_str("token").unwrap_or("");
    let lobby_id = {
        let st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        let Some(lid) = st.invite_tokens.get(token) else {
            return (
                404,
                error_json("ERR_LOBBY_INVITE_INVALID", "invalid invite token"),
            );
        };
        if resolve_only {
            let lobby = st.lobbies.get(lid).cloned();
            drop(st);
            return match lobby {
                Some(l) => (200, l.to_json(false).to_string()),
                None => (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found")),
            };
        }
        lid.clone()
    };
    join_lobby_internal(&lobby_id, parsed)
}

fn handle_remove_player(id: &str, target_pid: &str) -> (u16, String) {
    let (local_pid, _) = local_identity();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
    let Some(lobby) = st.lobbies.get_mut(id) else {
        return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
    };
    if target_pid != local_pid && lobby.owner_id != local_pid {
        return (
            403,
            error_json("ERR_LOBBY_ACTION_NOT_ALLOWED", "only owner can kick"),
        );
    }
    let prev = lobby.clone();
    lobby.players.retain(|p| p.player_id != target_pid);
    let leave_push = Json::obj(vec![
        ("lobby_id", Json::str(&lobby.id)),
        ("player_id", Json::str(target_pid)),
    ])
    .to_string();
    let mut owner_push: Option<String> = None;
    let is_local_leave = target_pid == local_pid;
    let destroy_lan_id = if lobby.players.is_empty() {
        st.remove_lobby(id).and_then(|l| l.lan_lobby_id)
    } else {
        if lobby.owner_id == target_pid
            && let Some(first) = lobby.players.first()
        {
            lobby.owner_id = first.player_id.clone();
            owner_push = Some(
                Json::obj(vec![
                    ("lobby_id", Json::str(&lobby.id)),
                    ("owner_id", Json::str(&lobby.owner_id)),
                ])
                .to_string(),
            );
        }
        let mut snap = lobby.clone();
        drop(st);
        let non_owner_leave = is_local_leave
            && snap
                .lan_lobby_id
                .as_deref()
                .zip(crate::net::lan_if_started())
                .is_some_and(|(lid, lan)| !lan.is_owner(lid));
        if non_owner_leave {
            if let Some(lid) = snap.lan_lobby_id.as_deref()
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.leave(lid);
            }
        } else {
            if let Err(err) = publish_lobby_to_lan(&mut snap) {
                lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
                    .insert_lobby(prev.id.clone(), prev);
                return (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string()));
            }
            if is_local_leave
                && let Some(lid) = snap.lan_lobby_id.as_deref()
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.leave(lid);
            }
        }
        ws::broadcast_push("/lobbies/player/leave", &leave_push);
        if let Some(op) = owner_push {
            ws::broadcast_push("/lobbies/owner", &op);
        }
        return (200, "{}".to_string());
    };
    drop(st);
    if let Some(lid) = destroy_lan_id
        && let Some(lan) = crate::net::lan_if_started()
    {
        let _ = lan.destroy(&lid);
    }
    ws::broadcast_push("/lobbies/player/leave", &leave_push);
    (200, "{}".to_string())
}

fn handle_reservations(id: &str, parsed: &Json) -> (u16, String) {
    let (local_pid, _) = local_identity();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
    let Some(lobby) = st.lobbies.get_mut(id) else {
        return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
    };
    if lobby.owner_id != local_pid {
        return (
            403,
            error_json(
                "ERR_LOBBY_ACTION_NOT_ALLOWED",
                "only owner can manage reservations",
            ),
        );
    }
    let prev = lobby.clone();
    lobby.prune_expired_reservations();
    let now = unix_secs();
    let timeout = parsed
        .get("timeout_seconds")
        .as_i64()
        .unwrap_or(lobby.max_reservation_timeout_secs)
        .clamp(5, 300);
    for item in parsed.get("player_ids").as_arr() {
        if lobby.reservations.len() >= MAX_RESERVATIONS
            || lobby.occupied_slots() >= lobby.max_players
        {
            break;
        }
        if let Some(rpid) = item.as_str()
            && !lobby.players.iter().any(|p| p.player_id == rpid)
            && !lobby.reservations.iter().any(|r| r.player_id == rpid)
        {
            lobby.reservations.push(ReservationRec {
                player_id: rpid.to_string(),
                expires_at: now + timeout,
            });
        }
    }
    let push = Json::obj(vec![
        ("lobby_id", Json::str(&lobby.id)),
        (
            "reservations",
            Json::Arr(
                lobby
                    .reservations
                    .iter()
                    .map(ReservationRec::to_json)
                    .collect(),
            ),
        ),
    ])
    .to_string();
    let mut snap = lobby.clone();
    drop(st);
    if let Err(err) = publish_lobby_to_lan(&mut snap) {
        lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
            .insert_lobby(prev.id.clone(), prev);
        return (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string()));
    }
    ws::broadcast_push("/lobbies/reservations", &push);
    (200, push)
}

fn handle_play(id: &str) -> (u16, String) {
    let (local_pid, _) = local_identity();
    let (region, max_players, sim_slug, name, member_pids) = {
        let st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        let Some(lobby) = st.lobbies.get(id) else {
            return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
        };
        if lobby.owner_id != local_pid {
            return (
                403,
                error_json("ERR_LOBBY_ACTION_NOT_ALLOWED", "only owner can start play"),
            );
        }
        let mut pids: Vec<String> = lobby.players.iter().map(|p| p.player_id.clone()).collect();
        if !lobby.owner_id.is_empty() && !pids.iter().any(|p| p == &lobby.owner_id) {
            pids.push(lobby.owner_id.clone());
        }
        (
            lobby.region.clone(),
            lobby.max_players,
            lobby.sim_slug.clone(),
            lobby.name.clone(),
            pids,
        )
    };
    let room = match rooms::create_room_for_lobby(&region, max_players, &sim_slug, &name) {
        Ok(r) => r,
        Err(err) => return (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string())),
    };
    let room_uid = room.unique_id;
    let room_json = room_to_json(&room, true);
    let public_room_json = room_to_json(&room, false);
    let push = Json::obj(vec![
        ("lobby_id", Json::str(id)),
        ("room", public_room_json),
    ])
    .to_string();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        let Some(lobby) = st.lobbies.get_mut(id) else {
            drop(st);
            rooms::remove_room_for_lobby(room_uid);
            return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
        };
        let prev = lobby.clone();
        lobby.room = Some(room);
        let mut snap = lobby.clone();
        drop(st);
        if let Err(err) = publish_lobby_to_lan(&mut snap) {
            rooms::remove_room_for_lobby(room_uid);
            lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
                .insert_lobby(prev.id.clone(), prev);
            return (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string()));
        }
    }
    ws::broadcast_push("/lobbies/play", &push);
    if let Some(lan) = crate::net::lan_if_started() {
        let me = lan.me();
        for mp in &member_pids {
            if let Some(peer) = peer_from_player_id(mp)
                && peer != me
            {
                let _ = lan.send(
                    peer,
                    SIG_SOCK,
                    0,
                    push.as_bytes(),
                    peerparty_core::SendOpts::RELIABLE,
                );
            }
        }
    }
    (200, Json::obj(vec![("room", room_json)]).to_string())
}

fn handle_lobby_action(id: &str, action: &str, parsed: &Json) -> (u16, String) {
    match action {
        "messages" => {
            let (pid, _) = local_identity();
            let member_pids: Vec<String> = {
                let st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
                let Some(lobby) = st.lobbies.get(id) else {
                    return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
                };
                if lobby.owner_id != pid && !lobby.players.iter().any(|p| p.player_id == pid) {
                    return (
                        403,
                        error_json(
                            "ERR_LOBBY_ACTION_NOT_ALLOWED",
                            "must be lobby member to send message",
                        ),
                    );
                }
                let mut pids: Vec<String> =
                    lobby.players.iter().map(|p| p.player_id.clone()).collect();
                if !lobby.owner_id.is_empty() && !pids.iter().any(|p| p == &lobby.owner_id) {
                    pids.push(lobby.owner_id.clone());
                }
                pids
            };
            let text: String = parsed
                .get_str("message")
                .or_else(|| parsed.get_str("text"))
                .unwrap_or("")
                .chars()
                .take(MAX_CHAT_LEN)
                .collect();
            let push = Json::obj(vec![
                ("lobby_id", Json::str(id)),
                ("sender_id", Json::str(&pid)),
                ("message", Json::str(&text)),
                ("ts", Json::int(unix_secs())),
            ])
            .to_string();
            ws::broadcast_push("/lobbies/messages", &push);
            if let Some(lan) = crate::net::lan_if_started() {
                let me = lan.me();
                for mp in &member_pids {
                    if let Some(peer) = peer_from_player_id(mp)
                        && peer != me
                    {
                        let _ = lan.send(
                            peer,
                            CHAT_SOCK,
                            0,
                            push.as_bytes(),
                            peerparty_core::SendOpts::RELIABLE,
                        );
                    }
                }
            }
            (200, "{}".to_string())
        }
        "invite-token" => {
            let (local_pid, _) = local_identity();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get(id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            if lobby.owner_id != local_pid
                && !lobby.players.iter().any(|p| p.player_id == local_pid)
            {
                return (
                    403,
                    error_json(
                        "ERR_LOBBY_ACTION_NOT_ALLOWED",
                        "must be lobby member to create invite token",
                    ),
                );
            }
            while st.invite_tokens.len() >= MAX_INVITE_TOKENS {
                let Some(oldest) = st.invite_token_order.pop_front() else {
                    break;
                };
                st.invite_tokens.remove(&oldest);
            }
            let token = format!("inv-{}", random_text(16, JOIN_CODE_ALPHABET));
            st.invite_token_order.push_back(token.clone());
            st.invite_tokens.insert(token.clone(), id.to_string());
            (
                200,
                Json::obj(vec![("token", Json::str(token))]).to_string(),
            )
        }
        "invites" => {
            let (pid, _) = local_identity();
            {
                let st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
                let Some(lobby) = st.lobbies.get(id) else {
                    return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
                };
                if lobby.owner_id != pid && !lobby.players.iter().any(|p| p.player_id == pid) {
                    return (
                        403,
                        error_json(
                            "ERR_LOBBY_ACTION_NOT_ALLOWED",
                            "must be lobby member to send invite",
                        ),
                    );
                }
            }
            let target_pid = parsed.get_str("player_id").unwrap_or("");
            let push = Json::obj(vec![
                ("lobby_id", Json::str(id)),
                ("from_player_id", Json::str(&pid)),
                ("to_player_id", Json::str(target_pid)),
            ])
            .to_string();
            if let Some(target_peer) = peer_from_player_id(target_pid)
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.send(
                    target_peer,
                    INVITE_SOCK,
                    0,
                    push.as_bytes(),
                    peerparty_core::SendOpts::RELIABLE,
                );
            }
            (200, "{}".to_string())
        }
        "list" | "unlist" | "close" | "open" => {
            let (local_pid, _) = local_identity();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            if lobby.owner_id != local_pid {
                return (
                    403,
                    error_json(
                        "ERR_LOBBY_ACTION_NOT_ALLOWED",
                        "only owner can modify lobby state",
                    ),
                );
            }
            let prev = lobby.clone();
            match action {
                "list" => lobby.unlisted = false,
                "unlist" => lobby.unlisted = true,
                "close" => lobby.closed = true,
                "open" => lobby.closed = false,
                _ => {}
            }
            let mut snap = lobby.clone();
            drop(st);
            if let Err(err) = publish_lobby_to_lan(&mut snap) {
                lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
                    .insert_lobby(prev.id.clone(), prev);
                return (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string()));
            }
            (200, "{}".to_string())
        }
        "owner" => {
            let (local_pid, _) = local_identity();
            let new_owner = parsed
                .get_str("owner_id")
                .or_else(|| parsed.get_str("player_id"))
                .unwrap_or("");
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            if lobby.owner_id != local_pid {
                return (
                    403,
                    error_json(
                        "ERR_LOBBY_ACTION_NOT_ALLOWED",
                        "only owner can transfer ownership",
                    ),
                );
            }
            if new_owner.is_empty() {
                return (400, error_json("ERR_INVALID_INPUT", "owner_id required"));
            }
            if !lobby.players.iter().any(|p| p.player_id == new_owner) {
                return (
                    400,
                    error_json("ERR_INVALID_INPUT", "new owner must be in lobby"),
                );
            }
            let prev = lobby.clone();
            lobby.owner_id = new_owner.to_string();
            let push = Json::obj(vec![
                ("lobby_id", Json::str(&lobby.id)),
                ("owner_id", Json::str(&lobby.owner_id)),
            ])
            .to_string();
            let mut snap = lobby.clone();
            drop(st);
            if let Err(err) = publish_lobby_to_lan(&mut snap) {
                lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
                    .insert_lobby(prev.id.clone(), prev);
                return (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string()));
            }
            ws::broadcast_push("/lobbies/owner", &push);
            (200, "{}".to_string())
        }
        "reservations" => handle_reservations(id, parsed),
        "play" => handle_play(id),
        _ => (
            404,
            error_json("ERR_LOBBY_NOT_FOUND", "lobby route not found"),
        ),
    }
}

/// Handles all `/lobbies*` endpoints.
pub fn handle_lobbies(method: &str, raw_path: &str, body: &str) -> (u16, String) {
    let clean = raw_path.split('?').next().unwrap_or(raw_path);
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body).unwrap_or(Json::Null);

    match (method, segs.as_slice()) {
        ("POST", ["lobbies"]) => match create_lobby_internal(&parsed) {
            Ok(rec) => (200, rec.to_json(true).to_string()),
            Err(err) => (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string())),
        },
        ("POST", ["lobbies", "search"]) => handle_search_or_stats(false, &parsed),
        ("POST", ["lobbies", "stats"]) => handle_search_or_stats(true, &parsed),
        ("POST", ["lobbies", "match"]) => handle_match(&parsed),
        ("GET", ["lobbies"]) => {
            let ids_param = raw_path
                .split_once('?')
                .and_then(|(_, qs)| qs.split('&').find_map(|pair| pair.strip_prefix("ids=")))
                .unwrap_or("");
            let wanted_ids: Vec<&str> = ids_param.split(',').filter(|s| !s.is_empty()).collect();
            let all = discover_all_lobbies();
            let list: Vec<Json> = all
                .iter()
                .filter(|l| {
                    if wanted_ids.is_empty() {
                        !l.unlisted
                    } else {
                        wanted_ids.contains(&l.id.as_str())
                    }
                })
                .map(|l| l.to_json(false))
                .collect();
            (
                200,
                Json::obj(vec![("lobbies", Json::Arr(list))]).to_string(),
            )
        }
        ("GET", ["lobbies", id]) => {
            let (pid, _) = local_identity();
            match find_lobby_by_id(id) {
                Some(l) => {
                    let is_member = l.players.iter().any(|p| p.player_id == pid);
                    (200, l.to_json(is_member).to_string())
                }
                None => (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found")),
            }
        }
        ("POST", ["lobbies", "join-by-code"]) => {
            let code = parsed
                .get_str("join_code")
                .or_else(|| parsed.get_str("code"))
                .unwrap_or("");
            if code.is_empty() {
                return (
                    400,
                    error_json("ERR_LOBBY_JOIN_CODE_INVALID", "join code required"),
                );
            }
            match find_lobby_by_join_code(code) {
                Some(l) => join_lobby_internal(&l.id, &parsed),
                None => (
                    404,
                    error_json("ERR_LOBBY_JOIN_CODE_INVALID", "join code not found"),
                ),
            }
        }
        ("POST", ["lobbies", "join-by-token"]) => handle_join_by_token(false, &parsed),
        ("POST", ["lobbies", "invites", "resolve"]) => handle_join_by_token(true, &parsed),
        ("POST", ["lobbies", id, "players"]) => join_lobby_internal(id, &parsed),
        ("DELETE", ["lobbies", id, "players", target_pid]) => handle_remove_player(id, target_pid),
        ("PATCH", ["lobbies", id, "players", target_pid, "attrs"]) => {
            let (local_pid, _) = local_identity();
            if *target_pid != local_pid {
                return (
                    403,
                    error_json("ERR_FORBIDDEN", "cannot modify another player's attrs"),
                );
            }
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(*id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            let prev = lobby.clone();
            let Some(player) = lobby
                .players
                .iter_mut()
                .find(|p| p.player_id == *target_pid)
            else {
                return (404, error_json("ERR_NOT_FOUND", "player not in lobby"));
            };
            apply_attr_patch(&mut player.attributes, parsed.get("attributes").as_arr());
            let push = Json::obj(vec![
                ("lobby_id", Json::str(&lobby.id)),
                ("player_id", Json::str(&player.player_id)),
                (
                    "attributes",
                    Json::Arr(player.attributes.iter().map(CloudAttr::to_json).collect()),
                ),
            ])
            .to_string();
            let mut snap = lobby.clone();
            drop(st);
            if let Err(err) = publish_lobby_to_lan(&mut snap) {
                lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
                    .insert_lobby(prev.id.clone(), prev);
                return (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string()));
            }
            ws::broadcast_push("/lobbies/players/attrs", &push);
            (200, "{}".to_string())
        }
        ("PATCH", ["lobbies", id, "attrs"]) => {
            let (local_pid, _) = local_identity();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(*id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            if lobby.owner_id != local_pid {
                return (
                    403,
                    error_json("ERR_FORBIDDEN", "only lobby owner can modify lobby attrs"),
                );
            }
            let prev = lobby.clone();
            apply_attr_patch(&mut lobby.attributes, parsed.get("attributes").as_arr());
            let push = Json::obj(vec![
                ("lobby_id", Json::str(&lobby.id)),
                (
                    "attributes",
                    Json::Arr(lobby.attributes.iter().map(CloudAttr::to_json).collect()),
                ),
            ])
            .to_string();
            let mut snap = lobby.clone();
            drop(st);
            if let Err(err) = publish_lobby_to_lan(&mut snap) {
                lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
                    .insert_lobby(prev.id.clone(), prev);
                return (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string()));
            }
            ws::broadcast_push("/lobbies/attrs", &push);
            (200, "{}".to_string())
        }
        ("POST", ["lobbies", id, action]) => handle_lobby_action(id, action, &parsed),
        _ => (
            404,
            error_json("ERR_LOBBY_NOT_FOUND", "lobby route not found"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lobby_with_score(id: &str, score: Option<Json>) -> LobbyRec {
        let attributes = match score {
            Some(val) => vec![CloudAttr {
                key: "score".to_string(),
                val,
                is_public: Some(true),
                idx: None,
                aggr: None,
            }],
            None => Vec::new(),
        };
        LobbyRec {
            id: id.to_string(),
            name: String::new(),
            region: String::new(),
            tag: String::new(),
            max_players: 4,
            closed: false,
            unlisted: false,
            is_private: false,
            secret: String::new(),
            invite_permissions: String::new(),
            join_code: String::new(),
            hide_from_presence: false,
            max_reservations_per_req: 0,
            max_reservation_timeout_secs: 0,
            owner_id: String::new(),
            sim_slug: String::new(),
            room: None,
            players: Vec::new(),
            attributes,
            reservations: Vec::new(),
            created_at: 0,
            lan_lobby_id: None,
        }
    }

    fn sort_lobbies_ref(matched: &mut [LobbyRec], sort_key: &str, desc: bool) {
        matched.sort_by(|a, b| {
            let va = resolve_lobby_field(a, sort_key).and_then(|v| v.as_f64());
            let vb = resolve_lobby_field(b, sort_key).and_then(|v| v.as_f64());
            let ord = va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal);
            if desc { ord.reverse() } else { ord }
        });
    }

    fn ids(lobbies: &[LobbyRec]) -> Vec<&str> {
        lobbies.iter().map(|l| l.id.as_str()).collect()
    }

    #[test]
    fn sort_lobbies_by_field_matches_reference_asc_desc_ties_and_missing() {
        let base = vec![
            lobby_with_score("ten", Some(Json::int(10))),
            lobby_with_score("miss-a", None),
            lobby_with_score("two-a", Some(Json::Num(2.0))),
            lobby_with_score("neg", Some(Json::Num(-3.5))),
            lobby_with_score("two-b", Some(Json::int(2))),
            lobby_with_score("miss-b", None),
            lobby_with_score("non-num", Some(Json::str("abc"))),
        ];

        for desc in [false, true] {
            let mut got = base.clone();
            let mut want = base.clone();
            sort_lobbies_by_field(&mut got, "score", desc);
            sort_lobbies_ref(&mut want, "score", desc);
            assert_eq!(ids(&got), ids(&want), "desc={desc}");
        }

        // Ascending: missing/non-numeric (stable) -> -3.5 -> 2.0 (stable) -> 10.
        let mut asc = base.clone();
        sort_lobbies_by_field(&mut asc, "score", false);
        assert_eq!(
            ids(&asc),
            vec![
                "miss-a", "miss-b", "non-num", "neg", "two-a", "two-b", "ten"
            ]
        );

        // Descending: 10 -> 2.0 (stable) -> -3.5 -> missing/non-numeric (stable).
        let mut dsc = base;
        sort_lobbies_by_field(&mut dsc, "score", true);
        assert_eq!(
            ids(&dsc),
            vec![
                "ten", "two-a", "two-b", "neg", "miss-a", "miss-b", "non-num"
            ]
        );
    }

    #[test]
    fn sort_lobbies_by_field_handles_neg_zero_and_pos_zero_as_equal() {
        let mut lobbies = vec![
            lobby_with_score("pos", Some(Json::Num(0.0))),
            lobby_with_score("neg", Some(Json::Num(-0.0))),
        ];
        sort_lobbies_by_field(&mut lobbies, "score", false);
        assert_eq!(ids(&lobbies), vec!["pos", "neg"]);
        sort_lobbies_by_field(&mut lobbies, "score", true);
        assert_eq!(ids(&lobbies), vec!["pos", "neg"]);
    }
}
