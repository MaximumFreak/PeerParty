use super::super::auth::{peer_from_pragma_id, response_type_for, rpc_error, rpc_response};
use super::*;

fn create_game_instance(
    local_peer: PeerId,
    local_player_id: &str,
    port_override: Option<u16>,
    ext_json: &str,
) -> GameInstanceRec {
    // Elect the party leader (or local player) as host and create a LAN game instance.
    let (host_player_id, host_peer, players) = {
        let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        if let Some(pid) = st.current_party_id.as_deref()
            && let Some(party) = st.parties.get(pid)
        {
            let leader = party
                .players
                .iter()
                .find(|p| p.is_leader)
                .map(|p| p.player_id.clone())
                .unwrap_or_else(|| local_player_id.to_string());
            let peer = peer_from_pragma_id(&leader).or(Some(local_peer));
            let plist: Vec<String> = party.players.iter().map(|p| p.player_id.clone()).collect();
            (leader, peer, plist)
        } else {
            (
                local_player_id.to_string(),
                Some(local_peer),
                vec![local_player_id.to_string()],
            )
        }
    };

    let mut game = GameInstanceRec {
        game_instance_id: uuid(),
        lan_id: None,
        host_player_id,
        host_ip: resolve_host_ip(host_peer),
        host_port: port_override.unwrap_or(DEFAULT_GAME_PORT),
        version: 1,
        ext: clamp_str(ext_json, MAX_EXT_LEN),
        players,
        linked: true,
    };
    publish_game_to_lan(&mut game);

    let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
    st.insert_game(game.clone());
    game
}

pub(super) fn create_or_join_match_game_instance(
    local_peer: PeerId,
    local_player_id: &str,
    port_override: Option<u16>,
    ext_json: &str,
) -> GameInstanceRec {
    // Check if another LAN peer already advertised an open Pragma game instance.
    for lob in search_lan_lobbies(GAME_NS) {
        if let Some(mut game) = GameInstanceRec::from_lan_lobby(&lob) {
            if game.players.len() < MAX_PARTY_PLAYERS
                && !game.players.iter().any(|p| p == local_player_id)
            {
                game.players.push(local_player_id.to_string());
            }
            if let Some(lan) = crate::net::lan_if_started() {
                let _ = lan.join(&lob);
            }
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
            st.insert_game(game.clone());
            return game;
        }
    }

    create_game_instance(local_peer, local_player_id, port_override, ext_json)
}

pub(super) fn handle_matchmaking_rpc(
    request_id: u64,
    rpc_type: &str,
    payload: &Json,
) -> (u16, String) {
    let (local_peer, _, _, _) = local_identity();
    let local_player_id = player_id_of(local_peer);
    let resp_type = response_type_for(rpc_type);

    match rpc_type {
        "MatchmakingRpc.EnterMatchmakingV2Request" | "MatchmakingRpc.EnterMatchmakingV1Request" => {
            let ext = payload.get("ext").to_string();
            let mm_id = uuid();
            lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer").matchmaking_id =
                Some(mm_id.clone());
            let game = create_or_join_match_game_instance(local_peer, &local_player_id, None, &ext);
            broadcast_game_ready(&game);
            let body = Json::obj(vec![
                ("matchmakingId", Json::str(mm_id)),
                ("gameInstanceId", Json::str(game.game_instance_id)),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "MatchmakingRpc.LeaveMatchmakingV1Request" | "MatchmakingRpc.LeaveMatchmakingV2Request" => {
            lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer").matchmaking_id = None;
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "MatchmakingRpc.GetMatchmakingInfoV2Request"
        | "MatchmakingRpc.QueryMatchmakingStatusV1Request" => {
            let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
            let in_mm = st.matchmaking_id.is_some();
            let body = Json::obj(vec![
                ("inMatchmaking", Json::Bool(in_mm)),
                (
                    "matchmakingId",
                    Json::str(st.matchmaking_id.as_deref().unwrap_or("")),
                ),
                ("queueInfo", Json::Arr(Vec::new())),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        _ => (200, rpc_response(request_id, &resp_type, Json::obj(vec![]))),
    }
}

pub(super) fn handle_game_instance_rpc(
    request_id: u64,
    rpc_type: &str,
    payload: &Json,
) -> (u16, String) {
    let (local_peer, _, _, _) = local_identity();
    let local_player_id = player_id_of(local_peer);
    let resp_type = response_type_for(rpc_type);

    match rpc_type {
        "GameInstanceRpc.CreateV1Request" | "GameInstanceRpc.CreateAndLinkV1Request" => {
            let port = payload.get_u16("port");
            let ext = payload.get("ext").to_string();
            let game = create_game_instance(local_peer, &local_player_id, port, &ext);
            broadcast_game_ready(&game);
            let body = Json::obj(vec![
                ("gameInstanceId", Json::str(&game.game_instance_id)),
                ("gameInstance", game.to_json()),
                ("hostConnectionDetails", game.host_connection_details_json()),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "GameInstanceRpc.JoinGameInstanceV1Request" => {
            let gid = payload.get_str("gameInstanceId").unwrap_or("").trim();
            let mut found = {
                let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                if gid.is_empty() {
                    st.current_game_id
                        .as_deref()
                        .and_then(|id| st.games.get(id).cloned())
                } else {
                    st.games.get(gid).cloned()
                }
            };
            if found.is_none() {
                for lob in search_lan_lobbies(GAME_NS) {
                    if let Some(g) = GameInstanceRec::from_lan_lobby(&lob)
                        && (gid.is_empty() || g.game_instance_id == gid)
                    {
                        if let Some(lan) = crate::net::lan_if_started() {
                            let _ = lan.join(&lob);
                        }
                        found = Some(g);
                        break;
                    }
                }
            }
            let Some(mut game) = found else {
                return (
                    404,
                    rpc_error(
                        request_id,
                        "ERROR_GAME_INSTANCE_NOT_FOUND",
                        "game instance not found",
                    ),
                );
            };
            if game.players.len() < MAX_PARTY_PLAYERS
                && !game.players.iter().any(|p| p == &local_player_id)
            {
                game.players.push(local_player_id);
                game.version += 1;
            }
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                st.insert_game(game.clone());
            }
            broadcast_game_ready(&game);
            let body = Json::obj(vec![
                ("gameInstance", game.to_json()),
                ("hostConnectionDetails", game.host_connection_details_json()),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "GameInstanceRpc.SyncV1Request" | "GameInstanceRpc.GetGameInstanceCacheV1Request" => {
            let game_opt = {
                let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                st.current_game_id
                    .as_deref()
                    .and_then(|id| st.games.get(id).cloned())
            };
            let body = match game_opt {
                Some(g) => Json::obj(vec![
                    ("gameInstance", g.to_json()),
                    ("hostConnectionDetails", g.host_connection_details_json()),
                ]),
                None => Json::obj(vec![]),
            };
            (200, rpc_response(request_id, &resp_type, body))
        }
        "GameInstanceRpc.UpdateGameInstanceV1Request" => {
            let result = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let st = &mut *st;
                match st
                    .current_game_id
                    .as_deref()
                    .and_then(|gid| st.games.get_mut(gid))
                {
                    Some(g) if g.host_player_id != local_player_id => Err(()),
                    Some(g) => {
                        if !payload.get("ext").is_null() {
                            g.ext = clamp_str(&payload.get("ext").to_string(), MAX_EXT_LEN);
                        }
                        g.version += 1;
                        Ok(Some(g.clone()))
                    }
                    None => Ok(None),
                }
            };
            match result {
                Err(()) => {
                    return (
                        403,
                        rpc_error(
                            request_id,
                            "ERROR_NOT_HOST",
                            "only the host can update the game instance",
                        ),
                    );
                }
                Ok(Some(mut g)) => {
                    sync_game_to_lan(&mut g);
                    ws::broadcast_notification(
                        "GameInstanceRpc.GameInstanceUpdateV1Notification",
                        Json::obj(vec![("gameInstance", g.to_json())]),
                    );
                    return (
                        200,
                        rpc_response(
                            request_id,
                            &resp_type,
                            Json::obj(vec![("gameInstance", g.to_json())]),
                        ),
                    );
                }
                Ok(None) => {}
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "GameInstanceRpc.LeaveV1Request"
        | "GameInstanceRpc.DeclineReconnectV1Request"
        | "GameInstanceRpc.EndGameV1Request" => {
            let is_end_game = rpc_type == "GameInstanceRpc.EndGameV1Request";
            let result = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let target = payload
                    .get_str("gameInstanceId")
                    .map(String::from)
                    .or_else(|| st.current_game_id.clone());
                if let Some(ref gid) = target
                    && let Some(g) = st.games.get(gid)
                {
                    let is_host = g.host_player_id == local_player_id;
                    let is_self_member = g.players.iter().any(|p| p == &local_player_id);
                    if is_end_game && !is_host {
                        Err("only the host can end the game instance")
                    } else if !is_end_game && !is_host && !is_self_member {
                        Err("caller is not a member of the game instance")
                    } else {
                        if st.current_game_id.as_deref() == Some(gid.as_str()) {
                            st.current_game_id = None;
                        }
                        st.game_order.retain(|k| k != gid);
                        Ok(st.games.remove(gid))
                    }
                } else {
                    if st.current_game_id == target {
                        st.current_game_id = None;
                    }
                    Ok(None)
                }
            };
            let left = match result {
                Ok(g) => g,
                Err(msg) => {
                    return (403, rpc_error(request_id, "ERROR_NOT_AUTHORIZED", msg));
                }
            };
            if let Some(g) = left
                && let Some(lan_id) = g.lan_id.as_deref()
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.leave(lan_id);
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "GameInstanceRpc.LinkV1Request"
        | "GameInstanceRpc.UnlinkV1Request"
        | "GameInstanceRpc.ConnectPlayersV1Request"
        | "GameInstanceRpc.ConnectMorePlayersV1Request"
        | "GameInstanceRpc.GameKeepAliveV1Request" => handle_game_instance_routing(
            request_id,
            rpc_type,
            &resp_type,
            &local_player_id,
            payload,
        ),
        "GameInstanceRpc.VerifyPlayerPartnerV1Request" => {
            let pid = payload.get_str("playerId").unwrap_or(&local_player_id);
            let body = Json::obj(vec![
                ("playerId", Json::str(pid)),
                ("verified", Json::Bool(true)),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        _ => (200, rpc_response(request_id, &resp_type, Json::obj(vec![]))),
    }
}

fn handle_game_instance_routing(
    request_id: u64,
    rpc_type: &str,
    resp_type: &str,
    local_player_id: &str,
    payload: &Json,
) -> (u16, String) {
    let gid = payload.get_str("gameInstanceId").unwrap_or("").trim();
    if !gid.is_empty() {
        let mut host_changed = false;
        let is_keep_alive = rpc_type == "GameInstanceRpc.GameKeepAliveV1Request";
        let req_port = payload.get_u16("port");
        let req_host = payload
            .get_str("hostname")
            .or_else(|| payload.get_str("hostName"))
            .filter(|h| !h.trim().is_empty());
        let mutates_host_fields = req_port.is_some() || req_host.is_some();
        let result = {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
            match st.games.get_mut(gid) {
                Some(g)
                    if (!is_keep_alive || mutates_host_fields)
                        && g.host_player_id != local_player_id =>
                {
                    Err(())
                }
                Some(g) => {
                    if rpc_type == "GameInstanceRpc.LinkV1Request" {
                        g.linked = true;
                    } else if rpc_type == "GameInstanceRpc.UnlinkV1Request" {
                        g.linked = false;
                    }
                    if let Some(port) = req_port {
                        g.host_port = port;
                        host_changed = true;
                    }
                    if let Some(host_ip) = req_host {
                        g.host_ip = clamp_str(host_ip, 128);
                        host_changed = true;
                    }
                    Ok(Some(g.clone()))
                }
                None => Ok(None),
            }
        };
        match result {
            Err(()) => {
                return (
                    403,
                    rpc_error(
                        request_id,
                        "ERROR_NOT_HOST",
                        "only the host can modify game instance routing",
                    ),
                );
            }
            Ok(Some(mut snap)) => {
                if host_changed {
                    sync_game_to_lan(&mut snap);
                }
                if rpc_type == "GameInstanceRpc.ConnectPlayersV1Request"
                    || rpc_type == "GameInstanceRpc.ConnectMorePlayersV1Request"
                {
                    broadcast_game_ready(&snap);
                }
            }
            Ok(None) => {}
        }
    }
    (200, rpc_response(request_id, resp_type, Json::obj(vec![])))
}
