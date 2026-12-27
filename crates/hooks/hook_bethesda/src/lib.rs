//! Bethesda.net local LAN stand-in.
//!
//! Answers Bethesda.net HTTPS/HTTP REST endpoints (`*.bethesda.net`) for local
//! authentication, accounts, legal documents, presence, friends (backed by PeerParty
//! LAN peers), auxiliary non-commerce endpoints, and RFC 6455 notification WebSockets.
//! Commerce, entitlement, fulfillment, and wallet endpoints return `503` so ownership
//! and DLC checks remain with the store (`LEGAL.md`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

peerparty_hook_rt::baas_hook_prelude!(log, sys, util);

pub(crate) mod auth;
#[path = "config.rs"]
pub mod sdk_config;
pub(crate) mod social;
pub mod ws;

#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, Ordering};

use crate::https::{HttpResponse, Request};
use crate::util::json::Json;

const MAX_HTTP_BODY: usize = 4 * 1024 * 1024;

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the Bethesda.net stand-in is eligible to activate early.
pub fn wanted() -> bool {
    crate::net::enabled()
        && !crate::net::skip("bethesda")
        && !crate::config::modes::official("bethesda")
}

/// Redirects Bethesda.net hosts to PeerParty's local loopback HTTPS/WSS server.
pub fn redirect(host: &str) -> Option<String> {
    if !wanted() || !sdk_config::is_host(host) {
        return None;
    }
    let ip = crate::https::server()?;
    if !ACTIVE.swap(true, Ordering::AcqRel) {
        crate::log!("bethesda stand-in active on {ip} (host {host})");
    }
    Some(ip.to_string())
}

fn parse_body(req: &Request) -> Result<Json, (u16, Json)> {
    if req.body.is_empty() {
        return Ok(Json::obj(vec![]));
    }
    if req.body.len() > MAX_HTTP_BODY {
        return Err((
            413,
            Json::obj(vec![("error", Json::str("payload_too_large"))]),
        ));
    }
    std::str::from_utf8(&req.body)
        .ok()
        .and_then(Json::parse)
        .ok_or_else(|| (400, Json::obj(vec![("error", Json::str("invalid_json"))])))
}

fn handle_auxiliary(clean_path: &str) -> Option<(u16, Json)> {
    match clean_path {
        "/gsp/v1/profiles" => {
            let (_, account_id, user_guid, display_name) = sdk_config::local_identity();
            Some((
                200,
                Json::obj(vec![
                    ("account_id", Json::str(&account_id)),
                    ("buid", Json::str(&user_guid)),
                    ("display_name", Json::str(&display_name)),
                    ("profiles", Json::Arr(Vec::new())),
                ]),
            ))
        }
        "/gsp/v1/profiles/data_attachments/types" => {
            Some((200, Json::obj(vec![("types", Json::Arr(Vec::new()))])))
        }
        "/gsp/v1/leaderboards" => Some((
            200,
            Json::obj(vec![("leaderboards", Json::Arr(Vec::new()))]),
        )),
        "/gsp/v1/clans/types" => Some((200, Json::obj(vec![("types", Json::Arr(Vec::new()))]))),
        "/nat-traversal/v1/credential" => Some((
            200,
            Json::obj(vec![
                ("username", Json::str("")),
                ("credential", Json::str("")),
                ("ttl", Json::U64(3600)),
                ("uris", Json::Arr(Vec::new())),
            ]),
        )),
        "/cms/v2/message" => Some((200, Json::obj(vec![("messages", Json::Arr(Vec::new()))]))),
        "/starcore/status" => Some((200, Json::obj(vec![("status", Json::str("ok"))]))),
        "/log/v3/collect_logdata" => Some((200, Json::obj(vec![("accepted", Json::Bool(true))]))),
        _ if clean_path.starts_with("/titlestorage/v1/products/") => {
            if clean_path.ends_with("/platforms") {
                Some((200, Json::obj(vec![("platforms", Json::Arr(Vec::new()))])))
            } else if clean_path.contains("/slots") {
                Some((200, Json::obj(vec![("slots", Json::Arr(Vec::new()))])))
            } else {
                Some((200, Json::obj(vec![])))
            }
        }
        _ => None,
    }
}

fn dispatch(method: &str, path: &str, req: &Request, body: &Json) -> (u16, Json) {
    let (normalized, has_nul) = auth::normalize_path(path);
    let clean = auth::strip_beam_prefix(&normalized);
    if has_nul || auth::is_refused_clean_path(clean) {
        return auth::commerce_unavailable();
    }

    if let Some(resp) = auth::handle_login(clean, req) {
        return resp;
    }
    if let Some(resp) = auth::handle_accounts(clean, req) {
        return resp;
    }
    if let Some(resp) = auth::handle_game_account(clean, req) {
        return resp;
    }
    if let Some(resp) = auth::handle_legal_documents(clean) {
        return resp;
    }
    if let Some(resp) = social::handle_presence(method, clean, body) {
        return resp;
    }
    if let Some(resp) = social::handle_friends(clean, body) {
        return resp;
    }
    if let Some(resp) = handle_auxiliary(clean) {
        return resp;
    }

    crate::log!("bethesda: unmatched route {method} {clean}");
    (200, Json::obj(vec![]))
}

/// Top-level HTTPS/HTTP request handler for Bethesda.net endpoints.
pub fn handle(req: &Request) -> HttpResponse {
    let method = req.method.to_ascii_uppercase();
    let host = req.header("host").unwrap_or("api.bethesda.net");
    let has_tok = sdk_config::read_access_token(req).is_some();
    let has_key = sdk_config::read_client_api_key(req).is_some();
    let body = match parse_body(req) {
        Ok(b) => b,
        Err((status, resp)) => {
            let log_path = req.path.split(['?', '#']).next().unwrap_or(&req.path);
            crate::log!(
                "bethesda: {method} {log_path} (host={host}, tok={has_tok}, key={has_key}, body={}B) -> {status}",
                req.body.len()
            );
            return HttpResponse::json(status, resp.to_string());
        }
    };
    let (status, resp) = dispatch(&method, &req.path, req, &body);
    let log_path = req.path.split(['?', '#']).next().unwrap_or(&req.path);
    crate::log!(
        "bethesda: {method} {log_path} (host={host}, tok={has_tok}, key={has_key}, body={}B) -> {status}",
        req.body.len()
    );
    HttpResponse::json(status, resp.to_string())
}

peerparty_hook_rt::baas_conformance_test!(crate::handle);
