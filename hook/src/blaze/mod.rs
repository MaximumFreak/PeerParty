//! EA Blaze / DirtySDK local LAN stand-in.
//!
//! Answers EA Blaze Redirector (TCP 42127 TLS/plaintext; HTTPS 443 / 42230 / 44125),
//! Main Blaze Fire2/TDF RPC server (Redirector, Util, Authentication, UserSessions,
//! GameManager, Messaging, Association), DirtySDK QoS (HTTP XML + UDP 20->30B probe),
//! and Demangler (`/getPeerAddress`) over PeerParty's LAN engine.
//!
//! Never intercepts EA account, licensing, or storefront hosts (`accounts.ea.com`,
//! `signin.ea.com`, `gateway.ea.com`, `origin.com`) and strictly returns empty
//! entitlement/unlock lists (`LEGAL.md`).

pub(crate) mod frame;
pub(crate) mod qos;
pub(crate) mod session;
pub(crate) mod tdf;
#[cfg(test)]
mod tests;

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering};

use crate::config::HookConfig;
use crate::https::{HttpsService, Request};
use crate::net::dns::DnsService;

/// PeerParty LAN lobby namespace for EA Blaze GameManager sessions.
pub const NS: &str = "blaze.game";
/// PeerParty LAN P2P channel socket name for EA Blaze Messaging component.
pub const MSG_SOCK: &str = "blaze:msg";

/// Standard Blaze TCP Redirector port.
const REDIRECTOR_PORT: u16 = 42127;
/// Preferred Main Blaze Fire2 server port (falls back to ephemeral if occupied).
const MAIN_PORT_DEFAULT: u16 = 42128;
/// Additional HTTPS Redirector ports used by newer Blaze clients.
const HTTPS_REDIRECTOR_PORTS: [u16; 2] = [42230, 44125];

static BOUND_MAIN_PORT: AtomicU16 = AtomicU16::new(MAIN_PORT_DEFAULT);
static BOUND_IP: OnceLock<Ipv4Addr> = OnceLock::new();

fn cert_names() -> Vec<&'static str> {
    vec![
        "gosredirector.ea.com",
        "gosredirector.online.ea.com",
        "gosredirector.stest.ea.com",
        "gosredirector.scert.ea.com",
        "gosredirector.internal.ea.com",
        "*.gosredirector.ea.com",
        "*.gosredirector.online.ea.com",
        "gosca.ea.com",
        "*.gos.ea.com",
        "*.blaze.ea.com",
        "*.blazefire.ea.com",
        "demangler.ea.com",
        "*.demangler.ea.com",
        "qos.gos.ea.com",
        "*.qos.ea.com",
    ]
}

/// EA Blaze / DirtySDK HTTP & HTTPS endpoints on PeerParty's local server.
pub static HTTPS: HttpsService = HttpsService {
    name: "blaze",
    cert_names,
    is_host,
    handle,
    upgrade: None,
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// DNS redirection for EA Blaze & DirtySDK multiplayer hosts.
pub static DNS: DnsService = DnsService {
    layer: "blaze",
    is_host,
    redirect,
};

/// Whether `host` (with optional `:port`) is an EA Blaze or DirtySDK multiplayer host.
///
/// Explicitly excludes account, storefront, licensing, and telemetry-report hosts.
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

    // Never intercept EA account, sign-in, licensing, store, or crash/telemetry report hosts.
    if matches!(
        bare.as_str(),
        "accounts.ea.com"
            | "signin.ea.com"
            | "gateway.ea.com"
            | "www.ea.com"
            | "ea.com"
            | "origin.com"
            | "reports.tools.gos.ea.com"
    ) || bare.ends_with(".origin.com")
        || bare.ends_with(".accounts.ea.com")
    {
        return false;
    }

    matches!(
        bare.as_str(),
        "gosredirector.ea.com"
            | "gosredirector.online.ea.com"
            | "gosredirector.stest.ea.com"
            | "gosredirector.scert.ea.com"
            | "gosredirector.internal.ea.com"
            | "gosca.ea.com"
            | "demangler.ea.com"
            | "qos.gos.ea.com"
    ) || bare.ends_with(".gosredirector.ea.com")
        || bare.ends_with(".gosredirector.online.ea.com")
        || bare.ends_with(".gos.ea.com")
        || bare.ends_with(".blaze.ea.com")
        || bare.ends_with(".blazefire.ea.com")
        || bare.ends_with(".demangler.ea.com")
        || bare.ends_with(".qos.ea.com")
        || (bare.starts_with("gsprodblapp-") && bare.ends_with(".ea.com"))
}

/// Whether the EA Blaze / DirtySDK stand-in is active for this process.
pub fn wanted() -> bool {
    if !crate::net::enabled()
        || crate::net::skip("blaze")
        || crate::config::modes::official("blaze")
    {
        return false;
    }
    HookConfig::global().sdk.blaze != Some(false)
}

fn ensure_servers(ip: Ipv4Addr) {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = BOUND_IP.set(ip);

        // 1. Bind Main Blaze Fire2 TCP/TLS server first so Redirector reports its exact port.
        let main_listener = TcpListener::bind(SocketAddrV4::new(ip, MAIN_PORT_DEFAULT))
            .or_else(|_| TcpListener::bind(SocketAddrV4::new(ip, 0)));
        let main_port = match main_listener {
            Ok(listener) => {
                let port = listener
                    .local_addr()
                    .map_or(MAIN_PORT_DEFAULT, |a| a.port());
                BOUND_MAIN_PORT.store(port, Ordering::Relaxed);
                if crate::https::spawn_accept_loop(
                    listener,
                    "peerparty-blaze-main-accept",
                    "peerparty-blaze-main-conn",
                    serve_main_conn,
                ) {
                    peerparty_core::own::tcp(port).forever();
                    crate::log!("blaze main server on {ip}:{port} (Fire2/TDF TLS+plain)");
                }
                port
            }
            Err(e) => {
                crate::log!("blaze main server bind failed on {ip}: {e}");
                MAIN_PORT_DEFAULT
            }
        };

        // 2. Bind Blaze Redirector on TCP 42127 (auto-detects TLS vs plaintext).
        match TcpListener::bind(SocketAddrV4::new(ip, REDIRECTOR_PORT)) {
            Ok(listener) => {
                if crate::https::spawn_accept_loop(
                    listener,
                    "peerparty-blaze-redir-accept",
                    "peerparty-blaze-redir-conn",
                    serve_redirector_conn,
                ) {
                    peerparty_core::own::tcp(REDIRECTOR_PORT).forever();
                    crate::log!("blaze redirector on {ip}:{REDIRECTOR_PORT} -> {ip}:{main_port}");
                }
            }
            Err(e) => {
                crate::log!("blaze redirector bind failed on {ip}:{REDIRECTOR_PORT}: {e}");
            }
        }

        // 3. Bind extra HTTPS Redirector ports (42230, 44125) sharing the local HTTPS server.
        for port in HTTPS_REDIRECTOR_PORTS {
            match TcpListener::bind(SocketAddrV4::new(ip, port)) {
                Ok(listener) => {
                    if crate::https::spawn_accept_loop(
                        listener,
                        "peerparty-blaze-https-accept",
                        "peerparty-blaze-https-conn",
                        crate::https::server::serve_auto,
                    ) {
                        peerparty_core::own::tcp(port).forever();
                    }
                }
                Err(e) => {
                    crate::log!("blaze https redirector bind failed on {ip}:{port}: {e}");
                }
            }
        }

        // 4. Bind DirtySDK UDP QoS probe responder and start the LAN event pump.
        let _ = qos::ensure_udp_server(ip);
        session::ensure_pump();
    });
}

fn serve_redirector_conn(conn: std::net::TcpStream) {
    let ip = BOUND_IP.get().copied().unwrap_or(Ipv4Addr::LOCALHOST);
    let main_port = BOUND_MAIN_PORT.load(Ordering::Relaxed);
    session::serve_auto(conn, true, ip, main_port);
}

fn serve_main_conn(conn: std::net::TcpStream) {
    let ip = BOUND_IP.get().copied().unwrap_or(Ipv4Addr::LOCALHOST);
    let main_port = BOUND_MAIN_PORT.load(Ordering::Relaxed);
    session::serve_auto(conn, false, ip, main_port);
}

/// Redirects EA Blaze / DirtySDK hostnames to PeerParty's local loopback server.
pub fn redirect(host: &str) -> Option<String> {
    if !wanted() || !is_host(host) {
        return None;
    }
    let ip = crate::https::server()?;
    ensure_servers(ip);
    Some(ip.to_string())
}

/// Dispatches HTTP / HTTPS requests routed to the EA Blaze / DirtySDK stand-in.
pub fn handle(req: &Request) -> crate::https::HttpResponse {
    let ip = BOUND_IP.get().copied().unwrap_or(Ipv4Addr::LOCALHOST);
    let main_port = BOUND_MAIN_PORT.load(Ordering::Relaxed);
    let qos_port = qos::udp_port_or_default();
    qos::handle_http(req, ip, main_port, qos_port)
}
