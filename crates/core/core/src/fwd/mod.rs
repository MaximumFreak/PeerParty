//! Games where a player types the host's IP address (no lobby SDK): the forwarder carries
//! their plain UDP and TCP traffic over the mesh, so they work with internet peers too.
//!
//! Each peer has a synthetic stand-in address (RFC 1918 `10.240.0.0/12` by default when
//! no local network adapter overlaps it, falling back to `198.18.0.0/15` on overlap; never
//! its real address). The hook rewrites the game's socket calls:
//!
//! - UDP: a `sendto` to stand-in:P goes to a local "alias" socket instead
//!   (`udp_dest`), which carries the datagram to the peer with a `[dst, src]` port
//!   header. The peer hands it to its own game from a matching alias, and replies take
//!   the same path back. `recvfrom` shows the alias as stand-in:P (`udp_from`).
//! - TCP: a `connect` to stand-in:P connects to a one-shot local listener instead
//!   (`tcp_dest`). Its stream travels as a reliable channel `peerparty-ip:t:P:n`; the
//!   peer connects to its game's port P on loopback and pumps the bytes back, with a
//!   1 MiB window so one stream can't fill the connection's send queue.
//!
//! The peer only delivers to ports its own game process has open (checked against the
//! system's socket tables), so a peer can't reach anything else on that PC. PeerParty's
//! own sockets in that process (the mesh's listener, the tunnels' ends, a local stand-in
//! service: `own`) are not the game's and are never delivered to: a peer that reached the
//! mesh this way would arrive from loopback and be taken for a player on this PC.
//!
//! A port the game keeps to this PC (a socket bound to 127.0.0.1 or `::1` only: a debug
//! console, an admin page, a local control port) isn't for strangers: public players are
//! never delivered to one. Friends (LAN and room players) still are, as they would be
//! if PeerParty weren't in between and the game listened everywhere: they're people the
//! player chose to play with. (Tests bind everything to loopback, so `loopback_only()`
//! mode lifts this unless a test turns it on, `keep_loopback_private`.) TCP goes to the
//! IPv4 address the game's socket has; `[::1]` is tried only when the game has an IPv6
//! socket on that port, so a stream never lands in another program's socket.
//!
//! Stand-ins are 17 bits of a hash of the peer's id, so two peers can have the same one
//! (and a stranger can pick an id to make it so). An address then means the peer we
//! trust most, and of those the one here longest (`Lan::peers_by_standing`): a public
//! player can't take over the address a friend or a LAN player already answers at.

use crate::sync::{Condvar, Mutex, RwLock};
use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{IoSlice, Read, Write};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream,
    UdpSocket,
};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Weak};
use std::thread;
use std::time::{Duration, Instant};

use crate::redact::{stand_in, vlan_ip};
use crate::{Event, Lan, Packet, PeerId, SendResult, Trust};

mod lan_beacon;
mod owned;
mod relay;
mod tcp;
#[cfg(test)]
mod tests;
mod udp;

pub use lan_beacon::{
    MAX_LAN_BEACON_BYTES, describe_unrewritten_lan_beacon, may_be_lan_beacon_reply,
    rewrite_lan_beacon_host_ip,
};
use owned::*;
pub use owned::{
    default_rfc1918_stand_in, is_routable, is_stand_in, is_vlan_backing, is_vlan_ip,
    local_overlaps_vlan_range,
};
use relay::{detect_primary_net, should_relay_peer};
use tcp::*;
use udp::*;
pub use udp::{is_excluded_broadcast, parse_udp_frame};

/// Every socket name the forwarder uses starts with this.
pub const PREFIX: &str = "peerparty-ip:";
const UDP_SOCKET: &str = "peerparty-ip:u";
const TCP_PREFIX: &str = "peerparty-ip:t:";
const DATA: u8 = 0;
const CONTROL: u8 = 1;
const EOF: u8 = 0;
const ACK: u8 = 1;
const OPEN: u8 = 2;
/// Everything the peer sent us is written to our game (after its `EOF`): the peer may
/// close the channel once it has this and is done itself, since closing drops anything
/// still queued.
const DONE: u8 = 3;
/// Bytes a stream may have in flight before it waits for the peer's acks.
const WINDOW: u64 = 1 << 20;
/// Receive-side cap per TCP stream: headroom over `WINDOW + CHUNK` so an honest peer
/// never hits it, while a peer ignoring `WINDOW` can't exhaust memory.
const RECV_QUEUE_MAX: usize = (2 * WINDOW) as usize;
const ACK_EVERY: u64 = 64 << 10;
const CHUNK: usize = 16 << 10;
/// Maximum queued TCP chunks coalesced into one `write_vectored` call.
const TCP_WRITE_BATCH: usize = 32;
/// Maximum UDP datagrams drained per wake on a readable alias socket.
const UDP_RECV_BATCH: usize = 8;
const UDP_IDLE: Duration = Duration::from_secs(120);
const UDP_TOUCH_THROTTLE_MS: u64 = 250;
const UDP_SWEEP_INTERVAL: Duration = Duration::from_secs(1);
const MAX_UDP_PER_PEER: usize = 64;
const MAX_TCP_PER_PEER: usize = 32;
/// Global caps on forwarded aliases and streams from `Trust::Public` peers so many
/// strangers together can't exhaust sockets or threads.
const MAX_PUBLIC_UDP_TOTAL: usize = 256;
const MAX_PUBLIC_TCP_TOTAL: usize = 128;
/// Per-public-peer token bucket for unsolicited inbound UDP (discovery probes/adverts to
/// ports we haven't replied to that peer on yet); active gameplay traffic bypasses this.
const PUBLIC_UNSOLICITED_UDP_BURST: f32 = 32.0;
const PUBLIC_UNSOLICITED_UDP_EVERY: Duration = Duration::from_millis(100);
const MAX_PUBLIC_BUDGET_PEERS: usize = 256;
const OPEN_WAIT: Duration = Duration::from_secs(10);
/// How long a port found in the socket tables counts as still open.
const OWNER_CACHE: Duration = Duration::from_secs(5);
/// How long the list of peers behind stand-in addresses is used before it's read again.
const PEERS_FRESH: Duration = Duration::from_secs(2);
/// A port that isn't in the tables we read is looked for again (the game may have just
/// opened it) only once they're this old: a peer naming one port after another can't
/// make us read the system's socket tables for each. Short, because until then a socket
/// the game has only just opened gets nothing (answers to what the game itself sent
/// don't wait for this, see `packet`).
const OWNER_REFRESH: Duration = Duration::from_millis(50);
/// Packets handled before the pump looks at the engine's events again.
const PUMP_BATCH: usize = 512;
/// Biggest UDP payload the forwarder hands to a local socket (IPv4 UDP max).
const MAX_UDP_PAYLOAD: usize = 65_507;
/// Biggest broadcast/multicast payload relayed to internet peers.
pub const MAX_BROADCAST_PAYLOAD: usize = 4096;
/// Internet peers a single relayed broadcast fans out to, at most.
const MAX_BROADCAST_PEERS: usize = 64;
/// Outbound broadcast relay rate limit (burst, then 1 per interval).
const BROADCAST_BURST: f32 = 16.0;
const BROADCAST_EVERY: Duration = Duration::from_millis(100);
/// How often local adapter subnet-broadcast addresses are refreshed.
const SUBNETS_FRESH: Duration = Duration::from_secs(30);

#[derive(Default)]
struct PacketCache {
    udp: Option<((PeerId, u16, u16), Arc<Alias>)>,
    tcp: Option<Arc<Tcp>>,
}

impl PacketCache {
    fn clear(&mut self) {
        self.udp = None;
        self.tcp = None;
    }

    fn tcp_hit(&self, peer: PeerId, socket: &str) -> bool {
        self.tcp.as_ref().is_some_and(|t| {
            t.peer == peer && t.socket == socket && !t.closed.load(Ordering::Acquire)
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Proto {
    Udp,
    Tcp,
}

#[derive(Default)]
struct PeerCache {
    peers: HashMap<Ipv4Addr, PeerId>,
    vlan_peers: HashMap<Ipv4Addr, PeerId>,
    peers_at: Option<Instant>,
}

impl PeerCache {
    fn find(&self, ip: Ipv4Addr, vlan_lookup: bool) -> Option<PeerId> {
        let map = if vlan_lookup {
            &self.vlan_peers
        } else {
            &self.peers
        };
        map.get(&ip).copied()
    }
}

#[derive(Default)]
struct St {
    tcp: HashMap<(PeerId, String), Arc<Tcp>>,
    /// Client-side TCP listeners handed out by `tcp_dest`: local listener addr -> (id, original stand-in dest, pending peer until accepted into `tcp`).
    tcp_dests: HashMap<SocketAddrV4, (u64, SocketAddrV4, Option<PeerId>)>,
    /// Streams a peer asked for that are still connecting to the game: they count toward
    /// its limit, and one closed (or whose peer left) meanwhile is dropped once connected.
    connecting: HashSet<(PeerId, String)>,
    /// The ports this process has open, and when the socket tables were read.
    owned: Option<(Instant, Owned)>,
    /// Same-PC virtual LAN slot peers: already reached directly over kernel loopback, so
    /// `relay_broadcast` skips them to avoid duplicate broadcast delivery.
    local_peers: HashSet<PeerId>,
    /// Per-public-peer token bucket for unsolicited inbound UDP frames.
    pub_udp_budget: HashMap<PeerId, (f32, Instant)>,
    subnets: Vec<Ipv4Addr>,
    subnets_at: Option<Instant>,
    /// Primary default-route IPv4 address and its netmask (refreshed with `SUBNETS_FRESH`).
    primary_net: Option<(Ipv4Addr, Ipv4Addr)>,
    primary_net_at: Option<Instant>,
    bcast_tokens: f32,
    bcast_at: Option<Instant>,
}

/// One per process: carries typed-IP traffic for the game over `lan`.
pub struct Forwarder {
    lan: Lan,
    st: Mutex<St>,
    /// Read-mostly stand-in / virtual LAN peer address cache, kept separate from `st` so
    /// per-packet `udp_dest` / `peer_at` lookups take a shared read lock on the fresh-hit
    /// path instead of contending with TCP state and owner-table refreshes.
    /// Lock order: never acquire `st` while holding `peer_cache`.
    peer_cache: RwLock<PeerCache>,
    /// Read-mostly UDP alias routing tables (`udp` and `by_addr`), kept separate from
    /// `st` so per-packet `udp_dest` / `udp_from` lookups don't contend with the pump thread.
    /// Lock order: never acquire `st` while holding `udp_routes`.
    udp_routes: RwLock<UdpRoutes>,
    /// Single lazily-started reactor thread multiplexing all active UDP alias sockets.
    /// Lock order: `udp_reactor` before `udp_routes`; never hold `st` when locking `udp_reactor`.
    udp_reactor: UdpReactor,
    #[cfg(test)]
    udp_idle_ms: AtomicU64,
    me: Weak<Forwarder>,
    pumping: AtomicBool,
    /// The pump thread's (`ensure_pump`): it holds the forwarder only by `me`, a moment
    /// at a time, so dropping the last handle drops the forwarder (and its `Lan`), and
    /// the drop tells the pump to stop.
    pump: Arc<Pump>,
    /// The hook ticks the engine and hands us its events; `None`: we do it ourselves.
    tick: Option<fn()>,
    next: AtomicU64,
    /// Streams a peer asked for that were refused: their log lines are thinned out.
    refused: AtomicU64,
    /// Forwarded LAN beacon replies whose embedded host IPv4 was rewritten to a stand-in.
    beacon_rewrites: AtomicU64,
    /// Inbound LAN beacon replies that were not rewritten: thinned out.
    beacon_misses: AtomicU64,
    /// Inbound non-beacon replies to `last_bcast_local`: thinned out separately so
    /// gameplay traffic on a shared broadcast port cannot starve `beacon_misses`.
    bcast_reply_misses: AtomicU64,
    /// Most recent local UDP port that sent a relayed broadcast (for reply diagnostics).
    last_bcast_local: AtomicU16,
    /// Public players are kept off ports the game bound to loopback only (see the
    /// module docs). Off in `loopback_only()` mode, where every socket is on loopback.
    loopback_private: AtomicBool,
    /// Some UDP alias is on a LAN address (a game socket bound to one gets its peers'
    /// datagrams from there): senders that aren't loopback are looked up too.
    lan_aliases: AtomicBool,
    /// Signalled when an incoming TCP stream finishes registering in `st.tcp` or fails.
    tcp_cv: Condvar,
    /// Count of connecting + active server-side (`!opener`) TCP streams for lock-free fast paths.
    incoming_tcp: AtomicUsize,
    /// Fast lock-free check: true when broadcasts should be relayed (internet peers, or
    /// remote-PC LAN peers while `vlan_mode` is active or outside our primary subnet).
    has_relay: AtomicBool,
    /// Monotonic origin for `relay_checked_ms`.
    born: Instant,
    /// Elapsed ms since `born` when `has_relay` was last computed.
    relay_checked_ms: AtomicU64,
    /// Virtual LAN mode (`hook/src/net/vlan.rs`): remote peers display in `10.240.0.0/12`
    /// and broadcasts also relay to remote-PC LAN peers.
    vlan_mode: AtomicBool,
    /// RFC 1918 internet stand-in mode: defaults `true` unless a local adapter overlaps
    /// `10.240.0.0/12`, kept separate from `vlan_mode` relay and vLAN fan-out behavior.
    rfc1918_stand_in: AtomicBool,
    log: fn(&str),
}

#[derive(Default)]
struct Pump {
    /// Set when the forwarder drops.
    stop: AtomicBool,
    /// Set by the pump thread as it ends.
    done: AtomicBool,
}

/// Why a peer's traffic for a port isn't handed to our game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refused {
    /// The port is one of PeerParty's own sockets.
    Own,
    /// Our game has nothing there.
    NotOpen,
    /// The game keeps it to this PC, and the peer is a public player.
    LoopbackOnly,
}

impl Refused {
    fn why(self) -> &'static str {
        match self {
            Refused::Own => "that port is peerparty's own, not the game's",
            Refused::NotOpen => "the game isn't listening there",
            Refused::LoopbackOnly => {
                "the game keeps that port to this PC (bound to loopback), and public players don't get those"
            }
        }
    }
}

impl Forwarder {
    /// `tick` runs every few ms on the pump thread; it should tick the engine and pass
    /// prefixed channel events and `PeerLeft` to `event`. With `None` the forwarder ticks
    /// and polls `lan` itself (it then sees every event; only for a process with no
    /// other user of `lan`).
    pub fn new(lan: Lan, tick: Option<fn()>, log: fn(&str)) -> Arc<Forwarder> {
        let rfc1918 = default_rfc1918_stand_in();
        if !rfc1918 {
            log("ipfwd: local adapter overlaps 10.240.0.0/12; falling back to 198.18.0.0/15");
        }
        let fwd = Arc::new_cyclic(|me| Forwarder {
            lan,
            st: Mutex::new(St::default()),
            peer_cache: RwLock::new(PeerCache::default()),
            udp_routes: RwLock::new(UdpRoutes::default()),
            udp_reactor: UdpReactor::new(),
            #[cfg(test)]
            udp_idle_ms: AtomicU64::new(0),
            me: me.clone(),
            pumping: AtomicBool::new(false),
            pump: Arc::new(Pump::default()),
            tick,
            next: AtomicU64::new(1),
            refused: AtomicU64::new(0),
            beacon_rewrites: AtomicU64::new(0),
            beacon_misses: AtomicU64::new(0),
            bcast_reply_misses: AtomicU64::new(0),
            last_bcast_local: AtomicU16::new(0),
            loopback_private: AtomicBool::new(!crate::loopback_only()),
            lan_aliases: AtomicBool::new(false),
            tcp_cv: Condvar::new(),
            incoming_tcp: AtomicUsize::new(0),
            has_relay: AtomicBool::new(false),
            born: Instant::now(),
            relay_checked_ms: AtomicU64::new(0),
            vlan_mode: AtomicBool::new(false),
            rfc1918_stand_in: AtomicBool::new(rfc1918),
            log,
        });
        fwd.refresh_relay_flags();
        fwd
    }

    /// Enables or disables virtual LAN mode (`10.240.0.0/12` and remote-PC broadcast relay).
    pub fn set_vlan_mode(&self, on: bool) {
        self.vlan_mode.store(on, Ordering::Relaxed);
        self.refresh_relay_flags();
    }

    /// Returns whether virtual LAN mode is currently enabled.
    pub fn vlan_mode(&self) -> bool {
        self.vlan_mode.load(Ordering::Relaxed)
    }

    /// Returns whether RFC 1918 (`10.240.0.0/12`) internet stand-in mode is enabled.
    pub fn rfc1918_stand_in(&self) -> bool {
        self.rfc1918_stand_in.load(Ordering::Relaxed)
    }

    /// Overrides RFC 1918 internet stand-in mode (tests only; leaves `vlan_mode` untouched).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn set_rfc1918_stand_in(&self, on: bool) {
        self.rfc1918_stand_in.store(on, Ordering::Relaxed);
    }

    /// Whether `10.240.0.0/12` is actively used and routed (`vlan_mode` or RFC 1918 stand-in).
    pub fn routes_vlan_ip(&self) -> bool {
        self.vlan_mode.load(Ordering::Relaxed) || self.rfc1918_stand_in.load(Ordering::Relaxed)
    }

    /// Always routes `198.18.0.0/15`; routes `10.240.0.0/12` only when `routes_vlan_ip()`.
    pub fn is_routable_ip(&self, ip: Ipv4Addr) -> bool {
        is_stand_in(ip) || (is_vlan_ip(ip) && self.routes_vlan_ip())
    }

    /// Records the `PeerId`s of copies running on this PC's local virtual LAN board so
    /// `relay_broadcast` skips them (local loopback fan-out already reaches them).
    pub fn set_local_peers(&self, peers: &[PeerId]) {
        {
            let mut st = self.st.lock();
            st.local_peers.clear();
            st.local_peers.extend(peers.iter().copied());
        }
        self.refresh_relay_flags();
    }

    /// Whether any server-side forwarded TCP stream is connecting or active.
    pub fn has_incoming_tcp(&self) -> bool {
        self.incoming_tcp.load(Ordering::Acquire) != 0
    }

    /// Fast check on the hook's broadcast path: true when at least one peer should
    /// receive relayed broadcasts (any internet peer, any remote-PC LAN peer in virtual
    /// LAN mode, or any non-loopback LAN peer outside our primary default-route subnet).
    /// When `false`, re-checks at most once per `SUBNETS_FRESH` so `primary_net` or
    /// peer-IP changes are picked up without another `PeerJoined` event.
    pub fn has_relay_peers(&self) -> bool {
        if self.has_relay.load(Ordering::Relaxed) {
            return true;
        }
        let now_ms = self.born.elapsed().as_millis() as u64;
        let last_ms = self.relay_checked_ms.load(Ordering::Relaxed);
        if now_ms.saturating_sub(last_ms) >= SUBNETS_FRESH.as_millis() as u64
            && self
                .relay_checked_ms
                .compare_exchange(last_ms, now_ms, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            self.refresh_relay_flags();
            return self.has_relay.load(Ordering::Relaxed);
        }
        false
    }

    fn primary_net(st: &mut St) -> Option<(Ipv4Addr, Ipv4Addr)> {
        if st
            .primary_net_at
            .is_none_or(|t| t.elapsed() >= SUBNETS_FRESH)
        {
            st.primary_net = detect_primary_net();
            st.primary_net_at = Some(Instant::now());
        }
        st.primary_net
    }

    fn update_relay_flags(&self, ids: &[PeerId]) {
        let vlan = self.vlan_mode.load(Ordering::Relaxed);
        let any_relay = if ids.is_empty() {
            false
        } else {
            let info = self.lan.relay_peer_info(ids);
            if info.iter().any(|(_, is_internet, _)| *is_internet) {
                true
            } else {
                let mut st = self.st.lock();
                let primary_net = if vlan {
                    None
                } else {
                    Self::primary_net(&mut st)
                };
                info.iter().any(|(peer, is_internet, game_ip)| {
                    let is_local_slot = st.local_peers.contains(peer);
                    let peer_ip = if is_local_slot { None } else { *game_ip };
                    should_relay_peer(*is_internet, peer_ip, is_local_slot, vlan, primary_net)
                })
            }
        };
        self.has_relay.store(any_relay, Ordering::Relaxed);
        self.relay_checked_ms
            .store(self.born.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    fn refresh_relay_flags(&self) {
        let peers: Vec<PeerId> = self.lan.peers().into_iter().map(|(p, _)| p).collect();
        self.update_relay_flags(&peers);
    }

    /// Whether a datagram's sender can be one of our aliases: a loopback one always
    /// can, another one only once an alias sits on a LAN address.
    pub fn may_be_alias(&self, from: IpAddr) -> bool {
        let ip = match from {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(from, IpAddr::V4),
            v4 => v4,
        };
        ip.is_loopback() || (ip.is_ipv4() && self.lan_aliases.load(Ordering::Relaxed))
    }

    /// Whether public players are kept off ports the game bound to loopback only. On
    /// unless in `loopback_only()` mode; tests turn it on to check it.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn keep_loopback_private(&self, on: bool) {
        self.loopback_private.store(on, Ordering::Relaxed);
    }

    fn arc(&self) -> Option<Arc<Forwarder>> {
        self.me.upgrade()
    }

    /// Logs a stream that was refused: the first few, then every power of two, since a
    /// peer can ask for as many as it likes.
    fn log_refused(&self, line: &str) {
        let n = self.refused.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 3 || n.is_power_of_two() {
            (self.log)(&format!("{line} ({n} refused so far)"));
        }
    }

    /// The peer behind a stand-in (`198.18.0.0/15`) or virtual LAN (`10.240.0.0/12`) address.
    /// `10.240.0.0/12` is only matched when `routes_vlan_ip()` is true.
    pub fn peer_at(&self, ip: Ipv4Addr) -> Option<PeerId> {
        let vlan_lookup = if is_stand_in(ip) {
            false
        } else if is_vlan_ip(ip) && self.routes_vlan_ip() {
            true
        } else {
            return None;
        };
        self.peer_at_kind(ip, vlan_lookup)
    }

    fn peer_at_kind(&self, ip: Ipv4Addr, vlan_lookup: bool) -> Option<PeerId> {
        // A hit is kept for PEERS_FRESH (a peer that left, or one more trusted at the
        // same stand-in, shows within that); a miss looks again after 200 ms at most.
        {
            let cache = self.peer_cache.read();
            if let Some(t) = cache.peers_at {
                let hit = cache.find(ip, vlan_lookup);
                let age = t.elapsed();
                if hit.is_some() && age < PEERS_FRESH {
                    return hit;
                }
                if age < Duration::from_millis(200) {
                    return hit;
                }
            }
        }
        // Best first: `or_insert` keeps the first peer at an address (see the module docs).
        let ids = self.lan.peers_by_standing();
        self.update_relay_flags(&ids);
        let mut peers = HashMap::with_capacity(ids.len());
        let mut vlan_peers = HashMap::with_capacity(ids.len());
        for id in ids {
            peers.entry(stand_in(&id.0)).or_insert(id);
            vlan_peers.entry(vlan_ip(&id.0)).or_insert(id);
        }
        let mut cache = self.peer_cache.write();
        cache.peers = peers;
        cache.vlan_peers = vlan_peers;
        cache.peers_at = Some(Instant::now());
        cache.find(ip, vlan_lookup)
    }

    /// The stand-in address games see for `peer` (`198.18.0.0/15`).
    pub fn address_of(peer: PeerId) -> Ipv4Addr {
        stand_in(&peer.0)
    }

    /// The virtual LAN address games see for `peer` (`10.240.0.0/12`).
    pub fn vlan_address_of(peer: PeerId) -> Ipv4Addr {
        vlan_ip(&peer.0)
    }

    /// The synthetic address this forwarder presents for `peer` on incoming connections
    /// and unsolicited datagrams (`10.240/12` in virtual LAN mode or RFC 1918 stand-in
    /// mode, `198.18/15` on local-adapter overlap fallback).
    pub fn display_address_of(&self, peer: PeerId) -> Ipv4Addr {
        if self.routes_vlan_ip() {
            vlan_ip(&peer.0)
        } else {
            stand_in(&peer.0)
        }
    }

    /// Handles a LAN engine event relevant to forwarded channels or peers.
    pub fn event(&self, ev: &Event) {
        match ev {
            Event::ChanRequest { peer, socket } if socket.starts_with(PREFIX) => {
                self.request(*peer, socket);
            }
            Event::ChanOpen { peer, socket } => {
                if let Some(t) = self.find_tcp(*peer, socket) {
                    let mut f = t.flow.lock();
                    if f.state == FlowState::Opening {
                        f.state = FlowState::Open;
                    }
                    drop(f);
                    t.cv.notify_all();
                }
            }
            Event::ChanClosed { peer, socket, .. } => {
                {
                    let mut st = self.st.lock();
                    if st.connecting.remove(tcp_key(&(*peer, socket.as_str()))) {
                        self.sync_incoming_tcp(&st);
                        self.tcp_cv.notify_all();
                    }
                }
                if let Some(t) = self.find_tcp(*peer, socket) {
                    t.kill();
                }
            }
            Event::PeerJoined(_) => {
                self.peer_cache.write().peers_at = None;
                self.refresh_relay_flags();
            }
            Event::PeerLeft(peer) => {
                let tcps: Vec<_> = {
                    let mut st = self.st.lock();
                    st.connecting.retain(|(p, _)| p != peer);
                    st.pub_udp_budget.remove(peer);
                    self.sync_incoming_tcp(&st);
                    self.tcp_cv.notify_all();
                    st.tcp
                        .values()
                        .filter(|t| t.peer == *peer)
                        .cloned()
                        .collect()
                };
                self.peer_cache.write().peers_at = None;
                let aliases: Vec<_> = self
                    .udp_routes
                    .read()
                    .udp
                    .values()
                    .filter(|a| a.peer == *peer)
                    .cloned()
                    .collect();
                self.refresh_relay_flags();
                tcps.iter().for_each(|t| t.kill());
                aliases
                    .iter()
                    .for_each(|a| a.dead.store(true, Ordering::Relaxed));
                if !aliases.is_empty() {
                    self.udp_reactor.wake();
                }
            }
            _ => {}
        }
    }

    /// Whether an event concerns the forwarder (for a caller that filters).
    pub fn wants(ev: &Event) -> bool {
        match ev {
            Event::ChanRequest { socket, .. }
            | Event::ChanOpen { socket, .. }
            | Event::ChanClosed { socket, .. } => socket.starts_with(PREFIX),
            Event::PeerJoined(_) | Event::PeerLeft(_) => true,
            _ => false,
        }
    }

    /// The internet peer behind a connection the game accepted from `game_sees` (the
    /// address its socket reports for the other end): streams we open to the game come
    /// from loopback, so a game server can't tell them from a local client otherwise.
    /// Also answers for datagrams from one of our UDP aliases.
    pub fn forwarded_peer(&self, game_sees: SocketAddr) -> Option<PeerId> {
        let game_sees = normalize_addr(game_sees);
        // The alias knows its peer: not through its stand-in address, which two peers
        // can share and which `peer_at` reads from a list that may not have it yet.
        if let Some(a) = self.udp_routes.read().by_addr.get(&game_sees) {
            return Some(a.peer);
        }
        self.forwarded_tcp_peer(game_sees)
    }

    /// The internet peer behind a TCP connection the game accepted from `game_sees`
    /// (checks only server-side forwarded TCP streams, never UDP aliases).
    pub fn forwarded_tcp_peer(&self, game_sees: SocketAddr) -> Option<PeerId> {
        let game_sees = normalize_addr(game_sees);
        let mut st = self.st.lock();
        let find_tcp = |st: &St| {
            st.tcp
                .values()
                .find(|t| !t.opener && t.local_addr == Some(game_sees))
                .map(|t| t.peer)
        };
        if let Some(peer) = find_tcp(&st) {
            return Some(peer);
        }
        if st.connecting.is_empty() {
            return None;
        }
        // A game server on loopback can return from accept() before peerparty-ipfwd-connect
        // inserts the stream into `st.tcp`; wait briefly for in-flight connects to finish.
        let deadline = Instant::now() + Duration::from_millis(50);
        loop {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return find_tcp(&st);
            };
            st = self.tcp_cv.wait_timeout(st, rem).0;
            if let Some(peer) = find_tcp(&st) {
                return Some(peer);
            }
            if st.connecting.is_empty() {
                return None;
            }
        }
    }

    /// Returns this process's currently open non-loopback-only game ports as `(tcp, port)`
    /// pairs (excluding PeerParty's own held sockets and infrastructure broadcast ports,
    /// sorted with TCP listeners first, capped to 8 entries).
    pub fn listening_ports(&self) -> Vec<(bool, u16)> {
        {
            let st = self.st.lock();
            if let Some((at, owned)) = &st.owned
                && at.elapsed() < OWNER_CACHE
            {
                return owned.listening_ports_from(true);
            }
        }
        let owned = Owned::read();
        let ports = owned.listening_ports_from(true);
        self.st.lock().owned = Some((Instant::now(), owned));
        ports
    }

    /// Streams and aliases alive (tests, the overlay).
    pub fn counts(&self) -> (usize, usize) {
        let tcp = self.st.lock().tcp.len();
        let udp = self.udp_routes.read().udp.len();
        (tcp, udp)
    }

    /// Where our game has `port` open, if `peer` may be handed to it there: not one of
    /// PeerParty's own ports, and for a public player not one the game keeps to this PC.
    /// Also says whether the peer is kept off what the game keeps to this PC (for
    /// `Port::connect_to`).
    fn for_peer(&self, is_public: bool, proto: Proto, port: u16) -> Result<(Port, bool), Refused> {
        if crate::own::is_held(proto == Proto::Tcp, port) {
            return Err(Refused::Own);
        }
        let found = self.owner(proto, port).ok_or(Refused::NotOpen)?;
        // A peer that's gone counts as a stranger.
        let strict = self.loopback_private.load(Ordering::Relaxed) && is_public;
        let kept = match proto {
            Proto::Udp => found.kept_local(),
            Proto::Tcp => found.connect_to(true).is_empty(),
        };
        if strict && kept {
            return Err(Refused::LoopbackOnly);
        }
        Ok((found, strict))
    }

    /// Where our own game has `port` open (`None`: it doesn't, or the port is one of
    /// PeerParty's own).
    fn owner(&self, proto: Proto, port: u16) -> Option<Port> {
        if crate::own::is_held(proto == Proto::Tcp, port) {
            return None;
        }
        {
            let st = self.st.lock();
            if let Some((at, owned)) = &st.owned {
                let found = owned.get(proto, port);
                let age = at.elapsed();
                if (found.is_some() && age < OWNER_CACHE) || age < OWNER_REFRESH {
                    return found;
                }
            }
        }
        let owned = Owned::read();
        let found = owned.get(proto, port);
        self.st.lock().owned = Some((Instant::now(), owned));
        found
    }

    fn packet(&self, p: Packet, cache: &mut PacketCache) {
        if p.socket.as_ref() == UDP_SOCKET {
            if p.channel != DATA {
                return;
            }
            let Some((dst, src, payload)) = parse_udp_frame(&p.data) else {
                return;
            };
            let key = (p.peer, src, dst);
            let hit = cache
                .udp
                .as_ref()
                .is_some_and(|(k, a)| *k == key && !a.dead.load(Ordering::Relaxed));
            if !hit {
                // An answer to what our game sent this peer from that port: the game has
                // the port, as it just used it. Only a port a peer is first to name is
                // looked up. (Looked up always, a socket opened since the tables were last
                // read lost the answer to its first datagram.)
                let existing = self
                    .udp_routes
                    .read()
                    .udp
                    .get(&key)
                    .filter(|a| !a.dead.load(Ordering::Relaxed))
                    .cloned();
                let a = match existing {
                    Some(a) => a,
                    None => {
                        if is_excluded_broadcast(SocketAddrV4::new(Ipv4Addr::BROADCAST, dst)) {
                            return;
                        }
                        let is_public = self
                            .lan
                            .peer_trust(p.peer)
                            .is_none_or(|t| t == Trust::Public);
                        if is_public && !self.take_public_udp_budget(p.peer) {
                            self.log_refused(
                                "ipfwd: rate-limited unsolicited UDP from a public peer",
                            );
                            return;
                        }
                        if let Err(r) = self.for_peer(is_public, Proto::Udp, dst) {
                            if r == Refused::LoopbackOnly {
                                self.log_refused(&format!(
                                    "ipfwd: dropped datagrams for port {dst}: {}",
                                    r.why()
                                ));
                            }
                            return;
                        }
                        let shown = self.display_address_of(p.peer);
                        let Some(a) = self.alias(p.peer, src, dst, shown) else {
                            return;
                        };
                        a
                    }
                };
                cache.udp = Some((key, a));
            }
            let Some((_, a)) = &cache.udp else { return };
            a.touch(self.udp_touch_throttle_ms());
            let mut rewritten;
            let wire = if may_be_lan_beacon_reply(payload) {
                rewritten = [0u8; MAX_LAN_BEACON_BYTES];
                match rewrite_lan_beacon_host_ip(payload, a.shown, &mut rewritten) {
                    Some((n, port)) => {
                        let count = self.beacon_rewrites.fetch_add(1, Ordering::Relaxed) + 1;
                        if count <= 4 || count.is_power_of_two() {
                            if let Some(port) = port {
                                (self.log)(&format!(
                                    "ipfwd: rewrote LAN beacon host address to {}:{port} (n={count})",
                                    a.shown
                                ));
                            } else {
                                (self.log)(&format!(
                                    "ipfwd: rewrote LAN beacon host address to {} (n={count})",
                                    a.shown
                                ));
                            }
                        }
                        rewritten.get(..n).unwrap_or(payload)
                    }
                    None => {
                        if !lan_beacon::is_lan_beacon_already_shown(payload, a.shown) {
                            let count = self.beacon_misses.fetch_add(1, Ordering::Relaxed) + 1;
                            if (count <= 4 || count.is_power_of_two())
                                && let Some(diag) =
                                    describe_unrewritten_lan_beacon(payload, a.shown)
                            {
                                (self.log)(&format!(
                                    "ipfwd: unrewritten LAN beacon reply src={src} dst={dst} {diag} (n={count})"
                                ));
                            }
                        }
                        payload
                    }
                }
            } else {
                let bcast_local = self.last_bcast_local.load(Ordering::Relaxed);
                if bcast_local != 0
                    && dst == bcast_local
                    && payload.len() >= 16
                    && payload.len() <= MAX_LAN_BEACON_BYTES
                {
                    let count = self.bcast_reply_misses.fetch_add(1, Ordering::Relaxed) + 1;
                    if (count <= 4 || count.is_power_of_two())
                        && let Some(diag) = describe_unrewritten_lan_beacon(payload, a.shown)
                    {
                        (self.log)(&format!(
                            "ipfwd: unrewritten broadcast reply src={src} dst={dst} {diag} (n={count})"
                        ));
                    }
                }
                payload
            };
            let _ = a.sock.send_to(wire, a.target);
            return;
        }
        if !cache.tcp_hit(p.peer, &p.socket) {
            let Some(t) = self.find_tcp(p.peer, &p.socket) else {
                cache.tcp = None;
                return;
            };
            cache.tcp = Some(t);
        }
        let Some(t) = cache.tcp.as_ref() else { return };
        match (p.channel, p.data.first()) {
            (DATA, _) => {
                if !p.data.is_empty() && !t.enqueue(p.data) {
                    cache.tcp = None;
                    self.log_refused("ipfwd: cut a TCP stream that ignored the receive window");
                    self.lan.close(p.peer, Some(&p.socket));
                }
            }
            (CONTROL, Some(&EOF)) => {
                if let Some(tx) = t.out.lock().take() {
                    let _ = tx.send(Vec::new());
                }
                cache.tcp = None;
            }
            (CONTROL, Some(&DONE)) => {
                t.flow.lock().peer_done = true;
                t.cv.notify_all();
            }
            (CONTROL, Some(&ACK)) if p.data.len() == 9 => {
                let Some(slice) = p.data.get(1..9) else {
                    return;
                };
                let Ok(bytes) = slice.try_into() else {
                    return;
                };
                let n = u64::from_be_bytes(bytes);
                let mut f = t.flow.lock();
                if n <= t.sent.load(Ordering::Acquire) && n > f.acked {
                    f.acked = n;
                    t.acked.store(n, Ordering::Release);
                }
                drop(f);
                t.cv.notify_all();
            }
            _ => {}
        }
    }

    /// Starts the thread that takes our packets off the engine (once).
    pub fn ensure_pump(&self) {
        if self.pumping.load(Ordering::Acquire) || self.pumping.swap(true, Ordering::AcqRel) {
            return;
        }
        let (weak, pump) = (self.me.clone(), self.pump.clone());
        if thread::Builder::new()
            .name("peerparty-ipfwd".into())
            .spawn(move || {
                let mut last_tick: Option<Instant> = None;
                let mut batch = Vec::with_capacity(PUMP_BATCH);
                let mut cache = PacketCache::default();
                // One pass at a time with the forwarder in hand, let go before the sleep: a
                // forwarder nobody else holds is dropped, and the pump ends.
                while !pump.stop.load(Ordering::Acquire) {
                    let Some(me) = weak.upgrade() else { break };
                    let mut events = Vec::new();
                    if last_tick.is_none_or(|t| t.elapsed() >= Duration::from_millis(5)) {
                        last_tick = Some(Instant::now());
                        match me.tick {
                            Some(f) => f(),
                            None => {
                                me.lan.tick();
                                events = me.lan.poll();
                            }
                        }
                    }
                    // Packets first: they arrived before any close among the events. A batch
                    // at a time, so a peer that never stops sending can't keep the engine's
                    // tick and events waiting.
                    batch.clear();
                    let n = me.lan.receive_batch_where(
                        None,
                        PUMP_BATCH,
                        |s| s.starts_with(PREFIX),
                        &mut batch,
                    );
                    let busy = n > 0;
                    if busy {
                        for p in batch.drain(..) {
                            me.packet(p, &mut cache);
                        }
                    }
                    let mut clear_cache = !busy;
                    for ev in &events {
                        if matches!(
                            ev,
                            Event::ChanClosed { .. } | Event::PeerJoined(_) | Event::PeerLeft(_)
                        ) {
                            clear_cache = true;
                        }
                        me.event(ev);
                    }
                    if clear_cache {
                        cache.clear();
                    }
                    let lan = me.lan.clone();
                    drop(me);
                    // Woken by the next packet for us rather than polling for it: a sleep
                    // of 1 ms is 15.6 on the default timer, and each forwarded datagram
                    // waited for it. At most until the next tick is due.
                    if !busy {
                        let due = last_tick.map_or(Duration::from_millis(1), |t| {
                            Duration::from_millis(5)
                                .saturating_sub(t.elapsed())
                                .max(Duration::from_millis(1))
                        });
                        lan.wait_for_packet(due, |s| s.starts_with(PREFIX));
                    }
                }
                pump.done.store(true, Ordering::Release);
            })
            .is_err()
        {
            self.pumping.store(false, Ordering::Release);
        }
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        // Not joined: the last handle may be the pump's own, dropped on its thread.
        self.pump.stop.store(true, Ordering::Release);
        self.udp_reactor.stop();
    }
}
