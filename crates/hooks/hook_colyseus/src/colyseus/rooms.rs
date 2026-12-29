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
use peerparty_core::{Lobby, Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::random_text;
use crate::util::json::Json;

use super::ROOM_NS;
use super::protocol::{error_json, percent_decode_path};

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
        .map(|n| n.clamp(1, MAX_SEATS_PER_ROOM as u64) as usize)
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

fn publish_room_to_lan(room: &RoomRecord) -> Option<String> {
    let lan = crate::net::lan_if_started()?;
    let mut lobby = Lobby::new(ROOM_NS);
    lobby.max_members = room.max_clients.clamp(1, MAX_SEATS_PER_ROOM) as u32;
    lobby.permission = if room.unlisted || room.private {
        Permission::InviteOnly
    } else {
        Permission::Public
    };
    lobby.attrs = vec![
        crate::util::baas::pub_attr("name", &room.name),
        crate::util::baas::pub_attr("roomId", &room.room_id),
        crate::util::baas::pub_attr("metadata", &room.metadata_json),
    ];
    lan.create_lobby(lobby).ok().map(|created| created.id)
}

/// Queries LAN peers for published Colyseus rooms.
///
/// Must be called *without* holding `colyseus.rooms` so `ws::register_search_waiter`
/// (which acquires `colyseus.ws` at `LockLevel::SdkState`) never nests locks at the
/// same rank or holds `colyseus.rooms` across the search timeout.
fn fetch_remote_rooms() -> Vec<Lobby> {
    let Some(lan) = crate::net::lan_if_started() else {
        return Vec::new();
    };
    super::ws::ensure_pump();
    let sid = lan.search(Query::new(ROOM_NS));
    let waiter = super::ws::register_search_waiter(sid);
    waiter
        .recv_timeout(Duration::from_millis(250))
        .unwrap_or_default()
}

fn merge_remote_rooms(st: &mut RoomsState, lobbies: Vec<Lobby>) {
    for lobby in lobbies {
        let Some(rid) = crate::util::baas::attr_str(&lobby, "roomId") else {
            continue;
        };
        let rid = clamp_id(rid);
        if rid.is_empty() {
            continue;
        }
        let name = crate::util::baas::attr_str(&lobby, "name")
            .map(clamp_id)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "default".to_string());
        let metadata_json = crate::util::baas::attr_str(&lobby, "metadata")
            .unwrap_or("{}")
            .to_string();
        let max_clients = (lobby.max_members as usize).clamp(1, MAX_SEATS_PER_ROOM);
        if let Some(existing) = st.rooms.get_mut(&rid) {
            if existing.active_sessions.is_empty() && existing.seats.is_empty() {
                existing.name = name;
                existing.metadata_json = metadata_json;
                existing.max_clients = max_clients;
                existing.lan_lobby_id = Some(lobby.id);
            }
            continue;
        }
        if st.rooms.len() >= MAX_ROOMS {
            continue;
        }
        st.rooms.insert(
            rid.clone(),
            RoomRecord {
                room_id: rid,
                name,
                max_clients,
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
) -> Result<RoomRecord, (u16, String)> {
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
    const MAX_METADATA_JSON: usize = 8 * 1024;
    let metadata_json = if !req.get("metadata").is_null() {
        let s = req.get("metadata").to_string();
        if s.len() > MAX_METADATA_JSON {
            return Err((
                413,
                error_json(ERR_MATCHMAKE_INVALID_CRITERIA, "metadata too large"),
            ));
        }
        s
    } else {
        "{}".to_string()
    };
    let room = RoomRecord {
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
    st.rooms.insert(room_id, room.clone());
    Ok(room)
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

fn ensure_lan_room_membership(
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
            crate::log!("colyseus rooms: lan.join_by_id failed: {err:?}");
            false
        }
    }
}

fn join_lan_room(lan_lobby_id: Option<&str>) {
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

/// Returns whether `peer` is a current member or owner of the LAN lobby mapped to `room_id`.
pub(super) fn is_lan_peer_in_room(
    lan: &peerparty_core::Lan,
    room_id: &str,
    peer: peerparty_core::PeerId,
) -> bool {
    let rid = clamp_id(room_id);
    if rid.is_empty() {
        return false;
    }
    let lobby_id = {
        let st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
        st.rooms.get(&rid).and_then(|r| r.lan_lobby_id.clone())
    };
    let Some(lobby_id) = lobby_id else {
        return false;
    };
    let Some(lobby) = lan.lobby(&lobby_id) else {
        return false;
    };
    lobby.owner == peer || lobby.members.iter().any(|m| m.id == peer)
}

/// Validates (or registers for local convenience) a WebSocket room join and returns
/// `(session_id, reconnection_token)` to track the connection and send in `Protocol.JOIN_ROOM`.
pub fn claim_ws_seat(
    room_id: &str,
    session_id: &str,
    provided_token: Option<&str>,
) -> Option<(String, String)> {
    let rid = clamp_id(room_id);
    if rid.is_empty() {
        return None;
    }
    let sid = clamp_id(session_id);
    let remote = fetch_remote_rooms();
    let claimed = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
        merge_remote_rooms(&mut st, remote);

        let at_cap = st.rooms.len() >= MAX_ROOMS;
        let room = match st.rooms.entry(rid.clone()) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => {
                if at_cap {
                    return None;
                }
                v.insert(RoomRecord {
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
                })
            }
        };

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
            room.active_sessions.insert(sid.clone());
            Some((sid, tok, room.lan_lobby_id.clone()))
        } else if let Some(tok) = provided_token.map(clamp_id).filter(|s| !s.is_empty())
            && let Some((existing_sid, existing_tok)) = room
                .seats
                .iter()
                .find(|(_, expected)| **expected == tok)
                .map(|(s, t)| (s.clone(), t.clone()))
        {
            room.active_sessions.insert(existing_sid.clone());
            Some((existing_sid, existing_tok, room.lan_lobby_id.clone()))
        } else if room.locked
            || room.seats.len() >= room.max_clients
            || room.seats.len() >= MAX_SEATS_PER_ROOM
        {
            None
        } else {
            let final_sid = if sid.is_empty() { gen_id(9) } else { sid };
            let tok = provided_token
                .map(clamp_id)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| gen_id(16));
            room.seats.insert(final_sid.clone(), tok.clone());
            room.active_sessions.insert(final_sid.clone());
            Some((final_sid, tok, room.lan_lobby_id.clone()))
        }
    };
    let (final_sid, tok, lan_id) = claimed?;
    join_lan_room(lan_id.as_deref());
    Some((final_sid, tok))
}

/// Marks a WebSocket session as disconnected from `room_id`.
///
/// When `consented` is true (client sent `Protocol.LEAVE_ROOM`), the seat reservation
/// is freed and an empty room is removed; when false (network drop), the seat stays
/// reserved so `/matchmake/reconnect/{roomId}` can reclaim it.
pub fn release_ws_seat(room_id: &str, session_id: &str, consented: bool) {
    let rid = clamp_id(room_id);
    let sid = clamp_id(session_id);
    if rid.is_empty() || sid.is_empty() {
        return;
    }
    let leave_lobby = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
        let remove_room = if let Some(room) = st.rooms.get_mut(&rid) {
            room.active_sessions.remove(&sid);
            if consented {
                room.seats.remove(&sid);
            }
            consented && room.active_sessions.is_empty() && room.seats.is_empty()
        } else {
            false
        };
        if remove_room {
            st.rooms.remove(&rid).and_then(|r| r.lan_lobby_id)
        } else {
            None
        }
    };
    if let Some(lobby_id) = leave_lobby
        && let Some(lan) = crate::net::lan_if_started()
    {
        let _ = lan.leave(&lobby_id);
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
        let filter_name = parts
            .first()
            .map(|s| clamp_id(&percent_decode_path(s)))
            .filter(|s| !s.is_empty());
        let remote = fetch_remote_rooms();
        let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
        merge_remote_rooms(&mut st, remote);
        let mut rooms: Vec<(&str, &RoomRecord)> = st
            .rooms
            .iter()
            .filter(|(_, r)| !r.private && !r.unlisted)
            .filter(|(_, r)| filter_name.as_deref().is_none_or(|want| r.name == want))
            .map(|(k, r)| (k.as_str(), r))
            .collect();
        rooms.sort_unstable_by_key(|(k, _)| *k);
        let arr: Vec<Json> = rooms
            .into_iter()
            .map(|(_, r)| room_listing_json(r))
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
    let target = parts
        .get(1)
        .copied()
        .map(|s| clamp_id(&percent_decode_path(s)))
        .unwrap_or_default();
    if target.is_empty() {
        return (
            400,
            error_json(ERR_MATCHMAKE_NO_HANDLER, "missing room name or id"),
        );
    }
    let req = Json::parse(body).unwrap_or_else(|| Json::obj(Vec::new()));

    let remote = if action == "create" {
        Vec::new()
    } else {
        fetch_remote_rooms()
    };
    let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
    merge_remote_rooms(&mut st, remote);

    let find_open_room = |st: &RoomsState| {
        st.rooms
            .values()
            .find(|r| r.name == target && !r.locked && !r.private && r.seats.len() < r.max_clients)
            .map(|r| r.room_id.clone())
    };
    let reserve_and_respond = |st: &mut RoomsState, room_id: &str, missing: (u16, String)| {
        let Some(room) = st.rooms.get_mut(room_id) else {
            return (missing, None);
        };
        let (sid, tok) = match reserve_seat_locked(room) {
            Ok(pair) => pair,
            Err(e) => return (e, None),
        };
        let lan_id = room.lan_lobby_id.clone();
        ((200, seat_reservation_json(room, &sid, &tok)), lan_id)
    };

    match action {
        "create" => {
            let created = match create_room_locked(&mut st, &target, &req) {
                Ok(r) => r,
                Err(e) => return e,
            };
            let room_id = created.room_id.clone();
            let (resp, _) = reserve_and_respond(
                &mut st,
                &room_id,
                (500, error_json(ERR_MATCHMAKE_UNHANDLED, "room missing")),
            );
            drop(st);
            if let Some(lan_id) = publish_room_to_lan(&created) {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
                if let Some(r) = st.rooms.get_mut(&room_id) {
                    r.lan_lobby_id = Some(lan_id);
                } else {
                    drop(st);
                    if let Some(lan) = crate::net::lan_if_started() {
                        let _ = lan.leave(&lan_id);
                    }
                }
            }
            resp
        }
        "joinOrCreate" => {
            let (room_id, created_for_lan) = match find_open_room(&st) {
                Some(id) => (id, None),
                None => match create_room_locked(&mut st, &target, &req) {
                    Ok(r) => {
                        let id = r.room_id.clone();
                        (id, Some(r))
                    }
                    Err(e) => return e,
                },
            };
            let (resp, existing_lan_id) = reserve_and_respond(
                &mut st,
                &room_id,
                (500, error_json(ERR_MATCHMAKE_UNHANDLED, "room missing")),
            );
            drop(st);
            if let Some(created) = created_for_lan {
                if let Some(lan_id) = publish_room_to_lan(&created) {
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
                    if let Some(r) = st.rooms.get_mut(&room_id) {
                        r.lan_lobby_id = Some(lan_id);
                    } else {
                        drop(st);
                        if let Some(lan) = crate::net::lan_if_started() {
                            let _ = lan.leave(&lan_id);
                        }
                    }
                }
            } else if resp.0 == 200 {
                join_lan_room(existing_lan_id.as_deref());
            }
            resp
        }
        "join" => {
            let Some(room_id) = find_open_room(&st) else {
                return (
                    404,
                    error_json(ERR_MATCHMAKE_INVALID_CRITERIA, "no available room"),
                );
            };
            let (resp, lan_id) = reserve_and_respond(
                &mut st,
                &room_id,
                (
                    404,
                    error_json(ERR_MATCHMAKE_INVALID_ROOM_ID, "room not found"),
                ),
            );
            drop(st);
            if resp.0 == 200 {
                join_lan_room(lan_id.as_deref());
            }
            resp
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
            let lan_id = room.lan_lobby_id.clone();
            let resp = (200, seat_reservation_json(room, &sid, &tok));
            drop(st);
            join_lan_room(lan_id.as_deref());
            resp
        }
        "reconnect" => {
            let req_token = req
                .get_str("reconnectionToken")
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
                .find(|(_, tok)| !req_token.is_empty() && *tok == &req_token)
                .map(|(sid, tok)| (sid.clone(), tok.clone()));
            match matched {
                Some((sid, tok)) => {
                    let lan_id = room.lan_lobby_id.clone();
                    let resp = (200, seat_reservation_json(room, &sid, &tok));
                    drop(st);
                    join_lan_room(lan_id.as_deref());
                    resp
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_max_clients_clamps_large_u64_without_truncation() {
        let huge = Json::parse(r#"{"maxClients":4294967296}"#).expect("json");
        assert_eq!(parse_max_clients(&huge), MAX_SEATS_PER_ROOM);
        let zero = Json::parse(r#"{"maxClients":0}"#).expect("json");
        assert_eq!(parse_max_clients(&zero), 1);
    }

    #[test]
    fn ws_seat_enforces_max_clients_and_consented_leave_frees_room() {
        let _guard = crate::colyseus::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (code, body) = handle_matchmake(
            "POST",
            "/matchmake/create/cap%20room",
            r#"{"maxClients":1}"#,
        );
        assert_eq!(code, 200);
        let seat = Json::parse(&body).expect("seat json");
        assert_eq!(seat.get_str("name"), Some("cap room"));
        let rid = seat.get_str("roomId").expect("roomId").to_string();
        let sid = seat.get_str("sessionId").expect("sessionId").to_string();
        let tok = seat
            .get_str("reconnectionToken")
            .expect("reconnectionToken")
            .to_string();

        // A second ad-hoc WS client must be rejected because maxClients == 1.
        assert!(claim_ws_seat(&rid, "intruder", None).is_none());

        // The reserved session can claim its seat by token alone even when full.
        let claimed_by_tok = claim_ws_seat(&rid, "", Some(&tok)).expect("token-only seat");
        assert_eq!(claimed_by_tok, (sid.clone(), tok.clone()));

        // The reserved session can claim its seat and survive an unconsented drop.
        let claimed = claim_ws_seat(&rid, &sid, Some(&tok)).expect("reserved seat");
        assert_eq!(claimed, (sid.clone(), tok.clone()));
        release_ws_seat(&rid, &sid, false);
        let (rc, _) = handle_matchmake(
            "POST",
            &format!("/matchmake/reconnect/{rid}"),
            &format!(r#"{{"reconnectionToken":"{tok}"}}"#),
        );
        assert_eq!(rc, 200);

        // Consented leave frees the seat and removes the empty room.
        release_ws_seat(&rid, &sid, true);
        let (rc2, _) = handle_matchmake(
            "POST",
            &format!("/matchmake/reconnect/{rid}"),
            &format!(r#"{{"reconnectionToken":"{tok}"}}"#),
        );
        assert_eq!(rc2, 404);
    }

    #[test]
    fn listing_filters_private_and_sorts_by_room_id() {
        let _guard = crate::colyseus::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut created = Vec::new();
        for (name, extra) in [
            ("r119_alpha", ""),
            ("r119_alpha", r#","private":true"#),
            ("r119_beta", ""),
        ] {
            let body = format!(r#"{{"maxClients":2{extra}}}"#);
            let (code, resp) =
                handle_matchmake("POST", &format!("/matchmake/create/{name}"), &body);
            assert_eq!(code, 200);
            let Some(seat) = Json::parse(&resp) else {
                panic!("create response must be valid JSON");
            };
            let (Some(rid), Some(sid)) = (seat.get_str("roomId"), seat.get_str("sessionId")) else {
                panic!("create response must include roomId and sessionId");
            };
            created.push((rid.to_string(), sid.to_string()));
        }

        let (code, list_body) = handle_matchmake("GET", "/matchmake/r119_alpha", "");
        assert_eq!(code, 200);
        let Some(list) = Json::parse(&list_body) else {
            panic!("list response must be valid JSON");
        };
        let rows = list.as_arr();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get_str("name"), Some("r119_alpha"));
        assert_eq!(rows[0].get_str("roomId"), Some(created[0].0.as_str()));

        let (all_code, all_body) = handle_matchmake("GET", "/matchmake", "");
        assert_eq!(all_code, 200);
        let Some(all) = Json::parse(&all_body) else {
            panic!("full list response must be valid JSON");
        };
        let ids: Vec<&str> = all
            .as_arr()
            .iter()
            .filter_map(|r| r.get_str("roomId"))
            .collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(ids, sorted);

        for (rid, sid) in created {
            release_ws_seat(&rid, &sid, true);
        }
    }

    #[test]
    fn claim_ws_seat_caps_new_rooms_while_allowing_existing_room() {
        let _guard = crate::colyseus::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut inserted = Vec::new();
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
            let mut i = 0usize;
            while st.rooms.len() < MAX_ROOMS {
                let rid = format!("cap-fill-room-{i}");
                i += 1;
                if st.rooms.contains_key(&rid) {
                    continue;
                }
                st.rooms.insert(
                    rid.clone(),
                    RoomRecord {
                        room_id: rid.clone(),
                        name: "fill".to_string(),
                        max_clients: DEFAULT_MAX_CLIENTS,
                        locked: false,
                        private: false,
                        unlisted: false,
                        metadata_json: "{}".to_string(),
                        lan_lobby_id: None,
                        seats: HashMap::new(),
                        active_sessions: HashSet::new(),
                    },
                );
                inserted.push(rid);
            }
        }
        let existing_rid = inserted.first().cloned();
        assert!(claim_ws_seat("cap-overflow-room", "s-new", None).is_none());
        if let Some(ref rid) = existing_rid {
            assert!(claim_ws_seat(rid, "s-existing", None).is_some());
        }
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.rooms");
            for rid in &inserted {
                st.rooms.remove(rid);
            }
        }
    }

    #[test]
    fn ensure_lan_room_membership_handles_owner_cached_and_errors() {
        let mut called = false;
        assert!(ensure_lan_room_membership(true, false, || {
            called = true;
            Ok(())
        }));
        assert!(!called);

        assert!(ensure_lan_room_membership(false, true, || {
            called = true;
            Ok(())
        }));
        assert!(!called);

        assert!(ensure_lan_room_membership(false, false, || {
            called = true;
            Ok(())
        }));
        assert!(called);

        assert!(ensure_lan_room_membership(false, false, || {
            Err(peerparty_core::LobbyError::AlreadyIn)
        }));
        assert!(!ensure_lan_room_membership(false, false, || {
            Err(peerparty_core::LobbyError::NotFound)
        }));
    }

    #[test]
    fn merge_remote_rooms_stores_lan_lobby_id_for_join() {
        let mut st = RoomsState::default();
        let mut lobby = Lobby::new(ROOM_NS);
        lobby.id = "col-lan-123".to_string();
        lobby.max_members = 4;
        lobby.attrs = vec![
            crate::util::baas::pub_attr("roomId", "remote-r1"),
            crate::util::baas::pub_attr("name", "coop"),
        ];
        merge_remote_rooms(&mut st, vec![lobby]);
        let rec = st.rooms.get("remote-r1").expect("remote room merged");
        assert_eq!(rec.lan_lobby_id.as_deref(), Some("col-lan-123"));
        assert_eq!(rec.max_clients, 4);
    }
}
