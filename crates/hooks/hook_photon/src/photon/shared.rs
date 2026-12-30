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

pub(super) use std::collections::{BTreeMap, HashMap, VecDeque};

pub(super) use super::fusion::{BitReader, BitWriter};

mod v2;
pub mod v21;
pub use v2::resolve_rates;

/// Iterates reserved objects (`..=reserved_max`) first, then dynamic objects starting after
/// `cursor` and wrapping back through `cursor`, avoiding starvation on large object tables.
pub(super) fn rotating_objects<V>(
    objects: &BTreeMap<u32, V>,
    reserved_max: u32,
    cursor: u32,
) -> impl Iterator<Item = (&u32, &V)> {
    use std::ops::Bound;
    let cursor = cursor.max(reserved_max);
    let reserved = objects.range(..=reserved_max);
    let tail = objects.range((Bound::Excluded(cursor), Bound::Unbounded));
    let head = (cursor > reserved_max)
        .then(|| objects.range((Bound::Excluded(reserved_max), Bound::Included(cursor))));
    reserved.chain(tail).chain(head.into_iter().flatten())
}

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
            if i == 4 && b > 0x0f {
                return None;
            }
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
    #[cfg_attr(
        all(not(test), not(feature = "test-util")),
        expect(dead_code, reason = "test helper")
    )]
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

pub(super) fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

pub(super) fn unzigzag(v: u64) -> i64 {
    (v >> 1) as i64 ^ -((v & 1) as i64)
}

/// `NetSequencer.Distance` for 16-bit sequences.
pub(super) fn distance(from: u16, to: u16) -> i32 {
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
pub(super) struct Notify {
    kind: u8,
    fragment: u8,
    seq: u16,
    ack: u16,
    mask: u64,
}

impl Notify {
    fn read(b: &[u8]) -> Option<Notify> {
        let (&[kind, fragment, s0, s1, a0, a1], rest) = b.split_first_chunk::<6>()?;
        let mask: [u8; 8] = rest.get(..8)?.try_into().ok()?;
        Some(Notify {
            kind,
            fragment,
            seq: u16::from_le_bytes([s0, s1]),
            ack: u16::from_le_bytes([a0, a1]),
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
pub(super) const INTERNAL_STATE: u32 = 1;
/// Objects written per packet stop past this (PacketSizeLimitInBits).
pub(super) const OBJECT_BITS: usize = 32768;
/// Messages stop past this many bits in a packet.
pub(super) const MESSAGE_BITS: usize = 9088;
pub(super) const TIMEOUT_MS: i64 = 10_000;
/// Limits on what clients may have this server keep: an object's size in words, and a
/// room's objects and their words in all (far past what a packet can carry updates for).
pub(super) const OBJECT_WORDS: usize = 1 << 16;
pub(super) const ROOM_OBJECTS: usize = 8192;
pub(super) const ROOM_WORDS: usize = 1 << 21;
/// A notify packet's fragments are numbered in 7 bits: one needing more isn't sent
/// (its numbers would wrap), and a client's is put together from no more than this.
pub(super) const FRAGMENTS_MAX: usize = 127;
/// Reliable messages a client may send ahead of the one it still owes.
pub(super) const AHEAD_MAX: u64 = 1024;
/// Messages waiting to go to one client: past this, unreliable ones go first, then
/// the newest is dropped (a client this far behind has stopped reading).
pub(super) const OUT_MAX: usize = 4096;

pub(super) struct Object {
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
        if let (Some(word), Some(changed)) = (self.words.get_mut(i), self.changed.get_mut(i))
            && *word != v
        {
            *word = v;
            *changed = tick;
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
pub(super) struct Message {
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
        let mut data = Vec::with_capacity(4 + body.len() * 4);
        data.extend_from_slice(&kind.to_le_bytes());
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

mod conn;
mod handlers;
#[cfg(test)]
mod test_client;
#[cfg(test)]
mod tests;

pub(super) use conn::{Conn, Ema, Envelope, RoomCore, Sent};
pub use conn::{Out, Server};
pub(super) use handlers::accepted;
