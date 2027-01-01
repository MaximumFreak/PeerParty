//! LAN lobby discovery, publishing, and membership sync helpers for coherence rooms.

use std::collections::HashMap;

use peerparty_core::{Lobby, Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{attr_string, pub_attr};
use crate::util::json::Json;
use crate::util::time::iso_secs as format_iso8601;
use crate::util::time::unix_now as unix_secs;

use super::super::{ROOM_NS, hub as ws, rs};
use super::{DEFAULT_REGION, MAX_ROOM_META, RoomRecord, SEARCH_WAIT, state};

/// Error returned when synchronizing a Coherence room with LAN discovery.
#[derive(Debug, Clone)]
pub enum RoomSyncError {
    /// Failed to create the backing LAN lobby for the room.
    CreateLobby(String),
}

impl std::fmt::Display for RoomSyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CreateLobby(detail) => write!(f, "lan.create_lobby failed: {detail}"),
        }
    }
}

impl std::error::Error for RoomSyncError {}

fn room_from_lan_lobby(lobby: &Lobby) -> Option<RoomRecord> {
    let attr_str = |k: &str| attr_string(lobby, k);
    let unique_id: u64 = attr_str("coh_uid")?.parse().ok()?;
    let room_id = (unique_id & 0xFFFF).max(1) as u16;
    let (rs_ip, rs_port) = rs::rs_endpoint();
    let region = attr_str("coh_region").unwrap_or_else(|| DEFAULT_REGION.to_string());
    let rs_version = attr_str("coh_rs_ver").unwrap_or_default();
    let sim_slug = attr_str("coh_sim").unwrap_or_default();
    let created_at = attr_str("coh_created").unwrap_or_else(|| format_iso8601(unix_secs()));
    let unlisted = attr_str("coh_unlisted").is_some_and(|v| v == "1");
    let mut kv = HashMap::new();
    if let Some(raw_kv) = attr_str("coh_kv")
        && let Some(j) = Json::parse(&raw_kv)
    {
        for (k, v) in j.as_obj() {
            if kv.len() >= MAX_ROOM_META {
                break;
            }
            if let Some(s) = v.as_str() {
                kv.insert(k.clone(), s.to_string());
            }
        }
    }
    let mut tags = Vec::new();
    if let Some(raw_tags) = attr_str("coh_tags")
        && let Some(j) = Json::parse(&raw_tags)
    {
        for item in j.as_arr() {
            if tags.len() >= MAX_ROOM_META {
                break;
            }
            if let Some(s) = item.as_str() {
                tags.push(s.to_string());
            }
        }
    }
    Some(RoomRecord {
        room_id,
        unique_id,
        host_ip: rs_ip,
        host_port: rs_port,
        region,
        rs_version,
        max_players: lobby.max_members.clamp(1, 100) as i32,
        kv,
        tags,
        sim_slug,
        secret: String::new(),
        created_at,
        unlisted,
        lan_lobby_id: Some(lobby.id.clone()),
    })
}

pub(super) fn publish_room_to_lan(room: &mut RoomRecord) -> Result<(), RoomSyncError> {
    let Some(lan) = crate::net::lan_if_started() else {
        return Ok(());
    };
    let mut lobby = Lobby::new(ROOM_NS);
    lobby.max_members = room.max_players.clamp(1, 100) as u32;
    lobby.permission = if room.unlisted {
        Permission::InviteOnly
    } else {
        Permission::Public
    };
    let kv_json = Json::Obj(
        room.kv
            .iter()
            .map(|(k, v)| (k.clone(), Json::str(v)))
            .collect(),
    )
    .to_string();
    let tags_json = Json::Arr(room.tags.iter().map(Json::str).collect()).to_string();
    lobby.attrs = vec![
        pub_attr("coh_uid", &room.unique_id.to_string()),
        pub_attr("coh_region", &room.region),
        pub_attr("coh_rs_ver", &room.rs_version),
        pub_attr("coh_sim", &room.sim_slug),
        pub_attr("coh_created", &room.created_at),
        pub_attr("coh_kv", &kv_json),
        pub_attr("coh_tags", &tags_json),
        pub_attr("coh_unlisted", if room.unlisted { "1" } else { "0" }),
    ];
    match lan.create_lobby(lobby) {
        Ok(created) => {
            room.lan_lobby_id = Some(created.id);
            Ok(())
        }
        Err(err) => {
            crate::log!("coherence rooms: lan.create_lobby failed: {err:?}");
            Err(RoomSyncError::CreateLobby(format!("{err:?}")))
        }
    }
}

pub(super) fn search_lan_rooms() -> Vec<RoomRecord> {
    let mut out = Vec::new();
    let Some(lan) = crate::net::lan_if_started() else {
        return out;
    };
    let sid = lan.search(Query::new(ROOM_NS));
    let waiter = ws::register_search_waiter(sid);
    if let Ok(lobbies) = waiter.recv_timeout(SEARCH_WAIT) {
        for lobby in lobbies {
            if let Some(rec) = room_from_lan_lobby(&lobby) {
                out.push(rec);
            }
        }
    }
    out
}

pub(super) fn merge_visible_rooms(
    lan_rooms: impl IntoIterator<Item = RoomRecord>,
    local_rooms: &HashMap<u64, RoomRecord>,
) -> Vec<RoomRecord> {
    let mut by_uid: HashMap<u64, RoomRecord> = HashMap::new();
    for rec in lan_rooms {
        if !rec.unlisted {
            by_uid.insert(rec.unique_id, rec);
        }
    }
    for (uid, rec) in local_rooms {
        if rec.unlisted {
            by_uid.remove(uid);
        } else {
            by_uid.insert(*uid, rec.clone());
        }
    }
    let mut list: Vec<RoomRecord> = by_uid.into_values().collect();
    list.sort_by_key(|r| r.unique_id);
    list
}

pub(super) fn all_visible_rooms() -> Vec<RoomRecord> {
    let lan_rooms = search_lan_rooms();
    let st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
    merge_visible_rooms(lan_rooms, &st.rooms)
}

pub(super) fn leave_lan_lobbies(ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    if let Some(lan) = crate::net::lan_if_started() {
        for id in ids {
            let _ = lan.leave(&id);
        }
    }
}

pub(super) fn ensure_lan_room_membership(
    is_owner: bool,
    already_cached: bool,
    join: impl FnOnce() -> Result<(), peerparty_core::LobbyError>,
) -> bool {
    if is_owner || already_cached {
        return true;
    }
    match join() {
        Ok(()) | Err(peerparty_core::LobbyError::AlreadyIn) => true,
        Err(err) => {
            crate::log!("coherence rooms: lan.join_by_id failed: {err:?}");
            false
        }
    }
}

fn join_lan_room_lobby(lan_lobby_id: Option<&str>) {
    let Some(lan_id) = lan_lobby_id.filter(|s| !s.is_empty()) else {
        return;
    };
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    ensure_lan_room_membership(lan.is_owner(lan_id), lan.lobby(lan_id).is_some(), || {
        lan.join_by_id(ROOM_NS, lan_id).map(|_| ())
    });
}

pub(super) fn persist_remote_room(rec: RoomRecord) {
    let lan_id = rec.lan_lobby_id.clone();
    let evicted = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
        if st.rooms.contains_key(&rec.unique_id) {
            Vec::new()
        } else {
            st.insert_room(rec.unique_id, rec)
        }
    };
    leave_lan_lobbies(evicted);
    join_lan_room_lobby(lan_id.as_deref());
}

/// Ensures a remote `ROOM_NS` room discovered via LAN is persisted in `st.rooms`
/// and joined on the LAN engine so `RS_SOCK` relay works in both directions.
pub(in crate::coherence) fn ensure_remote_room_joined(room_uid: u64) {
    if crate::net::lan_if_started().is_none() {
        return;
    }
    let existing = {
        let st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
        st.rooms
            .get(&room_uid)
            .map(|r| (r.lan_lobby_id.clone(), !r.secret.is_empty()))
    };
    match existing {
        Some((lan_id, false)) => join_lan_room_lobby(lan_id.as_deref()),
        Some((_, true)) => {}
        None => {
            if let Some(rec) = search_lan_rooms()
                .into_iter()
                .find(|r| r.unique_id == room_uid)
            {
                persist_remote_room(rec);
            }
        }
    }
}

pub(super) fn should_leave_remote_room(is_remote: bool, connected_players: usize) -> bool {
    is_remote && connected_players == 0
}

/// Leaves the `ROOM_NS` LAN lobby and forgets a remote room record when the last
/// local RS client disconnects from it.
pub(in crate::coherence) fn leave_room_if_remote(room_uid: u64) {
    // Re-check after callers released rs_state so a concurrent OOB_CONNECT_REQ
    // does not lose its remote room record and LAN lobby membership.
    let connected = rs::connected_players_for_room(room_uid);
    if connected > 0 {
        return;
    }
    let lan_id = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
        let is_remote = st.rooms.get(&room_uid).is_some_and(|r| r.secret.is_empty());
        if should_leave_remote_room(is_remote, connected) {
            st.remove_room(room_uid).and_then(|r| r.lan_lobby_id)
        } else {
            None
        }
    };
    if let Some(lid) = lan_id {
        leave_lan_lobbies(vec![lid]);
    }
}

pub(in crate::coherence) fn room_member_peers(
    room_uid: u64,
) -> Option<Vec<peerparty_core::PeerId>> {
    let lan_lobby_id = {
        let st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
        st.rooms.get(&room_uid)?.lan_lobby_id.clone()?
    };
    let lan = crate::net::lan_if_started()?;
    let lobby = lan.lobby(&lan_lobby_id)?;
    let mut peers: Vec<peerparty_core::PeerId> = lobby.members.iter().map(|m| m.id).collect();
    if !peers.contains(&lobby.owner) {
        peers.push(lobby.owner);
    }
    Some(peers)
}
