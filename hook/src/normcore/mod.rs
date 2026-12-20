//! Normcore local LAN stand-in (Matcher + LAN room coordination).
//!
//! Answers Normcore Matcher traffic (`normcore-matcher.normcore.io`, `*.normcore.io`,
//! and configured custom Normcore Private hosts) for region lists, room creation/join,
//! Quickmatch room groups/codes, webhook stubs, and WebSocket signaling over PeerParty's
//! LAN engine. Commerce, billing, store, payment, and entitlement endpoints are refused
//! with `403 ERR_COMMERCE_REFUSED` (`LEGAL.md`).
//!
//! Native `RealtimeClient` `Client*` entry points are hooked in `native.rs` and backed by
//! `client.rs` over PeerParty's `DATA_SOCK` LAN transport (persistence echo, reliable
//! history replay for late joiners, and RPC relay).

pub(crate) mod client;
pub(crate) mod config;
pub(crate) mod matcher;
pub(crate) mod native;
pub(crate) mod room;
pub(crate) mod ws;

pub use native::attach_native;

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::sync::OnceLock;

use crate::config::HookConfig;
use crate::https::{HttpsService, Request};
use crate::net::dns::DnsService;

/// PeerParty LAN lobby namespace for Normcore rooms and Quickmatch groups.
pub const ROOM_NS: &str = "normcore.room";

/// Default Normcore Matcher port (`normcore-matcher.normcore.io:3000`).
const NORMCORE_PORT: u16 = 3000;

/// PeerParty LAN P2P socket names for Normcore signaling, data, and audio.
pub const SIG_SOCK: &str = "normcore:sig";
pub const DATA_SOCK: &str = "normcore:data";
pub const AUDIO_SOCK: &str = "normcore:audio";

/// Maximum accepted HTTP request body size (2 MiB).
const MAX_HTTP_BODY: usize = 2 * 1024 * 1024;

/// Wildcard SANs covering Normcore Cloud (`*.normcore.io`, `normcore.io`) plus any
/// custom hosts configured via `PEERPARTY_NORMCORE_HOSTS` or `config.json`.
fn cert_names() -> Vec<&'static str> {
    let mut names = vec![
        "normcore.io",
        "*.normcore.io",
        "normcore-matcher.normcore.io",
    ];
    for host in config::custom_hosts() {
        if !names.contains(&host.as_str()) {
            names.push(host.as_str());
        }
    }
    names
}

/// Normcore HTTP + WebSocket Matcher service on PeerParty's local HTTPS server.
pub static HTTPS: HttpsService = HttpsService {
    name: "normcore",
    cert_names,
    is_host: config::is_host,
    handle: |req| handle(req).into(),
    upgrade: Some(ws::serve_tls),
    plain_upgrade: Some(ws::serve_plain),
    reads_root_early: wanted,
};

/// DNS redirection for Normcore Cloud and configured custom hosts.
pub static DNS: DnsService = DnsService {
    layer: "normcore",
    is_host: config::is_host,
    redirect,
};

/// Whether the Normcore stand-in should activate early for this game.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("normcore")
        || crate::config::modes::official("normcore")
    {
        return false;
    }
    match HookConfig::global().sdk.normcore {
        Some(false) => false,
        Some(true) => true,
        None => !config::custom_hosts().is_empty() || config::sdk_detected(),
    }
}

/// Ensures a listener on `<ip>:3000` (Normcore Matcher's default port) is bound once,
/// auto-detecting TLS vs plain HTTP/WS and registered with `peerparty_core::own::tcp`.
fn ensure_port_3000(ip: Ipv4Addr) {
    static BOUND: OnceLock<()> = OnceLock::new();
    BOUND.get_or_init(
        || match TcpListener::bind(SocketAddrV4::new(ip, NORMCORE_PORT)) {
            Ok(listener) => {
                if crate::https::spawn_accept_loop(
                    listener,
                    "peerparty-normcore-3000-accept",
                    "peerparty-normcore-3000-conn",
                    crate::https::server::serve_auto,
                ) {
                    peerparty_core::own::tcp(NORMCORE_PORT).forever();
                    crate::log!("normcore service on {ip}:{NORMCORE_PORT} (HTTP/HTTPS + WS/WSS)");
                }
            }
            Err(e) => {
                crate::log!("normcore service could not listen on {ip}:{NORMCORE_PORT}: {e}");
            }
        },
    );
}

/// Whether DNS lookups for Normcore hosts should redirect to PeerParty's local server.
pub fn redirect(host: &str) -> Option<String> {
    if !crate::net::enabled()
        || crate::net::skip("normcore")
        || crate::config::modes::official("normcore")
        || HookConfig::global().sdk.normcore == Some(false)
        || !config::is_host(host)
    {
        return None;
    }
    let ip = crate::https::server()?;
    ensure_port_3000(ip);
    ws::ensure_pump();
    Some(ip.to_string())
}

/// Dispatches a Normcore HTTP request with strict commerce refusal first.
pub fn dispatch(method: &str, path: &str, body: &str, host: &str) -> (u16, String) {
    if matcher::is_commerce_or_billing_path(path) {
        return (
            403,
            matcher::error_json(
                403,
                "ERR_COMMERCE_REFUSED",
                "commerce, billing, store, payment, and entitlement endpoints are refused locally",
            ),
        );
    }
    let m = method.to_ascii_uppercase();
    matcher::handle_http(&m, path, body, host)
}

/// Top-level HTTPS handler registered on PeerParty's local TLS server.
fn handle(req: &Request) -> (u16, String) {
    ws::ensure_pump();
    if req.body.len() > MAX_HTTP_BODY {
        return (
            413,
            matcher::error_json(413, "ERR_TOO_LARGE", "request body exceeds limit"),
        );
    }
    let body = std::str::from_utf8(&req.body).unwrap_or("");
    let host = req.header("host").unwrap_or("normcore-matcher.normcore.io");
    dispatch(&req.method, &req.path, body, host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::json::Json;

    #[test]
    fn refuses_commerce_paths_with_and_without_trailing_slash() {
        for path in [
            "/billing",
            "/billing/invoice",
            "/v1/payments",
            "/api/store",
            "/api/stores/items",
            "/commerce",
            "/entitlements",
            "/purchases/verify",
        ] {
            let (status, body) = dispatch("POST", path, "{}", "normcore-matcher.normcore.io");
            assert_eq!(status, 403, "expected 403 for {path}");
            assert!(
                body.contains("ERR_COMMERCE_REFUSED"),
                "body for {path}: {body}"
            );
        }
    }

    #[test]
    fn serves_regions_rooms_and_quickmatch_via_http_and_ws() {
        let (st, regions_body) = dispatch("GET", "/v1/regions", "", "normcore-matcher.normcore.io");
        assert_eq!(st, 200);
        let parsed = Json::parse(&regions_body).unwrap_or(Json::Null);
        assert_eq!(parsed.get("regions").as_arr().len(), 11);

        let ws_req = r#"{"requestGUID":"req-1","action":"GetRegionsList"}"#;
        let ws_resp = matcher::handle_matcher_message(ws_req, "normcore-matcher.normcore.io");
        assert!(ws_resp.is_some());
        let ws_text = ws_resp.unwrap_or_default();
        assert!(ws_text.contains("\"requestGUID\":\"req-1\""));
        assert!(ws_text.contains("\"responseType\":\"RegionsList\""));

        let qm_req = r#"{"requestGUID":"req-2","action":"ConnectToNextAvailableQuickmatchRoom","roomGroupName":"coop","capacity":4}"#;
        let qm_resp = matcher::handle_matcher_message(qm_req, "normcore-matcher.normcore.io")
            .unwrap_or_default();
        assert!(qm_resp.contains("\"responseType\":\"FoundRoom\""));
        assert!(qm_resp.contains("\"quickmatchRoomGroupName\":\"coop\""));
    }

    #[test]
    fn approves_local_webhook_requests() {
        let body = r#"{"g-1":{"appKey":"abc","action":"ConnectToRoom"}}"#;
        let (st, resp) = dispatch("POST", "/webhook", body, "normcore-matcher.normcore.io");
        assert_eq!(st, 200);
        assert!(resp.contains("\"g-1\":{\"status\":\"success\"}"));
    }
}
