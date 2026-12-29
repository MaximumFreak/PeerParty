use super::conn::*;
use super::handlers::*;
use super::*;

use std::ops::{Deref, DerefMut};

use super::test_client::{ClientBase, rpc};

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
        s.log
            .iter()
            .any(|l| l.contains("gap:") && l.contains("before Connect") && l.contains("0xfa/250")),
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

#[test]
fn fragment_reassembly_accounts_for_payload_not_header() {
    let cap = FRAGMENTS_MAX * packet::MTU;
    let mut s = Server::new(60, 4);
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 0);

    // Pre-fill fragment 1 so buf.len() leaves exactly one full MTU payload of headroom.
    let payload = packet::MTU - packet::HEADER;
    let seq = 42u16;
    let mut frag1 = vec![0u8; cap - payload];
    frag1[..packet::HEADER].copy_from_slice(
        &Notify {
            kind: packet::NOTIFY_DATA,
            fragment: 1,
            seq,
            ack: 0,
            mask: 0,
        }
        .bytes(),
    );
    let mut out = Out::new();
    s.notify(a.actor, &frag1, 100, 1, &mut out);
    assert_eq!(
        s.conns[&a.actor].fragments.as_ref().map(|f| f.2.len()),
        Some(cap - payload)
    );

    // Final fragment whose payload brings buf.len() exactly to cap must succeed even though
    // buf.len() + frag2.len() exceeds cap by packet::HEADER bytes.
    let mut frag2 = vec![0u8; packet::MTU];
    frag2[..packet::HEADER].copy_from_slice(
        &Notify {
            kind: packet::NOTIFY_DATA,
            fragment: 0x80 | 2,
            seq,
            ack: 0,
            mask: 0,
        }
        .bytes(),
    );
    s.notify(a.actor, &frag2, 101, 1, &mut out);
    assert_eq!(s.conns[&a.actor].recv_seq, seq);
    assert!(s.conns[&a.actor].fragments.is_none());

    // A fragment pushing buf.len() 1 byte past cap must be rejected and clear the buffer.
    let seq2 = 43u16;
    frag1[..packet::HEADER].copy_from_slice(
        &Notify {
            kind: packet::NOTIFY_DATA,
            fragment: 1,
            seq: seq2,
            ack: 0,
            mask: 0,
        }
        .bytes(),
    );
    s.notify(a.actor, &frag1, 102, 1, &mut out);
    let mut frag_over = vec![0u8; packet::MTU + 1];
    frag_over[..packet::HEADER].copy_from_slice(
        &Notify {
            kind: packet::NOTIFY_DATA,
            fragment: 0x80 | 2,
            seq: seq2,
            ack: 0,
            mask: 0,
        }
        .bytes(),
    );
    s.notify(a.actor, &frag_over, 103, 1, &mut out);
    assert_eq!(s.conns[&a.actor].recv_seq, seq);
    assert!(s.conns[&a.actor].fragments.is_none());
}
