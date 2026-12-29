use peerparty_core::Query;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::attr_str;
use crate::util::encoding::uuid;
use crate::util::json::Json;

use super::super::config::{account_id_of, local_identity};
use super::super::{MATCH_NS, ws};
use super::ops::{
    broadcast_match_launch, find_remote_lobby, launch_lobby_match, resolve_host_ip, state,
};
use super::types::{
    HydraLobby, LobbyMember, MAX_BOTS, MAX_LOBBY_MEMBERS, SEARCH_TIMEOUT, insert_lobby_bounded,
    mark_match_notified,
};

pub(super) fn apply_lobby_mutation(
    l: &mut HydraLobby,
    verb: &str,
    my_id: &str,
    body: &Json,
) -> Result<(), &'static str> {
    match verb {
        "lock_lobby_loadout" => {
            if let Some(m) = l.members.iter_mut().find(|m| m.account_id == my_id) {
                m.loadout_locked = true;
                if let Some(c) = body
                    .get_str("CharacterSlug")
                    .or_else(|| body.get_str("character"))
                {
                    m.character_slug = c.to_string();
                }
                if let Some(s) = body.get_str("SkinSlug").or_else(|| body.get_str("skin")) {
                    m.skin_slug = s.to_string();
                }
            }
        }
        "set_ready_for_lobby" => {
            let ready = body
                .get_bool("Ready")
                .or_else(|| body.get_bool("ready"))
                .unwrap_or(true);
            if let Some(m) = l.members.iter_mut().find(|m| m.account_id == my_id) {
                m.ready = ready;
            }
        }
        "update_team_style_for_custom_game" => {
            if let Some(style) = body
                .get_str("TeamStyle")
                .or_else(|| body.get_str("team_style"))
            {
                l.team_style = style.to_string();
            }
        }
        "update_int_setting_for_custom_game" => {
            let key = body
                .get_str("Key")
                .or_else(|| body.get_str("key"))
                .unwrap_or("");
            let val = body
                .get_i32("Value")
                .or_else(|| body.get_i32("value"))
                .unwrap_or(0);
            if key.eq_ignore_ascii_case("ringouts") {
                l.ringouts = val.clamp(1, 99);
            } else if key.eq_ignore_ascii_case("match_time") || key.eq_ignore_ascii_case("time") {
                l.match_time_secs = val.clamp(60, 3600);
            }
        }
        "set_game_mode_for_custom_game" => {
            if let Some(mode) = body
                .get_str("GameMode")
                .or_else(|| body.get_str("game_mode"))
            {
                l.game_mode = mode.to_string();
            }
        }
        "set_enabled_maps_for_custom_game" => {
            l.enabled_maps = body
                .get("Maps")
                .as_arr()
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .take(64)
                .collect();
        }
        "set_player_handicap_for_custom_game" => {
            let target = body.get_str("AccountId").unwrap_or(my_id);
            let h = body.get_i32("Handicap").unwrap_or(0).clamp(0, 999);
            if let Some(m) = l.members.iter_mut().find(|m| m.account_id == target) {
                m.handicap = h;
            }
        }
        "switch_custom_game_lobby_team" => {
            let target = body.get_str("AccountId").unwrap_or(my_id);
            let team = body.get_i32("TeamIndex").unwrap_or(0).clamp(0, 3);
            if let Some(m) = l.members.iter_mut().find(|m| m.account_id == target) {
                m.team_index = team;
            }
        }
        "add_custom_game_bot" => {
            let bot_count = l.members.iter().filter(|m| m.is_bot).count();
            if bot_count < MAX_BOTS && l.members.len() < MAX_LOBBY_MEMBERS {
                let team = body.get_i32("TeamIndex").unwrap_or(1).clamp(0, 3);
                l.members.push(LobbyMember {
                    account_id: format!("bot-{}", bot_count + 1),
                    team_index: team,
                    ready: true,
                    loadout_locked: true,
                    handicap: 0,
                    character_slug: body
                        .get_str("CharacterSlug")
                        .unwrap_or("default")
                        .to_string(),
                    skin_slug: String::new(),
                    is_bot: true,
                });
            }
        }
        "update_custom_game_bot_fighter" => {
            let target = body
                .get_str("BotId")
                .or_else(|| body.get_str("AccountId"))
                .unwrap_or("");
            if let Some(m) = l
                .members
                .iter_mut()
                .find(|m| m.is_bot && m.account_id == target)
            {
                if let Some(c) = body.get_str("CharacterSlug") {
                    m.character_slug = c.to_string();
                }
                if let Some(s) = body.get_str("SkinSlug") {
                    m.skin_slug = s.to_string();
                }
            }
        }
        "reset_custom_lobby_to_defaults" => {
            l.team_style = "1v1".to_string();
            l.game_mode = "1v1".to_string();
            l.ringouts = 3;
            l.match_time_secs = 420;
            l.enabled_maps.clear();
            l.world_buffs.clear();
            l.members.retain(|m| !m.is_bot);
        }
        "promote_to_lobby_leader" => {
            if l.leader_id != my_id {
                return Err("only lobby leader may promote");
            }
            if let Some(target) = body.get_str("AccountId")
                && l.members.iter().any(|m| m.account_id == target)
            {
                l.leader_id = target.to_string();
            }
        }
        "kick_from_lobby" => {
            if l.leader_id != my_id {
                return Err("only lobby leader may kick");
            }
            if let Some(target) = body.get_str("AccountId")
                && target != l.leader_id
            {
                l.members.retain(|m| m.account_id != target);
            }
        }
        "set_world_buffs_for_custom_game" => {
            l.world_buffs = body
                .get("Buffs")
                .as_arr()
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .take(32)
                .collect();
        }
        _ => {}
    }
    Ok(())
}

/// Handles `/matches/*` REST endpoints (matchmaking requests, cancel, lobby code lookup).
pub fn handle_matches(method: &str, path: &str, _body: &Json) -> (u16, Json) {
    let clean = path.split('?').next().unwrap_or(path);
    let (_, my_id, _, _) = local_identity();

    if clean.starts_with("/matches/matchmaking/request/") && clean.ends_with("/cancel") {
        lock_ordered(state(), LockLevel::SdkState, "hydra.lobby").active_ticket_id = None;
        return (200, Json::obj(vec![("state", Json::str("cancelled"))]));
    }

    if let Some(rest) = clean.strip_prefix("/matches/matchmaking/")
        && let Some(criteria) = rest.strip_suffix("/request")
    {
        let ticket_id = uuid().replace('-', "");
        {
            lock_ordered(state(), LockLevel::SdkState, "hydra.lobby").active_ticket_id =
                Some(ticket_id.clone());
        }
        // Join an existing LAN match for the same criteria if one is advertised, else host.
        if let Some(lan) = crate::net::lan() {
            let found = ws::search_lobbies(lan, Query::new(MATCH_NS), SEARCH_TIMEOUT);
            for l in found {
                if l.owner != lan.me()
                    && attr_str(&l, "hydra_mode") == Some(criteria)
                    && let Some(mid) = attr_str(&l, "hydra_match_id")
                    && let Some(mkey) = attr_str(&l, "hydra_match_key")
                    && let Some(port) =
                        attr_str(&l, "hydra_server_port").and_then(|s| s.parse().ok())
                {
                    let host = attr_str(&l, "hydra_server_host")
                        .map(str::to_string)
                        .unwrap_or_else(|| resolve_host_ip(Some(l.owner)));
                    let owner = attr_str(&l, "hydra_leader")
                        .map(str::to_string)
                        .unwrap_or_else(|| account_id_of(l.owner));
                    let _ = lan.join(&l);
                    {
                        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                        mark_match_notified(&mut st, mid);
                    }
                    broadcast_match_launch(mid, mkey, &host, port, criteria, &owner);
                    return (
                        200,
                        Json::obj(vec![
                            ("id", Json::str(&ticket_id)),
                            ("state", Json::str("matched")),
                            ("match_id", Json::str(mid)),
                        ]),
                    );
                }
            }
        }
        let mut rec = HydraLobby::new_local(my_id, true);
        rec.game_mode = criteria.to_string();
        launch_lobby_match(&mut rec, criteria);
        let mid = rec.match_id.clone().unwrap_or_else(|| rec.lobby_id.clone());
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
        insert_lobby_bounded(&mut st, rec);
        return (
            200,
            Json::obj(vec![
                ("id", Json::str(&ticket_id)),
                ("state", Json::str("matched")),
                ("match_id", Json::str(&mid)),
            ]),
        );
    }

    if let Some(code_or_id) = clean.strip_prefix("/matches/") {
        if method == "PUT" {
            return (
                200,
                Json::obj(vec![
                    ("id", Json::str(code_or_id)),
                    ("ok", Json::Bool(true)),
                ]),
            );
        }
        let local = {
            let st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
            st.lobbies
                .values()
                .find(|l| l.lobby_id == code_or_id || l.code.eq_ignore_ascii_case(code_or_id))
                .map(HydraLobby::to_document)
        };
        if let Some(doc) = local {
            return (200, doc);
        }
        if let Some((_, hl)) = find_remote_lobby(code_or_id) {
            return (200, hl.to_document());
        }
    }

    (200, Json::obj(vec![]))
}
