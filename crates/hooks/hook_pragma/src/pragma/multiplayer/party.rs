use std::collections::BTreeMap;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{random_text, uuid};
use crate::util::json::Json;

use super::super::auth::{
    local_identity, response_type_for, rpc_error, rpc_response, social_id_of,
};
use super::game_instance::create_or_join_match_game_instance;
use super::{
    INVITE_CODE_ALPHABET, INVITE_CODE_LEN, INVITE_SOCK, InviteRec, MAX_EXT_LEN, MAX_INVITES,
    MAX_PARTY_PLAYERS, MAX_ZONES, PARTY_NS, PartyPlayerRec, PartyRec, broadcast_game_ready,
    broadcast_party_update, clamp_str, join_party_by_id, publish_party_to_lan, search_lan_lobbies,
    state, sync_party_to_lan, ws,
};

fn party_create(
    request_id: u64,
    resp_type: &str,
    payload: &Json,
    local_player_id: String,
    local_social_id: String,
    local_name: String,
    local_disc: String,
) -> (u16, String) {
    let ext = if payload.get("createRequestExt").is_null() {
        "{}".to_string()
    } else {
        clamp_str(&payload.get("createRequestExt").to_string(), MAX_EXT_LEN)
    };
    let player_ext = if payload.get("playerJoinRequestExt").is_null() {
        "{}".to_string()
    } else {
        clamp_str(
            &payload.get("playerJoinRequestExt").to_string(),
            MAX_EXT_LEN,
        )
    };
    let mut party = PartyRec {
        party_id: uuid(),
        lan_id: None,
        invite_code: random_text(INVITE_CODE_LEN, INVITE_CODE_ALPHABET),
        version: 1,
        ext,
        preferred_zones: vec!["local-lan".to_string()],
        in_matchmaking: false,
        players: vec![PartyPlayerRec {
            player_id: local_player_id,
            social_id: local_social_id,
            display_name: local_name,
            discriminator: local_disc,
            is_leader: true,
            is_ready: false,
            team_number: 0,
            ext: player_ext,
            zone_pings: BTreeMap::new(),
        }],
    };
    publish_party_to_lan(&mut party);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        st.insert_party(party.clone());
    }
    broadcast_party_update(&party);
    let body = Json::obj(vec![("party", party.to_json())]);
    (200, rpc_response(request_id, resp_type, body))
}

fn party_join_with_code(
    request_id: u64,
    resp_type: &str,
    payload: &Json,
    local_player_id: String,
    local_social_id: String,
    local_name: String,
    local_disc: String,
) -> (u16, String) {
    let code = payload.get_str("inviteCode").unwrap_or("").trim();
    if code.is_empty() {
        return (
            400,
            rpc_error(
                request_id,
                "ERROR_INVALID_INVITE_CODE",
                "missing inviteCode",
            ),
        );
    }
    let mut found = {
        let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        st.parties.values().find(|p| p.invite_code == code).cloned()
    };
    if found.is_none() {
        for lob in search_lan_lobbies(PARTY_NS) {
            if let Some(p) = PartyRec::from_lan_lobby(&lob)
                && p.invite_code == code
            {
                if let Some(lan) = crate::net::lan_if_started() {
                    let _ = lan.join(&lob);
                }
                found = Some(p);
                break;
            }
        }
    }
    let Some(mut party) = found else {
        return (
            404,
            rpc_error(
                request_id,
                "ERROR_PARTY_NOT_FOUND",
                "party invite code not found",
            ),
        );
    };
    if party.players.len() < MAX_PARTY_PLAYERS
        && !party.players.iter().any(|p| p.player_id == local_player_id)
    {
        party.players.push(PartyPlayerRec {
            player_id: local_player_id,
            social_id: local_social_id,
            display_name: local_name,
            discriminator: local_disc,
            is_leader: false,
            is_ready: false,
            team_number: 0,
            ext: "{}".to_string(),
            zone_pings: BTreeMap::new(),
        });
        party.version += 1;
    }
    publish_party_to_lan(&mut party);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        st.insert_party(party.clone());
    }
    broadcast_party_update(&party);
    (
        200,
        rpc_response(
            request_id,
            resp_type,
            Json::obj(vec![("party", party.to_json())]),
        ),
    )
}

fn party_send_invite(
    request_id: u64,
    resp_type: &str,
    payload: &Json,
    local_player_id: &str,
) -> (u16, String) {
    let invitee_id = clamp_str(
        payload
            .get_str("inviteeId")
            .or_else(|| payload.get_str("playerId"))
            .unwrap_or(""),
        64,
    );
    let party = {
        let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        st.current_party_id
            .as_deref()
            .and_then(|id| st.parties.get(id).cloned())
    };
    let Some(party) = party else {
        return (
            404,
            rpc_error(
                request_id,
                "ERROR_PARTY_NOT_FOUND",
                "not currently in a party",
            ),
        );
    };
    let invite = InviteRec {
        invite_id: uuid(),
        party_id: party.party_id.clone(),
        invite_code: party.invite_code.clone(),
        inviter_id: local_player_id.to_string(),
        invitee_id: invitee_id.clone(),
    };
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        if st.invites.len() < MAX_INVITES {
            st.invites.insert(invite.invite_id.clone(), invite.clone());
        }
    }
    if let Some(target_peer) = crate::util::encoding::peer_from_hex(&invitee_id)
        && let Some(lan) = crate::net::lan_if_started()
    {
        if target_peer == lan.me() {
            ws::broadcast_notification(
                "PartyRpc.InviteReceivedV1Notification",
                Json::obj(vec![("partyInvite", invite.to_json())]),
            );
        } else {
            let wire = invite.to_json().to_string();
            let _ = lan.send(
                target_peer,
                INVITE_SOCK,
                0,
                wire.as_bytes(),
                peerparty_core::SendOpts::RELIABLE,
            );
        }
    }
    let body = Json::obj(vec![("inviteId", Json::str(invite.invite_id))]);
    (200, rpc_response(request_id, resp_type, body))
}

fn mutate_current_party_if(f: impl FnOnce(&mut PartyRec) -> bool) -> Option<PartyRec> {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
    let inner = &mut *st;
    let pid = inner.current_party_id.as_deref()?;
    let party = inner.parties.get_mut(pid)?;
    if !f(party) {
        return None;
    }
    let mut party = party.clone();
    drop(st);
    sync_party_to_lan(&mut party);
    broadcast_party_update(&party);
    Some(party)
}

fn mutate_current_party(f: impl FnOnce(&mut PartyRec)) -> Option<PartyRec> {
    mutate_current_party_if(|party| {
        f(party);
        true
    })
}

fn party_update(
    request_id: u64,
    rpc_type: &str,
    resp_type: &str,
    payload: &Json,
    local_player_id: &str,
) -> (u16, String) {
    match rpc_type {
        "PartyRpc.UpdatePartyV1Request" => {
            let updated = mutate_current_party(|party| {
                let ext_val = payload.get("requestExt");
                if !ext_val.is_null() {
                    party.ext = clamp_str(&ext_val.to_string(), MAX_EXT_LEN);
                }
                party.version += 1;
            });
            let body = match updated {
                Some(p) => Json::obj(vec![("party", p.to_json())]),
                None => Json::obj(vec![]),
            };
            (200, rpc_response(request_id, resp_type, body))
        }
        "PartyRpc.UpdatePartyPlayerV1Request" => {
            let updated = mutate_current_party(|party| {
                if let Some(pl) = party
                    .players
                    .iter_mut()
                    .find(|p| p.player_id == local_player_id)
                {
                    let ext_val = payload.get("requestExt");
                    if !ext_val.is_null() {
                        pl.ext = clamp_str(&ext_val.to_string(), MAX_EXT_LEN);
                    }
                    if let Some(team) = payload.get_i32("teamNumber") {
                        pl.team_number = team;
                    }
                }
                party.version += 1;
            });
            let body = match updated {
                Some(p) => Json::obj(vec![("party", p.to_json())]),
                None => Json::obj(vec![]),
            };
            (200, rpc_response(request_id, resp_type, body))
        }
        "PartyRpc.SetReadyStateV1Request" => {
            let ready = payload.get_bool("ready").unwrap_or(true);
            mutate_current_party(|party| {
                if let Some(pl) = party
                    .players
                    .iter_mut()
                    .find(|p| p.player_id == local_player_id)
                {
                    pl.is_ready = ready;
                }
                party.version += 1;
            });
            (200, rpc_response(request_id, resp_type, Json::obj(vec![])))
        }
        "PartyRpc.SetPreferredGameServerZonesV1Request" => {
            let zones: Vec<String> = payload
                .get("gameServerZones")
                .as_arr()
                .iter()
                .filter_map(|v| v.as_str().map(|s| clamp_str(s, 64)))
                .filter(|s| !s.is_empty())
                .take(MAX_ZONES)
                .collect();
            mutate_current_party(|party| {
                if !zones.is_empty() {
                    party.preferred_zones = zones;
                }
                party.version += 1;
            });
            (200, rpc_response(request_id, resp_type, Json::obj(vec![])))
        }
        "PartyRpc.SetGameServerZoneToPingV1Request" => {
            mutate_current_party(|party| {
                if let Some(pl) = party
                    .players
                    .iter_mut()
                    .find(|p| p.player_id == local_player_id)
                {
                    pl.zone_pings.clear();
                    for (z, v) in payload.get("zoneToPing").as_obj() {
                        if pl.zone_pings.len() < MAX_ZONES {
                            pl.zone_pings
                                .insert(clamp_str(z, 64), v.as_i64().unwrap_or(1) as i32);
                        }
                    }
                }
                party.version += 1;
            });
            (200, rpc_response(request_id, resp_type, Json::obj(vec![])))
        }
        "PartyRpc.AssignLeaderV1Request" => {
            let new_leader = payload.get_str("playerId").unwrap_or("").trim();
            let mut authorized = true;
            mutate_current_party_if(|party| {
                let caller_is_leader = party
                    .players
                    .iter()
                    .any(|p| p.player_id == local_player_id && p.is_leader);
                if !caller_is_leader {
                    authorized = false;
                    return false;
                }
                if party.players.iter().any(|p| p.player_id == new_leader) {
                    for pl in &mut party.players {
                        pl.is_leader = pl.player_id == new_leader;
                    }
                    party.version += 1;
                    true
                } else {
                    false
                }
            });
            if !authorized {
                return (
                    403,
                    rpc_error(
                        request_id,
                        "ERROR_UNAUTHORIZED",
                        "only party leader may assign leader",
                    ),
                );
            }
            (200, rpc_response(request_id, resp_type, Json::obj(vec![])))
        }
        _ => (200, rpc_response(request_id, resp_type, Json::obj(vec![]))),
    }
}

fn party_leave_or_kick(
    request_id: u64,
    resp_type: &str,
    target: &str,
    removed_self: bool,
    reason: &str,
) -> (u16, String) {
    let updated = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        let cur = if removed_self {
            st.current_party_id.take()
        } else {
            st.current_party_id.clone()
        };
        cur.and_then(|pid| {
            let mut party = st.parties.remove(&pid)?;
            st.party_order.retain(|k| k != &pid);
            party.players.retain(|p| p.player_id != target);
            if !party.players.is_empty() {
                if !party.players.iter().any(|p| p.is_leader)
                    && let Some(first) = party.players.first_mut()
                {
                    first.is_leader = true;
                }
                party.version += 1;
                st.party_order.push_back(pid.clone());
                st.parties.insert(pid, party.clone());
            }
            Some(party)
        })
    };
    if let Some(mut party) = updated {
        if removed_self {
            if let Some(lan_id) = party.lan_id.as_deref()
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.leave(lan_id);
            }
            ws::broadcast_notification(
                "PartyRpc.RemovedV1Notification",
                Json::obj(vec![
                    ("partyId", Json::str(party.party_id)),
                    ("removalReason", Json::str(reason)),
                ]),
            );
        } else {
            if let Some(lan_id) = party.lan_id.as_deref()
                && let Some(target_peer) = crate::util::encoding::peer_from_hex(target)
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.kick(lan_id, target_peer);
            }
            sync_party_to_lan(&mut party);
            broadcast_party_update(&party);
        }
    }
    (200, rpc_response(request_id, resp_type, Json::obj(vec![])))
}

pub(super) fn handle_party_rpc(request_id: u64, rpc_type: &str, payload: &Json) -> (u16, String) {
    let (local_peer, local_social_id, local_name, local_disc) = local_identity();
    let local_player_id = social_id_of(local_peer);
    let resp_type = response_type_for(rpc_type);

    match rpc_type {
        "PartyRpc.CreateV1Request" => party_create(
            request_id,
            &resp_type,
            payload,
            local_player_id,
            local_social_id,
            local_name,
            local_disc,
        ),
        "PartyRpc.SyncV1Request" | "PartyRpc.InitializeV1Request" => {
            let party_opt = {
                let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                st.current_party_id
                    .as_deref()
                    .and_then(|id| st.parties.get(id).cloned())
            };
            let body = match party_opt {
                Some(p) => Json::obj(vec![("party", p.to_json())]),
                None => Json::obj(vec![]),
            };
            (200, rpc_response(request_id, &resp_type, body))
        }
        "PartyRpc.JoinWithInviteCodeV1Request" => party_join_with_code(
            request_id,
            &resp_type,
            payload,
            local_player_id,
            local_social_id,
            local_name,
            local_disc,
        ),
        "PartyRpc.JoinWithPartyIdV1Request" => {
            let pid = payload.get_str("partyId").unwrap_or("").trim();
            if pid.is_empty() {
                return (
                    400,
                    rpc_error(request_id, "ERROR_INVALID_PARTY_ID", "missing partyId"),
                );
            }
            let Some(party) = join_party_by_id(
                pid,
                local_player_id,
                local_social_id,
                local_name,
                local_disc,
            ) else {
                return (
                    404,
                    rpc_error(request_id, "ERROR_PARTY_NOT_FOUND", "party not found"),
                );
            };
            (
                200,
                rpc_response(
                    request_id,
                    &resp_type,
                    Json::obj(vec![("party", party.to_json())]),
                ),
            )
        }
        "PartyRpc.SendInviteV1Request" => {
            party_send_invite(request_id, &resp_type, payload, &local_player_id)
        }
        "PartyRpc.RespondToInviteV1Request" => {
            let invite_id = payload.get_str("inviteId").unwrap_or("").trim();
            let accept = payload.get_bool("accept").unwrap_or(true);
            let invite = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer")
                .invites
                .remove(invite_id);
            if accept && let Some(inv) = invite {
                let Some(party) = join_party_by_id(
                    &inv.party_id,
                    local_player_id,
                    local_social_id,
                    local_name,
                    local_disc,
                ) else {
                    return (
                        404,
                        rpc_error(request_id, "ERROR_PARTY_NOT_FOUND", "party not found"),
                    );
                };
                return (
                    200,
                    rpc_response(
                        request_id,
                        &resp_type,
                        Json::obj(vec![("party", party.to_json())]),
                    ),
                );
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.RevokeInviteV1Request" => {
            let invite_id = payload.get_str("inviteId").unwrap_or("").trim();
            lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer")
                .invites
                .remove(invite_id);
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.UpdatePartyV1Request"
        | "PartyRpc.UpdatePartyPlayerV1Request"
        | "PartyRpc.SetReadyStateV1Request"
        | "PartyRpc.SetPreferredGameServerZonesV1Request"
        | "PartyRpc.SetGameServerZoneToPingV1Request"
        | "PartyRpc.AssignLeaderV1Request" => {
            party_update(request_id, rpc_type, &resp_type, payload, &local_player_id)
        }
        "PartyRpc.LeaveV1Request" => {
            party_leave_or_kick(request_id, &resp_type, &local_player_id, true, "LEFT")
        }
        "PartyRpc.KickV1Request" => {
            let target = payload.get_str("playerId").unwrap_or("").trim();
            if target != local_player_id {
                let authorized = {
                    let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                    st.current_party_id
                        .as_deref()
                        .and_then(|pid| st.parties.get(pid))
                        .is_some_and(|p| {
                            p.players
                                .iter()
                                .any(|pl| pl.player_id == local_player_id && pl.is_leader)
                        })
                };
                if !authorized {
                    return (
                        403,
                        rpc_error(
                            request_id,
                            "ERROR_UNAUTHORIZED",
                            "only party leader may kick",
                        ),
                    );
                }
            }
            party_leave_or_kick(
                request_id,
                &resp_type,
                target,
                target == local_player_id,
                "KICKED",
            )
        }
        "PartyRpc.EnterMatchmakingV1Request" => {
            let ext = payload.get("ext").to_string();
            let mm_id = uuid();
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                st.matchmaking_id = Some(mm_id.clone());
            }
            mutate_current_party(|party| {
                party.in_matchmaking = true;
                party.version += 1;
            });
            let game = create_or_join_match_game_instance(local_peer, &local_player_id, None, &ext);
            broadcast_game_ready(&game);
            let body = Json::obj(vec![
                ("matchmakingId", Json::str(mm_id)),
                ("gameInstanceId", Json::str(game.game_instance_id)),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "PartyRpc.LeaveMatchmakingV1Request" => {
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                st.matchmaking_id = None;
            }
            mutate_current_party(|party| {
                party.in_matchmaking = false;
                party.version += 1;
            });
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        _ => (200, rpc_response(request_id, &resp_type, Json::obj(vec![]))),
    }
}
