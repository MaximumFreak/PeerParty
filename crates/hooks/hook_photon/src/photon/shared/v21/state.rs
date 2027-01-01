use std::collections::{BTreeMap, HashMap, VecDeque};

use super::super::{Ema, Out};
use super::codec::*;

// ------------------------------------------------------------------ objects and connections

pub(super) struct Obj {
    pub(super) words: Vec<i32>,
    /// The server tick each word last changed at (0 = never).
    pub(super) changed: Vec<i32>,
    /// When the state authority last moved: its new holder gets what changed until then.
    pub(super) authority_tick: i32,
}

impl Obj {
    /// An object whose set words changed at `tick`.
    pub(super) fn new(words: Vec<i32>, tick: i32) -> Obj {
        let changed = words
            .iter()
            .map(|v| if *v != 0 { tick } else { 0 })
            .collect();
        Obj {
            words,
            changed,
            authority_tick: tick,
        }
    }
    /// A struct object of the server's: `data` words from STRUCT_DATA.
    pub(super) fn structure(
        id: u32,
        data: usize,
        ty: (i32, i32),
        authority: i32,
        tick: i32,
    ) -> Obj {
        let n = w::STRUCT_DATA + data;
        let mut words = vec![0; n];
        let set = |w: &mut [i32], idx: usize, val: i32| {
            if let Some(slot) = w.get_mut(idx) {
                *slot = val;
            }
        };
        set(&mut words, w::ID, id as i32);
        set(&mut words, w::COUNTS, n as i32);
        set(&mut words, w::TYPE, ty.0);
        set(&mut words, w::TYPE + 1, ty.1);
        set(&mut words, w::FLAGS, f::STRUCT);
        set(&mut words, w::STATE_AUTHORITY, authority);
        Obj::new(words, tick)
    }
    pub(super) fn authority(&self) -> i32 {
        self.words.get(w::STATE_AUTHORITY).copied().unwrap_or(NONE)
    }
    pub(super) fn flags(&self) -> i32 {
        self.words.get(w::FLAGS).copied().unwrap_or(0)
    }
    pub(super) fn set(&mut self, i: usize, v: i32, tick: i32) {
        if let (Some(word), Some(changed)) = (self.words.get_mut(i), self.changed.get_mut(i))
            && *word != v
        {
            *word = v;
            *changed = tick;
        }
    }
    pub(super) fn set_authority(&mut self, raw: i32, tick: i32) {
        self.set(w::STATE_AUTHORITY, raw, tick);
        self.authority_tick = tick;
    }
}

/// Whether `raw` may write an object whose state authority is `authority`.
pub(super) fn may_write(authority: i32, raw: i32, master_raw: i32) -> bool {
    authority == raw || (authority == MASTER_CLIENT && raw == master_raw && raw != NONE)
}

/// Writes an object update for a client: the words changed after `since` (the state
/// authority's own words left out); false (and nothing written) when there are none.
pub(super) fn write_object(
    b: &mut Vec<u8>,
    id: u32,
    o: &Obj,
    since: i32,
    owner: bool,
    create: bool,
) -> bool {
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
        let changed = if i == w::POSITION {
            o.changed
                .get(i..(i + 3).min(n))
                .and_then(|s| s.iter().copied().max())
                .unwrap_or(0)
        } else {
            o.changed.get(i).copied().unwrap_or(0)
        };
        if changed <= since {
            continue;
        }
        if owner
            && !create
            && i != w::STATE_AUTHORITY
            && (i < w::HEADER || changed > o.authority_tick)
        {
            continue;
        }
        put_uvar(b, (i - p) as u64);
        if i == w::POSITION {
            for k in 0..3 {
                put_ivar(b, o.words.get(i + k).copied().unwrap_or(0));
            }
        } else if i == w::ROTATION {
            b.extend_from_slice(&(o.words.get(i).copied().unwrap_or(0) as u32).to_le_bytes());
        } else {
            put_ivar(b, o.words.get(i).copied().unwrap_or(0));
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
pub(super) struct SentObj {
    pub(super) tick: i32,
    pub(super) create: bool,
    pub(super) create_in_flight: bool,
}

/// What one Game group carried, for when it's delivered or lost.
pub(super) struct Envelope {
    pub(super) objects: Vec<(u32, i32)>,
    pub(super) destroys: Vec<u32>,
    pub(super) messages: Vec<Msg>,
}

pub(super) struct GameGroup {
    pub(super) left: usize,
    pub(super) env: Envelope,
}

/// A packet in flight; Streaming ones are kept whole to be sent again.
pub(super) struct Flight {
    pub(super) seq: u16,
    pub(super) channel: u8,
    pub(super) group: u32,
    pub(super) packet: Vec<u8>,
}

/// One channel's incoming fragments.
#[derive(Default)]
pub(super) struct RecvChannel {
    pub(super) group: u32,
    pub(super) queue: BTreeMap<(u32, u32), (bool, Vec<u8>)>,
    pub(super) bytes: usize,
}

pub(super) struct Conn {
    pub(super) player: usize,
    pub(super) local_id: u64,
    pub(super) remote_id: u64,
    pub(super) counter: u32,
    pub(super) last_recv_ms: i64,
    // transport
    pub(super) send_seq: u16,
    pub(super) recv_seq: u16,
    pub(super) recv_mask: u64,
    pub(super) acks_dirty: bool,
    pub(super) window: VecDeque<Flight>,
    pub(super) game_group: u32,
    pub(super) game_groups: HashMap<u32, GameGroup>,
    pub(super) stream_group: u32,
    pub(super) stream_out: VecDeque<Vec<u8>>,
    pub(super) stream_resend: VecDeque<Vec<u8>>,
    pub(super) recv: [RecvChannel; 3],
    // simulation
    pub(super) objects: HashMap<u32, SentObj>,
    pub(super) object_cursor: u32,
    pub(super) destroys: Vec<u32>,
    pub(super) out: VecDeque<Msg>,
    pub(super) out_seq: u64,
    pub(super) in_seq: u64,
    pub(super) in_waiting: BTreeMap<u64, Msg>,
    pub(super) input_tick: i32,
    pub(super) input_offset: Ema,
    pub(super) packet_interval: Ema,
    pub(super) last_packet_ms: Option<i64>,
    pub(super) player_data: u32,
}

impl Conn {
    pub(super) fn new(
        player: usize,
        local_id: u64,
        remote_id: u64,
        counter: u32,
        now: i64,
    ) -> Conn {
        Conn {
            player,
            local_id,
            remote_id,
            counter,
            last_recv_ms: now,
            send_seq: 0,
            recv_seq: 0,
            recv_mask: 0,
            acks_dirty: false,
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

    pub(super) fn raw(&self) -> i32 {
        self.player as i32 + 1
    }

    /// False when the message was dropped: the queue is full of reliable ones.
    pub(super) fn queue(&mut self, mut m: Msg) -> bool {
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
    pub(super) fn group(&mut self, channel: u8, body: &[u8]) -> (u32, Vec<Vec<u8>>) {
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
                let h = Header {
                    kind: wire::NOTIFY_DATA | last,
                    channel,
                    group,
                    index: k as u32,
                    ..Header::default()
                };
                let mut p = h.bytes().to_vec();
                let start = (k * wire::MTU_DATA).min(body.len());
                let end = ((k + 1) * wire::MTU_DATA).min(body.len());
                if let Some(chunk) = body.get(start..end) {
                    p.extend_from_slice(chunk);
                }
                p
            })
            .collect();
        (group, packets)
    }

    /// Sends a packet: its sequence, and the acks of what this client sent.
    pub(super) fn push(&mut self, actor: i32, mut p: Vec<u8>, out: &mut Out) {
        if p.len() < wire::HEADER {
            return;
        }
        self.send_seq = self.send_seq.wrapping_add(1);
        if let Some(dst) = p.get_mut(4..6) {
            dst.copy_from_slice(&self.send_seq.to_le_bytes());
        }
        if let Some(dst) = p.get_mut(6..8) {
            dst.copy_from_slice(&self.recv_seq.to_le_bytes());
        }
        if let Some(dst) = p.get_mut(8..16) {
            dst.copy_from_slice(&self.recv_mask.to_le_bytes());
        }
        self.acks_dirty = false;
        let Some(channel) = p.get(2).copied() else {
            return;
        };
        let Some(group_bytes) = p.get(16..20).and_then(|b| b.try_into().ok()) else {
            return;
        };
        let group = u32::from_le_bytes(group_bytes);
        let packet = if channel == wire::STREAMING {
            p.clone()
        } else {
            Vec::new()
        };
        self.window.push_back(Flight {
            seq: self.send_seq,
            channel,
            group,
            packet,
        });
        out.push((actor, p));
    }

    pub(super) fn stream_bytes(&self) -> usize {
        self.stream_out
            .iter()
            .chain(self.stream_resend.iter())
            .map(|p| p.len())
            .sum()
    }
}

pub(super) fn disconnect(reason: u8) -> Vec<u8> {
    vec![wire::COMMAND, wire::DISCONNECT, reason, 0, 0, 0, 0, 0]
}
