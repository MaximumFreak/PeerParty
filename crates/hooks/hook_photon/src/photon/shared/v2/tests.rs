use std::ops::{Deref, DerefMut};

use super::super::test_client::{ClientBase, rpc};
use super::reliable::{RELIABLE_ID_SIZE, RELIABLE_SLICE_MAX, ReliableId};
use super::*;

/// A Fusion 2 client as far as the tests need.
struct Client {
    base: ClientBase,
    feedback: Vec<f64>,
    reliable_send_seq: u32,
    reliable_send_id: i32,
    reliable_recv_seq: u32,
    reliable_waiting: BTreeMap<u32, ReliableSlice>,
    /// Reassembled incoming reliable transfers, keyed by `(source, source_send)`.
    reliable_parts: HashMap<(i32, i32), Vec<u8>>,
    /// Completed incoming reliable transfers: `(source, target, key, payload)`.
    reliable: Vec<(i32, i32, [i32; 4], Vec<u8>)>,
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
            feedback: Vec::new(),
            reliable_send_seq: 0,
            reliable_send_id: 0,
            reliable_recv_seq: 0,
            reliable_waiting: BTreeMap::new(),
            reliable_parts: HashMap::new(),
            reliable: Vec::new(),
        }
    }

    /// Sends the objects this client holds (all words; with the header when `create`),
    /// destroys and messages, in one packet.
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

    fn packets(
        &mut self,
        objects: &[(u32, Vec<i32>, bool)],
        destroys: &[u32],
        msgs: Vec<Message>,
    ) -> Vec<Vec<u8>> {
        let mut wr = BitWriter::default();
        let head = Head {
            messages: msgs.len() as u8,
            cells: 0,
            updates: objects.len() as u8,
            destroys: destroys.len() as u8,
            tick: self.tick + 1,
        };
        wr.bytes(&head.bytes());
        for mut m in msgs {
            self.base.stamp_msg(&mut m);
            m.write(&mut wr);
        }
        wr.pad();
        for d in destroys {
            wr.varlen(u64::from(*d), 8);
        }
        let mut prev_id = 0i64;
        for (id, words, create) in objects {
            wr.varlen(zigzag(i64::from(*id) - prev_id), 6);
            prev_id = i64::from(*id);
            wr.bool(*create);
            if *create {
                for v in &words[1..w::HEADER] {
                    wr.bool(*v != 0);
                    if *v != 0 {
                        wr.varlen(zigzag(i64::from(*v)), 6);
                    }
                }
            }
            let block = trsp(words[w::FLAGS], words.len());
            let mut prev = if *create { w::HEADER - 1 } else { 0 };
            let mut i = w::HEADER;
            while i < words.len() {
                if block && i == w::TRSP {
                    wr.varlen((w::TRSP - prev) as u64, 4);
                    for k in 0..3 {
                        wr.varlen(zigzag(i64::from(words[w::TRSP + k])), 4);
                    }
                    wr.u32(words[w::TRSP + 3] as u32);
                    prev = w::TRSP_LAST;
                    i = w::TRSP_LAST + 1;
                    continue;
                }
                if words[i] != 0 {
                    wr.varlen((i - prev) as u64, 4);
                    wr.varlen(zigzag(i64::from(words[i])), 6);
                    prev = i;
                }
                i += 1;
            }
            wr.varlen(0, 4);
        }
        self.base.wrap_notify(packet::NOTIFY_DATA, &wr.data)
    }

    /// Encodes one `NOTIFY_RELIABLE` slice packet as Fusion 2's client sends it.
    fn reliable_packet(&mut self, id: ReliableId, payload: &[u8]) -> Vec<u8> {
        self.seq = self.seq.wrapping_add(1);
        let h = Notify {
            kind: packet::NOTIFY_RELIABLE,
            fragment: 0,
            seq: self.seq,
            ack: self.recv,
            mask: self.mask,
        };
        let mut b = Vec::with_capacity(packet::HEADER + RELIABLE_ID_SIZE + payload.len());
        b.extend_from_slice(&h.bytes());
        b.extend_from_slice(&id.bytes());
        b.extend_from_slice(payload);
        b
    }

    /// Sends reliable data as Fusion 2's client does (`SendReliableDataToPlayer` when
    /// `target >= 0`, `SendReliableDataToServer` when `target == -1`).
    fn send_reliable(
        &mut self,
        s: &mut Server,
        now: i64,
        master: i32,
        target: i32,
        key: [i32; 4],
        data: &[u8],
    ) {
        self.reliable_send_id += 1;
        let send_id = self.reliable_send_id;
        for chunk in data.chunks(RELIABLE_SLICE_MAX) {
            self.reliable_send_seq = self.reliable_send_seq.wrapping_add(1);
            let id = ReliableId {
                sequence: u64::from(self.reliable_send_seq),
                slice_len: chunk.len() as i32,
                total_len: data.len() as i32,
                source: self.player - 1,
                source_send: send_id,
                target,
                key,
                padding: 0,
            };
            let p = self.reliable_packet(id, chunk);
            let _ = s.packet(self.actor, &p, now, master);
        }
    }

    fn recv(&mut self, out: &Out) {
        for (kind, body) in self.base.drain_notify(out, true) {
            if kind == packet::NOTIFY_RELIABLE {
                self.read_reliable(&body);
            } else {
                self.read(&body);
            }
        }
    }

    /// Reads a `NOTIFY_RELIABLE` body as Fusion 2's `ReliableBuffer` + `NetworkRunner` do.
    fn read_reliable(&mut self, b: &[u8]) {
        let id = ReliableId::read(b).unwrap();
        let slice_len = id.slice_len as usize;
        let data = b[RELIABLE_ID_SIZE..RELIABLE_ID_SIZE + slice_len].to_vec();
        let seq = id.sequence as u32;
        let d = seq.wrapping_sub(self.reliable_recv_seq) as i32;
        assert!(
            d > 0,
            "unexpected duplicate/old reliable seq {seq} (at {})",
            self.reliable_recv_seq
        );
        let slice = ReliableSlice { id, data };
        let mut ready = Vec::new();
        if d == 1 {
            self.reliable_recv_seq = seq;
            ready.push(slice);
            while let Some(next) = self
                .reliable_waiting
                .remove(&self.reliable_recv_seq.wrapping_add(1))
            {
                self.reliable_recv_seq = self.reliable_recv_seq.wrapping_add(1);
                ready.push(next);
            }
        } else {
            self.reliable_waiting.insert(seq, slice);
        }
        for s in ready {
            let k = (s.id.source, s.id.source_send);
            let buf = self.reliable_parts.entry(k).or_default();
            buf.extend_from_slice(&s.data);
            if buf.len() == s.id.total_len as usize {
                let full = self.reliable_parts.remove(&k).unwrap();
                self.reliable
                    .push((s.id.source, s.id.target, s.id.key, full));
            }
        }
    }

    /// Reads a packet as Fusion 2's client does (Simulation.OnNotifyData).
    fn read(&mut self, b: &[u8]) {
        let mut r = BitReader::new(b);
        let head = Head::read(&mut r).unwrap();
        self.tick = head.tick;
        r.align();
        for _ in 0..head.messages {
            let m = Message::read(&mut r).unwrap();
            if !self.base.accept_msg(&m) {
                continue;
            }
            self.rpcs.push(m.data.clone());
        }
        r.align();
        self.feedback = (0..4)
            .map(|_| unzigzag(r.varlen(6).unwrap()) as f64 / 256.0)
            .collect();
        for _ in 0..head.destroys {
            let id = r.varlen(8).unwrap() as u32;
            self.objects.remove(&id);
            self.destroyed.push(id);
        }
        let mut id = 0i64;
        for _ in 0..head.updates {
            id += unzigzag(r.varlen(6).unwrap());
            let oid = id as u32;
            let mut at = 0;
            if r.bool().unwrap() {
                let mut h = vec![0i32; w::HEADER];
                h[0] = oid as i32;
                for v in h.iter_mut().skip(1) {
                    if r.bool().unwrap() {
                        *v = unzigzag(r.varlen(6).unwrap()) as i32;
                    }
                }
                let n = (h[w::COUNTS] & 0xffff) as usize;
                let o = self.objects.entry(oid).or_insert_with(|| vec![0; n]);
                o[..w::HEADER].copy_from_slice(&h);
                at = w::HEADER - 1;
            }
            let o = self
                .objects
                .get_mut(&oid)
                .expect("object update before its create header");
            let block = trsp(o[w::FLAGS], o.len());
            loop {
                let step = r.varlen(4).unwrap() as i32;
                if step <= 0 {
                    break;
                }
                at += step as usize;
                if block && at == w::TRSP {
                    for k in 0..3 {
                        o[w::TRSP + k] = unzigzag(r.varlen(4).unwrap()) as i32;
                    }
                    o[w::TRSP + 3] = r.u32().unwrap() as i32;
                    at = w::TRSP_LAST;
                    continue;
                }
                let v = unzigzag(r.varlen(6).unwrap()) as i32;
                if at >= w::READ_ONLY {
                    o[at] = v;
                }
            }
        }
        assert!(r.left() < 8, "{} bits left over", r.left());
    }

    /// The players its PlayerData objects list: (player, player object, actor).
    fn players(&self) -> Vec<(i32, i32, i32)> {
        self.objects
            .values()
            .filter(|o| (o[w::TYPE], o[w::TYPE + 1]) == PLAYER_DATA_TYPE)
            .map(|o| (o[w::HEADER], o[w::HEADER + 1], o[w::HEADER + 2]))
            .collect()
    }
}

fn server() -> Server {
    Server::new_v2([60, 60, 60, 60], 4)
}

fn object(id: u32, owner: i32, n: usize, value: i32, flags: i32) -> Vec<i32> {
    let mut o = vec![0; n];
    o[w::ID] = id as i32;
    o[w::COUNTS] = n as i32;
    o[w::TYPE] = 7;
    o[w::FLAGS] = flags;
    o[w::STATE_AUTHORITY] = owner;
    o[w::HEADER] = value;
    o
}

/// The first packet Fusion 2.0.9 got from the Fusion 1 layout started reading a
/// message 64 bits in: the body starts with the 8-byte header.
#[test]
fn a_packet_starts_with_the_header_then_messages() {
    let mut s = server();
    let mut a = Client::new(1);
    a.connect(&mut s, 0);
    let out = s.tick(20);
    let (_, p) = out.iter().find(|(to, _)| *to == 1).unwrap();
    let body = &p[packet::HEADER..];
    let head = Head::read(&mut BitReader::new(body)).unwrap();
    assert_eq!((head.messages, head.cells, head.destroys), (0, 0, 0));
    assert_eq!(head.tick, s.core.tick);
    // The runtime config, scene info, physics info and a's player data.
    assert_eq!(head.updates, 4);
    a.recv(&out);
    let rc = &a.objects[&RUNTIME_CONFIG];
    assert_eq!(&rc[rc::TICK_RATES..rc::TICK_RATES + 4], &[60, 60, 60, 60]);
    assert_eq!(rc[rc::PLAYER_MAX], 4);
    assert_eq!(rc[rc::TOPOLOGY], TOPOLOGY_SHARED);
    assert_eq!(rc[rc::MASTER], a.player, "actor 1 is the room's master");
    assert_eq!(a.objects[&SCENE_INFO][w::STATE_AUTHORITY], MASTER_CLIENT);
    assert_eq!(a.objects[&SCENE_INFO].len(), w::HEADER + 13);
    assert_eq!(a.objects[&RUNTIME_CONFIG][w::FLAGS], f::STRUCT);
    assert_eq!(a.players(), vec![(a.player, 0, 1)]);
}

#[test]
fn players_join_and_see_each_others_objects() {
    let mut s = server();
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 5);
    assert_eq!((a.player, b.player), (1, 2));
    let id = a.counter << 19 | 1;
    let o = object(id, a.player, 40, 77, 2);
    a.send(&mut s, 10, &[(id, o.clone(), true)], &[], vec![]);
    let out = s.tick(20);
    a.recv(&out);
    b.recv(&out);
    assert_eq!(b.objects[&id][w::HEADER], 77);
    assert_eq!(b.objects[&id][w::STATE_AUTHORITY], a.player);
    assert_eq!(b.players(), vec![(1, 0, 1), (2, 0, 2)]);

    // An update reaches b; b can't change a's object.
    let mut o2 = o.clone();
    o2[w::HEADER] = 78;
    a.send(&mut s, 30, &[(id, o2, false)], &[], vec![]);
    let mut forged = o.clone();
    forged[w::HEADER] = 1;
    b.send(&mut s, 31, &[(id, forged, false)], &[], vec![]);
    a.ack(&mut s, 32);
    b.ack(&mut s, 32);
    let out = s.tick(40);
    b.recv(&out);
    assert_eq!(b.objects[&id][w::HEADER], 78);

    // The player object, by message.
    let mut set = Message::internal(kind::SET_PLAYER_OBJECT, &[id as i32], 3, None);
    set.flags |= msg::TARGET_SERVER;
    a.send(&mut s, 45, &[], &[], vec![set]);
    b.ack(&mut s, 46);
    let out = s.tick(60);
    b.recv(&out);
    assert_eq!(b.players(), vec![(1, id as i32, 1), (2, 0, 2)]);

    // a leaves: its object goes (DestroyWhenStateAuthorityLeaves), and its player data
    // with it; b is the master client now.
    s.packet(a.actor, &[packet::COMMAND, packet::DISCONNECT, 3], 61, 2);
    b.ack(&mut s, 62);
    let out = s.tick(80);
    b.recv(&out);
    assert!(!b.objects.contains_key(&id));
    assert_eq!(b.players(), vec![(2, 0, 2)]);
    assert_eq!(b.objects[&RUNTIME_CONFIG][rc::MASTER], b.player);
}

#[test]
fn the_master_client_writes_the_scene_info() {
    let mut s = server();
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 0);
    let mut scene = vec![0; w::HEADER + 13];
    scene[w::HEADER] = 1;
    scene[w::HEADER + 1] = 42;
    let mut forged = scene.clone();
    forged[w::HEADER + 1] = 666;
    // b isn't the master (actor 1 is): its write doesn't count.
    b.send(&mut s, 5, &[(SCENE_INFO, forged, false)], &[], vec![]);
    a.send(&mut s, 6, &[(SCENE_INFO, scene, false)], &[], vec![]);
    let out = s.tick(20);
    b.recv(&out);
    assert_eq!(b.objects[&SCENE_INFO][w::HEADER + 1], 42);
    assert!(
        s.log.iter().any(|l| l.contains("scene info from player 0")),
        "{:?}",
        s.log
    );
}

#[test]
fn transforms_go_as_their_block() {
    let mut s = server();
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 0);
    let id = a.counter << 19 | 3;
    let mut o = object(id, a.player, 40, 5, f::HAS_MAIN_TRSP);
    o[w::TRSP..w::TRSP + 4].copy_from_slice(&[1024, -2048, 7, 0x7abc_def0]);
    o[w::TRSP_LAST + 1] = 99;
    a.send(&mut s, 1, &[(id, o, true)], &[], vec![]);
    let out = s.tick(20);
    b.recv(&out);
    let got = &b.objects[&id];
    assert_eq!(&got[w::TRSP..w::TRSP + 4], &[1024, -2048, 7, 0x7abc_def0]);
    assert_eq!(got[w::TRSP_LAST + 1], 99);
    assert_eq!(got[w::HEADER], 5);
}

#[test]
fn lost_packets_are_resent_and_rpcs_routed() {
    let mut s = Server::new_v2([30, 30, 30, 30], 4);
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
    assert_eq!(b.objects.get(&id).map(|o| o[w::HEADER]), Some(5));
    assert_eq!(b.rpcs, vec![b"all".to_vec()]);
    assert_eq!(c.rpcs, vec![b"all".to_vec(), b"to c".to_vec()]);
}

#[test]
fn authority_moves_on_request() {
    let mut s = server();
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 0);
    let id = a.counter << 19 | 1;
    a.send(
        &mut s,
        1,
        &[(
            id,
            object(id, a.player, 30, 1, f::ALLOW_STATE_AUTHORITY_OVERRIDE),
            true,
        )],
        &[],
        vec![],
    );
    let out = s.tick(20);
    a.recv(&out);
    a.ack(&mut s, 21);
    let mut req = Message::internal(kind::REQUEST_STATE_AUTHORITY, &[id as i32, 1], 3, None);
    req.flags |= msg::TARGET_SERVER;
    b.send(&mut s, 25, &[], &[], vec![req]);
    let out = s.tick(40);
    a.recv(&out);
    assert_eq!(a.objects[&id][w::STATE_AUTHORITY], b.player);
    a.ack(&mut s, 41);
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
    assert_eq!(a.objects[&id][w::HEADER], 9);
}

#[test]
fn big_states_go_over_several_packets() {
    let mut s = Server::new_v2([60, 60, 60, 60], 2);
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 0);
    // More objects than a packet header can count (255), and more than 4 KB of them.
    let objects: Vec<(u32, Vec<i32>, bool)> = (1..300)
        .map(|i| {
            let id = a.counter << 19 | i;
            let mut o = object(id, a.player, 30, 0, 0);
            for (k, v) in o.iter_mut().enumerate().skip(w::HEADER) {
                *v = 1000 + (i as i32) * 7 + k as i32;
            }
            (id, o, true)
        })
        .collect();
    for (n, chunk) in objects.chunks(100).enumerate() {
        a.send(&mut s, 1 + n as i64, chunk, &[], vec![]);
    }
    for t in 0..12 {
        let out = s.tick(20 + t * 20);
        assert!(out.iter().filter(|(to, _)| *to == b.actor).count() >= 1);
        b.recv(&out);
        b.ack(&mut s, 25 + t * 20);
    }
    for (id, o, _) in &objects {
        assert_eq!(
            b.objects.get(id).map(|x| x[w::HEADER + 5]),
            Some(o[w::HEADER + 5])
        );
    }
}

#[test]
fn a_client_object_never_seen_without_its_header_stops_the_read() {
    let mut s = server();
    let mut a = Client::new(1);
    a.connect(&mut s, 0);
    let id = a.counter << 19 | 9;
    a.send(
        &mut s,
        1,
        &[(id, object(id, a.player, 30, 1, 0), false)],
        &[],
        vec![rpc(b"x", None)],
    );
    assert!(!s.objects.contains_key(&id));
    assert!(
        s.log
            .iter()
            .any(|l| l.contains("didn't parse (its objects")),
        "{:?}",
        s.log
    );
}

#[test]
fn rates_resolve_from_the_selection() {
    assert_eq!(resolve_rates(60, 0, 0, 0), [60, 60, 60, 60]);
    assert_eq!(resolve_rates(64, 1, 0, 2), [64, 64, 32, 16]);
    assert_eq!(fixed(-0.5 / 256.0), zigzag(-1));
    assert_eq!(fixed(0.010), zigzag(3));
}

#[test]
fn reliable_data_reaches_its_target_player() {
    let mut s = server();
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 5);
    let p1_info = br#"{"Platform":1,"Username":"Alice","PlatformUserId":"76561201321775147"}"#;
    b.send_reliable(&mut s, 10, 1, 0, [20, 0, 0, 1], p1_info);
    let out = s.tick(20);
    a.recv(&out);
    b.recv(&out);
    assert_eq!(a.reliable, vec![(1, 0, [20, 0, 0, 1], p1_info.to_vec())]);
    assert!(b.reliable.is_empty());
    assert!(
        s.log.iter().any(|l| l.contains("reliable data from player 1 to player 0 (actor 1): 70 bytes, key [20, 0, 0, 1], send #1")),
        "{:?}",
        s.log
    );

    let all_info = br#"[{"Platform":1,"Username":"Host"},{"Platform":1,"Username":"Alice"}]"#;
    a.send_reliable(&mut s, 30, 1, 1, [21, 0, 0, 0], all_info);
    let out = s.tick(40);
    a.recv(&out);
    b.recv(&out);
    assert_eq!(b.reliable, vec![(0, 1, [21, 0, 0, 0], all_info.to_vec())]);
    assert!(
        s.log.iter().any(|l| l.contains("reliable data from player 0 to player 1 (actor 2): 68 bytes, key [21, 0, 0, 0], send #1")),
        "{:?}",
        s.log
    );
}

#[test]
fn reliable_data_to_server_goes_to_the_master_client() {
    let mut s = server();
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 5);
    // SendReliableDataToServer sets target = -1 (PlayerRef.None.PlayerId).
    b.send_reliable(&mut s, 10, 1, -1, [20, 0, 0, 1], b"hello host");
    let out = s.tick(20);
    a.recv(&out);
    b.recv(&out);
    assert_eq!(
        a.reliable,
        vec![(1, 0, [20, 0, 0, 1], b"hello host".to_vec())]
    );
    assert!(
        s.log
            .iter()
            .any(|l| l
                .contains("reliable data from player 1 to session -> master player 0 (actor 1)")),
        "{:?}",
        s.log
    );

    // Master leaves; actor 2 (player 1) becomes master and receives a third player's ToServer data.
    s.packet(a.actor, &[packet::COMMAND, packet::DISCONNECT, 3], 25, 2);
    let mut c = Client::new(3);
    c.connect(&mut s, 30);
    c.send_reliable(&mut s, 35, 2, -1, [20, 0, 0, 0], b"to new master");
    let out = s.tick(40);
    b.recv(&out);
    assert_eq!(
        b.reliable,
        vec![(0, 1, [20, 0, 0, 0], b"to new master".to_vec())]
    );
}

#[test]
fn reliable_data_reorders_resequences_per_receiver_and_resends_on_loss() {
    let mut s = Server::new_v2([30, 30, 30, 30], 4);
    let (mut a, mut b, mut c) = (Client::new(1), Client::new(2), Client::new(3));
    a.connect(&mut s, 0);
    b.connect(&mut s, 0);
    c.connect(&mut s, 0);

    // b sends a 2-slice payload to a, but slice 2 arrives before slice 1.
    let id1 = ReliableId {
        sequence: 1,
        slice_len: 5,
        total_len: 10,
        source: 1,
        source_send: 1,
        target: 0,
        key: [1, 2, 3, 4],
        padding: 0,
    };
    let id2 = ReliableId {
        sequence: 2,
        slice_len: 5,
        total_len: 10,
        source: 1,
        source_send: 1,
        target: 0,
        key: [1, 2, 3, 4],
        padding: 0,
    };
    let p2 = b.reliable_packet(id2, b"world");
    let p1 = b.reliable_packet(id1, b"hello");
    s.packet(b.actor, &p2, 5, 1);
    // Held back until slice 1 arrives.
    let out = s.tick(40);
    a.recv(&out);
    assert!(a.reliable.is_empty());

    // Now slice 1 arrives, and c also sends its own sequence #1 to a.
    s.packet(b.actor, &p1, 45, 1);
    c.send_reliable(&mut s, 46, 1, 0, [9, 0, 0, 0], b"from c");
    // Drop the first NOTIFY_RELIABLE packet to a, deliver the rest, then ack only what arrived.
    let out = s.tick(80);
    let mut dropped_one = false;
    let partial: Out = out
        .into_iter()
        .filter(|(to, p)| {
            if *to == a.actor && p[0] == packet::NOTIFY_RELIABLE && !dropped_one {
                dropped_one = true;
                return false;
            }
            true
        })
        .collect();
    assert!(dropped_one);
    a.recv(&partial);
    // a got slices 2 and 3 out of order (buffered in a.reliable_waiting), still missing slice 1.
    assert!(a.reliable.is_empty());
    a.ack(&mut s, 85);

    // Next tick resends the lost slice 1; a delivers both transfers cleanly with monotonic sequences 1, 2, 3.
    let out = s.tick(120);
    a.recv(&out);
    assert_eq!(a.reliable_recv_seq, 3);
    assert_eq!(
        a.reliable,
        vec![
            (1, 0, [1, 2, 3, 4], b"helloworld".to_vec()),
            (2, 0, [9, 0, 0, 0], b"from c".to_vec())
        ]
    );
}

#[test]
fn reliable_data_oversized_slice_is_resliced_unfragmented() {
    let mut s = server();
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 0);
    let big: Vec<u8> = (0..2500).map(|i| (i % 251) as u8).collect();
    let id = ReliableId {
        sequence: 1,
        slice_len: big.len() as i32,
        total_len: big.len() as i32,
        source: 1,
        source_send: 1,
        target: 0,
        key: [7, 8, 9, 10],
        padding: 0,
    };
    let p = b.reliable_packet(id, &big);
    s.packet(b.actor, &p, 5, 1);
    let out = s.tick(20);
    let rel_pkts: Vec<&Vec<u8>> = out
        .iter()
        .filter(|(to, p)| *to == a.actor && p[0] == packet::NOTIFY_RELIABLE)
        .map(|(_, p)| p)
        .collect();
    assert_eq!(
        rel_pkts.len(),
        3,
        "2500 bytes splits into 1088 + 1088 + 324"
    );
    assert!(rel_pkts.iter().all(
        |p| p[1] == 0 && p.len() <= packet::HEADER + RELIABLE_ID_SIZE + RELIABLE_SLICE_MAX
    ));
    a.recv(&out);
    assert_eq!(a.reliable, vec![(1, 0, [7, 8, 9, 10], big)]);
}

#[test]
fn fuzz_relayed_packets() {
    use crate::photon::tests::{Rng, rounds};
    let mut s = server();
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 0);
    let base = a.counter << 19;
    let mut trsp_obj = object(base | 3, a.player, 40, 1, f::HAS_MAIN_TRSP);
    trsp_obj[w::TRSP] = 5;
    let mut seeds = a.packets(
        &[
            (base | 1, object(base | 1, 1, 64, 5, 0), true),
            (base | 3, trsp_obj, true),
        ],
        &[],
        vec![rpc(b"r", None)],
    );
    seeds.extend(b.packets(&[], &[base | 1], vec![]));
    seeds.extend(a.packets(
        &[(base | 1, object(base | 1, 1, 64, 7, 0), false)],
        &[],
        vec![],
    ));
    let rel_id = ReliableId {
        sequence: 1,
        slice_len: 12,
        total_len: 12,
        source: 1,
        source_send: 1,
        target: 0,
        key: [20, 0, 0, 1],
        padding: 0,
    };
    seeds.push(b.reliable_packet(rel_id, b"reliablefuzz"));
    let mut rng = Rng(0x5eed_0205);
    for i in 0..rounds() {
        let now = 10 + i as i64;
        let p = rng.mutate(&seeds[i % seeds.len()]);
        let _ = s.packet(1 + (i % 3) as i32, &p, now, 1);
        if i % 16 == 0 {
            let _ = s.tick(now);
        }
    }
    let words: usize = s.objects.values().map(|o| o.words.len()).sum();
    assert!(words <= ROOM_WORDS, "{words} words held");
}

#[test]
fn truncated_reliable_id_returns_none() {
    assert_eq!(ReliableId::read(&[]), None);
    assert_eq!(ReliableId::read(&[0u8; RELIABLE_ID_SIZE - 1]), None);
}

#[test]
fn v2_owner_echo_in_flight_create_and_timing_parity() {
    let mut s = server();
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 0);
    let init = s.tick(20);
    a.recv(&init);
    b.recv(&init);
    a.ack(&mut s, 21);
    b.ack(&mut s, 21);

    // Creator creates an object and mutates it: not echoed back to creator.
    let id = a.counter << 19 | 50;
    let o1 = object(id, a.player, 40, 11, 0);
    a.send(&mut s, 25, &[(id, o1.clone(), true)], &[], vec![]);
    let out1 = s.tick(40);
    // b's create is now in flight; do NOT ack b yet.
    assert!(s.conns[&b.actor].objects[&id].create_in_flight);
    a.objects.get_mut(&id).unwrap()[w::HEADER] = 777;
    a.recv(&out1);
    assert_eq!(
        a.objects[&id][w::HEADER],
        777,
        "creator must not receive echoed create"
    );

    // Mutate while b's create is still in flight: b must not receive a duplicate create header.
    let mut o2 = o1;
    o2[w::HEADER] = 22;
    a.send(&mut s, 45, &[(id, o2, false)], &[], vec![]);
    let out2 = s.tick(60);
    a.recv(&out2);
    assert_eq!(
        a.objects[&id][w::HEADER],
        777,
        "owner must not receive echoed mutations"
    );
    let (_, b_pkt2) = out2.iter().find(|(to, _)| *to == b.actor).unwrap();
    let head2 = Head::read(&mut BitReader::new(&b_pkt2[packet::HEADER..])).unwrap();
    assert_eq!(
        head2.updates, 0,
        "in-flight unconfirmed create must not resend every tick"
    );

    // Timing: backward jump > 8 resets input_tick, non-positive tick ignored.
    s.timing_v2(a.actor, 40, 100);
    assert_eq!(s.conns[&a.actor].input_tick, 40);
    s.timing_v2(a.actor, 0, 110);
    assert_eq!(s.conns[&a.actor].input_tick, 40);
    s.timing_v2(a.actor, 20, 120);
    assert_eq!(s.conns[&a.actor].input_tick, 20);
}

#[test]
fn v2_trsp_pre_authority_update_not_dropped_by_post_transfer_write() {
    let mut s = server();
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(&mut s, 0);
    b.connect(&mut s, 0);
    let init = s.tick(20);
    a.recv(&init);
    b.recv(&init);
    a.ack(&mut s, 21);
    b.ack(&mut s, 21);

    let id = a.counter << 19 | 55;
    let mut o = object(id, a.player, 40, 1, f::HAS_MAIN_TRSP);
    o[w::TRSP..w::TRSP + 4].copy_from_slice(&[10, 20, 30, 40]);
    a.send(&mut s, 25, &[(id, o, true)], &[], vec![]);
    let out1 = s.tick(40);
    b.recv(&out1);
    b.ack(&mut s, 41);
    assert_eq!(b.objects[&id][w::TRSP], 10);

    // Simulate a pre-transfer TRSP word (at t1 <= authority_tick) plus a post-transfer
    // owner write to another TRSP word (at t2 > authority_tick) before b receives t1.
    let since = s.conns[&b.actor].objects[&id].tick;
    let b_raw = s.conns[&b.actor].raw_player();
    let t1 = since + 1;
    let t2 = since + 2;
    let obj = s.objects.get_mut(&id).unwrap();
    obj.set(w::TRSP, 111, t1);
    obj.set_authority(b_raw, t1);
    obj.set(w::TRSP + 1, 222, t2);

    let out2 = s.tick(60);
    b.recv(&out2);
    assert_eq!(
        b.objects[&id][w::TRSP],
        111,
        "pre-authority TRSP word must not be dropped when another TRSP word changed after transfer"
    );
    assert_eq!(b.objects[&id][w::TRSP + 1], 222);
}
