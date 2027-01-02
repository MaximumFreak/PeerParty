//! Pure, lock-free per-session protocol state machine.
//!
//! Everything here operates solely on a single [`Session`] (plus explicit inputs, a socket/batch
//! [`Ctx`], and a post-lock [`ActBuf`]) without touching `Shared::sessions`, `Shared::alt_sessions`,
//! or any concurrent registry lock.

use super::packet::*;
use crate::inet::*;

mod frames;
mod transitions;

pub(in crate::inet) use frames::frames;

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
/// - `0`: fall back to `path_cold` (IPv6 direct or relayed `(addr, relay_token)`).
const PATH_V4_DIRECT: u64 = 1u64 << 48;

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
            0
        } else {
            match path {
                SocketAddr::V4(v4) => {
                    PATH_V4_DIRECT | (u64::from(u32::from(*v4.ip())) << 16) | u64::from(v4.port())
                }
                SocketAddr::V6(_) => 0,
            }
        };
        self.path_v4.store(packed, Ordering::Release);
    }

    pub(crate) fn route(&self) -> (SocketAddr, Option<[u8; 16]>) {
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

    #[cfg(test)]
    pub(in crate::inet) fn send_dgram(&self, keys: &Keys, cx: &mut Ctx, data: &[u8], now: Instant) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let (to, relay_tok) = self.route();
        self.send_dgram_to(keys, cx, to, relay_tok, data, now);
    }

    pub(in crate::inet) fn send_dgram_to(
        &self,
        keys: &Keys,
        cx: &mut Ctx<'_>,
        to: SocketAddr,
        relay_tok: Option<[u8; 16]>,
        data: &[u8],
        now: Instant,
    ) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let c = self.next_counter();
        let payload_len = data.len().min(u16::MAX as usize);
        let ad = HEAD + 8;
        let plain_len = 3 + payload_len;
        let total = ad + plain_len + 16;
        let fill = |buf: &mut [u8]| -> Option<()> {
            buf.get_mut(..HEAD)?.copy_from_slice(&head(T_DATA));
            buf.get_mut(HEAD..ad)?.copy_from_slice(&c.to_le_bytes());
            *buf.get_mut(ad)? = F_DGRAM;
            buf.get_mut(ad + 1..ad + 3)?
                .copy_from_slice(&(payload_len as u16).to_le_bytes());
            buf.get_mut(ad + 3..ad + 3 + payload_len)?
                .copy_from_slice(data.get(..payload_len)?);
            Some(())
        };
        let mut stack = [0u8; 2048];
        if let (Some(dst), Some((r_addr, r_tag, src))) = (relay_tok, cx.relay)
            && total + relay::FORWARD_HEAD_LEN <= relay::MAX_RELAY_PACKET.min(stack.len())
            && let Some(body) = stack.get_mut(relay::FORWARD_HEAD_LEN..)
        {
            if fill(body).is_none() {
                return;
            }
            let Some(n) = keys.seal_in_place_slice(c, body, ad, plain_len) else {
                return;
            };
            if relay::encode_forward_header_into(&r_tag, &src, &dst, &mut stack).is_none() {
                return;
            }
            if let Some(pkt) = stack.get(..relay::FORWARD_HEAD_LEN + n) {
                cx.send(r_addr, pkt);
            }
        } else if total <= stack.len() {
            if fill(&mut stack).is_none() {
                return;
            }
            let Some(n) = keys.seal_in_place_slice(c, &mut stack, ad, plain_len) else {
                return;
            };
            if let Some(pkt) = stack.get(..n) {
                cx.send_session(to, relay_tok, pkt);
            }
        } else {
            std::thread_local! {
                static OVERSIZE_DGRAM_BUF: std::cell::RefCell<Vec<u8>> =
                    const { std::cell::RefCell::new(Vec::new()) };
            }
            let sent = OVERSIZE_DGRAM_BUF.with(|cell| {
                let mut p = cell.borrow_mut();
                p.clear();
                p.resize(ad + plain_len, 0);
                if fill(&mut p).is_none() {
                    return false;
                }
                if keys.seal_in_place(c, &mut p, ad).is_none() {
                    return false;
                }
                cx.send_session(to, relay_tok, &p);
                true
            });
            if !sent {
                return;
            }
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
            BridgeState::Attached(_) => match std::mem::replace(self, BridgeState::Connecting) {
                BridgeState::Attached(bridge) => {
                    *self = BridgeState::Finishing { bridge, since: now };
                    Some(now)
                }
                other => {
                    *self = other;
                    None
                }
            },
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

/// Inbound `T_CONFIRM` packet fields passed into [`Session::verify_confirm`].
pub(super) struct ConfirmInput<'a> {
    pub(super) sender: [u8; 48],
    pub(super) target: [u8; 48],
    pub(super) ad: &'a [u8],
    pub(super) sealed: &'a mut [u8],
    pub(super) tag: &'a str,
    pub(super) room_id: &'a [u8; 8],
    pub(super) psk: &'a [u8; 32],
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
        let mut buf = [0u8; HEAD + 8 + 48 + 16 + 16];
        let mut len = 0usize;
        let push = |buf: &mut [u8], len: &mut usize, src: &[u8]| {
            if let Some(dst) = buf.get_mut(*len..len.saturating_add(src.len())) {
                dst.copy_from_slice(src);
                *len = len.saturating_add(src.len());
            }
        };
        let hdr = head(T_INIT);
        push(&mut buf, &mut len, &hdr);
        push(&mut buf, &mut len, &cx.room_id);
        push(&mut buf, &mut len, &self.eph.blob);
        if let Some(c) = &self.cookie {
            push(&mut buf, &mut len, c);
        }
        let tag = crypto::mac16(cx.init_key, &[buf.get(..len).unwrap_or(buf.as_slice())]);
        push(&mut buf, &mut len, &tag);
        let pkt = buf.get(..len).unwrap_or(buf.as_slice());
        cx.send_session(self.addr, self.relay_token, pkt);
        if self.relay_token.is_none() {
            for &alt in &self.punch_alts {
                cx.send(alt, pkt);
            }
        }
        self.last_init = Some(now);
    }

    pub(in crate::inet) fn send_confirm(&mut self, cx: &mut Ctx, now: Instant) {
        let Some((peer, keys)) = self.handshake.peer_and_keys() else {
            return;
        };
        let hdr = head(T_CONFIRM);
        let body = match cx.signer {
            Some(k) => public::advert(k, &cx.room_id, &self.eph.blob, peer, &cx.me.encode()),
            None => cx.me.encode(),
        };
        let ad_len = hdr.len() + cx.room_id.len() + self.eph.blob.len() + peer.len();
        let plain_len = body.len();
        let total = ad_len + plain_len + 16;
        let mut stack = [0u8; 2048];
        if total <= stack.len() {
            let mut pos = 0usize;
            let mut ok = true;
            for part in [
                hdr.as_slice(),
                cx.room_id.as_slice(),
                self.eph.blob.as_slice(),
                peer,
                body.as_slice(),
            ] {
                let end = pos.saturating_add(part.len());
                if let Some(dst) = stack.get_mut(pos..end) {
                    dst.copy_from_slice(part);
                    pos = end;
                } else {
                    ok = false;
                    break;
                }
            }
            if !ok {
                return;
            }
            let Some(n) =
                keys.seal_in_place_slice(crypto::CONFIRM_COUNTER, &mut stack, ad_len, plain_len)
            else {
                return;
            };
            if let Some(pkt) = stack.get(..n) {
                cx.send_session(self.addr, self.relay_token, pkt);
            }
        } else {
            let p = &mut self.tx_scratch;
            p.clear();
            p.reserve(total);
            p.extend_from_slice(&hdr);
            p.extend_from_slice(&cx.room_id);
            p.extend_from_slice(&self.eph.blob);
            p.extend_from_slice(peer);
            p.extend_from_slice(&body);
            if keys
                .seal_in_place(crypto::CONFIRM_COUNTER, p, ad_len)
                .is_none()
            {
                return;
            }
            cx.send_session(self.addr, self.relay_token, p);
        }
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
            if let Some(h) = stack.get_mut(..HEAD) {
                h.copy_from_slice(&head(T_DATA));
            } else {
                return;
            }
            if let Some(cb) = stack.get_mut(HEAD..ad) {
                cb.copy_from_slice(&c.to_le_bytes());
            } else {
                return;
            }
            if let Some(pl) = stack.get_mut(ad..ad + plain.len()) {
                pl.copy_from_slice(plain);
            } else {
                return;
            }
            let Some(n) = keys.seal_in_place_slice(c, &mut stack, ad, plain.len()) else {
                return;
            };
            if let Some(pkt) = stack.get(..n) {
                cx.send_session(to, relay_tok, pkt);
            }
        } else {
            let p = &mut self.tx_scratch;
            p.clear();
            p.reserve(total);
            p.extend_from_slice(&head(T_DATA));
            p.extend_from_slice(&c.to_le_bytes());
            p.extend_from_slice(plain);
            if keys.seal_in_place(c, p, ad).is_none() {
                return;
            }
            cx.send_session(to, relay_tok, p);
        }
        // Only what goes the path counts toward its keepalive: probes of other addresses
        // don't keep the path's NAT mapping open.
        if to == self.path {
            self.note_tx(now);
        }
    }

    /// Sends the stream's segments and acknowledgements, packed into packets.
    pub(in crate::inet) fn flush(&mut self, cx: &mut Ctx, now: Instant) {
        self.stream.poll_into(now, &mut self.tx_out);
        if self.tx_out.is_empty() {
            return;
        }
        let Some(keys) = self.handshake.keys() else {
            return;
        };
        const AD: usize = HEAD + 8;
        let mut pkt = [0u8; AD + MAX_PLAIN + 16];
        let mut plain_len = 0usize;
        let (stream, tx_out, tx_state, last_tx, tx_scratch) = (
            &self.stream,
            &self.tx_out,
            &self.tx_state,
            &mut self.last_tx,
            &mut self.tx_scratch,
        );
        let path = self.path;
        let addr = self.addr;
        let relay_tok = (path == addr).then_some(self.relay_token).flatten();
        let mut seal_and_send_pkt = |cx: &mut Ctx, buf: &mut [u8], len: usize| {
            let c = tx_state.next_counter();
            let Some(h) = buf.get_mut(..HEAD) else {
                return;
            };
            h.copy_from_slice(&head(T_DATA));
            let Some(cb) = buf.get_mut(HEAD..AD) else {
                return;
            };
            cb.copy_from_slice(&c.to_le_bytes());
            let Some(n) = keys.seal_in_place_slice(c, buf, AD, len) else {
                return;
            };
            if let Some(out) = buf.get(..n) {
                cx.send_session(path, relay_tok, out);
            }
            *last_tx = now;
            tx_state.note_tx(now);
        };

        for i in 0..tx_out.len() {
            let Some(&item) = tx_out.get(i) else {
                break;
            };
            let (seg_data, frame_len) = match item {
                stream::TxItem::Seg { seq } => {
                    let Some(data) = stream.segment_data(seq) else {
                        continue;
                    };
                    (Some((seq, data)), 7 + data.len())
                }
                stream::TxItem::Ack { .. } => (None, 13),
            };
            if plain_len + frame_len > MAX_PLAIN && plain_len > 0 {
                seal_and_send_pkt(cx, &mut pkt, plain_len);
                plain_len = 0;
            }
            if frame_len > MAX_PLAIN {
                // ACK frames are fixed 13 bytes and always fit inside MAX_PLAIN.
                let Some((seq, data)) = seg_data else {
                    continue;
                };
                tx_scratch.clear();
                tx_scratch.reserve(AD + frame_len + 16);
                tx_scratch.resize(AD, 0);
                tx_scratch.push(F_SEG);
                tx_scratch.extend_from_slice(&seq.to_le_bytes());
                tx_scratch.extend_from_slice(&(data.len() as u16).to_le_bytes());
                tx_scratch.extend_from_slice(data);
                tx_scratch.resize(AD + frame_len + 16, 0);
                seal_and_send_pkt(cx, tx_scratch, frame_len);
                continue;
            }
            let Some(dst) = pkt.get_mut(AD + plain_len..AD + plain_len + frame_len) else {
                continue;
            };
            match (item, seg_data) {
                (stream::TxItem::Seg { .. }, Some((seq, data))) => {
                    let Some((tag, rest)) = dst.split_first_mut() else {
                        continue;
                    };
                    let Some((sb, rest)) = rest.split_at_mut_checked(4) else {
                        continue;
                    };
                    let Some((lb, pl)) = rest.split_at_mut_checked(2) else {
                        continue;
                    };
                    *tag = F_SEG;
                    sb.copy_from_slice(&seq.to_le_bytes());
                    lb.copy_from_slice(&(data.len() as u16).to_le_bytes());
                    pl.copy_from_slice(data);
                }
                (stream::TxItem::Ack { next, sack }, _) => {
                    let Some((tag, rest)) = dst.split_first_mut() else {
                        continue;
                    };
                    let Some((nb, sb)) = rest.split_at_mut_checked(4) else {
                        continue;
                    };
                    *tag = F_ACK;
                    nb.copy_from_slice(&next.to_le_bytes());
                    sb.copy_from_slice(&sack.to_le_bytes());
                }
                (stream::TxItem::Seg { .. }, None) => continue,
            }
            plain_len += frame_len;
        }
        if plain_len > 0 {
            seal_and_send_pkt(cx, &mut pkt, plain_len);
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
    pub(in crate::inet) fn deliver(&mut self, data: &[u8]) -> Result<(), frames::FrameError> {
        frames::deliver_bytes(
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
}
