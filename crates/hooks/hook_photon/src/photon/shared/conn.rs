use super::*;

// ------------------------------------------------------------------ connections

/// An exponential moving average with a deviation, like Fusion's Ema.
#[derive(Clone, Copy, Default)]
pub(in crate::photon) struct Ema {
    pub(super) val: f64,
    pub(super) dev: f64,
    pub(super) started: bool,
}

impl Ema {
    pub(super) fn add(&mut self, x: f64) {
        if !self.started {
            *self = Ema {
                val: x,
                dev: 0.0,
                started: true,
            };
            return;
        }
        const A: f64 = 0.1;
        self.dev += ((x - self.val).abs() - self.dev) * A;
        self.val += (x - self.val) * A;
    }
}

/// Clock parameters for computing incoming packet timing offsets.
pub(super) struct PacketClock {
    pub(super) started_ms: i64,
    pub(super) tick_ms: f64,
    pub(super) now: i64,
}

/// Updates input-offset and packet-interval EMAs from incoming client tick(s).
pub(super) fn record_packet_timing(
    input_tick: &mut i32,
    input_offset: &mut Ema,
    packet_interval: &mut Ema,
    last_packet_ms: &mut Option<i64>,
    ticks: impl IntoIterator<Item = i32>,
    clock: PacketClock,
) {
    let PacketClock {
        started_ms,
        tick_ms,
        now,
    } = clock;
    for t in ticks {
        if t > *input_tick || input_tick.saturating_sub(t) > 8 {
            *input_tick = t;
            let due = started_ms as f64 + f64::from(t - 1) * tick_ms;
            input_offset.add((due - now as f64) / 1000.0);
        }
    }
    if let Some(last) = *last_packet_ms {
        let dt = now - last;
        // Ignore long scene-load stalls so they don't inflate the client's buffer delay.
        if (10..=500).contains(&dt) {
            packet_interval.add(dt as f64 / 1000.0);
        }
    }
    if last_packet_ms.is_none_or(|l| now - l >= 10) {
        *last_packet_ms = Some(now);
    }
}

#[derive(Clone, Copy)]
pub(in crate::photon) struct Sent {
    pub(super) tick: i32,
    pub(super) create_unconfirmed: bool,
    pub(super) create_in_flight: bool,
}

/// What one sent packet carried, for when it's acknowledged or lost.
pub(in crate::photon) struct Envelope {
    pub(super) seq: u16,
    pub(super) objects: Vec<(u32, i32)>,
    pub(super) destroys: Vec<u32>,
    pub(super) messages: Vec<Message>,
    pub(super) globals: Option<[i32; 32]>,
    pub(super) reliable: Option<v2::ReliableSlice>,
}

pub(in crate::photon) struct Conn {
    pub(super) player: usize,
    pub(super) local_id: u64,
    pub(super) remote_id: u64,
    pub(super) counter: u32,
    pub(super) last_recv_ms: i64,
    // notify layer
    pub(super) send_seq: u16,
    pub(super) recv_seq: u16,
    pub(super) recv_mask: u64,
    pub(super) window: VecDeque<Envelope>,
    pub(super) fragments: Option<(u16, u8, Vec<u8>)>,
    // simulation
    pub(super) objects: HashMap<u32, Sent>,
    pub(super) object_cursor: u32,
    pub(super) destroys: Vec<u32>,
    pub(super) acked_globals: [i32; 32],
    pub(super) out: VecDeque<Message>,
    pub(super) out_seq: u64,
    pub(super) in_seq: u64,
    pub(super) in_waiting: BTreeMap<u64, Message>,
    pub(super) input_tick: i32,
    pub(super) input_offset: Ema,
    pub(super) packet_interval: Ema,
    pub(super) last_packet_ms: Option<i64>,
    /// Fusion 2: this player's PlayerData object (0 = none yet).
    pub(super) player_data: u32,
    /// Fusion 2: per-connection reliable data (NOTIFY_RELIABLE) reorder and send queues.
    pub(super) reliable_in_seq: u32,
    pub(super) reliable_in_waiting: BTreeMap<u32, v2::ReliableSlice>,
    pub(super) reliable_out_seq: u32,
    pub(super) reliable_out: VecDeque<v2::ReliableSlice>,
}

impl Conn {
    pub(super) fn raw_player(&self) -> i32 {
        self.player as i32 + 1
    }
    /// False when the message was dropped: the queue is full of reliable ones.
    pub(super) fn queue(&mut self, mut m: Message) -> bool {
        if self.out.len() >= OUT_MAX {
            self.out.retain(|q| q.flags & msg::UNRELIABLE == 0);
            if self.out.len() >= OUT_MAX {
                return false;
            }
        }
        if m.flags & msg::UNRELIABLE == 0 {
            self.out_seq += 1;
            m.seq = self.out_seq;
        }
        self.out.push_back(m);
        true
    }
}

/// Packets out: (actor, bytes), each to go as event 101 from actor 0.
pub type Out = Vec<(i32, Vec<u8>)>;

/// Shared session/actor/master-client bookkeeping embedded by both `shared::Server`
/// (Fusion 1 & 2) and `v21::Server` (Fusion 2.1).
pub(in crate::photon) struct RoomCore {
    pub(super) players: usize,
    pub(super) started_ms: Option<i64>,
    pub(super) tick: i32,
    pub(super) counter: u32,
    pub(super) generation: u32,
    /// The room's master client (actor), as the last relayed packet gave it.
    pub(super) master: i32,
    /// Player indices the plugin gave actors in their Join (clients take their PlayerRef
    /// from it, so their connection here must have the same one).
    pub(super) reserved: HashMap<i32, usize>,
    pub(super) unknown_packets: u32,
    pub(super) last_status_ms: i64,
}

impl RoomCore {
    pub(super) fn new(players: usize) -> RoomCore {
        RoomCore {
            players: players.clamp(1, 255),
            started_ms: None,
            tick: 0,
            counter: 0,
            generation: 0x2f3a,
            master: 0,
            reserved: HashMap::new(),
            unknown_packets: 0,
            last_status_ms: 0,
        }
    }

    pub(super) fn reserve(&mut self, actor: i32, player: usize) {
        self.reserved.insert(actor, player);
    }

    pub(super) fn next_tick(&self, now: i64, has_conns: bool, tick_step: i32, tick_ms: f64) -> i64 {
        match self.started_ms {
            Some(s) if has_conns => {
                let next_step = (self.tick - 1) / tick_step + 1;
                s + (f64::from(next_step) * tick_ms).ceil() as i64
            }
            _ => now + 250,
        }
    }

    pub(super) fn advance_tick(&mut self, now: i64, tick_ms: f64, tick_step: i32) -> bool {
        let Some(started) = self.started_ms else {
            return false;
        };
        let steps = ((now - started) as f64 / tick_ms).floor() as i32;
        let due = 1 + steps * tick_step;
        if due <= self.tick {
            return false;
        }
        self.tick = due;
        true
    }

    pub(super) fn status_due(&mut self, now: i64) -> bool {
        if now - self.last_status_ms >= 10_000 {
            self.last_status_ms = now;
            true
        } else {
            false
        }
    }

    pub(super) fn alloc_local_id(&mut self, player: usize) -> (u64, u32) {
        self.counter += 1;
        self.generation = self
            .generation
            .wrapping_mul(1_103_515_245)
            .wrapping_add(12345)
            | 1;
        let local_id = (player as u64) << 16 | u64::from(self.generation) << 32;
        (local_id, self.counter)
    }

    pub(super) fn log_unknown(
        &mut self,
        log: &mut Vec<String>,
        label: &str,
        actor: i32,
        why: &str,
        data: &[u8],
    ) {
        self.unknown_packets = self.unknown_packets.saturating_add(1);
        let n = self.unknown_packets;
        if n <= 8 || n.is_power_of_two() {
            use std::fmt::Write as _;
            let kind = data.first().copied().unwrap_or(0);
            let take = data.len().min(64);
            let hex_len = if take == 0 { 0 } else { take * 3 - 1 };
            let dots_len = if data.len() > 64 { 4 } else { 0 };
            let mut line = String::with_capacity(hex_len + dots_len + 128);
            let _ = write!(
                line,
                "gap: photon {label} packet from actor {actor} ({why}: type {kind:#04x}/{kind}, {} bytes; #{n}): ",
                data.len(),
            );
            crate::photon::fusion::push_hex_spaced(&mut line, data, 64);
            log.push(line);
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared throttle+format helper for Fusion 2 bit and 2.1 byte parse failures"
    )]
    pub(super) fn log_parse_failed(
        log: &mut Vec<String>,
        label: &str,
        parse_failures: &mut u32,
        actor: i32,
        part: &str,
        unit: &str,
        at: usize,
        total: usize,
        object: Option<u32>,
    ) {
        *parse_failures = parse_failures.saturating_add(1);
        let n = *parse_failures;
        // The first few, then every power of two: a client this server misreads sends
        // one every tick.
        if n <= 4 || n.is_power_of_two() {
            let obj = object.map(|o| format!(", object {o}")).unwrap_or_default();
            log.push(format!(
                "photon: {label} packet from actor {actor} didn't parse ({part}, at {unit} {at} of {total}{obj}; {n} so far)"
            ));
        }
    }

    /// Assigns a player slot for `actor`, preferring its Join-reserved slot.
    /// `one_based` is false for Fusion 1/2 (`0..players`) and true for Fusion 2.1 (`1..`).
    pub(super) fn assign_player(
        &self,
        actor: i32,
        used: &std::collections::HashSet<usize>,
        one_based: bool,
        label: &str,
        log: &mut Vec<String>,
    ) -> Option<usize> {
        if used.len() >= self.players {
            log.push(format!(
                "photon: {label} session is full ({}); refusing actor {actor}",
                self.players
            ));
            return None;
        }
        let asked = self.reserved.get(&actor).copied();
        let valid = asked.filter(|p| {
            !used.contains(p)
                && if one_based {
                    *p >= 1
                } else {
                    *p < self.players
                }
        });
        if let Some(p) = valid {
            return Some(p);
        }
        let player = if one_based {
            (1..).find(|p| {
                !used.contains(p) && !self.reserved.iter().any(|(a, r)| *a != actor && r == p)
            })?
        } else {
            (0..self.players)
                .find(|p| {
                    !used.contains(p) && !self.reserved.iter().any(|(a, r)| *a != actor && r == p)
                })
                .or_else(|| (0..self.players).find(|p| !used.contains(p)))?
        };
        if let Some(r) = asked {
            if one_based {
                log.push(format!("photon: {label}: actor {actor}'s player {r} (from its Join) is taken; it gets {player}"));
            } else {
                log.push(format!("photon: {label}: actor {actor}'s player {r} (from its Join) is taken or past the session's {}; it gets another", self.players));
            }
        }
        Some(player)
    }

    /// Resolves the master client's PlayerRef: the room's master if connected, else the
    /// currently named one if still connected, else the lowest connected PlayerRef.
    pub(super) fn resolve_master_raw(
        &self,
        named: i32,
        master_conn_raw: Option<i32>,
        all_raws: impl Iterator<Item = i32> + Clone,
    ) -> i32 {
        if let Some(raw) = master_conn_raw {
            return raw;
        }
        if named > 0 && all_raws.clone().any(|r| r == named) {
            return named;
        }
        all_raws.min().unwrap_or(0)
    }

    pub(super) fn master_who(&self, raw: i32, actor: Option<i32>) -> String {
        match actor {
            Some(a) if a == self.master => {
                format!("player {} (actor {a}, the room's master)", raw - 1)
            }
            Some(a) => format!(
                "player {} (actor {a}; the room's master, actor {}, isn't connected to Fusion)",
                raw - 1,
                self.master
            ),
            None => "nobody (no player is connected)".into(),
        }
    }
}

/// One Shared mode session's server.
pub struct Server {
    pub(super) tick_rate: u32,
    pub(super) core: RoomCore,
    pub(super) conns: HashMap<i32, Conn>,
    pub(super) objects: BTreeMap<u32, Object>,
    pub(super) globals: [i32; 32],
    /// Fusion 2's layout and the state that goes with it; None for Fusion 1.
    pub(super) v2: Option<v2::State>,
    pub log: Vec<String>,
}

impl Server {
    /// Fusion 1's server.
    pub fn new(tick_rate: u32, players: usize) -> Server {
        let core = RoomCore::new(players);
        let mut globals = [0i32; 32];
        globals[1] = 1; // ServerMode: Server
        globals[2] = core.players as i32;
        Server {
            tick_rate: tick_rate.clamp(1, 1000),
            core,
            conns: HashMap::new(),
            objects: BTreeMap::new(),
            globals,
            v2: None,
            log: Vec::new(),
        }
    }

    /// `actor`'s player index, as its Join was given it.
    pub fn reserve(&mut self, actor: i32, player: usize) {
        self.core.reserve(actor, player);
    }

    pub fn players(&self) -> usize {
        self.conns.len()
    }

    pub(super) fn tick_ms(&self) -> f64 {
        1000.0 / f64::from(self.tick_rate)
    }

    /// Client ticks per server tick (1 for Fusion 1 and symmetric Fusion 2 configs).
    pub(super) fn tick_step(&self) -> i32 {
        self.v2.as_ref().map_or(1, |v| v.tick_step())
    }

    /// When the next server tick is due.
    pub fn next_tick(&self, now: i64) -> i64 {
        self.core.next_tick(
            now,
            !self.conns.is_empty(),
            self.tick_step(),
            self.tick_ms(),
        )
    }

    /// A relayed packet from `actor`.
    pub fn packet(&mut self, actor: i32, data: &[u8], now: i64, master: i32) -> Out {
        let mut out = Out::new();
        self.core.master = master;
        let Some(&kind) = data.first() else {
            return out;
        };
        if kind == packet::COMMAND {
            self.command(actor, data, now, &mut out);
            return out;
        }
        let Some(c) = self.conns.get_mut(&actor) else {
            self.log_unknown(actor, "before Connect", data);
            return out;
        };
        c.last_recv_ms = now;
        match kind {
            packet::NOTIFY_DATA | packet::NOTIFY_RELIABLE => {
                self.notify(actor, data, now, master, &mut out);
            }
            packet::NOTIFY_ACKS => {
                if let Some(h) = Notify::read(data) {
                    self.acks(actor, h, now);
                }
            }
            _ => self.log_unknown(actor, "unknown packet type", data),
        }
        out
    }

    pub(super) fn log_unknown(&mut self, actor: i32, why: &str, data: &[u8]) {
        self.core
            .log_unknown(&mut self.log, "Fusion Shared", actor, why, data);
    }

    pub(super) fn command(&mut self, actor: i32, data: &[u8], now: i64, out: &mut Out) {
        match data.get(1).copied() {
            Some(packet::CONNECT) if data.len() >= 16 => {
                let Some(remote_bytes) = data.get(8..16).and_then(|b| b.try_into().ok()) else {
                    return;
                };
                let remote = u64::from_le_bytes(remote_bytes);
                if let Some(c) = self.conns.get(&actor) {
                    out.push((actor, accepted(c.local_id, c.remote_id, c.counter)));
                    return;
                }
                let used: std::collections::HashSet<usize> =
                    self.conns.values().map(|c| c.player).collect();
                let Some(player) =
                    self.core
                        .assign_player(actor, &used, false, "Fusion Shared", &mut self.log)
                else {
                    out.push((
                        actor,
                        vec![packet::COMMAND, packet::REFUSED, packet::SERVER_FULL],
                    ));
                    return;
                };
                let (local_id, counter) = self.core.alloc_local_id(player);
                let c = Conn {
                    player,
                    local_id,
                    remote_id: remote,
                    counter,
                    last_recv_ms: now,
                    send_seq: 0,
                    recv_seq: 0,
                    recv_mask: 0,
                    window: VecDeque::new(),
                    fragments: None,
                    objects: HashMap::new(),
                    object_cursor: 0,
                    destroys: Vec::new(),
                    acked_globals: [0; 32],
                    out: VecDeque::new(),
                    out_seq: 0,
                    in_seq: 0,
                    in_waiting: BTreeMap::new(),
                    input_tick: 0,
                    input_offset: Ema::default(),
                    packet_interval: Ema::default(),
                    last_packet_ms: None,
                    player_data: 0,
                    reliable_in_seq: 0,
                    reliable_in_waiting: BTreeMap::new(),
                    reliable_out_seq: 0,
                    reliable_out: VecDeque::new(),
                };
                out.push((actor, accepted(c.local_id, c.remote_id, c.counter)));
                self.conns.insert(actor, c);
                self.joined(actor, now);
            }
            Some(packet::DISCONNECT) => {
                // Fusion.Sockets' reasons: Unknown 1, Timeout 2, Requested 3,
                // SequenceOutOfBounds 4, SendWindowFull 5, ByRemote 6.
                let reason = data.get(2).copied().unwrap_or(0);
                self.log.push(format!(
                    "photon: Fusion Shared actor {actor} disconnects (Fusion reason {reason})"
                ));
                if self.conns.contains_key(&actor) {
                    self.left(actor);
                }
            }
            _ => self.log_unknown(actor, "unknown command", data),
        }
    }

    pub(super) fn joined(&mut self, actor: i32, now: i64) {
        if self.core.started_ms.is_none() {
            self.core.started_ms = Some(now);
            self.core.tick = 1;
            for o in self.objects.values_mut() {
                if o.authority_tick > 1 {
                    o.authority_tick = 1;
                }
                for t in &mut o.changed {
                    if *t > 1 {
                        *t = 1;
                    }
                }
            }
        }
        let Some(player) = self.conns.get(&actor).map(|c| c.player) else {
            return;
        };
        let raw = player as i32 + 1;
        self.log.push(format!(
            "photon: Fusion Shared player {player} is actor {actor}"
        ));
        if self.v2.is_some() {
            self.joined_v2(actor);
            return;
        }
        if let Some(g) = self.globals.get_mut(4 + player / 32) {
            *g |= 1 << (player % 32);
        }
        let words = word::HEADER + 2 * self.core.players;
        let players = self.core.players;
        let tick = self.core.tick + 1;
        let state = self.objects.entry(INTERNAL_STATE).or_insert_with(|| {
            let mut w = vec![0; words];
            if let Some(slot) = w.get_mut(word::ID) {
                *slot = INTERNAL_STATE as i32;
            }
            if let Some(slot) = w.get_mut(word::WORD_COUNT) {
                *slot = words as i32;
            }
            if let Some(slot) = w.get_mut(word::FLAGS) {
                *slot = flags::NO_PREFAB;
            }
            Object::new(w)
        });
        state.set(word::HEADER + players + player, actor + 1, tick);
        // The newcomer hears of everyone already here, then everyone of the newcomer.
        let others: Vec<i32> = self
            .conns
            .iter()
            .filter(|(a, _)| **a != actor)
            .map(|(_, c)| c.raw_player())
            .collect();
        let t = self.core.tick;
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        for o in others {
            c.queue(Message::internal(
                msg::PLAYER_JOINED_LEFT,
                &[o, 1],
                t,
                Some(raw),
            ));
        }
        for c in self.conns.values_mut() {
            c.queue(Message::internal(
                msg::PLAYER_JOINED_LEFT,
                &[raw, 1],
                t,
                None,
            ));
        }
    }

    /// `actor` left (its Disconnect, a timeout, or it left the room).
    pub fn left(&mut self, actor: i32) {
        self.core.reserved.remove(&actor);
        let Some(c) = self.conns.remove(&actor) else {
            return;
        };
        let raw = c.raw_player();
        self.log.push(format!(
            "photon: Fusion Shared player {} (actor {actor}) left",
            c.player
        ));
        let tick = self.core.tick + 1;
        // Both versions' DestroyWhenStateAuthorityLeaves flag is 2.
        let owned: Vec<u32> = self
            .objects
            .iter()
            .filter(|(_, o)| o.authority() == raw)
            .map(|(id, _)| *id)
            .collect();
        let (mut gone, mut kept) = (0, 0);
        for id in owned {
            if self
                .objects
                .get(&id)
                .is_some_and(|o| o.flags() & flags::DESTROY_WHEN_STATE_AUTHORITY_LEAVES != 0)
            {
                self.destroy(id, None);
                gone += 1;
            } else if let Some(o) = self.objects.get_mut(&id) {
                o.set_authority(0, tick);
                kept += 1;
            }
        }
        if gone + kept > 0 {
            self.log.push(format!(
                "photon: Fusion Shared player {}'s objects: {gone} destroyed with it, {kept} left without state authority",
                c.player
            ));
        }
        if self.v2.is_some() {
            self.left_v2(&c);
            if self.conns.is_empty() {
                self.core.started_ms = None;
            }
            return;
        }
        if let Some(g) = self.globals.get_mut(4 + c.player / 32) {
            *g &= !(1 << (c.player % 32));
        }
        let players = self.core.players;
        if let Some(s) = self.objects.get_mut(&INTERNAL_STATE) {
            s.set(word::HEADER + c.player, 0, tick);
            s.set(word::HEADER + players + c.player, 0, tick);
        }
        let t = self.core.tick;
        for c in self.conns.values_mut() {
            c.queue(Message::internal(
                msg::PLAYER_JOINED_LEFT,
                &[raw, 0],
                t,
                None,
            ));
        }
        if self.conns.is_empty() {
            self.core.started_ms = None;
        }
    }

    /// Whether a new object of `words` words may be kept.
    pub(super) fn room_for(&self, words: usize) -> bool {
        (word::HEADER..=OBJECT_WORDS).contains(&words)
            && self.objects.len() < ROOM_OBJECTS
            && self.objects.values().map(|o| o.words.len()).sum::<usize>() + words <= ROOM_WORDS
    }

    pub(super) fn destroy(&mut self, id: u32, by: Option<i32>) {
        if self.objects.remove(&id).is_none() {
            return;
        }
        for (a, c) in self.conns.iter_mut() {
            if c.objects.remove(&id).is_some() && Some(*a) != by {
                c.destroys.push(id);
            }
        }
    }

    // -------------------------------------------------------------- notify layer

    pub(super) fn notify(&mut self, actor: i32, data: &[u8], now: i64, master: i32, out: &mut Out) {
        let Some(h) = Notify::read(data) else { return };
        if data.len() <= packet::HEADER {
            return;
        }
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let d = distance(h.seq, c.recv_seq);
        if d == 0 || d > 1024 || d <= -64 {
            return;
        }
        if d < 0 && (c.recv_mask & (1u64 << (-d) as u32)) != 0 {
            return;
        }
        let whole = if h.fragment != 0 {
            let index = h.fragment & 0x7f;
            if index == 1 {
                c.fragments = Some((h.seq, 1, data.to_vec()));
            } else if let Some((seq, last, buf)) = c.fragments.as_mut() {
                if let Some(frag_body) = data.get(packet::HEADER..)
                    && *seq == h.seq
                    && *last + 1 == index
                    && buf.len() + frag_body.len() <= FRAGMENTS_MAX * packet::MTU
                {
                    *last = index;
                    buf.extend_from_slice(frag_body);
                } else {
                    c.fragments = None;
                }
            }
            if h.fragment & 0x80 == 0 {
                return;
            }
            match c.fragments.take() {
                Some((seq, _, buf)) if seq == h.seq => std::borrow::Cow::Owned(buf),
                _ => return,
            }
        } else {
            std::borrow::Cow::Borrowed(data)
        };
        if d > 0 {
            c.recv_seq = h.seq;
            c.recv_mask = if d >= 64 { 1 } else { (c.recv_mask << d) | 1 };
            self.acks(actor, h, now);
        } else {
            c.recv_mask |= 1u64 << (-d) as u32;
        }
        let Some(body) = whole.get(packet::HEADER..) else {
            return;
        };
        if h.kind == packet::NOTIFY_RELIABLE {
            if self.v2.is_some() {
                self.reliable_v2(actor, body);
            }
            return;
        }
        self.body(actor, body, now, master, out);
    }

    pub(super) fn acks(&mut self, actor: i32, h: Notify, _now: i64) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let mut lost = Vec::new();
        while let Some(e) = c.window.front() {
            let d = distance(e.seq, h.ack);
            if d > 0 {
                break;
            }
            let Some(e) = c.window.pop_front() else { break };
            if d <= -64 || h.mask >> (-d) & 1 == 0 {
                lost.push(e);
            } else {
                if let Some(g) = e.globals {
                    c.acked_globals = g;
                }
                for (id, _) in e.objects {
                    if let Some(s) = c.objects.get_mut(&id) {
                        s.create_unconfirmed = false;
                        s.create_in_flight = false;
                    }
                }
            }
        }
        if !lost.is_empty() {
            self.requeue_lost(actor, lost);
        }
    }

    pub(super) fn requeue_lost(&mut self, actor: i32, lost: Vec<Envelope>) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let mut lost_messages = Vec::new();
        let mut lost_reliable = Vec::new();
        for e in lost {
            for (id, reset) in e.objects {
                if let Some(s) = c.objects.get_mut(&id) {
                    s.tick = s.tick.min(reset);
                    if reset == 0 {
                        s.create_in_flight = false;
                    }
                }
            }
            for id in e.destroys {
                if !self.objects.contains_key(&id) {
                    c.destroys.push(id);
                }
            }
            lost_messages.extend(e.messages);
            if let Some(s) = e.reliable {
                lost_reliable.push(s);
            }
        }
        for m in lost_messages.into_iter().rev() {
            if c.out.len() >= OUT_MAX {
                c.out.retain(|q| q.flags & msg::UNRELIABLE == 0);
            }
            if c.out.len() < OUT_MAX {
                c.out.push_front(m);
            }
        }
        for s in lost_reliable.into_iter().rev() {
            if c.reliable_out.len() < OUT_MAX {
                c.reliable_out.push_front(s);
            }
        }
    }
}
