//! Photon Fusion's Shared mode server, the part of Photon Cloud's `FusionPlugin` that a
//! Shared mode room talks to as actor 0. In Shared mode every player is a Fusion client;
//! this keeps the one copy of every networked object, takes each object's updates from
//! the player with state authority over it, and sends every player everyone's objects,
//! with the players' join / leave messages, RPC forwarding, authority requests, scene
//! changes and the server's internal state object.
//!
//! The protocol is the one Fusion 2.x clients (Fusion.Sockets and Fusion.Runtime) speak
//! to the plugin. In short:
//! - packets are relayed through the room as event 101 to / from actor 0;
//! - Fusion.Sockets: a Connect / Accepted handshake, then "notify" packets with a 14-byte
//!   sequence / ack header, split into fragments above 432 bytes;
//! - a notify packet holds a state part (inputs, objects) and the reliable message list.
//!
//! That is Fusion 1's simulation layer (Fusion.Runtime 1.x, read from a 1.1.8 client). Fusion 2
//! (2.0.x) keeps the sockets layer and the message envelope but lays
//! out the packet, the objects and the server's own state anew: v2.rs. The plugin picks
//! by the Fusion version the first peer's `Join` gives. Fusion 2.1 replaces the sockets
//! layer too (32-byte V2 headers, channels, byte-oriented packets): v21.rs, a server of its own.
//!
//! Interest management isn't done: everyone gets every object.

use std::collections::{BTreeMap, HashMap, VecDeque};

use super::fusion::{BitReader, BitWriter};

mod v2;
pub mod v21;
pub use v2::resolve_rates;

// ------------------------------------------------------------------ bits

impl BitWriter {
    /// `WriteUInt64VarLength(v, block)`: a unary block count, then the blocks.
    pub fn varlen(&mut self, v: u64, block: usize) {
        let block = block.clamp(2, 16);
        let high = if v == 0 {
            0
        } else {
            63 - v.leading_zeros() as usize
        };
        let k = (high + block) / block;
        self.bits(1 << (k - 1), k);
        self.bits(v, k * block);
    }
    /// `WriteUInt32VarLength(v)`: LEB128 at the current bit.
    pub fn leb(&mut self, mut v: u32) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                self.u8(b);
                return;
            }
            self.u8(b | 0x80);
        }
    }
    pub fn pad(&mut self) {
        while !self.bit_len().is_multiple_of(8) {
            self.bool(false);
        }
    }
    pub fn aligned(&mut self, b: &[u8]) {
        self.pad();
        self.bytes(b);
    }
    pub fn f64(&mut self, v: f64) {
        self.u64(v.to_bits());
    }
    /// A PlayerRef from its raw value (index + 1, 0 = none, -1 = MasterClient).
    pub fn player(&mut self, raw: i32) {
        let valid = raw == -1 || raw > 0;
        self.bool(valid);
        if valid {
            self.leb(raw.wrapping_sub(1) as u32);
        }
    }
}

impl BitReader<'_> {
    pub fn varlen(&mut self, block: usize) -> Option<u64> {
        let block = block.clamp(2, 16);
        let mut k = 1;
        while !self.bool()? {
            k += 1;
            if k * block > 64 {
                return None;
            }
        }
        self.bits(k * block)
    }
    pub fn leb(&mut self) -> Option<u32> {
        let mut v = 0u32;
        for i in 0..5 {
            let b = self.u8()?;
            v |= u32::from(b & 0x7f) << (7 * i);
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    pub fn align(&mut self) {
        self.seek((self.pos() + 7) & !7);
    }
    pub fn aligned(&mut self, n: usize) -> Option<Vec<u8>> {
        self.align();
        self.bytes(n)
    }
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn f64(&mut self) -> Option<f64> {
        self.u64().map(f64::from_bits)
    }
    /// A PlayerRef, as its raw value (index + 1, 0 = none, -1 = MasterClient).
    pub fn player(&mut self) -> Option<i32> {
        if self.bool()? {
            let raw = self.leb()?.wrapping_add(1) as i32;
            (raw == -1 || raw > 0).then_some(raw)
        } else {
            Some(0)
        }
    }
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    (v >> 1) as i64 ^ -((v & 1) as i64)
}

/// `NetSequencer.Distance` for 16-bit sequences.
fn distance(from: u16, to: u16) -> i32 {
    i32::from(from.wrapping_sub(to) as i16)
}

// ------------------------------------------------------------------ packets

mod packet {
    pub const COMMAND: u8 = 1;
    pub const NOTIFY_DATA: u8 = 3;
    pub const NOTIFY_ACKS: u8 = 4;
    pub const NOTIFY_RELIABLE: u8 = 8;
    pub const CONNECT: u8 = 1;
    pub const ACCEPTED: u8 = 2;
    pub const REFUSED: u8 = 3;
    pub const DISCONNECT: u8 = 4;
    pub const HEADER: usize = 14;
    /// Fusion.Sockets' smallest MTU; bigger notify packets go in fragments.
    pub const MTU: usize = 432;
    pub const SERVER_FULL: u8 = 2;
    pub const DISCONNECT_REQUESTED: u8 = 3;
}

/// The 14-byte notify header.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Notify {
    kind: u8,
    fragment: u8,
    seq: u16,
    ack: u16,
    mask: u64,
}

impl Notify {
    fn read(b: &[u8]) -> Option<Notify> {
        if b.len() < packet::HEADER {
            return None;
        }
        let mask: [u8; 8] = b.get(6..14)?.try_into().ok()?;
        Some(Notify {
            kind: b[0],
            fragment: b[1],
            seq: u16::from_le_bytes([b[2], b[3]]),
            ack: u16::from_le_bytes([b[4], b[5]]),
            mask: u64::from_le_bytes(mask),
        })
    }
    fn bytes(&self) -> [u8; packet::HEADER] {
        let mut h = [0u8; packet::HEADER];
        h[0] = self.kind;
        h[1] = self.fragment;
        h[2..4].copy_from_slice(&self.seq.to_le_bytes());
        h[4..6].copy_from_slice(&self.ack.to_le_bytes());
        h[6..14].copy_from_slice(&self.mask.to_le_bytes());
        h
    }
}

// ------------------------------------------------------------------ objects and messages

/// Header words of a NetworkObjectHeader.
mod word {
    pub const ID: usize = 0;
    pub const TYPE: usize = 1;
    pub const NESTING_ROOT: usize = 2;
    pub const NESTING_KEY: usize = 3;
    pub const SCENE_GUID: usize = 4;
    pub const WORD_COUNT: usize = 8;
    pub const TRANSFORM_OFFSET: usize = 9;
    pub const FLAGS: usize = 10;
    /// Words from here travel as deltas; the ones before only in the create header.
    pub const FIRST_DELTA: usize = 11;
    pub const STATE_AUTHORITY: usize = 13;
    pub const HEADER: usize = 20;
}

mod flags {
    pub const DESTROY_WHEN_STATE_AUTHORITY_LEAVES: i32 = 2;
    pub const ALLOW_STATE_AUTHORITY_OVERRIDE: i32 = 0x10;
    pub const NO_PREFAB: i32 = 0x20;
}

/// The server's internal state object (NetworkId.InternalState).
const INTERNAL_STATE: u32 = 1;
/// Objects written per packet stop past this (PacketSizeLimitInBits).
const OBJECT_BITS: usize = 32768;
/// Messages stop past this many bits in a packet.
const MESSAGE_BITS: usize = 9088;
const TIMEOUT_MS: i64 = 10_000;
/// Limits on what clients may have this server keep: an object's size in words, and a
/// room's objects and their words in all (far past what a packet can carry updates for).
const OBJECT_WORDS: usize = 1 << 16;
const ROOM_OBJECTS: usize = 8192;
const ROOM_WORDS: usize = 1 << 21;
/// A notify packet's fragments are numbered in 7 bits: one needing more isn't sent
/// (its numbers would wrap), and a client's is put together from no more than this.
const FRAGMENTS_MAX: usize = 127;
/// Reliable messages a client may send ahead of the one it still owes.
const AHEAD_MAX: u64 = 1024;
/// Messages waiting to go to one client: past this, unreliable ones go first, then
/// the newest is dropped (a client this far behind has stopped reading).
const OUT_MAX: usize = 4096;

struct Object {
    words: Vec<i32>,
    /// The server tick each word last changed at (0 = never).
    changed: Vec<i32>,
    /// When the state authority last moved: its new holder gets what changed until then.
    authority_tick: i32,
    /// Where this Fusion version's header keeps the state authority and the flags.
    authority_at: usize,
    flags_at: usize,
}

impl Object {
    fn new(words: Vec<i32>) -> Object {
        let n = words.len();
        Object {
            words,
            changed: vec![0; n],
            authority_tick: 0,
            authority_at: word::STATE_AUTHORITY,
            flags_at: word::FLAGS,
        }
    }
    fn authority(&self) -> i32 {
        self.words.get(self.authority_at).copied().unwrap_or(0)
    }
    fn flags(&self) -> i32 {
        self.words.get(self.flags_at).copied().unwrap_or(0)
    }
    fn set(&mut self, i: usize, v: i32, tick: i32) {
        if i < self.words.len() && self.words[i] != v {
            self.words[i] = v;
            self.changed[i] = tick;
        }
    }
    fn set_authority(&mut self, raw: i32, tick: i32) {
        let at = self.authority_at;
        self.set(at, raw, tick);
        self.authority_tick = tick;
    }
}

/// msg flags (SimulationMessage.FLAG_*).
mod msg {
    pub const USER: u32 = 1;
    pub const REMOTE: u32 = 2;
    pub const UNRELIABLE: u32 = 8;
    pub const TARGET_PLAYER: u32 = 16;
    pub const TARGET_SERVER: u32 = 32;
    pub const INTERNAL: u32 = 64;
    pub const ALLOW_ROUNDTRIP: u32 = 128;
    pub const SCENE_LOAD: i32 = 1;
    pub const SCENE_OBJECT_DATA: i32 = 2;
    pub const REQUEST_STATE_AUTHORITY: i32 = 4;
    pub const PLAYER_JOINED_LEFT: i32 = 5;
    pub const SET_PLAYER_OBJECT: i32 = 6;
}

#[derive(Clone, Debug, PartialEq)]
struct Message {
    /// Length of `data` in bits (SimulationMessage.Offset).
    bits: u32,
    tick: i32,
    source: i32,
    target: i32,
    flags: u32,
    seq: u64,
    data: Vec<u8>,
}

impl Message {
    fn read(r: &mut BitReader) -> Option<Message> {
        let bits = r.varlen(10)? as u32;
        let tick = r.varlen(16)? as i32;
        let source = r.player()?;
        let target = r.player()?;
        let flags = if r.bool()? { r.bits(16)? as u32 } else { 0 };
        if flags & msg::USER != 0 {
            // A user-flags bit; Fusion reads no value after it (`ReadInt32(-12)`).
            r.bool()?;
        }
        let seq = if flags & msg::UNRELIABLE == 0 {
            r.varlen(16)?
        } else {
            0
        };
        let data = if bits > 0 {
            r.aligned(bits.div_ceil(8) as usize)?
        } else {
            Vec::new()
        };
        Some(Message {
            bits,
            tick,
            source,
            target,
            flags,
            seq,
            data,
        })
    }
    fn write(&self, w: &mut BitWriter) {
        w.varlen(u64::from(self.bits), 10);
        w.varlen(self.tick as u32 as u64, 16);
        w.player(self.source);
        w.player(self.target);
        let f = self.flags & !msg::REMOTE & 0xffff;
        w.bool(f != 0);
        if f != 0 {
            w.bits(u64::from(f), 16);
            if f & msg::USER != 0 {
                w.bool(false);
            }
        }
        if self.flags & msg::UNRELIABLE == 0 {
            w.varlen(self.seq, 16);
        }
        if self.bits > 0 {
            w.aligned(&self.data);
        }
    }
    fn internal(kind: i32, body: &[i32], tick: i32, target: Option<i32>) -> Message {
        let mut data = kind.to_le_bytes().to_vec();
        for v in body {
            data.extend_from_slice(&v.to_le_bytes());
        }
        let mut flags = msg::INTERNAL;
        if target.is_some() {
            flags |= msg::TARGET_PLAYER;
        }
        Message {
            bits: data.len() as u32 * 8,
            tick,
            source: 0,
            target: 0,
            flags,
            seq: 0,
            data,
        }
    }
    fn internal_kind(&self) -> Option<i32> {
        if self.flags & msg::INTERNAL == 0 {
            return None;
        }
        let bytes: [u8; 4] = self.data.get(..4)?.try_into().ok()?;
        Some(i32::from_le_bytes(bytes))
    }
    fn i32_at(&self, at: usize) -> Option<i32> {
        let end = at.checked_add(4)?;
        let bytes: [u8; 4] = self.data.get(at..end)?.try_into().ok()?;
        Some(i32::from_le_bytes(bytes))
    }
}

// ------------------------------------------------------------------ connections

/// An exponential moving average with a deviation, like Fusion's Ema.
#[derive(Clone, Copy, Default)]
struct Ema {
    val: f64,
    dev: f64,
    started: bool,
}

impl Ema {
    fn add(&mut self, x: f64) {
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

#[derive(Clone, Copy)]
struct Sent {
    tick: i32,
    create_unconfirmed: bool,
    create_in_flight: bool,
}

/// What one sent packet carried, for when it's acknowledged or lost.
struct Envelope {
    seq: u16,
    objects: Vec<(u32, i32)>,
    destroys: Vec<u32>,
    messages: Vec<Message>,
    globals: Option<[i32; 32]>,
    reliable: Option<v2::ReliableSlice>,
}

struct Conn {
    player: usize,
    local_id: u64,
    remote_id: u64,
    counter: u32,
    last_recv_ms: i64,
    // notify layer
    send_seq: u16,
    recv_seq: u16,
    recv_mask: u64,
    window: VecDeque<Envelope>,
    fragments: Option<(u16, u8, Vec<u8>)>,
    // simulation
    objects: HashMap<u32, Sent>,
    object_cursor: u32,
    destroys: Vec<u32>,
    acked_globals: [i32; 32],
    out: VecDeque<Message>,
    out_seq: u64,
    in_seq: u64,
    in_waiting: BTreeMap<u64, Message>,
    input_tick: i32,
    input_offset: Ema,
    packet_interval: Ema,
    last_packet_ms: Option<i64>,
    /// Fusion 2: this player's PlayerData object (0 = none yet).
    player_data: u32,
    /// Fusion 2: per-connection reliable data (NOTIFY_RELIABLE) reorder and send queues.
    reliable_in_seq: u32,
    reliable_in_waiting: BTreeMap<u32, v2::ReliableSlice>,
    reliable_out_seq: u32,
    reliable_out: VecDeque<v2::ReliableSlice>,
}

impl Conn {
    fn raw_player(&self) -> i32 {
        self.player as i32 + 1
    }
    /// False when the message was dropped: the queue is full of reliable ones.
    fn queue(&mut self, mut m: Message) -> bool {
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
struct RoomCore {
    players: usize,
    started_ms: Option<i64>,
    tick: i32,
    counter: u32,
    generation: u32,
    /// The room's master client (actor), as the last relayed packet gave it.
    master: i32,
    /// Player indices the plugin gave actors in their Join (clients take their PlayerRef
    /// from it, so their connection here must have the same one).
    reserved: HashMap<i32, usize>,
    unknown_packets: u32,
    last_status_ms: i64,
}

impl RoomCore {
    fn new(players: usize) -> RoomCore {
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

    fn reserve(&mut self, actor: i32, player: usize) {
        self.reserved.insert(actor, player);
    }

    fn next_tick(&self, now: i64, has_conns: bool, tick_step: i32, tick_ms: f64) -> i64 {
        match self.started_ms {
            Some(s) if has_conns => {
                let next_step = (self.tick - 1) / tick_step + 1;
                s + (f64::from(next_step) * tick_ms).ceil() as i64
            }
            _ => now + 250,
        }
    }

    fn advance_tick(&mut self, now: i64, tick_ms: f64, tick_step: i32) -> bool {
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

    fn status_due(&mut self, now: i64) -> bool {
        if now - self.last_status_ms >= 10_000 {
            self.last_status_ms = now;
            true
        } else {
            false
        }
    }

    fn alloc_local_id(&mut self, player: usize) -> (u64, u32) {
        self.counter += 1;
        self.generation = self
            .generation
            .wrapping_mul(1_103_515_245)
            .wrapping_add(12345)
            | 1;
        let local_id = (player as u64) << 16 | u64::from(self.generation) << 32;
        (local_id, self.counter)
    }

    fn log_unknown(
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
            let kind = data.first().copied().unwrap_or(0);
            let hex: Vec<String> = data.iter().take(64).map(|x| format!("{x:02x}")).collect();
            log.push(format!(
                "gap: photon {label} packet from actor {actor} ({why}: type {kind:#04x}/{kind}, {} bytes; #{n}): {}{}",
                data.len(),
                hex.join(" "),
                if data.len() > 64 { " ..." } else { "" }
            ));
        }
    }

    /// Assigns a player slot for `actor`, preferring its Join-reserved slot.
    /// `one_based` is false for Fusion 1/2 (`0..players`) and true for Fusion 2.1 (`1..`).
    fn assign_player(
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
    fn resolve_master_raw(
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

    fn master_who(&self, raw: i32, actor: Option<i32>) -> String {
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
    tick_rate: u32,
    core: RoomCore,
    conns: HashMap<i32, Conn>,
    objects: BTreeMap<u32, Object>,
    globals: [i32; 32],
    /// Fusion 2's layout and the state that goes with it; None for Fusion 1.
    v2: Option<v2::State>,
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

    fn tick_ms(&self) -> f64 {
        1000.0 / f64::from(self.tick_rate)
    }

    /// Client ticks per server tick (1 for Fusion 1 and symmetric Fusion 2 configs).
    fn tick_step(&self) -> i32 {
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
        if !self.conns.contains_key(&actor) {
            self.log_unknown(actor, "before Connect", data);
            return out;
        }
        if let Some(c) = self.conns.get_mut(&actor) {
            c.last_recv_ms = now;
        } else {
            return out;
        }
        match kind {
            packet::NOTIFY_DATA | packet::NOTIFY_RELIABLE => {
                self.notify(actor, data, now, master, &mut out)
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

    fn log_unknown(&mut self, actor: i32, why: &str, data: &[u8]) {
        self.core
            .log_unknown(&mut self.log, "Fusion Shared", actor, why, data);
    }

    fn command(&mut self, actor: i32, data: &[u8], now: i64, out: &mut Out) {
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

    fn joined(&mut self, actor: i32, now: i64) {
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
        let player = self.conns[&actor].player;
        let raw = player as i32 + 1;
        self.log.push(format!(
            "photon: Fusion Shared player {player} is actor {actor}"
        ));
        if self.v2.is_some() {
            self.joined_v2(actor);
            return;
        }
        self.globals[4 + player / 32] |= 1 << (player % 32);
        let words = word::HEADER + 2 * self.core.players;
        let players = self.core.players;
        let tick = self.core.tick + 1;
        let state = self.objects.entry(INTERNAL_STATE).or_insert_with(|| {
            let mut w = vec![0; words];
            w[word::ID] = INTERNAL_STATE as i32;
            w[word::WORD_COUNT] = words as i32;
            w[word::FLAGS] = flags::NO_PREFAB;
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
            if self.objects[&id].flags() & flags::DESTROY_WHEN_STATE_AUTHORITY_LEAVES != 0 {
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
        self.globals[4 + c.player / 32] &= !(1 << (c.player % 32));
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
    fn room_for(&self, words: usize) -> bool {
        (word::HEADER..=OBJECT_WORDS).contains(&words)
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

    // -------------------------------------------------------------- notify layer

    fn notify(&mut self, actor: i32, data: &[u8], now: i64, master: i32, out: &mut Out) {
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
                if *seq == h.seq
                    && *last + 1 == index
                    && buf.len() + data.len() <= FRAGMENTS_MAX * packet::MTU
                {
                    *last = index;
                    buf.extend_from_slice(&data[packet::HEADER..]);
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
        if h.kind == packet::NOTIFY_RELIABLE {
            if self.v2.is_some() {
                self.reliable_v2(actor, &whole[packet::HEADER..]);
            }
            return;
        }
        self.body(actor, &whole[packet::HEADER..], now, master, out);
    }

    fn acks(&mut self, actor: i32, h: Notify, _now: i64) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let mut delivered = Vec::new();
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
                delivered.push(e);
            }
        }
        for e in delivered {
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
        if !lost.is_empty() {
            self.requeue_lost(actor, lost);
        }
    }

    fn requeue_lost(&mut self, actor: i32, lost: Vec<Envelope>) {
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

    // -------------------------------------------------------------- what clients send

    fn body(&mut self, actor: i32, body: &[u8], now: i64, master: i32, out: &mut Out) {
        if self.v2.is_some() {
            self.body_v2(actor, body, now, master, out);
            return;
        }
        let mut r = BitReader::new(body);
        let Some(has_state) = r.bool() else { return };
        if has_state && self.state(actor, &mut r, now).is_none() {
            self.log.push(format!(
                "photon: Fusion Shared packet from actor {actor} didn't parse"
            ));
            return;
        }
        r.align();
        let Some(count) = r.u16() else { return };
        let mut got = Vec::new();
        for _ in 0..count {
            match Message::read(&mut r) {
                Some(m) => got.push(m),
                None => return,
            }
        }
        for m in got {
            self.incoming(actor, m, master, out);
        }
    }

    fn state(&mut self, actor: i32, r: &mut BitReader, now: i64) -> Option<()> {
        // Inputs: the ticks the client simulated.
        let n = r.u32()? as i32;
        if !(0..=1024).contains(&n) {
            return None;
        }
        let mut ticks = Vec::new();
        for _ in 0..n {
            ticks.push(r.varlen(8)? as i32);
        }
        let aoi = r.u8()?;
        for _ in 0..aoi {
            r.skip(32 * 5)?;
        }
        let raw = self.conns[&actor].raw_player();
        // Destroys.
        let mut destroys = Vec::new();
        if r.bool()? {
            let n = r.varlen(8)?;
            if n > 4096 {
                return None;
            }
            for _ in 0..n {
                destroys.push(r.varlen(8)? as u32);
            }
        }
        // Objects the client has state authority over.
        let tick = self.core.tick + 1;
        while r.bool()? {
            let id = r.varlen(8)? as u32;
            let mut create = None;
            if r.bool()? {
                let ty = r.varlen(8)? as i32;
                let count = r.varlen(8)? as usize;
                let transform = r.varlen(8)? as i32;
                let fl = r.varlen(8)? as i32;
                let (root, key) = if r.bool()? {
                    (r.varlen(8)? as i32, r.varlen(8)? as i32)
                } else {
                    (0, 0)
                };
                let guid = if r.bool()? {
                    Some(r.aligned(16)?)
                } else {
                    None
                };
                create = Some((ty, count, transform, fl, root, key, guid));
            }
            let mut words = Vec::new();
            let mut at = word::FIRST_DELTA;
            while r.bool()? {
                // A step that wraps would land back in the header words (or panic): the
                // packet is malformed.
                at = at.checked_add(usize::try_from(r.varlen(4)?).ok()?)?;
                words.push((at, unzigzag(r.varlen(6)?) as i32));
            }
            if id == INTERNAL_STATE {
                continue;
            }
            if !self.objects.contains_key(&id) {
                let Some((ty, count, transform, fl, root, key, guid)) = create else {
                    continue;
                };
                // The client says how big its object is, and each word is kept twice (its
                // value and when it changed): a short packet naming many objects of the
                // biggest size took hundreds of megabytes.
                if !self.room_for(count) {
                    continue;
                }
                let mut w = vec![0; count];
                w[word::ID] = id as i32;
                w[word::TYPE] = ty;
                w[word::NESTING_ROOT] = root;
                w[word::NESTING_KEY] = key;
                if let Some(g) = guid {
                    for (i, &chunk) in g.as_chunks::<4>().0.iter().enumerate() {
                        if let Some(slot) = w.get_mut(word::SCENE_GUID + i) {
                            *slot = i32::from_le_bytes(chunk);
                        }
                    }
                }
                w[word::WORD_COUNT] = count as i32;
                w[word::TRANSFORM_OFFSET] = transform;
                w[word::FLAGS] = fl;
                let mut o = Object::new(w);
                // The creator holds state authority until it says otherwise.
                o.set_authority(raw, tick);
                self.objects.insert(id, o);
                if let Some(c) = self.conns.get_mut(&actor) {
                    c.objects.insert(
                        id,
                        Sent {
                            tick,
                            create_unconfirmed: false,
                            create_in_flight: false,
                        },
                    );
                }
            }
            let Some(o) = self.objects.get_mut(&id) else {
                continue;
            };
            if o.authority() != raw {
                continue;
            }
            for (i, v) in words {
                if i != word::STATE_AUTHORITY {
                    o.set(i, v, tick);
                }
            }
        }
        for id in destroys {
            // The room's own state object is the server's: no player destroys it.
            if id != INTERNAL_STATE
                && self
                    .objects
                    .get(&id)
                    .is_some_and(|o| o.authority() == raw || o.authority() == 0)
            {
                self.destroy(id, Some(actor));
            }
        }
        // Timing feedback.
        let started = self.core.started_ms.unwrap_or(now);
        let tick_ms = self.tick_ms();
        let c = self.conns.get_mut(&actor)?;
        for t in ticks {
            if t > 0 && (t > c.input_tick || c.input_tick.saturating_sub(t) > 8) {
                c.input_tick = t;
                let due = started as f64 + f64::from(t - 1) * tick_ms;
                c.input_offset.add((due - now as f64) / 1000.0);
            }
        }
        if let Some(last) = c.last_packet_ms {
            let dt = now - last;
            if (10..=500).contains(&dt) {
                c.packet_interval.add(dt as f64 / 1000.0);
            }
        }
        if c.last_packet_ms.is_none_or(|l| now - l >= 10) {
            c.last_packet_ms = Some(now);
        }
        Some(())
    }

    fn incoming(&mut self, actor: i32, mut m: Message, master: i32, out: &mut Out) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        m.source = c.raw_player();
        if m.flags & msg::UNRELIABLE != 0 {
            self.route(actor, m, master, out);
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
            self.route(actor, m, master, out);
        }
    }

    fn route(&mut self, actor: i32, m: Message, master: i32, _out: &mut Out) {
        if let Some(kind) = m.internal_kind() {
            if m.flags & msg::TARGET_SERVER != 0 {
                self.internal(actor, kind, &m, master);
            }
            return;
        }
        if m.flags & msg::TARGET_SERVER != 0 {
            return;
        }
        let roundtrip = m.flags & msg::ALLOW_ROUNDTRIP != 0;
        let to = if m.flags & msg::TARGET_PLAYER != 0 {
            match m.target {
                -1 => {
                    let r = if self.v2.is_some() {
                        self.master_raw()
                    } else {
                        self.core.resolve_master_raw(
                            0,
                            self.conns.get(&master).map(Conn::raw_player),
                            self.conns.values().map(Conn::raw_player),
                        )
                    };
                    if r > 0 { Some(r) } else { return }
                }
                t if t > 0 => Some(t),
                _ => return,
            }
        } else {
            None
        };
        let mut targets: Vec<i32> = self
            .conns
            .iter()
            .filter(|(a, c)| (**a != actor || roundtrip) && to.is_none_or(|t| c.raw_player() == t))
            .map(|(a, _)| *a)
            .collect();
        targets.sort();
        let mut full = Vec::new();
        for a in targets {
            let mut f = m.clone();
            if to.is_some() {
                f.target = 0;
            }
            if self.conns.get_mut(&a).is_some_and(|c| !c.queue(f)) {
                full.push(a);
            }
        }
        self.log_full(full);
    }

    fn log_full(&mut self, actors: Vec<i32>) {
        for a in actors {
            self.log.push(format!("photon: Fusion Shared: {OUT_MAX} messages wait for actor {a}; a message to it was dropped"));
        }
    }

    fn internal(&mut self, actor: i32, kind: i32, m: &Message, master: i32) {
        if self.v2.is_some() {
            self.internal_v2(actor, kind, m, master);
            return;
        }
        let raw = self.conns[&actor].raw_player();
        let player = self.conns[&actor].player;
        let tick = self.core.tick + 1;
        match kind {
            msg::SCENE_LOAD if actor == master || master == 0 => {
                if let Some(scene) = m.i32_at(4) {
                    self.log.push(format!(
                        "photon: Fusion Shared scene {scene} (from actor {actor})"
                    ));
                    self.globals[0] = scene;
                }
            }
            msg::SCENE_OBJECT_DATA if actor == master || master == 0 => {
                let body = &m.data[4.min(m.data.len())..];
                let words: Vec<i32> = body
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| i32::from_le_bytes(*b))
                    .collect();
                if words.len() < word::HEADER || words[word::WORD_COUNT] as usize != words.len() {
                    return;
                }
                let id = words[word::ID] as u32;
                if id == INTERNAL_STATE {
                    return;
                }
                if !self.objects.contains_key(&id) && !self.room_for(words.len()) {
                    return;
                }
                let o = self
                    .objects
                    .entry(id)
                    .or_insert_with(|| Object::new(vec![0; words.len()]));
                for (i, v) in words.into_iter().enumerate() {
                    if i < word::FIRST_DELTA {
                        // An object there already may be shorter than this one says.
                        if let Some(w) = o.words.get_mut(i) {
                            *w = v;
                        }
                    } else {
                        o.set(i, v, tick);
                    }
                }
            }
            msg::REQUEST_STATE_AUTHORITY => {
                let (Some(id), Some(acquire)) = (m.i32_at(4), m.i32_at(8)) else {
                    return;
                };
                let id = id as u32;
                if id == INTERNAL_STATE {
                    return;
                }
                let Some(o) = self.objects.get_mut(&id) else {
                    return;
                };
                let now = o.authority();
                if acquire != 0 {
                    if now == 0
                        || now == raw
                        || o.flags() & flags::ALLOW_STATE_AUTHORITY_OVERRIDE != 0
                    {
                        o.set_authority(raw, tick);
                    }
                } else if now == raw {
                    o.set_authority(0, tick);
                }
            }
            msg::SET_PLAYER_OBJECT => {
                if let (Some(id), Some(s)) = (m.i32_at(4), self.objects.get_mut(&INTERNAL_STATE)) {
                    s.set(word::HEADER + player, id, tick);
                }
            }
            _ => {}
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
                .push(format!("photon: Fusion Shared actor {a} timed out"));
            out.push((
                a,
                vec![
                    packet::COMMAND,
                    packet::DISCONNECT,
                    packet::DISCONNECT_REQUESTED,
                ],
            ));
            self.left(a);
        }
        let (tick_ms, tick_step) = (self.tick_ms(), self.tick_step());
        if !self.core.advance_tick(now, tick_ms, tick_step) {
            return out;
        }
        if self.v2.is_some() {
            self.sync_master_v2();
        }
        if self.core.status_due(now) {
            let mut who: Vec<String> = self
                .conns
                .iter()
                .map(|(a, c)| format!("{} (actor {a})", c.player))
                .collect();
            who.sort();
            let scene = if self.v2.is_some() {
                self.scene_v2()
            } else {
                self.globals[0].to_string()
            };
            self.log.push(format!(
                "photon: Fusion Shared tick {}: players {}, {} objects, scene {scene}",
                self.core.tick,
                who.join(", "),
                self.objects.len(),
            ));
        }
        let actors: Vec<i32> = self.conns.keys().copied().collect();
        for a in actors {
            if self.v2.is_some() {
                self.send_state_v2(a, &mut out);
                self.send_reliable_v2(a, &mut out);
            } else {
                self.send_state(a, &mut out);
            }
        }
        out
    }

    /// Sends a notify packet's `body` to `actor`, keeping what it carried for when it's
    /// acknowledged or lost.
    /// `carried` gets its sequence here.
    fn send_notify(&mut self, actor: i32, body: &[u8], mut carried: Envelope, out: &mut Out) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        carried.messages.retain(|m| m.flags & msg::UNRELIABLE == 0);
        c.send_seq = c.send_seq.wrapping_add(1);
        let h = Notify {
            kind: packet::NOTIFY_DATA,
            fragment: 0,
            seq: c.send_seq,
            ack: c.recv_seq,
            mask: c.recv_mask,
        };
        carried.seq = c.send_seq;
        c.window.push_back(carried);
        let mut evicted = Vec::new();
        while c.window.len() > 1024 {
            if let Some(e) = c.window.pop_front() {
                evicted.push(e);
            }
        }
        let mut bytes = h.bytes().to_vec();
        bytes.extend_from_slice(body);
        if !evicted.is_empty() {
            self.requeue_lost(actor, evicted);
        }
        let parts = fragments(&bytes);
        if parts.is_empty() {
            self.log.push(format!(
                "photon: Fusion Shared packet for actor {actor} too big to send ({} bytes)",
                bytes.len()
            ));
        }
        for p in parts {
            out.push((actor, p));
        }
    }

    fn send_state(&mut self, actor: i32, out: &mut Out) {
        let tick = self.core.tick;
        let globals = self.globals;
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let mut w = BitWriter::default();
        w.bool(true);
        w.f64(c.input_offset.val);
        w.f64(c.input_offset.dev);
        w.f64(c.packet_interval.val);
        w.f64(c.packet_interval.dev);
        w.leb(tick as u32);
        for i in 0..32 {
            let changed = globals[i] != c.acked_globals[i];
            w.bool(changed);
            if changed {
                w.varlen(globals[i] as u32 as u64, 8);
            }
        }
        let destroys: Vec<u32> = std::mem::take(&mut c.destroys);
        w.bool(!destroys.is_empty());
        if !destroys.is_empty() {
            w.varlen(destroys.len() as u64, 8);
            for id in &destroys {
                w.varlen(u64::from(*id), 8);
            }
        }
        let raw = c.raw_player();
        let mut sent = Vec::new();
        let cursor = c.object_cursor.max(INTERNAL_STATE);
        let reserved = self.objects.range(..=INTERNAL_STATE);
        let tail = self.objects.range((
            std::ops::Bound::Excluded(cursor),
            std::ops::Bound::Unbounded,
        ));
        let head = (cursor > INTERNAL_STATE).then(|| {
            self.objects.range((
                std::ops::Bound::Excluded(INTERNAL_STATE),
                std::ops::Bound::Included(cursor),
            ))
        });
        let mut hit_budget = false;
        let mut last_dynamic = c.object_cursor;
        for (id, o) in reserved.chain(tail).chain(head.into_iter().flatten()) {
            if w.bit_len() >= OBJECT_BITS {
                hit_budget = true;
                break;
            }
            let s = c.objects.entry(*id).or_insert(Sent {
                tick: 0,
                create_unconfirmed: true,
                create_in_flight: false,
            });
            if s.tick == tick || (s.create_unconfirmed && s.create_in_flight) {
                if *id > INTERNAL_STATE {
                    last_dynamic = *id;
                }
                continue;
            }
            let owner = o.authority() == raw;
            let start = w.bit_len();
            let mut since = s.tick;
            w.bool(true);
            w.varlen(u64::from(*id), 8);
            w.bool(s.create_unconfirmed);
            if s.create_unconfirmed {
                let ow = &o.words;
                w.varlen(ow[word::TYPE] as u32 as u64, 8);
                w.varlen(ow[word::WORD_COUNT] as u32 as u64, 8);
                w.varlen(ow[word::TRANSFORM_OFFSET] as u32 as u64, 8);
                w.varlen(ow[word::FLAGS] as u32 as u64, 8);
                w.bool(ow[word::NESTING_ROOT] != 0);
                if ow[word::NESTING_ROOT] != 0 {
                    w.varlen(ow[word::NESTING_ROOT] as u32 as u64, 8);
                    w.varlen(ow[word::NESTING_KEY] as u32 as u64, 8);
                }
                let guid = &ow[word::SCENE_GUID..word::SCENE_GUID + 4];
                w.bool(guid.iter().any(|v| *v != 0));
                if guid.iter().any(|v| *v != 0) {
                    let b: Vec<u8> = guid.iter().flat_map(|v| v.to_le_bytes()).collect();
                    w.aligned(&b);
                }
                if o.changed[word::FIRST_DELTA..].iter().any(|t| *t > since) {
                    since = 0;
                }
            }
            let mut prev = word::FIRST_DELTA;
            let mut wrote = false;
            for i in word::FIRST_DELTA..o.words.len() {
                if o.changed[i] > since {
                    if owner
                        && !s.create_unconfirmed
                        && i != word::STATE_AUTHORITY
                        && (i < word::HEADER || o.changed[i] > o.authority_tick)
                    {
                        continue;
                    }
                    w.bool(true);
                    w.varlen((i - prev) as u64, 4);
                    w.varlen(zigzag(i64::from(o.words[i])), 6);
                    prev = i;
                    wrote = true;
                }
            }
            if !wrote || prev == word::FIRST_DELTA {
                // Nothing (Fusion drops an object whose only word is the first one too).
                truncate(&mut w, start);
                s.tick = tick;
                if *id > INTERNAL_STATE {
                    last_dynamic = *id;
                }
                continue;
            }
            w.bool(false);
            sent.push((*id, if s.create_unconfirmed { 0 } else { s.tick }));
            if s.create_unconfirmed {
                s.create_in_flight = true;
            }
            s.tick = tick;
            if *id > INTERNAL_STATE {
                last_dynamic = *id;
            }
        }
        c.object_cursor = if hit_budget { last_dynamic } else { 0 };
        w.bool(false);
        // Messages.
        w.pad();
        let count_at = w.bit_len();
        w.u16(0);
        let mut messages = Vec::new();
        while let Some(m) = c.out.front() {
            let mut probe = BitWriter::default();
            m.write(&mut probe);
            if !messages.is_empty() && w.bit_len() + probe.bit_len() > count_at + MESSAGE_BITS {
                break;
            }
            let Some(m) = c.out.pop_front() else { break };
            m.write(&mut w);
            messages.push(m);
        }
        let n = messages.len() as u16;
        w.data[count_at / 8] = n as u8;
        w.data[count_at / 8 + 1] = (n >> 8) as u8;
        w.pad();
        self.send_notify(
            actor,
            &w.data,
            Envelope {
                seq: 0,
                objects: sent,
                destroys,
                messages,
                globals: Some(globals),
                reliable: None,
            },
            out,
        );
    }
}

/// Drops everything written after bit `at`.
fn truncate(w: &mut BitWriter, at: usize) {
    let mut keep = BitWriter::default();
    let mut r = BitReader::new(&w.data);
    let mut left = at.min(w.bit_len());
    while left > 0 {
        let n = left.min(64);
        let Some(v) = r.bits(n) else {
            break;
        };
        keep.bits(v, n);
        left -= n;
    }
    *w = keep;
}

/// Accepted (NetCommandAccepted, 32 bytes with its padding).
fn accepted(local: u64, remote: u64, counter: u32) -> Vec<u8> {
    let mut b = vec![0u8; 32];
    b[0] = packet::COMMAND;
    b[1] = packet::ACCEPTED;
    b[8..16].copy_from_slice(&local.to_le_bytes());
    b[16..24].copy_from_slice(&remote.to_le_bytes());
    b[24..28].copy_from_slice(&counter.to_le_bytes());
    b
}

/// A notify packet as sent: whole, or in MTU-sized fragments; none if it would take
/// more than `FRAGMENTS_MAX`.
fn fragments(p: &[u8]) -> Vec<Vec<u8>> {
    if p.len() <= packet::MTU {
        return vec![p.to_vec()];
    }
    let body = &p[packet::HEADER..];
    let chunks: Vec<&[u8]> = body.chunks(packet::MTU - packet::HEADER).collect();
    let n = chunks.len();
    if n > FRAGMENTS_MAX {
        return Vec::new();
    }
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            let mut f = p[..packet::HEADER].to_vec();
            f[1] = (i + 1) as u8 | if i + 1 == n { 0x80 } else { 0 };
            f.extend_from_slice(c);
            f
        })
        .collect()
}

#[cfg(test)]
mod test_client {
    use super::*;

    /// Shared Fusion 1 / Fusion 2 test-client harness: handshake, notify sequencing,
    /// fragment reassembly, message sequencing, and acks.
    pub(super) struct ClientBase {
        pub(super) actor: i32,
        pub(super) id: u64,
        pub(super) player: i32,
        pub(super) counter: u32,
        pub(super) seq: u16,
        pub(super) recv: u16,
        pub(super) mask: u64,
        pub(super) frag: Vec<u8>,
        pub(super) objects: BTreeMap<u32, Vec<i32>>,
        pub(super) tick: i32,
        pub(super) destroyed: Vec<u32>,
        pub(super) rpcs: Vec<Vec<u8>>,
        pub(super) msg_seq: u64,
        pub(super) delivered_seq: u64,
    }

    impl ClientBase {
        pub(super) fn new(actor: i32) -> ClientBase {
            ClientBase {
                actor,
                id: 0x1234_0000_0000 + actor as u64,
                player: 0,
                counter: 0,
                seq: 0,
                recv: 0,
                mask: 0,
                frag: Vec::new(),
                objects: BTreeMap::new(),
                tick: 0,
                destroyed: Vec::new(),
                rpcs: Vec::new(),
                msg_seq: 0,
                delivered_seq: 0,
            }
        }

        pub(super) fn connect(&mut self, s: &mut Server, now: i64) {
            let mut b = vec![0u8; 152];
            b[0] = packet::COMMAND;
            b[1] = packet::CONNECT;
            b[8..16].copy_from_slice(&self.id.to_le_bytes());
            let out = s.packet(self.actor, &b, now, 1);
            let (_, a) = out.iter().find(|(to, _)| *to == self.actor).unwrap();
            assert_eq!((a[0], a[1]), (packet::COMMAND, packet::ACCEPTED));
            assert_eq!(u64::from_le_bytes(a[16..24].try_into().unwrap()), self.id);
            self.player = i32::from(i16::from_le_bytes([a[10], a[11]])) + 1;
            self.counter = u32::from_le_bytes(a[24..28].try_into().unwrap());
        }

        pub(super) fn send_packets(&self, s: &mut Server, now: i64, packets: Vec<Vec<u8>>) -> Out {
            let mut out = Out::new();
            for f in packets {
                out.extend(s.packet(self.actor, &f, now, 1));
            }
            out
        }

        pub(super) fn stamp_msg(&mut self, m: &mut Message) {
            if m.flags & msg::UNRELIABLE == 0 {
                self.msg_seq += 1;
                m.seq = self.msg_seq;
            }
        }

        pub(super) fn accept_msg(&mut self, m: &Message) -> bool {
            if m.flags & msg::UNRELIABLE == 0 {
                if m.seq != self.delivered_seq + 1 {
                    return false;
                }
                self.delivered_seq += 1;
            }
            true
        }

        pub(super) fn wrap_notify(&mut self, kind: u8, body: &[u8]) -> Vec<Vec<u8>> {
            self.seq = self.seq.wrapping_add(1);
            let h = Notify {
                kind,
                fragment: 0,
                seq: self.seq,
                ack: self.recv,
                mask: self.mask,
            };
            let mut b = Vec::with_capacity(packet::HEADER + body.len());
            b.extend_from_slice(&h.bytes());
            b.extend_from_slice(body);
            fragments(&b)
        }

        /// Reassembles incoming `NOTIFY_DATA` (and optionally `NOTIFY_RELIABLE`) packets
        /// for this actor, updates ack state, and returns `(kind, body)` pairs in order.
        pub(super) fn drain_notify(
            &mut self,
            out: &Out,
            allow_reliable: bool,
        ) -> Vec<(u8, Vec<u8>)> {
            let mut ready = Vec::new();
            for (to, p) in out {
                if *to != self.actor
                    || (p[0] != packet::NOTIFY_DATA
                        && !(allow_reliable && p[0] == packet::NOTIFY_RELIABLE))
                {
                    continue;
                }
                let h = Notify::read(p).unwrap();
                if h.kind == packet::NOTIFY_RELIABLE {
                    assert_eq!(
                        h.fragment, 0,
                        "Fusion 2 only dispatches unfragmented NOTIFY_RELIABLE packets"
                    );
                }
                let whole = if h.fragment != 0 {
                    if h.fragment & 0x7f == 1 {
                        self.frag = p.clone();
                    } else {
                        self.frag.extend_from_slice(&p[packet::HEADER..]);
                    }
                    if h.fragment & 0x80 == 0 {
                        continue;
                    }
                    std::mem::take(&mut self.frag)
                } else {
                    p.clone()
                };
                let d = distance(h.seq, self.recv);
                assert!(d > 0);
                self.recv = h.seq;
                self.mask = if d >= 64 { 1 } else { (self.mask << d) | 1 };
                ready.push((h.kind, whole[packet::HEADER..].to_vec()));
            }
            ready
        }

        pub(super) fn ack(&mut self, s: &mut Server, now: i64) {
            let h = Notify {
                kind: packet::NOTIFY_ACKS,
                fragment: 0,
                seq: 0,
                ack: self.recv,
                mask: self.mask,
            };
            s.packet(self.actor, &h.bytes(), now, 1);
        }
    }

    pub(super) fn rpc(data: &[u8], target: Option<i32>) -> Message {
        Message {
            bits: data.len() as u32 * 8,
            tick: 5,
            source: 0,
            target: target.unwrap_or(0),
            flags: msg::USER | target.map_or(0, |_| msg::TARGET_PLAYER),
            seq: 0,
            data: data.to_vec(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ops::{Deref, DerefMut};

    use super::test_client::{ClientBase, rpc};
    use super::*;

    #[test]
    fn a_packet_too_big_for_seven_bit_fragment_numbers_is_not_sent() {
        let per = packet::MTU - packet::HEADER;
        let fits = vec![0u8; packet::HEADER + per * FRAGMENTS_MAX];
        let parts = fragments(&fits);
        assert_eq!(parts.len(), FRAGMENTS_MAX);
        assert_eq!(parts.last().unwrap()[1], FRAGMENTS_MAX as u8 | 0x80);
        assert!(fragments(&vec![0u8; fits.len() + 1]).is_empty());
    }

    /// A Fusion 1 client as far as the tests need.
    struct Client {
        base: ClientBase,
        globals: [i32; 32],
        joined: Vec<(i32, i32)>,
    }

    impl Deref for Client {
        type Target = ClientBase;
        fn deref(&self) -> &ClientBase {
            &self.base
        }
    }
    impl DerefMut for Client {
        fn deref_mut(&mut self) -> &mut ClientBase {
            &mut self.base
        }
    }

    impl Client {
        fn new(actor: i32) -> Client {
            Client {
                base: ClientBase::new(actor),
                globals: [0; 32],
                joined: Vec::new(),
            }
        }

        /// Sends a notify packet: owned objects (all words, created when `create`),
        /// destroys and messages.
        fn send(
            &mut self,
            s: &mut Server,
            now: i64,
            objects: &[(u32, Vec<i32>, bool)],
            destroys: &[u32],
            msgs: Vec<Message>,
        ) -> Out {
            for (id, words, create) in objects {
                if *create {
                    self.objects.insert(*id, words.clone());
                }
            }
            let pkts = self.packets(objects, destroys, msgs);
            self.base.send_packets(s, now, pkts)
        }

        /// The packets (fragments) `send` sends.
        fn packets(
            &mut self,
            objects: &[(u32, Vec<i32>, bool)],
            destroys: &[u32],
            msgs: Vec<Message>,
        ) -> Vec<Vec<u8>> {
            let mut w = BitWriter::default();
            w.bool(true);
            w.u32(1);
            w.varlen((self.tick + 1) as u64, 8);
            w.u8(0);
            w.bool(!destroys.is_empty());
            if !destroys.is_empty() {
                w.varlen(destroys.len() as u64, 8);
                for d in destroys {
                    w.varlen(u64::from(*d), 8);
                }
            }
            for (id, words, create) in objects {
                w.bool(true);
                w.varlen(u64::from(*id), 8);
                w.bool(*create);
                if *create {
                    w.varlen(words[word::TYPE] as u64, 8);
                    w.varlen(words.len() as u64, 8);
                    w.varlen(0, 8);
                    w.varlen(words[word::FLAGS] as u64, 8);
                    w.bool(false);
                    w.bool(false);
                }
                let mut prev = word::FIRST_DELTA;
                for (i, v) in words.iter().enumerate().skip(word::FIRST_DELTA) {
                    if *v != 0 {
                        w.bool(true);
                        w.varlen((i - prev) as u64, 4);
                        w.varlen(zigzag(i64::from(*v)), 6);
                        prev = i;
                    }
                }
                w.bool(false);
            }
            w.bool(false);
            w.pad();
            w.u16(msgs.len() as u16);
            for mut m in msgs {
                self.base.stamp_msg(&mut m);
                m.write(&mut w);
            }
            w.pad();
            self.base.wrap_notify(packet::NOTIFY_DATA, &w.data)
        }

        /// Reads what the server sent this client, as far as the tests look.
        fn recv(&mut self, out: &Out) {
            for (_, body) in self.base.drain_notify(out, false) {
                self.read(&body);
            }
        }

        fn read(&mut self, b: &[u8]) {
            let mut r = BitReader::new(b);
            if r.bool().unwrap() {
                for _ in 0..4 {
                    r.f64().unwrap();
                }
                self.tick = r.leb().unwrap() as i32;
                for g in &mut self.globals {
                    if r.bool().unwrap() {
                        *g = r.varlen(8).unwrap() as i32;
                    }
                }
                if r.bool().unwrap() {
                    for _ in 0..r.varlen(8).unwrap() {
                        let id = r.varlen(8).unwrap() as u32;
                        self.objects.remove(&id);
                        self.destroyed.push(id);
                    }
                }
                while r.bool().unwrap() {
                    let id = r.varlen(8).unwrap() as u32;
                    if r.bool().unwrap() {
                        let _ty = r.varlen(8).unwrap();
                        let n = r.varlen(8).unwrap() as usize;
                        let _t = r.varlen(8).unwrap();
                        let _f = r.varlen(8).unwrap();
                        if r.bool().unwrap() {
                            r.varlen(8).unwrap();
                            r.varlen(8).unwrap();
                        }
                        if r.bool().unwrap() {
                            r.aligned(16).unwrap();
                        }
                        self.objects.entry(id).or_insert_with(|| vec![0; n]);
                    }
                    let o = self
                        .objects
                        .get_mut(&id)
                        .expect("object update before its create header");
                    let mut at = word::FIRST_DELTA;
                    while r.bool().unwrap() {
                        at += r.varlen(4).unwrap() as usize;
                        o[at] = unzigzag(r.varlen(6).unwrap()) as i32;
                    }
                }
            }
            r.align();
            for _ in 0..r.u16().unwrap() {
                let m = Message::read(&mut r).unwrap();
                if !self.base.accept_msg(&m) {
                    continue;
                }
                if m.internal_kind() == Some(msg::PLAYER_JOINED_LEFT) {
                    self.joined
                        .push((m.i32_at(4).unwrap(), m.i32_at(8).unwrap()));
                } else {
                    self.rpcs.push(m.data.clone());
                }
            }
        }
    }

    fn object(id: u32, owner: i32, n: usize, value: i32, flags: i32) -> Vec<i32> {
        let mut w = vec![0; n];
        w[word::ID] = id as i32;
        w[word::TYPE] = 7;
        w[word::FLAGS] = flags;
        w[word::STATE_AUTHORITY] = owner;
        w[word::HEADER] = value;
        w
    }

    #[test]
    fn varlength_matches_fusion() {
        // WriteUInt32VarLength(5, 8): one block, so a 1 bit then 8 bits of 5.
        let mut w = BitWriter::default();
        w.varlen(5, 8);
        assert_eq!(w.bit_len(), 9);
        assert_eq!(w.data, vec![0b0000_1011, 0]);
        // 300 needs two 8-bit blocks: 0, 1, then 16 bits.
        let mut w = BitWriter::default();
        w.varlen(300, 8);
        assert_eq!(w.bit_len(), 18);
        let mut r = BitReader::new(&w.data);
        assert_eq!(r.varlen(8), Some(300));
        let mut w = BitWriter::default();
        w.leb(300);
        assert_eq!(w.data, vec![0xac, 0x02]);
        assert_eq!(BitReader::new(&w.data).leb(), Some(300));
        assert_eq!(unzigzag(zigzag(-5)), -5);
        assert_eq!(zigzag(-1), 1);
        let m = rpc(&[1, 2, 3], Some(2));
        let mut w = BitWriter::default();
        m.write(&mut w);
        assert_eq!(Message::read(&mut BitReader::new(&w.data)), Some(m));
    }

    /// One short packet naming many objects of the biggest size took hundreds of megabytes.
    #[test]
    fn objects_a_client_declares_are_bounded() {
        let mut s = Server::new(60, 4);
        let mut a = Client::new(1);
        a.connect(&mut s, 0);
        let base = a.counter << 19;
        let sized = |n: usize| -> Vec<(u32, Vec<i32>, bool)> {
            (1..=40)
                .map(|i| (base | (n as u32 % 4096 + i), vec![0; n], true))
                .collect()
        };
        let huge = sized(1 << 20);
        // The server's own state object is there from the start.
        let (had, words) = (
            s.objects.len(),
            s.objects.values().map(|o| o.words.len()).sum::<usize>(),
        );
        a.send(&mut s, 10, &huge, &[], vec![]);
        assert_eq!(s.objects.len(), had, "past an object's limit");
        let big = sized(OBJECT_WORDS);
        a.send(&mut s, 20, &big, &[], vec![]);
        let fit = (ROOM_WORDS - words) / OBJECT_WORDS;
        assert_eq!(s.objects.len(), had + fit, "up to the room's limit");
        let more = sized(OBJECT_WORDS);
        a.send(&mut s, 30, &more, &[], vec![]);
        assert_eq!(s.objects.len(), had + fit, "and none after");
    }

    /// Relayed packets that are mutated or noise, from connected players and strangers
    /// (see photon/tests.rs): the server neither panics nor holds more than its limits.
    #[test]
    fn fuzz_relayed_packets() {
        use crate::photon::tests::{Rng, rounds};
        let mut s = Server::new(60, 4);
        let (mut a, mut b) = (Client::new(1), Client::new(2));
        a.connect(&mut s, 0);
        b.connect(&mut s, 0);
        let base = a.counter << 19;
        let mut seeds = a.packets(
            &[
                (base | 1, vec![5; 64], true),
                (base | 2, vec![-3; 600], true),
            ],
            &[],
            vec![],
        );
        seeds.extend(b.packets(&[], &[base | 1], vec![]));
        seeds.extend(a.packets(&[(base | 1, vec![7; 64], false)], &[], vec![]));
        let mut connect = vec![0u8; 152];
        connect[0] = packet::COMMAND;
        connect[1] = packet::CONNECT;
        seeds.push(connect);
        let mut rng = Rng(0x5eed_0005);
        for i in 0..rounds() {
            let now = 10 + i as i64;
            let p = rng.mutate(&seeds[i % seeds.len()]);
            // Players 1 and 2, and actor 3, which never connected.
            let _ = s.packet(1 + (i % 3) as i32, &p, now, 1);
            if i % 16 == 0 {
                let _ = s.tick(now);
            }
        }
        let words: usize = s.objects.values().map(|o| o.words.len()).sum();
        assert!(words <= ROOM_WORDS, "{words} words held");
    }

    #[test]
    fn unknown_packet_types_are_logged_and_rate_limited() {
        let mut s = Server::new(60, 4);
        let mut a = Client::new(1);
        let v2_pkt = [250u8, 1, 2, 3, 4, 5, 6, 7];
        s.packet(1, &v2_pkt, 0, 1);
        assert!(
            s.log.iter().any(|l| l.contains("gap:")
                && l.contains("before Connect")
                && l.contains("0xfa/250")),
            "{:?}",
            s.log
        );
        a.connect(&mut s, 10);
        s.log.clear();
        for i in 0..20 {
            s.packet(1, &v2_pkt, 20 + i, 1);
        }
        let logged = s
            .log
            .iter()
            .filter(|l| l.contains("unknown packet type") && l.contains("0xfa/250"))
            .count();
        assert!(
            logged > 0 && logged < 20,
            "expected rate-limited gap logs, got {logged}: {:?}",
            s.log
        );
    }

    #[test]
    fn players_join_and_see_each_others_objects() {
        let mut s = Server::new(60, 4);
        let (mut a, mut b) = (Client::new(1), Client::new(2));
        a.connect(&mut s, 0);
        b.connect(&mut s, 5);
        assert_eq!((a.player, b.player), (1, 2));
        assert_ne!(a.counter, b.counter);

        let id = a.counter << 19 | 1;
        let o = object(
            id,
            a.player,
            40,
            77,
            flags::DESTROY_WHEN_STATE_AUTHORITY_LEAVES,
        );
        a.send(&mut s, 10, &[(id, o.clone(), true)], &[], vec![]);
        let out = s.tick(20);
        a.recv(&out);
        b.recv(&out);
        assert_eq!(b.objects.get(&id).map(|w| w[word::HEADER]), Some(77));
        assert_eq!(b.objects[&id][word::STATE_AUTHORITY], a.player);
        assert_eq!(b.globals[2], 4);
        assert_eq!(b.globals[4], 0b11);
        // Join messages: b heard of a, then of itself; a of itself, then of b.
        assert_eq!(b.joined, vec![(a.player, 1), (b.player, 1)]);
        assert_eq!(a.joined, vec![(a.player, 1), (b.player, 1)]);
        // The internal state object has both players' actors.
        let st = &b.objects[&INTERNAL_STATE];
        assert_eq!(st[word::HEADER + 4..word::HEADER + 6], [2, 3]);

        // An update reaches b; b can't change a's object.
        let mut o2 = o.clone();
        o2[word::HEADER] = 78;
        a.send(&mut s, 30, &[(id, o2, false)], &[], vec![]);
        let mut forged = o.clone();
        forged[word::HEADER] = 1;
        b.send(&mut s, 31, &[(id, forged, false)], &[], vec![]);
        let out = s.tick(40);
        b.recv(&out);
        assert_eq!(b.objects[&id][word::HEADER], 78);

        // a leaves: its object goes (DestroyWhenStateAuthorityLeaves), b hears it left.
        a.send(&mut s, 50, &[], &[], vec![]);
        s.packet(a.actor, &[packet::COMMAND, packet::DISCONNECT, 3], 51, 1);
        let out = s.tick(60);
        b.recv(&out);
        assert!(b.destroyed.contains(&id));
        assert!(!b.objects.contains_key(&id));
        assert_eq!(b.joined.last(), Some(&(1, 0)));
        assert_eq!(b.globals[4], 0b10);
    }

    #[test]
    fn lost_packets_are_resent_and_rpcs_routed() {
        let mut s = Server::new(30, 4);
        let (mut a, mut b, mut c) = (Client::new(1), Client::new(2), Client::new(3));
        a.connect(&mut s, 0);
        b.connect(&mut s, 0);
        c.connect(&mut s, 0);
        let id = a.counter << 19 | 1;
        a.send(
            &mut s,
            1,
            &[(id, object(id, a.player, 30, 5, 0), true)],
            &[],
            vec![rpc(b"all", None), rpc(b"to c", Some(c.player))],
        );
        // The first state packet to b is lost: b never acknowledges it.
        let lost = s.tick(40);
        c.recv(&lost);
        a.recv(&lost);
        assert!(!b.objects.contains_key(&id));
        // b's next packet acknowledges a later sequence only, so the lost one is resent.
        let later = s.tick(80);
        let Some((_, p)) = later.iter().find(|(to, _)| *to == b.actor) else {
            panic!()
        };
        let h = Notify::read(p).unwrap();
        b.recv = h.seq;
        b.mask = 1;
        b.ack(&mut s, 81);
        let again = s.tick(120);
        b.recv(&again);
        assert_eq!(b.objects.get(&id).map(|w| w[word::HEADER]), Some(5));
        assert_eq!(b.rpcs, vec![b"all".to_vec()]);
        assert_eq!(c.rpcs, vec![b"all".to_vec(), b"to c".to_vec()]);
        assert!(a.rpcs.is_empty());
    }

    #[test]
    fn multiple_lost_packets_preserve_reliable_message_order() {
        let mut s = Server::new(30, 4);
        let (mut a, mut b) = (Client::new(1), Client::new(2));
        a.connect(&mut s, 0);
        b.connect(&mut s, 0);
        // Drain initial join notifications so the next two ticks carry only our RPCs.
        let init = s.tick(40);
        b.recv(&init);
        b.ack(&mut s, 41);

        // Two consecutive ticks with one reliable RPC each, both lost on the way to b.
        a.send(&mut s, 50, &[], &[], vec![rpc(b"first", None)]);
        let _lost1 = s.tick(80);
        a.send(&mut s, 90, &[], &[], vec![rpc(b"second", None)]);
        let _lost2 = s.tick(120);

        // b receives and acknowledges only the third tick, marking both earlier packets lost.
        let third = s.tick(160);
        let Some((_, p)) = third.iter().find(|(to, _)| *to == b.actor) else {
            panic!()
        };
        let h = Notify::read(p).unwrap();
        b.recv = h.seq;
        b.mask = 1;
        b.ack(&mut s, 161);

        let resent = s.tick(200);
        b.recv(&resent);
        assert_eq!(b.rpcs, vec![b"first".to_vec(), b"second".to_vec()]);
    }

    #[test]
    fn player_ref_rejects_overflowing_leb() {
        for bad in [i32::MAX as u32, u32::MAX] {
            let mut w = BitWriter::default();
            w.bool(true);
            w.leb(bad);
            assert_eq!(BitReader::new(&w.data).player(), None);
        }
    }

    #[test]
    fn authority_moves_on_request() {
        let mut s = Server::new(60, 4);
        let (mut a, mut b) = (Client::new(1), Client::new(2));
        a.connect(&mut s, 0);
        b.connect(&mut s, 0);
        let id = a.counter << 19 | 1;
        a.send(
            &mut s,
            1,
            &[(
                id,
                object(id, a.player, 30, 1, flags::ALLOW_STATE_AUTHORITY_OVERRIDE),
                true,
            )],
            &[],
            vec![],
        );
        s.tick(20);
        let mut req = Message::internal(msg::REQUEST_STATE_AUTHORITY, &[id as i32, 1], 3, None);
        req.flags |= msg::TARGET_SERVER;
        b.send(&mut s, 25, &[], &[], vec![req]);
        let out = s.tick(40);
        a.recv(&out);
        assert_eq!(a.objects[&id][word::STATE_AUTHORITY], b.player);
        // Now b's updates count and a's don't.
        b.send(
            &mut s,
            45,
            &[(id, object(id, b.player, 30, 9, 0x10), false)],
            &[],
            vec![],
        );
        a.send(
            &mut s,
            46,
            &[(id, object(id, a.player, 30, 2, 0x10), false)],
            &[],
            vec![],
        );
        let out = s.tick(60);
        a.recv(&out);
        assert_eq!(a.objects[&id][word::HEADER], 9);
    }

    #[test]
    fn big_states_go_in_fragments() {
        let mut s = Server::new(60, 2);
        let (mut a, mut b) = (Client::new(1), Client::new(2));
        a.connect(&mut s, 0);
        b.connect(&mut s, 0);
        let objects: Vec<(u32, Vec<i32>, bool)> = (1..40)
            .map(|i| {
                let id = a.counter << 19 | i;
                let mut o = object(id, a.player, 60, 0, 0);
                for (k, v) in o.iter_mut().enumerate().skip(word::HEADER) {
                    *v = 1000 + (i as i32) * 7 + k as i32;
                }
                (id, o, true)
            })
            .collect();
        // Big enough that a's own packet is fragmented too.
        a.send(&mut s, 1, &objects, &[], vec![]);
        let out = s.tick(20);
        assert!(out.iter().filter(|(to, _)| *to == b.actor).count() > 1);
        b.recv(&out);
        // A packet carries at most 4 KB of objects; the rest follow on the next ticks.
        for t in 1..6 {
            b.ack(&mut s, 20 + t * 20);
            let out = s.tick(30 + t * 20);
            b.recv(&out);
        }
        for (id, w, _) in &objects {
            assert_eq!(
                b.objects.get(id).map(|o| o[word::HEADER]),
                Some(w[word::HEADER])
            );
        }
    }

    #[test]
    fn truncated_shared_wire_inputs_return_none_without_panicking() {
        assert_eq!(Notify::read(&[]), None);
        assert_eq!(Notify::read(&[0u8; packet::HEADER - 1]), None);

        let short_msg = Message {
            bits: 24,
            tick: 0,
            source: 0,
            target: 0,
            flags: msg::INTERNAL,
            seq: 0,
            data: vec![1, 2, 3],
        };
        assert_eq!(short_msg.internal_kind(), None);
        assert_eq!(short_msg.i32_at(0), None);
        assert_eq!(short_msg.i32_at(usize::MAX), None);

        let mut bw = BitWriter::default();
        bw.bits(0b1011, 4);
        truncate(&mut bw, 128);
        assert_eq!(bw.bit_len(), 4);
    }

    #[test]
    fn multiple_lost_packets_preserve_earliest_object_reset_tick() {
        let mut s = Server::new(30, 4);
        let (mut a, mut b) = (Client::new(1), Client::new(2));
        a.connect(&mut s, 0);
        b.connect(&mut s, 0);
        let init = s.tick(40);
        b.recv(&init);
        b.ack(&mut s, 41);

        // Tick 1: create object with two distinct words set. Lost on the way to b.
        let id = a.counter << 19 | 7;
        let mut o1 = object(id, a.player, 30, 111, 0);
        o1[word::HEADER + 1] = 222;
        a.send(&mut s, 50, &[(id, o1.clone(), true)], &[], vec![]);
        let _lost1 = s.tick(80);

        // Tick 2: update only the second word. Also lost on the way to b.
        let mut o2 = o1;
        o2[word::HEADER + 1] = 333;
        a.send(&mut s, 90, &[(id, o2, false)], &[], vec![]);
        let _lost2 = s.tick(120);

        // Tick 3: b receives and acks only the third packet, marking both earlier ones lost.
        let third = s.tick(160);
        let Some((_, p)) = third.iter().find(|(to, _)| *to == b.actor) else {
            panic!()
        };
        let h = Notify::read(p).unwrap();
        b.recv = h.seq;
        b.mask = 1;
        b.ack(&mut s, 161);

        // Tick 4: b must receive both the initial word (111) and the updated word (333).
        let resent = s.tick(200);
        b.recv(&resent);
        let got = b.objects.get(&id).expect("object resent after double loss");
        assert_eq!(got[word::HEADER], 111);
        assert_eq!(got[word::HEADER + 1], 333);
    }

    #[test]
    fn restarted_session_clamps_surviving_object_change_ticks() {
        let mut s = Server::new(60, 4);
        let mut a = Client::new(1);
        a.connect(&mut s, 0);
        // Advance well past tick 1 so surviving objects record high change ticks.
        let _ = s.tick(2000);
        let id = a.counter << 19 | 5;
        a.send(
            &mut s,
            2005,
            &[(id, object(id, a.player, 30, 42, 0), true)],
            &[],
            vec![],
        );
        let _ = s.tick(2020);
        assert!(s.objects[&id].changed[word::HEADER] > 1);

        // All players leave; session clock resets when a new player joins later.
        s.left(a.actor);
        let mut b = Client::new(2);
        b.connect(&mut s, 5000);
        assert!(
            s.objects[&id].changed.iter().all(|&t| t <= 1),
            "surviving object change ticks should be clamped to 1 on session restart"
        );
    }

    #[test]
    fn master_client_player_ref_roundtrip_and_routing() {
        let mut w = BitWriter::default();
        w.player(-1);
        w.player(0);
        w.player(3);
        let mut r = BitReader::new(&w.data);
        assert_eq!(r.player(), Some(-1));
        assert_eq!(r.player(), Some(0));
        assert_eq!(r.player(), Some(3));

        let mut s = Server::new(30, 4);
        let (mut a, mut b) = (Client::new(1), Client::new(2));
        a.connect(&mut s, 0);
        b.connect(&mut s, 0);
        let init = s.tick(40);
        a.recv(&init);
        b.recv(&init);
        a.ack(&mut s, 41);
        b.ack(&mut s, 41);

        // b sends RPC targeted to MasterClient (-1) -> resolves to a (actor 1).
        let to_master = rpc(b"to_master", Some(-1));
        // a sends broadcast RPC with ALLOW_ROUNDTRIP -> reaches both a and b.
        let mut rt = rpc(b"roundtrip", None);
        rt.flags |= msg::ALLOW_ROUNDTRIP;
        // Non-internal TARGET_SERVER is dropped.
        let mut to_srv = rpc(b"srv", None);
        to_srv.flags |= msg::TARGET_SERVER;

        b.send(&mut s, 50, &[], &[], vec![to_master, to_srv]);
        a.send(&mut s, 51, &[], &[], vec![rt]);
        let out = s.tick(80);
        a.recv(&out);
        b.recv(&out);
        assert_eq!(a.rpcs, vec![b"to_master".to_vec(), b"roundtrip".to_vec()]);
        assert_eq!(b.rpcs, vec![b"roundtrip".to_vec()]);
    }

    #[test]
    fn owner_echo_suppressed_and_cursor_prevents_starvation() {
        let mut s = Server::new(60, 2);
        let (mut a, mut b) = (Client::new(1), Client::new(2));
        a.connect(&mut s, 0);
        b.connect(&mut s, 0);
        let init = s.tick(20);
        a.recv(&init);
        b.recv(&init);
        a.ack(&mut s, 21);
        b.ack(&mut s, 21);

        // a creates an object and mutates it: server must not echo its own updates back to a.
        let id = a.counter << 19 | 10;
        let o1 = object(id, a.player, 30, 100, 0);
        a.send(&mut s, 30, &[(id, o1.clone(), true)], &[], vec![]);
        let out1 = s.tick(40);
        b.recv(&out1);
        assert_eq!(b.objects[&id][word::HEADER], 100);
        // Tamper a's local copy so any echoed update from server would overwrite it.
        a.objects.get_mut(&id).unwrap()[word::HEADER] = 999;
        a.recv(&out1);
        assert_eq!(
            a.objects[&id][word::HEADER],
            999,
            "creator must not receive echoed create"
        );
        a.ack(&mut s, 41);
        b.ack(&mut s, 41);
        let mut o2 = o1;
        o2[word::HEADER] = 200;
        a.send(&mut s, 45, &[(id, o2, false)], &[], vec![]);
        let out2 = s.tick(60);
        a.recv(&out2);
        b.recv(&out2);
        assert_eq!(
            a.objects[&id][word::HEADER],
            999,
            "owner must not receive its own mutations echoed back"
        );
        assert_eq!(b.objects[&id][word::HEADER], 200);
        b.ack(&mut s, 61);

        // Many mutating objects exceeding OBJECT_BITS per tick: rotating cursor delivers all of them.
        let ids: Vec<u32> = (100..260).map(|n| a.counter << 19 | n).collect();
        for (idx, &oid) in ids.iter().enumerate() {
            let mut o = object(oid, a.player, 60, 1000 + idx as i32, 0);
            for (k, v) in o.iter_mut().enumerate().skip(word::HEADER + 1) {
                *v = (idx as i32) * 31 + k as i32;
            }
            a.send(&mut s, 70, &[(oid, o, true)], &[], vec![]);
        }
        let mut now = 80;
        for _ in 0..20 {
            let out = s.tick(now);
            b.recv(&out);
            b.ack(&mut s, now + 1);
            now += 20;
        }
        assert!(
            ids.iter().all(|oid| b.objects.contains_key(oid)),
            "rotating cursor must deliver all objects without starving higher IDs"
        );
    }

    #[test]
    fn notify_accepts_out_of_order_preserves_fragments_and_eviction_requeues() {
        let mut s = Server::new(30, 4);
        let (mut a, mut b) = (Client::new(1), Client::new(2));
        a.connect(&mut s, 0);
        b.connect(&mut s, 0);
        let init = s.tick(40);
        b.recv(&init);
        b.ack(&mut s, 41);

        // Build two packets from a: seq1 (rpc "first") and seq2 (rpc "second").
        // Deliver seq2 before seq1 (out-of-order within 64-bit recv_mask).
        let pkts1 = a.packets(&[], &[], vec![rpc(b"first", None)]);
        let pkts2 = a.packets(&[], &[], vec![rpc(b"second", None)]);
        assert_eq!(pkts1.len(), 1);
        assert_eq!(pkts2.len(), 1);
        s.packet(a.actor, &pkts2[0], 50, 1);
        s.packet(a.actor, &pkts1[0], 51, 1);
        let out = s.tick(80);
        b.recv(&out);
        assert_eq!(b.rpcs, vec![b"first".to_vec(), b"second".to_vec()]);

        // Unrelated unfragmented packet must not wipe in-progress fragments.
        let big_objs: Vec<(u32, Vec<i32>, bool)> = (1..12)
            .map(|i| {
                let id = a.counter << 19 | (100 + i);
                let mut o = object(id, a.player, 60, 0, 0);
                for (k, v) in o.iter_mut().enumerate().skip(word::HEADER) {
                    *v = 2000 + (i as i32) * 13 + k as i32;
                }
                (id, o, true)
            })
            .collect();
        let frag_pkts = a.packets(&big_objs, &[], vec![]);
        assert!(frag_pkts.len() >= 2, "expected fragmented packet");
        let unfrag_pkts = a.packets(&[], &[], vec![rpc(b"interleaved", None)]);
        assert_eq!(unfrag_pkts.len(), 1);
        // Send fragment 1, then an unrelated unfragmented packet, then remaining fragments.
        s.packet(a.actor, &frag_pkts[0], 90, 1);
        s.packet(a.actor, &unfrag_pkts[0], 91, 1);
        for p in &frag_pkts[1..] {
            s.packet(a.actor, p, 92, 1);
        }
        assert!(
            s.objects.contains_key(&(a.counter << 19 | 101)),
            "in-progress fragments must survive interleaved unfragmented packet"
        );

        // Window eviction past 1024 re-queues reliable messages instead of dropping them.
        let mut msg = rpc(b"evicted", None);
        msg.seq = 999;
        let c = s.conns.get_mut(&b.actor).unwrap();
        c.window.clear();
        c.out.clear();
        c.window.push_back(Envelope {
            seq: 1,
            objects: Vec::new(),
            destroys: Vec::new(),
            messages: vec![msg.clone()],
            globals: None,
            reliable: None,
        });
        for i in 2..=1024u16 {
            c.window.push_back(Envelope {
                seq: i,
                objects: Vec::new(),
                destroys: Vec::new(),
                messages: Vec::new(),
                globals: None,
                reliable: None,
            });
        }
        let mut dummy_out = Out::new();
        s.send_notify(
            b.actor,
            &[0],
            Envelope {
                seq: 0,
                objects: Vec::new(),
                destroys: Vec::new(),
                messages: Vec::new(),
                globals: None,
                reliable: None,
            },
            &mut dummy_out,
        );
        assert_eq!(s.conns[&b.actor].out.front(), Some(&msg));
    }

    #[test]
    fn bitstream_bounds_scene_load_master_and_timing_parity() {
        let mut s = Server::new(60, 4);
        let (mut a, mut b) = (Client::new(1), Client::new(2));
        a.connect(&mut s, 0);
        b.connect(&mut s, 0);

        // Oversized tick count (> 1024) returns None instead of clamping/desyncing.
        let mut bad_ticks = BitWriter::default();
        bad_ticks.u32(1025);
        assert_eq!(
            s.state(a.actor, &mut BitReader::new(&bad_ticks.data), 20),
            None
        );

        // Oversized destroy count (> 4096) returns None instead of clamping/desyncing.
        let mut bad_destroys = BitWriter::default();
        bad_destroys.u32(0);
        bad_destroys.u8(0);
        bad_destroys.bool(true);
        bad_destroys.varlen(4097, 8);
        assert_eq!(
            s.state(a.actor, &mut BitReader::new(&bad_destroys.data), 20),
            None
        );

        // Non-master SCENE_LOAD is ignored; master SCENE_LOAD updates globals[0].
        let mut scene_msg = Message::internal(msg::SCENE_LOAD, &[7], 1, None);
        scene_msg.flags |= msg::TARGET_SERVER;
        b.send(&mut s, 25, &[], &[], vec![scene_msg.clone()]);
        assert_eq!(s.globals[0], 0);
        a.send(&mut s, 26, &[], &[], vec![scene_msg]);
        assert_eq!(s.globals[0], 7);

        // Timing: backward tick jump > 8 resets input_tick, and > 500ms stall is ignored.
        let make_tick_state = |t: u64| {
            let mut w = BitWriter::default();
            w.u32(1);
            w.varlen(t, 8);
            w.u8(0);
            w.bool(false);
            w.bool(false);
            w.data
        };
        assert!(
            s.state(a.actor, &mut BitReader::new(&make_tick_state(40)), 1000)
                .is_some()
        );
        assert_eq!(s.conns[&a.actor].input_tick, 40);
        // 1200ms stall should not start packet_interval.
        assert!(
            s.state(a.actor, &mut BitReader::new(&make_tick_state(41)), 2200)
                .is_some()
        );
        assert!(!s.conns[&a.actor].packet_interval.started);
        // Backward jump from 41 -> 20 (> 8) resets input_tick.
        assert!(
            s.state(a.actor, &mut BitReader::new(&make_tick_state(20)), 2250)
                .is_some()
        );
        assert_eq!(s.conns[&a.actor].input_tick, 20);
        assert!((s.conns[&a.actor].packet_interval.val - 0.050).abs() < 1e-6);
    }
}
