//! Public-session abuse protection, stateless rotating HMAC cookies, and control bookkeeping.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use super::{ADVERT_EVERY, crypto, portmap, public};

/// Handshakes (a new session or new keys) per internet address: a burst, then per second.
const PUBLIC_INIT_BURST: f32 = 32.0;
const PUBLIC_INIT_RATE: f32 = 8.0;
/// Cookies sent in all, whatever the addresses: a burst, then per second.
const COOKIE_BURST: f32 = 64.0;
const COOKIE_RATE: f32 = 32.0;
/// How long a blocked player's address is ignored.
const BLOCKED_FOR: Duration = Duration::from_secs(600);
/// How many blocks remember the address they dropped (`AbuseGuard::recent_blocks`).
const RECENT_BLOCKS: usize = 64;
/// After a block, how long keys we've never seen are refused from that player's internet
/// address (one coming back with a new key). Known keys and friends still get in.
const NEW_KEY_COOLDOWN: Duration = Duration::from_secs(1800);

/// Rate limits, temporary block/cooldown tables, and full-table log deduplication
/// for public-session abuse protection. Always a leaf lock (Level 4).
pub(super) struct AbuseGuard {
    /// Handshakes per internet address (public sessions).
    limit: public::RateLimit,
    /// Cookies sent in all, whatever the addresses (one bucket for all addresses).
    cookies: public::RateLimit,
    /// Addresses of blocked players, ignored for `BLOCKED_FOR`.
    blocked_addrs: HashMap<SocketAddr, Instant>,
    /// Internet addresses of blocked players: no new keys from them for `NEW_KEY_COOLDOWN`.
    cooldown: HashMap<IpAddr, Instant>,
    /// The addresses players were dropped from when blocked (newest last, at most
    /// `RECENT_BLOCKS`), so an unblock forgives them too.
    recent_blocks: VecDeque<(String, SocketAddr)>,
    /// Addresses whose handshake was turned away with every session in use, logged once
    /// while retained (FIFO, at most `MAX_FULL_LOGGED`).
    full_logged: HashSet<SocketAddr>,
    /// Insertion order for `full_logged` so the oldest entry is evicted when full.
    full_logged_order: VecDeque<SocketAddr>,
}

impl AbuseGuard {
    pub(super) fn new() -> Self {
        Self {
            limit: public::RateLimit::new(PUBLIC_INIT_BURST, PUBLIC_INIT_RATE),
            cookies: public::RateLimit::new(COOKIE_BURST, COOKIE_RATE),
            blocked_addrs: HashMap::new(),
            cooldown: HashMap::new(),
            recent_blocks: VecDeque::new(),
            full_logged: HashSet::new(),
            full_logged_order: VecDeque::new(),
        }
    }

    pub(super) fn allow_init(&mut self, ip: IpAddr, now: Instant) -> bool {
        self.limit.allow(ip, now)
    }

    pub(super) fn allow_cookie(&mut self, now: Instant) -> bool {
        self.cookies.allow(IpAddr::V4(Ipv4Addr::UNSPECIFIED), now)
    }

    pub(super) fn new_keys_cooling(&mut self, ip: IpAddr, now: Instant) -> bool {
        let key = public::limit_key(ip);
        if let Some(until) = self.cooldown.get(&key).copied() {
            if until > now {
                return true;
            }
            self.cooldown.remove(&key);
        }
        false
    }

    pub(super) fn is_blocked_addr(&mut self, addr: SocketAddr, now: Instant) -> bool {
        if let Some(until) = self.blocked_addrs.get(&addr).copied() {
            if until > now {
                return true;
            }
            self.blocked_addrs.remove(&addr);
        }
        false
    }

    /// Ignores a blocked player's address for a while, remembered under its fingerprint
    /// so unblocking forgives it (whichever way the block found it).
    pub(super) fn block_addr(&mut self, addr: SocketAddr, fp: Option<&str>, now: Instant) {
        if let Some(fp) = fp.and_then(public::normalize_fingerprint) {
            if self.recent_blocks.len() >= RECENT_BLOCKS {
                self.recent_blocks.pop_front();
            }
            self.recent_blocks.push_back((fp, addr));
        }
        if let Some(slot) = self.blocked_addrs.get_mut(&addr) {
            *slot = now + BLOCKED_FOR;
        } else {
            if self.blocked_addrs.len() >= 4096 {
                self.blocked_addrs.retain(|_, until| *until > now);
            }
            if self.blocked_addrs.len() < 4096 {
                self.blocked_addrs.insert(addr, now + BLOCKED_FOR);
            }
        }
        let key = public::limit_key(addr.ip());
        if let Some(slot) = self.cooldown.get_mut(&key) {
            *slot = now + NEW_KEY_COOLDOWN;
        } else {
            if self.cooldown.len() >= 4096 {
                self.cooldown.retain(|_, until| *until > now);
            }
            if self.cooldown.len() < 4096 {
                self.cooldown.insert(key, now + NEW_KEY_COOLDOWN);
            }
        }
    }

    /// Forgives any addresses recorded for normalized fingerprint `norm_fp`, returning
    /// them so discovery can immediately punch them again.
    pub(super) fn unblock_fingerprint(&mut self, norm_fp: &str) -> Vec<SocketAddr> {
        let mut addrs = Vec::new();
        self.recent_blocks.retain(|(f, a)| {
            if f == norm_fp {
                addrs.push(*a);
                false
            } else {
                true
            }
        });
        for a in &addrs {
            if !self.recent_blocks.iter().any(|(_, other)| other == a) {
                self.blocked_addrs.remove(a);
            }
            let key = public::limit_key(a.ip());
            if !self
                .recent_blocks
                .iter()
                .any(|(_, other)| public::limit_key(other.ip()) == key)
            {
                self.cooldown.remove(&key);
            }
        }
        addrs
    }

    /// Records `addr` as having been logged for a full session table, returning `true`
    /// if it was not already tracked (FIFO-bounded at `MAX_FULL_LOGGED` entries).
    pub(super) fn record_full_logged(&mut self, addr: SocketAddr) -> bool {
        if self.full_logged.contains(&addr) {
            return false;
        }
        if self.full_logged_order.len() >= MAX_FULL_LOGGED
            && let Some(oldest) = self.full_logged_order.pop_front()
        {
            self.full_logged.remove(&oldest);
        }
        self.full_logged_order.push_back(addr);
        self.full_logged.insert(addr)
    }
}

/// Maximum number of full-table log entries retained in `AbuseGuard::full_logged`.
const MAX_FULL_LOGGED: usize = 1024;

/// Result of recording a port-mapping update under `ControlState`.
pub(super) enum MappingUpdate {
    /// Port mapping is shutting down; caller should remove the returned mapping outside the lock.
    Stopped(Option<portmap::Mapping>),
    /// Mapping note changed; caller should log and refresh discovery outside the lock.
    Changed,
    /// Mapping note did not change.
    Unchanged,
}

/// Maximum number of ended sessions buffered in `ControlState::ended` between
/// `disc_tick` calls; oldest entries are dropped when full.
const MAX_ENDED: usize = 1024;

/// Low-frequency control, reachability, and lifecycle bookkeeping shared across internet
/// worker threads. Always a leaf lock (Level 4); never hold across network I/O or host logs.
#[derive(Default)]
pub(super) struct ControlState {
    /// The port the router forwards to us.
    pub(super) mapping: Option<portmap::Mapping>,
    /// Human-readable status of the last port-mapping attempt.
    pub(super) map_note: Option<String>,
    /// Resolved address of the configured UDP relay (cold path for IPv6 and writer lock;
    /// paired with the lock-free `Shared::relay_addr_v4` fast path).
    pub(super) relay_addr: Option<SocketAddr>,
    /// Cached IPv6 addresses as `F_ADDRS6` sends them, and when they were looked up.
    own6: (Option<Instant>, Vec<SocketAddr>),
    /// Sessions that ended since the last `disc_tick`, as `(addr, was_up)` (capped at `MAX_ENDED`).
    ended: VecDeque<(SocketAddr, bool)>,
    /// Monotonic session epoch counter.
    next_gen: u64,
}

impl ControlState {
    pub(super) fn next_epoch(&mut self) -> u64 {
        self.next_gen += 1;
        self.next_gen
    }

    pub(super) fn push_ended(&mut self, addr: SocketAddr, up: bool) {
        while self.ended.len() >= MAX_ENDED {
            self.ended.pop_front();
        }
        self.ended.push_back((addr, up));
    }

    pub(super) fn take_ended(&mut self) -> Vec<(SocketAddr, bool)> {
        Vec::from(std::mem::take(&mut self.ended))
    }

    pub(super) fn cached_own6(&self, now: Instant) -> Option<Vec<SocketAddr>> {
        self.own6
            .0
            .is_some_and(|t| now.duration_since(t) < ADVERT_EVERY)
            .then(|| self.own6.1.clone())
    }

    pub(super) fn set_own6(&mut self, now: Instant, addrs: Vec<SocketAddr>) {
        self.own6 = (Some(now), addrs);
    }

    pub(super) fn update_mapping(
        &mut self,
        m: Option<portmap::Mapping>,
        note: String,
        stopped: bool,
    ) -> MappingUpdate {
        if stopped {
            return MappingUpdate::Stopped(m);
        }
        self.mapping = m;
        if self.map_note.as_deref() != Some(note.as_str()) {
            self.map_note = Some(note);
            MappingUpdate::Changed
        } else {
            MappingUpdate::Unchanged
        }
    }
}

/// Rotating stateless HMAC cookie issuer/verifier (accepting the current and previous
/// `ttl` time slots).
pub(super) struct CookieJar {
    secret: [u8; 32],
    t0: Instant,
    ttl: Duration,
}

impl CookieJar {
    pub(super) fn new(now: Instant, ttl: Duration) -> Self {
        Self {
            secret: crypto::random_array(),
            t0: now,
            ttl,
        }
    }

    fn slot(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.t0).as_secs() / self.ttl.as_secs().max(1)
    }

    fn mac_parts(from: SocketAddr) -> ([u8; 16], [u8; 2]) {
        let ip = match from.ip() {
            IpAddr::V4(v) => v.to_ipv6_mapped().octets(),
            IpAddr::V6(v) => v.octets(),
        };
        (ip, from.port().to_le_bytes())
    }

    pub(super) fn make(&self, from: SocketAddr, tag: &[u8], now: Instant) -> [u8; 16] {
        let (ip, port) = Self::mac_parts(from);
        let slot = self.slot(now).to_le_bytes();
        crypto::mac16(&self.secret, &[&ip, &port, tag, &slot])
    }

    pub(super) fn verify(&self, from: SocketAddr, tag: &[u8], cookie: &[u8], now: Instant) -> bool {
        let (ip, port) = Self::mac_parts(from);
        let slot = self.slot(now);
        [Some(slot), slot.checked_sub(1)]
            .into_iter()
            .flatten()
            .any(|s| {
                let s = s.to_le_bytes();
                crypto::mac16_ok(&self.secret, &[&ip, &port, tag, &s], cookie)
            })
    }
}

impl Drop for CookieJar {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.secret.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_addr_prunes_expired_and_refreshes_existing_at_capacity() {
        let mut guard = AbuseGuard::new();
        let t0 = Instant::now();
        for i in 0..4096u32 {
            let a = SocketAddr::from((Ipv4Addr::from(0x0A00_0000 | i), 40000));
            guard.block_addr(a, None, t0);
        }
        assert_eq!(guard.blocked_addrs.len(), 4096);
        assert_eq!(guard.cooldown.len(), 4096);

        // Refreshing an existing entry at capacity extends its TTL even before expiry.
        let first = SocketAddr::from((Ipv4Addr::from(0x0A00_0000), 40000));
        let t1 = t0 + Duration::from_secs(60);
        guard.block_addr(first, None, t1);
        assert_eq!(guard.blocked_addrs.get(&first), Some(&(t1 + BLOCKED_FOR)));
        assert_eq!(
            guard.cooldown.get(&public::limit_key(first.ip())),
            Some(&(t1 + NEW_KEY_COOLDOWN))
        );

        // Once the other entries expire, blocking a new address prunes them and succeeds.
        let t2 = t0 + NEW_KEY_COOLDOWN + Duration::from_secs(1);
        let fresh = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 7), 41000));
        guard.block_addr(fresh, None, t2);
        assert!(guard.is_blocked_addr(fresh, t2));
        assert!(guard.new_keys_cooling(fresh.ip(), t2));
    }

    #[test]
    fn unblock_fingerprint_preserves_shared_nat_cooldown_and_block() {
        let mut guard = AbuseGuard::new();
        let now = Instant::now();
        let nat_ip = Ipv4Addr::new(203, 0, 113, 42);
        let a1 = SocketAddr::from((nat_ip, 50001));
        let a2 = SocketAddr::from((nat_ip, 50002));
        let fp1 = "aaaa-1111-1111-1111";
        let fp2 = "bbbb-2222-2222-2222";

        guard.block_addr(a1, Some(fp1), now);
        guard.block_addr(a2, Some(fp2), now);

        // Unblocking fp1 forgives a1, but keeps a2 blocked and the shared NAT IP cooling.
        assert_eq!(guard.unblock_fingerprint(fp1), vec![a1]);
        assert!(!guard.is_blocked_addr(a1, now));
        assert!(guard.is_blocked_addr(a2, now));
        assert!(guard.new_keys_cooling(IpAddr::V4(nat_ip), now));

        // Unblocking fp2 now clears both a2 and the NAT IP cooldown.
        assert_eq!(guard.unblock_fingerprint(fp2), vec![a2]);
        assert!(!guard.is_blocked_addr(a2, now));
        assert!(!guard.new_keys_cooling(IpAddr::V4(nat_ip), now));
    }

    #[test]
    fn attack_flood_4096_entries_mixed_lookups_and_exact_expiry() {
        let mut guard = AbuseGuard::new();
        let t0 = Instant::now();
        for i in 0..4096u32 {
            let a = SocketAddr::from((Ipv4Addr::from(0x0A00_0000 | i), 40000));
            guard.block_addr(a, None, t0);
        }
        assert_eq!(guard.blocked_addrs.len(), 4096);
        assert_eq!(guard.cooldown.len(), 4096);

        let hit = SocketAddr::from((Ipv4Addr::from(0x0A00_0000), 40000));
        let miss = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 99), 40000));

        // Exact boundary: just before expiry is active, at expiry (until == now) is inactive.
        let before_block_exp = t0 + BLOCKED_FOR - Duration::from_nanos(1);
        assert!(guard.is_blocked_addr(hit, before_block_exp));
        assert!(!guard.is_blocked_addr(miss, before_block_exp));
        assert_eq!(guard.blocked_addrs.len(), 4096);

        let at_block_exp = t0 + BLOCKED_FOR;
        assert!(!guard.is_blocked_addr(hit, at_block_exp));
        // Only the queried expired key is lazily removed (no full-table scan).
        assert_eq!(guard.blocked_addrs.len(), 4095);

        let before_cool_exp = t0 + NEW_KEY_COOLDOWN - Duration::from_nanos(1);
        assert!(guard.new_keys_cooling(hit.ip(), before_cool_exp));
        assert!(!guard.new_keys_cooling(miss.ip(), before_cool_exp));
        assert_eq!(guard.cooldown.len(), 4096);

        let at_cool_exp = t0 + NEW_KEY_COOLDOWN;
        assert!(!guard.new_keys_cooling(hit.ip(), at_cool_exp));
        assert_eq!(guard.cooldown.len(), 4095);
    }

    #[test]
    fn slow_network_advances_past_ttls_and_lazily_cleans_up() {
        let mut guard = AbuseGuard::new();
        let t0 = Instant::now();
        let a1 = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 10), 41000));
        let a2 = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 11), 41001));
        guard.block_addr(a1, None, t0);
        guard.block_addr(a2, None, t0);

        let after_all = t0 + NEW_KEY_COOLDOWN + Duration::from_secs(1);
        // Querying a1 lazily removes only a1 from both tables without calling block_addr.
        assert!(!guard.is_blocked_addr(a1, after_all));
        assert!(!guard.new_keys_cooling(a1.ip(), after_all));
        assert_eq!(guard.blocked_addrs.len(), 1);
        assert_eq!(guard.cooldown.len(), 1);

        // Querying a2 lazily removes a2 as well.
        assert!(!guard.is_blocked_addr(a2, after_all));
        assert!(!guard.new_keys_cooling(a2.ip(), after_all));
        assert!(guard.blocked_addrs.is_empty());
        assert!(guard.cooldown.is_empty());
    }

    #[test]
    fn constrained_device_steady_state_no_full_table_scan() {
        let mut guard = AbuseGuard::new();
        let t0 = Instant::now();
        for i in 0..512u32 {
            let a = SocketAddr::from((Ipv4Addr::from(0x0A01_0000 | i), 42000));
            guard.block_addr(a, None, t0);
        }
        // Advance past both TTLs and perform repeated lookups for an unrelated address.
        let t_later = t0 + NEW_KEY_COOLDOWN + Duration::from_secs(10);
        let stranger = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 200), 42000));
        for _ in 0..100 {
            assert!(!guard.is_blocked_addr(stranger, t_later));
            assert!(!guard.new_keys_cooling(stranger.ip(), t_later));
        }
        // No unrelated entries were scanned/evicted during miss lookups.
        assert_eq!(guard.blocked_addrs.len(), 512);
        assert_eq!(guard.cooldown.len(), 512);
    }

    #[test]
    fn control_state_ended_caps_and_drops_oldest() {
        let mut ctrl = ControlState::default();
        let total = MAX_ENDED + 16;
        for i in 0..total {
            let a = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 1), i as u16));
            ctrl.push_ended(a, i % 2 == 0);
        }
        let ended = ctrl.take_ended();
        assert_eq!(ended.len(), MAX_ENDED);
        assert_eq!(
            ended.first(),
            Some(&(SocketAddr::from((Ipv4Addr::new(198, 51, 100, 1), 16)), true))
        );
        assert_eq!(
            ended.last(),
            Some(&(
                SocketAddr::from((Ipv4Addr::new(198, 51, 100, 1), (total - 1) as u16)),
                (total - 1) % 2 == 0
            ))
        );
        assert!(ctrl.take_ended().is_empty());
    }

    #[test]
    fn recent_blocks_caps_and_evicts_oldest_in_fifo_order() {
        let mut guard = AbuseGuard::new();
        let now = Instant::now();
        for i in 0..(RECENT_BLOCKS + 2) {
            let a = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 1), (40000 + i) as u16));
            let fp = format!("{i:04x}-1111-1111-1111");
            guard.block_addr(a, Some(&fp), now);
        }
        assert_eq!(guard.recent_blocks.len(), RECENT_BLOCKS);
        assert_eq!(
            guard.recent_blocks.front().map(|(f, _)| f.as_str()),
            Some("0002-1111-1111-1111")
        );
        let last_fp = format!("{:04x}-1111-1111-1111", RECENT_BLOCKS + 1);
        assert_eq!(
            guard.recent_blocks.back().map(|(f, _)| f.as_str()),
            Some(last_fp.as_str())
        );
        // Oldest entries were evicted, so unblocking them returns empty.
        assert!(guard.unblock_fingerprint("0000-1111-1111-1111").is_empty());
        assert!(guard.unblock_fingerprint("0001-1111-1111-1111").is_empty());
        assert_eq!(
            guard.unblock_fingerprint("0002-1111-1111-1111"),
            vec![SocketAddr::from((Ipv4Addr::new(203, 0, 113, 1), 40002))]
        );
    }

    #[test]
    fn full_logged_evicts_oldest_at_capacity() {
        let mut guard = AbuseGuard::new();
        let addr = |i: u32| {
            SocketAddr::from((
                Ipv4Addr::new(198, 51, 100, (i / 256) as u8),
                (40000 + i) as u16,
            ))
        };
        for i in 0..MAX_FULL_LOGGED as u32 {
            assert!(guard.record_full_logged(addr(i)));
        }
        // Re-recording an existing entry returns false and does not evict.
        assert!(!guard.record_full_logged(addr(0)));
        assert_eq!(guard.full_logged.len(), MAX_FULL_LOGGED);
        assert_eq!(guard.full_logged_order.len(), MAX_FULL_LOGGED);

        // Recording a new entry past capacity succeeds and evicts the oldest entry (0).
        let extra = addr(MAX_FULL_LOGGED as u32);
        assert!(guard.record_full_logged(extra));
        assert_eq!(guard.full_logged.len(), MAX_FULL_LOGGED);
        assert_eq!(guard.full_logged_order.len(), MAX_FULL_LOGGED);
        assert!(!guard.full_logged.contains(&addr(0)));
        assert!(guard.full_logged.contains(&addr(1)));
        assert!(guard.full_logged.contains(&extra));

        // The evicted address can be logged again, evicting entry 1 next.
        assert!(guard.record_full_logged(addr(0)));
        assert!(!guard.full_logged.contains(&addr(1)));
    }
}
