//! Pure, lock-free per-session protocol state machine.
//!
//! Everything here operates solely on a single [`Session`] (plus explicit inputs, a socket/batch
//! [`Ctx`], and a post-lock [`ActBuf`]) without touching `Shared::sessions`, `Shared::alt_sessions`,
//! or any concurrent registry lock.

use super::packet::*;
use crate::inet::*;

/// Cryptographic handshake progression for an internet [`Session`].
pub(in crate::inet) enum Handshake {
    /// Waiting for the peer's ephemeral key (no session keys derived yet).
    Init,
    /// Peer ephemeral key received and session keys derived, awaiting authenticated `T_CONFIRM`.
    Derived { peer: [u8; 48], keys: Arc<Keys> },
    /// Handshake authenticated and confirmed.
    Confirmed { peer: [u8; 48], keys: Arc<Keys> },
}

impl Handshake {
    pub(in crate::inet) fn is_confirmed(&self) -> bool {
        matches!(self, Handshake::Confirmed { .. })
    }

    pub(in crate::inet) fn peer(&self) -> Option<&[u8; 48]> {
        match self {
            Handshake::Init => None,
            Handshake::Derived { peer, .. } | Handshake::Confirmed { peer, .. } => Some(peer),
        }
    }

    pub(in crate::inet) fn keys(&self) -> Option<&Keys> {
        match self {
            Handshake::Init => None,
            Handshake::Derived { keys, .. } | Handshake::Confirmed { keys, .. } => {
                Some(keys.as_ref())
            }
        }
    }

    pub(in crate::inet) fn keys_arc(&self) -> Option<Arc<Keys>> {
        match self {
            Handshake::Init => None,
            Handshake::Derived { keys, .. } | Handshake::Confirmed { keys, .. } => {
                Some(keys.clone())
            }
        }
    }

    pub(in crate::inet) fn peer_and_keys(&self) -> Option<(&[u8; 48], &Keys)> {
        match self {
            Handshake::Init => None,
            Handshake::Derived { peer, keys } | Handshake::Confirmed { peer, keys } => {
                Some((peer, keys.as_ref()))
            }
        }
    }

    pub(in crate::inet) fn confirm(&mut self, derived: Option<([u8; 48], Keys)>) {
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
pub(in crate::inet) struct SessionTx {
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

    pub(in crate::inet) fn send_dgram(&self, keys: &Keys, cx: &mut Ctx, data: &[u8], now: Instant) {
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
pub(in crate::inet) struct SessionTxOwner(Arc<SessionTx>);

impl SessionTxOwner {
    fn new(addr: SocketAddr, created: Instant) -> Self {
        Self(Arc::new(SessionTx::new(addr, created)))
    }

    pub(in crate::inet) fn handle(&self) -> Arc<SessionTx> {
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
pub(in crate::inet) enum BridgeState {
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
    pub(in crate::inet) fn bridge(&self) -> Option<&Bridge> {
        match self {
            BridgeState::Attached(b) | BridgeState::Finishing { bridge: b, .. } => Some(b),
            BridgeState::Idle { .. } | BridgeState::Connecting => None,
        }
    }

    pub(in crate::inet) fn is_attached(&self) -> bool {
        self.bridge().is_some()
    }

    pub(in crate::inet) fn take_bridge(&mut self) -> Option<Bridge> {
        let prev = std::mem::replace(
            self,
            BridgeState::Idle {
                retry_at: Instant::now(),
            },
        );
        prev.into_bridge()
    }

    pub(in crate::inet) fn into_bridge(self) -> Option<Bridge> {
        match self {
            BridgeState::Attached(b) | BridgeState::Finishing { bridge: b, .. } => Some(b),
            BridgeState::Idle { .. } | BridgeState::Connecting => None,
        }
    }

    /// Transitions `Attached` -> `Finishing { since: now }` on mesh EOF, returning the
    /// timestamp when draining began (or `None` if no bridge is attached).
    pub(in crate::inet) fn mark_finishing(&mut self, now: Instant) -> Option<Instant> {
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

pub(in crate::inet) struct Session {
    pub(in crate::inet) mode: Mode,
    pub(in crate::inet) addr: SocketAddr,
    pub(in crate::inet) epoch: u64,
    /// Set to `true` once this session has been evicted, closed, or stopped so a
    /// `DirectWriter` holding the `Arc<SessionSlot>` directly stops writing immediately.
    pub(in crate::inet) removed: bool,
    pub(in crate::inet) eph: Ephemeral,
    pub(in crate::inet) handshake: Handshake,
    pub(in crate::inet) info: Option<PeerInfo>,
    pub(in crate::inet) tx_state: SessionTxOwner,
    pub(in crate::inet) replay: Replay,
    pub(in crate::inet) stream: Stream,
    pub(in crate::inet) created: Instant,
    pub(in crate::inet) last_rx: Instant,
    pub(in crate::inet) last_tx: Instant,
    pub(in crate::inet) last_init: Option<Instant>,
    pub(in crate::inet) last_confirm: Option<Instant>,
    pub(in crate::inet) filter: HelloRewriter,
    pub(in crate::inet) early: Vec<u8>,
    pub(in crate::inet) bridge: BridgeState,
    pub(in crate::inet) rtt: Option<Duration>,
    /// The peer started it (it sent the first INIT we saw).
    pub(in crate::inet) inbound: bool,
    /// The cookie the peer answered our INIT with (public sessions), sent in each INIT
    /// after it.
    pub(in crate::inet) cookie: Option<[u8; 16]>,
    /// Public sessions: the player's verified key and its fingerprint.
    pub(in crate::inet) key: Option<[u8; public::KEY_LEN]>,
    pub(in crate::inet) fp: Option<String>,
    /// Where data goes: `addr`, or one of `alt` once a packet from it decrypted.
    pub(in crate::inet) path: SocketAddr,
    /// The last packet that came in on `path`.
    pub(in crate::inet) path_rx: Instant,
    /// The peer's IPv6 addresses (F_ADDRS6), checked.
    pub(in crate::inet) alt: Vec<SocketAddr>,
    /// Incremented whenever `alt` changes so `Shared::alt_sessions` can be synced before
    /// releasing `SessionSlot::inner`.
    pub(in crate::inet) alt_gen: u64,
    pub(in crate::inet) probe_until: Option<Instant>,
    pub(in crate::inet) next_probe: Instant,
    pub(in crate::inet) next_advert: Instant,
    /// Keeps the IPv4 path (and its NAT mapping) open while on IPv6.
    pub(in crate::inet) v4_ping: Instant,
    /// How long it punches before giving up, while unanswered.
    pub(in crate::inet) punch_for: Duration,
    /// Predicted symmetric-NAT ports to probe once direct punching stalls.
    pub(in crate::inet) punch_alts: Vec<SocketAddr>,
    /// Whether we already populated `punch_alts` for this session.
    pub(in crate::inet) punch_fanned: bool,
    /// When `Some(dst_token)`, packets for this session are forwarded through the
    /// configured UDP relay (`Ctx::relay`) instead of sent directly.
    pub(in crate::inet) relay_token: Option<[u8; 16]>,
    /// Reusable scratch buffer for `Stream::poll_into` during `Session::flush`.
    pub(in crate::inet) tx_out: Vec<stream::TxItem>,
    /// Reusable TX buffer for oversized (>2048 B) datagrams or frames.
    pub(in crate::inet) tx_scratch: Vec<u8>,
}

/// Outcome of handling an inbound `T_INIT` on an existing [`Session`].
pub(super) enum InitOutcome {
    /// Session is already removed, key derivation failed, or quiet-period guard kept it alive.
    Ignore,
    /// Confirmed session went quiet past `replace_quiet`; caller replaces the slot with a fresh
    /// inbound session and tears down `old_bridge`.
    ReplaceConfirmed { old_bridge: Option<Bridge> },
    /// Session accepted the `T_INIT` and emitted any rate-limited handshake replies.
    Handled,
}

/// Static local identity/mode policy passed into [`Session::verify_confirm`].
pub(super) struct ConfirmPolicy<'a> {
    pub(super) mode: Mode,
    pub(super) my_id: PeerId,
    pub(super) my_game: &'a str,
    pub(super) my_pubkey: Option<[u8; public::KEY_LEN]>,
    pub(super) is_public: bool,
}

/// Authenticated peer details produced by [`Session::verify_confirm`] before registry-level
/// policy (blocklist, per-key quota, duplicate-peer replacement) and slot migration run.
pub(super) struct VerifiedConfirm {
    pub(super) derived: Option<Keys>,
    pub(super) info: PeerInfo,
    pub(super) key: Option<[u8; public::KEY_LEN]>,
    pub(super) fp: Option<String>,
}

/// Outcome of authenticating an inbound `T_CONFIRM` on a [`Session`].
pub(super) enum ConfirmVerify {
    /// Silently ignore (already removed/confirmed, mismatched target, bad AEAD/decode, or
    /// unsigned in public mode).
    Ignore,
    /// Reject and ban the peer address(es). `Session::removed` is already set to `true`.
    RejectAndBan { log: String },
    /// Cryptographically authenticated and identity-checked.
    Verified(VerifiedConfirm),
}

/// Inputs for handling an inbound `T_DATA` packet on a [`Session`].
pub(super) struct DataInput<'a> {
    pub(super) from: SocketAddr,
    pub(super) key: SocketAddr,
    pub(super) c: u64,
    pub(super) ad: &'a [u8],
    pub(super) sealed: &'a mut [u8],
    pub(super) now: Instant,
    pub(super) require_alt: bool,
}

/// Outcome of processing an inbound `T_DATA` packet on a [`Session`].
pub(super) enum DataOutcome {
    /// Packet did not belong to or could not be decrypted on this session.
    NotMatched,
    /// Packet authenticated and processed; session remains active.
    Handled { alt_changed: bool, backlog: usize },
    /// Frame error or peer goodbye ended the session (`Session::removed` is now `true`).
    Closed {
        already_removed: bool,
        bridge: Option<Bridge>,
        leaving: bool,
        reason: String,
    },
}

/// External read-only hooks queried lazily during [`Session::tick`].
pub(super) trait TickHooks {
    fn own_v6(&mut self, now: Instant) -> &[SocketAddr];
    fn host_knows(&self, id: PeerId) -> bool;
}

/// Outcome of advancing one [`Session`] on a timer tick.
pub(super) enum TickOutcome {
    /// Session was already marked removed; skip.
    AlreadyRemoved,
    /// Handshake still in progress (retransmits/fan-out handled); no drain notify needed.
    Handshaking,
    /// Confirmed session remains active; caller wakes drain waiters if backlog permits and
    /// enqueues `bridge_action` if present.
    Active {
        backlog: usize,
        bridge_action: Option<(SocketAddr, u64, PeerId)>,
    },
    /// Session expired or mesh closed/finished (`Session::removed` is now `true`).
    Remove {
        addr: SocketAddr,
        bridge: Option<Bridge>,
        was_up: bool,
        reason: String,
    },
}

impl Session {
    pub(in crate::inet) fn new(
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

    pub(in crate::inet) fn send_init(&mut self, cx: &mut Ctx, now: Instant) {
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

    pub(in crate::inet) fn send_confirm(&mut self, cx: &mut Ctx, now: Instant) {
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

    pub(in crate::inet) fn set_path(&mut self, path: SocketAddr) {
        self.path = path;
        self.tx_state
            .sync_route(self.path, self.addr, self.relay_token);
    }

    pub(in crate::inet) fn set_relay_token(&mut self, token: Option<[u8; 16]>) {
        self.relay_token = token;
        self.tx_state
            .sync_route(self.path, self.addr, self.relay_token);
    }

    fn note_tx(&mut self, now: Instant) {
        self.last_tx = now;
        self.tx_state.note_tx(now);
    }

    pub(in crate::inet) fn last_tx(&self) -> Instant {
        let ms = self.tx_state.last_tx_ms.load(Ordering::Relaxed);
        let from_tx = self.created + Duration::from_millis(ms);
        self.last_tx.max(from_tx)
    }

    pub(in crate::inet) fn set_peer(&mut self, cx: &Ctx, blob: [u8; 48]) -> bool {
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

    pub(in crate::inet) fn send_plain(&mut self, cx: &mut Ctx, plain: &[u8], now: Instant) {
        self.send_plain_to(cx, self.path, plain, now);
    }

    pub(in crate::inet) fn send_plain_to(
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
    pub(in crate::inet) fn flush(&mut self, cx: &mut Ctx, now: Instant) {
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

    pub(in crate::inet) fn send_close(&mut self, cx: &mut Ctx, now: Instant, leaving: bool) {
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
    pub(in crate::inet) fn deliver(&mut self, data: &[u8]) -> Result<(), String> {
        deliver_bytes(
            self.mode,
            self.info.as_ref(),
            &self.bridge,
            &mut self.early,
            &mut self.filter,
            data,
        )
    }

    pub(in crate::inet) fn status(&self) -> PeerStatus {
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

    /// Pure state transition for an inbound `T_INIT` on an existing session.
    pub(super) fn on_init(
        &mut self,
        blob: [u8; 48],
        relay_token: Option<[u8; 16]>,
        replace_quiet: Duration,
        cx: &mut Ctx,
        now: Instant,
    ) -> InitOutcome {
        if self.removed {
            return InitOutcome::Ignore;
        }
        if self.relay_token.is_none() && relay_token.is_some() {
            self.set_relay_token(relay_token);
        }
        if self.handshake.peer() != Some(&blob) {
            if self.handshake.is_confirmed() {
                // A first packet proves nothing about who sent it (in public
                // sessions anyone can make one, and a source address can be made
                // up), so it doesn't end a session that is alive: only one that has
                // missed two keepalives, as when the game at the other end was
                // started again. At 2 s, an idle session could be reset at will.
                if now.duration_since(self.last_rx) < replace_quiet {
                    return InitOutcome::Ignore;
                }
                // The peer started over (it lost our session): so do we.
                self.removed = true;
                let old_bridge = self.bridge.take_bridge();
                return InitOutcome::ReplaceConfirmed { old_bridge };
            }
            if !self.set_peer(cx, blob) {
                return InitOutcome::Ignore;
            }
        }
        if self
            .last_confirm
            .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100))
        {
            self.send_confirm(cx, now);
        }
        if !self.handshake.is_confirmed()
            && self
                .last_init
                .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100))
        {
            self.send_init(cx, now);
        }
        InitOutcome::Handled
    }

    /// Pure state transition for an inbound `T_COOKIE` matching this session.
    pub(super) fn on_cookie(
        &mut self,
        target: &[u8; 48],
        cookie: [u8; 16],
        cx: &mut Ctx,
        now: Instant,
    ) -> bool {
        if self.removed || self.handshake.is_confirmed() || self.eph.blob != *target {
            return false;
        }
        self.cookie = Some(cookie);
        if self
            .last_init
            .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100))
        {
            self.send_init(cx, now);
        }
        true
    }

    /// Authenticates an inbound `T_CONFIRM` without committing `self.handshake` until the
    /// AEAD tag and signed peer identity pass. Sets `self.removed = true` on `RejectAndBan`.
    pub(super) fn verify_confirm(
        &mut self,
        sender: [u8; 48],
        target: [u8; 48],
        ad: &[u8],
        sealed: &mut [u8],
        tag: &str,
        room_id: &[u8; 8],
        psk: &[u8; 32],
        policy: &ConfirmPolicy<'_>,
    ) -> ConfirmVerify {
        if self.removed || target != self.eph.blob || self.handshake.is_confirmed() {
            return ConfirmVerify::Ignore;
        }
        // Verify the AEAD tag before committing `self.handshake` so a forged
        // CONFIRM cannot poison a half-open session or block stale-punch eviction.
        let (plain_len, derived) = if self.handshake.peer() == Some(&sender) {
            let Some(plain) = self
                .handshake
                .keys()
                .and_then(|k| k.open_in_place_slice(crypto::CONFIRM_COUNTER, ad, sealed))
            else {
                return ConfirmVerify::Ignore;
            };
            (plain.len(), None)
        } else {
            let Some(k) = Keys::derive(psk, &self.eph, &sender) else {
                return ConfirmVerify::Ignore;
            };
            let Some(plain) = k.open_in_place_slice(crypto::CONFIRM_COUNTER, ad, sealed) else {
                return ConfirmVerify::Ignore;
            };
            (plain.len(), Some(k))
        };
        let plain = &sealed[..plain_len];
        // The body is signed with the player's own key, over both sides' fresh
        // keys, so it can't be replayed or moved to another session.
        let Some((body, signed_by)) = public::open_advert(plain, room_id, &sender, &self.eph.blob)
        else {
            if policy.mode == Mode::Room {
                // In a room only an older PeerParty sends these: the code is right.
                self.removed = true;
                return ConfirmVerify::RejectAndBan {
                    log: format!(
                        "{tag} has the room code but sent an unsigned handshake: an older peerparty? Everyone in the room needs this version"
                    ),
                };
            }
            return ConfirmVerify::Ignore;
        };
        let Some(mut info) = PeerInfo::decode(body) else {
            return ConfirmVerify::Ignore;
        };
        info.name = public::sanitize_name(&info.name);
        if info.id == policy.my_id || policy.my_pubkey.is_some_and(|pk| pk == signed_by) {
            self.removed = true;
            return ConfirmVerify::RejectAndBan {
                log: format!("{tag} is ourselves (our own announcement)"),
            };
        }
        // A player's id is its key's hash, in rooms and public sessions alike: the
        // signature just checked is that key's, so nobody passes as another, and
        // nobody can be first to an id that isn't theirs.
        if info.id != PeerId::of_key(&signed_by) {
            self.removed = true;
            return ConfirmVerify::RejectAndBan {
                log: format!(
                    "{tag} ({}) claims to be {}, which isn't its key's id ({}): refused",
                    info.name,
                    info.id,
                    public::fingerprint(&signed_by)
                ),
            };
        }
        // Only public players are told apart by key elsewhere (status, blocking).
        let key = policy.is_public.then_some(signed_by);
        let fp = key.as_ref().map(public::fingerprint);
        if info.game != policy.my_game {
            self.removed = true;
            return ConfirmVerify::RejectAndBan {
                log: format!(
                    "{tag} ({}) is in this room but plays {}, not {}",
                    info.name, info.game, policy.my_game
                ),
            };
        }
        ConfirmVerify::Verified(VerifiedConfirm {
            derived,
            info,
            key,
            fp,
        })
    }

    /// Commits a verified `T_CONFIRM` onto this session and sends our own `T_CONFIRM`.
    pub(super) fn commit_confirm(
        &mut self,
        sender: [u8; 48],
        derived: Option<Keys>,
        info: PeerInfo,
        key: Option<[u8; public::KEY_LEN]>,
        fp: Option<String>,
        cx: &mut Ctx,
        now: Instant,
    ) {
        self.handshake.confirm(derived.map(|k| (sender, k)));
        self.last_rx = now;
        self.info = Some(info);
        self.key = key;
        self.fp = fp;
        self.send_confirm(cx, now);
    }

    /// Pure state transition for an inbound `T_DATA` packet on this session.
    pub(super) fn on_data(
        &mut self,
        pkt: DataInput<'_>,
        cx: &mut Ctx,
        acts: &mut ActBuf,
    ) -> DataOutcome {
        if self.removed || !self.handshake.is_confirmed() || !self.replay.fresh(pkt.c) {
            return DataOutcome::NotMatched;
        }
        if pkt.require_alt && !self.alt.contains(&pkt.from) {
            return DataOutcome::NotMatched;
        }
        let Some(plain_len) = self
            .handshake
            .keys()
            .and_then(|k| k.open_in_place_slice(pkt.c, pkt.ad, pkt.sealed))
            .map(|p| p.len())
        else {
            return DataOutcome::NotMatched;
        };
        let plain = &pkt.sealed[..plain_len];
        self.replay.commit(pkt.c);
        self.last_rx = pkt.now;
        if pkt.from == self.path {
            self.path_rx = pkt.now;
        } else if pkt.from != self.addr && !self.path.is_ipv6() {
            // It decrypted, so it's the peer: prefer the direct IPv6 path.
            self.set_path(pkt.from);
            self.path_rx = pkt.now;
            self.probe_until = None;
            acts.push(Act::Log(format!(
                "{}: direct over IPv6 now ({})",
                redact::addr(pkt.key),
                redact::addr(pkt.from)
            )));
        }
        let alt_gen_before = self.alt_gen;
        let r = frames(self, cx, plain, pkt.now, acts);
        // Acknowledgements may have opened the window for data waiting, or asked for a
        // resend: sent now, not at the next tick. (An acknowledgement alone waits for
        // the tick, as a delayed one.)
        if r.is_ok() && self.stream.wants_send() {
            self.flush(cx, pkt.now);
        }
        match r {
            Ok(()) => DataOutcome::Handled {
                alt_changed: self.alt_gen != alt_gen_before,
                backlog: self.stream.backlog(),
            },
            Err(reason) => {
                let already_removed = std::mem::replace(&mut self.removed, true);
                let bridge = self.bridge.take_bridge();
                let leaving = reason == LEAVING;
                DataOutcome::Closed {
                    already_removed,
                    bridge,
                    leaving,
                    reason,
                }
            }
        }
    }

    /// Pure timer-tick transition for a single session (handshake retries, NAT port fan-out,
    /// liveness/keepalive, IPv6 advertisement/probing/fallback, and bridge finish/attach).
    pub(super) fn tick(
        &mut self,
        now: Instant,
        nat_stride: Option<i32>,
        cx: &mut Ctx,
        acts: &mut ActBuf,
        hooks: &mut impl TickHooks,
    ) -> TickOutcome {
        if self.removed {
            return TickOutcome::AlreadyRemoved;
        }
        if !self.handshake.is_confirmed() {
            let half_open = self.mode == Mode::Public
                && self.inbound
                && now.duration_since(self.created) >= PUBLIC_HALF_OPEN;
            if half_open || now.duration_since(self.created) >= self.punch_for {
                // One-way failures show in the log: they reached us, we never got
                // their confirmation (our packets aren't reaching them), or the other
                // way round.
                let reason = if self.inbound {
                    format!(
                        "{} was punching through to us, but the handshake never finished in {}s: our replies aren't reaching them (a one-way path)",
                        redact::addr(self.addr),
                        now.duration_since(self.created).as_secs()
                    )
                } else if self.handshake.peer().is_some() {
                    format!(
                        "{} answered our punch, but the handshake never finished in {}s",
                        redact::addr(self.addr),
                        now.duration_since(self.created).as_secs()
                    )
                } else {
                    String::new()
                };
                self.removed = true;
                return TickOutcome::Remove {
                    addr: self.addr,
                    bridge: self.bridge.take_bridge(),
                    was_up: false,
                    reason,
                };
            }
            // Fast at first, then once a second: the DHT hands out some junk
            // addresses, and a real peer that starts punching later gets an
            // answer at once anyway (an INIT is answered within 100 ms).
            let every = if now.duration_since(self.created) < INIT_FAST_FOR {
                INIT_EVERY
            } else {
                INIT_SLOW
            };
            if !self.punch_fanned
                && !self.inbound
                && self.handshake.peer().is_none()
                && self.relay_token.is_none()
                && self.addr.is_ipv4()
                && now.duration_since(self.created) >= PREDICT_AFTER
            {
                self.punch_fanned = true;
                self.punch_alts = Nat::predict_ports(self.addr.port(), nat_stride, 8)
                    .into_iter()
                    .map(|p| SocketAddr::new(self.addr.ip(), p))
                    .collect();
            }
            if self
                .last_init
                .is_none_or(|t| now.duration_since(t) >= every)
            {
                self.send_init(cx, now);
            }
            return TickOutcome::Handshaking;
        }
        if now.duration_since(self.last_rx) >= DEAD_AFTER {
            self.removed = true;
            let addr = self.addr;
            return TickOutcome::Remove {
                addr,
                bridge: self.bridge.take_bridge(),
                was_up: true,
                reason: format!(
                    "{} went quiet for {}s: dropped",
                    redact::addr(addr),
                    DEAD_AFTER.as_secs()
                ),
            };
        }
        if self
            .bridge
            .bridge()
            .is_some_and(|b| b.closed.load(Ordering::Relaxed))
        {
            self.send_close(cx, now, false);
            self.removed = true;
            let addr = self.addr;
            return TickOutcome::Remove {
                addr,
                bridge: self.bridge.take_bridge(),
                was_up: true,
                reason: format!("{}: the mesh connection closed", redact::addr(addr)),
            };
        }
        if self
            .bridge
            .bridge()
            .is_some_and(|b| b.eof.load(Ordering::Relaxed))
        {
            // Our mesh is done with this connection: close once the peer has had all of
            // it (a goodbye straight away could drop the tail still in flight).
            if let Some(since) = self.bridge.mark_finishing(now)
                && (self.stream.idle() || now.duration_since(since) >= FINISH_FOR)
            {
                self.send_close(cx, now, false);
                self.removed = true;
                let addr = self.addr;
                return TickOutcome::Remove {
                    addr,
                    bridge: self.bridge.take_bridge(),
                    was_up: true,
                    reason: format!("{}: the mesh connection finished", redact::addr(addr)),
                };
            }
        }
        self.flush(cx, now);
        if now.saturating_duration_since(self.last_tx()) >= KEEPALIVE {
            let ping = ping_frame(self, now);
            self.send_plain(cx, &ping, now);
        }
        if cx.sock6.is_some() {
            if now >= self.next_advert {
                let addrs6 = hooks.own_v6(now);
                if !addrs6.is_empty() {
                    self.send_plain(cx, &addrs6_frame(addrs6), now);
                    self.next_advert = now + ADVERT_EVERY;
                }
            }
            if self.path != self.addr {
                if now.duration_since(self.path_rx) >= PATH_QUIET {
                    let addr = self.addr;
                    acts.push(Act::Log(format!(
                        "{}: the IPv6 path went quiet: back to IPv4",
                        redact::addr(addr)
                    )));
                    self.set_path(addr);
                } else if now.duration_since(self.v4_ping) >= KEEPALIVE {
                    let ping = ping_frame(self, now);
                    let to = self.addr;
                    self.send_plain_to(cx, to, &ping, now);
                    self.v4_ping = now;
                }
            } else if self.probe_until.is_some_and(|t| now < t) && now >= self.next_probe {
                let ping = ping_frame(self, now);
                for a in self.alt.clone() {
                    self.send_plain_to(cx, a, &ping, now);
                }
                self.next_probe = now + PROBE_EVERY;
            }
        }
        let mut bridge_action = None;
        if let Some(id) = self.info.as_ref().map(|i| i.id)
            && let BridgeState::Idle { retry_at } = &mut self.bridge
            && now >= *retry_at
        {
            if hooks.host_knows(id) {
                *retry_at = now + Duration::from_secs(5);
            } else {
                let addr = self.addr;
                let epoch = self.epoch;
                self.bridge = BridgeState::Connecting;
                bridge_action = Some((addr, epoch, id));
            }
        }
        TickOutcome::Active {
            backlog: self.stream.backlog(),
            bridge_action,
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

/// Handles a data packet's frames. `Err` ends the session (an empty one: a goodbye).
pub(in crate::inet) fn frames(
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
                let Some((seq, rest)) = p.split_first_chunk::<4>() else {
                    return Err("bad segment".into());
                };
                let Some((len, rest)) = rest.split_first_chunk::<2>() else {
                    return Err("bad segment".into());
                };
                let seq = u32::from_le_bytes(*seq);
                let len = u16::from_le_bytes(*len) as usize;
                if len > stream::MAX_SEG_IN {
                    return Err("a segment bigger than any peerparty sends".into());
                }
                let data = rest.get(..len).ok_or("bad segment")?;
                p = &rest[len..];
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
                let Some((next, rest)) = p.split_first_chunk::<4>() else {
                    return Err("bad ack".into());
                };
                let Some((sack, rest)) = rest.split_first_chunk::<8>() else {
                    return Err("bad ack".into());
                };
                let next = u32::from_le_bytes(*next);
                let sack = u64::from_le_bytes(*sack);
                p = rest;
                s.stream.on_ack(next, sack, now);
            }
            F_DGRAM => {
                let Some((len, rest)) = p.split_first_chunk::<2>() else {
                    return Err("bad datagram".into());
                };
                let len = u16::from_le_bytes(*len) as usize;
                let data = rest.get(..len).ok_or("bad datagram")?;
                p = &rest[len..];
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
                let Some((t, rest)) = p.split_first_chunk::<8>() else {
                    return Err("bad ping".into());
                };
                p = rest;
                if !std::mem::replace(&mut ponged, true) {
                    let mut pong = [0u8; 9];
                    pong[0] = F_PONG;
                    pong[1..9].copy_from_slice(t);
                    s.send_plain(cx, &pong, now);
                }
            }
            F_PONG => {
                let Some((t, rest)) = p.split_first_chunk::<8>() else {
                    return Err("bad pong".into());
                };
                let t = u64::from_le_bytes(*t);
                p = rest;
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
                            let ip = [
                                c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8], c[9], c[10],
                                c[11], c[12], c[13], c[14], c[15],
                            ];
                            SocketAddr::from((
                                Ipv6Addr::from(ip),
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
