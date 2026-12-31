//! Sessions (`API §6.1-6.3`) as PeerParty LAN lobbies.
//!
//! A RallyHere session is a lobby in namespace `NS` whose id is the session id and whose
//! owner is the session's leader. The session's own fields (type, region, creation time,
//! joinability, teams, browser info, instance, platform sessions, short code) are lobby
//! attributes; each player's own (team, status, version, client settings, joined time) are
//! its member attributes. Only a member may change its member attributes on the LAN, so
//! what the leader changes for other players (PATCH) is kept in one more lobby attribute,
//! `players`, which wins over the player's own. (No route lets a player change its own
//! team, version or settings after joining: a PATCH is the leader's, so there is no later
//! edit of a player's own to prefer. What a player gave when joining stays under what the
//! leader set until the leader's entry goes: it is cleared when the player joins, leaves,
//! drops or is removed, so a rejoin starts from the player's own.)
//!
//! Every member's copy renders the session JSON from its copy of the lobby alone, the
//! same way (`render`), so all copies answer the same JSON and the same ETag for the same
//! state. The leader is the lobby's owner: when it leaves or drops, the LAN's host
//! migration makes the next member the owner and so the leader.
//!
//! Each copy tells its player of every change to a session it is in (notify.rs): it keeps
//! the lobby as last seen and, after a change of its own (`told`) or the LAN's events
//! (`on_events`), tells what differs (`changes`), once per change.
//!
//! Lobby data comes from other players, so reading it never fails: a missing or malformed
//! attribute reads as unset, and what is read is bounded (`MAX_*`): over a bound an item is
//! dropped or cut, and the first time is logged.

mod events;
mod routes;
#[cfg(test)]
mod tests;

use peerparty_core::sync::{Condvar, traced::Mutex};
use std::collections::HashMap;
use std::sync::{LazyLock, Once, OnceLock};
use std::time::{Duration, Instant};

use peerparty_core::{
    Attr, Event, Filter, JoinResult, Lan, Lobby, LobbyError, Member, MemberStatus, Op, PeerId,
    Permission, Query, Value, find_attr,
};

use super::users::{player_id, player_uuid};
use super::{etag_of, instance_view};
use crate::log;
use crate::util::json::Json;

#[cfg_attr(not(test), expect(unused_imports, reason = "used only by unit tests"))]
pub use events::{Why, changes, on_events, start_pump, told};
#[cfg(feature = "test-util")]
pub use routes::browser_entry;
pub use routes::{
    action, audit, browser, browser_set, create, get, health_config, join, kick, leave,
    my_sessions, patch, queues, regions, templates,
};
pub(super) use routes::{apply, find, no_lan, not_found, not_owner, search};

/// The LAN namespace of RallyHere sessions.
pub const NS: &str = "rallyhere.session";

/// The most teams a session has.
const MAX_TEAMS: i64 = 16;
/// The most players a team holds.
const MAX_TEAM_SIZE: i64 = 64;
/// The longest text kept from a request (a version, a region, a platform name).
pub(super) const MAX_TEXT: usize = 128;
/// The region of a session created without one (`API §6.2`).
const DEFAULT_REGION: &str = "1";
const DEFAULT_TEAM_SIZE: i64 = 4;
/// The most players rendered from one lobby.
const MAX_PLAYERS: usize = 64;
/// The most entries of a custom data map, the longest key and the longest value.
const MAX_ENTRIES: usize = 64;
const MAX_KEY: usize = 64;
pub(super) const MAX_VALUE: usize = 1024;
/// The longest connection string of an instance.
const MAX_CONN: usize = 512;
/// The longest short code kept.
const MAX_SHORT_CODE: usize = 8;
/// The largest attribute read as JSON; a bigger one reads as unset.
pub(super) const MAX_ATTR: usize = 128 * 1024;
/// How long a join (finding the session, then the leader's answer) is waited for.
const JOIN_WAIT: Duration = Duration::from_secs(3);
/// How long a search for sessions (short codes, the browser) is waited for.
const SEARCH_WAIT: Duration = Duration::from_millis(1500);
const CODE_LEN: usize = 5;
const CODE_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

// Lobby attribute keys.
const K_TYPE: &str = "type";
const K_REGION: &str = "region";
const K_CREATED: &str = "created";
const K_JOINABILITY: &str = "joinability";
const K_TEAMS: &str = "teams";
const K_BROWSER: &str = "browser";
pub(super) const K_INSTANCE: &str = "instance";
/// What a stranger may know of the instance (its health and join status, nothing else), for
/// the browser: the leader keeps it in step with `instance` (`Session::to_attrs`).
const K_INSTANCE_STATE: &str = "instance_state";
const K_PLATFORM_SESSION: &str = "platform_session";
/// The longest `psid_b64` taken.
const MAX_PSID: usize = 128;

/// The platform session id a `psid_b64` names: text, without control characters, at most
/// `MAX_PSID` characters encoded. None for anything else.
pub(super) fn decode_psid(psid_b64: &str) -> Option<String> {
    if psid_b64.is_empty() || psid_b64.len() > MAX_PSID {
        return None;
    }
    let text = String::from_utf8(crate::util::encoding::base64_decode(psid_b64)?).ok()?;
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    Some(text)
}

/// The link attribute of a session's `platform_session` list: its first entry's id.
fn link_attr(list: &Json) -> Option<Attr> {
    let psid = list
        .as_arr()
        .first()?
        .get("platform_session_id_base64")
        .as_str()?
        .to_string();
    Some(Attr {
        key: LINK.into(),
        value: Value::Str(decode_psid(&psid)?.trim().to_lowercase()),
        public: true,
    })
}

/// The public attribute a LAN search finds a platform-linked session by (`platform.rs`).
pub(super) const LINK: &str = "platform_link";
const K_SHORT_CODE: &str = "short_code";
const K_PLAYERS: &str = "players";
// Member attribute keys.
const M_TEAM: &str = "team";
const M_STATUS: &str = "status";
const M_VERSION: &str = "version";
const M_CLIENT_SETTINGS: &str = "client_settings";
const M_JOINED: &str = "joined";

/// Who may join (`API §6.1`): `joinable` is any of the three.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Joinability {
    pub open: bool,
    pub friends: bool,
    pub platform: bool,
}

impl Joinability {
    pub fn joinable(self) -> bool {
        self.open || self.friends || self.platform
    }

    /// The lobby's permission: open sessions are found by a LAN search, friends' by the
    /// players the LAN knows, the others by invitation only.
    pub fn permission(self) -> Permission {
        if self.open {
            Permission::Public
        } else if self.friends {
            Permission::Friends
        } else {
            Permission::InviteOnly
        }
    }

    fn to_json(self) -> Json {
        Json::obj(vec![
            ("open", Json::Bool(self.open)),
            ("friends", Json::Bool(self.friends)),
            ("platform", Json::Bool(self.platform)),
        ])
    }

    fn from_json(j: &Json) -> Joinability {
        let flag = |k: &str| j.get(k).as_bool().unwrap_or(false);
        Joinability {
            open: flag("open"),
            friends: flag("friends"),
            platform: flag("platform"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Team {
    pub id: i64,
    pub max_size: i64,
}

/// One player's fields; unset ones are absent from the JSON.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerFields {
    pub team: Option<i64>,
    pub status: Option<String>,
    pub version: Option<String>,
    pub client_settings: Option<Json>,
    pub joined: Option<String>,
}

impl PlayerFields {
    /// As member attributes.
    pub fn to_attrs(&self) -> Vec<Attr> {
        let mut out = Vec::new();
        if let Some(t) = self.team {
            out.push(attr(M_TEAM, Value::Int(t)));
        }
        for (k, v) in [
            (M_STATUS, &self.status),
            (M_VERSION, &self.version),
            (M_JOINED, &self.joined),
        ] {
            if let Some(v) = v {
                out.push(attr(k, Value::Str(v.clone())));
            }
        }
        if let Some(c) = &self.client_settings {
            out.push(attr(M_CLIENT_SETTINGS, Value::Str(c.to_string())));
        }
        out
    }

    pub fn from_attrs(attrs: &[Attr]) -> PlayerFields {
        PlayerFields {
            team: int_attr(attrs, M_TEAM),
            status: text_attr(attrs, M_STATUS),
            version: text_attr(attrs, M_VERSION),
            client_settings: json_attr(attrs, M_CLIENT_SETTINGS).and_then(|j| client_settings(&j)),
            joined: text_attr(attrs, M_JOINED),
        }
    }

    fn to_json(&self) -> Json {
        let mut out: Vec<(&str, Json)> = Vec::new();
        if let Some(t) = self.team {
            out.push(("team_id", Json::int(t)));
        }
        for (k, v) in [
            ("status", &self.status),
            ("version", &self.version),
            ("joined", &self.joined),
        ] {
            if let Some(v) = v {
                out.push((k, Json::str(v)));
            }
        }
        if let Some(c) = &self.client_settings {
            out.push(("client_settings", c.clone()));
        }
        Json::obj(out)
    }

    fn from_json(j: &Json) -> PlayerFields {
        let text = |k: &str| j.get(k).as_str().map(|s| short(s, MAX_TEXT));
        PlayerFields {
            team: j.get("team_id").as_i64(),
            status: text("status"),
            version: text("version"),
            client_settings: client_settings(j.get("client_settings")),
            joined: text("joined"),
        }
    }

    /// These fields with `over`'s set ones in their place.
    fn merged(self, over: &PlayerFields) -> PlayerFields {
        PlayerFields {
            team: over.team.or(self.team),
            status: over.status.clone().or(self.status),
            version: over.version.clone().or(self.version),
            client_settings: over.client_settings.clone().or(self.client_settings),
            joined: over.joined.clone().or(self.joined),
        }
    }
}

/// A session's own fields, as its lobby's attributes hold them.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub kind: String,
    pub region: String,
    pub created: String,
    pub joinability: Joinability,
    /// Never empty once read from a lobby.
    pub teams: Vec<Team>,
    /// Browser info (`API §6.5`), when the session is in the browser.
    pub browser: Option<Json>,
    pub instance: Option<Json>,
    pub platform_session: Option<Json>,
    pub short_code: Option<String>,
    /// What the leader set for players, by player uuid (lowercase).
    pub overrides: Vec<(String, PlayerFields)>,
}

impl Session {
    /// As lobby attributes. The instance, whose connection strings only members need, is
    /// kept from searchers; the rest is public, for searches by type, region and code.
    pub fn to_attrs(&self) -> Vec<Attr> {
        let mut out = vec![
            attr(K_TYPE, Value::Str(self.kind.clone())),
            attr(K_REGION, Value::Str(self.region.clone())),
            attr(K_CREATED, Value::Str(self.created.clone())),
            attr(
                K_JOINABILITY,
                Value::Str(self.joinability.to_json().to_string()),
            ),
            attr(
                K_TEAMS,
                Value::Str(
                    Json::Arr(
                        self.teams
                            .iter()
                            .map(|t| {
                                Json::obj(vec![
                                    ("team_id", Json::int(t.id)),
                                    ("max_size", Json::int(t.max_size)),
                                ])
                            })
                            .collect(),
                    )
                    .to_string(),
                ),
            ),
        ];
        if let Some(b) = &self.browser {
            out.push(attr(K_BROWSER, Value::Str(b.to_string())));
        }
        if let Some(i) = &self.instance {
            out.push(Attr {
                public: false,
                ..attr(K_INSTANCE, Value::Str(i.to_string()))
            });
            let field = |k: &str| Json::str(short(i.get(k).as_str().unwrap_or_default(), MAX_TEXT));
            out.push(attr(
                K_INSTANCE_STATE,
                Value::Str(
                    Json::obj(vec![
                        ("instance_health", field("instance_health")),
                        ("join_status", field("join_status")),
                    ])
                    .to_string(),
                ),
            ));
        }
        if let Some(p) = &self.platform_session {
            out.push(attr(K_PLATFORM_SESSION, Value::Str(p.to_string())));
            out.extend(link_attr(p));
        }
        if let Some(c) = &self.short_code {
            out.push(attr(K_SHORT_CODE, Value::Str(c.clone())));
        }
        if !self.overrides.is_empty() {
            let players = self
                .overrides
                .iter()
                .map(|(u, f)| (u.clone(), f.to_json()))
                .collect();
            out.push(attr(K_PLAYERS, Value::Str(Json::Obj(players).to_string())));
        }
        out
    }

    pub fn from_lobby(l: &Lobby) -> Session {
        let a = &l.attrs;
        let mut teams: Vec<Team> = Vec::new();
        for t in json_attr(a, K_TEAMS)
            .as_ref()
            .map(Json::as_arr)
            .unwrap_or_default()
        {
            let (Some(id), Some(max_size)) =
                (t.get("team_id").as_i64(), t.get("max_size").as_i64())
            else {
                continue;
            };
            if teams.len() >= MAX_TEAMS as usize {
                over_bound("teams");
                break;
            }
            if !teams.iter().any(|x| x.id == id) {
                if !(0..=MAX_TEAM_SIZE).contains(&max_size) {
                    over_bound("team size");
                }
                teams.push(Team {
                    id,
                    max_size: max_size.clamp(0, MAX_TEAM_SIZE),
                });
            }
        }
        if teams.is_empty() {
            teams.push(Team {
                id: 0,
                max_size: DEFAULT_TEAM_SIZE,
            });
        }
        let overrides = json_attr(a, K_PLAYERS)
            .map(|p| {
                p.as_obj()
                    .iter()
                    .take(MAX_PLAYERS)
                    .map(|(u, f)| {
                        (
                            short(&u.to_ascii_lowercase(), MAX_TEXT),
                            PlayerFields::from_json(f),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        Session {
            kind: text_attr(a, K_TYPE).unwrap_or_default(),
            region: text_attr(a, K_REGION).unwrap_or_else(|| DEFAULT_REGION.into()),
            created: text_attr(a, K_CREATED).unwrap_or_default(),
            joinability: json_attr(a, K_JOINABILITY)
                .map(|j| Joinability::from_json(&j))
                .unwrap_or_default(),
            teams,
            browser: json_attr(a, K_BROWSER)
                .filter(|j| matches!(j, Json::Obj(_)))
                .map(|j| bound_browser(&j)),
            instance: json_attr(a, K_INSTANCE)
                .filter(|j| matches!(j, Json::Obj(_)))
                .map(bound_instance),
            platform_session: json_attr(a, K_PLATFORM_SESSION)
                .filter(|j| matches!(j, Json::Arr(_))),
            short_code: code_attr(a),
            overrides,
        }
    }

    /// A member's fields: its own, with what the leader set for it in their place.
    fn fields_of(&self, m: &Member) -> PlayerFields {
        let own = PlayerFields::from_attrs(&m.attrs);
        let uuid = player_uuid(m.id);
        match self.overrides.iter().find(|(u, _)| *u == uuid) {
            Some((_, over)) => own.merged(over),
            None => own,
        }
    }

    /// The team a player is on: its own if the session has it, else the first.
    fn team_of(&self, f: &PlayerFields) -> i64 {
        f.team
            .filter(|t| self.teams.iter().any(|x| x.id == *t))
            .unwrap_or_else(|| self.teams.first().map_or(0, |t| t.id))
    }

    fn max_members(&self) -> u32 {
        self.teams
            .iter()
            .map(|t| t.max_size.clamp(0, MAX_TEAM_SIZE))
            .sum::<i64>() as u32
    }
}

fn attr(key: &str, value: Value) -> Attr {
    Attr {
        key: key.into(),
        value,
        public: true,
    }
}

/// Logs, the first time only, that lobby data went over a bound.
fn over_bound(what: &str) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| log!("rallyhere: a lobby's {what} went over a bound and was cut or dropped (later ones aren't logged)"));
}

/// A text attribute, cut to `MAX_TEXT`.
fn text_attr(attrs: &[Attr], key: &str) -> Option<String> {
    find_attr(attrs, key).map(|a| {
        let s: std::borrow::Cow<'_, str> = match &a.value {
            Value::Str(s) => std::borrow::Cow::Borrowed(s.as_str()),
            v => std::borrow::Cow::Owned(v.text()),
        };
        if s.len() > MAX_TEXT {
            over_bound("text");
        }
        short(&s, MAX_TEXT)
    })
}

/// The short code a lobby carries, cut to `MAX_SHORT_CODE`; none when empty.
fn code_attr(attrs: &[Attr]) -> Option<String> {
    let c = find_attr(attrs, K_SHORT_CODE).map(|a| a.value.text())?;
    if c.len() > MAX_SHORT_CODE {
        over_bound("short code");
    }
    Some(short(&c, MAX_SHORT_CODE)).filter(|c| !c.is_empty())
}

fn int_attr(attrs: &[Attr], key: &str) -> Option<i64> {
    match &find_attr(attrs, key)?.value {
        Value::Int(i) => Some(*i),
        Value::Str(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn json_attr(attrs: &[Attr], key: &str) -> Option<Json> {
    match &find_attr(attrs, key)?.value {
        Value::Str(s) if s.len() <= MAX_ATTR => Json::parse(s),
        Value::Str(_) => {
            over_bound("attribute");
            None
        }
        _ => None,
    }
}

/// The instance's health and join status a lobby shows everyone, when it has an instance.
fn instance_state(attrs: &[Attr]) -> Option<(String, String)> {
    let j = json_attr(attrs, K_INSTANCE_STATE).filter(|j| matches!(j, Json::Obj(_)))?;
    let text = |k: &str| short(j.get(k).as_str().unwrap_or_default(), MAX_TEXT);
    Some((text("instance_health"), text("join_status")))
}

/// A map of text, bounded: at most `MAX_ENTRIES` entries, keys of `MAX_KEY` bytes and
/// values of `MAX_VALUE`; scalar values are written out, others dropped.
pub(super) fn bounded_map(j: &Json) -> Json {
    let mut out: Vec<(String, Json)> = Vec::new();
    for (k, v) in j.as_obj() {
        if out.len() >= MAX_ENTRIES {
            over_bound("custom data");
            break;
        }
        let text: std::borrow::Cow<'_, str> = match v {
            Json::Str(s) => std::borrow::Cow::Borrowed(s.as_str()),
            Json::Int(_) | Json::U64(_) | Json::Num(_) | Json::Bool(_) => {
                std::borrow::Cow::Owned(v.to_string())
            }
            _ => {
                over_bound("custom data value");
                continue;
            }
        };
        if k.len() > MAX_KEY || text.len() > MAX_VALUE {
            over_bound("custom data entry");
        }
        let key = short(k, MAX_KEY);
        if !out.iter().any(|(x, _)| *x == key) {
            out.push((key, Json::str(short(&text, MAX_VALUE))));
        }
    }
    Json::Obj(out)
}

/// Browser info (`API §6.5`): its custom data bounded, its timestamp a short text.
fn bound_browser(j: &Json) -> Json {
    let ts = match j.get("created_timestamp") {
        Json::Str(s) => short(s, MAX_TEXT),
        Json::Int(_) | Json::U64(_) => j.get("created_timestamp").to_string(),
        _ => String::new(),
    };
    Json::obj(vec![
        ("custom_data", bounded_map(j.get("custom_data"))),
        ("created_timestamp", Json::str(ts)),
    ])
}

/// An instance (`API §6.4`) read from a lobby: its connection strings and custom data
/// bounded.
pub(super) fn bound_instance(j: Json) -> Json {
    let Json::Obj(pairs) = j else { return j };
    let cut = |v: &Json| Json::str(short(v.as_str().unwrap_or_default(), MAX_CONN));
    Json::Obj(
        pairs
            .into_iter()
            .take(MAX_ENTRIES)
            .map(|(k, v)| match k.as_str() {
                "join_params" if matches!(v, Json::Obj(_)) => {
                    let mut p = Vec::new();
                    for f in ["public_conn_str", "private_conn_str"] {
                        if v.get(f).as_str().is_some() {
                            p.push((f, cut(v.get(f))));
                        }
                    }
                    if matches!(v.get("custom_data"), Json::Obj(_)) {
                        p.push(("custom_data", bounded_map(v.get("custom_data"))));
                    }
                    (k, Json::obj(p))
                }
                _ => (k, v),
            })
            .collect(),
    )
}

/// `s` cut to at most `max` bytes, on a character boundary.
pub(super) fn short(s: &str, max: usize) -> String {
    s[..s.floor_char_boundary(max)].to_string()
}

/// A text field of a request: a string, or a number written out.
pub(super) fn text_field(j: &Json) -> Option<String> {
    match j {
        Json::Str(s) => Some(short(s.trim(), MAX_TEXT)),
        Json::Int(_) | Json::U64(_) => Some(j.to_string()),
        _ => None,
    }
}

/// The client settings of a request (`{"platform", "input"}`), the known keys only.
fn client_settings(j: &Json) -> Option<Json> {
    let Json::Obj(_) = j else { return None };
    let kept: Vec<(String, Json)> = ["platform", "input"]
        .iter()
        .filter_map(|k| {
            j.get(k)
                .as_str()
                .map(|s| (k.to_string(), Json::str(short(s, MAX_TEXT))))
        })
        .collect();
    Some(Json::Obj(kept))
}

// ---- rendering ----

/// The session JSON (`API §6.1`) of a session lobby, the same on every copy that holds
/// the same lobby.
pub fn render(l: &Lobby) -> Json {
    let s = Session::from_lobby(l);
    if l.members.len() > MAX_PLAYERS {
        over_bound("player list");
    }
    let players: Vec<(PeerId, PlayerFields)> = l
        .members
        .iter()
        .take(MAX_PLAYERS)
        .map(|m| (m.id, s.fields_of(m)))
        .collect();
    // A player on a team the session doesn't have is shown on the first one.
    let team_of = |f: &PlayerFields| s.team_of(f);
    let teams: Vec<Json> = s
        .teams
        .iter()
        .map(|t| {
            let on: Vec<Json> = players
                .iter()
                .filter(|(_, f)| team_of(f) == t.id)
                .map(|(p, f)| player_json(*p, f, *p == l.owner))
                .collect();
            Json::obj(vec![
                ("team_id", Json::int(t.id)),
                ("max_size", Json::int(t.max_size)),
                ("players", Json::Arr(on)),
            ])
        })
        .collect();
    // Each platform's first player.
    let mut scouts: Vec<(String, Json)> = Vec::new();
    for (p, f) in &players {
        let platform = f
            .client_settings
            .as_ref()
            .and_then(|c| c.get("platform").as_str())
            .unwrap_or_default();
        if !platform.is_empty() && !scouts.iter().any(|(k, _)| k == platform) {
            scouts.push((
                platform.to_string(),
                Json::obj(vec![
                    ("player_uuid", Json::str(player_uuid(*p))),
                    ("platform", Json::str(platform)),
                ]),
            ));
        }
    }
    let mut out: Vec<(&str, Json)> = vec![
        ("type", Json::str(&s.kind)),
        ("session_id", Json::str(short(&l.id, MAX_TEXT))),
    ];
    if let Some(i) = s.instance {
        out.push(("instance", instance_view::visible(i)));
    }
    out.extend([
        ("joinable", Json::Bool(s.joinability.joinable())),
        (
            "joinability",
            Json::obj(vec![
                ("open", Json::Bool(s.joinability.open)),
                ("friends", Json::Bool(s.joinability.friends)),
            ]),
        ),
        ("teams", Json::Arr(teams)),
    ]);
    if let Some(p) = s.platform_session {
        out.push(("platform_session", p));
    }
    out.extend([
        ("platform_scouts", Json::Obj(scouts)),
        ("created", Json::str(&s.created)),
        ("region_id", Json::str(&s.region)),
    ]);
    if let Some(c) = s.short_code {
        out.push(("short_code", Json::str(c)));
    }
    Json::obj(out)
}

fn player_json(peer: PeerId, f: &PlayerFields, leader: bool) -> Json {
    // The leader is the lobby's owner, and only it: a status says the rest.
    let status = match f.status.as_deref() {
        _ if leader => "leader",
        Some(s @ ("member" | "invited" | "reserved")) => s,
        _ => "member",
    };
    let mut out = vec![
        ("player_id", Json::int(player_id(peer))),
        ("player_uuid", Json::str(player_uuid(peer))),
        ("status", Json::str(status)),
    ];
    if let Some(v) = &f.version {
        out.push(("version", Json::str(v)));
    }
    if let Some(c) = &f.client_settings {
        out.push(("client_settings", c.clone()));
    }
    if let Some(j) = &f.joined {
        out.push(("joined", Json::str(j)));
    }
    Json::obj(out)
}

/// The session's ETag: of its JSON, so equal on every copy for one state and new with
/// any change the JSON shows.
#[cfg(test)]
pub fn etag(l: &Lobby) -> String {
    etag_of(&render(l).to_string())
}

/// The session JSON as `lan`'s copy answers it: `render`, with the instance's connection
/// strings rewritten for a reader other than the host (instance.rs).
pub fn render_for(lan: &Lan, l: &Lobby) -> Json {
    let raw = Session::from_lobby(l).instance;
    instance_view::for_viewer_raw(lan, l, raw.as_ref(), render(l))
}

/// The ETag of `render_for`.
fn etag_for(lan: &Lan, l: &Lobby) -> String {
    etag_of(&render_for(lan, l).to_string())
}
