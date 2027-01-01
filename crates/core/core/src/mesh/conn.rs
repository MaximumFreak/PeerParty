use crate::sync::{Condvar, Mutex};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use super::types::{
    DGRAM_PING, MAX_DATAGRAM, PING_MAX_DATAGRAM, PeerSeq, TransportHandle, WireFrame,
    encode_ping_pong, encode_unreliable_chan, set_seq,
};
use crate::id::PeerId;
use crate::wire::{MAX_FRAME, Msg};

/// The biggest frame to or from a public stranger after the Hello. What games send runs
/// far below it (the largest message an SDK documents is about 1 MB); MAX_FRAME is for
/// friends, and in a 32-bit game a stranger's 16 MiB frames, decoded, held a good part
/// of its memory. Both sides of a public session are public to each other, so a sender
/// drops a frame this big instead of having its connection cut.
pub(crate) const PUBLIC_FRAME_MAX: usize = 2 << 20;
/// How long a connection that lost a tie-break (see `Conn::retire`) gets to deliver what
/// was already queued on it before it is cut.
const RETIRE_GRACE: Duration = Duration::from_secs(10);
/// Presence tag in `Conn::udp_v4` so `0.0.0.0:0` is distinguishable from `0` (none / IPv6).
pub(super) const UDP_V4_PRESENT: u64 = 1u64 << 48;

pub(super) fn pack_udp_v4(addr: Option<SocketAddr>) -> u64 {
    match addr {
        Some(SocketAddr::V4(v4)) => {
            UDP_V4_PRESENT | (u64::from(u32::from(*v4.ip())) << 16) | u64::from(v4.port())
        }
        _ => 0,
    }
}

pub(super) fn unpack_udp_v4(raw: u64) -> Option<SocketAddr> {
    if raw == 0 {
        return None;
    }
    let ip = Ipv4Addr::from((raw >> 16) as u32);
    let port = raw as u16;
    Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
}

const UDP_KIND_NONE: u8 = 0;
const UDP_KIND_V4: u8 = 1;
const UDP_KIND_V6: u8 = 2;
const UDP_KIND_FALLBACK: u8 = 3;

/// Lock-free cache for `Conn::udp` covering unset, IPv4, and unscoped IPv6 addresses.
/// Scoped/flow-labeled IPv6 addresses set `UDP_KIND_FALLBACK` and read through `Conn::udp`.
/// IPv6 writes use a `SeqCst` SeqLock begin barrier matching `protocol::shm::SeqLock`.
#[derive(Default)]
pub(super) struct UdpAddrCache {
    kind: AtomicU8,
    v4: AtomicU64,
    v6_seq: AtomicU32,
    v6_lo: AtomicU64,
    v6_hi: AtomicU64,
    v6_port: AtomicU32,
}

impl UdpAddrCache {
    pub(super) fn new(addr: Option<SocketAddr>) -> Self {
        let cache = Self::default();
        cache.store(addr);
        cache
    }

    pub(super) fn store(&self, addr: Option<SocketAddr>) {
        match addr {
            None => {
                self.v4.store(0, Ordering::Release);
                self.kind.store(UDP_KIND_NONE, Ordering::Release);
            }
            Some(SocketAddr::V4(v4)) => {
                self.v4
                    .store(pack_udp_v4(Some(SocketAddr::V4(v4))), Ordering::Release);
                self.kind.store(UDP_KIND_V4, Ordering::Release);
            }
            Some(SocketAddr::V6(v6)) if v6.flowinfo() == 0 && v6.scope_id() == 0 => {
                let mut seq = self.v6_seq.load(Ordering::Relaxed);
                if seq & 1 != 0 {
                    seq = seq.wrapping_add(1);
                }
                let odd = seq.wrapping_add(1);
                let even = odd.wrapping_add(1);
                let octets = v6.ip().octets();
                let lo = u64::from_ne_bytes(
                    octets
                        .get(..8)
                        .and_then(|s| s.try_into().ok())
                        .unwrap_or([0; 8]),
                );
                let hi = u64::from_ne_bytes(
                    octets
                        .get(8..16)
                        .and_then(|s| s.try_into().ok())
                        .unwrap_or([0; 8]),
                );
                self.v6_seq.store(odd, Ordering::SeqCst);
                fence(Ordering::SeqCst);
                self.v6_lo.store(lo, Ordering::Relaxed);
                self.v6_hi.store(hi, Ordering::Relaxed);
                self.v6_port.store(u32::from(v6.port()), Ordering::Relaxed);
                self.v6_seq.store(even, Ordering::Release);
                self.kind.store(UDP_KIND_V6, Ordering::Release);
            }
            Some(SocketAddr::V6(_)) => {
                self.kind.store(UDP_KIND_FALLBACK, Ordering::Release);
            }
        }
    }

    /// Returns `Some(addr)` when resolved lock-free, or `None` to fall back to `Conn::udp`.
    pub(super) fn load(&self) -> Option<Option<SocketAddr>> {
        match self.kind.load(Ordering::Acquire) {
            UDP_KIND_NONE => Some(None),
            UDP_KIND_V4 => Some(unpack_udp_v4(self.v4.load(Ordering::Acquire))),
            UDP_KIND_V6 => {
                let s1 = self.v6_seq.load(Ordering::Acquire);
                if s1 & 1 != 0 {
                    return None;
                }
                let lo = self.v6_lo.load(Ordering::Relaxed);
                let hi = self.v6_hi.load(Ordering::Relaxed);
                let port = self.v6_port.load(Ordering::Relaxed) as u16;
                fence(Ordering::Acquire);
                let s2 = self.v6_seq.load(Ordering::Relaxed);
                if s1 != s2 {
                    return None;
                }
                let mut octets = [0u8; 16];
                if let Some(dst) = octets.get_mut(..8) {
                    dst.copy_from_slice(&lo.to_ne_bytes());
                }
                if let Some(dst) = octets.get_mut(8..16) {
                    dst.copy_from_slice(&hi.to_ne_bytes());
                }
                Some(Some(SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::from(octets),
                    port,
                    0,
                    0,
                ))))
            }
            _ => None,
        }
    }
}

pub(super) type DgramTx = Arc<dyn Fn(&[u8]) + Send + Sync>;

pub struct Conn {
    pub peer: PeerId,
    /// The side that dialed. Used to pick one connection when both dial at once.
    pub initiator: PeerId,
    pub addr: SocketAddr,
    /// The peer's identity key, which its id is the hash of (proved in the handshake).
    pub key: [u8; 32],
    /// The game key the peer advertised (and proved) in its Hello.
    pub game: String,
    /// The numbers the two sides made up for this connection's handshake: (ours,
    /// theirs). They name this one connection to the peer (see `lan::relay`).
    pub nonces: ([u8; 16], [u8; 16]),
    pub(super) tx: Mutex<Option<Sender<WireFrame>>>,
    pub(super) stream: TransportHandle,
    pub(super) local: PeerId,
    pub(super) data: Arc<UdpSocket>,
    /// Direct in-process datagram sender for internet tunnel connections (bypasses loopback UDP).
    pub(super) dgram_tx: Option<DgramTx>,
    /// Where the peer's data socket is: from its Hello, then from its pings.
    pub(super) udp: Mutex<Option<SocketAddr>>,
    /// Lock-free cache for `udp` (unset, IPv4, and unscoped IPv6; scoped IPv6 falls back).
    pub(super) udp_cache: UdpAddrCache,
    /// Where its Hello said, for peers on this PC (see `elsewhere`).
    pub(super) udp_said: Option<SocketAddr>,
    /// The peer answered a ping: datagrams reach it.
    pub(super) udp_ok: AtomicBool,
    pub(super) pings: AtomicU32,
    /// Lost a tie-break to another connection to the same peer (see `retire`).
    pub(super) retired: AtomicBool,
    /// When the handshake finished.
    pub(crate) since: Instant,
    /// Random per connection: stamps our sequenced datagrams.
    pub(super) epoch: u32,
    pub(super) seq: AtomicU32,
    /// The peer's epoch and which of its sequenced datagrams came (see `PeerSeq`).
    pub(super) seq_in: Mutex<PeerSeq>,
    /// The peer echoed our epoch with CAP_SEQ: it takes sequenced datagrams from us.
    pub(super) peer_seq: AtomicBool,
    /// Datagrams dropped as duplicates, too old, or with the wrong epoch.
    pub(crate) dgram_drops: AtomicU64,
    /// Milliseconds since `since` + 1 of the last epoch-mismatch reprobe ping (0 = never).
    pub(super) last_reprobe_ms: AtomicU64,
    /// Bytes queued and not yet written (see SEND_QUEUE_MAX).
    pub(super) queued: Arc<AtomicUsize>,
    /// Cut because the peer stopped reading.
    pub(super) overflowed: AtomicBool,
    /// Ending with a goodbye (`bye`): the writer shuts the connection once the queue
    /// has gone out.
    pub(super) ending: Arc<AtomicBool>,
    /// A public stranger's connection: what we send it goes through the engine's policy
    /// first (addresses in lobby, member and presence attributes and invites become our
    /// stand-in, see `lan::policy`).
    pub(super) scrub: std::sync::OnceLock<Scrub>,
    /// Cached public-tunnel flag set once in `Sink::connected` so inbound messages never
    /// lock `tunnels`.
    pub(super) is_public: AtomicBool,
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

    /// Outbound send queue cap for this connection: four of its maximum frames
    /// (`64 MiB` for friends/LAN, `8 MiB` for public strangers).
    pub(crate) fn send_queue_max(&self) -> usize {
        4 * self.frame_max()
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

    /// Returns the outbound scrub policy for this connection, if any.
    pub(crate) fn scrub(&self) -> Option<Scrub> {
        self.scrub.get().copied()
    }

    /// Replays a kept pre-encoded numbered frame, running outbound scrubbing first if
    /// this connection requires it and the frame is a `Msg::State` (tag 6).
    pub(crate) fn replay_raw(&self, n: u64, frame: &Arc<Vec<u8>>) -> bool {
        if self.scrub.get().is_some()
            && let Some(body) = frame.get(9..)
            && body.first() == Some(&6)
            && let Some(msg) = Msg::decode(body)
        {
            return self.send_numbered(n, &msg);
        }
        self.send_raw(Arc::clone(frame))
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

    /// Shared handle to the outbound queued-byte counter for off-lock backlog polling.
    pub(crate) fn queued_counter(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.queued)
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
        if self.queued.fetch_add(len, Ordering::Relaxed) + len > self.send_queue_max() {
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

    pub(super) fn set_udp(&self, addr: Option<SocketAddr>) {
        let mut guard = self.udp.lock();
        *guard = addr;
        self.udp_cache.store(addr);
    }

    pub(super) fn udp_addr(&self) -> Option<SocketAddr> {
        if let Some(cached) = self.udp_cache.load() {
            return cached;
        }
        *self.udp.lock()
    }

    pub(super) fn send_dgram(&self, bytes: &[u8]) -> bool {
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
        if self.udp_ok.load(Ordering::Acquire) {
            let seq = self.peer_seq.load(Ordering::Acquire);
            let mut buf = [0u8; MAX_DATAGRAM];
            if let Some(pkt) = encode_unreliable_chan(
                self.local,
                seq.then_some(self.epoch),
                socket,
                channel,
                reliable,
                data,
                &mut buf,
            )
            .and_then(|len| buf.get_mut(..len))
            {
                if let Some(tx) = &self.dgram_tx {
                    if seq {
                        set_seq(pkt, self.seq.fetch_add(1, Ordering::Relaxed));
                    }
                    tx(pkt);
                    return;
                }
                if let Some(to) = self.udp_addr() {
                    if seq {
                        set_seq(pkt, self.seq.fetch_add(1, Ordering::Relaxed));
                    }
                    if self.data.send_to(pkt, to).is_ok() {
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
        self.peer_seq.load(Ordering::Acquire)
    }

    /// Whether unreliable data to this peer goes over UDP.
    pub fn udp_ready(&self) -> bool {
        self.udp_ok.load(Ordering::Acquire)
    }

    pub(super) fn ping(&self) {
        let mut pkt = [0u8; PING_MAX_DATAGRAM];
        let len = encode_ping_pong(DGRAM_PING, self.local, Some((self.epoch, None)), &mut pkt);
        if let Some(bytes) = pkt.get(..len) {
            let _ = self.send_dgram(bytes);
        }
    }

    /// Sends a rate-limited UDP ping (at most once per 500 ms) so the peer re-echoes
    /// its current epoch when an established connection sees a mismatched epoch.
    pub(super) fn maybe_reprobe_udp(&self) {
        const REPROBE_EVERY_MS: u64 = 500;
        let now_ms = u64::try_from(self.since.elapsed().as_millis())
            .unwrap_or(u64::MAX - 1)
            .saturating_add(1);
        let prev = self.last_reprobe_ms.load(Ordering::Relaxed);
        if prev != 0 && now_ms.saturating_sub(prev) < REPROBE_EVERY_MS {
            return;
        }
        if self
            .last_reprobe_ms
            .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            self.ping();
        }
    }

    pub fn close(&self) {
        self.tx.lock().take();
        self.stream.shutdown();
    }

    /// Ends the connection for good, after what is queued and a `Msg::Bye`: the peer
    /// drops us at once instead of waiting for us to come back (see `link`).
    pub fn bye(&self) {
        self.send(&Msg::Bye);
        self.ending.store(true, Ordering::Release);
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

    #[cfg(test)]
    pub(crate) fn test_with_channel(
        peer: PeerId,
        local: PeerId,
    ) -> (
        Arc<Self>,
        std::sync::mpsc::Receiver<WireFrame>,
        Arc<AtomicUsize>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel::<WireFrame>();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let stream = std::net::TcpStream::connect(addr).expect("connect loopback");
        let queued = Arc::new(AtomicUsize::new(0));
        let conn = Arc::new(Self {
            peer,
            initiator: local,
            addr,
            key: [0; 32],
            game: String::new(),
            nonces: ([0; 16], [0; 16]),
            tx: Mutex::new(Some(tx)),
            stream: TransportHandle::Tcp(stream),
            local,
            data: Arc::new(UdpSocket::bind("127.0.0.1:0").expect("bind udp")),
            dgram_tx: None,
            udp: Mutex::new(None),
            udp_cache: UdpAddrCache::default(),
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
            last_reprobe_ms: AtomicU64::new(0),
            queued: Arc::clone(&queued),
            overflowed: AtomicBool::new(false),
            ending: Arc::new(AtomicBool::new(false)),
            scrub: OnceLock::new(),
            is_public: AtomicBool::new(false),
        });
        (conn, rx, queued)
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
            let cut = take_due(&mut due, now);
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

/// Pulls all entries whose deadline is `<= now` out of `due`, preserving the
/// remaining entries in order. Returns an empty `Vec` without reallocating or
/// draining `due` when no entry is due yet.
fn take_due<T>(due: &mut Vec<(Instant, T)>, now: Instant) -> Vec<(Instant, T)> {
    if !due.iter().any(|(at, _)| *at <= now) {
        return Vec::new();
    }
    let (cut, keep): (Vec<_>, Vec<_>) = std::mem::take(due)
        .into_iter()
        .partition(|(at, _)| *at <= now);
    *due = keep;
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_due_handles_empty_future_and_mixed() {
        let now = Instant::now();
        let past = now - Duration::from_secs(1);
        let future_1 = now + Duration::from_secs(1);
        let future_2 = now + Duration::from_secs(2);

        let mut empty: Vec<(Instant, u32)> = Vec::new();
        assert!(take_due(&mut empty, now).is_empty());
        assert!(empty.is_empty());

        let mut all_future = vec![(future_1, 1), (future_2, 2)];
        let cut = take_due(&mut all_future, now);
        assert!(cut.is_empty());
        assert_eq!(all_future, vec![(future_1, 1), (future_2, 2)]);

        let mut mixed = vec![(future_1, 1), (past, 2), (now, 3), (future_2, 4)];
        let cut = take_due(&mut mixed, now);
        assert_eq!(cut, vec![(past, 2), (now, 3)]);
        assert_eq!(mixed, vec![(future_1, 1), (future_2, 4)]);
    }

    #[test]
    fn udp_addr_cache_covers_none_v4_v6_and_scoped_fallback() {
        let cache = UdpAddrCache::default();
        assert_eq!(cache.load(), Some(None));

        let v4 = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 1), 1234));
        cache.store(Some(v4));
        assert_eq!(cache.load(), Some(Some(v4)));

        let v6 = SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1),
            5678,
            0,
            0,
        ));
        cache.store(Some(v6));
        assert_eq!(cache.load(), Some(Some(v6)));

        let scoped_v6 = SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1),
            9012,
            0,
            3,
        ));
        cache.store(Some(scoped_v6));
        assert_eq!(cache.load(), None);

        cache.store(None);
        assert_eq!(cache.load(), Some(None));
    }
}
