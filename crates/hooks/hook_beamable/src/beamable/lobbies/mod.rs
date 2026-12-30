//! Beamable Lobbies (`/api/lobbies*`, `/api/players/{id}/lobbies`) and Matchmaking
//! (`/api/matchmaking/*`, `/api/players/{id}/matchmaking/tickets`) backed by
//! PeerParty's LAN lobby & messaging core.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lobby, Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::uuid;
use crate::util::json::Json;

use super::auth::{error_json, gamer_tag_of, iso_utc, local_identity, unix_secs};
use super::{LOBBY_NS, MATCH_NS, hub as ws};

const PASSCODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const MAX_LOBBIES: usize = 128;
const MAX_TICKETS: usize = 64;
const MAX_MATCHES: usize = 64;
const MAX_DATA_ENTRIES: usize = 64;
const MAX_TAGS: usize = 32;
const SEARCH_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Debug)]
struct LobbyPlayerRec {
    player_id: String,
    tags: BTreeMap<String, String>,
    joined: String,
}

impl LobbyPlayerRec {
    fn to_json(&self) -> Json {
        let tags: Vec<Json> = self
            .tags
            .iter()
            .map(|(k, v)| Json::obj(vec![("name", Json::str(k)), ("value", Json::str(v))]))
            .collect();
        Json::obj(vec![
            ("playerId", Json::str(&self.player_id)),
            ("tags", Json::Arr(tags)),
            ("joined", Json::str(&self.joined)),
        ])
    }

    fn from_json(j: &Json) -> Option<Self> {
        let pid = j.get_str("playerId")?.to_string();
        let joined = j.get_str("joined").unwrap_or("").to_string();
        let mut tags = BTreeMap::new();
        for t in j.get("tags").as_arr() {
            if let Some(name) = t.get_str("name") {
                let val = t.get_str("value").unwrap_or("").to_string();
                if tags.len() < MAX_TAGS {
                    tags.insert(name.to_string(), val);
                }
            }
        }
        Some(Self {
            player_id: pid,
            tags,
            joined,
        })
    }
}

#[derive(Clone, Debug)]
struct LobbyRec {
    lobby_id: String,
    lan_id: Option<String>,
    lan_lobby: Option<Lobby>,
    match_type: String,
    created: String,
    name: String,
    description: String,
    host: String,
    players: Vec<LobbyPlayerRec>,
    passcode: String,
    restriction: String,
    max_players: i32,
    data: BTreeMap<String, String>,
}

impl LobbyRec {
    fn to_json(&self) -> Json {
        let players: Vec<Json> = self.players.iter().map(LobbyPlayerRec::to_json).collect();
        let data_pairs: Vec<(String, Json)> = self
            .data
            .iter()
            .map(|(k, v)| (k.clone(), Json::str(v)))
            .collect();
        let mut fields = vec![
            ("lobbyId", Json::str(&self.lobby_id)),
            ("created", Json::str(&self.created)),
            ("name", Json::str(&self.name)),
            ("description", Json::str(&self.description)),
            ("host", Json::str(&self.host)),
            ("players", Json::Arr(players)),
            ("passcode", Json::str(&self.passcode)),
            ("restriction", Json::str(&self.restriction)),
            ("maxPlayers", Json::int(i64::from(self.max_players))),
            ("data", Json::Obj(data_pairs)),
        ];
        if !self.match_type.is_empty() {
            fields.push((
                "matchType",
                Json::obj(vec![
                    ("id", Json::str(&self.match_type)),
                    ("teams", Json::Arr(Vec::new())),
                    ("waitAfterMinReachedSecs", Json::int(0)),
                    ("maxWaitDurationSecs", Json::int(60)),
                    ("matchingIntervalSecs", Json::int(1)),
                ]),
            ));
        }
        Json::obj(fields)
    }

    fn from_lan_lobby(l: &Lobby) -> Option<Self> {
        let lobby_id = attr_str(l, "beam_lobby_id")?;
        let name = attr_str(l, "beam_name").unwrap_or_default();
        let description = attr_str(l, "beam_desc").unwrap_or_default();
        let host = attr_str(l, "beam_host").unwrap_or_default();
        let passcode = attr_str(l, "beam_passcode").unwrap_or_default();
        let restriction = attr_str(l, "beam_restriction").unwrap_or_else(|| "Open".to_string());
        let match_type = attr_str(l, "beam_match_type").unwrap_or_default();
        let created = attr_str(l, "beam_created").unwrap_or_else(|| iso_utc(unix_secs()));
        let max_players = (l.max_members as i32).clamp(1, 100);

        let mut players = Vec::new();
        let max_cap = max_players as usize;
        if let Some(pj) = attr_str(l, "beam_players")
            && let Some(parsed) = Json::parse(&pj)
        {
            for item in parsed.as_arr() {
                if players.len() >= max_cap {
                    break;
                }
                if let Some(p) = LobbyPlayerRec::from_json(item) {
                    players.push(p);
                }
            }
        }
        if !l.members.is_empty() && players.len() < max_cap {
            const LINEAR_DEDUP_THRESHOLD: usize = 16;
            if players.len() + l.members.len() <= LINEAR_DEDUP_THRESHOLD {
                for m in &l.members {
                    if players.len() >= max_cap {
                        break;
                    }
                    let mut buf = [0u8; 20];
                    let pid = format_i64_tag(gamer_tag_of(m.id), &mut buf);
                    if !players.iter().any(|p| p.player_id == pid) {
                        players.push(LobbyPlayerRec {
                            player_id: pid.to_string(),
                            tags: BTreeMap::new(),
                            joined: created.clone(),
                        });
                    }
                }
            } else {
                let remaining = max_cap.saturating_sub(players.len());
                let seen: HashSet<&str> = players.iter().map(|p| p.player_id.as_str()).collect();
                let mut extra_tags: HashSet<i64> = HashSet::new();
                let mut to_add: Vec<LobbyPlayerRec> = Vec::new();
                for m in &l.members {
                    if to_add.len() >= remaining {
                        break;
                    }
                    let tag = gamer_tag_of(m.id);
                    let mut buf = [0u8; 20];
                    let pid = format_i64_tag(tag, &mut buf);
                    if !seen.contains(pid) && extra_tags.insert(tag) {
                        to_add.push(LobbyPlayerRec {
                            player_id: pid.to_string(),
                            tags: BTreeMap::new(),
                            joined: created.clone(),
                        });
                    }
                }
                players.extend(to_add);
            }
        }
        let mut data = BTreeMap::new();
        if let Some(dj) = attr_str(l, "beam_data")
            && let Some(parsed) = Json::parse(&dj)
        {
            for (k, v) in parsed.as_obj() {
                if data.len() < MAX_DATA_ENTRIES {
                    data.insert(
                        k.clone(),
                        v.as_str()
                            .map(String::from)
                            .unwrap_or_else(|| v.to_string()),
                    );
                }
            }
        }
        Some(Self {
            lobby_id,
            lan_id: Some(l.id.clone()),
            lan_lobby: Some(l.clone()),
            match_type,
            created,
            name,
            description,
            host,
            players,
            passcode,
            restriction,
            max_players,
            data,
        })
    }
}

#[derive(Clone, Debug)]
struct TicketRec {
    ticket_id: String,
    status: String,
    created: String,
    expires: String,
    players: Vec<String>,
    match_type: String,
    match_id: String,
    lobby_id: String,
    team: String,
    lan_id: Option<String>,
}

impl TicketRec {
    fn to_json(&self) -> Json {
        Json::obj(vec![
            ("ticketId", Json::str(&self.ticket_id)),
            ("status", Json::str(&self.status)),
            ("created", Json::str(&self.created)),
            ("expires", Json::str(&self.expires)),
            (
                "players",
                Json::Arr(self.players.iter().map(Json::str).collect()),
            ),
            ("matchType", Json::str(&self.match_type)),
            ("matchId", Json::str(&self.match_id)),
            ("lobbyId", Json::str(&self.lobby_id)),
            ("team", Json::str(&self.team)),
            ("priority", Json::int(0)),
            ("watchOnlineStatus", Json::Bool(false)),
            ("tags", Json::Arr(Vec::new())),
            ("stringProperties", Json::Obj(Vec::new())),
            ("numberProperties", Json::Obj(Vec::new())),
        ])
    }
}

#[derive(Clone, Debug)]
struct MatchRec {
    match_id: String,
    status: String,
    created: String,
    match_type: String,
    players: Vec<String>,
    tickets: Vec<TicketRec>,
}

impl MatchRec {
    fn to_json(&self) -> Json {
        Json::obj(vec![
            ("matchId", Json::str(&self.match_id)),
            ("status", Json::str(&self.status)),
            ("created", Json::str(&self.created)),
            (
                "matchType",
                Json::obj(vec![
                    ("id", Json::str(&self.match_type)),
                    ("teams", Json::Arr(Vec::new())),
                ]),
            ),
            (
                "teams",
                Json::Arr(vec![Json::obj(vec![
                    ("name", Json::str("team_0")),
                    (
                        "players",
                        Json::Arr(self.players.iter().map(Json::str).collect()),
                    ),
                ])]),
            ),
            (
                "tickets",
                Json::Arr(self.tickets.iter().map(TicketRec::to_json).collect()),
            ),
        ])
    }
}

#[derive(Default)]
struct LobbyState {
    lobbies: HashMap<String, LobbyRec>,
    lobby_order: VecDeque<String>,
    tickets: HashMap<String, TicketRec>,
    ticket_order: VecDeque<String>,
    matches: HashMap<String, MatchRec>,
    match_order: VecDeque<String>,
}

impl LobbyState {
    fn insert_lobby(&mut self, id: String, rec: LobbyRec) -> Vec<String> {
        let mut evicted = Vec::new();
        if !self.lobbies.contains_key(&id) {
            while self.lobbies.len() >= MAX_LOBBIES {
                let Some(oldest) = self.lobby_order.pop_front() else {
                    break;
                };
                if let Some(lid) = self.lobbies.remove(&oldest).and_then(|r| r.lan_id) {
                    evicted.push(lid);
                }
            }
            self.lobby_order.push_back(id.clone());
        }
        self.lobbies.insert(id, rec);
        evicted
    }

    fn remove_lobby(&mut self, id: &str) -> Option<LobbyRec> {
        let removed = self.lobbies.remove(id);
        if removed.is_some() {
            self.lobby_order.retain(|k| k != id);
        }
        removed
    }
}

fn leave_lan_lobbies(ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    if let Some(lan) = crate::net::lan_if_started() {
        for id in ids {
            let _ = lan.leave(&id);
        }
    }
}

use super::social::format_i64_stack as format_i64_tag;

fn state() -> &'static Mutex<LobbyState> {
    static STATE: OnceLock<Mutex<LobbyState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("beamable.lobbies", LobbyState::default()))
}

pub(super) use crate::util::baas::{attr_string as attr_str, pub_attr};

fn lobby_to_lan_attrs(rec: &LobbyRec) -> Vec<Attr> {
    let players_json =
        Json::Arr(rec.players.iter().map(LobbyPlayerRec::to_json).collect()).to_string();
    let data_json = Json::Obj(
        rec.data
            .iter()
            .map(|(k, v)| (k.clone(), Json::str(v)))
            .collect(),
    )
    .to_string();
    vec![
        pub_attr("beam_lobby_id", rec.lobby_id.as_str()),
        pub_attr("beam_name", rec.name.as_str()),
        pub_attr("beam_desc", rec.description.as_str()),
        pub_attr("beam_host", rec.host.as_str()),
        pub_attr("beam_passcode", rec.passcode.as_str()),
        pub_attr("beam_restriction", rec.restriction.as_str()),
        pub_attr("beam_match_type", rec.match_type.as_str()),
        pub_attr("beam_created", rec.created.as_str()),
        pub_attr("beam_players", players_json.as_str()),
        pub_attr("beam_data", data_json.as_str()),
    ]
}

/// Error returned when synchronizing a Beamable lobby with LAN discovery.
#[derive(Debug, Clone)]
enum LobbySyncError {
    /// Updating the backing LAN lobby failed.
    Update(String),
    /// Creating the backing LAN lobby failed.
    Create(String),
}

impl std::fmt::Display for LobbySyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Update(detail) => write!(f, "lan.update failed: {detail}"),
            Self::Create(detail) => write!(f, "lan.create_lobby failed: {detail}"),
        }
    }
}

impl std::error::Error for LobbySyncError {}

fn publish_lobby_to_lan(rec: &mut LobbyRec) -> Result<(), LobbySyncError> {
    let Some(lan) = crate::net::lan_if_started() else {
        return Ok(());
    };
    let mut lob = Lobby::new(LOBBY_NS);
    lob.id = rec.lobby_id.clone();
    lob.max_members = rec.max_players.max(1) as u32;
    lob.permission = Permission::Public;
    lob.attrs = lobby_to_lan_attrs(rec);
    if let Some(lan_id) = rec.lan_id.as_deref() {
        if lan.is_owner(lan_id)
            && let Err(err) = lan.update(lan_id, Some(&lob), &[], &[])
        {
            crate::log!("beamable lobbies: lan.update({lan_id}) failed: {err:?}");
            return Err(LobbySyncError::Update(format!("{err:?}")));
        }
    } else {
        match lan.create_lobby(lob) {
            Ok(created) => rec.lan_id = Some(created.id),
            Err(err) => {
                crate::log!("beamable lobbies: lan.create_lobby failed: {err:?}");
                return Err(LobbySyncError::Create(format!("{err:?}")));
            }
        }
    }
    Ok(())
}

fn sync_lobby_lan_id(lobby_id: &str, lan_id: Option<&str>) {
    let Some(lid) = lan_id else {
        return;
    };
    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
    if let Some(lobby) = st.lobbies.get_mut(lobby_id)
        && lobby.lan_id.is_none()
    {
        lobby.lan_id = Some(lid.to_string());
    }
}

fn discover_all_lobbies() -> Vec<LobbyRec> {
    let mut by_id: HashMap<String, LobbyRec> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        st.lobbies.clone()
    };
    if let Some(lan) = crate::net::lan_if_started() {
        let sid = lan.search(Query::new(LOBBY_NS));
        let waiter = ws::register_search_waiter(sid);
        if let Ok(found) = waiter.recv_timeout(SEARCH_TIMEOUT) {
            for l in found {
                let is_owned = lan.is_owner(&l.id);
                if let Some(rec) = LobbyRec::from_lan_lobby(&l) {
                    if is_owned {
                        if !by_id.contains_key(&rec.lobby_id) {
                            by_id.insert(rec.lobby_id.clone(), rec);
                        }
                    } else {
                        by_id.insert(rec.lobby_id.clone(), rec);
                    }
                }
            }
        }
    }
    let mut out: Vec<LobbyRec> = by_id.into_values().collect();
    out.sort_by(|a, b| a.created.cmp(&b.created));
    out
}

/// Fast path for single-lobby lookups by ID.
///
/// When LAN discovery is not started, no non-owned LAN entry can overwrite `st.lobbies`,
/// so `st.lobbies.get(id).cloned()` is 100% equivalent to `discover_all_lobbies()` without
/// cloning, sorting, or waiting on search. When LAN is active, fall back to
/// `discover_all_lobbies()` so non-owned LAN entries preserve exact overwrite precedence.
fn find_lobby_by_id(id: &str) -> Option<LobbyRec> {
    if crate::net::lan_if_started().is_none() {
        let st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        return st.lobbies.get(id).cloned();
    }
    discover_all_lobbies()
        .into_iter()
        .find(|l| l.lobby_id == id)
}

/// Fast path for single-lobby lookups by passcode.
///
/// Matches `find_lobby_by_id`: only skips `discover_all_lobbies()` when LAN discovery
/// is not started so non-owned LAN entries preserve exact overwrite precedence.
fn find_lobby_by_passcode(code: &str) -> Option<LobbyRec> {
    if crate::net::lan_if_started().is_none() {
        let st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        return st
            .lobbies
            .values()
            .find(|l| !l.passcode.is_empty() && l.passcode.eq_ignore_ascii_case(code))
            .cloned();
    }
    discover_all_lobbies()
        .into_iter()
        .find(|l| !l.passcode.is_empty() && l.passcode.eq_ignore_ascii_case(code))
}

/// Fast path for single-lobby lookups by member player ID.
///
/// Matches `find_lobby_by_id`: only skips `discover_all_lobbies()` when LAN discovery
/// is not started so non-owned LAN entries preserve exact overwrite precedence.
fn find_lobby_by_player(player_id: &str) -> Option<LobbyRec> {
    if crate::net::lan_if_started().is_none() {
        let st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        return st
            .lobbies
            .values()
            .find(|l| l.players.iter().any(|p| p.player_id == player_id))
            .cloned();
    }
    discover_all_lobbies()
        .into_iter()
        .find(|l| l.players.iter().any(|p| p.player_id == player_id))
}

fn emit_lobby_event(event: &str, lobby_id: &str) {
    let payload = Json::obj(vec![
        ("Event", Json::str(event)),
        ("Id", Json::str(lobby_id)),
    ])
    .to_string();
    ws::broadcast_notification("lobby.update", &payload);
}

fn parse_tags(arr: &[Json]) -> BTreeMap<String, String> {
    let mut tags = BTreeMap::new();
    for item in arr {
        if let Some(name) = item.get_str("name")
            && tags.len() < MAX_TAGS
        {
            let val = item.get_str("value").unwrap_or("").to_string();
            tags.insert(name.to_string(), val);
        }
    }
    tags
}

fn join_lobby_by_rec(
    mut rec: LobbyRec,
    local_pid: &str,
    tags: BTreeMap<String, String>,
) -> (u16, String) {
    if !rec.players.iter().any(|p| p.player_id == local_pid) {
        if rec.players.len() >= rec.max_players.max(1) as usize {
            return (409, error_json(409, "ERR_LOBBY_FULL", "lobby is full"));
        }
        rec.players.push(LobbyPlayerRec {
            player_id: local_pid.to_string(),
            tags,
            joined: iso_utc(unix_secs()),
        });
    }
    if let Some(lan) = crate::net::lan_if_started() {
        let already_owner = rec.lan_id.as_deref().is_some_and(|id| lan.is_owner(id));
        if !already_owner {
            if let Some(ref target) = rec.lan_lobby {
                let _ = lan.join(target);
            } else if let Some(lan_id) = rec.lan_id.as_deref() {
                let _ = lan.join_by_id(LOBBY_NS, lan_id);
            }
        }
    }
    if let Err(err) = publish_lobby_to_lan(&mut rec) {
        return (500, error_json(500, "ERR_LAN_SYNC", &err.to_string()));
    }
    let lobby_id = rec.lobby_id.clone();
    let resp = rec.to_json().to_string();
    let evicted = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        st.insert_lobby(lobby_id.clone(), rec)
    };
    leave_lan_lobbies(evicted);
    emit_lobby_event("PlayerJoined", &lobby_id);
    (200, resp)
}

fn remove_player_from_lobby(
    id: &str,
    local_pid: &str,
    target_pid: &str,
    kicked: bool,
) -> (u16, String) {
    let (disbanded, left_lan_id, destroy_lan_id, prev_snap, snap) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        let Some(lobby) = st.lobbies.get_mut(id) else {
            return (
                404,
                error_json(404, "ERR_LOBBY_NOT_FOUND", "lobby not found"),
            );
        };
        if kicked && lobby.host != local_pid {
            return (
                403,
                error_json(403, "ERR_FORBIDDEN", "only lobby host can kick"),
            );
        }
        let prev = kicked.then(|| lobby.clone());
        lobby.players.retain(|p| p.player_id != target_pid);
        if lobby.players.is_empty() {
            let removed = st.remove_lobby(id);
            (true, None, removed.and_then(|r| r.lan_id), None, None)
        } else if !kicked {
            let removed = st.remove_lobby(id);
            (false, removed.and_then(|r| r.lan_id), None, None, None)
        } else {
            if lobby.host == target_pid
                && let Some(first) = lobby.players.first()
            {
                lobby.host = first.player_id.clone();
            }
            (false, None, None, prev, Some(lobby.clone()))
        }
    };

    if disbanded {
        if let Some(lan_id) = destroy_lan_id
            && let Some(lan) = crate::net::lan_if_started()
        {
            let _ = lan.destroy(&lan_id);
        }
        emit_lobby_event("LobbyDisbanded", id);
    } else if let Some(lan_id) = left_lan_id {
        if let Some(lan) = crate::net::lan_if_started() {
            let _ = lan.leave(&lan_id);
        }
        emit_lobby_event("PlayerLeft", id);
    } else if let Some(mut s) = snap {
        if let Err(err) = publish_lobby_to_lan(&mut s) {
            crate::log!("beamable lobbies: kick publish failed for {id}: {err}");
            if let Some(prev) = prev_snap {
                let evicted = {
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
                    st.insert_lobby(id.to_string(), prev)
                };
                leave_lan_lobbies(evicted);
            }
            return (
                500,
                error_json(500, "ERR_LAN_SYNC_FAILED", "failed to sync kick to LAN"),
            );
        }
        sync_lobby_lan_id(id, s.lan_id.as_deref());
        emit_lobby_event("PlayerKicked", id);
    } else {
        emit_lobby_event("PlayerLeft", id);
    }
    (200, "{}".to_string())
}

/// Handles `/api/matchmaking/*` and `/api/players/{playerId}/matchmaking/tickets`.
pub fn handle_matchmaking(method: &str, path: &str, body: &str) -> (u16, String) {
    let (tag, _) = local_identity();
    let local_pid = tag.to_string();
    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body).unwrap_or(Json::Null);

    match (method, segs.as_slice()) {
        ("POST", ["api", "matchmaking", "tickets"]) => {
            let now_secs = unix_secs();
            let created = iso_utc(now_secs);
            let wait_secs = parsed
                .get("maxWaitDurationSecs")
                .as_i64()
                .unwrap_or(60)
                .clamp(5, 600);
            let expires = iso_utc(now_secs + wait_secs);
            let mut players: Vec<String> = parsed
                .get("players")
                .as_arr()
                .iter()
                .take(64)
                .filter_map(|v| v.as_str().map(|s| s.chars().take(64).collect()))
                .collect();
            if players.is_empty() {
                players.push(local_pid.clone());
            }
            let mut match_types: Vec<String> = parsed
                .get("matchTypes")
                .as_arr()
                .iter()
                .take(32)
                .filter_map(|v| v.as_str().map(|s| s.chars().take(64).collect()))
                .collect();
            if match_types.is_empty() {
                match_types.push("default".to_string());
            }
            let team = parsed.get_str("team").unwrap_or("team_0").to_string();
            let match_type = match_types
                .first()
                .cloned()
                .unwrap_or_else(|| "default".to_string());

            // Immediately create or join a matching LAN lobby so LAN matchmaking completes cleanly.
            let existing_lobby = discover_all_lobbies()
                .into_iter()
                .find(|l| l.restriction != "Closed" && l.match_type == match_type);
            let lobby_id = if let Some(l) = existing_lobby {
                let id = l.lobby_id.clone();
                let (code, err_body) = join_lobby_by_rec(l, &local_pid, BTreeMap::new());
                if !(200..300).contains(&code) {
                    return (code, err_body);
                }
                id
            } else {
                let create_body = Json::obj(vec![
                    ("name", Json::str(format!("Match {match_type}"))),
                    ("matchType", Json::str(&match_type)),
                    ("restriction", Json::str("Open")),
                    ("maxPlayers", Json::int(8)),
                ])
                .to_string();
                let (code, b) = handle_lobbies("POST", "/api/lobbies", &create_body);
                if !(200..300).contains(&code) {
                    return (code, b);
                }
                let Some(id) = Json::parse(&b).and_then(|j| j.get_str("lobbyId").map(String::from))
                else {
                    return (
                        500,
                        error_json(500, "ERR_LAN_SYNC_FAILED", "lobby response missing lobbyId"),
                    );
                };
                id
            };

            let ticket_id = uuid();
            let match_id = uuid();
            let mut lan_id = None;
            if let Some(lan) = crate::net::lan_if_started() {
                let mut lob = Lobby::new(MATCH_NS);
                lob.id = match_id.clone();
                lob.max_members = 8;
                lob.permission = Permission::Public;
                lob.attrs = vec![
                    pub_attr("beam_match_id", match_id.as_str()),
                    pub_attr("beam_match_type", match_type.as_str()),
                    pub_attr("beam_lobby_id", lobby_id.as_str()),
                ];
                match lan.create_lobby(lob) {
                    Ok(created_lan) => lan_id = Some(created_lan.id),
                    Err(err) => {
                        crate::log!("beamable matchmaking: lan.create_lobby failed: {err:?}");
                        return (
                            500,
                            error_json(500, "ERR_LAN_SYNC_FAILED", "failed to create match lobby"),
                        );
                    }
                }
            }

            let ticket = TicketRec {
                ticket_id: ticket_id.clone(),
                status: "Found".to_string(),
                created: created.clone(),
                expires,
                players: players.clone(),
                match_type: match_type.clone(),
                match_id: match_id.clone(),
                lobby_id,
                team,
                lan_id,
            };
            let match_rec = MatchRec {
                match_id: match_id.clone(),
                status: "Ready".to_string(),
                created,
                match_type: match_type.clone(),
                players,
                tickets: vec![ticket.clone()],
            };
            let ticket_json = ticket.to_json();
            let evicted_ticket_lids = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
                let mut evicted = Vec::new();
                while st.tickets.len() >= MAX_TICKETS {
                    let Some(oldest) = st.ticket_order.pop_front() else {
                        break;
                    };
                    if let Some(lid) = st.tickets.remove(&oldest).and_then(|t| t.lan_id) {
                        evicted.push(lid);
                    }
                }
                while st.matches.len() >= MAX_MATCHES {
                    let Some(oldest) = st.match_order.pop_front() else {
                        break;
                    };
                    st.matches.remove(&oldest);
                }
                st.ticket_order.push_back(ticket_id.clone());
                st.match_order.push_back(match_id.clone());
                st.tickets.insert(ticket_id.clone(), ticket);
                st.matches.insert(match_id, match_rec);
                evicted
            };
            if !evicted_ticket_lids.is_empty()
                && let Some(lan) = crate::net::lan_if_started()
            {
                for lid in evicted_ticket_lids {
                    let _ = lan.destroy(&lid);
                }
            }

            // Broadcast both Unreal/Unity matchmaking notification contexts.
            let remote_payload = Json::obj(vec![
                ("id", Json::str(&ticket_id)),
                ("event", Json::str("MatchCreated")),
            ])
            .to_string();
            ws::broadcast_notification("matchmaking.update", &remote_payload);
            ws::broadcast_notification(
                &format!("matchmaking.update.{match_type}"),
                &ticket_json.to_string(),
            );

            (
                200,
                Json::obj(vec![("tickets", Json::Arr(vec![ticket_json]))]).to_string(),
            )
        }
        ("GET", ["api", "matchmaking", "tickets"]) => {
            let st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
            let tickets: Vec<Json> = st.tickets.values().map(TicketRec::to_json).collect();
            (
                200,
                Json::obj(vec![("tickets", Json::Arr(tickets))]).to_string(),
            )
        }
        ("GET", ["api", "matchmaking", "tickets", id]) => {
            let st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
            match st.tickets.get(*id) {
                Some(t) => (200, t.to_json().to_string()),
                None => (
                    404,
                    error_json(404, "ERR_NOT_FOUND", "matchmaking ticket not found"),
                ),
            }
        }
        ("DELETE", ["api", "matchmaking", "tickets", id]) => {
            let lan_id = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
                let removed = st.tickets.remove(*id);
                if removed.is_some() {
                    st.ticket_order.retain(|k| k != *id);
                }
                removed.and_then(|t| t.lan_id)
            };
            if let Some(lid) = lan_id
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.destroy(&lid);
            }
            (204, String::new())
        }
        ("GET", ["api", "players", player_id, "matchmaking", "tickets"]) => {
            let st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
            let tickets: Vec<Json> = st
                .tickets
                .values()
                .filter(|t| t.players.iter().any(|p| p == *player_id))
                .map(TicketRec::to_json)
                .collect();
            (
                200,
                Json::obj(vec![("tickets", Json::Arr(tickets))]).to_string(),
            )
        }
        ("GET", ["api", "matchmaking", "matches", id]) => {
            let st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
            match st.matches.get(*id) {
                Some(m) => (200, m.to_json().to_string()),
                None => (404, error_json(404, "ERR_NOT_FOUND", "match not found")),
            }
        }
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "matchmaking endpoint not found"),
        ),
    }
}

mod routes;
pub use routes::handle_lobbies;

#[cfg(test)]
mod tests;
