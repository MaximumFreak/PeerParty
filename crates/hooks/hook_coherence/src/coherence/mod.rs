//! coherence 2.x local LAN stand-in.
//!
//! Answers coherence Cloud REST + WebSocket (`/.well-known/coherence`, `/v1/play/...`,
//! `wss://.../v1/play/ws`) for Authentication & Player Accounts, Regions & Ping, Worlds,
//! Cloud Rooms, Lobbies & Matchmaking, Friends & Presence, Cloud Storage & KV, GameServers,
//! and Reports, plus runs a local LAN Replication Server (`Brisk` + `Tend` over UDP/TCP)
//! that relays game packets across PeerParty's LAN engine. Billing, store, and entitlement
//! endpoints are refused (`LEGAL.md`).

pub(crate) mod auth;
pub mod config;
pub(crate) mod hub;
pub(crate) mod lobbies;
pub(crate) mod rooms;
pub(crate) mod rs;
pub(crate) mod storage;
pub mod ws;

use crate::config::HookConfig;
use crate::https::Request;
use crate::util::json::Json;

/// PeerParty LAN lobby namespace for coherence rooms.
pub const ROOM_NS: &str = "coherence.room";
/// PeerParty LAN lobby namespace for coherence worlds.
pub const WORLD_NS: &str = "coherence.world";
/// PeerParty LAN lobby namespace for coherence lobbies.
pub const LOBBY_NS: &str = "coherence.lobby";

/// PeerParty LAN P2P channel socket names for coherence realtime traffic.
pub const RS_SOCK: &str = "coherence:rs";
pub const SIG_SOCK: &str = "coherence:sig";
pub const CHAT_SOCK: &str = "coherence:chat";
pub const INVITE_SOCK: &str = "coherence:invite";

/// Maximum accepted HTTP request body size (2 MiB).
const MAX_HTTP_BODY: usize = 2 * 1024 * 1024;

/// Wildcard SANs covering coherence Cloud (`*.coherence.io`, `coherence.io`) plus any
/// custom hosts configured via `PEERPARTY_COHERENCE_HOSTS` or `config.json`.
pub fn cert_names() -> Vec<&'static str> {
    let mut names = vec![
        "coherence.io",
        "*.coherence.io",
        "*.prod.coherence.io",
        "*.dev.coherence.io",
        "*.staging.coherence.io",
    ];
    for host in config::custom_hosts() {
        if !names.contains(&host.as_str()) {
            names.push(host.as_str());
        }
    }
    names
}

/// Whether the coherence stand-in should activate early for this game.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("coherence")
        || crate::config::modes::official("coherence")
    {
        return false;
    }
    match HookConfig::global().sdk.coherence {
        Some(false) => false,
        Some(true) => true,
        None => !config::custom_hosts().is_empty() || config::sdk_detected(),
    }
}

/// Redirects coherence Cloud hosts to PeerParty's local loopback HTTPS/WSS server.
pub fn redirect(host: &str) -> Option<String> {
    if !crate::net::enabled()
        || crate::net::skip("coherence")
        || crate::config::modes::official("coherence")
        || HookConfig::global().sdk.coherence == Some(false)
        || !config::is_host(host)
    {
        return None;
    }
    let ip = crate::https::server()?;
    register_room_bridge();
    ws::ensure_pump();
    Some(ip.to_string())
}

fn register_room_bridge() {
    rs::set_room_bridge(rs::RoomBridge {
        ensure_remote_room_joined: rooms::ensure_remote_room_joined,
        leave_room_if_remote: rooms::leave_room_if_remote,
        room_member_peers: rooms::room_member_peers,
    });
}

/// Strips an optional `/v1/play` prefix so HTTP fallback requests and WebSocket RPC
/// paths share one dispatcher.
fn normalize_play_path(raw: &str) -> &str {
    if let Some(rest) = raw.strip_prefix("/v1/play") {
        if rest.is_empty() || rest.starts_with('?') {
            "/"
        } else {
            rest
        }
    } else {
        raw
    }
}

/// Shared coherence Cloud dispatcher used by both HTTPS REST and Cloud WebSocket RPCs.
pub fn dispatch_play_request(method: &str, raw_path: &str, body: &str) -> (u16, String) {
    register_room_bridge();
    if auth::is_store_or_billing_path(raw_path) {
        return (
            403,
            auth::error_json(
                "ERR_CLIENT_PERMISSION",
                "store, billing, and entitlement endpoints are disabled in local play",
            ),
        );
    }

    let path = normalize_play_path(raw_path);
    let clean = path.split('?').next().unwrap_or(path);

    match (method, clean) {
        ("GET", "/.well-known/coherence") => (
            200,
            Json::obj(vec![
                ("play", Json::str("https://api.prod.coherence.io/v1/play")),
                (
                    "webSocket",
                    Json::str("wss://api.prod.coherence.io/v1/play/ws"),
                ),
            ])
            .to_string(),
        ),
        ("GET", "/validate" | "/health" | "/") => (200, "{}".to_string()),
        ("POST", "/account" | "/session") => {
            let (player_id, _) = auth::local_identity();
            let kv = storage::kv_json_array(&player_id);
            let lobbies = lobbies::local_lobby_ids()
                .into_iter()
                .map(Json::str)
                .collect();
            auth::handle_login(clean, body, kv, lobbies)
        }
        ("POST", p) if p.starts_with("/login/") => {
            let (player_id, _) = auth::local_identity();
            let kv = storage::kv_json_array(&player_id);
            let lobbies = lobbies::local_lobby_ids()
                .into_iter()
                .map(Json::str)
                .collect();
            auth::handle_login(clean, body, kv, lobbies)
        }
        (_, p) if p.starts_with("/account/") || p.starts_with("/link/") => {
            auth::handle_account(method, clean, body)
        }
        ("GET", "/regions") => rooms::handle_regions(),
        ("GET", "/worlds") => rooms::handle_worlds(),
        (_, p) if p == "/rooms" || p.starts_with("/rooms/") => {
            rooms::handle_rooms(method, path, body)
        }
        (_, p) if p == "/lobbies" || p.starts_with("/lobbies/") => {
            lobbies::handle_lobbies(method, path, body)
        }
        (_, p) if p == "/friends" || p.starts_with("/friends/") || p == "/presence" => {
            lobbies::handle_friends_or_presence(method, clean, body)
        }
        (_, p) if p == "/cloudstorage" || p == "/cloudstorage/delete" => {
            storage::handle_cloud_storage(method, clean, body)
        }
        ("POST", "/kv") => storage::handle_kv(body),
        ("POST", "/reports") => storage::handle_report(body),
        (_, p) if p == "/gameservers" || p.starts_with("/gameservers/") => {
            rooms::handle_gameservers(method, path, body)
        }
        ("POST", "/match") => rooms::handle_legacy_match(),
        _ => (404, auth::error_json("ERR_NOT_FOUND", "endpoint not found")),
    }
}

/// Answers coherence Cloud HTTP/HTTPS requests on PeerParty's local HTTPS server.
pub fn handle(req: &Request) -> (u16, String) {
    if req.body.len() > MAX_HTTP_BODY {
        return (
            413,
            auth::error_json("ERR_INVALID_INPUT", "request body exceeds maximum size"),
        );
    }
    let body = std::str::from_utf8(&req.body).unwrap_or("");
    let method = if req.method.bytes().any(|b| b.is_ascii_lowercase()) {
        std::borrow::Cow::Owned(req.method.to_ascii_uppercase())
    } else {
        std::borrow::Cow::Borrowed(req.method.as_str())
    };
    dispatch_play_request(&method, &req.path, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_req(method: &str, path: &str, body: &str) -> Request {
        Request {
            method: method.to_string(),
            path: path.to_string(),
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn well_known_and_health_return_expected_json() {
        let (c1, b1) = handle(&make_req("GET", "/.well-known/coherence", ""));
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("json");
        assert_eq!(
            j1.get_str("play"),
            Some("https://api.prod.coherence.io/v1/play")
        );
        assert_eq!(
            j1.get_str("webSocket"),
            Some("wss://api.prod.coherence.io/v1/play/ws")
        );

        assert_eq!(handle(&make_req("GET", "/v1/play/validate", "")).0, 200);
        assert_eq!(handle(&make_req("GET", "/v1/play/health", "")).0, 200);
    }

    #[test]
    fn refuses_billing_and_entitlement_http_requests_with_403() {
        let (code, body) = handle(&make_req("GET", "/v1/play/billing/plan", ""));
        assert_eq!(code, 403);
        assert!(body.contains("ERR_CLIENT_PERMISSION"));
    }

    #[test]
    fn strips_v1_play_prefix_for_http_fallback_calls() {
        let (code, body) = handle(&make_req("POST", "/v1/play/login/steam", "{}"));
        assert_eq!(code, 200);
        let j = Json::parse(&body).expect("login json");
        assert!(j.get_str("session_token").is_some());
    }

    #[test]
    fn rejects_oversized_body_and_unknown_routes() {
        let huge = Request {
            method: "POST".to_string(),
            path: "/v1/play/login/guest".to_string(),
            headers: Vec::new(),
            body: vec![b'x'; MAX_HTTP_BODY + 1],
        };
        assert_eq!(handle(&huge).0, 413);

        let (code, body) = handle(&make_req("GET", "/v1/play/does-not-exist", ""));
        assert_eq!(code, 404);
        assert!(body.contains("ERR_NOT_FOUND"));

        let (root_code, _) = handle(&make_req("GET", "/v1/play", ""));
        assert_eq!(root_code, 200);
        let (root_q_code, _) = handle(&make_req("GET", "/v1/play?foo=bar", ""));
        assert_eq!(root_q_code, 200);
    }

    #[test]
    fn dispatches_reports_and_legacy_match() {
        let (c1, b1) = handle(&make_req("POST", "/v1/play/reports", "{}"));
        assert_eq!(c1, 200);
        assert!(
            Json::parse(&b1)
                .expect("report")
                .get_str("report_id")
                .is_some()
        );

        let (c2, b2) = handle(&make_req("POST", "/v1/play/match", "{}"));
        assert_eq!(c2, 200);
        let j2 = Json::parse(&b2).expect("match");
        assert!(j2.get_str("match_id").is_some());
        assert_eq!(j2.get("players").as_arr().len(), 1);
    }
}
