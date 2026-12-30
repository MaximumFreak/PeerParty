//! Ubisoft Connect Services, Quazal (PRUDP/RMC), and Storm local LAN stand-in.
//!
//! Answers Ubisoft Services REST (`public-ubiservices.ubi.com`, `*.ubiservices.ubi.com`,
//! `onlineconfigservice.ubi.com`, `orbitservice.ubi.com`, `gconnect.ubi.com`,
//! `gsconnect.ubisoft.com`), Quazal / Rendez-Vous UDP Auth & Secure PRUDP/RMC servers
//! (`TicketGranting`, `SecureConnection`, `NATTraversal`, `GameSession` / `MatchMaking`,
//! `MatchMakeExtension`, `Friends`, `Presence`, `Notification`, `Tracking`, `Storage`,
//! `Privileges`, `UbiAccountManagement`), and Storm NAT/Echo + session APIs over
//! PeerParty's LAN engine (`ubisoft.session`).
//!
//! Never intercepts Ubisoft account, sign-in, launcher, store, commerce, DRM, or telemetry
//! hosts (`connect.ubisoft.com`, `account.ubisoft.com`, `accounts.ubisoft.com`,
//! `store.ubisoft.com`, `store.ubi.com`, `uplay.ubi.com`, `dmx.upc.ubisoft.com`,
//! `ubisoftconnect.com`, `telemetry.ubi.com`). Store/commerce endpoints return `403` and
//! entitlement/reward/unlock endpoints return empty lists (`LEGAL.md`).

pub(crate) mod agora;
mod gameconnect;
pub mod invites;
mod packet_trace;
pub mod prudp;
pub mod quazal;
pub mod rmc;
mod shared_matches;
pub mod storm;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_review;
#[cfg(test)]
mod tests_servers;

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use crate::config::HookConfig;
use crate::https::Request;

pub(super) struct ConnGuard(Arc<AtomicUsize>);

impl ConnGuard {
    pub(super) fn try_acquire(active: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max).then_some(n + 1)
            })
            .ok()?;
        Some(Self(Arc::clone(active)))
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// PeerParty LAN lobby namespace for Ubisoft Connect / Quazal / Storm sessions.
pub const NS: &str = "ubisoft.session";

static BOUND_IP: OnceLock<Ipv4Addr> = OnceLock::new();
static SERVERS_STARTED: OnceLock<()> = OnceLock::new();

/// Wildcard SANs covering Ubisoft Services, Quazal, and Storm hosts.
pub fn cert_names() -> Vec<&'static str> {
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

/// Whether `ip` is one of PeerParty's process-local HTTPS loopback addresses (`127.80-95.x.y`).
pub(crate) fn is_process_loopback(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 127 && (80..=95).contains(&o[1])
}

/// Returns the best LAN-reachable IPv4 address to advertise in `ubisoft.session` `host_url`
/// entries so remote LAN peers never receive a process-local `127.80.x.y` loopback address.
pub(crate) fn reachable_lan_ip(fallback: Ipv4Addr) -> Ipv4Addr {
    #[cfg(test)]
    if let Some(ip) = tests_servers::LAN_IP.get() {
        return ip;
    }
    if let Some(vip) = crate::net::vlan::own_virtual_ip() {
        return vip;
    }
    if !fallback.is_loopback() && !fallback.is_unspecified() {
        return fallback;
    }
    if !peerparty_core::loopback_only()
        && let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
        && sock
            .connect(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 53))
            .is_ok()
        && let Ok(local) = sock.local_addr()
        && let std::net::IpAddr::V4(v4) = local.ip()
        && !v4.is_loopback()
        && !v4.is_unspecified()
    {
        return v4;
    }
    fallback
}

/// Replaces any process-local `127.80-95.x.y` address embedded in a Quazal/Storm `address=...`
/// URL with `lan_ip` so remote peers can reach the host.
pub(crate) fn sanitize_host_url(url: &str, lan_ip: Ipv4Addr) -> String {
    if is_process_loopback(lan_ip) {
        return url.to_string();
    }
    const NEEDLE: &[u8] = b"address=";
    let bytes = url.as_bytes();
    let mut out = String::with_capacity(url.len());
    let mut pos = 0;
    let mut changed = false;
    while pos < bytes.len() {
        let Some(rest_bytes) = bytes.get(pos..) else {
            break;
        };
        let Some(rel) = rest_bytes
            .windows(NEEDLE.len())
            .position(|w| w.eq_ignore_ascii_case(NEEDLE))
        else {
            if let Some(tail) = url.get(pos..) {
                out.push_str(tail);
            }
            break;
        };
        let key_start = pos + rel;
        let val_start = key_start + NEEDLE.len();
        if let Some(prefix) = url.get(pos..val_start) {
            out.push_str(prefix);
        }
        let val_end = url
            .get(val_start..)
            .and_then(|s| s.find([';', '/', '?', '&']))
            .map_or(url.len(), |off| val_start + off);
        let addr_str = url.get(val_start..val_end).unwrap_or("");
        if let Ok(v4) = addr_str.parse::<Ipv4Addr>()
            && is_process_loopback(v4)
        {
            use std::fmt::Write;
            let _ = write!(out, "{lan_ip}");
            changed = true;
        } else {
            out.push_str(addr_str);
        }
        pos = val_end;
    }
    if changed { out } else { url.to_string() }
}

/// Whether `host` (with optional `:port`) is an Ubisoft multiplayer / Quazal / Storm host.
///
/// Strictly excludes Ubisoft account, login, launcher, store, commerce, DRM, and telemetry hosts.
pub fn is_host(host: &str) -> bool {
    let bare = crate::util::baas::normalize_host(host);
    if bare.is_empty() {
        return false;
    }

    // Never intercept Ubisoft account, login, launcher, store, commerce, DRM, or telemetry hosts.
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
        || bare.starts_with("commerce.")
        || bare.starts_with("billing.")
        || bare.starts_with("payment.")
        || bare.starts_with("wallet.")
        || bare.starts_with("subscriptions.")
        || bare.starts_with("shop.")
        || bare.starts_with("buy.")
        || bare.starts_with("checkout.")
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
    if SERVERS_STARTED.get().is_some() {
        return;
    }
    // Never permanently latch loopback `127.0.0.1` before `https::server()` has initialized.
    if ip == Ipv4Addr::LOCALHOST && crate::https::server().is_none() {
        return;
    }
    SERVERS_STARTED.get_or_init(|| {
        let _ = BOUND_IP.set(ip);
        let (auth_port, _) = quazal::ensure_udp_servers(ip);
        gameconnect::ensure(ip, auth_port);
        agora::ensure(ip);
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
