//! WB Games Hydra local LAN stand-in.
//!
//! Answers Hydra HTTPS/HTTP REST endpoints (`POST /access`, `/sessions/auth/*`,
//! `/accounts/*`, `/profiles/*`, `/objects/*`, `/friends/*`, `/matches/*`,
//! `/ssc/invoke/*`, `PUT /batch`) with transparent `application/x-ag-binary`
//! big-endian codec + `x-hydra-http-method` override support, Hydra Realtime
//! WebSocket connections (`wss://*/realtime`), and an embedded local UDP rollback
//! match server (`rollback.rs`). Commerce and store endpoints return `503`
//! (`LEGAL.md`).

pub(crate) mod auth;
pub(crate) mod codec;
pub mod config;
pub(crate) mod lobby;
pub(crate) mod rollback;
pub(crate) mod social;
pub mod ws;
mod ws_hub;

use std::sync::atomic::{AtomicBool, Ordering};

use crate::config::HookConfig;
use crate::https::{HttpResponse, Request};
use crate::util::json::Json;

/// PeerParty LAN lobby namespace for Hydra parties.
pub const PARTY_NS: &str = "hydra.party";
/// PeerParty LAN lobby namespace for Hydra matches.
pub const MATCH_NS: &str = "hydra.match";
/// PeerParty LAN P2P socket name for Hydra party invites.
pub const INVITE_SOCK: &str = "hydra:invite";

const MAX_HTTP_BODY: usize = 4 * 1024 * 1024;
const MAX_BATCH_REQUESTS: usize = 64;
const CONTENT_TYPE_HYDRA_BIN: &str = "application/x-ag-binary";

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Wildcard SANs covering WB Games Hydra hosts plus any configured custom hosts.
pub fn cert_names() -> Vec<&'static str> {
    let mut names = vec![
        "wbgames.com",
        "*.wbgames.com",
        "wbagora.com",
        "*.wbagora.com",
    ];
    for host in config::custom_hosts() {
        if !names.contains(&host.as_str()) {
            names.push(host.as_str());
        }
    }
    names
}

/// Whether the Hydra stand-in should activate early for this game.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("hydra")
        || crate::config::modes::official("hydra")
    {
        return false;
    }
    match HookConfig::global().sdk.hydra {
        Some(false) => false,
        Some(true) => true,
        None => !config::custom_hosts().is_empty() || config::sdk_detected(),
    }
}

fn ensure_lobby_callbacks() {
    ws_hub::register_lobby_callbacks(lobby::on_invite_packet, lobby::on_lan_lobby_updated);
}

/// Redirects WB Games Hydra hosts to PeerParty's local loopback HTTPS/WSS server.
pub fn redirect(host: &str) -> Option<String> {
    if !crate::net::enabled()
        || crate::net::skip("hydra")
        || crate::config::modes::official("hydra")
        || HookConfig::global().sdk.hydra == Some(false)
        || !config::is_host(host)
    {
        return None;
    }
    let ip = crate::https::server()?;
    ensure_lobby_callbacks();
    ws::ensure_pump_started();
    if !ACTIVE.swap(true, Ordering::AcqRel) {
        crate::log!("hydra stand-in active on {ip} (host {host})");
    }
    Some(ip.to_string())
}

use crate::util::baas::contains_ascii_ci;

fn wants_binary_response(req: &Request) -> bool {
    let ct_bin = req
        .header("content-type")
        .is_some_and(|v| contains_ascii_ci(v, CONTENT_TYPE_HYDRA_BIN));
    let accept_bin = req
        .header("accept")
        .is_some_and(|v| contains_ascii_ci(v, CONTENT_TYPE_HYDRA_BIN));
    ct_bin || accept_bin
}

fn decode_request_body(req: &Request) -> Json {
    if req.body.is_empty() || req.body.len() > MAX_HTTP_BODY {
        return Json::obj(vec![]);
    }
    let ct_bin = req
        .header("content-type")
        .is_some_and(|v| contains_ascii_ci(v, CONTENT_TYPE_HYDRA_BIN));
    if ct_bin {
        return codec::decode_value(&req.body).unwrap_or_else(|| Json::obj(vec![]));
    }
    if let Ok(text) = std::str::from_utf8(&req.body)
        && let Some(parsed) = Json::parse(text)
    {
        return parsed;
    }
    codec::decode_value(&req.body).unwrap_or_else(|| Json::obj(vec![]))
}

fn effective_method(req: &Request) -> String {
    req.header("x-hydra-http-method")
        .map(|v| v.trim().to_ascii_uppercase())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| req.method.to_ascii_uppercase())
}

fn dispatch(method: &str, path: &str, host: &str, body: &Json, allow_batch: bool) -> (u16, Json) {
    if auth::is_refused_path(path) {
        return auth::commerce_unavailable();
    }
    let clean = path.split('?').next().unwrap_or(path);

    if allow_batch && clean == "/batch" {
        let reqs = body.get("requests").as_arr();
        let mut responses = Vec::with_capacity(reqs.len().min(MAX_BATCH_REQUESTS));
        for sub in reqs.iter().take(MAX_BATCH_REQUESTS) {
            let sub_url = sub
                .get_str("url")
                .or_else(|| sub.get_str("path"))
                .unwrap_or("/");
            let sub_verb = sub
                .get_str("verb")
                .or_else(|| sub.get_str("method"))
                .unwrap_or("GET")
                .to_ascii_uppercase();
            let sub_body = sub.get("body");
            let (status, resp_body) = dispatch(&sub_verb, sub_url, host, sub_body, false);
            responses.push(Json::obj(vec![
                ("status_code", Json::U64(u64::from(status))),
                ("body", resp_body),
            ]));
        }
        return (200, Json::obj(vec![("responses", Json::Arr(responses))]));
    }

    if clean == "/access" {
        return auth::handle_access(method, host);
    }
    if clean.starts_with("/sessions/") {
        return auth::handle_session_auth(host);
    }
    if clean.starts_with("/accounts/me/relationships") || clean.starts_with("/friends") {
        return social::handle_social(method, path, body);
    }
    if clean.starts_with("/accounts") {
        return auth::handle_accounts(path, body);
    }
    if clean.starts_with("/profiles") {
        return auth::handle_profiles(method, path, body);
    }
    if clean.starts_with("/objects/") {
        return auth::handle_objects(method, path, body);
    }
    if clean.starts_with("/configuration") || clean.starts_with("/file_storage") {
        return auth::handle_config_or_files(path, host);
    }
    if let Some(verb) = clean.strip_prefix("/ssc/invoke/") {
        return lobby::handle_ssc(verb, body);
    }
    if clean.starts_with("/matches") {
        return lobby::handle_matches(method, path, body);
    }

    crate::log!("hydra: unmatched route {method} {clean} (host={host})");
    // Intentional offline stand-in fallback: return 200 {} so unimplemented
    // Hydra telemetry/profile sub-endpoints do not abort game boot or lobbies.
    (200, Json::obj(vec![]))
}

/// Top-level HTTPS/HTTP request handler for WB Games Hydra endpoints.
pub fn handle(req: &Request) -> HttpResponse {
    ensure_lobby_callbacks();
    ws::ensure_pump_started();
    let method = effective_method(req);
    let host = req.header("host").unwrap_or("wb-hydra.wbgames.com");
    let ct = req.header("content-type").unwrap_or("-");
    let body = decode_request_body(req);
    let (status, resp) = dispatch(&method, &req.path, host, &body, true);
    crate::log!(
        "hydra: {method} {} (host={host}, ct={ct}, body={}B) -> {status}",
        req.path,
        req.body.len()
    );

    if wants_binary_response(req) {
        let encoded = codec::encode_value(&resp);
        return HttpResponse::binary(status, CONTENT_TYPE_HYDRA_BIN, encoded);
    }
    HttpResponse::json(status, resp.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respects_method_override_and_refuses_commerce() {
        let req = Request {
            method: "PUT".into(),
            path: "/profiles/me/inventory".into(),
            headers: vec![
                ("Host".into(), "wb-hydra.wbgames.com".into()),
                ("x-hydra-http-method".into(), "GET".into()),
            ],
            body: Vec::new(),
        };
        assert_eq!(effective_method(&req), "GET");
        let resp = handle(&req);
        assert_eq!(resp.status, 200);
        assert!(Json::parse(resp.body_str()).is_some());

        let shop = Request {
            method: "GET".into(),
            path: "/commerce/products".into(),
            headers: vec![("Host".into(), "wb-hydra.wbgames.com".into())],
            body: Vec::new(),
        };
        assert_eq!(handle(&shop).status, 503);
    }

    #[test]
    fn executes_batch_subrequests_and_blocks_nested_batch() {
        let batch_body = Json::obj(vec![(
            "requests",
            Json::Arr(vec![
                Json::obj(vec![
                    ("verb", Json::str("GET")),
                    ("url", Json::str("/accounts/me")),
                ]),
                Json::obj(vec![
                    ("verb", Json::str("GET")),
                    ("url", Json::str("/commerce/products")),
                ]),
                Json::obj(vec![
                    ("verb", Json::str("PUT")),
                    ("url", Json::str("/batch")),
                ]),
            ]),
        )]);
        let (status, resp) = dispatch("PUT", "/batch", "wb-hydra.wbgames.com", &batch_body, true);
        assert_eq!(status, 200);
        let items = resp.get("responses").as_arr();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].get_u64("status_code"), Some(200));
        assert_eq!(items[1].get_u64("status_code"), Some(503));
        assert_eq!(items[2].get_u64("status_code"), Some(200));
    }

    #[test]
    fn binary_content_type_encodes_response_via_hydra_codec() {
        let req_payload = codec::encode_value(&Json::obj(vec![("auth", Json::obj(vec![]))]));
        let req = Request {
            method: "POST".into(),
            path: "/access".into(),
            headers: vec![
                ("Host".into(), "wb-hydra.wbgames.com".into()),
                ("Content-Type".into(), CONTENT_TYPE_HYDRA_BIN.into()),
                ("Accept".into(), CONTENT_TYPE_HYDRA_BIN.into()),
            ],
            body: req_payload,
        };
        let resp = handle(&req);
        assert_eq!(resp.status, 200);
        assert_eq!(resp.content_type, CONTENT_TYPE_HYDRA_BIN);
        assert!(!resp.body.is_empty());
    }

    #[test]
    fn adversarial_http_bodies_and_batch_items_do_not_panic() {
        let cases: &[(&str, &str, Vec<u8>)] = &[
            ("application/json", "/access", Vec::new()),
            ("application/json", "/access", b"{truncated".to_vec()),
            (
                "application/json",
                "/accounts/me",
                vec![0xFF, 0xFE, 0x00, 0x80],
            ),
            (
                CONTENT_TYPE_HYDRA_BIN,
                "/access",
                vec![0x52, 0xFF, 0xFF, 0xFF, 0xFF],
            ),
            (
                CONTENT_TYPE_HYDRA_BIN,
                "/profiles/me",
                vec![0x30, 0x10, b'x'],
            ),
            (
                "application/octet-stream",
                "/matches?a=%ZZ",
                vec![0x63, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
            ),
            (
                "application/json",
                "/batch",
                b"{\"requests\":[123,null,\"bad\",{}]}".to_vec(),
            ),
            (
                "application/json",
                "/ssc/invoke/nonexistent",
                vec![0u8; MAX_HTTP_BODY + 1],
            ),
        ];
        for (ct, path, body) in cases {
            let req = Request {
                method: "POST".into(),
                path: (*path).into(),
                headers: vec![
                    ("Host".into(), "wb-hydra.wbgames.com".into()),
                    ("Content-Type".into(), (*ct).into()),
                ],
                body: body.clone(),
            };
            let resp = handle(&req);
            assert!(
                (200..600).contains(&resp.status),
                "unexpected status {} for {ct} {path}",
                resp.status
            );
        }
    }

    #[test]
    fn handle_registers_lobby_callbacks_without_redirect() {
        let req = Request {
            method: "GET".into(),
            path: "/accounts/me".into(),
            headers: vec![("Host".into(), "wb-hydra.wbgames.com".into())],
            body: Vec::new(),
        };
        let resp = handle(&req);
        assert_eq!(resp.status, 200);
        assert!(ws_hub::lobby_callbacks_registered());
    }

    #[test]
    fn contains_ascii_ci_handles_case_short_empty_and_utf8() {
        let needle = CONTENT_TYPE_HYDRA_BIN;
        assert!(contains_ascii_ci(CONTENT_TYPE_HYDRA_BIN, needle));
        assert!(contains_ascii_ci(
            "APPLICATION/X-AG-BINARY; charset=utf-8",
            needle
        ));
        assert!(contains_ascii_ci("café application/x-Ag-BiNaRy", needle));
        assert!(contains_ascii_ci("", ""));
        assert!(contains_ascii_ci("abc", ""));
        assert!(!contains_ascii_ci("", needle));
        assert!(!contains_ascii_ci("application/x-ag-binar", needle));
        assert!(!contains_ascii_ci("application/x-ag-bïnary", needle));
        assert!(!contains_ascii_ci("application/json", needle));
    }
}
