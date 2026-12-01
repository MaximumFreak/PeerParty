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

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use super::{Ema, Out, accepted, distance, unzigzag, zigzag};

mod wire {
    pub const V2: u8 = 250;
    pub const COMMAND: u8 = 1;
    pub const CONNECT: u8 = 1;
    pub const REFUSED: u8 = 3;
    pub const DISCONNECT: u8 = 4;
    pub const SERVER_FULL: u8 = 2;
    pub const DISCONNECT_REQUESTED: u8 = 3;
    pub const NOTIFY_DATA: u8 = 2;
    pub const NOTIFY_ACKS: u8 = 4;
    pub const LAST_FRAG: u8 = 0x80;
    pub const HEADER: usize = 32;
    /// Channel.MtuData: payload bytes per packet.
    pub const MTU_DATA: usize = 1104;
    pub const GAME: u8 = 1;
    pub const STREAMING: u8 = 2;
    pub const GAME_RELIABLE: u8 = 3;
    /// Sequences this far apart are a protocol error to Fusion.
    pub const SEQUENCE_SPAN: i32 = 1024;
}

/// SimulationMessageHeaderFlags.
mod mflag {
    pub const INTERNAL: u8 = 1;
    pub const RELIABLE_DATA: u8 = 4;
    pub const ALLOW_ROUNDTRIP: u8 = 8;
    pub const RELIABLE: u8 = 0x10;
    pub const TICK_ALIGNED: u8 = 0x20;
    pub const HAS_TARGET_OBJECT: u8 = 0x40;
    pub const HAS_TARGET_PLAYER: u8 = 0x80;
}

/// Object words.
mod w {
    pub const ID: usize = 0;
    pub const COUNTS: usize = 1;
    pub const TYPE: usize = 2;
    pub const FLAGS: usize = 6;
    /// Words before this are fixed at creation.
    pub const READ_ONLY: usize = 7;
    pub const STATE_AUTHORITY: usize = 8;
    pub const PLAYER_FLAGS: usize = 9;
    pub const PLUGIN_VERSION: usize = 10;
    pub const HEADER: usize = 20;
    pub const POSITION: usize = 22;
    pub const ROTATION: usize = 25;
    pub const PLAIN: usize = 34;
    /// Where a struct object's data starts.
    pub const STRUCT_DATA: usize = 34;
}

/// NetworkObjectHeaderFlags.
mod f {
    pub const DESTROY_WHEN_STATE_AUTHORITY_LEAVES: i32 = 2;
    pub const ALLOW_STATE_AUTHORITY_OVERRIDE: i32 = 0x10;
    pub const STRUCT: i32 = 0x20;
    pub const AREA_OF_INTEREST: i32 = 0x100;
}

/// SimulationMessageInternalTypes.
mod internal {
    pub const SET_ALWAYS_INTERESTED: u32 = 3;
    pub const REQUEST_STATE_AUTHORITY: u32 = 4;
    pub const SET_PLAYER_OBJECT: u32 = 6;
    pub const SET_AREA_OF_INTEREST: u32 = 7;
    pub const SET_PRIORITY: u32 = 8;
    pub const TEST: u32 = 9;
}

/// RuntimeConfig's data words (SimulationRuntimeConfig).
mod rc {
    pub const TICK_RATES: usize = super::w::STRUCT_DATA;
    pub const SERVER_MODE: usize = TICK_RATES + 4;
    pub const PLAYER_MAX: usize = TICK_RATES + 5;
    pub const MASTER: usize = TICK_RATES + 6;
    pub const TOPOLOGY: usize = TICK_RATES + 8;
    pub const WORDS: usize = 9;
}

const RUNTIME_CONFIG: u32 = 1;
const SCENE_INFO: u32 = 3;
const PHYSICS_INFO: u32 = 4;
const SCENE_INFO_WORDS: usize = 13;
const PHYSICS_INFO_WORDS: usize = 10;
/// Ids up to here are Fusion's reserved ones; the server numbers its own after them, far
/// below clients' (their connection counter << 19).
const MAX_RESERVED_ID: u32 = 1023;
/// PlayerRefs: the master client, nobody, and (as this server keeps it) no target.
const MASTER_CLIENT: i32 = -1;
const NONE: i32 = 0;
const INVALID: i32 = -2;
/// PlayerData structs: NetworkObjectTypeId struct 1, and three words.
const PLAYER_DATA_TYPE: (i32, i32) = (1, 2);
const PLAYER_DATA_WORDS: usize = 3;
const SERVER_MODE_SERVER: i32 = 1;
const TOPOLOGY_SHARED: i32 = 2;
const TIMEOUT_MS: i64 = 10_000;
/// NetworkObjectHeader.WordCount is a short.
const OBJECT_WORDS: usize = 1 << 15;
const ROOM_OBJECTS: usize = 8192;
const ROOM_WORDS: usize = 1 << 21;
/// Reliable messages a client may send ahead of the one it still owes.
const AHEAD_MAX: u64 = 1024;
/// Messages waiting for one client: past this, unreliable ones go, then new ones.
const OUT_MAX: usize = 4096;
/// A packet's messages and objects stop past these (the rest go next tick).
const MESSAGE_BYTES: usize = 4096;
const OBJECT_BYTES: usize = 8192;
/// What a client may have this server hold for it: fragments of one group, and bytes
/// waiting per channel.
const GROUP_FRAGMENTS_MAX: u32 = 1024;
const RECV_BYTES_MAX: usize = 2 << 20;
/// Streaming bytes queued for one client, and Streaming packets sent per tick.
const STREAM_BYTES_MAX: usize = 8 << 20;
const STREAM_PER_TICK: usize = 64;
/// Packets in flight to one client before this server waits for its acks.
const WINDOW_LIMIT: usize = 960;

// ------------------------------------------------------------------ wire

/// The V2 header.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Header {
    kind: u8,
    channel: u8,
    seq: u16,
    ack: u16,
    mask: u64,
    group: u32,
    index: u32,
}

impl Header {
    fn read(b: &[u8]) -> Option<Header> {
        if b.len() < wire::HEADER || b[0] != wire::V2 {
            return None;
        }
        let u32_at = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        Some(Header {
            kind: b[1],
            channel: b[2],
            seq: u16::from_le_bytes([b[4], b[5]]),
            ack: u16::from_le_bytes([b[6], b[7]]),
            mask: u64::from_le_bytes(b[8..16].try_into().unwrap()),
            group: u32_at(16),
            index: u32_at(20),
        })
    }
    fn bytes(&self) -> [u8; wire::HEADER] {
        let mut h = [0u8; wire::HEADER];
        h[0] = wire::V2;
        h[1] = self.kind;
        h[2] = self.channel;
        h[4..6].copy_from_slice(&self.seq.to_le_bytes());
        h[6..8].copy_from_slice(&self.ack.to_le_bytes());
        h[8..16].copy_from_slice(&self.mask.to_le_bytes());
        h[16..20].copy_from_slice(&self.group.to_le_bytes());
        h[20..24].copy_from_slice(&self.index.to_le_bytes());
        h
    }
    fn last(&self) -> bool {
        self.kind & wire::LAST_FRAG != 0
    }
}

/// Fusion's ReadBuffer.
struct Rd<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Rd<'a> {
        Rd { b, at: 0 }
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.at).copied()
    }
    fn u8(&mut self) -> Option<u8> {
        let v = self.peek()?;
        self.at += 1;
        Some(v)
    }
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let s = self.b.get(self.at..end)?;
        self.at = end;
        Some(s)
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }
    /// ULongVar.
    fn uvar(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for i in 0..10 {
            let b = self.u8()?;
            v |= u64::from(b & 0x7f) << (7 * i);
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    /// IntVar: a zigzagged LongVar, cut to 32 bits.
    fn ivar(&mut self) -> Option<i32> {
        self.uvar().map(|v| unzigzag(v) as i32)
    }
    /// A valid PlayerRef's raw value.
    fn player(&mut self) -> Option<i32> {
        let v = self.uvar()? as u32;
        let raw = v.wrapping_sub(2) as i32;
        (v != 0 && raw >= MASTER_CLIENT).then_some(raw)
    }
}

fn put_uvar(w: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            w.push(b);
            return;
        }
        w.push(b | 0x80);
    }
}

fn put_ivar(w: &mut Vec<u8>, v: i32) {
    put_uvar(w, zigzag(i64::from(v)));
}

fn put_player(w: &mut Vec<u8>, raw: i32) {
    put_uvar(w, if raw < MASTER_CLIENT { 0 } else { u64::from((raw as u32).wrapping_add(2)) });
}

/// FloatUtils.Compress(v, 256): 1/256 s rounded half away from zero, zigzagged.
///
/// Fusion 2.1 writes this zigzagged `i32` through `WriteInt32VarLength` (`put_ivar`),
/// and the client decodes it via `FloatUtils.Decompress(r.ReadInt32VarLength(), 256)`.
/// Both zigzag layers are required: passing a raw negative `i32` to `put_ivar` makes
/// `FloatUtils.Decompress` treat the negative `int` as `uint` and produce ~±8.39M seconds.
fn compress(v: f64) -> i32 {
    let x = (v * 256.0) as f32;
    let r = (x + if x.is_sign_negative() { -0.5 } else { 0.5 }) as i32;
    (r << 1) ^ (r >> 31)
}

/// A simulation message.
#[derive(Clone, Debug, PartialEq)]
struct Msg {
    flags: u8,
    source: i32,
    /// INVALID without HasTargetPlayer.
    target: i32,
    kind: u32,
    object: (u32, i32),
    key: [i32; 4],
    tick: i32,
    seq: u64,
    payload: Vec<u8>,
}

impl Msg {
    fn read(r: &mut Rd) -> Option<Msg> {
        let flags = r.u8()?;
        let len = usize::try_from(r.ivar()?).ok()?;
        let source = r.player()?;
        let target = if flags & mflag::HAS_TARGET_PLAYER != 0 { r.player()? } else { INVALID };
        let (mut kind, mut object, mut key) = (0, (0, 0), [0; 4]);
        if flags & mflag::RELIABLE_DATA != 0 {
            for k in key.iter_mut() {
                *k = r.i32()?;
            }
        } else {
            kind = r.u32()?;
            if flags & mflag::HAS_TARGET_OBJECT != 0 {
                object = (r.uvar()? as u32, r.ivar()?);
            }
        }
        let tick = if flags & mflag::TICK_ALIGNED != 0 { r.ivar()? } else { 0 };
        let seq = if flags & mflag::RELIABLE != 0 { r.uvar()? } else { 0 };
        let payload = r.bytes(len)?.to_vec();
        Some(Msg { flags, source, target, kind, object, key, tick, seq, payload })
    }

    fn write(&self, w: &mut Vec<u8>) {
        w.push(self.flags);
        put_ivar(w, self.payload.len() as i32);
        put_player(w, self.source);
        if self.flags & mflag::HAS_TARGET_PLAYER != 0 {
            put_player(w, self.target);
        }
        if self.flags & mflag::RELIABLE_DATA != 0 {
            for k in self.key {
                w.extend_from_slice(&k.to_le_bytes());
            }
        } else {
            w.extend_from_slice(&self.kind.to_le_bytes());
            if self.flags & mflag::HAS_TARGET_OBJECT != 0 {
                put_uvar(w, u64::from(self.object.0));
                put_ivar(w, self.object.1);
            }
        }
        if self.flags & mflag::TICK_ALIGNED != 0 {
            put_ivar(w, self.tick);
        }
        if self.flags & mflag::RELIABLE != 0 {
            put_uvar(w, self.seq);
        }
        w.extend_from_slice(&self.payload);
    }

    fn reliable(&self) -> bool {
        self.flags & mflag::RELIABLE != 0
    }

    fn u32_at(&self, at: usize) -> Option<u32> {
        self.payload.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    }
}

/// One object update as StateReplicator reads it: Some(None) at the list's end, None when
/// it doesn't parse. Client packets carry the object's plugin version after its id.
type Words = Vec<(usize, i32)>;

fn read_object(r: &mut Rd, plugin_version: bool) -> Option<Option<(u32, Words)>> {
    let id = r.uvar()? as u32;
    if id == 0 {
        return Some(None);
    }
    if plugin_version {
        r.uvar()?;
    }
    let mut words = Vec::new();
    let mut at = 0usize;
    loop {
        let step = r.uvar()? as u32 as i32;
        if step <= 0 {
            return (step == 0).then_some(Some((id, words)));
        }
        at = at.checked_add(step as usize).filter(|a| *a < OBJECT_WORDS)?;
        if at == w::POSITION {
            for k in 0..3 {
                words.push((at + k, r.ivar()?));
            }
        } else if at == w::ROTATION {
            words.push((at, r.u32()? as i32));
        } else if at >= w::PLAIN {
            break;
        } else {
            words.push((at, r.ivar()?));
        }
    }
    loop {
        words.push((at, r.ivar()?));
        let step = r.uvar()? as u32 as i32;
        if step <= 0 {
            return (step == 0).then_some(Some((id, words)));
        }
        at = at.checked_add(step as usize).filter(|a| *a < OBJECT_WORDS)?;
    }
}

// ------------------------------------------------------------------ objects and connections

struct Obj {
    words: Vec<i32>,
    /// The server tick each word last changed at (0 = never).
    changed: Vec<i32>,
    /// When the state authority last moved: its new holder gets what changed until then.
    authority_tick: i32,
}

impl Obj {
    /// An object whose set words changed at `tick`.
    fn new(words: Vec<i32>, tick: i32) -> Obj {
        let changed = words.iter().map(|v| if *v != 0 { tick } else { 0 }).collect();
        Obj { words, changed, authority_tick: tick }
    }
    /// A struct object of the server's: `data` words from STRUCT_DATA.
    fn structure(id: u32, data: usize, ty: (i32, i32), authority: i32, tick: i32) -> Obj {
        let n = w::STRUCT_DATA + data;
        let mut words = vec![0; n];
        words[w::ID] = id as i32;
        words[w::COUNTS] = n as i32;
        words[w::TYPE] = ty.0;
        words[w::TYPE + 1] = ty.1;
        words[w::FLAGS] = f::STRUCT;
        words[w::STATE_AUTHORITY] = authority;
        Obj::new(words, tick)
    }
    fn authority(&self) -> i32 {
        self.words[w::STATE_AUTHORITY]
    }
    fn flags(&self) -> i32 {
        self.words[w::FLAGS]
    }
    fn set(&mut self, i: usize, v: i32, tick: i32) {
        if i < self.words.len() && self.words[i] != v {
            self.words[i] = v;
            self.changed[i] = tick;
        }
    }
    fn set_authority(&mut self, raw: i32, tick: i32) {
        self.set(w::STATE_AUTHORITY, raw, tick);
        self.authority_tick = tick;
    }
}

/// Whether `raw` may write an object whose state authority is `authority`.
fn may_write(authority: i32, raw: i32, master_raw: i32) -> bool {
    authority == raw || (authority == MASTER_CLIENT && raw == master_raw && raw != NONE)
}

/// Writes an object update for a client: the words changed after `since` (the state
/// authority's own words left out); false (and nothing written) when there are none.
fn write_object(b: &mut Vec<u8>, id: u32, o: &Obj, since: i32, owner: bool, create: bool) -> bool {
    let at = b.len();
    put_uvar(b, u64::from(id));
    let n = o.words.len();
    let mut p = 0usize;
    for i in 1..n {
        if matches!(i, w::PLUGIN_VERSION | 23 | 24 | 26 | 27 | 28) {
            continue;
        }
        if i == w::PLAYER_FLAGS {
            // Nobody is out of interest here.
            if create && o.flags() & f::AREA_OF_INTEREST != 0 {
                put_uvar(b, (i - p) as u64);
                put_ivar(b, 1);
                p = i;
            }
            continue;
        }
        let changed = if i == w::POSITION { o.changed[i..(i + 3).min(n)].iter().copied().max().unwrap_or(0) } else { o.changed[i] };
        if changed <= since {
            continue;
        }
        if owner && !create && i != w::STATE_AUTHORITY && (i < w::HEADER || changed > o.authority_tick) {
            continue;
        }
        put_uvar(b, (i - p) as u64);
        if i == w::POSITION {
            for k in 0..3 {
                put_ivar(b, o.words.get(i + k).copied().unwrap_or(0));
            }
        } else if i == w::ROTATION {
            b.extend_from_slice(&(o.words[i] as u32).to_le_bytes());
        } else {
            put_ivar(b, o.words[i]);
        }
        p = i;
    }
    if p == 0 {
        b.truncate(at);
        return false;
    }
    put_uvar(b, 0);
    true
}

/// How far a client has an object: the tick last sent, and whether its create may still
/// be missing.
#[derive(Clone, Copy)]
struct SentObj {
    tick: i32,
    create: bool,
    create_in_flight: bool,
}

/// What one Game group carried, for when it's delivered or lost.
struct Envelope {
    objects: Vec<(u32, i32)>,
    destroys: Vec<u32>,
    messages: Vec<Msg>,
}

struct GameGroup {
    left: usize,
    env: Envelope,
}

/// A packet in flight; Streaming ones are kept whole to be sent again.
struct Flight {
    seq: u16,
    channel: u8,
    group: u32,
    packet: Vec<u8>,
}

/// One channel's incoming fragments.
#[derive(Default)]
struct RecvChannel {
    group: u32,
    queue: BTreeMap<(u32, u32), (bool, Vec<u8>)>,
    bytes: usize,
}

struct Conn {
    player: usize,
    local_id: u64,
    remote_id: u64,
    counter: u32,
    last_recv_ms: i64,
    // transport
    send_seq: u16,
    recv_seq: u16,
    recv_mask: u64,
    window: VecDeque<Flight>,
    game_group: u32,
    game_groups: HashMap<u32, GameGroup>,
    stream_group: u32,
    stream_out: VecDeque<Vec<u8>>,
    stream_resend: VecDeque<Vec<u8>>,
    recv: [RecvChannel; 3],
    // simulation
    objects: HashMap<u32, SentObj>,
    object_cursor: u32,
    destroys: Vec<u32>,
    out: VecDeque<Msg>,
    out_seq: u64,
    in_seq: u64,
    in_waiting: BTreeMap<u64, Msg>,
    input_tick: i32,
    input_offset: Ema,
    packet_interval: Ema,
    last_packet_ms: Option<i64>,
    player_data: u32,
}

impl Conn {
    fn new(player: usize, local_id: u64, remote_id: u64, counter: u32, now: i64) -> Conn {
        Conn {
            player,
            local_id,
            remote_id,
            counter,
            last_recv_ms: now,
            send_seq: 0,
            recv_seq: 0,
            recv_mask: 0,
            window: VecDeque::new(),
            game_group: 0,
            game_groups: HashMap::new(),
            stream_group: 0,
            stream_out: VecDeque::new(),
            stream_resend: VecDeque::new(),
            recv: Default::default(),
            objects: HashMap::new(),
            object_cursor: 0,
            destroys: Vec::new(),
            out: VecDeque::new(),
            out_seq: 0,
            in_seq: 0,
            in_waiting: BTreeMap::new(),
            input_tick: 0,
            input_offset: Ema::default(),
            packet_interval: Ema::default(),
            last_packet_ms: None,
            player_data: 0,
        }
    }

    fn raw(&self) -> i32 {
        self.player as i32 + 1
    }

    /// False when the message was dropped: the queue is full of reliable ones.
    fn queue(&mut self, mut m: Msg) -> bool {
        if self.out.len() >= OUT_MAX {
            self.out.retain(|q| q.reliable());
            if self.out.len() >= OUT_MAX {
                return false;
            }
        }
        if m.reliable() {
            self.out_seq += 1;
            m.seq = self.out_seq;
        } else {
            m.seq = 0;
        }
        self.out.push_back(m);
        true
    }

    /// `body` as one group's packets on `channel` (sequences and acks still to fill in).
    fn group(&mut self, channel: u8, body: &[u8]) -> (u32, Vec<Vec<u8>>) {
        let group = if channel == wire::GAME {
            self.game_group += 1;
            self.game_group
        } else {
            self.stream_group += 1;
            self.stream_group
        };
        let n = body.len().div_ceil(wire::MTU_DATA).max(1);
        let packets = (0..n)
            .map(|k| {
                let last = if k + 1 == n { wire::LAST_FRAG } else { 0 };
                let h = Header { kind: wire::NOTIFY_DATA | last, channel, group, index: k as u32, ..Header::default() };
                let mut p = h.bytes().to_vec();
                p.extend_from_slice(&body[(k * wire::MTU_DATA).min(body.len())..((k + 1) * wire::MTU_DATA).min(body.len())]);
                p
            })
            .collect();
        (group, packets)
    }

    /// Sends a packet: its sequence, and the acks of what this client sent.
    fn push(&mut self, actor: i32, mut p: Vec<u8>, out: &mut Out) {
        self.send_seq = self.send_seq.wrapping_add(1);
        p[4..6].copy_from_slice(&self.send_seq.to_le_bytes());
        p[6..8].copy_from_slice(&self.recv_seq.to_le_bytes());
        p[8..16].copy_from_slice(&self.recv_mask.to_le_bytes());
        let channel = p[2];
        let group = u32::from_le_bytes(p[16..20].try_into().unwrap());
        let packet = if channel == wire::STREAMING { p.clone() } else { Vec::new() };
        self.window.push_back(Flight { seq: self.send_seq, channel, group, packet });
        out.push((actor, p));
    }

    fn stream_bytes(&self) -> usize {
        self.stream_out.iter().chain(self.stream_resend.iter()).map(|p| p.len()).sum()
    }
}

fn disconnect(reason: u8) -> Vec<u8> {
    vec![wire::COMMAND, wire::DISCONNECT, reason, 0, 0, 0, 0, 0]
}
// ------------------------------------------------------------------ the server

/// One Fusion 2.1 Shared mode session's server.
pub struct Server {
    /// Resolved tick rates: client, client send, server, server send.
    rates: [u32; 4],
    players: usize,
    started_ms: Option<i64>,
    tick: i32,
    conns: HashMap<i32, Conn>,
    counter: u32,
    generation: u32,
    objects: BTreeMap<u32, Obj>,
    /// The room's master client (actor), as the last relayed packet gave it.
    master: i32,
    /// Player indices the plugin gave actors in their Join (clients take their PlayerRef
    /// from it, so their connection here must have the same one).
    reserved: HashMap<i32, usize>,
    next_id: u32,
    parse_failures: u32,
    unknown_packets: u32,
    /// The scene info as last logged.
    scene: Vec<i32>,
    /// (player, object) pairs whose refused writes were logged, once each.
    refused: HashSet<(i32, u32)>,
    last_status_ms: i64,
    pub log: Vec<String>,
}

impl Server {
    pub fn new(rates: [u32; 4], players: usize) -> Server {
        Server {
            rates: rates.map(|r| r.clamp(1, 1000)),
            players: players.clamp(1, 255),
            started_ms: None,
            tick: 0,
            conns: HashMap::new(),
            counter: 0,
            generation: 0x2f3a,
            objects: BTreeMap::new(),
            master: 0,
            reserved: HashMap::new(),
            next_id: MAX_RESERVED_ID + 1,
            parse_failures: 0,
            unknown_packets: 0,
            scene: Vec::new(),
            refused: HashSet::new(),
            last_status_ms: 0,
            log: Vec::new(),
        }
    }

    /// `actor`'s player index, as its Join was given it.
    pub fn reserve(&mut self, actor: i32, player: usize) {
        self.reserved.insert(actor, player);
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
        match self.started_ms {
            Some(s) if !self.conns.is_empty() => {
                let next_step = (self.tick - 1) / self.tick_step() + 1;
                s + (f64::from(next_step) * self.tick_ms()).ceil() as i64
            }
            _ => now + 250,
        }
    }

    /// A relayed packet from `actor`.
    pub fn packet(&mut self, actor: i32, data: &[u8], now: i64, master: i32) -> Out {
        let mut out = Out::new();
        self.master = master;
        match data.first().copied() {
            Some(wire::COMMAND) => self.command(actor, data, now, &mut out),
            Some(wire::V2) if self.conns.contains_key(&actor) => {
                self.conns.get_mut(&actor).unwrap().last_recv_ms = now;
                self.transport(actor, data, now, &mut out);
            }
            Some(_) if !self.conns.contains_key(&actor) => self.log_unknown(actor, "before Connect", data),
            Some(_) => self.log_unknown(actor, "unknown packet type", data),
            None => {}
        }
        out
    }

    /// An actor left the room.
    pub fn left(&mut self, actor: i32) {
        self.reserved.remove(&actor);
        self.drop_conn(actor);
    }

    fn log_unknown(&mut self, actor: i32, why: &str, data: &[u8]) {
        self.unknown_packets = self.unknown_packets.saturating_add(1);
        let n = self.unknown_packets;
        if n <= 8 || n.is_power_of_two() {
            let kind = data.first().copied().unwrap_or(0);
            let hex: Vec<String> = data.iter().take(64).map(|x| format!("{x:02x}")).collect();
            self.log.push(format!(
                "gap: photon Fusion 2.1 Shared packet from actor {actor} ({why}: type {kind:#04x}/{kind}, {} bytes; #{n}): {}{}",
                data.len(),
                hex.join(" "),
                if data.len() > 64 { " ..." } else { "" }
            ));
        }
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
                if self.conns.len() >= self.players {
                    self.log.push(format!("photon: Fusion 2.1 Shared session is full ({}); refusing actor {actor}", self.players));
                    out.push((actor, vec![wire::COMMAND, wire::REFUSED, wire::SERVER_FULL]));
                    return;
                }
                let remote = u64::from_le_bytes(data[8..16].try_into().unwrap());
                let used: HashSet<usize> = self.conns.values().map(|c| c.player).collect();
                let asked = self.reserved.get(&actor).copied();
                // Fusion 2.1's players start at 1 (its plugin never gives 0).
                let player = match asked.filter(|p| *p >= 1 && !used.contains(p)) {
                    Some(p) => p,
                    None => {
                        let p = (1..).find(|p| !used.contains(p) && !self.reserved.iter().any(|(a, r)| *a != actor && r == p)).unwrap();
                        if let Some(r) = asked {
                            self.log.push(format!("photon: Fusion 2.1 Shared: actor {actor}'s player {r} (from its Join) is taken; it gets {p}"));
                        }
                        p
                    }
                };
                self.counter += 1;
                self.generation = self.generation.wrapping_mul(1_103_515_245).wrapping_add(12345) | 1;
                let local_id = (player as u64) << 16 | u64::from(self.generation) << 32;
                out.push((actor, accepted(local_id, remote, self.counter)));
                self.conns.insert(actor, Conn::new(player, local_id, remote, self.counter, now));
                self.joined(actor, now);
            }
            Some(wire::DISCONNECT) => {
                let reason = data.get(2).copied().unwrap_or(0);
                self.log.push(format!("photon: Fusion 2.1 Shared actor {actor} disconnects (Fusion reason {reason})"));
                self.drop_conn(actor);
            }
            _ => self.log_unknown(actor, "unknown command", data),
        }
    }

    fn joined(&mut self, actor: i32, now: i64) {
        if self.started_ms.is_none() {
            self.started_ms = Some(now);
            self.tick = 1;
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
        let tick = self.tick + 1;
        if !self.objects.contains_key(&RUNTIME_CONFIG) {
            let mut c = Obj::structure(RUNTIME_CONFIG, rc::WORDS, (0, 0), NONE, tick);
            for (i, r) in self.rates.iter().enumerate() {
                c.set(rc::TICK_RATES + i, *r as i32, tick);
            }
            c.set(rc::SERVER_MODE, SERVER_MODE_SERVER, tick);
            c.set(rc::PLAYER_MAX, self.players as i32, tick);
            c.set(rc::TOPOLOGY, TOPOLOGY_SHARED, tick);
            self.objects.insert(RUNTIME_CONFIG, c);
            // Their state authority is the master client, whoever that is at the time.
            self.objects.insert(SCENE_INFO, Obj::structure(SCENE_INFO, SCENE_INFO_WORDS, (0, 0), MASTER_CLIENT, tick));
            self.objects.insert(PHYSICS_INFO, Obj::structure(PHYSICS_INFO, PHYSICS_INFO_WORDS, (0, 0), MASTER_CLIENT, tick));
            let r = self.rates;
            self.log.push(format!(
                "photon: Fusion 2.1 Shared: runtime config (tick rates client {} / send {}, server {} / send {}; {} players), scene info and physics info objects up",
                r[0], r[1], r[2], r[3], self.players
            ));
        }
        let mut id = self.next_id;
        while id <= MAX_RESERVED_ID || self.objects.contains_key(&id) {
            id = id.wrapping_add(1);
        }
        self.next_id = id.wrapping_add(1);
        let c = self.conns.get_mut(&actor).unwrap();
        c.player_data = id;
        let raw = c.raw();
        let mut o = Obj::structure(id, PLAYER_DATA_WORDS, PLAYER_DATA_TYPE, NONE, tick);
        o.set(w::STRUCT_DATA, raw, tick);
        o.set(w::STRUCT_DATA + 2, actor, tick);
        self.objects.insert(id, o);
        self.log.push(format!("photon: Fusion 2.1 Shared player {} is actor {actor} (player data object {id})", raw - 1));
        self.sync_master();
    }

    /// `actor`'s connection is gone (its Disconnect, a timeout, or it left the room).
    fn drop_conn(&mut self, actor: i32) {
        let Some(c) = self.conns.remove(&actor) else { return };
        let raw = c.raw();
        self.log.push(format!("photon: Fusion 2.1 Shared player {} (actor {actor}) left", c.player));
        let tick = self.tick + 1;
        let owned: Vec<u32> = self.objects.iter().filter(|(_, o)| o.authority() == raw).map(|(id, _)| *id).collect();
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
            self.started_ms = None;
        }
    }

    /// The master client's PlayerRef: the room's master; while that one isn't connected to
    /// Fusion, the one RuntimeConfig names if it still is, else the first player.
    fn master_raw(&self) -> i32 {
        if let Some(c) = self.conns.get(&self.master) {
            return c.raw();
        }
        let named = self.objects.get(&RUNTIME_CONFIG).map_or(NONE, |o| o.words[rc::MASTER]);
        if named > 0 && self.conns.values().any(|c| c.raw() == named) {
            return named;
        }
        self.conns.values().map(|c| c.raw()).min().unwrap_or(NONE)
    }

    /// RuntimeConfig's master client follows the room's; the new one takes over the master
    /// client's objects as they are.
    fn sync_master(&mut self) {
        let raw = self.master_raw();
        let tick = self.tick + 1;
        let master = self.master;
        let Some(o) = self.objects.get_mut(&RUNTIME_CONFIG) else { return };
        if o.words[rc::MASTER] == raw {
            return;
        }
        o.set(rc::MASTER, raw, tick);
        for o in self.objects.values_mut().filter(|o| o.authority() == MASTER_CLIENT) {
            o.authority_tick = tick;
        }
        let actor = self.conns.iter().find(|(_, c)| c.raw() == raw).map(|(a, _)| *a);
        let who = match actor {
            Some(a) if a == master => format!("player {} (actor {a}, the room's master)", raw - 1),
            Some(a) => format!("player {} (actor {a}; the room's master, actor {master}, isn't connected to Fusion)", raw - 1),
            None => "nobody (no player is connected)".into(),
        };
        self.log.push(format!("photon: Fusion 2.1 Shared: master client is {who}"));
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
        let c = self.conns.get_mut(&actor).unwrap();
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
        // Delivered already, or more than this server holds for a client: not taken (and not
        // acknowledged: a reliable one comes again).
        if h.group <= r.group || h.index >= GROUP_FRAGMENTS_MAX || r.bytes + body.len() > RECV_BYTES_MAX {
            return;
        }
        if d > 0 {
            c.recv_mask = if d >= 64 { 1 } else { (c.recv_mask << d) | 1 };
            c.recv_seq = h.seq;
        } else {
            c.recv_mask |= 1u64 << (-d) as u32;
        }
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
            let Some(c) = self.conns.get_mut(&actor) else { return };
            let r = &mut c.recv[ch];
            let Some(&(head, _)) = r.queue.keys().next() else { return };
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
                    let (_, d) = r.queue.remove(&(target, i)).unwrap();
                    r.bytes -= d.len();
                    body.extend_from_slice(&d);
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
            let dropped: Vec<(u32, u32)> = r.queue.range((target, 0)..(target + 1, 0)).map(|(k, _)| *k).collect();
            for k in dropped {
                if let Some((_, d)) = r.queue.remove(&k) {
                    r.bytes -= d.len();
                }
            }
        }
    }

    /// What a client acknowledged of what this server sent.
    fn acks(&mut self, actor: i32, h: Header) {
        let Some(c) = self.conns.get_mut(&actor) else { return };
        let mut delivered = Vec::new();
        let mut lost = Vec::new();
        while let Some(f) = c.window.front() {
            let d = distance(f.seq, h.ack);
            if d > 0 {
                break;
            }
            let f = c.window.pop_front().unwrap();
            let ok = -d < 64 && (h.mask >> -d) & 1 != 0;
            if f.channel == wire::STREAMING {
                if !ok {
                    c.stream_resend.push_back(f.packet);
                }
                continue;
            }
            let Some(g) = c.game_groups.get_mut(&f.group) else { continue };
            if ok {
                g.left -= 1;
                if g.left == 0 {
                    delivered.push(c.game_groups.remove(&f.group).unwrap().env);
                }
            } else {
                lost.push(c.game_groups.remove(&f.group).unwrap().env);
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
        let started = self.started_ms.unwrap_or(now);
        let client_tick_ms = self.tick_ms() / f64::from(self.tick_step());
        let c = self.conns.get_mut(&actor).unwrap();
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
            let Some(authority) = self.objects.get(&id).map(|o| o.authority()) else { continue };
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
        let tick = self.tick + 1;
        if !self.objects.contains_key(&id) {
            // A new object: its header gives its size. One never heard of without it can't
            // be kept.
            let Some(count) = words.iter().find(|(i, _)| *i == w::COUNTS).map(|(_, v)| (*v & 0xffff) as usize) else { return };
            if id <= MAX_RESERVED_ID || !self.room_for(count) || words.iter().any(|(i, _)| *i >= count) {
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
            ws[w::STATE_AUTHORITY] = if a == MASTER_CLIENT && raw == master_raw { MASTER_CLIENT } else { raw };
            self.objects.insert(id, Obj::new(ws, tick));
            // Its creator has it.
            self.conns.get_mut(&actor).unwrap().objects.insert(id, SentObj { tick, create: false, create_in_flight: false });
            return;
        }
        let o = self.objects.get_mut(&id).unwrap();
        if !may_write(o.authority(), raw, master_raw) {
            // The server's structs come back unchanged from clients now and then; only a
            // player writing another player's object is news.
            let authority = o.authority();
            if authority != NONE && !words.is_empty() && self.refused.len() < 512 && self.refused.insert((raw, id)) {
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
            if i >= w::READ_ONLY && i != w::STATE_AUTHORITY && i != w::PLAYER_FLAGS && i != w::PLUGIN_VERSION {
                o.set(i, v, tick);
            }
        }
        if id == SCENE_INFO {
            let now = o.words[w::STRUCT_DATA..].to_vec();
            if self.scene != now {
                self.scene = now.clone();
                self.log.push(format!("photon: Fusion 2.1 Shared: scene info from player {} is {now:?}", raw - 1));
            }
        }
    }

    fn incoming(&mut self, actor: i32, mut m: Msg) {
        let c = self.conns.get_mut(&actor).unwrap();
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
            if !self.conns.get_mut(&a).unwrap().queue(m.clone()) {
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
        let tick = self.tick + 1;
        match m.kind {
            internal::REQUEST_STATE_AUTHORITY => {
                let (Some(id), Some(acquire)) = (m.u32_at(0), m.u32_at(4)) else { return };
                let ours = id <= MAX_RESERVED_ID || self.conns.values().any(|c| c.player_data == id);
                if ours {
                    return;
                }
                let Some(o) = self.objects.get_mut(&id) else { return };
                let now = o.authority();
                let mine = may_write(now, raw, master_raw);
                let next = if acquire != 0 {
                    if now == NONE || mine || o.flags() & f::ALLOW_STATE_AUTHORITY_OVERRIDE != 0 {
                        // A master client object stays the master client's.
                        if now == MASTER_CLIENT && mine { now } else { raw }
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
                    self.log.push(format!("photon: Fusion 2.1 Shared: player {} may not take object {id} from {now}", raw - 1));
                }
            }
            internal::SET_PLAYER_OBJECT => {
                let Some(obj) = m.u32_at(0) else { return };
                let pd = self.conns[&actor].player_data;
                if let Some(o) = self.objects.get_mut(&pd) {
                    o.set(w::STRUCT_DATA + 1, obj as i32, tick);
                    self.log.push(format!("photon: Fusion 2.1 Shared: player {}'s player object is {obj}", raw - 1));
                }
            }
            // Interest management isn't done: everyone gets every object.
            internal::SET_ALWAYS_INTERESTED | internal::SET_AREA_OF_INTEREST | internal::SET_PRIORITY | internal::TEST => {}
            other => self.log.push(format!("photon: Fusion 2.1 Shared: internal message {other} from player {} not served", raw - 1)),
        }
    }

    /// A whole group on the Streaming channel: a raw SimulationMessageHeader (flags at 0,
    /// payload length at 4, source at 8, target at 12, type or key at 16) and its payload.
    fn streaming(&mut self, actor: i32, body: &[u8]) {
        if body.len() < 32 {
            self.parse_failed(actor, "reliable data header", 0, body.len(), None);
            return;
        }
        let raw = self.conns[&actor].raw();
        let flags = body[0];
        let target = i32::from_le_bytes(body[12..16].try_into().unwrap());
        let mut data = body.to_vec();
        data[8..12].copy_from_slice(&raw.to_le_bytes());
        let targets = self.targets(actor, flags, target);
        let reliable_data = flags & mflag::RELIABLE_DATA != 0;
        if targets.is_empty() && reliable_data {
            self.log.push(format!("photon: Fusion 2.1 Shared: reliable data from player {} to {target} dropped ({} bytes): nobody to take it", raw - 1, body.len() - 32));
        }
        for a in targets {
            let c = self.conns.get_mut(&a).unwrap();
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
        let dead: Vec<i32> = self.conns.iter().filter(|(_, c)| now - c.last_recv_ms > TIMEOUT_MS).map(|(a, _)| *a).collect();
        for a in dead {
            self.log.push(format!("photon: Fusion 2.1 Shared actor {a} timed out"));
            out.push((a, disconnect(wire::DISCONNECT_REQUESTED)));
            self.drop_conn(a);
        }
        let Some(started) = self.started_ms else { return out };
        let steps = ((now - started) as f64 / self.tick_ms()).floor() as i32;
        let due = 1 + steps * self.tick_step();
        if due <= self.tick {
            return out;
        }
        self.tick = due;
        self.sync_master();
        if now - self.last_status_ms >= 10_000 {
            self.last_status_ms = now;
            let mut who: Vec<String> = self.conns.iter().map(|(a, c)| format!("{} (actor {a})", c.player)).collect();
            who.sort();
            let scene = self.objects.get(&SCENE_INFO).map_or("-".into(), |o| format!("{:?}", &o.words[w::STRUCT_DATA..]));
            self.log.push(format!("photon: Fusion 2.1 Shared tick {}: players {}, {} objects, scene {scene}", self.tick, who.join(", "), self.objects.len()));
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
        let tick = self.tick;
        let master_raw = self.master_raw();
        let c = self.conns.get_mut(&actor).unwrap();
        if c.window.len() >= WINDOW_LIMIT {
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
            let m = c.out.pop_front().unwrap();
            if m.reliable() {
                messages.push(m);
            }
        }
        let message_bytes = (b.len() - 8) as i32;
        b[4..8].copy_from_slice(&message_bytes.to_le_bytes());
        b.push(0);
        for v in [c.input_offset.val, c.input_offset.dev, c.packet_interval.val, c.packet_interval.dev] {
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
        let tail = self.objects.range((std::ops::Bound::Excluded(cursor), std::ops::Bound::Unbounded));
        let head = (cursor > MAX_RESERVED_ID)
            .then(|| self.objects.range((std::ops::Bound::Excluded(MAX_RESERVED_ID), std::ops::Bound::Included(cursor))));
        let mut hit_budget = false;
        let mut last_dynamic = c.object_cursor;
        for (id, o) in reserved.chain(tail).chain(head.into_iter().flatten()) {
            if b.len() - start >= OBJECT_BYTES {
                hit_budget = true;
                break;
            }
            let s = c.objects.entry(*id).or_insert(SentObj { tick: 0, create: true, create_in_flight: false });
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
        c.game_groups.insert(group, GameGroup { left: packets.len(), env: Envelope { objects: sent, destroys, messages } });
        for p in packets {
            c.push(actor, p, out);
        }
    }

    fn flush_stream(&mut self, actor: i32, out: &mut Out) {
        let c = self.conns.get_mut(&actor).unwrap();
        for _ in 0..STREAM_PER_TICK {
            if c.window.len() >= WINDOW_LIMIT {
                break;
            }
            let Some(p) = c.stream_resend.pop_front().or_else(|| c.stream_out.pop_front()) else { break };
            c.push(actor, p, out);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    const RATES: [u32; 4] = [60, 30, 30, 30];

    /// A Fusion 2.1 Shared client as far as the tests need: the handshake, the V2
    /// transport and its side of the simulation packet.
    #[derive(Default)]
    struct Client {
        actor: i32,
        raw: i32,
        counter: u32,
        seq: u16,
        recv: u16,
        mask: u64,
        groups: [u32; 4],
        frags: BTreeMap<(u8, u32, u32), (bool, Vec<u8>)>,
        recv_group: [u32; 4],
        objects: BTreeMap<u32, BTreeMap<usize, i32>>,
        /// Every object update as it came: (id, words).
        updates: Vec<(u32, Words)>,
        destroyed: Vec<u32>,
        msgs: Vec<Msg>,
        streams: Vec<Vec<u8>>,
        msg_seq: u64,
        tick: i32,
    }

    impl Client {
        fn connect(actor: i32, s: &mut Server, now: i64) -> Client {
            let mut b = vec![0u8; 152];
            b[0] = wire::COMMAND;
            b[1] = wire::CONNECT;
            b[8..16].copy_from_slice(&(0x1234_0000u64 + actor as u64).to_le_bytes());
            let out = s.packet(actor, &b, now, 1);
            let (_, a) = out.iter().find(|(to, _)| *to == actor).unwrap();
            assert_eq!((a[0], a[1]), (1, 2), "Accepted");
            Client {
                actor,
                raw: i32::from(i16::from_le_bytes([a[10], a[11]])) + 1,
                counter: u32::from_le_bytes(a[24..28].try_into().unwrap()),
                tick: 1,
                ..Client::default()
            }
        }

        fn id(&self, n: u32) -> u32 {
            self.counter << 19 | n
        }

        /// One simulation packet: objects (all their words), destroys, messages.
        fn body(&mut self, objects: &[(u32, &[(usize, i32)])], destroys: &[u32], msgs: Vec<Msg>) -> Vec<u8> {
            let mut b = Vec::new();
            self.tick += 1;
            b.extend_from_slice(&self.tick.to_le_bytes());
            b.extend_from_slice(&0i32.to_le_bytes());
            for mut m in msgs {
                if m.reliable() {
                    self.msg_seq += 1;
                    m.seq = self.msg_seq;
                }
                m.write(&mut b);
            }
            b.push(0);
            for d in destroys {
                put_uvar(&mut b, u64::from(*d));
            }
            put_uvar(&mut b, 0);
            for (id, words) in objects {
                put_uvar(&mut b, u64::from(*id));
                put_uvar(&mut b, 0);
                let mut p = 0;
                for &(i, v) in words.iter() {
                    if matches!(i, 23 | 24 | 26 | 27 | 28) {
                        continue;
                    }
                    put_uvar(&mut b, (i - p) as u64);
                    if i == w::POSITION {
                        for k in 0..3 {
                            put_ivar(&mut b, words.iter().find(|(j, _)| *j == i + k).unwrap().1);
                        }
                    } else if i == w::ROTATION {
                        b.extend_from_slice(&(v as u32).to_le_bytes());
                    } else {
                        put_ivar(&mut b, v);
                    }
                    p = i;
                }
                put_uvar(&mut b, 0);
            }
            put_uvar(&mut b, 0);
            b
        }

        /// `body` as one group on `channel`, sent packet by packet.
        fn send(&mut self, s: &mut Server, now: i64, channel: u8, body: &[u8]) -> Out {
            self.groups[channel as usize] += 1;
            let group = self.groups[channel as usize];
            let chunks: Vec<&[u8]> = body.chunks(wire::MTU_DATA).collect();
            let mut out = Out::new();
            for (k, c) in chunks.iter().enumerate() {
                self.seq = self.seq.wrapping_add(1);
                let last = if k + 1 == chunks.len() { wire::LAST_FRAG } else { 0 };
                let h = Header { kind: wire::NOTIFY_DATA | last, channel, seq: self.seq, ack: self.recv, mask: self.mask, group, index: k as u32 };
                let mut p = h.bytes().to_vec();
                p.extend_from_slice(c);
                out.extend(s.packet(self.actor, &p, now, 1));
            }
            out
        }

        fn sim(&mut self, s: &mut Server, now: i64, objects: &[(u32, &[(usize, i32)])], destroys: &[u32], msgs: Vec<Msg>) -> Out {
            let b = self.body(objects, destroys, msgs);
            self.send(s, now, wire::GAME, &b)
        }

        /// An acks-only packet.
        fn ack(&mut self, s: &mut Server, now: i64) {
            self.seq = self.seq.wrapping_add(1);
            let h = Header { kind: wire::NOTIFY_ACKS, seq: self.seq, ack: self.recv, mask: self.mask, ..Header::default() };
            s.packet(self.actor, &h.bytes(), now, 1);
        }

        /// Takes this client's packets from `out` (as Fusion's Connection.Recv does).
        fn take(&mut self, out: &Out) {
            let me = self.actor;
            for (_, p) in out.iter().filter(|(a, _)| *a == me) {
                let h = Header::read(p).expect("a V2 packet");
                let d = distance(h.seq, self.recv);
                assert!(d > 0 && d < 1024, "sequence {} after {}", h.seq, self.recv);
                self.mask = if d >= 64 { 1 } else { (self.mask << d) | 1 };
                self.recv = h.seq;
                if p.len() == wire::HEADER {
                    continue;
                }
                assert!(h.group > self.recv_group[h.channel as usize], "group {} on {} again", h.group, h.channel);
                self.frags.insert((h.channel, h.group, h.index), (h.last(), p[wire::HEADER..].to_vec()));
                let ch = h.channel;
                let g = h.group;
                let n = self.frags.range((ch, g, 0)..(ch, g + 1, 0)).count() as u32;
                if self.frags.range((ch, g, 0)..(ch, g + 1, 0)).any(|(_, (l, _))| *l) && self.frags.range((ch, g, 0)..(ch, g + 1, 0)).last().unwrap().0.2 + 1 == n {
                    let mut body = Vec::new();
                    for i in 0..n {
                        body.extend(self.frags.remove(&(ch, g, i)).unwrap().1);
                    }
                    self.recv_group[ch as usize] = g;
                    if ch == wire::STREAMING {
                        self.streams.push(body);
                    } else {
                        self.read(&body);
                    }
                }
            }
        }

        fn read(&mut self, body: &[u8]) {
            let mut r = Rd::new(body);
            r.i32().unwrap();
            let bytes = r.i32().unwrap() as usize;
            let start = r.at;
            while r.peek().unwrap() != 0 {
                self.msgs.push(Msg::read(&mut r).unwrap());
            }
            assert_eq!(r.at - start, bytes, "message bytes");
            r.u8();
            for _ in 0..4 {
                r.ivar().unwrap();
            }
            loop {
                let id = r.uvar().unwrap() as u32;
                if id == 0 {
                    break;
                }
                self.destroyed.push(id);
                self.objects.remove(&id);
            }
            while let Some((id, words)) = read_object(&mut r, false).unwrap() {
                let o = self.objects.entry(id).or_default();
                for (i, v) in &words {
                    o.insert(*i, *v);
                }
                self.updates.push((id, words));
            }
            assert_eq!(r.at, body.len(), "the whole packet read");
        }

        fn word(&self, id: u32, i: usize) -> i32 {
            self.objects.get(&id).and_then(|o| o.get(&i)).copied().unwrap_or(0)
        }
    }

    fn rpc(flags: u8, target: i32, payload: &[u8]) -> Msg {
        Msg { flags, source: 0, target, kind: 77, object: (0, 0), key: [0; 4], tick: 0, seq: 0, payload: payload.to_vec() }
    }

    fn internal_msg(kind: u32, body: &[u32]) -> Msg {
        let payload: Vec<u8> = body.iter().flat_map(|v| v.to_le_bytes()).collect();
        Msg { kind, ..rpc(mflag::INTERNAL | mflag::RELIABLE, INVALID, &payload) }
    }

    /// Ticks the server, hands each client its packets and has it acknowledge them.
    fn run(s: &mut Server, now: i64, clients: &mut [&mut Client]) {
        let out = s.tick(now);
        for c in clients.iter_mut() {
            c.take(&out);
            c.ack(s, now + 1);
        }
    }

    /// A networked object's words: header, a transform block and a plain word.
    fn object(id: u32, x: i32) -> Vec<(usize, i32)> {
        let _ = id;
        vec![(1, 60 | 1 << 16), (2, 5), (6, 8), (7, 0), (8, -3), (22, 1024), (23, -2048), (24, x), (25, 0x1234_5678), (40, 7), (59, 3)]
    }

    #[test]
    fn players_start_at_their_join_player_and_get_the_servers_structs() {
        let mut s = Server::new(RATES, 4);
        s.reserve(7, 2);
        let mut a = Client::connect(7, &mut s, 0);
        assert_eq!(a.raw, 3, "the player its Join gave it (index 2)");
        let mut b = Client::connect(8, &mut s, 0);
        assert_eq!(b.raw, 2, "players start at index 1");
        run(&mut s, 40, &mut [&mut a, &mut b]);
        // RuntimeConfig: tick rates, server mode, players, master client, topology.
        assert_eq!(a.word(RUNTIME_CONFIG, w::COUNTS), 43);
        assert_eq!(a.word(RUNTIME_CONFIG, w::FLAGS), f::STRUCT);
        assert_eq!((34..38).map(|i| a.word(RUNTIME_CONFIG, i)).collect::<Vec<_>>(), vec![60, 30, 30, 30]);
        assert_eq!((a.word(RUNTIME_CONFIG, 38), a.word(RUNTIME_CONFIG, 39), a.word(RUNTIME_CONFIG, 42)), (1, 4, 2));
        assert!([2, 3].contains(&a.word(RUNTIME_CONFIG, rc::MASTER)));
        assert_eq!((a.word(SCENE_INFO, w::COUNTS), a.word(SCENE_INFO, w::STATE_AUTHORITY)), (47, MASTER_CLIENT));
        assert_eq!(a.word(PHYSICS_INFO, w::COUNTS), 44);
        // Everyone's player data: (1, 2) structs with the PlayerRef and actor from word 34.
        let pds: Vec<(i32, i32)> = a.objects.values().filter(|o| o.get(&2) == Some(&1) && o.get(&3) == Some(&2)).map(|o| (o[&34], o[&36])).collect();
        assert_eq!(pds.len(), 2);
        assert!(pds.contains(&(3, 7)) && pds.contains(&(2, 8)), "{pds:?}");
        // The first packet: Game channel group 1.
        let out = s.tick(80);
        let h = Header::read(&out.iter().find(|(x, _)| *x == 7).unwrap().1).unwrap();
        assert_eq!((h.channel, h.group, h.last()), (wire::GAME, 2, true), "a group a tick");
    }

    #[test]
    fn objects_go_to_the_others_whole_and_not_back_to_their_state_authority() {
        let mut s = Server::new(RATES, 4);
        let mut a = Client::connect(1, &mut s, 0);
        let mut b = Client::connect(2, &mut s, 0);
        run(&mut s, 40, &mut [&mut a, &mut b]);
        let id = a.id(1);
        a.sim(&mut s, 50, &[(id, &object(id, 99))], &[], vec![]);
        run(&mut s, 80, &mut [&mut a, &mut b]);
        assert!(!a.objects.contains_key(&id), "not echoed to its creator");
        for (i, v) in object(id, 99) {
            let want = if i == w::STATE_AUTHORITY { a.raw } else { v };
            assert_eq!(b.word(id, i), want, "word {i}");
        }
        // Then only what changed.
        b.updates.clear();
        let mut changed = object(id, 99);
        changed[9].1 = 8;
        a.sim(&mut s, 90, &[(id, &changed)], &[], vec![]);
        run(&mut s, 120, &mut [&mut a, &mut b]);
        assert_eq!(b.updates, vec![(id, vec![(40, 8)])]);
        assert!(!a.objects.contains_key(&id));
        // Another player's writes aren't taken.
        b.sim(&mut s, 130, &[(id, &[(40, 1)])], &[], vec![]);
        run(&mut s, 160, &mut [&mut a, &mut b]);
        assert_eq!(b.word(id, 40), 8);
        // Destroyed: gone for the others.
        a.sim(&mut s, 170, &[], &[id], vec![]);
        run(&mut s, 200, &mut [&mut a, &mut b]);
        assert_eq!(b.destroyed, vec![id]);
        assert!(a.destroyed.is_empty());
    }

    #[test]
    fn state_authority_moves_on_request_when_the_object_allows_it() {
        let mut s = Server::new(RATES, 4);
        let mut a = Client::connect(1, &mut s, 0);
        let mut b = Client::connect(2, &mut s, 0);
        let (fixed, open) = (a.id(1), a.id(2));
        let mut ow = object(open, 1);
        ow[2].1 = f::ALLOW_STATE_AUTHORITY_OVERRIDE;
        a.sim(&mut s, 10, &[(fixed, &object(fixed, 1)), (open, &ow)], &[], vec![]);
        run(&mut s, 40, &mut [&mut a, &mut b]);
        let req = |id| internal_msg(internal::REQUEST_STATE_AUTHORITY, &[id, 1]);
        b.sim(&mut s, 50, &[], &[], vec![req(fixed), req(open)]);
        run(&mut s, 80, &mut [&mut a, &mut b]);
        assert_eq!(b.word(fixed, w::STATE_AUTHORITY), a.raw);
        assert_eq!(b.word(open, w::STATE_AUTHORITY), b.raw);
        assert_eq!(a.word(open, w::STATE_AUTHORITY), b.raw, "the one that had it hears");
        // Now the new holder writes and the old one doesn't.
        a.sim(&mut s, 90, &[(open, &[(40, 100)])], &[], vec![]);
        b.sim(&mut s, 90, &[(open, &[(40, 200)])], &[], vec![]);
        run(&mut s, 120, &mut [&mut a, &mut b]);
        assert_eq!(a.word(open, 40), 200);
        assert_eq!(b.word(open, 40), 7, "its own writes don't come back");
    }

    #[test]
    fn messages_go_on_with_their_senders_player_and_each_clients_own_sequence() {
        let mut s = Server::new(RATES, 4);
        let mut a = Client::connect(1, &mut s, 0);
        let mut b = Client::connect(2, &mut s, 0);
        let mut c = Client::connect(3, &mut s, 0);
        run(&mut s, 40, &mut [&mut a, &mut b, &mut c]);
        c.sim(&mut s, 45, &[], &[], vec![rpc(2 | mflag::RELIABLE, INVALID, b"c0")]);
        let mut spoofed = rpc(2 | mflag::RELIABLE, INVALID, b"all");
        spoofed.source = 9;
        let to_b = rpc(2 | mflag::RELIABLE | mflag::HAS_TARGET_PLAYER, b.raw, b"b");
        let to_server = rpc(2 | mflag::RELIABLE | mflag::HAS_TARGET_PLAYER, NONE, b"srv");
        let unreliable = rpc(2 | mflag::TICK_ALIGNED, INVALID, b"u");
        a.sim(&mut s, 50, &[], &[], vec![spoofed, to_b, to_server, Msg { tick: 5, ..unreliable }]);
        run(&mut s, 80, &mut [&mut a, &mut b, &mut c]);
        let seen = |x: &Client| x.msgs.iter().map(|m| (m.payload.clone(), m.source, m.seq)).collect::<Vec<_>>();
        assert_eq!(seen(&a), vec![(b"c0".to_vec(), c.raw, 1)], "nothing back to the sender");
        assert_eq!(
            seen(&b),
            vec![(b"c0".to_vec(), c.raw, 1), (b"all".to_vec(), a.raw, 2), (b"b".to_vec(), a.raw, 3), (b"u".to_vec(), a.raw, 0)]
        );
        assert_eq!(seen(&c), vec![(b"all".to_vec(), a.raw, 1), (b"u".to_vec(), a.raw, 0)]);
        assert_eq!(b.msgs[3].tick, 5);
        // A reliable message sent again (its packet lost on the way) isn't taken twice.
        a.msg_seq -= 3;
        a.sim(&mut s, 90, &[], &[], vec![rpc(2 | mflag::RELIABLE, INVALID, b"all")]);
        run(&mut s, 120, &mut [&mut a, &mut b, &mut c]);
        assert_eq!(b.msgs.len(), 4);
    }

    #[test]
    fn what_a_lost_packet_carried_goes_again() {
        let mut s = Server::new(RATES, 4);
        let mut a = Client::connect(1, &mut s, 0);
        let mut b = Client::connect(2, &mut s, 0);
        run(&mut s, 40, &mut [&mut a, &mut b]);
        let id = a.id(1);
        a.sim(&mut s, 50, &[(id, &object(id, 5))], &[], vec![rpc(2 | mflag::RELIABLE, INVALID, b"r")]);
        // b loses the packet with the create and the message.
        let out = s.tick(80);
        a.take(&out);
        assert!(out.iter().any(|(x, _)| *x == 2));
        // Its next packet's acks say so.
        run(&mut s, 120, &mut [&mut a, &mut b]);
        assert!(b.msgs.is_empty());
        run(&mut s, 160, &mut [&mut a, &mut b]);
        assert_eq!(b.word(id, 1), 60 | 1 << 16, "the create again, whole");
        assert_eq!(b.word(id, 24), 5);
        assert_eq!(b.msgs.iter().map(|m| (m.payload.clone(), m.seq)).collect::<Vec<_>>(), vec![(b"r".to_vec(), 1)]);
    }

    #[test]
    fn big_packets_go_in_fragments_both_ways() {
        let mut s = Server::new(RATES, 4);
        let mut a = Client::connect(1, &mut s, 0);
        let mut b = Client::connect(2, &mut s, 0);
        run(&mut s, 40, &mut [&mut a, &mut b]);
        let id = a.id(1);
        let mut words = vec![(1, 2000 | 1 << 16), (8, a.raw)];
        words.extend((34..2000).map(|i| (i, 1_000_000 + i as i32)));
        let out = a.sim(&mut s, 50, &[(id, &words)], &[], vec![]);
        assert!(out.is_empty());
        run(&mut s, 80, &mut [&mut a, &mut b]);
        assert_eq!(b.word(id, 1999), 1_001_999);
        assert_eq!(b.word(id, 34), 1_000_034);
        // A fragment lost on Game: the group goes, the next one is taken.
        let body = a.body(&[(id, &[(40, 5)])], &[], vec![]);
        a.groups[1] += 1;
        let g = a.groups[1];
        a.seq += 1;
        let h = Header { kind: wire::NOTIFY_DATA, channel: wire::GAME, seq: a.seq, ack: a.recv, mask: a.mask, group: g, index: 0 };
        let mut p = h.bytes().to_vec();
        p.extend_from_slice(&body[..4]);
        s.packet(1, &p, 90, 1);
        a.sim(&mut s, 95, &[(id, &[(41, 6)])], &[], vec![]);
        run(&mut s, 120, &mut [&mut a, &mut b]);
        assert_eq!((b.word(id, 40), b.word(id, 41)), (1_000_040, 6));
    }

    #[test]
    fn streaming_data_goes_reliably_to_its_target() {
        let mut s = Server::new(RATES, 4);
        let mut a = Client::connect(1, &mut s, 0);
        let mut b = Client::connect(2, &mut s, 0);
        run(&mut s, 40, &mut [&mut a, &mut b]);
        let mut data = vec![0u8; 32];
        data[0] = mflag::RELIABLE_DATA | mflag::HAS_TARGET_PLAYER;
        data[12..16].copy_from_slice(&b.raw.to_le_bytes());
        data.extend((0..3000).map(|i| i as u8));
        a.send(&mut s, 50, wire::STREAMING, &data);
        // The first try is lost on the way to b.
        let out = s.tick(80);
        assert_eq!(out.iter().filter(|(x, p)| *x == 2 && p[2] == wire::STREAMING).count(), 3);
        run(&mut s, 120, &mut [&mut a, &mut b]);
        assert!(b.streams.is_empty());
        run(&mut s, 160, &mut [&mut a, &mut b]);
        assert_eq!(b.streams.len(), 1);
        let got = &b.streams[0];
        assert_eq!(i32::from_le_bytes(got[8..12].try_into().unwrap()), a.raw, "the sender's player");
        assert_eq!(&got[32..], &data[32..]);
        assert!(a.streams.is_empty());
    }

    #[test]
    fn a_leaving_players_objects_and_player_data_go() {
        let mut s = Server::new(RATES, 4);
        let mut a = Client::connect(1, &mut s, 0);
        let mut b = Client::connect(2, &mut s, 0);
        let (gone, kept) = (a.id(1), a.id(2));
        let mut gw = object(gone, 1);
        gw[2].1 = f::DESTROY_WHEN_STATE_AUTHORITY_LEAVES;
        a.sim(&mut s, 10, &[(gone, &gw), (kept, &object(kept, 1))], &[], vec![]);
        run(&mut s, 40, &mut [&mut a, &mut b]);
        let pd = *b.objects.iter().find(|(_, o)| o.get(&36) == Some(&1)).unwrap().0;
        s.left(1);
        run(&mut s, 80, &mut [&mut b]);
        assert!(b.destroyed.contains(&gone) && b.destroyed.contains(&pd) && !b.destroyed.contains(&kept));
        assert_eq!(b.word(kept, w::STATE_AUTHORITY), NONE);
        assert_eq!(b.word(RUNTIME_CONFIG, rc::MASTER), b.raw, "the master client is who's left");
    }

    #[test]
    fn time_feedback_preserves_sign_aligns_asymmetric_ticks_and_clamps_stalls() {
        let mut s = Server::new([32, 16, 16, 16], 4);
        let _a = Client::connect(1, &mut s, 1000);
        // At 16 Hz server / 32 Hz client (step = 2), t = 2000 ms is 16 server steps -> tick 33.
        let _ = s.tick(2000);
        assert_eq!(s.tick, 33);
        assert_eq!(s.next_tick(2000), 2063);
        // Client tick 33 arriving at t = 2050 ms is 50 ms late (-0.05 s -> speed up), matching Server::tick.
        s.timing(1, 33, 2050);
        assert!((s.conns[&1].input_offset.val - (-0.05)).abs() < 1e-6);
        // Invalid non-positive ticks must be ignored without panicking or altering state.
        s.timing(1, 0, 2060);
        s.timing(1, i32::MIN, 2070);
        assert_eq!(s.conns[&1].input_tick, 33);
        // A 1200 ms scene-load stall should not pollute packet_interval, while the next normal
        // 62 ms packet after it should be recorded cleanly.
        s.timing(1, 35, 3250);
        assert!(!s.conns[&1].packet_interval.started);
        s.timing(1, 37, 3312);
        let c = &s.conns[&1];
        assert!((c.packet_interval.val - 0.062).abs() < 1e-6);
        // Backward jump > 8 ticks resyncs input_tick.
        s.timing(1, 20, 3375);
        assert_eq!(s.conns[&1].input_tick, 20);
        // Verify Fusion 2.1's double-zigzag wire format:
        // server writes `put_ivar(compress(v))`, client decodes `FloatUtils.Decompress(r.ReadInt32VarLength(), 256)`.
        let decompress = |v: i32| -> i32 {
            let u = v as u32;
            ((u >> 1) as i32) ^ -((u & 1) as i32)
        };
        assert_eq!(compress(0.0), 0);
        assert_eq!(compress(-0.0), 0);
        assert_eq!(compress(f64::NAN), 0);
        let mut buf = Vec::new();
        put_ivar(&mut buf, compress(-0.05));
        put_ivar(&mut buf, compress(0.05));
        let mut r = Rd::new(&buf);
        assert_eq!(r.ivar().unwrap(), 25, "compress(-0.05) = zigzag(-13) = 25");
        assert_eq!(decompress(25), -13);
        assert_eq!(r.ivar().unwrap(), 26, "compress(+0.05) = zigzag(+13) = 26");
        assert_eq!(decompress(26), 13);
    }

    #[test]
    fn reordered_fragments_and_in_flight_creates_and_room_reuse_behave_cleanly() {
        let mut s = Server::new(RATES, 4);
        let mut a = Client::connect(1, &mut s, 0);
        let mut b = Client::connect(2, &mut s, 0);
        run(&mut s, 40, &mut [&mut a, &mut b]);
        // 1. Out-of-order client fragments within the 64-bit recv_mask window still complete a group.
        let id = a.id(1);
        let mut words = vec![(1, 550 | 1 << 16), (8, a.raw)];
        words.extend((34..550).map(|i| (i, 500 + i as i32)));
        let body = a.body(&[(id, &words)], &[], vec![]);
        a.groups[1] += 1;
        let g = a.groups[1];
        let split = wire::MTU_DATA.min(body.len());
        assert!(body.len() > split, "test object must span at least 2 fragments");
        a.seq += 1;
        let seq1 = a.seq;
        let mut p1 = Header { kind: wire::NOTIFY_DATA, channel: wire::GAME, seq: seq1, ack: a.recv, mask: a.mask, group: g, index: 0 }.bytes().to_vec();
        p1.extend_from_slice(&body[..split]);
        a.seq += 1;
        let seq2 = a.seq;
        let mut p2 = Header { kind: wire::NOTIFY_DATA | wire::LAST_FRAG, channel: wire::GAME, seq: seq2, ack: a.recv, mask: a.mask, group: g, index: 1 }.bytes().to_vec();
        p2.extend_from_slice(&body[split..]);
        // Deliver fragment 2 before fragment 1; both should be accepted and reassembled.
        s.packet(1, &p2, 50, 1);
        s.packet(1, &p1, 55, 1);
        // Duplicate of fragment 1 is ignored.
        s.packet(1, &p1, 56, 1);
        assert!(s.objects.contains_key(&id), "reordered fragments should assemble object");
        // 2. While b's create for `id` is in flight, the next server tick must not resend it whole.
        let out1 = s.tick(80);
        assert!(out1.iter().any(|(x, p)| *x == 2 && p[2] == wire::GAME));
        assert!(s.conns[&2].objects[&id].create_in_flight);
        let out2 = s.tick(120);
        let b_bytes_tick2: usize = out2.iter().filter(|(x, p)| *x == 2 && p[2] == wire::GAME).map(|(_, p)| p.len()).sum();
        assert!(b_bytes_tick2 < 200, "in-flight create should not be re-serialized on the next tick (got {b_bytes_tick2} bytes)");
        // 3. Room reuse clamps surviving objects' changed ticks when tick resets to 1.
        s.left(1);
        s.left(2);
        assert!(s.started_ms.is_none());
        let _c = Client::connect(3, &mut s, 5000);
        assert_eq!(s.tick, 1);
        for o in s.objects.values() {
            assert!(o.authority_tick <= 2);
            assert!(o.changed.iter().all(|&t| t <= 2));
        }
    }
}