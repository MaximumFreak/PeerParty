use super::*;

impl Inner {
    /// A message from a peer's connection (`Sink::message`), or (`drain`, the peer's
    /// `drain_cut` when it was taken) one `deliver_early` takes off its early queue;
    /// then, under the same lock, what that let out of the peer's gap
    /// (`release_gap_locked`).
    pub(super) fn receive(&self, conn: &Arc<Conn>, msg: Msg, ordered: bool, drain: Option<u64>) {
        let draining = drain.is_some();
        // A number belongs to the ordered stream; a datagram with one is a lie.
        if !ordered && matches!(msg, Msg::Numbered { .. }) {
            return;
        }
        // What a public player sends is bounded and scrubbed first, outside the lock;
        // whether it's then dropped is decided below, under the same lock that counts
        // its number (see `refused`).
        let mut msg = msg;
        let public = conn.is_public();
        let refused = if public {
            let body = match &mut msg {
                Msg::Numbered { msg, .. } => &mut **msg,
                m => m,
            };
            self.bound_public(conn, body)
        } else {
            Ok(())
        };
        let mut drops: Vec<(PeerId, String, &'static str)> = Vec::new();
        {
            // One lock from here through gap draining: the session (see `link`), what is
            // about the session itself, what waits for the peer's `Msg::Session`, the
            // numbers of what came, delivery, and any messages held past a gap that this
            // message unlocked. Holding the lock across gap draining prevents a
            // concurrent ordered connection thread from overtaking a buffered N+1 with
            // N+2 after `link.received(N)` advances `recv`.
            let mut s = self.state.lock();
            let mut msg_opt = Some(msg);
            let mut drain_gap = ordered;
            if ordered {
                if let Some(p) = s.peers.get_mut(&conn.peer) {
                    if drain.is_some_and(|cut| cut != p.drain_cut) {
                        return;
                    }
                    if Arc::ptr_eq(&p.conn, conn)
                        || p.prior.iter().any(|x| Arc::ptr_eq(&x.conn, conn))
                        || conn.retired()
                    {
                        if let Some(Msg::Session {
                            mine,
                            yours,
                            sent,
                            recv,
                            first,
                        }) = msg_opt.as_ref()
                        {
                            self.session_from(
                                s,
                                conn,
                                *mine,
                                *yours,
                                Standing {
                                    sent: *sent,
                                    recv: *recv,
                                    first: *first,
                                },
                            );
                            return;
                        }
                        let recv_before = p.link.recv();
                        if let Some(m) = msg_opt.take() {
                            msg_opt =
                                self.accept_ordered_msg(p, conn, m, draining, refused.is_err());
                        }
                        if msg_opt.is_none() {
                            // `accept_ordered_msg` can advance `recv` via `give_up_gap()`
                            // when `p.gap` or `p.link.beyond` overflows; drain what that
                            // unlocked right away under the same lock so nothing stalls.
                            drain_gap = p.link.recv() > recv_before;
                        }
                    }
                } else {
                    return;
                }
            }
            if let Some(msg) = msg_opt {
                let msg = match msg {
                    Msg::Numbered { msg, .. } => *msg,
                    m => m,
                };
                if let Err(why) = refused {
                    if let Some((socket, why)) = why {
                        drops.push((conn.peer, socket, why));
                    }
                } else {
                    self.dispatch_locked(&mut s, conn, msg, ordered, public, &mut drops);
                }
            }
            if drain_gap {
                self.release_gap_locked(&mut s, conn.peer, &mut drops);
            }
        }
        for (peer, socket, why) in drops {
            self.note_drop(peer, &socket, why);
        }
    }

    /// The peer's messages held past a gap (`Peer::gap`) that it has now reached (the
    /// gap filled, or was given up on), delivered in order while holding `state.lock()`
    /// so no concurrent ordered connection thread can overtake a buffered message. One
    /// whose connection is gone comes as on the live one: it's counted, so nothing
    /// would send it again.
    pub(super) fn release_gap(&self, peer: PeerId) {
        let mut drops: Vec<(PeerId, String, &'static str)> = Vec::new();
        {
            let mut s = self.state.lock();
            self.release_gap_locked(&mut s, peer, &mut drops);
        }
        for (peer, socket, why) in drops {
            self.note_drop(peer, &socket, why);
        }
    }

    fn release_gap_locked(
        &self,
        s: &mut State,
        peer: PeerId,
        drops: &mut Vec<(PeerId, String, &'static str)>,
    ) {
        let mut n = 0u64;
        loop {
            let (c, m) = {
                let Some(p) = s.peers.get_mut(&peer) else {
                    return;
                };
                let recv = p.link.recv();
                if p.gap.first_key_value().is_none_or(|(&k, _)| k > recv) {
                    if n > 0 {
                        (self.log)(&format!(
                            "lan peer {peer} ({}): the {n} message(s) held for a gap delivered, in order",
                            p.name
                        ));
                    }
                    return;
                }
                let Some((_, (c, m))) = p.gap.pop_first() else {
                    return;
                };
                p.gap_bytes = p.gap_bytes.saturating_sub(weight(&m));
                let usable = Arc::ptr_eq(&p.conn, &c)
                    || p.prior.iter().any(|x| Arc::ptr_eq(&x.conn, &c))
                    || c.retired();
                (if usable { c } else { p.conn.clone() }, m)
            };
            n += 1;
            let public = c.is_public();
            let m = match m {
                Msg::Numbered { msg, .. } => *msg,
                m => m,
            };
            self.dispatch_locked(s, &c, m, true, public, drops);
        }
    }

    fn dispatch_locked(
        &self,
        s: &mut State,
        conn: &Arc<Conn>,
        msg: Msg,
        ordered: bool,
        public: bool,
        drops: &mut Vec<(PeerId, String, &'static str)>,
    ) {
        if public && let Some(drop_msg) = check_public_rate(s, conn.peer, &msg) {
            if let Some((socket, why)) = drop_msg {
                drops.push((conn.peer, socket.to_owned(), why));
            }
            return;
        }
        let Some(p) = s.peers.get_mut(&conn.peer) else {
            return;
        };
        let current = Arc::ptr_eq(&p.conn, conn);
        let prior = p.prior.iter().position(|x| Arc::ptr_eq(&x.conn, conn));
        if let Msg::Moved = msg {
            if let Some(slot) = prior.and_then(|i| p.prior.get_mut(i)) {
                // The peer moved too: the old connection is finished both ways.
                slot.done = true;
                slot.conn.retire();
                let before_next = s.inbox.next;
                s.release(self.me, conn.peer);
                if s.inbox.waiting > 0 && s.inbox.next != before_next {
                    self.inbox_arrived.notify_all();
                }
            } else if current {
                // The peer moved to a connection we haven't got yet (see `connected`).
                p.moved_off = Some(conn.clone());
            }
            return;
        }
        match prior {
            Some(i) if ordered && i > 0 => {
                p.held_bytes = p.held_bytes.saturating_add(weight(&msg));
                if let Some(slot) = p.prior.get_mut(i) {
                    slot.held.push(msg);
                }
                self.check_hold(s, conn.peer);
                return;
            }
            Some(_) => {}
            None if current => {
                if ordered && !p.prior.is_empty() {
                    p.held_bytes = p.held_bytes.saturating_add(weight(&msg));
                    p.held.push(msg);
                    self.check_hold(s, conn.peer);
                    return;
                }
            }
            None => {
                // A duplicate retired by the tie-break while the peer is still
                // connected: what the peer sent before it learned which one wins still
                // counts (across the two TCP streams order isn't kept for the brief
                // moment both carry data). Never from a worse path than the live one.
                if !conn.retired() || self.rank_of(conn) != rank(p.trust, p.relayed) {
                    return;
                }
            }
        }
        let (dropped, over, before_next) = (s.inbox.dropped, s.inbox.over_share, s.inbox.next);
        s.handle(self.me, conn.peer, msg, ordered);
        if s.inbox.waiting > 0 && s.inbox.next != before_next {
            self.inbox_arrived.notify_all();
        }
        relay::drain(self, s);
        self.log_inbox_drops(
            conn.peer,
            dropped,
            over,
            s.inbox.dropped,
            s.inbox.over_share,
        );
    }

    /// Processes ordered-stream control frames, early-queue holding, and gap tracking.
    /// Returns `Some(msg)` when the message should continue to dispatch, or `None` when
    /// it was consumed or buffered.
    fn accept_ordered_msg(
        &self,
        p: &mut Peer,
        conn: &Arc<Conn>,
        msg: Msg,
        draining: bool,
        refused: bool,
    ) -> Option<Msg> {
        match &msg {
            Msg::Ack { recv } => {
                if p.phase.is_live() {
                    p.link.acked(*recv);
                }
                return None;
            }
            Msg::Bye => {
                p.bye = true;
                return None;
            }
            Msg::Resend { from } => {
                if p.phase.is_live() {
                    let again = p.link.resend(*from, Instant::now());
                    if !again.is_empty() {
                        (self.log)(&format!(
                            "lan peer {} ({}) missed messages: {} sent again",
                            conn.peer,
                            p.name,
                            again.len()
                        ));
                    }
                    for (n, k) in &again {
                        match k {
                            crate::link::Kept::Msg(m) => {
                                p.conn.send_numbered(*n, m);
                            }
                            crate::link::Kept::Frame(f) => {
                                p.conn.replay_raw(*n, f);
                            }
                        }
                    }
                }
                return None;
            }
            _ => {}
        }
        if p.phase.is_resuming() || (p.draining && !draining) {
            let next_bytes = p.early_bytes.saturating_add(weight(&msg));
            if p.early.len() >= MOVE_HOLD_MAX || next_bytes > MOVE_HOLD_BYTES {
                // Never seen: its Session is the first thing it sends.
                // Close only the overflowing connection; leaves `p.conn` open unless
                // `conn` is `p.conn`.
                conn.close();
            } else {
                p.early_bytes = next_bytes;
                p.early.push_back((conn.clone(), msg));
            }
            return None;
        }
        if let Msg::Numbered { n, .. } = &msg {
            let (n, now) = (*n, Instant::now());
            if !p.link.received(n, now) {
                return None;
            }
            if p.phase.is_live()
                && let Some(n) = p.link.ack_due(now)
            {
                p.conn.send(&Msg::Ack { recv: n });
            }
            if n > p.link.recv() {
                if refused {
                    return Some(msg);
                }
                // Past a gap: held until what's before it comes (`release_gap_locked`).
                if p.gap.is_empty() {
                    (self.log)(&format!(
                        "lan peer {} ({}): message {n} came before {}: holding it until that comes",
                        conn.peer,
                        p.name,
                        p.link.recv() + 1
                    ));
                }
                p.gap_bytes = p.gap_bytes.saturating_add(weight(&msg));
                p.gap.insert(n, (conn.clone(), msg));
                if p.gap.len() > MOVE_HOLD_MAX || p.gap_bytes > MOVE_HOLD_BYTES {
                    (self.log)(&format!(
                        "lan peer {}: too much waiting on a gap in its messages; delivering without it",
                        conn.peer
                    ));
                    let mut released = p.link.recv();
                    let (mut rem_len, mut rem_bytes) = p
                        .gap
                        .range((
                            std::ops::Bound::Excluded(released),
                            std::ops::Bound::Unbounded,
                        ))
                        .fold((0usize, 0usize), |(l, b), (_, (_, m))| {
                            (l.saturating_add(1), b.saturating_add(weight(m)))
                        });
                    while rem_len > MOVE_HOLD_MAX || rem_bytes > MOVE_HOLD_BYTES {
                        p.link.give_up_gap();
                        let now_recv = p.link.recv();
                        if now_recv == released {
                            break;
                        }
                        for (_, (_, m)) in p.gap.range((
                            std::ops::Bound::Excluded(released),
                            std::ops::Bound::Included(now_recv),
                        )) {
                            rem_len = rem_len.saturating_sub(1);
                            rem_bytes = rem_bytes.saturating_sub(weight(m));
                        }
                        released = now_recv;
                    }
                }
                return None;
            }
        }
        Some(msg)
    }

    /// Batched fast path for unreliable `Msg::ChanData` datagrams: acquires `Inner::state`
    /// once per UDP burst, stamps a single `Instant::now()`, pushes all packets, and calls
    /// `arrived.notify_all()` at most once.
    fn receive_chan_data_batch(&self, items: &[crate::mesh::ChanDataItem<'_>]) {
        if items.is_empty() {
            return;
        }
        let public_voice = self.public_voice.load(std::sync::atomic::Ordering::Relaxed);
        let now = Instant::now();
        let mut drops: Vec<(PeerId, String, &'static str)> = Vec::new();
        let mut inbox_logs: Vec<(PeerId, u64, u64, u64, u64)> = Vec::new();
        {
            let mut s = self.state.lock();
            let mut pushed = false;
            for item in items {
                let conn = &item.conn;
                let socket = item.socket;
                let public = conn.is_public();
                if public {
                    if !public_voice && voice_socket(socket) {
                        drops.push((
                            conn.peer,
                            socket.to_owned(),
                            "voice from a public player ignored: voice chat with public players is off",
                        ));
                        continue;
                    }
                    if socket.len() > PUBLIC_SOCKET_BYTES {
                        drops.push((
                            conn.peer,
                            "a channel".to_owned(),
                            "ignored: its name is too long to be one of ours",
                        ));
                        continue;
                    }
                }
                let Some(p) = s.peers.get(&conn.peer) else {
                    continue;
                };
                let current = Arc::ptr_eq(&p.conn, conn);
                if !current
                    && !p.prior.iter().any(|x| Arc::ptr_eq(&x.conn, conn))
                    && (!conn.retired() || self.rank_of(conn) != rank(p.trust, p.relayed))
                {
                    continue;
                }
                let is_stranger = p.stranger;
                let (dropped, over) = (s.inbox.dropped, s.inbox.over_share);
                match s.handle_chan_data_at(
                    super::channel::IncomingChanData {
                        from: conn.peer,
                        socket,
                        channel: item.channel,
                        data: item.data,
                        ordered: false,
                        is_stranger,
                    },
                    now,
                    false,
                ) {
                    super::channel::ChanDataOutcome::Pushed => pushed = true,
                    super::channel::ChanDataOutcome::PublicCapHit => drops.push((
                        conn.peer,
                        "channels".to_owned(),
                        "a new one ignored: this public player has as many open as one may have",
                    )),
                    super::channel::ChanDataOutcome::Ignored => {}
                }
                if s.inbox.dropped != dropped || s.inbox.over_share != over {
                    inbox_logs.push((
                        conn.peer,
                        dropped,
                        over,
                        s.inbox.dropped,
                        s.inbox.over_share,
                    ));
                }
            }
            if pushed && s.inbox.waiting > 0 {
                self.inbox_arrived.notify_all();
            }
        }
        for (peer, socket, why) in drops {
            self.note_drop(peer, &socket, why);
        }
        for (peer, dropped, over, now_dropped, now_over) in inbox_logs {
            self.log_inbox_drops(peer, dropped, over, now_dropped, now_over);
        }
    }

    fn log_inbox_drops(
        &self,
        peer: PeerId,
        dropped: u64,
        over: u64,
        now_dropped: u64,
        now_over: u64,
    ) {
        if now_dropped != dropped && (dropped == 0 || now_dropped.ilog2() != dropped.ilog2()) {
            (self.log)(&format!(
                "lan inbox full ({INBOX_MAX_PACKETS} packets / {} MiB): dropped the oldest; {now_dropped} so far",
                INBOX_MAX_BYTES >> 20
            ));
        }
        if now_over != over && (over == 0 || now_over.ilog2() != over.ilog2()) {
            (self.log)(&format!(
                "lan dropped packets from public player {peer}: its share of the inbox ({PUBLIC_INBOX_PACKETS} packets / {} MiB) is full; {now_over} so far",
                PUBLIC_INBOX_BYTES >> 20
            ));
        }
    }
}

impl Sink for Inner {
    fn connected(&self, conn: &Arc<Conn>, name: String) -> bool {
        #[cfg(any(test, feature = "test-util"))]
        if self.severed.lock().contains(&conn.peer) && !self.relayed(conn) {
            conn.close();
            return false;
        }
        let public = self.lookup_is_public(conn);
        conn.set_public(public);
        if public {
            conn.scrub_as(crate::redact::stand_in(&self.me.0), scrub_outbound);
        }
        let mut s = self.state.lock();
        let preferred = self.me.min(conn.peer);
        if let Some(existing) = s.peers.get_mut(&conn.peer)
            && existing.phase.is_grace()
        {
            // Back after its connection dropped (LINK_GRACE), by whatever path: whether
            // it picks up where it left is decided when its `Msg::Session` comes.
            (self.log)(&format!(
                "lan peer {} ({}) is back, through {}",
                conn.peer,
                existing.name,
                self.how(conn)
            ));
            self.come_back(existing, conn, name);
            return true;
        }
        if let Some(existing) = s.peers.get(&conn.peer) {
            let old = existing.conn.clone();
            let (was, now) = (existing.trust, self.trust(conn));
            let (rank_was, rank_now) = (rank(was, existing.relayed), self.rank_of(conn));
            if rank_now < rank_was {
                // A worse path than the one we have (a public session for a room or LAN
                // peer, a tunnel for a LAN peer): never takes over. The peer decides the
                // same, so nothing is sent on it.
                (self.log)(&format!(
                    "lan peer {} also came through {}: keeping {}",
                    conn.peer,
                    describe(now),
                    describe(was)
                ));
                return false;
            }
            if rank_now > rank_was {
                // A better path came up (the LAN for a tunnelled peer, a room for a public
                // one): move to it without the peer leaving. Everything we send from now
                // on goes on the new connection; the old one ends with `Moved` and stays
                // open until the peer's `Moved` comes back, so neither side loses what
                // was queued on it, and what comes on the new one meanwhile waits for the
                // old one to finish, so order is kept.
                let Some(p) = s.peers.get_mut(&conn.peer) else {
                    return false;
                };
                old.send(&Msg::Moved);
                let done = p.moved_off.take().is_some_and(|c| Arc::ptr_eq(&c, &old));
                if done {
                    old.retire();
                }
                p.prior.push_back(Prior {
                    conn: old.clone(),
                    held: Vec::new(),
                    done,
                    retire_at: Instant::now() + MOVE_WAIT,
                });
                p.conn = conn.clone();
                p.stranger = now == Trust::Public;
                p.trust = now;
                let from = if std::mem::replace(&mut p.relayed, self.relayed(conn)) {
                    "another player"
                } else {
                    describe(was)
                };
                (self.log)(&format!(
                    "lan peer {} ({}) moved from {from} to {}",
                    conn.peer,
                    p.name,
                    self.how(conn)
                ));
                if done {
                    let before_next = s.inbox.next;
                    s.release(self.me, conn.peer);
                    if s.inbox.waiting > 0 && s.inbox.next != before_next {
                        self.inbox_arrived.notify_all();
                    }
                }
                return true;
            }
            if replaces_stale(&old, conn) {
                // The peer dialed us again although we're connected: it restarted or
                // lost the old connection without us noticing. The old one is dead. Its
                // `Msg::Session` says which: a restart starts over (it leaves and joins
                // again), a lost connection picks up where it left.
                (self.log)(&format!(
                    "lan peer {} reconnected; dropping the old connection ({}s old)",
                    conn.peer,
                    old.since.elapsed().as_secs()
                ));
                if !self.grace.is_zero() {
                    let Some(p) = s.peers.get_mut(&conn.peer) else {
                        return false;
                    };
                    self.come_back(p, conn, name);
                    old.close();
                    return true;
                }
                s.peers.remove(&conn.peer);
                old.close();
                s.peer_lost(self.me, conn.peer);
            } else {
                // Both sides dialed: keep the connection the lower id opened, so both
                // ends keep the same one. The other is retired, not cut: what was
                // already queued on it is still delivered.
                if old.initiator == preferred || conn.initiator != preferred {
                    return false;
                }
                old.retire();
                let Some(p) = s.peers.get_mut(&conn.peer) else {
                    return false;
                };
                p.conn = conn.clone();
                if p.moved_off.as_ref().is_some_and(|c| Arc::ptr_eq(c, &old)) {
                    p.moved_off = None;
                }
                // Coming back, it hears from us once the decision is made.
                if !p.phase.is_resuming() {
                    s.greet(conn);
                }
                return true;
            }
        }
        (self.log)(&format!(
            "lan peer {} ({name}) at {}",
            conn.peer,
            self.how(conn)
        ));
        let shown = self.shown_ip(conn);
        let mut p = Peer::new(
            conn.clone(),
            name,
            shown,
            self.trust(conn),
            self.relayed(conn),
        );
        self.tell_session(&mut p);
        s.peers.insert(conn.peer, p);
        s.greet(conn);
        s.events.push_back(Event::PeerJoined(conn.peer));
        true
    }

    fn message(&self, conn: &Arc<Conn>, msg: Msg, ordered: bool) {
        self.receive(conn, msg, ordered, None);
    }

    fn chan_data(&self, conn: &Arc<Conn>, socket: &str, channel: u8, _reliable: bool, data: &[u8]) {
        self.receive_chan_data_batch(&[crate::mesh::ChanDataItem {
            conn: conn.clone(),
            socket,
            channel,
            reliable: false,
            data,
        }]);
    }

    fn chan_data_batch(&self, items: &[crate::mesh::ChanDataItem<'_>]) {
        self.receive_chan_data_batch(items);
    }

    fn disconnected(&self, conn: &Arc<Conn>) {
        let mut s = self.state.lock();
        {
            let mut t = self.tunnels.lock();
            if t.get(&conn.addr).is_some_and(|e| e.down.is_some()) {
                t.remove(&conn.addr);
            }
        }
        let Some(p) = s.peers.get_mut(&conn.peer) else {
            return;
        };
        if let Some(slot) = p
            .prior
            .iter()
            .position(|x| Arc::ptr_eq(&x.conn, conn))
            .and_then(|i| p.prior.get_mut(i))
        {
            // An old connection closed: whatever it carried has arrived.
            slot.done = true;
            let before_next = s.inbox.next;
            s.release(self.me, conn.peer);
            if s.inbox.waiting > 0 && s.inbox.next != before_next {
                self.inbox_arrived.notify_all();
            }
            return;
        }
        if !Arc::ptr_eq(&p.conn, conn) {
            // Neither its live connection nor an old one: nothing changes for the peer.
            (self.log)(&format!(
                "lan peer {}: a connection closed that isn't its live one (that's {})",
                conn.peer,
                self.how(&p.conn)
            ));
            return;
        }
        #[cfg(any(test, feature = "test-util"))]
        if self.unnoticed.lock().contains(&conn.peer) {
            (self.log)(&format!(
                "lan peer {}: its connection closed, unnoticed (test)",
                conn.peer
            ));
            return;
        }
        self.lost(&mut s, conn.peer);
    }

    fn knows(&self, peer: PeerId) -> bool {
        self.state
            .lock()
            .peers
            .get(&peer)
            .is_some_and(Peer::connected)
    }

    fn upgradable(&self, peer: PeerId) -> bool {
        Sink::conn(self, peer).is_some_and(|c| self.tunnel(&c).is_some())
    }

    fn is_room_addr(&self, addr: SocketAddr) -> bool {
        addr.ip().is_loopback()
            && self.tunnels.lock().get(&addr).is_some_and(|e| {
                e.relayed == Some(Trust::Room) || (!e.tunnel.public && e.relayed.is_none())
            })
    }

    fn conn(&self, peer: PeerId) -> Option<Arc<Conn>> {
        self.state
            .lock()
            .peers
            .get(&peer)
            .filter(|p| p.connected())
            .map(|p| p.conn.clone())
    }

    fn other_version(&self, id: PeerId, version: u16) {
        let now = Instant::now();
        let mut v = self.versions.lock();
        if v.len() >= 64 {
            v.retain(|_, (_, at)| now.duration_since(*at) < OTHER_VERSION_FOR);
        }
        let new = v
            .get(&id)
            .is_none_or(|(_, at)| now.duration_since(*at) >= OTHER_VERSION_FOR);
        if v.len() < 64 || v.contains_key(&id) {
            v.insert(id, (version, now));
        }
        drop(v);
        if new {
            (self.log)(&format!(
                "lan: a copy of this game ({id}) runs {} PeerParty (wire version {version}; this one speaks {}): they can't play together until both run the same version",
                if version > crate::wire::VERSION {
                    "a newer"
                } else {
                    "an older"
                },
                crate::wire::VERSION
            ));
        }
    }

    fn log(&self, line: &str) {
        (self.log)(line);
    }
}

/// Checks per-peer public-session channel and rate limits.
/// Returns `Some(Some((socket, reason)))` to drop and log, `Some(None)` to defer silently,
/// or `None` to allow the message through.
fn check_public_rate(
    s: &mut State,
    peer: PeerId,
    msg: &Msg,
) -> Option<Option<(&'static str, &'static str)>> {
    // A channel the stranger doesn't have yet, past what one player may have.
    if let Msg::ChanRequest { socket } | Msg::ChanData { socket, .. } = msg
        && !s.chans.contains_key(by(&(peer, socket.as_str())))
        && s.peer_chan_count(peer) >= PUBLIC_CHANNELS
    {
        return Some(Some((
            "channels",
            "a new one ignored: this public player has as many open as one may have",
        )));
    }
    if let Msg::Invite { .. } = msg
        && let Some(p) = s.peers.get_mut(&peer)
        && !p
            .invites
            .take(Instant::now(), PUBLIC_INVITE_BURST, PUBLIC_INVITE_EVERY)
    {
        return Some(Some((
            "invites",
            "ignored: this public player sends more than a player would",
        )));
    }
    if let Msg::Join { .. } = msg
        && let Some(p) = s.peers.get_mut(&peer)
        && !p
            .joins
            .take(Instant::now(), PUBLIC_JOIN_BURST, PUBLIC_JOIN_EVERY)
    {
        return Some(Some((
            "joins",
            "ignored: this public player sends more than a player would",
        )));
    }
    if let Msg::Presence { kv } = msg
        && let Some(p) = s.peers.get_mut(&peer)
        && !p
            .presences
            .take(Instant::now(), PUBLIC_PRESENCE_BURST, PUBLIC_PRESENCE_EVERY)
    {
        p.presence_late = Some(kv.clone());
        return Some(None);
    }
    None
}

#[cfg(test)]
#[path = "tests/chan_count.rs"]
mod chan_count_tests;
