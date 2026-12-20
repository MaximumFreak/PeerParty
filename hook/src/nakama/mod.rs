//! Nakama (Heroic Labs) local LAN stand-in.
//!
//! Answers Nakama's REST API (`/v2/...`, `/healthcheck`) and Realtime WebSocket (`/ws`)
//! over HTTPS/WSS (443), HTTP/WS (80), and Nakama's default port 7350 (auto-detecting
//! TLS vs cleartext). Matches, parties, matchmaker, presence/status, and chat channels
//! run over PeerParty's LAN engine; storage persists per-player on disk; IAP/receipt
//! endpoints are strictly refused (`LEGAL.md`).

pub(crate) mod auth;
pub(crate) mod config;
pub(crate) mod rt;
pub(crate) mod storage;

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::sync::OnceLock;

use peerparty_core::PeerId;

use crate::config::HookConfig;
use crate::https::{HttpsService, Request};
use crate::net::dns::DnsService;
use crate::util::encoding::guid;

/// PeerParty LAN lobby namespaces for Nakama matches, parties, and matchmaker tickets.
pub const MATCH_NS: &str = "nakama.match";
pub const PARTY_NS: &str = "nakama.party";
pub const MM_NS: &str = "nakama.mm";

/// PeerParty LAN P2P channel socket names for Nakama realtime data.
pub const MATCH_SOCK: &str = "nakama:match";
pub const PARTY_SOCK: &str = "nakama:party";
pub const CHAT_SOCK: &str = "nakama:chat";

/// Default Nakama HTTP/WebSocket port.
const NAKAMA_PORT: u16 = 7350;

fn cert_names() -> Vec<&'static str> {
    let mut names = vec!["*.heroiclabs.com", "*.nakamacloud.io"];
    for host in config::custom_hosts() {
        if !names.contains(&host.as_str()) {
            names.push(host.as_str());
        }
    }
    names
}

/// Nakama REST & WebSocket service on PeerParty's local HTTPS/HTTP server.
pub static HTTPS: HttpsService = HttpsService {
    name: "nakama",
    cert_names,
    is_host: config::is_host,
    handle: |req| handle(req).into(),
    upgrade: Some(rt::serve_tls),
    plain_upgrade: Some(rt::serve_plain),
    reads_root_early: wanted,
};

/// DNS redirection for Nakama cloud and configured self-hosted hosts.
pub static DNS: DnsService = DnsService {
    layer: "nakama",
    is_host: config::is_host,
    redirect,
};

/// Deterministic UUID representation of a PeerParty `PeerId` (bijective 16-byte mapping).
pub fn peer_uuid(peer: PeerId) -> String {
    guid(&peer.0)
}

/// Parses a UUID produced by `peer_uuid` back into its `PeerId`.
pub fn peer_from_uuid(uuid: &str) -> Option<PeerId> {
    let hex_only: String = uuid.chars().filter(|c| *c != '-').collect();
    if hex_only.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (i, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex_only[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(PeerId(bytes))
}

/// Whether the Nakama stand-in should activate for this game.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("nakama")
        || crate::config::modes::official("nakama")
    {
        return false;
    }
    match HookConfig::global().sdk.nakama {
        Some(false) => false,
        Some(true) => true,
        None => !config::custom_hosts().is_empty() || config::sdk_detected(),
    }
}

/// Ensures a listener on `<ip>:7350` (Nakama's default port) is bound once, auto-detecting
/// TLS vs plain HTTP/WS and registered with `peerparty_core::own::tcp`.
pub(crate) fn ensure_port_7350(ip: Ipv4Addr) {
    static BOUND: OnceLock<()> = OnceLock::new();
    BOUND.get_or_init(
        || match TcpListener::bind(SocketAddrV4::new(ip, NAKAMA_PORT)) {
            Ok(listener) => {
                if crate::https::spawn_accept_loop(
                    listener,
                    "peerparty-nakama-7350-accept",
                    "peerparty-nakama-7350-conn",
                    crate::https::server::serve_auto,
                ) {
                    peerparty_core::own::tcp(NAKAMA_PORT).forever();
                    crate::log!("nakama service on {ip}:{NAKAMA_PORT} (HTTP/HTTPS + WS/WSS)");
                }
            }
            Err(e) => {
                crate::log!("nakama service could not listen on {ip}:{NAKAMA_PORT}: {e}");
            }
        },
    );
}

/// Redirects Nakama hosts to PeerParty's local loopback HTTPS/HTTP/7350 server.
pub fn redirect(host: &str) -> Option<String> {
    if !crate::net::enabled()
        || crate::net::skip("nakama")
        || crate::config::modes::official("nakama")
        || HookConfig::global().sdk.nakama == Some(false)
        || !config::is_host(host)
    {
        return None;
    }
    let ip = crate::https::server()?;
    ensure_port_7350(ip);
    rt::ensure_pump();
    Some(ip.to_string())
}

/// Dispatches Nakama REST API requests (`/healthcheck`, `/v2/...`).
pub fn handle(req: &Request) -> (u16, String) {
    let (path, query) = auth::split_path_query(&req.path);
    let method = req.method.as_str();

    // Healthcheck
    if path == "/healthcheck" {
        return (200, "{}".to_string());
    }

    // Store / IAP / Receipt / Subscription endpoints: strictly refused (LEGAL.md).
    if path.starts_with("/v2/iap")
        || path.starts_with("/v2/purchase")
        || path.starts_with("/v2/subscription")
    {
        return auth::refuse_iap(path);
    }

    // Authentication & Session lifecycle
    if method == "POST"
        && (path == "/v2/account/authenticate" || path.starts_with("/v2/account/authenticate/"))
    {
        return auth::authenticate(req, &query);
    }
    if method == "POST" && path == "/v2/account/session/refresh" {
        return auth::refresh_session();
    }
    if method == "POST" && path == "/v2/session/logout" {
        return (200, "{}".to_string());
    }

    // Account & Linking
    if path == "/v2/account" {
        return match method {
            "GET" => auth::get_account(),
            "PUT" => auth::update_account(req),
            "DELETE" => (200, "{}".to_string()),
            _ => (
                405,
                r#"{"code":12,"message":"method not allowed"}"#.to_string(),
            ),
        };
    }
    if method == "POST"
        && (path.starts_with("/v2/account/link/") || path.starts_with("/v2/account/unlink/"))
    {
        return (200, "{}".to_string());
    }

    // Users
    if method == "GET" && path == "/v2/user" {
        return auth::get_users(&query);
    }

    // Friends
    if path == "/v2/friend" {
        return match method {
            "GET" => auth::list_friends(&query),
            "POST" => auth::mutate_friends(&query, Some(0)),
            "DELETE" => auth::mutate_friends(&query, None),
            _ => (
                405,
                r#"{"code":12,"message":"method not allowed"}"#.to_string(),
            ),
        };
    }
    if method == "GET" && path == "/v2/friend/friends" {
        return auth::list_friends(&query);
    }
    if method == "POST" && path == "/v2/friend/block" {
        return auth::mutate_friends(&query, Some(3));
    }
    if method == "POST" && (path == "/v2/friend/steam" || path == "/v2/friend/facebook") {
        return (200, "{}".to_string());
    }

    // Matches & Parties (REST listing)
    if method == "GET" && path == "/v2/match" {
        return rt::list_matches_rest();
    }
    if method == "GET" && path == "/v2/party" {
        return rt::list_parties_rest();
    }

    // Storage Engine
    if path == "/v2/storage" {
        return match method {
            "POST" => storage::read_objects(req),
            "PUT" => storage::write_objects(req),
            _ => (
                405,
                r#"{"code":12,"message":"method not allowed"}"#.to_string(),
            ),
        };
    }
    if method == "PUT" && path == "/v2/storage/delete" {
        return storage::delete_objects(req);
    }
    if method == "GET"
        && let Some(rest) = path.strip_prefix("/v2/storage/")
    {
        let raw_collection = rest.split('/').next().unwrap_or("");
        let collection = auth::url_decode(raw_collection);
        if !collection.is_empty() {
            return storage::list_objects(&collection, &query);
        }
    }

    // Notifications, Events, Chat History, Groups, Leaderboards, Tournaments, Matchmaker Stats
    if path == "/v2/notification" {
        return match method {
            "GET" => (
                200,
                r#"{"notifications":[],"cacheable_cursor":""}"#.to_string(),
            ),
            "DELETE" => (200, "{}".to_string()),
            _ => (
                405,
                r#"{"code":12,"message":"method not allowed"}"#.to_string(),
            ),
        };
    }
    if method == "POST" && path == "/v2/event" {
        return (200, "{}".to_string());
    }
    if method == "GET" && path.starts_with("/v2/channel/") {
        return (
            200,
            r#"{"messages":[],"next_cursor":"","prev_cursor":"","cacheable_cursor":""}"#
                .to_string(),
        );
    }
    if method == "GET" && path == "/v2/group" {
        return (200, r#"{"groups":[],"cursor":""}"#.to_string());
    }
    if method == "GET" && path.starts_with("/v2/user/") && path.ends_with("/group") {
        return (200, r#"{"user_groups":[],"cursor":""}"#.to_string());
    }
    if method == "GET" && path.starts_with("/v2/leaderboard/") {
        return (
            200,
            r#"{"records":[],"owner_records":[],"next_cursor":"","prev_cursor":""}"#.to_string(),
        );
    }
    if method == "GET" && path == "/v2/tournament" {
        return (200, r#"{"tournaments":[],"cursor":""}"#.to_string());
    }
    if method == "GET" && path == "/v2/matchmaker/stats" {
        return (200, r#"{"matchmaking_count":0}"#.to_string());
    }

    // Custom server RPCs
    if let Some(rpc_id) = path.strip_prefix("/v2/rpc/") {
        crate::log::gap("nakama", &format!("rest rpc {method} {rpc_id}"));
        return (
            404,
            r#"{"code":5,"message":"RPC function not found"}"#.to_string(),
        );
    }

    crate::log::gap("nakama", &format!("rest {method} {path}"));
    (404, r#"{"code":5,"message":"not found"}"#.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::json::Json;

    fn req(method: &str, path: &str, body: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn peer_uuid_roundtrips_all_16_bytes() {
        let p = PeerId([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba,
            0xdc, 0xfe,
        ]);
        let u = peer_uuid(p);
        assert_eq!(u, "01234567-89ab-cdef-1032-547698badcfe");
        assert_eq!(peer_from_uuid(&u), Some(p));
        assert_eq!(peer_from_uuid("not-a-uuid"), None);
    }

    #[test]
    fn rest_auth_account_health_and_iap_refusal() {
        assert_eq!(handle(&req("GET", "/healthcheck", "")).0, 200);

        let (st, body) = handle(&req(
            "POST",
            "/v2/account/authenticate/device?create=true&username=Tester",
            r#"{"id":"dev-123"}"#,
        ));
        assert_eq!(st, 200);
        let j = Json::parse(&body).unwrap();
        assert!(
            j.get_str("token")
                .is_some_and(|t| t.split('.').count() == 3)
        );
        assert!(j.get_str("refresh_token").is_some());

        let (st_acc, body_acc) = handle(&req("GET", "/v2/account", ""));
        assert_eq!(st_acc, 200);
        let acc = Json::parse(&body_acc).unwrap();
        assert_eq!(acc.get("user").get_str("username"), Some("Tester"));

        // IAP / receipt / subscription endpoints must fail with 403.
        for p in [
            "/v2/iap/purchase/apple",
            "/v2/iap/purchase/google",
            "/v2/iap/purchase/huawei",
            "/v2/iap/purchase/facebook_instant",
            "/v2/iap/subscription/apple",
            "/v2/purchase/list",
        ] {
            assert_eq!(handle(&req("POST", p, "{}")).0, 403, "{p}");
        }

        // Unimplemented RPC returns 404 cleanly.
        assert_eq!(handle(&req("POST", "/v2/rpc/custom_fn", "{}")).0, 404);
    }
}
