//! Shared internet-layer state, worker thread lifecycle, and lock-free relay/address caches.

use super::*;

pub(super) type AltSessionMap = HashMap<SocketAddr, Vec<(SocketAddr, Arc<SessionSlot>)>>;

/// Shared runtime state for the internet layer.
///
/// ## Lock ordering
///
/// Acquire locks strictly in ascending level order to prevent deadlocks:
/// 1. `disc` — discovery, DHT, STUN, and relay registration state.
/// 2. `sessions` — primary `SocketAddr -> Arc<SessionSlot>` map (read-mostly `RwLock`).
/// 3. `SessionSlot::inner` — per-session state machine. **Never** hold `sessions` while
///    locking `SessionSlot::inner`, and **never** acquire `sessions` while holding
///    `SessionSlot::inner` (always clone/insert/remove the `Arc<SessionSlot>`, drop the
///    `sessions` guard, then lock the slot).
/// 4. Leaf locks (never acquire any other `Shared` or `SessionSlot` lock while holding one,
///    never hold two leaf locks at once, and never hold across blocking I/O or host logs):
///    - `alt_sessions` — secondary IPv6 `F_ADDRS6` lookup index (`RwLock`).
///    - `abuse` — public-session rate limits, block/cooldown tables, and full-table log dedup.
///    - `control` — port mapping, relay address cold path, cached IPv6 addresses, ended
///      session queue, and session epoch counter.
///
/// `workers` and `naps` are independent lifecycle/sleep primitives that never acquire any
/// of the locks above. Atomics (`stop`, `stop_mapping`, `relay_addr_v4`, `nat_stride`) are
/// lock-free.
pub(super) struct Shared {
    pub(super) cfg: Config,
    pub(super) host: Arc<dyn Host>,
    pub(super) sock: UdpSocket,
    /// IPv6 (data packets only: sessions start over IPv4), when there is one.
    pub(super) sock6: Option<UdpSocket>,
    pub(super) local_port: u16,
    pub(super) me: PeerInfo,
    pub(super) room_id: [u8; 8],
    pub(super) init_key: [u8; 32],
    pub(super) psk: [u8; 32],
    pub(super) stop: AtomicBool,
    /// Level 2: per-session slots behind a read-mostly map lock.
    pub(super) sessions: RwLock<HashMap<SocketAddr, Arc<SessionSlot>>>,
    /// Level 4 (leaf): secondary O(1) index from a peer's advertised IPv6 alternate
    /// address (`F_ADDRS6`) to `(primary_key, slot)` candidates.
    pub(super) alt_sessions: RwLock<AltSessionMap>,
    pub(super) workers: Arc<Workers>,
    pub(super) naps: Naps,
    /// Level 1: discovery, DHT, STUN, and relay registration state.
    pub(super) disc: Mutex<Disc>,
    /// Public sessions.
    pub(super) pubs: Option<PubState>,
    pub(super) max_sessions: usize,
    /// Level 4 (leaf): public-session abuse protection (rate limits, block/cooldown tables,
    /// and full-table log deduplication).
    pub(super) abuse: Mutex<AbuseGuard>,
    /// Level 4 (leaf): control, reachability, and lifecycle bookkeeping (port mapping,
    /// relay address cold path, cached IPv6 addresses, ended queue, and epoch counter).
    pub(super) control: Mutex<ControlState>,
    /// No more mappings: stopping, or the game exits.
    pub(super) stop_mapping: AtomicBool,
    /// Rooms' signing key and pins (None for public sessions, which have `pubs`).
    pub(super) room_sig: Option<RoomSig>,
    /// Our sockets' ports are ours, not the game's: the typed-IP forwarder never delivers
    /// a peer's traffic to them (see `own`).
    pub(super) _own: Vec<crate::own::Held>,
    /// Public sessions' stateless rotating HMAC cookie jar (`COOKIE_FOR`).
    pub(super) cookie_jar: CookieJar,
    /// Lock-free cache for `control.relay_addr` (`0` = none, bit 48 = IPv4, bit 49 = IPv6 fallback).
    pub(super) relay_addr_v4: AtomicU64,
    pub(super) relay_room_tag: [u8; 16],
    pub(super) relay_token: [u8; 16],
    /// Cached STUN port-allocation stride (lock-free read from `tick_sessions`).
    pub(super) nat_stride: AtomicI32,
}

/// A room's signing key (see Config::room_key).
pub(super) struct RoomSig {
    pub(super) key: Arc<public::IdentityKey>,
}

pub(super) struct PubState {
    pub(super) key: Arc<public::IdentityKey>,
    pub(super) fp: String,
    pub(super) blocked: Arc<public::Blocklist>,
    pub(super) pins: Arc<public::Pins>,
    pub(super) friends: Arc<public::Blocklist>,
    pub(super) friends_only: bool,
}

/// The internet layer's threads, counted while they run so `Inet::stop` can wait for
/// them: once they have, nothing but the `Inet` holds the sockets, and dropping it closes
/// them (its port is free at once for the next start).
#[derive(Default)]
pub(super) struct Workers {
    pub(super) running: Mutex<usize>,
    pub(super) idle: Condvar,
    pub(super) handles: Mutex<Vec<thread::JoinHandle<()>>>,
}

/// Counts a worker out when its thread ends (after everything it held is dropped).
struct Done(Arc<Workers>);

impl Drop for Done {
    fn drop(&mut self) {
        let mut n = self.0.running.lock();
        *n = n.saturating_sub(1);
        if *n == 0 {
            self.0.idle.notify_all();
        }
    }
}

impl Workers {
    /// Waits up to `limit` for every worker to end; whether they did.
    pub(super) fn wait_idle(&self, limit: Duration) -> bool {
        let n = self.running.lock();
        let (n, _) = self.idle.wait_timeout_while(n, limit, |n| *n > 0);
        *n == 0
    }
}

/// How the layer's periodic threads sleep: woken at once when it stops.
#[derive(Default)]
pub(super) struct Naps {
    pub(super) stopping: Mutex<bool>,
    pub(super) wake: Condvar,
}

impl Naps {
    /// Sleeps `d`, or until `stop`; whether we're stopping.
    pub(super) fn nap(&self, d: Duration) -> bool {
        let g = self.stopping.lock();
        if *g {
            return true;
        }
        *self.wake.wait_timeout(g, d).0
    }

    pub(super) fn stop(&self) {
        *self.stopping.lock() = true;
        self.wake.notify_all();
    }
}

/// Runs `f` on a thread of its own, counted in `sh.workers` (see `Workers`).
pub(super) fn spawn(
    sh: &Arc<Shared>,
    name: &str,
    f: impl FnOnce(Arc<Shared>) + Send + 'static,
) -> io::Result<()> {
    let w = sh.workers.clone();
    *w.running.lock() += 1;
    let done = Done(w.clone());
    let sh = sh.clone();
    match thread::Builder::new().name(name.into()).spawn(move || {
        let _done = done;
        f(sh);
    }) {
        Ok(h) => {
            let mut hs = w.handles.lock();
            hs.retain(|h| !h.is_finished());
            hs.push(h);
            Ok(())
        }
        // The closure (and its count) went with the failed spawn.
        Err(e) => Err(e),
    }
}

/// Tagged encoding for `Shared::relay_addr_v4`:
/// - `0`: no relay address (`None`) — lock-free.
/// - `RELAY_V4_PRESENT | (ipv4 << 16) | port`: IPv4 relay address — lock-free.
/// - `RELAY_V6_FALLBACK`: IPv6 relay address — read under `Shared::relay_addr`.
const RELAY_V4_PRESENT: u64 = 1u64 << 48;
const RELAY_V6_FALLBACK: u64 = 1u64 << 49;

fn pack_relay_addr(addr: Option<SocketAddr>) -> u64 {
    match addr {
        None => 0,
        Some(SocketAddr::V4(v4)) => {
            RELAY_V4_PRESENT | (u64::from(u32::from(*v4.ip())) << 16) | u64::from(v4.port())
        }
        Some(SocketAddr::V6(_)) => RELAY_V6_FALLBACK,
    }
}

impl Shared {
    pub(super) fn mode(&self) -> Mode {
        if self.pubs.is_some() {
            Mode::Public
        } else {
            Mode::Room
        }
    }

    /// Wakes the threads blocked receiving on our sockets (they see `stop`).
    pub(super) fn wake_receivers(&self) {
        let _ = self
            .sock
            .send_to(&[0], (Ipv4Addr::LOCALHOST, self.local_port));
        if let Some(s) = &self.sock6
            && let Ok(a) = s.local_addr()
        {
            let _ = s.send_to(&[0], (Ipv6Addr::LOCALHOST, a.port()));
        }
    }
    pub(super) fn new_keys_cooling(&self, ip: IpAddr, now: Instant) -> bool {
        self.abuse.lock().new_keys_cooling(ip, now)
    }

    pub(super) fn is_blocked_addr(&self, a: SocketAddr, now: Instant) -> bool {
        self.abuse.lock().is_blocked_addr(a, now)
    }

    pub(super) fn block_addr(&self, a: SocketAddr, fp: Option<&str>, now: Instant) {
        self.abuse.lock().block_addr(a, fp, now);
    }

    pub(super) fn allow_init(&self, ip: IpAddr, now: Instant) -> bool {
        self.abuse.lock().allow_init(ip, now)
    }

    pub(super) fn allow_cookie(&self, now: Instant) -> bool {
        self.abuse.lock().allow_cookie(now)
    }

    pub(super) fn record_full_logged(&self, addr: SocketAddr) -> bool {
        self.abuse.lock().record_full_logged(addr)
    }

    pub(super) fn reject_addr(&self, addr: SocketAddr, ttl: Duration, is_dup: bool, now: Instant) {
        self.abuse.lock().reject_addr(addr, ttl, is_dup, now);
    }

    pub(super) fn is_rejected_addr(&self, addr: SocketAddr, now: Instant) -> bool {
        self.abuse.lock().is_rejected_addr(addr, now)
    }

    pub(super) fn clear_dup_rejections(&self) {
        self.abuse.lock().clear_dup_rejections();
    }

    pub(super) fn allow_punch_log(
        &self,
        addr: SocketAddr,
        kind: PunchLogKind,
        now: Instant,
    ) -> bool {
        self.abuse.lock().allow_punch_log(addr, kind, now)
    }

    pub(super) fn set_relay_addr(&self, addr: Option<SocketAddr>) {
        let mut guard = self.control.lock();
        guard.relay_addr = addr;
        self.relay_addr_v4
            .store(pack_relay_addr(addr), Ordering::Release);
    }

    pub(super) fn relay_addr(&self) -> Option<SocketAddr> {
        let raw = self.relay_addr_v4.load(Ordering::Acquire);
        if raw == 0 {
            return None;
        }
        if raw & RELAY_V4_PRESENT != 0 {
            let ip = Ipv4Addr::from((raw >> 16) as u32);
            let port = raw as u16;
            return Some(SocketAddr::V4(SocketAddrV4::new(ip, port)));
        }
        self.control.lock().relay_addr
    }

    pub(super) fn cx(&self) -> Ctx<'_> {
        self.cx_with_relay(true)
    }

    pub(super) fn cx_direct(&self) -> Ctx<'_> {
        self.cx_with_relay(false)
    }

    fn cx_with_relay(&self, need_relay: bool) -> Ctx<'_> {
        Ctx {
            sock: &self.sock,
            sock6: self.sock6.as_ref(),
            allow_private: self.cfg.allow_private,
            room_id: self.room_id,
            init_key: &self.init_key,
            psk: &self.psk,
            me: &self.me,
            #[cfg(any(test, feature = "test-util"))]
            loss: self.cfg.loss_percent,
            signer: match (&self.pubs, &self.room_sig) {
                (Some(p), _) => Some(&*p.key),
                (None, Some(r)) => Some(&*r.key),
                (None, None) => None,
            },
            relay: if need_relay {
                self.relay_addr()
                    .map(|a| (a, self.relay_room_tag, self.relay_token))
            } else {
                None
            },
            tx: None,
        }
    }

    pub(super) fn cx_batched<'a>(&'a self, tx: &'a mut TxBatch) -> Ctx<'a> {
        let mut cx = self.cx();
        cx.tx = Some(tx);
        cx
    }

    pub(super) fn nat_stride(&self) -> Option<i32> {
        let v = self.nat_stride.load(Ordering::Relaxed);
        (v != 0).then_some(v)
    }

    pub(super) fn log(&self, s: &str) {
        self.host.log(&format!("inet {s}"));
    }

    /// Our IPv6 addresses for peers: the one the OS would use toward the internet (when
    /// global), and loopback in tests. Looked up once a minute.
    pub(super) fn own_v6(&self, now: Instant) -> Vec<SocketAddr> {
        let Some(port) = self
            .sock6
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .map(|a| a.port())
        else {
            return Vec::new();
        };
        if let Some(cached) = self.control.lock().cached_own6(now) {
            return cached;
        }
        let mut v = Vec::new();
        if !crate::loopback_only()
            && let Ok(u) = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))
            && u.connect((
                Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888),
                53,
            ))
            .is_ok()
            && let Ok(a) = u.local_addr()
        {
            let a = SocketAddr::new(a.ip(), port);
            if usable_v6(a, false) {
                v.push(a);
            }
        }
        if self.cfg.allow_private {
            v.push(SocketAddr::from((Ipv6Addr::LOCALHOST, port)));
        }
        self.control.lock().set_own6(now, v.clone());
        v
    }

    pub(super) fn epoch(&self) -> u64 {
        self.control.lock().next_epoch()
    }

    pub(super) fn push_ended(&self, addr: SocketAddr, up: bool) {
        self.control.lock().push_ended(addr, up);
    }

    pub(super) fn take_ended(&self) -> Vec<(SocketAddr, bool)> {
        self.control.lock().take_ended()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.psk.zeroize();
        self.init_key.zeroize();
    }
}
