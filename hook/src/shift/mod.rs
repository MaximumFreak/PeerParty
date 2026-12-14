//! A local stand-in for Gearbox Software's SHiFT / Spark online services
//! (`*.services.gearboxsoftware.com`), for games played over PeerParty's LAN.
//!
//! In a game started through PeerParty, lookups of `*.services.gearboxsoftware.com` resolve
//! to this process's local HTTPS server (`127.80.x.y:443`), whose certificate lists
//! `*.services.gearboxsoftware.com` and is exposed through PeerParty's in-process ROOT
//! store view (`reads_root_early`) so statically linked TLS stacks that read Windows' ROOT
//! store at startup trust it without modifying the OS certificate store.
//!
//! - `discovery.rs`: service discovery (`/v2/client/{platform}/{store}/{title}/...`) and
//!   empty hotfix/CDN config responses, pointing downstream services back at
//!   `*.services.gearboxsoftware.com` so follow-up calls stay local.
//! - `account.rs`: local sign-in tokens, deterministic SHiFT IDs derived from PeerParty's
//!   LAN `PeerId`, player profiles, and friends backed by connected LAN peers.
//! - `session.rs`: LAN-backed sessions/lobbies (`NS = "shift"`), presence, and fast
//!   telemetry sinks.
//! - `whisper.rs`: HTTP notification polling and RFC 6455 WebSocket upgrade support.
//! - `trace.rs`: redacted diagnostic logging so field logs capture every endpoint, header
//!   shape, and payload structure without recording secrets or tokens.
//!
//! Store, entitlement, DLC, purchase, and code-redemption routes never unlock content:
//! read queries return empty collections, and writes/redemptions fail fast as unavailable.
//! Any unrecognised route logs a `gap: shift ...` line and fails fast with 404 so games
//! don't hang waiting on unimplemented endpoints.
//!
//! `PEERPARTY_SHIFT=0`, `PEERPARTY_SKIP=shift`, or `PEERPARTY_MODE_SHIFT=official` leaves
//! the game on Gearbox's own servers. `PEERPARTY_SHIFT_TRACE=1` (or `PEERPARTY_HTTP_TRACE=1`)
//! logs redacted request and response payloads for every call.

pub(crate) mod account;
pub(crate) mod discovery;
pub(crate) mod session;
pub(crate) mod trace;
pub(crate) mod whisper;

use std::sync::atomic::{AtomicBool, Ordering};

use crate::https::Request;
use crate::log;
use crate::util::json::Json;

pub const HOST_SUFFIX: &str = ".services.gearboxsoftware.com";
pub const HOST_EXACT: &str = "services.gearboxsoftware.com";

/// Gearbox SHiFT on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "shift",
    cert_names: || {
        vec![
            "*.services.gearboxsoftware.com",
            "services.gearboxsoftware.com",
        ]
    },
    is_host,
    handle,
    upgrade: Some(whisper::serve),
    // Unreal Engine's FSslCertificateManager reads Windows' ROOT store at startup before
    // the game's first SHiFT DNS lookup.
    reads_root_early: wanted,
};

/// Lookups of Gearbox SHiFT service hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "shift",
    is_host,
    redirect,
};

/// Classified Gearbox SHiFT service subdomain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subdomain {
    Discovery,
    Account,
    Odyssey,
    Whisper,
    Chat,
    Presence,
    Lobby,
    Matchmaking,
    Maw,
    Cdn,
    Mercury,
    Spark,
    Other,
}

/// Normalises a `Host` header or hostname (strips `:port`, trailing `.`, lowercases).
pub(crate) fn normalize_host(host: &str) -> String {
    host.split(':')
        .next()
        .unwrap_or_default()
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Whether `host` is a Gearbox SHiFT backend host (`*.services.gearboxsoftware.com`).
/// User-facing web portals (`shift.gearboxsoftware.com`, `www.gearboxsoftware.com`) are
/// intentionally excluded.
pub fn is_host(host: &str) -> bool {
    let h = normalize_host(host);
    if h.is_empty() || h.len() > 253 || h.contains("..") || h.bytes().any(|b| b.is_ascii_control())
    {
        return false;
    }
    if h == HOST_EXACT {
        return true;
    }
    let Some(prefix) = h.strip_suffix(HOST_SUFFIX) else {
        return false;
    };
    !prefix.is_empty() && !prefix.starts_with('.') && !prefix.ends_with('.')
}

/// Classifies a Gearbox SHiFT hostname by its leading subdomain label.
pub fn subdomain_of(host: &str) -> Subdomain {
    let h = normalize_host(host);
    let label = h
        .strip_suffix(HOST_SUFFIX)
        .and_then(|p| p.split('.').next())
        .unwrap_or_default();
    match label {
        "discovery" => Subdomain::Discovery,
        "account" | "accounts" | "auth" => Subdomain::Account,
        "odyssey" => Subdomain::Odyssey,
        "whisper" => Subdomain::Whisper,
        "chat" => Subdomain::Chat,
        "presence" => Subdomain::Presence,
        "lobby" | "lobbies" => Subdomain::Lobby,
        "matchmaking" | "mm" => Subdomain::Matchmaking,
        "maw" | "telemetry" => Subdomain::Maw,
        "cdn" => Subdomain::Cdn,
        "mercury" => Subdomain::Mercury,
        "spark" | "sparktms" => Subdomain::Spark,
        _ => Subdomain::Other,
    }
}

/// Whether the SHiFT stand-in is enabled for this run.
pub fn wanted() -> bool {
    crate::net::enabled()
        && !crate::net::skip("shift")
        && crate::config::HookConfig::global().shift != Some(false)
        && !crate::config::modes::official("shift")
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the game has already reached for a SHiFT host and been redirected here.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

#[cfg(test)]
pub fn set_active() {
    ACTIVE.store(true, Ordering::Relaxed);
}

/// Redirects lookups of `*.services.gearboxsoftware.com` to PeerParty's local HTTPS server.
pub fn redirect(host: &str) -> Option<String> {
    if !is_host(host) || !wanted() {
        return None;
    }
    let h = normalize_host(host);
    let ip = crate::https::server()?;
    ACTIVE.store(true, Ordering::Relaxed);
    crate::log::throttled_key(("shift redirect", &h), 2, |n| {
        log!("shift dns: {h} -> {ip} (PeerParty's SHiFT service) n={n}");
    });
    Some(ip.to_string())
}

/// Store, DLC, entitlement, purchase, and code-redemption path fragments.
/// Reads return empty collections (granting nothing); writes fail fast as unavailable.
const STORE_FRAGMENTS: &[&str] = &[
    "/entitlement",
    "/license",
    "/licence",
    "/dlc",
    "/purchase",
    "/store",
    "/redemption",
    "/redeem",
    "/reward",
    "/coupon",
    "/voucher",
    "/offer",
    "/catalog",
    "/wallet",
    "/currency",
    "/grant",
    "/inventory",
    "/codes",
    "/code/",
    "/keys",
    "/key/",
];

fn is_store_path(path_lower: &str) -> bool {
    STORE_FRAGMENTS.iter().any(|f| path_lower.contains(f))
}

fn handle_store(req: &Request, path_lower: &str) -> Option<(&'static str, u16, String)> {
    if !is_store_path(path_lower) {
        return None;
    }
    if req.method.eq_ignore_ascii_case("GET") || req.method.eq_ignore_ascii_case("HEAD") {
        let body = Json::obj(vec![
            ("status", Json::str("ok")),
            ("entitlements", Json::Arr(Vec::new())),
            ("items", Json::Arr(Vec::new())),
            ("rewards", Json::Arr(Vec::new())),
            ("licenses", Json::Arr(Vec::new())),
            ("offers", Json::Arr(Vec::new())),
            ("codes", Json::Arr(Vec::new())),
            ("keys", Json::Arr(Vec::new())),
        ])
        .to_string();
        Some(("store.empty", 200, body))
    } else {
        let body = Json::obj(vec![
            ("error", Json::str("store_unavailable")),
            ("code", Json::str("store_unavailable")),
            (
                "message",
                Json::str(
                    "Store, entitlement, and code redemption calls stay with the official service",
                ),
            ),
        ])
        .to_string();
        Some(("store.refused", 503, body))
    }
}

/// Handles one HTTP/1.1 request routed to PeerParty's SHiFT stand-in.
pub fn handle(req: &Request) -> (u16, String) {
    let host = req
        .header("Host")
        .map(normalize_host)
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| HOST_EXACT.to_string());
    let sub = subdomain_of(&host);
    let path_only = req.path.split('?').next().unwrap_or(req.path.as_str());
    let path_lower = path_only.to_ascii_lowercase();
    let shape = trace::path_shape(&req.path);
    let method = req.method.as_str();

    let handled = handle_store(req, &path_lower)
        .or_else(|| discovery::handle(sub, req, path_only))
        .or_else(|| session::handle(sub, req, path_only))
        .or_else(|| whisper::handle_http(sub, req, path_only))
        .or_else(|| account::handle(sub, req, path_only));

    match handled {
        Some((handler, status, body)) => {
            if trace::enabled() {
                log!(
                    "shift-trace {method} https://{host}{} -> {status} ({handler}) hdrs=[{}] req={} resp={}",
                    trace::redact_path(&req.path),
                    trace::safe_headers(req),
                    trace::redact_body(&req.body, trace::TRACE_BODY_MAX),
                    trace::redact_body(body.as_bytes(), trace::TRACE_BODY_MAX),
                );
            } else {
                crate::log::throttled_key(("shift hit", method, &host, &shape, handler), 4, |n| {
                    log!("shift {method} https://{host}{shape} -> {status} ({handler}) n={n}");
                });
            }
            (status, body)
        }
        None => {
            let max = if trace::enabled() {
                trace::TRACE_BODY_MAX
            } else {
                trace::GAP_BODY_MAX
            };
            crate::log::throttled_key(("shift gap", method, &host, &shape), 4, |n| {
                log!(
                    "gap: shift {method} https://{host}{} hdrs=[{}] body={} n={n}",
                    trace::redact_path(&req.path),
                    trace::safe_headers(req),
                    trace::redact_body(&req.body, max),
                );
            });
            let body = Json::obj(vec![
                ("error", Json::str("not_implemented")),
                ("code", Json::str("not_implemented")),
                (
                    "message",
                    Json::str("Unimplemented Gearbox SHiFT route in PeerParty"),
                ),
            ])
            .to_string();
            (404, body)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_shift_service_hosts_only() {
        assert!(is_host("discovery.services.gearboxsoftware.com"));
        assert!(is_host("ACCOUNT.SERVICES.GEARBOXSOFTWARE.COM:443"));
        assert!(is_host("whisper.services.gearboxsoftware.com."));
        assert!(is_host("services.gearboxsoftware.com"));
        assert!(!is_host("shift.gearboxsoftware.com"));
        assert!(!is_host("www.gearboxsoftware.com"));
        assert!(!is_host(".services.gearboxsoftware.com"));
        assert!(!is_host("a..services.gearboxsoftware.com"));
        assert!(!is_host("services.gearboxsoftware.com.example.com"));
    }

    #[test]
    fn classifies_known_subdomains() {
        assert_eq!(
            subdomain_of("discovery.services.gearboxsoftware.com"),
            Subdomain::Discovery
        );
        assert_eq!(
            subdomain_of("account.services.gearboxsoftware.com:443"),
            Subdomain::Account
        );
        assert_eq!(
            subdomain_of("odyssey.services.gearboxsoftware.com"),
            Subdomain::Odyssey
        );
        assert_eq!(
            subdomain_of("whisper.services.gearboxsoftware.com"),
            Subdomain::Whisper
        );
        assert_eq!(
            subdomain_of("maw.services.gearboxsoftware.com"),
            Subdomain::Maw
        );
        assert_eq!(
            subdomain_of("unknown.services.gearboxsoftware.com"),
            Subdomain::Other
        );
    }

    #[test]
    fn store_and_entitlement_calls_never_grant_content() {
        let get_ent = Request {
            method: "GET".into(),
            path: "/v2/entitlements".into(),
            headers: vec![("Host".into(), "account.services.gearboxsoftware.com".into())],
            body: Vec::new(),
        };
        let (status, body) = handle(&get_ent);
        assert_eq!(status, 200);
        let parsed = Json::parse(&body).expect("json");
        assert_eq!(parsed.get("entitlements"), &Json::Arr(Vec::new()));

        let post_redeem = Request {
            method: "POST".into(),
            path: "/v2/codes/redeem".into(),
            headers: vec![("Host".into(), "account.services.gearboxsoftware.com".into())],
            body: br#"{"code":"AAAAA-BBBBB-CCCCC-DDDDD-EEEEE"}"#.to_vec(),
        };
        let (status, body) = handle(&post_redeem);
        assert_eq!(status, 503);
        let parsed = Json::parse(&body).expect("json");
        assert_eq!(parsed.get("error").as_str(), Some("store_unavailable"));
    }

    #[test]
    fn unknown_route_fails_fast_with_404() {
        set_active();
        assert!(active());
        let req = Request {
            method: "POST".into(),
            path: "/v9/mystery/endpoint".into(),
            headers: vec![("Host".into(), "other.services.gearboxsoftware.com".into())],
            body: br#"{"foo":"bar","token":"secret"}"#.to_vec(),
        };
        let (status, body) = handle(&req);
        assert_eq!(status, 404);
        let parsed = Json::parse(&body).expect("json");
        assert_eq!(parsed.get("error").as_str(), Some("not_implemented"));
    }
}
