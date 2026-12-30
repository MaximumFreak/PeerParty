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
pub mod discovery;
pub mod session;
pub mod trace;
pub mod whisper;
pub mod xmpp;

use std::sync::atomic::{AtomicBool, Ordering};

use crate::host::Request;
use crate::log;
use crate::util::json::Json;

/// Domain suffix for Gearbox SHiFT service hosts (`*.services.gearboxsoftware.com`).
pub const HOST_SUFFIX: &str = ".services.gearboxsoftware.com";
/// Apex domain for Gearbox SHiFT service hosts.
pub const HOST_EXACT: &str = "services.gearboxsoftware.com";
/// Legacy domain suffix for Gearbox SHiFT service hosts (`*.services.gearbox.com`).
pub const HOST_SUFFIX_GBX: &str = ".services.gearbox.com";
/// Legacy apex domain for Gearbox SHiFT service hosts.
pub const HOST_EXACT_GBX: &str = "services.gearbox.com";

/// Classified Gearbox SHiFT service subdomain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subdomain {
    /// Service discovery endpoint.
    Discovery,
    /// Account, auth, and identity endpoints.
    Account,
    /// Fellowship social service.
    Fellowship,
    /// Hermes/Shindig messaging service.
    Hermes,
    /// Odyssey service endpoint.
    Odyssey,
    /// Whisper notification and WebSocket service.
    Whisper,
    /// Chat/Hyena service endpoint.
    Chat,
    /// Presence service endpoint.
    Presence,
    /// Lobby service endpoint.
    Lobby,
    /// Matchmaking service endpoint.
    Matchmaking,
    /// Portunus service endpoint.
    Portunus,
    /// Tribe service endpoint.
    Tribe,
    /// News feed endpoint.
    News,
    /// Zeppelin/QoS endpoint.
    Zeppelin,
    /// Caliber service endpoint.
    Caliber,
    /// Maw/telemetry/Leviathan endpoint.
    Maw,
    /// CDN endpoint.
    Cdn,
    /// Mercury service endpoint.
    Mercury,
    /// Spark/TMS service endpoint.
    Spark,
    /// Unclassified SHiFT subdomain.
    Other,
}

/// Normalises a `Host` header or hostname (strips `:port`, trailing `.`, lowercases).
pub(crate) use crate::util::baas::normalize_host;

/// Whether `host` is a Gearbox SHiFT backend host (`*.services.gearboxsoftware.com` or
/// `*.services.gearbox.com`). User-facing web portals (`shift.gearboxsoftware.com`,
/// `www.gearboxsoftware.com`, `www.gearbox.com`) are intentionally excluded.
pub fn is_host(host: &str) -> bool {
    is_normalized_host(&normalize_host(host))
}

fn is_normalized_host(h: &str) -> bool {
    if h.is_empty() || h.len() > 253 || h.contains("..") || h.bytes().any(|b| b.is_ascii_control())
    {
        return false;
    }
    if h == HOST_EXACT || h == HOST_EXACT_GBX {
        return true;
    }
    let prefix = h
        .strip_suffix(HOST_SUFFIX)
        .or_else(|| h.strip_suffix(HOST_SUFFIX_GBX));
    let Some(prefix) = prefix else {
        return false;
    };
    !prefix.is_empty() && !prefix.starts_with('.') && !prefix.ends_with('.')
}

/// Strips a trailing environment suffix (`-prod`, `-int`, `-stage`, `-dev`, `-qa`) from a
/// leading service hostname label (e.g., `discovery-prod` -> `discovery`).
fn strip_env_suffix(label: &str) -> &str {
    for suffix in [
        "-prod",
        "-production",
        "-int",
        "-stage",
        "-staging",
        "-dev",
        "-qa",
    ] {
        if let Some(base) = label.strip_suffix(suffix)
            && !base.is_empty()
        {
            return base;
        }
    }
    label
}

/// Classifies a Gearbox SHiFT hostname by its leading subdomain label.
pub fn subdomain_of(host: &str) -> Subdomain {
    let h = normalize_host(host);
    let raw_label = h
        .strip_suffix(HOST_SUFFIX)
        .or_else(|| h.strip_suffix(HOST_SUFFIX_GBX))
        .and_then(|p| p.split('.').next())
        .unwrap_or_default();
    let label = strip_env_suffix(raw_label);
    match label {
        "discovery" => Subdomain::Discovery,
        "account" | "accounts" | "auth" | "archway" | "monarchy" | "verify" => Subdomain::Account,
        "fellowship" => Subdomain::Fellowship,
        "hermes" | "shindig" => Subdomain::Hermes,
        "odyssey" => Subdomain::Odyssey,
        "whisper" => Subdomain::Whisper,
        "chat" | "hyena" => Subdomain::Chat,
        "presence" => Subdomain::Presence,
        "lobby" | "lobbies" => Subdomain::Lobby,
        "matchmaking" | "mm" | "cupid" => Subdomain::Matchmaking,
        "portunus" => Subdomain::Portunus,
        "tribe" => Subdomain::Tribe,
        "news" => Subdomain::News,
        "zeppelin" | "qos" => Subdomain::Zeppelin,
        "caliber" => Subdomain::Caliber,
        "maw" | "telemetry" | "leviathan" => Subdomain::Maw,
        "cdn" => Subdomain::Cdn,
        "mercury" => Subdomain::Mercury,
        "spark" | "sparktms" => Subdomain::Spark,
        _ => Subdomain::Other,
    }
}

/// Whether the SHiFT stand-in is enabled for this run.
pub fn wanted() -> bool {
    crate::host::net::enabled()
        && !crate::host::net::skip("shift")
        && crate::config::HookConfig::global().sdk.shift != Some(false)
        && !crate::host::modes::official("shift")
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the game has already reached for a SHiFT host and been redirected here.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Marks the SHiFT stand-in as active (tests only).
#[cfg(test)]
pub fn set_active() {
    ACTIVE.store(true, Ordering::Relaxed);
}

/// Redirects lookups of `*.services.gearboxsoftware.com` to PeerParty's local HTTPS server.
pub fn redirect(host: &str) -> Option<String> {
    let h = normalize_host(host);
    if !is_normalized_host(&h) || !wanted() {
        return None;
    }
    let ip = crate::host::https::server()?;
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
            ("user_offers", Json::Arr(Vec::new())),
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

/// Formats the current UTC wall clock as an RFC 7231 IMF-fixdate string for `Date:` headers.
pub(crate) fn http_date_now() -> String {
    let secs = crate::util::time::unix_now().max(0) as u64;
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    let hour = tod / 3600;
    let min = (tod % 3600) / 60;
    let sec = tod % 60;
    // Civil date from Unix days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let dow = (days + 4).rem_euclid(7) as usize;
    const DOW: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MON: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        DOW.get(dow).copied().unwrap_or("Thu"),
        d,
        MON.get((m as usize).saturating_sub(1).min(11))
            .copied()
            .unwrap_or("Jan"),
        year,
        hour,
        min,
        sec
    )
}

/// Handles one HTTP/1.1 request routed to PeerParty's SHiFT stand-in.
pub fn handle(req: &Request) -> crate::host::https::server::HttpResponse {
    use crate::host::https::server::HttpResponse;
    let date = http_date_now();
    let host = req
        .header("Host")
        .map(normalize_host)
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| HOST_EXACT.to_string());
    let sub = subdomain_of(&host);
    let path_only = req.path.split('?').next().unwrap_or(req.path.as_str());
    let (normalized_path, saw_nul) = crate::util::http::normalize_refusal_path(path_only);
    let shape = trace::path_shape(&req.path);
    let method = req.method.as_str();

    let handled = if saw_nul {
        Some((
            "invalid.nul",
            HttpResponse::from((400u16, r#"{"error":"invalid_path"}"#.to_string())),
        ))
    } else {
        handle_store(req, &normalized_path)
            .map(|(h, s, b)| (h, HttpResponse::from((s, b))))
            .or_else(|| discovery::handle(sub, req, &normalized_path))
            .or_else(|| {
                session::handle(sub, req, &normalized_path)
                    .map(|(h, s, b)| (h, HttpResponse::from((s, b))))
            })
            .or_else(|| {
                whisper::handle_http(sub, req, &normalized_path)
                    .map(|(h, s, b)| (h, HttpResponse::from((s, b))))
            })
            .or_else(|| {
                account::handle(sub, req, &normalized_path)
                    .map(|(h, s, b)| (h, HttpResponse::from((s, b))))
            })
    };

    let resp = match handled {
        Some((handler, resp)) => {
            let status = resp.status;
            if trace::enabled() {
                log!(
                    "shift-trace {method} https://{host}{} -> {status} ({handler}) hdrs=[{}] req={} resp={}",
                    trace::redact_path(&req.path),
                    trace::safe_headers(req),
                    trace::redact_body(&req.body, trace::TRACE_BODY_MAX),
                    trace::redact_body(&resp.body, trace::TRACE_BODY_MAX),
                );
            } else {
                crate::log::throttled_key(("shift hit", method, &host, &shape, handler), 4, |n| {
                    log!("shift {method} https://{host}{shape} -> {status} ({handler}) n={n}");
                });
            }
            resp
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
            HttpResponse::json(404, body)
        }
    };
    resp.with_header("Date", date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_shift_service_hosts_only() {
        assert!(is_host("discovery.services.gearboxsoftware.com"));
        assert!(is_host("discovery-prod.services.gearboxsoftware.com"));
        assert!(is_host("ACCOUNT.SERVICES.GEARBOXSOFTWARE.COM:443"));
        assert!(is_host("whisper.services.gearboxsoftware.com."));
        assert!(is_host("services.gearboxsoftware.com"));
        assert!(is_host("archway.shift.services.gearbox.com"));
        assert!(is_host("maw.data.shift.services.gearbox.com"));
        assert!(is_host("services.gearbox.com"));
        assert!(!is_host("shift.gearboxsoftware.com"));
        assert!(!is_host("www.gearboxsoftware.com"));
        assert!(!is_host("www.gearbox.com"));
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
            subdomain_of("discovery-prod.services.gearboxsoftware.com"),
            Subdomain::Discovery
        );
        assert_eq!(
            subdomain_of("account.services.gearboxsoftware.com:443"),
            Subdomain::Account
        );
        assert_eq!(
            subdomain_of("archway.shift.services.gearbox.com"),
            Subdomain::Account
        );
        assert_eq!(
            subdomain_of("fellowship.shift.services.gearbox.com"),
            Subdomain::Fellowship
        );
        assert_eq!(
            subdomain_of("shindig.shift.services.gearbox.com"),
            Subdomain::Hermes
        );
        assert_eq!(
            subdomain_of("hyena.shift.services.gearbox.com"),
            Subdomain::Chat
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
            subdomain_of("maw.data.shift.services.gearbox.com"),
            Subdomain::Maw
        );
        assert_eq!(
            subdomain_of("unknown.services.gearboxsoftware.com"),
            Subdomain::Other
        );
    }

    #[test]
    fn http_date_is_rfc7231_format() {
        let d = http_date_now();
        assert!(d.ends_with(" GMT"), "got {d}");
        assert_eq!(d.len(), 29, "IMF-fixdate length: {d}");
    }

    #[test]
    fn store_and_entitlement_calls_never_grant_content() {
        let get_ent = Request {
            method: "GET".into(),
            path: "/v2/entitlements".into(),
            headers: vec![("Host".into(), "account.services.gearboxsoftware.com".into())],
            body: Vec::new(),
        };
        let resp = handle(&get_ent);
        assert_eq!(resp.status, 200);
        assert!(resp.header("Date").is_some());
        let parsed = Json::parse(resp.body_str()).expect("json");
        assert_eq!(parsed.get("entitlements"), &Json::Arr(Vec::new()));

        let post_redeem = Request {
            method: "POST".into(),
            path: "/v2/codes/redeem".into(),
            headers: vec![("Host".into(), "account.services.gearboxsoftware.com".into())],
            body: br#"{"code":"AAAAA-BBBBB-CCCCC-DDDDD-EEEEE"}"#.to_vec(),
        };
        let resp = handle(&post_redeem);
        assert_eq!(resp.status, 503);
        let parsed = Json::parse(resp.body_str()).expect("json");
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
        let resp = handle(&req);
        assert_eq!(resp.status, 404);
        assert!(resp.header("Date").is_some());
        let parsed = Json::parse(resp.body_str()).expect("json");
        assert_eq!(parsed.get("error").as_str(), Some("not_implemented"));
    }
}
