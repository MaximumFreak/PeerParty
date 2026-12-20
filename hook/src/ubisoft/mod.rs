//! Ubisoft Connect Services, Quazal (PRUDP/RMC), and Storm local LAN stand-in.
//!
//! Answers Ubisoft Services REST (`public-ubiservices.ubi.com`, `*.ubiservices.ubi.com`,
//! `onlineconfigservice.ubi.com`, `orbitservice.ubi.com`, `gconnect.ubi.com`,
//! `gsconnect.ubisoft.com`), Quazal / Rendez-Vous UDP Auth & Secure PRUDP/RMC servers
//! (`TicketGranting`, `SecureConnection`, `NATTraversal`, `GameSession` / `MatchMaking`,
//! `Privileges`, `UbiAccountManagement`), and Storm NAT/Echo + session APIs over
//! PeerParty's LAN engine (`ubisoft.session`).
//!
//! Never intercepts Ubisoft account, sign-in, launcher, store, DRM, or telemetry hosts
//! (`connect.ubisoft.com`, `account.ubisoft.com`, `accounts.ubisoft.com`,
//! `store.ubisoft.com`, `store.ubi.com`, `uplay.ubi.com`, `dmx.upc.ubisoft.com`,
//! `ubisoftconnect.com`, `telemetry.ubi.com`). Store/commerce endpoints return `403` and
//! entitlement/reward/unlock endpoints return empty lists (`LEGAL.md`).

pub(crate) mod prudp;
pub(crate) mod quazal;
pub(crate) mod rmc;
pub(crate) mod storm;
#[cfg(test)]
mod tests;

use std::net::Ipv4Addr;
use std::sync::OnceLock;

use crate::config::HookConfig;
use crate::https::{HttpsService, Request};
use crate::net::dns::DnsService;

/// PeerParty LAN lobby namespace for Ubisoft Connect / Quazal / Storm sessions.
pub const NS: &str = "ubisoft.session";

static BOUND_IP: OnceLock<Ipv4Addr> = OnceLock::new();

fn cert_names() -> Vec<&'static str> {
    vec![
        "public-ubiservices.ubi.com",
        "*.ubiservices.ubi.com",
        "*.aws-ubiservices.ubi.com",
        "onlineconfigservice.ubi.com",
        "*.onlineconfigservice.ubi.com",
        "orbitservice.ubi.com",
        "gconnect.ubi.com",
        "gsconnect.ubisoft.com",
        "*.quazal.net",
        "*.quazal.ubi.com",
        "*.rdv.ubi.com",
        "*.storm.ubi.com",
        "*.storm.ubisoft.com",
        "*.nat.ubi.com",
        "*.nat.ubisoft.com",
        "*.matchmaking.ubi.com",
    ]
}

/// Ubisoft Connect Services & Storm HTTP/HTTPS endpoints on PeerParty's local server.
pub static HTTPS: HttpsService = HttpsService {
    name: "ubisoft",
    cert_names,
    is_host,
    handle: |req| handle(req).into(),
    upgrade: None,
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// DNS redirection for Ubisoft Connect multiplayer, Quazal, and Storm hosts.
pub static DNS: DnsService = DnsService {
    layer: "ubisoft",
    is_host,
    redirect,
};

/// Whether `host` (with optional `:port`) is an Ubisoft multiplayer / Quazal / Storm host.
///
/// Strictly excludes Ubisoft account, login, launcher, storefront, DRM, and telemetry hosts.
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

    // Never intercept Ubisoft account, login, launcher, store, DRM, or telemetry hosts.
    if matches!(
        bare.as_str(),
        "connect.ubisoft.com"
            | "account.ubisoft.com"
            | "accounts.ubisoft.com"
            | "store.ubisoft.com"
            | "store.ubi.com"
            | "www.ubisoft.com"
            | "www.ubi.com"
            | "ubisoft.com"
            | "ubi.com"
            | "uplay.ubi.com"
            | "dmx.upc.ubisoft.com"
            | "ubisoftconnect.com"
            | "telemetry.ubi.com"
    ) || bare.ends_with(".ubisoftconnect.com")
        || bare.ends_with(".telemetry.ubi.com")
        || bare.starts_with("store.")
        || bare.starts_with("account.")
        || bare.starts_with("accounts.")
        || bare.starts_with("login.")
        || bare.starts_with("telemetry.")
        || bare.starts_with("drm.")
    {
        return false;
    }

    matches!(
        bare.as_str(),
        "public-ubiservices.ubi.com"
            | "onlineconfigservice.ubi.com"
            | "orbitservice.ubi.com"
            | "gconnect.ubi.com"
            | "gsconnect.ubisoft.com"
    ) || bare.ends_with(".ubiservices.ubi.com")
        || bare.ends_with(".aws-ubiservices.ubi.com")
        || bare.ends_with(".onlineconfigservice.ubi.com")
        || bare.ends_with(".quazal.net")
        || bare.ends_with(".quazal.ubi.com")
        || bare.ends_with(".rdv.ubi.com")
        || bare.ends_with(".storm.ubi.com")
        || bare.ends_with(".storm.ubisoft.com")
        || bare.ends_with(".nat.ubi.com")
        || bare.ends_with(".nat.ubisoft.com")
        || bare.ends_with(".matchmaking.ubi.com")
}

/// Whether the Ubisoft Connect / Quazal / Storm stand-in is active for this process.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("ubisoft")
        || crate::config::modes::official("ubisoft")
    {
        return false;
    }
    HookConfig::global().sdk.ubisoft != Some(false)
}

fn ensure_servers(ip: Ipv4Addr) {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = BOUND_IP.set(ip);
        let _ = quazal::ensure_udp_servers(ip);
        let _ = storm::ensure_storm_udp(ip);
        quazal::ensure_pump();
    });
}

/// Redirects Ubisoft multiplayer, Quazal, and Storm hostnames to PeerParty's local server.
pub fn redirect(host: &str) -> Option<String> {
    if !wanted() || !is_host(host) {
        return None;
    }
    let ip = crate::https::server()?;
    ensure_servers(ip);
    Some(ip.to_string())
}

/// Dispatches HTTP / HTTPS requests routed to the Ubisoft Connect / Storm stand-in.
pub fn handle(req: &Request) -> (u16, String) {
    let ip = BOUND_IP
        .get()
        .copied()
        .or_else(crate::https::server)
        .unwrap_or(Ipv4Addr::LOCALHOST);
    ensure_servers(ip);
    let auth_port = quazal::auth_port();
    let storm_port = storm::storm_udp_port();
    storm::handle_http(req, ip, auth_port, storm_port)
}
