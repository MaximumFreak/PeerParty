//! Public configuration, host callbacks, and runtime status types for the internet layer.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::id::PeerId;

use super::bridge::DirectTunnel;
use super::code::RoomCode;
use super::stun::Nat;
use super::{dht, disc, public, stun};

/// A peer that connects again from another address while its old session has been
/// quiet this long (two keepalives missed: the old copy is gone, e.g. a game restarted)
/// replaces the old session instead of waiting out DEAD_AFTER. A test may set
/// `Config::replace_quiet` shorter.
pub(super) const REPLACE_QUIET: Duration = Duration::from_secs(10);

/// Errors returned when parsing internet configuration from environment variables.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// `PEERPARTY_ROOM` was set to a value that failed room-code parsing.
    #[error("PEERPARTY_ROOM isn't a valid room code (peerparty --new-room makes one)")]
    InvalidRoomCode,
    /// A port environment variable did not parse as a `u16`.
    #[error("{var}={value} isn't a port")]
    InvalidPort {
        /// Name of the offending environment variable.
        var: &'static str,
        /// Raw value that failed to parse.
        value: String,
    },
}

/// What the internet layer does, from `PEERPARTY_ROOM` and friends or set by a test.
#[derive(Clone, Debug)]
pub struct Config {
    /// Shared room code used for discovery and handshake authentication.
    pub room: RoomCode,
    /// Our UDP port (0: any). A fixed one can be forwarded on the router.
    pub port: u16,
    /// Addresses to punch besides what the DHT finds ("host:port").
    pub peers: Vec<String>,
    /// Use the public DHT.
    pub dht: bool,
    /// DHT bootstrap nodes (`host:port`).
    pub bootstrap: Vec<String>,
    /// STUN servers ("host:port"); none skips STUN.
    pub stun: Vec<String>,
    /// Optional zero-knowledge UDP relay ("host:port", `PEERPARTY_INET_RELAY`) for
    /// peers behind symmetric NAT / CGNAT when direct hole punching fails.
    pub relay: Option<String>,
    /// Where good DHT nodes are kept between runs.
    pub node_cache: Option<PathBuf>,
    /// Accept DHT nodes on private addresses (a test's local DHT).
    pub allow_private: bool,
    /// Drops this share (percent) of outgoing tunnel packets: tests only.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub loss_percent: u8,
    /// Public sessions (`room` is then `RoomCode::public()`).
    pub public: Option<public::PublicCfg>,
    /// Ask the router to forward our UDP port (PCP, NAT-PMP or UPnP), and announce the
    /// forwarded port. Off in loopback mode and with `PEERPARTY_INET_PORTMAP=0`.
    pub portmap: bool,
    /// Prefer a direct IPv6 path to a peer when both sides have one (`PEERPARTY_IPV6=0`: off).
    pub ipv6: bool,
    /// Rooms: the key that signs our handshakes (this player's, filled in by the
    /// engine; a fresh one when `None`). A member's id must be its key's hash, which
    /// stops one from passing as another. Public sessions use `public`'s instead.
    pub room_key: Option<Arc<public::IdentityKey>>,
    /// Quiet time before a restarted player's new handshake replaces the old session.
    /// Production is 10s (`REPLACE_QUIET`); tests set a shorter one.
    #[doc(hidden)]
    pub replace_quiet: Duration,
    /// How soon a DHT lookup is repeated in the first two minutes, while no one is
    /// connected. Production is 15s (`EARLY_LOOKUP_EVERY`): two copies started together
    /// announce at the same moment and find each other only on the next lookup, so
    /// tests on a local DHT set a shorter one.
    #[doc(hidden)]
    pub early_lookup_every: Duration,
}

impl Config {
    /// Creates a default internet configuration for `room`.
    pub fn new(room: RoomCode) -> Config {
        Config {
            room,
            port: 0,
            peers: Vec::new(),
            dht: true,
            bootstrap: dht::BOOTSTRAP.iter().map(|s| s.to_string()).collect(),
            stun: stun::SERVERS.iter().map(|s| s.to_string()).collect(),
            relay: None,
            node_cache: crate::sys::data_dir().map(|d| d.join("dht-nodes.txt")),
            allow_private: false,
            #[cfg(any(test, feature = "test-util"))]
            loss_percent: 0,
            public: None,
            portmap: !crate::loopback_only(),
            ipv6: true,
            room_key: None,
            replace_quiet: REPLACE_QUIET,
            early_lookup_every: disc::EARLY_LOOKUP_EVERY,
        }
    }

    /// Public sessions: anyone online with the same game who also has them on.
    pub fn public(p: public::PublicCfg) -> Config {
        let mut c = Config::new(RoomCode::public());
        c.node_cache = crate::sys::data_dir().map(|d| d.join("dht-nodes-public.txt"));
        c.public = Some(p);
        c
    }

    /// `PEERPARTY_PUBLIC=1` turns public sessions on (`Ok(None)`: off).
    /// `PEERPARTY_PUBLIC_PORT` picks their UDP port; `PEERPARTY_PUBLIC_NAME` the name
    /// shown; the DHT and STUN settings are shared with rooms.
    pub fn public_from_env() -> Result<Option<Config>, ConfigError> {
        if !crate::env_var(crate::env::PUBLIC)
            .is_some_and(|v| crate::env::parse_bool(&v) == Some(true))
        {
            return Ok(None);
        }
        let mut p = public::PublicCfg::standard();
        // `PEERPARTY_PUBLIC_FRIENDS_ONLY=1`: only keys on the friends list connect.
        p.friends_only = crate::env_var(crate::env::PUBLIC_FRIENDS_ONLY)
            .is_some_and(|v| crate::env::parse_bool(&v) == Some(true));
        // The name public players see: chosen for them, else the one chosen in Settings.
        p.name =
            crate::env_var(crate::env::PUBLIC_NAME).or_else(|| crate::env_var(crate::env::NAME));
        let mut c = Config::public(p);
        if let Some(p) = crate::env_var(crate::env::PUBLIC_PORT) {
            c.port = p.parse().map_err(|_| ConfigError::InvalidPort {
                var: crate::env::PUBLIC_PORT,
                value: p,
            })?;
        }
        c.apply_shared_env();
        Ok(Some(c))
    }

    fn apply_shared_env(&mut self) {
        if crate::env_var(crate::env::INET_DHT).as_deref() == Some("0") {
            self.dht = false;
        }
        if let Some(b) = crate::env_var(crate::env::INET_BOOTSTRAP) {
            self.bootstrap = crate::env_list(&b);
        }
        if let Some(s) = crate::env_var(crate::env::INET_STUN) {
            self.stun = crate::env_list(&s);
        }
        if let Some(r) = crate::env_var(crate::env::INET_RELAY) {
            self.relay = if r == "0" || r.eq_ignore_ascii_case("off") {
                None
            } else {
                Some(r)
            };
        }
        if crate::env_var(crate::env::INET_PORTMAP).as_deref() == Some("0") {
            self.portmap = false;
        }
        if crate::env_var(crate::env::IPV6).as_deref() == Some("0") {
            self.ipv6 = false;
        }
    }

    /// From the environment: `PEERPARTY_ROOM` turns internet play on. `Ok(None)` when it's
    /// off, `Err` for a code that doesn't read.
    ///
    /// - `PEERPARTY_INET_PORT`: our UDP port (default: any)
    /// - `PEERPARTY_INET_PEERS`: addresses to punch, comma-separated `host:port`
    /// - `PEERPARTY_INET_DHT=0`: no DHT (only `PEERPARTY_INET_PEERS`)
    /// - `PEERPARTY_INET_BOOTSTRAP`, `PEERPARTY_INET_STUN`: other servers (`0`: none)
    pub fn from_env() -> Result<Option<Config>, ConfigError> {
        let Some(code) = crate::env_var(crate::env::ROOM) else {
            return Ok(None);
        };
        if code == "0" || code.eq_ignore_ascii_case("off") {
            return Ok(None);
        }
        let room = RoomCode::parse(&code).ok_or(ConfigError::InvalidRoomCode)?;
        let mut c = Config::new(room);
        if let Some(p) = crate::env_var(crate::env::INET_PORT) {
            c.port = p.parse().map_err(|_| ConfigError::InvalidPort {
                var: crate::env::INET_PORT,
                value: p,
            })?;
        }
        if let Some(p) = crate::env_var(crate::env::INET_PEERS) {
            c.peers = crate::env_list(&p);
        }
        c.apply_shared_env();
        Ok(Some(c))
    }
}

/// What the internet layer needs from the engine.
pub trait Host: Send + Sync + 'static {
    /// Returns this peer's identifier.
    fn me(&self) -> PeerId;
    /// Returns this peer's display name.
    fn name(&self) -> String;
    /// Returns the active game identifier used for discovery.
    fn game(&self) -> String;
    /// Whether the mesh already has this peer (over the LAN, or a tunnel).
    fn knows(&self, id: PeerId) -> bool;
    /// Attaches a direct in-process tunnel transport to the local mesh (`expect`: `Some(id)`
    /// when our side speaks first in the mesh handshake, `None` when the peer does).
    fn attach_tunnel(&self, tunnel: DirectTunnel, expect: Option<PeerId>) -> io::Result<()>;
    /// Delivers an authenticated mesh datagram received over the tunnel identified by `mesh`.
    fn tunnel_dgram(&self, mesh: SocketAddr, data: &[u8]);
    /// Delivers a batch of authenticated mesh datagrams received over tunnels.
    fn tunnel_dgrams(&self, dgrams: &[(SocketAddr, &[u8])]) {
        for &(mesh, data) in dgrams {
            self.tunnel_dgram(mesh, data);
        }
    }
    /// A tunnel is about to carry the mesh connection whose synthetic address (as our mesh
    /// sees it) is `mesh`, a loopback address. Called before any of the peer's bytes pass.
    fn tunnel_up(&self, mesh: SocketAddr, t: Tunnel);
    /// The tunnel under that mesh connection ended; `leaving`: its peer left for good
    /// (said so, or we dropped it), so it isn't waited for.
    fn tunnel_down(&self, mesh: SocketAddr, leaving: bool);
    /// The tunnel's bridge has handed our mesh everything that came and closed its end
    /// of that mesh connection: the connection should end now, and is cut if it doesn't.
    fn tunnel_closed(&self, mesh: SocketAddr);
    /// Appends a diagnostic line to the engine log.
    fn log(&self, line: &str);
}

/// What the engine learns about a mesh connection that runs through a tunnel. No
/// address: the engine (and so the overlay and games) never gets the peer's.
#[derive(Clone, Debug, PartialEq)]
pub struct Tunnel {
    /// Remote peer identifier.
    pub id: PeerId,
    /// A public session (else a room).
    pub public: bool,
    /// The player's key fingerprint (public sessions).
    pub key: Option<String>,
    /// Sanitized display name of the remote peer.
    pub name: String,
}

/// One peer as the internet layer sees it.
#[derive(Clone, Debug)]
pub struct PeerStatus {
    /// The peer's address as logs show it (`redact::addr`): a tag unless debugging.
    pub tag: String,
    /// Its key fingerprint (public sessions).
    pub key: Option<String>,
    /// Remote peer identifier once the handshake completes.
    pub id: Option<PeerId>,
    /// Remote peer display name.
    pub name: String,
    /// The handshake finished.
    pub connected: bool,
    /// The mesh connection runs through this tunnel.
    pub bridged: bool,
    /// Smoothed round-trip time estimate, if measured.
    pub rtt: Option<Duration>,
    /// Total stream segments retransmitted to this peer.
    pub resent: u64,
    /// The tunnel runs over a direct IPv6 path (else IPv4).
    pub ipv6: bool,
    /// The tunnel forwards encrypted packets through the configured UDP relay.
    pub relayed: bool,
}

/// Redacted status snapshot of the running internet layer.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// The room's fingerprint (never its code).
    pub room: String,
    /// Public sessions (else a room).
    pub public_mode: bool,
    /// Our key's fingerprint (public sessions).
    pub identity: Option<String>,
    /// Players on the block list.
    pub blocked: usize,
    /// Local UDP port bound for internet traffic.
    pub local_port: u16,
    /// Whether we know our address on the internet (from STUN or the DHT), as logs
    /// show it: hidden but for the port unless debugging.
    pub public: Option<String>,
    /// Classified NAT behavior from STUN answers.
    pub nat: Nat,
    /// Observed port-allocation stride across STUN servers (when symmetric NAT is consistent).
    pub nat_stride: Option<i32>,
    /// Whether we are registered with the configured UDP relay.
    pub relay_connected: bool,
    /// The router forwarding our port: how, and the external port (never the address).
    pub port_map: Option<String>,
    /// Total valid DHT responses received.
    pub dht_replies: u64,
    /// Number of responsive DHT nodes currently cached.
    pub dht_nodes: usize,
    /// Number of candidate peer addresses currently tracked.
    pub candidates: usize,
    /// Per-peer tunnel status entries, sorted by redacted tag.
    pub peers: Vec<PeerStatus>,
}
