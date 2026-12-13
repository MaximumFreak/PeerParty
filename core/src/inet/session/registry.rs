//! Concurrent session registry and slot lifecycle driver.
//!
//! Enforces the tunnel lock hierarchy in one place:
//! 1. Never acquire `Shared::sessions` while holding `SessionSlot::inner`.
//! 2. Never acquire `SessionSlot::inner` while holding `Shared::sessions` (always clone,
//!    insert, or remove the `Arc<SessionSlot>`, drop the map guard, then lock the slot).
//! 3. `Shared::alt_sessions` is a strict **leaf lock**: it may be acquired while holding
//!    `SessionSlot::inner` (for atomic `F_ADDRS6` updates) or standalone, and never acquires
//!    `Shared::sessions` or `SessionSlot::inner` while held.

use super::packet::*;
use super::state_machine::*;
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

    pub(super) fn snapshot(&self) -> Vec<(SocketAddr, Arc<SessionSlot>)> {
        self.sh
            .sessions
            .read()
            .iter()
            .map(|(a, s)| (*a, s.clone()))
            .collect()
    }

    pub(super) fn alt_candidates(
        &self,
        from: SocketAddr,
    ) -> Option<Vec<(SocketAddr, Arc<SessionSlot>)>> {
        // Drop the read guard before returning so callers never hold `alt_sessions` while
        // locking a `SessionSlot::inner` or writing `alt_sessions`.
        self.sh.alt_sessions.read().get(&from).cloned()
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
            if ss.get(&addr).is_some_and(|cur| Arc::ptr_eq(cur, slot)) {
                ss.remove(&addr);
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
                if ss.get(addr).is_some_and(|cur| Arc::ptr_eq(cur, slot)) {
                    ss.remove(addr);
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
    ) -> Option<(SocketAddr, Arc<SessionSlot>)> {
        for (addr, cand) in self.snapshot() {
            let s = cand.inner.lock();
            if !s.removed
                && !s.handshake.is_confirmed()
                && !s.inbound
                && s.eph.blob == *target
                && s.punch_alts.contains(&from)
            {
                return Some((addr, cand.clone()));
            }
        }
        None
    }

    /// Admits a new inbound session for `from`, evicting the oldest unanswered outbound
    /// punch if the table is full.
    pub(super) fn admit_inbound(
        &self,
        from: SocketAddr,
        relay_token: Option<[u8; 16]>,
        now: Instant,
        acts: &mut ActBuf,
    ) -> Option<Arc<SessionSlot>> {
        let is_full = self.sh.sessions.read().len() >= self.sh.max_sessions;
        let mut evicted: Option<(SocketAddr, Arc<SessionSlot>)> = None;
        if is_full {
            // A handshake from a live address beats a punch to one that has
            // never answered (often a stale DHT find): drop the oldest of those.
            let mut oldest: Option<(Instant, SocketAddr, Arc<SessionSlot>)> = None;
            for (a, cand) in self.snapshot() {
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
                        return None;
                    }
                }
                None => {
                    let mut logged = self.sh.full_logged.lock();
                    if logged.len() < 1024 && logged.insert(from) {
                        acts.push(Act::Log(format!(
                            "{} is punching through to us, but all {} sessions are in use: ignored",
                            redact::addr(from),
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
            } else if ss.len() >= self.sh.max_sessions {
                None
            } else {
                acts.push(Act::Log(format!(
                    "{} is punching through to us",
                    redact::addr(from)
                )));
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
            if !ss.get(&key_addr).is_some_and(|cur| Arc::ptr_eq(cur, slot))
                || ss.contains_key(&from)
            {
                return None;
            }
            ss.remove(&key_addr);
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

fn try_handle_data_on_slot(
    reg: SessionRegistry<'_>,
    key: SocketAddr,
    slot: &Arc<SessionSlot>,
    pkt: DataInput<'_>,
    cx: &mut Ctx,
    acts: &mut ActBuf,
) -> bool {
    let mut s = slot.inner.lock();
    match s.on_data(pkt, cx, acts) {
        DataOutcome::NotMatched => false,
        DataOutcome::Handled {
            alt_changed,
            backlog,
        } => {
            // Sync `alt_sessions` (leaf lock) before dropping `slot.inner` so a concurrent
            // removal or newer `F_ADDRS6` on the other UDP socket cannot race with a stale
            // snapshot and re-insert a dead slot or clobber newer addresses.
            if alt_changed && !s.removed {
                reg.sync_alt_sessions(key, slot, &s.alt);
            }
            let notify =
                backlog < stream::MAX_QUEUED && slot.drain_waiters.load(Ordering::Relaxed) > 0;
            drop(s);
            if notify {
                slot.drained.notify_all();
            }
            true
        }
        DataOutcome::Closed {
            already_removed,
            bridge,
            leaving,
            reason,
        } => {
            drop(s);
            slot.notify_all();
            if !already_removed {
                reg.remove_slot(key, slot);
                if !reason.is_empty() && !leaving {
                    acts.push(Act::Log(format!("{}: {reason}", redact::addr(key))));
                }
                acts.push(Act::Gone(bridge, leaving));
                acts.push(Act::Ended(key, true));
            }
            true
        }
    }
}

pub(in crate::inet) fn on_packet_into(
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
pub(in crate::inet) fn on_packet(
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

pub(in crate::inet) fn on_packet_relayed_into(
    sh: &Arc<Shared>,
    from: SocketAddr,
    d: &mut [u8],
    now: Instant,
    relay_token: Option<[u8; 16]>,
    acts: &mut ActBuf,
    tx: &mut TxBatch,
) {
    let reg = SessionRegistry::new(sh);
    let mut cx = sh.cx_batched(tx);
    let tag = || redact::addr(from);
    match d[2] {
        T_INIT => {
            let Some(pkt) = parse_init(d, &cx.room_id, cx.init_key) else {
                return;
            };
            let existing = reg.get(from);
            if sh.mode() == Mode::Public {
                // Anyone can send these: limit what a stranger can make us do.
                if sh.is_blocked_addr(from, now) {
                    return;
                }
                // Nothing is kept for an address until it shows it gets our packets
                // (COOKIE_FOR): it's sent a cookie, and comes back with it.
                if existing.is_none()
                    && !pkt
                        .cookie
                        .is_some_and(|c| sh.cookie_jar.verify(from, &pkt.blob, &c, now))
                {
                    if sh
                        .cookies
                        .lock()
                        .allow(IpAddr::V4(Ipv4Addr::UNSPECIFIED), now)
                    {
                        let mut p = head(T_COOKIE).to_vec();
                        p.extend_from_slice(&cx.room_id);
                        p.extend_from_slice(&pkt.blob);
                        p.extend_from_slice(&sh.cookie_jar.make(from, &pkt.blob, now));
                        cx.send_session(from, relay_token, &p);
                    }
                    return;
                }
                let fresh = match &existing {
                    Some(slot) => {
                        let s = slot.inner.lock();
                        s.removed || s.handshake.peer() != Some(&pkt.blob)
                    }
                    None => true,
                };
                if fresh {
                    if existing.is_none() {
                        // Half-open counts only handshakes it started: our own punches to
                        // its other ports (an earlier run's, found on the DHT) mustn't
                        // lock its live port out.
                        let mut same_ip = 0usize;
                        let mut half_open_ip = 0usize;
                        let mut half_open_total = 0usize;
                        for (a, slot) in reg.snapshot() {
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
            let slot = match existing {
                Some(slot) => slot,
                None => {
                    let Some(slot) = reg.admit_inbound(from, relay_token, now, acts) else {
                        return;
                    };
                    slot
                }
            };
            let outcome = {
                let mut s = slot.inner.lock();
                s.on_init(pkt.blob, relay_token, sh.cfg.replace_quiet, &mut cx, now)
            };
            if let InitOutcome::ReplaceConfirmed { old_bridge } = outcome {
                slot.notify_all();
                acts.push(Act::Log(format!("{} reconnected", tag())));
                acts.push(Act::Gone(old_bridge, false));
                let mut sess = Session::new(from, sh.epoch(), now, true, sh.mode());
                sess.set_relay_token(relay_token);
                if !sess.set_peer(&cx, pkt.blob) {
                    reg.remove_slot(from, &slot);
                    return;
                }
                sess.send_confirm(&mut cx, now);
                sess.send_init(&mut cx, now);
                reg.replace_slot(from, &slot, SessionSlot::new(sess));
            }
        }
        T_COOKIE => {
            // Our INIT was answered with a cookie: it goes in our INITs from now on.
            let Some(pkt) = parse_cookie(d, &cx.room_id) else {
                return;
            };
            let slot = match reg.get(from) {
                Some(slot) => slot,
                None => {
                    let Some((_, slot)) = reg.find_predicted_slot(&pkt.target, from) else {
                        return;
                    };
                    slot
                }
            };
            let mut s = slot.inner.lock();
            s.on_cookie(&pkt.target, pkt.cookie, &mut cx, now);
        }
        T_CONFIRM => {
            let Some(hdr) = parse_confirm_header(d, &cx.room_id) else {
                return;
            };
            let (key_addr, slot) = match reg.get(from) {
                Some(slot) => (from, slot),
                None => {
                    let Some(matched) = reg.find_predicted_slot(&hdr.target, from) else {
                        return;
                    };
                    matched
                }
            };
            let policy = ConfirmPolicy {
                mode: sh.mode(),
                my_id: cx.me.id,
                my_game: &cx.me.game,
                my_pubkey: cx.signer.map(public::IdentityKey::public),
                is_public: sh.pubs.is_some(),
            };
            let verified = {
                let mut s = slot.inner.lock();
                let (ad, sealed) = d.split_at_mut(CONFIRM_AD);
                let peer_tag = tag();
                match s.verify_confirm(
                    hdr.sender,
                    hdr.target,
                    ad,
                    sealed,
                    &peer_tag,
                    &cx.room_id,
                    cx.psk,
                    &policy,
                ) {
                    ConfirmVerify::Ignore => return,
                    ConfirmVerify::RejectAndBan { log } => {
                        drop(s);
                        reg.ban_and_remove(key_addr, from, &slot, acts);
                        acts.push(Act::Log(log));
                        return;
                    }
                    ConfirmVerify::Verified(v) => {
                        if let (Some(p), Some(k), Some(fp)) = (&sh.pubs, &v.key, &v.fp) {
                            if p.blocked.is_blocked(fp) {
                                s.removed = true;
                                drop(s);
                                sh.block_addr(from, Some(fp.as_str()), now);
                                if key_addr != from {
                                    sh.block_addr(key_addr, Some(fp.as_str()), now);
                                }
                                reg.ban_and_remove(key_addr, from, &slot, acts);
                                acts.push(Act::Log(format!(
                                    "{peer_tag} is {fp}, on the block list: ignored"
                                )));
                                return;
                            }
                            let friend = p.friends.is_blocked(fp);
                            if p.friends_only && !friend {
                                s.removed = true;
                                drop(s);
                                reg.ban_and_remove(key_addr, from, &slot, acts);
                                acts.push(Act::Log(format!(
                                    "{peer_tag} is {fp}, not on the friends list (friends-only): refused"
                                )));
                                return;
                            }
                            if !friend
                                && !p.pins.knows_key(k)
                                && sh.new_keys_cooling(from.ip(), now)
                            {
                                s.removed = true;
                                drop(s);
                                reg.ban_and_remove(key_addr, from, &slot, acts);
                                acts.push(Act::Log(format!(
                                    "{peer_tag} is a new key ({fp}) from the address of a player blocked lately: refused for now"
                                )));
                                return;
                            }
                            // Written to the file once the sessions' lock is let go.
                            acts.push(Act::RememberPin(v.info.id, *k));
                        }
                        v
                    }
                }
            };
            let others = reg.snapshot();
            if let (Some(_), Some(fp_str)) = (&sh.pubs, verified.fp.as_deref()) {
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
                    reg.remove_slot(key_addr, &slot);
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
                    && o.info.as_ref().is_some_and(|i| i.id == verified.info.id)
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
                    reg.remove_slot(key_addr, &slot);
                    acts.push(Act::Log(format!(
                        "{} is {} again (already connected at {at})",
                        tag(),
                        verified.info.name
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
                    reg.remove_slot(old, &old_slot);
                    acts.push(Act::Log(format!(
                        "{} is {} again; its old session at {at} has been quiet for {}s: replaced",
                        tag(),
                        verified.info.name,
                        quiet.as_secs()
                    )));
                    acts.push(Act::Gone(bridge, false));
                    acts.push(Act::Ended(old, true));
                }
            }
            let Some(mut s) = reg.lock_migrated_slot(key_addr, from, &slot) else {
                return;
            };
            // Only now, with the handshake finished: an init alone proves nothing (a
            // public one can come from anyone, from any source address).
            acts.push(Act::Heard(from));
            match &verified.fp {
                Some(fp) => acts.push(Act::Log(format!(
                    "connected to public player {} ({}, key {fp}) at {}",
                    verified.info.name,
                    verified.info.id,
                    tag()
                ))),
                None => acts.push(Act::Log(format!(
                    "connected to {} ({}) at {}",
                    verified.info.name,
                    verified.info.id,
                    tag()
                ))),
            }
            s.commit_confirm(
                hdr.sender,
                verified.derived,
                verified.info,
                verified.key,
                verified.fp,
                &mut cx,
                now,
            );
        }
        T_DATA => {
            let Some(c) = parse_data_counter(d) else {
                return;
            };
            // From the session's own address, or from an IPv6 address its peer sent us.
            let (ad, sealed) = d.split_at_mut(HEAD + 8);
            if let Some(slot) = reg.get(from) {
                let pkt = DataInput {
                    from,
                    key: from,
                    c,
                    ad,
                    sealed,
                    now,
                    require_alt: false,
                };
                try_handle_data_on_slot(reg, from, &slot, pkt, &mut cx, acts);
            } else if from.is_ipv6()
                && let Some(hits) = reg.alt_candidates(from)
            {
                for (k, slot) in hits {
                    let pkt = DataInput {
                        from,
                        key: k,
                        c,
                        ad,
                        sealed,
                        now,
                        require_alt: true,
                    };
                    if try_handle_data_on_slot(reg, k, &slot, pkt, &mut cx, acts) {
                        break;
                    }
                }
            }
        }
        _ => {}
    }
}

struct SharedTickHooks<'a> {
    sh: &'a Shared,
    own6: Option<Vec<SocketAddr>>,
}

impl TickHooks for SharedTickHooks<'_> {
    fn own_v6(&mut self, now: Instant) -> &[SocketAddr] {
        self.own6.get_or_insert_with(|| self.sh.own_v6(now))
    }

    fn host_knows(&self, id: PeerId) -> bool {
        self.sh.host.knows(id)
    }
}

pub(in crate::inet) fn tick_sessions_into(
    sh: &Arc<Shared>,
    now: Instant,
    acts: &mut ActBuf,
    tx: &mut TxBatch,
) {
    let reg = SessionRegistry::new(sh);
    let mut cx = sh.cx_batched(tx);
    let nat_stride = sh.nat_stride();
    let mut hooks = SharedTickHooks { sh, own6: None };
    let mut remove_slots: Vec<(SocketAddr, Arc<SessionSlot>)> = Vec::new();
    let mut remove_meta: Vec<(SocketAddr, Option<Bridge>, bool, String)> = Vec::new();
    for (_, slot) in reg.snapshot() {
        let outcome = {
            let mut s = slot.inner.lock();
            s.tick(now, nat_stride, &mut cx, acts, &mut hooks)
        };
        match outcome {
            TickOutcome::AlreadyRemoved | TickOutcome::Handshaking => {}
            TickOutcome::Active {
                backlog,
                bridge_action,
            } => {
                if let Some((addr, epoch, id)) = bridge_action {
                    acts.push(Act::Bridge(addr, epoch, id));
                }
                if backlog < stream::MAX_QUEUED && slot.drain_waiters.load(Ordering::Relaxed) > 0 {
                    slot.drained.notify_all();
                }
            }
            TickOutcome::Remove {
                addr,
                bridge,
                was_up,
                reason,
            } => {
                slot.notify_all();
                remove_slots.push((addr, slot));
                remove_meta.push((addr, bridge, was_up, reason));
            }
        }
    }
    if !remove_slots.is_empty() {
        reg.remove_batch(&remove_slots);
        for (addr, bridge, was_up, why) in remove_meta {
            if !why.is_empty() {
                acts.push(Act::Log(why));
            }
            acts.push(Act::Gone(bridge, false));
            acts.push(Act::Ended(addr, was_up));
        }
    }
}
