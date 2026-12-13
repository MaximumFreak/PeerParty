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

use crate::sync::{Condvar, Mutex};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::id::PeerId;
use crate::sys::keepalive;
use crate::wire::{Beacon, MAX_FRAME, Msg, VERSION};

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
/// The first frame on a connection is a Hello (a game key, an id, a name): anything
/// bigger isn't one. Before the Hello nothing says who is there, so a connection doesn't
/// get to make us set aside a whole MAX_FRAME for it.
const HELLO_MAX: usize = 64 * 1024;
/// The biggest frame to or from a public stranger after the Hello. What games send runs
/// far below it (the largest message an SDK documents is about 1 MB); MAX_FRAME is for
/// friends, and in a 32-bit game a stranger's 16 MiB frames, decoded, held a good part
/// of its memory. Both sides of a public session are public to each other, so a sender
/// drops a frame this big instead of having its connection cut.
pub(crate) const PUBLIC_FRAME_MAX: usize = 2 << 20;
/// Room made for a frame's body before its bytes arrive: a length alone doesn't get a
/// peer a big allocation, sending the bytes does.
const FRAME_PREALLOC: usize = 64 * 1024;
/// Connections whose Hello we're still waiting for, at most: each has a thread until it
/// says hello or HANDSHAKE_TIMEOUT passes, and anything that can reach the port can open
/// them. More are closed at once (a real peer dials again within a second).
const MAX_HANDSHAKES: usize = 128;
/// Bytes queued for one peer that hasn't taken them yet. A peer that stops reading (a
/// hung game, a broken path) is cut at this point instead of growing our memory without
/// end: it reconnects and starts again. Four of the largest frames.
pub(crate) const SEND_QUEUE_MAX: usize = 4 * MAX_FRAME;
/// Maximum bytes coalesced into one write batch before flushing to the transport.
/// Matches `inet::bridge::WRITE_CHUNK` so a full batch hits a direct tunnel in one lock.
const WRITE_BATCH_MAX: usize = 64 * 1024;
/// TCP keepalive: probe a connection idle this long, then every KEEPALIVE_EVERY. Windows
/// sends 10 probes, so a peer whose PC vanished (power, Wi-Fi) is noticed in about 20 s
/// instead of never (a reader waiting on a dead TCP connection otherwise waits forever).
const KEEPALIVE_IDLE: Duration = Duration::from_secs(10);
const KEEPALIVE_EVERY: Duration = Duration::from_secs(1);
/// Biggest datagram we send: under a typical 1500-byte MTU with room for headers.
const MAX_DATAGRAM: usize = 1200;
const DGRAM_PING: u8 = 0;
const DGRAM_PONG: u8 = 1;
const DGRAM_MSG: u8 = 2;
/// Channel data with the sender's epoch and a sequence number; only sent to a peer that
/// echoed our epoch with `CAP_SEQ` (older copies ignore unknown kinds).
const DGRAM_SEQ: u8 = 3;
/// Capability bits in a ping or pong body.
const CAP_SEQ: u8 = 1;
/// Sequence numbers this far behind the newest are too old to deliver.
const SEQ_WINDOW: u32 = 64;
const PINGS: u32 = 10;
/// After those, how often UDP is tried again while it hasn't got through.
const PING_LATER: Duration = Duration::from_secs(15);
/// How long a connection that lost a tie-break (see `Conn::retire`) gets to deliver what
/// was already queued on it before it is cut.
const RETIRE_GRACE: Duration = Duration::from_secs(10);
/// Maximum datagrams processed per wake on the `peerparty-udp` thread (1 blocking
/// `recv_from` + up to `UDP_RECV_BATCH - 1` drained via `recv_batch_nonblocking`).
const UDP_RECV_BATCH: usize = 16;
/// Presence tag in `Conn::udp_v4` so `0.0.0.0:0` is distinguishable from `0` (none / IPv6).
const UDP_V4_PRESENT: u64 = 1u64 << 48;

fn pack_udp_v4(addr: Option<SocketAddr>) -> u64 {
    match addr {
        Some(SocketAddr::V4(v4)) => {
            UDP_V4_PRESENT | (u64::from(u32::from(*v4.ip())) << 16) | u64::from(v4.port())
        }
        _ => 0,
    }
}

fn unpack_udp_v4(raw: u64) -> Option<SocketAddr> {
    if raw == 0 {
        return None;
    }
    let ip = Ipv4Addr::from((raw >> 16) as u32);
    let port = raw as u16;
    Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
}
/// How often we try the LAN path to a peer we already reach through an internet tunnel
/// (its beacon or board entry says it's here too): a LAN that blocks the connection
/// then costs one failed dial per peer this often, not one a second.
/// How often a peer we already reach through a tunnel is dialed on the LAN. Tests start
/// an engine with a shorter one (`TestTiming`).
pub(crate) const LAN_UPGRADE_EVERY: Duration = Duration::from_secs(15);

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

enum TransportHandle {
    Tcp(TcpStream),
    Direct(Arc<crate::inet::DirectControl>),
}

impl TransportHandle {
    fn shutdown(&self) {
        match self {
            Self::Tcp(s) => {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
            Self::Direct(c) => c.shutdown(),
        }
    }
}

enum TransportReader {
    Tcp(TcpStream),
    Direct(crate::inet::PipeReader),
}

impl TransportReader {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_read_timeout(timeout),
            Self::Direct(r) => {
                r.set_read_timeout(timeout);
                Ok(())
            }
        }
    }
}

impl Read for TransportReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.read(buf),
            Self::Direct(r) => r.read(buf),
        }
    }
}

enum TransportWriter {
    Tcp(TcpStream),
    Direct(crate::inet::DirectWriter),
}

impl TransportWriter {
    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_write_timeout(timeout),
            Self::Direct(w) => {
                w.set_write_timeout(timeout);
                Ok(())
            }
        }
    }
}

impl Write for TransportWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write(buf),
            Self::Direct(w) => w.write(buf),
        }
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write_vectored(bufs),
            Self::Direct(w) => w.write_vectored(bufs),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.flush(),
            Self::Direct(w) => w.flush(),
        }
    }
}

enum Transport {
    Tcp(TcpStream),
    Direct(crate::inet::DirectTunnel),
}

pub(crate) enum WireFrame {
    Owned(Vec<u8>),
    Shared(Arc<Vec<u8>>),
}

impl std::ops::Deref for WireFrame {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v,
            Self::Shared(v) => v,
        }
    }
}

pub struct Conn {
    pub peer: PeerId,
    /// The side that dialed. Used to pick one connection when both dial at once.
    pub initiator: PeerId,
    pub addr: SocketAddr,
    /// The peer's identity key, which its id is the hash of (proved in the handshake).
    pub key: [u8; 32],
    /// The numbers the two sides made up for this connection's handshake: (ours,
    /// theirs). They name this one connection to the peer (see `lan::relay`).
    pub nonces: ([u8; 16], [u8; 16]),
    tx: Mutex<Option<Sender<WireFrame>>>,
    stream: TransportHandle,
    local: PeerId,
    data: Arc<UdpSocket>,
    /// Direct in-process datagram sender for internet tunnel connections (bypasses loopback UDP).
    dgram_tx: Option<Arc<dyn Fn(&[u8]) + Send + Sync>>,
    /// Where the peer's data socket is: from its Hello, then from its pings.
    udp: Mutex<Option<SocketAddr>>,
    /// Lock-free IPv4 fast-path cache for `udp` (`0` = none or IPv6 fallback).
    udp_v4: AtomicU64,
    /// Where its Hello said, for peers on this PC (see `elsewhere`).
    udp_said: Option<SocketAddr>,
    /// The peer answered a ping: datagrams reach it.
    udp_ok: AtomicBool,
    pings: AtomicU32,
    /// Lost a tie-break to another connection to the same peer (see `retire`).
    retired: AtomicBool,
    /// When the handshake finished.
    pub(crate) since: Instant,
    /// Random per connection: stamps our sequenced datagrams.
    epoch: u32,
    seq: AtomicU32,
    /// The peer's epoch and which of its sequenced datagrams came (see `PeerSeq`).
    seq_in: Mutex<PeerSeq>,
    /// The peer echoed our epoch with CAP_SEQ: it takes sequenced datagrams from us.
    peer_seq: AtomicBool,
    /// Datagrams dropped as duplicates, too old, or with the wrong epoch.
    pub(crate) dgram_drops: AtomicU64,
    /// Bytes queued and not yet written (see SEND_QUEUE_MAX).
    queued: Arc<AtomicUsize>,
    /// Cut because the peer stopped reading.
    overflowed: AtomicBool,
    /// Ending with a goodbye (`bye`): the writer shuts the connection once the queue
    /// has gone out.
    ending: Arc<AtomicBool>,
    /// A public stranger's connection: what we send it goes through the engine's policy
    /// first (addresses in lobby, member and presence attributes and invites become our
    /// stand-in, see `lan::policy`).
    scrub: std::sync::OnceLock<Scrub>,
    /// Cached public-tunnel flag set once in `Sink::connected` so inbound messages never
    /// lock `tunnels`.
    is_public: AtomicBool,
}

/// An outgoing message as a connection's policy has it: a changed copy, or `None` to send
/// it as it is.
pub(crate) type ScrubFn = fn(&Msg, Ipv4Addr) -> Option<Msg>;

/// A connection's outgoing policy (`Conn::scrub_as`) and the address it puts in.
#[derive(Clone, Copy)]
pub(crate) struct Scrub {
    pub with: Ipv4Addr,
    pub f: ScrubFn,
}

impl Conn {
    /// Marks whether this connection came through a public tunnel (set in `Sink::connected`).
    pub(crate) fn set_public(&self, public: bool) {
        self.is_public.store(public, Ordering::Release);
    }

    /// Whether this connection came through a public tunnel.
    pub(crate) fn is_public(&self) -> bool {
        self.is_public.load(Ordering::Acquire)
    }

    /// From now on, what is sent on this connection goes through `f` with `with` (the
    /// engine's public-session policy: addresses become our stand-in). It also caps the
    /// connection's frames (`frame_max`).
    pub(crate) fn scrub_as(&self, with: Ipv4Addr, f: ScrubFn) {
        let _ = self.scrub.set(Scrub { with, f });
    }

    /// The biggest frame this connection carries: PUBLIC_FRAME_MAX for a public
    /// stranger's (the ones `scrub_as` was set for), else MAX_FRAME.
    pub(crate) fn frame_max(&self) -> usize {
        if self.scrub.get().is_some() {
            PUBLIC_FRAME_MAX
        } else {
            MAX_FRAME
        }
    }

    /// Queues a message. Never blocks; a dead connection drops it. False only when it was
    /// dropped as too big for this connection (the peer would never get it, connected or
    /// not).
    pub fn send(&self, msg: &Msg) -> bool {
        self.send_after(None, msg)
    }

    /// `send`, as number `n` of our session with the peer (`Msg::Numbered`, see `link`).
    pub fn send_numbered(&self, n: u64, msg: &Msg) -> bool {
        self.send_after(Some(n), msg)
    }

    /// Queues a pre-encoded shared frame (such as a numbered `Msg::ChanData`) without
    /// re-encoding or copying. Returns false only when it exceeds `self.frame_max()`.
    pub(crate) fn send_raw(&self, frame: Arc<Vec<u8>>) -> bool {
        if frame.len() > self.frame_max() {
            return false;
        }
        self.enqueue_frame(WireFrame::Shared(frame));
        true
    }

    /// Bytes we sent this peer that aren't written yet.
    pub fn queued_bytes(&self) -> usize {
        self.queued.load(Ordering::Relaxed)
    }

    fn send_after(&self, number: Option<u64>, msg: &Msg) -> bool {
        let scrubbed = self.scrub.get().and_then(|s| (s.f)(msg, s.with));
        let msg = scrubbed.as_ref().unwrap_or(msg);
        let max = self.frame_max();
        let cap = msg.encode_hint().min(max.saturating_add(16));
        let head = match number {
            Some(n) => Msg::numbered_head(n, cap),
            None => Vec::with_capacity(cap),
        };
        let frame = msg.encode_onto(head);
        // The peer closes the connection on a frame over its limit (`read_frame_max`),
        // losing everything queued behind it; drop just this one instead.
        if frame.len() > max {
            return false;
        }
        self.enqueue_frame(WireFrame::Owned(frame));
        true
    }

    fn enqueue_frame(&self, frame: WireFrame) {
        let guard = self.tx.lock();
        let Some(tx) = guard.as_ref() else {
            return;
        };
        let len = frame.len();
        if self.queued.fetch_add(len, Ordering::Relaxed) + len > SEND_QUEUE_MAX {
            self.queued.fetch_sub(len, Ordering::Relaxed);
            drop(guard);
            if !self.overflowed.swap(true, Ordering::Relaxed) {
                self.close();
            }
            return;
        }
        if tx.send(frame).is_err() {
            self.queued.fetch_sub(len, Ordering::Relaxed);
        }
    }

    fn set_udp(&self, addr: Option<SocketAddr>) {
        let mut guard = self.udp.lock();
        *guard = addr;
        self.udp_v4.store(pack_udp_v4(addr), Ordering::Release);
    }

    fn udp_addr(&self) -> Option<SocketAddr> {
        if let Some(addr) = unpack_udp_v4(self.udp_v4.load(Ordering::Acquire)) {
            return Some(addr);
        }
        *self.udp.lock()
    }

    fn send_dgram(&self, bytes: &[u8]) -> bool {
        if let Some(tx) = &self.dgram_tx {
            tx(bytes);
            return true;
        }
        self.udp_addr()
            .is_some_and(|to| self.data.send_to(bytes, to).is_ok())
    }

    /// Zero-allocation UDP fast path for `Msg::ChanData`: encodes directly into a stack
    /// buffer when UDP is ready and the wire datagram fits within `MAX_DATAGRAM`, only
    /// materializing owned `String`/`Vec<u8>` fields on the TCP fallback path.
    pub fn send_unreliable_chan(&self, socket: &str, channel: u8, reliable: bool, data: &[u8]) {
        if self.udp_ok.load(Ordering::Relaxed) {
            let seq = self.peer_seq.load(Ordering::Relaxed);
            let mut buf = [0u8; MAX_DATAGRAM];
            if let Some(len) = encode_unreliable_chan(
                self.local,
                seq.then_some(self.epoch),
                socket,
                channel,
                reliable,
                data,
                &mut buf,
            ) {
                if let Some(tx) = &self.dgram_tx {
                    if seq {
                        set_seq(&mut buf[..len], self.seq.fetch_add(1, Ordering::Relaxed));
                    }
                    tx(&buf[..len]);
                    return;
                }
                if let Some(to) = self.udp_addr() {
                    if seq {
                        set_seq(&mut buf[..len], self.seq.fetch_add(1, Ordering::Relaxed));
                    }
                    if self.data.send_to(&buf[..len], to).is_ok() {
                        return;
                    }
                }
            }
        }
        self.send(&Msg::ChanData {
            socket: socket.into(),
            channel,
            reliable,
            data: data.to_vec(),
        });
    }

    /// Whether our datagrams to this peer carry sequence numbers.
    pub fn udp_sequenced(&self) -> bool {
        self.peer_seq.load(Ordering::Relaxed)
    }

    /// Whether unreliable data to this peer goes over UDP.
    pub fn udp_ready(&self) -> bool {
        self.udp_ok.load(Ordering::Relaxed)
    }

    fn ping(&self) {
        let body = caps_body(self.epoch, None);
        let _ = self.send_dgram(&datagram(DGRAM_PING, self.local, &body));
    }

    pub fn close(&self) {
        self.tx.lock().take();
        self.stream.shutdown();
    }

    /// Ends the connection for good, after what is queued and a `Msg::Bye`: the peer
    /// drops us at once instead of waiting for us to come back (see `link`).
    pub fn bye(&self) {
        self.send(&Msg::Bye);
        self.ending.store(true, Ordering::Relaxed);
        self.tx.lock().take();
    }

    /// Takes a connection that lost a tie-break out of service gently: nothing new is
    /// queued and what is already queued still goes out. The reader keeps delivering what
    /// the peer had sent on it until the peer closes it too. It isn't half-closed: the
    /// peer may not have the winning connection yet, and an end on this one would look
    /// to it like us leaving (its channels lost, then a fresh join). The peer retires it
    /// too once it has the winner; RETIRE_GRACE later it is cut regardless.
    pub fn retire(self: &Arc<Self>) {
        if self.retired.swap(true, Ordering::Relaxed) {
            return;
        }
        self.tx.lock().take();
        Reaper::cut_later(self.clone(), Instant::now() + RETIRE_GRACE);
    }

    pub fn retired(&self) -> bool {
        self.retired.load(Ordering::Relaxed)
    }
}

/// Retired connections waiting out RETIRE_GRACE before they are cut: one thread for all
/// of them, asleep until the next one is due or a new one comes (no thread per retire).
struct Reaper {
    due: Mutex<Vec<(Instant, Arc<Conn>)>>,
    wake: Condvar,
}

impl Reaper {
    fn cut_later(conn: Arc<Conn>, at: Instant) {
        static REAPER: OnceLock<Option<&'static Reaper>> = OnceLock::new();
        let reaper = *REAPER.get_or_init(|| {
            let r: &'static Reaper = Box::leak(Box::new(Reaper {
                due: Mutex::new(Vec::new()),
                wake: Condvar::new(),
            }));
            thread::Builder::new()
                .name("peerparty-retire".into())
                .spawn(move || r.run())
                .ok()
                .map(|_| r)
        });
        match reaper {
            Some(r) => {
                r.due.lock().push((at, conn));
                r.wake.notify_one();
            }
            // No thread to wait with: cut now rather than never.
            None => {
                conn.stream.shutdown();
            }
        }
    }

    fn run(&self) {
        let mut due = self.due.lock();
        loop {
            let now = Instant::now();
            let (cut, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut *due)
                .into_iter()
                .partition(|(at, _)| *at <= now);
            *due = keep;
            if !cut.is_empty() {
                drop(due);
                for (_, conn) in cut {
                    conn.stream.shutdown();
                }
                due = self.due.lock();
                continue;
            }
            due = match due.iter().map(|(at, _)| *at).min() {
                Some(next) => {
                    self.wake
                        .wait_timeout(due, next.saturating_duration_since(now))
                        .0
                }
                None => self.wake.wait(due),
            };
        }
    }
}

/// Which recent sequence numbers arrived: drops duplicates and datagrams more than
/// SEQ_WINDOW behind the newest, delivers reordered ones inside the window.
#[derive(Default)]
pub(crate) struct SeqWindow {
    started: bool,
    newest: u32,
    /// Bit i: newest - i arrived.
    seen: u64,
}

impl SeqWindow {
    /// Whether `seq` is new; records it.
    pub(crate) fn accept(&mut self, seq: u32) -> bool {
        if !self.started {
            self.started = true;
            self.newest = seq;
            self.seen = 1;
            return true;
        }
        let ahead = seq.wrapping_sub(self.newest) as i32;
        if ahead > 0 {
            let ahead = ahead as u32;
            self.seen = if ahead >= SEQ_WINDOW {
                0
            } else {
                self.seen << ahead
            };
            self.seen |= 1;
            self.newest = seq;
            return true;
        }
        let behind = ahead.unsigned_abs();
        if behind >= SEQ_WINDOW {
            return false;
        }
        let bit = 1u64 << behind;
        if self.seen & bit != 0 {
            return false;
        }
        self.seen |= bit;
        true
    }
}

/// What came of the peer's sequenced datagrams on one connection: its epoch (from its
/// pings and pongs) and the window of sequence numbers seen in that epoch.
#[derive(Default)]
pub(crate) struct PeerSeq {
    epoch: Option<u32>,
    window: SeqWindow,
}

impl PeerSeq {
    /// The peer's epoch, from a ping or pong. A different one is a new sequence (the
    /// peer's side of the connection changed, say after a tie-break), so the window
    /// starts over: kept, the old sequence's newest number would make the new one's
    /// first datagrams look stale and drop them.
    pub(crate) fn set_epoch(&mut self, epoch: u32) {
        if self.epoch != Some(epoch) {
            self.epoch = Some(epoch);
            self.window = SeqWindow::default();
        }
    }

    /// Whether a sequenced datagram is from the peer's current epoch and new; records it.
    pub(crate) fn accept(&mut self, epoch: u32, seq: u32) -> bool {
        self.epoch == Some(epoch) && self.window.accept(seq)
    }

    pub(crate) fn epoch(&self) -> Option<u32> {
        self.epoch
    }
}

/// Whether a datagram claiming to be a peer's comes from somewhere other than that
/// peer. Across a network that's another address than its TCP connection's. On this PC
/// every peer has the same address (a second copy of the game, and every internet
/// player, whose tunnel ends here), so there it's another port than the one the peer's
/// Hello named: or one internet player could speak as another, or as the copy beside us.
fn elsewhere(from: SocketAddr, tcp: SocketAddr, said: Option<SocketAddr>) -> bool {
    from.ip() != tcp.ip() || (from.ip().is_loopback() && said != Some(from))
}

/// Whether a datagram from an address other than the peer's TCP connection's may count
/// (a PC with several addresses answers from whichever its routes pick): only when it
/// carries an epoch that went to, or came from, the peer over UDP. A pong must echo our
/// epoch (it saw our ping); a ping or sequenced datagram must carry the peer's epoch we
/// already know. Someone off the path knows neither; unsequenced datagrams (older
/// copies) carry no epoch and stay dropped.
fn foreign_ok(kind: u8, body: &[u8], ours: u32, theirs: Option<u32>) -> bool {
    match kind {
        DGRAM_PONG => parse_caps(body).is_some_and(|(_, _, echo)| echo == Some(ours)),
        DGRAM_PING => {
            theirs.is_some() && parse_caps(body).is_some_and(|(_, e, _)| Some(e) == theirs)
        }
        DGRAM_SEQ => theirs.is_some() && parse_seq(body).is_some_and(|(e, _, _)| Some(e) == theirs),
        _ => false,
    }
}

const SEQ_HEADER: usize = 4 + 4;

/// A sequenced datagram's body, built the plain way (`unreliable_datagram` builds the
/// whole datagram in one buffer); tests check one against the other.
#[cfg(test)]
fn seq_body(epoch: u32, seq: u32, msg: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(SEQ_HEADER + msg.len());
    b.extend_from_slice(&epoch.to_le_bytes());
    b.extend_from_slice(&seq.to_le_bytes());
    b.extend_from_slice(msg);
    b
}

/// (epoch, seq, message) of a sequenced datagram's body.
fn parse_seq(body: &[u8]) -> Option<(u32, u32, &[u8])> {
    if body.len() < SEQ_HEADER {
        return None;
    }
    let epoch = u32::from_le_bytes(body[..4].try_into().ok()?);
    let seq = u32::from_le_bytes(body[4..8].try_into().ok()?);
    Some((epoch, seq, &body[SEQ_HEADER..]))
}

/// A ping body (`echo` None) or a pong body (`echo` = the epoch of the ping it answers):
/// our capabilities and epoch.
fn caps_body(epoch: u32, echo: Option<u32>) -> Vec<u8> {
    let mut b = vec![CAP_SEQ];
    b.extend_from_slice(&epoch.to_le_bytes());
    if let Some(e) = echo {
        b.extend_from_slice(&e.to_le_bytes());
    }
    b
}

/// (capabilities, epoch, echoed epoch) from a ping or pong body; None for an older
/// copy's empty body.
fn parse_caps(body: &[u8]) -> Option<(u8, u32, Option<u32>)> {
    if body.len() < 5 {
        return None;
    }
    let epoch = u32::from_le_bytes(body[1..5].try_into().ok()?);
    let echo = body
        .get(5..9)
        .and_then(|e| e.try_into().ok())
        .map(u32::from_le_bytes);
    Some((body[0], epoch, echo))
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
    fn lan(&self) -> bool {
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

const DGRAM_HEADER: usize = 2 + 2 + 1 + 16;

/// A datagram's header, in a buffer with room for `body` bytes after it.
fn datagram_head(kind: u8, from: PeerId, body: usize) -> Vec<u8> {
    let mut d = Vec::with_capacity(DGRAM_HEADER + body);
    d.extend_from_slice(b"PP");
    d.extend_from_slice(&VERSION.to_le_bytes());
    d.push(kind);
    d.extend_from_slice(&from.0);
    d
}

fn datagram(kind: u8, from: PeerId, body: &[u8]) -> Vec<u8> {
    let mut d = datagram_head(kind, from, body.len());
    d.extend_from_slice(body);
    d
}

/// A channel message as one datagram, built in one buffer: sequenced (with our `epoch`
/// and a sequence number of 0 for `set_seq` to fill in once it is sent) or plain.
#[cfg(any(test, feature = "test-util"))]
pub(crate) fn unreliable_datagram(from: PeerId, epoch: Option<u32>, msg: &Msg) -> Vec<u8> {
    let kind = if epoch.is_some() {
        DGRAM_SEQ
    } else {
        DGRAM_MSG
    };
    let mut d = datagram_head(kind, from, SEQ_HEADER + 256);
    if let Some(epoch) = epoch {
        d.extend_from_slice(&epoch.to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
    }
    msg.encode_onto(d)
}

/// Encodes a `Msg::ChanData` datagram directly into `out`, returning the written length
/// when it fits (byte-for-byte identical to `unreliable_datagram` for `Msg::ChanData`).
fn encode_unreliable_chan(
    from: PeerId,
    epoch: Option<u32>,
    socket: &str,
    channel: u8,
    reliable: bool,
    data: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let seq_len = if epoch.is_some() { SEQ_HEADER } else { 0 };
    // Wire layout of Msg::ChanData: tag(1) + socket_len(4) + socket + channel(1) + reliable(1) + data_len(4) + data.
    let total = DGRAM_HEADER
        .checked_add(seq_len)?
        .checked_add(11)?
        .checked_add(socket.len())?
        .checked_add(data.len())?;
    if total > out.len() {
        return None;
    }
    let socket_len = u32::try_from(socket.len()).ok()?;
    let data_len = u32::try_from(data.len()).ok()?;
    let kind = if epoch.is_some() {
        DGRAM_SEQ
    } else {
        DGRAM_MSG
    };
    let mut pos = 0;
    let mut put = |bytes: &[u8]| {
        out[pos..pos + bytes.len()].copy_from_slice(bytes);
        pos += bytes.len();
    };
    put(b"PP");
    put(&VERSION.to_le_bytes());
    put(&[kind]);
    put(&from.0);
    if let Some(epoch) = epoch {
        put(&epoch.to_le_bytes());
        put(&0u32.to_le_bytes());
    }
    put(&[13u8]);
    put(&socket_len.to_le_bytes());
    put(socket.as_bytes());
    put(&[channel, reliable as u8]);
    put(&data_len.to_le_bytes());
    put(data);
    debug_assert_eq!(pos, total);
    Some(pos)
}

/// Writes a sequenced datagram's sequence number.
fn set_seq(d: &mut [u8], seq: u32) {
    if let Some(s) = d.get_mut(DGRAM_HEADER + 4..DGRAM_HEADER + SEQ_HEADER) {
        s.copy_from_slice(&seq.to_le_bytes());
    }
}

/// Whether `d` is one of our datagrams and says `peer` sent it.
pub(crate) fn datagram_is_from(d: &[u8], peer: PeerId) -> bool {
    parse_datagram(d).is_some_and(|(_, id, _)| id == peer)
}

/// (kind, sender, body) of one of our datagrams.
fn parse_datagram(d: &[u8]) -> Option<(u8, PeerId, &[u8])> {
    if d.len() < DGRAM_HEADER || &d[..2] != b"PP" || d[2..4] != VERSION.to_le_bytes() {
        return None;
    }
    let id = PeerId(d[5..21].try_into().ok()?);
    Some((d[4], id, &d[DGRAM_HEADER..]))
}

#[allow(clippy::too_many_arguments)]
fn handle_datagram(
    kind: u8,
    peer: PeerId,
    body: &[u8],
    from: Option<SocketAddr>,
    elsewhere: bool,
    conn: &Arc<Conn>,
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
) {
    match kind {
        DGRAM_PING => {
            // A ping from another of the peer's addresses gets its pong
            // there, but our traffic keeps going where it went.
            if let Some(from) = from
                && !elsewhere
            {
                conn.set_udp(Some(from));
            }
            let echo = parse_caps(body).map(|(_, epoch, _)| {
                conn.seq_in.lock().set_epoch(epoch);
                epoch
            });
            // An older copy pings with an empty body and gets an empty pong
            // back, as it always did.
            let pong = match echo {
                Some(e) => caps_body(conn.epoch, Some(e)),
                None => Vec::new(),
            };
            let pkt = datagram(DGRAM_PONG, conn.local, &pong);
            if let Some(from) = from {
                let _ = data.send_to(&pkt, from);
            } else {
                let _ = conn.send_dgram(&pkt);
            }
        }
        DGRAM_PONG => {
            let caps = parse_caps(body);
            if caps.is_some_and(|(_, _, echo)| echo != Some(conn.epoch)) {
                // An answer to another connection's ping (one the
                // tie-break or a move just replaced): it says nothing
                // about this one, and taking it would leave this one
                // unsequenced for good, as the pings stop once UDP works.
                return;
            }
            if !conn.udp_ok.swap(true, Ordering::Relaxed) {
                match from {
                    Some(from) => sink.log(&format!(
                        "lan udp to {peer} works ({})",
                        crate::redact::lan(from)
                    )),
                    None => sink.log(&format!("lan udp to {peer} works (tunnel)")),
                }
            }
            if let Some((caps, epoch, echo)) = caps {
                conn.seq_in.lock().set_epoch(epoch);
                if caps & CAP_SEQ != 0
                    && echo == Some(conn.epoch)
                    && !conn.peer_seq.swap(true, Ordering::Relaxed)
                {
                    sink.log(&format!("lan udp to {peer} is sequenced"));
                }
            }
        }
        DGRAM_MSG => {
            if let Some((socket, channel, reliable, data)) = crate::wire::decode_chan_data_ref(body)
            {
                sink.chan_data(conn, socket, channel, reliable, data);
            }
        }
        DGRAM_SEQ => {
            let Some((epoch, seq, body)) = parse_seq(body) else {
                return;
            };
            let fresh = conn.seq_in.lock().accept(epoch, seq);
            if !fresh {
                let n = conn.dgram_drops.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= 3 || n.is_power_of_two() {
                    sink.log(&format!(
                        "lan dropped a stale, duplicate or foreign datagram from {peer} (seq {seq}; {n} so far)"
                    ));
                }
                return;
            }
            if let Some((socket, channel, reliable, data)) = crate::wire::decode_chan_data_ref(body)
            {
                sink.chan_data(conn, socket, channel, reliable, data);
            }
        }
        _ => {}
    }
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
        let Some((kind, peer, body)) = parse_datagram(d) else {
            return;
        };
        let Some(conn) = self.sink.conn(peer) else {
            return;
        };
        if conn.addr != mesh_addr {
            return;
        }
        handle_datagram(kind, peer, body, None, false, &conn, &self.data, &self.sink);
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

struct UdpRecvBuf {
    first: Vec<u8>,
    extra: Vec<Vec<u8>>,
    batch: Vec<(usize, usize, SocketAddr)>,
}

impl UdpRecvBuf {
    fn new() -> Self {
        Self {
            first: vec![0u8; 65536],
            extra: (1..UDP_RECV_BATCH).map(|_| vec![0u8; 65536]).collect(),
            batch: Vec::with_capacity(UDP_RECV_BATCH - 1),
        }
    }
}

fn process_udp_datagram(
    bytes: &[u8],
    from: SocketAddr,
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
    foreign: &mut u64,
) {
    let Some((kind, peer, body)) = parse_datagram(bytes) else {
        return;
    };
    let Some(conn) = sink.conn(peer) else { return };
    // Direct in-process tunnels deliver authenticated datagrams via
    // `deliver_dgram`, never over the OS UDP socket (their synthetic
    // `127.128.0.0/9` address is unbound).
    if conn.dgram_tx.is_some() {
        return;
    }
    // Only from where the peer's TCP connection comes from, or vouched
    // for by an epoch (see foreign_ok): a datagram claiming its id from
    // elsewhere could otherwise redirect our traffic (a ping) or inject
    // channel data.
    let elsewhere = elsewhere(from, conn.addr, conn.udp_said);
    if elsewhere && !foreign_ok(kind, body, conn.epoch, conn.seq_in.lock().epoch()) {
        *foreign += 1;
        if *foreign <= 3 || foreign.is_power_of_two() {
            sink.log(&format!(
                "lan ignored a datagram for {peer} from {} (connected from {}; {foreign} so far)",
                crate::redact::lan(from),
                crate::redact::lan(conn.addr)
            ));
        }
        return;
    }
    handle_datagram(kind, peer, body, Some(from), elsewhere, &conn, data, sink);
}

/// Receives one blocking datagram from `data`, processes it, and drains any immediately
/// queued burst via `recv_batch_nonblocking`. Returns the number of datagrams read from
/// the socket (`0` on timeout/error).
fn pump_udp_once(
    data: &UdpSocket,
    sink: &Arc<dyn Sink>,
    stop: &AtomicBool,
    bufs: &mut UdpRecvBuf,
    foreign: &mut u64,
) -> usize {
    let Ok((n, from)) = data.recv_from(&mut bufs.first) else {
        return 0;
    };
    process_udp_datagram(&bufs.first[..n], from, data, sink, foreign);
    if stop.load(Ordering::Relaxed) {
        return 1;
    }
    bufs.batch.clear();
    crate::sys::recv_batch_nonblocking(data, &mut bufs.extra, 0, &mut bufs.batch);
    let mut read = 1;
    for (idx, len, from) in bufs.batch.iter().copied() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        process_udp_datagram(&bufs.extra[idx][..len], from, data, sink, foreign);
        read += 1;
    }
    read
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
    let cfg = Arc::new(cfg);
    let dialing = Arc::new(Mutex::new(HashSet::new()));
    let upgrades = Arc::new(Upgrades::default());
    let heard: Heard = Arc::new(Mutex::new(HashMap::new()));

    {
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
    }

    {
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
                            if let Err(err) = handshake(Transport::Tcp(stream), &cfg_c, &sink_c, &data_c, None, false) {
                                sink_c.log(&format!("lan accept failed: {err}"));
                            }
                        })
                    {
                        sink.log(&format!("lan accept spawn failed: {e}"));
                    }
                }
            })?;
    }

    {
        let udp = udp.try_clone()?;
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
                    } else if board.is_none()
                        && board_tried.is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
                    {
                        board_tried = Some(Instant::now());
                        board = Board::open(&cfg, port);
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
                            if id != cfg.me && wanted(id, &cfg, &sink, &upgrades) {
                                dial(ip, tcp, id, true, &cfg, &sink, &dialing, &data, &upgrades);
                            }
                        }
                    }
                    thread::sleep(BEACON_EVERY);
                }
                drop(board);
            })?;
    }

    let data_for_dials = data.clone();
    {
        let data = data_for_dials;
        let (cfg, sink, stop, dialing, upgrades) = (
            cfg.clone(),
            sink.clone(),
            stop.clone(),
            dialing.clone(),
            upgrades.clone(),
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
                    if cfg.lan() && b.id != cfg.me && b.game == cfg.game && !from.ip().is_loopback()
                    {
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
    }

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
#[allow(clippy::too_many_arguments)]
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
                    crate::redact::lan(addr)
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
                    crate::redact::lan(addr)
                ));
            }
        })
    {
        sink.log(&format!(
            "lan dial {} spawn failed: {e}",
            crate::redact::lan(addr)
        ));
    }
}

/// The same-PC peer board (see the module docs).
struct Board {
    dir: PathBuf,
    path: PathBuf,
    file: Option<std::fs::File>,
}

impl Board {
    fn dir() -> PathBuf {
        crate::sys::data_dir_or_temp().join("peers")
    }

    fn open(cfg: &Config, tcp: u16) -> Option<Board> {
        let dir = Self::dir();
        std::fs::create_dir_all(&dir).ok()?;
        // Per game too: one player can be in two games at once.
        let path = dir.join(format!(
            "{}.{}.peer",
            cfg.me.hex(),
            crate::id::game_tag(&cfg.game)
        ));
        // Others may read it; nobody may delete it while we run.
        let mut file = crate::sys::open_board(&path).ok()?;
        writeln!(
            file,
            "{}
{}
{}",
            cfg.game, cfg.discovery_port, tcp
        )
        .ok()?;
        file.flush().ok()?;
        Some(Board {
            dir,
            path,
            file: Some(file),
        })
    }

    fn heard_path(&self, id: PeerId) -> PathBuf {
        let tag = self
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.split_once('.'))
            .map(|(_, t)| t.to_string())
            .unwrap_or_default();
        self.dir.join(format!("{}.{tag}.heard", id.hex()))
    }

    /// Writes this copy's list of peers heard from other PCs (`<id>.heard`: one
    /// "id ip port" line each), for the other copies on this PC.
    fn share_heard(&mut self, heard: &[(PeerId, IpAddr, u16)]) {
        let text: String = heard
            .iter()
            .map(|(id, ip, port)| format!("{} {ip} {port}\n", id.hex()))
            .collect();
        let path = self.heard_path(self.me());
        if heard.is_empty() {
            let _ = std::fs::remove_file(&path);
        } else {
            let _ = std::fs::write(&path, text);
        }
    }

    /// Our own id (the board file's name).
    fn me(&self) -> PeerId {
        self.path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| PeerId::from_hex(s.split('.').next()?))
            .unwrap_or(PeerId([0; 16]))
    }

    /// What the copies `others` (live ones, from `others`) heard from other PCs.
    fn heard_by(&self, others: &[(PeerId, u16)]) -> Vec<(PeerId, IpAddr, u16)> {
        let mut out = Vec::new();
        for (other, _) in others {
            let Ok(text) = std::fs::read_to_string(self.heard_path(*other)) else {
                continue;
            };
            for line in text.lines().take(256) {
                let mut f = line.split(' ');
                let (Some(id), Some(ip), Some(port)) = (f.next(), f.next(), f.next()) else {
                    continue;
                };
                if let (Some(id), Ok(ip), Ok(port)) = (
                    PeerId::from_hex(id),
                    ip.parse::<IpAddr>(),
                    port.parse::<u16>(),
                ) && port != 0
                    && !ip.is_loopback()
                    && !ip.is_unspecified()
                {
                    out.push((id, ip, port));
                }
            }
        }
        out
    }

    /// (id, TCP port) of every other live copy of our game on this PC.
    fn others(&self, cfg: &Config) -> Vec<(PeerId, u16)> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for e in entries.flatten() {
            let path = e.path();
            if path == self.path || path.extension().is_none_or(|x| x != "peer") {
                continue;
            }
            // `<id>.<game tag>.peer`.
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| PeerId::from_hex(s.split('.').next()?))
            else {
                continue;
            };
            // Deletable means its copy is gone.
            if crate::sys::remove_if_unheld(&path) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let mut lines = text.lines();
            let (game, disc, tcp) = (lines.next(), lines.next(), lines.next());
            if game != Some(cfg.game.as_str())
                || disc.and_then(|d| d.parse::<u16>().ok()) != Some(cfg.discovery_port)
            {
                continue;
            }
            if let Some(tcp) = tcp.and_then(|t| t.parse::<u16>().ok()).filter(|&p| p != 0) {
                out.push((id, tcp));
            }
        }
        out
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        self.file.take();
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.heard_path(self.me()));
    }
}

/// The broadcast address of each IPv4 network this PC is on (not loopback, not a
/// single-address one), from its address and mask.
pub(crate) fn subnet_broadcasts() -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = crate::sys::ipv4_networks()
        .into_iter()
        .filter_map(|(a, m)| directed_broadcast(a, m))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// A network's broadcast address from one of its addresses and its mask (as the bytes
/// are on the wire); None for loopback, an unset address or a one-address network.
fn directed_broadcast(addr: [u8; 4], mask: [u8; 4]) -> Option<Ipv4Addr> {
    let (a, m) = (Ipv4Addr::from(addr), u32::from_be_bytes(mask));
    if a.is_loopback() || a.is_unspecified() || m == u32::MAX || m == 0 {
        return None;
    }
    Some(Ipv4Addr::from(u32::from(a) | !m))
}

/// Hello both ways, then hand the connection to the engine and start its threads.
/// `expect` is the id the beacon promised when we are the dialer.
fn handshake(
    transport: Transport,
    cfg: &Config,
    sink: &Arc<dyn Sink>,
    data: &Arc<UdpSocket>,
    expect: Option<PeerId>,
    lan: bool,
) -> io::Result<()> {
    // A LAN dial (see `dial`) gives up once LAN discovery is off: before saying who we
    // are, and again before the connection becomes the peer's.
    let lan_off = || lan && !cfg.lan();
    let (addr, stream_handle, mut reader, mut writer, dgram_tx) = match transport {
        Transport::Tcp(stream) => {
            let addr = stream.peer_addr()?;
            stream.set_nodelay(true)?;
            if let Err(e) = keepalive(&stream, KEEPALIVE_IDLE, KEEPALIVE_EVERY) {
                sink.log(&format!("lan: no TCP keepalive on a connection: {e}"));
            }
            let writer = stream.try_clone()?;
            let reader = stream.try_clone()?;
            (
                addr,
                TransportHandle::Tcp(stream),
                TransportReader::Tcp(reader),
                TransportWriter::Tcp(writer),
                None,
            )
        }
        Transport::Direct(tunnel) => (
            tunnel.addr,
            TransportHandle::Direct(tunnel.control),
            TransportReader::Direct(tunnel.rx),
            TransportWriter::Direct(tunnel.tx),
            Some(tunnel.dgram_tx),
        ),
    };
    reader.set_read_timeout(Some(cfg.handshake_timeout))?;
    writer.set_write_timeout(Some(cfg.handshake_timeout))?;
    let nonce: [u8; 16] = crate::crypto::random_array();
    let hello = Msg::Hello {
        version: VERSION,
        game: cfg.game.clone(),
        id: cfg.me,
        name: cfg.name.clone(),
        udp: data.local_addr().map_or(0, |a| a.port()),
        key: cfg.key.public(),
        nonce,
    };
    // Whoever dialed says who it is first. The one dialed answers only a caller that
    // turns out to be a copy of this game: its Hello carries this player's name and id,
    // which aren't for whatever connects to the port and waits.
    if expect.is_some() {
        if lan_off() {
            return Err(io::Error::other("LAN discovery was turned off"));
        }
        write_frame(&mut writer, &hello.encode())?;
    }
    let frame = read_frame_max(&mut reader, HELLO_MAX)?;
    let Some(Msg::Hello {
        version,
        game,
        id,
        name,
        udp,
        key: their_key,
        nonce: their_nonce,
    }) = Msg::decode(&frame)
    else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "no hello"));
    };
    if version != VERSION && game == cfg.game && id != cfg.me {
        // A copy of this game on another PeerParty (the same PC's board, or a tunnel):
        // it dialed us, and our Hello would be of no use to it.
        sink.other_version(id, version);
    }
    if version != VERSION || game != cfg.game || id == cfg.me || expect.is_some_and(|e| e != id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "wrong peer or game",
        ));
    }
    if expect.is_none() {
        write_frame(&mut writer, &hello.encode())?;
    }
    // An id is only a number anyone can say; what makes this connection that player's
    // is the key the id is the hash of, shown by signing what the two of us just made
    // up. Both sides send theirs, then read the other's. Without it, whoever could
    // reach this port could come in as any player it knew the id of: as a friend, and
    // from the LAN in place of the friend's own connection from the internet.
    let proof = cfg
        .key
        .sign_hello(&cfg.game, (cfg.me, &nonce), (id, &their_nonce));
    write_frame(&mut writer, &Msg::Proof { sig: proof }.encode())?;
    let proved = match Msg::decode(&read_frame_max(&mut reader, HELLO_MAX)?) {
        Some(Msg::Proof { sig }) => crate::identity_key::hello_proves(
            &their_key,
            &sig,
            &cfg.game,
            (id, &their_nonce),
            (cfg.me, &nonce),
        ),
        _ => false,
    };
    if !proved {
        sink.log(&format!(
            "lan: a connection from {} said it was {id} and couldn't prove it: dropped",
            crate::redact::lan(addr)
        ));
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the peer didn't prove its id",
        ));
    }
    // Clear timeouts after handshake.
    reader.set_read_timeout(None)?;
    writer.set_write_timeout(None)?;

    let (tx, rx) = mpsc::channel::<WireFrame>();
    let epoch = u32::from_le_bytes(PeerId::random().0[..4].try_into().unwrap_or_default());
    let os_udp = (dgram_tx.is_none() && udp != 0).then(|| SocketAddr::new(addr.ip(), udp));
    let conn = Arc::new(Conn {
        peer: id,
        initiator: if expect.is_some() { cfg.me } else { id },
        addr,
        key: their_key,
        nonces: (nonce, their_nonce),
        tx: Mutex::new(Some(tx)),
        stream: stream_handle,
        local: cfg.me,
        data: data.clone(),
        dgram_tx,
        udp: Mutex::new(os_udp),
        udp_v4: AtomicU64::new(pack_udp_v4(os_udp)),
        udp_said: os_udp,
        udp_ok: AtomicBool::new(false),
        pings: AtomicU32::new(0),
        retired: AtomicBool::new(false),
        since: Instant::now(),
        epoch,
        seq: AtomicU32::new(0),
        seq_in: Mutex::new(PeerSeq::default()),
        peer_seq: AtomicBool::new(false),
        dgram_drops: AtomicU64::new(0),
        queued: Arc::new(AtomicUsize::new(0)),
        overflowed: AtomicBool::new(false),
        ending: Arc::new(AtomicBool::new(false)),
        scrub: std::sync::OnceLock::new(),
        is_public: AtomicBool::new(false),
    });
    if lan_off() {
        return Err(io::Error::other(
            "LAN discovery was turned off while connecting",
        ));
    }
    let queued = conn.queued.clone();
    let ending = conn.ending.clone();
    // A duplicate that lost the tie-break still runs its threads, retired: the peer may
    // have queued data on it before it learned which connection wins, and cutting it
    // would lose that.
    let keep = sink.connected(&conn, name);
    if !keep {
        conn.retire();
    }

    // Find out whether datagrams get through: a few times over the first seconds, then
    // now and then for as long as the connection lasts (a firewall prompt answered late,
    // a network that wasn't ready), until one gets through.
    if keep && udp != 0 {
        let conn_ping = conn.clone();
        if let Err(e) = thread::Builder::new()
            .name("peerparty-ping".into())
            .spawn(move || {
                let mut slept = Duration::ZERO;
                while !conn_ping.udp_ok.load(Ordering::Relaxed) && conn_ping.tx.lock().is_some() {
                    let early = conn_ping.pings.load(Ordering::Relaxed) < PINGS;
                    if early || slept >= PING_LATER {
                        conn_ping.pings.fetch_add(1, Ordering::Relaxed);
                        conn_ping.ping();
                        slept = Duration::ZERO;
                    }
                    thread::sleep(Duration::from_millis(500));
                    slept += Duration::from_millis(500);
                }
            })
        {
            sink.log(&format!(
                "lan: couldn't start udp ping thread for {}: {e}",
                conn.peer
            ));
        }
    }

    let conn_send = conn.clone();
    if let Err(e) = thread::Builder::new()
        .name("peerparty-send".into())
        .spawn(move || {
            let clean = run_writer(&mut writer, rx, &queued);
            // The queue closed: a retired connection has sent everything queued and only
            // stops writing (no end sent: see `Conn::retire`), so its reader still gets
            // what the peer sends; a closed one is already shut both ways; one that said
            // goodbye is shut now that the goodbye went out.
            if !clean || ending.load(Ordering::Relaxed) {
                conn_send.stream.shutdown();
            }
        })
    {
        conn.close();
        sink.disconnected(&conn);
        return Err(e);
    }
    let sink_recv = sink.clone();
    let conn_recv = conn.clone();
    if let Err(e) = thread::Builder::new()
        .name("peerparty-recv".into())
        .spawn(move || {
            let mut malformed: u64 = 0;
            // Set before this thread starts (`Sink::connected`), and fixed for the
            // connection: a better path is a new connection.
            let max = conn_recv.frame_max();
            let mut reader = io::BufReader::with_capacity(64 * 1024, reader);
            let mut frame = Vec::new();
            while read_frame_into(&mut reader, max, &mut frame).is_ok() {
                match Msg::decode(&frame) {
                    Some(msg) => sink_recv.message(&conn_recv, msg, true),
                    None => {
                        // Throttled: a peer on another wire format would flood the log.
                        malformed += 1;
                        if malformed <= 3 || malformed.is_power_of_two() {
                            sink_recv.log(&format!(
                                "lan dropped a malformed frame from {} ({} bytes, first byte {:#04x}; {malformed} so far)",
                                conn_recv.peer,
                                frame.len(),
                                frame.first().copied().unwrap_or(0)
                            ));
                        }
                    }
                }
            }
            // A retired connection's writer may still be draining its queue: leave it to
            // finish (RETIRE_GRACE cuts it in the end).
            if !conn_recv.retired() {
                conn_recv.close();
            }
            if conn_recv.overflowed.load(Ordering::Relaxed) {
                sink_recv.log(&format!(
                    "lan cut {}: it stopped taking data ({} MiB queued)",
                    conn_recv.peer,
                    SEND_QUEUE_MAX >> 20
                ));
            }
            sink_recv.disconnected(&conn_recv);
        })
    {
        conn.close();
        sink.disconnected(&conn);
        return Err(e);
    }
    Ok(())
}

/// Appends a length-prefixed frame into a coalesced write buffer.
fn push_frame(buf: &mut Vec<u8>, body: &[u8]) {
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(body);
}

/// Drains queued frames from `rx` into `writer`, coalescing bursts of small frames that
/// are already queued into a single write (up to `WRITE_BATCH_MAX`) while preserving
/// exact framing, ordering, and `queued` byte accounting. Returns `true` when the queue
/// closes cleanly, `false` on a write error.
fn run_writer(
    writer: &mut impl Write,
    rx: mpsc::Receiver<WireFrame>,
    queued: &AtomicUsize,
) -> bool {
    let mut batch = Vec::new();
    let mut pending: Option<WireFrame> = None;
    loop {
        let first = match pending.take() {
            Some(frame) => frame,
            None => match rx.recv() {
                Ok(frame) => frame,
                Err(_) => return true,
            },
        };
        let first_wire = 4 + first.len();
        if first_wire + 4 > WRITE_BATCH_MAX {
            let ok = write_frame(writer, &first).is_ok();
            queued.fetch_sub(first.len(), Ordering::Relaxed);
            if !ok {
                return false;
            }
            continue;
        }
        let next = match rx.try_recv() {
            Ok(frame) => frame,
            Err(mpsc::TryRecvError::Empty) => {
                let ok = write_frame(writer, &first).is_ok();
                queued.fetch_sub(first.len(), Ordering::Relaxed);
                if !ok {
                    return false;
                }
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let ok = write_frame(writer, &first).is_ok();
                queued.fetch_sub(first.len(), Ordering::Relaxed);
                return ok;
            }
        };
        if first_wire + 4 + next.len() > WRITE_BATCH_MAX {
            let ok = write_frame(writer, &first).is_ok();
            queued.fetch_sub(first.len(), Ordering::Relaxed);
            if !ok {
                queued.fetch_sub(next.len(), Ordering::Relaxed);
                return false;
            }
            pending = Some(next);
            continue;
        }
        batch.clear();
        push_frame(&mut batch, &first);
        push_frame(&mut batch, &next);
        let mut batch_queued = first.len() + next.len();
        let mut disconnected = false;
        while batch.len() < WRITE_BATCH_MAX {
            match rx.try_recv() {
                Ok(frame) => {
                    if 4 + frame.len() <= WRITE_BATCH_MAX - batch.len() {
                        push_frame(&mut batch, &frame);
                        batch_queued += frame.len();
                    } else {
                        pending = Some(frame);
                        break;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        let ok = writer.write_all(&batch).is_ok();
        queued.fetch_sub(batch_queued, Ordering::Relaxed);
        if !ok {
            if let Some(frame) = pending.take() {
                queued.fetch_sub(frame.len(), Ordering::Relaxed);
            }
            return false;
        }
        if disconnected {
            return true;
        }
    }
}

/// Writes the length, then the body, without copying the body (frames run to
/// MAX_FRAME): one vectored write carries both when it can, so a small frame still goes
/// out as one segment.
fn write_frame(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let len = (body.len() as u32).to_le_bytes();
    let mut head: &[u8] = &len;
    let mut rest = body;
    while !head.is_empty() {
        match w.write_vectored(&[io::IoSlice::new(head), io::IoSlice::new(rest)]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) if n < head.len() => head = &head[n..],
            Ok(n) => {
                rest = &rest[n - head.len()..];
                head = &[];
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    w.write_all(rest)
}

/// A frame of at most `max` bytes: a longer one is an error before any of it is read
/// (or room made for it). Room for the body grows as its bytes arrive.
fn read_frame_max(r: &mut impl Read, max: usize) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    read_frame_into(r, max, &mut body)?;
    Ok(body)
}

/// `read_frame_max` into `body`, which a connection's reader keeps from frame to frame
/// rather than allocating one a message. After a big frame it goes back to
/// FRAME_PREALLOC, so a peer's one large message isn't held for the connection's life.
fn read_frame_into(r: &mut impl Read, max: usize, body: &mut Vec<u8>) -> io::Result<()> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    body.clear();
    if body.capacity() > FRAME_PREALLOC {
        body.shrink_to(FRAME_PREALLOC);
    }
    body.reserve(len.min(FRAME_PREALLOC));
    r.take(len as u64).read_to_end(body)?;
    if body.len() != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

/// A UDP socket on the discovery port that every copy on this machine can share.
fn discovery_socket(port: u16) -> io::Result<UdpSocket> {
    let udp = crate::sys::shared_udp_socket(crate::bind_ip(), port)?;
    udp.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(udp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_network_gets_its_own_broadcast() {
        assert_eq!(
            directed_broadcast([192, 168, 1, 20], [255, 255, 255, 0]),
            Some(Ipv4Addr::new(192, 168, 1, 255))
        );
        assert_eq!(
            directed_broadcast([10, 7, 3, 4], [255, 255, 0, 0]),
            Some(Ipv4Addr::new(10, 7, 255, 255))
        );
        assert_eq!(directed_broadcast([127, 0, 0, 1], [255, 0, 0, 0]), None);
        assert_eq!(
            directed_broadcast([100, 64, 1, 2], [255, 255, 255, 255]),
            None
        );
        // This PC's own: whatever they are, none is loopback.
        assert!(subnet_broadcasts().iter().all(|b| !b.is_loopback()));
    }

    #[test]
    fn lan_dial_timeouts_in_a_row_mark_a_peer_unreachable_until_one_connects() {
        let u = Upgrades::default();
        let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
        for _ in 0..3 {
            u.dialed(a, true);
        }
        u.dialed(b, true);
        assert_eq!(u.timed_out(3, Duration::from_secs(60)), vec![(a, 3)]);
        // One that gets through resets the run.
        u.dialed(a, false);
        assert!(
            u.timed_out(1, Duration::from_secs(60))
                .iter()
                .all(|(p, _)| *p != a)
        );
        // And old ones age out.
        assert!(u.timed_out(1, Duration::ZERO).is_empty());
    }

    #[test]
    fn datagrams_from_another_address_need_an_epoch() {
        let (ours, theirs) = (0x1111_1111, 0x2222_2222);
        // A pong that echoes our ping counts; one that doesn't, or has no echo, doesn't.
        assert!(foreign_ok(
            DGRAM_PONG,
            &caps_body(theirs, Some(ours)),
            ours,
            None
        ));
        assert!(!foreign_ok(
            DGRAM_PONG,
            &caps_body(theirs, Some(7)),
            ours,
            None
        ));
        assert!(!foreign_ok(
            DGRAM_PONG,
            &caps_body(theirs, None),
            ours,
            None
        ));
        // Pings and sequenced data only once the peer's epoch is known, and only with it.
        assert!(!foreign_ok(
            DGRAM_PING,
            &caps_body(theirs, None),
            ours,
            None
        ));
        assert!(foreign_ok(
            DGRAM_PING,
            &caps_body(theirs, None),
            ours,
            Some(theirs)
        ));
        assert!(!foreign_ok(
            DGRAM_PING,
            &caps_body(9, None),
            ours,
            Some(theirs)
        ));
        assert!(foreign_ok(
            DGRAM_SEQ,
            &seq_body(theirs, 1, b"x"),
            ours,
            Some(theirs)
        ));
        assert!(!foreign_ok(
            DGRAM_SEQ,
            &seq_body(9, 1, b"x"),
            ours,
            Some(theirs)
        ));
        // Unsequenced data carries nothing to check.
        assert!(!foreign_ok(DGRAM_MSG, b"anything", ours, Some(theirs)));
    }

    /// A loopback TCP pair: (ours, the peer's end).
    fn tcp_pair() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (b, _) = l.accept().unwrap();
        (a, b)
    }

    #[test]
    fn keepalive_is_accepted() {
        let (a, _b) = tcp_pair();
        keepalive(&a, KEEPALIVE_IDLE, KEEPALIVE_EVERY).unwrap();
    }

    /// A peer that stops taking data is cut once SEND_QUEUE_MAX is queued, not kept
    /// growing our memory.
    #[test]
    fn a_peer_that_stops_reading_is_cut() {
        let (a, mut b) = tcp_pair();
        let (tx, rx) = mpsc::channel::<WireFrame>();
        let conn = Conn {
            peer: PeerId::random(),
            initiator: PeerId::random(),
            addr: a.peer_addr().unwrap(),
            key: [0; 32],
            nonces: ([0; 16], [0; 16]),
            tx: Mutex::new(Some(tx)),
            stream: TransportHandle::Tcp(a),
            local: PeerId::random(),
            data: Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap()),
            dgram_tx: None,
            udp: Mutex::new(None),
            udp_v4: AtomicU64::new(0),
            udp_said: None,
            udp_ok: AtomicBool::new(false),
            pings: AtomicU32::new(0),
            retired: AtomicBool::new(false),
            since: Instant::now(),
            epoch: 1,
            seq: AtomicU32::new(0),
            seq_in: Mutex::new(PeerSeq::default()),
            peer_seq: AtomicBool::new(false),
            dgram_drops: AtomicU64::new(0),
            queued: Arc::new(AtomicUsize::new(0)),
            overflowed: AtomicBool::new(false),
            ending: Arc::new(AtomicBool::new(false)),
            scrub: std::sync::OnceLock::new(),
            is_public: AtomicBool::new(false),
        };
        let msg = Msg::ChanData {
            socket: "s".into(),
            channel: 0,
            reliable: true,
            data: vec![7; 1 << 20],
        };
        let mut sent = 0;
        while !conn.overflowed.load(Ordering::Relaxed) {
            conn.send(&msg);
            sent += 1;
            assert!(sent < 200, "never cut");
        }
        assert!(conn.queued.load(Ordering::Relaxed) <= SEND_QUEUE_MAX);
        assert!(conn.tx.lock().is_none(), "the queue is closed");
        assert_eq!(
            rx.try_iter().count(),
            sent - 1,
            "the frame that didn't fit wasn't queued"
        );
        // The connection is shut: the peer sees the end.
        b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut buf = [0u8; 16];
        assert_eq!(b.read(&mut buf).unwrap_or(0), 0);
        conn.send(&msg); // a cut connection ignores more
    }

    #[test]
    fn seq_window_drops_duplicates_and_stale() {
        let mut w = SeqWindow::default();
        assert!(w.accept(10));
        assert!(!w.accept(10), "duplicate");
        assert!(w.accept(12));
        assert!(w.accept(11), "reordered inside the window");
        assert!(!w.accept(11));
        assert!(w.accept(12 + 63));
        assert!(!w.accept(12), "63 behind and already seen");
        assert!(!w.accept(11), "64 behind is too old");
        assert!(w.accept(13), "62 behind is still in the window");
        assert!(w.accept(1000), "a jump forward");
        assert!(!w.accept(999 - 64));
        assert!(w.accept(999));
    }

    #[test]
    fn seq_window_wraps() {
        let mut w = SeqWindow::default();
        assert!(w.accept(u32::MAX - 1));
        assert!(w.accept(u32::MAX));
        assert!(w.accept(0));
        assert!(w.accept(1));
        assert!(!w.accept(u32::MAX));
        assert!(
            w.accept(u32::MAX - 2),
            "behind across the wrap, in the window"
        );
    }

    #[test]
    fn a_new_peer_epoch_starts_the_window_over() {
        let mut s = PeerSeq::default();
        assert!(!s.accept(1, 0), "no epoch yet");
        s.set_epoch(1);
        for n in 0..1000 {
            assert!(s.accept(1, n));
        }
        assert!(!s.accept(2, 1000), "another epoch's datagram");
        // The same epoch again (every ping says it) keeps the window.
        s.set_epoch(1);
        assert!(!s.accept(1, 999), "still a duplicate");
        // A new epoch's sequence starts at 0, far behind the old one's newest.
        s.set_epoch(2);
        assert!(s.accept(2, 0));
        assert!(s.accept(2, 1));
        assert!(!s.accept(2, 0));
        assert!(!s.accept(1, 1000), "the old epoch's are foreign now");
    }

    #[test]
    fn a_datagram_from_another_port_on_this_pc_is_from_elsewhere() {
        let at = |s: &str| s.parse::<SocketAddr>().unwrap();
        // Across a network: the address decides, any port.
        assert!(!elsewhere(
            at("192.168.1.7:4000"),
            at("192.168.1.7:51000"),
            Some(at("192.168.1.7:4000"))
        ));
        assert!(!elsewhere(
            at("192.168.1.7:4001"),
            at("192.168.1.7:51000"),
            Some(at("192.168.1.7:4000"))
        ));
        assert!(elsewhere(
            at("192.168.1.8:4000"),
            at("192.168.1.7:51000"),
            Some(at("192.168.1.7:4000"))
        ));
        // On this PC every peer is 127.0.0.1: only the port its Hello named is the peer.
        assert!(!elsewhere(
            at("127.0.0.1:4000"),
            at("127.0.0.1:51000"),
            Some(at("127.0.0.1:4000"))
        ));
        assert!(elsewhere(
            at("127.0.0.1:4001"),
            at("127.0.0.1:51000"),
            Some(at("127.0.0.1:4000"))
        ));
        // A copy on loopback that named no UDP port (e.g. a relayed peer) must not
        // accept datagrams from arbitrary loopback ports without an epoch.
        assert!(elsewhere(at("127.0.0.1:4001"), at("127.0.0.1:51000"), None));
    }

    #[test]
    fn unreliable_datagrams_parse_back() {
        let msg = Msg::ChanData {
            socket: "party:g".into(),
            channel: 3,
            reliable: false,
            data: vec![1, 2, 3, 4],
        };
        let me = PeerId([7; 16]);
        let mut d = unreliable_datagram(me, Some(0xA1B2_C3D4), &msg);
        set_seq(&mut d, 42);
        let (kind, from, body) = parse_datagram(&d).unwrap();
        assert_eq!((kind, from), (DGRAM_SEQ, me));
        let (epoch, seq, inner) = parse_seq(body).unwrap();
        assert_eq!((epoch, seq), (0xA1B2_C3D4, 42));
        assert_eq!(Msg::decode(inner), Some(msg.clone()));
        assert_eq!(
            d,
            datagram(DGRAM_SEQ, me, &seq_body(0xA1B2_C3D4, 42, &msg.encode()))
        );

        let d = unreliable_datagram(me, None, &msg);
        assert_eq!(d, datagram(DGRAM_MSG, me, &msg.encode()));
    }

    /// Takes at most `max` bytes per write, like a socket with a full buffer.
    struct Trickle {
        out: Vec<u8>,
        max: usize,
    }

    impl Write for Trickle {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            let n = b.len().min(self.max);
            self.out.extend_from_slice(&b[..n]);
            Ok(n)
        }
        fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
            let mut n = 0;
            for b in bufs {
                let take = b.len().min(self.max - n);
                self.out.extend_from_slice(&b[..take]);
                n += take;
                if n == self.max {
                    break;
                }
            }
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn frames_survive_short_writes() {
        let body: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        for max in [1, 2, 3, 4, 5, 7, 1000, 2000] {
            let mut w = Trickle {
                out: Vec::new(),
                max,
            };
            write_frame(&mut w, &body).unwrap();
            write_frame(&mut w, &[]).unwrap();
            let mut r = &w.out[..];
            assert_eq!(
                read_frame_max(&mut r, MAX_FRAME).unwrap(),
                body,
                "max {max}"
            );
            assert_eq!(read_frame_max(&mut r, MAX_FRAME).unwrap(), Vec::<u8>::new());
            assert!(r.is_empty());
        }
        // One buffer for a connection's frames: each read replaces the last, and a big
        // one doesn't keep its room.
        let mut w = Vec::new();
        write_frame(&mut w, &[1; 300_000]).unwrap();
        write_frame(&mut w, &[2, 3]).unwrap();
        write_frame(&mut w, &[]).unwrap();
        let (mut r, mut frame) = (&w[..], Vec::new());
        read_frame_into(&mut r, MAX_FRAME, &mut frame).unwrap();
        assert_eq!(frame.len(), 300_000);
        read_frame_into(&mut r, MAX_FRAME, &mut frame).unwrap();
        assert_eq!(frame, [2, 3]);
        assert!(frame.capacity() <= FRAME_PREALLOC, "{}", frame.capacity());
        read_frame_into(&mut r, MAX_FRAME, &mut frame).unwrap();
        assert!(frame.is_empty());
    }

    /// A frame that says it's bigger than allowed is refused from its length alone.
    #[test]
    fn an_oversized_frame_is_refused_unread() {
        let mut big = ((HELLO_MAX + 1) as u32).to_le_bytes().to_vec();
        big.extend_from_slice(b"only a few bytes follow");
        let mut r = &big[..];
        let e = read_frame_max(&mut r, HELLO_MAX).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert_eq!(r.len(), big.len() - 4, "nothing past the length was read");
        // The same length is fine for an ordinary frame (it then needs its bytes).
        let mut r = &big[..];
        assert_eq!(
            read_frame_max(&mut r, MAX_FRAME).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let mut ok = (HELLO_MAX as u32).to_le_bytes().to_vec();
        ok.resize(4 + HELLO_MAX, 7);
        assert_eq!(
            read_frame_max(&mut &ok[..], HELLO_MAX).unwrap().len(),
            HELLO_MAX
        );
        // A public stranger's frames stop at PUBLIC_FRAME_MAX.
        let mut big = ((PUBLIC_FRAME_MAX + 1) as u32).to_le_bytes().to_vec();
        big.resize(4 + PUBLIC_FRAME_MAX + 1, 1);
        assert_eq!(
            read_frame_max(&mut &big[..], PUBLIC_FRAME_MAX)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            read_frame_max(&mut &big[..], MAX_FRAME).unwrap().len(),
            PUBLIC_FRAME_MAX + 1
        );
        // The largest length with nothing behind it: an error, not 16 MiB set aside.
        let mut lie = (MAX_FRAME as u32).to_le_bytes().to_vec();
        lie.extend_from_slice(&[0; 100]);
        assert_eq!(
            read_frame_max(&mut &lie[..], MAX_FRAME).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn caps_and_seq_bodies_round_trip() {
        assert_eq!(parse_caps(&[]), None, "an older copy's empty body");
        assert_eq!(parse_caps(&caps_body(7, None)), Some((CAP_SEQ, 7, None)));
        assert_eq!(
            parse_caps(&caps_body(7, Some(9))),
            Some((CAP_SEQ, 7, Some(9)))
        );
        let b = seq_body(5, 6, b"msg");
        assert_eq!(parse_seq(&b), Some((5, 6, &b"msg"[..])));
        assert_eq!(parse_seq(&b[..7]), None);
        let d = datagram(DGRAM_SEQ, PeerId([3; 16]), &b);
        let (kind, from, body) = parse_datagram(&d).unwrap();
        assert_eq!((kind, from), (DGRAM_SEQ, PeerId([3; 16])));
        assert_eq!(body, &b[..]);
    }

    #[test]
    fn stack_encoded_unreliable_chan_matches_wire_encoder() {
        let me = PeerId([0x42; 16]);
        let payload = b"hello unreliable udp";
        for epoch in [None, Some(0x1234_5678)] {
            let msg = Msg::ChanData {
                socket: "udp".into(),
                channel: 2,
                reliable: false,
                data: payload.to_vec(),
            };
            let expected = unreliable_datagram(me, epoch, &msg);
            let mut buf = [0u8; MAX_DATAGRAM];
            let n = encode_unreliable_chan(me, epoch, "udp", 2, false, payload, &mut buf).unwrap();
            assert_eq!(&buf[..n], expected.as_slice());
        }
        let mut small = [0u8; 16];
        assert_eq!(
            encode_unreliable_chan(me, Some(1), "udp", 0, false, payload, &mut small),
            None
        );
    }

    #[test]
    fn waiting_and_dialing_guards_clean_up_on_unwind() {
        let waiting = Arc::new(AtomicUsize::new(1));
        let w = waiting.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = WaitingGuard(w);
            panic!("boom");
        }));
        assert_eq!(waiting.load(Ordering::Relaxed), 0);

        let dialing: Dialing = Arc::new(Mutex::new(HashSet::new()));
        let key = (
            PeerId([0x11; 16]),
            SocketAddr::from(([127, 0, 0, 1], 12345)),
        );
        dialing.lock().insert(key);
        let d = dialing.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = DialingGuard { dialing: d, key };
            panic!("boom");
        }));
        assert!(dialing.lock().is_empty());
    }

    #[test]
    fn direct_tunnel_ignores_os_udp_datagrams() {
        struct DirectSink {
            conn: Arc<Conn>,
            msgs: AtomicUsize,
        }
        impl Sink for DirectSink {
            fn connected(&self, _: &Arc<Conn>, _: String) -> bool {
                true
            }
            fn message(&self, _: &Arc<Conn>, _: Msg, _: bool) {
                self.msgs.fetch_add(1, Ordering::Relaxed);
            }
            fn disconnected(&self, _: &Arc<Conn>) {}
            fn knows(&self, p: PeerId) -> bool {
                p == self.conn.peer
            }
            fn upgradable(&self, _: PeerId) -> bool {
                false
            }
            fn conn(&self, p: PeerId) -> Option<Arc<Conn>> {
                (p == self.conn.peer).then(|| self.conn.clone())
            }
            fn other_version(&self, _: PeerId, _: u16) {}
            fn log(&self, _: &str) {}
        }

        let key = Arc::new(crate::identity_key::IdentityKey::generate());
        let me = PeerId::of_key(&key.public());
        let peer = PeerId::random();
        let addr: SocketAddr = "127.128.0.1:4242".parse().unwrap();
        let (a, _b) = tcp_pair();
        let (tx, _rx) = mpsc::channel::<WireFrame>();
        let conn = Arc::new(Conn {
            peer,
            initiator: me,
            addr,
            key: [0; 32],
            nonces: ([0; 16], [0; 16]),
            tx: Mutex::new(Some(tx)),
            stream: TransportHandle::Tcp(a),
            local: me,
            data: Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap()),
            dgram_tx: Some(Arc::new(|_| {})),
            udp: Mutex::new(None),
            udp_v4: AtomicU64::new(0),
            udp_said: None,
            udp_ok: AtomicBool::new(false),
            pings: AtomicU32::new(0),
            retired: AtomicBool::new(false),
            since: Instant::now(),
            epoch: 7,
            seq: AtomicU32::new(0),
            seq_in: Mutex::new(PeerSeq::default()),
            peer_seq: AtomicBool::new(false),
            dgram_drops: AtomicU64::new(0),
            queued: Arc::new(AtomicUsize::new(0)),
            overflowed: AtomicBool::new(false),
            ending: Arc::new(AtomicBool::new(false)),
            scrub: std::sync::OnceLock::new(),
            is_public: AtomicBool::new(false),
        });
        // Even if the peer's epoch is known (which would satisfy `foreign_ok` for a
        // LAN peer), an OS UDP socket must never inject datagrams for a direct tunnel.
        conn.seq_in.lock().set_epoch(99);
        let sink = Arc::new(DirectSink {
            conn: conn.clone(),
            msgs: AtomicUsize::new(0),
        });
        let mesh = start(
            Config {
                game: "test:direct-udp".into(),
                me,
                key,
                name: "me".into(),
                discovery_port: 0,
                extra_targets: Vec::new(),
                lan_discovery: AtomicBool::new(false),
                handshake_timeout: HANDSHAKE_TIMEOUT,
                lan_upgrade_every: LAN_UPGRADE_EVERY,
            },
            sink.clone(),
        )
        .unwrap();

        let msg = Msg::ChanData {
            socket: "game".into(),
            channel: 0,
            reliable: false,
            data: b"spoofed".to_vec(),
        };
        let pkt = datagram(DGRAM_SEQ, peer, &seq_body(99, 1, &msg.encode()));
        let attacker = UdpSocket::bind("127.0.0.1:0").unwrap();
        let data_port = mesh.data.local_addr().unwrap().port();
        attacker
            .send_to(&pkt, (Ipv4Addr::LOCALHOST, data_port))
            .unwrap();
        thread::sleep(Duration::from_millis(80));
        assert_eq!(
            sink.msgs.load(Ordering::Relaxed),
            0,
            "OS UDP datagrams must be ignored for direct tunnels"
        );

        // Authenticated in-process delivery through `deliver_dgram` still works.
        mesh.deliver_dgram(addr, &pkt);
        assert_eq!(sink.msgs.load(Ordering::Relaxed), 1);
        mesh.stop();
    }

    /// Counts write/write_vectored calls while capturing every written byte.
    struct CountingWriter {
        out: Vec<u8>,
        writes: usize,
        fail_after: Option<usize>,
    }

    impl CountingWriter {
        fn new() -> Self {
            Self {
                out: Vec::new(),
                writes: 0,
                fail_after: None,
            }
        }
    }

    impl Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.fail_after.is_some_and(|n| self.writes >= n) {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
            }
            self.writes += 1;
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
            if self.fail_after.is_some_and(|n| self.writes >= n) {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
            }
            self.writes += 1;
            let mut total = 0;
            for b in bufs {
                self.out.extend_from_slice(b);
                total += b.len();
            }
            Ok(total)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn writer_coalesces_queued_frames_and_preserves_order_and_boundaries() {
        let (tx, rx) = mpsc::channel::<WireFrame>();
        let queued = AtomicUsize::new(0);
        let frames: Vec<Vec<u8>> = (0..20)
            .map(|i| {
                Msg::ChanData {
                    socket: "udp".into(),
                    channel: i as u8,
                    reliable: true,
                    data: vec![i as u8; 32],
                }
                .encode()
            })
            .collect();
        for f in &frames {
            queued.fetch_add(f.len(), Ordering::Relaxed);
            tx.send(WireFrame::Owned(f.clone())).unwrap();
        }
        drop(tx);

        let mut w = CountingWriter::new();
        assert!(run_writer(&mut w, rx, &queued));
        assert_eq!(queued.load(Ordering::Relaxed), 0);
        assert_eq!(
            w.writes, 1,
            "20 small queued frames should coalesce into 1 write"
        );

        let mut r = &w.out[..];
        for expected in &frames {
            assert_eq!(&read_frame_max(&mut r, MAX_FRAME).unwrap(), expected);
        }
        assert!(r.is_empty());
    }

    #[test]
    fn writer_respects_batch_cap_and_handles_oversized_frames_in_order() {
        let (tx, rx) = mpsc::channel::<WireFrame>();
        let queued = AtomicUsize::new(0);
        // Mix small frames, a burst exceeding WRITE_BATCH_MAX, an oversized frame, and trailing small frames.
        let mut frames = Vec::new();
        for i in 0..80u8 {
            frames.push(vec![i; 1000]);
        }
        frames.push(vec![0xAA; WRITE_BATCH_MAX + 512]);
        for i in 0..5u8 {
            frames.push(vec![0xF0 + i; 200]);
        }
        for f in &frames {
            queued.fetch_add(f.len(), Ordering::Relaxed);
            tx.send(WireFrame::Owned(f.clone())).unwrap();
        }
        drop(tx);

        let mut w = CountingWriter::new();
        assert!(run_writer(&mut w, rx, &queued));
        assert_eq!(queued.load(Ordering::Relaxed), 0);
        // 80*1004 = 80320 bytes -> 2 batches, plus 1 oversized write, plus 1 batch for the 5 trailing frames = 4 writes.
        assert_eq!(w.writes, 4, "expected 4 writes, got {}", w.writes);

        let mut r = &w.out[..];
        for expected in &frames {
            assert_eq!(&read_frame_max(&mut r, MAX_FRAME).unwrap(), expected);
        }
        assert!(r.is_empty());
    }

    #[test]
    fn writer_reports_write_errors_and_accounts_for_pending() {
        let (tx, rx) = mpsc::channel::<WireFrame>();
        let queued = AtomicUsize::new(0);
        // Queue enough frames to leave a `pending` frame when the first batch fails.
        for i in 0..70u8 {
            let f = vec![i; 1000];
            queued.fetch_add(f.len(), Ordering::Relaxed);
            tx.send(WireFrame::Owned(f)).unwrap();
        }
        let mut w = CountingWriter {
            out: Vec::new(),
            writes: 0,
            fail_after: Some(0),
        };
        assert!(!run_writer(&mut w, rx, &queued));
        // Every frame popped into the failed batch (plus any pending frame) was subtracted.
        assert!(queued.load(Ordering::Relaxed) < 70 * 1000);
    }

    #[test]
    fn writer_drains_cleanly_on_bye_and_retire() {
        // Bye: queued messages + Msg::Bye are all delivered before stream shutdown.
        let (a, mut b) = tcp_pair();
        let mut writer = a.try_clone().unwrap();
        let (tx, rx) = mpsc::channel::<WireFrame>();
        let queued = Arc::new(AtomicUsize::new(0));
        let ending = Arc::new(AtomicBool::new(false));
        let conn = Arc::new(Conn {
            peer: PeerId::random(),
            initiator: PeerId::random(),
            addr: a.peer_addr().unwrap(),
            key: [0; 32],
            nonces: ([0; 16], [0; 16]),
            tx: Mutex::new(Some(tx)),
            stream: TransportHandle::Tcp(a),
            local: PeerId::random(),
            data: Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap()),
            dgram_tx: None,
            udp: Mutex::new(None),
            udp_v4: AtomicU64::new(0),
            udp_said: None,
            udp_ok: AtomicBool::new(false),
            pings: AtomicU32::new(0),
            retired: AtomicBool::new(false),
            since: Instant::now(),
            epoch: 1,
            seq: AtomicU32::new(0),
            seq_in: Mutex::new(PeerSeq::default()),
            peer_seq: AtomicBool::new(false),
            dgram_drops: AtomicU64::new(0),
            queued: queued.clone(),
            overflowed: AtomicBool::new(false),
            ending: ending.clone(),
            scrub: std::sync::OnceLock::new(),
            is_public: AtomicBool::new(false),
        });
        assert!(conn.send_numbered(1, &Msg::Leave { lobby: "l1".into() }));
        assert!(conn.send_numbered(2, &Msg::Leave { lobby: "l2".into() }));
        conn.bye();

        assert!(run_writer(&mut writer, rx, &queued));
        assert_eq!(queued.load(Ordering::Relaxed), 0);
        if ending.load(Ordering::Relaxed) {
            conn.stream.shutdown();
        }
        b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(
            Msg::decode(&read_frame_max(&mut b, MAX_FRAME).unwrap()),
            Some(Msg::Numbered {
                n: 1,
                msg: Box::new(Msg::Leave { lobby: "l1".into() })
            })
        );
        assert_eq!(
            Msg::decode(&read_frame_max(&mut b, MAX_FRAME).unwrap()),
            Some(Msg::Numbered {
                n: 2,
                msg: Box::new(Msg::Leave { lobby: "l2".into() })
            })
        );
        assert_eq!(
            Msg::decode(&read_frame_max(&mut b, MAX_FRAME).unwrap()),
            Some(Msg::Bye)
        );
        // Stream was shut down after draining Bye, so the peer observes EOF.
        let mut eof = [0u8; 4];
        assert_eq!(b.read(&mut eof).unwrap(), 0);

        // Retire: drains queued messages cleanly and leaves stream open for the reader.
        let (a2, mut b2) = tcp_pair();
        let mut writer2 = a2.try_clone().unwrap();
        let (tx2, rx2) = mpsc::channel::<WireFrame>();
        let queued2 = Arc::new(AtomicUsize::new(0));
        let ending2 = Arc::new(AtomicBool::new(false));
        let conn2 = Arc::new(Conn {
            peer: PeerId::random(),
            initiator: PeerId::random(),
            addr: a2.peer_addr().unwrap(),
            key: [0; 32],
            nonces: ([0; 16], [0; 16]),
            tx: Mutex::new(Some(tx2)),
            stream: TransportHandle::Tcp(a2),
            local: PeerId::random(),
            data: Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap()),
            dgram_tx: None,
            udp: Mutex::new(None),
            udp_v4: AtomicU64::new(0),
            udp_said: None,
            udp_ok: AtomicBool::new(false),
            pings: AtomicU32::new(0),
            retired: AtomicBool::new(false),
            since: Instant::now(),
            epoch: 1,
            seq: AtomicU32::new(0),
            seq_in: Mutex::new(PeerSeq::default()),
            peer_seq: AtomicBool::new(false),
            dgram_drops: AtomicU64::new(0),
            queued: queued2.clone(),
            overflowed: AtomicBool::new(false),
            ending: ending2.clone(),
            scrub: std::sync::OnceLock::new(),
            is_public: AtomicBool::new(false),
        });
        assert!(conn2.send(&Msg::Moved));
        conn2.retire();
        assert!(run_writer(&mut writer2, rx2, &queued2));
        assert_eq!(queued2.load(Ordering::Relaxed), 0);
        assert!(!ending2.load(Ordering::Relaxed));
        b2.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(
            Msg::decode(&read_frame_max(&mut b2, MAX_FRAME).unwrap()),
            Some(Msg::Moved)
        );
    }

    #[test]
    fn handle_datagram_uses_borrowed_chan_data_fast_path() {
        struct CaptureSink {
            got: Mutex<Vec<(String, u8, bool, Vec<u8>)>>,
            fallback_msgs: AtomicUsize,
        }
        impl Sink for CaptureSink {
            fn connected(&self, _: &Arc<Conn>, _: String) -> bool {
                true
            }
            fn message(&self, _: &Arc<Conn>, _: Msg, _: bool) {
                self.fallback_msgs.fetch_add(1, Ordering::Relaxed);
            }
            fn chan_data(
                &self,
                _: &Arc<Conn>,
                socket: &str,
                channel: u8,
                reliable: bool,
                data: &[u8],
            ) {
                self.got
                    .lock()
                    .push((socket.to_owned(), channel, reliable, data.to_vec()));
            }
            fn disconnected(&self, _: &Arc<Conn>) {}
            fn knows(&self, _: PeerId) -> bool {
                true
            }
            fn upgradable(&self, _: PeerId) -> bool {
                false
            }
            fn conn(&self, _: PeerId) -> Option<Arc<Conn>> {
                None
            }
            fn other_version(&self, _: PeerId, _: u16) {}
            fn log(&self, _: &str) {}
        }

        let (a, _b) = tcp_pair();
        let (tx, _rx) = mpsc::channel::<WireFrame>();
        let peer = PeerId::random();
        let data_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        let conn = Arc::new(Conn {
            peer,
            initiator: peer,
            addr: a.peer_addr().unwrap(),
            key: [0; 32],
            nonces: ([0; 16], [0; 16]),
            tx: Mutex::new(Some(tx)),
            stream: TransportHandle::Tcp(a),
            local: PeerId::random(),
            data: data_sock.clone(),
            dgram_tx: None,
            udp: Mutex::new(None),
            udp_v4: AtomicU64::new(0),
            udp_said: None,
            udp_ok: AtomicBool::new(false),
            pings: AtomicU32::new(0),
            retired: AtomicBool::new(false),
            since: Instant::now(),
            epoch: 1,
            seq: AtomicU32::new(0),
            seq_in: Mutex::new(PeerSeq::default()),
            peer_seq: AtomicBool::new(false),
            dgram_drops: AtomicU64::new(0),
            queued: Arc::new(AtomicUsize::new(0)),
            overflowed: AtomicBool::new(false),
            ending: Arc::new(AtomicBool::new(false)),
            scrub: std::sync::OnceLock::new(),
            is_public: AtomicBool::new(false),
        });
        conn.seq_in.lock().set_epoch(77);
        let sink_impl = Arc::new(CaptureSink {
            got: Mutex::new(Vec::new()),
            fallback_msgs: AtomicUsize::new(0),
        });
        let sink: Arc<dyn Sink> = sink_impl.clone();

        let m1 = Msg::ChanData {
            socket: "unseq".into(),
            channel: 1,
            reliable: false,
            data: b"abc".to_vec(),
        };
        handle_datagram(
            DGRAM_MSG,
            peer,
            &m1.encode(),
            None,
            false,
            &conn,
            &data_sock,
            &sink,
        );

        let m2 = Msg::ChanData {
            socket: "seq".into(),
            channel: 4,
            reliable: false,
            data: b"xyz".to_vec(),
        };
        let seq_b = seq_body(77, 1, &m2.encode());
        handle_datagram(
            DGRAM_SEQ, peer, &seq_b, None, false, &conn, &data_sock, &sink,
        );

        // Non-ChanData and malformed bodies are dropped without invoking Sink.
        handle_datagram(
            DGRAM_MSG,
            peer,
            &Msg::Bye.encode(),
            None,
            false,
            &conn,
            &data_sock,
            &sink,
        );
        handle_datagram(
            DGRAM_MSG,
            peer,
            &[13, 0xff, 0xff, 0xff, 0xff],
            None,
            false,
            &conn,
            &data_sock,
            &sink,
        );
        let non_chan_seq = seq_body(77, 2, &Msg::Ack { recv: 1 }.encode());
        handle_datagram(
            DGRAM_SEQ,
            peer,
            &non_chan_seq,
            None,
            false,
            &conn,
            &data_sock,
            &sink,
        );

        assert_eq!(sink_impl.fallback_msgs.load(Ordering::Relaxed), 0);
        assert_eq!(
            *sink_impl.got.lock(),
            vec![
                ("unseq".to_string(), 1, false, b"abc".to_vec()),
                ("seq".to_string(), 4, false, b"xyz".to_vec()),
            ]
        );
    }

    #[test]
    fn udp_v4_atomic_pack_unpack_and_fallback() {
        assert_eq!(pack_udp_v4(None), 0);
        assert_eq!(unpack_udp_v4(0), None);

        let v4 = SocketAddr::from(([192, 168, 1, 42], 47590));
        let packed = pack_udp_v4(Some(v4));
        assert_ne!(packed, 0);
        assert_eq!(unpack_udp_v4(packed), Some(v4));

        let zero_v4 = SocketAddr::from(([0, 0, 0, 0], 0));
        let packed_zero = pack_udp_v4(Some(zero_v4));
        assert_eq!(packed_zero, UDP_V4_PRESENT);
        assert_eq!(unpack_udp_v4(packed_zero), Some(zero_v4));

        let max_v4 = SocketAddr::from(([255, 255, 255, 255], u16::MAX));
        assert_eq!(unpack_udp_v4(pack_udp_v4(Some(max_v4))), Some(max_v4));

        let v6 = SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 12345));
        assert_eq!(pack_udp_v4(Some(v6)), 0);

        let (a, _b) = tcp_pair();
        let (tx, _rx) = mpsc::channel::<WireFrame>();
        let peer = PeerId::random();
        let conn = Conn {
            peer,
            initiator: peer,
            addr: a.peer_addr().unwrap(),
            key: [0; 32],
            nonces: ([0; 16], [0; 16]),
            tx: Mutex::new(Some(tx)),
            stream: TransportHandle::Tcp(a),
            local: PeerId::random(),
            data: Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap()),
            dgram_tx: None,
            udp: Mutex::new(None),
            udp_v4: AtomicU64::new(0),
            udp_said: None,
            udp_ok: AtomicBool::new(false),
            pings: AtomicU32::new(0),
            retired: AtomicBool::new(false),
            since: Instant::now(),
            epoch: 1,
            seq: AtomicU32::new(0),
            seq_in: Mutex::new(PeerSeq::default()),
            peer_seq: AtomicBool::new(false),
            dgram_drops: AtomicU64::new(0),
            queued: Arc::new(AtomicUsize::new(0)),
            overflowed: AtomicBool::new(false),
            ending: Arc::new(AtomicBool::new(false)),
            scrub: std::sync::OnceLock::new(),
            is_public: AtomicBool::new(false),
        };

        assert_eq!(conn.udp_addr(), None);
        assert_eq!(conn.udp_v4.load(Ordering::Acquire), 0);

        conn.set_udp(Some(v4));
        assert_ne!(conn.udp_v4.load(Ordering::Acquire), 0);
        // Holding `conn.udp` proves the IPv4 fast path does not acquire the mutex.
        let guard = conn.udp.lock();
        assert_eq!(conn.udp_addr(), Some(v4));
        drop(guard);

        let v4_port0 = SocketAddr::from(([127, 0, 0, 1], 0));
        conn.set_udp(Some(v4_port0));
        assert_ne!(conn.udp_v4.load(Ordering::Acquire), 0);
        assert_eq!(conn.udp_addr(), Some(v4_port0));

        // IPv6 clears the atomic IPv4 cache and falls back to the mutex.
        conn.set_udp(Some(v6));
        assert_eq!(conn.udp_v4.load(Ordering::Acquire), 0);
        assert_eq!(conn.udp_addr(), Some(v6));

        // Clearing to None resets both the mutex and atomic cache.
        conn.set_udp(None);
        assert_eq!(conn.udp_v4.load(Ordering::Acquire), 0);
        assert_eq!(conn.udp_addr(), None);
    }

    #[test]
    fn pump_udp_once_drains_burst_in_order_and_rejects_foreign() {
        struct BurstSink {
            peer: PeerId,
            conn: Arc<Conn>,
            got: Mutex<Vec<Vec<u8>>>,
        }
        impl Sink for BurstSink {
            fn connected(&self, _: &Arc<Conn>, _: String) -> bool {
                true
            }
            fn message(&self, _: &Arc<Conn>, _: Msg, _: bool) {}
            fn chan_data(&self, _: &Arc<Conn>, _: &str, _: u8, _: bool, data: &[u8]) {
                self.got.lock().push(data.to_vec());
            }
            fn disconnected(&self, _: &Arc<Conn>) {}
            fn knows(&self, id: PeerId) -> bool {
                id == self.peer
            }
            fn upgradable(&self, _: PeerId) -> bool {
                false
            }
            fn conn(&self, id: PeerId) -> Option<Arc<Conn>> {
                (id == self.peer).then(|| self.conn.clone())
            }
            fn other_version(&self, _: PeerId, _: u16) {}
            fn log(&self, _: &str) {}
        }

        let (a, _b) = tcp_pair();
        let (tx, _rx) = mpsc::channel::<WireFrame>();
        let peer = PeerId::random();
        let rx = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let rx_addr = rx.local_addr().unwrap();
        let peer_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let foreign_sock = UdpSocket::bind("127.0.0.1:0").unwrap();

        let conn = Arc::new(Conn {
            peer,
            initiator: peer,
            addr: a.peer_addr().unwrap(),
            key: [0; 32],
            nonces: ([0; 16], [0; 16]),
            tx: Mutex::new(Some(tx)),
            stream: TransportHandle::Tcp(a),
            local: PeerId::random(),
            data: rx.clone(),
            dgram_tx: None,
            udp: Mutex::new(Some(peer_sock.local_addr().unwrap())),
            udp_v4: AtomicU64::new(pack_udp_v4(Some(peer_sock.local_addr().unwrap()))),
            udp_said: Some(peer_sock.local_addr().unwrap()),
            udp_ok: AtomicBool::new(true),
            pings: AtomicU32::new(0),
            retired: AtomicBool::new(false),
            since: Instant::now(),
            epoch: 7,
            seq: AtomicU32::new(0),
            seq_in: Mutex::new(PeerSeq::default()),
            peer_seq: AtomicBool::new(true),
            dgram_drops: AtomicU64::new(0),
            queued: Arc::new(AtomicUsize::new(0)),
            overflowed: AtomicBool::new(false),
            ending: Arc::new(AtomicBool::new(false)),
            scrub: std::sync::OnceLock::new(),
            is_public: AtomicBool::new(false),
        });
        conn.seq_in.lock().set_epoch(42);

        let sink_impl = Arc::new(BurstSink {
            peer,
            conn: conn.clone(),
            got: Mutex::new(Vec::new()),
        });
        let sink: Arc<dyn Sink> = sink_impl.clone();

        let mk_seq = |epoch: u32, seq: u32, payload: &[u8]| {
            let m = Msg::ChanData {
                socket: "s".into(),
                channel: 1,
                reliable: false,
                data: payload.to_vec(),
            };
            datagram(DGRAM_SEQ, peer, &seq_body(epoch, seq, &m.encode()))
        };
        let mk_msg = |payload: &[u8]| {
            let m = Msg::ChanData {
                socket: "s".into(),
                channel: 1,
                reliable: false,
                data: payload.to_vec(),
            };
            datagram(DGRAM_MSG, peer, &m.encode())
        };

        // Queue a burst of 5 legitimate datagrams interspersed with 2 foreign ones.
        peer_sock.send_to(&mk_seq(42, 1, b"p1"), rx_addr).unwrap();
        foreign_sock.send_to(&mk_msg(b"evil1"), rx_addr).unwrap();
        peer_sock.send_to(&mk_seq(42, 2, b"p2"), rx_addr).unwrap();
        peer_sock.send_to(&mk_seq(42, 3, b"p3"), rx_addr).unwrap();
        foreign_sock
            .send_to(&mk_seq(999, 4, b"evil2"), rx_addr)
            .unwrap();
        peer_sock.send_to(&mk_seq(42, 4, b"p4"), rx_addr).unwrap();
        peer_sock.send_to(&mk_seq(42, 5, b"p5"), rx_addr).unwrap();

        let stop = AtomicBool::new(false);
        let mut bufs = UdpRecvBuf::new();
        let mut foreign: u64 = 0;

        let first = pump_udp_once(&rx, &sink, &stop, &mut bufs, &mut foreign);
        assert!(
            first > 1,
            "expected batched drain of queued burst, got {first}"
        );
        let mut total = first;
        while total < 7 {
            let n = pump_udp_once(&rx, &sink, &stop, &mut bufs, &mut foreign);
            assert!(
                n > 0,
                "timed out waiting for queued burst (received {total}/7)"
            );
            total += n;
        }

        assert_eq!(foreign, 2);
        assert_eq!(
            *sink_impl.got.lock(),
            vec![
                b"p1".to_vec(),
                b"p2".to_vec(),
                b"p3".to_vec(),
                b"p4".to_vec(),
                b"p5".to_vec(),
            ]
        );

        // When stop is set, pump_udp_once processes at most the blocking datagram and does not drain.
        peer_sock.send_to(&mk_seq(42, 6, b"p6"), rx_addr).unwrap();
        peer_sock.send_to(&mk_seq(42, 7, b"p7"), rx_addr).unwrap();
        stop.store(true, Ordering::Relaxed);
        let stopped_read = pump_udp_once(&rx, &sink, &stop, &mut bufs, &mut foreign);
        assert_eq!(stopped_read, 1);
        assert_eq!(sink_impl.got.lock().len(), 6);
    }
}
