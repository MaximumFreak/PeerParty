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
pub use lan::{ChanInfo, ChanState, ChannelKind, CloseReason, Event, JoinCheck, Lan, LobbyError, MemberStatus, Options, PUBLIC_VALUE_BYTES, PUBLIC_VALUE_BYTES_LONG, Packet, SendResult, Trust, allow_longer_public_values, choose_internet, internet_wanted};
#[cfg(any(test, feature = "test-util"))]
pub use lan::{TestIntervals, TestTiming};
pub use lobby::{
    Attr, Filter, Lobby, Member, Op, Permission, Query, Value, find_attr, remove_attr, set_attr,
};
pub use mesh::DISCOVERY_PORT;
pub use wire::JoinResult;

/// `PEERPARTY_LOOPBACK=1`: sockets bind to 127.0.0.1 and no beacons are broadcast, so
/// nothing listens on the network (the tests: no Windows Firewall prompts). Copies on one
/// PC still meet through the peer board.
pub fn loopback_only() -> bool {
    std::env::var("PEERPARTY_LOOPBACK").is_ok_and(|v| v == "1")
}

/// The IPv4 addresses this PC has on its network interfaces (loopback included), as the
/// system lists them. Opens no socket.
pub fn local_ipv4() -> Vec<std::net::Ipv4Addr> {
    sys::ipv4_networks().into_iter().map(|(a, _)| std::net::Ipv4Addr::from(a)).collect()
}

/// A discovery beacon as a copy of `game` with `id` listening on TCP `port` sends it
/// (tests: a peer that answers beacons but can't be reached).
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub fn test_beacon(game: &str, id: PeerId, port: u16) -> Vec<u8> {
    wire::Beacon { game: game.into(), id, port }.encode()
}

/// The address PeerParty's sockets bind to: every interface, or loopback only.
pub fn bind_ip() -> std::net::Ipv4Addr {
    if loopback_only() { std::net::Ipv4Addr::LOCALHOST } else { std::net::Ipv4Addr::UNSPECIFIED }
}

/// Encodes `s` as a NUL-terminated UTF-16 string for Win32 wide APIs.
pub fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A setting from the environment: trimmed, `None` when unset or empty.
pub(crate) fn env_var(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Splits a comma/semicolon/whitespace-separated env list; `"0"` means an empty list.
pub(crate) fn env_list(v: &str) -> Vec<String> {
    if v == "0" {
        return Vec::new();
    }
    v.split([',', ';', ' ']).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

/// Whether an env switch is explicitly enabled (`1`/`on`/`yes`/`true`).
pub(crate) fn env_on(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "yes" | "true")
}

/// Whether an env switch is explicitly disabled (`0`/`off`/`false`/`no`).
pub(crate) fn env_off(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
}

/// Polls a loopback `listener` for one incoming TCP stream until `wait` elapses,
/// switching the accepted stream back to blocking mode.
pub(crate) fn accept_with_deadline(
    listener: &std::net::TcpListener,
    wait: std::time::Duration,
    poll: std::time::Duration,
) -> Option<std::net::TcpStream> {
    listener.set_nonblocking(true).ok()?;
    let deadline = std::time::Instant::now() + wait;
    loop {
        match listener.accept() {
            Ok((stream, _)) => return stream.set_nonblocking(false).ok().map(|()| stream),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) && std::time::Instant::now() < deadline => {
                std::thread::sleep(poll);
            }
            Err(_) => return None,
        }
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
