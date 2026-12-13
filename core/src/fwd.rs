//! Games where a player types the host's IP address (no lobby SDK): the forwarder carries
//! their plain UDP and TCP traffic over the mesh, so they work with internet peers too.
//!
//! Each peer has a stand-in address (`redact::stand_in`, in 198.18.0.0/15, never
//! routed and never its real address). The hook rewrites the game's socket calls:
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
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Weak};
use std::thread;
use std::time::{Duration, Instant};

use crate::redact::{stand_in, vlan_ip};
use crate::{Event, Lan, Packet, PeerId, SendResult, Trust};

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
/// Maximum UDP datagrams drained per wake on an alias socket (1 blocking + non-blocking tail).
const UDP_RECV_BATCH: usize = 8;
const UDP_IDLE: Duration = Duration::from_secs(120);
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

/// Encodes a forwarded UDP frame (`[dst_be16, src_be16, payload...]`) into `out` without
/// heap allocation, returning the populated slice.
fn frame_udp_into<'a>(dst: u16, src: u16, payload: &[u8], out: &'a mut [u8]) -> Option<&'a [u8]> {
    let total = 4 + payload.len();
    if total > out.len() {
        return None;
    }
    out[0..2].copy_from_slice(&dst.to_be_bytes());
    out[2..4].copy_from_slice(&src.to_be_bytes());
    out[4..total].copy_from_slice(payload);
    Some(&out[..total])
}

/// Encodes a TCP flow-control `ACK` frame on the stack (`[ACK, done_be64]`).
fn ack_frame(done: u64) -> [u8; 9] {
    let mut m = [0u8; 9];
    m[0] = ACK;
    m[1..9].copy_from_slice(&done.to_be_bytes());
    m
}

/// A `(PeerId, String)` map/set key looked up as `(PeerId, &str)` (`tcp_key`) without
/// allocating a `String` on every inbound TCP packet.
trait TcpKey {
    fn parts(&self) -> (PeerId, &str);
}

impl TcpKey for (PeerId, String) {
    fn parts(&self) -> (PeerId, &str) {
        (self.0, &self.1)
    }
}

impl TcpKey for (PeerId, &str) {
    fn parts(&self) -> (PeerId, &str) {
        (self.0, self.1)
    }
}

impl<'a> Borrow<dyn TcpKey + 'a> for (PeerId, String) {
    fn borrow(&self) -> &(dyn TcpKey + 'a) {
        self
    }
}

impl Hash for dyn TcpKey + '_ {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.parts().hash(h);
    }
}

impl PartialEq for dyn TcpKey + '_ {
    fn eq(&self, o: &Self) -> bool {
        self.parts() == o.parts()
    }
}

impl Eq for dyn TcpKey + '_ {}

fn tcp_key<'a>(k: &'a (PeerId, &'a str)) -> &'a (dyn TcpKey + 'a) {
    k
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TcpWriteOutcome {
    /// Clean EOF sentinel received and all preceding data written.
    Eof,
    /// Queue disconnected (stream killed or dropped).
    Disconnected,
    /// Write error on the local TCP socket.
    WriteErr,
}

/// Writes every chunk in `bufs` (at most `TCP_WRITE_BATCH` chunks) using `write_vectored`,
/// advancing across partial writes and `Interrupted` errors without heap allocation.
fn write_all_vectored(w: &mut impl Write, bufs: &[Vec<u8>]) -> std::io::Result<()> {
    if bufs.len() == 1 {
        return w.write_all(&bufs[0]);
    }
    let mut idx = 0usize;
    let mut off = 0usize;
    while idx < bufs.len() {
        let mut slices = [IoSlice::new(&[]); TCP_WRITE_BATCH];
        let count = (bufs.len() - idx).min(TCP_WRITE_BATCH);
        slices[0] = IoSlice::new(&bufs[idx][off..]);
        for (dst, src) in slices[1..count].iter_mut().zip(&bufs[idx + 1..idx + count]) {
            *dst = IoSlice::new(src);
        }
        match w.write_vectored(&slices[..count]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(mut n) => {
                while n > 0 && idx < bufs.len() {
                    let avail = bufs[idx].len() - off;
                    if n >= avail {
                        n -= avail;
                        idx += 1;
                        off = 0;
                    } else {
                        off += n;
                        n = 0;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Drains queued chunks from `rx` into `w` using batched vectored writes, preserving
/// exact ordering, `queued` byte accounting, stack `ACK` framing, and empty-`Vec` EOF
/// sentinel handling.
fn run_tcp_writer<W: Write>(
    w: &mut W,
    rx: &mpsc::Receiver<Vec<u8>>,
    queued: &AtomicUsize,
    mut on_ack: impl FnMut([u8; 9]),
) -> TcpWriteOutcome {
    let mut batch: Vec<Vec<u8>> = Vec::with_capacity(TCP_WRITE_BATCH);
    let (mut done, mut acked) = (0u64, 0u64);
    loop {
        batch.clear();
        let first = match rx.recv() {
            Ok(buf) => buf,
            Err(_) => return TcpWriteOutcome::Disconnected,
        };
        if first.is_empty() {
            return TcpWriteOutcome::Eof;
        }
        let mut batch_bytes = first.len();
        batch.push(first);
        let mut eof = false;
        let mut disconnected = false;
        while batch.len() < TCP_WRITE_BATCH {
            match rx.try_recv() {
                Ok(buf) if buf.is_empty() => {
                    eof = true;
                    break;
                }
                Ok(buf) => {
                    batch_bytes += buf.len();
                    batch.push(buf);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        let res = write_all_vectored(w, &batch);
        queued.fetch_sub(batch_bytes, Ordering::Relaxed);
        if res.is_err() {
            return TcpWriteOutcome::WriteErr;
        }
        done += batch_bytes as u64;
        if eof {
            return TcpWriteOutcome::Eof;
        }
        if done - acked >= ACK_EVERY {
            acked = done;
            on_ack(ack_frame(done));
        }
        if disconnected {
            return TcpWriteOutcome::Disconnected;
        }
    }
}

/// Reusable receive buffers for one UDP alias thread (`frame` carries the pre-populated
/// 4-byte `[remote, local]` header so single-datagram receives need zero copies).
struct UdpAliasBuf {
    frame: Vec<u8>,
    extra: Vec<Vec<u8>>,
    batch: Vec<(usize, usize, SocketAddr)>,
}

impl UdpAliasBuf {
    fn new(remote: u16, local: u16) -> Self {
        let mut frame = vec![0u8; 65536 + 4];
        frame[0..2].copy_from_slice(&remote.to_be_bytes());
        frame[2..4].copy_from_slice(&local.to_be_bytes());
        Self {
            frame,
            extra: (1..UDP_RECV_BATCH).map(|_| vec![0u8; 65536]).collect(),
            batch: Vec::with_capacity(UDP_RECV_BATCH - 1),
        }
    }
}

/// Receives one blocking datagram into `bufs.frame[4..]` and drains any immediately
/// queued burst via `recv_batch_nonblocking`, invoking `on_frame` for each datagram from
/// our game's socket. Returns `true` if at least one datagram was forwarded.
fn pump_udp_alias_once(
    sock: &UdpSocket,
    target_ip: IpAddr,
    local_port: u16,
    bufs: &mut UdpAliasBuf,
    mut on_frame: impl FnMut(&[u8]),
) -> bool {
    let Ok((n, from)) = sock.recv_from(&mut bufs.frame[4..]) else {
        return false;
    };
    let mut forwarded = false;
    if from.port() == local_port && (from.ip() == target_ip || from.ip().is_loopback()) {
        forwarded = true;
        on_frame(&bufs.frame[..n + 4]);
    }
    bufs.batch.clear();
    crate::sys::recv_batch_nonblocking(sock, &mut bufs.extra, 0, &mut bufs.batch);
    for &(idx, len, from) in &bufs.batch {
        if from.port() != local_port || (from.ip() != target_ip && !from.ip().is_loopback()) {
            continue;
        }
        forwarded = true;
        bufs.frame[4..4 + len].copy_from_slice(&bufs.extra[idx][..len]);
        on_frame(&bufs.frame[..len + 4]);
    }
    forwarded
}

#[derive(Default)]
struct PacketCache {
    udp: Option<((PeerId, u16, u16), Arc<Alias>)>,
    tcp: Option<Arc<Tcp>>,
}

impl PacketCache {
    fn tcp_hit(&self, peer: PeerId, socket: &str) -> bool {
        self.tcp.as_ref().is_some_and(|t| {
            t.peer == peer && t.socket == socket && !t.closed.load(Ordering::Acquire)
        })
    }
}

/// Parses a forwarded UDP frame (`[dst_be16, src_be16, payload...]`), rejecting empty
/// headers, zero ports and oversized payloads.
pub fn parse_udp_frame(data: &[u8]) -> Option<(u16, u16, &[u8])> {
    if data.len() < 4 || data.len() > 4 + MAX_UDP_PAYLOAD {
        return None;
    }
    let dst = u16::from_be_bytes([data[0], data[1]]);
    let src = u16::from_be_bytes([data[2], data[3]]);
    if dst == 0 {
        return None;
    }
    Some((dst, src, &data[4..]))
}

/// Infrastructure broadcast/multicast traffic that never belongs to a game's LAN browser.
pub fn is_excluded_broadcast(dest: SocketAddrV4) -> bool {
    let port = dest.port();
    if port == 0 || port == crate::mesh::DISCOVERY_PORT || crate::own::is_held(false, port) {
        return true;
    }
    // SSDP (1900), mDNS (5353), LLMNR (5355), NetBIOS (137/138), DHCP (67/68), WS-Discovery (3702).
    matches!(port, 67 | 68 | 137 | 138 | 1900 | 3702 | 5353 | 5355)
}

/// Whether `ip` is in the stand-in range (198.18.0.0/15).
pub fn is_stand_in(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 198 && o[1] & 0xfe == 18
}

/// Whether `ip` is in PeerParty's virtual LAN range (`10.240.0.0/12`).
pub fn is_vlan_ip(ip: Ipv4Addr) -> bool {
    crate::redact::is_vlan_ip(ip)
}

/// Whether `ip` is any synthetic peer address carried by the forwarder (either a `198.18/15`
/// stand-in or a `10.240/12` virtual LAN address).
pub fn is_routable(ip: Ipv4Addr) -> bool {
    is_stand_in(ip) || is_vlan_ip(ip)
}

/// Whether `ip` is one of PeerParty's kernel loopback backing addresses for network-exposed
/// virtual LAN sockets (`127.100.0.1`..`127.100.0.16`). Those sockets were originally bound
/// to `0.0.0.0` or a virtual LAN IP (never loopback-only), so public sessions may reach
/// them while genuine `127.0..63.x.y` loopback sockets stay private to this PC.
pub fn is_vlan_backing(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 127 && o[1] == 100 && o[2] == 0 && (1..=16).contains(&o[3])
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Proto {
    Udp,
    Tcp,
}

struct Alias {
    sock: UdpSocket,
    addr: SocketAddr,
    peer: PeerId,
    /// The peer's port: the header's `src` going out, its `dst` coming in.
    remote: u16,
    /// Our game's port.
    local: u16,
    /// Where our game listens (loopback, `[::1]`, or the address it bound to).
    target: SocketAddr,
    /// The peer's stand-in, worked out once: `udp_from` is asked for every datagram the
    /// game reads, and the stand-in is an HMAC.
    shown: Ipv4Addr,
    born: Instant,
    /// When a datagram last went through, in ms after `born` (`touch`), as both
    /// directions note it per datagram.
    last_ms: AtomicU64,
    dead: AtomicBool,
    /// The alias's own port is ours, not the game's.
    _own: crate::own::Held,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FlowState {
    Opening,
    Open,
    Closed,
}

struct Flow {
    sent: u64,
    acked: u64,
    state: FlowState,
    reading: bool,
    writing: bool,
    /// The peer sent `DONE`.
    peer_done: bool,
}

struct Tcp {
    peer: PeerId,
    socket: String,
    stream: TcpStream,
    /// True for client-side streams (`tcp_dest`), false for server-side (`request`).
    opener: bool,
    /// `stream.local_addr()` cached once at start (what the game sees as the peer).
    local_addr: Option<SocketAddr>,
    out: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    queued: AtomicUsize,
    /// Mirror of `flow.acked` for lock-free window checks on the TCP reader fast path.
    acked: AtomicU64,
    /// Mirror of `flow.state == FlowState::Closed` for lock-free reader checks.
    closed: AtomicBool,
    flow: Mutex<Flow>,
    cv: Condvar,
}

#[derive(Default)]
struct UdpRoutes {
    udp: HashMap<(PeerId, u16, u16), Arc<Alias>>,
    by_addr: HashMap<SocketAddr, Arc<Alias>>,
}

#[derive(Default)]
struct St {
    tcp: HashMap<(PeerId, String), Arc<Tcp>>,
    /// Client-side TCP listeners handed out by `tcp_dest`: local listener addr -> (id, original stand-in dest).
    tcp_dests: HashMap<SocketAddrV4, (u64, SocketAddrV4)>,
    /// Streams a peer asked for that are still connecting to the game: they count toward
    /// its limit, and one closed (or whose peer left) meanwhile is dropped once connected.
    connecting: HashSet<(PeerId, String)>,
    /// The ports this process has open, and when the socket tables were read.
    owned: Option<(Instant, Owned)>,
    peers: Vec<(Ipv4Addr, PeerId)>,
    vlan_peers: Vec<(Ipv4Addr, PeerId)>,
    peers_at: Option<Instant>,
    /// Same-PC virtual LAN slot peers: already reached directly over kernel loopback, so
    /// `relay_broadcast` skips them to avoid duplicate broadcast delivery.
    local_peers: HashSet<PeerId>,
    /// Per-public-peer token bucket for unsolicited inbound UDP frames.
    pub_udp_budget: HashMap<PeerId, (f32, Instant)>,
    subnets: Vec<Ipv4Addr>,
    subnets_at: Option<Instant>,
    bcast_tokens: f32,
    bcast_at: Option<Instant>,
}

/// One per process: carries typed-IP traffic for the game over `lan`.
pub struct Forwarder {
    lan: Lan,
    st: Mutex<St>,
    /// Read-mostly UDP alias routing tables (`udp` and `by_addr`), kept separate from
    /// `st` so per-packet `udp_dest` / `udp_from` lookups don't contend with the pump thread.
    /// Lock order: never acquire `st` while holding `udp_routes`.
    udp_routes: RwLock<UdpRoutes>,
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
    /// remote-PC LAN peers while `vlan_mode` is active).
    has_relay: AtomicBool,
    /// Virtual LAN mode (`hook/src/net/vlan.rs`): remote peers display in `10.240.0.0/12`
    /// and broadcasts also relay to remote-PC LAN peers.
    vlan_mode: AtomicBool,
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
        let has_internet = lan
            .peers()
            .into_iter()
            .any(|(p, _)| lan.peer_is_internet(p));
        Arc::new_cyclic(|me| Forwarder {
            lan,
            st: Mutex::new(St::default()),
            udp_routes: RwLock::new(UdpRoutes::default()),
            me: me.clone(),
            pumping: AtomicBool::new(false),
            pump: Arc::new(Pump::default()),
            tick,
            next: AtomicU64::new(1),
            refused: AtomicU64::new(0),
            loopback_private: AtomicBool::new(!crate::loopback_only()),
            lan_aliases: AtomicBool::new(false),
            tcp_cv: Condvar::new(),
            incoming_tcp: AtomicUsize::new(0),
            has_relay: AtomicBool::new(has_internet),
            vlan_mode: AtomicBool::new(false),
            log,
        })
    }

    /// Enables or disables virtual LAN mode: remote peers are shown in `10.240.0.0/12`
    /// (same subnet as local virtual adapters) and broadcasts also relay to remote-PC
    /// LAN peers that cannot see local loopback-backed sockets directly.
    pub fn set_vlan_mode(&self, on: bool) {
        self.vlan_mode.store(on, Ordering::Relaxed);
        self.refresh_relay_flags();
    }

    pub fn vlan_mode(&self) -> bool {
        self.vlan_mode.load(Ordering::Relaxed)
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

    fn sync_incoming_tcp(&self, st: &St) {
        let n = st.connecting.len() + st.tcp.values().filter(|t| !t.opener).count();
        self.incoming_tcp.store(n, Ordering::Release);
    }

    /// Whether any server-side forwarded TCP stream is connecting or active.
    pub fn has_incoming_tcp(&self) -> bool {
        self.incoming_tcp.load(Ordering::Acquire) != 0
    }

    /// Fast check on the hook's broadcast path: true when at least one peer should
    /// receive relayed broadcasts (any internet peer, or any remote-PC LAN peer in
    /// virtual LAN mode).
    pub fn has_relay_peers(&self) -> bool {
        self.has_relay.load(Ordering::Relaxed)
    }

    fn should_relay_to(&self, peer: PeerId, local_peers: &HashSet<PeerId>, vlan: bool) -> bool {
        if self.lan.peer_is_internet(peer) {
            return true;
        }
        if !vlan || local_peers.contains(&peer) {
            return false;
        }
        // Without a local peer list (or before a same-PC copy registers), loopback LAN
        // peers on non-test runs are already on this PC.
        crate::loopback_only() || self.lan.peer_ip(peer).is_none_or(|ip| !ip.is_loopback())
    }

    fn refresh_relay_flags(&self) {
        let vlan = self.vlan_mode.load(Ordering::Relaxed);
        let ids: Vec<PeerId> = self.lan.peers().into_iter().map(|(p, _)| p).collect();
        let any_inet = ids.iter().any(|p| self.lan.peer_is_internet(*p));
        let any_relay = if any_inet {
            true
        } else if vlan {
            let st = self.st.lock();
            ids.iter()
                .any(|p| self.should_relay_to(*p, &st.local_peers, true))
        } else {
            false
        };
        self.has_relay.store(any_relay, Ordering::Relaxed);
    }

    /// Whether `ip` is a broadcast or multicast destination (255.255.255.255, 224.0.0.0/4,
    /// the virtual LAN broadcast `10.255.255.255`, or a local adapter's directed subnet
    /// broadcast).
    pub fn is_broadcast_dest(&self, ip: Ipv4Addr) -> bool {
        if ip.is_broadcast() || ip.is_multicast() || ip == Ipv4Addr::new(10, 255, 255, 255) {
            return true;
        }
        if ip.is_loopback() || ip.is_unspecified() {
            return false;
        }
        let mut st = self.st.lock();
        if st.subnets_at.is_none_or(|t| t.elapsed() >= SUBNETS_FRESH) {
            st.subnets = crate::mesh::subnet_broadcasts();
            st.subnets_at = Some(Instant::now());
        }
        st.subnets.contains(&ip)
    }

    /// Relays a copy of an outbound game UDP broadcast/multicast datagram to internet
    /// peers, and in virtual LAN mode to remote-PC LAN peers too (same-PC virtual LAN
    /// slots already receive the direct loopback fan-out).
    pub fn relay_broadcast(&self, local: u16, dest: SocketAddrV4, payload: &[u8]) {
        if local == 0
            || payload.is_empty()
            || payload.len() > MAX_BROADCAST_PAYLOAD
            || crate::own::is_held(false, local)
            || is_excluded_broadcast(dest)
            || !self.is_broadcast_dest(*dest.ip())
        {
            return;
        }
        let vlan = self.vlan_mode.load(Ordering::Relaxed);
        let standing = self.lan.peers_by_standing();
        let mut peers = [PeerId([0; 16]); MAX_BROADCAST_PEERS];
        let mut n_peers = 0usize;
        {
            let mut st = self.st.lock();
            for p in standing {
                if self.should_relay_to(p, &st.local_peers, vlan) {
                    peers[n_peers] = p;
                    n_peers += 1;
                    if n_peers == MAX_BROADCAST_PEERS {
                        break;
                    }
                }
            }
            self.has_relay.store(n_peers > 0, Ordering::Relaxed);
            if n_peers == 0 {
                return;
            }
            let now = Instant::now();
            let prev = st.bcast_at.unwrap_or(now);
            let tokens = if st.bcast_at.is_none() {
                BROADCAST_BURST
            } else {
                (st.bcast_tokens
                    + now.saturating_duration_since(prev).as_secs_f32()
                        / BROADCAST_EVERY.as_secs_f32())
                .min(BROADCAST_BURST)
            };
            st.bcast_at = Some(now);
            if tokens < 1.0 {
                st.bcast_tokens = tokens;
                return;
            }
            st.bcast_tokens = tokens - 1.0;
            // Ensure a brand-new ephemeral broadcaster socket is visible to replies without
            // waiting out OWNER_REFRESH.
            if st
                .owned
                .as_ref()
                .is_some_and(|(_, o)| o.get(Proto::Udp, local).is_none())
            {
                st.owned = None;
            }
        }
        self.ensure_pump();
        let mut stack_buf = [0u8; 4 + MAX_BROADCAST_PAYLOAD];
        let Some(framed) = frame_udp_into(dest.port(), local, payload, &mut stack_buf) else {
            return;
        };
        for &peer in &peers[..n_peers] {
            self.lan
                .send(peer, UDP_SOCKET, DATA, framed, false, true, true);
        }
    }

    /// Whether a datagram's sender can be one of our aliases: a loopback one always
    /// can, another one only once an alias sits on a LAN address.
    pub fn may_be_alias(&self, from: IpAddr) -> bool {
        from.is_loopback() || (from.is_ipv4() && self.lan_aliases.load(Ordering::Relaxed))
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
    pub fn peer_at(&self, ip: Ipv4Addr) -> Option<PeerId> {
        let vlan_lookup = if is_stand_in(ip) {
            false
        } else if is_vlan_ip(ip) {
            true
        } else {
            return None;
        };
        let mut st = self.st.lock();
        self.peer_at_locked(&mut st, ip, vlan_lookup)
    }

    fn peer_at_locked(&self, st: &mut St, ip: Ipv4Addr, vlan_lookup: bool) -> Option<PeerId> {
        let find = |st: &St| {
            let list = if vlan_lookup {
                &st.vlan_peers
            } else {
                &st.peers
            };
            list.iter().find(|(a, _)| *a == ip).map(|(_, p)| *p)
        };
        // A hit is kept for PEERS_FRESH (a peer that left, or one more trusted at the
        // same stand-in, shows within that); a miss looks again after 200 ms at most.
        let age = st.peers_at.map(|t| t.elapsed());
        if let Some(p) = find(st).filter(|_| age.is_some_and(|a| a < PEERS_FRESH)) {
            return Some(p);
        }
        if age.is_some_and(|a| a < Duration::from_millis(200)) {
            return find(st);
        }
        // Best first: `find` takes the first peer at an address (see the module docs).
        let ids = self.lan.peers_by_standing();
        let vlan = self.vlan_mode.load(Ordering::Relaxed);
        let any_inet = ids.iter().any(|id| self.lan.peer_is_internet(*id));
        let any_relay = any_inet
            || (vlan
                && ids
                    .iter()
                    .any(|id| self.should_relay_to(*id, &st.local_peers, true)));
        self.has_relay.store(any_relay, Ordering::Relaxed);
        st.peers = ids.iter().map(|id| (stand_in(&id.0), *id)).collect();
        st.vlan_peers = ids.into_iter().map(|id| (vlan_ip(&id.0), id)).collect();
        st.peers_at = Some(Instant::now());
        find(st)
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
    /// and unsolicited datagrams (`10.240/12` in virtual LAN mode, `198.18/15` otherwise).
    pub fn display_address_of(&self, peer: PeerId) -> Ipv4Addr {
        if self.vlan_mode.load(Ordering::Relaxed) {
            vlan_ip(&peer.0)
        } else {
            stand_in(&peer.0)
        }
    }

    /// Where a UDP datagram from our game's port `local` to `dest` should really go,
    /// when `dest` is a peer's stand-in or virtual LAN address.
    pub fn udp_dest(&self, dest: SocketAddrV4, local: u16) -> Option<SocketAddr> {
        let ip = *dest.ip();
        let vlan_lookup = if is_stand_in(ip) {
            false
        } else if is_vlan_ip(ip) {
            true
        } else {
            return None;
        };
        let peer = {
            let mut st = self.st.lock();
            self.peer_at_locked(&mut st, ip, vlan_lookup)?
        };
        let key = (peer, dest.port(), local);
        let existing = self
            .udp_routes
            .read()
            .udp
            .get(&key)
            .filter(|a| !a.dead.load(Ordering::Relaxed))
            .map(|a| {
                a.touch();
                a.addr
            });
        self.ensure_pump();
        if let Some(addr) = existing {
            return Some(addr);
        }
        let a = self.alias(peer, dest.port(), local, ip)?;
        a.touch();
        Some(a.addr)
    }

    /// What our game should see as the sender of a datagram from `from`: the peer's
    /// stand-in and port, when `from` is one of our aliases.
    pub fn udp_from(&self, from: SocketAddr) -> Option<SocketAddrV4> {
        let routes = self.udp_routes.read();
        let a = routes.by_addr.get(&from)?;
        Some(SocketAddrV4::new(a.shown, a.remote))
    }

    /// What our game should see as the peer of a TCP socket connected to `local`
    /// (handed out by `tcp_dest`): the peer's original stand-in and remote port.
    pub fn tcp_peer_dest_of(&self, local: SocketAddrV4) -> Option<SocketAddrV4> {
        self.st.lock().tcp_dests.get(&local).map(|(_, dest)| *dest)
    }

    fn remove_tcp_dest(&self, addr: SocketAddrV4, id: u64) {
        let mut st = self.st.lock();
        if st.tcp_dests.get(&addr).is_some_and(|(n, _)| *n == id) {
            st.tcp_dests.remove(&addr);
        }
    }

    /// Where a TCP `connect` to `dest` should really go, when `dest` is a peer's stand-in.
    pub fn tcp_dest(&self, dest: SocketAddrV4) -> Option<SocketAddrV4> {
        let peer = self.peer_at(*dest.ip())?;
        let me = self.arc()?;
        self.ensure_pump();
        let count = self
            .st
            .lock()
            .tcp
            .keys()
            .filter(|(p, _)| *p == peer)
            .count();
        if count >= MAX_TCP_PER_PEER {
            (self.log)("ipfwd: too many TCP streams to one peer; refusing another");
            return None;
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        let addr = match listener.local_addr().ok()? {
            SocketAddr::V4(a) => a,
            _ => return None,
        };
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let socket = format!("{TCP_PREFIX}{}:{n}", dest.port());
        let own = crate::own::tcp(addr.port());
        self.st.lock().tcp_dests.insert(addr, (n, dest));
        let spawned = thread::Builder::new()
            .name("peerparty-ipfwd-accept".into())
            .spawn(move || {
                let _own = own;
                if let Some(stream) = crate::accept_with_deadline(&listener, OPEN_WAIT) {
                    me.run_tcp(peer, socket, stream, true, Some((addr, n)));
                } else {
                    me.remove_tcp_dest(addr, n);
                }
            });
        if spawned.is_err() {
            self.remove_tcp_dest(addr, n);
            return None;
        }
        Some(addr)
    }

    /// A channel event from the engine (others are ignored).
    pub fn event(&self, ev: &Event) {
        match ev {
            Event::ChanRequest { peer, socket } if socket.starts_with(PREFIX) => {
                self.request(*peer, socket)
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

    /// Streams and aliases alive (tests, the overlay).
    pub fn counts(&self) -> (usize, usize) {
        let tcp = self.st.lock().tcp.len();
        let udp = self.udp_routes.read().udp.len();
        (tcp, udp)
    }

    fn find_tcp(&self, peer: PeerId, socket: &str) -> Option<Arc<Tcp>> {
        if !socket.starts_with(TCP_PREFIX) {
            return None;
        }
        self.st.lock().tcp.get(tcp_key(&(peer, socket))).cloned()
    }

    fn request(&self, peer: PeerId, socket: &str) {
        if socket == UDP_SOCKET {
            self.lan.accept(peer, socket);
            return;
        }
        let port = socket
            .strip_prefix(TCP_PREFIX)
            .and_then(|r| r.split(':').next())
            .and_then(|p| p.parse::<u16>().ok());
        let Some(port) = port else {
            self.lan.close(peer, Some(socket));
            return;
        };
        let key = (peer, socket.to_string());
        let is_public = self.lan.peer_trust(peer).is_none_or(|t| t == Trust::Public);
        let (count, public_total) = {
            let st = self.st.lock();
            if st.tcp.contains_key(&key) || st.connecting.contains(&key) {
                // Asked again while it's open or connecting: the one there stands.
                return;
            }
            let count = st
                .tcp
                .keys()
                .chain(st.connecting.iter())
                .filter(|(p, _)| *p == peer)
                .count();
            let public_total = if is_public {
                st.tcp
                    .keys()
                    .chain(st.connecting.iter())
                    .filter(|(p, _)| self.lan.peer_trust(*p).is_none_or(|t| t == Trust::Public))
                    .count()
            } else {
                0
            };
            (count, public_total)
        };
        let target = match self.for_peer(peer, Proto::Tcp, port) {
            Ok(t)
                if count < MAX_TCP_PER_PEER
                    && (!is_public || public_total < MAX_PUBLIC_TCP_TOTAL) =>
            {
                Ok(t)
            }
            Ok(_) => Err("too many streams from that peer"),
            Err(r) => Err(r.why()),
        };
        let (Some(me), Ok((target, strict))) = (self.arc(), target) else {
            self.log_refused(&format!(
                "ipfwd: refused a TCP stream to port {port}: {}",
                target.err().unwrap_or("shutting down")
            ));
            self.lan.close(peer, Some(socket));
            return;
        };
        let socket = socket.to_string();
        {
            let mut st = self.st.lock();
            st.connecting.insert(key.clone());
            self.sync_incoming_tcp(&st);
        }
        let gone = key.clone();
        let spawned = thread::Builder::new()
            .name("peerparty-ipfwd-connect".into())
            .spawn(move || {
                let mut stream = Err(std::io::Error::from(std::io::ErrorKind::NotFound));
                for ip in target.connect_to(strict) {
                    stream = TcpStream::connect_timeout(
                        &SocketAddr::new(ip, port),
                        Duration::from_secs(3),
                    );
                    if stream.is_ok() {
                        break;
                    }
                }
                match stream {
                    Ok(s) => me.run_tcp(peer, socket, s, false, None),
                    Err(e) => {
                        {
                            let mut st = me.st.lock();
                            let still = st.connecting.remove(&key);
                            me.sync_incoming_tcp(&st);
                            me.tcp_cv.notify_all();
                            if !still {
                                return;
                            }
                        }
                        me.log_refused(&format!(
                            "ipfwd: couldn't reach the game on port {port}: {e}"
                        ));
                        me.lan.close(peer, Some(&socket));
                    }
                }
            });
        if spawned.is_err() {
            let mut st = self.st.lock();
            st.connecting.remove(&gone);
            self.sync_incoming_tcp(&st);
            self.tcp_cv.notify_all();
            self.lan.close(peer, Some(&gone.1));
        }
    }

    /// Runs one stream until both directions finish (on the calling thread).
    fn run_tcp(
        &self,
        peer: PeerId,
        socket: String,
        stream: TcpStream,
        opener: bool,
        dest_key: Option<(SocketAddrV4, u64)>,
    ) {
        let _ = stream.set_nodelay(true);
        let local_addr = stream.local_addr().ok();
        let (Ok(read_half), Ok(write_half)) = (stream.try_clone(), stream.try_clone()) else {
            if !opener {
                let mut st = self.st.lock();
                st.connecting.remove(&(peer, socket.clone()));
                self.sync_incoming_tcp(&st);
                self.tcp_cv.notify_all();
            }
            if let Some((addr, id)) = dest_key {
                self.remove_tcp_dest(addr, id);
            }
            self.lan.close(peer, Some(&socket));
            return;
        };
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let t = Arc::new(Tcp {
            peer,
            socket: socket.clone(),
            stream,
            opener,
            local_addr,
            out: Mutex::new(Some(tx)),
            queued: AtomicUsize::new(0),
            acked: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            flow: Mutex::new(Flow {
                sent: 0,
                acked: 0,
                state: if opener {
                    FlowState::Opening
                } else {
                    FlowState::Open
                },
                reading: true,
                writing: true,
                peer_done: false,
            }),
            cv: Condvar::new(),
        });
        {
            let mut st = self.st.lock();
            let key = (peer, socket.clone());
            // Closed, or the peer gone, while connecting: nobody wants it now.
            if !opener && !st.connecting.remove(&key) {
                self.sync_incoming_tcp(&st);
                self.tcp_cv.notify_all();
                return;
            }
            st.tcp.insert(key, t.clone());
            if !opener {
                self.sync_incoming_tcp(&st);
                self.tcp_cv.notify_all();
            }
        }
        if opener {
            self.lan
                .send(peer, &socket, CONTROL, &[OPEN], true, true, true);
        } else {
            self.lan.accept(peer, &socket);
        }
        // Peer → game.
        let writer = {
            let (t, lan) = (t.clone(), self.lan.clone());
            thread::Builder::new()
                .name("peerparty-ipfwd-write".into())
                .spawn(move || {
                    let mut w = write_half;
                    match run_tcp_writer(&mut w, &rx, &t.queued, |m| {
                        lan.send(t.peer, &t.socket, CONTROL, &m, true, true, false);
                    }) {
                        TcpWriteOutcome::Eof => {
                            let _ = w.shutdown(Shutdown::Write);
                            lan.send(t.peer, &t.socket, CONTROL, &[DONE], true, true, false);
                        }
                        TcpWriteOutcome::WriteErr => t.kill(),
                        TcpWriteOutcome::Disconnected => {}
                    }
                    t.flow.lock().writing = false;
                    t.cv.notify_all();
                })
        };
        // Game → peer.
        {
            let mut f = t.flow.lock();
            let deadline = Instant::now() + OPEN_WAIT;
            while f.state == FlowState::Opening && Instant::now() < deadline {
                f = t.cv.wait_timeout(f, Duration::from_millis(100)).0;
            }
            if f.state != FlowState::Open {
                f.state = FlowState::Closed;
                t.closed.store(true, Ordering::Release);
            }
        }
        let mut r = read_half;
        let mut buf = vec![0u8; CHUNK];
        let mut sent = 0u64;
        loop {
            if t.closed.load(Ordering::Acquire)
                || sent.saturating_sub(t.acked.load(Ordering::Acquire)) >= WINDOW
            {
                let mut f = t.flow.lock();
                while f.state != FlowState::Closed && f.sent - f.acked >= WINDOW {
                    f = t.cv.wait_timeout(f, Duration::from_millis(500)).0;
                }
                if f.state == FlowState::Closed {
                    break;
                }
            }
            let n = match r.read(&mut buf) {
                Ok(0) | Err(_) => {
                    self.lan
                        .send(peer, &socket, CONTROL, &[EOF], true, true, false);
                    break;
                }
                Ok(n) => n,
            };
            match self
                .lan
                .send(peer, &socket, DATA, &buf[..n], true, true, false)
            {
                SendResult::Sent | SendResult::Held => {
                    sent += n as u64;
                    t.flow.lock().sent = sent;
                }
                _ => {
                    t.kill();
                    break;
                }
            }
        }
        {
            let mut f = t.flow.lock();
            f.reading = false;
            while f.state != FlowState::Closed && (f.writing || !f.peer_done) {
                f = t.cv.wait_timeout(f, Duration::from_millis(500)).0;
            }
            if f.state != FlowState::Closed {
                drop(f);
                self.lan.close(peer, Some(&socket));
            }
        }
        t.kill();
        if let Ok(h) = writer {
            let _ = h.join();
        }
        self.lan.close(peer, Some(&socket));
        let mut st = self.st.lock();
        let key = (peer, socket);
        // Only this stream's entry: a later one under the same name isn't ours to drop.
        if st.tcp.get(&key).is_some_and(|x| Arc::ptr_eq(x, &t)) {
            st.tcp.remove(&key);
            if !opener {
                self.sync_incoming_tcp(&st);
            }
        }
        if let Some((addr, id)) = dest_key
            && st.tcp_dests.get(&addr).is_some_and(|(n, _)| *n == id)
        {
            st.tcp_dests.remove(&addr);
        }
    }

    fn alias(&self, peer: PeerId, remote: u16, local: u16, shown: Ipv4Addr) -> Option<Arc<Alias>> {
        let key = (peer, remote, local);
        if let Some(a) = self.udp_routes.read().udp.get(&key)
            && !a.dead.load(Ordering::Relaxed)
        {
            return Some(a.clone());
        }
        let ip = self
            .owner(Proto::Udp, local)
            .map_or(IpAddr::V4(Ipv4Addr::LOCALHOST), |p| p.udp_target());
        let me = self.arc()?;
        let is_public = self.lan.peer_trust(peer).is_none_or(|t| t == Trust::Public);
        let mut routes = self.udp_routes.write();
        if let Some(a) = routes.udp.get(&key)
            && !a.dead.load(Ordering::Relaxed)
        {
            return Some(a.clone());
        }
        if routes.udp.keys().filter(|(p, _, _)| *p == peer).count() >= MAX_UDP_PER_PEER {
            return None;
        }
        if is_public {
            let total_pub = routes
                .udp
                .keys()
                .filter(|(p, _, _)| self.lan.peer_trust(*p).is_none_or(|t| t == Trust::Public))
                .count();
            if total_pub >= MAX_PUBLIC_UDP_TOTAL {
                return None;
            }
        }
        let sock = UdpSocket::bind((ip, 0)).ok()?;
        let addr = sock.local_addr().ok()?;
        if !ip.is_loopback() {
            self.lan_aliases.store(true, Ordering::Relaxed);
        }
        sock.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
        let a = Arc::new(Alias {
            sock,
            addr,
            peer,
            remote,
            local,
            target: SocketAddr::new(ip, local),
            shown,
            born: Instant::now(),
            last_ms: AtomicU64::new(0),
            dead: AtomicBool::new(false),
            _own: crate::own::udp(addr.port()),
        });
        routes.udp.insert(key, a.clone());
        routes.by_addr.insert(addr, a.clone());
        drop(routes);
        let a2 = a.clone();
        let spawned = thread::Builder::new()
            .name("peerparty-ipfwd-udp".into())
            .spawn(move || {
                let mut bufs = UdpAliasBuf::new(a2.remote, a2.local);
                loop {
                    if a2.dead.load(Ordering::Relaxed) || a2.idle() > UDP_IDLE {
                        break;
                    }
                    if pump_udp_alias_once(&a2.sock, a2.target.ip(), a2.local, &mut bufs, |pkt| {
                        me.lan
                            .send(a2.peer, UDP_SOCKET, DATA, pkt, false, true, true);
                    }) {
                        a2.touch();
                    }
                }
                a2.dead.store(true, Ordering::Relaxed);
                let mut routes = me.udp_routes.write();
                if routes.udp.get(&key).is_some_and(|x| Arc::ptr_eq(x, &a2)) {
                    routes.udp.remove(&key);
                }
                if routes
                    .by_addr
                    .get(&a2.addr)
                    .is_some_and(|x| Arc::ptr_eq(x, &a2))
                {
                    routes.by_addr.remove(&a2.addr);
                }
            });
        if spawned.is_err() {
            a.dead.store(true, Ordering::Relaxed);
            let mut routes = self.udp_routes.write();
            if routes.udp.get(&key).is_some_and(|x| Arc::ptr_eq(x, &a)) {
                routes.udp.remove(&key);
            }
            if routes
                .by_addr
                .get(&a.addr)
                .is_some_and(|x| Arc::ptr_eq(x, &a))
            {
                routes.by_addr.remove(&a.addr);
            }
            return None;
        }
        Some(a)
    }

    /// Where our game has `port` open, if `peer` may be handed to it there: not one of
    /// PeerParty's own ports, and for a public player not one the game keeps to this PC.
    /// Also says whether the peer is kept off what the game keeps to this PC (for
    /// `Port::connect_to`).
    fn for_peer(&self, peer: PeerId, proto: Proto, port: u16) -> Result<(Port, bool), Refused> {
        if crate::own::is_held(proto == Proto::Tcp, port) {
            return Err(Refused::Own);
        }
        let found = self.owner(proto, port).ok_or(Refused::NotOpen)?;
        // A peer that's gone counts as a stranger.
        let strict = self.loopback_private.load(Ordering::Relaxed)
            && self.lan.peer_trust(peer).is_none_or(|t| t == Trust::Public);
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
                if (found.is_some() && at.elapsed() < OWNER_CACHE) || at.elapsed() < OWNER_REFRESH {
                    return found;
                }
            }
        }
        let owned = Owned::read();
        let found = owned.get(proto, port);
        self.st.lock().owned = Some((Instant::now(), owned));
        found
    }

    /// Token bucket for unsolicited inbound UDP frames from a `Trust::Public` peer
    /// (discovery probes/adverts to ports we haven't replied to yet). Once our game
    /// answers that peer, `answering == true` and gameplay traffic isn't throttled here.
    fn take_public_udp_budget(&self, peer: PeerId) -> bool {
        let mut st = self.st.lock();
        let now = Instant::now();
        if !st.pub_udp_budget.contains_key(&peer)
            && st.pub_udp_budget.len() >= MAX_PUBLIC_BUDGET_PEERS
        {
            // Evict the oldest idle entry to keep memory bounded.
            if let Some((&oldest, _)) = st.pub_udp_budget.iter().min_by_key(|(_, (_, at))| *at) {
                st.pub_udp_budget.remove(&oldest);
            }
        }
        let entry = st
            .pub_udp_budget
            .entry(peer)
            .or_insert((PUBLIC_UNSOLICITED_UDP_BURST, now));
        let elapsed = now.saturating_duration_since(entry.1).as_secs_f32();
        let tokens = (entry.0 + elapsed / PUBLIC_UNSOLICITED_UDP_EVERY.as_secs_f32())
            .min(PUBLIC_UNSOLICITED_UDP_BURST);
        entry.1 = now;
        if tokens < 1.0 {
            entry.0 = tokens;
            return false;
        }
        entry.0 = tokens - 1.0;
        true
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
                        if self
                            .lan
                            .peer_trust(p.peer)
                            .is_none_or(|t| t == Trust::Public)
                            && !self.take_public_udp_budget(p.peer)
                        {
                            self.log_refused(
                                "ipfwd: rate-limited unsolicited UDP from a public peer",
                            );
                            return;
                        }
                        if let Err(r) = self.for_peer(p.peer, Proto::Udp, dst) {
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
            a.touch();
            let _ = a.sock.send_to(payload, a.target);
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
                let n = u64::from_be_bytes(p.data[1..9].try_into().unwrap());
                let mut f = t.flow.lock();
                if n <= f.sent && n > f.acked {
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
        let _ = thread::Builder::new()
            .name("peerparty-ipfwd".into())
            .spawn(move || {
                let mut last_tick = Instant::now() - Duration::from_secs(1);
                let mut batch = Vec::with_capacity(PUMP_BATCH);
                // One pass at a time with the forwarder in hand, let go before the sleep: a
                // forwarder nobody else holds is dropped, and the pump ends.
                while !pump.stop.load(Ordering::Acquire) {
                    let Some(me) = weak.upgrade() else { break };
                    let mut events = Vec::new();
                    if last_tick.elapsed() >= Duration::from_millis(5) {
                        last_tick = Instant::now();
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
                        let mut cache = PacketCache::default();
                        for p in batch.drain(..) {
                            me.packet(p, &mut cache);
                        }
                    }
                    for ev in &events {
                        me.event(ev);
                    }
                    let lan = me.lan.clone();
                    drop(me);
                    // Woken by the next packet for us rather than polling for it: a sleep
                    // of 1 ms is 15.6 on the default timer, and each forwarded datagram
                    // waited for it. At most until the next tick is due.
                    if !busy {
                        let due = Duration::from_millis(5)
                            .saturating_sub(last_tick.elapsed())
                            .max(Duration::from_millis(1));
                        lan.wait_for_packet(due, |s| s.starts_with(PREFIX));
                    }
                }
                pump.done.store(true, Ordering::Release);
            });
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        // Not joined: the last handle may be the pump's own, dropped on its thread.
        self.pump.stop.store(true, Ordering::Release);
    }
}

impl Alias {
    fn touch(&self) {
        self.last_ms
            .store(self.born.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    /// How long since a datagram last went through.
    fn idle(&self) -> Duration {
        self.born
            .elapsed()
            .saturating_sub(Duration::from_millis(self.last_ms.load(Ordering::Relaxed)))
    }
}

impl Tcp {
    fn enqueue(&self, data: Vec<u8>) -> bool {
        let len = data.len();
        let out = self.out.lock();
        let Some(tx) = out.as_ref() else { return true };
        if self
            .queued
            .fetch_add(len, Ordering::Relaxed)
            .saturating_add(len)
            > RECV_QUEUE_MAX
        {
            self.queued.fetch_sub(len, Ordering::Relaxed);
            drop(out);
            self.kill();
            return false;
        }
        if tx.send(data).is_err() {
            self.queued.fetch_sub(len, Ordering::Relaxed);
        }
        true
    }

    fn kill(&self) {
        {
            let mut f = self.flow.lock();
            f.state = FlowState::Closed;
            self.closed.store(true, Ordering::Release);
        }
        self.out.lock().take();
        let _ = self.stream.shutdown(Shutdown::Both);
        self.cv.notify_all();
    }
}

/// One port of our game's, from the socket tables (every socket of this process on it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Port {
    /// Where IPv4 traffic for it goes: the first IPv4 socket's own address, loopback
    /// for "any" (or when only IPv6 sockets have the port).
    ip: Ipv4Addr,
    /// An IPv4 socket on it is bound to loopback only (127.x): the game keeps the port
    /// to this PC. Any one is enough: a socket bound to 127.0.0.1 gets loopback traffic
    /// before one bound to every address.
    loopback4: bool,
    /// The same for its IPv6 sockets (`::1`, or IPv4-mapped loopback).
    loopback6: bool,
    /// An IPv4 socket has it.
    v4: bool,
    /// An IPv6 socket has it.
    v6: bool,
}

impl Port {
    /// Whether the socket a datagram for it reaches (the IPv4 one if there is one) is
    /// kept to this PC.
    fn kept_local(&self) -> bool {
        if self.v4 {
            self.loopback4
        } else {
            self.loopback6
        }
    }

    /// Where UDP traffic for this port goes: the IPv4 socket's address when there is
    /// one, otherwise `[::1]` for an IPv6-only socket.
    fn udp_target(&self) -> IpAddr {
        if self.v4 {
            IpAddr::V4(self.ip)
        } else {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        }
    }

    /// Where to connect, in order: the IPv4 socket's address, then `[::1]` if an IPv6
    /// socket of the game's has the port (never another program's). For a public
    /// player, neither one the game keeps to this PC.
    fn connect_to(&self, public: bool) -> Vec<IpAddr> {
        let mut to = Vec::new();
        if self.v4 && !(public && self.loopback4) {
            to.push(IpAddr::V4(self.ip));
        }
        if self.v6 && !(public && self.loopback6) {
            to.push(IpAddr::V6(Ipv6Addr::LOCALHOST));
        }
        to
    }
}

/// One row of the socket tables that's ours: its port, its IPv4 address (`None` for an
/// IPv6 socket) and whether it's bound to loopback only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Row {
    port: u16,
    v4: Option<Ipv4Addr>,
    loopback: bool,
}

impl Row {
    /// The row of a socket at `addr`. Virtual LAN backing sockets (`127.100.0.1..16`) were
    /// originally bound to `0.0.0.0` or a virtual LAN IP rather than loopback, so they are
    /// not marked loopback-only; genuine `127.0..63.x.y` binds stay loopback-only.
    fn of(addr: SocketAddr) -> Row {
        match addr {
            SocketAddr::V4(a) => Row {
                port: a.port(),
                v4: Some(*a.ip()),
                loopback: a.ip().is_loopback() && !is_vlan_backing(*a.ip()),
            },
            SocketAddr::V6(a) => {
                let ip = a.ip();
                let loopback = ip.is_loopback()
                    || ip
                        .to_ipv4_mapped()
                        .is_some_and(|v| v.is_loopback() && !is_vlan_backing(v));
                Row {
                    port: a.port(),
                    v4: None,
                    loopback,
                }
            }
        }
    }
}

/// The ports this process has open, from the system's socket tables: TCP listeners and
/// UDP sockets.
#[derive(Default)]
struct Owned {
    ports: HashMap<(Proto, u16), Port>,
    /// The tables can't be read here: every port counts as open, on loopback, and none
    /// as kept to this PC.
    all: bool,
}

impl Owned {
    fn get(&self, proto: Proto, port: u16) -> Option<Port> {
        if self.all {
            return Some(Port {
                ip: Ipv4Addr::LOCALHOST,
                loopback4: false,
                loopback6: false,
                v4: true,
                v6: true,
            });
        }
        self.ports.get(&(proto, port)).copied()
    }

    fn add(&mut self, proto: Proto, rows: &[Row]) {
        for r in rows {
            let p = self.ports.entry((proto, r.port)).or_insert(Port {
                ip: Ipv4Addr::LOCALHOST,
                loopback4: false,
                loopback6: false,
                v4: false,
                v6: false,
            });
            match r.v4 {
                Some(ip) => {
                    // The first IPv4 row gives the address, as it did when one port was
                    // looked up at a time.
                    if !p.v4 {
                        p.ip = if ip.is_unspecified() {
                            Ipv4Addr::LOCALHOST
                        } else {
                            ip
                        };
                    }
                    p.v4 = true;
                    p.loopback4 |= r.loopback;
                }
                None => {
                    p.v6 = true;
                    p.loopback6 |= r.loopback;
                }
            }
        }
    }

    /// This process's TCP listeners and UDP sockets (IPv4 rows first).
    fn read() -> Owned {
        let pid = std::process::id();
        let (Some(tcp), Some(udp)) = (
            crate::sys::sockets_of(pid, true),
            crate::sys::sockets_of(pid, false),
        ) else {
            return Owned {
                ports: HashMap::new(),
                all: true,
            };
        };
        let mut owned = Owned::default();
        owned.add(
            Proto::Tcp,
            &tcp.into_iter().map(Row::of).collect::<Vec<_>>(),
        );
        owned.add(
            Proto::Udp,
            &udp.into_iter().map(Row::of).collect::<Vec<_>>(),
        );
        owned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dropping the last handle to a forwarder whose pump runs drops it (and the `Lan`
    /// it holds), and the pump thread ends.
    #[test]
    fn a_dropped_forwarder_stops_its_pump() {
        fn quiet(_: &str) {}
        let lan = Lan::start(crate::Options {
            game: format!("fwdtest:drop:{}", std::process::id()),
            identity: crate::Identity::ephemeral("a"),
            discovery_port: crate::test_ports::claim(1),
            extra_targets: Vec::new(),
            log: quiet,
            internet: None,
            public: None,
            lan_discovery: false,
            public_voice: None,
        })
        .expect("start");
        let f = Forwarder::new(lan.clone(), None, quiet);
        f.ensure_pump();
        let (weak, pump) = (Arc::downgrade(&f), f.pump.clone());
        // The pump is running: it has taken the forwarder in hand at least once.
        std::thread::sleep(Duration::from_millis(50));
        assert!(!pump.done.load(Ordering::Acquire));
        drop(f);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pump.done.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "the pump still runs");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            pump.stop.load(Ordering::Acquire),
            "dropped, which tells the pump to stop"
        );
        assert_eq!(weak.strong_count(), 0, "nothing holds the forwarder");
        lan.shutdown();
    }

    /// The socket tables name this process's own listeners and sockets.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn reads_this_processes_open_ports() {
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (t, u) = (
            tcp.local_addr().unwrap().port(),
            udp.local_addr().unwrap().port(),
        );
        let owned = Owned::read();
        let local = Some(Port {
            ip: Ipv4Addr::LOCALHOST,
            loopback4: true,
            loopback6: false,
            v4: true,
            v6: false,
        });
        assert_eq!(owned.get(Proto::Tcp, t), local);
        assert_eq!(owned.get(Proto::Udp, u), local);
        assert!(!owned.all);
    }

    /// Which of the game's ports are kept to this PC: a socket on loopback alone makes
    /// it so for its address family; "any", a LAN address and IPv6 "any" don't, and
    /// `[::1]` is only tried when the game has an IPv6 socket there. (Which rows are this
    /// process's is `sys`'s: its tests.)
    #[test]
    fn loopback_only_ports_are_told_from_the_tables() {
        let any6 = Ipv6Addr::UNSPECIFIED;
        let mapped = Ipv4Addr::LOCALHOST.to_ipv6_mapped();
        let v4 = |ip: [u8; 4], port: u16| SocketAddr::from((ip, port));
        let v6 = |ip: Ipv6Addr, port: u16| SocketAddr::from((ip, port));
        for tcp in [true, false] {
            let proto = if tcp { Proto::Tcp } else { Proto::Udp };
            let socks = [
                v4([127, 0, 0, 1], 1000),
                v4([0, 0, 0, 0], 1001),
                v4([10, 1, 2, 3], 1002),
                v4([0, 0, 0, 0], 1005),
                v4([127, 0, 0, 1], 1005),
                v4([127, 9, 9, 9], 1007),
                v6(Ipv6Addr::LOCALHOST, 1001),
                v6(any6, 1004),
                v6(mapped, 1006),
                v6(any6, 1002),
            ];
            let mut owned = Owned::default();
            owned.add(proto, &socks.map(Row::of));
            let get = |port| owned.get(proto, port);
            let lo = Ipv4Addr::LOCALHOST;
            let (v4lo, v6lo) = (IpAddr::V4(lo), IpAddr::V6(Ipv6Addr::LOCALHOST));
            let port = |ip, loopback4, loopback6, v4, v6| {
                Some(Port {
                    ip,
                    loopback4,
                    loopback6,
                    v4,
                    v6,
                })
            };
            assert_eq!(get(1000), port(lo, true, false, true, false));
            assert_eq!(
                get(1001),
                port(lo, false, true, true, true),
                "IPv4 any, IPv6 loopback"
            );
            assert_eq!(
                get(1002),
                port(Ipv4Addr::new(10, 1, 2, 3), false, false, true, true)
            );
            assert_eq!(get(1003), None, "not the game's");
            assert_eq!(get(1004), port(lo, false, false, false, true));
            assert_eq!(
                get(1005),
                port(lo, true, false, true, false),
                "loopback beside any"
            );
            assert_eq!(
                get(1006).map(|p| p.kept_local()),
                Some(true),
                "IPv4-mapped loopback"
            );
            assert_eq!(
                get(1007).map(|p| p.kept_local()),
                Some(true),
                "all of 127/8"
            );
            let p = |n| get(n).unwrap();
            assert!(
                p(1000).kept_local()
                    && !p(1001).kept_local()
                    && !p(1002).kept_local()
                    && !p(1004).kept_local()
            );
            // A friend gets everything the game has; a stranger only what isn't kept.
            assert_eq!(
                p(1000).connect_to(false),
                vec![v4lo],
                "no [::1] the game doesn't have"
            );
            assert_eq!(p(1000).connect_to(true), Vec::<IpAddr>::new());
            assert_eq!(p(1001).connect_to(false), vec![v4lo, v6lo]);
            assert_eq!(
                p(1001).connect_to(true),
                vec![v4lo],
                "not on to the IPv6 loopback socket"
            );
            assert_eq!(p(1004).connect_to(true), vec![v6lo]);
            assert_eq!(p(1005).connect_to(true), Vec::<IpAddr>::new());
        }
    }

    #[test]
    fn tcp_receive_queue_is_bounded() {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let _peer = l.accept().unwrap();
        let (tx, _rx) = mpsc::channel::<Vec<u8>>();
        let t = Tcp {
            peer: PeerId([1; 16]),
            socket: "peerparty-ip:t:7777:1".into(),
            stream: s,
            opener: false,
            local_addr: None,
            out: Mutex::new(Some(tx)),
            queued: AtomicUsize::new(0),
            acked: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            flow: Mutex::new(Flow {
                sent: 0,
                acked: 0,
                state: FlowState::Open,
                reading: true,
                writing: true,
                peer_done: false,
            }),
            cv: Condvar::new(),
        };
        let chunk = 64 << 10;
        let mut accepted = 0usize;
        while t.enqueue(vec![0u8; chunk]) {
            accepted += chunk;
            assert!(accepted <= RECV_QUEUE_MAX, "exceeded cap without cutting");
        }
        assert!(t.flow.lock().state == FlowState::Closed);
        assert!(t.queued.load(Ordering::Relaxed) <= RECV_QUEUE_MAX);
    }

    #[test]
    fn excluded_broadcast_filters_infrastructure_ports() {
        let b = Ipv4Addr::BROADCAST;
        assert!(is_excluded_broadcast(SocketAddrV4::new(b, 0)));
        assert!(is_excluded_broadcast(SocketAddrV4::new(
            b,
            crate::mesh::DISCOVERY_PORT
        )));
        assert!(is_excluded_broadcast(SocketAddrV4::new(
            Ipv4Addr::new(239, 255, 255, 250),
            1900
        )));
        assert!(is_excluded_broadcast(SocketAddrV4::new(
            Ipv4Addr::new(224, 0, 0, 251),
            5353
        )));
        assert!(is_excluded_broadcast(SocketAddrV4::new(
            Ipv4Addr::new(224, 0, 0, 252),
            5355
        )));
        assert!(is_excluded_broadcast(SocketAddrV4::new(b, 137)));
        assert!(is_excluded_broadcast(SocketAddrV4::new(b, 138)));
        assert!(!is_excluded_broadcast(SocketAddrV4::new(b, 27015)));
        assert!(!is_excluded_broadcast(SocketAddrV4::new(
            Ipv4Addr::new(239, 1, 2, 3),
            7777
        )));
    }

    #[test]
    fn port_udp_target_uses_ipv6_loopback_when_ipv6_only() {
        let v4_only = Port {
            ip: Ipv4Addr::new(192, 168, 1, 5),
            loopback4: false,
            loopback6: false,
            v4: true,
            v6: false,
        };
        assert_eq!(
            v4_only.udp_target(),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5))
        );
        let v6_only = Port {
            ip: Ipv4Addr::LOCALHOST,
            loopback4: false,
            loopback6: false,
            v4: false,
            v6: true,
        };
        assert_eq!(v6_only.udp_target(), IpAddr::V6(Ipv6Addr::LOCALHOST));
    }

    #[test]
    fn vlan_backing_sockets_are_network_exposed_while_slot_loopbacks_stay_private() {
        let mut owned = Owned::default();
        let rows = [
            // Virtual LAN backing address (originally 0.0.0.0:7777) -> network-exposed.
            Row::of(SocketAddr::from(([127, 100, 0, 1], 7777))),
            Row::of(SocketAddr::from(([127, 100, 0, 16], 7778))),
            // Genuine loopback & slot-namespaced loopback bridge -> private to this PC.
            Row::of(SocketAddr::from(([127, 0, 0, 1], 8080))),
            Row::of(SocketAddr::from(([127, 19, 1, 2], 8081))),
            Row::of(SocketAddr::from(([127, 100, 0, 17], 8082))),
            Row::of(SocketAddr::from(([127, 80, 1, 2], 443))),
        ];
        owned.add(Proto::Udp, &rows);
        owned.add(Proto::Tcp, &rows);
        for proto in [Proto::Udp, Proto::Tcp] {
            let p7777 = owned.get(proto, 7777).unwrap();
            assert!(
                !p7777.kept_local(),
                "vlan backing slot 0 is reachable by public peers"
            );
            assert_eq!(
                p7777.connect_to(true),
                vec![IpAddr::V4(Ipv4Addr::new(127, 100, 0, 1))]
            );
            let p7778 = owned.get(proto, 7778).unwrap();
            assert!(
                !p7778.kept_local(),
                "vlan backing slot 15 is reachable by public peers"
            );
            for private_port in [8080, 8081, 8082, 443] {
                let p = owned.get(proto, private_port).unwrap();
                assert!(p.kept_local(), "port {private_port} stays loopback-only");
                assert!(
                    p.connect_to(true).is_empty(),
                    "public peers blocked from port {private_port}"
                );
            }
        }
    }

    #[test]
    fn parse_udp_frame_validates_bounds_and_ports() {
        assert_eq!(parse_udp_frame(&[]), None);
        assert_eq!(parse_udp_frame(&[0, 1, 2]), None);
        assert_eq!(
            parse_udp_frame(&[0, 0, 0x1e, 0x61, 1]),
            None,
            "zero dst port rejected"
        );
        let mut stack = [0u8; 64];
        let framed = frame_udp_into(7777, 12345, b"hello", &mut stack).unwrap();
        assert_eq!(parse_udp_frame(framed), Some((7777, 12345, &b"hello"[..])));
        let mut short = [0u8; 8];
        assert_eq!(
            frame_udp_into(7777, 12345, b"hello", &mut short),
            None,
            "short buffer rejected"
        );
        let oversized = vec![0x1e; 4 + MAX_UDP_PAYLOAD + 1];
        assert_eq!(parse_udp_frame(&oversized), None);
    }

    #[test]
    fn ack_frame_encodes_tag_and_big_endian_count() {
        assert_eq!(ack_frame(0), [ACK, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(ack_frame(ACK_EVERY), [ACK, 0, 0, 0, 0, 0, 1, 0, 0]);
        assert_eq!(
            ack_frame(0x0102_0304_0506_0708),
            [ACK, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]
        );
    }

    struct CountingWriter {
        out: Vec<u8>,
        writes: usize,
        vectored_calls: usize,
        max_per_write: Option<usize>,
        fail_after: Option<usize>,
    }

    impl CountingWriter {
        fn new() -> Self {
            Self {
                out: Vec::new(),
                writes: 0,
                vectored_calls: 0,
                max_per_write: None,
                fail_after: None,
            }
        }
    }

    impl Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.fail_after.is_some_and(|n| self.writes >= n) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "closed",
                ));
            }
            self.writes += 1;
            let n = self
                .max_per_write
                .map_or(buf.len(), |cap| cap.min(buf.len()));
            self.out.extend_from_slice(&buf[..n]);
            Ok(n)
        }

        fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> std::io::Result<usize> {
            if self.fail_after.is_some_and(|n| self.writes >= n) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "closed",
                ));
            }
            self.writes += 1;
            self.vectored_calls += 1;
            let mut budget = self.max_per_write.unwrap_or(usize::MAX);
            let mut total = 0usize;
            for b in bufs {
                if budget == 0 {
                    break;
                }
                let take = b.len().min(budget);
                self.out.extend_from_slice(&b[..take]);
                total += take;
                budget -= take;
            }
            Ok(total)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn tcp_writer_batches_vectored_writes_and_handles_eof_sentinel() {
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let chunks = [
            b"alpha-".to_vec(),
            b"bravo-".to_vec(),
            b"charlie-".to_vec(),
            b"delta".to_vec(),
        ];
        let total: usize = chunks.iter().map(Vec::len).sum();
        let queued = AtomicUsize::new(total);
        for c in chunks {
            tx.send(c).unwrap();
        }
        // Empty Vec is the EOF sentinel right after queued data chunks.
        tx.send(Vec::new()).unwrap();

        let mut w = CountingWriter::new();
        let mut acks = Vec::new();
        let outcome = run_tcp_writer(&mut w, &rx, &queued, |m| acks.push(m));
        assert_eq!(outcome, TcpWriteOutcome::Eof);
        assert_eq!(w.out, b"alpha-bravo-charlie-delta");
        assert_eq!(
            w.writes, 1,
            "all 4 chunks coalesced into one vectored write"
        );
        assert_eq!(w.vectored_calls, 1);
        assert_eq!(queued.load(Ordering::Relaxed), 0);
        assert!(acks.is_empty());

        // Partial vectored writes across IoSlice boundaries must preserve every byte.
        let (tx2, rx2) = mpsc::channel::<Vec<u8>>();
        let c1 = b"0123456789".to_vec();
        let c2 = b"abcdefghij".to_vec();
        let c3 = b"KLMNOPQRST".to_vec();
        let queued2 = AtomicUsize::new(c1.len() + c2.len() + c3.len());
        tx2.send(c1).unwrap();
        tx2.send(c2).unwrap();
        tx2.send(c3).unwrap();
        tx2.send(Vec::new()).unwrap();

        let mut w2 = CountingWriter::new();
        w2.max_per_write = Some(7);
        let outcome2 = run_tcp_writer(&mut w2, &rx2, &queued2, |_| {});
        assert_eq!(outcome2, TcpWriteOutcome::Eof);
        assert_eq!(w2.out, b"0123456789abcdefghijKLMNOPQRST");
        assert_eq!(queued2.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn tcp_writer_emits_stack_acks_and_accounts_queued_on_error() {
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let part = 32 << 10;
        let queued = AtomicUsize::new(part * 3);
        for b in [1u8, 2, 3] {
            tx.send(vec![b; part]).unwrap();
        }
        drop(tx);

        let mut w = CountingWriter::new();
        let mut acks = Vec::new();
        let outcome = run_tcp_writer(&mut w, &rx, &queued, |m| acks.push(m));
        assert_eq!(outcome, TcpWriteOutcome::Disconnected);
        assert_eq!(w.out.len(), part * 3);
        assert_eq!(w.writes, 1);
        assert_eq!(queued.load(Ordering::Relaxed), 0);
        assert_eq!(acks, vec![ack_frame((part * 3) as u64)]);

        // Write error must still subtract all dequeued batch bytes from `queued`.
        let (tx_err, rx_err) = mpsc::channel::<Vec<u8>>();
        let queued_err = AtomicUsize::new(30);
        tx_err.send(vec![0u8; 10]).unwrap();
        tx_err.send(vec![0u8; 20]).unwrap();
        let mut w_err = CountingWriter::new();
        w_err.fail_after = Some(0);
        let outcome_err = run_tcp_writer(&mut w_err, &rx_err, &queued_err, |_| {});
        assert_eq!(outcome_err, TcpWriteOutcome::WriteErr);
        assert_eq!(queued_err.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn tcp_key_borrows_without_string_allocation() {
        let p = PeerId([7; 16]);
        let mut set: HashSet<(PeerId, String)> = HashSet::new();
        set.insert((p, "peerparty-ip:t:7777:1".into()));
        assert!(set.contains(tcp_key(&(p, "peerparty-ip:t:7777:1"))));
        assert!(!set.contains(tcp_key(&(p, "peerparty-ip:t:7777:2"))));
        assert!(set.remove(tcp_key(&(p, "peerparty-ip:t:7777:1"))));
        assert!(set.is_empty());
    }

    #[test]
    fn udp_alias_batch_drains_burst_and_filters_foreign_ports() {
        let alias = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        alias
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let game = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let foreign = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();

        let alias_addr = alias.local_addr().unwrap();
        let local_port = game.local_addr().unwrap().port();
        let remote_port = 27015u16;

        for i in 0..5u8 {
            game.send_to(&[b'g', i], alias_addr).unwrap();
        }
        foreign.send_to(b"bad", alias_addr).unwrap();
        game.send_to(&[b'g', 5], alias_addr).unwrap();

        let mut bufs = UdpAliasBuf::new(remote_port, local_port);
        let mut got = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while got.len() < 6 && Instant::now() < deadline {
            pump_udp_alias_once(
                &alias,
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                local_port,
                &mut bufs,
                |pkt| {
                    let (dst, src, payload) = parse_udp_frame(pkt).expect("valid udp frame");
                    assert_eq!(dst, remote_port);
                    assert_eq!(src, local_port);
                    got.push(payload.to_vec());
                },
            );
        }
        let expected: Vec<Vec<u8>> = (0..6u8).map(|i| vec![b'g', i]).collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn packet_cache_skips_closed_tcp_stream() {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let _peer = l.accept().unwrap();
        let (tx, _rx) = mpsc::channel::<Vec<u8>>();
        let peer = PeerId([9; 16]);
        let socket = "peerparty-ip:t:7777:1";
        let t = Arc::new(Tcp {
            peer,
            socket: socket.into(),
            stream: s,
            opener: false,
            local_addr: None,
            out: Mutex::new(Some(tx)),
            queued: AtomicUsize::new(0),
            acked: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            flow: Mutex::new(Flow {
                sent: 0,
                acked: 0,
                state: FlowState::Open,
                reading: true,
                writing: true,
                peer_done: false,
            }),
            cv: Condvar::new(),
        });
        let cache = PacketCache {
            udp: None,
            tcp: Some(t.clone()),
        };
        assert!(cache.tcp_hit(peer, socket));
        assert!(!cache.tcp_hit(peer, "peerparty-ip:t:7777:2"));
        t.kill();
        assert!(t.closed.load(Ordering::Acquire));
        assert!(t.flow.lock().state == FlowState::Closed);
        assert!(
            !cache.tcp_hit(peer, socket),
            "killed stream must not hit PacketCache"
        );
    }
}
