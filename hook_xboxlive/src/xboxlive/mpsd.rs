//! Xbox Live Multiplayer Session Directory (`sessiondirectory.xboxlive.com`, Contract 107)
//! backed by PeerParty's LAN lobbies.
//!
//! Each MPSD session `(scid, templateName, sessionName)` maps to one LAN lobby in
//! namespace `xboxlive.mpsd` with id `<scid>~<template>~<name>` (lowercased) and bucket
//! `<scid>` (lowercased). Session constants, system/custom properties, member properties
//! (including `secureDeviceAddress` and `connection`), and handles (`activity`, `search`,
//! `transfer`, `invite`) are stored in the LAN lobby and member attributes so every copy
//! on the LAN sees the same session state. When a LAN lobby changes, `on_lobby_change`
//! bumps the local `changeNumber` and pushes an RTA `shoulderTap` (`rta.rs`).
//!
//! Wire format: XSAPI Multiplayer (`github.com/microsoft/xbox-live-api`, MIT;
//! `Source/Services/Multiplayer/multiplayer_service.cpp`, `multiplayer_session.cpp`,
//! `multiplayer_session_member.cpp`, `multiplayer_activity_handle_post_request.cpp`,
//! `multiplayer_activity_query_post_request.cpp`, `multiplayer_invite_handle_post_request.cpp`,
//! `multiplayer_serializers.cpp`).

use peerparty_core::sync::traced::Mutex;
use std::collections::HashMap;
use std::time::Duration;

use peerparty_core::{
    Attr, Filter, JoinResult, Lobby, LobbyError, Member, Op, PeerId, Permission, Query, Value,
    find_attr, set_attr,
};

use crate::https::server::Request;
use crate::log;
use crate::net;
use crate::util::json::Json;
use crate::util::time::now_iso;

pub const NS: &str = "xboxlive.mpsd";
const CONTRACT_VERSION: u64 = 107;
const SEARCH_WAIT: Duration = Duration::from_secs(2);
const JOIN_WAIT: Duration = Duration::from_secs(8);
const MAX_HANDLES: usize = 512;

#[derive(Clone, Debug)]
struct TrackedSession {
    scid: String,
    template: String,
    name: String,
    branch: String,
    change_number: u64,
    last_view: Json,
}

#[derive(Clone, Debug)]
struct StoredHandle {
    id: String,
    scid: String,
    template: String,
    name: String,
}

/// Per-instance MPSD session version tracking and local handle cache.
pub(crate) struct MpsdState {
    track: Mutex<HashMap<String, TrackedSession>>,
    handles: Mutex<HashMap<String, StoredHandle>>,
}

impl MpsdState {
    pub(crate) fn new() -> Self {
        Self {
            track: Mutex::new("xboxlive.mpsd.track", HashMap::new()),
            handles: Mutex::new("xboxlive.mpsd.handles", HashMap::new()),
        }
    }

    pub(crate) fn tracked_ids(&self) -> Vec<String> {
        super::lock_sdk(&self.track, "xboxlive.mpsd.track")
            .keys()
            .cloned()
            .collect()
    }

    fn forget(&self, id: &str) {
        super::lock_sdk(&self.track, "xboxlive.mpsd.track").remove(id);
    }

    fn record_view(
        &self,
        id: &str,
        scid: &str,
        template: &str,
        name: &str,
        branch: &str,
        view: Json,
    ) -> (u64, String, bool) {
        let mut t = super::lock_sdk(&self.track, "xboxlive.mpsd.track");
        match t.get_mut(id) {
            Some(entry) => {
                let changed = entry.last_view != view;
                if changed {
                    entry.change_number += 1;
                    entry.last_view = view;
                }
                let etag = format!("{}:{}", entry.branch, entry.change_number);
                (entry.change_number, etag, changed)
            }
            None => {
                let change_number = 1;
                let etag = format!("{branch}:{change_number}");
                t.insert(
                    id.to_string(),
                    TrackedSession {
                        scid: scid.to_string(),
                        template: template.to_string(),
                        name: name.to_string(),
                        branch: branch.to_string(),
                        change_number,
                        last_view: view,
                    },
                );
                (change_number, etag, false)
            }
        }
    }

    fn put_handle(&self, h: StoredHandle) {
        let key = h.id.to_ascii_lowercase();
        let mut map = super::lock_sdk(&self.handles, "xboxlive.mpsd.handles");
        if map.len() >= MAX_HANDLES && !map.contains_key(&key) {
            map.clear();
        }
        map.insert(key, h);
    }

    fn get_handle(&self, id: &str) -> Option<StoredHandle> {
        let key = id.to_ascii_lowercase();
        super::lock_sdk(&self.handles, "xboxlive.mpsd.handles")
            .get(&key)
            .cloned()
    }

    fn remove_handle(&self, id: &str) -> Option<StoredHandle> {
        let key = id.to_ascii_lowercase();
        super::lock_sdk(&self.handles, "xboxlive.mpsd.handles").remove(&key)
    }
}

pub(crate) fn tracked() -> Vec<String> {
    super::state().mpsd.tracked_ids()
}

/// Called by the LAN event pump when a lobby in `xboxlive.mpsd` changes.
/// Bumps `changeNumber` and emits an RTA `shoulderTap` if the session state changed.
pub(crate) fn on_lobby_change(id: &str) {
    let Some(lan) = net::lan() else { return };
    let Some(lobby) = lan.lobby(id).filter(|l| l.namespace == NS) else {
        let removed = super::lock_sdk(&super::state().mpsd.track, "xboxlive.mpsd.track").remove(id);
        if let Some(t) = removed {
            super::rta::push_shoulder_tap(
                &t.scid,
                &t.template,
                &t.name,
                &t.branch,
                t.change_number + 1,
            );
        }
        return;
    };
    let m = meta(&lobby);
    let scid = text(&m, "scid");
    let template = text(&m, "template");
    let name = text(&m, "name");
    let branch = text(&m, "branch");
    let view = render_session_body(&lobby, 0);
    let (change_number, _, changed) = super::state()
        .mpsd
        .record_view(id, &scid, &template, &name, &branch, view);
    if changed {
        super::rta::push_shoulder_tap(&scid, &template, &name, &branch, change_number);
    }
}

// ---- JSON helpers ----

pub(crate) fn session_id(scid: &str, template: &str, name: &str) -> String {
    format!(
        "{}~{}~{}",
        scid.to_ascii_lowercase(),
        template.to_ascii_lowercase(),
        name.to_ascii_lowercase()
    )
}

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
    jattr(&l.attrs, "mpsd")
}

fn text(j: &Json, key: &str) -> String {
    j.get(key).as_str().unwrap_or_default().to_string()
}

fn set_field(obj: &mut Json, key: &str, value: Json) {
    if let Json::Obj(p) = obj {
        match p.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v = value,
            None => p.push((key.into(), value)),
        }
    }
}

/// RFC 7396 / MPSD JSON merge-patch: merges object fields recursively and deletes keys
/// mapped to `null`.
pub(crate) fn merge_json(target: &mut Json, patch: &Json) {
    let Json::Obj(patch_entries) = patch else {
        *target = patch.clone();
        return;
    };
    if !matches!(target, Json::Obj(_)) {
        *target = Json::Obj(Vec::new());
    }
    let Json::Obj(target_entries) = target else {
        return;
    };
    for (k, v) in patch_entries {
        if v.is_null() {
            target_entries.retain(|(tk, _)| tk != k);
            continue;
        }
        if let Some((_, existing)) = target_entries.iter_mut().find(|(tk, _)| tk == k) {
            if matches!(existing, Json::Obj(_)) && matches!(v, Json::Obj(_)) {
                merge_json(existing, v);
            } else {
                let mut clean = Json::Obj(Vec::new());
                if matches!(v, Json::Obj(_)) {
                    merge_json(&mut clean, v);
                    *existing = clean;
                } else {
                    *existing = v.clone();
                }
            }
        } else if matches!(v, Json::Obj(_)) {
            let mut clean = Json::Obj(Vec::new());
            merge_json(&mut clean, v);
            target_entries.push((k.clone(), clean));
        } else {
            target_entries.push((k.clone(), v.clone()));
        }
    }
}

fn peer_device_token(peer: PeerId) -> String {
    let hex: String = peer.0[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}0000000000000000")
}

fn permission_from_visibility(constants: &Json) -> Permission {
    match constants
        .get("system")
        .get("visibility")
        .as_str()
        .unwrap_or("open")
        .to_ascii_lowercase()
        .as_str()
    {
        "private" | "local" => Permission::Unlisted,
        _ => Permission::Public,
    }
}

fn max_members_from_constants(constants: &Json) -> u32 {
    constants
        .get("system")
        .get("maxMembersCount")
        .as_u64()
        .map(|n| n.clamp(1, 100) as u32)
        .unwrap_or(16)
}

fn strip_etag_quotes(raw: &str) -> &str {
    let s = raw.trim();
    let s = s.strip_prefix("W/").unwrap_or(s);
    s.strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(s)
}

// ---- Session rendering ----

fn default_constants(max_members: u32, my_xuid: u64) -> Json {
    let initiators = if my_xuid != 0 {
        vec![Json::str(my_xuid.to_string())]
    } else {
        Vec::new()
    };
    Json::obj(vec![
        (
            "system",
            Json::obj(vec![
                ("version", Json::u64(1)),
                ("maxMembersCount", Json::u64(u64::from(max_members))),
                ("visibility", Json::str("open")),
                ("initiators", Json::Arr(initiators)),
                ("capabilities", Json::obj(vec![])),
            ]),
        ),
        ("custom", Json::obj(vec![])),
    ])
}

fn default_properties(my_xuid: u64) -> Json {
    let owners = if my_xuid != 0 {
        vec![Json::str(my_xuid.to_string())]
    } else {
        Vec::new()
    };
    Json::obj(vec![
        (
            "system",
            Json::obj(vec![
                ("keywords", Json::Arr(Vec::new())),
                ("owners", Json::Arr(owners)),
                ("joinRestriction", Json::str("none")),
                ("readRestriction", Json::str("none")),
                ("closed", Json::Bool(false)),
                ("locked", Json::Bool(false)),
                ("turn", Json::Arr(Vec::new())),
            ]),
        ),
        ("custom", Json::obj(vec![])),
    ])
}

fn default_member_json(peer: PeerId, xuid: u64, gamertag: &str, title_id: u32, now: &str) -> Json {
    Json::obj(vec![
        ("xuid", Json::str(xuid.to_string())),
        ("gamertag", Json::str(gamertag)),
        ("deviceToken", Json::str(peer_device_token(peer))),
        ("nat", Json::str("open")),
        ("activeTitleId", Json::str(title_id.to_string())),
        ("joinTime", Json::str(now)),
        ("reserved", Json::Bool(false)),
        (
            "constants",
            Json::obj(vec![
                (
                    "system",
                    Json::obj(vec![
                        ("xuid", Json::str(xuid.to_string())),
                        ("initialize", Json::Bool(false)),
                    ]),
                ),
                ("custom", Json::obj(vec![])),
            ]),
        ),
        (
            "properties",
            Json::obj(vec![
                (
                    "system",
                    Json::obj(vec![
                        ("active", Json::Bool(true)),
                        ("ready", Json::Bool(false)),
                    ]),
                ),
                ("custom", Json::obj(vec![])),
            ]),
        ),
    ])
}

fn apply_member_patch(member_json: &mut Json, patch: &Json, peer: PeerId, xuid: u64) {
    if !patch.get("constants").is_null() {
        let mut cur = member_json.get("constants").clone();
        merge_json(&mut cur, patch.get("constants"));
        set_field(member_json, "constants", cur);
    }
    if !patch.get("properties").is_null() {
        let mut cur = member_json.get("properties").clone();
        merge_json(&mut cur, patch.get("properties"));
        set_field(member_json, "properties", cur);
    }
    if let Some(gt) = patch.get("gamertag").as_str() {
        set_field(member_json, "gamertag", Json::str(gt));
    }
    if let Some(dt) = patch.get("deviceToken").as_str() {
        set_field(member_json, "deviceToken", Json::str(dt));
    } else if member_json
        .get("deviceToken")
        .as_str()
        .is_none_or(str::is_empty)
    {
        set_field(
            member_json,
            "deviceToken",
            Json::str(peer_device_token(peer)),
        );
    }
    if let Some(nat) = patch.get("nat").as_str() {
        set_field(member_json, "nat", Json::str(nat));
    }
    if xuid != 0 {
        set_field(member_json, "xuid", Json::str(xuid.to_string()));
        let mut constants = member_json.get("constants").clone();
        let mut sys = constants.get("system").clone();
        if !matches!(sys, Json::Obj(_)) {
            sys = Json::obj(vec![]);
        }
        set_field(&mut sys, "xuid", Json::str(xuid.to_string()));
        if !matches!(constants, Json::Obj(_)) {
            constants = Json::obj(vec![]);
        }
        set_field(&mut constants, "system", sys);
        set_field(member_json, "constants", constants);
    }
}

fn render_member(m: &Member, index: usize, total: usize) -> Json {
    let stored = jattr(&m.attrs, "m");
    let xuid_str = stored
        .get("xuid")
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| super::xuid_of(m.id).to_string());
    let gamertag = stored
        .get("gamertag")
        .as_str()
        .unwrap_or_default()
        .to_string();
    let device_token = stored
        .get("deviceToken")
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| peer_device_token(m.id));
    let nat = stored.get("nat").as_str().unwrap_or("open").to_string();
    let active_title_id = stored
        .get("activeTitleId")
        .as_str()
        .map(str::to_string)
        .or_else(|| stored.get("activeTitleId").as_u64().map(|n| n.to_string()))
        .unwrap_or_else(|| {
            super::title()
                .map(|t| t.id.to_string())
                .unwrap_or_else(|| "0".into())
        });
    let join_time = stored
        .get("joinTime")
        .as_str()
        .unwrap_or("2026-01-01T00:00:00.000Z")
        .to_string();
    let reserved = stored.get("reserved").as_bool().unwrap_or(false);

    let mut constants = stored.get("constants").clone();
    if !matches!(constants, Json::Obj(_)) {
        constants = Json::obj(vec![
            ("system", Json::obj(vec![])),
            ("custom", Json::obj(vec![])),
        ]);
    }
    let mut c_sys = constants.get("system").clone();
    if !matches!(c_sys, Json::Obj(_)) {
        c_sys = Json::obj(vec![]);
    }
    set_field(&mut c_sys, "xuid", Json::str(xuid_str));
    set_field(&mut c_sys, "index", Json::u64(index as u64));
    if c_sys.get("initialize").is_null() {
        set_field(&mut c_sys, "initialize", Json::Bool(false));
    }
    set_field(&mut constants, "system", c_sys);
    if constants.get("custom").is_null() {
        set_field(&mut constants, "custom", Json::obj(vec![]));
    }

    let mut properties = stored.get("properties").clone();
    if !matches!(properties, Json::Obj(_)) {
        properties = Json::obj(vec![
            (
                "system",
                Json::obj(vec![
                    ("active", Json::Bool(true)),
                    ("ready", Json::Bool(false)),
                ]),
            ),
            ("custom", Json::obj(vec![])),
        ]);
    }
    if properties.get("custom").is_null() {
        set_field(&mut properties, "custom", Json::obj(vec![]));
    }

    let mut fields = vec![
        ("constants", constants),
        ("properties", properties),
        ("gamertag", Json::str(gamertag)),
        ("deviceToken", Json::str(device_token)),
        ("nat", Json::str(nat)),
        ("activeTitleId", Json::str(active_title_id)),
        ("joinTime", Json::str(join_time)),
        ("reserved", Json::Bool(reserved)),
    ];
    if index + 1 < total {
        fields.push(("next", Json::u64((index + 1) as u64)));
    }
    Json::obj(fields)
}

/// Renders a LAN lobby as an MPSD Contract 107 session JSON object.
pub(crate) fn render_session_body(lobby: &Lobby, change_number: u64) -> Json {
    let m = meta(lobby);
    let branch = m
        .get("branch")
        .as_str()
        .unwrap_or("00000000-0000-0000-0000-000000000000")
        .to_string();
    let correlation_id = m
        .get("correlationId")
        .as_str()
        .unwrap_or("00000000-0000-0000-0000-000000000000")
        .to_string();
    let start_time = m
        .get("startTime")
        .as_str()
        .unwrap_or("2026-01-01T00:00:00.000Z")
        .to_string();
    let constants = if matches!(m.get("constants"), Json::Obj(_)) {
        m.get("constants").clone()
    } else {
        default_constants(lobby.max_members, 0)
    };
    let properties = if matches!(m.get("properties"), Json::Obj(_)) {
        m.get("properties").clone()
    } else {
        default_properties(0)
    };

    let count = lobby.members.len();
    let mut member_entries = Vec::with_capacity(count);
    for (i, mem) in lobby.members.iter().enumerate() {
        member_entries.push((i.to_string(), render_member(mem, i, count)));
    }
    let members_info = Json::obj(vec![
        ("first", Json::u64(0)),
        ("next", Json::u64(count as u64)),
        ("count", Json::u64(count as u64)),
        ("accepted", Json::u64(count as u64)),
    ]);

    Json::obj(vec![
        ("contractVersion", Json::u64(CONTRACT_VERSION)),
        ("correlationId", Json::str(correlation_id)),
        ("branch", Json::str(branch)),
        ("changeNumber", Json::u64(change_number)),
        ("startTime", Json::str(start_time)),
        ("constants", constants),
        ("properties", properties),
        ("membersInfo", members_info),
        ("members", Json::Obj(member_entries)),
    ])
}

fn render_summary(lobby: &Lobby) -> Json {
    let m = meta(lobby);
    let scid = text(&m, "scid");
    let template = text(&m, "template");
    let name = text(&m, "name");
    let start_time = m
        .get("startTime")
        .as_str()
        .unwrap_or("2026-01-01T00:00:00.000Z")
        .to_string();
    let visibility = m
        .get("constants")
        .get("system")
        .get("visibility")
        .as_str()
        .unwrap_or("open")
        .to_string();
    let join_restriction = m
        .get("properties")
        .get("system")
        .get("joinRestriction")
        .as_str()
        .unwrap_or("none")
        .to_string();
    let keywords = m.get("properties").get("system").get("keywords").clone();
    let keywords = if matches!(keywords, Json::Arr(_)) {
        keywords
    } else {
        Json::Arr(Vec::new())
    };
    let first_xuid = lobby
        .members
        .first()
        .map(|mem| {
            jattr(&mem.attrs, "m")
                .get("xuid")
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| super::xuid_of(mem.id).to_string())
        })
        .unwrap_or_default();

    let mut fields = vec![
        (
            "sessionRef",
            Json::obj(vec![
                ("scid", Json::str(scid)),
                ("templateName", Json::str(template)),
                ("name", Json::str(name)),
            ]),
        ),
        ("startTime", Json::str(start_time)),
        ("visibility", Json::str(visibility)),
        ("joinRestriction", Json::str(join_restriction)),
        ("keywords", keywords),
        ("status", Json::str("active")),
        ("accepted", Json::u64(lobby.members.len() as u64)),
        ("maxMembersCount", Json::u64(u64::from(lobby.max_members))),
    ];
    if !first_xuid.is_empty() {
        fields.push(("firstMemberXuid", Json::str(first_xuid)));
    }
    Json::obj(fields)
}

// ---- LAN queries ----

fn find_lobby(id: &str) -> Option<Lobby> {
    if let Some(l) = net::lan()?.lobby(id).filter(|l| l.namespace == NS) {
        return Some(l);
    }
    let mut q = Query::new(NS);
    q.lobby_id = Some(id.to_string());
    super::search(q, SEARCH_WAIT)
        .into_iter()
        .find(|l| l.namespace == NS)
}

fn search_scid(scid: Option<&str>) -> Vec<Lobby> {
    let mut q = Query::new(NS);
    q.max_results = 200;
    if let Some(s) = scid.filter(|s| !s.is_empty()) {
        q.filters.push(Filter::Bucket {
            op: Op::Eq,
            value: s.to_ascii_lowercase(),
        });
    }
    let lan = net::lan();
    super::search(q, SEARCH_WAIT)
        .into_iter()
        .filter(|l| l.namespace == NS)
        .map(|l| lan.and_then(|lan| lan.lobby(&l.id)).unwrap_or(l))
        .collect()
}

fn lobby_has_xuid(lobby: &Lobby, xuid: u64) -> bool {
    let xstr = xuid.to_string();
    lobby.members.iter().any(|m| {
        jattr(&m.attrs, "m").get("xuid").as_str() == Some(xstr.as_str())
            || super::xuid_of(m.id) == xuid
    })
}

fn lobby_has_keyword(lobby: &Lobby, keyword: &str) -> bool {
    meta(lobby)
        .get("properties")
        .get("system")
        .get("keywords")
        .as_arr()
        .iter()
        .filter_map(Json::as_str)
        .any(|k| k.eq_ignore_ascii_case(keyword))
}

// ---- Session CRUD ----

fn put_session(
    scid: &str,
    template: &str,
    name: &str,
    req: &Request,
    body: &Json,
) -> (u16, String) {
    let Some(lan) = net::lan() else {
        return (503, String::new());
    };
    super::start_pump();
    let id = session_id(scid, template, name);
    let existing = find_lobby(&id);

    // Precondition checks: If-None-Match: * (CreateNew) and If-Match (UpdateExisting / SynchronizedUpdate).
    let create_new = req.header("If-None-Match").is_some_and(|v| v.trim() == "*");
    if create_new && let Some(ref lobby) = existing {
        return precondition_failed(&id, lobby);
    }
    if let Some(if_match) = req.header("If-Match") {
        let trimmed = if_match.trim();
        if trimmed == "*" {
            if existing.is_none() {
                return (412, String::new());
            }
        } else if let Some(ref lobby) = existing {
            let want = strip_etag_quotes(trimmed);
            let current = current_etag_for(&id, lobby);
            if want != current {
                return precondition_failed(&id, lobby);
            }
        } else {
            return (412, String::new());
        }
    }

    if let Some(x) = body
        .get("members")
        .get("me")
        .get("constants")
        .get("system")
        .get("xuid")
        .as_str()
        .and_then(super::mpa::parse_user_id)
        .or_else(|| {
            body.get("members")
                .get("me")
                .get("constants")
                .get("system")
                .get("xuid")
                .as_u64()
        })
        && x != 0
    {
        super::learn(x);
    }
    let my_xuid = super::xuid_of(lan.me());
    let my_name = lan.name().to_string();
    let title_id = super::title().map(|t| t.id).unwrap_or(0);
    let now = now_iso();

    // Check if the request is removing "me" via `"members": {"me": null}`.
    let leaving = body
        .get("members")
        .as_obj()
        .iter()
        .any(|(k, v)| k == "me" && v.is_null());

    if let Some(mut lobby) = existing {
        if leaving {
            let _ = lan.leave(&id);
            super::state().mpsd.forget(&id);
            log!("xboxlive mpsd: left session {id} via PUT members.me=null");
            return (204, String::new());
        }

        // Join the LAN lobby if we are not yet a member.
        if lan.lobby(&id).is_none() {
            super::clear_join(&id);
            match lan.join(&lobby) {
                Ok(()) => match super::wait_join(&id, JOIN_WAIT) {
                    JoinResult::Ok => {}
                    JoinResult::Full => return (403, String::new()),
                    JoinResult::NotAllowed => return (403, String::new()),
                    JoinResult::NotFound | JoinResult::WrongSecret | JoinResult::TimedOut => {
                        let _ = lan.leave(&id);
                        return (404, String::new());
                    }
                },
                Err(LobbyError::AlreadyIn) => {}
                Err(_) => return (404, String::new()),
            }
            if let Some(fresh) = lan.lobby(&id) {
                lobby = fresh;
            }
        }

        // Build updated member attributes for "me".
        let mut my_member = lobby
            .member(lan.me())
            .map(|m| jattr(&m.attrs, "m"))
            .filter(|j| matches!(j, Json::Obj(_)))
            .unwrap_or_else(|| default_member_json(lan.me(), my_xuid, &my_name, title_id, &now));
        if let Some((_, me_patch)) = body.get("members").as_obj().iter().find(|(k, _)| k == "me") {
            apply_member_patch(&mut my_member, me_patch, lan.me(), my_xuid);
        }
        let my_member_attr = attr_json("m", &my_member, true);

        // Update lobby-level metadata if we are the owner (or merge properties).
        let mut lobby_update: Option<Lobby> = None;
        if lobby.owner == lan.me() {
            let mut m = meta(&lobby);
            if !body.get("properties").is_null() {
                let mut props = m.get("properties").clone();
                merge_json(&mut props, body.get("properties"));
                set_field(&mut m, "properties", props);
            }
            if !body.get("constants").is_null() {
                let mut consts = m.get("constants").clone();
                merge_json(&mut consts, body.get("constants"));
                set_field(&mut m, "constants", consts);
            }
            let mut next = lobby.clone();
            next.max_members = max_members_from_constants(m.get("constants"));
            next.permission = permission_from_visibility(m.get("constants"));
            set_attr(&mut next.attrs, attr_json("mpsd", &m, true));
            lobby_update = Some(next);
        }

        let _ = lan.update(&id, lobby_update.as_ref(), &[my_member_attr], &[]);
        let updated = lan.lobby(&id).unwrap_or(lobby);
        return respond_session(200, &id, &updated);
    }

    // Session does not exist yet: create a new LAN lobby.
    if leaving {
        return (204, String::new());
    }
    let mut constants = default_constants(16, my_xuid);
    if !body.get("constants").is_null() {
        merge_json(&mut constants, body.get("constants"));
    }
    let mut properties = default_properties(my_xuid);
    if !body.get("properties").is_null() {
        merge_json(&mut properties, body.get("properties"));
    }
    let max_members = max_members_from_constants(&constants);
    let branch = crate::util::encoding::uuid();
    let correlation_id = crate::util::encoding::uuid();
    let m = Json::obj(vec![
        ("scid", Json::str(scid)),
        ("template", Json::str(template)),
        ("name", Json::str(name)),
        ("branch", Json::str(branch)),
        ("correlationId", Json::str(correlation_id)),
        ("startTime", Json::str(now.clone())),
        ("constants", constants.clone()),
        ("properties", properties),
    ]);

    let mut my_member = default_member_json(lan.me(), my_xuid, &my_name, title_id, &now);
    if let Some((_, me_patch)) = body.get("members").as_obj().iter().find(|(k, _)| k == "me") {
        apply_member_patch(&mut my_member, me_patch, lan.me(), my_xuid);
    }

    let mut lobby = Lobby::new(NS);
    lobby.id = id.clone();
    lobby.bucket = scid.to_ascii_lowercase();
    lobby.max_members = max_members;
    lobby.permission = permission_from_visibility(&constants);
    lobby.join_by_id = true;
    lobby.host_migration = true;
    lobby.attrs.push(attr_json("mpsd", &m, true));
    lobby.members = vec![Member {
        id: lan.me(),
        attrs: vec![attr_json("m", &my_member, true)],
    }];

    match lan.create_lobby(lobby) {
        Ok(created) => {
            log!(
                "xboxlive mpsd: created session {id} (max {})",
                created.max_members
            );
            respond_session(201, &id, &created)
        }
        Err(_) => {
            // Race: another peer created it concurrently; honor If-None-Match: * or return 200.
            match find_lobby(&id) {
                Some(l) if create_new => precondition_failed(&id, &l),
                Some(l) => respond_session(200, &id, &l),
                None => (409, String::new()),
            }
        }
    }
}

fn current_etag_for(id: &str, lobby: &Lobby) -> String {
    let m = meta(lobby);
    let scid = text(&m, "scid");
    let template = text(&m, "template");
    let name = text(&m, "name");
    let branch = text(&m, "branch");
    let view = render_session_body(lobby, 0);
    let (_, etag, _) = super::state()
        .mpsd
        .record_view(id, &scid, &template, &name, &branch, view);
    etag
}

fn precondition_failed(id: &str, lobby: &Lobby) -> (u16, String) {
    let m = meta(lobby);
    let scid = text(&m, "scid");
    let template = text(&m, "template");
    let name = text(&m, "name");
    let branch = text(&m, "branch");
    let view = render_session_body(lobby, 0);
    let (change_number, etag, _) = super::state()
        .mpsd
        .record_view(id, &scid, &template, &name, &branch, view);
    crate::https::server::add_header("ETag", &format!("\"{etag}\""));
    (412, render_session_body(lobby, change_number).to_string())
}

fn respond_session(status: u16, id: &str, lobby: &Lobby) -> (u16, String) {
    let m = meta(lobby);
    let scid = text(&m, "scid");
    let template = text(&m, "template");
    let name = text(&m, "name");
    let branch = text(&m, "branch");
    let view = render_session_body(lobby, 0);
    let (change_number, etag, _) = super::state()
        .mpsd
        .record_view(id, &scid, &template, &name, &branch, view);
    crate::https::server::add_header("ETag", &format!("\"{etag}\""));
    (
        status,
        render_session_body(lobby, change_number).to_string(),
    )
}

fn get_session(scid: &str, template: &str, name: &str) -> (u16, String) {
    let id = session_id(scid, template, name);
    let Some(lobby) = find_lobby(&id) else {
        // MPSD returns 204 No Content when a requested session does not exist.
        return (204, String::new());
    };
    respond_session(200, &id, &lobby)
}

fn leave_session(scid: &str, template: &str, name: &str) -> (u16, String) {
    let Some(lan) = net::lan() else {
        return (503, String::new());
    };
    let id = session_id(scid, template, name);
    let _ = lan.leave(&id);
    super::state().mpsd.forget(&id);
    log!("xboxlive mpsd: left session {id}");
    (204, String::new())
}

// ---- Handles ----

fn collect_handles(lobby: &Lobby) -> Vec<Json> {
    let mut out = Vec::new();
    for h in jattr(&lobby.attrs, "handles").as_arr() {
        out.push(h.clone());
    }
    for mem in &lobby.members {
        for h in jattr(&mem.attrs, "h").as_arr() {
            out.push(h.clone());
        }
    }
    out
}

fn upsert_handle_in_list(list: &mut Vec<Json>, handle_json: &Json) {
    if handle_json
        .get("type")
        .as_str()
        .is_some_and(|t| t.eq_ignore_ascii_case("activity"))
        && let Some(owner) = handle_json.get("ownerXuid").as_str()
    {
        list.retain(|h| {
            !(h.get("type")
                .as_str()
                .is_some_and(|t| t.eq_ignore_ascii_case("activity"))
                && h.get("ownerXuid").as_str() == Some(owner))
        });
    }
    list.push(handle_json.clone());
}

fn attach_handle_to_lobby(lobby_id: &str, handle_json: &Json) {
    let Some(lan) = net::lan() else { return };
    let Some(mut lobby) = lan.lobby(lobby_id) else {
        return;
    };
    if lobby.owner == lan.me() {
        let mut list = jattr(&lobby.attrs, "handles").as_arr().to_vec();
        upsert_handle_in_list(&mut list, handle_json);
        set_attr(
            &mut lobby.attrs,
            attr_json("handles", &Json::Arr(list), true),
        );
        let _ = lan.update(lobby_id, Some(&lobby), &[], &[]);
    } else if let Some(me) = lobby.member(lan.me()) {
        let mut list = jattr(&me.attrs, "h").as_arr().to_vec();
        upsert_handle_in_list(&mut list, handle_json);
        let _ = lan.update(
            lobby_id,
            None,
            &[attr_json("h", &Json::Arr(list), true)],
            &[],
        );
    }
}

fn detach_handle_from_lobby(lobby_id: &str, handle_id: &str) {
    let Some(lan) = net::lan() else { return };
    let Some(mut lobby) = lan.lobby(lobby_id) else {
        return;
    };
    if lobby.owner == lan.me() {
        let mut list = jattr(&lobby.attrs, "handles").as_arr().to_vec();
        let before = list.len();
        list.retain(|h| {
            !h.get("id")
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(handle_id))
        });
        if list.len() != before {
            set_attr(
                &mut lobby.attrs,
                attr_json("handles", &Json::Arr(list), true),
            );
            let _ = lan.update(lobby_id, Some(&lobby), &[], &[]);
        }
    }
    if let Some(me) = lobby.member(lan.me()) {
        let mut list = jattr(&me.attrs, "h").as_arr().to_vec();
        let before = list.len();
        list.retain(|h| {
            !h.get("id")
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(handle_id))
        });
        if list.len() != before {
            let _ = lan.update(
                lobby_id,
                None,
                &[attr_json("h", &Json::Arr(list), true)],
                &[],
            );
        }
    }
}

fn post_handle(body: &Json) -> (u16, String) {
    let Some(lan) = net::lan() else {
        return (503, String::new());
    };
    let kind = body
        .get("type")
        .as_str()
        .unwrap_or("activity")
        .to_ascii_lowercase();
    let sref = body.get("sessionRef");
    let scid = text(sref, "scid");
    let template = text(sref, "templateName");
    let name = text(sref, "name");
    if scid.is_empty() || template.is_empty() || name.is_empty() {
        return (400, String::new());
    }
    let id = crate::util::encoding::uuid();
    let owner_xuid = super::xuid_of(lan.me());
    let mut handle_fields = vec![
        ("id", Json::str(id.clone())),
        ("type", Json::str(kind.clone())),
        ("version", Json::u64(1)),
        (
            "sessionRef",
            Json::obj(vec![
                ("scid", Json::str(scid.clone())),
                ("templateName", Json::str(template.clone())),
                ("name", Json::str(name.clone())),
            ]),
        ),
        ("ownerXuid", Json::str(owner_xuid.to_string())),
    ];
    if !body.get("searchAttributes").is_null() {
        handle_fields.push(("searchAttributes", body.get("searchAttributes").clone()));
    }
    if !body.get("inviteAttributes").is_null() {
        handle_fields.push(("inviteAttributes", body.get("inviteAttributes").clone()));
    }
    if let Some(invited) = body.get("invitedXuid").as_str() {
        handle_fields.push(("invitedXuid", Json::str(invited)));
    }
    let handle_json = Json::obj(handle_fields);

    let lobby_id = session_id(&scid, &template, &name);
    super::state().mpsd.put_handle(StoredHandle {
        id: id.clone(),
        scid: scid.clone(),
        template: template.clone(),
        name: name.clone(),
    });
    attach_handle_to_lobby(&lobby_id, &handle_json);

    if kind == "invite"
        && let Some(invited_xuid) = body
            .get("invitedXuid")
            .as_str()
            .and_then(super::mpa::parse_user_id)
            .or_else(|| body.get("invitedXuid").as_u64())
        && let Some(peer) = super::peer_of(invited_xuid)
    {
        let connect = format!("xbl-handle:{id}");
        let sent = crate::invite::send(Some(peer), &connect);
        log!("xboxlive mpsd: invite handle {id} to xuid {invited_xuid} (sent {sent})");
    } else {
        log!("xboxlive mpsd: created {kind} handle {id} for {lobby_id}");
    }

    (200, Json::obj(vec![("id", Json::str(id))]).to_string())
}

fn resolve_handle(handle_id: &str) -> Option<(String, String, String)> {
    if let Some(h) = super::state().mpsd.get_handle(handle_id) {
        return Some((h.scid, h.template, h.name));
    }
    for lobby in search_scid(None) {
        for h in collect_handles(&lobby) {
            if h.get("id")
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(handle_id))
            {
                let sr = h.get("sessionRef");
                return Some((text(sr, "scid"), text(sr, "templateName"), text(sr, "name")));
            }
        }
    }
    None
}

fn query_handles(q: &str, body: &Json) -> (u16, String) {
    let want_type = body
        .get("type")
        .as_str()
        .unwrap_or("activity")
        .to_ascii_lowercase();
    let scid = body.get("scid").as_str().filter(|s| !s.is_empty());
    let template = body.get("templateName").as_str().filter(|s| !s.is_empty());
    let include_related = super::api::query(q, "include")
        .is_some_and(|v| v.to_ascii_lowercase().contains("relatedinfo"));

    let mut owner_filter: Option<Vec<u64>> = None;
    let owners = body.get("owners");
    if matches!(owners.get("xuids"), Json::Arr(_)) {
        owner_filter = Some(
            owners
                .get("xuids")
                .as_arr()
                .iter()
                .filter_map(|x| {
                    x.as_str()
                        .and_then(super::mpa::parse_user_id)
                        .or_else(|| x.as_u64())
                })
                .collect(),
        );
    }

    let lobbies = search_scid(scid);
    let mut results = Vec::new();
    for lobby in &lobbies {
        let m = meta(lobby);
        if let Some(t) = template
            && !text(&m, "template").eq_ignore_ascii_case(t)
        {
            continue;
        }
        for mut h in collect_handles(lobby) {
            if !h
                .get("type")
                .as_str()
                .unwrap_or_default()
                .eq_ignore_ascii_case(&want_type)
            {
                continue;
            }
            if let Some(ref want_owners) = owner_filter {
                let hx = h
                    .get("ownerXuid")
                    .as_str()
                    .and_then(super::mpa::parse_user_id)
                    .unwrap_or(0);
                if !want_owners.contains(&hx) {
                    continue;
                }
            }
            if include_related {
                let vis = m
                    .get("constants")
                    .get("system")
                    .get("visibility")
                    .as_str()
                    .unwrap_or("open");
                let jr = m
                    .get("properties")
                    .get("system")
                    .get("joinRestriction")
                    .as_str()
                    .unwrap_or("none");
                let closed = m
                    .get("properties")
                    .get("system")
                    .get("closed")
                    .as_bool()
                    .unwrap_or(false);
                let session_owners = m.get("properties").get("system").get("owners").clone();
                let session_owners = if matches!(session_owners, Json::Arr(_)) {
                    session_owners
                } else {
                    Json::Arr(Vec::new())
                };
                set_field(
                    &mut h,
                    "relatedInfo",
                    Json::obj(vec![
                        ("visibility", Json::str(vis)),
                        ("joinRestriction", Json::str(jr)),
                        ("closed", Json::Bool(closed)),
                        ("maxMembersCount", Json::u64(u64::from(lobby.max_members))),
                        ("membersCount", Json::u64(lobby.members.len() as u64)),
                        ("sessionOwners", session_owners),
                    ]),
                );
            }
            results.push(h);
        }
    }
    (
        200,
        Json::obj(vec![("results", Json::Arr(results))]).to_string(),
    )
}

// ---- Session queries ----

fn query_sessions(
    scid: &str,
    template: Option<&str>,
    q: &str,
    xuids_filter: Option<&[u64]>,
) -> (u16, String) {
    let xuid_q = super::api::query(q, "xuid").and_then(|s| super::mpa::parse_user_id(&s));
    let keyword_q = super::api::query(q, "keyword");
    let skip: usize = super::api::query(q, "skip")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let take: usize = super::api::query(q, "take")
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(100);

    let results: Vec<Json> = search_scid(Some(scid))
        .iter()
        .filter(|l| {
            if let Some(t) = template
                && !text(&meta(l), "template").eq_ignore_ascii_case(t)
            {
                return false;
            }
            if let Some(x) = xuid_q
                && !lobby_has_xuid(l, x)
            {
                return false;
            }
            if let Some(xs) = xuids_filter
                && !xs.iter().any(|&x| lobby_has_xuid(l, x))
            {
                return false;
            }
            if let Some(ref kw) = keyword_q
                && !lobby_has_keyword(l, kw)
            {
                return false;
            }
            true
        })
        .skip(skip)
        .take(take)
        .map(render_summary)
        .collect();
    (
        200,
        Json::obj(vec![("results", Json::Arr(results))]).to_string(),
    )
}

// ---- Top-level router ----

/// Answers one request to `sessiondirectory.xboxlive.com`.
pub fn handle(req: &Request, body: &Json) -> (u16, String) {
    let (path, q) = req.path.split_once('?').unwrap_or((&req.path, ""));
    let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    let get = req.method.eq_ignore_ascii_case("GET");
    let put = req.method.eq_ignore_ascii_case("PUT");
    let post = req.method.eq_ignore_ascii_case("POST");
    let delete = req.method.eq_ignore_ascii_case("DELETE");

    match segs.as_slice() {
        // PUT/GET /serviceconfigs/{scid}/sessiontemplates/{template}/sessions/{name}
        [
            "serviceconfigs",
            scid,
            "sessiontemplates",
            template,
            "sessions",
            name,
        ] if put => put_session(scid, template, name, req, body),
        [
            "serviceconfigs",
            scid,
            "sessiontemplates",
            template,
            "sessions",
            name,
        ] if get => get_session(scid, template, name),
        // DELETE /serviceconfigs/{scid}/sessiontemplates/{template}/sessions/{name}/members/me
        [
            "serviceconfigs",
            scid,
            "sessiontemplates",
            template,
            "sessions",
            name,
            "members",
            "me",
        ] if delete => leave_session(scid, template, name),
        // GET /serviceconfigs/{scid}/sessions
        ["serviceconfigs", scid, "sessions"] if get => query_sessions(scid, None, q, None),
        // GET /serviceconfigs/{scid}/sessiontemplates/{template}/sessions
        [
            "serviceconfigs",
            scid,
            "sessiontemplates",
            template,
            "sessions",
        ] if get => query_sessions(scid, Some(template), q, None),
        // POST /serviceconfigs/{scid}/batch
        ["serviceconfigs", scid, "batch"] if post => {
            let xs: Vec<u64> = body
                .get("xuids")
                .as_arr()
                .iter()
                .filter_map(|x| {
                    x.as_str()
                        .and_then(super::mpa::parse_user_id)
                        .or_else(|| x.as_u64())
                })
                .collect();
            query_sessions(scid, None, q, Some(&xs))
        }
        // POST /serviceconfigs/{scid}/sessiontemplates/{template}/batch
        [
            "serviceconfigs",
            scid,
            "sessiontemplates",
            template,
            "batch",
        ] if post => {
            let xs: Vec<u64> = body
                .get("xuids")
                .as_arr()
                .iter()
                .filter_map(|x| {
                    x.as_str()
                        .and_then(super::mpa::parse_user_id)
                        .or_else(|| x.as_u64())
                })
                .collect();
            query_sessions(scid, Some(template), q, Some(&xs))
        }
        // POST /handles
        ["handles"] if post => post_handle(body),
        // POST /handles/query
        ["handles", "query"] if post => query_handles(q, body),
        // GET/PUT /handles/{handleId}/session
        ["handles", handle_id, "session"] if get => {
            let Some((scid, template, name)) = resolve_handle(handle_id) else {
                return (404, String::new());
            };
            get_session(&scid, &template, &name)
        }
        ["handles", handle_id, "session"] if put => {
            let Some((scid, template, name)) = resolve_handle(handle_id) else {
                return (404, String::new());
            };
            put_session(&scid, &template, &name, req, body)
        }
        // DELETE /handles/{handleId}
        ["handles", handle_id] if delete => {
            if let Some(h) = super::state().mpsd.remove_handle(handle_id) {
                let lid = session_id(&h.scid, &h.template, &h.name);
                detach_handle_from_lobby(&lid, handle_id);
            }
            (200, String::new())
        }
        _ => (404, String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_json_merges_nested_objects_and_deletes_nulls() {
        let mut target = Json::parse(r#"{"a":1,"b":{"x":10,"y":20},"c":"keep"}"#).unwrap();
        let patch = Json::parse(r#"{"b":{"y":null,"z":30},"d":true}"#).unwrap();
        merge_json(&mut target, &patch);
        assert_eq!(target.get("a").as_u64(), Some(1));
        assert_eq!(target.get("b").get("x").as_u64(), Some(10));
        assert!(target.get("b").get("y").is_null());
        assert_eq!(target.get("b").get("z").as_u64(), Some(30));
        assert_eq!(target.get("c").as_str(), Some("keep"));
        assert_eq!(target.get("d").as_bool(), Some(true));
    }

    #[test]
    fn render_session_builds_valid_xsapi_linked_member_list() {
        let p1 = PeerId([1; 16]);
        let p2 = PeerId([2; 16]);
        let mut lobby = Lobby::new(NS);
        lobby.id = session_id("scid-1", "LobbyTemplate", "sess-1");
        lobby.max_members = 4;
        let m = Json::obj(vec![
            ("scid", Json::str("scid-1")),
            ("template", Json::str("LobbyTemplate")),
            ("name", Json::str("sess-1")),
            ("branch", Json::str("branch-uuid")),
            ("correlationId", Json::str("corr-uuid")),
            ("startTime", Json::str("2026-12-18T00:00:00.000Z")),
            ("constants", default_constants(4, 1001)),
            ("properties", default_properties(1001)),
        ]);
        lobby.attrs.push(attr_json("mpsd", &m, true));
        lobby.members.push(Member {
            id: p1,
            attrs: vec![attr_json(
                "m",
                &default_member_json(p1, 1001, "Alice", 305419896, "2026-12-18T00:00:00.000Z"),
                true,
            )],
        });
        lobby.members.push(Member {
            id: p2,
            attrs: vec![attr_json(
                "m",
                &default_member_json(p2, 1002, "Bob", 305419896, "2026-12-18T00:00:01.000Z"),
                true,
            )],
        });

        let j = render_session_body(&lobby, 5);
        assert_eq!(j.get("contractVersion").as_u64(), Some(107));
        assert_eq!(j.get("changeNumber").as_u64(), Some(5));
        assert_eq!(j.get("branch").as_str(), Some("branch-uuid"));
        assert_eq!(j.get("membersInfo").get("first").as_u64(), Some(0));
        assert_eq!(j.get("membersInfo").get("next").as_u64(), Some(2));
        assert_eq!(j.get("membersInfo").get("count").as_u64(), Some(2));
        assert_eq!(j.get("membersInfo").get("accepted").as_u64(), Some(2));

        let m0 = j.get("members").get("0");
        let m1 = j.get("members").get("1");
        assert_eq!(m0.get("gamertag").as_str(), Some("Alice"));
        assert_eq!(m0.get("next").as_u64(), Some(1));
        assert_eq!(
            m0.get("constants").get("system").get("xuid").as_str(),
            Some("1001")
        );
        assert_eq!(
            m0.get("constants").get("system").get("index").as_u64(),
            Some(0)
        );
        assert_eq!(m1.get("gamertag").as_str(), Some("Bob"));
        assert!(m1.get("next").is_null(), "last member has no next pointer");
        assert_eq!(
            m1.get("constants").get("system").get("index").as_u64(),
            Some(1)
        );

        let summary = render_summary(&lobby);
        assert_eq!(
            summary.get("sessionRef").get("scid").as_str(),
            Some("scid-1")
        );
        assert_eq!(summary.get("accepted").as_u64(), Some(2));
        assert_eq!(summary.get("firstMemberXuid").as_str(), Some("1001"));
    }

    #[test]
    fn etag_quotes_and_weak_prefix_strip_cleanly() {
        assert_eq!(strip_etag_quotes(r#""abc:3""#), "abc:3");
        assert_eq!(strip_etag_quotes(r#"W/"abc:3""#), "abc:3");
        assert_eq!(strip_etag_quotes("abc:3"), "abc:3");
    }

    #[test]
    fn tracked_session_bumps_change_number_only_when_view_changes() {
        let state = MpsdState::new();
        let v1 = Json::parse(r#"{"a":1}"#).unwrap();
        let v2 = Json::parse(r#"{"a":2}"#).unwrap();

        let (c1, e1, ch1) = state.record_view("s~t~n", "s", "t", "n", "br", v1.clone());
        assert_eq!((c1, e1.as_str(), ch1), (1, "br:1", false));

        let (c2, e2, ch2) = state.record_view("s~t~n", "s", "t", "n", "br", v1);
        assert_eq!((c2, e2.as_str(), ch2), (1, "br:1", false));

        let (c3, e3, ch3) = state.record_view("s~t~n", "s", "t", "n", "br", v2);
        assert_eq!((c3, e3.as_str(), ch3), (2, "br:2", true));
    }

    #[test]
    fn handles_are_case_insensitive_and_activity_handles_replace_per_owner() {
        let state = MpsdState::new();
        state.put_handle(StoredHandle {
            id: "AbCd-1234".into(),
            scid: "scid-1".into(),
            template: "tpl".into(),
            name: "sess".into(),
        });
        assert!(state.get_handle("abcd-1234").is_some());
        assert!(state.get_handle("ABCD-1234").is_some());
        assert!(state.remove_handle("ABCD-1234").is_some());
        assert!(state.get_handle("abcd-1234").is_none());

        let mut list = Vec::new();
        let a1 = Json::parse(r#"{"id":"h1","type":"activity","ownerXuid":"1001"}"#).unwrap();
        let a2 = Json::parse(r#"{"id":"h2","type":"activity","ownerXuid":"1001"}"#).unwrap();
        let a_other = Json::parse(r#"{"id":"h3","type":"activity","ownerXuid":"1002"}"#).unwrap();
        let inv = Json::parse(r#"{"id":"h4","type":"invite","ownerXuid":"1001"}"#).unwrap();
        upsert_handle_in_list(&mut list, &a1);
        upsert_handle_in_list(&mut list, &a_other);
        upsert_handle_in_list(&mut list, &inv);
        upsert_handle_in_list(&mut list, &a2);
        assert_eq!(list.len(), 3);
        assert!(!list.iter().any(|h| h.get("id").as_str() == Some("h1")));
        assert!(list.iter().any(|h| h.get("id").as_str() == Some("h2")));
        assert!(list.iter().any(|h| h.get("id").as_str() == Some("h3")));
        assert!(list.iter().any(|h| h.get("id").as_str() == Some("h4")));
    }
}
