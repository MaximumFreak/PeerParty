//! GameSpy (QR2 / QR1, Master Server Browser V2 `enctypex` & V1, GPCM Presence,
//! GPSP Search, GameStats, NAT Negotiation, and MOTD / Sake HTTP) local LAN stand-in.
//!
//! Answers GameSpy multiplayer services over PeerParty's LAN engine (`gamespy.server`):
//! - Availability & Query/Reporting (QR2 binary + QR1 ASCII) on UDP 27900
//! - NAT Negotiation (`natneg`) on UDP 27901
//! - Master Server Browser V2 (`enctypex`) on TCP 28910 & legacy V1 on TCP 28900
//! - Presence & Messaging (`gpcm`) on TCP 29900
//! - Profile Search (`gpsp`) on TCP 29901
//! - GameStats (`gstats`) on TCP 29920
//! - MOTD & Sake SOAP/XML over PeerParty's local HTTP/HTTPS server
//!
//! Strictly excludes storefront, account, CD-key validation, telemetry, and general web
//! hosts (`store.*`, `account.*`, `key.gamespy.com`, `www.gamespy.com`, `gamespyid.com`,
//! `fileplanet.com`, `telemetry.*`, `drm.*`). Store/commerce paths return `403` and
//! entitlement/unlock paths return empty lists (`LEGAL.md`).

pub mod crypto;
pub mod gp;
pub mod ms;
pub mod natneg;
pub mod qr;
#[cfg(test)]
mod tests;

use std::net::Ipv4Addr;
use std::sync::OnceLock;

use crate::config::HookConfig;
use crate::https::Request;

/// PeerParty LAN lobby namespace for GameSpy server browser listings.
pub const NS: &str = "gamespy.server";
/// PeerParty LAN P2P channel for GameSpy GPCM buddy messages and invites.
pub const BUDDY_SOCK: &str = "gamespy:buddy";

static BOUND_IP: OnceLock<Ipv4Addr> = OnceLock::new();

/// Wildcard SANs covering GameSpy multiplayer service hosts.
pub fn cert_names() -> Vec<&'static str> {
    vec![
        "*.gamespy.com",
        "*.gamespy.net",
        "*.available.gamespy.com",
        "*.master.gamespy.com",
        "*.ms0.gamespy.com",
        "*.ms1.gamespy.com",
        "*.ms2.gamespy.com",
        "*.ms3.gamespy.com",
        "*.ms4.gamespy.com",
        "*.ms5.gamespy.com",
        "*.ms6.gamespy.com",
        "*.ms7.gamespy.com",
        "*.ms8.gamespy.com",
        "*.ms9.gamespy.com",
        "*.sake.gamespy.com",
        "motd.gamespy.com",
        "gpcm.gamespy.com",
        "gpsp.gamespy.com",
        "gamestats.gamespy.com",
        "natneg1.gamespy.com",
        "natneg2.gamespy.com",
        "natneg3.gamespy.com",
    ]
}

/// Whether `host` (with optional `:port`) is a GameSpy multiplayer service host.
///
/// Strictly excludes storefronts, account portals, CD-key validation servers, file
/// distribution sites, DRM, and telemetry hosts.
pub fn is_host(host: &str) -> bool {
    let bare = host
        .split(':')
        .next()
        .unwrap_or(host)
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if bare.is_empty() {
        return false;
    }

    if matches!(
        bare.as_str(),
        "gamespy.com"
            | "www.gamespy.com"
            | "gamespy.net"
            | "www.gamespy.net"
            | "gamespyid.com"
            | "www.gamespyid.com"
            | "fileplanet.com"
            | "www.fileplanet.com"
    ) || bare.ends_with(".gamespyid.com")
        || bare.ends_with(".fileplanet.com")
        || bare.split('.').any(|label| {
            matches!(
                label,
                "store"
                    | "shop"
                    | "billing"
                    | "commerce"
                    | "checkout"
                    | "payment"
                    | "account"
                    | "accounts"
                    | "login"
                    | "telemetry"
                    | "drm"
                    | "key"
                    | "cdkey"
                    | "keycheck"
            )
        })
    {
        return false;
    }

    bare.ends_with(".gamespy.com") || bare.ends_with(".gamespy.net")
}

/// Whether the GameSpy stand-in is active for this process.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("gamespy")
        || crate::config::modes::official("gamespy")
    {
        return false;
    }
    HookConfig::global().sdk.gamespy != Some(false)
}

fn ensure_servers(ip: Ipv4Addr) {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = BOUND_IP.set(ip);
        let _ = qr::ensure_udp_server(ip);
        let _ = natneg::ensure_udp_server(ip);
        ms::ensure_tcp_servers(ip);
        gp::ensure_tcp_servers(ip);
        qr::ensure_pump();
    });
}

/// Redirects GameSpy multiplayer hostnames to PeerParty's local server.
pub fn redirect(host: &str) -> Option<String> {
    if !wanted() || !is_host(host) {
        return None;
    }
    let ip = crate::https::server()?;
    ensure_servers(ip);
    Some(ip.to_string())
}

/// Iteratively percent-decodes (up to 4 passes), converts `\` to `/`, strips matrix
/// parameters, collapses `//`, resolves `.`/`..` dot-segments, and lowercases `path`.
/// Returns `(normalized_path, saw_nul)`.
fn normalize_refusal_path(path: &str) -> (String, bool) {
    let without_query = path.split(['?', '#']).next().unwrap_or(path);
    let mut decoded = without_query.to_string();
    for _ in 0..4 {
        let next = peerparty_hook_rt::util::http::percent_decode(&decoded);
        if next == decoded {
            break;
        }
        decoded = next;
    }
    let has_nul = decoded.contains('\0');
    let replaced = decoded.replace('\\', "/").to_ascii_lowercase();
    let mut resolved: Vec<&str> = Vec::new();
    for raw_seg in replaced.split('/') {
        let seg = raw_seg.split(';').next().unwrap_or(raw_seg);
        match seg {
            "" | "." => {}
            ".." => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    (format!("/{}", resolved.join("/")), has_nul)
}

fn is_store_or_key_path_normalized(path_lc: &str) -> bool {
    path_lc.contains("/store")
        || path_lc.contains("/purchase")
        || path_lc.contains("/checkout")
        || path_lc.contains("/payment")
        || path_lc.contains("/wallet")
        || path_lc.contains("/billing")
        || path_lc.contains("/subscription")
        || path_lc.contains("/orders")
        || path_lc.contains("/cart")
        || path_lc.contains("/cdkey")
        || path_lc.contains("/keycheck")
}

fn is_entitlement_path_normalized(path_lc: &str) -> bool {
    path_lc.contains("/entitlement")
        || path_lc.contains("/inventory")
        || path_lc.contains("/ownership")
        || path_lc.contains("/reward")
        || path_lc.contains("/unlock")
        || path_lc.contains("/dlc")
        || path_lc.contains("/license")
}

fn is_store_or_key_path(path: &str) -> bool {
    let (normalized, has_nul) = normalize_refusal_path(path);
    if has_nul {
        return true;
    }
    if is_store_or_key_path_normalized(&normalized) {
        return true;
    }
    let raw_lower = path
        .split(['?', '#'])
        .next()
        .unwrap_or(path)
        .replace('\\', "/")
        .to_ascii_lowercase();
    is_store_or_key_path_normalized(&raw_lower)
}

fn is_entitlement_path(path: &str) -> bool {
    let (normalized, _has_nul) = normalize_refusal_path(path);
    if is_entitlement_path_normalized(&normalized) {
        return true;
    }
    let raw_lower = path
        .split(['?', '#'])
        .next()
        .unwrap_or(path)
        .replace('\\', "/")
        .to_ascii_lowercase();
    is_entitlement_path_normalized(&raw_lower)
}

/// Dispatches HTTP / HTTPS requests routed to the GameSpy stand-in (MOTD & Sake).
pub fn handle(req: &Request) -> (u16, String) {
    let ip = BOUND_IP
        .get()
        .copied()
        .or_else(crate::https::server)
        .unwrap_or(Ipv4Addr::LOCALHOST);
    ensure_servers(ip);

    let (path_lc, has_nul) = normalize_refusal_path(&req.path);

    if has_nul || is_store_or_key_path(&req.path) {
        return (403, r#"{"error":"forbidden"}"#.to_string());
    }
    if is_entitlement_path(&req.path) {
        return (200, r#"{"items":[]}"#.to_string());
    }

    // Sake StorageServer SOAP endpoints return empty successful SOAP envelopes.
    if path_lc.contains("storageserver") || path_lc.contains("sake") {
        let soap_body = String::from_utf8_lossy(&req.body);
        let action = if soap_body.contains("GetMyRecords") {
            "GetMyRecordsResponse"
        } else if soap_body.contains("SearchForRecords") {
            "SearchForRecordsResponse"
        } else if soap_body.contains("GetSpecificRecords") {
            "GetSpecificRecordsResponse"
        } else if soap_body.contains("CreateRecord") {
            "CreateRecordResponse"
        } else if soap_body.contains("UpdateRecord") {
            "UpdateRecordResponse"
        } else if soap_body.contains("DeleteRecord") {
            "DeleteRecordResponse"
        } else {
            "SakeResponse"
        };
        let xml = format!(
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/">"#,
                r#"<soap:Body>"#,
                r#"<{action} xmlns="http://gamespy.net/sake">"#,
                r#"<{result}><responseCode>Success</responseCode><values/></{result}>"#,
                r#"</{action}>"#,
                r#"</soap:Body></soap:Envelope>"#
            ),
            action = action,
            result = action.replace("Response", "Result"),
        );
        return (200, xml);
    }

    // MOTD / patch / availability HTTP checks return a clean empty / OK payload.
    (200, String::new())
}
