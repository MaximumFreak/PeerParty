//! coherence 2.x Lobbies, Matchmaking (recursive `LobbyFilter`, attribute indexing &
//! aggregation, slot reservations, invites, chat, `/play` -> Room launch), Friends,
//! and Presence over PeerParty's LAN engine.

use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lobby, PeerId, Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{attr_string, bounded_fifo_insert, pub_attr};
use crate::util::encoding::{random_text, uuid};
use crate::util::json::Json;
use crate::util::time::unix_now as unix_secs;

use super::auth::{error_json, local_identity, player_id_of};
use super::rooms::{DEFAULT_REGION, RoomRecord, room_to_json};
use super::{CHAT_SOCK, INVITE_SOCK, LOBBY_NS, SIG_SOCK, hub as ws};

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
    lobby_order: VecDeque<String>,
    invite_tokens: HashMap<String, String>, // token -> lobby_id
    invite_token_order: VecDeque<String>,
    local_presence: String,
    appear_offline: bool,
    peer_presence: HashMap<String, (String, bool)>, // player_id -> (presence, online)
}

impl LobbiesState {
    fn insert_lobby(&mut self, id: String, rec: LobbyRec) {
        bounded_fifo_insert(
            &mut self.lobbies,
            &mut self.lobby_order,
            id,
            rec,
            MAX_LOBBIES,
            false,
        );
    }

    fn remove_lobby(&mut self, id: &str) -> Option<LobbyRec> {
        let removed = self.lobbies.remove(id);
        if removed.is_some() {
            self.lobby_order.retain(|k| k != id);
        }
        removed
    }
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

/// Error returned when synchronizing a Coherence lobby with LAN discovery.
#[derive(Debug, Clone)]
pub(super) enum LobbySyncError {
    /// Updating the backing LAN lobby failed.
    Update(String),
    /// Creating the backing LAN lobby failed.
    Create(String),
    /// Joining the backing LAN lobby failed.
    Join(String),
}

impl std::fmt::Display for LobbySyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Update(detail) => write!(f, "lan.update failed: {detail}"),
            Self::Create(detail) => write!(f, "lan.create_lobby failed: {detail}"),
            Self::Join(detail) => write!(f, "lan.join_by_id failed: {detail}"),
        }
    }
}

impl std::error::Error for LobbySyncError {}

fn publish_lobby_to_lan(rec: &mut LobbyRec) -> Result<(), LobbySyncError> {
    let Some(lan) = crate::net::lan_if_started() else {
        return Ok(());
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
        pub_attr("coh_lobby", &rec.to_json(true).to_string()),
        pub_attr("coh_code", &rec.join_code),
    ];
    if let Some(existing_id) = rec.lan_lobby_id.as_deref() {
        if lan.is_owner(existing_id)
            && let Err(err) = lan.update(existing_id, Some(&lob), &[], &[])
        {
            crate::log!("coherence lobbies: lan.update({existing_id}) failed: {err:?}");
            return Err(LobbySyncError::Update(format!("{err:?}")));
        }
    } else {
        match lan.create_lobby(lob) {
            Ok(created) => rec.lan_lobby_id = Some(created.id),
            Err(err) => {
                crate::log!("coherence lobbies: lan.create_lobby failed: {err:?}");
                return Err(LobbySyncError::Create(format!("{err:?}")));
            }
        }
    }
    Ok(())
}

fn apply_lan_lobby_id(
    lobbies: &mut HashMap<String, LobbyRec>,
    lobby_id: &str,
    new_lan_id: Option<String>,
) {
    if let Some(lan_id) = new_lan_id
        && let Some(lobby) = lobbies.get_mut(lobby_id)
    {
        lobby.lan_lobby_id = Some(lan_id);
    }
}

pub(super) fn publish_and_sync_lan_id(snap: &mut LobbyRec) -> Result<(), LobbySyncError> {
    let prev_lan_id = snap.lan_lobby_id.clone();
    publish_lobby_to_lan(snap)?;
    if snap.lan_lobby_id != prev_lan_id && snap.lan_lobby_id.is_some() {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        apply_lan_lobby_id(&mut st.lobbies, &snap.id, snap.lan_lobby_id.clone());
    }
    Ok(())
}

fn lobby_from_lan(lobby: &Lobby) -> Option<LobbyRec> {
    let raw = attr_string(lobby, "coh_lobby")?;
    let j = Json::parse(&raw)?;
    let id = j.get_str("id")?.to_string();
    let players: Vec<LobbyPlayerRec> = j
        .get("players")
        .as_arr()
        .iter()
        .take(100)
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

fn find_lobby_by_id(id: &str) -> Option<LobbyRec> {
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        if let Some(rec) = st.lobbies.get_mut(id) {
            rec.prune_expired_reservations();
            return Some(rec.clone());
        }
    }
    discover_all_lobbies().into_iter().find(|l| l.id == id)
}

fn find_lobby_by_join_code(code: &str) -> Option<LobbyRec> {
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        if let Some(rec) = st
            .lobbies
            .values_mut()
            .find(|l| l.join_code.eq_ignore_ascii_case(code))
        {
            rec.prune_expired_reservations();
            return Some(rec.clone());
        }
    }
    discover_all_lobbies()
        .into_iter()
        .find(|l| l.join_code.eq_ignore_ascii_case(code))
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
                    .unwrap_or_else(|| vals.first().map(|(_, n, _)| *n).unwrap_or(0)),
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

fn create_lobby_internal(req: &Json) -> Result<LobbyRec, LobbySyncError> {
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

    publish_lobby_to_lan(&mut rec)?;
    let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
    st.insert_lobby(id, rec.clone());
    Ok(rec)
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
            st2.insert_lobby(found.id.clone(), found);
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
        let prev = lobby.clone();
        lobby.players.push(joined);
        let mut snapshot = lobby.clone();
        drop(st);
        let resp = snapshot.to_json(true).to_string();
        let mut joined_lan_id: Option<String> = None;
        if let Some(lan) = crate::net::lan_if_started()
            && let Some(lan_id) = snapshot.lan_lobby_id.as_deref()
            && !lan.is_owner(lan_id)
            && lan.lobby(lan_id).is_none()
        {
            match lan.join_by_id(LOBBY_NS, lan_id) {
                Ok(_) => joined_lan_id = Some(lan_id.to_string()),
                Err(peerparty_core::LobbyError::AlreadyIn) => {}
                Err(err) => {
                    lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
                        .insert_lobby(prev.id.clone(), prev);
                    return (
                        500,
                        error_json(
                            "ERR_LAN_SYNC_FAILED",
                            &LobbySyncError::Join(format!("{err:?}")).to_string(),
                        ),
                    );
                }
            }
        }
        if let Err(err) = publish_and_sync_lan_id(&mut snapshot) {
            if let Some(lan_id) = joined_lan_id
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.leave(&lan_id);
            }
            lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies")
                .insert_lobby(prev.id.clone(), prev);
            return (500, error_json("ERR_LAN_SYNC_FAILED", &err.to_string()));
        }
        ws::broadcast_push("/lobbies/player/join", &push_body);
        return (200, resp);
    }

    let snapshot = lobby.clone();
    drop(st);
    (200, snapshot.to_json(true).to_string())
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
    const MAX_PEER_PRESENCE: usize = 256;
    let pid = player_id_of(peer);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        if let Some((_, o)) = st.peer_presence.get_mut(&pid) {
            *o = online;
        } else if st.peer_presence.len() < MAX_PEER_PRESENCE {
            st.peer_presence
                .insert(pid.clone(), (String::new(), online));
        }
    }
    let push = Json::obj(vec![
        ("player_id", Json::str(pid)),
        ("is_online", Json::Bool(online)),
        ("presence", Json::str("")),
    ])
    .to_string();
    ws::broadcast_push("/friends/presence", &push);
}

/// Returns `Some(true)` if `peer` is owner/member of `lobby_id`, `Some(false)` if
/// the lobby is known locally and `peer` is not in it, or `None` if unknown locally.
pub(super) fn check_lobby_membership(lobby_id: &str, peer: PeerId) -> Option<bool> {
    let pid = player_id_of(peer);
    let st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
    let lobby = st.lobbies.get(lobby_id)?;
    Some(lobby.owner_id == pid || lobby.players.iter().any(|p| p.player_id == pid))
}

mod routes;
pub use routes::handle_lobbies;

#[cfg(test)]
mod tests;
