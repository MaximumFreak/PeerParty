use super::super::{unzigzag, zigzag};

pub(super) mod wire {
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
pub(super) mod mflag {
    pub const INTERNAL: u8 = 1;
    pub const RELIABLE_DATA: u8 = 4;
    pub const ALLOW_ROUNDTRIP: u8 = 8;
    pub const RELIABLE: u8 = 0x10;
    pub const TICK_ALIGNED: u8 = 0x20;
    pub const HAS_TARGET_OBJECT: u8 = 0x40;
    pub const HAS_TARGET_PLAYER: u8 = 0x80;
}

/// Object words.
pub(super) mod w {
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
pub(super) mod f {
    pub const DESTROY_WHEN_STATE_AUTHORITY_LEAVES: i32 = 2;
    pub const ALLOW_STATE_AUTHORITY_OVERRIDE: i32 = 0x10;
    pub const STRUCT: i32 = 0x20;
    pub const AREA_OF_INTEREST: i32 = 0x100;
}

/// SimulationMessageInternalTypes.
pub(super) mod internal {
    pub const SET_ALWAYS_INTERESTED: u32 = 3;
    pub const REQUEST_STATE_AUTHORITY: u32 = 4;
    pub const SET_PLAYER_OBJECT: u32 = 6;
    pub const SET_AREA_OF_INTEREST: u32 = 7;
    pub const SET_PRIORITY: u32 = 8;
    pub const TEST: u32 = 9;
}

/// RuntimeConfig's data words (SimulationRuntimeConfig).
pub(super) mod rc {
    pub const TICK_RATES: usize = super::w::STRUCT_DATA;
    pub const SERVER_MODE: usize = TICK_RATES + 4;
    pub const PLAYER_MAX: usize = TICK_RATES + 5;
    pub const MASTER: usize = TICK_RATES + 6;
    pub const TOPOLOGY: usize = TICK_RATES + 8;
    pub const WORDS: usize = 9;
}

pub(super) const RUNTIME_CONFIG: u32 = 1;
pub(super) const SCENE_INFO: u32 = 3;
pub(super) const PHYSICS_INFO: u32 = 4;
pub(super) const SCENE_INFO_WORDS: usize = 13;
pub(super) const PHYSICS_INFO_WORDS: usize = 10;
/// Ids up to here are Fusion's reserved ones; the server numbers its own after them, far
/// below clients' (their connection counter << 19).
pub(super) const MAX_RESERVED_ID: u32 = 1023;
/// PlayerRefs: the master client, nobody, and (as this server keeps it) no target.
pub(super) const MASTER_CLIENT: i32 = -1;
pub(super) const NONE: i32 = 0;
pub(super) const INVALID: i32 = -2;
/// PlayerData structs: NetworkObjectTypeId struct 1, and three words.
pub(super) const PLAYER_DATA_TYPE: (i32, i32) = (1, 2);
pub(super) const PLAYER_DATA_WORDS: usize = 3;
pub(super) const SERVER_MODE_SERVER: i32 = 1;
pub(super) const TOPOLOGY_SHARED: i32 = 2;
pub(super) const TIMEOUT_MS: i64 = 10_000;
/// NetworkObjectHeader.WordCount is a short.
pub(super) const OBJECT_WORDS: usize = 1 << 15;
pub(super) const ROOM_OBJECTS: usize = 8192;
pub(super) const ROOM_WORDS: usize = 1 << 21;
/// Reliable messages a client may send ahead of the one it still owes.
pub(super) const AHEAD_MAX: u64 = 1024;
/// Messages waiting for one client: past this, unreliable ones go, then new ones.
pub(super) const OUT_MAX: usize = 4096;
/// A packet's messages and objects stop past these (the rest go next tick).
pub(super) const MESSAGE_BYTES: usize = 4096;
pub(super) const OBJECT_BYTES: usize = 8192;
/// What a client may have this server hold for it: fragments of one group, and bytes
/// waiting per channel.
pub(super) const GROUP_FRAGMENTS_MAX: u32 = 1024;
pub(super) const RECV_BYTES_MAX: usize = 2 << 20;
/// Streaming bytes queued for one client, and Streaming packets sent per tick.
pub(super) const STREAM_BYTES_MAX: usize = 8 << 20;
pub(super) const STREAM_PER_TICK: usize = 64;
/// Packets in flight to one client before this server waits for its acks.
pub(super) const WINDOW_LIMIT: usize = 960;

// ------------------------------------------------------------------ wire

/// The V2 header.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Header {
    pub(super) kind: u8,
    pub(super) channel: u8,
    pub(super) seq: u16,
    pub(super) ack: u16,
    pub(super) mask: u64,
    pub(super) group: u32,
    pub(super) index: u32,
}

impl Header {
    pub(super) fn read(b: &[u8]) -> Option<Header> {
        let (&[v, kind, channel, _, s0, s1, a0, a1], rest) = b.split_first_chunk::<8>()?;
        if b.len() < wire::HEADER || v != wire::V2 {
            return None;
        }
        let u32_at = |at: usize| -> Option<u32> {
            let bytes: [u8; 4] = b.get(at..at.checked_add(4)?)?.try_into().ok()?;
            Some(u32::from_le_bytes(bytes))
        };
        let mask = u64::from_le_bytes(rest.get(..8)?.try_into().ok()?);
        Some(Header {
            kind,
            channel,
            seq: u16::from_le_bytes([s0, s1]),
            ack: u16::from_le_bytes([a0, a1]),
            mask,
            group: u32_at(16)?,
            index: u32_at(20)?,
        })
    }
    pub(super) fn bytes(&self) -> [u8; wire::HEADER] {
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
    pub(super) fn last(&self) -> bool {
        self.kind & wire::LAST_FRAG != 0
    }
}

/// Fusion's ReadBuffer.
pub(super) struct Rd<'a> {
    pub(super) b: &'a [u8],
    pub(super) at: usize,
}

impl<'a> Rd<'a> {
    pub(super) fn new(b: &'a [u8]) -> Rd<'a> {
        Rd { b, at: 0 }
    }
    pub(super) fn peek(&self) -> Option<u8> {
        self.b.get(self.at).copied()
    }
    pub(super) fn u8(&mut self) -> Option<u8> {
        let v = self.peek()?;
        self.at += 1;
        Some(v)
    }
    pub(super) fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let s = self.b.get(self.at..end)?;
        self.at = end;
        Some(s)
    }
    pub(super) fn u32(&mut self) -> Option<u32> {
        let bytes: [u8; 4] = self.bytes(4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    }
    pub(super) fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }
    /// ULongVar.
    pub(super) fn uvar(&mut self) -> Option<u64> {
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
    pub(super) fn ivar(&mut self) -> Option<i32> {
        self.uvar().map(|v| unzigzag(v) as i32)
    }
    /// A valid PlayerRef's raw value.
    pub(super) fn player(&mut self) -> Option<i32> {
        let v = self.uvar()? as u32;
        let raw = v.wrapping_sub(2) as i32;
        (v != 0 && raw >= MASTER_CLIENT).then_some(raw)
    }
}

pub(super) fn put_uvar(w: &mut Vec<u8>, mut v: u64) {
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

pub(super) fn put_ivar(w: &mut Vec<u8>, v: i32) {
    put_uvar(w, zigzag(i64::from(v)));
}

pub(super) fn put_player(w: &mut Vec<u8>, raw: i32) {
    put_uvar(
        w,
        if raw < MASTER_CLIENT {
            0
        } else {
            u64::from((raw as u32).wrapping_add(2))
        },
    );
}

/// FloatUtils.Compress(v, 256): 1/256 s rounded half away from zero, zigzagged.
///
/// Fusion 2.1 writes this zigzagged `i32` through `WriteInt32VarLength` (`put_ivar`),
/// and the client decodes it via `FloatUtils.Decompress(r.ReadInt32VarLength(), 256)`.
/// Both zigzag layers are required: passing a raw negative `i32` to `put_ivar` makes
/// `FloatUtils.Decompress` treat the negative `int` as `uint` and produce ~±8.39M seconds.
pub(super) fn compress(v: f64) -> i32 {
    let x = (v * 256.0) as f32;
    let r = (x + if x.is_sign_negative() { -0.5 } else { 0.5 }) as i32;
    (r << 1) ^ (r >> 31)
}

/// A simulation message.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Msg {
    pub(super) flags: u8,
    pub(super) source: i32,
    /// INVALID without HasTargetPlayer.
    pub(super) target: i32,
    pub(super) kind: u32,
    pub(super) object: (u32, i32),
    pub(super) key: [i32; 4],
    pub(super) tick: i32,
    pub(super) seq: u64,
    pub(super) payload: Vec<u8>,
}

impl Msg {
    pub(super) fn read(r: &mut Rd) -> Option<Msg> {
        let flags = r.u8()?;
        let len = usize::try_from(r.ivar()?).ok()?;
        let source = r.player()?;
        let target = if flags & mflag::HAS_TARGET_PLAYER != 0 {
            r.player()?
        } else {
            INVALID
        };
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
        let tick = if flags & mflag::TICK_ALIGNED != 0 {
            r.ivar()?
        } else {
            0
        };
        let seq = if flags & mflag::RELIABLE != 0 {
            r.uvar()?
        } else {
            0
        };
        let payload = r.bytes(len)?.to_vec();
        Some(Msg {
            flags,
            source,
            target,
            kind,
            object,
            key,
            tick,
            seq,
            payload,
        })
    }

    pub(super) fn write(&self, w: &mut Vec<u8>) {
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

    pub(super) fn reliable(&self) -> bool {
        self.flags & mflag::RELIABLE != 0
    }

    pub(super) fn u32_at(&self, at: usize) -> Option<u32> {
        let end = at.checked_add(4)?;
        let bytes: [u8; 4] = self.payload.get(at..end)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    }
}

/// One object update as StateReplicator reads it: Some(None) at the list's end, None when
/// it doesn't parse. Client packets carry the object's plugin version after its id.
pub(super) type Words = Vec<(usize, i32)>;

pub(super) fn read_object(r: &mut Rd, plugin_version: bool) -> Option<Option<(u32, Words)>> {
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
        at = at
            .checked_add(step as usize)
            .filter(|a| *a < OBJECT_WORDS)?;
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
        at = at
            .checked_add(step as usize)
            .filter(|a| *a < OBJECT_WORDS)?;
    }
}
