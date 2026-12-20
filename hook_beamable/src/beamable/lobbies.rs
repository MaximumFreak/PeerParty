//! Beamable Lobbies (`/api/lobbies*`, `/api/players/{id}/lobbies`) and Matchmaking
//! (`/api/matchmaking/*`, `/api/players/{id}/matchmaking/tickets`) backed by
//! PeerParty's LAN lobby & messaging core.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lobby, Permission, Query, Value};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{random_text, uuid};
use crate::util::json::Json;

use super::auth::{error_json, gamer_tag_of, iso_utc, local_identity, unix_secs};
use super::{LOBBY_NS, MATCH_NS, ws};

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
        if let Some(pj) = attr_str(l, "beam_players")
            && let Some(parsed) = Json::parse(&pj)
        {
            for item in parsed.as_arr() {
                if let Some(p) = LobbyPlayerRec::from_json(item) {
                    players.push(p);
                }
            }
        }
        for m in &l.members {
            let pid = gamer_tag_of(m.id).to_string();
            if !players.iter().any(|p| p.player_id == pid) {
                players.push(LobbyPlayerRec {
                    player_id: pid,
                    tags: BTreeMap::new(),
                    joined: created.clone(),
                });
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
    tickets: HashMap<String, TicketRec>,
    matches: HashMap<String, MatchRec>,
}

fn state() -> &'static Mutex<LobbyState> {
    static STATE: OnceLock<Mutex<LobbyState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("beamable.lobbies", LobbyState::default()))
}

fn pub_attr(key: &str, value: &str) -> Attr {
    Attr {
        key: key.to_string(),
        value: Value::Str(value.to_string()),
        public: true,
    }
}

fn attr_str(l: &Lobby, key: &str) -> Option<String> {
    l.attrs
        .iter()
        .find(|a| a.key == key)
        .map(|a| match &a.value {
            Value::Str(s) => s.clone(),
            Value::Int(n) => n.to_string(),
            Value::Double(d) => d.to_string(),
            Value::Bool(b) => b.to_string(),
        })
}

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

fn publish_lobby_to_lan(rec: &mut LobbyRec) {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    let mut lob = Lobby::new(LOBBY_NS);
    lob.id = rec.lobby_id.clone();
    lob.max_members = rec.max_players.max(1) as u32;
    lob.permission = Permission::Public;
    lob.attrs = lobby_to_lan_attrs(rec);
    if let Some(lan_id) = rec.lan_id.as_deref() {
        if lan.is_owner(lan_id) {
            let _ = lan.update(lan_id, Some(&lob), &[], &[]);
        }
    } else if let Ok(created) = lan.create_lobby(lob) {
        rec.lan_id = Some(created.id);
    }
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
                        by_id.entry(rec.lobby_id.clone()).or_insert(rec);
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

fn parse_query_param<'a>(query: Option<&'a str>, key: &str) -> Option<&'a str> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k.eq_ignore_ascii_case(key)
        {
            return Some(v);
        }
    }
    None
}

/// Handles `/api/lobbies*` and `/api/players/{playerId}/lobbies`.
pub fn handle_lobbies(method: &str, path: &str, body: &str) -> (u16, String) {
    let (tag, _) = local_identity();
    let local_pid = tag.to_string();
    let (clean, query) = match path.split_once('?') {
        Some((c, q)) => (c, Some(q)),
        None => (path, None),
    };
    let clean = clean.trim_end_matches('/');
    let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    let parsed = Json::parse(body).unwrap_or(Json::Null);

    match (method, segs.as_slice()) {
        ("GET", ["api", "lobbies"]) => {
            let skip = parse_query_param(query, "Skip")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let limit = parse_query_param(query, "Limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(50)
                .clamp(1, 100);
            let match_type = parse_query_param(query, "MatchType").unwrap_or("");
            let list: Vec<Json> = discover_all_lobbies()
                .into_iter()
                .filter(|l| l.restriction != "Closed")
                .filter(|l| match_type.is_empty() || l.match_type == match_type)
                .skip(skip)
                .take(limit)
                .map(|l| l.to_json())
                .collect();
            (
                200,
                Json::obj(vec![("results", Json::Arr(list))]).to_string(),
            )
        }
        ("POST", ["api", "lobbies"]) => {
            let lobby_id = uuid();
            let now = iso_utc(unix_secs());
            let name = parsed.get_str("name").unwrap_or("LAN Lobby").to_string();
            let description = parsed.get_str("description").unwrap_or("").to_string();
            let restriction = parsed
                .get_str("restriction")
                .filter(|s| !s.is_empty())
                .unwrap_or("Open")
                .to_string();
            let match_type = parsed.get_str("matchType").unwrap_or("").to_string();
            let max_players = parsed.get("maxPlayers").as_i64().unwrap_or(8).clamp(1, 100) as i32;
            let passcode_len = parsed
                .get("passcodeLength")
                .as_u64()
                .unwrap_or(if restriction == "Closed" { 6 } else { 0 })
                .clamp(0, 16) as usize;
            let passcode = if passcode_len > 0 {
                random_text(passcode_len, PASSCODE_ALPHABET)
            } else {
                String::new()
            };
            let mut data = BTreeMap::new();
            for (k, v) in parsed.get("data").as_obj() {
                if data.len() < MAX_DATA_ENTRIES {
                    data.insert(
                        k.clone(),
                        v.as_str()
                            .map(String::from)
                            .unwrap_or_else(|| v.to_string()),
                    );
                }
            }
            let host_player = LobbyPlayerRec {
                player_id: local_pid.clone(),
                tags: parse_tags(parsed.get("playerTags").as_arr()),
                joined: now.clone(),
            };
            let mut rec = LobbyRec {
                lobby_id: lobby_id.clone(),
                lan_id: None,
                lan_lobby: None,
                match_type,
                created: now,
                name,
                description,
                host: local_pid,
                players: vec![host_player],
                passcode,
                restriction,
                max_players,
                data,
            };
            publish_lobby_to_lan(&mut rec);
            let resp = rec.to_json().to_string();
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
                if st.lobbies.len() >= MAX_LOBBIES
                    && let Some(first) = st.lobbies.keys().next().cloned()
                {
                    st.lobbies.remove(&first);
                }
                st.lobbies.insert(lobby_id.clone(), rec);
            }
            emit_lobby_event("LobbyCreated", &lobby_id);
            (200, resp)
        }
        ("PUT", ["api", "lobbies", "passcode"]) => {
            let code = parsed.get_str("passcode").unwrap_or("").trim();
            if code.is_empty() {
                return (
                    400,
                    error_json(400, "ERR_INVALID_PASSCODE", "passcode is required"),
                );
            }
            let found = discover_all_lobbies()
                .into_iter()
                .find(|l| !l.passcode.is_empty() && l.passcode.eq_ignore_ascii_case(code));
            let Some(target) = found else {
                return (
                    404,
                    error_json(404, "ERR_LOBBY_NOT_FOUND", "no lobby matches passcode"),
                );
            };
            join_lobby_by_rec(target, &local_pid, parse_tags(parsed.get("tags").as_arr()))
        }
        ("GET", ["api", "lobbies", id]) => {
            let found = discover_all_lobbies()
                .into_iter()
                .find(|l| l.lobby_id == *id);
            match found {
                Some(l) => (200, l.to_json().to_string()),
                None => (
                    404,
                    error_json(404, "ERR_LOBBY_NOT_FOUND", "lobby not found"),
                ),
            }
        }
        ("PUT", ["api", "lobbies", id]) => {
            let found = discover_all_lobbies()
                .into_iter()
                .find(|l| l.lobby_id == *id);
            let Some(target) = found else {
                return (
                    404,
                    error_json(404, "ERR_LOBBY_NOT_FOUND", "lobby not found"),
                );
            };
            join_lobby_by_rec(target, &local_pid, parse_tags(parsed.get("tags").as_arr()))
        }
        ("DELETE", ["api", "lobbies", id]) => {
            let target_pid = parsed
                .get_str("playerId")
                .filter(|s| !s.is_empty())
                .unwrap_or(&local_pid)
                .to_string();
            let kicked = target_pid != local_pid;
            remove_player_from_lobby(id, &target_pid, kicked)
        }
        ("PUT", ["api", "lobbies", id, "metadata"]) => {
            let mut updated: Option<LobbyRec> = None;
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
                if let Some(lobby) = st.lobbies.get_mut(*id) {
                    if let Some(n) = parsed.get_str("name") {
                        lobby.name = n.to_string();
                    }
                    if let Some(d) = parsed.get_str("description") {
                        lobby.description = d.to_string();
                    }
                    if let Some(r) = parsed.get_str("restriction") {
                        lobby.restriction = r.to_string();
                    }
                    if let Some(mt) = parsed.get_str("matchType") {
                        lobby.match_type = mt.to_string();
                    }
                    if let Some(mp) = parsed.get("maxPlayers").as_i64() {
                        lobby.max_players = mp.clamp(1, 100) as i32;
                    }
                    if let Some(nh) = parsed.get_str("newHost")
                        && !nh.is_empty()
                    {
                        lobby.host = nh.to_string();
                    }
                    for (k, v) in parsed.get("data").get("updates").as_obj() {
                        if lobby.data.len() < MAX_DATA_ENTRIES || lobby.data.contains_key(k) {
                            lobby.data.insert(
                                k.clone(),
                                v.as_str()
                                    .map(String::from)
                                    .unwrap_or_else(|| v.to_string()),
                            );
                        }
                    }
                    for del in parsed.get("data").get("deletes").as_arr() {
                        if let Some(k) = del.as_str() {
                            lobby.data.remove(k);
                        }
                    }
                    updated = Some(lobby.clone());
                }
            }
            let Some(mut snap) = updated else {
                return (
                    404,
                    error_json(404, "ERR_LOBBY_NOT_FOUND", "lobby not found"),
                );
            };
            publish_lobby_to_lan(&mut snap);
            sync_lobby_lan_id(id, snap.lan_id.as_deref());
            let resp = snap.to_json().to_string();
            emit_lobby_event("DataChanged", id);
            (200, resp)
        }
        ("PUT", ["api", "lobbies", id, "tags"]) => {
            let target_pid = parsed
                .get_str("playerId")
                .filter(|s| !s.is_empty())
                .unwrap_or(&local_pid)
                .to_string();
            let replace = parsed.get_bool("replace") == Some(true);
            let new_tags = parse_tags(parsed.get("tags").as_arr());
            let mut updated: Option<LobbyRec> = None;
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
                if let Some(lobby) = st.lobbies.get_mut(*id)
                    && let Some(p) = lobby.players.iter_mut().find(|p| p.player_id == target_pid)
                {
                    if replace {
                        p.tags = new_tags;
                    } else {
                        for (k, v) in new_tags {
                            if p.tags.len() < MAX_TAGS || p.tags.contains_key(&k) {
                                p.tags.insert(k, v);
                            }
                        }
                    }
                    updated = Some(lobby.clone());
                }
            }
            let Some(mut snap) = updated else {
                return (
                    404,
                    error_json(404, "ERR_LOBBY_NOT_FOUND", "lobby or player not found"),
                );
            };
            publish_lobby_to_lan(&mut snap);
            sync_lobby_lan_id(id, snap.lan_id.as_deref());
            let resp = snap.to_json().to_string();
            emit_lobby_event("DataChanged", id);
            (200, resp)
        }
        ("DELETE", ["api", "lobbies", id, "tags"]) => {
            let target_pid = parsed
                .get_str("playerId")
                .filter(|s| !s.is_empty())
                .unwrap_or(&local_pid)
                .to_string();
            let mut updated: Option<LobbyRec> = None;
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
                if let Some(lobby) = st.lobbies.get_mut(*id)
                    && let Some(p) = lobby.players.iter_mut().find(|p| p.player_id == target_pid)
                {
                    for item in parsed.get("tags").as_arr() {
                        if let Some(k) = item.as_str().or_else(|| item.get_str("name")) {
                            p.tags.remove(k);
                        }
                    }
                    updated = Some(lobby.clone());
                }
            }
            let Some(mut snap) = updated else {
                return (
                    404,
                    error_json(404, "ERR_LOBBY_NOT_FOUND", "lobby or player not found"),
                );
            };
            publish_lobby_to_lan(&mut snap);
            sync_lobby_lan_id(id, snap.lan_id.as_deref());
            let resp = snap.to_json().to_string();
            emit_lobby_event("DataChanged", id);
            (200, resp)
        }
        ("POST", ["api", "lobbies", id, "server"]) => {
            emit_lobby_event("DataChanged", id);
            (
                200,
                Json::obj(vec![("lobbyId", Json::str(*id))]).to_string(),
            )
        }
        ("GET", ["api", "players", player_id, "lobbies"]) => {
            let found = discover_all_lobbies()
                .into_iter()
                .find(|l| l.players.iter().any(|p| p.player_id == *player_id));
            match found {
                Some(l) => (200, l.to_json().to_string()),
                None => (
                    404,
                    error_json(404, "ERR_LOBBY_NOT_FOUND", "player is not in a lobby"),
                ),
            }
        }
        ("DELETE", ["api", "players", player_id, "lobbies"]) => {
            let lobby_id = {
                let st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
                st.lobbies
                    .values()
                    .find(|l| l.players.iter().any(|p| p.player_id == *player_id))
                    .map(|l| l.lobby_id.clone())
            };
            if let Some(id) = lobby_id {
                let _ = remove_player_from_lobby(&id, player_id, *player_id != local_pid);
            }
            (200, "{}".to_string())
        }
        _ => (
            404,
            error_json(404, "ERR_NOT_FOUND", "lobby endpoint not found"),
        ),
    }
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
    publish_lobby_to_lan(&mut rec);
    let lobby_id = rec.lobby_id.clone();
    let resp = rec.to_json().to_string();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        st.lobbies.insert(lobby_id.clone(), rec);
    }
    emit_lobby_event("PlayerJoined", &lobby_id);
    (200, resp)
}

fn remove_player_from_lobby(id: &str, target_pid: &str, kicked: bool) -> (u16, String) {
    let (disbanded, left_lan_id, destroy_lan_id, snap) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
        let Some(lobby) = st.lobbies.get_mut(id) else {
            return (
                404,
                error_json(404, "ERR_LOBBY_NOT_FOUND", "lobby not found"),
            );
        };
        lobby.players.retain(|p| p.player_id != target_pid);
        if lobby.players.is_empty() {
            let removed = st.lobbies.remove(id);
            (true, None, removed.and_then(|r| r.lan_id), None)
        } else if !kicked {
            let removed = st.lobbies.remove(id);
            (false, removed.and_then(|r| r.lan_id), None, None)
        } else {
            if lobby.host == target_pid
                && let Some(first) = lobby.players.first()
            {
                lobby.host = first.player_id.clone();
            }
            (false, None, None, Some(lobby.clone()))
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
        publish_lobby_to_lan(&mut s);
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
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            if players.is_empty() {
                players.push(local_pid.clone());
            }
            let mut match_types: Vec<String> = parsed
                .get("matchTypes")
                .as_arr()
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            if match_types.is_empty() {
                match_types.push("default".to_string());
            }
            let team = parsed.get_str("team").unwrap_or("team_0").to_string();
            let match_type = match_types[0].clone();

            // Immediately create or join a matching LAN lobby so LAN matchmaking completes cleanly.
            let existing_lobby = discover_all_lobbies()
                .into_iter()
                .find(|l| l.restriction != "Closed" && l.match_type == match_type);
            let lobby_id = if let Some(l) = existing_lobby {
                let id = l.lobby_id.clone();
                let _ = join_lobby_by_rec(l, &local_pid, BTreeMap::new());
                id
            } else {
                let create_body = Json::obj(vec![
                    ("name", Json::str(format!("Match {match_type}"))),
                    ("matchType", Json::str(&match_type)),
                    ("restriction", Json::str("Open")),
                    ("maxPlayers", Json::int(8)),
                ])
                .to_string();
                let (_, b) = handle_lobbies("POST", "/api/lobbies", &create_body);
                Json::parse(&b)
                    .and_then(|j| j.get_str("lobbyId").map(String::from))
                    .unwrap_or_else(uuid)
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
                if let Ok(created_lan) = lan.create_lobby(lob) {
                    lan_id = Some(created_lan.id);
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
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.lobbies");
                if st.tickets.len() >= MAX_TICKETS
                    && let Some(first) = st.tickets.keys().next().cloned()
                {
                    st.tickets.remove(&first);
                }
                if st.matches.len() >= MAX_MATCHES
                    && let Some(first) = st.matches.keys().next().cloned()
                {
                    st.matches.remove(&first);
                }
                st.tickets.insert(ticket_id.clone(), ticket);
                st.matches.insert(match_id.clone(), match_rec);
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
                st.tickets.remove(*id).and_then(|t| t.lan_id)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lobby_create_passcode_join_metadata_and_leave() {
        let (c1, b1) = handle_lobbies(
            "POST",
            "/api/lobbies",
            r#"{"name":"Co-op Room","restriction":"Closed","passcodeLength":6,"maxPlayers":4,"data":{"map":"arena"}}"#,
        );
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("lobby json");
        let id = j1.get_str("lobbyId").expect("lobbyId").to_string();
        let code = j1.get_str("passcode").expect("passcode").to_string();
        assert_eq!(code.len(), 6);
        assert_eq!(j1.get("data").get_str("map"), Some("arena"));

        let (c2, b2) = handle_lobbies(
            "PUT",
            "/api/lobbies/passcode",
            &format!(r#"{{"passcode":"{code}"}}"#),
        );
        assert_eq!(c2, 200);
        assert_eq!(
            Json::parse(&b2).expect("json").get_str("lobbyId"),
            Some(id.as_str())
        );

        let (c3, b3) = handle_lobbies(
            "PUT",
            &format!("/api/lobbies/{id}/metadata"),
            r#"{"name":"Renamed","data":{"updates":{"mode":"hard"},"deletes":["map"]}}"#,
        );
        assert_eq!(c3, 200);
        let j3 = Json::parse(&b3).expect("json");
        assert_eq!(j3.get_str("name"), Some("Renamed"));
        assert_eq!(j3.get("data").get_str("mode"), Some("hard"));
        assert_eq!(j3.get("data").get_str("map"), None);

        let (c4, _) = handle_lobbies("DELETE", &format!("/api/lobbies/{id}"), "{}");
        assert_eq!(c4, 200);
    }

    #[test]
    fn matchmaking_ticket_resolves_match_and_cancels() {
        let (c1, b1) = handle_matchmaking(
            "POST",
            "/api/matchmaking/tickets",
            r#"{"matchTypes":["game_types.coop"]}"#,
        );
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("json");
        let ticket = j1.get("tickets").as_arr().first().expect("ticket");
        let tid = ticket.get_str("ticketId").expect("ticketId").to_string();
        let mid = ticket.get_str("matchId").expect("matchId").to_string();

        let (c2, b2) = handle_matchmaking("GET", &format!("/api/matchmaking/matches/{mid}"), "");
        assert_eq!(c2, 200);
        assert_eq!(
            Json::parse(&b2).expect("json").get_str("matchId"),
            Some(mid.as_str())
        );

        let (c3, _) = handle_matchmaking("DELETE", &format!("/api/matchmaking/tickets/{tid}"), "");
        assert_eq!(c3, 204);
    }

    #[test]
    fn from_lan_lobby_preserves_remote_lobby_and_members() {
        let mut lob = Lobby::new(LOBBY_NS);
        lob.id = "remote-lob-1".to_string();
        lob.max_members = 4;
        lob.attrs = vec![
            pub_attr("beam_lobby_id", "remote-lob-1"),
            pub_attr("beam_name", "Remote Room"),
            pub_attr("beam_host", "1000000001"),
        ];
        let peer = peerparty_core::PeerId([0x11; 16]);
        lob.members.push(peerparty_core::Member {
            id: peer,
            attrs: Vec::new(),
        });

        let rec = LobbyRec::from_lan_lobby(&lob).expect("parsed lobby");
        assert_eq!(rec.lan_id.as_deref(), Some("remote-lob-1"));
        assert!(rec.lan_lobby.is_some());
        let peer_tag = gamer_tag_of(peer).to_string();
        assert!(rec.players.iter().any(|p| p.player_id == peer_tag));
    }
}
