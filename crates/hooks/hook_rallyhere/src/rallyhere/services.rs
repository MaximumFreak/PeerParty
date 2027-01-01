//! The simple services (`API §4`): time, key-values, events, friends, presence, matches,
//! recently played, performance stats and developer files.
//!
//! A match's data is kept under the game's folder (`matches.json`, the last `MAX_MATCHES`);
//! the files a game uploads are checked, then dropped. What the game sends is bounded here:
//! sizes, counts, and the fields that are kept.

use super::users::{self, ANON, player_uuid};
use super::{Reply, State, World, etag_of, now_iso};
use crate::util::json::Json;
use crate::util::local_store;
use std::collections::HashSet;

/// The matches kept (the least recently changed are dropped).
pub const MAX_MATCHES: usize = 50;
/// The most one match, with its players, may take once serialized.
const MAX_MATCH_BYTES: usize = 256 * 1024;
/// The most one PATCH body may take.
const MAX_PATCH_BYTES: usize = 64 * 1024;
const MAX_ENTRIES: usize = 64;
/// The most a developer file may take.
pub const MAX_FILE: usize = 1 << 20;
const MAX_FILE_NAME: usize = 128;

// ---- time, kv, events ----

pub fn time() -> Reply {
    Reply::ok(Json::str(now_iso()))
}

/// `GET /config/v2/kv`.
pub fn kv(st: &State, if_none_match: Option<&str>) -> Reply {
    let kvs = Json::Obj(
        st.kv
            .iter()
            .map(|(k, v)| (k.clone(), Json::str(v)))
            .collect(),
    );
    let body = Json::obj(vec![
        ("kvs", kvs),
        ("kick_before_hint", Json::str("2020-01-01T00:00:00.000000Z")),
    ])
    .to_string();
    Reply::cached(body, if_none_match)
}

/// `POST /events/v1/events`: accepted and dropped.
pub fn events(body: &Json) -> Reply {
    let n = body.get("event_list").as_arr().len();
    Reply::ok(Json::obj(vec![
        ("posted_events", Json::int(n as i64)),
        ("errors", Json::Arr(Vec::new())),
    ]))
}

// ---- friends ----

/// `GET /friends/v2/player/{uuid}/friend` and `.../block`: the LAN's players, and nobody blocked.
pub fn friends(world: &World, uuid: &str, blocked: bool, query: &[(String, String)]) -> Reply {
    if !uuid.eq_ignore_ascii_case(&player_uuid(world.me)) {
        return Reply::err(400, "error_wrong_user", "not the signed-in player", true);
    }
    let num = |k: &str, d: usize| {
        query
            .iter()
            .find(|(n, _)| n == k)
            .and_then(|(_, v)| v.parse::<usize>().ok())
            .unwrap_or(d)
    };
    let (page, limit) = (num("page", 0), num("limit", 10000).clamp(1, 10000));
    let total = if blocked { 0 } else { world.peers.len() };
    let shown: Vec<Json> = if blocked {
        Vec::new()
    } else {
        let now = now_iso();
        world
            .peers
            .iter()
            .skip(page.saturating_mul(limit))
            .take(limit)
            .map(|p| {
                let u = player_uuid(p.id);
                Json::obj(vec![
                    ("friend_player_uuid", Json::str(&u)),
                    ("status", Json::str("mutual")),
                    ("notes", Json::str("")),
                    ("etag", Json::str(etag_of(&u))),
                    ("last_modified_on", Json::str(&now)),
                ])
            })
            .collect()
    };
    Reply::ok(Json::obj(vec![
        ("player_uuid", Json::str(uuid.to_ascii_lowercase())),
        (
            if blocked { "blocked" } else { "friends" },
            Json::Arr(shown),
        ),
        (
            "page",
            Json::obj(vec![
                ("page", Json::int(page as i64)),
                ("limit", Json::int(limit as i64)),
                ("total", Json::int(total as i64)),
            ]),
        ),
    ]))
}

// ---- presence ----

/// What a player's presence says; ours is shared with the LAN (`State::publish`).
#[derive(Clone, Debug, PartialEq)]
pub struct Presence {
    pub status: String,
    pub message: String,
    pub do_not_disturb: bool,
    pub custom_data: Json,
    /// Who the player is on a platform, for their links.
    pub platform: String,
    pub portal_user_id: String,
}

impl Default for Presence {
    fn default() -> Self {
        Presence {
            status: "online".into(),
            message: String::new(),
            do_not_disturb: false,
            custom_data: Json::Obj(Vec::new()),
            platform: ANON.name.into(),
            portal_user_id: String::new(),
        }
    }
}

const MAX_PUBLISHED: usize = 4096;
const MAX_STATUS: usize = 64;
const MAX_MESSAGE: usize = 256;
const MAX_CUSTOM: usize = 2048;

impl Presence {
    /// The text this presence goes over the LAN as.
    pub fn encode(&self) -> String {
        Json::obj(vec![
            ("status", Json::str(&self.status)),
            ("message", Json::str(&self.message)),
            ("do_not_disturb", Json::Bool(self.do_not_disturb)),
            ("custom_data", self.custom_data.clone()),
            ("platform", Json::str(&self.platform)),
            ("portal_user_id", Json::str(&self.portal_user_id)),
        ])
        .to_string()
    }

    /// A presence another copy published: untrusted, bounded and rebuilt field by field.
    pub fn decode(text: &str) -> Option<Presence> {
        if text.len() > MAX_PUBLISHED {
            return None;
        }
        let j = Json::parse(text)?;
        let s = |k: &str, max: usize, d: &str| {
            j.get(k)
                .as_str()
                .filter(|v| v.len() <= max)
                .unwrap_or(d)
                .to_string()
        };
        let custom = j.get("custom_data");
        let d = Presence::default();
        Some(Presence {
            status: s("status", MAX_STATUS, &d.status),
            message: s("message", MAX_MESSAGE, ""),
            do_not_disturb: j.get("do_not_disturb").as_bool().unwrap_or(false),
            custom_data: if matches!(custom, Json::Obj(_)) && custom.to_string().len() <= MAX_CUSTOM
            {
                custom.clone()
            } else {
                d.custom_data
            },
            platform: users::platform_of(j.get("platform").as_str().unwrap_or_default())
                .name
                .to_string(),
            portal_user_id: s("portal_user_id", 64, ""),
        })
    }
}

/// `PATCH /presence/v1/player/me/presence`: merges the fields given and tells the LAN.
pub fn patch_presence(st: &mut State, body: &Json) -> Reply {
    if !matches!(body, Json::Obj(_)) {
        return Reply::err(400, "error_invalid_data", "a JSON object is expected", true);
    }
    let mut p = st.presence.clone();
    for (key, max, slot) in [
        ("status", MAX_STATUS, &mut p.status),
        ("message", MAX_MESSAGE, &mut p.message),
    ] {
        match body.get(key) {
            Json::Null => {}
            Json::Str(s) if s.len() <= max => *slot = s.clone(),
            _ => {
                return Reply::err(
                    400,
                    "error_invalid_data",
                    &format!("{key} is too long or not text"),
                    true,
                );
            }
        }
    }
    match body.get("do_not_disturb") {
        Json::Null => {}
        Json::Bool(b) => p.do_not_disturb = *b,
        _ => {
            return Reply::err(
                400,
                "error_invalid_data",
                "do_not_disturb is not a boolean",
                true,
            );
        }
    }
    match body.get("custom_data") {
        Json::Null => {}
        c @ Json::Obj(_) if c.to_string().len() <= MAX_CUSTOM => p.custom_data = c.clone(),
        _ => {
            return Reply::err(
                400,
                "error_invalid_data",
                "custom_data is too big or not an object",
                true,
            );
        }
    }
    st.presence = p;
    st.publish();
    Reply::empty(200)
}

/// `GET /presence/v1/player/uuid/{uuid}/presence`: ours, or a LAN player's.
pub fn get_presence(world: &World, st: &State, uuid: &str, if_none_match: Option<&str>) -> Reply {
    let Some(peer) = users::peer_of(world, uuid) else {
        return Reply::err(404, "player_not_found", "no such player", true);
    };
    let p = world.presence_of(st, peer);
    let body = Json::obj(vec![
        ("status", Json::str(&p.status)),
        ("message", Json::str(&p.message)),
        ("platform", Json::str(&p.platform)),
        ("display_name", Json::str(world.name_of(peer))),
        ("custom_data", p.custom_data.clone()),
        ("player_uuid", Json::str(player_uuid(peer))),
        ("do_not_disturb", Json::Bool(p.do_not_disturb)),
    ])
    .to_string();
    Reply::cached(body, if_none_match)
}

// ---- matches ----

const MATCH_FIELDS: [&str; 11] = [
    "type",
    "state",
    "start_timestamp",
    "end_timestamp",
    "duration_seconds",
    "custom_data",
    "correlation_id",
    "sessions",
    "instances",
    "allocations",
    "segments",
];
const MATCH_LISTS: [&str; 4] = ["sessions", "instances", "allocations", "segments"];
const PLAYER_FIELDS: [&str; 10] = [
    "team_id",
    "party_session_id",
    "placement",
    "joined_match_timestamp",
    "left_match_timestamp",
    "duration_seconds",
    "starting_rank",
    "finishing_rank",
    "custom_data",
    "player_uuid",
];

use super::set_json_field as set;

fn field<'a>(o: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    o.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// An id or uuid from a path: short, letters, digits and `-`.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn bad(what: &str) -> Reply {
    Reply::err(400, "error_invalid_data", what, true)
}

fn same_id(o: &[(String, Json)], key: &str, id: &str) -> bool {
    field(o, key)
        .and_then(Json::as_str)
        .is_some_and(|v| v.eq_ignore_ascii_case(id))
}

fn find(st: &State, id: &str) -> Option<usize> {
    st.matches
        .iter()
        .position(|m| same_id(m.as_obj(), "match_id", id))
}

/// Puts the match at `i` last (the most recently changed) and keeps only the newest ones.
fn keep(st: &mut State, i: usize) -> usize {
    if let Some(m) = st.matches.remove(i) {
        st.matches.push_back(m);
    }
    while st.matches.len() > MAX_MATCHES {
        st.matches.pop_front();
    }
    st.matches.len().saturating_sub(1)
}

/// Merges a player's fields given in `body` into `player` (an object).
fn merge_player(player: &mut Vec<(String, Json)>, body: &Json, now: &str) {
    for f in PLAYER_FIELDS {
        let v = body.get(f);
        if !v.is_null() {
            set(player, f, v.clone());
        }
    }
    set(player, "last_modified_timestamp", Json::str(now));
}

fn player_slot<'a>(
    players: &'a mut Vec<Json>,
    uuid: &str,
    now: &str,
) -> Option<&'a mut Vec<(String, Json)>> {
    let i = players
        .iter()
        .position(|p| matches!(p, Json::Obj(_)) && same_id(p.as_obj(), "player_uuid", uuid))
        .unwrap_or_else(|| {
            players.push(Json::obj(vec![
                ("player_uuid", Json::str(uuid.to_ascii_lowercase())),
                ("created_timestamp", Json::str(now)),
            ]));
            players.len() - 1
        });
    match players.get_mut(i) {
        Some(Json::Obj(o)) => Some(o),
        _ => None,
    }
}

/// Checks one array of a PATCH body: an array of at most `MAX_ENTRIES` objects.
fn entries<'a>(body: &'a Json, key: &str) -> Result<&'a [Json], Reply> {
    match body.get(key) {
        Json::Null => Ok(&[]),
        Json::Arr(a) if a.len() <= MAX_ENTRIES && a.iter().all(|e| matches!(e, Json::Obj(_))) => {
            Ok(a)
        }
        _ => Err(bad(&format!("{key} must be a short list of objects"))),
    }
}

/// `PATCH /match/v1/match/{id}`: creates the match or merges into it.
pub fn patch_match(st: &mut State, id: &str, body: &Json, size: usize) -> Reply {
    if !valid_id(id) {
        return bad("not a match id");
    }
    if !matches!(body, Json::Obj(_)) || size > MAX_PATCH_BYTES {
        return bad("a small JSON object is expected");
    }
    if !body.get("state").is_null()
        && !matches!(body.get("state").as_str(), Some("pending" | "closed"))
    {
        return bad("state is pending or closed");
    }
    for l in MATCH_LISTS {
        if let Err(r) = entries(body, l) {
            return r;
        }
    }
    let players = match entries(body, "players") {
        Ok(p) => p,
        Err(r) => return r,
    };
    if players
        .iter()
        .any(|p| !p.get("player_uuid").as_str().is_some_and(valid_id))
    {
        return bad("a player needs a player_uuid");
    }
    let now = now_iso();
    let (mut m, existing) = match find(st, id) {
        Some(i) => match st.matches.get(i) {
            Some(entry) => (entry.as_obj().to_vec(), Some(i)),
            None => (
                vec![
                    ("match_id".to_string(), Json::str(id)),
                    ("created_timestamp".to_string(), Json::str(&now)),
                ],
                None,
            ),
        },
        None => (
            vec![
                ("match_id".to_string(), Json::str(id)),
                ("created_timestamp".to_string(), Json::str(&now)),
            ],
            None,
        ),
    };
    for f in MATCH_FIELDS {
        let v = body.get(f);
        if !v.is_null() {
            set(&mut m, f, v.clone());
        }
    }
    if !players.is_empty() {
        let mut all: Vec<Json> = field(&m, "players")
            .map(|p| p.as_arr().to_vec())
            .unwrap_or_default();
        for p in players {
            let uuid = p.get("player_uuid").as_str().unwrap_or_default();
            if all.len() >= MAX_ENTRIES
                && !all.iter().any(|x| same_id(x.as_obj(), "player_uuid", uuid))
            {
                return bad("too many players");
            }
            let Some(slot) = player_slot(&mut all, uuid, &now) else {
                return bad("invalid player entry");
            };
            merge_player(slot, p, &now);
        }
        set(&mut m, "players", Json::Arr(all));
    }
    set(&mut m, "last_modified_timestamp", Json::str(&now));
    let m = Json::Obj(m);
    if m.to_string().len() > MAX_MATCH_BYTES {
        return bad("the match is too big");
    }
    let reply = Reply::ok(m.clone());
    match existing {
        Some(i) => {
            if let Some(slot) = st.matches.get_mut(i) {
                *slot = m;
            }
            keep(st, i);
        }
        None => {
            st.matches.push_back(m);
            let last = st.matches.len() - 1;
            keep(st, last);
        }
    }
    st.save_matches();
    reply
}

/// `PATCH /match/v1/player/{uuid}/match/{id}`: a player's part of a match (404 when the
/// match is unknown).
pub fn patch_player(st: &mut State, uuid: &str, id: &str, body: &Json, size: usize) -> Reply {
    if !valid_id(id) || !valid_id(uuid) {
        return bad("not an id");
    }
    if !matches!(body, Json::Obj(_)) || size > MAX_PATCH_BYTES {
        return bad("a small JSON object is expected");
    }
    let Some(i) = find(st, id) else {
        return Reply::err(404, "match_not_found", "no such match", true);
    };
    let Some(existing_match) = st.matches.get(i) else {
        return Reply::err(404, "match_not_found", "no such match", true);
    };
    let now = now_iso();
    let mut m = existing_match.as_obj().to_vec();
    let mut all: Vec<Json> = field(&m, "players")
        .map(|p| p.as_arr().to_vec())
        .unwrap_or_default();
    if all.len() >= MAX_ENTRIES && !all.iter().any(|x| same_id(x.as_obj(), "player_uuid", uuid)) {
        return bad("too many players");
    }
    let mut player = {
        let Some(slot) = player_slot(&mut all, uuid, &now) else {
            return bad("invalid player entry");
        };
        merge_player(slot, body, &now);
        // The path names the player, whatever the body says.
        set(slot, "player_uuid", Json::str(uuid.to_ascii_lowercase()));
        slot.clone()
    };
    set(&mut m, "players", Json::Arr(all));
    set(&mut m, "last_modified_timestamp", Json::str(&now));
    if Json::Obj(m.clone()).to_string().len() > MAX_MATCH_BYTES {
        return bad("the match is too big");
    }
    let mut without = m.clone();
    without.retain(|(k, _)| k != "players");
    player.push(("match".to_string(), Json::Obj(without)));
    if let Some(slot) = st.matches.get_mut(i) {
        *slot = Json::Obj(m);
    }
    keep(st, i);
    st.save_matches();
    Reply::ok(Json::Obj(player))
}

/// `GET /match/v1/player/{uuid}/recently-played`: the players met in the kept matches, the
/// most recent match first.
pub fn recently_played(st: &State, uuid: &str) -> Reply {
    let mut met: Vec<Json> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for m in st.matches.iter().rev() {
        let players = field(m.as_obj(), "players")
            .map(Json::as_arr)
            .unwrap_or_default();
        if !players
            .iter()
            .any(|p| same_id(p.as_obj(), "player_uuid", uuid))
        {
            continue;
        }
        for p in players {
            let Some(u) = field(p.as_obj(), "player_uuid").and_then(Json::as_str) else {
                continue;
            };
            if u.eq_ignore_ascii_case(uuid) || met.len() >= 200 {
                continue;
            }
            if !seen.insert(u.to_ascii_lowercase()) {
                continue;
            }
            met.push(Json::obj(vec![
                ("player_uuid", Json::str(u)),
                (
                    "match_id",
                    field(m.as_obj(), "match_id").cloned().unwrap_or(Json::Null),
                ),
                (
                    "last_modified_timestamp",
                    field(m.as_obj(), "last_modified_timestamp")
                        .cloned()
                        .unwrap_or(Json::Null),
                ),
            ]));
        }
    }
    Reply::ok(Json::obj(vec![("players", Json::Arr(met))]))
}

/// `POST /match/v1/pex/{host|client}`: performance stats, dropped.
pub fn pex(which: &str) -> Reply {
    if which == "host" {
        Reply::err(403, "insufficient_permissions", "no permission", true)
    } else {
        Reply::empty(204)
    }
}

// ---- developer files ----

/// `PUT /file/v1/developer-file/match/{match_id}/{file_name}`: checked as the service does
/// (the match id, the name, 1 MiB at most), then dropped, as the performance stats are. A
/// game sends one per match (a performance summary for its developers): nobody reads them
/// here, and kept they would only fill the disk.
pub fn put_file(match_id: &str, name: &str, body: &[u8]) -> Reply {
    if !valid_id(match_id) {
        return bad("not a match id");
    }
    if local_store::file_name(name).is_none_or(|f| f.len() > MAX_FILE_NAME) {
        return bad("not a file name");
    }
    if body.len() > MAX_FILE {
        return Reply::err(413, "error_file_too_large", "the file is over 1 MiB", true);
    }
    Reply::ok(Json::Obj(Vec::new()))
}

#[cfg(test)]
mod tests;
