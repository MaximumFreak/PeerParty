//! LAN-backed Colyseus Matchmaker and Room registry.
//!
//! Answers Colyseus HTTP matchmaking routes (`POST /matchmake/joinOrCreate/{name}`,
//! `create/{name}`, `join/{name}`, `joinById/{roomId}`, `reconnect/{roomId}`, and
//! `GET /matchmake/{name?}`), publishes active rooms through PeerParty's LAN lobby
//! layer (`ROOM_NS = "colyseus.room"`), and tracks seat reservations & reconnection
//! tokens for the WebSocket relay in `ws.rs`.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lobby, Permission, Query, Value};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::random_text;
use crate::util::json::Json;

use super::ROOM_NS;
use super::protocol::error_json;

/// Process identifier returned in Colyseus seat reservations.
pub const PROCESS_ID: &str = "local";
/// Maximum number of local Colyseus rooms tracked concurrently.
const MAX_ROOMS: usize = 64;
/// Maximum number of seat reservations tracked per room.
const MAX_SEATS_PER_ROOM: usize = 64;
/// Default room capacity when unspecified by the client.
const DEFAULT_MAX_CLIENTS: usize = 16;
/// Maximum allowed room name or room ID length.
const MAX_ID_LEN: usize = 128;
/// Alphabet for Colyseus room/session IDs.
const ID_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";

/// Standard Colyseus matchmaker HTTP error codes.
const ERR_MATCHMAKE_NO_HANDLER: i32 = 4210;
const ERR_MATCHMAKE_INVALID_CRITERIA: i32 = 4211;
const ERR_MATCHMAKE_INVALID_ROOM_ID: i32 = 4212;
const ERR_MATCHMAKE_UNHANDLED: i32 = 4213;

#[derive(Clone)]
pub struct RoomRecord {
    pub room_id: String,
    pub name: String,
    pub max_clients: usize,
    pub locked: bool,
    pub private: bool,
    pub unlisted: bool,
    pub metadata_json: String,
    pub lan_lobby_id: Option<String>,
    pub seats: HashMap<String, String>, // session_id -> reconnection_token
    pub active_sessions: HashSet<String>,
}

#[derive(Default)]
struct RoomsState {
    rooms: HashMap<String, RoomRecord>,
}

fn state() -> &'static Mutex<RoomsState> {
    static STATE: OnceLock<Mutex<RoomsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("colyseus.rooms", RoomsState::default()))
}

fn clamp_id(s: &str) -> String {
    s.trim().chars().take(MAX_ID_LEN).collect()
}

fn gen_id(len: usize) -> String {
    random_text(len, ID_ALPHABET)
}

fn parse_max_clients(req: &Json) -> usize {
    req.get_u64("maxClients")
        .or_else(|| req.get_u64("max_clients"))
        .map(|n| (n as usize).clamp(1, MAX_SEATS_PER_ROOM))
        .unwrap_or(DEFAULT_MAX_CLIENTS)
}

fn room_listing_json(r: &RoomRecord) -> Json {
    let clients = r
        .active_sessions
        .len()
        .max(r.seats.len().min(r.max_clients));
    let metadata = Json::parse(&r.metadata_json).unwrap_or_else(|| Json::obj(Vec::new()));
    Json::obj(vec![
        ("clients", Json::u64(clients as u64)),
        ("maxClients", Json::u64(r.max_clients as u64)),
        ("locked", Json::Bool(r.locked)),
        ("private", Json::Bool(r.private)),
        ("unlisted", Json::Bool(r.unlisted)),
        ("metadata", metadata),
        ("processId", Json::str(PROCESS_ID)),
        ("roomId", Json::str(&r.room_id)),
        ("name", Json::str(&r.name)),
    ])
}

fn seat_reservation_json(room: &RoomRecord, session_id: &str, reconnection_token: &str) -> String {
    Json::obj(vec![
        ("room", room_listing_json(room)),
        ("roomId", Json::str(&room.room_id)),
        ("processId", Json::str(PROCESS_ID)),
        ("name", Json::str(&room.name)),
        ("sessionId", Json::str(session_id)),
        ("reconnectionToken", Json::str(reconnection_token)),
    ])
    .to_string()
}

fn lobby_str(lobby: &Lobby, key: &str) -> Option<String> {
    lobby.attrs.iter().find_map(|a| {
        if a.key == key {
            match &a.value {
                Value::Str(s) => Some(s.clone()),
                _ => None,
            }
        } else {
            None
        }
    })
}

fn publish_room_to_lan(room: &mut RoomRecord) {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    let mut lobby = Lobby::new(ROOM_NS);
    lobby.max_members = room.max_clients.clamp(1, MAX_SEATS_PER_ROOM) as u32;
    lobby.permission = if room.unlisted || room.private {
        Permission::InviteOnly
    } else {
        Permission::Public
    };
    lobby.attrs = vec![
        Attr {
            key: "name".to_string(),
            value: Value::Str(room.name.clone()),
            public: true,
        },
        Attr {
            key: "roomId".to_string(),
            value: Value::Str(room.room_id.clone()),
            public: true,
        },
        Attr {
            key: "metadata".to_string(),
            value: Value::Str(room.metadata_json.clone()),
            public: true,
        },
    ];
    if let Ok(created) = lan.create_lobby(lobby) {
        room.lan_lobby_id = Some(created.id);
    }
}

fn sync_remote_rooms(st: &mut RoomsState) {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    super::ws::ensure_pump();
    let sid = lan.search(Query::new(ROOM_NS));
    let waiter = super::ws::register_search_waiter(sid);
    let Ok(lobbies) = waiter.recv_timeout(Duration::from_millis(250)) else {
        return;
    };
    for lobby in lobbies {
        let Some(rid) = lobby_str(&lobby, "roomId") else {
            continue;
        };
        let rid = clamp_id(&rid);
        if rid.is_empty() || st.rooms.contains_key(&rid) || st.rooms.len() >= MAX_ROOMS {
            continue;
        }
        let name = lobby_str(&lobby, "name")
            .map(|s| clamp_id(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "default".to_string());
        let metadata_json = lobby_str(&lobby, "metadata").unwrap_or_else(|| "{}".to_string());
        st.rooms.insert(
            rid.clone(),
            RoomRecord {
                room_id: rid,
                name,
                max_clients: (lobby.max_members as usize).clamp(1, MAX_SEATS_PER_ROOM),
                locked: false,
                private: false,
                unlisted: false,
                metadata_json,
                lan_lobby_id: Some(lobby.id),
                seats: HashMap::new(),
                active_sessions: HashSet::new(),
            },
        );
    }
}

fn create_room_locked(
    st: &mut RoomsState,
    name: &str,
    req: &Json,
) -> Result<String, (u16, String)> {
    if st.rooms.len() >= MAX_ROOMS {
        return Err((
            503,
            error_json(ERR_MATCHMAKE_UNHANDLED, "room limit reached"),
        ));
    }
    let room_id = gen_id(9);
    let max_clients = parse_max_clients(req);
    let private = req.get_bool("private").unwrap_or(false);
    let unlisted = req.get_bool("unlisted").unwrap_or(false);
    let metadata_json = if !req.get("metadata").is_null() {
        req.get("metadata").to_string()
    } else {
        "{}".to_string()
    };
    let mut room = RoomRecord {
        room_id: room_id.clone(),
        name: name.to_string(),
        max_clients,
        locked: false,
        private,
        unlisted,
        metadata_json,
        lan_lobby_id: None,
        seats: HashMap::new(),
        active_sessions: HashSet::new(),
    };
    publish_room_to_lan(&mut room);
    st.rooms.insert(room_id.clone(), room);
    Ok(room_id)
}

fn reserve_seat_locked(room: &mut RoomRecord) -> Result<(String, String), (u16, String)> {
    if room.locked || room.seats.len() >= room.max_clients {
        return Err((
            409,
            error_json(ERR_MATCHMAKE_INVALID_CRITERIA, "room is locked or full"),
        ));
    }
    let session_id = gen_id(9);
    let token = gen_id(16);
    room.seats.insert(session_id.clone(), token.clone());
    Ok((session_id, token))
}

/// Validates (or registers for local convenience) a WebSocket room join and returns
/// the `reconnection_token` to send in `Protocol.JOIN_ROOM`.
pub fn claim_ws_seat(
    room_id: &str,
    session_id: &str,
    provided_token: Option<&str>,
) -> Option<String> {
    let rid = clamp_id(room_id);
    if rid.is_empty() {
        return None;
    }
    let sid = clamp_id(session_id);
    let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
    sync_remote_rooms(&mut st);

    let room = st.rooms.entry(rid.clone()).or_insert_with(|| RoomRecord {
        room_id: rid,
        name: "default".to_string(),
        max_clients: DEFAULT_MAX_CLIENTS,
        locked: false,
        private: false,
        unlisted: false,
        metadata_json: "{}".to_string(),
        lan_lobby_id: None,
        seats: HashMap::new(),
        active_sessions: HashSet::new(),
    });

    if !sid.is_empty()
        && let Some(expected) = room.seats.get(&sid)
    {
        if let Some(tok) = provided_token
            && !tok.is_empty()
            && tok != expected
        {
            return None;
        }
        let tok = expected.clone();
        room.active_sessions.insert(sid);
        return Some(tok);
    }

    if room.seats.len() >= MAX_SEATS_PER_ROOM {
        return None;
    }
    let final_sid = if sid.is_empty() { gen_id(9) } else { sid };
    let tok = provided_token
        .map(clamp_id)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| gen_id(16));
    room.seats.insert(final_sid.clone(), tok.clone());
    room.active_sessions.insert(final_sid);
    Some(tok)
}

/// Marks a WebSocket session as disconnected from `room_id`.
pub fn release_ws_seat(room_id: &str, session_id: &str) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
    if let Some(room) = st.rooms.get_mut(room_id) {
        room.active_sessions.remove(session_id);
    }
}

/// Handles `/matchmake/*` HTTP requests.
pub fn handle_matchmake(method: &str, clean_path: &str, body: &str) -> (u16, String) {
    let tail = clean_path
        .strip_prefix("/matchmake")
        .unwrap_or("")
        .trim_matches('/');
    let parts: Vec<&str> = tail.split('/').filter(|s| !s.is_empty()).collect();

    if method == "GET" {
        if parts.first().copied() == Some("health") {
            return (
                200,
                Json::obj(vec![("status", Json::str("ok"))]).to_string(),
            );
        }
        let filter_name = parts.first().map(|s| clamp_id(s)).filter(|s| !s.is_empty());
        let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
        sync_remote_rooms(&mut st);
        let mut keys: Vec<String> = st.rooms.keys().cloned().collect();
        keys.sort_unstable();
        let arr: Vec<Json> = keys
            .into_iter()
            .filter_map(|k| st.rooms.get(&k))
            .filter(|r| !r.private && !r.unlisted)
            .filter(|r| filter_name.as_deref().is_none_or(|want| r.name == want))
            .map(room_listing_json)
            .collect();
        return (200, Json::Arr(arr).to_string());
    }

    if method != "POST" {
        return (
            405,
            error_json(ERR_MATCHMAKE_UNHANDLED, "method not allowed"),
        );
    }

    let action = parts.first().copied().unwrap_or("");
    let target = parts.get(1).copied().map(clamp_id).unwrap_or_default();
    if target.is_empty() {
        return (
            400,
            error_json(ERR_MATCHMAKE_NO_HANDLER, "missing room name or id"),
        );
    }
    let req = Json::parse(body).unwrap_or_else(|| Json::obj(Vec::new()));

    let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
    sync_remote_rooms(&mut st);

    match action {
        "create" => {
            let room_id = match create_room_locked(&mut st, &target, &req) {
                Ok(id) => id,
                Err(e) => return e,
            };
            let Some(room) = st.rooms.get_mut(&room_id) else {
                return (500, error_json(ERR_MATCHMAKE_UNHANDLED, "room missing"));
            };
            let (sid, tok) = match reserve_seat_locked(room) {
                Ok(pair) => pair,
                Err(e) => return e,
            };
            (200, seat_reservation_json(room, &sid, &tok))
        }
        "joinOrCreate" => {
            let found_id = st
                .rooms
                .values()
                .find(|r| {
                    r.name == target && !r.locked && !r.private && r.seats.len() < r.max_clients
                })
                .map(|r| r.room_id.clone());
            let room_id = match found_id {
                Some(id) => id,
                None => match create_room_locked(&mut st, &target, &req) {
                    Ok(id) => id,
                    Err(e) => return e,
                },
            };
            let Some(room) = st.rooms.get_mut(&room_id) else {
                return (500, error_json(ERR_MATCHMAKE_UNHANDLED, "room missing"));
            };
            let (sid, tok) = match reserve_seat_locked(room) {
                Ok(pair) => pair,
                Err(e) => return e,
            };
            (200, seat_reservation_json(room, &sid, &tok))
        }
        "join" => {
            let Some(room_id) = st
                .rooms
                .values()
                .find(|r| {
                    r.name == target && !r.locked && !r.private && r.seats.len() < r.max_clients
                })
                .map(|r| r.room_id.clone())
            else {
                return (
                    404,
                    error_json(ERR_MATCHMAKE_INVALID_CRITERIA, "no available room"),
                );
            };
            let Some(room) = st.rooms.get_mut(&room_id) else {
                return (
                    404,
                    error_json(ERR_MATCHMAKE_INVALID_ROOM_ID, "room not found"),
                );
            };
            let (sid, tok) = match reserve_seat_locked(room) {
                Ok(pair) => pair,
                Err(e) => return e,
            };
            (200, seat_reservation_json(room, &sid, &tok))
        }
        "joinById" => {
            let Some(room) = st.rooms.get_mut(&target) else {
                return (
                    404,
                    error_json(ERR_MATCHMAKE_INVALID_ROOM_ID, "room not found"),
                );
            };
            let (sid, tok) = match reserve_seat_locked(room) {
                Ok(pair) => pair,
                Err(e) => return e,
            };
            (200, seat_reservation_json(room, &sid, &tok))
        }
        "reconnect" => {
            let req_token = req
                .get_str("reconnectionToken")
                .or_else(|| req.get_str("sessionId"))
                .map(clamp_id)
                .unwrap_or_default();
            let Some(room) = st.rooms.get_mut(&target) else {
                return (
                    404,
                    error_json(ERR_MATCHMAKE_INVALID_ROOM_ID, "room not found"),
                );
            };
            let matched = room
                .seats
                .iter()
                .find(|(sid, tok)| {
                    !req_token.is_empty() && (*sid == &req_token || *tok == &req_token)
                })
                .map(|(sid, tok)| (sid.clone(), tok.clone()));
            match matched {
                Some((sid, tok)) => (200, seat_reservation_json(room, &sid, &tok)),
                None => (
                    404,
                    error_json(ERR_MATCHMAKE_INVALID_ROOM_ID, "invalid reconnection token"),
                ),
            }
        }
        _ => (
            404,
            error_json(ERR_MATCHMAKE_NO_HANDLER, "unknown matchmaking action"),
        ),
    }
}
