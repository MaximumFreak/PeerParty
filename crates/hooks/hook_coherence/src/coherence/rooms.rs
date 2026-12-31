//! Regions, Worlds, Cloud Rooms, GameServers, and legacy Matchmaker endpoints for
//! the coherence 2.x local LAN stand-in.
//!
//! Rooms and Worlds are advertised across PeerParty's LAN engine (`ROOM_NS`, `WORLD_NS`)
//! and point clients at PeerParty's local Replication Server (`rs.rs`).

use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{attr_string, pub_attr};
use crate::util::encoding::random_text;
use crate::util::json::Json;
use crate::util::time::iso_secs as format_iso8601;
use crate::util::time::unix_now as unix_secs;

use super::auth::error_json;
use super::{WORLD_NS, hub as ws, rs};

mod gameservers;
mod lan;

pub use gameservers::{handle_gameservers, handle_legacy_match};
pub use lan::RoomSyncError;
use lan::{all_visible_rooms, leave_lan_lobbies, persist_remote_room, publish_room_to_lan};
#[cfg(test)]
use lan::{ensure_lan_room_membership, merge_visible_rooms, should_leave_remote_room};
pub(super) use lan::{ensure_remote_room_joined, leave_room_if_remote, room_member_peers};

/// Default region advertised to coherence clients. Avoid `"local"` because some SDK
/// code paths special-case `"local"` for WebGL/local-RS ports.
pub const DEFAULT_REGION: &str = "lan";
/// Maximum rooms or game servers cached locally.
const MAX_ROOMS: usize = 128;
/// Maximum KV entries or tags per room.
const MAX_ROOM_META: usize = 32;
/// LAN search wait timeout.
const SEARCH_WAIT: Duration = Duration::from_millis(250);

#[derive(Clone)]
pub struct RoomRecord {
    pub room_id: u16,
    pub unique_id: u64,
    pub host_ip: String,
    pub host_port: u16,
    pub region: String,
    pub rs_version: String,
    pub max_players: i32,
    pub kv: HashMap<String, String>,
    pub tags: Vec<String>,
    pub sim_slug: String,
    pub secret: String,
    pub created_at: String,
    pub unlisted: bool,
    pub lan_lobby_id: Option<String>,
}

#[derive(Default)]
struct RoomsState {
    rooms: HashMap<u64, RoomRecord>,
    room_order: VecDeque<u64>,
}

impl RoomsState {
    fn insert_room(&mut self, uid: u64, rec: RoomRecord) -> Vec<String> {
        let mut evicted = Vec::new();
        if !self.rooms.contains_key(&uid) {
            while self.rooms.len() >= MAX_ROOMS {
                let Some(oldest) = self.room_order.pop_front() else {
                    break;
                };
                if let Some(lid) = self.rooms.remove(&oldest).and_then(|r| r.lan_lobby_id) {
                    evicted.push(lid);
                }
            }
            self.room_order.push_back(uid);
        }
        self.rooms.insert(uid, rec);
        evicted
    }

    fn remove_room(&mut self, uid: u64) -> Option<RoomRecord> {
        let removed = self.rooms.remove(&uid);
        if removed.is_some() {
            self.room_order.retain(|k| *k != uid);
        }
        removed
    }
}

fn state() -> &'static Mutex<RoomsState> {
    static STATE: OnceLock<Mutex<RoomsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("coherence.rooms", RoomsState::default()))
}

/// Serializes a `RoomRecord` into coherence `RoomData` JSON.
pub fn room_to_json(room: &RoomRecord, include_secret: bool) -> Json {
    let connected = rs::connected_players_for_room(room.unique_id) as i32;
    let kv_pairs: Vec<(String, Json)> = room
        .kv
        .iter()
        .map(|(k, v)| (k.clone(), Json::str(v)))
        .collect();
    let tags: Vec<Json> = room.tags.iter().map(Json::str).collect();
    let mut fields = vec![
        ("room_id", Json::int(i64::from(room.room_id))),
        ("unique_id", Json::u64(room.unique_id)),
        (
            "host",
            Json::obj(vec![
                ("ip", Json::str(&room.host_ip)),
                ("port", Json::int(i64::from(room.host_port))),
                ("region", Json::str(&room.region)),
                ("rs_version", Json::str(&room.rs_version)),
            ]),
        ),
        ("max_players", Json::int(i64::from(room.max_players))),
        ("connected_players", Json::int(i64::from(connected))),
        ("kv", Json::Obj(kv_pairs)),
        ("tags", Json::Arr(tags)),
        ("sim_slug", Json::str(&room.sim_slug)),
        ("created_at", Json::str(&room.created_at)),
    ];
    if include_secret {
        fields.push(("secret", Json::str(&room.secret)));
    }
    Json::obj(fields)
}

/// Removes a room created for a lobby and destroys its LAN lobby if present.
pub fn remove_room_for_lobby(uid: u64) {
    let lan_id = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
        st.remove_room(uid).and_then(|r| r.lan_lobby_id)
    };
    if let Some(lid) = lan_id
        && let Some(lan) = crate::net::lan_if_started()
    {
        let _ = lan.destroy(&lid);
    }
}

/// Creates a Room on behalf of a Lobby (`POST /lobbies/{id}/play`) and returns it.
pub fn create_room_for_lobby(
    region: &str,
    max_players: i32,
    sim_slug: &str,
    lobby_name: &str,
) -> Result<RoomRecord, RoomSyncError> {
    let (rs_ip, rs_port) = rs::rs_endpoint();
    let uid = rs::next_room_uid();
    let mut kv = HashMap::new();
    if !lobby_name.is_empty() {
        kv.insert("name".to_string(), lobby_name.to_string());
    }
    let mut room = RoomRecord {
        room_id: (uid & 0xFFFF).max(1) as u16,
        unique_id: uid,
        host_ip: rs_ip,
        host_port: rs_port,
        region: if region.is_empty() {
            DEFAULT_REGION.to_string()
        } else {
            region.to_string()
        },
        rs_version: String::new(),
        max_players: max_players.clamp(1, 100),
        kv,
        tags: Vec::new(),
        sim_slug: sim_slug.to_string(),
        secret: random_text(16, b"abcdefghijklmnopqrstuvwxyz0123456789"),
        created_at: format_iso8601(unix_secs()),
        unlisted: false,
        lan_lobby_id: None,
    };
    publish_room_to_lan(&mut room)?;
    let evicted = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
        st.insert_room(room.unique_id, room.clone())
    };
    leave_lan_lobbies(evicted);
    Ok(room)
}

/// Handles `GET /regions`.
pub fn handle_regions() -> (u16, String) {
    let (ip, port) = rs::ping_endpoint();
    let body = Json::obj(vec![
        ("regions", Json::Arr(vec![Json::str(DEFAULT_REGION)])),
        (
            "ping_servers",
            Json::Arr(vec![Json::obj(vec![
                ("ip", Json::str(ip)),
                ("port", Json::int(i64::from(port))),
            ])]),
        ),
    ])
    .to_string();
    (200, body)
}

fn world_json(id: u64, name: &str, rs_ip: &str, rs_port: u16) -> Json {
    Json::obj(vec![
        ("id", Json::u64(id)),
        ("name", Json::str(name)),
        (
            "host",
            Json::obj(vec![
                ("ip", Json::str(rs_ip)),
                ("udp_port", Json::int(i64::from(rs_port))),
                ("sig_url", Json::str("")),
                ("sig_port", Json::int(0)),
                ("web_port", Json::int(0)),
                ("region", Json::str(DEFAULT_REGION)),
            ]),
        ),
        ("tags", Json::Arr(Vec::new())),
        ("region", Json::str(DEFAULT_REGION)),
    ])
}

/// Handles `GET /worlds`. Returns a JSON array of `WorldData` objects.
pub fn handle_worlds() -> (u16, String) {
    let (rs_ip, rs_port) = rs::rs_endpoint();
    let mut worlds: Vec<Json> = Vec::new();

    if let Some(lan) = crate::net::lan_if_started()
        && let Ok(sid) = lan.search(WORLD_NS, Query::default())
    {
        let waiter = ws::register_search_waiter(sid);
        if let Ok(lobbies) = waiter.recv_timeout(SEARCH_WAIT) {
            for (idx, lobby) in lobbies.into_iter().enumerate() {
                let name =
                    attr_string(&lobby, "name").unwrap_or_else(|| format!("LAN World {}", idx + 1));
                worlds.push(world_json((idx as u64) + 1, &name, &rs_ip, rs_port));
            }
        }
    }

    if worlds.is_empty() {
        worlds.push(world_json(1, "LAN World", &rs_ip, rs_port));
    }

    (200, Json::Arr(worlds).to_string())
}

fn room_matches_filters(
    room: &RoomRecord,
    region: Option<&str>,
    sim_slug: Option<&str>,
    req_tags: &[String],
) -> bool {
    if let Some(r) = region
        && !r.is_empty()
        && !room.region.eq_ignore_ascii_case(r)
    {
        return false;
    }
    if let Some(s) = sim_slug
        && !s.is_empty()
        && room.sim_slug != s
    {
        return false;
    }
    for t in req_tags {
        if !t.is_empty() && !room.tags.iter().any(|rt| rt == t) {
            return false;
        }
    }
    true
}

struct RoomQuery<'a> {
    region: Option<std::borrow::Cow<'a, str>>,
    sim_slug: Option<std::borrow::Cow<'a, str>>,
    tags: Vec<String>,
}

fn decode_if_needed(raw: &str) -> std::borrow::Cow<'_, str> {
    if raw.as_bytes().iter().any(|&b| b == b'%' || b == b'+') {
        std::borrow::Cow::Owned(crate::util::http::url_decode(raw))
    } else {
        std::borrow::Cow::Borrowed(raw)
    }
}

/// Parses `region`, `sim_slug`, and `tags` from `GET /rooms?...` without allocating
/// a `Vec<(String, String)>` of all pairs. Preserves `query_one_ignore_case` first-wins
/// and URL-decoding semantics.
fn parse_room_query(raw_path: &str) -> RoomQuery<'_> {
    let mut region = None;
    let mut sim_slug = None;
    let mut tags = None;
    if let Some((_, qs)) = raw_path.split_once('?') {
        for pair in qs.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
            let key = decode_if_needed(raw_k);
            if region.is_none() && key.eq_ignore_ascii_case("region") {
                region = Some(decode_if_needed(raw_v));
            } else if sim_slug.is_none() && key.eq_ignore_ascii_case("sim_slug") {
                sim_slug = Some(decode_if_needed(raw_v));
            } else if tags.is_none() && key.eq_ignore_ascii_case("tags") {
                tags = Some(decode_if_needed(raw_v));
            }
            if region.is_some() && sim_slug.is_some() && tags.is_some() {
                break;
            }
        }
    }
    let tags = tags
        .map(|t| {
            t.split(',')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    RoomQuery {
        region,
        sim_slug,
        tags,
    }
}

/// Handles `/rooms`, `/rooms/match`, `/rooms/{uid}/unlist`, and `/rooms/{uid}/{secret}`.
pub fn handle_rooms(method: &str, raw_path: &str, body: &str) -> (u16, String) {
    let clean = raw_path.split('?').next().unwrap_or(raw_path);
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body);

    match (method, segs.as_slice()) {
        ("GET", ["rooms"]) => {
            let q = parse_room_query(raw_path);
            let list: Vec<Json> = all_visible_rooms()
                .into_iter()
                .filter(|r| {
                    room_matches_filters(r, q.region.as_deref(), q.sim_slug.as_deref(), &q.tags)
                })
                .map(|r| room_to_json(&r, false))
                .collect();
            (200, Json::obj(vec![("rooms", Json::Arr(list))]).to_string())
        }
        ("POST", ["rooms"]) | ("POST", ["rooms", "match"]) => {
            let is_match = segs.len() == 2;
            let region = parsed
                .as_ref()
                .and_then(|o| o.get_str("region"))
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_REGION)
                .to_string();
            let sim_slug = parsed
                .as_ref()
                .and_then(|o| o.get_str("sim_slug"))
                .unwrap_or("")
                .to_string();
            let req_tags: Vec<String> = parsed
                .as_ref()
                .map(|o| {
                    o.get("tags")
                        .as_arr()
                        .iter()
                        .filter_map(|t| t.as_str().map(String::from))
                        .take(MAX_ROOM_META)
                        .collect()
                })
                .unwrap_or_default();

            if is_match {
                if let Some(existing) = all_visible_rooms().into_iter().find(|r| {
                    room_matches_filters(r, Some(&region), Some(&sim_slug), &req_tags)
                        && (rs::connected_players_for_room(r.unique_id) as i32) < r.max_players
                }) {
                    persist_remote_room(existing.clone());
                    return (
                        200,
                        Json::obj(vec![("room", room_to_json(&existing, false))]).to_string(),
                    );
                }
                let create_if_none = parsed
                    .as_ref()
                    .and_then(|o| o.get_bool("create_if_none"))
                    .unwrap_or(true);
                if !create_if_none {
                    return (404, error_json("ERR_ROOMS_NOT_FOUND", "no matching room"));
                }
            }

            let max_players = parsed
                .as_ref()
                .and_then(|o| o.get("max_players").as_i64())
                .unwrap_or(16)
                .clamp(1, 100) as i32;
            let rs_version = parsed
                .as_ref()
                .and_then(|o| o.get_str("rs_version"))
                .unwrap_or("")
                .to_string();
            let mut kv = HashMap::new();
            if let Some(obj) = parsed.as_ref() {
                for (k, v) in obj.get("kv").as_obj() {
                    if kv.len() >= MAX_ROOM_META {
                        break;
                    }
                    if let Some(s) = v.as_str() {
                        kv.insert(k.clone(), s.to_string());
                    }
                }
            }

            let (rs_ip, rs_port) = rs::rs_endpoint();
            let uid = rs::next_room_uid();
            let mut room = RoomRecord {
                room_id: (uid & 0xFFFF).max(1) as u16,
                unique_id: uid,
                host_ip: rs_ip,
                host_port: rs_port,
                region,
                rs_version,
                max_players,
                kv,
                tags: req_tags,
                sim_slug,
                secret: random_text(16, b"abcdefghijklmnopqrstuvwxyz0123456789"),
                created_at: format_iso8601(unix_secs()),
                unlisted: false,
                lan_lobby_id: None,
            };
            if let Err(err) = publish_room_to_lan(&mut room) {
                return (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string()));
            }
            let evicted = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
                st.insert_room(room.unique_id, room.clone())
            };
            leave_lan_lobbies(evicted);
            (
                200,
                Json::obj(vec![("room", room_to_json(&room, true))]).to_string(),
            )
        }
        ("PATCH" | "POST", ["rooms", uid_str, "unlist"]) => {
            let Ok(uid) = uid_str.parse::<u64>() else {
                return (400, error_json("ERR_INVALID_INPUT", "invalid room uid"));
            };
            let req_secret = parsed
                .as_ref()
                .and_then(|j| j.get_str("secret"))
                .unwrap_or("");
            let lan_id = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
                let Some(room) = st.rooms.get_mut(&uid) else {
                    return (404, error_json("ERR_ROOMS_NOT_FOUND", "room not found"));
                };
                if !room.secret.is_empty() && room.secret != req_secret {
                    return (403, error_json("ERR_FORBIDDEN", "invalid room secret"));
                }
                room.unlisted = true;
                room.lan_lobby_id.clone()
            };
            if let Some(lid) = lan_id.as_deref()
                && let Some(lan) = crate::net::lan_if_started()
                && let Some(mut lob) = lan.lobby(lid)
            {
                lob.permission = Permission::InviteOnly;
                let unlisted_attr = pub_attr("coh_unlisted", "1");
                let _ = lan.update(lid, Some(&lob), &[unlisted_attr], &[]);
            }
            (200, "{}".to_string())
        }
        ("DELETE", ["rooms", uid_str, secret]) => {
            let Ok(uid) = uid_str.parse::<u64>() else {
                return (400, error_json("ERR_INVALID_INPUT", "invalid room uid"));
            };
            let lan_id = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
                let Some(existing) = st.rooms.get(&uid) else {
                    return (404, error_json("ERR_ROOMS_NOT_FOUND", "room not found"));
                };
                if !existing.secret.is_empty() && existing.secret != *secret {
                    return (
                        403,
                        error_json("ERR_ROOMS_INVALID_SECRET", "invalid room secret"),
                    );
                }
                st.remove_room(uid).and_then(|r| r.lan_lobby_id)
            };
            if let Some(lid) = lan_id
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.destroy(&lid);
            }
            (200, "{}".to_string())
        }
        _ => (
            404,
            error_json("ERR_ROOMS_NOT_FOUND", "room route not found"),
        ),
    }
}

#[cfg(test)]
#[path = "rooms_tests.rs"]
mod tests;
