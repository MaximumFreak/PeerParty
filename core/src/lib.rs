//! PeerParty's shared LAN core. SDK front ends (EOS now; Steamworks and PlayFab later)
//! translate their APIs onto these primitives:
//!
//! - identity: a stable per-slot `PeerId` and a display name
//! - discovery and connections: UDP beacons, then one TCP connection per peer pair
//! - lobbies: owner-authoritative, with attributes, member attributes and search
//! - channels: per (peer, socket name) connections carrying packets
//! - internet play (opt-in): room codes, the public DHT, NAT punching and an encrypted
//!   tunnel that carries the mesh (`inet`)
//!
//! Nothing here knows about any SDK.

pub mod crypto;
mod env;
#[cfg(test)]
mod fuzz_tests;
pub mod fwd;
pub mod hash;
mod hello;
mod hex;
mod id;
pub mod identity_key;
pub mod inet;
mod lan;
mod link;
mod lobby;
mod mesh;
pub mod own;
pub mod redact;
pub mod sha1;
pub mod sync;
mod sys;
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub mod test_ports;
mod wire;

pub use hex::{hex, unhex};
pub use id::{Identity, PeerId, take_slot_from, want_name, want_slot};
pub use lan::{
    ChanInfo, ChanState, ChannelKind, CloseReason, Event, JoinCheck, Lan, LobbyError, MemberStatus,
    Options, PUBLIC_VALUE_BYTES, PUBLIC_VALUE_BYTES_LONG, Packet, SendResult, Trust,
    allow_longer_public_values, choose_internet, internet_wanted,
};
#[cfg(any(test, feature = "test-util"))]
pub use lan::{TestIntervals, TestTiming};
pub use lobby::{
    Attr, Filter, Lobby, Member, Op, Permission, Query, Value, find_attr, remove_attr, set_attr,
};
pub use mesh::DISCOVERY_PORT;
pub use wire::JoinResult;

#[cfg(any(test, feature = "test-util"))]
static LOOPBACK_OVERRIDE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Forces [`loopback_only`] on for this test binary without mutating the process environment.
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub fn force_loopback_for_test() {
    LOOPBACK_OVERRIDE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// `PEERPARTY_LOOPBACK=1`: sockets bind to 127.0.0.1 and no beacons are broadcast, so
/// nothing listens on the network (the tests: no Windows Firewall prompts). Copies on one
/// PC still meet through the peer board.
pub fn loopback_only() -> bool {
    #[cfg(any(test, feature = "test-util"))]
    if LOOPBACK_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    std::env::var(env::LOOPBACK).is_ok_and(|v| v == "1")
}

/// The IPv4 addresses this PC has on its network interfaces (loopback included), as the
/// system lists them. Opens no socket.
pub fn local_ipv4() -> Vec<std::net::Ipv4Addr> {
    sys::ipv4_networks()
        .into_iter()
        .map(|(a, _)| std::net::Ipv4Addr::from(a))
        .collect()
}

/// A discovery beacon as a copy of `game` with `id` listening on TCP `port` sends it
/// (tests: a peer that answers beacons but can't be reached).
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub fn test_beacon(game: &str, id: PeerId, port: u16) -> Vec<u8> {
    wire::Beacon {
        game: game.into(),
        id,
        port,
    }
    .encode()
}

/// The address PeerParty's sockets bind to: every interface, or loopback only.
pub fn bind_ip() -> std::net::Ipv4Addr {
    if loopback_only() {
        std::net::Ipv4Addr::LOCALHOST
    } else {
        std::net::Ipv4Addr::UNSPECIFIED
    }
}

/// Encodes `s` as a NUL-terminated UTF-16 string for Win32 wide APIs.
pub fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A setting from the environment: trimmed, `None` when unset or empty.
pub(crate) fn env_var(k: &str) -> Option<String> {
    std::env::var(k)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Splits a comma/semicolon/whitespace-separated env list; `"0"` means an empty list.
pub(crate) fn env_list(v: &str) -> Vec<String> {
    if v == "0" {
        return Vec::new();
    }
    v.split([',', ';', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// Whether an env switch is explicitly enabled (`1`/`on`/`yes`/`true`).
pub(crate) fn env_on(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "yes" | "true")
}

/// Whether an env switch is explicitly disabled (`0`/`off`/`false`/`no`).
pub(crate) fn env_off(v: &str) -> bool {
    matches!(
        v.to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no"
    )
}

/// Waits on a loopback `listener` for one incoming TCP stream until `wait` elapses
/// (using OS `poll`/`WSAPoll` rather than sleep-polling), switching the accepted stream
/// back to blocking mode.
pub(crate) fn accept_with_deadline(
    listener: &std::net::TcpListener,
    wait: std::time::Duration,
) -> Option<std::net::TcpStream> {
    listener.set_nonblocking(true).ok()?;
    let deadline = std::time::Instant::now().checked_add(wait);
    loop {
        match listener.accept() {
            Ok((stream, _)) => return stream.set_nonblocking(false).ok().map(|()| stream),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                if deadline.is_some_and(|dl| std::time::Instant::now() >= dl) {
                    return None;
                }
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let remaining = match deadline {
                    Some(dl) => {
                        let rem = dl.saturating_duration_since(std::time::Instant::now());
                        if rem.is_zero() {
                            return None;
                        }
                        rem
                    }
                    None => std::time::Duration::from_millis(i32::MAX as u64),
                };
                match sys::wait_listener_readable(listener, remaining) {
                    Ok(true) => continue,
                    Ok(false) => {
                        if deadline.is_some_and(|dl| std::time::Instant::now() >= dl) {
                            return None;
                        }
                    }
                    Err(_) => return None,
                }
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod accept_tests {
    use super::accept_with_deadline;
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    #[test]
    fn accept_with_deadline_wakes_immediately_on_loopback_connect() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(b"ok").unwrap();
        });
        let t0 = Instant::now();
        let mut accepted = accept_with_deadline(&listener, Duration::from_secs(2))
            .expect("expected loopback connection");
        assert!(t0.elapsed() < Duration::from_millis(500));
        let mut buf = [0u8; 2];
        accepted.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ok");
        client.join().unwrap();
    }

    #[test]
    fn accept_with_deadline_returns_none_on_idle_timeout() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let t0 = Instant::now();
        assert!(accept_with_deadline(&listener, Duration::from_millis(30)).is_none());
        assert!(t0.elapsed() >= Duration::from_millis(15));
        assert!(t0.elapsed() < Duration::from_secs(1));
    }
}

#[cfg(test)]
mod wide_tests {
    use super::wide_str;

    #[test]
    fn wide_str_nul_terminates_ascii_and_unicode() {
        assert_eq!(wide_str(""), vec![0]);
        assert_eq!(wide_str("AB"), vec![b'A' as u16, b'B' as u16, 0]);
        let w = wide_str("a\u{1F3AE}");
        assert_eq!(w, vec![b'a' as u16, 0xD83C, 0xDFAE, 0]);
    }
}
