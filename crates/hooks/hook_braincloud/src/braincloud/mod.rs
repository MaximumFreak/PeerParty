//! brainCloud local LAN stand-in.
//!
//! Answers brainCloud `/dispatcherv2` batched JSON requests and RTT WebSocket connections
//! across `api.braincloudservers.com`, `sharedprod.braincloudservers.com`,
//! `*.braincloudservers.com`, and configured custom hosts on PeerParty's local HTTPS/WSS
//! server. Authentication, player state, friends, presence, lobbies/matchmaking, chat,
//! groups, entities, global entities, leaderboards, and statistics run over PeerParty's
//! LAN engine and local disk; commerce, IAP, virtual currency, store, catalog, redemption,
//! promotion, S2S, and entitlement-grant services and paths are refused (`LEGAL.md`).

pub mod auth;
pub mod config;
mod errors;
pub(crate) mod hub;
pub mod lobbies;
pub mod social;
pub(crate) mod storage;
pub mod ws;

use crate::config::HookConfig;
use crate::https::Request;
use crate::util::json::Json;

/// PeerParty LAN lobby namespace for brainCloud lobbies.
pub const LOBBY_NS: &str = "braincloud.lobby";

/// PeerParty LAN P2P socket names for brainCloud lobby signals and chat messages.
pub const SIGNAL_SOCK: &str = "braincloud:signal";
pub const CHAT_SOCK: &str = "braincloud:chat";

/// Maximum accepted JSON HTTP request body size (2 MiB).
const MAX_HTTP_BODY: usize = 2 * 1024 * 1024;
/// Maximum number of messages processed in a single `/dispatcherv2` batch.
const MAX_BATCH_MESSAGES: usize = 64;

/// Wildcard SANs covering brainCloud cloud (`braincloudservers.com`,
/// `*.braincloudservers.com`) plus any custom hosts configured via
/// `PEERPARTY_BRAINCLOUD_HOSTS` or `config.json`.
pub fn cert_names() -> Vec<&'static str> {
    let mut names = vec!["braincloudservers.com", "*.braincloudservers.com"];
    for host in config::custom_hosts() {
        if !names.contains(&host.as_str()) {
            names.push(host.as_str());
        }
    }
    names
}

/// Whether the brainCloud stand-in should activate early for this game.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("braincloud")
        || crate::config::modes::official("braincloud")
    {
        return false;
    }
    match HookConfig::global().sdk.braincloud {
        Some(false) => false,
        Some(true) => true,
        None => !config::custom_hosts().is_empty() || config::sdk_detected(),
    }
}

/// Redirects brainCloud hosts to PeerParty's local loopback HTTPS/WSS server.
pub fn redirect(host: &str) -> Option<String> {
    if !crate::net::enabled()
        || crate::net::skip("braincloud")
        || crate::config::modes::official("braincloud")
        || HookConfig::global().sdk.braincloud == Some(false)
        || !config::is_host(host)
    {
        return None;
    }
    let ip = crate::https::server()?;
    ws::ensure_pump();
    Some(ip.to_string())
}

/// Dispatches a single brainCloud message `{ service, operation, data }`.
pub fn dispatch_message(
    service: &str,
    operation: &str,
    data: &Json,
    session_id: &str,
    game_id: &str,
    host: &str,
) -> (bool, Json) {
    if auth::is_refused_service_op(service, operation) {
        return (
            true,
            auth::err_response(
                403,
                auth::REASON_FORBIDDEN,
                "commerce, IAP, currency, catalog, redemption, and entitlement services are disabled in local LAN play",
            ),
        );
    }

    let svc = service.trim();
    let resp = match svc {
        "authenticationV2" | "playerState" | "identity" | "heartbeat" | "time"
        | "rttRegistration" => {
            auth::handle_message(svc, operation, data, session_id, game_id, host)
        }
        "lobby" => lobbies::handle_message(operation, data, game_id, host),
        "friend" | "presence" | "chat" | "group" => social::handle_message(svc, operation, data),
        "entity"
        | "globalEntity"
        | "leaderboard"
        | "socialLeaderboard"
        | "playerStatistics"
        | "globalStatistics"
        | "playerStatisticsEvent"
        | "file"
        | "globalFileV3"
        | "userItems"
        | "script" => storage::handle_message(svc, operation, data),
        "globalApp" => auth::ok_response(Json::obj(vec![])),
        "gamification" => {
            let op = operation.trim();
            let payload = if op.eq_ignore_ascii_case("READ_XP_LEVELS") {
                Json::obj(vec![("xp_levels", Json::Arr(Vec::new()))])
            } else if op.eq_ignore_ascii_case("READ_ACHIEVEMENTS") {
                Json::obj(vec![("achievements", Json::Arr(Vec::new()))])
            } else if op.eq_ignore_ascii_case("READ_MILESTONES") {
                Json::obj(vec![("milestones", Json::Arr(Vec::new()))])
            } else if op.eq_ignore_ascii_case("READ_QUESTS") {
                Json::obj(vec![("quests", Json::Arr(Vec::new()))])
            } else {
                Json::obj(vec![])
            };
            auth::ok_response(payload)
        }
        "event" => {
            let payload = if operation.trim().eq_ignore_ascii_case("GET_EVENTS") {
                Json::obj(vec![
                    ("incoming_events", Json::Arr(Vec::new())),
                    ("sent_events", Json::Arr(Vec::new())),
                ])
            } else {
                Json::obj(vec![])
            };
            auth::ok_response(payload)
        }
        _ => auth::err_response(
            404,
            auth::REASON_NOT_FOUND,
            "unsupported braincloud service",
        ),
    };
    (false, resp)
}

/// Handles a brainCloud HTTP request (`POST /dispatcherv2` or health check).
pub fn handle(req: &Request) -> (u16, String) {
    ws::ensure_pump();

    if auth::is_refused_http_path(&req.path) {
        let body = auth::err_response(
            403,
            auth::REASON_FORBIDDEN,
            "s2s, admin, commerce, and entitlement endpoints are disabled in local LAN play",
        )
        .to_string();
        return (403, body);
    }

    if req.body.len() > MAX_HTTP_BODY {
        let body =
            auth::err_response(413, auth::REASON_BAD_REQUEST, "request body too large").to_string();
        return (413, body);
    }

    let clean = req
        .path
        .split('?')
        .next()
        .unwrap_or(&req.path)
        .trim_end_matches('/');

    if clean.is_empty()
        || clean.eq_ignore_ascii_case("/health")
        || clean.eq_ignore_ascii_case("/ping")
    {
        let body = auth::ok_response(Json::obj(vec![("status", Json::str("ok"))])).to_string();
        return (200, body);
    }

    if !req.method.eq_ignore_ascii_case("POST") || !clean.eq_ignore_ascii_case("/dispatcherv2") {
        let body = auth::err_response(404, auth::REASON_NOT_FOUND, "braincloud endpoint not found")
            .to_string();
        return (404, body);
    }

    let Ok(body_str) = std::str::from_utf8(&req.body) else {
        let body = auth::err_response(400, auth::REASON_BAD_REQUEST, "request body must be utf-8")
            .to_string();
        return (400, body);
    };

    let Some(envelope) = Json::parse(body_str) else {
        let body = auth::err_response(400, auth::REASON_BAD_REQUEST, "malformed json envelope")
            .to_string();
        return (400, body);
    };

    let packet_id = envelope.get("packetId").as_i64().unwrap_or(0);
    let session_id = envelope.get_str("sessionId").unwrap_or("");
    let game_id = envelope.get_str("gameId").unwrap_or("");
    let host = req.header("host").unwrap_or("api.braincloudservers.com");

    let messages = envelope.get("messages").as_arr();
    let mut responses = Vec::with_capacity(messages.len().min(MAX_BATCH_MESSAGES));
    let mut all_refused = !messages.is_empty();

    for msg in messages.iter().take(MAX_BATCH_MESSAGES) {
        let service = msg.get_str("service").unwrap_or("");
        let operation = msg.get_str("operation").unwrap_or("");
        let data = msg.get("data");
        let (refused, resp) = dispatch_message(service, operation, data, session_id, game_id, host);
        let status = resp.get("status").as_i64().unwrap_or(0);
        if status != 200 {
            crate::log!(
                "braincloud: {service}.{operation} -> {status} ({})",
                resp.get_str("status_message").unwrap_or("")
            );
        } else {
            crate::log!("braincloud: {service}.{operation} -> 200");
        }
        if !refused {
            all_refused = false;
        }
        responses.push(resp);
    }

    let http_status = if all_refused { 403 } else { 200 };
    let out = Json::obj(vec![
        ("packetId", Json::int(packet_id)),
        ("responses", Json::Arr(responses)),
    ])
    .to_string();
    (http_status, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post_dispatcher(body: &str) -> (u16, String) {
        handle(&Request {
            method: "POST".to_string(),
            path: "/dispatcherv2".to_string(),
            headers: vec![("Host".to_string(), "api.braincloudservers.com".to_string())],
            body: body.as_bytes().to_vec(),
        })
    }

    #[test]
    fn dispatches_batched_auth_and_heartbeat() {
        let (status, body) = post_dispatcher(
            r#"{"packetId":1,"sessionId":"","gameId":"12345","messages":[{"service":"authenticationV2","operation":"AUTHENTICATE","data":{"gameId":"12345"}},{"service":"heartbeat","operation":"READ","data":{}}]}"#,
        );
        assert_eq!(status, 200);
        let j = Json::parse(&body).expect("json");
        assert_eq!(j.get("packetId").as_i64(), Some(1));
        let resps = j.get("responses").as_arr();
        assert_eq!(resps.len(), 2);
        assert_eq!(resps[0].get("status").as_i64(), Some(200));
        assert_eq!(resps[1].get("status").as_i64(), Some(200));
    }

    #[test]
    fn refuses_commerce_batch_and_s2s_path_with_403() {
        let (status, _) = post_dispatcher(
            r#"{"packetId":2,"sessionId":"s","gameId":"12345","messages":[{"service":"product","operation":"GET_SALES_INVENTORY","data":{}}]}"#,
        );
        assert_eq!(status, 403);

        let (s2s_status, _) = handle(&Request {
            method: "POST".to_string(),
            path: "/s2sdispatcher".to_string(),
            headers: vec![("Host".to_string(), "api.braincloudservers.com".to_string())],
            body: b"{}".to_vec(),
        });
        assert_eq!(s2s_status, 403);
    }

    #[test]
    fn dispatches_entity_read_by_type_gamification_and_events() {
        let (status, body) = post_dispatcher(
            r#"{"packetId":3,"sessionId":"s","gameId":"12345","messages":[
                {"service":"entity","operation":"READ_BY_TYPE","data":{"entityType":"prefs"}},
                {"service":"gamification","operation":"READ_XP_LEVELS","data":{}},
                {"service":"gamification","operation":"READ_ACHIEVEMENTS","data":{}},
                {"service":"gamification","operation":"READ_MILESTONES","data":{}},
                {"service":"event","operation":"GET_EVENTS","data":{}}
            ]}"#,
        );
        assert_eq!(status, 200);
        let j = Json::parse(&body).expect("json");
        let resps = j.get("responses").as_arr();
        assert_eq!(resps.len(), 5);
        for r in resps {
            assert_eq!(r.get("status").as_i64(), Some(200));
        }
        assert!(resps[1].get("data").get("xp_levels").as_arr().is_empty());
        assert!(
            resps[4]
                .get("data")
                .get("incoming_events")
                .as_arr()
                .is_empty()
        );
    }

    #[test]
    fn health_ping_and_routing_errors() {
        for path in ["", "/", "/health", "/ping", "/health?v=1"] {
            let (status, body) = handle(&Request {
                method: "GET".to_string(),
                path: path.to_string(),
                headers: Vec::new(),
                body: Vec::new(),
            });
            assert_eq!(status, 200, "path={path}");
            let j = Json::parse(&body).expect("json");
            assert_eq!(j.get("data").get_str("status"), Some("ok"));
        }

        // Wrong method on /dispatcherv2 -> 404
        assert_eq!(
            handle(&Request {
                method: "GET".to_string(),
                path: "/dispatcherv2".to_string(),
                headers: Vec::new(),
                body: Vec::new(),
            })
            .0,
            404
        );

        // Unknown path -> 404
        assert_eq!(
            handle(&Request {
                method: "POST".to_string(),
                path: "/unknown/endpoint".to_string(),
                headers: Vec::new(),
                body: b"{}".to_vec(),
            })
            .0,
            404
        );

        // Non-UTF-8 body -> 400
        assert_eq!(
            handle(&Request {
                method: "POST".to_string(),
                path: "/dispatcherv2".to_string(),
                headers: Vec::new(),
                body: vec![0xFF, 0xFE, 0x80],
            })
            .0,
            400
        );

        // Malformed JSON -> 400
        assert_eq!(post_dispatcher("{not valid json").0, 400);

        // Oversized body -> 413
        assert_eq!(
            handle(&Request {
                method: "POST".to_string(),
                path: "/dispatcherv2".to_string(),
                headers: Vec::new(),
                body: vec![b'a'; MAX_HTTP_BODY + 1],
            })
            .0,
            413
        );
    }

    #[test]
    fn mixed_batch_caps_at_max_and_returns_200_with_per_message_errors() {
        let mut msgs = Vec::new();
        msgs.push(
            r#"{"service":"product","operation":"GET_SALES_INVENTORY","data":{}}"#.to_string(),
        );
        msgs.push(r#"{"service":"noSuchService","operation":"FOO","data":{}}"#.to_string());
        for _ in 0..(MAX_BATCH_MESSAGES + 5) {
            msgs.push(r#"{"service":"heartbeat","operation":"READ","data":{}}"#.to_string());
        }
        let body = format!(
            r#"{{"packetId":42,"sessionId":"s","gameId":"12345","messages":[{}]}}"#,
            msgs.join(",")
        );
        let (status, resp_body) = post_dispatcher(&body);
        assert_eq!(status, 200);
        let j = Json::parse(&resp_body).expect("json");
        assert_eq!(j.get("packetId").as_i64(), Some(42));
        let resps = j.get("responses").as_arr();
        assert_eq!(resps.len(), MAX_BATCH_MESSAGES);
        assert_eq!(resps[0].get("status").as_i64(), Some(403));
        assert_eq!(resps[1].get("status").as_i64(), Some(404));
        assert_eq!(resps[2].get("status").as_i64(), Some(200));
    }

    #[test]
    fn empty_batch_returns_200_with_empty_responses() {
        let (status, body) =
            post_dispatcher(r#"{"packetId":9,"sessionId":"s","gameId":"12345","messages":[]}"#);
        assert_eq!(status, 200);
        let j = Json::parse(&body).expect("json");
        assert!(j.get("responses").as_arr().is_empty());
    }
}
