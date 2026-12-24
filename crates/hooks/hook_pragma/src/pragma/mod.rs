//! Pragma Engine local LAN stand-in.
//!
//! Answers Pragma Engine HTTP JSON-RPC (`POST /v1/rpc`), WebSocket JSON-RPC
//! (`GET /v1/ws`, `GET /v1/rpc`), backend bootstrap (`GET /v1/info`), login queue
//! (`/v1/loginqueue/*`), and account auth (`/v1/account/*`) across `pragma.gg`,
//! `*.pragma.gg`, `pragmaplatform.com`, `*.pragmaplatform.com`, and configured custom
//! hosts on PeerParty's local HTTPS/WSS server as well as Pragma's default player and
//! partner gateway ports (`10000`, `10100`). Parties, matchmaking, game instances,
//! friends, presence, and player data run over PeerParty's LAN engine and local disk;
//! order, payment, store, entitlement, and inventory-grant endpoints are refused (`LEGAL.md`).

pub(crate) mod auth;
pub mod config;
pub(crate) mod multiplayer;
pub(crate) mod social;
pub(crate) mod storage;
pub mod ws;

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::config::HookConfig;
use crate::https::Request;
use crate::util::json::Json;

/// PeerParty LAN lobby namespace for Pragma parties.
pub const PARTY_NS: &str = "pragma.party";
/// PeerParty LAN lobby namespace for Pragma game instances.
pub const GAME_NS: &str = "pragma.game";

/// PeerParty LAN P2P socket name for Pragma party invite packets.
pub const INVITE_SOCK: &str = "pragma:invite";

/// Maximum accepted JSON HTTP request body size (2 MiB).
const MAX_HTTP_BODY: usize = 2 * 1024 * 1024;

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the Pragma stand-in has redirected a host in this process.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Wildcard SANs covering Pragma Engine cloud (`pragma.gg`, `*.pragma.gg`,
/// `pragmaplatform.com`, `*.pragmaplatform.com`, `pragmaengine.com`,
/// `*.pragmaengine.com`) plus any custom hosts configured via `PEERPARTY_PRAGMA_HOSTS`
/// or `config.json`.
pub fn cert_names() -> Vec<&'static str> {
    let mut names = vec![
        "pragma.gg",
        "*.pragma.gg",
        "pragmaplatform.com",
        "*.pragmaplatform.com",
        "pragmaengine.com",
        "*.pragmaengine.com",
    ];
    for host in config::custom_hosts() {
        if !names.contains(&host.as_str()) {
            names.push(host.as_str());
        }
    }
    names
}

/// Whether the Pragma stand-in should activate early for this game.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("pragma")
        || crate::config::modes::official("pragma")
    {
        return false;
    }
    match HookConfig::global().sdk.pragma {
        Some(false) => false,
        Some(true) => true,
        None => !config::custom_hosts().is_empty() || config::sdk_detected(),
    }
}

/// Binds Pragma's default player (`10000`) and partner (`10100`) gateway ports on demand
/// using TLS/HTTP auto-detection and registers them with `peerparty_core::own::tcp`.
fn ensure_gateway_ports(ip: Ipv4Addr) {
    static BOUND: OnceLock<()> = OnceLock::new();
    BOUND.get_or_init(|| {
        for (port, accept_name, conn_name) in [
            (
                auth::PLAYER_GATEWAY_PORT,
                "peerparty-pragma-player-accept",
                "peerparty-pragma-player-conn",
            ),
            (
                auth::PARTNER_GATEWAY_PORT,
                "peerparty-pragma-partner-accept",
                "peerparty-pragma-partner-conn",
            ),
        ] {
            match TcpListener::bind(SocketAddrV4::new(ip, port)) {
                Ok(listener) => {
                    if crate::https::spawn_auto_listener(listener, accept_name, conn_name) {
                        peerparty_core::own::tcp(port).forever();
                        crate::log!("pragma gateway on {ip}:{port} (HTTPS/HTTP)");
                    }
                }
                Err(e) => {
                    crate::log!("pragma gateway could not listen on {ip}:{port}: {e}");
                }
            }
        }
    });
}

/// Redirects Pragma Engine hosts to PeerParty's local loopback HTTPS/WSS/gateway server.
pub fn redirect(host: &str) -> Option<String> {
    if !crate::net::enabled()
        || crate::net::skip("pragma")
        || crate::config::modes::official("pragma")
        || HookConfig::global().sdk.pragma == Some(false)
        || !config::is_host(host)
    {
        return None;
    }
    let ip = crate::https::server()?;
    ACTIVE.store(true, Ordering::Release);
    ensure_gateway_ports(ip);
    ws::ensure_pump();
    Some(ip.to_string())
}

/// Dispatches a single Pragma JSON-RPC call `(request_id, rpc_type, payload)` and returns
/// `(http_status, envelope_json)`.
pub fn dispatch_rpc(request_id: u64, rpc_type: &str, payload: &Json, _host: &str) -> (u16, String) {
    if auth::is_refused_rpc_type(rpc_type) {
        return (
            403,
            auth::rpc_error(
                request_id,
                "ERROR_FORBIDDEN",
                "order, payment, store, entitlement, and inventory grant RPCs are disabled in local LAN play",
            ),
        );
    }

    if rpc_type.starts_with("AccountRpc.")
        || rpc_type.starts_with("PlayerSessionRpc.")
        || rpc_type.starts_with("PartnerSessionRpc.")
        || rpc_type.starts_with("SessionRpc.")
    {
        return auth::handle_rpc(request_id, rpc_type, payload);
    }
    if rpc_type.starts_with("PartyRpc.")
        || rpc_type.starts_with("MatchmakingRpc.")
        || rpc_type.starts_with("GameInstanceRpc.")
    {
        return multiplayer::handle_rpc(request_id, rpc_type, payload);
    }
    if rpc_type.starts_with("FriendRpc.") || rpc_type.starts_with("PresenceRpc.") {
        return social::handle_rpc(request_id, rpc_type, payload);
    }
    if rpc_type.starts_with("PlayerDataRpc.") || rpc_type.starts_with("TelemetryRpc.") {
        return storage::handle_rpc(request_id, rpc_type, payload);
    }
    if rpc_type.starts_with("InventoryRpc.") {
        // Read-only inventory queries allowed by `is_refused_rpc_type` return empty inventory.
        let resp_type = auth::response_type_for(rpc_type);
        let body = Json::obj(vec![
            ("instanced", Json::Arr(Vec::new())),
            ("stackables", Json::Arr(Vec::new())),
            ("version", Json::int(0)),
        ]);
        return (200, auth::rpc_response(request_id, &resp_type, body));
    }

    (
        404,
        auth::rpc_error(request_id, "ERROR_NOT_FOUND", "unsupported pragma rpc"),
    )
}

/// Dispatches a Pragma HTTP request and returns `(http_status, json_body)`.
pub fn dispatch_http(method: &str, path: &str, body: &str, host: &str) -> (u16, String) {
    if auth::is_refused_http_path(path) {
        return (
            403,
            auth::rpc_error(
                0,
                "ERROR_FORBIDDEN",
                "order, payment, store, and entitlement endpoints are disabled in local LAN play",
            ),
        );
    }

    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    let lower = clean.to_ascii_lowercase();

    if lower.is_empty() || lower == "/health" || lower == "/v1/health" {
        return (
            200,
            Json::obj(vec![("status", Json::str("ok"))]).to_string(),
        );
    }

    let method = method.to_ascii_uppercase();
    match (method.as_str(), lower.as_str()) {
        ("GET", "/v1/info") => auth::handle_info(host),
        ("POST", "/v1/loginqueue/getinqueuev1" | "/v1/loginqueue/checkticketv1") => {
            auth::handle_login_queue()
        }
        (
            "POST",
            "/v1/account/authenticateorcreatev2"
            | "/v1/account/authenticateorcreatev1"
            | "/v1/account/authenticatev1"
            | "/v1/account/refreshv1",
        ) => auth::handle_authenticate_http(body),
        ("POST", "/v1/rpc") => {
            let Some(envelope) = Json::parse(body) else {
                return (
                    400,
                    auth::rpc_error(0, "ERROR_INVALID_REQUEST", "malformed json-rpc body"),
                );
            };
            let (request_id, rpc_type_opt, payload) = auth::extract_rpc_envelope(&envelope);
            let Some(rpc_type) = rpc_type_opt else {
                return (
                    400,
                    auth::rpc_error(
                        request_id,
                        "ERROR_INVALID_REQUEST",
                        "missing rpc type field",
                    ),
                );
            };
            dispatch_rpc(request_id, rpc_type, payload, host)
        }
        _ => (
            404,
            auth::rpc_error(0, "ERROR_NOT_FOUND", "pragma endpoint not found"),
        ),
    }
}

/// Top-level HTTPS handler registered on PeerParty's local TLS server.
pub fn handle(req: &Request) -> (u16, String) {
    ws::ensure_pump();

    if req.body.len() > MAX_HTTP_BODY {
        return (
            413,
            auth::rpc_error(0, "ERROR_PAYLOAD_TOO_LARGE", "request body exceeds limit"),
        );
    }

    let body = std::str::from_utf8(&req.body).unwrap_or("");
    let host = req.header("host").unwrap_or("api.pragma.gg");
    dispatch_http(&req.method, &req.path, body, host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_info_auth_rpc_and_refuses_commerce() {
        let (c_info, b_info) = dispatch_http("GET", "/v1/info", "", "social.pragma.gg:10000");
        assert_eq!(c_info, 200);
        let j_info = Json::parse(&b_info).expect("json");
        assert_eq!(j_info.get_str("socialHost"), Some("social.pragma.gg"));
        assert_eq!(j_info.get("socialPort").as_i64(), Some(10000));
        assert_eq!(j_info.get("partnerPort").as_i64(), Some(10100));

        let (c_refuse_http, _) = dispatch_http(
            "POST",
            "/v1/%73%74%6f%72%65/purchase",
            "{}",
            "api.pragma.gg",
        );
        assert_eq!(c_refuse_http, 403);

        let (c_refuse_rpc, b_refuse_rpc) = dispatch_http(
            "POST",
            "/v1/rpc",
            r#"{"requestId":11,"type":"OrderRpc.CreateOrderV1Request","payload":{}}"#,
            "api.pragma.gg",
        );
        assert_eq!(c_refuse_rpc, 403);
        let j_refuse = Json::parse(&b_refuse_rpc).expect("json");
        assert_eq!(
            j_refuse.get("serviceError").get("requestId").as_u64(),
            Some(11)
        );
        assert_eq!(
            j_refuse.get("serviceError").get_str("status"),
            Some("ERROR_FORBIDDEN")
        );

        let (c_rpc, b_rpc) = dispatch_http(
            "POST",
            "/v1/rpc",
            r#"{"requestId":12,"type":"AccountRpc.GetAccountV1Request","payload":{}}"#,
            "api.pragma.gg",
        );
        assert_eq!(c_rpc, 200);
        let j_rpc = Json::parse(&b_rpc).expect("json");
        assert_eq!(j_rpc.get("response").get("requestId").as_u64(), Some(12));
        assert_eq!(
            j_rpc.get("response").get_str("type"),
            Some("AccountRpc.GetAccountV1Response")
        );

        let (c_auth, b_auth) = dispatch_http(
            "POST",
            "/v1/account/authenticatev1",
            r#"{"displayName":"Tester"}"#,
            "game.sample.studio.cloud.pragmaengine.com",
        );
        assert_eq!(c_auth, 200);
        let j_auth = Json::parse(&b_auth).expect("json");
        assert!(j_auth.get_str("pragmaSocialToken").is_some());
        assert!(j_auth.get_str("pragmaGameToken").is_some());

        let (c_pres, b_pres) = dispatch_http(
            "POST",
            "/v1/rpc",
            r#"{"requestId":13,"type":"PresenceRpc.GetPresencesV1Request","payload":{}}"#,
            "game.sample.studio.cloud.pragmaengine.com",
        );
        assert_eq!(c_pres, 200);
        let j_pres = Json::parse(&b_pres).expect("json");
        assert_eq!(
            j_pres.get("response").get_str("type"),
            Some("PresenceRpc.GetPresencesV1Response")
        );
    }
}
