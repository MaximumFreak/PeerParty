//! Channel operations on `Lan`, split out from `lan::channel`.

use super::*;

/// Delivery and channel-handshake flags for [`Lan::send`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SendOpts {
    /// Send over the reliable ordered stream instead of unreliable datagrams.
    pub reliable: bool,
    /// Hold the packet in the channel's buffer until the channel opens.
    pub allow_delayed: bool,
    /// Automatically request/open the channel when none exists yet.
    pub auto_accept: bool,
}

impl SendOpts {
    /// Reliable, ordered delivery that buffers until open and auto-requests the channel.
    pub const RELIABLE: Self = Self {
        reliable: true,
        allow_delayed: true,
        auto_accept: true,
    };

    /// Unreliable datagram delivery that buffers until open and auto-requests the channel.
    pub const UNRELIABLE: Self = Self {
        reliable: false,
        allow_delayed: true,
        auto_accept: true,
    };

    /// Reliable, ordered delivery that buffers until open without auto-requesting the channel.
    pub const RELIABLE_NO_ACCEPT: Self = Self {
        reliable: true,
        allow_delayed: true,
        auto_accept: false,
    };

    /// Unreliable datagram delivery that drops immediately when the channel is not open.
    pub const UNRELIABLE_NO_DELAY: Self = Self {
        reliable: false,
        allow_delayed: false,
        auto_accept: true,
    };

    /// Delivery with the given reliability flag, buffering until open and auto-requesting the channel.
    pub const fn reliable(reliable: bool) -> Self {
        Self {
            reliable,
            allow_delayed: true,
            auto_accept: true,
        }
    }

    /// Overrides whether packets are buffered until the channel opens.
    pub const fn with_allow_delayed(mut self, allow_delayed: bool) -> Self {
        self.allow_delayed = allow_delayed;
        self
    }

    /// Overrides whether sending auto-requests/opens the channel when none exists yet.
    pub const fn with_auto_accept(mut self, auto_accept: bool) -> Self {
        self.auto_accept = auto_accept;
        self
    }
}

impl Lan {
    // ---- channels ----

    /// Sends `data` to `peer` on `(socket, channel)` with delivery flags in `opts`.
    pub fn send(
        &self,
        peer: PeerId,
        socket: &str,
        channel: u8,
        data: &[u8],
        opts: SendOpts,
    ) -> SendResult {
        let SendOpts {
            reliable,
            allow_delayed,
            auto_accept,
        } = opts;
        // Pre-encode reliable channel data outside `state.lock()` in a single buffer so
        // the critical section only stamps the sequence number and enqueues a shared Arc.
        // Cap pre-encoding at `PUBLIC_FRAME_MAX` so oversized sends to `Trust::Public`
        // peers or unopen channels don't allocate multi-MB buffers before `frame_max()`
        // and `ChanState::Open` checks.
        let mut pre_encoded = if reliable
            && peer != self.inner.me
            && data.len().saturating_add(socket.len()).saturating_add(64)
                <= crate::mesh::PUBLIC_FRAME_MAX
        {
            Some(crate::wire::encode_numbered_chan_data_unnumbered(
                socket, channel, reliable, data,
            ))
        } else {
            None
        };
        let mut s = self.inner.state.lock();
        if peer == self.inner.me {
            let max = crate::wire::MAX_FRAME;
            if data.len().saturating_add(socket.len()).saturating_add(64) > max {
                drop(s);
                self.inner.note_drop(
                    peer,
                    socket,
                    &format!(
                        "not sent: {} bytes in one message, more than the {max} a message to this player can carry",
                        data.len()
                    ),
                );
                return SendResult::Dropped;
            }
            match s.chans.get_mut(by(&(peer, socket))) {
                Some(chan) => {
                    if chan.state == ChanState::Pending {
                        // Receiver already pre-accepted locally before the sender's first packet.
                        let key = (peer, socket.to_string());
                        let before = s.inbox.next;
                        s.open_local_chan(&key);
                        if let Some(chan) = s.chans.get_mut(&key) {
                            chan.traffic.note_sent(data.len());
                        }
                        s.deliver_local(&key, channel, data.to_vec(), reliable);
                        if s.inbox.waiting > 0 && s.inbox.next != before {
                            self.inner.inbox_arrived.notify_all();
                        }
                        return SendResult::Sent;
                    }
                    if chan.state != ChanState::Open {
                        if !allow_delayed
                            || !chan.hold(
                                channel,
                                reliable,
                                data,
                                DELAYED_MAX_PACKETS,
                                DELAYED_MAX_BYTES,
                            )
                        {
                            let why = if allow_delayed {
                                "not sent: the channel isn't open yet and its hold buffer is full"
                            } else {
                                "not sent: the channel isn't open yet"
                            };
                            drop(s);
                            self.inner.note_drop(peer, socket, why);
                            return SendResult::Dropped;
                        }
                        chan.traffic.note_sent(data.len());
                        return SendResult::Held;
                    }
                    let socket_arc = Arc::clone(&chan.socket);
                    chan.traffic.note_sent(data.len());
                    chan.traffic.note_got_at(data.len(), Instant::now());
                    s.inbox.push(Packet {
                        peer,
                        socket: socket_arc,
                        channel,
                        data: data.to_vec(),
                        ordered: reliable,
                    });
                    if s.inbox.waiting > 0 {
                        self.inner.inbox_arrived.notify_all();
                    }
                    return SendResult::Sent;
                }
                None => {
                    if !auto_accept {
                        return SendResult::NoChannel;
                    }
                    let key = (peer, socket.to_string());
                    let mut chan = Chan::new(ChanState::Requested, socket);
                    let why = if !allow_delayed {
                        Some("not sent: the channel isn't open yet")
                    } else if !chan.hold(
                        channel,
                        reliable,
                        data,
                        DELAYED_MAX_PACKETS,
                        DELAYED_MAX_BYTES,
                    ) {
                        Some("not sent: the channel isn't open yet and its hold buffer is full")
                    } else {
                        None
                    };
                    if why.is_none() {
                        chan.traffic.note_sent(data.len());
                    }
                    s.insert_chan(key, chan);
                    s.events.push_back(Event::ChanRequest {
                        peer,
                        socket: socket.to_string(),
                    });
                    if let Some(why) = why {
                        drop(s);
                        self.inner.note_drop(peer, socket, why);
                        return SendResult::Dropped;
                    }
                    return SendResult::Held;
                }
            }
        }
        if let Some(p) = s.peers.get(&peer) {
            if voice_socket(socket) && !self.public_voice() && p.trust == Trust::Public {
                drop(s);
                self.inner.note_drop(
                    peer,
                    socket,
                    "not sent: voice to a public player, and voice chat with public players is off",
                );
                return SendResult::Dropped;
            }
            // Bigger than one message to this peer can be (`Conn::frame_max`, with room for
            // the socket's name and the framing): the connection would drop it unseen, so
            // the game hears it wasn't sent.
            let max = p.conn.frame_max();
            if data.len().saturating_add(socket.len()).saturating_add(64) > max {
                drop(s);
                self.inner.note_drop(
                    peer,
                    socket,
                    &format!(
                        "not sent: {} bytes in one message, more than the {max} a message to this player can carry",
                        data.len()
                    ),
                );
                return SendResult::Dropped;
            }
        }
        let hold_or_reason = |chan: &mut Chan| {
            if !allow_delayed {
                Some("not sent: the channel isn't open yet")
            } else if !chan.hold(
                channel,
                reliable,
                data,
                DELAYED_MAX_PACKETS,
                DELAYED_MAX_BYTES,
            ) {
                Some("not sent: the channel isn't open yet and its hold buffer is full")
            } else {
                None
            }
        };
        match s.chans.get_mut(by(&(peer, socket))) {
            Some(chan) => {
                if chan.state != ChanState::Open {
                    if let Some(why) = hold_or_reason(chan) {
                        drop(s);
                        self.inner.note_drop(peer, socket, why);
                        return SendResult::Dropped;
                    }
                    chan.traffic.note_sent(data.len());
                    return SendResult::Held;
                }
                chan.traffic.note_sent(data.len());
            }
            None => {
                if !auto_accept {
                    return SendResult::NoChannel;
                }
                let mut chan = Chan::new(ChanState::Pending, socket);
                let why = hold_or_reason(&mut chan);
                if why.is_none() {
                    chan.traffic.note_sent(data.len());
                }
                s.insert_chan((peer, socket.to_string()), chan);
                s.send_to(
                    peer,
                    &Msg::ChanRequest {
                        socket: socket.into(),
                    },
                );
                if let Some(why) = why {
                    drop(s);
                    self.inner.note_drop(peer, socket, why);
                    return SendResult::Dropped;
                }
                return SendResult::Held;
            }
        }
        if reliable {
            if let Some(frame) = pre_encoded.take() {
                s.send_chan_data(peer, frame);
            } else {
                let msg = Msg::ChanData {
                    socket: socket.into(),
                    channel,
                    reliable,
                    data: data.to_vec(),
                };
                s.send_to(peer, &msg);
            }
        } else {
            // A datagram has no number to take under the lock, and its send_to (or
            // the TCP queue it falls back to) needn't hold every other thread up.
            let conn = s
                .peers
                .get(&peer)
                .filter(|p| p.phase.is_live())
                .map(|p| p.conn.clone());
            drop(s);
            if let Some(conn) = conn {
                conn.send_unreliable_chan(socket, channel, reliable, data);
            }
        }
        SendResult::Sent
    }

    /// Whether unreliable data to `peer` travels over UDP yet.
    pub fn udp_ready(&self, peer: PeerId) -> bool {
        let s = self.inner.state.lock();
        s.peers
            .get(&peer)
            .is_some_and(|p| p.phase.is_live() && p.conn.udp_ready())
    }

    /// Whether our datagrams to `peer` carry sequence numbers (it runs this version too).
    pub fn udp_sequenced(&self, peer: PeerId) -> bool {
        let s = self.inner.state.lock();
        s.peers
            .get(&peer)
            .is_some_and(|p| p.phase.is_live() && p.conn.udp_sequenced())
    }

    /// Accepts or requests a channel with `peer` on `socket`.
    pub fn accept(&self, peer: PeerId, socket: &str) {
        let mut s = self.inner.state.lock();
        if peer == self.inner.me {
            match s.chans.get(by(&(peer, socket))).map(|c| c.state) {
                Some(ChanState::Open | ChanState::Pending) => {}
                Some(ChanState::Requested) => {
                    let key = (peer, socket.to_string());
                    let before = s.inbox.next;
                    s.open_local_chan(&key);
                    if s.inbox.waiting > 0 && s.inbox.next != before {
                        self.inner.inbox_arrived.notify_all();
                    }
                }
                None => {
                    let key = (peer, socket.to_string());
                    s.insert_chan(key, Chan::new(ChanState::Pending, socket));
                }
            }
            return;
        }
        match s.chans.get(by(&(peer, socket))).map(|c| c.state) {
            Some(ChanState::Open) => {}
            Some(ChanState::Requested) => {
                let key = (peer, socket.to_string());
                s.send_to(
                    peer,
                    &Msg::ChanAccept {
                        socket: socket.into(),
                    },
                );
                s.open_chan(&key);
            }
            Some(ChanState::Pending) => s.send_to(
                peer,
                &Msg::ChanRequest {
                    socket: socket.into(),
                },
            ),
            None => {
                let key = (peer, socket.to_string());
                s.insert_chan(key, Chan::new(ChanState::Pending, socket));
                s.send_to(
                    peer,
                    &Msg::ChanRequest {
                        socket: socket.into(),
                    },
                );
            }
        }
    }

    /// Closes our channels with `peer` on `socket`, or on every socket.
    pub fn close(&self, peer: PeerId, socket: Option<&str>) {
        let mut s = self.inner.state.lock();
        if let Some(sock) = socket {
            if let Some((key, _)) = s.chans.get_key_value(by(&(peer, sock))) {
                let key = key.clone();
                s.close_chan(key, true);
            }
            return;
        }
        let keys: Vec<_> = s
            .chans
            .keys()
            .filter(|(p, _)| *p == peer)
            .cloned()
            .collect();
        for key in keys {
            s.close_chan(key, true);
        }
    }

    /// Our channel with `peer` on `socket`, if there is one.
    pub fn channel_info(&self, peer: PeerId, socket: &str) -> Option<ChanInfo> {
        let s = self.inner.state.lock();
        let c = s.chans.get(by(&(peer, socket)))?;
        Some(ChanInfo {
            state: c.state,
            held_packets: c.delayed.len(),
            held_bytes: c.delayed_bytes,
        })
    }

    /// Closes every channel on `socket`.
    pub fn close_socket(&self, socket: &str) {
        let mut s = self.inner.state.lock();
        let keys: Vec<_> = s
            .chans
            .keys()
            .filter(|(_, k)| k == socket)
            .cloned()
            .collect();
        for key in keys {
            s.close_chan(key, true);
        }
    }

    /// Returns the size of the next queued packet on `channel` (or any channel if `None`).
    pub fn next_packet_size(&self, channel: Option<u8>) -> Option<usize> {
        self.next_packet_size_where(channel, |_| true)
    }

    /// Receives the oldest queued packet on `channel` (or any channel if `None`).
    pub fn receive(&self, channel: Option<u8>) -> Option<Packet> {
        self.receive_where(channel, |_| true)
    }

    /// The next packet on a socket `want` accepts. Front ends keep their packets apart
    /// by socket name (Steam's are "steam:...").
    pub fn next_packet_size_where(
        &self,
        channel: Option<u8>,
        want: impl Fn(&str) -> bool,
    ) -> Option<usize> {
        let s = self.inner.state.lock();
        s.inbox.peek_len(channel, want)
    }

    /// Waits up to `timeout` for a packet on a socket `want` accepts (true: one waits),
    /// for a thread that reads its sockets' packets as they come rather than polling.
    pub fn wait_for_packet(&self, timeout: Duration, want: impl Fn(&str) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut s = self.inner.state.lock();
        loop {
            if s.inbox.peek_len(None, &want).is_some() {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            s.inbox.waiting += 1;
            s = s.wait_timeout(&self.inner.inbox_arrived, left);
            s.inbox.waiting -= 1;
        }
    }

    /// Receives the oldest queued packet on `channel` whose socket matches `want`.
    pub fn receive_where(
        &self,
        channel: Option<u8>,
        want: impl Fn(&str) -> bool,
    ) -> Option<Packet> {
        let mut s = self.inner.state.lock();
        let p = s.inbox.take(channel, want)?;
        if let Some(c) = s.chans.get_mut(by(&(p.peer, p.socket.as_ref()))) {
            c.traffic.note_read_at(1, Instant::now());
        }
        Some(p)
    }

    /// Drains up to `limit` packets on `(channel, socket)` pairs `want` accepts under a
    /// single lock, appending them into `out` in arrival order. Returns how many were drained.
    pub fn receive_batch_where_channel(
        &self,
        limit: usize,
        want: impl Fn(u8, &str) -> bool,
        out: &mut Vec<Packet>,
    ) -> usize {
        if limit == 0 {
            return 0;
        }
        let mut s = self.inner.state.lock();
        let start = out.len();
        let drained = s.inbox.take_batch_where(limit, want, out);
        if drained == 0 {
            return 0;
        }
        let Some((first, rest)) = out.get(start..).and_then(|s| s.split_first()) else {
            return drained;
        };
        let now = Instant::now();
        let mut run_peer = first.peer;
        let mut run_socket: &str = first.socket.as_ref();
        let mut run_count = 1u64;
        for p in rest {
            if p.peer == run_peer && p.socket.as_ref() == run_socket {
                run_count += 1;
            } else {
                if let Some(c) = s.chans.get_mut(by(&(run_peer, run_socket))) {
                    c.traffic.note_read_at(run_count, now);
                }
                run_peer = p.peer;
                run_socket = p.socket.as_ref();
                run_count = 1;
            }
        }
        if let Some(c) = s.chans.get_mut(by(&(run_peer, run_socket))) {
            c.traffic.note_read_at(run_count, now);
        }
        drained
    }

    /// Drains up to `limit` packets on sockets `want` accepts under a single lock,
    /// appending them into `out` in arrival order. Returns how many were drained.
    pub fn receive_batch_where(
        &self,
        channel: Option<u8>,
        limit: usize,
        want: impl Fn(&str) -> bool,
        out: &mut Vec<Packet>,
    ) -> usize {
        self.receive_batch_where_channel(
            limit,
            |ch, sock| channel.is_none_or(|c| c == ch) && want(sock),
            out,
        )
    }

    /// `peer`, its connection's state, what went over our channels with it since the
    /// last traffic report (`TRAFFIC_EVERY`) and how many of its packets wait unread, as
    /// one text for the log: for a front end to log when the game ends a session (had
    /// the link gone quiet first?).
    pub fn describe_link(&self, peer: PeerId) -> String {
        self.inner
            .state
            .lock()
            .link_text(peer, Instant::now(), false)
    }

    /// Drops queued packets, both received and held for sending.
    pub fn clear(&self, peer: Option<PeerId>, socket: Option<&str>) {
        let mut s = self.inner.state.lock();
        let hit =
            |p: &PeerId, k: &str| peer.is_none_or(|x| x == *p) && socket.is_none_or(|x| x == k);
        s.inbox.retain(|p| !hit(&p.peer, &p.socket));
        for ((p, k), c) in s.chans.iter_mut() {
            if hit(p, k) {
                c.take_delayed();
            }
        }
    }

    /// (packets, bytes) waiting to be received.
    pub fn inbox_size(&self) -> (u64, u64) {
        let s = self.inner.state.lock();
        (s.inbox.len as u64, s.inbox.bytes as u64)
    }
}
