//! coherence 2.x Lobbies, Matchmaking (recursive `LobbyFilter`, attribute indexing &
//! aggregation, slot reservations, invites, chat, `/play` -> Room launch), Friends,
//! and Presence over PeerParty's LAN engine.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lobby, PeerId, Permission, Query, Value};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{random_text, uuid};
use crate::util::json::Json;

use super::auth::{error_json, local_identity, peer_from_player_id, player_id_of, unix_secs};
use super::rooms::{self, DEFAULT_REGION, RoomRecord, room_to_json};
use super::{CHAT_SOCK, INVITE_SOCK, LOBBY_NS, SIG_SOCK, ws};

/// Alphabet for 6-character lobby join codes.
const JOIN_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// Bounds on untrusted lobby inputs.
const MAX_LOBBIES: usize = 64;
const MAX_ATTRS_PER_ENTITY: usize = 64;
const MAX_RESERVATIONS: usize = 32;
const MAX_INVITE_TOKENS: usize = 64;
const MAX_CHAT_LEN: usize = 1024;
const MAX_FILTER_DEPTH: usize = 12;
const SEARCH_WAIT: Duration = Duration::from_millis(250);

#[derive(Clone, Debug)]
pub struct CloudAttr {
    pub key: String,
    pub val: Json,
    pub is_public: Option<bool>,
    pub idx: Option<String>,
    pub aggr: Option<String>,
}

impl CloudAttr {
    fn from_json(j: &Json) -> Option<Self> {
        let key = j.get_str("key")?.to_string();
        if key.is_empty() || key.len() > 64 {
            return None;
        }
        Some(Self {
            key,
            val: j.get("val").clone(),
            is_public: j.get_bool("pub"),
            idx: j.get_str("idx").map(String::from),
            aggr: j.get_str("aggr").map(String::from),
        })
    }

    fn to_json(&self) -> Json {
        let mut fields = vec![("key", Json::str(&self.key)), ("val", self.val.clone())];
        if let Some(p) = self.is_public {
            fields.push(("pub", Json::Bool(p)));
        }
        if let Some(ref idx) = self.idx {
            fields.push(("idx", Json::str(idx)));
        }
        if let Some(ref aggr) = self.aggr {
            fields.push(("aggr", Json::str(aggr)));
        }
        Json::obj(fields)
    }
}

#[derive(Clone, Debug)]
pub struct LobbyPlayerRec {
    pub player_id: String,
    pub username: String,
    pub display_name: String,
    pub avatar_url: String,
    pub attributes: Vec<CloudAttr>,
}

impl LobbyPlayerRec {
    fn to_json(&self) -> Json {
        Json::obj(vec![
            ("player_id", Json::str(&self.player_id)),
            ("username", Json::str(&self.username)),
            ("display_name", Json::str(&self.display_name)),
            ("avatar_url", Json::str(&self.avatar_url)),
            (
                "attributes",
                Json::Arr(self.attributes.iter().map(CloudAttr::to_json).collect()),
            ),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct ReservationRec {
    pub player_id: String,
    pub expires_at: i64,
}

impl ReservationRec {
    fn to_json(&self) -> Json {
        Json::obj(vec![
            ("player_id", Json::str(&self.player_id)),
            ("expires_at", Json::int(self.expires_at)),
        ])
    }
}

#[derive(Clone)]
pub struct LobbyRec {
    pub id: String,
    pub name: String,
    pub region: String,
    pub tag: String,
    pub max_players: i32,
    pub closed: bool,
    pub unlisted: bool,
    pub is_private: bool,
    pub secret: String,
    pub invite_permissions: String,
    pub join_code: String,
    pub hide_from_presence: bool,
    pub max_reservations_per_req: i32,
    pub max_reservation_timeout_secs: i64,
    pub owner_id: String,
    pub sim_slug: String,
    pub room: Option<RoomRecord>,
    pub players: Vec<LobbyPlayerRec>,
    pub attributes: Vec<CloudAttr>,
    pub reservations: Vec<ReservationRec>,
    pub created_at: i64,
    pub lan_lobby_id: Option<String>,
}

impl LobbyRec {
    fn prune_expired_reservations(&mut self) -> bool {
        let now = unix_secs();
        let before = self.reservations.len();
        self.reservations.retain(|r| r.expires_at > now);
        self.reservations.len() != before
    }

    fn occupied_slots(&self) -> i32 {
        self.players.len() as i32 + self.reservations.len() as i32
    }

    fn available_slots(&self) -> i32 {
        (self.max_players - self.occupied_slots()).max(0)
    }

    fn to_json(&self, include_join_code: bool) -> Json {
        let room_id = self.room.as_ref().map_or(0i64, |r| r.unique_id as i64);
        let room_json = self
            .room
            .as_ref()
            .map_or(Json::Null, |r| room_to_json(r, false));
        let mut fields = vec![
            ("id", Json::str(&self.id)),
            ("name", Json::str(&self.name)),
            ("region", Json::str(&self.region)),
            ("tag", Json::str(&self.tag)),
            ("max_players", Json::int(i64::from(self.max_players))),
            ("closed", Json::Bool(self.closed)),
            ("unlisted", Json::Bool(self.unlisted)),
            ("private", Json::Bool(self.is_private)),
            ("invite_permissions", Json::str(&self.invite_permissions)),
            ("hide_from_presence", Json::Bool(self.hide_from_presence)),
            (
                "join_reservations",
                Json::obj(vec![
                    (
                        "max_slots",
                        Json::int(i64::from(self.max_reservations_per_req)),
                    ),
                    (
                        "timeout_seconds",
                        Json::int(self.max_reservation_timeout_secs),
                    ),
                ]),
            ),
            ("owner_id", Json::str(&self.owner_id)),
            ("sim_slug", Json::str(&self.sim_slug)),
            ("room_id", Json::int(room_id)),
            ("room", room_json),
            (
                "players",
                Json::Arr(self.players.iter().map(LobbyPlayerRec::to_json).collect()),
            ),
            (
                "attributes",
                Json::Arr(self.attributes.iter().map(CloudAttr::to_json).collect()),
            ),
            (
                "reservations",
                Json::Arr(
                    self.reservations
                        .iter()
                        .map(ReservationRec::to_json)
                        .collect(),
                ),
            ),
            ("created_at", Json::int(self.created_at)),
        ];
        if include_join_code {
            fields.push(("join_code", Json::str(&self.join_code)));
        }
        Json::obj(fields)
    }
}

#[derive(Default)]
struct LobbiesState {
    lobbies: HashMap<String, LobbyRec>,
    invite_tokens: HashMap<String, String>, // token -> lobby_id
    local_presence: String,
    appear_offline: bool,
    peer_presence: HashMap<String, (String, bool)>, // player_id -> (presence, online)
}

fn state() -> &'static Mutex<LobbiesState> {
    static STATE: OnceLock<Mutex<LobbiesState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("coherence.lobbies", LobbiesState::default()))
}

/// Returns the IDs of all lobbies the local player is currently a member of.
pub fn local_lobby_ids() -> Vec<String> {
    let (pid, _) = local_identity();
    let st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
    st.lobbies
        .values()
        .filter(|l| !l.hide_from_presence && l.players.iter().any(|p| p.player_id == pid))
        .map(|l| l.id.clone())
        .collect()
}

fn publish_lobby_to_lan(rec: &mut LobbyRec) {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    let mut lob = Lobby::new(LOBBY_NS);
    lob.id = rec.id.clone();
    lob.max_members = rec.max_players.clamp(1, 100) as u32;
    lob.permission = if rec.unlisted || rec.closed {
        Permission::InviteOnly
    } else {
        Permission::Public
    };
    lob.attrs = vec![
        Attr {
            key: "coh_lobby".to_string(),
            value: Value::Str(rec.to_json(true).to_string()),
            public: true,
        },
        Attr {
            key: "coh_code".to_string(),
            value: Value::Str(rec.join_code.clone()),
            public: true,
        },
    ];
    if let Some(existing_id) = rec.lan_lobby_id.as_deref() {
        let _ = lan.update(existing_id, Some(&lob), &[], &[]);
    } else if let Ok(created) = lan.create_lobby(lob) {
        rec.lan_lobby_id = Some(created.id);
    }
}

fn lobby_from_lan(lobby: &Lobby) -> Option<LobbyRec> {
    let raw = lobby
        .attrs
        .iter()
        .find(|a| a.key == "coh_lobby")
        .map(|a| a.value.text())?;
    let j = Json::parse(&raw)?;
    let id = j.get_str("id")?.to_string();
    let players: Vec<LobbyPlayerRec> = j
        .get("players")
        .as_arr()
        .iter()
        .filter_map(|p| {
            let pid = p.get_str("player_id")?.to_string();
            let attrs = p
                .get("attributes")
                .as_arr()
                .iter()
                .filter_map(CloudAttr::from_json)
                .take(MAX_ATTRS_PER_ENTITY)
                .collect();
            Some(LobbyPlayerRec {
                player_id: pid,
                username: p.get_str("username").unwrap_or("").to_string(),
                display_name: p.get_str("display_name").unwrap_or("").to_string(),
                avatar_url: p.get_str("avatar_url").unwrap_or("").to_string(),
                attributes: attrs,
            })
        })
        .collect();
    let attributes: Vec<CloudAttr> = j
        .get("attributes")
        .as_arr()
        .iter()
        .filter_map(CloudAttr::from_json)
        .take(MAX_ATTRS_PER_ENTITY)
        .collect();
    let reservations: Vec<ReservationRec> = j
        .get("reservations")
        .as_arr()
        .iter()
        .filter_map(|r| {
            Some(ReservationRec {
                player_id: r.get_str("player_id")?.to_string(),
                expires_at: r.get("expires_at").as_i64().unwrap_or(0),
            })
        })
        .take(MAX_RESERVATIONS)
        .collect();
    Some(LobbyRec {
        id,
        name: j.get_str("name").unwrap_or("").to_string(),
        region: j.get_str("region").unwrap_or(DEFAULT_REGION).to_string(),
        tag: j.get_str("tag").unwrap_or("").to_string(),
        max_players: j.get("max_players").as_i64().unwrap_or(8).clamp(1, 100) as i32,
        closed: j.get_bool("closed").unwrap_or(false),
        unlisted: j.get_bool("unlisted").unwrap_or(false),
        is_private: j.get_bool("private").unwrap_or(false),
        secret: String::new(),
        invite_permissions: j
            .get_str("invite_permissions")
            .unwrap_or("owner")
            .to_string(),
        join_code: j.get_str("join_code").unwrap_or("").to_string(),
        hide_from_presence: j.get_bool("hide_from_presence").unwrap_or(false),
        max_reservations_per_req: j
            .get("join_reservations")
            .get("max_slots")
            .as_i64()
            .unwrap_or(0) as i32,
        max_reservation_timeout_secs: j
            .get("join_reservations")
            .get("timeout_seconds")
            .as_i64()
            .unwrap_or(30),
        owner_id: j.get_str("owner_id").unwrap_or("").to_string(),
        sim_slug: j.get_str("sim_slug").unwrap_or("").to_string(),
        room: None,
        players,
        attributes,
        reservations,
        created_at: j.get("created_at").as_i64().unwrap_or(0),
        lan_lobby_id: Some(lobby.id.clone()),
    })
}

fn discover_all_lobbies() -> Vec<LobbyRec> {
    let mut by_id: HashMap<String, LobbyRec> = HashMap::new();
    if let Some(lan) = crate::net::lan_if_started() {
        let sid = lan.search(Query::new(LOBBY_NS));
        let waiter = ws::register_search_waiter(sid);
        if let Ok(found) = waiter.recv_timeout(SEARCH_WAIT) {
            for l in found {
                if let Some(mut rec) = lobby_from_lan(&l) {
                    rec.prune_expired_reservations();
                    by_id.insert(rec.id.clone(), rec);
                }
            }
        }
    }
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        for (id, rec) in &mut st.lobbies {
            rec.prune_expired_reservations();
            by_id.insert(id.clone(), rec.clone());
        }
    }
    by_id.into_values().collect()
}

/// Evaluates an aggregated numeric index (`sum`, `avg`, `min`, `max`, `owner`) across
/// lobby players for a given index name (e.g., `int1`, `n1`, or attribute key).
fn resolve_lobby_field(lobby: &LobbyRec, key: &str) -> Option<Json> {
    match key {
        "region" => Some(Json::str(&lobby.region)),
        "tag" => Some(Json::str(&lobby.tag)),
        "name" => Some(Json::str(&lobby.name)),
        "owner_id" => Some(Json::str(&lobby.owner_id)),
        "max_players" => Some(Json::int(i64::from(lobby.max_players))),
        "player_count" | "players" => Some(Json::int(lobby.players.len() as i64)),
        "available_slots" => Some(Json::int(i64::from(lobby.available_slots()))),
        "created_at" => Some(Json::int(lobby.created_at)),
        _ => {
            if let Some(attr) = lobby
                .attributes
                .iter()
                .find(|a| a.key == key || a.idx.as_deref() == Some(key))
            {
                return Some(attr.val.clone());
            }
            // Aggregate player indexed attributes if present.
            let mut vals: Vec<(bool, i64, Option<&str>)> = Vec::new();
            for p in &lobby.players {
                if let Some(a) = p
                    .attributes
                    .iter()
                    .find(|a| a.key == key || a.idx.as_deref() == Some(key))
                    && let Some(n) = a.val.as_i64()
                {
                    vals.push((p.player_id == lobby.owner_id, n, a.aggr.as_deref()));
                }
            }
            if vals.is_empty() {
                return None;
            }
            let aggr = vals.iter().find_map(|(_, _, a)| *a).unwrap_or("sum");
            let result = match aggr {
                "min" => vals.iter().map(|(_, n, _)| *n).min().unwrap_or(0),
                "max" => vals.iter().map(|(_, n, _)| *n).max().unwrap_or(0),
                "avg" => {
                    let sum: i64 = vals
                        .iter()
                        .fold(0i64, |acc, (_, n, _)| acc.saturating_add(*n));
                    sum / (vals.len() as i64).max(1)
                }
                "owner" => vals
                    .iter()
                    .find(|(is_owner, _, _)| *is_owner)
                    .map(|(_, n, _)| *n)
                    .unwrap_or(vals[0].1),
                _ => vals
                    .iter()
                    .fold(0i64, |acc, (_, n, _)| acc.saturating_add(*n)),
            };
            Some(Json::int(result))
        }
    }
}

fn json_cmp_eq(a: &Json, b: &Json) -> bool {
    if let (Some(sa), Some(sb)) = (a.as_str(), b.as_str()) {
        return sa == sb;
    }
    if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) {
        return (fa - fb).abs() < f64::EPSILON;
    }
    a == b
}

/// Recursively evaluates a coherence `LobbyFilter` JSON tree against `lobby`.
pub fn eval_filter(lobby: &LobbyRec, filter: &Json, depth: usize) -> bool {
    if depth > MAX_FILTER_DEPTH || filter.is_null() {
        return true;
    }
    let Some(op) = filter.get_str("op") else {
        return true;
    };
    let values = filter.get("value").as_arr();
    if op.eq_ignore_ascii_case("and") {
        return values.iter().all(|sub| eval_filter(lobby, sub, depth + 1));
    }
    if op.eq_ignore_ascii_case("or") {
        return values.is_empty() || values.iter().any(|sub| eval_filter(lobby, sub, depth + 1));
    }
    let Some(key) = filter.get_str("key") else {
        return true;
    };
    let Some(actual) = resolve_lobby_field(lobby, key) else {
        return matches!(op, "!=" | "ne");
    };
    let Some(first) = values.first() else {
        return true;
    };
    match op {
        "=" | "eq" => json_cmp_eq(&actual, first),
        "!=" | "ne" => !json_cmp_eq(&actual, first),
        "<" | "lt" => actual
            .as_f64()
            .zip(first.as_f64())
            .is_some_and(|(a, b)| a < b),
        "<=" | "lte" => actual
            .as_f64()
            .zip(first.as_f64())
            .is_some_and(|(a, b)| a <= b),
        ">" | "gt" => actual
            .as_f64()
            .zip(first.as_f64())
            .is_some_and(|(a, b)| a > b),
        ">=" | "gte" => actual
            .as_f64()
            .zip(first.as_f64())
            .is_some_and(|(a, b)| a >= b),
        "any" => values.iter().any(|v| json_cmp_eq(&actual, v)),
        "between" => {
            if let (Some(a), Some(lo), Some(hi)) = (
                actual.as_f64(),
                values.first().and_then(Json::as_f64),
                values.get(1).and_then(Json::as_f64),
            ) {
                a >= lo && a <= hi
            } else {
                false
            }
        }
        _ => true,
    }
}

fn parse_attrs(arr: &[Json]) -> Vec<CloudAttr> {
    arr.iter()
        .filter_map(CloudAttr::from_json)
        .take(MAX_ATTRS_PER_ENTITY)
        .collect()
}

fn apply_attr_patch(existing: &mut Vec<CloudAttr>, updates: &[Json]) {
    for item in updates {
        let Some(key) = item.get_str("key") else {
            continue;
        };
        if item.get("val").is_null() {
            existing.retain(|a| a.key != key);
        } else if let Some(parsed) = CloudAttr::from_json(item) {
            if let Some(slot) = existing.iter_mut().find(|a| a.key == parsed.key) {
                *slot = parsed;
            } else if existing.len() < MAX_ATTRS_PER_ENTITY {
                existing.push(parsed);
            }
        }
    }
}

fn create_lobby_internal(req: &Json) -> LobbyRec {
    let (pid, display_name) = local_identity();
    let id = uuid();
    let region = req
        .get_str("region")
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REGION)
        .to_string();
    let max_players = req.get("max_players").as_i64().unwrap_or(8).clamp(1, 100) as i32;
    let join_code = req
        .get_str("join_code")
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| random_text(6, JOIN_CODE_ALPHABET));
    let secret = req.get_str("secret").unwrap_or("").to_string();
    let is_private = req.get_bool("private").unwrap_or(!secret.is_empty());
    let unlisted = req.get_bool("unlisted").unwrap_or(false);
    let hide_from_presence = req.get_bool("hide_from_presence").unwrap_or(false);
    let invite_permissions = req
        .get_str("invite_permissions")
        .filter(|s| *s == "members" || *s == "owner")
        .unwrap_or("owner")
        .to_string();
    let max_res = req
        .get("join_reservations")
        .get("max_slots")
        .as_i64()
        .unwrap_or(0)
        .clamp(0, 32) as i32;
    let res_timeout = req
        .get("join_reservations")
        .get("timeout_seconds")
        .as_i64()
        .unwrap_or(30)
        .clamp(5, 300);

    let now = unix_secs();
    let mut reservations = Vec::new();
    for r in req.get("reservations").as_arr() {
        if reservations.len() >= MAX_RESERVATIONS {
            break;
        }
        if let Some(rpid) = r.as_str().or_else(|| r.get_str("player_id"))
            && rpid != pid
        {
            reservations.push(ReservationRec {
                player_id: rpid.to_string(),
                expires_at: now + res_timeout,
            });
        }
    }

    let owner = LobbyPlayerRec {
        player_id: pid.clone(),
        username: display_name.clone(),
        display_name,
        avatar_url: String::new(),
        attributes: parse_attrs(req.get("player_attributes").as_arr()),
    };

    let mut rec = LobbyRec {
        id: id.clone(),
        name: req
            .get_str("name")
            .unwrap_or("LAN Lobby")
            .chars()
            .take(64)
            .collect(),
        region,
        tag: req.get_str("tag").unwrap_or("").chars().take(16).collect(),
        max_players,
        closed: false,
        unlisted,
        is_private,
        secret,
        invite_permissions,
        join_code,
        hide_from_presence,
        max_reservations_per_req: max_res,
        max_reservation_timeout_secs: res_timeout,
        owner_id: pid,
        sim_slug: req.get_str("sim_slug").unwrap_or("").to_string(),
        room: None,
        players: vec![owner],
        attributes: parse_attrs(req.get("attributes").as_arr()),
        reservations,
        created_at: now,
        lan_lobby_id: None,
    };

    publish_lobby_to_lan(&mut rec);
    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
    if st.lobbies.len() >= MAX_LOBBIES
        && let Some(first) = st.lobbies.keys().next().cloned()
    {
        st.lobbies.remove(&first);
    }
    st.lobbies.insert(id, rec.clone());
    rec
}

fn join_lobby_internal(lobby_id: &str, req: &Json) -> (u16, String) {
    let (pid, display_name) = local_identity();
    let secret = req.get_str("secret").unwrap_or("");
    let player_attrs = parse_attrs(req.get("player_attributes").as_arr());

    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
    if !st.lobbies.contains_key(lobby_id) {
        drop(st);
        let discovered = discover_all_lobbies();
        let mut st2 = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        if let Some(found) = discovered.into_iter().find(|l| l.id == lobby_id) {
            st2.lobbies.insert(found.id.clone(), found);
        }
        st = st2;
    }

    let Some(lobby) = st.lobbies.get_mut(lobby_id) else {
        return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
    };
    lobby.prune_expired_reservations();

    if lobby.closed {
        return (
            403,
            error_json("ERR_LOBBY_ACTION_NOT_ALLOWED", "lobby is closed"),
        );
    }
    if lobby.is_private && !lobby.secret.is_empty() && lobby.secret != secret {
        return (
            403,
            error_json("ERR_LOBBY_INVALID_SECRET", "invalid lobby password"),
        );
    }

    // Consume reservation if the player had one.
    lobby.reservations.retain(|r| r.player_id != pid);

    if !lobby.players.iter().any(|p| p.player_id == pid) {
        if lobby.occupied_slots() >= lobby.max_players {
            return (409, error_json("ERR_LOBBY_FULL", "lobby is full"));
        }
        let joined = LobbyPlayerRec {
            player_id: pid.clone(),
            username: display_name.clone(),
            display_name,
            avatar_url: String::new(),
            attributes: player_attrs,
        };
        let push_body = Json::obj(vec![
            ("lobby_id", Json::str(&lobby.id)),
            ("player", joined.to_json()),
        ])
        .to_string();
        lobby.players.push(joined);
        let mut snapshot = lobby.clone();
        drop(st);
        let resp = snapshot.to_json(true).to_string();
        publish_lobby_to_lan(&mut snapshot);
        ws::broadcast_push("/lobbies/player/join", &push_body);
        return (200, resp);
    }

    let snapshot = lobby.clone();
    drop(st);
    (200, snapshot.to_json(true).to_string())
}

/// Handles all `/lobbies*` endpoints.
pub fn handle_lobbies(method: &str, raw_path: &str, body: &str) -> (u16, String) {
    let clean = raw_path.split('?').next().unwrap_or(raw_path);
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body).unwrap_or(Json::Null);

    match (method, segs.as_slice()) {
        ("POST", ["lobbies"]) => {
            let rec = create_lobby_internal(&parsed);
            (200, rec.to_json(true).to_string())
        }
        ("POST", ["lobbies", "search"]) | ("POST", ["lobbies", "stats"]) => {
            let is_stats = segs[1] == "stats";
            let filter = parsed.get("filter");
            let limit = parsed.get("limit").as_u64().unwrap_or(50).clamp(1, 100) as usize;
            let mut matched: Vec<LobbyRec> = discover_all_lobbies()
                .into_iter()
                .filter(|l| !l.unlisted && !l.closed && eval_filter(l, filter, 0))
                .collect();

            if let Some(sort_key) = parsed.get("sort").get_str("key") {
                let desc = parsed
                    .get("sort")
                    .get_str("order")
                    .is_some_and(|o| o.eq_ignore_ascii_case("desc"));
                matched.sort_by(|a, b| {
                    let va = resolve_lobby_field(a, sort_key).and_then(|v| v.as_f64());
                    let vb = resolve_lobby_field(b, sort_key).and_then(|v| v.as_f64());
                    let ord = va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal);
                    if desc { ord.reverse() } else { ord }
                });
            }

            if is_stats {
                let player_total: usize = matched.iter().map(|l| l.players.len()).sum();
                let resp = Json::obj(vec![
                    ("lobbies", Json::int(matched.len() as i64)),
                    ("players", Json::int(player_total as i64)),
                ]);
                return (200, resp.to_string());
            }

            matched.truncate(limit);
            let arr: Vec<Json> = matched.iter().map(|l| l.to_json(false)).collect();
            (
                200,
                Json::obj(vec![("lobbies", Json::Arr(arr))]).to_string(),
            )
        }
        ("POST", ["lobbies", "match"]) => {
            let filter = parsed.get("filter");
            let found = discover_all_lobbies().into_iter().find(|l| {
                !l.unlisted && !l.closed && l.available_slots() > 0 && eval_filter(l, filter, 0)
            });
            if let Some(target) = found {
                return join_lobby_internal(&target.id, &parsed);
            }
            if parsed.get_bool("create_if_none").unwrap_or(false)
                || !parsed.get("create_options").is_null()
            {
                let opts = if !parsed.get("create_options").is_null() {
                    parsed.get("create_options")
                } else {
                    &parsed
                };
                let rec = create_lobby_internal(opts);
                return (200, rec.to_json(true).to_string());
            }
            (404, error_json("ERR_LOBBY_NOT_FOUND", "no matching lobby"))
        }
        ("GET", ["lobbies"]) => {
            let ids_param = raw_path
                .split_once('?')
                .and_then(|(_, qs)| qs.split('&').find_map(|pair| pair.strip_prefix("ids=")))
                .unwrap_or("");
            let wanted_ids: Vec<&str> = ids_param.split(',').filter(|s| !s.is_empty()).collect();
            let all = discover_all_lobbies();
            let list: Vec<Json> = all
                .iter()
                .filter(|l| {
                    if wanted_ids.is_empty() {
                        !l.unlisted
                    } else {
                        wanted_ids.contains(&l.id.as_str())
                    }
                })
                .map(|l| l.to_json(false))
                .collect();
            (
                200,
                Json::obj(vec![("lobbies", Json::Arr(list))]).to_string(),
            )
        }
        ("GET", ["lobbies", id]) => {
            let (pid, _) = local_identity();
            let all = discover_all_lobbies();
            match all.into_iter().find(|l| l.id == *id) {
                Some(l) => {
                    let is_member = l.players.iter().any(|p| p.player_id == pid);
                    (200, l.to_json(is_member).to_string())
                }
                None => (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found")),
            }
        }
        ("POST", ["lobbies", "join-by-code"]) => {
            let code = parsed
                .get_str("join_code")
                .or_else(|| parsed.get_str("code"))
                .unwrap_or("");
            if code.is_empty() {
                return (
                    400,
                    error_json("ERR_LOBBY_JOIN_CODE_INVALID", "join code required"),
                );
            }
            let target = discover_all_lobbies()
                .into_iter()
                .find(|l| l.join_code.eq_ignore_ascii_case(code));
            match target {
                Some(l) => join_lobby_internal(&l.id, &parsed),
                None => (
                    404,
                    error_json("ERR_LOBBY_JOIN_CODE_INVALID", "join code not found"),
                ),
            }
        }
        ("POST", ["lobbies", "join-by-token"]) | ("POST", ["lobbies", "invites", "resolve"]) => {
            let resolve_only = segs.len() == 3;
            let token = parsed.get_str("token").unwrap_or("");
            let lid = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
                .invite_tokens
                .get(token)
                .cloned();
            let Some(lobby_id) = lid else {
                return (
                    404,
                    error_json("ERR_LOBBY_INVITE_INVALID", "invalid invite token"),
                );
            };
            if resolve_only {
                let found = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
                    .lobbies
                    .get(&lobby_id)
                    .cloned();
                return match found {
                    Some(l) => (200, l.to_json(false).to_string()),
                    None => (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found")),
                };
            }
            join_lobby_internal(&lobby_id, &parsed)
        }
        ("POST", ["lobbies", id, "players"]) => join_lobby_internal(id, &parsed),
        ("DELETE", ["lobbies", id, "players", target_pid]) => {
            let (local_pid, _) = local_identity();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(*id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            if *target_pid != local_pid && lobby.owner_id != local_pid {
                return (
                    403,
                    error_json("ERR_LOBBY_ACTION_NOT_ALLOWED", "only owner can kick"),
                );
            }
            lobby.players.retain(|p| p.player_id != *target_pid);
            let leave_push = Json::obj(vec![
                ("lobby_id", Json::str(&lobby.id)),
                ("player_id", Json::str(*target_pid)),
            ])
            .to_string();
            let mut owner_push: Option<String> = None;
            let destroy_lan_id = if lobby.players.is_empty() {
                st.lobbies.remove(*id).and_then(|l| l.lan_lobby_id)
            } else {
                if lobby.owner_id == *target_pid {
                    lobby.owner_id = lobby.players[0].player_id.clone();
                    owner_push = Some(
                        Json::obj(vec![
                            ("lobby_id", Json::str(&lobby.id)),
                            ("owner_id", Json::str(&lobby.owner_id)),
                        ])
                        .to_string(),
                    );
                }
                let mut snap = lobby.clone();
                drop(st);
                publish_lobby_to_lan(&mut snap);
                ws::broadcast_push("/lobbies/player/leave", &leave_push);
                if let Some(op) = owner_push {
                    ws::broadcast_push("/lobbies/owner", &op);
                }
                return (200, "{}".to_string());
            };
            drop(st);
            if let Some(lid) = destroy_lan_id
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.destroy(&lid);
            }
            ws::broadcast_push("/lobbies/player/leave", &leave_push);
            (200, "{}".to_string())
        }
        ("PATCH", ["lobbies", id, "players", target_pid, "attrs"]) => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(*id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            let Some(player) = lobby
                .players
                .iter_mut()
                .find(|p| p.player_id == *target_pid)
            else {
                return (404, error_json("ERR_NOT_FOUND", "player not in lobby"));
            };
            apply_attr_patch(&mut player.attributes, parsed.get("attributes").as_arr());
            let push = Json::obj(vec![
                ("lobby_id", Json::str(&lobby.id)),
                ("player_id", Json::str(&player.player_id)),
                (
                    "attributes",
                    Json::Arr(player.attributes.iter().map(CloudAttr::to_json).collect()),
                ),
            ])
            .to_string();
            let mut snap = lobby.clone();
            drop(st);
            publish_lobby_to_lan(&mut snap);
            ws::broadcast_push("/lobbies/players/attrs", &push);
            (200, "{}".to_string())
        }
        ("PATCH", ["lobbies", id, "attrs"]) => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(*id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            apply_attr_patch(&mut lobby.attributes, parsed.get("attributes").as_arr());
            let push = Json::obj(vec![
                ("lobby_id", Json::str(&lobby.id)),
                (
                    "attributes",
                    Json::Arr(lobby.attributes.iter().map(CloudAttr::to_json).collect()),
                ),
            ])
            .to_string();
            let mut snap = lobby.clone();
            drop(st);
            publish_lobby_to_lan(&mut snap);
            ws::broadcast_push("/lobbies/attrs", &push);
            (200, "{}".to_string())
        }
        ("POST", ["lobbies", id, "reservations"]) => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(*id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            lobby.prune_expired_reservations();
            let now = unix_secs();
            let timeout = parsed
                .get("timeout_seconds")
                .as_i64()
                .unwrap_or(lobby.max_reservation_timeout_secs)
                .clamp(5, 300);
            for item in parsed.get("player_ids").as_arr() {
                if lobby.reservations.len() >= MAX_RESERVATIONS
                    || lobby.occupied_slots() >= lobby.max_players
                {
                    break;
                }
                if let Some(rpid) = item.as_str()
                    && !lobby.players.iter().any(|p| p.player_id == rpid)
                    && !lobby.reservations.iter().any(|r| r.player_id == rpid)
                {
                    lobby.reservations.push(ReservationRec {
                        player_id: rpid.to_string(),
                        expires_at: now + timeout,
                    });
                }
            }
            let push = Json::obj(vec![
                ("lobby_id", Json::str(&lobby.id)),
                (
                    "reservations",
                    Json::Arr(
                        lobby
                            .reservations
                            .iter()
                            .map(ReservationRec::to_json)
                            .collect(),
                    ),
                ),
            ])
            .to_string();
            let mut snap = lobby.clone();
            drop(st);
            publish_lobby_to_lan(&mut snap);
            ws::broadcast_push("/lobbies/reservations", &push);
            (200, push)
        }
        ("POST", ["lobbies", id, "messages"]) => {
            let (pid, _) = local_identity();
            let text: String = parsed
                .get_str("message")
                .or_else(|| parsed.get_str("text"))
                .unwrap_or("")
                .chars()
                .take(MAX_CHAT_LEN)
                .collect();
            let push = Json::obj(vec![
                ("lobby_id", Json::str(*id)),
                ("sender_id", Json::str(&pid)),
                ("message", Json::str(&text)),
                ("ts", Json::int(unix_secs())),
            ])
            .to_string();
            ws::broadcast_push("/lobbies/messages", &push);
            if let Some(lan) = crate::net::lan_if_started() {
                let me = lan.me();
                for (peer, _) in lan.peers() {
                    if peer != me {
                        let _ = lan.send(peer, CHAT_SOCK, 0, push.as_bytes(), true, true, true);
                    }
                }
            }
            (200, "{}".to_string())
        }
        ("POST", ["lobbies", id, "invite-token"]) => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            if !st.lobbies.contains_key(*id) {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            }
            if st.invite_tokens.len() >= MAX_INVITE_TOKENS
                && let Some(first) = st.invite_tokens.keys().next().cloned()
            {
                st.invite_tokens.remove(&first);
            }
            let token = format!("inv-{}", random_text(16, JOIN_CODE_ALPHABET));
            st.invite_tokens.insert(token.clone(), (*id).to_string());
            (
                200,
                Json::obj(vec![("token", Json::str(token))]).to_string(),
            )
        }
        ("POST", ["lobbies", id, "invites"]) => {
            let (pid, _) = local_identity();
            let target_pid = parsed.get_str("player_id").unwrap_or("");
            let push = Json::obj(vec![
                ("lobby_id", Json::str(*id)),
                ("from_player_id", Json::str(&pid)),
                ("to_player_id", Json::str(target_pid)),
            ])
            .to_string();
            if let Some(target_peer) = peer_from_player_id(target_pid)
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.send(
                    target_peer,
                    INVITE_SOCK,
                    0,
                    push.as_bytes(),
                    true,
                    true,
                    true,
                );
            }
            (200, "{}".to_string())
        }
        (
            "POST",
            [
                "lobbies",
                id,
                action @ ("list" | "unlist" | "close" | "open"),
            ],
        ) => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(*id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            match *action {
                "list" => lobby.unlisted = false,
                "unlist" => lobby.unlisted = true,
                "close" => lobby.closed = true,
                "open" => lobby.closed = false,
                _ => {}
            }
            let mut snap = lobby.clone();
            drop(st);
            publish_lobby_to_lan(&mut snap);
            (200, "{}".to_string())
        }
        ("POST", ["lobbies", id, "owner"]) => {
            let new_owner = parsed
                .get_str("owner_id")
                .or_else(|| parsed.get_str("player_id"))
                .unwrap_or("");
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            let Some(lobby) = st.lobbies.get_mut(*id) else {
                return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
            };
            if new_owner.is_empty() {
                return (400, error_json("ERR_INVALID_INPUT", "owner_id required"));
            }
            lobby.owner_id = new_owner.to_string();
            let push = Json::obj(vec![
                ("lobby_id", Json::str(&lobby.id)),
                ("owner_id", Json::str(&lobby.owner_id)),
            ])
            .to_string();
            let mut snap = lobby.clone();
            drop(st);
            publish_lobby_to_lan(&mut snap);
            ws::broadcast_push("/lobbies/owner", &push);
            (200, "{}".to_string())
        }
        ("POST", ["lobbies", id, "play"]) => {
            let (region, max_players, sim_slug, name) = {
                let st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
                let Some(lobby) = st.lobbies.get(*id) else {
                    return (404, error_json("ERR_LOBBY_NOT_FOUND", "lobby not found"));
                };
                (
                    lobby.region.clone(),
                    lobby.max_players,
                    lobby.sim_slug.clone(),
                    lobby.name.clone(),
                )
            };
            let room = rooms::create_room_for_lobby(&region, max_players, &sim_slug, &name);
            let room_json = room_to_json(&room, true);
            let push = Json::obj(vec![
                ("lobby_id", Json::str(*id)),
                ("room", room_json.clone()),
            ])
            .to_string();
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
                if let Some(lobby) = st.lobbies.get_mut(*id) {
                    lobby.room = Some(room);
                    let mut snap = lobby.clone();
                    drop(st);
                    publish_lobby_to_lan(&mut snap);
                }
            }
            ws::broadcast_push("/lobbies/play", &push);
            if let Some(lan) = crate::net::lan_if_started() {
                let me = lan.me();
                for (peer, _) in lan.peers() {
                    if peer != me {
                        let _ = lan.send(peer, SIG_SOCK, 0, push.as_bytes(), true, true, true);
                    }
                }
            }
            (200, Json::obj(vec![("room", room_json)]).to_string())
        }
        _ => (
            404,
            error_json("ERR_LOBBY_NOT_FOUND", "lobby route not found"),
        ),
    }
}

fn friend_json_for_peer(peer: PeerId, name: &str, online: bool) -> Json {
    let pid = player_id_of(peer);
    let presence = {
        let st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        st.peer_presence
            .get(&pid)
            .map(|(p, _)| p.clone())
            .unwrap_or_default()
    };
    Json::obj(vec![
        ("player_id", Json::str(&pid)),
        ("username", Json::str(name)),
        ("display_name", Json::str(name)),
        ("avatar_url", Json::str("")),
        ("source_ids", Json::Obj(Vec::new())),
        ("is_online", Json::Bool(online)),
        ("lobby_ids", Json::Arr(Vec::new())),
        ("presence", Json::str(if online { &presence } else { "" })),
        (
            "last_online_at",
            if online {
                Json::Null
            } else {
                Json::int(unix_secs())
            },
        ),
    ])
}

/// Handles `/friends`, `/friends/native-sync`, and `/presence`.
pub fn handle_friends_or_presence(method: &str, path: &str, body: &str) -> (u16, String) {
    match (method, path) {
        ("GET", "/friends") => {
            let mut list = Vec::new();
            if let Some(lan) = crate::net::lan_if_started() {
                let me = lan.me();
                for (peer, name) in lan.peers() {
                    if peer != me {
                        list.push(friend_json_for_peer(peer, &name, true));
                    }
                }
            }
            (
                200,
                Json::obj(vec![("friends", Json::Arr(list))]).to_string(),
            )
        }
        ("POST", "/friends/native-sync") => {
            let resolved = crate::net::lan_if_started()
                .map(|lan| lan.peers().len().saturating_sub(1))
                .unwrap_or(0);
            let resp = Json::obj(vec![
                ("resolved", Json::int(resolved as i64)),
                ("discarded", Json::int(0)),
            ]);
            ws::broadcast_push("/friends/update", "{}");
            (200, resp.to_string())
        }
        ("POST" | "PUT", "/presence") => {
            let parsed = Json::parse(body).unwrap_or(Json::Null);
            let (pid, _) = local_identity();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
            if let Some(p) = parsed.get_str("presence") {
                st.local_presence = p.chars().take(256).collect();
            }
            if let Some(off) = parsed.get_bool("appear_offline") {
                st.appear_offline = off;
            }
            let push = Json::obj(vec![
                ("player_id", Json::str(&pid)),
                ("is_online", Json::Bool(!st.appear_offline)),
                (
                    "presence",
                    Json::str(if st.appear_offline {
                        ""
                    } else {
                        &st.local_presence
                    }),
                ),
            ])
            .to_string();
            drop(st);
            ws::broadcast_push("/friends/presence", &push);
            (200, "{}".to_string())
        }
        _ => (404, error_json("ERR_NOT_FOUND", "friends route not found")),
    }
}

/// Pushes a friend online/offline presence notification when a PeerParty LAN peer changes.
pub fn notify_peer_presence(peer: PeerId, online: bool) {
    let pid = player_id_of(peer);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        st.peer_presence
            .entry(pid.clone())
            .and_modify(|(_, o)| *o = online)
            .or_insert_with(|| (String::new(), online));
    }
    let push = Json::obj(vec![
        ("player_id", Json::str(pid)),
        ("is_online", Json::Bool(online)),
        ("presence", Json::str("")),
    ])
    .to_string();
    ws::broadcast_push("/friends/presence", &push);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lobby_filter_evaluates_nested_logic_and_aggregations() {
        let lobby = LobbyRec {
            id: "lob-1".into(),
            name: "Coop Run".into(),
            region: "lan".into(),
            tag: "ranked".into(),
            max_players: 4,
            closed: false,
            unlisted: false,
            is_private: false,
            secret: String::new(),
            invite_permissions: "owner".into(),
            join_code: "ABC123".into(),
            hide_from_presence: false,
            max_reservations_per_req: 2,
            max_reservation_timeout_secs: 30,
            owner_id: "p1".into(),
            sim_slug: String::new(),
            room: None,
            players: vec![
                LobbyPlayerRec {
                    player_id: "p1".into(),
                    username: "a".into(),
                    display_name: "a".into(),
                    avatar_url: String::new(),
                    attributes: vec![CloudAttr {
                        key: "mmr".into(),
                        val: Json::int(1200),
                        is_public: Some(true),
                        idx: Some("int1".into()),
                        aggr: Some("avg".into()),
                    }],
                },
                LobbyPlayerRec {
                    player_id: "p2".into(),
                    username: "b".into(),
                    display_name: "b".into(),
                    avatar_url: String::new(),
                    attributes: vec![CloudAttr {
                        key: "mmr".into(),
                        val: Json::int(1600),
                        is_public: Some(true),
                        idx: Some("int1".into()),
                        aggr: Some("avg".into()),
                    }],
                },
            ],
            attributes: vec![CloudAttr {
                key: "mode".into(),
                val: Json::str("hardcore"),
                is_public: Some(true),
                idx: Some("str1".into()),
                aggr: None,
            }],
            reservations: Vec::new(),
            created_at: 1_700_000_000,
            lan_lobby_id: None,
        };

        let matching = Json::parse(
            r#"{"op":"and","value":[
                {"op":"=","key":"region","value":["lan"]},
                {"op":"between","key":"int1","value":[1300,1500]},
                {"op":"any","key":"str1","value":["casual","hardcore"]}
            ]}"#,
        )
        .expect("filter");
        assert!(eval_filter(&lobby, &matching, 0));

        let non_matching = Json::parse(r#"{"op":">","key":"int1","value":[1500]}"#).expect("f");
        assert!(!eval_filter(&lobby, &non_matching, 0));
    }

    #[test]
    fn lobby_create_search_invite_play_and_leave_roundtrip() {
        let (c1, b1) = handle_lobbies(
            "POST",
            "/lobbies",
            r#"{"name":"Squad","region":"lan","max_players":4,"attributes":[{"key":"map","val":"forest","pub":true,"idx":"str1"}]}"#,
        );
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("lobby");
        let id = j1.get_str("id").expect("id").to_string();
        let owner = j1.get_str("owner_id").expect("owner").to_string();

        let (c2, b2) = handle_lobbies(
            "POST",
            "/lobbies/search",
            r#"{"filter":{"op":"=","key":"str1","value":["forest"]}}"#,
        );
        assert_eq!(c2, 200);
        assert!(b2.contains(&id));

        let (c3, b3) = handle_lobbies("POST", &format!("/lobbies/{id}/play"), "{}");
        assert_eq!(c3, 200);
        let j3 = Json::parse(&b3).expect("play");
        assert!(j3.get("room").get_u64("unique_id").is_some());

        let (c4, _) = handle_lobbies("DELETE", &format!("/lobbies/{id}/players/{owner}"), "");
        assert_eq!(c4, 200);
    }

    #[test]
    fn join_and_invite_resolve_after_play_do_not_invert_lock_order() {
        let (c1, b1) = handle_lobbies("POST", "/lobbies", r#"{"name":"LockTest","max_players":4}"#);
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("lobby");
        let id = j1.get_str("id").expect("id").to_string();
        let owner = j1.get_str("owner_id").expect("owner").to_string();

        let (c2, _) = handle_lobbies("POST", &format!("/lobbies/{id}/play"), "{}");
        assert_eq!(c2, 200);

        let (c3, b3) = handle_lobbies("POST", &format!("/lobbies/{id}/invite-token"), "{}");
        assert_eq!(c3, 200);
        let token = Json::parse(&b3)
            .expect("tok")
            .get_str("token")
            .expect("token")
            .to_string();

        // Both endpoints serialize lobby.room (locking coherence.rs) and must drop coherence.lobbies first.
        let (c4, _) = handle_lobbies(
            "POST",
            "/lobbies/invites/resolve",
            &format!(r#"{{"token":"{token}"}}"#),
        );
        assert_eq!(c4, 200);

        let (c5, _) = handle_lobbies("POST", &format!("/lobbies/{id}/players"), "{}");
        assert_eq!(c5, 200);

        let (c6, _) = handle_lobbies("DELETE", &format!("/lobbies/{id}/players/{owner}"), "");
        assert_eq!(c6, 200);
    }

    #[test]
    fn filter_ne_on_missing_key_and_saturating_sum() {
        let lobby = LobbyRec {
            id: "lob-edge".into(),
            name: "Edge".into(),
            region: "lan".into(),
            tag: String::new(),
            max_players: 4,
            closed: false,
            unlisted: false,
            is_private: false,
            secret: String::new(),
            invite_permissions: "owner".into(),
            join_code: "XYZ789".into(),
            hide_from_presence: false,
            max_reservations_per_req: 0,
            max_reservation_timeout_secs: 30,
            owner_id: "p1".into(),
            sim_slug: String::new(),
            room: None,
            players: vec![
                LobbyPlayerRec {
                    player_id: "p1".into(),
                    username: "a".into(),
                    display_name: "a".into(),
                    avatar_url: String::new(),
                    attributes: vec![CloudAttr {
                        key: "score".into(),
                        val: Json::int(i64::MAX),
                        is_public: Some(true),
                        idx: Some("int1".into()),
                        aggr: Some("sum".into()),
                    }],
                },
                LobbyPlayerRec {
                    player_id: "p2".into(),
                    username: "b".into(),
                    display_name: "b".into(),
                    avatar_url: String::new(),
                    attributes: vec![CloudAttr {
                        key: "score".into(),
                        val: Json::int(10),
                        is_public: Some(true),
                        idx: Some("int1".into()),
                        aggr: Some("sum".into()),
                    }],
                },
            ],
            attributes: Vec::new(),
            reservations: Vec::new(),
            created_at: 0,
            lan_lobby_id: None,
        };

        let ne_missing =
            Json::parse(r#"{"op":"ne","key":"missing_attr","value":["x"]}"#).expect("f");
        assert!(eval_filter(&lobby, &ne_missing, 0));
        assert_eq!(
            resolve_lobby_field(&lobby, "int1"),
            Some(Json::int(i64::MAX))
        );
    }
}
