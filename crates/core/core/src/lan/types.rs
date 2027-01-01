use super::*;

/// A new connection from a peer we're connected to, from the same address, replaces the
/// old one outright once the old one is this old: the peer restarted or lost the old
/// connection without us noticing. Both sides dialing at once (the tie-break case) only
/// happens within a dial's timeouts of the first connection, well under this.
pub(super) const RECONNECT_AFTER: Duration = Duration::from_secs(15);
/// After moving a peer to a better connection we keep the old one open until the peer
/// says it moved too (`Msg::Moved`), so nothing either side queued on it is lost. A peer
/// that doesn't (an older copy) gets this long before the old connection is retired.
pub(super) const MOVE_WAIT: Duration = Duration::from_secs(10);
/// Ordered messages held at most while a move finishes (see `Peer::held`); past that
/// they're delivered as they come and order across the two connections isn't kept.
pub(super) const MOVE_HOLD_MAX: usize = 65_536;
/// And at most this many bytes of them, per peer (a count alone lets a peer's big
/// messages pile up to gigabytes while its old connection drains).
pub(super) const MOVE_HOLD_BYTES: usize = 64 << 20;

/// About what a message takes held in memory: its channel data, else a little. A
/// numbered message weighs what it carries.
pub(super) fn weight(m: &Msg) -> usize {
    match m {
        Msg::Numbered { msg, .. } => weight(msg),
        Msg::ChanData { socket, data, .. } => data.len() + socket.len() + 64,
        Msg::Relay { data, .. } => data.len() + 64,
        Msg::Join { lobby, secret } => lobby.len() + secret.len() + 64,
        Msg::Invite { connect, .. } => connect.len() + 256,
        Msg::Presence { kv } => {
            kv.iter()
                .map(|(k, v)| k.len() + v.len() + 48)
                .sum::<usize>()
                + 64
        }
        _ => 256,
    }
}
/// How long a peer whose connection dropped keeps its place: it is still a peer, in its
/// lobbies and channels, and what is sent to it waits (see `link`). Back within this, it
/// picks up where it left and the game sees nothing; not back, it leaves. Without this a
/// break between a member and a lobby's owner split the lobby for good: the member made
/// itself or another the owner, the owner dropped the member, and the reconnect that
/// followed was a stranger to both lobbies. A copy that quits says so (`Msg::Bye`) and
/// leaves at once.
pub(super) const LINK_GRACE: Duration = Duration::from_secs(10);
/// How long a tunnel's mesh connection may outlive its bridge closing its end (what came
/// is still being read meanwhile) before we cut it ourselves: the close doesn't always
/// reach our end, and a peer that left would stay listed.
pub(super) const TUNNEL_END_WAIT: Duration = Duration::from_secs(2);

/// Status change reported for a member of a lobby.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberStatus {
    /// The member joined the lobby.
    Joined,
    /// The member left the lobby voluntarily.
    Left,
    /// The member disconnected unexpectedly.
    Disconnected,
    /// The lobby owner kicked the member.
    Kicked,
    /// The member was promoted to lobby owner.
    Promoted,
    /// The lobby was closed.
    Closed,
}

/// Reason a peer channel was closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// Closed by the local engine.
    ByLocal,
    /// Closed by the remote peer.
    ByPeer,
    /// The peer's connection to us went away.
    Lost,
}

/// Event emitted by [`Lan::poll`].
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(
    target_pointer_width = "64",
    expect(
        clippy::large_enum_variant,
        reason = "inline Lobby/Session variants avoid extra heap allocation on hot event queue"
    )
)]
pub enum Event {
    /// A peer connected and completed handshake.
    PeerJoined(PeerId),
    /// A peer disconnected and did not return within the grace window.
    PeerLeft(PeerId),
    /// A lobby search completed with matching lobbies.
    SearchDone {
        /// Search identifier returned by [`Lan::search`].
        search: u64,
        /// Matching lobbies returned by peers and ourselves.
        results: Vec<Lobby>,
    },
    /// A lobby join attempt finished.
    JoinDone {
        /// Lobby identifier that was joined or attempted.
        lobby: String,
        /// Outcome of the join attempt.
        result: JoinResult,
    },
    /// A lobby's metadata or attributes changed.
    LobbyUpdated {
        /// Lobby identifier.
        lobby: String,
    },
    /// A lobby member's membership status changed.
    MemberStatus {
        /// Lobby identifier.
        lobby: String,
        /// Affected member's `PeerId`.
        member: PeerId,
        /// New membership status.
        status: MemberStatus,
    },
    /// A lobby member's attributes changed.
    MemberUpdated {
        /// Lobby identifier.
        lobby: String,
        /// Affected member's `PeerId`.
        member: PeerId,
    },
    /// A peer requested a channel on `socket`.
    ChanRequest {
        /// Requesting peer's `PeerId`.
        peer: PeerId,
        /// Socket name requested.
        socket: String,
    },
    /// A channel with `peer` on `socket` is now open.
    ChanOpen {
        /// Remote peer's `PeerId`.
        peer: PeerId,
        /// Socket name that opened.
        socket: String,
    },
    /// A channel with `peer` on `socket` closed.
    ChanClosed {
        /// Remote peer's `PeerId`.
        peer: PeerId,
        /// Socket name that closed.
        socket: String,
        /// Why the channel closed.
        reason: CloseReason,
    },
    /// A peer's presence (rich presence) changed; read it with `Lan::presence`.
    PresenceChanged(PeerId),
    /// A peer asked us to join it.
    Invite {
        /// Peer that sent the invite.
        from: PeerId,
        /// Optional SDK connect string.
        connect: String,
        /// Optional lobby snapshot attached to the invite.
        lobby: Option<Lobby>,
    },
}

/// Errors returned by lobby management calls on [`Lan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LobbyError {
    /// The named lobby does not exist locally.
    NotFound,
    /// This copy is already in or joining the lobby.
    AlreadyIn,
    /// The lobby's owner isn't a peer we're connected to.
    OwnerUnknown,
    /// The operation requires being the lobby owner.
    NotOwner,
    /// The specified peer is not a member of the lobby.
    NotMember,
}

/// A received channel packet delivered to the game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    /// Sender's `PeerId`.
    pub peer: PeerId,
    /// Channel socket name.
    pub socket: Arc<str>,
    /// Logical sub-channel number.
    pub channel: u8,
    /// Raw payload bytes.
    pub data: Vec<u8>,
    /// Arrived over the connection's ordered, reliable stream (TCP), rather than as a
    /// datagram that may be lost or reordered.
    pub ordered: bool,
}

/// Outcome of calling [`Lan::send`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendResult {
    /// Queued for transmission immediately.
    Sent,
    /// Held until the peer agrees (the caller allowed delayed delivery).
    Held,
    /// Dropped: the channel isn't open and the caller didn't allow holding it.
    Dropped,
    /// No channel, and the caller declined to open one.
    NoChannel,
}

/// Where a channel with a peer stands, for SDKs that report a session's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChanInfo {
    /// Current channel lifecycle state.
    pub state: ChanState,
    /// Packets held until the channel opens.
    pub held_packets: usize,
    /// Total bytes held until the channel opens.
    pub held_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PeerPhase {
    /// Normal live connection.
    Live,
    /// The connection dropped and the peer may come back until `until` (LINK_GRACE).
    Grace { until: Instant },
    /// A new connection arrived during grace (or replaced a stale one) and waits for
    /// the peer's `Msg::Session` before `until`.
    Resuming { until: Instant },
}

impl PeerPhase {
    pub(super) fn is_live(self) -> bool {
        matches!(self, PeerPhase::Live)
    }

    pub(super) fn is_grace(self) -> bool {
        matches!(self, PeerPhase::Grace { .. })
    }

    pub(super) fn is_resuming(self) -> bool {
        matches!(self, PeerPhase::Resuming { .. })
    }

    pub(super) fn grace_until(self) -> Option<Instant> {
        match self {
            PeerPhase::Live => None,
            PeerPhase::Grace { until } | PeerPhase::Resuming { until } => Some(until),
        }
    }
}

pub(super) struct Peer {
    pub(super) conn: Arc<Conn>,
    pub(super) name: String,
    /// The address games are told (`Lan::peer_ip`), fixed when the peer joins so it
    /// stays the same when the peer moves to a better path.
    pub(super) shown: IpAddr,
    /// Connections this one replaced (a better path came up) that may still carry the
    /// peer's last messages, oldest first. Each ends with the peer's `Msg::Moved`.
    pub(super) prior: VecDeque<Prior>,
    /// Ordered messages that came on `conn` while `prior` still drains: delivered once it
    /// has, so the move keeps their order.
    pub(super) held: Vec<Msg>,
    /// The peer sent `Msg::Moved` on this connection, which is still our live one: it
    /// moved to a new one we haven't seen yet.
    pub(super) moved_off: Option<Arc<Conn>>,
    /// When the peer joined (it keeps this through a move to a better path).
    pub(super) joined: Instant,
    /// The invites a public player may still send us (see PUBLIC_INVITE_BURST).
    pub(super) invites: Ration,
    /// The join requests a public player may still send us (see PUBLIC_JOIN_BURST).
    pub(super) joins: Ration,
    /// The presence changes a public player may still send us (PUBLIC_PRESENCE_BURST),
    /// and its newest one held back meanwhile (applied once the ration allows: the last
    /// word is never lost, only the ones in between).
    pub(super) presences: Ration,
    pub(super) presence_late: Option<Vec<(String, String)>>,
    /// A public player: connected to us only because public sessions are on (kept up
    /// to date as the peer moves between paths).
    pub(super) stranger: bool,
    /// When we last invited this peer ourselves.
    pub(super) invited: Option<Instant>,
    /// How it reaches us (kept here: a dropped connection's tunnel is gone), and whether
    /// through another player (`relay`).
    pub(super) trust: Trust,
    pub(super) relayed: bool,
    /// Its session: what we sent and received, for picking up after a dropped connection.
    pub(super) link: Link,
    /// Connection lifecycle phase (`Live`, `Grace`, or `Resuming`).
    pub(super) phase: PeerPhase,
    /// Where our side stood in our last `Msg::Session` to it.
    pub(super) said: Option<Standing>,
    /// What came from it before its `Msg::Session`, for after the decision (and the
    /// connection each came on).
    pub(super) early: VecDeque<(Arc<Conn>, Msg)>,
    /// `early` is being delivered (`Inner::deliver_early`): what comes meanwhile, on
    /// another connection, queues behind it rather than overtaking it.
    pub(super) draining: bool,
    /// How many times a drain was cut short by the connection dropping (`Inner::lost`):
    /// a message `deliver_early` took off the queue before that is dropped, not
    /// delivered after what it overtook was discarded (a resume sends it again; no
    /// resume and it belongs to a session that's over).
    pub(super) drain_cut: u64,
    /// What `held` and `prior` (`held_bytes`) and `early` (`early_bytes`) hold, about
    /// (`weight`), against MOVE_HOLD_BYTES.
    pub(super) held_bytes: usize,
    pub(super) early_bytes: usize,
    /// Numbered messages that came past a gap in the peer's numbers (see `link`), by
    /// number, with the connection each came on: delivered once the gap fills or is
    /// given up on (`Inner::release_gap`), so an older one still on another connection
    /// can't land after them (both sides dialing at once: for a moment both
    /// connections carry data). Kept through a lost connection (they're counted, so a
    /// resume won't send them again); dropped with the session when it starts over.
    pub(super) gap: std::collections::BTreeMap<u64, (Arc<Conn>, Msg)>,
    pub(super) gap_bytes: usize,
    /// It said goodbye, or we dropped it: no waiting for it to come back.
    pub(super) bye: bool,
}

pub(super) struct Prior {
    pub(super) conn: Arc<Conn>,
    /// Messages that came on it while an older one still drains.
    pub(super) held: Vec<Msg>,
    /// The peer sent its last message on it (or it closed).
    pub(super) done: bool,
    /// When it is retired if the peer never finishes it (MOVE_WAIT; `Lan::tick`).
    pub(super) retire_at: Instant,
}

impl Peer {
    pub(super) fn new(
        conn: Arc<Conn>,
        name: String,
        shown: IpAddr,
        trust: Trust,
        relayed: bool,
    ) -> Peer {
        let now = Instant::now();
        Peer {
            conn,
            name,
            shown,
            prior: VecDeque::new(),
            held: Vec::new(),
            moved_off: None,
            joined: now,
            invites: Ration::new(PUBLIC_INVITE_BURST, now),
            joins: Ration::new(PUBLIC_JOIN_BURST, now),
            presences: Ration::new(PUBLIC_PRESENCE_BURST, now),
            presence_late: None,
            stranger: trust == Trust::Public,
            invited: None,
            trust,
            relayed,
            link: Link::new(0),
            phase: PeerPhase::Live,
            said: None,
            early: VecDeque::new(),
            draining: false,
            drain_cut: 0,
            held_bytes: 0,
            early_bytes: 0,
            gap: std::collections::BTreeMap::new(),
            gap_bytes: 0,
            bye: false,
        }
    }

    /// Sends a message in the peer's session: numbered and kept until the peer has it
    /// (see `link`), and only kept while the connection is down or a new one waits for
    /// the peer's `Msg::Session`.
    pub(super) fn post(&mut self, msg: &Msg) {
        if !msg.is_counted() {
            if self.phase.is_live() {
                self.conn.send(msg);
            }
            return;
        }
        if !self.phase.is_live() {
            self.link.sent(msg, true);
            return;
        }
        let n = self.link.next();
        if self.conn.send_numbered(n, msg) {
            self.link.sent(msg, false);
        }
    }

    /// Sends a pre-encoded reliable `Msg::ChanData` frame: stamps its session sequence
    /// number, shares one `Arc<Vec<u8>>` between the connection writer queue and the
    /// replay buffer, and preserves strict sequence order under `State`'s lock.
    pub(super) fn post_chan_data(&mut self, mut frame: Vec<u8>) {
        let n = self.link.next();
        crate::wire::stamp_numbered_frame(&mut frame, n);
        let frame = Arc::new(frame);
        if !self.phase.is_live() {
            self.link.sent_frame(frame, true);
            return;
        }
        if self.conn.send_raw(Arc::clone(&frame)) {
            self.link.sent_frame(frame, false);
        }
    }

    /// Sends a pre-encoded numbered `Msg::Relay` frame: encodes once without cloning
    /// `data` or allocating a `Box<Msg>`, stamps its session sequence number, and shares
    /// one `Arc<Vec<u8>>` between the connection writer queue and the replay buffer.
    pub(super) fn post_relay(&mut self, stream: u64, from: PeerId, to: PeerId, data: &[u8]) {
        let frame = crate::wire::encode_numbered_relay_unnumbered(stream, &from, &to, data);
        self.post_raw_numbered(frame);
    }

    /// Stamps a session sequence number onto a pre-encoded unnumbered frame and shares
    /// one `Arc<Vec<u8>>` between the connection writer queue and the replay buffer.
    pub(super) fn post_raw_numbered(&mut self, mut frame: Vec<u8>) {
        let n = self.link.next();
        crate::wire::stamp_numbered_frame(&mut frame, n);
        let frame = Arc::new(frame);
        if !self.phase.is_live() {
            self.link.sent_frame(frame, true);
            return;
        }
        if self.conn.send_raw(Arc::clone(&frame)) {
            self.link.sent_frame(frame, false);
        }
    }

    /// Sends a pre-encoded numbered `Msg::State` frame template: copies the flat bytes,
    /// stamps this peer's session sequence number, and shares one `Arc<Vec<u8>>` between
    /// the connection writer queue and the replay buffer.
    pub(super) fn post_state_frame(&mut self, template: &[u8]) {
        let mut frame = template.to_vec();
        let n = self.link.next();
        crate::wire::stamp_numbered_frame(&mut frame, n);
        let frame = Arc::new(frame);
        if !self.phase.is_live() {
            self.link.sent_frame(frame, true);
            return;
        }
        if self.conn.send_raw(Arc::clone(&frame)) {
            self.link.sent_frame(frame, false);
        }
    }

    /// Whether it has a live connection (a peer whose connection dropped has none, and
    /// the mesh may dial it again).
    pub(super) fn connected(&self) -> bool {
        !self.phase.is_grace()
    }

    pub(super) fn held_count(&self) -> usize {
        self.held.len() + self.prior.iter().map(|p| p.held.len()).sum::<usize>()
    }
}

#[derive(Default)]
pub(super) struct State {
    pub(super) peers: HashMap<PeerId, Peer>,
    pub(super) lobbies: HashMap<String, Held>,
    pub(super) searches: HashMap<u64, Search>,
    pub(super) joins: HashMap<String, Instant>,
    pub(super) next_search: u64,
    pub(super) chans: HashMap<(PeerId, String), Chan>,
    pub(super) chans_per_peer: HashMap<PeerId, usize>,
    pub(super) inbox: Inbox,
    /// Channels the peer closed with packets still unread, and when: what nobody has
    /// read after CLOSED_KEEP goes, unless the channel opened again.
    pub(super) closed_unread: Vec<((PeerId, String), Instant)>,
    pub(super) events: VecDeque<Event>,
    /// `(lobby, member)` pairs with an `Event::MemberUpdated` already queued in `events`.
    pub(super) queued_member_updates: HashSet<(String, PeerId)>,
    pub(super) my_presence: Vec<(String, String)>,
    pub(super) presence: HashMap<PeerId, Vec<(String, String)>>,
    /// Strangers' requests to join lobbies that aren't public, and when each is
    /// answered "not allowed" if nothing has vouched for them by then (see JOIN_WAIT).
    pub(super) waiting: Vec<(PeerId, String, Instant)>,
    /// Joins by id (no key in hand): who was asked and hasn't answered, and the signed
    /// answers so far (see `settle`).
    pub(super) by_id: HashMap<String, ById>,
    /// Lobbies we hosted and handed on as we left them, to whom, and until when a Join
    /// for one is pointed there (`Msg::JoinElsewhere`).
    pub(super) handed: HashMap<String, (PeerId, Instant)>,
    /// Lobbies we host whose snapshot a public player's attribute change last went out
    /// for, and when, and whether a later one waits (`STRANGER_CAST_EVERY`).
    pub(super) stranger_casts: HashMap<String, (Instant, bool)>,
    /// Front ends' checks of a join's secret, by lobby namespace (`Lan::set_join_check`).
    pub(super) join_checks: HashMap<String, JoinCheck>,
    /// Lobbies whose owner we lost while other members are still here: the owner, and
    /// until when the others may say it is still there (OWNER_CHECK_WAIT).
    pub(super) owner_checks: HashMap<String, (PeerId, Instant)>,
    /// Owner checks that ran out with the owner back in a new session, asked of the
    /// owner itself: one that restarted has no lobby and doesn't answer.
    pub(super) owners_asked: HashSet<String>,
    /// Owner checks we passed on to a lobby's owner for members that lost it: (lobby,
    /// asker, until when an answer is passed back).
    pub(super) relayed_checks: Vec<(String, PeerId, Instant)>,
    /// The secret each of our joins goes with, for asking again (another owner, a peer
    /// met meanwhile), by lobby id.
    pub(super) join_secrets: HashMap<String, String>,
    /// The secrets of strangers' joins waiting in `waiting`.
    pub(super) waiting_secrets: HashMap<(PeerId, String), String>,
    /// Connections through other players (`relay`).
    pub(super) relay: relay::Relays,
    /// When the last traffic report covered up to (`traffic_report`).
    pub(super) traffic_at: Option<Instant>,
    /// This engine's own peer id, when started via `Lan::start_with` (used to label
    /// local loopback channels in traffic reports).
    pub(super) me: Option<PeerId>,
}

impl State {
    pub(super) fn insert_chan(&mut self, key: (PeerId, String), chan: Chan) -> Option<Chan> {
        let peer = key.0;
        let prev = self.chans.insert(key, chan);
        if prev.is_none() {
            *self.chans_per_peer.entry(peer).or_insert(0) += 1;
        }
        prev
    }

    pub(super) fn remove_chan(&mut self, key: &(PeerId, String)) -> Option<Chan> {
        let removed = self.chans.remove(key)?;
        if let Some(count) = self.chans_per_peer.get_mut(&key.0) {
            if *count <= 1 {
                self.chans_per_peer.remove(&key.0);
            } else {
                *count -= 1;
            }
        }
        Some(removed)
    }

    #[cfg(test)]
    pub(super) fn retain_chans(&mut self, mut f: impl FnMut(&(PeerId, String), &mut Chan) -> bool) {
        let counts = &mut self.chans_per_peer;
        self.chans.retain(|k, v| {
            let keep = f(k, v);
            if !keep && let Some(count) = counts.get_mut(&k.0) {
                if *count <= 1 {
                    counts.remove(&k.0);
                } else {
                    *count -= 1;
                }
            }
            keep
        });
    }

    pub(super) fn peer_chan_count(&self, peer: PeerId) -> usize {
        self.chans_per_peer.get(&peer).copied().unwrap_or(0)
    }
}

/// PeerParty's proof at the end of a sign-in ticket (`Lan::auth_ticket`): magic, key,
/// nonce, signature.
pub const TICKET_MAGIC: &[u8; 4] = b"PPAT";
/// Total byte length of a PeerParty auth ticket proof suffix.
pub const TICKET_LEN: usize = 4 + 32 + 16 + 64;
const MAX_TICKET_SCAN: usize = 4096;
const MAX_TICKET_VERIFY_ATTEMPTS: usize = 8;

pub(crate) fn check_auth_ticket_bytes(ticket: &[u8], claimed: PeerId) -> Option<bool> {
    let end = ticket.len().checked_sub(TICKET_LEN)?;
    let suffix = ticket.get(end..)?;
    if suffix.get(..4) == Some(TICKET_MAGIC) {
        let key: [u8; 32] = suffix.get(4..36)?.try_into().ok()?;
        let nonce: [u8; 16] = suffix.get(36..52)?.try_into().ok()?;
        let sig: [u8; 64] = suffix.get(52..116)?.try_into().ok()?;
        return Some(
            PeerId::of_key(&key) == claimed && identity_key::ticket_proves(&key, &sig, "", &nonce),
        );
    }
    let start = end.saturating_sub(MAX_TICKET_SCAN);
    let mut attempts = 0usize;
    for i in (start..end).rev() {
        let Some(t) = ticket.get(i..i + TICKET_LEN) else {
            continue;
        };
        if t.get(..4) != Some(TICKET_MAGIC) {
            continue;
        }
        attempts += 1;
        let key: [u8; 32] = t.get(4..36)?.try_into().ok()?;
        let nonce: [u8; 16] = t.get(36..52)?.try_into().ok()?;
        let sig: [u8; 64] = t.get(52..116)?.try_into().ok()?;
        if identity_key::ticket_proves(&key, &sig, "", &nonce) {
            return Some(PeerId::of_key(&key) == claimed);
        }
        if attempts >= MAX_TICKET_VERIFY_ATTEMPTS {
            break;
        }
    }
    None
}

/// A copy on another version counts as here while it was heard this recently (beacons
/// and board dials come every second).
pub(super) const OTHER_VERSION_FOR: Duration = Duration::from_secs(15);

pub(super) struct TunnelEntry {
    pub(super) tunnel: inet::Tunnel,
    pub(super) down: Option<Instant>,
    /// When the bridge closed its end of the mesh connection (`Host::tunnel_closed`):
    /// one still open TUNNEL_END_WAIT later is cut (`Lan::tick`).
    pub(super) closed: Option<Instant>,
    /// A connection through another player (`relay`), and what it is trusted as.
    pub(super) relayed: Option<Trust>,
}
