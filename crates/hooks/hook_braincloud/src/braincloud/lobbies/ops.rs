//! brainCloud lobby lifecycle operation handlers.

use peerparty_core::SendOpts;

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::super::auth::{
    REASON_BAD_REQUEST, REASON_NOT_FOUND, err_response, local_cx_id, local_player_name,
    local_profile_id, now_ms, ok_response, profile_id_of, truncate_utf8,
};
use super::super::{SIGNAL_SOCK, hub as ws};
use super::{
    LobbyRecord, MAX_EXTRA_BYTES, MAX_LOBBIES, MAX_MEMBERS_PER_LOBBY, MAX_SIGNAL_BYTES,
    bounded_json, fetch_remote_lobbies, join_or_publish_lobby, lobby_to_json,
    local_member_from_data, merge_remote_lobbies, next_id, publish_lobby_to_lan, push_lobby_rtt,
    state,
};

pub(super) fn handle_find_or_create(data: &Json, game_id: &str, allow_create: bool) -> Json {
    let remote = fetch_remote_lobbies();
    let lobby_type = truncate_utf8(data.get_str("lobbyType").unwrap_or("default"), 128).to_string();
    let member = local_member_from_data(data);

    let existing = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        merge_remote_lobbies(&mut st, remote);
        let found_id = st
            .lobbies
            .values()
            .find(|l| {
                l.is_open
                    && (lobby_type.is_empty() || l.lobby_type == lobby_type)
                    && (l.members.len() < l.max_members
                        || l.members.iter().any(|m| m.profile_id == member.profile_id))
            })
            .map(|l| l.lobby_id.clone());

        if let Some(lid) = found_id
            && let Some(rec) = st.lobbies.get_mut(&lid)
        {
            let prev = rec.clone();
            if !rec
                .members
                .iter()
                .any(|m| m.profile_id == member.profile_id)
            {
                rec.members.push(member);
            }
            Some((prev, rec.clone()))
        } else {
            None
        }
    };

    if let Some((prev, rec)) = existing {
        if let Err(err) = join_or_publish_lobby(&rec) {
            lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
                .lobbies
                .insert(rec.lobby_id.clone(), prev);
            return err_response(500, REASON_BAD_REQUEST, &err.to_string());
        }
        push_lobby_rtt("MEMBER_JOIN", &rec);
        push_lobby_rtt("ROOM_ASSIGNED", &rec);
        push_lobby_rtt("ROOM_READY", &rec);
        return ok_response(Json::obj(vec![
            ("entryId", Json::str(&rec.lobby_id)),
            ("lobbyId", Json::str(&rec.lobby_id)),
            ("lobby", lobby_to_json(&rec)),
        ]));
    }

    if !allow_create {
        return err_response(404, REASON_NOT_FOUND, "no matching lobby found");
    }
    handle_create(data, game_id)
}

pub(super) fn handle_create(data: &Json, game_id: &str) -> Json {
    let lobby_type = truncate_utf8(data.get_str("lobbyType").unwrap_or("default"), 128).to_string();
    if lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
        .lobbies
        .len()
        >= MAX_LOBBIES
    {
        return err_response(400, REASON_BAD_REQUEST, "lobby limit reached");
    }

    let rating = data.get("rating").as_i64().unwrap_or(0);
    let is_open = data.get("isOpen").as_bool().unwrap_or(true);
    let is_ready = data.get("isReady").as_bool().unwrap_or(true);
    let max_members = data
        .get("maxMembers")
        .as_i64()
        .unwrap_or(8)
        .clamp(1, MAX_MEMBERS_PER_LOBBY as i64) as usize;
    let settings = bounded_json(data.get("settings"), MAX_EXTRA_BYTES);
    let member = local_member_from_data(data);
    let lobby_id = format!(
        "bc-lobby-{}-{}",
        super::super::auth::peer_hex(super::super::auth::local_peer_id()),
        next_id()
    );

    let mut rec = LobbyRecord {
        lobby_id: lobby_id.clone(),
        lan_id: None,
        lobby_type,
        app_id: if game_id.is_empty() {
            "00000".to_string()
        } else {
            game_id.to_string()
        },
        owner_cx_id: member.cx_id.clone(),
        owner_profile_id: member.profile_id.clone(),
        rating,
        max_members,
        is_open,
        state: if is_ready { "ready" } else { "setup" }.to_string(),
        settings,
        connect_host: "127.0.0.1".to_string(),
        connect_port: 7777,
        passcode: format!("bc-pass-{}", next_id()),
        members: vec![member],
        created_at: now_ms(),
    };

    let inserted = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        if st.lobbies.len() >= MAX_LOBBIES {
            false
        } else {
            st.lobbies.insert(lobby_id.clone(), rec.clone());
            true
        }
    };
    if !inserted {
        return err_response(400, REASON_BAD_REQUEST, "lobby limit reached");
    }

    match publish_lobby_to_lan(&rec) {
        Ok(Some(lan_id)) => {
            rec.lan_id = Some(lan_id.clone());
            let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
            if let Some(stored) = st.lobbies.get_mut(&lobby_id) {
                stored.lan_id = Some(lan_id);
            }
        }
        Ok(None) => {}
        Err(err) => {
            lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
                .lobbies
                .remove(&lobby_id);
            return err_response(500, REASON_BAD_REQUEST, &err.to_string());
        }
    }

    push_lobby_rtt("MEMBER_JOIN", &rec);
    push_lobby_rtt("ROOM_ASSIGNED", &rec);
    push_lobby_rtt("ROOM_READY", &rec);

    ok_response(Json::obj(vec![
        ("entryId", Json::str(&rec.lobby_id)),
        ("lobbyId", Json::str(&rec.lobby_id)),
        ("lobby", lobby_to_json(&rec)),
    ]))
}

pub(super) fn handle_join(data: &Json) -> Json {
    let remote = fetch_remote_lobbies();
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let member = local_member_from_data(data);

    let (prev, joined) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        merge_remote_lobbies(&mut st, remote);
        let Some(rec) = st.lobbies.get_mut(lobby_id) else {
            return err_response(404, REASON_NOT_FOUND, "lobby not found");
        };
        let prev = rec.clone();
        if !rec
            .members
            .iter()
            .any(|m| m.profile_id == member.profile_id)
        {
            if !rec.is_open {
                return err_response(403, REASON_BAD_REQUEST, "lobby is closed");
            }
            if rec.members.len() >= rec.max_members {
                return err_response(400, REASON_BAD_REQUEST, "lobby is full");
            }
            rec.members.push(member);
        }
        (prev, rec.clone())
    };

    if let Err(err) = join_or_publish_lobby(&joined) {
        lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
            .lobbies
            .insert(joined.lobby_id.clone(), prev);
        return err_response(500, REASON_BAD_REQUEST, &err.to_string());
    }
    push_lobby_rtt("MEMBER_JOIN", &joined);
    push_lobby_rtt("ROOM_ASSIGNED", &joined);
    push_lobby_rtt("ROOM_READY", &joined);

    ok_response(Json::obj(vec![
        ("lobbyId", Json::str(&joined.lobby_id)),
        ("lobby", lobby_to_json(&joined)),
    ]))
}

pub(super) fn handle_leave(data: &Json) -> Json {
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let self_pid = local_profile_id();

    let (lan_id_to_leave, was_owner, updated_rec) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        let Some(rec) = st.lobbies.get_mut(lobby_id) else {
            return ok_response(Json::obj(vec![]));
        };
        let was_owner = rec.owner_profile_id == self_pid;
        rec.members.retain(|m| m.profile_id != self_pid);
        if rec.members.is_empty() {
            let lan_id = rec.lan_id.clone();
            st.lobbies.remove(lobby_id);
            (lan_id, was_owner, None)
        } else {
            if was_owner && let Some(next_owner) = rec.members.first() {
                rec.owner_profile_id = next_owner.profile_id.clone();
                rec.owner_cx_id = next_owner.cx_id.clone();
            }
            (rec.lan_id.clone(), was_owner, Some(rec.clone()))
        }
    };

    if let Some(rec) = updated_rec {
        if let Some(ref lan_id) = lan_id_to_leave
            && let Some(lan) = crate::net::lan_if_started()
        {
            if was_owner {
                let _ = publish_lobby_to_lan(&rec);
                let _ = lan.leave(lan_id);
            } else if !lan.is_owner(lan_id) {
                let _ = lan.leave(lan_id);
            } else {
                let _ = publish_lobby_to_lan(&rec);
            }
        }
        push_lobby_rtt("MEMBER_LEFT", &rec);
    } else {
        if let Some(lan_id) = lan_id_to_leave
            && let Some(lan) = crate::net::lan_if_started()
        {
            let _ = lan.leave(&lan_id);
        }
        ws::broadcast_rtt(
            "lobby",
            "DISBANDED",
            Json::obj(vec![
                ("lobbyId", Json::str(lobby_id)),
                (
                    "reason",
                    Json::obj(vec![("code", Json::int(0)), ("desc", Json::str("empty"))]),
                ),
            ]),
        );
    }
    ok_response(Json::obj(vec![]))
}

pub(super) fn handle_get_lobby_data(data: &Json) -> Json {
    let remote = fetch_remote_lobbies();
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
    merge_remote_lobbies(&mut st, remote);
    if let Some(rec) = st.lobbies.get(lobby_id) {
        ok_response(lobby_to_json(rec))
    } else {
        err_response(404, REASON_NOT_FOUND, "lobby not found")
    }
}

pub(super) fn handle_get_instances(data: &Json) -> Json {
    let remote = fetch_remote_lobbies();
    let lobby_type = data.get_str("lobbyType").unwrap_or("");
    let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
    merge_remote_lobbies(&mut st, remote);
    let list: Vec<Json> = st
        .lobbies
        .values()
        .filter(|l| lobby_type.is_empty() || l.lobby_type == lobby_type)
        .map(lobby_to_json)
        .collect();
    ok_response(Json::obj(vec![
        ("lobbies", Json::Arr(list)),
        ("moreBefore", Json::Bool(false)),
        ("moreAfter", Json::Bool(false)),
    ]))
}

pub(super) fn handle_update_ready(data: &Json) -> Json {
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let is_ready = data.get("isReady").as_bool().unwrap_or(true);
    let self_pid = local_profile_id();

    let (prev, updated) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        let Some(rec) = st.lobbies.get_mut(lobby_id) else {
            return err_response(404, REASON_NOT_FOUND, "lobby not found");
        };
        let prev = rec.clone();
        let Some(m) = rec.members.iter_mut().find(|m| m.profile_id == self_pid) else {
            return err_response(403, REASON_BAD_REQUEST, "not a member of this lobby");
        };
        m.is_ready = is_ready;
        if !matches!(data.get("extraJson"), Json::Null) {
            m.extra = bounded_json(data.get("extraJson"), MAX_EXTRA_BYTES);
        }
        (prev, rec.clone())
    };
    if let Err(err) = publish_lobby_to_lan(&updated) {
        lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
            .lobbies
            .insert(updated.lobby_id.clone(), prev);
        return err_response(500, REASON_BAD_REQUEST, &err.to_string());
    }
    push_lobby_rtt("MEMBER_UPDATE", &updated);
    if updated.members.iter().all(|m| m.is_ready) {
        push_lobby_rtt("ROOM_READY", &updated);
    }
    ok_response(Json::obj(vec![]))
}

pub(super) fn handle_update_settings(data: &Json) -> Json {
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let self_pid = local_profile_id();
    let (prev, updated) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        let Some(rec) = st.lobbies.get_mut(lobby_id) else {
            return err_response(404, REASON_NOT_FOUND, "lobby not found");
        };
        if rec.owner_profile_id != self_pid {
            return err_response(
                403,
                REASON_BAD_REQUEST,
                "only lobby owner can update settings",
            );
        }
        let prev = rec.clone();
        rec.settings = bounded_json(data.get("settings"), MAX_EXTRA_BYTES);
        (prev, rec.clone())
    };
    if let Err(err) = publish_lobby_to_lan(&updated) {
        lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
            .lobbies
            .insert(updated.lobby_id.clone(), prev);
        return err_response(500, REASON_BAD_REQUEST, &err.to_string());
    }
    push_lobby_rtt("SETTINGS_UPDATE", &updated);
    ok_response(Json::obj(vec![]))
}

pub(super) fn handle_switch_team(data: &Json) -> Json {
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let to_team = truncate_utf8(data.get_str("toTeamCode").unwrap_or("all"), 64).to_string();
    let self_pid = local_profile_id();
    let (prev, updated) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        let Some(rec) = st.lobbies.get_mut(lobby_id) else {
            return err_response(404, REASON_NOT_FOUND, "lobby not found");
        };
        let prev = rec.clone();
        let Some(m) = rec.members.iter_mut().find(|m| m.profile_id == self_pid) else {
            return err_response(403, REASON_BAD_REQUEST, "not a member of this lobby");
        };
        m.team = to_team;
        (prev, rec.clone())
    };
    if let Err(err) = publish_lobby_to_lan(&updated) {
        lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
            .lobbies
            .insert(updated.lobby_id.clone(), prev);
        return err_response(500, REASON_BAD_REQUEST, &err.to_string());
    }
    push_lobby_rtt("MEMBER_UPDATE", &updated);
    ok_response(Json::obj(vec![]))
}

pub(super) fn handle_send_signal(data: &Json) -> Json {
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let self_pid = local_profile_id();
    let member_pids: Vec<String> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        let Some(rec) = st.lobbies.get(lobby_id) else {
            return err_response(404, REASON_NOT_FOUND, "lobby not found");
        };
        if !rec.members.iter().any(|m| m.profile_id == self_pid) {
            return err_response(403, REASON_BAD_REQUEST, "not a member of this lobby");
        }
        let mut pids: Vec<String> = rec.members.iter().map(|m| m.profile_id.clone()).collect();
        if !rec.owner_profile_id.is_empty() && !pids.iter().any(|p| p == &rec.owner_profile_id) {
            pids.push(rec.owner_profile_id.clone());
        }
        pids
    };
    let signal_data = data.get("signalData").clone();
    let payload = Json::obj(vec![
        ("lobbyId", Json::str(lobby_id)),
        (
            "from",
            Json::obj(vec![
                ("profileId", Json::str(self_pid)),
                ("cxId", Json::str(local_cx_id())),
                ("name", Json::str(local_player_name())),
            ]),
        ),
        ("signalData", signal_data),
    ]);
    let raw = payload.to_string();
    if raw.len() > MAX_SIGNAL_BYTES {
        return err_response(400, REASON_BAD_REQUEST, "signal payload too large");
    }
    ws::broadcast_rtt("lobby", "SIGNAL", payload);
    if let Some(lan) = crate::net::lan_if_started() {
        let self_id = lan.me();
        for (peer_id, _) in lan.peers() {
            if peer_id == self_id {
                continue;
            }
            let pid = profile_id_of(peer_id);
            if member_pids.iter().any(|p| p == &pid) {
                let _ = lan.send(peer_id, SIGNAL_SOCK, 0, raw.as_bytes(), SendOpts::RELIABLE);
            }
        }
    }
    ok_response(Json::obj(vec![]))
}
