//! WB Games Hydra party lobbies, custom game lobbies, matchmaking queues,
//! `/ssc/invoke/*` dispatch, match launch notifications, and PeerParty LAN
//! lobby replication (`hydra.party`, `hydra.match`, `hydra:invite`).

use std::time::{Duration, Instant};

use peerparty_core::{Lobby, PeerId};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::attr_str;
use crate::util::encoding::random_text;
use crate::util::json::Json;

use super::config::{account_id_of, local_identity, peer_from_account_id};
use super::{INVITE_SOCK, MATCH_NS, PARTY_NS, ws_hub};

mod mutations;
mod ops;
mod types;

use mutations::apply_lobby_mutation;
pub use mutations::handle_matches;
use ops::{
    broadcast_match_launch, find_remote_lobby, launch_lobby_match, publish_lan_lobby,
    resolve_host_ip, state,
};
use types::{
    CODE_ALPHABET, HydraLobby, LobbyMember, insert_lobby_bounded, mark_match_notified, ssc_ok,
};
#[cfg(test)]
use types::{LobbyState, MAX_BOTS, MAX_LOBBIES, MAX_LOBBY_MEMBERS};

pub(super) struct MatchInfo<'a> {
    pub(super) match_id: &'a str,
    pub(super) match_key: &'a str,
    pub(super) port: u16,
    pub(super) host: String,
    pub(super) owner_id: String,
}

pub(super) fn extract_match_info(l: &Lobby) -> Option<MatchInfo<'_>> {
    let match_id = attr_str(l, "hydra_match_id")?;
    let match_key = attr_str(l, "hydra_match_key")?;
    let port = attr_str(l, "hydra_server_port")?.parse::<u16>().ok()?;
    let host = attr_str(l, "hydra_server_host")
        .map(str::to_string)
        .unwrap_or_else(|| resolve_host_ip(Some(l.owner)));
    let owner_id = attr_str(l, "hydra_leader")
        .map(str::to_string)
        .unwrap_or_else(|| account_id_of(l.owner));
    Some(MatchInfo {
        match_id,
        match_key,
        port,
        host,
        owner_id,
    })
}

/// Called by the `Front::Hydra` pump when a LAN lobby updates (e.g. host launched a match).
pub fn on_lan_lobby_updated(l: &Lobby) {
    if l.namespace != PARTY_NS && l.namespace != MATCH_NS {
        return;
    }
    let Some(lan) = crate::net::lan() else { return };
    if !l.members.iter().any(|m| m.id == lan.me()) {
        return;
    }
    let Some(info) = extract_match_info(l) else {
        return;
    };
    let template_id = attr_str(l, "hydra_mode")
        .unwrap_or("1v1-retail")
        .to_string();

    let should_notify = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
        mark_match_notified(&mut st, info.match_id)
    };
    if should_notify {
        broadcast_match_launch(
            info.match_id,
            info.match_key,
            &info.host,
            info.port,
            &template_id,
            &info.owner_id,
        );
    }
}

/// Called by the `Front::Hydra` pump when an invite P2P packet arrives over `hydra:invite`.
pub fn on_invite_packet(from: PeerId, data: &[u8]) {
    const COOLDOWN: Duration = Duration::from_secs(2);
    const MAX_SENDERS: usize = 64;
    if from == PeerId([0u8; 16]) {
        return;
    }
    let Some(doc) = std::str::from_utf8(data).ok().and_then(Json::parse) else {
        return;
    };
    let lobby_id = doc.get_str("lobby_id").unwrap_or("");
    let code = doc.get_str("code").unwrap_or("");
    if lobby_id.is_empty() || lobby_id.len() > 64 || code.len() > 32 {
        return;
    }
    let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
    let now = Instant::now();
    let recent = |p: &Instant| now.duration_since(*p) < COOLDOWN;
    if st.invite_last.get(&from).is_some_and(recent) {
        return;
    }
    if st.invite_last.len() >= MAX_SENDERS && !st.invite_last.contains_key(&from) {
        st.invite_last.retain(|_, p| recent(p));
        if st.invite_last.len() >= MAX_SENDERS {
            return;
        }
    }
    st.invite_last.insert(from, now);
    drop(st);
    let notif = Json::obj(vec![
        ("cmd", Json::str("PartyInviteNotification")),
        (
            "payload",
            Json::obj(vec![
                ("LobbyId", Json::str(lobby_id)),
                ("Code", Json::str(code)),
                ("SenderId", Json::str(account_id_of(from))),
            ]),
        ),
    ]);
    ws_hub::push_notification(&notif);
}

/// Handles `/ssc/invoke/{verb}` endpoints.
pub fn handle_ssc(verb: &str, body: &Json) -> (u16, Json) {
    let (_, my_id, _, _) = local_identity();
    match verb {
        "create_party_lobby" | "create_custom_game_lobby" => {
            let is_custom = verb == "create_custom_game_lobby";
            let mut rec = HydraLobby::new_local(my_id, is_custom);
            if let Some(mode) = body
                .get_str("GameMode")
                .or_else(|| body.get_str("game_mode"))
            {
                rec.game_mode = mode.to_string();
            }
            let ns = if is_custom { MATCH_NS } else { PARTY_NS };
            rec.lan_lobby_id = publish_lan_lobby(&rec, ns);
            let doc = rec.to_document();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
            insert_lobby_bounded(&mut st, rec);
            ssc_ok(Json::obj(vec![("lobby", doc)]))
        }
        "join_party_lobby" | "join_custom_game_lobby" => {
            let target = body
                .get_str("LobbyId")
                .or_else(|| body.get_str("lobby_id"))
                .or_else(|| body.get_str("Code"))
                .or_else(|| body.get_str("code"))
                .unwrap_or("");
            let existing = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                let found_id = st.lobbies.iter().find_map(|(k, v)| {
                    if k == target || v.code.eq_ignore_ascii_case(target) {
                        Some(k.clone())
                    } else {
                        None
                    }
                });
                if let Some(fid) = found_id
                    && let Some(rec) = st.lobbies.get_mut(&fid)
                {
                    if !rec.members.iter().any(|m| m.account_id == my_id) {
                        let team = (rec.members.len() % 2) as i32;
                        rec.members.push(LobbyMember::new(my_id.clone(), team));
                    }
                    let doc = rec.to_document();
                    st.active_lobby_id = Some(fid);
                    Some(doc)
                } else {
                    None
                }
            };
            if let Some(doc) = existing {
                return ssc_ok(Json::obj(vec![("lobby", doc)]));
            }
            if let Some((lan_l, mut hl)) = find_remote_lobby(target) {
                if let Some(lan) = crate::net::lan() {
                    let _ = lan.join(&lan_l);
                }
                if !hl.members.iter().any(|m| m.account_id == my_id) {
                    hl.members.push(LobbyMember::new(my_id, 1));
                }
                let doc = hl.to_document();
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                insert_lobby_bounded(&mut st, hl);
                return ssc_ok(Json::obj(vec![("lobby", doc)]));
            }
            ssc_ok(Json::obj(vec![("ok", Json::Bool(true))]))
        }
        "leave_player_lobby" => {
            let lan_to_leave = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                let active = st.active_lobby_id.take();
                active
                    .and_then(|id| st.lobbies.remove(&id))
                    .and_then(|l| l.lan_lobby_id)
            };
            if let Some(lan_id) = lan_to_leave
                && let Some(lan) = crate::net::lan()
            {
                let _ = lan.leave(&lan_id);
            }
            ssc_ok(Json::obj(vec![("ok", Json::Bool(true))]))
        }
        "invite_to_player_lobby" => {
            let target_id = body
                .get_str("InviteeAccountId")
                .or_else(|| body.get_str("account_id"))
                .unwrap_or("");
            let info = {
                let st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                st.active_lobby_id
                    .as_ref()
                    .and_then(|id| st.lobbies.get(id))
                    .map(|l| (l.lobby_id.clone(), l.code.clone()))
            };
            if let Some((lid, code)) = info
                && let Some(peer) = peer_from_account_id(target_id)
                && let Some(lan) = crate::net::lan()
            {
                let payload = Json::obj(vec![
                    ("lobby_id", Json::str(&lid)),
                    ("code", Json::str(&code)),
                ]);
                let _ = lan.send(
                    peer,
                    INVITE_SOCK,
                    0,
                    payload.to_string().as_bytes(),
                    peerparty_core::SendOpts::RELIABLE,
                );
            }
            ssc_ok(Json::obj(vec![("ok", Json::Bool(true))]))
        }
        "lock_lobby_loadout"
        | "set_ready_for_lobby"
        | "update_team_style_for_custom_game"
        | "update_int_setting_for_custom_game"
        | "set_game_mode_for_custom_game"
        | "set_enabled_maps_for_custom_game"
        | "set_player_handicap_for_custom_game"
        | "switch_custom_game_lobby_team"
        | "add_custom_game_bot"
        | "update_custom_game_bot_fighter"
        | "reset_custom_lobby_to_defaults"
        | "promote_to_lobby_leader"
        | "kick_from_lobby"
        | "set_world_buffs_for_custom_game" => {
            let republish_attr = matches!(
                verb,
                "set_game_mode_for_custom_game"
                    | "update_team_style_for_custom_game"
                    | "reset_custom_lobby_to_defaults"
            );
            let (doc, to_publish, auth_err) = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                let active_id = st.active_lobby_id.clone();
                if let Some(id) = active_id
                    && let Some(l) = st.lobbies.get_mut(&id)
                {
                    match apply_lobby_mutation(l, verb, &my_id, body) {
                        Ok(()) => {
                            let snap = if republish_attr && l.lan_lobby_id.is_some() {
                                Some(l.clone())
                            } else {
                                None
                            };
                            (Some(l.to_document()), snap, None)
                        }
                        Err(msg) => (None, None, Some(msg)),
                    }
                } else {
                    (None, None, None)
                }
            };
            if let Some(msg) = auth_err {
                return (
                    403,
                    Json::obj(vec![
                        ("body", Json::obj(vec![("error", Json::str(msg))])),
                        ("metadata", Json::Null),
                        ("return_code", Json::U64(403)),
                    ]),
                );
            }
            if let Some(snap) = to_publish {
                let ns = if snap.is_custom { MATCH_NS } else { PARTY_NS };
                publish_lan_lobby(&snap, ns);
            }
            ssc_ok(Json::obj(vec![(
                "lobby",
                doc.unwrap_or_else(|| Json::obj(vec![])),
            )]))
        }
        "lobby_code" => {
            let code = {
                let st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                st.active_lobby_id
                    .as_ref()
                    .and_then(|id| st.lobbies.get(id))
                    .map(|l| l.code.clone())
                    .unwrap_or_else(|| random_text(6, CODE_ALPHABET))
            };
            ssc_ok(Json::obj(vec![("code", Json::str(&code))]))
        }
        "start_custom_match" => {
            let mut rec_opt = {
                let st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                st.active_lobby_id
                    .as_ref()
                    .and_then(|id| st.lobbies.get(id))
                    .cloned()
            };
            if let Some(ref mut rec) = rec_opt {
                let mode = rec.game_mode.clone();
                let lobby_id = rec.lobby_id.clone();
                launch_lobby_match(rec, &mode);
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                let doc = if let Some(cur) = st.lobbies.get_mut(&lobby_id) {
                    cur.match_id = rec.match_id.take();
                    cur.match_key = rec.match_key.take();
                    cur.server_host = rec.server_host.take();
                    cur.server_port = rec.server_port;
                    if rec.lan_lobby_id.is_some() {
                        cur.lan_lobby_id = rec.lan_lobby_id.take();
                    }
                    cur.to_document()
                } else {
                    rec.to_document()
                };
                return ssc_ok(Json::obj(vec![("lobby", doc)]));
            }
            let mut fresh = HydraLobby::new_local(my_id, true);
            launch_lobby_match(&mut fresh, "1v1-retail");
            let doc = fresh.to_document();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
            insert_lobby_bounded(&mut st, fresh);
            ssc_ok(Json::obj(vec![("lobby", doc)]))
        }
        "get_country_code" => ssc_ok(Json::obj(vec![("country_code", Json::str("US"))])),
        "get_item_slugs" => ssc_ok(Json::obj(vec![("slugs", Json::Arr(vec![]))])),
        "submit_end_of_match_stats" => ssc_ok(Json::obj(vec![("accepted", Json::Bool(true))])),
        _ => ssc_ok(Json::obj(vec![])),
    }
}

#[cfg(test)]
mod tests;
