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
    if st.games.len() >= MAX_GAMES
        && let Some(old_key) = st.games.keys().next().cloned()
    {
        st.games.remove(&old_key);
    }
    st.current_game_id = Some(game.game_instance_id.clone());
    st.games.insert(game.game_instance_id.clone(), game.clone());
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
            if !game.players.iter().any(|p| p == local_player_id) {
                game.players.push(local_player_id.to_string());
            }
            if let Some(lan) = crate::net::lan_if_started() {
                let _ = lan.join(&lob);
            }
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
            if st.games.len() >= MAX_GAMES
                && !st.games.contains_key(&game.game_instance_id)
                && let Some(old_key) = st.games.keys().next().cloned()
            {
                st.games.remove(&old_key);
            }
            st.games.insert(game.game_instance_id.clone(), game.clone());
            st.current_game_id = Some(game.game_instance_id.clone());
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
            if !game.players.iter().any(|p| p == &local_player_id) {
                game.players.push(local_player_id);
                game.version += 1;
            }
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                if st.games.len() >= MAX_GAMES
                    && !st.games.contains_key(&game.game_instance_id)
                    && let Some(old_key) = st.games.keys().next().cloned()
                {
                    st.games.remove(&old_key);
                }
                st.current_game_id = Some(game.game_instance_id.clone());
                st.games.insert(game.game_instance_id.clone(), game.clone());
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
            let updated = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let cur = st.current_game_id.clone();
                cur.as_deref().and_then(|gid| {
                    let g = st.games.get_mut(gid)?;
                    if !payload.get("ext").is_null() {
                        g.ext = clamp_str(&payload.get("ext").to_string(), MAX_EXT_LEN);
                    }
                    g.version += 1;
                    Some(g.clone())
                })
            };
            if let Some(mut g) = updated {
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
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "GameInstanceRpc.LeaveV1Request"
        | "GameInstanceRpc.DeclineReconnectV1Request"
        | "GameInstanceRpc.EndGameV1Request" => {
            let left = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let target = payload
                    .get_str("gameInstanceId")
                    .map(String::from)
                    .or_else(|| st.current_game_id.take());
                if st.current_game_id == target {
                    st.current_game_id = None;
                }
                target.and_then(|gid| st.games.remove(&gid))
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
        | "GameInstanceRpc.GameKeepAliveV1Request" => {
            let gid = payload.get_str("gameInstanceId").unwrap_or("").trim();
            if !gid.is_empty() {
                let mut host_changed = false;
                let snapshot = {
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                    st.games.get_mut(gid).map(|g| {
                        if rpc_type == "GameInstanceRpc.LinkV1Request" {
                            g.linked = true;
                        } else if rpc_type == "GameInstanceRpc.UnlinkV1Request" {
                            g.linked = false;
                        }
                        if let Some(port) = payload.get_u16("port") {
                            g.host_port = port;
                            host_changed = true;
                        }
                        if let Some(host_ip) = payload
                            .get_str("hostname")
                            .or_else(|| payload.get_str("hostName"))
                            && !host_ip.trim().is_empty()
                        {
                            g.host_ip = clamp_str(host_ip, 128);
                            host_changed = true;
                        }
                        g.clone()
                    })
                };
                if let Some(mut snap) = snapshot {
                    if host_changed {
                        sync_game_to_lan(&mut snap);
                    }
                    if rpc_type == "GameInstanceRpc.ConnectPlayersV1Request"
                        || rpc_type == "GameInstanceRpc.ConnectMorePlayersV1Request"
                    {
                        broadcast_game_ready(&snap);
                    }
                }
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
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
