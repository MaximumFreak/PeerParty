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
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};

use crate::https::server::{HttpResponse, Request};
use crate::net;
use crate::util::json::Json;

mod crud;
mod handles;
mod render;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod token_tests;
mod types;

use crud::{get_session, leave_session, put_session, query_sessions};
#[cfg(test)]
use handles::upsert_handle_in_list;
use handles::{detach_handle_from_lobby, post_handle, query_handles, resolve_handle};
pub(crate) use render::render_session_body;
pub use types::NS;
#[cfg(test)]
use types::peer_device_token;
use types::{StoredHandle, meta, text};
pub(crate) use types::{json_xuid, session_id};

const MAX_HANDLES: usize = 512;
const MAX_TRACKED_SESSIONS: usize = 512;

#[derive(Clone, Debug)]
struct TrackedSession {
    scid: String,
    template: String,
    name: String,
    branch: String,
    change_number: u64,
    last_view: Json,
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
        view: Cow<'_, Json>,
    ) -> (u64, String, bool) {
        let mut t = super::lock_sdk(&self.track, "xboxlive.mpsd.track");
        match t.map.get_mut(id) {
            Some(entry) => {
                let changed = entry.last_view != *view;
                if changed {
                    entry.change_number += 1;
                    entry.last_view = view.into_owned();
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
                        last_view: view.into_owned(),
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
    let (change_number, _, changed) =
        super::state()
            .mpsd
            .record_view(id, &scid, &template, &name, &branch, Cow::Owned(view));
    if changed {
        super::rta::push_shoulder_tap(&scid, &template, &name, &branch, change_number);
    }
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
