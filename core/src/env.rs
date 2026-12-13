//! `PEERPARTY_*` environment variable names read by `peerparty_core`.
//!
//! `peerparty_core` intentionally has no dependency on `peerparty_protocol`, so these
//! constants mirror the canonical definitions in `protocol/src/env.rs` in one place.

/// PeerParty's data directory override.
pub(crate) const DATA_DIR: &str = "PEERPARTY_DATA_DIR";
/// The player's display name, and the second copy's on the same PC.
pub(crate) const NAME: &str = "PEERPARTY_NAME";
pub(crate) const OTHER_NAME: &str = "PEERPARTY_OTHER_NAME";
/// `1`: bind sockets to `127.0.0.1` and suppress broadcast beacons (tests).
pub(crate) const LOOPBACK: &str = "PEERPARTY_LOOPBACK";
/// `0`: disable UDP LAN discovery beacons.
pub(crate) const LAN_DISCOVERY: &str = "PEERPARTY_LAN_DISCOVERY";
/// Static LAN peer endpoints (`host:port`, comma/semicolon/space separated).
pub(crate) const PEERS: &str = "PEERPARTY_PEERS";
/// The internet switch: off keeps a room code or public sessions from starting.
pub(crate) const INTERNET: &str = "PEERPARTY_INTERNET";
/// A room code for internet play.
pub(crate) const ROOM: &str = "PEERPARTY_ROOM";
/// Public sessions on/off and their settings.
pub(crate) const PUBLIC: &str = "PEERPARTY_PUBLIC";
pub(crate) const PUBLIC_FRIENDS_ONLY: &str = "PEERPARTY_PUBLIC_FRIENDS_ONLY";
pub(crate) const PUBLIC_NAME: &str = "PEERPARTY_PUBLIC_NAME";
pub(crate) const PUBLIC_PORT: &str = "PEERPARTY_PUBLIC_PORT";
pub(crate) const PUBLIC_VOICE: &str = "PEERPARTY_PUBLIC_VOICE";
/// Internet transport and discovery overrides.
pub(crate) const INET_DHT: &str = "PEERPARTY_INET_DHT";
pub(crate) const INET_BOOTSTRAP: &str = "PEERPARTY_INET_BOOTSTRAP";
pub(crate) const INET_STUN: &str = "PEERPARTY_INET_STUN";
pub(crate) const INET_RELAY: &str = "PEERPARTY_INET_RELAY";
pub(crate) const INET_PORTMAP: &str = "PEERPARTY_INET_PORTMAP";
pub(crate) const INET_PORT: &str = "PEERPARTY_INET_PORT";
pub(crate) const INET_PEERS: &str = "PEERPARTY_INET_PEERS";
pub(crate) const INET_DEBUG: &str = "PEERPARTY_INET_DEBUG";
pub(crate) const IPV6: &str = "PEERPARTY_IPV6";
/// Test-only turn count override for `test_ports`.
#[cfg(any(test, feature = "test-util"))]
pub(crate) const TEST_TURNS: &str = "PEERPARTY_TEST_TURNS";
