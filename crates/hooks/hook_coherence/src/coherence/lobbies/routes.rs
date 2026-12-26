use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::random_text;
use crate::util::json::Json;

use super::super::auth::{error_json, local_identity, peer_from_player_id, unix_secs};
use super::super::rooms::{self, room_to_json};
use super::{
    CHAT_SOCK, CloudAttr, INVITE_SOCK, JOIN_CODE_ALPHABET, LobbyRec, MAX_CHAT_LEN,
    MAX_INVITE_TOKENS, MAX_RESERVATIONS, ReservationRec, SIG_SOCK, apply_attr_patch,
    create_lobby_internal, discover_all_lobbies, eval_filter, join_lobby_internal,
    publish_lobby_to_lan, resolve_lobby_field, state, ws,
};

fn handle_search_or_stats(is_stats: bool, parsed: &Json) -> (u16, String) {
    let filter = parsed.get("filter");
    let limit = parsed.get("limit").as_u64().unwrap_or(50).clamp(1, 100) as usize;
    let mut matched: Vec<LobbyRec> = discover_all_lobbies()
        .into_iter()
        .filter(|l| !l.unlisted && !l.closed && eval_filter(l, filter, 0))
        .collect();

    if let Some(sort_key) = parsed.get("sort").get_str("key") {
        let desc = parsed
            .get("sort")
            .get_str("order")
            .is_some_and(|o| o.eq_ignore_ascii_case("desc"));
        matched.sort_by(|a, b| {
            let va = resolve_lobby_field(a, sort_key).and_then(|v| v.as_f64());
            let vb = resolve_lobby_field(b, sort_key).and_then(|v| v.as_f64());
            let ord = va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal);
            if desc { ord.reverse() } else { ord }
        });
    }

    if is_stats {
        let player_total: usize = matched.iter().map(|l| l.players.len()).sum();
        let resp = Json::obj(vec![
            ("lobbies", Json::int(matched.len() as i64)),
            ("players", Json::int(player_total as i64)),
        ]);
        return (200, resp.to_string());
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
        let rec = create_lobby_internal(opts);
        return (200, rec.to_json(true).to_string());
    }
    (404, error_json("ERR_LOBBY_NOT_FOUND", "no matching lobby"))
}

fn handle_join_by_token(resolve_only: bool, parsed: &Json) -> (u16, String) {
    let token = parsed.get_str("token").unwrap_or("");
    let lid = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
        .invite_tokens
        .get(token)
        .cloned();
    let Some(lobby_id) = lid else {
        return (
            404,
            error_json("ERR_LOBBY_INVITE_INVALID", "invalid invite token"),
        );
    };
    if resolve_only {
        let found = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
            .lobbies
            .get(&lobby_id)
            .cloned();
        return match found {
            Some(l) => (200, l.to_json(false).to_string()),
            None => (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found")),
        };
    }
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
    lobby.players.retain(|p| p.player_id != target_pid);
    let leave_push = Json::obj(vec![
        ("lobby_id", Json::str(&lobby.id)),
        ("player_id", Json::str(target_pid)),
    ])
    .to_string();
    let mut owner_push: Option<String> = None;
    let destroy_lan_id = if lobby.players.is_empty() {
        st.lobbies.remove(id).and_then(|l| l.lan_lobby_id)
    } else {
        if lobby.owner_id == target_pid {
            lobby.owner_id = lobby.players[0].player_id.clone();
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
        publish_lobby_to_lan(&mut snap);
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
    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
    let Some(lobby) = st.lobbies.get_mut(id) else {
        return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
    };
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
    publish_lobby_to_lan(&mut snap);
    ws::broadcast_push("/lobbies/reservations", &push);
    (200, push)
}

fn handle_play(id: &str) -> (u16, String) {
    let (region, max_players, sim_slug, name) = {
        let st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        let Some(lobby) = st.lobbies.get(id) else {
            return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
        };
        (
            lobby.region.clone(),
            lobby.max_players,
            lobby.sim_slug.clone(),
            lobby.name.clone(),
        )
    };
    let room = rooms::create_room_for_lobby(&region, max_players, &sim_slug, &name);
    let room_json = room_to_json(&room, true);
    let push = Json::obj(vec![
        ("lobby_id", Json::str(id)),
        ("room", room_json.clone()),
    ])
    .to_string();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        if let Some(lobby) = st.lobbies.get_mut(id) {
            lobby.room = Some(room);
            let mut snap = lobby.clone();
            drop(st);
            publish_lobby_to_lan(&mut snap);
        }
    }
    ws::broadcast_push("/lobbies/play", &push);
    if let Some(lan) = crate::net::lan_if_started() {
        let me = lan.me();
        for (peer, _) in lan.peers() {
            if peer != me {
                let _ = lan.send(
                    peer,
                    SIG_SOCK,
                    0,
                    push.as_bytes(),
                    peerparty_core::SendOpts {
                        reliable: true,
                        allow_delayed: true,
                        auto_accept: true,
                    },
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
                for (peer, _) in lan.peers() {
                    if peer != me {
                        let _ = lan.send(
                            peer,
                            CHAT_SOCK,
                            0,
                            push.as_bytes(),
                            peerparty_core::SendOpts {
                                reliable: true,
                                allow_delayed: true,
                                auto_accept: true,
                            },
                        );
                    }
                }
            }
            (200, "{}".to_string())
        }
        "invite-token" => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            if !st.lobbies.contains_key(id) {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            }
            if st.invite_tokens.len() >= MAX_INVITE_TOKENS
                && let Some(first) = st.invite_tokens.keys().next().cloned()
            {
                st.invite_tokens.remove(&first);
            }
            let token = format!("inv-{}", random_text(16, JOIN_CODE_ALPHABET));
            st.invite_tokens.insert(token.clone(), id.to_string());
            (
                200,
                Json::obj(vec![("token", Json::str(token))]).to_string(),
            )
        }
        "invites" => {
            let (pid, _) = local_identity();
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
                    peerparty_core::SendOpts {
                        reliable: true,
                        allow_delayed: true,
                        auto_accept: true,
                    },
                );
            }
            (200, "{}".to_string())
        }
        "list" | "unlist" | "close" | "open" => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            match action {
                "list" => lobby.unlisted = false,
                "unlist" => lobby.unlisted = true,
                "close" => lobby.closed = true,
                "open" => lobby.closed = false,
                _ => {}
            }
            let mut snap = lobby.clone();
            drop(st);
            publish_lobby_to_lan(&mut snap);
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
            lobby.owner_id = new_owner.to_string();
            let push = Json::obj(vec![
                ("lobby_id", Json::str(&lobby.id)),
                ("owner_id", Json::str(&lobby.owner_id)),
            ])
            .to_string();
            let mut snap = lobby.clone();
            drop(st);
            publish_lobby_to_lan(&mut snap);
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
        ("POST", ["lobbies"]) => (
            200,
            create_lobby_internal(&parsed).to_json(true).to_string(),
        ),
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
            match discover_all_lobbies().into_iter().find(|l| l.id == *id) {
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
            match discover_all_lobbies()
                .into_iter()
                .find(|l| l.join_code.eq_ignore_ascii_case(code))
            {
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
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(*id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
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
            publish_lobby_to_lan(&mut snap);
            ws::broadcast_push("/lobbies/players/attrs", &push);
            (200, "{}".to_string())
        }
        ("PATCH", ["lobbies", id, "attrs"]) => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(*id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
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
            publish_lobby_to_lan(&mut snap);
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
