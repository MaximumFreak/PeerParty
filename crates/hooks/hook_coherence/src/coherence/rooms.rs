//! Regions, Worlds, Cloud Rooms, GameServers, and legacy Matchmaker endpoints for
//! the coherence 2.x local LAN stand-in.
//!
//! Rooms and Worlds are advertised across PeerParty's LAN engine (`ROOM_NS`, `WORLD_NS`)
//! and point clients at PeerParty's local Replication Server (`rs.rs`).

use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lobby, Permission, Query, Value};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{random_text, uuid};
use crate::util::json::Json;

use super::auth::{error_json, local_identity, unix_secs};
use super::{ROOM_NS, WORLD_NS, rs, ws};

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

#[derive(Clone)]
struct GameServerRecord {
    id: String,
    region: String,
    ip: String,
    port: u16,
    status: String,
    tags: Vec<String>,
    kv: HashMap<String, String>,
}

#[derive(Default)]
struct RoomsState {
    rooms: HashMap<u64, RoomRecord>,
    room_order: VecDeque<u64>,
    gameservers: HashMap<String, GameServerRecord>,
    gameserver_order: VecDeque<String>,
}

impl RoomsState {
    fn insert_room(&mut self, uid: u64, rec: RoomRecord) {
        if !self.rooms.contains_key(&uid) {
            while self.rooms.len() >= MAX_ROOMS {
                let Some(oldest) = self.room_order.pop_front() else {
                    break;
                };
                self.rooms.remove(&oldest);
            }
            self.room_order.push_back(uid);
        }
        self.rooms.insert(uid, rec);
    }

    fn remove_room(&mut self, uid: u64) -> Option<RoomRecord> {
        let removed = self.rooms.remove(&uid);
        if removed.is_some() {
            self.room_order.retain(|k| *k != uid);
        }
        removed
    }

    fn insert_gameserver(&mut self, id: String, rec: GameServerRecord) {
        if !self.gameservers.contains_key(&id) {
            while self.gameservers.len() >= MAX_ROOMS {
                let Some(oldest) = self.gameserver_order.pop_front() else {
                    break;
                };
                self.gameservers.remove(&oldest);
            }
            self.gameserver_order.push_back(id.clone());
        }
        self.gameservers.insert(id, rec);
    }

    fn remove_gameserver(&mut self, id: &str) -> Option<GameServerRecord> {
        let removed = self.gameservers.remove(id);
        if removed.is_some() {
            self.gameserver_order.retain(|k| k != id);
        }
        removed
    }
}

fn state() -> &'static Mutex<RoomsState> {
    static STATE: OnceLock<Mutex<RoomsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("coherence.rooms", RoomsState::default()))
}

use crate::util::time::iso_secs as format_iso8601;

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

fn room_from_lan_lobby(lobby: &Lobby) -> Option<RoomRecord> {
    let attr_str = |k: &str| -> Option<String> {
        lobby
            .attrs
            .iter()
            .find(|a| a.key == k)
            .map(|a| a.value.text())
    };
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

fn publish_room_to_lan(room: &mut RoomRecord) -> Result<(), String> {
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
        Attr {
            key: "coh_uid".to_string(),
            value: Value::Str(room.unique_id.to_string()),
            public: true,
        },
        Attr {
            key: "coh_region".to_string(),
            value: Value::Str(room.region.clone()),
            public: true,
        },
        Attr {
            key: "coh_rs_ver".to_string(),
            value: Value::Str(room.rs_version.clone()),
            public: true,
        },
        Attr {
            key: "coh_sim".to_string(),
            value: Value::Str(room.sim_slug.clone()),
            public: true,
        },
        Attr {
            key: "coh_created".to_string(),
            value: Value::Str(room.created_at.clone()),
            public: true,
        },
        Attr {
            key: "coh_kv".to_string(),
            value: Value::Str(kv_json),
            public: true,
        },
        Attr {
            key: "coh_tags".to_string(),
            value: Value::Str(tags_json),
            public: true,
        },
        Attr {
            key: "coh_unlisted".to_string(),
            value: Value::Str(if room.unlisted { "1" } else { "0" }.to_string()),
            public: true,
        },
    ];
    match lan.create_lobby(lobby) {
        Ok(created) => {
            room.lan_lobby_id = Some(created.id);
            Ok(())
        }
        Err(err) => {
            crate::log!("coherence rooms: lan.create_lobby failed: {err:?}");
            Err(format!("lan.create_lobby failed: {err:?}"))
        }
    }
}

fn search_lan_rooms() -> Vec<RoomRecord> {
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

fn merge_visible_rooms(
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

fn all_visible_rooms() -> Vec<RoomRecord> {
    let lan_rooms = search_lan_rooms();
    let st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
    merge_visible_rooms(lan_rooms, &st.rooms)
}

/// Creates a Room on behalf of a Lobby (`POST /lobbies/{id}/play`) and returns it.
pub fn create_room_for_lobby(
    region: &str,
    max_players: i32,
    sim_slug: &str,
    lobby_name: &str,
) -> Result<RoomRecord, String> {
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
    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
    st.insert_room(room.unique_id, room.clone());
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

/// Handles `GET /worlds`. Returns a JSON array of `WorldData` objects.
pub fn handle_worlds() -> (u16, String) {
    let (rs_ip, rs_port) = rs::rs_endpoint();
    let mut worlds: Vec<Json> = Vec::new();

    if let Some(lan) = crate::net::lan_if_started() {
        let sid = lan.search(Query::new(WORLD_NS));
        let waiter = ws::register_search_waiter(sid);
        if let Ok(lobbies) = waiter.recv_timeout(SEARCH_WAIT) {
            for (idx, lobby) in lobbies.into_iter().enumerate() {
                let name = lobby
                    .attrs
                    .iter()
                    .find(|a| a.key == "name")
                    .map(|a| a.value.text())
                    .unwrap_or_else(|| format!("LAN World {}", idx + 1));
                worlds.push(Json::obj(vec![
                    ("id", Json::u64((idx as u64) + 1)),
                    ("name", Json::str(name)),
                    (
                        "host",
                        Json::obj(vec![
                            ("ip", Json::str(&rs_ip)),
                            ("udp_port", Json::int(i64::from(rs_port))),
                            ("sig_url", Json::str("")),
                            ("sig_port", Json::int(0)),
                            ("web_port", Json::int(0)),
                            ("region", Json::str(DEFAULT_REGION)),
                        ]),
                    ),
                    ("tags", Json::Arr(Vec::new())),
                    ("region", Json::str(DEFAULT_REGION)),
                ]));
            }
        }
    }

    if worlds.is_empty() {
        worlds.push(Json::obj(vec![
            ("id", Json::u64(1)),
            ("name", Json::str("LAN World")),
            (
                "host",
                Json::obj(vec![
                    ("ip", Json::str(&rs_ip)),
                    ("udp_port", Json::int(i64::from(rs_port))),
                    ("sig_url", Json::str("")),
                    ("sig_port", Json::int(0)),
                    ("web_port", Json::int(0)),
                    ("region", Json::str(DEFAULT_REGION)),
                ]),
            ),
            ("tags", Json::Arr(Vec::new())),
            ("region", Json::str(DEFAULT_REGION)),
        ]));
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
                return (500, error_json("ERR_LAN_SYNC_FAILED", &err));
            }
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
                st.insert_room(room.unique_id, room.clone());
            }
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
                let unlisted_attr = Attr {
                    key: "coh_unlisted".to_string(),
                    value: Value::Str("1".to_string()),
                    public: true,
                };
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

pub(super) fn room_member_peers(room_uid: u64) -> Option<Vec<peerparty_core::PeerId>> {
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

fn gs_to_json(gs: &GameServerRecord) -> Json {
    Json::obj(vec![
        ("id", Json::str(&gs.id)),
        ("region", Json::str(&gs.region)),
        ("ip", Json::str(&gs.ip)),
        ("port", Json::int(i64::from(gs.port))),
        ("status", Json::str(&gs.status)),
        ("tags", Json::Arr(gs.tags.iter().map(Json::str).collect())),
        (
            "kv",
            Json::Obj(
                gs.kv
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::str(v)))
                    .collect(),
            ),
        ),
    ])
}

/// Handles `/gameservers*` endpoints.
pub fn handle_gameservers(method: &str, raw_path: &str, body: &str) -> (u16, String) {
    let clean = raw_path.split('?').next().unwrap_or(raw_path);
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body);

    match (method, segs.as_slice()) {
        ("GET", ["gameservers"]) => {
            let st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
            let list: Vec<Json> = st.gameservers.values().map(gs_to_json).collect();
            (
                200,
                Json::obj(vec![("gameservers", Json::Arr(list))]).to_string(),
            )
        }
        ("POST", ["gameservers"]) | ("POST", ["gameservers", "match"]) => {
            let (ip, port) = rs::rs_endpoint();
            let id = uuid();
            let region = parsed
                .as_ref()
                .and_then(|o| o.get_str("region"))
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_REGION)
                .to_string();
            let rec = GameServerRecord {
                id: id.clone(),
                region,
                ip,
                port,
                status: "ready".to_string(),
                tags: Vec::new(),
                kv: HashMap::new(),
            };
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
            st.insert_gameserver(id, rec.clone());
            (200, gs_to_json(&rec).to_string())
        }
        ("GET", ["gameservers", id]) => {
            let st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
            match st.gameservers.get(*id) {
                Some(rec) => (200, gs_to_json(rec).to_string()),
                None => (404, error_json("ERR_NOT_FOUND", "gameserver not found")),
            }
        }
        ("PATCH" | "POST", ["gameservers", id, "status"]) => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
            let Some(rec) = st.gameservers.get_mut(*id) else {
                return (404, error_json("ERR_NOT_FOUND", "gameserver not found"));
            };
            if let Some(status) = parsed.as_ref().and_then(|o| o.get_str("status")) {
                rec.status = status.chars().take(64).collect();
            }
            (200, gs_to_json(rec).to_string())
        }
        ("DELETE", ["gameservers", id]) => {
            lock_ordered(state(), LockLevel::SdkState, "coherence.rooms").remove_gameserver(id);
            (200, "{}".to_string())
        }
        _ => (
            404,
            error_json("ERR_NOT_FOUND", "gameserver route not found"),
        ),
    }
}

/// Handles legacy `POST /match` matchmaker endpoint.
pub fn handle_legacy_match() -> (u16, String) {
    let (pid, _) = local_identity();
    let resp = Json::obj(vec![
        ("match_id", Json::str(uuid())),
        ("players", Json::Arr(vec![Json::str(pid)])),
    ]);
    (200, resp.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_and_worlds_return_local_endpoints() {
        let (c1, b1) = handle_regions();
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("regions json");
        assert_eq!(j1.get("regions").as_arr()[0].as_str(), Some("lan"));
        assert!(!j1.get("ping_servers").as_arr().is_empty());

        let (c2, b2) = handle_worlds();
        assert_eq!(c2, 200);
        let j2 = Json::parse(&b2).expect("worlds json");
        assert!(!j2.as_arr().is_empty());
        assert_eq!(j2.as_arr()[0].get_str("region"), Some("lan"));
    }

    #[test]
    fn room_create_list_unlist_and_delete_roundtrip() {
        let (c1, b1) = handle_rooms(
            "POST",
            "/rooms",
            r#"{"region":"lan","max_players":8,"tags":["coop"],"kv":{"name":"My Room"}}"#,
        );
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("room json");
        let uid = j1.get("room").get_u64("unique_id").expect("uid");
        let secret = j1
            .get("room")
            .get_str("secret")
            .expect("secret")
            .to_string();
        assert_eq!(j1.get("room").get("kv").get_str("name"), Some("My Room"));

        let (c2, b2) = handle_rooms("GET", "/rooms?region=lan&tags=coop", "");
        assert_eq!(c2, 200);
        assert!(b2.contains(&uid.to_string()));

        let (c3, _) = handle_rooms(
            "PATCH",
            &format!("/rooms/{uid}/unlist"),
            &format!(r#"{{"secret":"{secret}"}}"#),
        );
        assert_eq!(c3, 200);

        // Wrong secret rejected with 403
        let (c4, _) = handle_rooms("DELETE", &format!("/rooms/{uid}/wrong"), "");
        assert_eq!(c4, 403);

        // Correct secret deletes room
        let (c5, _) = handle_rooms("DELETE", &format!("/rooms/{uid}/{secret}"), "");
        assert_eq!(c5, 200);
    }

    #[test]
    fn room_match_filters_and_invalid_uids_return_expected_errors() {
        assert_eq!(
            handle_rooms("PATCH", "/rooms/not-a-number/unlist", "").0,
            400
        );
        assert_eq!(handle_rooms("DELETE", "/rooms/not-a-number/sec", "").0, 400);
        assert_eq!(handle_rooms("PATCH", "/rooms/999999999/unlist", "").0, 404);
        assert_eq!(handle_rooms("DELETE", "/rooms/999999999/sec", "").0, 404);

        // create_if_none: false on non-matching filter -> 404
        let (c, _) = handle_rooms(
            "POST",
            "/rooms/match",
            r#"{"region":"nonexistent-region-xyz","create_if_none":false}"#,
        );
        assert_eq!(c, 404);
    }

    #[test]
    fn gameserver_lifecycle_roundtrip() {
        let (c1, b1) = handle_gameservers("POST", "/gameservers", r#"{"region":"lan"}"#);
        assert_eq!(c1, 200);
        let id = Json::parse(&b1)
            .expect("gs json")
            .get_str("id")
            .expect("id")
            .to_string();

        let (c2, b2) = handle_gameservers("GET", &format!("/gameservers/{id}"), "");
        assert_eq!(c2, 200);
        assert_eq!(
            Json::parse(&b2).expect("gs").get_str("status"),
            Some("ready")
        );

        let (c3, b3) = handle_gameservers(
            "PATCH",
            &format!("/gameservers/{id}/status"),
            r#"{"status":"busy"}"#,
        );
        assert_eq!(c3, 200);
        assert_eq!(
            Json::parse(&b3).expect("gs").get_str("status"),
            Some("busy")
        );

        let (c4, _) = handle_gameservers("DELETE", &format!("/gameservers/{id}"), "");
        assert_eq!(c4, 200);
        assert_eq!(
            handle_gameservers("GET", &format!("/gameservers/{id}"), "").0,
            404
        );
    }

    #[test]
    fn parse_room_query_matches_reference_and_edge_cases() {
        let cases = [
            "/rooms",
            "/rooms?",
            "/rooms?region=lan&sim_slug=demo&tags=coop,pvp",
            "/rooms?REGION=eu&SIM_SLUG=s1&TAGS=a,,b,",
            "/rooms?region=first&REGION=second&sim_slug=one&sim_slug=two",
            "/rooms?&flag&&region=us&other=ignored&",
            "/rooms?%72egion=na%20west&sim_slug=a+b&tags=one%2Ctwo",
            "/rooms?region&sim_slug&tags",
        ];

        for raw in cases {
            let actual = parse_room_query(raw);
            let (_, ref_q) = crate::util::http::split_path_query(raw);
            let ref_region = crate::util::http::query_one_ignore_case(&ref_q, "region");
            let ref_sim_slug = crate::util::http::query_one_ignore_case(&ref_q, "sim_slug");
            let ref_tags: Vec<String> = crate::util::http::query_one_ignore_case(&ref_q, "tags")
                .map(|t| {
                    t.split(',')
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();

            assert_eq!(actual.region.as_deref(), ref_region, "raw={raw:?}");
            assert_eq!(actual.sim_slug.as_deref(), ref_sim_slug, "raw={raw:?}");
            assert_eq!(actual.tags, ref_tags, "raw={raw:?}");
        }

        // Unencoded values are borrowed (zero allocation for region/sim_slug).
        let borrowed = parse_room_query("/rooms?region=lan&sim_slug=abc");
        assert!(matches!(
            borrowed.region,
            Some(std::borrow::Cow::Borrowed("lan"))
        ));
        assert!(matches!(
            borrowed.sim_slug,
            Some(std::borrow::Cow::Borrowed("abc"))
        ));
    }

    #[test]
    fn merge_visible_rooms_filters_unlisted_and_shadows_lan() {
        let mk = |uid: u64, unlisted: bool| RoomRecord {
            room_id: uid as u16,
            unique_id: uid,
            host_ip: String::from("127.0.0.1"),
            host_port: 32001,
            region: String::from("lan"),
            rs_version: String::new(),
            max_players: 4,
            kv: HashMap::new(),
            tags: Vec::new(),
            sim_slug: String::from("demo"),
            secret: String::new(),
            created_at: String::new(),
            unlisted,
            lan_lobby_id: None,
        };
        let lan = vec![mk(10, false), mk(20, true), mk(30, false)];
        let mut local = HashMap::new();
        // Local unlisted room shadows a listed LAN room with the same unique_id.
        local.insert(10, mk(10, true));
        local.insert(40, mk(40, false));
        local.insert(50, mk(50, true));

        let visible = merge_visible_rooms(lan, &local);
        let ids: Vec<u64> = visible.into_iter().map(|r| r.unique_id).collect();
        assert_eq!(ids, vec![30, 40]);
    }
}
