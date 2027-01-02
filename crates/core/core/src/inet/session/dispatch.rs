//! Packet dispatch, handshake handlers, and per-session tick driver over `SessionRegistry`.

use super::registry::{AltHits, SessionRegistry, SessionSlot};
use crate::inet::session::packet::*;
use crate::inet::session::state_machine::*;
use crate::inet::*;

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
                    acts.push(Act::Log(format!(
                        "{}: {reason}",
                        redact::RedactedAddr::new(key)
                    )));
                }
                acts.push(Act::Gone(bridge, leaving));
                acts.push(Act::Ended(key, true));
            }
            true
        }
    }
}

pub(in crate::inet) struct SessionScratch<'a> {
    pub(in crate::inet) acts: &'a mut ActBuf,
    pub(in crate::inet) tx: &'a mut TxBatch,
    pub(in crate::inet) slots: &'a mut Vec<(SocketAddr, Arc<SessionSlot>)>,
}

pub(in crate::inet) fn on_packet_into(
    sh: &Arc<Shared>,
    from: SocketAddr,
    d: &mut [u8],
    now: Instant,
    acts: &mut ActBuf,
    tx: &mut TxBatch,
    slots: &mut Vec<(SocketAddr, Arc<SessionSlot>)>,
) {
    let mut scratch = SessionScratch { acts, tx, slots };
    on_packet_relayed_into(sh, from, d, now, None, &mut scratch);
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
    let mut slots = Vec::new();
    on_packet_into(sh, from, d, now, &mut acts, &mut tx, &mut slots);
    tx.flush(&sh.sock, sh.sock6.as_ref());
    acts.acts
}

pub(in crate::inet) fn on_packet_relayed_into(
    sh: &Arc<Shared>,
    from: SocketAddr,
    d: &mut [u8],
    now: Instant,
    relay_token: Option<[u8; 16]>,
    scratch: &mut SessionScratch<'_>,
) {
    let reg = SessionRegistry::new(sh);
    let mut cx = sh.cx_batched(scratch.tx);
    let Some(&msg_type) = d.get(2) else { return };
    match msg_type {
        T_INIT => handle_init_packet(
            InitPacketCtx {
                sh,
                reg,
                from,
                now,
                relay_token,
                slots: scratch.slots,
            },
            d,
            &mut cx,
            scratch.acts,
        ),
        T_COOKIE => handle_cookie_packet(reg, from, d, now, &mut cx),
        T_CONFIRM => handle_confirm_packet(
            ConfirmPacketCtx {
                sh,
                reg,
                from,
                now,
                slots: scratch.slots,
            },
            d,
            &mut cx,
            scratch.acts,
        ),
        T_DATA => handle_data_packet(reg, from, d, now, &mut cx, scratch.acts),
        _ => {}
    }
}

struct InitPacketCtx<'a> {
    sh: &'a Arc<Shared>,
    reg: SessionRegistry<'a>,
    from: SocketAddr,
    now: Instant,
    relay_token: Option<[u8; 16]>,
    slots: &'a mut Vec<(SocketAddr, Arc<SessionSlot>)>,
}

fn handle_init_packet(ctx: InitPacketCtx<'_>, d: &mut [u8], cx: &mut Ctx<'_>, acts: &mut ActBuf) {
    let InitPacketCtx {
        sh,
        reg,
        from,
        now,
        relay_token,
        slots,
    } = ctx;
    let Some(pkt) = parse_init(d, &cx.room_id, cx.init_key) else {
        return;
    };
    if sh.is_rejected_addr(from, now) {
        return;
    }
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
            if sh.allow_cookie(now) {
                let h = head(T_COOKIE);
                let cookie = sh.cookie_jar.make(from, &pkt.blob, now);
                let mut p = [0u8; COOKIE_LEN];
                if let Some(dst) = p.get_mut(..HEAD) {
                    dst.copy_from_slice(&h);
                }
                if let Some(dst) = p.get_mut(HEAD..HEAD + 8) {
                    dst.copy_from_slice(&cx.room_id);
                }
                if let Some(dst) = p.get_mut(HEAD + 8..HEAD + 56) {
                    dst.copy_from_slice(&pkt.blob);
                }
                if let Some(dst) = p.get_mut(HEAD + 56..COOKIE_LEN) {
                    dst.copy_from_slice(&cookie);
                }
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
                let from_key = public::limit_key(from.ip());
                let mut same_ip = 0usize;
                let mut half_open_ip = 0usize;
                let mut half_open_total = 0usize;
                reg.snapshot_into(slots);
                for (a, slot) in &*slots {
                    let is_same = public::limit_key(a.ip()) == from_key;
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
                slots.clear();
                if same_ip >= PUBLIC_PER_IP
                    || half_open_ip >= PUBLIC_HALF_OPEN_PER_IP
                    || half_open_total >= PUBLIC_HALF_OPEN_TOTAL
                {
                    return;
                }
            }
            if !sh.allow_init(from.ip(), now) {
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
        s.on_init(pkt.blob, relay_token, sh.cfg.replace_quiet, cx, now)
    };
    if let InitOutcome::ReplaceConfirmed { old_bridge } = outcome {
        slot.notify_all();
        acts.push(Act::Log(format!(
            "{} reconnected",
            redact::RedactedAddr::new(from)
        )));
        acts.push(Act::Gone(old_bridge, false));
        let mut sess = Session::new(from, sh.epoch(), now, true, sh.mode());
        sess.set_relay_token(relay_token);
        if !sess.set_peer(cx, pkt.blob) {
            reg.remove_slot(from, &slot);
            return;
        }
        sess.send_confirm(cx, now);
        sess.send_init(cx, now);
        reg.replace_slot(from, &slot, SessionSlot::new(sess));
    }
}

fn handle_cookie_packet(
    reg: SessionRegistry<'_>,
    from: SocketAddr,
    d: &mut [u8],
    now: Instant,
    cx: &mut Ctx<'_>,
) {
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
    s.on_cookie(&pkt.target, pkt.cookie, cx, now);
}

struct ConfirmPacketCtx<'a> {
    sh: &'a Arc<Shared>,
    reg: SessionRegistry<'a>,
    from: SocketAddr,
    now: Instant,
    slots: &'a mut Vec<(SocketAddr, Arc<SessionSlot>)>,
}

fn handle_confirm_packet(
    ctx: ConfirmPacketCtx<'_>,
    d: &mut [u8],
    cx: &mut Ctx<'_>,
    acts: &mut ActBuf,
) {
    let ConfirmPacketCtx {
        sh,
        reg,
        from,
        now,
        slots,
    } = ctx;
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
    let peer_tag = redact::RedactedAddr::new(from);
    let verified = {
        let mut s = slot.inner.lock();
        let (ad, sealed) = d.split_at_mut(CONFIRM_AD);
        match s.verify_confirm(
            ConfirmInput {
                sender: hdr.sender,
                target: hdr.target,
                ad,
                sealed,
                tag: peer_tag,
                room_id: &cx.room_id,
                psk: cx.psk,
            },
            &policy,
        ) {
            ConfirmVerify::Ignore => return,
            ConfirmVerify::RejectAndBan { log } => {
                drop(s);
                sh.reject_addr(from, REJECT_COOLDOWN, false, now);
                reg.ban_and_remove(key_addr, from, &slot, acts);
                if sh.allow_punch_log(from, PunchLogKind::Rejected, now) {
                    acts.push(Act::Log(log));
                }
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
                    if !friend && !p.pins.knows_key(k) && sh.new_keys_cooling(from.ip(), now) {
                        s.removed = true;
                        drop(s);
                        reg.ban_and_remove(key_addr, from, &slot, acts);
                        acts.push(Act::Log(format!(
                            "{peer_tag} is a new key ({fp}) from the address of a player blocked lately: refused for now"
                        )));
                        return;
                    }
                }
                v
            }
        }
    };
    reg.snapshot_into(slots);
    let check_fp = if sh.pubs.is_some() {
        verified.fp.as_deref()
    } else {
        None
    };
    let mut same_key = 0usize;
    let mut dup: Option<(SocketAddr, Arc<SessionSlot>, Duration)> = None;
    for (other_addr, other_slot) in &*slots {
        if Arc::ptr_eq(other_slot, &slot) {
            continue;
        }
        let check_dup = dup.is_none() && *other_addr != from;
        if check_fp.is_none() && !check_dup {
            break;
        }
        let o = other_slot.inner.lock();
        if o.removed || !o.handshake.is_confirmed() {
            continue;
        }
        if let Some(fp_str) = check_fp
            && o.fp.as_deref() == Some(fp_str)
        {
            same_key += 1;
        }
        if check_dup && o.addr != from && o.info.as_ref().is_some_and(|i| i.id == verified.info.id)
        {
            dup = Some((o.addr, other_slot.clone(), now.duration_since(o.last_rx)));
        }
    }
    slots.clear();
    if let Some(fp_str) = check_fp
        && same_key >= PUBLIC_PER_KEY
    {
        slot.inner.lock().removed = true;
        slot.notify_all();
        reg.remove_slot(key_addr, &slot);
        acts.push(Act::Log(format!(
            "{} is {fp_str} again: {PUBLIC_PER_KEY} sessions with that key already, refused",
            redact::RedactedAddr::new(from)
        )));
        acts.push(Act::Ended(key_addr, false));
        return;
    }
    if let Some((old, old_slot, quiet)) = dup {
        let at = redact::RedactedAddr::new(old);
        if quiet < sh.cfg.replace_quiet {
            // Already up at another of its addresses, and that one is alive: keep it.
            // This address counts as one that didn't answer, so discovery backs off
            // it (and lets a found one go) instead of a handshake every 2 s.
            slot.inner.lock().removed = true;
            slot.notify_all();
            reg.remove_slot(key_addr, &slot);
            sh.reject_addr(from, DUP_COOLDOWN, true, now);
            if sh.allow_punch_log(from, PunchLogKind::Duplicate, now) {
                acts.push(Act::Log(format!(
                    "{} is {} again (already connected at {at})",
                    redact::RedactedAddr::new(from),
                    verified.info.name
                )));
            }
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
                redact::RedactedAddr::new(from),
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
    if sh.pubs.is_some()
        && let Some(k) = verified.key
    {
        // Written to the file once the sessions' lock is let go.
        acts.push(Act::RememberPin(verified.info.id, k));
    }
    // Only now, with the handshake finished: an init alone proves nothing (a
    // public one can come from anyone, from any source address).
    acts.push(Act::Heard(from));
    match &verified.fp {
        Some(fp) => acts.push(Act::Log(format!(
            "connected to public player {} ({}, key {fp}) at {}",
            verified.info.name,
            verified.info.id,
            redact::RedactedAddr::new(from)
        ))),
        None if verified.info.game != cx.me.game => acts.push(Act::Log(format!(
            "connected to {} ({}) at {} (room peer game {}, ours {})",
            verified.info.name,
            verified.info.id,
            redact::RedactedAddr::new(from),
            verified.info.game,
            cx.me.game
        ))),
        None => acts.push(Act::Log(format!(
            "connected to {} ({}) at {}",
            verified.info.name,
            verified.info.id,
            redact::RedactedAddr::new(from)
        ))),
    }
    s.commit_confirm(hdr.sender, verified, cx, now);
}

fn handle_data_packet(
    reg: SessionRegistry<'_>,
    from: SocketAddr,
    d: &mut [u8],
    now: Instant,
    cx: &mut Ctx<'_>,
    acts: &mut ActBuf,
) {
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
        try_handle_data_on_slot(reg, from, &slot, pkt, cx, acts);
    } else if from.is_ipv6()
        && let Some(hits) = reg.alt_candidates(from)
    {
        match hits {
            AltHits::One((k, slot)) => {
                let pkt = DataInput {
                    from,
                    key: k,
                    c,
                    ad,
                    sealed,
                    now,
                    require_alt: true,
                };
                try_handle_data_on_slot(reg, k, &slot, pkt, cx, acts);
            }
            AltHits::Many(hits) => {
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
                    if try_handle_data_on_slot(reg, k, &slot, pkt, cx, acts) {
                        break;
                    }
                }
            }
        }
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
    slots: &mut Vec<(SocketAddr, Arc<SessionSlot>)>,
    acts: &mut ActBuf,
    tx: &mut TxBatch,
) {
    let reg = SessionRegistry::new(sh);
    let mut cx = sh.cx_batched(tx);
    let nat_stride = sh.nat_stride();
    let mut hooks = SharedTickHooks { sh, own6: None };
    let mut remove_slots: Vec<(SocketAddr, Arc<SessionSlot>)> = Vec::new();
    let mut remove_meta: Vec<(SocketAddr, Option<Bridge>, bool, String)> = Vec::new();
    reg.snapshot_into(slots);
    for (_, slot) in &*slots {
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
                remove_slots.push((addr, slot.clone()));
                remove_meta.push((addr, bridge, was_up, reason));
            }
        }
    }
    slots.clear();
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
