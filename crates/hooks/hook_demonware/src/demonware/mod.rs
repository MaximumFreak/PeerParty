//! A local stand-in for Activision's Demonware online service, for games that link its
//! `bd*` library (statically: there is no DLL to hook, only the hosts it reaches).
//!
//! In a game started through PeerParty, lookups of `*.demonware.net` resolve to this
//! process's loopback address (127.80.x.y, the PlayFab service's: playfab/mod.rs), where
//! PeerParty answers:
//!
//! - auth.rs: the JSON sign-in (`<title>-pc-auth3.prod.demonware.net`, HTTPS on 443,
//!   through the PlayFab service's HTTPS server and certificate). It hands out a ticket
//!   and session key of its own; the game's Steam encrypted app ticket comes from
//!   steamlan.rs, which answers it while this service is in use.
//! - lobby.rs: the lobby service (`<title>-pc-lobby.prod.demonware.net`, TCP 3074): its
//!   handshake, the keys it derives from the session key, and the encrypted task calls,
//!   each logged by service and task.
//! - mm.rs: matchmaking sessions, shared with the other copies through LAN presence.
//! - stun.rs: Demonware's own address and NAT discovery (`stun.*.demonware.net`, UDP
//!   3074), which reports this PC's LAN address.
//! - schannel.rs: a game whose HTTPS is SChannel with automatic certificate checks
//!   (libcurl's) connects to PeerParty's server for Demonware hosts with a manual-check
//!   credential instead; nothing else changes.
//!
//! References: the wire formats as an open-source community client's Demonware
//! service documents them (read for the protocol only, no code taken), checked against
//! what a game's own client sends and expects.
//!
//! On for every game started through PeerParty that looks up a Demonware host.
//! `PEERPARTY_DEMONWARE=0` or `PEERPARTY_SKIP=demonware` turns it off; the mode
//! "demonware" set to official leaves the real servers.

pub mod auth;
pub mod crypto;
pub mod lobby;
pub mod mm;
#[cfg(windows)]
pub mod schannel;
#[cfg(not(windows))]
pub mod schannel {
    //! Non-Windows stub for the Windows SChannel detour module.
}
pub mod state;
pub mod storage;
pub mod stun;
pub mod wire;

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, UdpSocket};

pub use state::{DemonwareState, state};
pub(crate) use wire::hex;
#[cfg(any(windows, test))]
pub(crate) use wire::lock_sdk;

use crate::log;

pub const HOST_SUFFIX: &str = ".demonware.net";

/// Demonware's lobby and STUN port (TCP and UDP).
pub const PORT: u16 = 3074;

/// Whether `host` is one of Demonware's (port and case aside).
pub fn is_host(host: &str) -> bool {
    crate::util::baas::normalize_host(host).ends_with(HOST_SUFFIX)
}

/// Whether the stand-in is on for this game (see the module comment).
pub fn wanted() -> bool {
    crate::net::enabled()
        && !crate::net::skip("demonware")
        && crate::config::HookConfig::global().sdk.demonware != Some(false)
        && !crate::modes::official("demonware")
}

/// Whether the game has reached for Demonware and been sent here: then its Steam
/// encrypted app ticket is PeerParty's too (steamlan.rs), for auth.rs to read.
pub fn active() -> bool {
    state().active()
}

/// Marks Demonware redirection as active (test helper).
#[cfg(any(all(test, windows), feature = "test-util"))]
pub fn set_active() {
    state().set_active();
}

/// The address a lookup of `host` resolves to instead, or None to leave it alone.
pub fn redirect(host: &str) -> Option<String> {
    if !is_host(host) || !wanted() {
        return None;
    }
    let ip = crate::https::server()?;
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    start(ip);
    state().set_active();
    crate::log::throttled_key(("demonware redirect", &h), 2, |n| {
        log!("demonware {h} -> {ip} (PeerParty's Demonware service) n={n}");
    });
    Some(ip.to_string())
}

/// Starts the lobby (TCP) and STUN (UDP) servers on `ip` (once).
fn start(ip: Ipv4Addr) {
    state().started.get_or_init(|| {
        match TcpListener::bind(SocketAddrV4::new(ip, PORT)) {
            Ok(listener) => {
                peerparty_base::own::tcp(PORT).forever();
                log!("demonware lobby service on {ip}:{PORT} (tcp)");
                if let Err(err) = std::thread::Builder::new()
                    .name("peerparty-demonware-lobby".into())
                    .spawn(move || {
                        use std::sync::Arc;
                        use std::sync::atomic::{AtomicUsize, Ordering};
                        const MAX_LOBBY_CONNS: usize = 32;
                        let active = Arc::new(AtomicUsize::new(0));
                        struct ConnGuard(Arc<AtomicUsize>);
                        impl Drop for ConnGuard {
                            fn drop(&mut self) {
                                self.0.fetch_sub(1, Ordering::AcqRel);
                            }
                        }
                        for conn in listener.incoming().flatten() {
                            if active
                                .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                                    (n < MAX_LOBBY_CONNS).then_some(n + 1)
                                })
                                .is_err()
                            {
                                log!("demonware: lobby connection limit reached; dropping");
                                continue;
                            }
                            let guard = ConnGuard(Arc::clone(&active));
                            if let Err(err) = std::thread::Builder::new()
                                .name("peerparty-demonware-conn".into())
                                .spawn(move || {
                                    let _guard = guard;
                                    lobby::serve(conn);
                                })
                            {
                                log!("demonware: failed to spawn conn thread: {err}");
                            }
                        }
                    })
                {
                    log!("demonware: failed to spawn lobby thread: {err}");
                }
            }
            Err(e) => log!("demonware lobby service could not listen on {ip}:{PORT}: {e}"),
        }
        match UdpSocket::bind(SocketAddrV4::new(ip, PORT)) {
            Ok(sock) => {
                peerparty_base::own::udp(PORT).forever();
                log!("demonware stun service on {ip}:{PORT} (udp)");
                if let Err(err) = std::thread::Builder::new()
                    .name("peerparty-demonware-stun".into())
                    .spawn(move || stun::serve(sock))
                {
                    log!("demonware: failed to spawn stun thread: {err}");
                }
            }
            Err(e) => log!("demonware stun service could not listen on {ip}:{PORT}: {e}"),
        }
    });
}

fn resolve_lan_address(
    own_vip: Option<Ipv4Addr>,
    loopback: bool,
    probe: impl FnOnce() -> Ipv4Addr,
) -> Ipv4Addr {
    if let Some(vip) = own_vip {
        return vip;
    }
    if loopback {
        return Ipv4Addr::LOCALHOST;
    }
    probe()
}

/// This PC's address on the LAN (or its virtual LAN IP in split-screen), for STUN's answers.
pub fn lan_address() -> Ipv4Addr {
    resolve_lan_address(
        crate::net::vlan::own_virtual_ip(),
        peerparty_base::loopback_only(),
        || {
            *state().lan_addr.get_or_init(|| {
                // Connecting a UDP socket sends nothing; it only picks the route and source.
                let found = UdpSocket::bind("0.0.0.0:0")
                    .and_then(|s| s.connect("192.0.2.1:9").map(|_| s))
                    .and_then(|s| s.local_addr())
                    .ok()
                    .and_then(|a| match a.ip() {
                        std::net::IpAddr::V4(v4) if !v4.is_unspecified() => Some(v4),
                        _ => None,
                    });
                found.unwrap_or(Ipv4Addr::LOCALHOST)
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demonware_hosts_are_recognised() {
        assert!(is_host("title-pc-auth3.prod.demonware.net"));
        assert!(is_host("stun.us.demonware.net:3074"));
        assert!(is_host("TITLE-PC-LOBBY.PROD.DEMONWARE.NET."));
        assert!(!is_host("demonware.net.example.com"));
        assert!(!is_host("example.com"));
    }

    #[test]
    fn lan_address_prefers_virtual_ip_then_loopback_then_probe() {
        let vip = Ipv4Addr::new(10, 240, 0, 2);
        let probed = Ipv4Addr::new(192, 168, 1, 50);

        assert_eq!(
            resolve_lan_address(Some(vip), true, || panic!("probe should be skipped")),
            vip
        );
        assert_eq!(
            resolve_lan_address(None, true, || panic!("probe should be skipped")),
            Ipv4Addr::LOCALHOST
        );
        assert_eq!(resolve_lan_address(None, false, || probed), probed);
    }
}
