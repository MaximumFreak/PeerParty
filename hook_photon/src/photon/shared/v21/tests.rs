use super::super::distance;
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
    fn body(
        &mut self,
        objects: &[(u32, &[(usize, i32)])],
        destroys: &[u32],
        msgs: Vec<Msg>,
    ) -> Vec<u8> {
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
            let last = if k + 1 == chunks.len() {
                wire::LAST_FRAG
            } else {
                0
            };
            let h = Header {
                kind: wire::NOTIFY_DATA | last,
                channel,
                seq: self.seq,
                ack: self.recv,
                mask: self.mask,
                group,
                index: k as u32,
            };
            let mut p = h.bytes().to_vec();
            p.extend_from_slice(c);
            out.extend(s.packet(self.actor, &p, now, 1));
        }
        out
    }

    fn sim(
        &mut self,
        s: &mut Server,
        now: i64,
        objects: &[(u32, &[(usize, i32)])],
        destroys: &[u32],
        msgs: Vec<Msg>,
    ) -> Out {
        let b = self.body(objects, destroys, msgs);
        self.send(s, now, wire::GAME, &b)
    }

    /// An acks-only packet.
    fn ack(&mut self, s: &mut Server, now: i64) {
        self.seq = self.seq.wrapping_add(1);
        let h = Header {
            kind: wire::NOTIFY_ACKS,
            seq: self.seq,
            ack: self.recv,
            mask: self.mask,
            ..Header::default()
        };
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
            assert!(
                h.group > self.recv_group[h.channel as usize],
                "group {} on {} again",
                h.group,
                h.channel
            );
            self.frags.insert(
                (h.channel, h.group, h.index),
                (h.last(), p[wire::HEADER..].to_vec()),
            );
            let ch = h.channel;
            let g = h.group;
            let n = self.frags.range((ch, g, 0)..(ch, g + 1, 0)).count() as u32;
            if self
                .frags
                .range((ch, g, 0)..(ch, g + 1, 0))
                .any(|(_, (l, _))| *l)
                && self
                    .frags
                    .range((ch, g, 0)..(ch, g + 1, 0))
                    .last()
                    .unwrap()
                    .0
                    .2
                    + 1
                    == n
            {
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
        self.objects
            .get(&id)
            .and_then(|o| o.get(&i))
            .copied()
            .unwrap_or(0)
    }
}

fn rpc(flags: u8, target: i32, payload: &[u8]) -> Msg {
    Msg {
        flags,
        source: 0,
        target,
        kind: 77,
        object: (0, 0),
        key: [0; 4],
        tick: 0,
        seq: 0,
        payload: payload.to_vec(),
    }
}

fn internal_msg(kind: u32, body: &[u32]) -> Msg {
    let payload: Vec<u8> = body.iter().flat_map(|v| v.to_le_bytes()).collect();
    Msg {
        kind,
        ..rpc(mflag::INTERNAL | mflag::RELIABLE, INVALID, &payload)
    }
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
    vec![
        (1, 60 | 1 << 16),
        (2, 5),
        (6, 8),
        (7, 0),
        (8, -3),
        (22, 1024),
        (23, -2048),
        (24, x),
        (25, 0x1234_5678),
        (40, 7),
        (59, 3),
    ]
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
    assert_eq!(
        (34..38)
            .map(|i| a.word(RUNTIME_CONFIG, i))
            .collect::<Vec<_>>(),
        vec![60, 30, 30, 30]
    );
    assert_eq!(
        (
            a.word(RUNTIME_CONFIG, 38),
            a.word(RUNTIME_CONFIG, 39),
            a.word(RUNTIME_CONFIG, 42)
        ),
        (1, 4, 2)
    );
    assert!([2, 3].contains(&a.word(RUNTIME_CONFIG, rc::MASTER)));
    assert_eq!(
        (
            a.word(SCENE_INFO, w::COUNTS),
            a.word(SCENE_INFO, w::STATE_AUTHORITY)
        ),
        (47, MASTER_CLIENT)
    );
    assert_eq!(a.word(PHYSICS_INFO, w::COUNTS), 44);
    // Everyone's player data: (1, 2) structs with the PlayerRef and actor from word 34.
    let pds: Vec<(i32, i32)> = a
        .objects
        .values()
        .filter(|o| o.get(&2) == Some(&1) && o.get(&3) == Some(&2))
        .map(|o| (o[&34], o[&36]))
        .collect();
    assert_eq!(pds.len(), 2);
    assert!(pds.contains(&(3, 7)) && pds.contains(&(2, 8)), "{pds:?}");
    // The first packet: Game channel group 1.
    let out = s.tick(80);
    let h = Header::read(&out.iter().find(|(x, _)| *x == 7).unwrap().1).unwrap();
    assert_eq!(
        (h.channel, h.group, h.last()),
        (wire::GAME, 2, true),
        "a group a tick"
    );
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
    a.sim(
        &mut s,
        10,
        &[(fixed, &object(fixed, 1)), (open, &ow)],
        &[],
        vec![],
    );
    run(&mut s, 40, &mut [&mut a, &mut b]);
    let req = |id| internal_msg(internal::REQUEST_STATE_AUTHORITY, &[id, 1]);
    b.sim(&mut s, 50, &[], &[], vec![req(fixed), req(open)]);
    run(&mut s, 80, &mut [&mut a, &mut b]);
    assert_eq!(b.word(fixed, w::STATE_AUTHORITY), a.raw);
    assert_eq!(b.word(open, w::STATE_AUTHORITY), b.raw);
    assert_eq!(
        a.word(open, w::STATE_AUTHORITY),
        b.raw,
        "the one that had it hears"
    );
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
    c.sim(
        &mut s,
        45,
        &[],
        &[],
        vec![rpc(2 | mflag::RELIABLE, INVALID, b"c0")],
    );
    let mut spoofed = rpc(2 | mflag::RELIABLE, INVALID, b"all");
    spoofed.source = 9;
    let to_b = rpc(2 | mflag::RELIABLE | mflag::HAS_TARGET_PLAYER, b.raw, b"b");
    let to_server = rpc(2 | mflag::RELIABLE | mflag::HAS_TARGET_PLAYER, NONE, b"srv");
    let unreliable = rpc(2 | mflag::TICK_ALIGNED, INVALID, b"u");
    a.sim(
        &mut s,
        50,
        &[],
        &[],
        vec![
            spoofed,
            to_b,
            to_server,
            Msg {
                tick: 5,
                ..unreliable
            },
        ],
    );
    run(&mut s, 80, &mut [&mut a, &mut b, &mut c]);
    let seen = |x: &Client| {
        x.msgs
            .iter()
            .map(|m| (m.payload.clone(), m.source, m.seq))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        seen(&a),
        vec![(b"c0".to_vec(), c.raw, 1)],
        "nothing back to the sender"
    );
    assert_eq!(
        seen(&b),
        vec![
            (b"c0".to_vec(), c.raw, 1),
            (b"all".to_vec(), a.raw, 2),
            (b"b".to_vec(), a.raw, 3),
            (b"u".to_vec(), a.raw, 0)
        ]
    );
    assert_eq!(
        seen(&c),
        vec![(b"all".to_vec(), a.raw, 1), (b"u".to_vec(), a.raw, 0)]
    );
    assert_eq!(b.msgs[3].tick, 5);
    // A reliable message sent again (its packet lost on the way) isn't taken twice.
    a.msg_seq -= 3;
    a.sim(
        &mut s,
        90,
        &[],
        &[],
        vec![rpc(2 | mflag::RELIABLE, INVALID, b"all")],
    );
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
    a.sim(
        &mut s,
        50,
        &[(id, &object(id, 5))],
        &[],
        vec![rpc(2 | mflag::RELIABLE, INVALID, b"r")],
    );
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
    assert_eq!(
        b.msgs
            .iter()
            .map(|m| (m.payload.clone(), m.seq))
            .collect::<Vec<_>>(),
        vec![(b"r".to_vec(), 1)]
    );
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
    let h = Header {
        kind: wire::NOTIFY_DATA,
        channel: wire::GAME,
        seq: a.seq,
        ack: a.recv,
        mask: a.mask,
        group: g,
        index: 0,
    };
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
    data[4..8].copy_from_slice(&(3000i32).to_le_bytes());
    data[12..16].copy_from_slice(&b.raw.to_le_bytes());
    data.extend((0..3000).map(|i| i as u8));
    a.send(&mut s, 50, wire::STREAMING, &data);
    // The first try is lost on the way to b.
    let out = s.tick(80);
    assert_eq!(
        out.iter()
            .filter(|(x, p)| *x == 2 && p[2] == wire::STREAMING)
            .count(),
        3
    );
    run(&mut s, 120, &mut [&mut a, &mut b]);
    assert!(b.streams.is_empty());
    run(&mut s, 160, &mut [&mut a, &mut b]);
    assert_eq!(b.streams.len(), 1);
    let got = &b.streams[0];
    assert_eq!(
        i32::from_le_bytes(got[8..12].try_into().unwrap()),
        a.raw,
        "the sender's player"
    );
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
    a.sim(
        &mut s,
        10,
        &[(gone, &gw), (kept, &object(kept, 1))],
        &[],
        vec![],
    );
    run(&mut s, 40, &mut [&mut a, &mut b]);
    let pd = *b
        .objects
        .iter()
        .find(|(_, o)| o.get(&36) == Some(&1))
        .unwrap()
        .0;
    s.left(1);
    run(&mut s, 80, &mut [&mut b]);
    assert!(
        b.destroyed.contains(&gone) && b.destroyed.contains(&pd) && !b.destroyed.contains(&kept)
    );
    assert_eq!(b.word(kept, w::STATE_AUTHORITY), NONE);
    assert_eq!(
        b.word(RUNTIME_CONFIG, rc::MASTER),
        b.raw,
        "the master client is who's left"
    );
}

#[test]
fn time_feedback_preserves_sign_aligns_asymmetric_ticks_and_clamps_stalls() {
    let mut s = Server::new([32, 16, 16, 16], 4);
    let _a = Client::connect(1, &mut s, 1000);
    // At 16 Hz server / 32 Hz client (step = 2), t = 2000 ms is 16 server steps -> tick 33.
    let _ = s.tick(2000);
    assert_eq!(s.core.tick, 33);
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
    assert!(
        body.len() > split,
        "test object must span at least 2 fragments"
    );
    a.seq += 1;
    let seq1 = a.seq;
    let mut p1 = Header {
        kind: wire::NOTIFY_DATA,
        channel: wire::GAME,
        seq: seq1,
        ack: a.recv,
        mask: a.mask,
        group: g,
        index: 0,
    }
    .bytes()
    .to_vec();
    p1.extend_from_slice(&body[..split]);
    a.seq += 1;
    let seq2 = a.seq;
    let mut p2 = Header {
        kind: wire::NOTIFY_DATA | wire::LAST_FRAG,
        channel: wire::GAME,
        seq: seq2,
        ack: a.recv,
        mask: a.mask,
        group: g,
        index: 1,
    }
    .bytes()
    .to_vec();
    p2.extend_from_slice(&body[split..]);
    // Deliver fragment 2 before fragment 1; both should be accepted and reassembled.
    s.packet(1, &p2, 50, 1);
    s.packet(1, &p1, 55, 1);
    // Duplicate of fragment 1 is ignored.
    s.packet(1, &p1, 56, 1);
    assert!(
        s.objects.contains_key(&id),
        "reordered fragments should assemble object"
    );
    // 2. While b's create for `id` is in flight, the next server tick must not resend it whole.
    let out1 = s.tick(80);
    assert!(out1.iter().any(|(x, p)| *x == 2 && p[2] == wire::GAME));
    assert!(s.conns[&2].objects[&id].create_in_flight);
    let out2 = s.tick(120);
    let b_bytes_tick2: usize = out2
        .iter()
        .filter(|(x, p)| *x == 2 && p[2] == wire::GAME)
        .map(|(_, p)| p.len())
        .sum();
    assert!(
        b_bytes_tick2 < 200,
        "in-flight create should not be re-serialized on the next tick (got {b_bytes_tick2} bytes)"
    );
    // 3. Room reuse clamps surviving objects' changed ticks when tick resets to 1.
    s.left(1);
    s.left(2);
    assert!(s.core.started_ms.is_none());
    let _c = Client::connect(3, &mut s, 5000);
    assert_eq!(s.core.tick, 1);
    for o in s.objects.values() {
        assert!(o.authority_tick <= 2);
        assert!(o.changed.iter().all(|&t| t <= 2));
    }
}

#[test]
fn truncated_v21_wire_inputs_return_none() {
    assert_eq!(Header::read(&[]), None);
    let mut short = vec![wire::V2; wire::HEADER - 1];
    assert_eq!(Header::read(&short), None);
    short[0] = 0;
    assert_eq!(Header::read(&short), None);

    let mut r = Rd::new(&[1, 2, 3]);
    assert_eq!(r.u32(), None);

    let m = Msg {
        flags: 0,
        source: 0,
        target: 0,
        kind: 0,
        object: (0, 0),
        key: [0; 4],
        tick: 0,
        seq: 0,
        payload: vec![1, 2, 3],
    };
    assert_eq!(m.u32_at(0), None);
    assert_eq!(m.u32_at(usize::MAX), None);
}

#[test]
fn retransmitted_delivered_group_still_acks_and_window_limit_emits_acks() {
    let mut s = Server::new(RATES, 4);
    let mut a = Client::connect(1, &mut s, 0);
    run(&mut s, 40, &mut [&mut a]);

    // Send a reliable game group (group 1) and verify it is delivered.
    let body = a.body(&[], &[], vec![]);
    a.send(&mut s, 50, wire::GAME_RELIABLE, &body);
    let delivered_group = s.conns[&1].recv[2].group;
    assert_eq!(delivered_group, 1);

    // Server sends a tick so window has an in-flight packet.
    let out = s.tick(80);
    a.take(&out);
    assert!(!s.conns[&1].window.is_empty());

    // Client retransmits already-delivered group 1 with a new seq (d > 0) carrying the ack.
    a.seq = a.seq.wrapping_add(1);
    let h = Header {
        kind: wire::NOTIFY_DATA | wire::LAST_FRAG,
        channel: wire::GAME_RELIABLE,
        seq: a.seq,
        ack: a.recv,
        mask: a.mask,
        group: delivered_group,
        index: 0,
    };
    let mut retransmit = h.bytes().to_vec();
    retransmit.extend_from_slice(&body);
    s.packet(1, &retransmit, 90, 1);
    assert_eq!(s.conns[&1].recv_seq, a.seq);
    assert!(
        s.conns[&1].window.is_empty(),
        "retransmitted delivered group must still process client's acks"
    );

    // Fill window to WINDOW_LIMIT and ensure standalone NOTIFY_ACKS is still emitted when dirty.
    let c = s.conns.get_mut(&1).unwrap();
    let base_seq = c.send_seq;
    for i in 0..WINDOW_LIMIT {
        c.window.push_back(Flight {
            seq: base_seq.wrapping_add(i as u16 + 1),
            channel: wire::GAME,
            group: 100 + i as u32,
            packet: Vec::new(),
        });
    }
    c.send_seq = base_seq.wrapping_add(WINDOW_LIMIT as u16);
    c.acks_dirty = true;
    let out1 = s.tick(120);
    let ack_pkts: Vec<&Vec<u8>> = out1
        .iter()
        .filter(|(to, _)| *to == 1)
        .map(|(_, p)| p)
        .collect();
    assert_eq!(ack_pkts.len(), 1);
    let ah = Header::read(ack_pkts[0]).unwrap();
    assert_eq!(ack_pkts[0].len(), wire::HEADER);
    assert_eq!(ah.kind, wire::NOTIFY_ACKS);
    assert_eq!(ah.ack, a.seq);
    assert!(!s.conns[&1].acks_dirty);

    // Next tick with no new client packet emits nothing (no runaway seq).
    let out2 = s.tick(160);
    assert!(out2.iter().all(|(to, _)| *to != 1));
}

#[test]
fn streaming_validates_payload_len_and_rejects_internal() {
    let mut s = Server::new(RATES, 4);
    let mut a = Client::connect(1, &mut s, 0);
    let mut b = Client::connect(2, &mut s, 0);
    run(&mut s, 40, &mut [&mut a, &mut b]);

    // Mismatched payload_len is rejected.
    let mut bad_len = vec![0u8; 32];
    bad_len[0] = mflag::RELIABLE_DATA | mflag::HAS_TARGET_PLAYER;
    bad_len[4..8].copy_from_slice(&(999i32).to_le_bytes());
    bad_len[12..16].copy_from_slice(&b.raw.to_le_bytes());
    bad_len.extend_from_slice(b"short");
    a.send(&mut s, 50, wire::STREAMING, &bad_len);

    // Negative payload_len is rejected.
    let mut neg_len = vec![0u8; 32];
    neg_len[0] = mflag::RELIABLE_DATA | mflag::HAS_TARGET_PLAYER;
    neg_len[4..8].copy_from_slice(&(-4i32).to_le_bytes());
    neg_len[12..16].copy_from_slice(&b.raw.to_le_bytes());
    a.send(&mut s, 55, wire::STREAMING, &neg_len);

    // Internal flag on Streaming is never forwarded.
    let mut internal_stream = vec![0u8; 32];
    internal_stream[0] = mflag::INTERNAL | mflag::HAS_TARGET_PLAYER;
    internal_stream[4..8].copy_from_slice(&(4i32).to_le_bytes());
    internal_stream[12..16].copy_from_slice(&b.raw.to_le_bytes());
    internal_stream.extend_from_slice(&[1, 2, 3, 4]);
    a.send(&mut s, 60, wire::STREAMING, &internal_stream);

    run(&mut s, 100, &mut [&mut a, &mut b]);
    assert!(b.streams.is_empty());
}
