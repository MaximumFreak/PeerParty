//! Beamable local LAN stand-in.
//!
//! Answers Beamable REST + WebSocket (`api.beamable.com`, `*.beamable.com`, and
//! configured custom hosts) for Authentication & Accounts, Sessions, Realm Defaults,
//! Notifications WebSocket (`wss://<host>/connect`), Lobbies, Matchmaking, Parties,
//! Presence, Social/Friends, ChatV2, Player Stats, and Cloud Saving over PeerParty's
//! LAN engine. Commerce, payment, store, purchase, and entitlement endpoints are
//! refused (`LEGAL.md`).

pub(crate) mod auth;
pub(crate) mod config;
pub(crate) mod lobbies;
pub(crate) mod social;
pub(crate) mod storage;
pub(crate) mod ws;

use crate::config::HookConfig;
use crate::https::{HttpResponse, HttpsService, Request};
use crate::net::dns::DnsService;
use crate::util::json::Json;

/// PeerParty LAN lobby namespaces for Beamable lobbies, matchmaking, and parties.
pub const LOBBY_NS: &str = "beamable.lobby";
pub const MATCH_NS: &str = "beamable.match";
pub const PARTY_NS: &str = "beamable.party";

/// PeerParty LAN P2P socket names for Beamable realtime messages.
pub const INVITE_SOCK: &str = "beamable:invite";
pub const CHAT_SOCK: &str = "beamable:chat";
pub const SIG_SOCK: &str = "beamable:sig";

/// Maximum accepted JSON HTTP request body size (2 MiB).
const MAX_HTTP_BODY: usize = 2 * 1024 * 1024;
/// Maximum accepted cloudsave blob upload size (16 MiB).
const MAX_BLOB_BODY: usize = 16 * 1024 * 1024;

/// Wildcard SANs covering Beamable Cloud (`*.beamable.com`, `beamable.com`) plus any
/// custom hosts configured via `PEERPARTY_BEAMABLE_HOSTS` or `config.json`.
fn cert_names() -> Vec<&'static str> {
    let mut names = vec![
        "beamable.com",
        "*.beamable.com",
        "api.beamable.com",
        "staging-api.beamable.com",
        "dev-api.beamable.com",
    ];
    for host in config::custom_hosts() {
        if !names.contains(&host.as_str()) {
            names.push(host.as_str());
        }
    }
    names
}

/// Beamable HTTP + WebSocket service on PeerParty's local HTTPS server.
pub static HTTPS: HttpsService = HttpsService {
    name: "beamable",
    cert_names,
    is_host: config::is_host,
    handle,
    upgrade: Some(ws::serve_tls),
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// DNS redirection for Beamable Cloud and configured custom hosts.
pub static DNS: DnsService = DnsService {
    layer: "beamable",
    is_host: config::is_host,
    redirect,
};

/// Whether the Beamable stand-in should activate early for this game.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("beamable")
        || crate::config::modes::official("beamable")
    {
        return false;
    }
    match HookConfig::global().sdk.beamable {
        Some(false) => false,
        Some(true) => true,
        None => !config::custom_hosts().is_empty() || config::sdk_detected(),
    }
}

/// Redirects Beamable hosts to PeerParty's local loopback HTTPS/WSS server.
pub fn redirect(host: &str) -> Option<String> {
    if !crate::net::enabled()
        || crate::net::skip("beamable")
        || crate::config::modes::official("beamable")
        || HookConfig::global().sdk.beamable == Some(false)
        || !config::is_host(host)
    {
        return None;
    }
    let ip = crate::https::server()?;
    ws::ensure_pump();
    Some(ip.to_string())
}

/// Dispatches a Beamable REST request and returns `(http_status, json_body)`.
pub fn dispatch(
    method: &str,
    path: &str,
    body: &str,
    host: &str,
    scope_header: Option<&str>,
) -> (u16, String) {
    let clean = path.split('?').next().unwrap_or(path);
    let clean_trim = clean.trim_end_matches('/');

    // Always refuse commerce, payments, purchases, stores, and entitlements first.
    if auth::is_commerce_or_payment_path(clean) {
        return (
            403,
            auth::error_json(
                403,
                "ERR_COMMERCE_REFUSED",
                "commerce, payment, and entitlement endpoints are disabled in local LAN play",
            ),
        );
    }

    if clean_trim == "/health" || clean_trim == "/basic/health" || clean_trim.is_empty() {
        return (
            200,
            Json::obj(vec![("status", Json::str("ok"))]).to_string(),
        );
    }

    if clean.starts_with("/api/auth/") || clean.starts_with("/basic/auth/") {
        return auth::handle_auth(method, path, body, scope_header);
    }
    if clean.starts_with("/basic/accounts/") || clean.starts_with("/object/accounts/") {
        return auth::handle_accounts(method, path, body);
    }
    if clean.starts_with("/basic/session") {
        return auth::handle_session(method, path, body);
    }
    if clean == "/basic/realms/client/defaults"
        || clean == "/basic/realms/config"
        || (clean.starts_with("/api/customers/") && clean.ends_with("/client-defaults"))
    {
        return auth::handle_realm_defaults(host);
    }
    if clean.starts_with("/basic/notification") {
        return auth::handle_notification(method, path, body);
    }
    if clean == "/api/mailbox/publish" {
        return auth::handle_notification("POST", "/basic/notification/custom", body);
    }
    if clean.starts_with("/api/lobbies")
        || (clean.starts_with("/api/players/") && clean_trim.ends_with("/lobbies"))
    {
        return lobbies::handle_lobbies(method, path, body);
    }
    if clean.starts_with("/api/matchmaking/")
        || (clean.starts_with("/api/players/") && clean.contains("/matchmaking/"))
    {
        return lobbies::handle_matchmaking(method, path, body);
    }
    if clean.starts_with("/api/parties")
        || (clean.starts_with("/api/players/")
            && (clean.contains("/parties")
                || clean.ends_with("/party-invites")
                || clean.ends_with("/party/invites")))
    {
        return social::handle_parties(method, path, body);
    }
    if clean.starts_with("/api/presence/")
        || (clean.starts_with("/api/players/") && clean.contains("/presence"))
    {
        return social::handle_presence(method, path, body);
    }
    if clean.starts_with("/basic/social") {
        return social::handle_social(method, path, body);
    }
    if clean.starts_with("/object/chatV2/") || clean.starts_with("/object/chatv2/") {
        return social::handle_chat(method, path, body);
    }
    if clean.starts_with("/object/stats/") || clean.starts_with("/basic/stats/") {
        return storage::handle_stats(method, path, body);
    }
    if clean.starts_with("/basic/cloudsaving") {
        return storage::handle_cloudsaving(method, path, body, host);
    }
    if clean.starts_with("/basic/content/")
        || clean.starts_with("/basic/announcements")
        || clean.starts_with("/object/announcements")
        || clean.starts_with("/basic/mail")
        || clean.starts_with("/object/mail")
        || clean.starts_with("/basic/leaderboards")
        || clean.starts_with("/object/leaderboards")
        || clean.starts_with("/basic/events")
        || clean.starts_with("/object/events")
        || clean.starts_with("/object/event-players")
        || clean.starts_with("/basic/inventory")
        || clean.starts_with("/object/inventory")
    {
        return storage::handle_liveops_stub(method, path);
    }

    (
        404,
        auth::error_json(404, "ERR_NOT_FOUND", "beamable endpoint not found"),
    )
}

fn scope_header(req: &Request) -> Option<&str> {
    req.header("x-beam-scope")
        .or_else(|| req.header("x-de-scope"))
}

/// Top-level HTTPS handler registered on PeerParty's local TLS server.
fn handle(req: &Request) -> HttpResponse {
    ws::ensure_pump();

    // Local presigned cloudsave blob upload/download route.
    let clean = req.path.split('?').next().unwrap_or(&req.path);
    if let Some(key) = clean.strip_prefix("/pp-cloudsave/") {
        if req.body.len() > MAX_BLOB_BODY {
            return HttpResponse::json(
                413,
                auth::error_json(413, "ERR_TOO_LARGE", "cloudsave blob exceeds limit"),
            );
        }
        let (status, bytes) = storage::handle_cloudsave_blob(&req.method, key, &req.body);
        if status == 200 && req.method == "GET" {
            return HttpResponse::binary(200, "application/octet-stream", bytes);
        }
        return HttpResponse::json(status, String::from_utf8_lossy(&bytes).into_owned());
    }

    if req.body.len() > MAX_HTTP_BODY {
        return HttpResponse::json(
            413,
            auth::error_json(413, "ERR_TOO_LARGE", "request body exceeds limit"),
        );
    }

    let body = std::str::from_utf8(&req.body).unwrap_or("");
    let host = req.header("host").unwrap_or("api.beamable.com");
    dispatch(&req.method, &req.path, body, host, scope_header(req)).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_commerce_and_routes_core_endpoints() {
        let (c1, _) = dispatch(
            "POST",
            "/basic/payments/steam/purchase/begin",
            "{}",
            "api.beamable.com",
            None,
        );
        assert_eq!(c1, 403);

        let (c2, b2) = dispatch(
            "POST",
            "/api/auth/tokens/guest",
            "{}",
            "api.beamable.com",
            Some("100.DE_LAN"),
        );
        assert_eq!(c2, 200);
        assert!(
            Json::parse(&b2)
                .expect("json")
                .get_str("accessToken")
                .is_some()
        );

        let (c3, b3) = dispatch(
            "GET",
            "/basic/realms/client/defaults",
            "",
            "api.beamable.com",
            None,
        );
        assert_eq!(c3, 200);
        assert_eq!(
            Json::parse(&b3)
                .expect("json")
                .get("websocketConfig")
                .get_str("provider"),
            Some("beamable")
        );

        let (c4, b4) = dispatch(
            "GET",
            "/object/accounts/12345",
            "",
            "api.beamable.com",
            None,
        );
        assert_eq!(c4, 200);
        assert!(Json::parse(&b4).expect("json").get("id").as_i64().is_some());

        let (c5, b5) = dispatch(
            "GET",
            "/api/players/12345/party/invites",
            "",
            "api.beamable.com",
            None,
        );
        assert_eq!(c5, 200);
        assert!(matches!(
            Json::parse(&b5).expect("json").get("invitations"),
            Json::Arr(_)
        ));
    }

    #[test]
    fn scope_header_prefers_x_beam_scope_and_falls_back_to_x_de_scope() {
        let legacy = Request {
            method: "POST".into(),
            path: "/basic/auth/token".into(),
            headers: vec![("X-DE-SCOPE".into(), "42.DE_LEGACY".into())],
            body: Vec::new(),
        };
        assert_eq!(scope_header(&legacy), Some("42.DE_LEGACY"));

        let both = Request {
            method: "POST".into(),
            path: "/basic/auth/token".into(),
            headers: vec![
                ("X-DE-SCOPE".into(), "42.DE_LEGACY".into()),
                ("X-BEAM-SCOPE".into(), "99.DE_NEW".into()),
            ],
            body: Vec::new(),
        };
        assert_eq!(scope_header(&both), Some("99.DE_NEW"));
    }
}
