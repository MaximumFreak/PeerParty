//! Concurrent session registry and slot lifecycle driver.
//!
//! Enforces the tunnel lock hierarchy in one place:
//! 1. Never acquire `Shared::sessions` while holding `SessionSlot::inner`.
//! 2. Never acquire `SessionSlot::inner` while holding `Shared::sessions` (always clone,
//!    insert, or remove the `Arc<SessionSlot>`, drop the map guard, then lock the slot).
//! 3. `Shared::alt_sessions` is a strict **leaf lock**: it may be acquired while holding
//!    `SessionSlot::inner` (for atomic `F_ADDRS6` updates) or standalone, and never acquires
//!    `Shared::sessions` or `SessionSlot::inner` while held.

use super::state_machine::Session;
use crate::inet::*;

/// Per-session lock and stream-backpressure condvar. Stored behind `Arc<SessionSlot>` in
/// `Shared::sessions` and directly on `DirectWriter` so stream writes, RX AEAD/stream
/// handling, and per-session ticks only lock the session they touch.
pub(in crate::inet) struct SessionSlot {
    pub(in crate::inet) inner: Mutex<Session>,
    /// Signalled when this session's stream may have room again (acks, ticks) or when the
    /// session is removed/stopped.
    pub(in crate::inet) drained: Condvar,
    /// Number of `DirectWriter` threads currently waiting on `drained` (updated under `inner`).
    pub(in crate::inet) drain_waiters: AtomicUsize,
}

impl SessionSlot {
    pub(in crate::inet) fn new(session: Session) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(session),
            drained: Condvar::new(),
            drain_waiters: AtomicUsize::new(0),
        })
    }

    /// Unconditionally wakes any `DirectWriter` waiting on this session (used on removal/stop).
    pub(in crate::inet) fn notify_all(&self) {
        self.drained.notify_all();
    }
}

/// Stack-backed result for `SessionRegistry::alt_candidates`, avoiding heap allocation
/// on the common single-session IPv6 `T_DATA` path.
pub(super) enum AltHits {
    One((SocketAddr, Arc<SessionSlot>)),
    Many(Vec<(SocketAddr, Arc<SessionSlot>)>),
}

/// Thin concurrent driver over `Shared::sessions` and `Shared::alt_sessions` that centralizes
/// slot lookup, admission, migration, replacement, removal, and IPv6 alt-index pruning.
#[derive(Clone, Copy)]
pub(super) struct SessionRegistry<'a> {
    sh: &'a Shared,
}

impl<'a> SessionRegistry<'a> {
    pub(super) fn new(sh: &'a Shared) -> Self {
        Self { sh }
    }

    pub(super) fn get(&self, addr: SocketAddr) -> Option<Arc<SessionSlot>> {
        self.sh.sessions.read().get(&addr).cloned()
    }

    pub(super) fn snapshot_into(&self, out: &mut Vec<(SocketAddr, Arc<SessionSlot>)>) {
        out.clear();
        let ss = self.sh.sessions.read();
        out.extend(ss.iter().map(|(a, s)| (*a, s.clone())));
    }

    pub(super) fn snapshot(&self) -> Vec<(SocketAddr, Arc<SessionSlot>)> {
        let mut out = Vec::new();
        self.snapshot_into(&mut out);
        out
    }

    pub(super) fn alt_candidates(&self, from: SocketAddr) -> Option<AltHits> {
        // Drop the read guard before returning so callers never hold `alt_sessions` while
        // locking a `SessionSlot::inner` or writing `alt_sessions`.
        let alts = self.sh.alt_sessions.read();
        let list = alts.get(&from)?;
        if list.len() == 1 {
            list.first().cloned().map(AltHits::One)
        } else if list.is_empty() {
            None
        } else {
            Some(AltHits::Many(list.clone()))
        }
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

    /// Updates `alt_sessions` for `slot` (leaf lock: safe to call while holding `slot.inner`
    /// so concurrent removal or newer `F_ADDRS6` on the other UDP socket cannot race with a
    /// stale snapshot).
    pub(super) fn sync_alt_sessions(
        &self,
        key: SocketAddr,
        slot: &Arc<SessionSlot>,
        new_alt: &[SocketAddr],
    ) {
        let mut alts = self.sh.alt_sessions.write();
        Self::prune_alt_sessions_in(&mut alts, slot);
        for &a in new_alt {
            let list = alts.entry(a).or_default();
            if !list.iter().any(|(_, cur)| Arc::ptr_eq(cur, slot)) {
                list.push((key, slot.clone()));
            }
        }
    }

    pub(super) fn prune_alt_sessions(&self, slot: &Arc<SessionSlot>) {
        let mut alts = self.sh.alt_sessions.write();
        Self::prune_alt_sessions_in(&mut alts, slot);
    }

    /// Removes `slot` from `Shared::sessions` if it is still stored under `addr`, then
    /// prunes all of its IPv6 entries from `Shared::alt_sessions`.
    pub(super) fn remove_slot(&self, addr: SocketAddr, slot: &Arc<SessionSlot>) -> bool {
        let removed = {
            let mut ss = self.sh.sessions.write();
            if let std::collections::hash_map::Entry::Occupied(e) = ss.entry(addr)
                && Arc::ptr_eq(e.get(), slot)
            {
                e.remove();
                true
            } else {
                false
            }
        };
        self.prune_alt_sessions(slot);
        removed
    }

    /// Batch-removes matching `(addr, slot)` pairs from `Shared::sessions` and prunes them
    /// from `Shared::alt_sessions` in a single pass.
    pub(super) fn remove_batch(&self, removed: &[(SocketAddr, Arc<SessionSlot>)]) {
        if removed.is_empty() {
            return;
        }
        {
            let mut ss = self.sh.sessions.write();
            for (addr, slot) in removed {
                if let std::collections::hash_map::Entry::Occupied(e) = ss.entry(*addr)
                    && Arc::ptr_eq(e.get(), slot)
                {
                    e.remove();
                }
            }
        }
        let mut alts = self.sh.alt_sessions.write();
        alts.retain(|_, list| {
            list.retain(|(_, cur)| !removed.iter().any(|(_, s)| Arc::ptr_eq(cur, s)));
            !list.is_empty()
        });
    }

    /// Replaces `old` at `addr` with `new_slot` unless the tunnel is stopping or another
    /// slot already took `addr`, then prunes `old` from `Shared::alt_sessions`.
    pub(super) fn replace_slot(
        &self,
        addr: SocketAddr,
        old: &Arc<SessionSlot>,
        new_slot: Arc<SessionSlot>,
    ) -> bool {
        let replaced = {
            let mut ss = self.sh.sessions.write();
            if !self.sh.stop.load(Ordering::Relaxed)
                && ss.get(&addr).is_none_or(|cur| Arc::ptr_eq(cur, old))
            {
                ss.insert(addr, new_slot);
                true
            } else {
                false
            }
        };
        self.prune_alt_sessions(old);
        replaced
    }

    /// Finds an unconfirmed outbound session whose ephemeral blob matches `target` and
    /// whose predicted NAT ports (`punch_alts`) contain `from`.
    pub(super) fn find_predicted_slot(
        &self,
        target: &[u8; 48],
        from: SocketAddr,
        slots: &mut Vec<(SocketAddr, Arc<SessionSlot>)>,
    ) -> Option<(SocketAddr, Arc<SessionSlot>)> {
        self.snapshot_into(slots);
        let found = slots.iter().find_map(|(addr, cand)| {
            let s = cand.inner.lock();
            (!s.removed
                && !s.handshake.is_confirmed()
                && !s.inbound
                && s.eph.blob == *target
                && s.punch_alts.contains(&from))
            .then(|| (*addr, cand.clone()))
        });
        slots.clear();
        found
    }

    /// Admits a new inbound session for `from`, evicting the oldest unanswered outbound
    /// punch if the table is full.
    pub(super) fn admit_inbound(
        &self,
        from: SocketAddr,
        relay_token: Option<[u8; 16]>,
        now: Instant,
        acts: &mut ActBuf,
        slots: &mut Vec<(SocketAddr, Arc<SessionSlot>)>,
    ) -> Option<Arc<SessionSlot>> {
        let is_full = {
            let ss = self.sh.sessions.read();
            if let Some(cur) = ss.get(&from).cloned() {
                return Some(cur);
            }
            ss.len() >= self.sh.max_sessions
        };
        let mut evicted: Option<(SocketAddr, Arc<SessionSlot>)> = None;
        if is_full {
            // A handshake from a live address beats a punch to one that has
            // never answered (often a stale DHT find): drop the oldest of those.
            let mut oldest: Option<(Instant, SocketAddr, Arc<SessionSlot>)> = None;
            self.snapshot_into(slots);
            for (a, cand) in &*slots {
                let s = cand.inner.lock();
                if !s.removed
                    && !s.inbound
                    && !s.handshake.is_confirmed()
                    && s.handshake.peer().is_none()
                    && oldest.as_ref().is_none_or(|(t, _, _)| s.created < *t)
                {
                    let created = s.created;
                    drop(s);
                    oldest = Some((created, *a, cand.clone()));
                }
            }
            slots.clear();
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
                        return None;
                    }
                }
                None => {
                    if self.sh.record_full_logged(from) {
                        acts.push(Act::Log(format!(
                            "{} is punching through to us, but all {} sessions are in use: ignored",
                            redact::RedactedAddr::new(from),
                            self.sh.max_sessions
                        )));
                    }
                    return None;
                }
            }
        }
        let (evicted_slot, slot) = {
            let mut ss = self.sh.sessions.write();
            let evicted_slot = if let Some((old_addr, old_slot)) = evicted
                && let std::collections::hash_map::Entry::Occupied(e) = ss.entry(old_addr)
                && Arc::ptr_eq(e.get(), &old_slot)
            {
                e.remove();
                acts.push(Act::Ended(old_addr, false));
                Some(old_slot)
            } else {
                None
            };
            let slot = if let Some(cur) = ss.get(&from).cloned() {
                Some(cur)
            } else if ss.len() >= self.sh.max_sessions {
                None
            } else {
                if self
                    .sh
                    .allow_punch_log(from, PunchLogKind::InboundPunch, now)
                {
                    acts.push(Act::Log(format!(
                        "{} is punching through to us",
                        redact::RedactedAddr::new(from)
                    )));
                }
                let mut sess = Session::new(from, self.sh.epoch(), now, true, self.sh.mode());
                sess.set_relay_token(relay_token);
                let new_slot = SessionSlot::new(sess);
                ss.insert(from, new_slot.clone());
                Some(new_slot)
            };
            (evicted_slot, slot)
        };
        if let Some(old_slot) = evicted_slot {
            self.prune_alt_sessions(&old_slot);
        }
        slot
    }

    /// Moves `slot` from `key_addr` to `from` in `Shared::sessions` when a predicted-port
    /// `T_CONFIRM` migrates an unconfirmed session, then locks `slot` for confirmation.
    /// If `slot` was concurrently marked `removed` or confirmed under another address in the
    /// window between validation and confirmation, cleans up or restores the map entry so a
    /// dead `removed` slot can never leak in `Shared::sessions` and `s.addr` never diverges
    /// from its map key.
    pub(super) fn lock_migrated_slot<'s>(
        &self,
        key_addr: SocketAddr,
        from: SocketAddr,
        slot: &'s Arc<SessionSlot>,
    ) -> Option<crate::sync::MutexGuard<'s, Session>> {
        if key_addr != from {
            let mut ss = self.sh.sessions.write();
            if ss.contains_key(&from) {
                return None;
            }
            match ss.entry(key_addr) {
                std::collections::hash_map::Entry::Occupied(e) if Arc::ptr_eq(e.get(), slot) => {
                    e.remove();
                }
                _ => return None,
            }
            ss.insert(from, slot.clone());
        }
        let mut s = slot.inner.lock();
        if s.removed {
            drop(s);
            if key_addr != from {
                self.remove_slot(from, slot);
            }
            return None;
        }
        if s.handshake.is_confirmed() {
            let cur_addr = s.addr;
            drop(s);
            if key_addr != from && cur_addr != from {
                let mut ss = self.sh.sessions.write();
                if let std::collections::hash_map::Entry::Occupied(e) = ss.entry(from)
                    && Arc::ptr_eq(e.get(), slot)
                {
                    e.remove();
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

    /// Tears down a rejected session slot (caller has already marked `removed = true` and
    /// dropped `slot.inner`) and records `Act::Ban` for `from` (and `key_addr` if different).
    pub(super) fn ban_and_remove(
        &self,
        key_addr: SocketAddr,
        from: SocketAddr,
        slot: &Arc<SessionSlot>,
        acts: &mut ActBuf,
    ) {
        slot.notify_all();
        self.remove_slot(key_addr, slot);
        acts.push(Act::Ban(from));
        if key_addr != from {
            acts.push(Act::Ban(key_addr));
        }
    }
}
