use super::conn::*;
use super::handlers::*;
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
    pub(super) fn drain_notify(&mut self, out: &Out, allow_reliable: bool) -> Vec<(u8, Vec<u8>)> {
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
