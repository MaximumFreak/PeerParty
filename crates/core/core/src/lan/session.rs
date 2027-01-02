use super::*;

/// Whether a `Msg::Session` arriving on an already-live peer (`!p.waiting`) can be
/// accepted without tearing down the connection: either we hadn't recorded the peer's
/// session yet (`known == 0`), or the peer's initial greeting (`yours == 0`) arrived a
/// second time for the same session (`known == mine`) during a concurrent dial or path
/// upgrade. A different session (`mine != known`, peer restarted) or a resume attempt
/// (`yours != 0`, peer lost the old connection without us noticing) must reconnect.
pub(super) fn should_keep_live_session(known: u64, mine: u64, yours: u64) -> bool {
    known == 0 || (known == mine && yours == 0)
}

pub(super) fn replaces_stale(old: &Conn, new: &Conn) -> bool {
    !old.retired() && old.addr.ip() == new.addr.ip() && old.since.elapsed() >= RECONNECT_AFTER
}

impl Inner {
    /// Logs traffic on a channel that was dropped, once per peer and socket.
    pub(super) fn note_drop(&self, peer: PeerId, socket: &str, why: &str) {
        let mut d = self.drop_logged.lock();
        if d.len() >= 4096 || !d.insert((peer, format!("{socket} {why}"))) {
            return;
        }
        drop(d);
        (self.log)(&format!(
            "lan {socket} with {peer}: {why} (logged once per player and socket)"
        ));
    }

    /// A peer's live connection is gone (it closed, or the peer showed us through
    /// another player that it lost it, `relay`): it leaves at once if it said goodbye,
    /// else its place is kept a while (LINK_GRACE): what is sent to it waits, and what
    /// its old connections held back is delivered now rather than lost.
    pub(super) fn lost(&self, s: &mut State, peer: PeerId) {
        let Some(p) = s.peers.get_mut(&peer) else {
            return;
        };
        if p.bye || self.grace.is_zero() {
            s.peers.remove(&peer);
            (self.log)(&format!("lan peer {peer} left"));
            s.peer_lost(self.me, peer);
            return;
        }
        // Already counted lost (and not since back on a new connection).
        if p.phase.is_grace() {
            return;
        }
        let until = p
            .phase
            .grace_until()
            .unwrap_or_else(|| Instant::now() + self.grace);
        p.phase = PeerPhase::Grace { until };
        p.said = None;
        p.early.clear();
        p.early_bytes = 0;
        p.draining = false;
        p.drain_cut += 1;
        for x in p.prior.iter_mut() {
            x.done = true;
        }
        (self.log)(&format!(
            "lan peer {peer} ({}) lost its connection: its place is kept {}s for it to come back",
            p.name,
            until
                .saturating_duration_since(Instant::now())
                .as_secs_f32()
                .ceil()
        ));
        let before_next = s.inbox.next;
        s.release(self.me, peer);
        if s.inbox.waiting > 0 && s.inbox.next != before_next {
            self.inbox_arrived.notify_all();
        }
        s.unawait(peer);
    }

    /// Our `Msg::Session` to a peer, on its live connection; what it said is kept for
    /// the decision (`session_from`).
    pub(super) fn tell_session(&self, p: &mut Peer) {
        let st = p.link.standing();
        let yours = p.link.session;
        p.said = Some(st);
        p.conn.send(&Msg::Session {
            mine: self.session,
            yours,
            sent: st.sent,
            recv: st.recv,
            first: st.first,
        });
    }

    /// A peer whose connection dropped is back on `conn` (or one we didn't see drop
    /// dialed again): it waits for the peer's `Msg::Session`.
    pub(super) fn come_back(&self, p: &mut Peer, conn: &Arc<Conn>, name: String) {
        let trust = self.trust(conn);
        p.conn = conn.clone();
        p.trust = trust;
        p.relayed = self.relayed(conn);
        p.stranger = trust == Trust::Public;
        p.name = name;
        p.moved_off = None;
        let until = p
            .phase
            .grace_until()
            .unwrap_or_else(|| Instant::now() + self.grace);
        p.phase = PeerPhase::Resuming { until };
        self.tell_session(p);
    }

    /// A peer's `Msg::Session`. From a new peer it's just its session. From one coming
    /// back, it settles whether the two pick up where they left: the same two sessions
    /// on both sides and nothing missing that isn't kept (`link::can_resume`), decided
    /// alike on both sides from what each said. If so, each sends again what the other
    /// hasn't got and the game sees nothing; if not, the peer leaves and joins again.
    pub(super) fn session_from(
        &self,
        mut s: crate::sync::traced::MutexGuard<'_, State>,
        conn: &Arc<Conn>,
        mine: u64,
        yours: u64,
        theirs: Standing,
    ) {
        let peer = conn.peer;
        let Some(p) = s.peers.get_mut(&peer) else {
            return;
        };
        if !p.phase.is_resuming() {
            let known = p.link.session;
            if should_keep_live_session(known, mine, yours) {
                p.link.session = mine;
                return;
            }
            // It came back on a connection we took for a duplicate of the live one (it
            // restarted, or its old connection died without us seeing): both start
            // again from a clean connection, and the sessions then settle it.
            (self.log)(&format!(
                "lan peer {peer} ({}) started again on another connection: reconnecting",
                p.name
            ));
            p.conn.close();
            conn.close();
            return;
        }
        let said = p.said.unwrap_or_else(|| p.link.standing());
        let same = p.link.session == mine && yours == self.session;
        let resume = same && crate::link::can_resume(said, theirs);
        p.phase = PeerPhase::Live;
        p.said = None;
        // What came early is delivered after the lock is let go, and before anything
        // newer: the peer's other connections' readers queue behind it meanwhile.
        p.draining = true;
        if resume {
            let again = p.link.replay(theirs.recv);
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
            (self.log)(&format!(
                "lan peer {peer} ({}) picked up where it left: {} message(s) sent again",
                p.name,
                again.len()
            ));
        } else {
            let why = if p.link.session != mine {
                "it started again"
            } else if !same {
                "it had given up on us"
            } else {
                "more was missed than was kept"
            };
            (self.log)(&format!(
                "lan peer {peer} ({}) is back, but {why}: it left and joined again",
                p.name
            ));
            p.link = Link::new(mine);
            p.gap.clear();
            p.gap_bytes = 0;
            let c = p.conn.clone();
            s.peer_lost(self.me, peer);
            s.events.push_back(Event::PeerJoined(peer));
            s.greet(&c);
        }
        drop(s);
        self.deliver_early(peer);
    }

    /// What came from a peer before its `Msg::Session`, in the order it came, one at a
    /// time with the lock let go between (delivering takes it). What its connections
    /// bring meanwhile joins the back of the queue (`draining`), so a newer message on
    /// another connection can't overtake an older one held here.
    pub(super) fn deliver_early(&self, peer: PeerId) {
        loop {
            let (c, m, cut) = {
                let mut s = self.state.lock();
                let Some(p) = s.peers.get_mut(&peer) else {
                    return;
                };
                // Lost and back again meanwhile: the next decision delivers what's left.
                if p.phase.is_resuming() || !p.draining {
                    return;
                }
                let Some((c, m)) = p.early.pop_front() else {
                    p.draining = false;
                    p.early_bytes = 0;
                    return;
                };
                p.early_bytes = p.early_bytes.saturating_sub(weight(&m));
                (c, m, p.drain_cut)
            };
            self.receive(&c, m, true, Some(cut));
        }
    }

    /// Too much held back by a move (MOVE_HOLD_MAX): give up on order and deliver.
    pub(super) fn check_hold(&self, s: &mut State, peer: PeerId) {
        let Some(p) = s.peers.get_mut(&peer) else {
            return;
        };
        if p.held_count() <= MOVE_HOLD_MAX && p.held_bytes <= MOVE_HOLD_BYTES {
            return;
        }
        (self.log)(&format!(
            "lan peer {peer}: too much waiting on its old connection; delivering out of order"
        ));
        for x in p.prior.iter_mut() {
            x.done = true;
        }
        let before_next = s.inbox.next;
        s.release(self.me, peer);
        if s.inbox.waiting > 0 && s.inbox.next != before_next {
            self.inbox_arrived.notify_all();
        }
    }
}

impl State {
    /// Whether a peer may be let into what isn't open to everyone: a lobby that isn't
    /// public, a voice room. Anyone on the LAN or in the room may, as before: they are
    /// who the player chose to play with. A public player (anyone at all who runs the
    /// game) only once we invited them, or while they are in a lobby with us.
    pub(super) fn known(&self, peer: PeerId) -> bool {
        let Some(p) = self.peers.get(&peer) else {
            return false;
        };
        !p.stranger
            || p.invited.is_some_and(|t| t.elapsed() < INVITE_STANDS)
            || self
                .lobbies
                .values()
                .any(|h| h.role != Role::Joining && h.lobby.member(peer).is_some())
    }

    /// Posts `msg` to every peer (see `Peer::post`).
    pub(super) fn post_all(&mut self, msg: &Msg) {
        for p in self.peers.values_mut() {
            p.post(msg);
        }
    }

    pub(super) fn send_to(&mut self, peer: PeerId, msg: &Msg) {
        if let Some(p) = self.peers.get_mut(&peer) {
            p.post(msg);
        }
    }

    pub(super) fn send_chan_data(&mut self, peer: PeerId, frame: Vec<u8>) {
        if let Some(p) = self.peers.get_mut(&peer) {
            p.post_chan_data(frame);
        }
    }

    /// `ordered`: the message came off the TCP stream rather than as a datagram.
    pub(super) fn handle(&mut self, me: PeerId, from: PeerId, msg: Msg, ordered: bool) {
        match msg {
            Msg::Hello { .. }
            | Msg::Proof { .. }
            | Msg::Moved
            | Msg::Session { .. }
            | Msg::Ack { .. }
            | Msg::Bye
            | Msg::Numbered { .. }
            | Msg::Resend { .. } => {}
            // Bytes of connections through us or to us: the engine's (`relay::drain`).
            m @ (Msg::Relay { .. } | Msg::RelayEnd { .. }) => self.relay.inbox.push((from, m)),
            m @ (Msg::ChanRequest { .. }
            | Msg::ChanAccept { .. }
            | Msg::ChanData { .. }
            | Msg::ChanClose { .. }) => self.handle_chan(from, m, ordered),
            Msg::Presence { kv } => {
                if self.presence.get(&from) != Some(&kv) {
                    self.presence.insert(from, kv);
                    self.events.push_back(Event::PresenceChanged(from));
                }
            }
            Msg::Invite { connect, lobby } => {
                // A lobby in an invite is only taken from the peer that owns it, or a
                // member, under its owner's signed claim — or from the host of a
                // companion server whose own presence attests both the host and the
                // invited lobby id.
                let lobby = lobby.filter(|l| {
                    ((l.owner == from || l.member(from).is_some()) && l.claim.holds(&l.id, l.owner))
                        || self.companion_owns_lobby(from, l)
                });
                self.events.push_back(Event::Invite {
                    from,
                    connect,
                    lobby,
                });
            }
            m => self.handle_lobby(me, from, m),
        }
    }

    /// Whether `l.owner` is a companion server of `from` whose own presence on this LAN
    /// attests both `peerparty:host == from` and the invited lobby id.
    fn companion_owns_lobby(&self, from: PeerId, l: &Lobby) -> bool {
        if l.namespace != "steam.lobby" || !l.claim.is_none() {
            return false;
        }
        let Some(kv) = self.presence.get(&l.owner) else {
            return false;
        };
        let host = from.hex();
        let is_host = kv
            .iter()
            .any(|(k, v)| k == "peerparty:host" && v.trim().eq_ignore_ascii_case(&host));
        if !is_host {
            return false;
        }
        l.id.strip_prefix("steam:").is_some_and(|sid| {
            !sid.is_empty()
                && kv
                    .iter()
                    .any(|(k, v)| k == "peerparty:steamlobby" && v.trim() == sid)
        })
    }

    /// What else goes with a peer that left: its searches, channels, packets, presence.
    pub(super) fn peer_gone(&mut self, me: PeerId, peer: PeerId) {
        self.unawait(peer);
        relay::peer_gone(self, me, peer);
        let chans: Vec<_> = self
            .chans
            .keys()
            .filter(|(p, _)| *p == peer)
            .cloned()
            .collect();
        for key in chans {
            self.remove_chan(&key);
            self.events.push_back(Event::ChanClosed {
                peer,
                socket: key.1,
                reason: CloseReason::Lost,
            });
        }
        self.inbox.retain(|p| p.peer != peer);
        if self.presence.remove(&peer).is_some() {
            self.events.push_back(Event::PresenceChanged(peer));
        }
        self.events.push_back(Event::PeerLeft(peer));
    }

    /// Delivers what a peer's move held back, as far as its old connections have
    /// finished, oldest first (see `Peer::prior`).
    pub(super) fn release(&mut self, me: PeerId, peer: PeerId) {
        loop {
            let Some(p) = self.peers.get_mut(&peer) else {
                return;
            };
            if !p.prior.front().is_some_and(|f| f.done) {
                return;
            }
            p.prior.pop_front();
            let msgs = match p.prior.front_mut() {
                Some(next) => std::mem::take(&mut next.held),
                None => std::mem::take(&mut p.held),
            };
            let w: usize = msgs.iter().map(weight).sum();
            p.held_bytes = p.held_bytes.saturating_sub(w);
            for m in msgs {
                self.handle(me, peer, m, true);
            }
        }
    }

    /// Pending join requests to send to a newly connected `peer`: joins by id (whose
    /// owner isn't known yet) go to anyone, while joins targeting a known owner only go
    /// to that owner so lobby secrets aren't sent to unrelated peers.
    pub(super) fn pending_joins_for(&self, peer: PeerId) -> Vec<Msg> {
        self.lobbies
            .iter()
            .filter(|(id, held)| {
                held.role == Role::Joining
                    && self.joins.contains_key(id.as_str())
                    && (held.lobby.owner == PeerId::default() || held.lobby.owner == peer)
            })
            .map(|(id, _)| Msg::Join {
                lobby: id.clone(),
                secret: self.join_secrets.get(id).cloned().unwrap_or_default(),
            })
            .collect()
    }

    /// What a newly connected peer needs to know about us straight away.
    pub(super) fn greet(&mut self, conn: &Conn) {
        let joins = self.pending_joins_for(conn.peer);
        let Some(p) = self.peers.get_mut(&conn.peer) else {
            return;
        };
        if !self.my_presence.is_empty() {
            p.post(&Msg::Presence {
                kv: self.my_presence.clone(),
            });
        }
        // Joins still waiting go to a peer met meanwhile: a copy that joins as it starts
        // can ask before it has met the lobby's owner. Others ignore it; the owner
        // answers a member twice alike.
        for msg in joins {
            p.post(&msg);
        }
        // And channels asked for while this peer wasn't there to hear it (a game goes
        // on sending through a second's break in the connection): asked for again, or
        // they would wait for an answer to a question nobody got.
        for ((peer, socket), chan) in &self.chans {
            if *peer == conn.peer && chan.state == ChanState::Pending {
                p.post(&Msg::ChanRequest {
                    socket: socket.clone(),
                });
            }
        }
    }
}
