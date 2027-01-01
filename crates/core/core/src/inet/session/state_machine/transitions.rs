//! Protocol state transitions on `Session`, split out from `inet::session::state_machine`.

use super::*;

impl Session {
    /// Pure state transition for an inbound `T_INIT` on an existing session.
    pub(in crate::inet::session) fn on_init(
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
            if matches!(self.handshake, Handshake::Derived { .. }) {
                // Do not let an unauthenticated T_INIT with a differing blob overwrite
                // derived keys before T_CONFIRM authenticates or the half-open timer expires.
                return InitOutcome::Ignore;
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
    pub(in crate::inet::session) fn on_cookie(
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
    pub(in crate::inet::session) fn verify_confirm(
        &mut self,
        input: ConfirmInput<'_>,
        policy: &ConfirmPolicy<'_>,
    ) -> ConfirmVerify {
        let ConfirmInput {
            sender,
            target,
            ad,
            sealed,
            tag,
            room_id,
            psk,
        } = input;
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
        let Some(plain) = sealed.get(..plain_len) else {
            return ConfirmVerify::Ignore;
        };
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
        if policy.mode == Mode::Public && info.game != policy.my_game {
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
    pub(in crate::inet::session) fn commit_confirm(
        &mut self,
        sender: [u8; 48],
        verified: VerifiedConfirm,
        cx: &mut Ctx,
        now: Instant,
    ) {
        self.handshake
            .confirm(verified.derived.map(|k| (sender, k)));
        self.last_rx = now;
        self.info = Some(verified.info);
        self.key = verified.key;
        self.fp = verified.fp;
        self.send_confirm(cx, now);
    }

    /// Pure state transition for an inbound `T_DATA` packet on this session.
    pub(in crate::inet::session) fn on_data(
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
        let Some(plain) = pkt.sealed.get(..plain_len) else {
            return DataOutcome::NotMatched;
        };
        self.replay.commit(pkt.c);
        self.last_rx = pkt.now;
        if pkt.from == self.path {
            self.path_rx = pkt.now;
        } else if pkt.from != self.addr && !self.path.is_ipv6() && pkt.from.is_ipv6() {
            // It decrypted, so it's the peer: prefer the direct IPv6 path.
            self.set_path(pkt.from);
            self.path_rx = pkt.now;
            self.probe_until = None;
            acts.push(Act::Log(format!(
                "{}: direct over IPv6 now ({})",
                redact::RedactedAddr::new(pkt.key),
                redact::RedactedAddr::new(pkt.from)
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
            Err(err) => {
                let already_removed = std::mem::replace(&mut self.removed, true);
                let bridge = self.bridge.take_bridge();
                let leaving = matches!(err, frames::FrameError::Leaving);
                DataOutcome::Closed {
                    already_removed,
                    bridge,
                    leaving,
                    reason: err.to_string(),
                }
            }
        }
    }

    /// Pure timer-tick transition for a single session (handshake retries, NAT port fan-out,
    /// liveness/keepalive, IPv6 advertisement/probing/fallback, and bridge finish/attach).
    pub(in crate::inet::session) fn tick(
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
                        redact::RedactedAddr::new(self.addr),
                        now.duration_since(self.created).as_secs()
                    )
                } else if self.handshake.peer().is_some() {
                    format!(
                        "{} answered our punch, but the handshake never finished in {}s",
                        redact::RedactedAddr::new(self.addr),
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
                && !self.addr.ip().is_loopback()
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
                    redact::RedactedAddr::new(addr),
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
                reason: format!(
                    "{}: the mesh connection closed",
                    redact::RedactedAddr::new(addr)
                ),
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
                    reason: format!(
                        "{}: the mesh connection finished",
                        redact::RedactedAddr::new(addr)
                    ),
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
                }
                self.next_advert = now + ADVERT_EVERY;
            }
            if self.path != self.addr {
                if now.duration_since(self.path_rx) >= PATH_QUIET {
                    let addr = self.addr;
                    acts.push(Act::Log(format!(
                        "{}: the IPv6 path went quiet: back to IPv4",
                        redact::RedactedAddr::new(addr)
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
                let mut alts = [self.addr; MAX_ALT];
                let mut n_alts = 0usize;
                for &a in &self.alt {
                    if let Some(slot) = alts.get_mut(n_alts) {
                        *slot = a;
                        n_alts += 1;
                    }
                }
                if let Some(slice) = alts.get(..n_alts) {
                    for &a in slice {
                        self.send_plain_to(cx, a, &ping, now);
                    }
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
