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
mod sink;
#[cfg(test)]
mod tests;
mod transport;
mod types;

pub(crate) use board::subnet_broadcasts;
pub use conn::Conn;
pub(crate) use conn::{PUBLIC_FRAME_MAX, SEND_QUEUE_MAX};
pub(crate) use datagram::datagram_is_from;
#[cfg(any(test, feature = "test-util"))]
pub(crate) use datagram::unreliable_datagram;
pub(crate) use sink::{ChanDataItem, Sink};
pub(crate) use types::Config;
#[cfg(test)]
pub(crate) use types::WireFrame;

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
use crate::wire::{Beacon, VERSION};

/// Default UDP port for LAN discovery beacons.
pub const DISCOVERY_PORT: u16 = 47590;
const BEACON_EVERY: Duration = Duration::from_secs(1);
/// How often the beacon thread looks at this PC's networks again (`subnet_broadcasts`).
const ADAPTERS_EVERY: Duration = Duration::from_secs(30);
/// How long a beacon heard from another PC stays on this copy's `.heard` list.
const HEARD_FOR: Duration = Duration::from_secs(5);

/// Peers another PC's beacons told this copy about, by id: (address, TCP port, when).
#[derive(Default)]
struct HeardMap {
    entries: HashMap<PeerId, (IpAddr, u16, Instant)>,
    next_expire: Option<Instant>,
}

impl HeardMap {
    fn record(&mut self, id: PeerId, ip: IpAddr, port: u16, now: Instant) {
        if self.entries.len() < 256 || self.entries.contains_key(&id) {
            self.entries.insert(id, (ip, port, now));
            let expire = now + HEARD_FOR;
            self.next_expire = Some(self.next_expire.map_or(expire, |cur| cur.min(expire)));
        }
    }

    #[cfg(test)]
    fn snapshot(&mut self, now: Instant) -> Vec<(PeerId, IpAddr, u16)> {
        let mut out = Vec::with_capacity(self.entries.len());
        self.snapshot_into(now, &mut out);
        out
    }

    fn snapshot_into(&mut self, now: Instant, out: &mut Vec<(PeerId, IpAddr, u16)>) {
        if self.next_expire.is_some_and(|t| now >= t) {
            let mut next: Option<Instant> = None;
            self.entries.retain(|_, (_, _, at)| {
                let expire = *at + HEARD_FOR;
                if now < expire {
                    next = Some(next.map_or(expire, |cur| cur.min(expire)));
                    true
                } else {
                    false
                }
            });
            self.next_expire = next;
        }
        out.clear();
        out.extend(
            self.entries
                .iter()
                .map(|(id, (ip, port, _))| (*id, *ip, *port)),
        );
    }
}

type Heard = Arc<Mutex<HeardMap>>;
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
/// then costs one failed dial per peer this often, not one a second. Tests start an
/// engine with a shorter one (`TestTiming`).
pub(crate) const LAN_UPGRADE_EVERY: Duration = Duration::from_secs(15);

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
        let now = Instant::now();
        let e = t.entry(id).or_insert((0, now));
        e.0 = e.0.saturating_add(1);
        e.1 = now;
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
    if let Some(t) = last.get(&id).copied() {
        if now.duration_since(t) < cfg.lan_upgrade_every {
            return false;
        }
        last.remove(&id);
    }
    if last.len() >= 4096 {
        last.retain(|_, t| now.duration_since(*t) < cfg.lan_upgrade_every);
        if last.len() >= 4096 {
            return false;
        }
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
    waiting: Arc<AtomicUsize>,
    pub(crate) upgrades: Arc<Upgrades>,
    /// Our listener and sockets are ours, not the game's: the typed-IP forwarder never
    /// delivers a peer's traffic to them (see `own`).
    _own: Vec<crate::own::Held>,
}

impl Mesh {
    /// Dials a peer at a port on this PC (e.g. a relayed connection's local end), as for a beacon.
    pub fn dial_local(&self, port: u16, id: PeerId) {
        dial(
            DialTarget {
                ip: Ipv4Addr::LOCALHOST.into(),
                port,
                id,
                lan: false,
            },
            MeshHandles {
                cfg: &self.cfg,
                sink: &self.sink,
                dialing: &self.dialing,
                data: &self.data,
                upgrades: &self.upgrades,
            },
        );
    }

    /// Attaches a direct in-process internet tunnel without loopback sockets.
    pub fn attach_direct(
        &self,
        tunnel: crate::inet::DirectTunnel,
        expect: Option<PeerId>,
    ) -> io::Result<()> {
        let Some(guard) = try_acquire_handshake(&self.waiting) else {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "too many pending handshakes",
            ));
        };
        let (cfg, sink, data) = (self.cfg.clone(), self.sink.clone(), self.data.clone());
        thread::Builder::new()
            .name("peerparty-handshake".into())
            .spawn(move || {
                let _guard = guard;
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
            if !matches!(&last_conn, Some((p, _)) if *p == peer) {
                let Some(c) = self.sink.conn(peer) else {
                    continue;
                };
                last_conn = Some((peer, c));
            }
            let Some((_, conn)) = &last_conn else {
                continue;
            };
            if conn.addr != mesh_addr {
                continue;
            }
            handle_datagram_into(
                datagram::IncomingDgram {
                    kind,
                    peer,
                    body,
                    from: None,
                    elsewhere: false,
                },
                conn,
                &self.data,
                &self.sink,
                &mut out,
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
    let waiting = Arc::new(AtomicUsize::new(0));
    let upgrades = Arc::new(Upgrades::default());
    let heard: Heard = Arc::new(Mutex::new(HeardMap::default()));

    spawn_udp_thread(&data, &sink, &stop)?;
    spawn_accept_thread(listener, &cfg, &sink, &stop, &data, &waiting)?;
    start_guard.accept_started = true;
    let handles = MeshHandles {
        cfg: &cfg,
        sink: &sink,
        dialing: &dialing,
        data: &data,
        upgrades: &upgrades,
    };
    spawn_beacon_thread(udp.try_clone()?, port, &stop, &heard, handles)?;
    spawn_discovery_thread(udp, &stop, &heard, handles)?;

    start_guard.disarmed = true;
    Ok(Mesh {
        port,
        stop,
        cfg,
        sink,
        dialing,
        data,
        waiting,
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
    waiting: &Arc<AtomicUsize>,
) -> io::Result<()> {
    let (cfg, sink, stop, data, waiting) = (
        cfg.clone(),
        sink.clone(),
        stop.clone(),
        data.clone(),
        waiting.clone(),
    );
    thread::Builder::new()
        .name("peerparty-accept".into())
        .spawn(move || {
            let mut turned_away: u64 = 0;
            for stream in listener.incoming() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let Some(guard) = try_acquire_handshake(&waiting) else {
                    // Dropped, which closes it.
                    turned_away += 1;
                    if turned_away <= 3 || turned_away.is_power_of_two() {
                        sink.log(&format!(
                            "lan: {MAX_HANDSHAKES} connections haven't said hello yet: closed another ({turned_away} so far)"
                        ));
                    }
                    continue;
                };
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

#[derive(Clone, Copy)]
struct MeshHandles<'a> {
    cfg: &'a Arc<Config>,
    sink: &'a Arc<dyn Sink>,
    dialing: &'a Dialing,
    data: &'a Arc<UdpSocket>,
    upgrades: &'a Arc<Upgrades>,
}

#[derive(Clone, Copy)]
struct DialTarget {
    ip: IpAddr,
    port: u16,
    id: PeerId,
    lan: bool,
}

fn spawn_beacon_thread(
    udp: UdpSocket,
    port: u16,
    stop: &Arc<AtomicBool>,
    heard: &Heard,
    mesh: MeshHandles<'_>,
) -> io::Result<()> {
    let (cfg, stop) = (mesh.cfg.clone(), stop.clone());
    let beacon = Beacon {
        game: cfg.game.clone(),
        id: cfg.me,
        port,
    }
    .encode();
    let (sink, dialing, data, upgrades, heard) = (
        mesh.sink.clone(),
        mesh.dialing.clone(),
        mesh.data.clone(),
        mesh.upgrades.clone(),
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
            let mut now_heard: Vec<(PeerId, IpAddr, u16)> = Vec::new();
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
                                DialTarget {
                                    ip: Ipv4Addr::LOCALHOST.into(),
                                    port: tcp,
                                    id,
                                    lan: true,
                                },
                                MeshHandles {
                                    cfg: &cfg,
                                    sink: &sink,
                                    dialing: &dialing,
                                    data: &data,
                                    upgrades: &upgrades,
                                },
                            );
                        }
                    }
                    // A beacon sent to this PC's address (an extra target) reaches
                    // only one of the copies sharing the discovery port: each copy
                    // says on the board what it heard, and the others dial that too.
                    heard.lock().snapshot_into(Instant::now(), &mut now_heard);
                    now_heard.sort();
                    if now_heard != shared {
                        board.share_heard(&now_heard);
                        std::mem::swap(&mut shared, &mut now_heard);
                    }
                    for (id, ip, tcp) in board.heard_by(&others) {
                        if id != cfg.me
                            && !upgrades.backing_off(id)
                            && wanted(id, &cfg, &sink, &upgrades)
                        {
                            dial(
                                DialTarget {
                                    ip,
                                    port: tcp,
                                    id,
                                    lan: true,
                                },
                                MeshHandles {
                                    cfg: &cfg,
                                    sink: &sink,
                                    dialing: &dialing,
                                    data: &data,
                                    upgrades: &upgrades,
                                },
                            );
                        }
                    }
                }
                thread::sleep(BEACON_EVERY);
            }
            drop(board);
        })?;
    Ok(())
}

fn spawn_discovery_thread(
    udp: UdpSocket,
    stop: &Arc<AtomicBool>,
    heard: &Heard,
    mesh: MeshHandles<'_>,
) -> io::Result<()> {
    let (cfg, sink, stop, dialing, data, upgrades, heard) = (
        mesh.cfg.clone(),
        mesh.sink.clone(),
        stop.clone(),
        mesh.dialing.clone(),
        mesh.data.clone(),
        mesh.upgrades.clone(),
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
                let Some(pkt) = buf.get(..n) else {
                    continue;
                };
                let Some(b) = Beacon::decode(pkt) else {
                    if cfg.lan()
                        && let Some((version, game, id)) = Beacon::peek(pkt)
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
                    heard.lock().record(b.id, from.ip(), b.port, Instant::now());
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
                    DialTarget {
                        ip: from.ip(),
                        port: b.port,
                        id: b.id,
                        lan: true,
                    },
                    MeshHandles {
                        cfg: &cfg,
                        sink: &sink,
                        dialing: &dialing,
                        data: &data,
                        upgrades: &upgrades,
                    },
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

fn try_acquire_handshake(waiting: &Arc<AtomicUsize>) -> Option<WaitingGuard> {
    waiting
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_HANDSHAKES).then_some(n + 1)
        })
        .ok()
        .map(|_| WaitingGuard(waiting.clone()))
}

struct WaitingGuard(Arc<AtomicUsize>);

impl Drop for WaitingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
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
fn dial(target: DialTarget, mesh: MeshHandles<'_>) {
    let DialTarget { ip, port, id, lan } = target;
    let addr = SocketAddr::new(ip, port);
    {
        let mut d = mesh.dialing.lock();
        if d.len() >= 4096 || !d.insert((id, addr)) {
            return;
        }
    }
    let guard = DialingGuard {
        dialing: mesh.dialing.clone(),
        key: (id, addr),
    };
    let (cfg_c, sink_c, data_c, upgrades_c) = (
        mesh.cfg.clone(),
        mesh.sink.clone(),
        mesh.data.clone(),
        mesh.upgrades.clone(),
    );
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
        mesh.sink.log(&format!(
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

#[cfg(test)]
mod heard_tests {
    use super::*;

    fn peer(tag: u8) -> PeerId {
        PeerId([tag; 16])
    }

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 0, 2, last))
    }

    #[test]
    fn empty_map_stays_empty_without_expiry() {
        let mut h = HeardMap::default();
        assert_eq!(h.next_expire, None);
        assert!(h.snapshot(Instant::now()).is_empty());
        assert_eq!(h.next_expire, None);
    }

    #[test]
    fn unexpired_fast_path_and_exact_boundary_expiry() {
        let t0 = Instant::now();
        let mut h = HeardMap::default();
        h.record(peer(1), ip(10), 4001, t0);
        assert_eq!(h.next_expire, Some(t0 + HEARD_FOR));

        let just_before = t0 + HEARD_FOR - Duration::from_millis(1);
        assert_eq!(h.snapshot(just_before), vec![(peer(1), ip(10), 4001)]);
        assert_eq!(h.next_expire, Some(t0 + HEARD_FOR));

        let exact = t0 + HEARD_FOR;
        assert!(h.snapshot(exact).is_empty());
        assert_eq!(h.next_expire, None);
    }

    #[test]
    fn partial_expiry_advances_next_expire() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(2);
        let mut h = HeardMap::default();
        h.record(peer(1), ip(10), 4001, t0);
        h.record(peer(2), ip(20), 4002, t1);
        assert_eq!(h.next_expire, Some(t0 + HEARD_FOR));

        let mut got = h.snapshot(t0 + HEARD_FOR);
        got.sort();
        assert_eq!(got, vec![(peer(2), ip(20), 4002)]);
        assert_eq!(h.next_expire, Some(t1 + HEARD_FOR));

        assert!(h.snapshot(t1 + HEARD_FOR).is_empty());
        assert_eq!(h.next_expire, None);
    }

    #[test]
    fn refresh_before_expiry_survives_old_deadline() {
        let t0 = Instant::now();
        let t_refresh = t0 + Duration::from_secs(3);
        let mut h = HeardMap::default();
        h.record(peer(1), ip(10), 4001, t0);
        h.record(peer(1), ip(11), 4009, t_refresh);
        // Cached next_expire stays conservatively at the earlier deadline until swept.
        assert_eq!(h.next_expire, Some(t0 + HEARD_FOR));

        assert_eq!(h.snapshot(t0 + HEARD_FOR), vec![(peer(1), ip(11), 4009)]);
        assert_eq!(h.next_expire, Some(t_refresh + HEARD_FOR));

        assert!(h.snapshot(t_refresh + HEARD_FOR).is_empty());
        assert_eq!(h.next_expire, None);
    }

    #[test]
    fn try_acquire_handshake_caps_at_max_and_releases_on_drop() {
        let waiting = Arc::new(AtomicUsize::new(0));
        let mut guards = Vec::with_capacity(MAX_HANDSHAKES);
        for _ in 0..MAX_HANDSHAKES {
            guards.push(try_acquire_handshake(&waiting).expect("slot below cap"));
        }
        assert_eq!(waiting.load(Ordering::Acquire), MAX_HANDSHAKES);
        assert!(try_acquire_handshake(&waiting).is_none());

        drop(guards.pop());
        assert_eq!(waiting.load(Ordering::Acquire), MAX_HANDSHAKES - 1);
        let replacement = try_acquire_handshake(&waiting).expect("slot freed on drop");
        assert_eq!(waiting.load(Ordering::Acquire), MAX_HANDSHAKES);
        assert!(try_acquire_handshake(&waiting).is_none());

        drop(replacement);
        drop(guards);
        assert_eq!(waiting.load(Ordering::Acquire), 0);
    }
}
