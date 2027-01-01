//! Channel state transitions on `State`, split out from `lan::channel`.

use super::*;

pub(in crate::lan) struct IncomingChanData<'a> {
    pub(in crate::lan) from: PeerId,
    pub(in crate::lan) socket: &'a str,
    pub(in crate::lan) channel: u8,
    pub(in crate::lan) data: &'a [u8],
    pub(in crate::lan) ordered: bool,
    pub(in crate::lan) is_stranger: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::lan) enum ChanDataOutcome {
    Pushed,
    Ignored,
    PublicCapHit,
}

/// Maximum number of closed channels with unread packets retained within `CLOSED_KEEP`.
const MAX_CLOSED_UNREAD: usize = 256;

impl State {
    /// Every TRAFFIC_EVERY, a line for each peer whose channels carried anything since
    /// the last one or that has packets waiting unread: what went each way by socket,
    /// what waits, and the connection's own state. A log then shows whether a session
    /// that ended had gone quiet first, or the game stopped reading, or neither.
    pub(in crate::lan) fn traffic_report(&mut self, now: Instant) -> Vec<String> {
        let since = *self.traffic_at.get_or_insert(now);
        if now.saturating_duration_since(since) < TRAFFIC_EVERY {
            return Vec::new();
        }
        self.traffic_at = Some(now);
        let mut peers: Vec<PeerId> = self
            .chans
            .iter()
            .filter(|((peer, _), c)| c.traffic.any() || self.inbox.per_peer.contains_key(peer))
            .map(|((peer, _), _)| *peer)
            .collect();
        peers.sort_unstable();
        peers.dedup();
        let span = ago(now.saturating_duration_since(since));
        let mut lines: Vec<String> = peers
            .iter()
            .map(|p| {
                format!(
                    "lan traffic over the last {span} with {}",
                    self.link_text(*p, now, true)
                )
            })
            .collect();
        for c in self.chans.values_mut() {
            c.traffic.reset();
        }
        if !lines.is_empty() && (self.inbox.dropped > 0 || self.inbox.over_share > 0) {
            lines.push(format!(
                "lan inbox: {} packet(s) dropped so far for lack of room (the game read too slowly), {} of public players' past their share",
                self.inbox.dropped, self.inbox.over_share
            ));
        }
        lines
    }

    /// `peer`, its connection's state, what went over our channels with it since the
    /// last traffic report by socket (`only_active`: just the ones that carried
    /// something), and how many of its packets wait unread, as of `now`.
    pub(in crate::lan) fn link_text(
        &self,
        peer: PeerId,
        now: Instant,
        only_active: bool,
    ) -> String {
        let mut chans: Vec<String> = self
            .chans
            .iter()
            .filter(|((p, _), c)| *p == peer && (!only_active || c.traffic.any()))
            .map(|((_, socket), c)| format!("{socket}: {}", c.traffic.describe(now)))
            .collect();
        chans.sort();
        if chans.is_empty() {
            chans.push("no channels".into());
        }
        let (unread, unread_bytes) = self.inbox.per_peer.get(&peer).copied().unwrap_or_default();
        let link = match self.peers.get(&peer) {
            Some(p) if !p.phase.is_live() => format!(
                "{}: its connection dropped, waiting for it to come back",
                p.name
            ),
            Some(p) => format!(
                "{}: connected {} ago, {}, {} queued to send, {} stale datagrams dropped",
                p.name,
                ago(now.saturating_duration_since(p.joined)),
                if p.conn.udp_ready() {
                    "datagrams over UDP"
                } else {
                    "everything over TCP"
                },
                size_text(p.conn.queued_bytes() as u64),
                p.conn
                    .dgram_drops
                    .load(std::sync::atomic::Ordering::Relaxed)
            ),
            None if self.me == Some(peer) => "loopback".to_string(),
            None => "no longer connected".to_string(),
        };
        format!(
            "{peer} ({link}): {}; {unread} packet(s) ({}) wait unread",
            chans.join("; "),
            size_text(unread_bytes as u64)
        )
    }

    pub(in crate::lan) fn deliver_local(
        &mut self,
        key: &(PeerId, String),
        channel: u8,
        data: Vec<u8>,
        ordered: bool,
    ) {
        let Some(chan) = self.chans.get_mut(key) else {
            return;
        };
        chan.traffic.note_got_at(data.len(), Instant::now());
        let socket = Arc::clone(&chan.socket);
        self.inbox.push(Packet {
            peer: key.0,
            socket,
            channel,
            data,
            ordered,
        });
    }

    pub(in crate::lan) fn open_local_chan(&mut self, key: &(PeerId, String)) {
        let Some(chan) = self.chans.get_mut(key) else {
            return;
        };
        chan.state = ChanState::Open;
        let delayed = chan.take_delayed();
        let socket = Arc::clone(&chan.socket);
        for (channel, reliable, data) in delayed {
            chan.traffic.note_got_at(data.len(), Instant::now());
            self.inbox.push(Packet {
                peer: key.0,
                socket: Arc::clone(&socket),
                channel,
                data,
                ordered: reliable,
            });
        }
        self.events.push_back(Event::ChanOpen {
            peer: key.0,
            socket: key.1.clone(),
        });
    }

    pub(in crate::lan) fn open_chan(&mut self, key: &(PeerId, String)) {
        let Some(chan) = self.chans.get_mut(key) else {
            return;
        };
        chan.state = ChanState::Open;
        let delayed = chan.take_delayed();
        for (channel, reliable, data) in delayed {
            self.send_to(
                key.0,
                &Msg::ChanData {
                    socket: key.1.clone(),
                    channel,
                    reliable,
                    data,
                },
            );
        }
        self.events.push_back(Event::ChanOpen {
            peer: key.0,
            socket: key.1.clone(),
        });
    }

    /// What peers sent on channels they closed, unread after CLOSED_KEEP: gone, unless
    /// the channel opened again (then it's the new channel's to read).
    pub(in crate::lan) fn forget_closed_unread(&mut self, now: Instant) {
        if !self
            .closed_unread
            .iter()
            .any(|(_, at)| now.duration_since(*at) >= CLOSED_KEEP)
        {
            return;
        }
        let (old, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.closed_unread)
            .into_iter()
            .partition(|(_, at)| now.duration_since(*at) >= CLOSED_KEEP);
        self.closed_unread = keep;
        let drop_keys: HashSet<(PeerId, String)> = old
            .into_iter()
            .map(|(k, _)| k)
            .filter(|k| !self.chans.contains_key(k))
            .collect();
        if !drop_keys.is_empty() {
            self.inbox
                .retain(|p| !drop_keys.contains(by(&(p.peer, p.socket.as_ref()))));
        }
    }

    pub(in crate::lan) fn close_chan(&mut self, key: (PeerId, String), local: bool) {
        if self.remove_chan(&key).is_none() {
            return;
        }
        if local {
            self.send_to(
                key.0,
                &Msg::ChanClose {
                    socket: key.1.clone(),
                },
            );
        }
        // Closing our end drops what we hadn't read. When the peer closes, what it sent
        // before closing stays readable, as on a TCP stream: a game's last message
        // (a disconnect) is often sent just before it leaves.
        if local {
            self.inbox.drop_from_peer_socket(key.0, key.1.as_str());
        } else {
            let has_unread = self.inbox.has_unread_from(key.0, key.1.as_str());
            if has_unread {
                let now = Instant::now();
                if let Some((_, at)) = self.closed_unread.iter_mut().find(|(k, _)| *k == key) {
                    *at = now;
                } else {
                    if self.closed_unread.len() >= MAX_CLOSED_UNREAD
                        && let Some((idx, _)) = self
                            .closed_unread
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, (_, at))| *at)
                    {
                        let (evicted, _) = self.closed_unread.swap_remove(idx);
                        if !self.chans.contains_key(&evicted) {
                            self.inbox
                                .drop_from_peer_socket(evicted.0, evicted.1.as_str());
                        }
                    }
                    self.closed_unread.push((key.clone(), now));
                }
            }
        }
        self.events.push_back(Event::ChanClosed {
            peer: key.0,
            socket: key.1,
            reason: if local {
                CloseReason::ByLocal
            } else {
                CloseReason::ByPeer
            },
        });
    }

    /// A channel message from `from` (`State::handle` passes them on); `ordered`: it came
    /// off the TCP stream rather than as a datagram.
    pub(in crate::lan) fn handle_chan(&mut self, from: PeerId, msg: Msg, ordered: bool) {
        match msg {
            Msg::ChanRequest { socket } => {
                match self
                    .chans
                    .get(by(&(from, socket.as_str())))
                    .map(|c| c.state)
                {
                    None => {
                        let key = (from, socket.clone());
                        self.insert_chan(key, Chan::new(ChanState::Requested, socket.as_str()));
                        self.events
                            .push_back(Event::ChanRequest { peer: from, socket });
                    }
                    // Both asked at once: both already agree.
                    Some(ChanState::Pending) => {
                        let key = (from, socket.clone());
                        self.send_to(from, &Msg::ChanAccept { socket });
                        self.open_chan(&key);
                    }
                    Some(ChanState::Open) => self.send_to(from, &Msg::ChanAccept { socket }),
                    Some(ChanState::Requested) => {}
                }
            }
            Msg::ChanAccept { socket } => {
                let key = (from, socket);
                if self
                    .chans
                    .get(&key)
                    .is_some_and(|c| c.state == ChanState::Pending)
                {
                    self.open_chan(&key);
                }
            }
            Msg::ChanData {
                socket,
                channel,
                data,
                ..
            } => match self.chans.get_mut(by(&(from, socket.as_str()))) {
                Some(c) if c.state == ChanState::Open => {
                    c.traffic.note_got_at(data.len(), Instant::now());
                    let p = Packet {
                        peer: from,
                        socket: Arc::clone(&c.socket),
                        channel,
                        data,
                        ordered,
                    };
                    if self.peers.get(&from).is_some_and(|p| p.stranger) {
                        self.inbox.push_stranger(p);
                    } else {
                        self.inbox.push(p);
                    }
                }
                None => {
                    self.insert_chan(
                        (from, socket.clone()),
                        Chan::new(ChanState::Requested, socket.as_str()),
                    );
                    self.events
                        .push_back(Event::ChanRequest { peer: from, socket });
                }
                Some(_) => {}
            },
            Msg::ChanClose { socket } => self.close_chan((from, socket), false),
            _ => {}
        }
    }

    /// Borrowed fast path for `Msg::ChanData`, avoiding `String`/`Vec<u8>` allocations
    /// when the channel isn't open or a public player's inbox share is full.
    pub(in crate::lan) fn handle_chan_data_at(
        &mut self,
        msg: IncomingChanData<'_>,
        now: Instant,
        notify: bool,
    ) -> ChanDataOutcome {
        let IncomingChanData {
            from,
            socket,
            channel,
            data,
            ordered,
            is_stranger,
        } = msg;
        match self.chans.get_mut(by(&(from, socket))) {
            Some(c) if c.state == ChanState::Open => {
                c.traffic.note_got_at(data.len(), now);
                if is_stranger && !self.inbox.stranger_fits(from, data.len()) {
                    self.inbox.over_share += 1;
                    return ChanDataOutcome::Ignored;
                }
                let p = Packet {
                    peer: from,
                    socket: Arc::clone(&c.socket),
                    channel,
                    data: data.to_vec(),
                    ordered,
                };
                if notify {
                    self.inbox.push(p);
                } else {
                    self.inbox.push_quiet(p);
                }
                ChanDataOutcome::Pushed
            }
            None => {
                if is_stranger && self.peer_chan_count(from) >= PUBLIC_CHANNELS {
                    return ChanDataOutcome::PublicCapHit;
                }
                let socket_str = socket.to_owned();
                self.insert_chan(
                    (from, socket_str.clone()),
                    Chan::new(ChanState::Requested, socket),
                );
                self.events.push_back(Event::ChanRequest {
                    peer: from,
                    socket: socket_str,
                });
                ChanDataOutcome::Ignored
            }
            Some(_) => ChanDataOutcome::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_unread(state: &mut State, peer: PeerId, socket: &str, payload: &[u8]) {
        state.inbox.push(Packet {
            peer,
            socket: Arc::from(socket),
            channel: 0,
            data: payload.to_vec(),
            ordered: true,
        });
    }

    #[test]
    fn peer_id_sort_unstable_matches_display_hex_order() {
        let mut by_bytes = vec![
            PeerId([0xff; 16]),
            PeerId([0x0a; 16]),
            PeerId([0x09; 16]),
            PeerId([0x10; 16]),
            PeerId([0x00; 16]),
            PeerId([0x0f; 16]),
            PeerId([0xab, 0xcd, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
            PeerId([0xab, 0xcd, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            PeerId([0x0f; 16]),
        ];
        let mut by_string = by_bytes.clone();

        by_bytes.sort_unstable();
        by_bytes.dedup();
        by_string.sort_by_key(ToString::to_string);
        by_string.dedup();

        assert_eq!(by_bytes, by_string);
    }

    #[test]
    fn forget_closed_unread_empty_is_noop() {
        let mut state = State::default();
        let peer = PeerId([0x01; 16]);
        push_unread(&mut state, peer, "sock-a", b"keep");

        state.forget_closed_unread(Instant::now());

        assert!(state.closed_unread.is_empty());
        assert!(state.inbox.has_unread_from(peer, "sock-a"));
    }

    #[test]
    fn forget_closed_unread_unexpired_fast_path_preserves_entries_and_packets() {
        let mut state = State::default();
        let peer = PeerId([0x02; 16]);
        let closed_at = Instant::now();
        push_unread(&mut state, peer, "sock-live", b"msg");
        state
            .closed_unread
            .push(((peer, "sock-live".to_string()), closed_at));

        let before_expiry = closed_at + CLOSED_KEEP - Duration::from_millis(1);
        state.forget_closed_unread(before_expiry);

        assert_eq!(state.closed_unread.len(), 1);
        assert!(state.inbox.has_unread_from(peer, "sock-live"));
    }

    #[test]
    fn forget_closed_unread_mixed_drops_only_expired_entries_and_packets() {
        let mut state = State::default();
        let peer_old = PeerId([0x03; 16]);
        let peer_live = PeerId([0x04; 16]);
        let t0 = Instant::now();
        push_unread(&mut state, peer_old, "sock-old", b"drop");
        push_unread(&mut state, peer_live, "sock-live", b"keep");
        state
            .closed_unread
            .push(((peer_old, "sock-old".to_string()), t0));
        state.closed_unread.push((
            (peer_live, "sock-live".to_string()),
            t0 + Duration::from_millis(10),
        ));

        state.forget_closed_unread(t0 + CLOSED_KEEP);

        assert_eq!(state.closed_unread.len(), 1);
        assert_eq!(
            state.closed_unread[0].0,
            (peer_live, "sock-live".to_string())
        );
        assert!(!state.inbox.has_unread_from(peer_old, "sock-old"));
        assert!(state.inbox.has_unread_from(peer_live, "sock-live"));
    }

    #[test]
    fn handle_chan_request_dedups_requested_and_open() {
        let mut state = State::default();
        let peer = PeerId([0x11; 16]);
        state.handle_chan(
            peer,
            Msg::ChanRequest {
                socket: "sock-a".into(),
            },
            true,
        );
        assert_eq!(state.events.len(), 1);
        assert_eq!(
            state.chans.get(by(&(peer, "sock-a"))).map(|c| c.state),
            Some(ChanState::Requested)
        );
        // Duplicate while Requested emits no second event.
        state.handle_chan(
            peer,
            Msg::ChanRequest {
                socket: "sock-a".into(),
            },
            true,
        );
        assert_eq!(state.events.len(), 1);
        // Duplicate while Open stays Open and emits no extra event.
        let key = (peer, "sock-a".to_string());
        state.open_chan(&key);
        let events_after_open = state.events.len();
        state.handle_chan(
            peer,
            Msg::ChanRequest {
                socket: "sock-a".into(),
            },
            true,
        );
        assert_eq!(state.events.len(), events_after_open);
        assert_eq!(
            state.chans.get(by(&(peer, "sock-a"))).map(|c| c.state),
            Some(ChanState::Open)
        );
    }
}
