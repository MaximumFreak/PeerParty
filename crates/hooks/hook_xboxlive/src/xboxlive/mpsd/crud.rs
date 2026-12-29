//! MPSD LAN queries, session CRUD (`PUT`/`GET`/`DELETE`), and session search.

use std::collections::HashSet;

use peerparty_core::{Filter, JoinResult, Lobby, LobbyError, Member, Op, Query, set_attr};

use crate::https::server::{HttpResponse, Request};
use crate::log;
use crate::net;
use crate::util::json::Json;
use crate::util::time::now_iso;

use super::render::{
    apply_member_patch, default_constants, default_member_json, default_properties,
    render_session_body, render_summary,
};
use super::types::{
    JOIN_WAIT, NS, SEARCH_WAIT, attr_json, jattr, json_xuid, max_members_from_constants,
    merge_json, meta, permission_from_visibility, session_id, set_field, strip_etag_quotes, text,
};

// ---- LAN queries ----

fn find_lobby(id: &str) -> Option<Lobby> {
    if let Some(l) = net::lan()?.lobby(id).filter(|l| l.namespace == NS) {
        return Some(l);
    }
    let mut q = Query::new(NS);
    q.lobby_id = Some(id.to_string());
    super::super::search(q, SEARCH_WAIT)
        .into_iter()
        .find(|l| l.namespace == NS)
}

pub(super) fn search_scid(scid: Option<&str>) -> Vec<Lobby> {
    let mut q = Query::new(NS);
    q.max_results = 200;
    if let Some(s) = scid.filter(|s| !s.is_empty()) {
        q.filters.push(Filter::Bucket {
            op: Op::Eq,
            value: s.to_ascii_lowercase(),
        });
    }
    let lan = net::lan();
    super::super::search(q, SEARCH_WAIT)
        .into_iter()
        .filter(|l| l.namespace == NS)
        .map(|l| lan.and_then(|lan| lan.lobby(&l.id)).unwrap_or(l))
        .collect()
}

pub(super) fn is_canonical_u64(raw: &str) -> Option<u64> {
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
        xuids.contains(&super::super::xuid_of(m.id))
            || jattr(&m.attrs, "m")
                .get("xuid")
                .as_str()
                .and_then(is_canonical_u64)
                .is_some_and(|x| xuids.contains(&x))
    })
}

fn lobby_has_xuid(lobby: &Lobby, xuid: u64) -> bool {
    lobby.members.iter().any(|m| {
        super::super::xuid_of(m.id) == xuid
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

pub(super) fn put_session(
    scid: &str,
    template: &str,
    name: &str,
    req: &Request,
    body: &Json,
) -> HttpResponse {
    let Some(lan) = net::lan() else {
        return HttpResponse::empty(503);
    };
    super::super::start_pump();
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
        super::super::learn(x);
    }
    let my_xuid = super::super::xuid_of(lan.me());
    let my_name = lan.name().to_string();
    let title_id = super::super::title().map(|t| t.id).unwrap_or(0);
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
            super::super::state().mpsd.forget(&id);
            log!("xboxlive mpsd: left session {id} via PUT members.me=null");
            return HttpResponse::empty(204);
        }

        // Join the LAN lobby if we are not yet a member.
        if lan.lobby(&id).is_none() {
            super::super::clear_join(&id);
            match lan.join(&lobby) {
                Ok(()) => match super::super::wait_join(&id, JOIN_WAIT) {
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
    let (_, etag) = super::super::state().mpsd.peek_view(id, &branch);
    etag
}

fn precondition_failed(id: &str, lobby: &Lobby) -> HttpResponse {
    let m = meta(lobby);
    let branch = text(&m, "branch");
    let (change_number, etag) = super::super::state().mpsd.peek_view(id, &branch);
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
    let (change_number, etag, _) = super::super::state()
        .mpsd
        .record_view(id, &scid, &template, &name, &branch, &view);
    set_field(&mut view, "changeNumber", Json::u64(change_number));
    HttpResponse::json(status, view.to_string()).with_header("ETag", format!("\"{etag}\""))
}

pub(super) fn get_session(scid: &str, template: &str, name: &str) -> HttpResponse {
    let id = session_id(scid, template, name);
    let Some(lobby) = find_lobby(&id) else {
        // MPSD returns 204 No Content when a requested session does not exist.
        return HttpResponse::empty(204);
    };
    respond_session(200, &id, &lobby)
}

pub(super) fn leave_session(scid: &str, template: &str, name: &str) -> (u16, String) {
    let Some(lan) = net::lan() else {
        return (503, String::new());
    };
    let id = session_id(scid, template, name);
    let _ = lan.leave(&id);
    super::super::state().mpsd.forget(&id);
    log!("xboxlive mpsd: left session {id}");
    (204, String::new())
}

// ---- Session queries ----

pub(super) fn query_sessions(
    scid: &str,
    template: Option<&str>,
    q: &str,
    xuids_filter: Option<&[u64]>,
) -> (u16, String) {
    let xuid_q =
        super::super::api::query(q, "xuid").and_then(|s| super::super::mpa::parse_user_id(&s));
    let keyword_q = super::super::api::query(q, "keyword");
    let skip: usize = super::super::api::query(q, "skip")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let take: usize = super::super::api::query(q, "take")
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
