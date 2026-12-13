//! One tunnel session: the handshake (INIT, COOKIE, CONFIRM), the sealed data packets
//! and the frames inside them (stream segments and acks, mesh datagrams, pings, IPv6
//! addresses, goodbyes), and what a tick or a packet leaves to do (`Act`).

use super::*;

/// The first byte of every tunnel packet. STUN's is below 0x40, the DHT's is 'd'.
pub(super) const MAGIC: u8 = 0xC7;
/// The tunnel's own version, apart from the mesh's.
pub(super) const PROTO: u8 = 1;
pub(super) const T_INIT: u8 = 1;
pub(super) const T_CONFIRM: u8 = 2;
pub(super) const T_DATA: u8 = 3;
/// Public sessions' answer to a first INIT: a cookie, not a session (see COOKIE_FOR).
pub(super) const T_COOKIE: u8 = 4;
pub(super) const HEAD: usize = 3;
pub(super) const INIT_LEN: usize = HEAD + 8 + 48 + 16;
/// An INIT carrying the cookie it was answered with, before its MAC.
pub(super) const INIT_COOKIE_LEN: usize = INIT_LEN + 16;
/// [head][room id][the INIT's blob][cookie]: no bigger than the INIT it answers.
pub(super) const COOKIE_LEN: usize = HEAD + 8 + 48 + 16;
pub(super) const CONFIRM_AD: usize = HEAD + 8 + 48 + 48;
pub(super) const F_SEG: u8 = 1;
pub(super) const F_ACK: u8 = 2;
pub(super) const F_DGRAM: u8 = 3;
pub(super) const F_PING: u8 = 4;
pub(super) const F_PONG: u8 = 5;
pub(super) const F_CLOSE: u8 = 6;
/// After F_CLOSE: the sender is leaving for good (it quit, switched internet play off,
/// or blocked us), not just ending this session. Its mesh peer then leaves at once
/// instead of being waited for (`Host::tunnel_down`).
pub(super) const CLOSE_LEAVING: u8 = 1;
/// What `frames` ends a session with for such a goodbye.
pub(super) const LEAVING: &str = "\0leaving";
/// Our IPv6 addresses (`[n]`, then n × 16-byte address and port, little-endian), sent
/// inside the session in a packet of its own (older peers skip a frame they don't know
/// and the rest of its packet). The peer then tries them: direct IPv6 needs no NAT.
pub(super) const F_ADDRS6: u8 = 7;
/// IPv6 dual stack: the session starts over IPv4 (the DHT and STUN are IPv4) and moves
/// to an IPv6 address the peer sent once a packet from there decrypts.
pub(super) const MAX_ALT: usize = 4;
pub(super) const PROBE_FOR: Duration = Duration::from_secs(20);
pub(super) const PROBE_EVERY: Duration = Duration::from_secs(1);
/// Back to IPv4 when the IPv6 path has been quiet this long (the peer pings every
/// KEEPALIVE when idle).
pub(super) const PATH_QUIET: Duration = Duration::from_secs(12);
pub(super) const ADVERT_EVERY: Duration = Duration::from_secs(60);
/// Plaintext bytes in one data packet, for the stream (datagrams may be bigger).
pub(super) const MAX_PLAIN: usize = 1200;
pub(super) const INIT_EVERY: Duration = Duration::from_millis(250);
pub(super) const INIT_FAST_FOR: Duration = Duration::from_secs(5);
pub(super) const INIT_SLOW: Duration = Duration::from_secs(1);
/// How long an unanswered outbound punch tries the advertised port alone before
/// fanning out to predicted symmetric-NAT ports.
pub(super) const PREDICT_AFTER: Duration = Duration::from_secs(3);
pub(super) const KEEPALIVE: Duration = Duration::from_secs(5);
pub(super) const DEAD_AFTER: Duration = Duration::from_secs(30);
/// Our mesh finished its side of a tunnelled connection (it moved to a better path):
/// the session stays until the peer has everything we sent, this long at most.
pub(super) const FINISH_FOR: Duration = Duration::from_secs(10);
pub(super) const MAX_EARLY: usize = 8 << 20;
pub(super) const PUBLIC_MAX_EARLY: usize = 1 << 20;
pub(super) const PUBLIC_HALF_OPEN: Duration = Duration::from_secs(10);
pub(super) const PUBLIC_PER_KEY: usize = 4;
pub(super) const PUBLIC_HALF_OPEN_PER_IP: usize = 8;
/// ... and in all, whatever addresses they come from (a UDP packet's source is whatever
/// its sender wrote there): half the session table. The other half stays free for
/// finished sessions and for our own punches to players the DHT found, so a flood of
/// first packets from made-up addresses can't keep us from meeting anyone. A player we
/// punch as well gets in through that punch.
pub(super) const PUBLIC_HALF_OPEN_TOTAL: usize = PUBLIC_MAX_SESSIONS / 2;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PeerInfo {
    pub(super) id: PeerId,
    pub(super) game: String,
    pub(super) name: String,
}

impl PeerInfo {
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut b = self.id.0.to_vec();
        for s in [&self.game, &self.name] {
            let s = &s.as_bytes()[..s.len().min(1024)];
            b.extend_from_slice(&(s.len() as u16).to_le_bytes());
            b.extend_from_slice(s);
        }
        b
    }

    pub(super) fn decode(b: &[u8]) -> Option<PeerInfo> {
        let id = PeerId(b.get(..16)?.try_into().ok()?);
        let mut rest = &b[16..];
        let mut strs = Vec::new();
        for _ in 0..2 {
            let len = u16::from_le_bytes(rest.get(..2)?.try_into().ok()?) as usize;
            strs.push(String::from_utf8_lossy(rest.get(2..2 + len)?).into_owned());
            rest = &rest[2 + len..];
        }
        let name = strs.pop()?;
        let game = strs.pop()?;
        Some(PeerInfo { id, game, name })
    }
}

/// What a session is part of: a room (the players given its code; each signs with its own
/// key, `Config::room_key`) or public sessions (anyone who runs the game with them on: a
/// verified key per player, a block list, tighter limits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Room,
    Public,
}

/// Cryptographic handshake progression for an internet [`Session`].
pub(super) enum Handshake {
    /// Waiting for the peer's ephemeral key (no session keys derived yet).
    Init,
    /// Peer ephemeral key received and session keys derived, awaiting authenticated `T_CONFIRM`.
    Derived { peer: [u8; 48], keys: Arc<Keys> },
    /// Handshake authenticated and confirmed.
    Confirmed { peer: [u8; 48], keys: Arc<Keys> },
}

impl Handshake {
    pub(super) fn is_confirmed(&self) -> bool {
        matches!(self, Handshake::Confirmed { .. })
    }

    pub(super) fn peer(&self) -> Option<&[u8; 48]> {
        match self {
            Handshake::Init => None,
            Handshake::Derived { peer, .. } | Handshake::Confirmed { peer, .. } => Some(peer),
        }
    }

    pub(super) fn keys(&self) -> Option<&Keys> {
        match self {
            Handshake::Init => None,
            Handshake::Derived { keys, .. } | Handshake::Confirmed { keys, .. } => {
                Some(keys.as_ref())
            }
        }
    }

    pub(super) fn keys_arc(&self) -> Option<Arc<Keys>> {
        match self {
            Handshake::Init => None,
            Handshake::Derived { keys, .. } | Handshake::Confirmed { keys, .. } => {
                Some(keys.clone())
            }
        }
    }

    pub(super) fn peer_and_keys(&self) -> Option<(&[u8; 48], &Keys)> {
        match self {
            Handshake::Init => None,
            Handshake::Derived { peer, keys } | Handshake::Confirmed { peer, keys } => {
                Some((peer, keys.as_ref()))
            }
        }
    }

    pub(super) fn confirm(&mut self, derived: Option<([u8; 48], Keys)>) {
        if let Some((peer, keys)) = derived {
            *self = Handshake::Confirmed {
                peer,
                keys: Arc::new(keys),
            };
            return;
        }
        match std::mem::replace(self, Handshake::Init) {
            Handshake::Derived { peer, keys } | Handshake::Confirmed { peer, keys } => {
                *self = Handshake::Confirmed { peer, keys };
            }
            Handshake::Init => {}
        }
    }
}

/// Tagged encoding for `SessionTx::path_v4`:
/// - `PATH_V4_DIRECT | (ipv4 << 16) | port`: send directly to this IPv4 address (lock-free).
/// - `PATH_V6_FALLBACK`: send directly to the IPv6 address stored in `path_cold`.
/// - `PATH_RELAYED`: send via UDP relay using `(addr, relay_token)` stored in `path_cold`.
const PATH_V4_DIRECT: u64 = 1u64 << 48;
const PATH_V6_FALLBACK: u64 = 1u64 << 49;
const PATH_RELAYED: u64 = 1u64 << 50;

/// Per-session datagram TX state shared with `bridge`'s `dgram_tx` closure so UDP datagrams
/// allocate a unique AEAD nonce, encrypt, and call `sock.send_to` without acquiring
/// `Shared::sessions`.
pub(super) struct SessionTx {
    /// Shared monotonic packet counter across stream, control, and datagram sends so a
    /// ChaCha20-Poly1305 nonce is never reused under the same session keys.
    counter: AtomicU64,
    /// Session creation instant, used as the epoch for `last_tx_ms`.
    created: Instant,
    /// Milliseconds since `created` of the latest outbound packet on the active path.
    last_tx_ms: AtomicU64,
    /// Lock-free route cache for `Session::path` (direct IPv4, IPv6 fallback, or relayed).
    path_v4: AtomicU64,
    /// Cold-path route storage for IPv6 `path` or relayed `(addr, Some(relay_token))`.
    path_cold: Mutex<(SocketAddr, Option<[u8; 16]>)>,
    /// Set to `true` when the owning `Session` is dropped.
    closed: AtomicBool,
}

impl SessionTx {
    fn new(addr: SocketAddr, created: Instant) -> Self {
        let tx = Self {
            counter: AtomicU64::new(0),
            created,
            last_tx_ms: AtomicU64::new(0),
            path_v4: AtomicU64::new(0),
            path_cold: Mutex::new((addr, None)),
            closed: AtomicBool::new(false),
        };
        tx.sync_route(addr, addr, None);
        tx
    }

    fn sync_route(&self, path: SocketAddr, addr: SocketAddr, relay_token: Option<[u8; 16]>) {
        let relay_tok = (path == addr).then_some(relay_token).flatten();
        let mut cold = self.path_cold.lock();
        *cold = (path, relay_tok);
        let packed = if relay_tok.is_some() {
            PATH_RELAYED
        } else {
            match path {
                SocketAddr::V4(v4) => {
                    PATH_V4_DIRECT | (u64::from(u32::from(*v4.ip())) << 16) | u64::from(v4.port())
                }
                SocketAddr::V6(_) => PATH_V6_FALLBACK,
            }
        };
        self.path_v4.store(packed, Ordering::Release);
    }

    fn route(&self) -> (SocketAddr, Option<[u8; 16]>) {
        let raw = self.path_v4.load(Ordering::Acquire);
        if raw & PATH_V4_DIRECT != 0 {
            let ip = Ipv4Addr::from((raw >> 16) as u32);
            let port = raw as u16;
            return (SocketAddr::V4(SocketAddrV4::new(ip, port)), None);
        }
        *self.path_cold.lock()
    }

    fn next_counter(&self) -> u64 {
        self.counter.fetch_add(1, Ordering::Relaxed)
    }

    fn note_tx(&self, now: Instant) {
        let ms = u64::try_from(now.saturating_duration_since(self.created).as_millis())
            .unwrap_or(u64::MAX);
        self.last_tx_ms.fetch_max(ms, Ordering::Relaxed);
    }

    pub(super) fn send_dgram(&self, keys: &Keys, cx: &mut Ctx, data: &[u8], now: Instant) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let c = self.next_counter();
        let payload_len = data.len().min(u16::MAX as usize);
        let ad = HEAD + 8;
        let plain_len = 3 + payload_len;
        let total = ad + plain_len + 16;
        let (to, relay_tok) = self.route();
        let mut stack = [0u8; 2048];
        if total <= stack.len() {
            stack[..HEAD].copy_from_slice(&head(T_DATA));
            stack[HEAD..ad].copy_from_slice(&c.to_le_bytes());
            stack[ad] = F_DGRAM;
            stack[ad + 1..ad + 3].copy_from_slice(&(payload_len as u16).to_le_bytes());
            stack[ad + 3..ad + 3 + payload_len].copy_from_slice(&data[..payload_len]);
            let n = keys.seal_in_place_slice(c, &mut stack, ad, plain_len);
            cx.send_session(to, relay_tok, &stack[..n]);
        } else {
            let mut p = Vec::with_capacity(total);
            p.extend_from_slice(&head(T_DATA));
            p.extend_from_slice(&c.to_le_bytes());
            p.push(F_DGRAM);
            p.extend_from_slice(&(payload_len as u16).to_le_bytes());
            p.extend_from_slice(&data[..payload_len]);
            keys.seal_in_place(c, &mut p, ad);
            cx.send_session(to, relay_tok, &p);
        }
        self.note_tx(now);
    }
}

/// Owns a session's `SessionTx` handle and marks it closed when the owning `Session` drops.
/// Kept as a dedicated field rather than `impl Drop for Session` so partial moves out of
/// `Session` (such as `old.bridge.into_bridge()`) remain valid.
pub(super) struct SessionTxOwner(Arc<SessionTx>);

impl SessionTxOwner {
    fn new(addr: SocketAddr, created: Instant) -> Self {
        Self(Arc::new(SessionTx::new(addr, created)))
    }

    pub(super) fn handle(&self) -> Arc<SessionTx> {
        self.0.clone()
    }
}

impl std::ops::Deref for SessionTxOwner {
    type Target = SessionTx;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for SessionTxOwner {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::Release);
    }
}

/// Local mesh TCP/UDP bridge lifecycle for an internet [`Session`].
pub(super) enum BridgeState {
    /// No bridge attached; eligible to start connecting at `retry_at`.
    Idle { retry_at: Instant },
    /// Background worker is dialing the local mesh port and attaching.
    Connecting,
    /// Bridge is attached and forwarding bytes.
    Attached(Bridge),
    /// Our mesh hit EOF; draining in-flight stream bytes since `since` before closing.
    Finishing { bridge: Bridge, since: Instant },
}

impl BridgeState {
    pub(super) fn bridge(&self) -> Option<&Bridge> {
        match self {
            BridgeState::Attached(b) | BridgeState::Finishing { bridge: b, .. } => Some(b),
            BridgeState::Idle { .. } | BridgeState::Connecting => None,
        }
    }

    pub(super) fn is_attached(&self) -> bool {
        self.bridge().is_some()
    }

    pub(super) fn take_bridge(&mut self) -> Option<Bridge> {
        let prev = std::mem::replace(
            self,
            BridgeState::Idle {
                retry_at: Instant::now(),
            },
        );
        prev.into_bridge()
    }

    pub(super) fn into_bridge(self) -> Option<Bridge> {
        match self {
            BridgeState::Attached(b) | BridgeState::Finishing { bridge: b, .. } => Some(b),
            BridgeState::Idle { .. } | BridgeState::Connecting => None,
        }
    }

    /// Transitions `Attached` -> `Finishing { since: now }` on mesh EOF, returning the
    /// timestamp when draining began (or `None` if no bridge is attached).
    pub(super) fn mark_finishing(&mut self, now: Instant) -> Option<Instant> {
        match self {
            BridgeState::Finishing { since, .. } => Some(*since),
            BridgeState::Attached(_) => {
                let BridgeState::Attached(bridge) =
                    std::mem::replace(self, BridgeState::Connecting)
                else {
                    unreachable!()
                };
                *self = BridgeState::Finishing { bridge, since: now };
                Some(now)
            }
            BridgeState::Idle { .. } | BridgeState::Connecting => None,
        }
    }
}

/// Per-session lock and stream-backpressure condvar. Stored behind `Arc<SessionSlot>` in
/// `Shared::sessions` and directly on `DirectWriter` so stream writes, RX AEAD/stream
/// handling, and per-session ticks only lock the session they touch.
pub(super) struct SessionSlot {
    pub(super) inner: Mutex<Session>,
    /// Signalled when this session's stream may have room again (acks, ticks) or when the
    /// session is removed/stopped.
    pub(super) drained: Condvar,
    /// Number of `DirectWriter` threads currently waiting on `drained` (updated under `inner`).
    pub(super) drain_waiters: AtomicUsize,
}

impl SessionSlot {
    pub(super) fn new(session: Session) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(session),
            drained: Condvar::new(),
            drain_waiters: AtomicUsize::new(0),
        })
    }

    /// Unconditionally wakes any `DirectWriter` waiting on this session (used on removal/stop).
    pub(super) fn notify_all(&self) {
        self.drained.notify_all();
    }
}

pub(super) struct Session {
    pub(super) mode: Mode,
    pub(super) addr: SocketAddr,
    pub(super) epoch: u64,
    /// Set to `true` once this session has been evicted, closed, or stopped so a
    /// `DirectWriter` holding the `Arc<SessionSlot>` directly stops writing immediately.
    pub(super) removed: bool,
    pub(super) eph: Ephemeral,
    pub(super) handshake: Handshake,
    pub(super) info: Option<PeerInfo>,
    pub(super) tx_state: SessionTxOwner,
    pub(super) replay: Replay,
    pub(super) stream: Stream,
    pub(super) created: Instant,
    pub(super) last_rx: Instant,
    pub(super) last_tx: Instant,
    pub(super) last_init: Option<Instant>,
    pub(super) last_confirm: Option<Instant>,
    pub(super) filter: HelloRewriter,
    pub(super) early: Vec<u8>,
    pub(super) bridge: BridgeState,
    pub(super) rtt: Option<Duration>,
    /// The peer started it (it sent the first INIT we saw).
    pub(super) inbound: bool,
    /// The cookie the peer answered our INIT with (public sessions), sent in each INIT
    /// after it.
    pub(super) cookie: Option<[u8; 16]>,
    /// Public sessions: the player's verified key and its fingerprint.
    pub(super) key: Option<[u8; public::KEY_LEN]>,
    pub(super) fp: Option<String>,
    /// Where data goes: `addr`, or one of `alt` once a packet from it decrypted.
    pub(super) path: SocketAddr,
    /// The last packet that came in on `path`.
    pub(super) path_rx: Instant,
    /// The peer's IPv6 addresses (F_ADDRS6), checked.
    pub(super) alt: Vec<SocketAddr>,
    /// Incremented whenever `alt` changes so `Shared::alt_sessions` can be synced after
    /// releasing `SessionSlot::inner`.
    pub(super) alt_gen: u64,
    pub(super) probe_until: Option<Instant>,
    pub(super) next_probe: Instant,
    pub(super) next_advert: Instant,
    /// Keeps the IPv4 path (and its NAT mapping) open while on IPv6.
    pub(super) v4_ping: Instant,
    /// How long it punches before giving up, while unanswered.
    pub(super) punch_for: Duration,
    /// Predicted symmetric-NAT ports to probe once direct punching stalls.
    pub(super) punch_alts: Vec<SocketAddr>,
    /// Whether we already populated `punch_alts` for this session.
    pub(super) punch_fanned: bool,
    /// When `Some(dst_token)`, packets for this session are forwarded through the
    /// configured UDP relay (`Ctx::relay`) instead of sent directly.
    pub(super) relay_token: Option<[u8; 16]>,
    /// Reusable scratch buffer for `Stream::poll_into` during `Session::flush`.
    pub(super) tx_out: Vec<stream::TxItem>,
    /// Reusable TX buffer for oversized (>2048 B) datagrams or frames.
    pub(super) tx_scratch: Vec<u8>,
}

/// What a tick or a packet leaves to do once the sessions are unlocked.
pub(super) enum Act {
    Bridge(SocketAddr, u64, PeerId),
    /// An authenticated mesh datagram from a bridged peer, backed by `ActBuf::dgram_bytes`
    /// and delivered after unlocking `sessions`.
    Dgram(SocketAddr, std::ops::Range<usize>),
    /// A session's bridge goes; whether its peer said it's leaving for good.
    Gone(Option<Bridge>, bool),
    Log(String),
    /// A session ended: whether it had ever connected.
    Ended(SocketAddr, bool),
    /// A handshake with this address finished: it's live (see Cand::answered).
    Heard(SocketAddr),
    Ban(SocketAddr),
    /// A public player's key to remember (`public::Pins::remember`, which writes a file).
    RememberPin(PeerId, [u8; public::KEY_LEN]),
}

/// Reusable post-lock action buffer shared across receive/tick iterations so steady-state
/// `F_DGRAM` dispatch does zero per-datagram heap allocations.
#[derive(Default)]
pub(super) struct ActBuf {
    pub(super) acts: Vec<Act>,
    pub(super) dgram_bytes: Vec<u8>,
}

impl ActBuf {
    pub(super) fn push(&mut self, act: Act) {
        self.acts.push(act);
    }

    pub(super) fn push_dgram(&mut self, mesh: SocketAddr, data: &[u8]) {
        let start = self.dgram_bytes.len();
        self.dgram_bytes.extend_from_slice(data);
        self.acts
            .push(Act::Dgram(mesh, start..self.dgram_bytes.len()));
    }

    pub(super) fn clear_bytes(&mut self) {
        self.dgram_bytes.clear();
        if self.dgram_bytes.capacity() > 256 * 1024 {
            self.dgram_bytes.shrink_to(64 * 1024);
        }
    }
}

/// Reusable TX batch queue for outgoing tunnel datagrams so burst paths (stream flushes,
/// multi-session ticks, RX batch responses, NAT port fan-out) accumulate encrypted packets
/// with zero steady-state heap allocations and flush in a single `send_batch` per socket.
#[derive(Default)]
pub(super) struct TxBatch {
    bytes: Vec<u8>,
    v4: Vec<(std::ops::Range<usize>, SocketAddr)>,
    v6: Vec<(std::ops::Range<usize>, SocketAddr)>,
}

impl TxBatch {
    pub(super) fn push(&mut self, to: SocketAddr, data: &[u8]) {
        let start = self.bytes.len();
        self.bytes.extend_from_slice(data);
        let range = start..self.bytes.len();
        if to.is_ipv6() {
            self.v6.push((range, to));
        } else {
            self.v4.push((range, to));
        }
    }

    fn flush_queue(
        sock: &UdpSocket,
        bytes: &[u8],
        queue: &mut Vec<(std::ops::Range<usize>, SocketAddr)>,
    ) {
        if queue.is_empty() {
            return;
        }
        const CHUNK: usize = 64;
        let dummy = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
        let mut batch: [(&[u8], SocketAddr); CHUNK] = [(&[], dummy); CHUNK];
        for chunk in queue.chunks(CHUNK) {
            for (i, (range, dst)) in chunk.iter().enumerate() {
                batch[i] = (&bytes[range.clone()], *dst);
            }
            crate::sys::send_batch(sock, &batch[..chunk.len()]);
        }
        queue.clear();
    }

    pub(super) fn flush(&mut self, sock: &UdpSocket, sock6: Option<&UdpSocket>) {
        Self::flush_queue(sock, &self.bytes, &mut self.v4);
        if let Some(s6) = sock6 {
            Self::flush_queue(s6, &self.bytes, &mut self.v6);
        } else {
            self.v6.clear();
        }
        self.bytes.clear();
        if self.bytes.capacity() > 256 * 1024 {
            self.bytes.shrink_to(64 * 1024);
        }
        if self.v4.capacity() > 512 {
            self.v4.shrink_to(128);
        }
        if self.v6.capacity() > 512 {
            self.v6.shrink_to(128);
        }
    }
}

pub(super) struct Ctx<'a> {
    pub(super) sock: &'a UdpSocket,
    pub(super) sock6: Option<&'a UdpSocket>,
    pub(super) allow_private: bool,
    pub(super) room_id: [u8; 8],
    /// Borrowed, not copied: key material lives in one place (Shared), wiped on drop.
    pub(super) init_key: &'a [u8; 32],
    pub(super) psk: &'a [u8; 32],
    pub(super) me: &'a PeerInfo,
    #[cfg(any(test, feature = "test-util"))]
    pub(super) loss: u8,
    /// Our key, which signs our CONFIRMs (the public one, or the room's).
    pub(super) signer: Option<&'a public::IdentityKey>,
    /// Configured UDP relay: `(relay_addr, room_tag, my_token)`.
    pub(super) relay: Option<(SocketAddr, [u8; 16], [u8; 16])>,
    /// Optional TX batch queue; when `Some`, outgoing packets accumulate here and are
    /// flushed after releasing `Shared::sessions`.
    pub(super) tx: Option<&'a mut TxBatch>,
}

impl Ctx<'_> {
    pub(super) fn send(&mut self, to: SocketAddr, d: &[u8]) {
        #[cfg(any(test, feature = "test-util"))]
        if self.loss > 0 && crypto::random_array::<1>()[0] as u32 * 100 / 256 < self.loss as u32 {
            return;
        }
        if to.is_ipv6() && self.sock6.is_none() {
            return;
        }
        if let Some(tx) = &mut self.tx {
            tx.push(to, d);
            return;
        }
        let sock = if to.is_ipv6() {
            self.sock6.unwrap()
        } else {
            self.sock
        };
        let _ = sock.send_to(d, to);
    }

    pub(super) fn send_session(&mut self, to: SocketAddr, relay_token: Option<[u8; 16]>, d: &[u8]) {
        if let (Some(dst), Some((r_addr, r_tag, src))) = (relay_token, self.relay) {
            let mut pkt = [0u8; relay::MAX_RELAY_PACKET];
            if let Some(n) = relay::encode_forward_into(&r_tag, &src, &dst, d, &mut pkt) {
                self.send(r_addr, &pkt[..n]);
            }
            return;
        }
        self.send(to, d);
    }
}

/// An IPv6 address worth trying: global unicast (no Teredo or documentation range), or
/// loopback and unique-local in tests.
pub(super) fn usable_v6(a: SocketAddr, allow_private: bool) -> bool {
    let SocketAddr::V6(v) = a else { return false };
    if v.port() == 0 {
        return false;
    }
    let ip = *v.ip();
    let s = ip.segments();
    let global = s[0] & 0xe000 == 0x2000 && !(s[0] == 0x2001 && (s[1] == 0 || s[1] == 0xdb8));
    global || (allow_private && (ip.is_loopback() || s[0] & 0xfe00 == 0xfc00))
}

pub(super) fn addrs6_frame(own: &[SocketAddr]) -> Vec<u8> {
    let own: Vec<&SocketAddr> = own.iter().filter(|a| a.is_ipv6()).take(MAX_ALT).collect();
    let mut f = vec![F_ADDRS6, own.len() as u8];
    for a in own {
        if let SocketAddr::V6(v) = a {
            f.extend_from_slice(&v.ip().octets());
            f.extend_from_slice(&v.port().to_le_bytes());
        }
    }
    f
}

pub(super) fn ping_frame(s: &Session, now: Instant) -> [u8; 9] {
    let mut ping = [0u8; 9];
    ping[0] = F_PING;
    ping[1..9].copy_from_slice(&(now.duration_since(s.created).as_micros() as u64).to_le_bytes());
    ping
}

pub(super) fn head(t: u8) -> [u8; HEAD] {
    [MAGIC, PROTO, t]
}

impl Session {
    pub(super) fn new(
        addr: SocketAddr,
        epoch: u64,
        now: Instant,
        inbound: bool,
        mode: Mode,
    ) -> Session {
        Session {
            mode,
            addr,
            epoch,
            removed: false,
            eph: Ephemeral::new(),
            handshake: Handshake::Init,
            info: None,
            tx_state: SessionTxOwner::new(addr, now),
            replay: Replay::default(),
            stream: Stream::default(),
            created: now,
            last_rx: now,
            last_tx: now,
            last_init: None,
            last_confirm: None,
            filter: HelloRewriter::default(),
            early: Vec::new(),
            bridge: BridgeState::Idle { retry_at: now },
            rtt: None,
            inbound,
            cookie: None,
            key: None,
            fp: None,
            path: addr,
            path_rx: now,
            alt: Vec::new(),
            alt_gen: 0,
            probe_until: None,
            next_probe: now,
            next_advert: now,
            v4_ping: now,
            punch_for: PUNCH_FOR,
            punch_alts: Vec::new(),
            punch_fanned: false,
            relay_token: None,
            tx_out: Vec::new(),
            tx_scratch: Vec::new(),
        }
    }

    pub(super) fn send_init(&mut self, cx: &mut Ctx, now: Instant) {
        let mut p = head(T_INIT).to_vec();
        p.extend_from_slice(&cx.room_id);
        p.extend_from_slice(&self.eph.blob);
        if let Some(c) = &self.cookie {
            p.extend_from_slice(c);
        }
        let tag = crypto::mac16(cx.init_key, &[&p]);
        p.extend_from_slice(&tag);
        cx.send_session(self.addr, self.relay_token, &p);
        if self.relay_token.is_none() {
            for &alt in &self.punch_alts {
                cx.send(alt, &p);
            }
        }
        self.last_init = Some(now);
    }

    pub(super) fn send_confirm(&mut self, cx: &mut Ctx, now: Instant) {
        let Some((peer, keys)) = self.handshake.peer_and_keys() else {
            return;
        };
        let mut p = head(T_CONFIRM).to_vec();
        p.extend_from_slice(&cx.room_id);
        p.extend_from_slice(&self.eph.blob);
        p.extend_from_slice(peer);
        let body = match cx.signer {
            Some(k) => public::advert(k, &cx.room_id, &self.eph.blob, peer, &cx.me.encode()),
            None => cx.me.encode(),
        };
        let sealed = keys.seal(crypto::CONFIRM_COUNTER, &p, &body);
        p.extend_from_slice(&sealed);
        cx.send_session(self.addr, self.relay_token, &p);
        self.last_confirm = Some(now);
    }

    pub(super) fn set_path(&mut self, path: SocketAddr) {
        self.path = path;
        self.tx_state
            .sync_route(self.path, self.addr, self.relay_token);
    }

    pub(super) fn set_relay_token(&mut self, token: Option<[u8; 16]>) {
        self.relay_token = token;
        self.tx_state
            .sync_route(self.path, self.addr, self.relay_token);
    }

    fn note_tx(&mut self, now: Instant) {
        self.last_tx = now;
        self.tx_state.note_tx(now);
    }

    pub(super) fn last_tx(&self) -> Instant {
        let ms = self.tx_state.last_tx_ms.load(Ordering::Relaxed);
        let from_tx = self.created + Duration::from_millis(ms);
        self.last_tx.max(from_tx)
    }

    pub(super) fn set_peer(&mut self, cx: &Ctx, blob: [u8; 48]) -> bool {
        match Keys::derive(cx.psk, &self.eph, &blob) {
            Some(k) => {
                self.handshake = Handshake::Derived {
                    peer: blob,
                    keys: Arc::new(k),
                };
                true
            }
            None => false,
        }
    }

    pub(super) fn send_plain(&mut self, cx: &mut Ctx, plain: &[u8], now: Instant) {
        self.send_plain_to(cx, self.path, plain, now);
    }

    pub(super) fn send_plain_to(
        &mut self,
        cx: &mut Ctx,
        to: SocketAddr,
        plain: &[u8],
        now: Instant,
    ) {
        let Some(keys) = self.handshake.keys() else {
            return;
        };
        let c = self.tx_state.next_counter();
        let relay_tok = if to == self.addr {
            self.relay_token
        } else {
            None
        };
        let ad = HEAD + 8;
        let total = ad + plain.len() + 16;
        let mut stack = [0u8; 2048];
        if total <= stack.len() {
            stack[..HEAD].copy_from_slice(&head(T_DATA));
            stack[HEAD..ad].copy_from_slice(&c.to_le_bytes());
            stack[ad..ad + plain.len()].copy_from_slice(plain);
            let n = keys.seal_in_place_slice(c, &mut stack, ad, plain.len());
            cx.send_session(to, relay_tok, &stack[..n]);
        } else {
            let p = &mut self.tx_scratch;
            p.clear();
            p.reserve(total);
            p.extend_from_slice(&head(T_DATA));
            p.extend_from_slice(&c.to_le_bytes());
            p.extend_from_slice(plain);
            keys.seal_in_place(c, p, ad);
            cx.send_session(to, relay_tok, p);
        }
        // Only what goes the path counts toward its keepalive: probes of other addresses
        // don't keep the path's NAT mapping open.
        if to == self.path {
            self.note_tx(now);
        }
    }

    fn seal_and_send_pkt(&mut self, cx: &mut Ctx, buf: &mut [u8], plain_len: usize, now: Instant) {
        const AD: usize = HEAD + 8;
        let Some(keys) = self.handshake.keys() else {
            return;
        };
        let c = self.tx_state.next_counter();
        buf[..HEAD].copy_from_slice(&head(T_DATA));
        buf[HEAD..AD].copy_from_slice(&c.to_le_bytes());
        let n = keys.seal_in_place_slice(c, buf, AD, plain_len);
        let relay_tok = (self.path == self.addr)
            .then_some(self.relay_token)
            .flatten();
        cx.send_session(self.path, relay_tok, &buf[..n]);
        self.note_tx(now);
    }

    /// Sends the stream's segments and acknowledgements, packed into packets.
    pub(super) fn flush(&mut self, cx: &mut Ctx, now: Instant) {
        self.stream.poll_into(now, &mut self.tx_out);
        if self.tx_out.is_empty() {
            return;
        }
        const AD: usize = HEAD + 8;
        let mut pkt = [0u8; AD + MAX_PLAIN + 16];
        let mut plain_len = 0usize;

        for i in 0..self.tx_out.len() {
            let item = self.tx_out[i];
            let frame_len = match item {
                stream::TxItem::Seg { seq } => {
                    let Some(data) = self.stream.segment_data(seq) else {
                        continue;
                    };
                    7 + data.len()
                }
                stream::TxItem::Ack { .. } => 13,
            };
            if plain_len + frame_len > MAX_PLAIN && plain_len > 0 {
                self.seal_and_send_pkt(cx, &mut pkt, plain_len, now);
                plain_len = 0;
            }
            if frame_len > MAX_PLAIN {
                let mut f = Vec::with_capacity(frame_len);
                match item {
                    stream::TxItem::Seg { seq } => {
                        let Some(data) = self.stream.segment_data(seq) else {
                            continue;
                        };
                        f.push(F_SEG);
                        f.extend_from_slice(&seq.to_le_bytes());
                        f.extend_from_slice(&(data.len() as u16).to_le_bytes());
                        f.extend_from_slice(data);
                    }
                    stream::TxItem::Ack { next, sack } => {
                        f.push(F_ACK);
                        f.extend_from_slice(&next.to_le_bytes());
                        f.extend_from_slice(&sack.to_le_bytes());
                    }
                }
                self.send_plain(cx, &f, now);
                continue;
            }
            let dst = &mut pkt[AD + plain_len..AD + plain_len + frame_len];
            match item {
                stream::TxItem::Seg { seq } => {
                    let Some(data) = self.stream.segment_data(seq) else {
                        continue;
                    };
                    dst[0] = F_SEG;
                    dst[1..5].copy_from_slice(&seq.to_le_bytes());
                    dst[5..7].copy_from_slice(&(data.len() as u16).to_le_bytes());
                    dst[7..].copy_from_slice(data);
                }
                stream::TxItem::Ack { next, sack } => {
                    dst[0] = F_ACK;
                    dst[1..5].copy_from_slice(&next.to_le_bytes());
                    dst[5..13].copy_from_slice(&sack.to_le_bytes());
                }
            }
            plain_len += frame_len;
        }
        if plain_len > 0 {
            self.seal_and_send_pkt(cx, &mut pkt, plain_len, now);
        }
    }

    pub(super) fn send_close(&mut self, cx: &mut Ctx, now: Instant, leaving: bool) {
        let frame: &[u8] = if leaving {
            &[F_CLOSE, CLOSE_LEAVING]
        } else {
            &[F_CLOSE]
        };
        for _ in 0..3 {
            self.send_plain(cx, frame, now);
        }
    }

    /// In-order stream bytes from the peer, for our mesh (or kept until the bridge is up).
    pub(super) fn deliver(&mut self, data: &[u8]) -> Result<(), String> {
        deliver_bytes(
            self.mode,
            self.info.as_ref(),
            &self.bridge,
            &mut self.early,
            &mut self.filter,
            data,
        )
    }

    pub(super) fn status(&self) -> PeerStatus {
        PeerStatus {
            tag: redact::addr(self.addr),
            key: self.fp.clone(),
            id: self.info.as_ref().map(|i| i.id),
            name: self
                .info
                .as_ref()
                .map(|i| i.name.clone())
                .unwrap_or_default(),
            connected: self.handshake.is_confirmed(),
            bridged: self.bridge.is_attached(),
            rtt: self.rtt.or(self.stream.rtt()),
            resent: self.stream.resent,
            ipv6: self.path.is_ipv6(),
            relayed: self.relay_token.is_some(),
        }
    }
}

/// Delivers in-order stream bytes directly from a slice (zero intermediate `Vec<u8>` on the
/// steady-state post-Hello path) into either `early` or the bridge's ring pipe.
fn deliver_bytes(
    mode: Mode,
    info: Option<&PeerInfo>,
    bridge: &BridgeState,
    early: &mut Vec<u8>,
    filter: &mut HelloRewriter,
    data: &[u8],
) -> Result<(), String> {
    if data.is_empty() {
        return Ok(());
    }
    let (Some(b), Some(info)) = (bridge.bridge(), info) else {
        let max = if mode == Mode::Public {
            PUBLIC_MAX_EARLY
        } else {
            MAX_EARLY
        };
        if early.len() + data.len() > max {
            return Err("too much data before the tunnel's mesh connection was up".into());
        }
        early.extend_from_slice(data);
        return Ok(());
    };
    let name = (mode == Mode::Public).then_some(info.name.as_str());
    let rewritten = peer_hello(filter, data, info.id, b.mesh.port(), name)?;
    let out = rewritten.as_deref().unwrap_or(data);
    if !out.is_empty() {
        match b.in_pipe.push_slice(out, crate::mesh::SEND_QUEUE_MAX) {
            Ok(()) => {}
            Err(PushError::Full) => {
                return Err("our mesh stopped taking the peer's data (send queue full)".into());
            }
            Err(PushError::Closed) => {
                // When our mesh already closed gracefully (`eof`), keep draining
                // outbound stream bytes up to `FINISH_FOR` instead of aborting.
                if !b.eof.load(Ordering::Relaxed) {
                    b.closed.store(true, Ordering::Relaxed);
                }
            }
        }
    }
    Ok(())
}

fn prune_alt_sessions_in(
    alts: &mut HashMap<SocketAddr, Vec<(SocketAddr, Arc<SessionSlot>)>>,
    slot: &Arc<SessionSlot>,
) {
    alts.retain(|_, list| {
        list.retain(|(_, cur)| !Arc::ptr_eq(cur, slot));
        !list.is_empty()
    });
}

fn sync_alt_sessions(
    sh: &Shared,
    key: SocketAddr,
    slot: &Arc<SessionSlot>,
    new_alt: &[SocketAddr],
) {
    let mut alts = sh.alt_sessions.write();
    prune_alt_sessions_in(&mut alts, slot);
    for &a in new_alt {
        let list = alts.entry(a).or_default();
        if !list.iter().any(|(_, cur)| Arc::ptr_eq(cur, slot)) {
            list.push((key, slot.clone()));
        }
    }
}

fn prune_alt_sessions(sh: &Shared, slot: &Arc<SessionSlot>) {
    let mut alts = sh.alt_sessions.write();
    prune_alt_sessions_in(&mut alts, slot);
}

fn remove_slot_from_map(sh: &Shared, addr: SocketAddr, slot: &Arc<SessionSlot>) -> bool {
    let removed = {
        let mut ss = sh.sessions.write();
        if ss.get(&addr).is_some_and(|cur| Arc::ptr_eq(cur, slot)) {
            ss.remove(&addr);
            true
        } else {
            false
        }
    };
    prune_alt_sessions(sh, slot);
    removed
}

/// Moves `slot` from `key_addr` to `from` in `sh.sessions` when a predicted-port
/// `T_CONFIRM` migrates an unconfirmed session, then locks `slot` for confirmation.
/// If `slot` was concurrently marked `removed` or confirmed under another address in the
/// window between validation and confirmation, cleans up or restores the map entry so a
/// dead `removed` slot can never leak in `sh.sessions` and `s.addr` never diverges from
/// its map key.
fn lock_migrated_slot<'a>(
    sh: &Shared,
    key_addr: SocketAddr,
    from: SocketAddr,
    slot: &'a Arc<SessionSlot>,
) -> Option<crate::sync::MutexGuard<'a, Session>> {
    if key_addr != from {
        let mut ss = sh.sessions.write();
        if !ss.get(&key_addr).is_some_and(|cur| Arc::ptr_eq(cur, slot)) || ss.contains_key(&from) {
            return None;
        }
        ss.remove(&key_addr);
        ss.insert(from, slot.clone());
    }
    let mut s = slot.inner.lock();
    if s.removed {
        drop(s);
        if key_addr != from {
            remove_slot_from_map(sh, from, slot);
        }
        return None;
    }
    if s.handshake.is_confirmed() {
        let cur_addr = s.addr;
        drop(s);
        if key_addr != from && cur_addr != from {
            let mut ss = sh.sessions.write();
            if ss.get(&from).is_some_and(|cur| Arc::ptr_eq(cur, slot)) {
                ss.remove(&from);
                ss.entry(cur_addr).or_insert_with(|| slot.clone());
            }
        }
        return None;
    }
    if key_addr != from {
        s.addr = from;
        s.set_path(from);
        s.punch_alts.clear();
    }
    Some(s)
}

struct DataPkt<'a> {
    from: SocketAddr,
    c: u64,
    ad: &'a [u8],
    sealed: &'a mut [u8],
    now: Instant,
    require_alt: bool,
}

fn try_handle_data_on_slot(
    sh: &Shared,
    key: SocketAddr,
    slot: &Arc<SessionSlot>,
    pkt: DataPkt<'_>,
    cx: &mut Ctx,
    acts: &mut ActBuf,
) -> bool {
    let mut s = slot.inner.lock();
    if s.removed || !s.handshake.is_confirmed() || !s.replay.fresh(pkt.c) {
        return false;
    }
    if pkt.require_alt && !s.alt.contains(&pkt.from) {
        return false;
    }
    let Some(plain_len) = s
        .handshake
        .keys()
        .and_then(|k| k.open_in_place_slice(pkt.c, pkt.ad, pkt.sealed))
        .map(|p| p.len())
    else {
        return false;
    };
    let plain = &pkt.sealed[..plain_len];
    s.replay.commit(pkt.c);
    s.last_rx = pkt.now;
    if pkt.from == s.path {
        s.path_rx = pkt.now;
    } else if pkt.from != s.addr && !s.path.is_ipv6() {
        // It decrypted, so it's the peer: prefer the direct IPv6 path.
        s.set_path(pkt.from);
        s.path_rx = pkt.now;
        s.probe_until = None;
        acts.push(Act::Log(format!(
            "{}: direct over IPv6 now ({})",
            redact::addr(key),
            redact::addr(pkt.from)
        )));
    }
    let alt_gen_before = s.alt_gen;
    let r = frames(&mut s, cx, plain, pkt.now, acts);
    // Acknowledgements may have opened the window for data waiting, or asked for a
    // resend: sent now, not at the next tick. (An acknowledgement alone waits for
    // the tick, as a delayed one.)
    if r.is_ok() && s.stream.wants_send() {
        s.flush(cx, pkt.now);
    }
    match r {
        Ok(()) => {
            // Sync `alt_sessions` (leaf lock) before dropping `slot.inner` so a concurrent
            // removal or newer `F_ADDRS6` on the other UDP socket cannot race with a stale
            // snapshot and re-insert a dead slot or clobber newer addresses.
            if s.alt_gen != alt_gen_before && !s.removed {
                sync_alt_sessions(sh, key, slot, &s.alt);
            }
            let notify = s.stream.backlog() < stream::MAX_QUEUED
                && slot.drain_waiters.load(Ordering::Relaxed) > 0;
            drop(s);
            if notify {
                slot.drained.notify_all();
            }
        }
        Err(e) => {
            let already_removed = std::mem::replace(&mut s.removed, true);
            let bridge = s.bridge.take_bridge();
            drop(s);
            slot.notify_all();
            if !already_removed {
                remove_slot_from_map(sh, key, slot);
                let leaving = e == LEAVING;
                if !e.is_empty() && !leaving {
                    acts.push(Act::Log(format!("{}: {e}", redact::addr(key))));
                }
                acts.push(Act::Gone(bridge, leaving));
                acts.push(Act::Ended(key, true));
            }
        }
    }
    true
}

pub(super) fn on_packet_into(
    sh: &Arc<Shared>,
    from: SocketAddr,
    d: &mut [u8],
    now: Instant,
    acts: &mut ActBuf,
    tx: &mut TxBatch,
) {
    on_packet_relayed_into(sh, from, d, now, None, acts, tx);
}

#[cfg(test)]
pub(super) fn on_packet(
    sh: &Arc<Shared>,
    from: SocketAddr,
    d: &mut [u8],
    now: Instant,
) -> Vec<Act> {
    let mut acts = ActBuf::default();
    let mut tx = TxBatch::default();
    on_packet_into(sh, from, d, now, &mut acts, &mut tx);
    tx.flush(&sh.sock, sh.sock6.as_ref());
    acts.acts
}

pub(super) fn on_packet_relayed_into(
    sh: &Arc<Shared>,
    from: SocketAddr,
    d: &mut [u8],
    now: Instant,
    relay_token: Option<[u8; 16]>,
    acts: &mut ActBuf,
    tx: &mut TxBatch,
) {
    let mut cx = sh.cx_batched(tx);
    let tag = || redact::addr(from);
    match d[2] {
        T_INIT => {
            let n = d.len();
            if !(n == INIT_LEN || n == INIT_COOKIE_LEN) || d[HEAD..HEAD + 8] != cx.room_id {
                return;
            }
            if !crypto::mac16_ok(cx.init_key, &[&d[..n - 16]], &d[n - 16..]) {
                return;
            }
            let blob: [u8; 48] = d[HEAD + 8..HEAD + 56].try_into().unwrap();
            let existing = sh.sessions.read().get(&from).cloned();
            if sh.mode() == Mode::Public {
                // Anyone can send these: limit what a stranger can make us do.
                if sh.is_blocked_addr(from, now) {
                    return;
                }
                // Nothing is kept for an address until it shows it gets our packets
                // (COOKIE_FOR): it's sent a cookie, and comes back with it.
                if existing.is_none()
                    && !(n == INIT_COOKIE_LEN
                        && sh
                            .cookie_jar
                            .verify(from, &blob, &d[INIT_LEN - 16..INIT_LEN], now))
                {
                    if sh
                        .cookies
                        .lock()
                        .allow(IpAddr::V4(Ipv4Addr::UNSPECIFIED), now)
                    {
                        let mut p = head(T_COOKIE).to_vec();
                        p.extend_from_slice(&cx.room_id);
                        p.extend_from_slice(&blob);
                        p.extend_from_slice(&sh.cookie_jar.make(from, &blob, now));
                        cx.send_session(from, relay_token, &p);
                    }
                    return;
                }
                let fresh = match &existing {
                    Some(slot) => {
                        let s = slot.inner.lock();
                        s.removed || s.handshake.peer() != Some(&blob)
                    }
                    None => true,
                };
                if fresh {
                    if existing.is_none() {
                        // Half-open counts only handshakes it started: our own punches to
                        // its other ports (an earlier run's, found on the DHT) mustn't
                        // lock its live port out.
                        let snapshot: Vec<(SocketAddr, Arc<SessionSlot>)> = sh
                            .sessions
                            .read()
                            .iter()
                            .map(|(a, s)| (*a, s.clone()))
                            .collect();
                        let mut same_ip = 0usize;
                        let mut half_open_ip = 0usize;
                        let mut half_open_total = 0usize;
                        for (a, slot) in &snapshot {
                            let is_same = a.ip() == from.ip();
                            if is_same {
                                same_ip += 1;
                            }
                            let s = slot.inner.lock();
                            if !s.removed && s.inbound && !s.handshake.is_confirmed() {
                                half_open_total += 1;
                                if is_same {
                                    half_open_ip += 1;
                                }
                            }
                        }
                        if same_ip >= PUBLIC_PER_IP
                            || half_open_ip >= PUBLIC_HALF_OPEN_PER_IP
                            || half_open_total >= PUBLIC_HALF_OPEN_TOTAL
                        {
                            return;
                        }
                    }
                    if !sh.limit.lock().allow(from.ip(), now) {
                        return;
                    }
                }
            }
            let slot = if let Some(slot) = existing {
                slot
            } else {
                let is_full = sh.sessions.read().len() >= sh.max_sessions;
                let mut evicted: Option<(SocketAddr, Arc<SessionSlot>)> = None;
                if is_full {
                    // A handshake from a live address beats a punch to one that has
                    // never answered (often a stale DHT find): drop the oldest of those.
                    let snapshot: Vec<(SocketAddr, Arc<SessionSlot>)> = sh
                        .sessions
                        .read()
                        .iter()
                        .map(|(a, s)| (*a, s.clone()))
                        .collect();
                    let mut oldest: Option<(Instant, SocketAddr, Arc<SessionSlot>)> = None;
                    for (a, cand) in snapshot {
                        let s = cand.inner.lock();
                        if !s.removed
                            && !s.inbound
                            && !s.handshake.is_confirmed()
                            && s.handshake.peer().is_none()
                            && oldest.as_ref().is_none_or(|(t, _, _)| s.created < *t)
                        {
                            oldest = Some((s.created, a, cand.clone()));
                        }
                    }
                    match oldest {
                        Some((_, old_addr, old_slot)) => {
                            let still_stale = {
                                let mut s = old_slot.inner.lock();
                                if !s.removed
                                    && !s.inbound
                                    && !s.handshake.is_confirmed()
                                    && s.handshake.peer().is_none()
                                {
                                    s.removed = true;
                                    true
                                } else {
                                    false
                                }
                            };
                            if still_stale {
                                old_slot.notify_all();
                                evicted = Some((old_addr, old_slot));
                            } else {
                                return;
                            }
                        }
                        None => {
                            let mut logged = sh.full_logged.lock();
                            if logged.len() < 1024 && logged.insert(from) {
                                acts.push(Act::Log(format!(
                                    "{} is punching through to us, but all {} sessions are in use: ignored",
                                    tag(),
                                    sh.max_sessions
                                )));
                            }
                            return;
                        }
                    }
                }
                let evicted_slot = {
                    let mut ss = sh.sessions.write();
                    let evicted_slot = if let Some((old_addr, old_slot)) = evicted
                        && ss
                            .get(&old_addr)
                            .is_some_and(|cur| Arc::ptr_eq(cur, &old_slot))
                    {
                        ss.remove(&old_addr);
                        acts.push(Act::Ended(old_addr, false));
                        Some(old_slot)
                    } else {
                        None
                    };
                    let slot = if let Some(cur) = ss.get(&from).cloned() {
                        Some(cur)
                    } else if ss.len() >= sh.max_sessions {
                        None
                    } else {
                        acts.push(Act::Log(format!("{} is punching through to us", tag())));
                        let mut sess = Session::new(from, sh.epoch(), now, true, sh.mode());
                        sess.set_relay_token(relay_token);
                        let new_slot = SessionSlot::new(sess);
                        ss.insert(from, new_slot.clone());
                        Some(new_slot)
                    };
                    (evicted_slot, slot)
                };
                if let Some(old_slot) = evicted_slot.0 {
                    prune_alt_sessions(sh, &old_slot);
                }
                let Some(slot) = evicted_slot.1 else {
                    return;
                };
                slot
            };
            let mut s = slot.inner.lock();
            if s.removed {
                return;
            }
            if s.relay_token.is_none() && relay_token.is_some() {
                s.set_relay_token(relay_token);
            }
            if s.handshake.peer() != Some(&blob) {
                if s.handshake.is_confirmed() {
                    // A first packet proves nothing about who sent it (in public
                    // sessions anyone can make one, and a source address can be made
                    // up), so it doesn't end a session that is alive: only one that has
                    // missed two keepalives, as when the game at the other end was
                    // started again. At 2 s, an idle session could be reset at will.
                    if now.duration_since(s.last_rx) < sh.cfg.replace_quiet {
                        return;
                    }
                    // The peer started over (it lost our session): so do we.
                    s.removed = true;
                    let old_bridge = s.bridge.take_bridge();
                    drop(s);
                    slot.notify_all();
                    acts.push(Act::Log(format!("{} reconnected", tag())));
                    acts.push(Act::Gone(old_bridge, false));
                    let mut sess = Session::new(from, sh.epoch(), now, true, sh.mode());
                    sess.set_relay_token(relay_token);
                    if !sess.set_peer(&cx, blob) {
                        remove_slot_from_map(sh, from, &slot);
                        return;
                    }
                    sess.send_confirm(&mut cx, now);
                    sess.send_init(&mut cx, now);
                    let new_slot = SessionSlot::new(sess);
                    {
                        let mut ss = sh.sessions.write();
                        if !sh.stop.load(Ordering::Relaxed)
                            && ss.get(&from).is_none_or(|cur| Arc::ptr_eq(cur, &slot))
                        {
                            ss.insert(from, new_slot);
                        }
                    }
                    prune_alt_sessions(sh, &slot);
                    return;
                }
                if !s.set_peer(&cx, blob) {
                    return;
                }
            }
            if s.last_confirm
                .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100))
            {
                s.send_confirm(&mut cx, now);
            }
            if !s.handshake.is_confirmed()
                && s.last_init
                    .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100))
            {
                s.send_init(&mut cx, now);
            }
        }
        T_COOKIE => {
            // Our INIT was answered with a cookie: it goes in our INITs from now on.
            if d.len() != COOKIE_LEN || d[HEAD..HEAD + 8] != cx.room_id {
                return;
            }
            let target = &d[HEAD + 8..HEAD + 56];
            let direct = sh.sessions.read().get(&from).cloned();
            let slot = if let Some(slot) = direct {
                slot
            } else {
                let all: Vec<Arc<SessionSlot>> = sh.sessions.read().values().cloned().collect();
                let mut found = None;
                for cand in all {
                    let s = cand.inner.lock();
                    if !s.removed
                        && !s.handshake.is_confirmed()
                        && !s.inbound
                        && s.eph.blob[..] == *target
                        && s.punch_alts.contains(&from)
                    {
                        found = Some(cand.clone());
                        break;
                    }
                }
                let Some(slot) = found else { return };
                slot
            };
            let mut s = slot.inner.lock();
            if s.removed || s.handshake.is_confirmed() || target != &s.eph.blob[..] {
                return;
            }
            s.cookie = Some(d[HEAD + 56..COOKIE_LEN].try_into().unwrap());
            if s.last_init
                .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100))
            {
                s.send_init(&mut cx, now);
            }
        }
        T_CONFIRM => {
            if d.len() < CONFIRM_AD + 16 || d[HEAD..HEAD + 8] != cx.room_id {
                return;
            }
            let sender: [u8; 48] = d[HEAD + 8..HEAD + 56].try_into().unwrap();
            let target: [u8; 48] = d[HEAD + 56..CONFIRM_AD].try_into().unwrap();
            let direct = sh.sessions.read().get(&from).cloned();
            let (key_addr, slot) = if let Some(slot) = direct {
                (from, slot)
            } else {
                let all: Vec<(SocketAddr, Arc<SessionSlot>)> = sh
                    .sessions
                    .read()
                    .iter()
                    .map(|(a, s)| (*a, s.clone()))
                    .collect();
                let mut found = None;
                for (a, cand) in all {
                    let s = cand.inner.lock();
                    if !s.removed
                        && !s.handshake.is_confirmed()
                        && !s.inbound
                        && s.eph.blob == target
                        && s.punch_alts.contains(&from)
                    {
                        found = Some((a, cand.clone()));
                        break;
                    }
                }
                let Some(matched) = found else { return };
                matched
            };
            let ban_session = |slot: &Arc<SessionSlot>, acts: &mut ActBuf| {
                slot.notify_all();
                remove_slot_from_map(sh, key_addr, slot);
                acts.push(Act::Ban(from));
                if key_addr != from {
                    acts.push(Act::Ban(key_addr));
                }
            };
            let (derived, info, key, fp) = {
                let mut s = slot.inner.lock();
                if s.removed
                    || d[HEAD + 56..CONFIRM_AD] != s.eph.blob[..]
                    || s.handshake.is_confirmed()
                {
                    return;
                }
                // Verify the AEAD tag before committing `s.handshake` so a forged
                // CONFIRM cannot poison a half-open session or block stale-punch eviction.
                let (ad, sealed) = d.split_at_mut(CONFIRM_AD);
                let (plain_len, derived) = if s.handshake.peer() == Some(&sender) {
                    let Some(plain) = s
                        .handshake
                        .keys()
                        .and_then(|k| k.open_in_place_slice(crypto::CONFIRM_COUNTER, ad, sealed))
                    else {
                        return;
                    };
                    (plain.len(), None)
                } else {
                    let Some(k) = Keys::derive(cx.psk, &s.eph, &sender) else {
                        return;
                    };
                    let Some(plain) = k.open_in_place_slice(crypto::CONFIRM_COUNTER, ad, sealed)
                    else {
                        return;
                    };
                    (plain.len(), Some(k))
                };
                let plain = &sealed[..plain_len];
                // The body is signed with the player's own key, over both sides' fresh
                // keys, so it can't be replayed or moved to another session.
                let Some((body, signed_by)) =
                    public::open_advert(plain, &cx.room_id, &sender, &s.eph.blob)
                else {
                    if sh.mode() == Mode::Room {
                        // In a room only an older PeerParty sends these: the code is right.
                        s.removed = true;
                        drop(s);
                        ban_session(&slot, acts);
                        acts.push(Act::Log(format!(
                            "{} has the room code but sent an unsigned handshake: an older peerparty? Everyone in the room needs this version",
                            tag()
                        )));
                    }
                    return;
                };
                let Some(mut info) = PeerInfo::decode(body) else {
                    return;
                };
                info.name = public::sanitize_name(&info.name);
                if info.id == cx.me.id || cx.signer.is_some_and(|k| k.public() == signed_by) {
                    s.removed = true;
                    drop(s);
                    ban_session(&slot, acts);
                    acts.push(Act::Log(format!(
                        "{} is ourselves (our own announcement)",
                        tag()
                    )));
                    return;
                }
                // A player's id is its key's hash, in rooms and public sessions alike: the
                // signature just checked is that key's, so nobody passes as another, and
                // nobody can be first to an id that isn't theirs.
                if info.id != PeerId::of_key(&signed_by) {
                    s.removed = true;
                    drop(s);
                    ban_session(&slot, acts);
                    acts.push(Act::Log(format!(
                        "{} ({}) claims to be {}, which isn't its key's id ({}): refused",
                        tag(),
                        info.name,
                        info.id,
                        public::fingerprint(&signed_by)
                    )));
                    return;
                }
                // Only public players are told apart by key elsewhere (status, blocking).
                let key = sh.pubs.as_ref().map(|_| signed_by);
                let fp = key.as_ref().map(public::fingerprint);
                if info.game != cx.me.game {
                    s.removed = true;
                    drop(s);
                    ban_session(&slot, acts);
                    acts.push(Act::Log(format!(
                        "{} ({}) is in this room but plays {}, not {}",
                        tag(),
                        info.name,
                        info.game,
                        cx.me.game
                    )));
                    return;
                }
                if let (Some(p), Some(k), Some(fp)) = (&sh.pubs, &key, &fp) {
                    if p.blocked.is_blocked(fp) {
                        s.removed = true;
                        drop(s);
                        sh.block_addr(from, Some(fp.as_str()), now);
                        if key_addr != from {
                            sh.block_addr(key_addr, Some(fp.as_str()), now);
                        }
                        ban_session(&slot, acts);
                        acts.push(Act::Log(format!(
                            "{} is {fp}, on the block list: ignored",
                            tag()
                        )));
                        return;
                    }
                    let friend = p.friends.is_blocked(fp);
                    if p.friends_only && !friend {
                        s.removed = true;
                        drop(s);
                        ban_session(&slot, acts);
                        acts.push(Act::Log(format!(
                            "{} is {fp}, not on the friends list (friends-only): refused",
                            tag()
                        )));
                        return;
                    }
                    if !friend && !p.pins.knows_key(k) && sh.new_keys_cooling(from.ip(), now) {
                        s.removed = true;
                        drop(s);
                        ban_session(&slot, acts);
                        acts.push(Act::Log(format!(
                            "{} is a new key ({fp}) from the address of a player blocked lately: refused for now",
                            tag()
                        )));
                        return;
                    }
                    // Written to the file once the sessions' lock is let go.
                    acts.push(Act::RememberPin(info.id, *k));
                }
                (derived, info, key, fp)
            };
            let others: Vec<(SocketAddr, Arc<SessionSlot>)> = sh
                .sessions
                .read()
                .iter()
                .map(|(a, s)| (*a, s.clone()))
                .collect();
            if let (Some(_), Some(fp_str)) = (&sh.pubs, fp.as_deref()) {
                let mut same_key = 0usize;
                for (_, other_slot) in &others {
                    if Arc::ptr_eq(other_slot, &slot) {
                        continue;
                    }
                    let o = other_slot.inner.lock();
                    if !o.removed && o.handshake.is_confirmed() && o.fp.as_deref() == Some(fp_str) {
                        same_key += 1;
                    }
                }
                if same_key >= PUBLIC_PER_KEY {
                    slot.inner.lock().removed = true;
                    slot.notify_all();
                    remove_slot_from_map(sh, key_addr, &slot);
                    acts.push(Act::Log(format!(
                        "{} is {fp_str} again: {PUBLIC_PER_KEY} sessions with that key already, refused",
                        tag()
                    )));
                    acts.push(Act::Ended(key_addr, false));
                    return;
                }
            }
            let mut dup: Option<(SocketAddr, Arc<SessionSlot>, Duration)> = None;
            for (other_addr, other_slot) in &others {
                if Arc::ptr_eq(other_slot, &slot) || *other_addr == from {
                    continue;
                }
                let o = other_slot.inner.lock();
                if !o.removed
                    && o.addr != from
                    && o.handshake.is_confirmed()
                    && o.info.as_ref().is_some_and(|i| i.id == info.id)
                {
                    dup = Some((o.addr, other_slot.clone(), now.duration_since(o.last_rx)));
                    break;
                }
            }
            if let Some((old, old_slot, quiet)) = dup {
                let at = redact::addr(old);
                if quiet < sh.cfg.replace_quiet {
                    // Already up at another of its addresses, and that one is alive: keep it.
                    // This address counts as one that didn't answer, so discovery backs off
                    // it (and lets a found one go) instead of a handshake every 2 s.
                    slot.inner.lock().removed = true;
                    slot.notify_all();
                    remove_slot_from_map(sh, key_addr, &slot);
                    acts.push(Act::Log(format!(
                        "{} is {} again (already connected at {at})",
                        tag(),
                        info.name
                    )));
                    acts.push(Act::Ended(key_addr, false));
                    return;
                }
                // The old session went quiet: the peer started over (a restarted game).
                let old_bridge = {
                    let mut o = old_slot.inner.lock();
                    if std::mem::replace(&mut o.removed, true) {
                        None
                    } else {
                        Some(o.bridge.take_bridge())
                    }
                };
                old_slot.notify_all();
                if let Some(bridge) = old_bridge {
                    remove_slot_from_map(sh, old, &old_slot);
                    acts.push(Act::Log(format!(
                        "{} is {} again; its old session at {at} has been quiet for {}s: replaced",
                        tag(),
                        info.name,
                        quiet.as_secs()
                    )));
                    acts.push(Act::Gone(bridge, false));
                    acts.push(Act::Ended(old, true));
                }
            }
            let Some(mut s) = lock_migrated_slot(sh, key_addr, from, &slot) else {
                return;
            };
            s.handshake.confirm(derived.map(|k| (sender, k)));
            s.last_rx = now;
            // Only now, with the handshake finished: an init alone proves nothing (a
            // public one can come from anyone, from any source address).
            acts.push(Act::Heard(from));
            match &fp {
                Some(fp) => acts.push(Act::Log(format!(
                    "connected to public player {} ({}, key {fp}) at {}",
                    info.name,
                    info.id,
                    tag()
                ))),
                None => acts.push(Act::Log(format!(
                    "connected to {} ({}) at {}",
                    info.name,
                    info.id,
                    tag()
                ))),
            }
            s.info = Some(info);
            s.key = key;
            s.fp = fp;
            s.send_confirm(&mut cx, now);
        }
        T_DATA => {
            if d.len() < HEAD + 8 + 16 {
                return;
            }
            let c = u64::from_le_bytes(d[HEAD..HEAD + 8].try_into().unwrap());
            if c == crypto::CONFIRM_COUNTER {
                return;
            }
            // From the session's own address, or from an IPv6 address its peer sent us.
            let (ad, sealed) = d.split_at_mut(HEAD + 8);
            let direct = sh.sessions.read().get(&from).cloned();
            if let Some(slot) = direct {
                let pkt = DataPkt {
                    from,
                    c,
                    ad,
                    sealed,
                    now,
                    require_alt: false,
                };
                try_handle_data_on_slot(sh, from, &slot, pkt, &mut cx, acts);
            } else if from.is_ipv6() {
                // Drop the read guard before `try_handle_data_on_slot`, which may write
                // `alt_sessions` on `F_ADDRS6` or session removal.
                let hits = sh.alt_sessions.read().get(&from).cloned();
                if let Some(hits) = hits {
                    for (k, slot) in hits {
                        let pkt = DataPkt {
                            from,
                            c,
                            ad,
                            sealed,
                            now,
                            require_alt: true,
                        };
                        if try_handle_data_on_slot(sh, k, &slot, pkt, &mut cx, acts) {
                            break;
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Handles a data packet's frames. `Err` ends the session (an empty one: a goodbye).
pub(super) fn frames(
    s: &mut Session,
    cx: &mut Ctx,
    mut p: &[u8],
    now: Instant,
    acts: &mut ActBuf,
) -> Result<(), String> {
    // One pong per packet: a packet of nothing but pings would otherwise be thousands
    // of packets back, sealed and sent one by one under the sessions' lock.
    let mut ponged = false;
    while let Some(&f) = p.first() {
        p = &p[1..];
        match f {
            F_SEG => {
                let (Some(seq), Some(len)) = (p.get(..4), p.get(4..6)) else {
                    return Err("bad segment".into());
                };
                let seq = u32::from_le_bytes(seq.try_into().unwrap());
                let len = u16::from_le_bytes(len.try_into().unwrap()) as usize;
                if len > stream::MAX_SEG_IN {
                    return Err("a segment bigger than any peerparty sends".into());
                }
                let data = p.get(6..6 + len).ok_or("bad segment")?;
                p = &p[6 + len..];
                let mode = s.mode;
                let info = s.info.as_ref();
                let bridge = &s.bridge;
                let early = &mut s.early;
                let filter = &mut s.filter;
                s.stream.on_segment_with(seq, data, |chunk| {
                    deliver_bytes(mode, info, bridge, early, filter, chunk)
                })?;
            }
            F_ACK => {
                let a = p.get(..12).ok_or("bad ack")?;
                let next = u32::from_le_bytes(a[..4].try_into().unwrap());
                let sack = u64::from_le_bytes(a[4..].try_into().unwrap());
                p = &p[12..];
                s.stream.on_ack(next, sack, now);
            }
            F_DGRAM => {
                let len = u16::from_le_bytes(p.get(..2).ok_or("bad datagram")?.try_into().unwrap())
                    as usize;
                let data = p.get(2..2 + len).ok_or("bad datagram")?;
                p = &p[2 + len..];
                // A mesh datagram names its sender, and our mesh takes it at its word
                // for this tunnel connection. Here is where it is known who sent it: the
                // player this session was proved to be, and no other.
                if s.info
                    .as_ref()
                    .is_none_or(|i| !crate::mesh::datagram_is_from(data, i.id))
                {
                    continue;
                }
                if let Some(b) = s.bridge.bridge() {
                    acts.push_dgram(b.mesh, data);
                }
            }
            F_PING => {
                let t = p.get(..8).ok_or("bad ping")?;
                p = &p[8..];
                if !std::mem::replace(&mut ponged, true) {
                    let mut pong = [0u8; 9];
                    pong[0] = F_PONG;
                    pong[1..9].copy_from_slice(t);
                    s.send_plain(cx, &pong, now);
                }
            }
            F_PONG => {
                let t = u64::from_le_bytes(p.get(..8).ok_or("bad pong")?.try_into().unwrap());
                p = &p[8..];
                let sent = Duration::from_micros(t);
                s.rtt = now.duration_since(s.created).checked_sub(sent);
            }
            F_ADDRS6 => {
                let n = *p.first().ok_or("bad addresses")? as usize;
                let body = p.get(1..1 + n * 18).ok_or("bad addresses")?;
                p = &p[1 + n * 18..];
                if cx.sock6.is_some() {
                    let new_alt: Vec<SocketAddr> = body
                        .as_chunks::<18>()
                        .0
                        .iter()
                        .map(|c| {
                            SocketAddr::from((
                                Ipv6Addr::from(<[u8; 16]>::try_from(&c[..16]).unwrap()),
                                u16::from_le_bytes([c[16], c[17]]),
                            ))
                        })
                        .filter(|a| usable_v6(*a, cx.allow_private))
                        .take(MAX_ALT)
                        .collect();
                    if new_alt != s.alt {
                        s.alt = new_alt;
                        s.alt_gen = s.alt_gen.wrapping_add(1);
                    }
                    if s.path != s.addr && !s.alt.contains(&s.path) {
                        s.set_path(s.addr);
                    }
                    if s.path == s.addr && !s.alt.is_empty() {
                        s.probe_until = Some(now + PROBE_FOR);
                        s.next_probe = now;
                    }
                }
            }
            F_CLOSE => {
                return Err(if p.first() == Some(&CLOSE_LEAVING) {
                    LEAVING.into()
                } else {
                    String::new()
                });
            }
            _ => return Ok(()), // a newer frame: skip the rest
        }
    }
    Ok(())
}

pub(super) fn tick_sessions_into(
    sh: &Arc<Shared>,
    now: Instant,
    acts: &mut ActBuf,
    tx: &mut TxBatch,
) {
    let mut cx = sh.cx_batched(tx);
    let entries: Vec<(SocketAddr, Arc<SessionSlot>)> = sh
        .sessions
        .read()
        .iter()
        .map(|(a, s)| (*a, s.clone()))
        .collect();
    type RemovedSession = (SocketAddr, Arc<SessionSlot>, Option<Bridge>, bool, String);
    let mut remove: Vec<RemovedSession> = Vec::new();
    let mut own6: Option<Vec<SocketAddr>> = None;
    for (_, slot) in entries {
        let mut s = slot.inner.lock();
        if s.removed {
            continue;
        }
        if !s.handshake.is_confirmed() {
            let half_open = sh.mode() == Mode::Public
                && s.inbound
                && now.duration_since(s.created) >= PUBLIC_HALF_OPEN;
            if half_open || now.duration_since(s.created) >= s.punch_for {
                // One-way failures show in the log: they reached us, we never got
                // their confirmation (our packets aren't reaching them), or the other
                // way round.
                let why = if s.inbound {
                    format!(
                        "{} was punching through to us, but the handshake never finished in {}s: our replies aren't reaching them (a one-way path)",
                        redact::addr(s.addr),
                        now.duration_since(s.created).as_secs()
                    )
                } else if s.handshake.peer().is_some() {
                    format!(
                        "{} answered our punch, but the handshake never finished in {}s",
                        redact::addr(s.addr),
                        now.duration_since(s.created).as_secs()
                    )
                } else {
                    String::new()
                };
                s.removed = true;
                let addr = s.addr;
                let bridge = s.bridge.take_bridge();
                drop(s);
                slot.notify_all();
                remove.push((addr, slot, bridge, false, why));
            } else {
                // Fast at first, then once a second: the DHT hands out some junk
                // addresses, and a real peer that starts punching later gets an
                // answer at once anyway (an INIT is answered within 100 ms).
                let every = if now.duration_since(s.created) < INIT_FAST_FOR {
                    INIT_EVERY
                } else {
                    INIT_SLOW
                };
                if !s.punch_fanned
                    && !s.inbound
                    && s.handshake.peer().is_none()
                    && s.relay_token.is_none()
                    && s.addr.is_ipv4()
                    && now.duration_since(s.created) >= PREDICT_AFTER
                {
                    s.punch_fanned = true;
                    s.punch_alts = Nat::predict_ports(s.addr.port(), sh.nat_stride(), 8)
                        .into_iter()
                        .map(|p| SocketAddr::new(s.addr.ip(), p))
                        .collect();
                }
                if s.last_init.is_none_or(|t| now.duration_since(t) >= every) {
                    s.send_init(&mut cx, now);
                }
            }
            continue;
        }
        if now.duration_since(s.last_rx) >= DEAD_AFTER {
            s.removed = true;
            let addr = s.addr;
            let bridge = s.bridge.take_bridge();
            drop(s);
            slot.notify_all();
            remove.push((
                addr,
                slot,
                bridge,
                true,
                format!(
                    "{} went quiet for {}s: dropped",
                    redact::addr(addr),
                    DEAD_AFTER.as_secs()
                ),
            ));
            continue;
        }
        if s.bridge
            .bridge()
            .is_some_and(|b| b.closed.load(Ordering::Relaxed))
        {
            s.send_close(&mut cx, now, false);
            s.removed = true;
            let addr = s.addr;
            let bridge = s.bridge.take_bridge();
            drop(s);
            slot.notify_all();
            remove.push((
                addr,
                slot,
                bridge,
                true,
                format!("{}: the mesh connection closed", redact::addr(addr)),
            ));
            continue;
        }
        if s.bridge
            .bridge()
            .is_some_and(|b| b.eof.load(Ordering::Relaxed))
        {
            // Our mesh is done with this connection: close once the peer has had all of
            // it (a goodbye straight away could drop the tail still in flight).
            if let Some(since) = s.bridge.mark_finishing(now)
                && (s.stream.idle() || now.duration_since(since) >= FINISH_FOR)
            {
                s.send_close(&mut cx, now, false);
                s.removed = true;
                let addr = s.addr;
                let bridge = s.bridge.take_bridge();
                drop(s);
                slot.notify_all();
                remove.push((
                    addr,
                    slot,
                    bridge,
                    true,
                    format!("{}: the mesh connection finished", redact::addr(addr)),
                ));
                continue;
            }
        }
        s.flush(&mut cx, now);
        if now.saturating_duration_since(s.last_tx()) >= KEEPALIVE {
            let ping = ping_frame(&s, now);
            s.send_plain(&mut cx, &ping, now);
        }
        if cx.sock6.is_some() {
            if now >= s.next_advert {
                let addrs6 = own6.get_or_insert_with(|| sh.own_v6(now));
                if !addrs6.is_empty() {
                    s.send_plain(&mut cx, &addrs6_frame(addrs6), now);
                    s.next_advert = now + ADVERT_EVERY;
                }
            }
            if s.path != s.addr {
                if now.duration_since(s.path_rx) >= PATH_QUIET {
                    let addr = s.addr;
                    acts.push(Act::Log(format!(
                        "{}: the IPv6 path went quiet: back to IPv4",
                        redact::addr(addr)
                    )));
                    s.set_path(addr);
                } else if now.duration_since(s.v4_ping) >= KEEPALIVE {
                    let ping = ping_frame(&s, now);
                    let to = s.addr;
                    s.send_plain_to(&mut cx, to, &ping, now);
                    s.v4_ping = now;
                }
            } else if s.probe_until.is_some_and(|t| now < t) && now >= s.next_probe {
                let ping = ping_frame(&s, now);
                for a in s.alt.clone() {
                    s.send_plain_to(&mut cx, a, &ping, now);
                }
                s.next_probe = now + PROBE_EVERY;
            }
        }
        if let Some(id) = s.info.as_ref().map(|i| i.id)
            && let BridgeState::Idle { retry_at } = &mut s.bridge
            && now >= *retry_at
        {
            if sh.host.knows(id) {
                *retry_at = now + Duration::from_secs(5);
            } else {
                let addr = s.addr;
                let epoch = s.epoch;
                s.bridge = BridgeState::Connecting;
                acts.push(Act::Bridge(addr, epoch, id));
            }
        }
        let notify = s.stream.backlog() < stream::MAX_QUEUED
            && slot.drain_waiters.load(Ordering::Relaxed) > 0;
        drop(s);
        if notify {
            slot.drained.notify_all();
        }
    }
    if !remove.is_empty() {
        {
            let mut ss = sh.sessions.write();
            for (addr, slot, _, _, _) in &remove {
                if ss.get(addr).is_some_and(|cur| Arc::ptr_eq(cur, slot)) {
                    ss.remove(addr);
                }
            }
        }
        {
            let mut alts = sh.alt_sessions.write();
            alts.retain(|_, list| {
                list.retain(|(_, cur)| !remove.iter().any(|(_, s, _, _, _)| Arc::ptr_eq(cur, s)));
                !list.is_empty()
            });
        }
        for (addr, _, bridge, was_up, why) in remove {
            if !why.is_empty() {
                acts.push(Act::Log(why));
            }
            acts.push(Act::Gone(bridge, false));
            acts.push(Act::Ended(addr, was_up));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyHost(PeerId);

    impl Host for DummyHost {
        fn me(&self) -> PeerId {
            self.0
        }
        fn name(&self) -> String {
            "me".into()
        }
        fn game(&self) -> String {
            "test:g".into()
        }
        fn knows(&self, _: PeerId) -> bool {
            false
        }
        fn attach_tunnel(&self, _: DirectTunnel, _: Option<PeerId>) -> io::Result<()> {
            Ok(())
        }
        fn tunnel_dgram(&self, _: SocketAddr, _: &[u8]) {}
        fn tunnel_up(&self, _: SocketAddr, _: Tunnel) {}
        fn tunnel_down(&self, _: SocketAddr, _: bool) {}
        fn tunnel_closed(&self, _: SocketAddr) {}
        fn log(&self, _: &str) {}
    }

    fn test_shared(now: Instant) -> Arc<Shared> {
        let me_id = PeerId::random();
        test_shared_with_host(now, me_id, Arc::new(DummyHost(me_id)))
    }

    fn test_shared_with_host(now: Instant, me_id: PeerId, host: Arc<dyn Host>) -> Arc<Shared> {
        let cfg = Config::new(RoomCode::generate());
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let local_port = sock.local_addr().unwrap().port();
        Arc::new(Shared {
            _own: Vec::new(),
            room_id: cfg.room.room_id(),
            init_key: cfg.room.init_key(),
            psk: cfg.room.psk(),
            disc: Mutex::new(Disc {
                dht: None,
                next_lookup: now,
                started: now,
                stun_servers: Vec::new(),
                stun_tx: HashMap::new(),
                stun_mapped: HashMap::new(),
                next_stun: now,
                cands: HashMap::new(),
                statics: Vec::new(),
                selves: HashSet::new(),
                banned: HashMap::new(),
                given_up: HashMap::new(),
                next_resolve: now,
                next_save: now + Duration::from_secs(60),
                relay: RelayState::Unconfigured,
                relay_peers: HashMap::new(),
            }),
            cfg,
            host,
            sock,
            sock6: None,
            own6: Mutex::new((None, Vec::new())),
            local_port,
            me: PeerInfo {
                id: me_id,
                game: "test:g".into(),
                name: "me".into(),
            },
            stop: AtomicBool::new(false),
            sessions: RwLock::new(HashMap::new()),
            alt_sessions: RwLock::new(HashMap::new()),
            workers: Arc::new(Workers::default()),
            naps: Naps::default(),
            ended: Mutex::new(Vec::new()),
            next_gen: Mutex::new(0),
            pubs: None,
            limit: Mutex::new(public::RateLimit::new(PUBLIC_INIT_BURST, PUBLIC_INIT_RATE)),
            max_sessions: MAX_SESSIONS,
            blocked_addrs: Mutex::new(HashMap::new()),
            cooldown: Mutex::new(HashMap::new()),
            recent_blocks: Mutex::new(Vec::new()),
            mapping: Mutex::new(None),
            map_note: Mutex::new(None),
            stop_mapping: AtomicBool::new(false),
            full_logged: Mutex::new(HashSet::new()),
            room_sig: Some(RoomSig {
                key: Arc::new(public::IdentityKey::generate()),
            }),
            cookie_jar: super::CookieJar::new(now, COOKIE_FOR),
            cookies: Mutex::new(public::RateLimit::new(COOKIE_BURST, COOKIE_RATE)),
            relay_addr: Mutex::new(None),
            relay_addr_v4: AtomicU64::new(0),
            relay_room_tag: [0; 16],
            relay_token: [0; 16],
            nat_stride: AtomicI32::new(0),
        })
    }

    #[test]
    fn forged_confirm_does_not_mutate_peer_or_keys() {
        let now = Instant::now();
        let sh = test_shared(now);
        let from: SocketAddr = "127.0.0.1:45678".parse().unwrap();
        let slot = SessionSlot::new(Session::new(from, 1, now, false, Mode::Room));
        let our_blob = slot.inner.lock().eph.blob;
        sh.sessions.write().insert(from, slot.clone());

        let attacker = Ephemeral::new();
        let mut forged = head(T_CONFIRM).to_vec();
        forged.extend_from_slice(&sh.room_id);
        forged.extend_from_slice(&attacker.blob);
        forged.extend_from_slice(&our_blob);
        forged.extend_from_slice(&[0xAA; 32]);

        let acts = on_packet(&sh, from, &mut forged, now);
        assert!(acts.is_empty());
        {
            let s = slot.inner.lock();
            assert!(
                s.handshake.peer().is_none(),
                "forged CONFIRM must not set handshake peer"
            );
            assert!(
                s.handshake.keys().is_none(),
                "forged CONFIRM must not set handshake keys"
            );
            assert!(!s.handshake.is_confirmed());
        }

        // Even when a session already has a peer blob, a forged CONFIRM with another
        // sender blob must not overwrite it.
        let real = Ephemeral::new();
        assert!(slot.inner.lock().set_peer(&sh.cx(), real.blob));
        let acts = on_packet(&sh, from, &mut forged, now);
        assert!(acts.is_empty());
        let s = slot.inner.lock();
        assert_eq!(
            s.handshake.peer(),
            Some(&real.blob),
            "forged CONFIRM must not overwrite handshake peer"
        );
        assert!(!s.handshake.is_confirmed());
    }

    #[test]
    fn predicted_port_confirm_rejection_removes_original_session_and_bans_both() {
        let now = Instant::now();
        let sh = test_shared(now);
        let orig: SocketAddr = "127.0.0.1:45678".parse().unwrap();
        let predicted: SocketAddr = "127.0.0.1:45679".parse().unwrap();
        let mut sess = Session::new(orig, 1, now, false, Mode::Room);
        sess.punch_alts.push(predicted);
        let our_blob = sess.eph.blob;
        sh.sessions.write().insert(orig, SessionSlot::new(sess));

        let peer_eph = Ephemeral::new();
        let peer_key = public::IdentityKey::generate();
        let peer_info = PeerInfo {
            id: PeerId::of_key(&peer_key.public()),
            game: "test:other".into(),
            name: "p".into(),
        };
        let body = public::advert(
            &peer_key,
            &sh.room_id,
            &peer_eph.blob,
            &our_blob,
            &peer_info.encode(),
        );
        let mut confirm =
            crate::inet::testing::confirm(&sh.cfg.room, &peer_eph, &our_blob, &body).unwrap();

        let acts = on_packet(&sh, predicted, &mut confirm, now);
        assert!(
            sh.sessions.read().is_empty(),
            "rejected predicted-port CONFIRM must remove the session stored under orig"
        );
        let banned: Vec<SocketAddr> = acts
            .iter()
            .filter_map(|a| match a {
                Act::Ban(addr) => Some(*addr),
                _ => None,
            })
            .collect();
        assert!(banned.contains(&predicted), "must ban predicted address");
        assert!(
            banned.contains(&orig),
            "must also ban original candidate address"
        );
    }

    #[test]
    fn deliver_after_eof_preserves_finish_for_drain() {
        let now = Instant::now();
        let from: SocketAddr = "127.0.0.1:45680".parse().unwrap();
        let peer_id = PeerId::random();
        let mut sess = Session::new(from, 1, now, false, Mode::Room);
        sess.info = Some(PeerInfo {
            id: peer_id,
            game: "test:g".into(),
            name: "peer".into(),
        });
        let half = PipeHalf::new();
        let w = PipeWriter { half };
        w.close_both();
        let closed = Arc::new(AtomicBool::new(false));
        let eof = Arc::new(AtomicBool::new(true));
        sess.bridge = BridgeState::Attached(Bridge {
            mesh: "127.128.0.1:2".parse().unwrap(),
            in_pipe: w,
            closed: closed.clone(),
            eof: eof.clone(),
        });
        let hello = crate::wire::Msg::Hello {
            version: crate::wire::VERSION,
            game: "test:g".into(),
            id: peer_id,
            name: "peer".into(),
            udp: 0,
            key: [0; 32],
            nonce: [0; 16],
        }
        .encode();
        let mut frame = (hello.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(&hello);

        assert!(sess.deliver(&frame).is_ok());
        assert!(
            !closed.load(Ordering::Relaxed),
            "incoming data after graceful eof must not abort FINISH_FOR drain"
        );

        // Without graceful eof, a closed pipe marks the bridge closed so tick_sessions tears it down.
        eof.store(false, Ordering::Relaxed);
        assert!(sess.deliver(b"more").is_ok());
        assert!(
            closed.load(Ordering::Relaxed),
            "closed pipe without eof must mark bridge closed"
        );
    }

    #[test]
    fn act_gone_marks_tunnel_down_before_closing_pipe() {
        use std::io::Read;

        struct OrderingHost {
            id: PeerId,
            down: Arc<AtomicBool>,
        }
        impl Host for OrderingHost {
            fn me(&self) -> PeerId {
                self.id
            }
            fn name(&self) -> String {
                "me".into()
            }
            fn game(&self) -> String {
                "test:g".into()
            }
            fn knows(&self, _: PeerId) -> bool {
                false
            }
            fn attach_tunnel(&self, _: DirectTunnel, _: Option<PeerId>) -> io::Result<()> {
                Ok(())
            }
            fn tunnel_dgram(&self, _: SocketAddr, _: &[u8]) {}
            fn tunnel_up(&self, _: SocketAddr, _: Tunnel) {}
            fn tunnel_down(&self, _: SocketAddr, leaving: bool) {
                assert!(leaving);
                thread::sleep(Duration::from_millis(20));
                self.down.store(true, Ordering::Release);
            }
            fn tunnel_closed(&self, _: SocketAddr) {}
            fn log(&self, _: &str) {}
        }

        let now = Instant::now();
        let me_id = PeerId::random();
        let down = Arc::new(AtomicBool::new(false));
        let sh = test_shared_with_host(
            now,
            me_id,
            Arc::new(OrderingHost {
                id: me_id,
                down: down.clone(),
            }),
        );
        let half = PipeHalf::new();
        let bridge = Bridge {
            mesh: "127.128.0.1:3".parse().unwrap(),
            in_pipe: PipeWriter { half: half.clone() },
            closed: Arc::new(AtomicBool::new(false)),
            eof: Arc::new(AtomicBool::new(false)),
        };
        let mut reader = PipeReader {
            half,
            read_timeout: Some(Duration::from_secs(2)),
        };
        let down_r = down.clone();
        let t = thread::spawn(move || {
            let mut buf = [0u8; 8];
            let n = reader.read(&mut buf).unwrap();
            (n, down_r.load(Ordering::Acquire))
        });
        thread::sleep(Duration::from_millis(10));
        let mut acts = ActBuf::default();
        acts.push(Act::Gone(Some(bridge), true));
        super::run(&sh, &mut acts);
        let (n, saw_down) = t.join().unwrap();
        assert_eq!(n, 0);
        assert!(
            saw_down,
            "reader must not observe EOF before tunnel_down(leaving=true) completes"
        );
    }

    #[test]
    fn act_buf_batches_datagrams_and_reuses_arena() {
        struct CaptureHost {
            id: PeerId,
            got: Mutex<Vec<(SocketAddr, Vec<u8>)>>,
        }
        impl Host for CaptureHost {
            fn me(&self) -> PeerId {
                self.id
            }
            fn name(&self) -> String {
                "me".into()
            }
            fn game(&self) -> String {
                "test:g".into()
            }
            fn knows(&self, _: PeerId) -> bool {
                false
            }
            fn attach_tunnel(&self, _: DirectTunnel, _: Option<PeerId>) -> io::Result<()> {
                Ok(())
            }
            fn tunnel_dgram(&self, mesh: SocketAddr, data: &[u8]) {
                self.got.lock().push((mesh, data.to_vec()));
            }
            fn tunnel_up(&self, _: SocketAddr, _: Tunnel) {}
            fn tunnel_down(&self, _: SocketAddr, _: bool) {}
            fn tunnel_closed(&self, _: SocketAddr) {}
            fn log(&self, _: &str) {}
        }

        let now = Instant::now();
        let me_id = PeerId::random();
        let host = Arc::new(CaptureHost {
            id: me_id,
            got: Mutex::new(Vec::new()),
        });
        let sh = test_shared_with_host(now, me_id, host.clone());
        let mesh_a: SocketAddr = "127.128.0.1:10".parse().unwrap();
        let mesh_b: SocketAddr = "127.128.0.1:11".parse().unwrap();

        let mut acts = ActBuf::default();
        acts.push_dgram(mesh_a, b"first");
        acts.push_dgram(mesh_b, b"second");
        let cap_before = acts.dgram_bytes.capacity();
        super::run(&sh, &mut acts);
        assert!(acts.acts.is_empty());
        assert!(acts.dgram_bytes.is_empty());
        assert_eq!(
            acts.dgram_bytes.capacity(),
            cap_before,
            "arena capacity stays warm across batches"
        );

        // Second batch reuses the same arena allocation.
        let ptr_before = acts.dgram_bytes.as_ptr();
        acts.push_dgram(mesh_a, b"third");
        assert_eq!(acts.dgram_bytes.as_ptr(), ptr_before);
        super::run(&sh, &mut acts);

        let got = host.got.lock();
        assert_eq!(
            *got,
            vec![
                (mesh_a, b"first".to_vec()),
                (mesh_b, b"second".to_vec()),
                (mesh_a, b"third".to_vec()),
            ]
        );
    }

    #[test]
    fn tx_batch_reuses_arena_and_flushes_stream_burst_in_order() {
        let now = Instant::now();
        let sh = test_shared(now);
        let peer_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        crate::sys::udp_buffers(&peer_rx, 1 << 20);
        peer_rx
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let peer_addr = peer_rx.local_addr().unwrap();

        let peer_eph = Ephemeral::new();
        let mut sess = Session::new(peer_addr, 1, now, false, Mode::Room);
        assert!(sess.set_peer(&sh.cx(), peer_eph.blob));
        sess.handshake.confirm(None);
        let peer_keys = Keys::derive(&sh.psk, &peer_eph, &sess.eph.blob).unwrap();

        // Queue ~10 KB so `Session::flush` emits a multi-packet encrypted burst into `TxBatch`.
        let payload: Vec<u8> = (0..10_000).map(|i| (i % 251) as u8).collect();
        sess.stream.write(&payload);

        let mut tx = TxBatch::default();
        {
            let mut cx = sh.cx_batched(&mut tx);
            sess.flush(&mut cx, now);
        }
        let queued = tx.v4.len();
        assert!(queued >= 8, "expected multi-packet burst, got {queued}");
        let cap_before = tx.bytes.capacity();
        let ptr_before = tx.bytes.as_ptr();
        tx.flush(&sh.sock, sh.sock6.as_ref());
        assert!(tx.bytes.is_empty() && tx.v4.is_empty() && tx.v6.is_empty());
        assert_eq!(
            tx.bytes.capacity(),
            cap_before,
            "arena capacity stays warm across flushes"
        );

        // Second push reuses the same arena allocation without reallocating.
        tx.push(peer_addr, b"reuse");
        assert_eq!(tx.bytes.as_ptr(), ptr_before);
        tx.v4.clear();
        tx.bytes.clear();

        // Verify all encrypted packets arrived on loopback in exact counter order and decrypt cleanly.
        let mut buf = [0u8; 2048];
        let mut decrypted_len = 0usize;
        for expected_counter in 0..queued as u64 {
            let (n, _) = peer_rx.recv_from(&mut buf).unwrap();
            assert!(n >= HEAD + 8 + 16);
            assert_eq!(&buf[..HEAD], &head(T_DATA));
            let c = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
            assert_eq!(c, expected_counter);
            let plain = peer_keys
                .open(c, &buf[..HEAD + 8], &buf[HEAD + 8..n])
                .unwrap();
            assert_eq!(plain[0], F_SEG);
            let seg_len = u16::from_le_bytes([plain[5], plain[6]]) as usize;
            decrypted_len += seg_len;
        }
        assert_eq!(decrypted_len, payload.len());
    }

    #[test]
    fn relay_addr_lock_free_fast_path_and_v6_fallback() {
        let now = Instant::now();
        let sh = test_shared(now);
        assert_eq!(sh.relay_addr(), None);
        assert!(sh.cx().relay.is_none());

        let v4: SocketAddr = "198.51.100.42:7777".parse().unwrap();
        sh.set_relay_addr(Some(v4));
        assert_eq!(sh.relay_addr(), Some(v4));
        assert_eq!(sh.cx().relay.map(|(a, _, _)| a), Some(v4));

        // While the cold mutex is held, IPv4 reads still succeed lock-free.
        {
            let _hold = sh.relay_addr.lock();
            assert_eq!(sh.relay_addr(), Some(v4));
        }

        let v6: SocketAddr = "[2001:db8::9]:8888".parse().unwrap();
        sh.set_relay_addr(Some(v6));
        assert_eq!(sh.relay_addr(), Some(v6));
        assert_eq!(sh.cx().relay.map(|(a, _, _)| a), Some(v6));

        sh.set_relay_addr(None);
        assert_eq!(sh.relay_addr(), None);
        {
            let _hold = sh.relay_addr.lock();
            assert_eq!(sh.relay_addr(), None);
        }
    }

    #[test]
    fn session_tx_send_dgram_decoupled_from_sessions_lock() {
        let now = Instant::now();
        let sh = test_shared(now);
        let peer_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        peer_rx
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let peer_addr = peer_rx.local_addr().unwrap();

        let peer2_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        peer2_rx
            .set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        let peer2_addr = peer2_rx.local_addr().unwrap();

        let peer_eph = Ephemeral::new();
        let mut sess = Session::new(peer_addr, 1, now, false, Mode::Room);
        assert!(sess.set_peer(&sh.cx(), peer_eph.blob));
        sess.handshake.confirm(None);
        let peer_keys = Keys::derive(&sh.psk, &peer_eph, &sess.eph.blob).unwrap();
        let keys = sess.handshake.keys_arc().unwrap();
        let tx_state = sess.tx_state.handle();
        let slot = SessionSlot::new(sess);
        sh.sessions.write().insert(peer_addr, slot.clone());

        // Sending a datagram must not acquire `sh.sessions`, the session lock, or `sh.relay_addr`.
        let t1 = now + Duration::from_secs(1);
        {
            let _ss = sh.sessions.write();
            let _s = slot.inner.lock();
            let _ra = sh.relay_addr.lock();
            tx_state.send_dgram(&keys, &mut sh.cx(), b"dgram-0", t1);
        }

        let mut buf = [0u8; 512];
        let (n, _) = peer_rx.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..HEAD], &head(T_DATA));
        let c0 = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
        assert_eq!(c0, 0);
        let plain = peer_keys
            .open(c0, &buf[..HEAD + 8], &buf[HEAD + 8..n])
            .unwrap();
        assert_eq!(plain[0], F_DGRAM);
        assert_eq!(u16::from_le_bytes([plain[1], plain[2]]) as usize, 7);
        assert_eq!(&plain[3..], b"dgram-0");

        // Interleaved stream send and keepalive timestamp tracking share the same counter/clock.
        {
            let mut s = slot.inner.lock();
            assert!(s.last_tx() >= t1);
            s.stream.write(b"stream-1");
            s.flush(&mut sh.cx(), t1);
            s.set_path(peer2_addr);
        }
        let (n, _) = peer_rx.recv_from(&mut buf).unwrap();
        let c1 = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
        assert_eq!(c1, 1);
        let plain1 = peer_keys
            .open(c1, &buf[..HEAD + 8], &buf[HEAD + 8..n])
            .unwrap();
        assert_eq!(plain1[0], F_SEG);

        // Path migration updates `SessionTx`'s lock-free route.
        tx_state.send_dgram(&keys, &mut sh.cx(), b"dgram-2", t1);
        let (n, _) = peer2_rx.recv_from(&mut buf).unwrap();
        let c2 = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
        assert_eq!(c2, 2);
        let plain2 = peer_keys
            .open(c2, &buf[..HEAD + 8], &buf[HEAD + 8..n])
            .unwrap();
        assert_eq!(plain2[0], F_DGRAM);
        assert_eq!(&plain2[3..], b"dgram-2");

        // Dropping the session closes `SessionTx` so stale closures stop sending.
        sh.sessions.write().remove(&peer_addr);
        drop(slot);
        tx_state.send_dgram(&keys, &mut sh.cx(), b"after-drop", t1);
        assert!(peer2_rx.recv_from(&mut buf).is_err());
    }

    #[test]
    fn per_session_locks_allow_concurrent_data_and_stream_writes() {
        use std::io::Write;

        let now = Instant::now();
        let sh = test_shared(now);

        let peer_a_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        peer_a_rx
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let peer_a_addr = peer_a_rx.local_addr().unwrap();

        let peer_b_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        peer_b_rx
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let peer_b_addr = peer_b_rx.local_addr().unwrap();

        let make_confirmed = |addr: SocketAddr, epoch: u64| {
            let peer_eph = Ephemeral::new();
            let mut sess = Session::new(addr, epoch, now, false, Mode::Room);
            assert!(sess.set_peer(&sh.cx(), peer_eph.blob));
            sess.handshake.confirm(None);
            let peer_keys = Keys::derive(&sh.psk, &peer_eph, &sess.eph.blob).unwrap();
            let slot = SessionSlot::new(sess);
            sh.sessions.write().insert(addr, slot.clone());
            (slot, peer_keys)
        };

        let (slot_a, _keys_a) = make_confirmed(peer_a_addr, 1);
        let (slot_b, keys_b) = make_confirmed(peer_b_addr, 2);

        let mut writer_b = DirectWriter {
            sh: Arc::downgrade(&sh),
            slot: slot_b,
            closed: Arc::new(AtomicBool::new(false)),
            ours: None,
            write_timeout: Some(Duration::from_secs(1)),
            tx: Box::default(),
        };

        // Hold session A's mutex while exercising session B's DirectWriter and RX path.
        let _hold_a = slot_a.inner.lock();
        writer_b.write_all(b"peer-b-stream").unwrap();

        let mut buf = [0u8; 512];
        let (n, _) = peer_b_rx.recv_from(&mut buf).unwrap();
        let c = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
        let plain = keys_b.open(c, &buf[..HEAD + 8], &buf[HEAD + 8..n]).unwrap();
        assert_eq!(plain[0], F_SEG);
        let seg_len = u16::from_le_bytes([plain[5], plain[6]]) as usize;
        assert_eq!(&plain[7..7 + seg_len], b"peer-b-stream");

        // Inbound T_DATA (F_PING) for session B also proceeds while session A is locked.
        let mut ping_pkt = head(T_DATA).to_vec();
        ping_pkt.extend_from_slice(&0u64.to_le_bytes());
        let mut ping_body = [0u8; 9];
        ping_body[0] = F_PING;
        ping_body[1..9].copy_from_slice(&42u64.to_le_bytes());
        let sealed = keys_b.seal(0, &ping_pkt, &ping_body);
        ping_pkt.extend_from_slice(&sealed);

        let acts = on_packet(&sh, peer_b_addr, &mut ping_pkt, now);
        assert!(acts.is_empty());

        let (n, _) = peer_b_rx.recv_from(&mut buf).unwrap();
        let c = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
        let pong = keys_b.open(c, &buf[..HEAD + 8], &buf[HEAD + 8..n]).unwrap();
        assert_eq!(pong[0], F_PONG);
        assert_eq!(&pong[1..9], &42u64.to_le_bytes());
    }

    #[test]
    fn direct_writer_backpressure_wakes_on_own_session_ack_and_removal() {
        use std::io::Write;

        let now = Instant::now();
        let sh = test_shared(now);
        let peer_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        crate::sys::udp_buffers(&peer_rx, 1 << 20);
        let peer_addr = peer_rx.local_addr().unwrap();

        let peer_eph = Ephemeral::new();
        let mut sess = Session::new(peer_addr, 1, now, false, Mode::Room);
        assert!(sess.set_peer(&sh.cx(), peer_eph.blob));
        sess.handshake.confirm(None);
        let peer_keys = Keys::derive(&sh.psk, &peer_eph, &sess.eph.blob).unwrap();

        // Fill stream backlog to MAX_QUEUED and flush the initial cwnd into flight.
        sess.stream.write(&vec![0x5Au8; stream::MAX_QUEUED]);
        sess.flush(&mut sh.cx(), now);
        assert!(sess.stream.backlog() >= stream::MAX_QUEUED);

        let slot = SessionSlot::new(sess);
        sh.sessions.write().insert(peer_addr, slot.clone());

        let mut writer = DirectWriter {
            sh: Arc::downgrade(&sh),
            slot: slot.clone(),
            closed: Arc::new(AtomicBool::new(false)),
            ours: None,
            write_timeout: Some(Duration::from_secs(2)),
            tx: Box::default(),
        };

        let handle = thread::spawn(move || {
            writer.write_all(b"after-ack")?;
            Ok::<DirectWriter, io::Error>(writer)
        });

        let wait_start = Instant::now();
        while slot.drain_waiters.load(Ordering::Relaxed) == 0 {
            assert!(
                wait_start.elapsed() < Duration::from_secs(1),
                "DirectWriter did not enter backpressure wait"
            );
            thread::sleep(Duration::from_millis(1));
        }

        // Deliver an F_ACK freeing the 16 in-flight segments so backlog drops below MAX_QUEUED.
        let mut ack_pkt = head(T_DATA).to_vec();
        ack_pkt.extend_from_slice(&0u64.to_le_bytes());
        let mut ack_body = [0u8; 13];
        ack_body[0] = F_ACK;
        ack_body[1..5].copy_from_slice(&16u32.to_le_bytes());
        ack_body[5..13].copy_from_slice(&0u64.to_le_bytes());
        let sealed = peer_keys.seal(0, &ack_pkt, &ack_body);
        ack_pkt.extend_from_slice(&sealed);

        on_packet(&sh, peer_addr, &mut ack_pkt, now);
        let mut writer = handle.join().unwrap().unwrap();

        // Refill backlog and verify session removal immediately wakes DirectWriter with BrokenPipe.
        {
            let mut s = slot.inner.lock();
            let need = stream::MAX_QUEUED.saturating_sub(s.stream.backlog());
            if need > 0 {
                s.stream.write(&vec![0xA5u8; need]);
            }
            assert!(s.stream.backlog() >= stream::MAX_QUEUED);
        }
        let handle = thread::spawn(move || writer.write_all(b"after-remove"));
        let wait_start = Instant::now();
        while slot.drain_waiters.load(Ordering::Relaxed) == 0 {
            assert!(
                wait_start.elapsed() < Duration::from_secs(1),
                "DirectWriter did not re-enter backpressure wait"
            );
            thread::sleep(Duration::from_millis(1));
        }
        slot.inner.lock().removed = true;
        slot.notify_all();
        let err = handle.join().unwrap().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn confirm_migration_cleans_up_concurrently_removed_or_confirmed_slot() {
        let now = Instant::now();
        let sh = test_shared(now);
        let orig: SocketAddr = "127.0.0.1:45678".parse().unwrap();
        let predicted: SocketAddr = "127.0.0.1:45679".parse().unwrap();

        // Case 1: slot is marked `removed` before `lock_migrated_slot` locks it (e.g. concurrent
        // tick expiry or stale-punch eviction). The migrated entry at `predicted` must be removed
        // rather than leaked as a permanent zombie in `sh.sessions`.
        let mut sess = Session::new(orig, 1, now, false, Mode::Room);
        sess.removed = true;
        let dead_slot = SessionSlot::new(sess);
        sh.sessions.write().insert(orig, dead_slot.clone());

        assert!(lock_migrated_slot(&sh, orig, predicted, &dead_slot).is_none());
        assert!(
            sh.sessions.read().is_empty(),
            "removed slot must not remain stranded under predicted address"
        );

        // Case 2: slot is concurrently confirmed under `orig` before `lock_migrated_slot` locks it.
        // The map entry must be restored to `orig` so `s.addr` and the map key stay in sync.
        let mut sess = Session::new(orig, 2, now, false, Mode::Room);
        let peer_eph = Ephemeral::new();
        assert!(sess.set_peer(&sh.cx(), peer_eph.blob));
        sess.handshake.confirm(None);
        let confirmed_slot = SessionSlot::new(sess);
        sh.sessions.write().insert(orig, confirmed_slot.clone());

        assert!(lock_migrated_slot(&sh, orig, predicted, &confirmed_slot).is_none());
        {
            let ss = sh.sessions.read();
            assert!(!ss.contains_key(&predicted));
            assert!(
                ss.get(&orig)
                    .is_some_and(|c| Arc::ptr_eq(c, &confirmed_slot))
            );
        }

        // Case 3: normal predicted-port migration moves the map key and updates `s.addr`.
        sh.sessions.write().clear();
        let mut sess = Session::new(orig, 3, now, false, Mode::Room);
        sess.punch_alts.push(predicted);
        let live_slot = SessionSlot::new(sess);
        sh.sessions.write().insert(orig, live_slot.clone());

        {
            let s = lock_migrated_slot(&sh, orig, predicted, &live_slot).unwrap();
            assert_eq!(s.addr, predicted);
            assert_eq!(s.path, predicted);
            assert!(s.punch_alts.is_empty());
        }
        let ss = sh.sessions.read();
        assert!(!ss.contains_key(&orig));
        assert!(
            ss.get(&predicted)
                .is_some_and(|c| Arc::ptr_eq(c, &live_slot))
        );
    }

    #[test]
    fn alt_sessions_indexes_ipv6_data_lookup_and_prunes_on_update_and_removal() {
        let now = Instant::now();
        let mut cfg = Config::new(RoomCode::generate());
        cfg.allow_private = true;
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let sock6 = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).ok();
        let Some(sock6) = sock6 else {
            return;
        };
        let local_port = sock.local_addr().unwrap().port();
        let me_id = PeerId([1; 16]);
        let sh = Arc::new(Shared {
            _own: Vec::new(),
            room_id: cfg.room.room_id(),
            init_key: cfg.room.init_key(),
            psk: cfg.room.psk(),
            disc: Mutex::new(Disc {
                dht: None,
                next_lookup: now,
                started: now,
                stun_servers: Vec::new(),
                stun_tx: HashMap::new(),
                stun_mapped: HashMap::new(),
                next_stun: now,
                cands: HashMap::new(),
                statics: Vec::new(),
                selves: HashSet::new(),
                banned: HashMap::new(),
                given_up: HashMap::new(),
                next_resolve: now,
                next_save: now + Duration::from_secs(60),
                relay: RelayState::Unconfigured,
                relay_peers: HashMap::new(),
            }),
            cfg,
            host: Arc::new(DummyHost(me_id)),
            sock,
            sock6: Some(sock6),
            own6: Mutex::new((None, Vec::new())),
            local_port,
            me: PeerInfo {
                id: me_id,
                game: "test:g".into(),
                name: "me".into(),
            },
            stop: AtomicBool::new(false),
            sessions: RwLock::new(HashMap::new()),
            alt_sessions: RwLock::new(HashMap::new()),
            workers: Arc::new(Workers::default()),
            naps: Naps::default(),
            ended: Mutex::new(Vec::new()),
            next_gen: Mutex::new(0),
            pubs: None,
            limit: Mutex::new(public::RateLimit::new(PUBLIC_INIT_BURST, PUBLIC_INIT_RATE)),
            max_sessions: MAX_SESSIONS,
            blocked_addrs: Mutex::new(HashMap::new()),
            cooldown: Mutex::new(HashMap::new()),
            recent_blocks: Mutex::new(Vec::new()),
            mapping: Mutex::new(None),
            map_note: Mutex::new(None),
            stop_mapping: AtomicBool::new(false),
            full_logged: Mutex::new(HashSet::new()),
            room_sig: Some(RoomSig {
                key: Arc::new(public::IdentityKey::generate()),
            }),
            cookie_jar: CookieJar::new(now, COOKIE_FOR),
            cookies: Mutex::new(public::RateLimit::new(COOKIE_BURST, COOKIE_RATE)),
            relay_addr: Mutex::new(None),
            relay_addr_v4: AtomicU64::new(0),
            relay_room_tag: [0; 16],
            relay_token: [0; 16],
            nat_stride: AtomicI32::new(0),
        });

        let v4: SocketAddr = "127.0.0.1:41000".parse().unwrap();
        let v6_a: SocketAddr = "[::1]:42001".parse().unwrap();
        let v6_b: SocketAddr = "[::1]:42002".parse().unwrap();
        let peer_eph = Ephemeral::new();
        let mut sess = Session::new(v4, 1, now, false, Mode::Room);
        let keys_peer = Keys::derive(&sh.psk, &peer_eph, &sess.eph.blob).unwrap();
        let keys_ours = Keys::derive(&sh.psk, &sess.eph, &peer_eph.blob).unwrap();
        sess.handshake.confirm(Some((peer_eph.blob, keys_ours)));
        let slot = SessionSlot::new(sess);
        sh.sessions.write().insert(v4, slot.clone());

        let seal_pkt = |counter: u64, plain: &[u8]| {
            let mut p = head(T_DATA).to_vec();
            p.extend_from_slice(&counter.to_le_bytes());
            let sealed = keys_peer.seal(counter, &p, plain);
            p.extend_from_slice(&sealed);
            p
        };
        let encode_addrs6 = |addrs: &[SocketAddr]| {
            let mut f = vec![F_ADDRS6, addrs.len() as u8];
            for a in addrs {
                if let SocketAddr::V6(v6) = a {
                    f.extend_from_slice(&v6.ip().octets());
                    f.extend_from_slice(&v6.port().to_le_bytes());
                }
            }
            f
        };

        // Advertise v6_a via F_ADDRS6 over v4 -> alt_sessions indexes v6_a.
        let mut pkt1 = seal_pkt(1, &encode_addrs6(&[v6_a]));
        on_packet(&sh, v4, &mut pkt1, now);
        assert!(sh.alt_sessions.read().get(&v6_a).is_some_and(|list| {
            list.len() == 1 && list[0].0 == v4 && Arc::ptr_eq(&list[0].1, &slot)
        }));

        // A second peer advertising the same v6_a must coexist without overwriting the first.
        let v4_other: SocketAddr = "127.0.0.1:41001".parse().unwrap();
        let other_eph = Ephemeral::new();
        let mut other_sess = Session::new(v4_other, 2, now, false, Mode::Room);
        let keys_other_peer = Keys::derive(&sh.psk, &other_eph, &other_sess.eph.blob).unwrap();
        let keys_other_ours = Keys::derive(&sh.psk, &other_sess.eph, &other_eph.blob).unwrap();
        other_sess
            .handshake
            .confirm(Some((other_eph.blob, keys_other_ours)));
        let other_slot = SessionSlot::new(other_sess);
        sh.sessions.write().insert(v4_other, other_slot.clone());
        let mut other_pkt1 = {
            let plain = encode_addrs6(&[v6_a]);
            let mut p = head(T_DATA).to_vec();
            p.extend_from_slice(&1u64.to_le_bytes());
            let sealed = keys_other_peer.seal(1, &p, &plain);
            p.extend_from_slice(&sealed);
            p
        };
        on_packet(&sh, v4_other, &mut other_pkt1, now);
        assert_eq!(sh.alt_sessions.read().get(&v6_a).map(Vec::len), Some(2));

        // Sending a T_DATA packet from v6_a resolves via alt_sessions and switches path.
        let mut ping = vec![F_PING];
        ping.extend_from_slice(&123u64.to_le_bytes());
        let mut pkt2 = seal_pkt(2, &ping);
        on_packet(&sh, v6_a, &mut pkt2, now);
        assert_eq!(slot.inner.lock().path, v6_a);

        // Removing the second peer keeps the first peer's v6_a entry intact.
        assert!(remove_slot_from_map(&sh, v4_other, &other_slot));
        assert!(sh.alt_sessions.read().get(&v6_a).is_some_and(|list| {
            list.len() == 1 && list[0].0 == v4 && Arc::ptr_eq(&list[0].1, &slot)
        }));

        // Updating F_ADDRS6 over v6_a itself must not deadlock on alt_sessions, and
        // prunes v6_a while indexing v6_b.
        let mut pkt3 = seal_pkt(3, &encode_addrs6(&[v6_b]));
        on_packet(&sh, v6_a, &mut pkt3, now);
        assert!(!sh.alt_sessions.read().contains_key(&v6_a));
        assert!(sh.alt_sessions.read().contains_key(&v6_b));

        // Removing the slot prunes v6_b from alt_sessions.
        assert!(remove_slot_from_map(&sh, v4, &slot));
        assert!(sh.alt_sessions.read().is_empty());
    }
}
