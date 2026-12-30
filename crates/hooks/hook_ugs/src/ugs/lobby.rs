//! Unity Lobby v1 (lobby.services.api.unity.com/v1) on LAN lobbies.
//!
//! A UGS lobby is a LAN lobby in namespace `ugs.lobby`, owned by its host's copy, as
//! pfmp.rs maps PlayFab's lobbies. Its id is the UGS id; its join code is the LAN
//! lobby's bucket (searchable). Lobby attributes:
//! `ugs` (public JSON: name, isPrivate, isLocked, hasPassword, created), `pw` (members
//! only: a hash of the password) and `d:<key>` per data entry (public when its
//! visibility is public). A private lobby is unlisted: the LAN finds it only by its
//! id or its code. Joins are checked by the host's copy (`join_check`): a locked
//! lobby or a wrong password is refused there, whatever the joiner's copy did. Member attributes: `p` (public JSON: joined, lastUpdated,
//! profile), `c` (members only: connectionInfo, allocationId) and `pd:<key>` per player
//! data entry. Visibility is applied when a copy renders the lobby for its own player:
//! member data to members, private lobby data to the host, private player data to that
//! player (the LAN is trusted, as everywhere in PeerParty).
//!
//! Versions are this copy's: each time its rendering of a lobby changes the version
//! goes up and the change goes out as Wire patches (wire.rs). The game's SDK only ever
//! talks to its own copy, so GETs and patches agree without the LAN agreeing on a
//! number. Patches are RFC 6902 operations on the paths the SDK's LobbyPatcher
//! understands; removals name old indices, additions new ones, as its
//! ApplyPatchesToLobby applies them (removals from the highest index down, then
//! inserts, then per-player changes).
//!
//! Routes, bodies, success statuses (create 201, delete / heartbeat / remove 204) and
//! error codes (LobbyExceptionReason, in ErrorStatus.code) follow the SDK's
//! LobbyApiClient and models and services.docs.unity.com/lobby/v1. Heartbeats are
//! accepted and change nothing: a LAN lobby lives as long as its host's copy does.

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use peerparty_core::{
    Attr, Filter, JoinResult, Lobby, LobbyError, Member, MemberStatus, Op, PeerId, Query, Value,
    find_attr, remove_attr, set_attr,
};

use crate::log;
use crate::net;
use crate::util::json::Json;

use super::{error_body, peer_of, player_id, wire};
use crate::util::encoding::random_text;
use crate::util::time::now_iso;

/// Wire namespace for Unity Gaming Services lobby records.
pub const NS: &str = "ugs.lobby";
const SEARCH_WAIT: Duration = Duration::from_secs(2);
const JOIN_WAIT: Duration = Duration::from_secs(8);
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const ID_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

// LobbyExceptionReason values.
const VALIDATION: u32 = 16000;
const NOT_FOUND: u32 = 16001;
const PLAYER_NOT_FOUND: u32 = 16002;
const FULL: u32 = 16004;
const LOCKED: u32 = 16005;
const NO_OPEN: u32 = 16006;
const ALREADY_EXISTS: u32 = 16007;
const BAD_PASSWORD: u32 = 16009;
const FORBIDDEN: u32 = 16403;

type Reply = (u16, String);

fn err(status: u16, code: u32, title: &str, detail: &str) -> Reply {
    (status, error_body(status, code, title, detail))
}

fn not_found() -> Reply {
    err(
        404,
        NOT_FOUND,
        "Lobby Not Found",
        "no such lobby on the LAN",
    )
}

// ---- attributes ----

fn jattr(attrs: &[Attr], key: &str) -> Json {
    find_attr(attrs, key)
        .and_then(|a| Json::parse(&a.value.text()))
        .unwrap_or(Json::Null)
}

fn attr_json(key: &str, json: &Json, public: bool) -> Attr {
    Attr {
        key: key.into(),
        value: Value::Str(json.to_string()),
        public,
    }
}

fn meta(l: &Lobby) -> Json {
    jattr(&l.attrs, "ugs")
}

fn flag(j: &Json, key: &str) -> bool {
    matches!(j.get(key), Json::Bool(true))
}

fn text(j: &Json, key: &str) -> String {
    match j.get(key) {
        Json::Str(s) => s.clone(),
        Json::Null => String::new(),
        other => other.to_string(),
    }
}

fn pairs(j: &Json) -> &[(String, Json)] {
    match j {
        Json::Obj(p) => p,
        _ => &[],
    }
}

fn set(obj: &mut Json, key: &str, value: Json) {
    if let Json::Obj(p) = obj {
        match p.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v = value,
            None => p.push((key.into(), value)),
        }
    }
}

/// The members-only attribute with the password's hash (none: no password). It isn't
/// in the public `ugs` meta, which every searcher gets: from there anyone could try
/// passwords offline.
const PASSWORD_KEY: &str = "pw";

fn password_hash(lobby: &str, password: &str) -> String {
    let digest =
        crate::util::crypto::sha256(format!("peerparty-ugs:{lobby}:{password}").as_bytes());
    crate::util::encoding::hex(&digest)
}

fn password_attr(lobby: &str, password: &str) -> Attr {
    Attr {
        key: PASSWORD_KEY.into(),
        value: Value::Str(password_hash(lobby, password)),
        public: false,
    }
}

/// The host's say on a join of one of its lobbies (`Lan::set_join_check`), with the
/// password the joiner was given as its secret: a locked lobby lets nobody in, one
/// with a password only those who give it.
fn join_check(l: &Lobby, _joiner: PeerId, secret: &str) -> Option<JoinResult> {
    if flag(&meta(l), "isLocked") {
        return Some(JoinResult::NotAllowed);
    }
    let pwh = find_attr(&l.attrs, PASSWORD_KEY)
        .map(|a| a.value.text())
        .unwrap_or_default();
    if !pwh.is_empty() && password_hash(&l.id, secret) != pwh {
        return Some(JoinResult::WrongSecret);
    }
    None
}

/// The host's checks are on in this copy: it may host a lobby (made here, or handed on
/// to it when its host leaves).
fn check_joins(lan: &peerparty_core::Lan) {
    lan.set_join_check(NS, join_check);
}

/// A data entry as stored: value as text, visibility, index (lobby data only).
fn data_entry(v: &Json, lobby_data: bool) -> Json {
    let value = match v.get("value") {
        Json::Str(s) => Json::str(s.clone()),
        Json::Null => Json::Null,
        other => Json::str(other.to_string()),
    };
    let vis = v
        .get("visibility")
        .as_str()
        .unwrap_or("public")
        .to_ascii_lowercase();
    let mut e = vec![("value", value), ("visibility", Json::str(vis))];
    if lobby_data && let Some(i) = v.get("index").as_str() {
        e.push(("index", Json::str(i.to_ascii_uppercase())));
    }
    Json::obj(e)
}

/// What the service refuses in a request's `data` (the SDK's DataObject and
/// PlayerDataObject): a visibility other than public, member or private; for lobby
/// data, an index other than S1-S5 / N1-N5, an indexed value of 128 bytes or more, or a
/// numeric index on a value that isn't a number. A null entry removes its key.
fn bad_data(data: &Json, lobby_data: bool) -> Option<String> {
    for (k, v) in pairs(data) {
        if k.is_empty() {
            return Some("a data key is empty".into());
        }
        if v.is_null() {
            continue;
        }
        let Json::Obj(_) = v else {
            return Some(format!("data '{k}' isn't an object"));
        };
        let vis = v.get("visibility").as_str().unwrap_or("public");
        if !vis.eq_ignore_ascii_case("public")
            && !vis.eq_ignore_ascii_case("member")
            && !vis.eq_ignore_ascii_case("private")
        {
            return Some(format!(
                "data '{k}' has visibility '{}'",
                vis.to_ascii_lowercase()
            ));
        }
        let Some(index) = v.get("index").as_str().filter(|_| lobby_data) else {
            continue;
        };
        let &[b0, b1] = index.as_bytes() else {
            return Some(format!(
                "data '{k}' has index '{}'",
                index.to_ascii_uppercase()
            ));
        };
        if !(matches!(b0, b'S' | b's' | b'N' | b'n') && (b'1'..=b'5').contains(&b1)) {
            return Some(format!(
                "data '{k}' has index '{}'",
                index.to_ascii_uppercase()
            ));
        }
        let value: std::borrow::Cow<'_, str> = match v.get("value") {
            Json::Null => continue,
            Json::Str(s) => std::borrow::Cow::Borrowed(s.as_str()),
            other => std::borrow::Cow::Owned(other.to_string()),
        };
        if value.len() >= 128 {
            return Some(format!("data '{k}' is indexed and 128 bytes or longer"));
        }
        if matches!(b0, b'N' | b'n') && !value.trim().parse::<f64>().is_ok_and(f64::is_finite) {
            return Some(format!(
                "data '{k}' is under a numeric index but isn't a number"
            ));
        }
    }
    None
}

fn bad_request(why: String) -> Reply {
    err(400, VALIDATION, "Validation Error", &why)
}

fn visible(vis: &str, member: bool, owner: bool) -> bool {
    match vis {
        "member" => member,
        "private" => owner,
        _ => true,
    }
}

/// A joining or creating player's member attributes, from the request's `player`.
fn player_attrs(player: &Json, joined: &str) -> Vec<Attr> {
    let mut p = vec![
        ("joined", Json::str(joined)),
        ("lastUpdated", Json::str(joined)),
    ];
    if let Json::Obj(_) = player.get("profile") {
        p.push(("profile", player.get("profile").clone()));
    }
    let mut out = vec![attr_json("p", &Json::obj(p), true)];
    let mut c = Vec::new();
    for k in ["connectionInfo", "allocationId"] {
        if let Some(s) = player.get(k).as_str() {
            c.push((k, Json::str(s)));
        }
    }
    if !c.is_empty() {
        out.push(attr_json("c", &Json::obj(c), false));
    }
    for (k, v) in pairs(player.get("data")) {
        if !v.is_null() {
            let e = data_entry(v, false);
            let public = e.get("visibility").as_str() == Some("public");
            out.push(attr_json(&format!("pd:{k}"), &e, public));
        }
    }
    out
}

// ---- rendering ----

fn render_player(m: &Member, viewer_member: bool, is_self: bool) -> Json {
    let p = jattr(&m.attrs, "p");
    let c = jattr(&m.attrs, "c");
    let mut out = vec![("id", Json::str(player_id(m.id)))];
    if let Json::Obj(_) = p.get("profile") {
        out.push(("profile", p.get("profile").clone()));
    }
    if viewer_member {
        for k in ["connectionInfo", "allocationId"] {
            if let Some(s) = c.get(k).as_str() {
                out.push((k, Json::str(s)));
            }
        }
    }
    let mut data = Vec::new();
    for a in &m.attrs {
        if let Some(k) = a.key.strip_prefix("pd:") {
            let e = Json::parse(&a.value.text()).unwrap_or(Json::Null);
            let vis = e.get("visibility").as_str().unwrap_or("public");
            if visible(vis, viewer_member, is_self) {
                data.push((k.to_string(), e));
            }
        }
    }
    out.push(("data", Json::Obj(data)));
    let joined = p
        .get("joined")
        .as_str()
        .unwrap_or("2026-01-01T00:00:00.000Z")
        .to_string();
    let updated = p
        .get("lastUpdated")
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| joined.clone());
    out.push(("joined", Json::str(joined)));
    out.push(("lastUpdated", Json::str(updated)));
    Json::obj(out)
}

/// The lobby as `viewer`'s copy shows it, without `version` and `lastUpdated`.
pub fn render(l: &Lobby, viewer: PeerId) -> Json {
    let member = l.member(viewer).is_some();
    let host = l.owner == viewer;
    let m = meta(l);
    let mut data = Vec::new();
    for a in &l.attrs {
        if let Some(k) = a.key.strip_prefix("d:") {
            let e = Json::parse(&a.value.text()).unwrap_or(Json::Null);
            let vis = e.get("visibility").as_str().unwrap_or("public");
            if visible(vis, member, host) {
                data.push((k.to_string(), e));
            }
        }
    }
    let players: Vec<Json> = l
        .members
        .iter()
        .map(|mm| render_player(mm, member, mm.id == viewer))
        .collect();
    let mut out = vec![("id", Json::str(l.id.clone()))];
    if member {
        out.push(("lobbyCode", Json::str(l.bucket.clone())));
    }
    out.extend([
        ("upid", Json::str("peerparty")),
        ("environmentId", Json::str(super::auth::ENVIRONMENT_ID)),
        ("name", Json::str(text(&m, "name"))),
        ("maxPlayers", Json::Num(l.max_members as f64)),
        ("availableSlots", Json::Num(l.open_slots() as f64)),
        ("isPrivate", Json::Bool(flag(&m, "isPrivate"))),
        ("isLocked", Json::Bool(flag(&m, "isLocked"))),
        ("hasPassword", Json::Bool(flag(&m, "hasPassword"))),
        ("players", Json::Arr(players)),
        ("data", Json::Obj(data)),
        ("hostId", Json::str(player_id(l.owner))),
        (
            "created",
            Json::str(
                m.get("created")
                    .as_str()
                    .unwrap_or("2026-01-01T00:00:00.000Z"),
            ),
        ),
    ]);
    Json::obj(out)
}

fn with_version(mut view: Json, version: i64, updated: &str) -> Json {
    set(&mut view, "lastUpdated", Json::str(updated));
    set(&mut view, "version", Json::Num(version as f64));
    view
}

// ---- versions and patches ----

pub(crate) struct Tracked {
    version: i64,
    view: Json,
    updated: String,
}

pub(crate) struct LobbyState {
    pub(super) track: Mutex<HashMap<String, Tracked>>,
    pub(super) kicked: Mutex<HashSet<String>>,
}

impl LobbyState {
    pub(crate) fn new() -> Self {
        Self {
            track: Mutex::new("ugs.lobby.track", Default::default()),
            kicked: Mutex::new("ugs.lobby.kicked", Default::default()),
        }
    }

    pub(crate) fn forget(&self, id: &str) {
        super::lock_sdk(&self.track, "ugs.lobby.track").remove(id);
        super::lock_sdk(&self.kicked, "ugs.lobby.kicked").remove(id);
    }
}

pub fn channel(id: &str) -> String {
    format!("lobby:{id}")
}

/// Lobbies whose changes this copy follows.
pub fn tracked() -> Vec<String> {
    super::lock_sdk(&super::state().lobby.track, "ugs.lobby.track")
        .keys()
        .cloned()
        .collect()
}

/// A LAN member status change: we may have been kicked.
pub fn member_status(id: &str, member: PeerId, status: MemberStatus) {
    let Some(lan) = net::lan() else { return };
    if !super::lock_sdk(&super::state().lobby.track, "ugs.lobby.track").contains_key(id) {
        return;
    }
    if member == lan.me() && status == MemberStatus::Kicked {
        super::lock_sdk(&super::state().lobby.kicked, "ugs.lobby.kicked").insert(id.to_string());
    }
    log!("ugs lobby {id}: player {} {status:?}", player_id(member));
}

/// Stops following a lobby without telling the game it's gone (we left or deleted it).
fn forget(id: &str) {
    super::state().lobby.forget(id);
    wire::forget(&channel(id));
}

fn record_view(id: &str, view: Json, now: String) -> Json {
    let (version, updated, pending) = {
        let mut t = super::lock_sdk(&super::state().lobby.track, "ugs.lobby.track");
        let e = t.entry(id.to_string()).or_insert_with(|| Tracked {
            version: 1,
            view: view.clone(),
            updated: now.clone(),
        });
        let pending = if e.view != view {
            let patches = diff(&e.view, &view, &now);
            e.version += 1;
            e.updated = now;
            e.view = view.clone();
            Some(patches)
        } else {
            None
        };
        (e.version, e.updated.clone(), pending)
    };
    if let Some(patches) = pending {
        publish(id, version, patches);
    }
    with_version(view, version, &updated)
}

/// Our copy's current view of a lobby we're in, with its version; changes since the
/// last look go out over Wire. None if we're not in it (any more).
pub fn refresh(id: &str) -> Option<Json> {
    let lan = net::lan()?;
    match lan.lobby(id) {
        Some(l) if l.namespace == NS => Some(record_view(id, render(&l, lan.me()), now_iso())),
        Some(_) => None,
        None => {
            let gone = super::lock_sdk(&super::state().lobby.track, "ugs.lobby.track").remove(id);
            if let Some(e) = gone {
                if super::lock_sdk(&super::state().lobby.kicked, "ugs.lobby.kicked").remove(id) {
                    log!("ugs lobby {id}: we were removed");
                    wire::kick(&channel(id));
                } else {
                    log!("ugs lobby {id} is gone");
                    publish(id, e.version + 1, vec![patch("remove", "/", None)]);
                    wire::forget(&channel(id));
                }
            }
            None
        }
    }
}

fn version_of(id: &str) -> (i64, String) {
    super::lock_sdk(&super::state().lobby.track, "ugs.lobby.track")
        .get(id)
        .map(|t| (t.version, t.updated.clone()))
        .unwrap_or((1, now_iso()))
}

fn publish(id: &str, version: i64, patches: Vec<Json>) {
    let payload = Json::obj(vec![
        ("version", Json::Num(version as f64)),
        ("patches", Json::Arr(patches)),
    ]);
    wire::publish(&channel(id), &payload.to_string());
}

fn patch(op: &str, path: &str, value: Option<Json>) -> Json {
    let mut p = vec![("op", Json::str(op)), ("path", Json::str(path))];
    if let Some(v) = value {
        p.push(("value", v));
    }
    Json::obj(p)
}

fn diff_data(old: &Json, new: &Json, prefix: &str, out: &mut Vec<Json>) {
    let (o, n) = (pairs(old), pairs(new));
    for (k, v) in n {
        match o.iter().find(|(ok, _)| ok == k) {
            None => out.push(patch("add", &format!("{prefix}/data/{k}"), Some(v.clone()))),
            Some((_, ov)) if ov != v => out.push(patch(
                "replace",
                &format!("{prefix}/data/{k}"),
                Some(v.clone()),
            )),
            _ => {}
        }
    }
    for (k, _) in o {
        if !n.iter().any(|(nk, _)| nk == k) {
            out.push(patch("remove", &format!("{prefix}/data/{k}"), None));
        }
    }
}

/// The patches that turn `old` into `new` (two renderings), as the SDK applies them.
pub fn diff(old: &Json, new: &Json, updated: &str) -> Vec<Json> {
    let mut out = Vec::new();
    for k in [
        "name",
        "isPrivate",
        "isLocked",
        "hasPassword",
        "availableSlots",
        "maxPlayers",
        "hostId",
    ] {
        let nv = new.get(k);
        if old.get(k) != nv && !nv.is_null() {
            out.push(patch("replace", &format!("/{k}"), Some(nv.clone())));
        }
    }
    diff_data(old.get("data"), new.get("data"), "", &mut out);
    fn ids(j: &Json) -> Vec<std::borrow::Cow<'_, str>> {
        j.get("players")
            .as_arr()
            .iter()
            .map(|p| match p.get("id") {
                Json::Str(s) => std::borrow::Cow::Borrowed(s.as_str()),
                Json::Null => std::borrow::Cow::Borrowed(""),
                other => std::borrow::Cow::Owned(other.to_string()),
            })
            .collect()
    }
    let (oid, nid) = (ids(old), ids(new));
    let kept_old: Vec<&std::borrow::Cow<'_, str>> =
        oid.iter().filter(|i| nid.contains(i)).collect();
    let kept_new: Vec<&std::borrow::Cow<'_, str>> =
        nid.iter().filter(|i| oid.contains(i)).collect();
    let (oldp, newp) = (old.get("players").as_arr(), new.get("players").as_arr());
    if kept_old != kept_new {
        // The roster was reordered: replace it all.
        for i in (0..oid.len()).rev() {
            out.push(patch("remove", &format!("/players/{i}"), None));
        }
        for (j, p) in newp.iter().enumerate() {
            out.push(patch("add", &format!("/players/{j}"), Some(p.clone())));
        }
    } else {
        for (i, id) in oid.iter().enumerate().rev() {
            if !nid.contains(id) {
                out.push(patch("remove", &format!("/players/{i}"), None));
            }
        }
        for (j, id) in nid.iter().enumerate() {
            if !oid.contains(id)
                && let Some(np) = newp.get(j)
            {
                out.push(patch("add", &format!("/players/{j}"), Some(np.clone())));
            }
        }
        for (j, id) in nid.iter().enumerate() {
            let Some(i) = oid.iter().position(|o| o == id) else {
                continue;
            };
            let (Some(po), Some(pn)) = (oldp.get(i), newp.get(j)) else {
                continue;
            };
            diff_data(
                po.get("data"),
                pn.get("data"),
                &format!("/players/{j}"),
                &mut out,
            );
            for field in ["connectionInfo", "allocationId"] {
                if po.get(field) != pn.get(field) {
                    match pn.get(field) {
                        Json::Null => {
                            out.push(patch("remove", &format!("/players/{j}/{field}"), None));
                        }
                        v => out.push(patch(
                            "replace",
                            &format!("/players/{j}/{field}"),
                            Some(v.clone()),
                        )),
                    }
                }
            }
            if po.get("lastUpdated") != pn.get("lastUpdated") {
                out.push(patch(
                    "replace",
                    &format!("/players/{j}/lastUpdated"),
                    Some(pn.get("lastUpdated").clone()),
                ));
            }
        }
    }
    out.push(patch("replace", "/lastUpdated", Some(Json::str(updated))));
    out
}

// ---- LAN lookups ----

fn find(q: Query) -> Option<Lobby> {
    super::search(q, SEARCH_WAIT)
        .into_iter()
        .find(|l| l.namespace == NS)
}

fn find_by_id(id: &str) -> Option<Lobby> {
    if let Some(l) = net::lan()?.lobby(id).filter(|l| l.namespace == NS) {
        return Some(l);
    }
    let mut q = Query::new(NS);
    q.lobby_id = Some(id.to_string());
    find(q)
}

fn find_by_code(code: &str) -> Option<Lobby> {
    let mut q = Query::new(NS);
    q.filters.push(Filter::Bucket {
        op: Op::Eq,
        value: code.to_string(),
    });
    find(q)
}

fn all_lobbies() -> Vec<Lobby> {
    let mut q = Query::new(NS);
    q.max_results = 500;
    let lan = net::lan();
    super::search(q, SEARCH_WAIT)
        .into_iter()
        .filter(|l| l.namespace == NS)
        // Our own copy of a lobby we're in shows its member-only parts.
        .map(|l| lan.and_then(|lan| lan.lobby(&l.id)).unwrap_or(l))
        .collect()
}

// ---- queries ----

fn field_value_ref<'a>(view: &'a Json, field: &str) -> Option<&'a Json> {
    match field {
        "MaxPlayers" => Some(view.get("maxPlayers")),
        "AvailableSlots" => Some(view.get("availableSlots")),
        "Name" => Some(view.get("name")),
        "Created" => Some(view.get("created")),
        "LastUpdated" => Some(view.get("lastUpdated")),
        "IsLocked" => Some(view.get("isLocked")),
        "HasPassword" => Some(view.get("hasPassword")),
        "ID" => Some(view.get("id")),
        f => pairs(view.get("data"))
            .iter()
            .find(|(_, e)| {
                e.get("index").as_str() == Some(f) && e.get("visibility").as_str() == Some("public")
            })
            .map(|(_, e)| e.get("value")),
    }
}

#[cfg(test)]
fn field_value(view: &Json, field: &str) -> Option<Json> {
    field_value_ref(view, field).cloned()
}

fn numeric(field: &str) -> bool {
    matches!(field, "MaxPlayers" | "AvailableSlots") || (field.len() == 2 && field.starts_with('N'))
}

mod routes;

pub use routes::handle;

#[cfg(test)]
mod tests;
