//! Fusion 2.1's Shared mode server: Fusion.Sockets 2.1's V2 transport and Fusion.Runtime
//! 2.1's simulation layer, as their client half reads and writes them. Fusion 2.1 keeps
//! Fusion 2.0's Connect / Accepted / Disconnect commands, its object header and its
//! struct objects, and replaces the rest.
//!
//! The transport (Fusion.Sockets.V2): every packet after Accepted starts with a 32-byte
//! little-endian header: packet type 250, kind (NotifyData 2 or NotifyAcks 4, LastFrag
//! 0x80, Progress 0x20), channel, a reserved byte, sequence (u16), ack sequence (u16),
//! ack mask (u64), fragment group (u32), fragment index (u32), fragment count (u32, only
//! on a Progress group's first fragment) and 4 reserved bytes. All channels share one
//! sequence; each numbers its own groups from 1, and a group's fragments carry up to
//! 1104 bytes each. Channels: Game 1 (unreliable: a group with a lost fragment is lost),
//! Streaming 2 (reliable and in order: large RPCs and reliable data, each a raw 32-byte
//! SimulationMessageHeader and its payload) and GameReliable 3 (reliable and in order:
//! a client's simulation packets after repeated losses). A 32-byte packet carries only
//! acks, and takes a sequence like any other.
//!
//! A simulation packet (Game / GameReliable): the sender's tick (i32), the message bytes
//! (i32), the messages and a 0 byte; server to client then the time feedback (four values
//! in 1/256 s: how early the client's ticks arrive, average and deviation, and its packet
//! interval, average and deviation); then destroyed object ids ending with 0, and object
//! updates ending with id 0. Numbers are LEB128, signed ones zigzagged.
//!
//! A message: flags (Internal 1, Rpc 2, ReliableData 4, AllowRoundtrip 8, Reliable 0x10,
//! TickAligned 0x20, HasTargetObject 0x40, HasTargetPlayer 0x80), payload length, source
//! PlayerRef, target PlayerRef (with the flag), the message type (u32; a 16-byte reliable
//! key for reliable data), target object and behaviour (with the flag), the tick (when
//! tick aligned), the sequence (when reliable: each connection numbers its own from 1),
//! then the payload. PlayerRefs go as raw + 2 (0 = invalid, 1 = master client, 2 = none).
//!
//! An object update: its id, (client to server only) its plugin version, then (word step,
//! value) pairs ending with a 0 step. A step landing on word 22 carries three positions
//! (compressed floats), one landing on 25 a 32-bit compressed rotation (NetworkTRSP's
//! words 22-28); from word 34 on every value is plain; word 10 (plugin version) isn't
//! sent. This server keeps those values as they travel and sends them on unchanged.
//! Struct objects keep their data from word 34: RuntimeConfig 1 (tick rates, server mode,
//! players, master client, host, topology), SceneInfo 3 and PhysicsInfo 4 (written by the
//! master client) and a PlayerData per player (PlayerRef, player object, actor).
//!
//! Internal messages: RequestStateAuthority 4 (object, acquire) and SetPlayerObject 6
//! (object); the interest ones (3, 7, 8) are taken without effect: interest management
//! isn't done, everyone gets every object.
//!
//! An object's updates go to everyone but its state authority (Fusion copies what it gets
//! for an object it holds over its own state): that one gets only the state authority
//! word, and when it takes the object over, what the one before it wrote.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{Out, RoomCore, accepted, distance};

mod codec;
mod state;
#[cfg(test)]
mod tests;

use codec::*;
use state::*;

// ------------------------------------------------------------------ the server

/// One Fusion 2.1 Shared mode session's server.
pub struct Server {
    /// Resolved tick rates: client, client send, server, server send.
    rates: [u32; 4],
    core: RoomCore,
    conns: HashMap<i32, Conn>,
    objects: BTreeMap<u32, Obj>,
    next_id: u32,
    parse_failures: u32,
    /// The scene info as last logged.
    scene: Vec<i32>,
    /// (player, object) pairs whose refused writes were logged, once each.
    refused: HashSet<(i32, u32)>,
    pub log: Vec<String>,
}

impl Server {
    pub fn new(rates: [u32; 4], players: usize) -> Server {
        Server {
            rates: rates.map(|r| r.clamp(1, 1000)),
            core: RoomCore::new(players),
            conns: HashMap::new(),
            objects: BTreeMap::new(),
            next_id: MAX_RESERVED_ID + 1,
            parse_failures: 0,
            scene: Vec::new(),
            refused: HashSet::new(),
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

    fn tick_ms(&self) -> f64 {
        1000.0 / f64::from(self.rates[2])
    }

    /// Client ticks per server tick (`rates[0] / rates[2]`).
    fn tick_step(&self) -> i32 {
        (self.rates[0] / self.rates[2]).max(1) as i32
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
        match data.first().copied() {
            Some(wire::COMMAND) => self.command(actor, data, now, &mut out),
            Some(wire::V2) if self.conns.contains_key(&actor) => {
                if let Some(c) = self.conns.get_mut(&actor) {
                    c.last_recv_ms = now;
                }
                self.transport(actor, data, now, &mut out);
            }
            Some(_) if !self.conns.contains_key(&actor) => {
                self.log_unknown(actor, "before Connect", data)
            }
            Some(_) => self.log_unknown(actor, "unknown packet type", data),
            None => {}
        }
        out
    }

    /// An actor left the room.
    pub fn left(&mut self, actor: i32) {
        self.core.reserved.remove(&actor);
        self.drop_conn(actor);
    }

    fn log_unknown(&mut self, actor: i32, why: &str, data: &[u8]) {
        self.core
            .log_unknown(&mut self.log, "Fusion 2.1 Shared", actor, why, data);
    }

    fn parse_failed(&mut self, actor: i32, part: &str, at: usize, len: usize, object: Option<u32>) {
        self.parse_failures += 1;
        let n = self.parse_failures;
        // The first few, then every power of two: a client this server misreads sends one
        // every tick.
        if n <= 4 || n.is_power_of_two() {
            let obj = object.map(|o| format!(", object {o}")).unwrap_or_default();
            self.log.push(format!("photon: Fusion 2.1 Shared packet from actor {actor} didn't parse ({part}, at byte {at} of {len}{obj}; {n} so far)"));
        }
    }

    // -------------------------------------------------------------- connections

    fn command(&mut self, actor: i32, data: &[u8], now: i64, out: &mut Out) {
        match data.get(1).copied() {
            Some(wire::CONNECT) if data.len() >= 16 => {
                if let Some(c) = self.conns.get(&actor) {
                    out.push((actor, accepted(c.local_id, c.remote_id, c.counter)));
                    return;
                }
                let Some(remote_bytes) = data.get(8..16).and_then(|b| b.try_into().ok()) else {
                    return;
                };
                let remote = u64::from_le_bytes(remote_bytes);
                let used: HashSet<usize> = self.conns.values().map(|c| c.player).collect();
                // Fusion 2.1's players start at 1 (its plugin never gives 0).
                let Some(player) =
                    self.core
                        .assign_player(actor, &used, true, "Fusion 2.1 Shared", &mut self.log)
                else {
                    out.push((actor, vec![wire::COMMAND, wire::REFUSED, wire::SERVER_FULL]));
                    return;
                };
                let (local_id, counter) = self.core.alloc_local_id(player);
                out.push((actor, accepted(local_id, remote, counter)));
                self.conns
                    .insert(actor, Conn::new(player, local_id, remote, counter, now));
                self.joined(actor, now);
            }
            Some(wire::DISCONNECT) => {
                let reason = data.get(2).copied().unwrap_or(0);
                self.log.push(format!(
                    "photon: Fusion 2.1 Shared actor {actor} disconnects (Fusion reason {reason})"
                ));
                self.drop_conn(actor);
            }
            _ => self.log_unknown(actor, "unknown command", data),
        }
    }

    fn joined(&mut self, actor: i32, now: i64) {
        if self.core.started_ms.is_none() {
            self.core.started_ms = Some(now);
            self.core.tick = 1;
            for o in self.objects.values_mut() {
                for t in &mut o.changed {
                    if *t > 1 {
                        *t = 1;
                    }
                }
                if o.authority_tick > 1 {
                    o.authority_tick = 1;
                }
            }
        }
        let tick = self.core.tick + 1;
        if !self.objects.contains_key(&RUNTIME_CONFIG) {
            let mut c = Obj::structure(RUNTIME_CONFIG, rc::WORDS, (0, 0), NONE, tick);
            for (i, r) in self.rates.iter().enumerate() {
                c.set(rc::TICK_RATES + i, *r as i32, tick);
            }
            c.set(rc::SERVER_MODE, SERVER_MODE_SERVER, tick);
            c.set(rc::PLAYER_MAX, self.core.players as i32, tick);
            c.set(rc::TOPOLOGY, TOPOLOGY_SHARED, tick);
            self.objects.insert(RUNTIME_CONFIG, c);
            // Their state authority is the master client, whoever that is at the time.
            self.objects.insert(
                SCENE_INFO,
                Obj::structure(SCENE_INFO, SCENE_INFO_WORDS, (0, 0), MASTER_CLIENT, tick),
            );
            self.objects.insert(
                PHYSICS_INFO,
                Obj::structure(
                    PHYSICS_INFO,
                    PHYSICS_INFO_WORDS,
                    (0, 0),
                    MASTER_CLIENT,
                    tick,
                ),
            );
            let r = self.rates;
            self.log.push(format!(
                "photon: Fusion 2.1 Shared: runtime config (tick rates client {} / send {}, server {} / send {}; {} players), scene info and physics info objects up",
                r[0], r[1], r[2], r[3], self.core.players
            ));
        }
        let mut id = self.next_id;
        while id <= MAX_RESERVED_ID || self.objects.contains_key(&id) {
            id = id.wrapping_add(1);
        }
        self.next_id = id.wrapping_add(1);
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        c.player_data = id;
        let raw = c.raw();
        let mut o = Obj::structure(id, PLAYER_DATA_WORDS, PLAYER_DATA_TYPE, NONE, tick);
        o.set(w::STRUCT_DATA, raw, tick);
        o.set(w::STRUCT_DATA + 2, actor, tick);
        self.objects.insert(id, o);
        self.log.push(format!(
            "photon: Fusion 2.1 Shared player {} is actor {actor} (player data object {id})",
            raw - 1
        ));
        self.sync_master();
    }

    /// `actor`'s connection is gone (its Disconnect, a timeout, or it left the room).
    fn drop_conn(&mut self, actor: i32) {
        let Some(c) = self.conns.remove(&actor) else {
            return;
        };
        let raw = c.raw();
        self.log.push(format!(
            "photon: Fusion 2.1 Shared player {} (actor {actor}) left",
            c.player
        ));
        let tick = self.core.tick + 1;
        let owned: Vec<u32> = self
            .objects
            .iter()
            .filter(|(_, o)| o.authority() == raw)
            .map(|(id, _)| *id)
            .collect();
        let (mut gone, mut kept) = (0, 0);
        for id in owned {
            if self.objects[&id].flags() & f::DESTROY_WHEN_STATE_AUTHORITY_LEAVES != 0 {
                self.destroy(id, None);
                gone += 1;
            } else if let Some(o) = self.objects.get_mut(&id) {
                o.set_authority(NONE, tick);
                kept += 1;
            }
        }
        if gone + kept > 0 {
            self.log.push(format!(
                "photon: Fusion 2.1 Shared player {}'s objects: {gone} destroyed with it, {kept} left without state authority",
                c.player
            ));
        }
        if c.player_data != 0 {
            self.destroy(c.player_data, None);
        }
        self.sync_master();
        if self.conns.is_empty() {
            self.core.started_ms = None;
        }
    }

    /// The master client's PlayerRef: the room's master; while that one isn't connected to
    /// Fusion, the one RuntimeConfig names if it still is, else the first player.
    fn master_raw(&self) -> i32 {
        let named = self
            .objects
            .get(&RUNTIME_CONFIG)
            .map_or(NONE, |o| o.words[rc::MASTER]);
        self.core.resolve_master_raw(
            named,
            self.conns.get(&self.core.master).map(Conn::raw),
            self.conns.values().map(Conn::raw),
        )
    }

    /// RuntimeConfig's master client follows the room's; the new one takes over the master
    /// client's objects as they are.
    fn sync_master(&mut self) {
        let raw = self.master_raw();
        let tick = self.core.tick + 1;
        let Some(o) = self.objects.get_mut(&RUNTIME_CONFIG) else {
            return;
        };
        if o.words[rc::MASTER] == raw {
            return;
        }
        o.set(rc::MASTER, raw, tick);
        for o in self
            .objects
            .values_mut()
            .filter(|o| o.authority() == MASTER_CLIENT)
        {
            o.authority_tick = tick;
        }
        let actor = self
            .conns
            .iter()
            .find(|(_, c)| c.raw() == raw)
            .map(|(a, _)| *a);
        let who = self.core.master_who(raw, actor);
        self.log
            .push(format!("photon: Fusion 2.1 Shared: master client is {who}"));
    }

    fn room_for(&self, words: usize) -> bool {
        (w::HEADER..OBJECT_WORDS).contains(&words)
            && self.objects.len() < ROOM_OBJECTS
            && self.objects.values().map(|o| o.words.len()).sum::<usize>() + words <= ROOM_WORDS
    }

    fn destroy(&mut self, id: u32, by: Option<i32>) {
        if self.objects.remove(&id).is_none() {
            return;
        }
        for (a, c) in self.conns.iter_mut() {
            if c.objects.remove(&id).is_some() && Some(*a) != by {
                c.destroys.push(id);
            }
        }
    }

    // -------------------------------------------------------------- transport

    fn transport(&mut self, actor: i32, data: &[u8], now: i64, out: &mut Out) {
        let Some(h) = Header::read(data) else { return };
        if h.kind & (wire::NOTIFY_DATA | wire::NOTIFY_ACKS) == 0 {
            self.log_unknown(actor, "unknown V2 packet kind", data);
            return;
        }
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let d = distance(h.seq, c.recv_seq);
        if d.abs() >= wire::SEQUENCE_SPAN || d == 0 || d <= -64 {
            return;
        }
        if d < 0 && (c.recv_mask & (1u64 << (-d) as u32)) != 0 {
            return;
        }
        if data.len() == wire::HEADER {
            if d > 0 {
                c.recv_mask = if d >= 64 { 1 } else { (c.recv_mask << d) | 1 };
                c.recv_seq = h.seq;
                self.acks(actor, h);
            } else {
                c.recv_mask |= 1u64 << (-d) as u32;
            }
            return;
        }
        if h.kind & wire::NOTIFY_DATA == 0 {
            return;
        }
        let ch = match h.channel {
            wire::GAME => 0,
            wire::STREAMING => 1,
            wire::GAME_RELIABLE => 2,
            _ => return,
        };
        let r = &mut c.recv[ch];
        let body = &data[wire::HEADER..];
        // Already delivered: still record the packet's sequence and process its acks so a
        // retransmitting client stops resending it.
        if h.group <= r.group {
            if d > 0 {
                c.recv_mask = if d >= 64 { 1 } else { (c.recv_mask << d) | 1 };
                c.recv_seq = h.seq;
                c.acks_dirty = true;
                self.acks(actor, h);
            } else {
                c.recv_mask |= 1u64 << (-d) as u32;
                c.acks_dirty = true;
            }
            return;
        }
        // More than this server holds for a client: not taken (and not acknowledged: a
        // reliable one comes again).
        if h.index >= GROUP_FRAGMENTS_MAX || r.bytes + body.len() > RECV_BYTES_MAX {
            return;
        }
        if d > 0 {
            c.recv_mask = if d >= 64 { 1 } else { (c.recv_mask << d) | 1 };
            c.recv_seq = h.seq;
        } else {
            c.recv_mask |= 1u64 << (-d) as u32;
        }
        c.acks_dirty = true;
        if let std::collections::btree_map::Entry::Vacant(e) = r.queue.entry((h.group, h.index)) {
            r.bytes += body.len();
            e.insert((h.last(), body.to_vec()));
        }
        if d > 0 {
            self.acks(actor, h);
        }
        self.deliver(actor, ch, now, out);
    }

    /// Delivers what's complete on a channel: in group order on the reliable ones; the
    /// first complete group on Game, where an incomplete one is dropped once anything
    /// follows it.
    fn deliver(&mut self, actor: i32, ch: usize, now: i64, out: &mut Out) {
        loop {
            let Some(c) = self.conns.get_mut(&actor) else {
                return;
            };
            let r = &mut c.recv[ch];
            let Some(&(head, _)) = r.queue.keys().next() else {
                return;
            };
            let target = if ch == 0 { head } else { r.group + 1 };
            let mut n = 0u32;
            let mut complete = false;
            for (&(g, i), (last, _)) in r.queue.range((target, 0)..) {
                if g != target || i != n {
                    break;
                }
                n += 1;
                if *last {
                    complete = true;
                    break;
                }
            }
            if complete {
                let mut body = Vec::new();
                for i in 0..n {
                    if let Some((_, d)) = r.queue.remove(&(target, i)) {
                        r.bytes = r.bytes.saturating_sub(d.len());
                        body.extend_from_slice(&d);
                    }
                }
                r.group = target;
                if ch == 1 {
                    self.streaming(actor, &body);
                } else {
                    self.simulation(actor, &body, now, out);
                }
                continue;
            }
            if ch != 0 || r.queue.keys().next_back().is_none_or(|&(g, _)| g <= target) {
                return;
            }
            let dropped: Vec<(u32, u32)> = r
                .queue
                .range((target, 0)..(target + 1, 0))
                .map(|(k, _)| *k)
                .collect();
            for k in dropped {
                if let Some((_, d)) = r.queue.remove(&k) {
                    r.bytes -= d.len();
                }
            }
        }
    }

    /// What a client acknowledged of what this server sent.
    fn acks(&mut self, actor: i32, h: Header) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let mut delivered = Vec::new();
        let mut lost = Vec::new();
        while let Some(f) = c.window.front() {
            let d = distance(f.seq, h.ack);
            if d > 0 {
                break;
            }
            let Some(f) = c.window.pop_front() else {
                break;
            };
            let ok = -d < 64 && (h.mask >> -d) & 1 != 0;
            if f.channel == wire::STREAMING {
                if !ok {
                    c.stream_resend.push_back(f.packet);
                }
                continue;
            }
            let Some(g) = c.game_groups.get_mut(&f.group) else {
                continue;
            };
            if ok {
                g.left -= 1;
                if g.left == 0
                    && let Some(removed) = c.game_groups.remove(&f.group)
                {
                    delivered.push(removed.env);
                }
            } else if let Some(removed) = c.game_groups.remove(&f.group) {
                lost.push(removed.env);
            }
        }
        for e in delivered {
            for (id, _) in e.objects {
                if let Some(s) = c.objects.get_mut(&id) {
                    s.create = false;
                    s.create_in_flight = false;
                }
            }
        }
        let mut again = Vec::new();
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
            again.extend(e.messages);
        }
        // Lost reliable messages go first again, in their order.
        for m in again.into_iter().rev() {
            c.out.push_front(m);
        }
    }

    // -------------------------------------------------------------- what clients send

    fn simulation(&mut self, actor: i32, body: &[u8], now: i64, _out: &mut Out) {
        let mut r = Rd::new(body);
        let head = (|| {
            let tick = r.i32()?;
            r.i32()?;
            let mut messages = Vec::new();
            while r.peek()? != 0 {
                messages.push(Msg::read(&mut r)?);
            }
            r.u8()?;
            Some((tick, messages))
        })();
        let Some((tick, messages)) = head else {
            self.parse_failed(actor, "its tick or messages", r.at, body.len(), None);
            return;
        };
        self.timing(actor, tick, now);
        let mut last = None;
        if self.state(actor, &mut r, &mut last).is_none() {
            self.parse_failed(actor, "its objects", r.at, body.len(), last);
        }
        for m in messages {
            self.incoming(actor, m);
        }
    }

    /// The client's tick against the session clock, for the time feedback.
    /// Fusion 2.1 expects `due - now` (positive = client is early / slow down,
    /// negative = client is late / speed up).
    fn timing(&mut self, actor: i32, tick: i32, now: i64) {
        if tick <= 0 {
            return;
        }
        let started = self.core.started_ms.unwrap_or(now);
        let client_tick_ms = self.tick_ms() / f64::from(self.tick_step());
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        if tick > c.input_tick || c.input_tick.saturating_sub(tick) > 8 {
            c.input_tick = tick;
            let due = started as f64 + f64::from(tick - 1) * client_tick_ms;
            c.input_offset.add((due - now as f64) / 1000.0);
        }
        if let Some(last) = c.last_packet_ms {
            let dt = now - last;
            // Ignore long scene-load stalls so they don't inflate the client's buffer delay.
            if (10..=500).contains(&dt) {
                c.packet_interval.add(dt as f64 / 1000.0);
            }
        }
        if c.last_packet_ms.is_none_or(|l| now - l >= 10) {
            c.last_packet_ms = Some(now);
        }
    }

    fn state(&mut self, actor: i32, r: &mut Rd, last: &mut Option<u32>) -> Option<()> {
        let mut destroys = Vec::new();
        loop {
            let id = r.uvar()? as u32;
            if id == 0 {
                break;
            }
            destroys.push(id);
        }
        while let Some((id, words)) = read_object(r, true)? {
            *last = Some(id);
            self.take_object(actor, id, words);
        }
        let raw = self.conns[&actor].raw();
        let master_raw = self.master_raw();
        for id in destroys {
            // The server's own objects are its own: no player destroys them.
            let ours = id <= MAX_RESERVED_ID || self.conns.values().any(|c| c.player_data == id);
            let Some(authority) = self.objects.get(&id).map(|o| o.authority()) else {
                continue;
            };
            if !ours && (authority == NONE || may_write(authority, raw, master_raw)) {
                self.destroy(id, Some(actor));
            } else {
                self.log.push(format!(
                    "photon: Fusion 2.1 Shared: player {} destroyed object {id}, whose state authority is {authority}{}; not taken",
                    raw - 1,
                    if ours { " (the server's own)" } else { "" }
                ));
            }
        }
        Some(())
    }

    fn take_object(&mut self, actor: i32, id: u32, words: Words) {
        let raw = self.conns[&actor].raw();
        let master_raw = self.master_raw();
        let tick = self.core.tick + 1;
        if !self.objects.contains_key(&id) {
            // A new object: its header gives its size. One never heard of without it can't
            // be kept.
            let Some(count) = words
                .iter()
                .find(|(i, _)| *i == w::COUNTS)
                .map(|(_, v)| (*v & 0xffff) as usize)
            else {
                return;
            };
            if id <= MAX_RESERVED_ID
                || !self.room_for(count)
                || words.iter().any(|(i, _)| *i >= count)
            {
                if self.refused.len() < 512 && self.refused.insert((-raw, id)) {
                    self.log.push(format!("photon: Fusion 2.1 Shared: player {} created object {id} ({count} words), not kept (logged once per object)", raw - 1));
                }
                return;
            }
            let mut ws = vec![0; count];
            ws[w::ID] = id as i32;
            for (i, v) in &words {
                if *i != w::PLAYER_FLAGS && *i != w::PLUGIN_VERSION {
                    ws[*i] = *v;
                }
            }
            // The creator holds state authority (or the master client, for an object it gives
            // the master client), until it says otherwise.
            let a = ws[w::STATE_AUTHORITY];
            ws[w::STATE_AUTHORITY] = if a == MASTER_CLIENT && raw == master_raw {
                MASTER_CLIENT
            } else {
                raw
            };
            self.objects.insert(id, Obj::new(ws, tick));
            // Its creator has it.
            if let Some(c) = self.conns.get_mut(&actor) {
                c.objects.insert(
                    id,
                    SentObj {
                        tick,
                        create: false,
                        create_in_flight: false,
                    },
                );
            }
            return;
        }
        let Some(o) = self.objects.get_mut(&id) else {
            return;
        };
        if !may_write(o.authority(), raw, master_raw) {
            // The server's structs come back unchanged from clients now and then; only a
            // player writing another player's object is news.
            let authority = o.authority();
            if authority != NONE
                && !words.is_empty()
                && self.refused.len() < 512
                && self.refused.insert((raw, id))
            {
                self.log.push(format!(
                    "photon: Fusion 2.1 Shared: player {} wrote object {id}, whose state authority is {authority}; not taken (logged once per object)",
                    raw - 1
                ));
            }
            return;
        }
        for (i, v) in words {
            // The state authority only moves on requests; the interest word is the server's,
            // per receiver; the header's start is fixed at creation.
            if i >= w::READ_ONLY
                && i != w::STATE_AUTHORITY
                && i != w::PLAYER_FLAGS
                && i != w::PLUGIN_VERSION
            {
                o.set(i, v, tick);
            }
        }
        if id == SCENE_INFO {
            let now = o.words[w::STRUCT_DATA..].to_vec();
            if self.scene != now {
                self.scene = now.clone();
                self.log.push(format!(
                    "photon: Fusion 2.1 Shared: scene info from player {} is {now:?}",
                    raw - 1
                ));
            }
        }
    }

    fn incoming(&mut self, actor: i32, mut m: Msg) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        m.source = c.raw();
        if !m.reliable() {
            self.route(actor, m);
            return;
        }
        if m.seq <= c.in_seq || m.seq > c.in_seq + AHEAD_MAX {
            return;
        }
        c.in_waiting.insert(m.seq, m);
        let mut ready = Vec::new();
        while let Some(m) = c.in_waiting.remove(&(c.in_seq + 1)) {
            c.in_seq += 1;
            ready.push(m);
        }
        for m in ready {
            self.route(actor, m);
        }
    }

    /// The actors a message or reliable data from `actor` goes to: its target player
    /// (the master client standing in for "the server"), else everyone else (and the
    /// sender too when it asks for a roundtrip).
    fn targets(&self, actor: i32, flags: u8, target: i32) -> Vec<i32> {
        let roundtrip = flags & mflag::ALLOW_ROUNDTRIP != 0;
        let reliable_data = flags & mflag::RELIABLE_DATA != 0;
        let to = if flags & mflag::HAS_TARGET_PLAYER != 0 {
            match target {
                MASTER_CLIENT => Some(self.master_raw()),
                // Addressed to the server: reliable data goes to the master client in its
                // place; a message is the plugin's own (a client takes one addressed to
                // anyone else as an error).
                NONE if reliable_data => Some(self.master_raw()),
                t if t > NONE => Some(t),
                _ => return Vec::new(),
            }
        } else if reliable_data {
            Some(self.master_raw())
        } else {
            None
        };
        let mut v: Vec<i32> = self
            .conns
            .iter()
            .filter(|(a, c)| (**a != actor || roundtrip) && to.is_none_or(|t| c.raw() == t))
            .map(|(a, _)| *a)
            .collect();
        v.sort();
        v
    }

    fn route(&mut self, actor: i32, m: Msg) {
        if m.flags & mflag::INTERNAL != 0 {
            self.internal(actor, &m);
            return;
        }
        let mut full = Vec::new();
        for a in self.targets(actor, m.flags, m.target) {
            if self.conns.get_mut(&a).is_some_and(|c| !c.queue(m.clone())) {
                full.push(a);
            }
        }
        for a in full {
            self.log.push(format!("photon: Fusion 2.1 Shared: {OUT_MAX} messages wait for actor {a}; a message to it was dropped"));
        }
    }

    fn internal(&mut self, actor: i32, m: &Msg) {
        let raw = self.conns[&actor].raw();
        let master_raw = self.master_raw();
        let tick = self.core.tick + 1;
        match m.kind {
            internal::REQUEST_STATE_AUTHORITY => {
                let (Some(id), Some(acquire)) = (m.u32_at(0), m.u32_at(4)) else {
                    return;
                };
                let ours =
                    id <= MAX_RESERVED_ID || self.conns.values().any(|c| c.player_data == id);
                if ours {
                    return;
                }
                let Some(o) = self.objects.get_mut(&id) else {
                    return;
                };
                let now = o.authority();
                let mine = may_write(now, raw, master_raw);
                let next = if acquire != 0 {
                    if now == NONE || mine || o.flags() & f::ALLOW_STATE_AUTHORITY_OVERRIDE != 0 {
                        // A master client object stays the master client's.
                        if now == MASTER_CLIENT && mine {
                            now
                        } else {
                            raw
                        }
                    } else {
                        now
                    }
                } else if now == raw {
                    NONE
                } else {
                    now
                };
                if next != now {
                    o.set_authority(next, tick);
                    self.log.push(format!("photon: Fusion 2.1 Shared: object {id}'s state authority {now} -> {next} (asked by player {})", raw - 1));
                } else if acquire != 0 && !mine {
                    self.log.push(format!(
                        "photon: Fusion 2.1 Shared: player {} may not take object {id} from {now}",
                        raw - 1
                    ));
                }
            }
            internal::SET_PLAYER_OBJECT => {
                let Some(obj) = m.u32_at(0) else { return };
                let pd = self.conns[&actor].player_data;
                if let Some(o) = self.objects.get_mut(&pd) {
                    o.set(w::STRUCT_DATA + 1, obj as i32, tick);
                    self.log.push(format!(
                        "photon: Fusion 2.1 Shared: player {}'s player object is {obj}",
                        raw - 1
                    ));
                }
            }
            // Interest management isn't done: everyone gets every object.
            internal::SET_ALWAYS_INTERESTED
            | internal::SET_AREA_OF_INTEREST
            | internal::SET_PRIORITY
            | internal::TEST => {}
            other => self.log.push(format!(
                "photon: Fusion 2.1 Shared: internal message {other} from player {} not served",
                raw - 1
            )),
        }
    }

    /// A whole group on the Streaming channel: a raw SimulationMessageHeader (flags at 0,
    /// payload length at 4, source at 8, target at 12, type or key at 16) and its payload.
    fn streaming(&mut self, actor: i32, body: &[u8]) {
        if body.len() < 32 {
            self.parse_failed(actor, "reliable data header", 0, body.len(), None);
            return;
        }
        let Some(raw) = self.conns.get(&actor).map(|c| c.raw()) else {
            return;
        };
        let flags = body[0];
        if flags & mflag::INTERNAL != 0 {
            return;
        }
        let Some(len_bytes) = body.get(4..8).and_then(|b| b.try_into().ok()) else {
            self.parse_failed(actor, "reliable data header", 0, body.len(), None);
            return;
        };
        let Ok(payload_len) = usize::try_from(i32::from_le_bytes(len_bytes)) else {
            self.parse_failed(actor, "reliable data payload length", 4, body.len(), None);
            return;
        };
        if 32usize.checked_add(payload_len) != Some(body.len()) {
            self.parse_failed(actor, "reliable data payload length", 4, body.len(), None);
            return;
        }
        let Some(target_bytes) = body.get(12..16).and_then(|b| b.try_into().ok()) else {
            self.parse_failed(actor, "reliable data header", 0, body.len(), None);
            return;
        };
        let target = i32::from_le_bytes(target_bytes);
        let mut data = body.to_vec();
        data[8..12].copy_from_slice(&raw.to_le_bytes());
        let targets = self.targets(actor, flags, target);
        let reliable_data = flags & mflag::RELIABLE_DATA != 0;
        if targets.is_empty() && reliable_data {
            self.log.push(format!("photon: Fusion 2.1 Shared: reliable data from player {} to {target} dropped ({} bytes): nobody to take it", raw - 1, body.len() - 32));
        }
        for a in targets {
            let Some(c) = self.conns.get_mut(&a) else {
                continue;
            };
            if c.stream_bytes() + data.len() > STREAM_BYTES_MAX {
                self.log.push(format!("photon: Fusion 2.1 Shared: reliable data from player {} to actor {a} dropped (queue full)", raw - 1));
                continue;
            }
            let (_, packets) = c.group(wire::STREAMING, &data);
            c.stream_out.extend(packets);
            if reliable_data {
                self.log.push(format!("photon: Fusion 2.1 Shared: reliable data from player {} to actor {a}: {} bytes", raw - 1, body.len() - 32));
            }
        }
    }

    // -------------------------------------------------------------- what the server sends

    /// Timers: the server tick (state to everyone) and timeouts.
    pub fn tick(&mut self, now: i64) -> Out {
        let mut out = Out::new();
        let dead: Vec<i32> = self
            .conns
            .iter()
            .filter(|(_, c)| now - c.last_recv_ms > TIMEOUT_MS)
            .map(|(a, _)| *a)
            .collect();
        for a in dead {
            self.log
                .push(format!("photon: Fusion 2.1 Shared actor {a} timed out"));
            out.push((a, disconnect(wire::DISCONNECT_REQUESTED)));
            self.drop_conn(a);
        }
        let (tick_ms, tick_step) = (self.tick_ms(), self.tick_step());
        if !self.core.advance_tick(now, tick_ms, tick_step) {
            return out;
        }
        self.sync_master();
        if self.core.status_due(now) {
            let mut who: Vec<String> = self
                .conns
                .iter()
                .map(|(a, c)| format!("{} (actor {a})", c.player))
                .collect();
            who.sort();
            let scene = self
                .objects
                .get(&SCENE_INFO)
                .map_or("-".into(), |o| format!("{:?}", &o.words[w::STRUCT_DATA..]));
            self.log.push(format!(
                "photon: Fusion 2.1 Shared tick {}: players {}, {} objects, scene {scene}",
                self.core.tick,
                who.join(", "),
                self.objects.len()
            ));
        }
        let mut actors: Vec<i32> = self.conns.keys().copied().collect();
        actors.sort();
        for a in actors {
            self.send_state(a, &mut out);
            self.flush_stream(a, &mut out);
        }
        out
    }

    fn send_state(&mut self, actor: i32, out: &mut Out) {
        let tick = self.core.tick;
        let master_raw = self.master_raw();
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        if c.window.len() >= WINDOW_LIMIT {
            if c.acks_dirty
                && c.window.front().is_none_or(|f| {
                    distance(c.send_seq.wrapping_add(1), f.seq) < wire::SEQUENCE_SPAN - 1
                })
            {
                c.send_seq = c.send_seq.wrapping_add(1);
                let h = Header {
                    kind: wire::NOTIFY_ACKS,
                    channel: 0,
                    seq: c.send_seq,
                    ack: c.recv_seq,
                    mask: c.recv_mask,
                    group: 0,
                    index: 0,
                };
                c.acks_dirty = false;
                out.push((actor, h.bytes().to_vec()));
            }
            return;
        }
        let raw = c.raw();
        let mut b = Vec::with_capacity(512);
        b.extend_from_slice(&tick.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        let mut messages = Vec::new();
        let mut count = 0;
        while let Some(m) = c.out.front() {
            let mut one = Vec::new();
            m.write(&mut one);
            if count > 0 && b.len() - 8 + one.len() > MESSAGE_BYTES {
                break;
            }
            b.extend_from_slice(&one);
            count += 1;
            let Some(m) = c.out.pop_front() else {
                break;
            };
            if m.reliable() {
                messages.push(m);
            }
        }
        let message_bytes = (b.len() - 8) as i32;
        b[4..8].copy_from_slice(&message_bytes.to_le_bytes());
        b.push(0);
        for v in [
            c.input_offset.val,
            c.input_offset.dev,
            c.packet_interval.val,
            c.packet_interval.dev,
        ] {
            put_ivar(&mut b, compress(v));
        }
        let n = c.destroys.len().min(4096);
        let destroys: Vec<u32> = c.destroys.drain(..n).collect();
        for id in &destroys {
            put_uvar(&mut b, u64::from(*id));
        }
        put_uvar(&mut b, 0);
        // Objects: the server's structs (the lowest ids) first, then dynamic objects from a
        // rotating cursor so large spawns/late joins can't starve higher-id objects.
        let start = b.len();
        let mut sent = Vec::new();
        let cursor = c.object_cursor.max(MAX_RESERVED_ID);
        let reserved = self.objects.range(..=MAX_RESERVED_ID);
        let tail = self.objects.range((
            std::ops::Bound::Excluded(cursor),
            std::ops::Bound::Unbounded,
        ));
        let head = (cursor > MAX_RESERVED_ID).then(|| {
            self.objects.range((
                std::ops::Bound::Excluded(MAX_RESERVED_ID),
                std::ops::Bound::Included(cursor),
            ))
        });
        let mut hit_budget = false;
        let mut last_dynamic = c.object_cursor;
        for (id, o) in reserved.chain(tail).chain(head.into_iter().flatten()) {
            if b.len() - start >= OBJECT_BYTES {
                hit_budget = true;
                break;
            }
            let s = c.objects.entry(*id).or_insert(SentObj {
                tick: 0,
                create: true,
                create_in_flight: false,
            });
            if s.tick == tick || (s.create && s.create_in_flight) {
                if *id > MAX_RESERVED_ID {
                    last_dynamic = *id;
                }
                continue;
            }
            let since = if s.create { 0 } else { s.tick };
            let owner = may_write(o.authority(), raw, master_raw);
            if write_object(&mut b, *id, o, since, owner, s.create) {
                // A lost create goes again whole, whichever of its packets went missing.
                sent.push((*id, if s.create { 0 } else { s.tick }));
                if s.create {
                    s.create_in_flight = true;
                }
            }
            s.tick = tick;
            if *id > MAX_RESERVED_ID {
                last_dynamic = *id;
            }
        }
        c.object_cursor = if hit_budget { last_dynamic } else { 0 };
        put_uvar(&mut b, 0);
        let (group, packets) = c.group(wire::GAME, &b);
        c.game_groups.insert(
            group,
            GameGroup {
                left: packets.len(),
                env: Envelope {
                    objects: sent,
                    destroys,
                    messages,
                },
            },
        );
        for p in packets {
            c.push(actor, p, out);
        }
    }

    fn flush_stream(&mut self, actor: i32, out: &mut Out) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        for _ in 0..STREAM_PER_TICK {
            if c.window.len() >= WINDOW_LIMIT {
                break;
            }
            let Some(p) = c
                .stream_resend
                .pop_front()
                .or_else(|| c.stream_out.pop_front())
            else {
                break;
            };
            c.push(actor, p, out);
        }
    }
}
