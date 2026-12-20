//! Colyseus local LAN stand-in (relay/self-hosted room games).
//!
//! Answers Colyseus HTTP matchmaking endpoints (`/matchmake/*`) and upgraded TLS
//! WebSocket room connections (`wss://<host>/<processId>/<roomId>?sessionId=...`),
//! publishing rooms via PeerParty's LAN lobby layer (`colyseus.room`) and relaying
//! `ROOM_DATA` / `ROOM_DATA_BYTES` / state frames between local and LAN peers
//! (`colyseus:room`). Billing, store, purchase, entitlement, and admin endpoints are
//! strictly refused with `403` (`LEGAL.md`).

pub(crate) mod config;
pub(crate) mod protocol;
pub(crate) mod rooms;
pub(crate) mod ws;

use crate::config::HookConfig;
use crate::https::{HttpResponse, HttpsService, Request};
use crate::net::dns::DnsService;

/// PeerParty LAN lobby namespace for Colyseus rooms.
pub const ROOM_NS: &str = "colyseus.room";
/// PeerParty LAN P2P channel socket name for Colyseus realtime room traffic.
pub const ROOM_SOCK: &str = "colyseus:room";

/// Maximum accepted HTTP request body size (1 MiB).
const MAX_HTTP_BODY: usize = 1024 * 1024;

/// Wildcard SANs covering Colyseus Cloud/Tunnel plus any configured custom hosts.
fn cert_names() -> Vec<&'static str> {
    let mut names = vec![
        "colyseus.cloud",
        "*.colyseus.cloud",
        "colyseus.dev",
        "*.colyseus.dev",
    ];
    for host in config::custom_hosts() {
        if !names.contains(&host.as_str()) {
            names.push(host.as_str());
        }
    }
    names
}

/// Colyseus HTTP matchmaking + WebSocket relay service on PeerParty's local HTTPS server.
pub static HTTPS: HttpsService = HttpsService {
    name: "colyseus",
    cert_names,
    is_host: config::is_host,
    handle,
    upgrade: Some(ws::serve_tls),
    plain_upgrade: Some(ws::serve_plain),
    reads_root_early: wanted,
};

/// DNS redirection for Colyseus Cloud/Tunnel and configured custom hosts.
pub static DNS: DnsService = DnsService {
    layer: "colyseus",
    is_host: config::is_host,
    redirect,
};

/// Whether the Colyseus stand-in should activate early for this game.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("colyseus")
        || crate::config::modes::official("colyseus")
    {
        return false;
    }
    match HookConfig::global().sdk.colyseus {
        Some(false) => false,
        Some(true) => true,
        None => !config::custom_hosts().is_empty() || config::sdk_detected(),
    }
}

/// Redirects Colyseus hosts to PeerParty's local loopback HTTPS/WSS server.
pub fn redirect(host: &str) -> Option<String> {
    if !crate::net::enabled()
        || crate::net::skip("colyseus")
        || crate::config::modes::official("colyseus")
        || HookConfig::global().sdk.colyseus == Some(false)
        || !config::is_host(host)
    {
        return None;
    }
    let ip = crate::https::server()?;
    ws::ensure_pump();
    Some(ip.to_string())
}

/// Answers Colyseus HTTP/HTTPS matchmaking requests on PeerParty's local HTTPS server.
pub fn handle(req: &Request) -> HttpResponse {
    if req.body.len() > MAX_HTTP_BODY {
        return HttpResponse::json(413, protocol::error_json(413, "request body too large"));
    }
    if protocol::is_refused_path(&req.path) {
        return HttpResponse::json(
            403,
            protocol::error_json(
                protocol::ERR_MATCHMAKE_UNAUTHORIZED,
                "store, billing, purchase, entitlement, and admin endpoints are disabled in local play",
            ),
        );
    }

    let method = req.method.to_ascii_uppercase();
    let clean = req.path.split('?').next().unwrap_or(&req.path);
    let body = std::str::from_utf8(&req.body).unwrap_or("");

    if clean == "/matchmake" || clean.starts_with("/matchmake/") {
        let resp = if method == "OPTIONS" {
            crate::log!("colyseus OPTIONS {clean} -> 204");
            HttpResponse::empty(204)
        } else {
            let (code, resp) = rooms::handle_matchmake(&method, clean, body);
            crate::log!("colyseus {method} {clean} -> {code}");
            HttpResponse::json(code, resp)
        };
        return resp
            .with_header("Access-Control-Allow-Origin", "*")
            .with_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
            .with_header(
                "Access-Control-Allow-Headers",
                "Content-Type, Authorization",
            );
    }
    if method == "GET" && (clean == "/" || clean == "/health") {
        return HttpResponse::json(
            200,
            crate::util::json::Json::obj(vec![("status", crate::util::json::Json::str("ok"))])
                .to_string(),
        );
    }
    HttpResponse::json(404, protocol::error_json(404, "endpoint not found"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::json::Json;

    fn make_req(method: &str, path: &str, body: &str) -> Request {
        Request {
            method: method.to_string(),
            path: path.to_string(),
            headers: vec![("Host".to_string(), "us-east.colyseus.cloud".to_string())],
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn matchmake_lifecycle_and_reconnect_work() {
        let opts = handle(&make_req(
            "OPTIONS",
            "/matchmake/joinOrCreate/battle_room",
            "",
        ));
        assert_eq!(opts.status, 204);
        assert!(opts.body.is_empty());
        assert_eq!(opts.header("Access-Control-Allow-Origin"), Some("*"));

        let r1 = handle(&make_req(
            "POST",
            "/matchmake/joinOrCreate/battle_room",
            r#"{"maxClients":4,"metadata":{"mode":"coop"}}"#,
        ));
        assert_eq!(r1.status, 200);
        assert_eq!(r1.header("Access-Control-Allow-Origin"), Some("*"));
        assert_eq!(
            r1.header("Access-Control-Allow-Methods"),
            Some("GET, POST, OPTIONS")
        );
        assert_eq!(
            r1.header("Access-Control-Allow-Headers"),
            Some("Content-Type, Authorization")
        );
        let j1 = Json::parse(r1.body_str()).expect("seat json");
        let rid = j1.get_str("roomId").map(String::from).expect("roomId");
        let tok = j1
            .get_str("reconnectionToken")
            .map(String::from)
            .expect("reconnectionToken");
        assert_eq!(j1.get_str("name"), Some("battle_room"));
        assert_eq!(j1.get_str("processId"), Some(rooms::PROCESS_ID));

        let lr = handle(&make_req("GET", "/matchmake/battle_room", ""));
        assert_eq!(lr.status, 200);
        assert!(lr.body_str().contains(&rid));

        let jr = handle(&make_req("POST", "/matchmake/join/battle_room", "{}"));
        assert_eq!(jr.status, 200);
        assert_eq!(
            Json::parse(jr.body_str()).and_then(|v| v.get_str("roomId").map(String::from)),
            Some(rid.clone())
        );

        let br = handle(&make_req(
            "POST",
            &format!("/matchmake/joinById/{rid}"),
            "{}",
        ));
        assert_eq!(br.status, 200);

        let rr = handle(&make_req(
            "POST",
            &format!("/matchmake/reconnect/{rid}"),
            &format!(r#"{{"reconnectionToken":"{tok}"}}"#),
        ));
        assert_eq!(rr.status, 200);
        assert_eq!(
            Json::parse(rr.body_str())
                .and_then(|v| v.get_str("reconnectionToken").map(String::from)),
            Some(tok)
        );
    }

    #[test]
    fn refuses_commerce_and_admin_endpoints() {
        for path in [
            "/admin/rooms",
            "/store/catalog",
            "/billing/checkout",
            "/wallet",
            "/purchases/verify",
            "/entitlements",
        ] {
            let resp = handle(&make_req("POST", path, "{}"));
            assert_eq!(resp.status, 403, "expected 403 for {path}");
        }
    }
}
