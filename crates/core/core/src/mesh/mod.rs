//! Discovery and connections.
//!
//! Every copy broadcasts a small UDP beacon once a second on a fixed port, bound with
//! SO_REUSEADDR so every copy on one PC hears every other. A beacon from an unknown peer
//! of the same game makes us dial its TCP port. Each connection starts with a Hello in
//! both directions, then carries length-prefixed `Msg` frames. Each connection has a
//! reader thread and a writer thread fed by a queue, so the game thread never blocks on
//! the network. When both sides dial at once, the engine keeps one (see `Sink`).
//!
//! Copies on the same PC also meet through a peer board, with no network at all (a PC
//! that's offline, with no adapter up, has nowhere to send a broadcast): each copy keeps
//! a file `%LOCALAPPDATA%\peerparty\peers\<id>.peer` naming its game and TCP port, open
//! without delete sharing for as long as it runs, and dials the others' over loopback.
//! A file that can be deleted belongs to a copy that's gone.
//!
//! Unreliable channel data goes over UDP instead, once the peer has answered a UDP
//! ping on the data socket its Hello named: a firewall that lets the TCP connection
//! through but not UDP leaves it on TCP rather than losing it. Datagrams start with
//! "PP", the wire version and the sender's id; only channel data travels in them.
//!
//! Datagrams are only taken from the IP address the peer's TCP connection comes from.
//! Two copies of this version also agree on sequenced datagrams: each side puts a
//! capability byte and a random per-connection epoch in its ping and pong bodies (older
//! copies send and ignore empty bodies), and once a pong echoes our epoch, our channel
//! data goes as `DGRAM_SEQ` (epoch + sequence number + message). The receiver drops
//! sequenced datagrams with the wrong epoch (a previous connection's, or a forger's who
//! never saw a ping) and duplicates or ones more than 64 behind the newest; datagrams
//! reordered within that window are still delivered. This is not cryptographic
//! authentication: anyone on the LAN can watch pings and claim a peer's id over TCP.
//! The bridge trusts its LAN, as the games' own LAN modes do.

mod board;
mod conn;
mod datagram;
mod framing;
#[cfg(test)]
mod tests;
mod transport;

pub(crate) use board::subnet_broadcasts;
pub use conn::Conn;
pub(crate) use conn::SEND_QUEUE_MAX;
pub(crate) use datagram::datagram_is_from;
#[cfg(any(test, feature = "test-util"))]
pub(crate) use datagram::unreliable_datagram;

use crate::sync::Mutex;
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use board::Board;
use datagram::{UdpRecvBuf, handle_datagram_into, parse_datagram, pump_udp_once};
use transport::{Transport, handshake};

use crate::id::PeerId;
use crate::wire::{Beacon, Msg, VERSION};

/// Default UDP port for LAN discovery beacons.
pub const DISCOVERY_PORT: u16 = 47590;
const BEACON_EVERY: Duration = Duration::from_secs(1);
/// How often the beacon thread looks at this PC's networks again (`subnet_broadcasts`).
const ADAPTERS_EVERY: Duration = Duration::from_secs(30);
/// How long a beacon heard from another PC stays on this copy's `.heard` list.
const HEARD_FOR: Duration = Duration::from_secs(5);

/// Peers another PC's beacons told this copy about, by id: (address, TCP port, when).
type Heard = Arc<Mutex<HashMap<PeerId, (IpAddr, u16, Instant)>>>;
/// How long a dial and the Hello exchange may take. Tests start an engine with a
/// shorter one (`TestTiming`); an idle connection must outlive it, because the timeout
/// is cleared once the Hello is done.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Connections whose Hello we're still waiting for, at most: each has a thread until it
/// says hello or HANDSHAKE_TIMEOUT passes, and anything that can reach the port can open
/// them. More are closed at once (a real peer dials again within a second).
const MAX_HANDSHAKES: usize = 128;
/// How often we try the LAN path to a peer we already reach through an internet tunnel
/// (its beacon or board entry says it's here too): a LAN that blocks the connection
/// then costs one failed dial per peer this often, not one a second.
/// How often a peer we already reach through a tunnel is dialed on the LAN. Tests start
/// an engine with a shorter one (`TestTiming`).
pub(crate) const LAN_UPGRADE_EVERY: Duration = Duration::from_secs(15);

/// One borrowed `Msg::ChanData` datagram queued for batched delivery to [`Sink::chan_data_batch`].
pub(crate) struct ChanDataItem<'a> {
    pub(crate) conn: Arc<Conn>,
    pub(crate) socket: &'a str,
    pub(crate) channel: u8,
    pub(crate) reliable: bool,
    pub(crate) data: &'a [u8],
}

pub(crate) trait Sink: Send + Sync + 'static {
    /// A handshaken connection. Returns false when we already have a better one: the
    /// new one is then retired, not cut, so what the peer already sent on it arrives.
    fn connected(&self, conn: &Arc<Conn>, name: String) -> bool;
    /// `ordered` is true for a frame off the TCP stream, false for a datagram.
    fn message(&self, conn: &Arc<Conn>, msg: Msg, ordered: bool);
    /// Borrowed fast path for unreliable `Msg::ChanData` datagrams.
    fn chan_data(&self, conn: &Arc<Conn>, socket: &str, channel: u8, reliable: bool, data: &[u8]) {
        self.message(
            conn,
            Msg::ChanData {
                socket: socket.into(),
                channel,
                reliable,
                data: data.to_vec(),
            },
            false,
        );
    }
    /// Batched borrowed fast path for unreliable `Msg::ChanData` datagrams.
    fn chan_data_batch(&self, items: &[ChanDataItem<'_>]) {
        for item in items {
            self.chan_data(
                &item.conn,
                item.socket,
                item.channel,
                item.reliable,
                item.data,
            );
        }
    }
    fn disconnected(&self, conn: &Arc<Conn>);
    fn knows(&self, peer: PeerId) -> bool;
    /// Known, but only through an internet tunnel: a LAN connection would replace it.
    fn upgradable(&self, peer: PeerId) -> bool;
    /// The live connection to a peer.
    fn conn(&self, peer: PeerId) -> Option<Arc<Conn>>;
    /// A copy of our game that speaks another wire version (an older or newer PeerParty)
    /// was heard: the two can't connect, and the player should know why.
    fn other_version(&self, id: PeerId, version: u16);
    fn log(&self, line: &str);
}

pub(crate) struct Config {
    pub game: String,
    pub me: PeerId,
    /// The key `me` is the hash of: what our hello is proved with.
    pub key: Arc<crate::identity_key::IdentityKey>,
    pub name: String,
    pub discovery_port: u16,
    /// Extra beacon targets for networks broadcast doesn't cross (VPNs, other subnets).
    pub extra_targets: Vec<SocketAddr>,
    /// Beacons and the same-PC board. Off, the mesh only connects where it's told to
    /// (`Mesh::dial_local`, from the internet tunnel) and to whoever dials it.
    pub lan_discovery: AtomicBool,
    pub handshake_timeout: Duration,
    pub lan_upgrade_every: Duration,
}

impl Config {
    pub(super) fn lan(&self) -> bool {
        self.lan_discovery.load(Ordering::Relaxed)
    }
}

/// When we last tried the LAN path to peers we reach through a tunnel (see
/// LAN_UPGRADE_EVERY), and how many tries so far.
#[derive(Default)]
pub(crate) struct Upgrades {
    last: Mutex<HashMap<PeerId, Instant>>,
    pub(crate) tries: AtomicU64,
    /// LAN dials that timed out in a row, by peer, and when the last one did: a peer
    /// whose beacons reach us but whose port never answers is behind a firewall that
    /// drops connections (see `Lan::unreachable`).
    pub(crate) timeouts: Mutex<HashMap<PeerId, (u32, Instant)>>,
}

impl Upgrades {
    /// Peers whose last `n` or more LAN dials timed out, the last within `within`.
    pub(crate) fn timed_out(&self, n: u32, within: Duration) -> Vec<(PeerId, u32)> {
        let mut t = self.timeouts.lock();
        t.retain(|_, (_, at)| at.elapsed() < within);
        let mut out: Vec<(PeerId, u32)> = t
            .iter()
            .filter(|(_, (k, _))| *k >= n)
            .map(|(p, (k, _))| (*p, *k))
            .collect();
        out.sort();
        out
    }

    /// Whether a LAN dial to this peer should wait: its last ones timed out (a firewall
    /// that drops connections), so it is tried less often, up to every 30 s, instead of
    /// at every beacon: each try holds a thread for a handshake timeout.
    fn backing_off(&self, id: PeerId) -> bool {
        let t = self.timeouts.lock();
        t.get(&id).is_some_and(|(n, at)| {
            *n >= 3 && at.elapsed() < Duration::from_secs((u64::from(*n) * 5).min(30))
        })
    }

    fn dialed(&self, id: PeerId, timed_out: bool) {
        let mut t = self.timeouts.lock();
        if !timed_out {
            t.remove(&id);
            return;
        }
        if t.len() >= 1024 && !t.contains_key(&id) {
            return;
        }
        let e = t.entry(id).or_insert((0, Instant::now()));
        e.0 = e.0.saturating_add(1);
        e.1 = Instant::now();
    }
}

/// Whether to dial a peer a beacon or the board told us about: one we don't know, or one
/// we only reach through an internet tunnel (from the lower id's side only, so the two
/// don't dial each other at once, and at most every LAN_UPGRADE_EVERY).
fn wanted(id: PeerId, cfg: &Config, sink: &Arc<dyn Sink>, upgrades: &Upgrades) -> bool {
    if !sink.knows(id) {
        return true;
    }
    if cfg.me > id || !sink.upgradable(id) {
        return false;
    }
    let now = Instant::now();
    let mut last = upgrades.last.lock();
    if last
        .get(&id)
        .is_some_and(|t| now.duration_since(*t) < cfg.lan_upgrade_every)
    {
        return false;
    }
    last.retain(|_, t| now.duration_since(*t) < cfg.lan_upgrade_every);
    if last.len() >= 4096 {
        return false;
    }
    last.insert(id, now);
    let n = upgrades.tries.fetch_add(1, Ordering::Relaxed) + 1;
    sink.log(&format!(
        "lan {id} is on our LAN too: trying the LAN path ({n} tries so far)"
    ));
    true
}

pub(crate) struct Mesh {
    pub port: u16,
    stop: Arc<AtomicBool>,
    cfg: Arc<Config>,
    sink: Arc<dyn Sink>,
    dialing: Dialing,
    data: Arc<UdpSocket>,
    pub(crate) upgrades: Arc<Upgrades>,
    /// Our listener and sockets are ours, not the game's: the typed-IP forwarder never
    /// delivers a peer's traffic to them (see `own`).
    _own: Vec<crate::own::Held>,
}

impl Mesh {
    /// Dials a peer at a port on this PC (e.g. a relayed connection's local end), as for a beacon.
    pub fn dial_local(&self, port: u16, id: PeerId) {
        dial(
            Ipv4Addr::LOCALHOST.into(),
            port,
            id,
            false,
            &self.cfg,
            &self.sink,
            &self.dialing,
            &self.data,
            &self.upgrades,
        );
    }

    /// Attaches a direct in-process internet tunnel without loopback sockets.
    pub fn attach_direct(
        &self,
        tunnel: crate::inet::DirectTunnel,
        expect: Option<PeerId>,
    ) -> io::Result<()> {
        let (cfg, sink, data) = (self.cfg.clone(), self.sink.clone(), self.data.clone());
        thread::Builder::new()
            .name("peerparty-handshake".into())
            .spawn(move || {
                if let Err(err) =
                    handshake(Transport::Direct(tunnel), &cfg, &sink, &data, expect, false)
                {
                    sink.log(&format!("lan tunnel handshake failed: {err}"));
                }
            })?;
        Ok(())
    }

    /// Delivers an authenticated datagram received over a direct in-process tunnel.
    pub fn deliver_dgram(&self, mesh_addr: SocketAddr, d: &[u8]) {
        self.deliver_dgrams(&[(mesh_addr, d)]);
    }

    /// Delivers a batch of authenticated datagrams received over direct in-process tunnels,
    /// coalescing `Msg::ChanData` frames into a single [`Sink::chan_data_batch`] call.
    pub fn deliver_dgrams(&self, dgrams: &[(SocketAddr, &[u8])]) {
        if dgrams.is_empty() {
            return;
        }
        let mut out = Vec::with_capacity(dgrams.len());
        let mut last_conn: Option<(PeerId, Arc<Conn>)> = None;
        for &(mesh_addr, d) in dgrams {
            let Some((kind, peer, body)) = parse_datagram(d) else {
                continue;
            };
            let conn = match &last_conn {
                Some((p, c)) if *p == peer => c.clone(),
                _ => {
                    let Some(c) = self.sink.conn(peer) else {
                        continue;
                    };
                    last_conn = Some((peer, c.clone()));
                    c
                }
            };
            if conn.addr != mesh_addr {
                continue;
            }
            handle_datagram_into(
                kind, peer, body, None, false, &conn, &self.data, &self.sink, &mut out,
            );
        }
        if !out.is_empty() {
            self.sink.chan_data_batch(&out);
        }
    }

    /// Turns LAN beacons and the same-PC board on or off while running.
    pub fn set_lan_discovery(&self, on: bool) {
        self.cfg.lan_discovery.store(on, Ordering::Relaxed);
    }

    pub fn stop(&self) {
        if self.stop.swap(true, Ordering::Relaxed) {
            return;
        }
        // The accept thread is blocked in accept(): a connection of our own wakes it to
        // see the flag, and it closes the listener.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
            Duration::from_secs(1),
        );
    }
}

pub(crate) fn start(cfg: Config, sink: Arc<dyn Sink>) -> io::Result<Mesh> {
    let listener = TcpListener::bind((crate::bind_ip(), 0))?;
    let port = listener.local_addr()?.port();
    let udp = discovery_socket(cfg.discovery_port)?;
    let data = Arc::new(UdpSocket::bind((crate::bind_ip(), 0))?);
    data.set_read_timeout(Some(Duration::from_millis(500)))?;
    let own = vec![
        crate::own::tcp(port),
        crate::own::udp(cfg.discovery_port),
        crate::own::udp(data.local_addr()?.port()),
    ];
    let stop = Arc::new(AtomicBool::new(false));
    let mut start_guard = StartGuard {
        stop: stop.clone(),
        port,
        accept_started: false,
        disarmed: false,
    };
    let cfg = Arc::new(cfg);
    let dialing = Arc::new(Mutex::new(HashSet::new()));
    let upgrades = Arc::new(Upgrades::default());
    let heard: Heard = Arc::new(Mutex::new(HashMap::new()));

    spawn_udp_thread(&data, &sink, &stop)?;
    spawn_accept_thread(listener, &cfg, &sink, &stop, &data)?;
    start_guard.accept_started = true;
    spawn_beacon_thread(
        udp.try_clone()?,
        port,
        &cfg,
        &stop,
        &sink,
        &dialing,
        &data,
        &upgrades,
        &heard,
    )?;
    spawn_discovery_thread(udp, &cfg, &sink, &stop, &dialing, &data, &upgrades, &heard)?;

    start_guard.disarmed = true;
    Ok(Mesh {
        port,
        stop,
        cfg,
        sink,
        dialing,
        data,
        upgrades,
        _own: own,
    })
}

fn spawn_udp_thread(
    data: &Arc<UdpSocket>,
    sink: &Arc<dyn Sink>,
    stop: &Arc<AtomicBool>,
) -> io::Result<()> {
    let (data, sink, stop) = (data.clone(), sink.clone(), stop.clone());
    thread::Builder::new()
        .name("peerparty-udp".into())
        .spawn(move || {
            let mut bufs = UdpRecvBuf::new();
            let mut foreign: u64 = 0;
            while !stop.load(Ordering::Relaxed) {
                pump_udp_once(&data, &sink, &stop, &mut bufs, &mut foreign);
            }
        })?;
    Ok(())
}

fn spawn_accept_thread(
    listener: TcpListener,
    cfg: &Arc<Config>,
    sink: &Arc<dyn Sink>,
    stop: &Arc<AtomicBool>,
    data: &Arc<UdpSocket>,
) -> io::Result<()> {
    let (cfg, sink, stop, data) = (cfg.clone(), sink.clone(), stop.clone(), data.clone());
    thread::Builder::new()
        .name("peerparty-accept".into())
        .spawn(move || {
            let waiting = Arc::new(AtomicUsize::new(0));
            let mut turned_away: u64 = 0;
            for stream in listener.incoming() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                if waiting.load(Ordering::Relaxed) >= MAX_HANDSHAKES {
                    // Dropped, which closes it.
                    turned_away += 1;
                    if turned_away <= 3 || turned_away.is_power_of_two() {
                        sink.log(&format!(
                            "lan: {MAX_HANDSHAKES} connections haven't said hello yet: closed another ({turned_away} so far)"
                        ));
                    }
                    continue;
                }
                waiting.fetch_add(1, Ordering::Relaxed);
                let guard = WaitingGuard(waiting.clone());
                let (cfg_c, sink_c, data_c) = (cfg.clone(), sink.clone(), data.clone());
                if let Err(e) = thread::Builder::new()
                    .name("peerparty-handshake".into())
                    .spawn(move || {
                        let _guard = guard;
                        if let Err(err) = handshake(
                            Transport::Tcp(stream),
                            &cfg_c,
                            &sink_c,
                            &data_c,
                            None,
                            false,
                        ) {
                            sink_c.log(&format!("lan accept failed: {err}"));
                        }
                    })
                {
                    sink.log(&format!("lan accept spawn failed: {e}"));
                }
            }
        })?;
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "thread spawn helper forwarding shared Arc state handles"
)]
fn spawn_beacon_thread(
    udp: UdpSocket,
    port: u16,
    cfg: &Arc<Config>,
    stop: &Arc<AtomicBool>,
    sink: &Arc<dyn Sink>,
    dialing: &Dialing,
    data: &Arc<UdpSocket>,
    upgrades: &Arc<Upgrades>,
    heard: &Heard,
) -> io::Result<()> {
    let (cfg, stop) = (cfg.clone(), stop.clone());
    let beacon = Beacon {
        game: cfg.game.clone(),
        id: cfg.me,
        port,
    }
    .encode();
    let (sink, dialing, data, upgrades, heard) = (
        sink.clone(),
        dialing.clone(),
        data.clone(),
        upgrades.clone(),
        heard.clone(),
    );
    thread::Builder::new()
        .name("peerparty-beacon".into())
        .spawn(move || {
            let broadcast = SocketAddrV4::new(Ipv4Addr::BROADCAST, cfg.discovery_port);
            let mut board: Option<Board> = None;
            let mut board_tried: Option<Instant> = None;
            // 255.255.255.255 leaves through one network only (the default route's):
            // each network's own broadcast address reaches the others too.
            let mut subnets: Vec<Ipv4Addr> = Vec::new();
            let mut subnets_at: Option<Instant> = None;
            let mut shared: Vec<(PeerId, IpAddr, u16)> = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                // LAN discovery can be turned on and off while we run.
                let lan = cfg.lan();
                if !lan {
                    board = None;
                    board_tried = None;
                    shared.clear();
                } else if board.is_none()
                    && board_tried.is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
                {
                    board_tried = Some(Instant::now());
                    board = Board::open(&cfg, port);
                    shared.clear();
                }
                if lan && !crate::loopback_only() {
                    let _ = udp.send_to(&beacon, broadcast);
                    if subnets_at.is_none_or(|t| t.elapsed() >= ADAPTERS_EVERY) {
                        subnets_at = Some(Instant::now());
                        subnets = subnet_broadcasts();
                    }
                    for b in &subnets {
                        let _ = udp.send_to(&beacon, SocketAddrV4::new(*b, cfg.discovery_port));
                    }
                }
                if lan {
                    for t in &cfg.extra_targets {
                        let _ = udp.send_to(&beacon, t);
                    }
                }
                // Read again: discovery turned off since the top of this pass dials
                // nobody from the board.
                if let Some(board) = &mut board
                    && cfg.lan()
                {
                    let others = board.others(&cfg);
                    for &(id, tcp) in &others {
                        if wanted(id, &cfg, &sink, &upgrades) {
                            dial(
                                Ipv4Addr::LOCALHOST.into(),
                                tcp,
                                id,
                                true,
                                &cfg,
                                &sink,
                                &dialing,
                                &data,
                                &upgrades,
                            );
                        }
                    }
                    // A beacon sent to this PC's address (an extra target) reaches
                    // only one of the copies sharing the discovery port: each copy
                    // says on the board what it heard, and the others dial that too.
                    let mut now_heard: Vec<(PeerId, IpAddr, u16)> = {
                        let mut h = heard.lock();
                        h.retain(|_, (_, _, at)| at.elapsed() < HEARD_FOR);
                        h.iter()
                            .map(|(id, (ip, port, _))| (*id, *ip, *port))
                            .collect()
                    };
                    now_heard.sort();
                    if now_heard != shared {
                        board.share_heard(&now_heard);
                        shared = now_heard;
                    }
                    for (id, ip, tcp) in board.heard_by(&others) {
                        if id != cfg.me
                            && !upgrades.backing_off(id)
                            && wanted(id, &cfg, &sink, &upgrades)
                        {
                            dial(ip, tcp, id, true, &cfg, &sink, &dialing, &data, &upgrades);
                        }
                    }
                }
                thread::sleep(BEACON_EVERY);
            }
            drop(board);
        })?;
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "thread spawn helper forwarding shared Arc state handles"
)]
fn spawn_discovery_thread(
    udp: UdpSocket,
    cfg: &Arc<Config>,
    sink: &Arc<dyn Sink>,
    stop: &Arc<AtomicBool>,
    dialing: &Dialing,
    data: &Arc<UdpSocket>,
    upgrades: &Arc<Upgrades>,
    heard: &Heard,
) -> io::Result<()> {
    let (cfg, sink, stop, dialing, data, upgrades, heard) = (
        cfg.clone(),
        sink.clone(),
        stop.clone(),
        dialing.clone(),
        data.clone(),
        upgrades.clone(),
        heard.clone(),
    );
    thread::Builder::new()
        .name("peerparty-discovery".into())
        .spawn(move || {
            let mut buf = [0u8; 1500];
            while !stop.load(Ordering::Relaxed) {
                let Ok((n, from)) = udp.recv_from(&mut buf) else {
                    continue;
                };
                let Some(b) = Beacon::decode(&buf[..n]) else {
                    if cfg.lan()
                        && let Some((version, game, id)) = Beacon::peek(&buf[..n])
                        && version != VERSION
                        && game == cfg.game
                        && id != cfg.me
                    {
                        sink.other_version(id, version);
                    }
                    continue;
                };
                if b.port == 0 {
                    continue;
                }
                if cfg.lan() && b.id != cfg.me && b.game == cfg.game && !from.ip().is_loopback() {
                    let mut h = heard.lock();
                    if h.len() < 256 || h.contains_key(&b.id) {
                        h.insert(b.id, (from.ip(), b.port, Instant::now()));
                    }
                }
                if !cfg.lan()
                    || b.id == cfg.me
                    || b.game != cfg.game
                    || upgrades.backing_off(b.id)
                    || !wanted(b.id, &cfg, &sink, &upgrades)
                {
                    continue;
                }
                dial(
                    from.ip(),
                    b.port,
                    b.id,
                    true,
                    &cfg,
                    &sink,
                    &dialing,
                    &data,
                    &upgrades,
                );
            }
        })?;
    Ok(())
}

struct StartGuard {
    stop: Arc<AtomicBool>,
    port: u16,
    accept_started: bool,
    disarmed: bool,
}

impl Drop for StartGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        self.stop.store(true, Ordering::Relaxed);
        if self.accept_started {
            let _ = TcpStream::connect_timeout(
                &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
                Duration::from_secs(1),
            );
        }
    }
}

struct WaitingGuard(Arc<AtomicUsize>);

impl Drop for WaitingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct DialingGuard {
    dialing: Dialing,
    key: (PeerId, SocketAddr),
}

impl Drop for DialingGuard {
    fn drop(&mut self) {
        self.dialing.lock().remove(&self.key);
    }
}

/// Dials under way, by peer and address: one to a peer's LAN address that hangs (a
/// firewall that drops connections) doesn't keep its internet tunnel, a loopback port,
/// from being dialed meanwhile.
type Dialing = Arc<Mutex<HashSet<(PeerId, SocketAddr)>>>;

/// Dials a peer we heard about, unless a dial to it at that address is already under
/// way. `lan`: found by LAN discovery (a beacon, the board), not an internet tunnel's
/// end: LAN discovery turned off meanwhile (a pass of the beacon thread that had already
/// looked, a dial still connecting) drops it, so a link cut just after can't come back
/// on the LAN in place of its tunnel.
#[expect(
    clippy::too_many_arguments,
    reason = "internal dial helper forwarding shared mesh state handles"
)]
fn dial(
    ip: IpAddr,
    port: u16,
    id: PeerId,
    lan: bool,
    cfg: &Arc<Config>,
    sink: &Arc<dyn Sink>,
    dialing: &Dialing,
    data: &Arc<UdpSocket>,
    upgrades: &Arc<Upgrades>,
) {
    let addr = SocketAddr::new(ip, port);
    {
        let mut d = dialing.lock();
        if d.len() >= 4096 || !d.insert((id, addr)) {
            return;
        }
    }
    let guard = DialingGuard {
        dialing: dialing.clone(),
        key: (id, addr),
    };
    let (cfg_c, sink_c, data_c, upgrades_c) =
        (cfg.clone(), sink.clone(), data.clone(), upgrades.clone());
    if let Err(e) = thread::Builder::new()
        .name("peerparty-dial".into())
        .spawn(move || {
            let _guard = guard;
            if lan && !cfg_c.lan() {
                sink_c.log(&format!(
                    "lan dial {} dropped: LAN discovery was turned off",
                    crate::redact::RedactedLanAddr::new(addr)
                ));
                return;
            }
            let connected = TcpStream::connect_timeout(&addr, cfg_c.handshake_timeout);
            // A connect that times out (rather than being refused) is what a firewall that
            // drops connections looks like; this PC's own loopback never has one.
            let timed_out = matches!(&connected, Err(e) if e.kind() == io::ErrorKind::TimedOut)
                && !ip.is_loopback();
            if connected.is_ok() || timed_out {
                upgrades_c.dialed(id, timed_out);
            }
            let result = connected.and_then(|s| {
                handshake(Transport::Tcp(s), &cfg_c, &sink_c, &data_c, Some(id), lan)
            });
            if let Err(e) = result {
                sink_c.log(&format!(
                    "lan dial {} failed: {e}",
                    crate::redact::RedactedLanAddr::new(addr)
                ));
            }
        })
    {
        sink.log(&format!(
            "lan dial {} spawn failed: {e}",
            crate::redact::RedactedLanAddr::new(addr)
        ));
    }
}

/// A UDP socket on the discovery port that every copy on this machine can share.
fn discovery_socket(port: u16) -> io::Result<UdpSocket> {
    let udp = crate::sys::shared_udp_socket(crate::bind_ip(), port)?;
    udp.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(udp)
}
