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
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use peerparty_core::{
    Attr, Filter, JoinResult, Lobby, LobbyError, Member, Op, PeerId, Permission, Query, Value,
    find_attr, set_attr,
};

use crate::https::server::{HttpResponse, Request};
use crate::log;
use crate::net;
use crate::util::json::Json;
use crate::util::time::now_iso;

mod handles;
mod render;
#[cfg(test)]
mod tests;

#[cfg(test)]
use handles::upsert_handle_in_list;
use handles::{detach_handle_from_lobby, post_handle, query_handles, resolve_handle};
pub(crate) use render::render_session_body;
use render::render_summary;
use render::{apply_member_patch, default_constants, default_member_json, default_properties};

/// LAN lobby namespace used by Xbox Live MPSD sessions.
pub const NS: &str = "xboxlive.mpsd";
const CONTRACT_VERSION: u64 = 107;
const SEARCH_WAIT: Duration = Duration::from_secs(2);
const JOIN_WAIT: Duration = Duration::from_secs(8);
const MAX_HANDLES: usize = 512;
const MAX_TRACKED_SESSIONS: usize = 512;
const MAX_JSON_DEPTH: usize = 32;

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

#[derive(Default)]
struct TrackCache {
    map: HashMap<String, TrackedSession>,
    order: VecDeque<String>,
}

/// Per-instance MPSD session version tracking and local handle cache.
pub(crate) struct MpsdState {
    track: Mutex<TrackCache>,
    handles: Mutex<HandleCache>,
}

#[derive(Default)]
struct HandleCache {
    map: HashMap<String, StoredHandle>,
    order: VecDeque<String>,
}

impl MpsdState {
    pub(crate) fn new() -> Self {
        Self {
            track: Mutex::new("xboxlive.mpsd.track", TrackCache::default()),
            handles: Mutex::new("xboxlive.mpsd.handles", HandleCache::default()),
        }
    }

    pub(crate) fn tracked_ids(&self) -> Vec<String> {
        super::lock_sdk(&self.track, "xboxlive.mpsd.track")
            .map
            .keys()
            .cloned()
            .collect()
    }

    fn forget(&self, id: &str) {
        let mut t = super::lock_sdk(&self.track, "xboxlive.mpsd.track");
        if t.map.remove(id).is_some() {
            t.order.retain(|k| k != id);
        }
    }

    /// Reads the current `(change_number, etag)` without mutating tracked state.
    fn peek_view(&self, id: &str, branch: &str) -> (u64, String) {
        let t = super::lock_sdk(&self.track, "xboxlive.mpsd.track");
        match t.map.get(id) {
            Some(entry) => (
                entry.change_number,
                format!("{}:{}", entry.branch, entry.change_number),
            ),
            None => (1, format!("{branch}:1")),
        }
    }

    fn record_view(
        &self,
        id: &str,
        scid: &str,
        template: &str,
        name: &str,
        branch: &str,
        view: &Json,
    ) -> (u64, String, bool) {
        let mut t = super::lock_sdk(&self.track, "xboxlive.mpsd.track");
        match t.map.get_mut(id) {
            Some(entry) => {
                let changed = entry.last_view != *view;
                if changed {
                    entry.change_number += 1;
                    entry.last_view = view.clone();
                }
                let etag = format!("{}:{}", entry.branch, entry.change_number);
                (entry.change_number, etag, changed)
            }
            None => {
                let change_number = 1;
                let etag = format!("{branch}:{change_number}");
                let t = &mut *t;
                crate::util::baas::bounded_fifo_insert(
                    &mut t.map,
                    &mut t.order,
                    id.to_string(),
                    TrackedSession {
                        scid: scid.to_string(),
                        template: template.to_string(),
                        name: name.to_string(),
                        branch: branch.to_string(),
                        change_number,
                        last_view: view.clone(),
                    },
                    MAX_TRACKED_SESSIONS,
                    true,
                );
                (change_number, etag, false)
            }
        }
    }

    fn put_handle(&self, h: StoredHandle) {
        let key = h.id.to_ascii_lowercase();
        let mut cache = super::lock_sdk(&self.handles, "xboxlive.mpsd.handles");
        let cache = &mut *cache;
        crate::util::baas::bounded_fifo_insert(
            &mut cache.map,
            &mut cache.order,
            key,
            h,
            MAX_HANDLES,
            true,
        );
    }

    fn get_handle(&self, id: &str) -> Option<StoredHandle> {
        let key = id.to_ascii_lowercase();
        super::lock_sdk(&self.handles, "xboxlive.mpsd.handles")
            .map
            .get(&key)
            .cloned()
    }

    fn remove_handle(&self, id: &str) -> Option<StoredHandle> {
        let key = id.to_ascii_lowercase();
        let mut cache = super::lock_sdk(&self.handles, "xboxlive.mpsd.handles");
        let val = cache.map.remove(&key)?;
        cache.order.retain(|k| k != &key);
        Some(val)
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
        let removed = {
            let mut t = super::lock_sdk(&super::state().mpsd.track, "xboxlive.mpsd.track");
            let val = t.map.remove(id);
            if val.is_some() {
                t.order.retain(|k| k != id);
            }
            val
        };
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
        .record_view(id, &scid, &template, &name, &branch, &view);
    if changed {
        super::rta::push_shoulder_tap(&scid, &template, &name, &branch, change_number);
    }
}

// ---- JSON helpers ----

pub(crate) fn session_id(scid: &str, template: &str, name: &str) -> String {
    let mut out = String::with_capacity(scid.len() + template.len() + name.len() + 2);
    out.push_str(scid);
    out.push('~');
    out.push_str(template);
    out.push('~');
    out.push_str(name);
    out.make_ascii_lowercase();
    out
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
    merge_json_depth(target, patch, 0);
}

fn merge_json_depth(target: &mut Json, patch: &Json, depth: usize) {
    if depth >= MAX_JSON_DEPTH {
        return;
    }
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
                merge_json_depth(existing, v, depth + 1);
            } else {
                let mut clean = Json::Obj(Vec::new());
                if matches!(v, Json::Obj(_)) {
                    merge_json_depth(&mut clean, v, depth + 1);
                    *existing = clean;
                } else {
                    *existing = v.clone();
                }
            }
        } else if matches!(v, Json::Obj(_)) {
            let mut clean = Json::Obj(Vec::new());
            merge_json_depth(&mut clean, v, depth + 1);
            target_entries.push((k.clone(), clean));
        } else {
            target_entries.push((k.clone(), v.clone()));
        }
    }
}

fn peer_device_token(peer: PeerId) -> String {
    let mut out = String::with_capacity(32);
    out.push_str(&crate::util::encoding::hex(&peer.0[..8]));
    out.push_str("0000000000000000");
    out
}

pub(crate) fn json_xuid(j: &Json) -> Option<u64> {
    j.as_str()
        .and_then(super::mpa::parse_user_id)
        .or_else(|| j.as_u64())
}

fn permission_from_visibility(constants: &Json) -> Permission {
    let v = constants
        .get("system")
        .get("visibility")
        .as_str()
        .unwrap_or("open");
    if v.eq_ignore_ascii_case("private") || v.eq_ignore_ascii_case("local") {
        Permission::Unlisted
    } else {
        Permission::Public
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

fn is_canonical_u64(raw: &str) -> Option<u64> {
    if raw.is_empty()
        || !raw.bytes().all(|b| b.is_ascii_digit())
        || (raw.len() > 1 && raw.as_bytes()[0] == b'0')
    {
        return None;
    }
    raw.parse::<u64>().ok()
}

fn lobby_has_any_xuid(lobby: &Lobby, xuids: &HashSet<u64>) -> bool {
    if xuids.is_empty() {
        return false;
    }
    lobby.members.iter().any(|m| {
        xuids.contains(&super::xuid_of(m.id))
            || jattr(&m.attrs, "m")
                .get("xuid")
                .as_str()
                .and_then(is_canonical_u64)
                .is_some_and(|x| xuids.contains(&x))
    })
}

fn lobby_has_xuid(lobby: &Lobby, xuid: u64) -> bool {
    lobby.members.iter().any(|m| {
        super::xuid_of(m.id) == xuid
            || jattr(&m.attrs, "m")
                .get("xuid")
                .as_str()
                .and_then(is_canonical_u64)
                == Some(xuid)
    })
}

fn meta_has_keyword(m: &Json, keyword: &str) -> bool {
    m.get("properties")
        .get("system")
        .get("keywords")
        .as_arr()
        .iter()
        .filter_map(Json::as_str)
        .any(|k| k.eq_ignore_ascii_case(keyword))
}

// ---- Session CRUD ----

fn put_session(scid: &str, template: &str, name: &str, req: &Request, body: &Json) -> HttpResponse {
    let Some(lan) = net::lan() else {
        return HttpResponse::empty(503);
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
                return HttpResponse::empty(412);
            }
        } else if let Some(ref lobby) = existing {
            let want = strip_etag_quotes(trimmed);
            let current = current_etag_for(&id, lobby);
            if want != current {
                return precondition_failed(&id, lobby);
            }
        } else {
            return HttpResponse::empty(412);
        }
    }

    if let Some(x) = json_xuid(
        body.get("members")
            .get("me")
            .get("constants")
            .get("system")
            .get("xuid"),
    ) && x != 0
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
            return HttpResponse::empty(204);
        }

        // Join the LAN lobby if we are not yet a member.
        if lan.lobby(&id).is_none() {
            super::clear_join(&id);
            match lan.join(&lobby) {
                Ok(()) => match super::wait_join(&id, JOIN_WAIT) {
                    JoinResult::Ok => {}
                    JoinResult::Full => return HttpResponse::empty(403),
                    JoinResult::NotAllowed => return HttpResponse::empty(403),
                    JoinResult::NotFound | JoinResult::WrongSecret | JoinResult::TimedOut => {
                        let _ = lan.leave(&id);
                        return HttpResponse::empty(404);
                    }
                },
                Err(LobbyError::AlreadyIn) => {}
                Err(_) => return HttpResponse::empty(404),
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

        if let Err(e) = lan.update(&id, lobby_update.as_ref(), &[my_member_attr], &[]) {
            log!("xboxlive mpsd: lan.update failed for {id}: {e:?}");
            return HttpResponse::empty(500);
        }
        let updated = lan.lobby(&id).unwrap_or(lobby);
        return respond_session(200, &id, &updated);
    }

    // Session does not exist yet: create a new LAN lobby.
    if leaving {
        return HttpResponse::empty(204);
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
                None => HttpResponse::empty(409),
            }
        }
    }
}

fn current_etag_for(id: &str, lobby: &Lobby) -> String {
    let m = meta(lobby);
    let branch = text(&m, "branch");
    let (_, etag) = super::state().mpsd.peek_view(id, &branch);
    etag
}

fn precondition_failed(id: &str, lobby: &Lobby) -> HttpResponse {
    let m = meta(lobby);
    let branch = text(&m, "branch");
    let (change_number, etag) = super::state().mpsd.peek_view(id, &branch);
    HttpResponse::json(412, render_session_body(lobby, change_number).to_string())
        .with_header("ETag", format!("\"{etag}\""))
}

fn respond_session(status: u16, id: &str, lobby: &Lobby) -> HttpResponse {
    let m = meta(lobby);
    let (scid, template, name, branch) = (
        text(&m, "scid"),
        text(&m, "template"),
        text(&m, "name"),
        text(&m, "branch"),
    );
    let mut view = render_session_body(lobby, 0);
    let (change_number, etag, _) = super::state()
        .mpsd
        .record_view(id, &scid, &template, &name, &branch, &view);
    set_field(&mut view, "changeNumber", Json::u64(change_number));
    HttpResponse::json(status, view.to_string()).with_header("ETag", format!("\"{etag}\""))
}

fn get_session(scid: &str, template: &str, name: &str) -> HttpResponse {
    let id = session_id(scid, template, name);
    let Some(lobby) = find_lobby(&id) else {
        // MPSD returns 204 No Content when a requested session does not exist.
        return HttpResponse::empty(204);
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

    let xuids_set: Option<HashSet<u64>> = xuids_filter.map(|xs| xs.iter().copied().collect());
    let results: Vec<Json> = search_scid(Some(scid))
        .iter()
        .filter(|l| {
            let m = (template.is_some() || keyword_q.is_some()).then(|| meta(l));
            if let Some(t) = template
                && !m
                    .as_ref()
                    .is_some_and(|m| text(m, "template").eq_ignore_ascii_case(t))
            {
                return false;
            }
            if let Some(x) = xuid_q
                && !lobby_has_xuid(l, x)
            {
                return false;
            }
            if let Some(ref xs) = xuids_set
                && !lobby_has_any_xuid(l, xs)
            {
                return false;
            }
            if let Some(ref kw) = keyword_q
                && !m.as_ref().is_some_and(|m| meta_has_keyword(m, kw))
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
pub fn handle(req: &Request, body: &Json) -> HttpResponse {
    let (path, q) = req.path.split_once('?').unwrap_or((&req.path, ""));
    let mut buf = [""; 8];
    let Some(segs) = super::split_route(path, &mut buf) else {
        return HttpResponse::empty(404);
    };
    let get = req.method.eq_ignore_ascii_case("GET");
    let put = req.method.eq_ignore_ascii_case("PUT");
    let post = req.method.eq_ignore_ascii_case("POST");
    let delete = req.method.eq_ignore_ascii_case("DELETE");

    match segs {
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
        ] if delete => leave_session(scid, template, name).into(),
        // GET /serviceconfigs/{scid}/sessions
        ["serviceconfigs", scid, "sessions"] if get => query_sessions(scid, None, q, None).into(),
        // GET /serviceconfigs/{scid}/sessiontemplates/{template}/sessions
        [
            "serviceconfigs",
            scid,
            "sessiontemplates",
            template,
            "sessions",
        ] if get => query_sessions(scid, Some(template), q, None).into(),
        // POST /serviceconfigs/{scid}/batch
        ["serviceconfigs", scid, "batch"] if post => {
            let xs: Vec<u64> = body
                .get("xuids")
                .as_arr()
                .iter()
                .filter_map(json_xuid)
                .collect();
            query_sessions(scid, None, q, Some(&xs)).into()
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
                .filter_map(json_xuid)
                .collect();
            query_sessions(scid, Some(template), q, Some(&xs)).into()
        }
        // POST /handles
        ["handles"] if post => post_handle(body).into(),
        // POST /handles/query
        ["handles", "query"] if post => query_handles(q, body).into(),
        // GET/PUT /handles/{handleId}/session
        ["handles", handle_id, "session"] if get => {
            let Some((scid, template, name)) = resolve_handle(handle_id) else {
                return HttpResponse::empty(404);
            };
            get_session(&scid, &template, &name)
        }
        ["handles", handle_id, "session"] if put => {
            let Some((scid, template, name)) = resolve_handle(handle_id) else {
                return HttpResponse::empty(404);
            };
            put_session(&scid, &template, &name, req, body)
        }
        // DELETE /handles/{handleId}
        ["handles", handle_id] if delete => {
            if let Some(h) = super::state().mpsd.remove_handle(handle_id) {
                let lid = session_id(&h.scid, &h.template, &h.name);
                detach_handle_from_lobby(&lid, handle_id);
            }
            HttpResponse::empty(200)
        }
        _ => HttpResponse::empty(404),
    }
}

#[cfg(test)]
mod token_tests {
    use super::peer_device_token;
    use peerparty_core::PeerId;

    #[test]
    fn peer_device_token_matches_lowercase_format_and_edges() {
        let id = PeerId([
            0x00, 0x0f, 0x10, 0xab, 0xcd, 0xef, 0x79, 0xff, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66,
            0x77, 0x88,
        ]);
        let expected = format!("{}0000000000000000", peerparty_core::hex(&id.0[..8]));
        assert_eq!(peer_device_token(id), expected);
        assert_eq!(peer_device_token(id), "000f10abcdef79ff0000000000000000");

        let zeros = PeerId([0x00; 16]);
        assert_eq!(peer_device_token(zeros), "00000000000000000000000000000000");

        let max = PeerId([0xff; 16]);
        assert_eq!(peer_device_token(max), "ffffffffffffffff0000000000000000");
    }

    #[test]
    fn peer_device_token_all_bytes_exact_len_and_capacity() {
        let zeros = peer_device_token(PeerId([0x00; 16]));
        assert_eq!(zeros.len(), 32);
        assert_eq!(zeros.capacity(), 32);
        assert_eq!(zeros, "00000000000000000000000000000000");

        for chunk in 0u8..32 {
            let base = chunk * 8;
            let mut raw = [0u8; 16];
            for (i, slot) in raw[..8].iter_mut().enumerate() {
                *slot = base + i as u8;
            }
            let id = PeerId(raw);
            let actual = peer_device_token(id);
            let expected = format!("{}0000000000000000", peerparty_core::hex(&id.0[..8]));
            assert_eq!(actual.len(), 32);
            assert_eq!(actual.capacity(), 32);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn peek_view_does_not_mutate_tracked_state() {
        let st = super::MpsdState::new();
        assert_eq!(st.peek_view("s1", "b1"), (1, "b1:1".into()));
        assert!(st.tracked_ids().is_empty());
        let v1 = crate::util::json::Json::Num(1.0);
        let (cn, etag, _) = st.record_view("s1", "scid", "tmpl", "name", "b1", &v1);
        assert_eq!((cn, etag), (1, "b1:1".into()));
        assert_eq!(st.peek_view("s1", "other"), (1, "b1:1".into()));
        let v2 = crate::util::json::Json::Num(2.0);
        let (cn2, etag2, changed) = st.record_view("s1", "scid", "tmpl", "name", "b1", &v2);
        assert!(changed);
        assert_eq!((cn2, etag2), (2, "b1:2".into()));
        assert_eq!(st.peek_view("s1", "other"), (2, "b1:2".into()));
    }

    #[test]
    fn put_handle_evicts_oldest_fifo_not_clear_all() {
        let st = super::MpsdState::new();
        for i in 0..super::MAX_HANDLES {
            st.put_handle(super::StoredHandle {
                id: format!("h-{i}"),
                scid: "scid".into(),
                template: "t".into(),
                name: "n".into(),
            });
        }
        // Refresh h-0 so h-1 becomes the oldest.
        st.put_handle(super::StoredHandle {
            id: "h-0".into(),
            scid: "scid".into(),
            template: "t".into(),
            name: "n".into(),
        });
        st.put_handle(super::StoredHandle {
            id: format!("h-{}", super::MAX_HANDLES),
            scid: "scid".into(),
            template: "t".into(),
            name: "n".into(),
        });
        assert!(st.get_handle("h-0").is_some());
        assert!(st.get_handle("h-1").is_none());
        assert!(st.get_handle("h-2").is_some());
        assert!(
            st.get_handle(&format!("h-{}", super::MAX_HANDLES))
                .is_some()
        );
    }

    #[test]
    fn session_id_and_permission_ascii_case_folding_parity() {
        for (a, b, c) in [
            ("AB-12", "MainTemplate", "Room_XYZ"),
            ("", "", ""),
            ("Café", "ÜBER", "Ωmega"),
        ] {
            let expected = format!(
                "{}~{}~{}",
                a.to_ascii_lowercase(),
                b.to_ascii_lowercase(),
                c.to_ascii_lowercase()
            );
            assert_eq!(super::session_id(a, b, c), expected);
        }

        for (raw, expected) in [
            ("private", super::Permission::Unlisted),
            ("Private", super::Permission::Unlisted),
            ("LOCAL", super::Permission::Unlisted),
            ("open", super::Permission::Public),
            ("", super::Permission::Public),
            ("p", super::Permission::Public),
            ("privaté", super::Permission::Public),
        ] {
            let j = super::Json::parse(&format!(r#"{{"system":{{"visibility":"{raw}"}}}}"#))
                .unwrap_or(super::Json::Null);
            assert_eq!(super::permission_from_visibility(&j), expected, "{raw}");
        }
        assert_eq!(
            super::permission_from_visibility(&super::Json::Null),
            super::Permission::Public
        );
    }

    #[test]
    fn canonical_u64_rejects_leading_zeros_and_non_digits() {
        for (s, v) in [("0", 0), ("2533274790395904", 2533274790395904)] {
            assert_eq!(super::is_canonical_u64(s), Some(v));
        }
        for bad in ["", "00", "0123", "+42", " 42", "42a"] {
            assert_eq!(super::is_canonical_u64(bad), None, "{bad:?}");
        }
    }
}
