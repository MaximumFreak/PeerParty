//! PeerParty's shared LAN core. SDK front ends translate their APIs onto these
//! primitives:
//!
//! - identity: a stable per-slot `PeerId` and a display name
//! - discovery and connections: UDP beacons, then one TCP connection per peer pair
//! - lobbies: owner-authoritative, with attributes, member attributes and search
//! - channels: per (peer, socket name) connections carrying packets
//! - internet play (opt-in): room codes, the public DHT, NAT punching and an encrypted
//!   tunnel that carries the mesh (`inet`)
//!
//! Nothing here knows about any SDK.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]

pub mod crypto;
pub(crate) use peerparty_protocol::env;
#[cfg(test)]
mod fuzz_tests;
pub mod fwd;
mod hello;
mod id;
pub mod identity_key;
pub mod inet;
mod lan;
mod link;
mod lobby;
mod mesh;
pub mod sha1;
mod sys;
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub mod test_ports;
mod wire;

pub use id::{Identity, PeerId, take_slot_from, want_name, want_slot};
pub use lan::{
    BlockError, ChanInfo, ChanState, ChannelKind, CloseReason, Event, JoinCheck, Lan, LobbyError,
    MemberStatus, Options, PUBLIC_VALUE_BYTES, PUBLIC_VALUE_BYTES_LONG, Packet, SendOpts,
    SendResult, Trust, allow_longer_public_values, choose_internet, internet_wanted,
};
#[cfg(any(test, feature = "test-util"))]
pub use lan::{TestIntervals, TestTiming};
pub use lobby::{
    Attr, Filter, Lobby, Member, Op, Permission, Query, Value, find_attr, remove_attr, set_attr,
};
pub use mesh::DISCOVERY_PORT;
#[cfg(feature = "test-util")]
#[doc(hidden)]
pub use peerparty_base::force_loopback_for_test;
pub use peerparty_base::{
    com, hash, hex, hmac_sha256, loopback_only, md5, own, redact, sync, unhex, wide_str,
};
pub use sys::{PollInterest, PollReady, poll_tcp_pair};
pub use wire::JoinResult;

/// Decodes and round-trip encodes a LAN wire message (for fuzz testing).
#[cfg(feature = "test-util")]
#[doc(hidden)]
pub fn fuzz_wire_msg(data: &[u8]) {
    if let Some(m) = wire::Msg::decode(data) {
        let re = m.encode();
        let _ = wire::Msg::decode(&re);
    }
}

/// Decodes and round-trip encodes a LAN discovery beacon (for fuzz testing).
#[cfg(feature = "test-util")]
#[doc(hidden)]
pub fn fuzz_wire_beacon(data: &[u8]) {
    if let Some(b) = wire::Beacon::decode(data) {
        let re = b.encode();
        let _ = wire::Beacon::decode(&re);
    }
}

/// Exercises PCP, NAT-PMP, SSDP, HTTP, and UPnP XML portmap parsers (for fuzz testing).
#[cfg(feature = "test-util")]
#[doc(hidden)]
pub use inet::portmap::fuzz_portmap;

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
    v == "1"
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("yes")
        || v.eq_ignore_ascii_case("true")
}

/// Whether an env switch is explicitly disabled (`0`/`off`/`false`/`no`).
pub(crate) fn env_off(v: &str) -> bool {
    v == "0"
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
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
        let mut accepted = accept_with_deadline(&listener, Duration::from_secs(5))
            .expect("expected loopback connection");
        assert!(t0.elapsed() < Duration::from_secs(3));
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
mod env_bool_tests {
    use super::{env_off, env_on};

    #[test]
    fn env_on_matches_ascii_case_insensitively_without_trimming() {
        for v in [
            "1", "on", "ON", "On", "yes", "YES", "YeS", "true", "TRUE", "True",
        ] {
            assert!(env_on(v), "expected env_on({v:?}) == true");
        }
        for v in [
            "0", "off", "false", "no", "", " ", " 1 ", " true ", "auto", "2", "enabled",
        ] {
            assert!(!env_on(v), "expected env_on({v:?}) == false");
        }
    }

    #[test]
    fn env_off_matches_ascii_case_insensitively_without_trimming() {
        for v in [
            "0", "off", "OFF", "Off", "false", "FALSE", "FaLsE", "no", "NO", "No",
        ] {
            assert!(env_off(v), "expected env_off({v:?}) == true");
        }
        for v in [
            "1", "on", "yes", "true", "", " ", " 0 ", " false ", "auto", "2", "disabled",
        ] {
            assert!(!env_off(v), "expected env_off({v:?}) == false");
        }
    }
}
