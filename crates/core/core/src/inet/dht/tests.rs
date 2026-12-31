use super::bencode::bytes;
use super::*;
use std::net::SocketAddrV4;

#[test]
fn bencode_round_trips_and_rejects_junk() {
    let v = dict(vec![
        ("a", B::List(vec![B::Int(-3), bytes(b"xy")])),
        ("b", dict(vec![("c", B::Int(0))])),
    ]);
    let e = v.to_vec();
    assert_eq!(e, b"d1:ali-3e2:xye1:bd1:ci0eee");
    assert_eq!(B::decode(&e), Some(v));
    for junk in [
        &b""[..],
        b"d",
        b"i12",
        b"i+1e",
        b"i-0e",
        b"i01e",
        b"i00e",
        b"i-01e",
        b"ie",
        b"5:abc",
        b"d1:ai1ee1",
        b"di1ei2ee",
        b"x",
    ] {
        assert_eq!(B::decode(junk), None, "{junk:?}");
    }
    let deep = format!("{}{}", "l".repeat(100), "e".repeat(100));
    assert_eq!(B::decode(deep.as_bytes()), None);
}

#[test]
fn compact_addresses() {
    let a: SocketAddrV4 = "203.0.113.5:6881".parse().unwrap();
    assert_eq!(compact(&to_compact(a)), Some(SocketAddr::V4(a)));
    assert_eq!(compact(&[1, 2, 3, 4, 0, 0]), None);
    assert_eq!(compact(&[1, 2, 3]), None);
    assert!(public(&"8.8.8.8:1".parse().unwrap()));
    assert!(!public(&"192.168.1.2:1".parse().unwrap()));
    assert!(!public(&"127.0.0.1:1".parse().unwrap()));
    for a in [
        "169.254.169.254:80",
        "100.64.0.1:1",
        "198.18.0.1:1",
        "240.0.0.1:1",
        "8.8.8.8:0",
        "10.0.0.138:3389",
    ] {
        assert!(!public(&a.parse().unwrap()), "{a}");
    }
}

/// One node can say anything: that players are at addresses on our own network, and
/// that our own address is someone else's.
#[test]
fn one_nodes_word_isnt_taken_as_fact() {
    let nodes: [SocketAddr; 3] = [
        "203.0.113.1:6881".parse().unwrap(),
        "203.0.114.1:6881".parse().unwrap(),
        "203.0.115.1:6881".parse().unwrap(),
    ];
    let same_slash24: SocketAddr = "203.0.113.2:6881".parse().unwrap();
    let me: SocketAddr = "198.51.100.7:5000".parse().unwrap();
    let friend: SocketAddr = "198.51.100.77:5555".parse().unwrap();
    let mut d = Dht::new(nodes.to_vec(), Vec::new());
    d.told_address(nodes[0].ip(), friend);
    d.told_address(nodes[0].ip(), friend);
    d.told_address(same_slash24.ip(), friend);
    assert_eq!(
        d.external, None,
        "one node or same /24, however often it says so"
    );
    d.told_address(nodes[1].ip(), me);
    d.told_address(nodes[2].ip(), "192.168.1.1:80".parse().unwrap());
    assert_eq!(d.external, None);
    d.told_address(nodes[2].ip(), me);
    assert_eq!(d.external, Some(me), "two nodes agree");

    // Behind a symmetric NAT each node sees another port: the IP is what has to
    // agree, and the port is the latest agreeing node's.
    let mut d = Dht::new(nodes.to_vec(), Vec::new());
    d.told_address(nodes[0].ip(), "198.51.100.7:40001".parse().unwrap());
    assert_eq!(d.external, None, "one node");
    d.told_address(nodes[1].ip(), "198.51.100.7:40002".parse().unwrap());
    assert_eq!(
        d.external,
        Some("198.51.100.7:40002".parse().unwrap()),
        "same IP, other ports"
    );
    // A lone node naming another IP (with a port another node saw) changes nothing.
    d.told_address(nodes[2].ip(), "198.51.100.77:40002".parse().unwrap());
    assert_eq!(d.external, Some("198.51.100.7:40002".parse().unwrap()));

    // Values: a reply that lists addresses on this network among the players.
    let now = Instant::now();
    let topic = [9u8; 20];
    d.lookup(topic, None, now);
    d.tick(now);
    let (to, q) = d.drain_out().remove(0);
    let t = B::decode(&q)
        .and_then(|m| m.get("t").and_then(B::bytes).map(<[u8]>::to_vec))
        .unwrap();
    let listed = [
        "127.0.0.1:445",
        "192.168.1.1:80",
        "10.0.0.138:3389",
        "169.254.169.254:80",
        "198.51.100.9:4000",
    ];
    let values: Vec<B> = listed
        .iter()
        .map(|a| B::Bytes(to_compact(a.parse().unwrap()).to_vec()))
        .collect();
    let reply = dict(vec![
        (
            "r",
            dict(vec![
                ("id", B::Bytes(vec![7; 20])),
                ("values", B::List(values)),
            ]),
        ),
        ("t", B::Bytes(t)),
        ("y", B::Bytes(b"r".to_vec())),
    ]);
    let mut bytes = Vec::new();
    reply.encode(&mut bytes);
    assert!(d.handle(to, &bytes));
    let found: Vec<SocketAddr> = d.drain_found().into_iter().map(|(_, a)| a).collect();
    assert_eq!(found, ["198.51.100.9:4000".parse::<SocketAddr>().unwrap()]);
}

/// Two clients announce and find each other through one test node, all in memory.
#[test]
fn two_clients_find_each_other_through_a_node() {
    let node_addr: SocketAddr = "10.0.0.1:6881".parse().unwrap();
    let addrs: [SocketAddr; 2] = [
        "10.0.0.2:5000".parse().unwrap(),
        "10.0.0.3:6000".parse().unwrap(),
    ];
    let mut node = TestNode::default();
    let mut c: Vec<Dht> = (0..2)
        .map(|_| Dht::new(vec![node_addr], Vec::new()))
        .collect();
    let topic = [9u8; 20];
    let now = Instant::now();
    // Round 1: both announce. Round 2: both look again and see each other.
    for round in 0..2 {
        for (i, d) in c.iter_mut().enumerate() {
            d.allow_private = true;
            d.lookup(topic, Some(1), now);
            for _ in 0..4 {
                d.tick(now);
                for (to, q) in d.drain_out() {
                    assert_eq!(to, node_addr);
                    if let Some(r) = node.answer(addrs[i], &q) {
                        assert!(d.handle(node_addr, &r));
                    }
                }
            }
            assert!(!d.busy(), "round {round}: the lookup settled");
            assert_eq!(d.external, Some(addrs[i]));
        }
    }
    let f0: Vec<SocketAddr> = c[0].drain_found().into_iter().map(|(_, a)| a).collect();
    let f1: Vec<SocketAddr> = c[1].drain_found().into_iter().map(|(_, a)| a).collect();
    assert!(f0.contains(&addrs[1]), "{f0:?}");
    assert!(f1.contains(&addrs[0]), "{f1:?}");
    // A reply from the wrong address, or to no query, is ignored.
    let mut d = Dht::new(vec![node_addr], Vec::new());
    d.lookup(topic, None, now);
    d.tick(now);
    let (_, q) = d.drain_out().remove(0);
    let r = node.answer(addrs[0], &q).unwrap();
    assert!(!d.handle(addrs[1], &r));
    assert!(d.handle(node_addr, &r));
    assert!(!d.handle(node_addr, &r), "only once");
}

#[test]
fn unanswered_lookups_give_up() {
    let mut d = Dht::new(vec!["10.0.0.1:1".parse().unwrap()], Vec::new());
    let t0 = Instant::now();
    d.lookup([1; 20], Some(1), t0);
    assert!(d.tick(t0).is_empty());
    assert_eq!(d.drain_out().len(), 1);
    let done = d.tick(t0 + QUERY_TIMEOUT);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].replied, 0);
    assert!(done[0].seeded);
    assert!(!done[0].timed_out);
    assert!(!d.busy());
}

#[test]
fn stale_cached_nodes_dont_crowd_out_seeds_and_are_evicted() {
    let seed_addr: SocketAddr = "10.0.0.1:6881".parse().unwrap();
    let me: SocketAddr = "10.0.0.2:5000".parse().unwrap();
    // More dead cached nodes than MAX_CANDS: before the fix, the seed was dropped
    // from the lookup and dead cached nodes stayed in the cache forever.
    let cached: Vec<([u8; 20], SocketAddr)> = (0..200u16)
        .map(|i| {
            (
                [i as u8; 20],
                SocketAddr::from(([10, 0, 1, (i % 250) as u8 + 1], 10000 + i)),
            )
        })
        .collect();
    let mut d = Dht::new(vec![seed_addr], cached);
    d.allow_private = true;
    let mut seed = TestNode::default();
    let started = Instant::now();
    let mut now = started;
    d.lookup([0x55; 20], Some(5000), now);
    let mut done = Vec::new();
    for _ in 0..10 {
        done.extend(d.tick(now));
        for (to, q) in d.drain_out() {
            if to == seed_addr
                && let Some(r) = seed.answer(me, &q)
            {
                assert!(d.handle(seed_addr, &r));
            }
        }
        if !done.is_empty() {
            break;
        }
        now += QUERY_TIMEOUT;
    }
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].replied, 1);
    assert_eq!(done[0].announced, 1);
    assert_eq!(done[0].evicted, MAX_CACHED_LOOKUP);
    assert!(done[0].seeded);
    assert!(!done[0].timed_out);
    assert!(now.duration_since(started) < LOOKUP_TIMEOUT);
    assert_eq!(d.good_nodes().len(), 200 - MAX_CACHED_LOOKUP + 1);
    assert_eq!(d.good_nodes().last().map(|(_, a)| *a), Some(seed_addr));
}

fn test_node_id(i: u16) -> [u8; 20] {
    let mut id = [0u8; 20];
    let bytes = i.to_be_bytes();
    id[18] = bytes[0];
    id[19] = bytes[1];
    id
}

fn test_node_addr(i: u16) -> SocketAddr {
    SocketAddr::from(([10, 0, (i / 250) as u8 + 1, (i % 250) as u8 + 1], 10000 + i))
}

fn reply_with_id(query: &[u8], node_id: [u8; 20]) -> Option<Vec<u8>> {
    let decoded = B::decode(query)?;
    let t = decoded.get("t")?.bytes()?.to_vec();
    let reply = dict(vec![
        ("r", dict(vec![("id", bytes(&node_id))])),
        ("t", B::Bytes(t)),
        ("y", bytes(b"r")),
    ]);
    Some(reply.to_vec())
}

#[test]
fn nodes_fifo_evicts_oldest_at_capacity() {
    let cached: Vec<([u8; 20], SocketAddr)> = (0..MAX_NODES as u16)
        .map(|i| (test_node_id(i), test_node_addr(i)))
        .collect();
    let mut expected = cached.clone();
    let seed_1 = SocketAddr::from(([10, 0, 99, 1], 6881));
    let seed_2 = SocketAddr::from(([10, 0, 99, 2], 6881));
    let id_1 = [0xE1; 20];
    let id_2 = [0xE2; 20];

    let mut d = Dht::new(vec![seed_1, seed_2], cached);
    d.allow_private = true;
    let now = Instant::now();
    let lookup_id = d.lookup([0u8; 20], None, now);

    for (addr, node_id) in [(seed_1, id_1), (seed_2, id_2)] {
        d.query(
            addr,
            "get_peers",
            vec![("info_hash", bytes(&[0u8; 20]))],
            lookup_id,
            now,
        );
        let out = d.drain_out();
        assert_eq!(out.len(), 1);
        let (to, q) = &out[0];
        let reply = reply_with_id(q, node_id);
        assert!(reply.is_some());
        if let Some(r) = reply {
            assert!(d.handle(*to, &r));
        }
        expected.remove(0);
        expected.push((node_id, addr));

        assert_eq!(d.good_node_count(), MAX_NODES);
        assert_eq!(d.good_nodes(), expected);
    }
}

#[test]
fn nodes_dedup_updates_id_and_moves_to_back() {
    let initial: Vec<([u8; 20], SocketAddr)> = (0..3u16)
        .map(|i| (test_node_id(i), test_node_addr(i)))
        .collect();
    let target_addr = initial[0].1;
    let updated_id = [0xAA; 20];

    let mut d = Dht::new(vec![target_addr], initial.clone());
    d.allow_private = true;
    let now = Instant::now();
    let lookup_id = d.lookup([0u8; 20], None, now);

    d.query(
        target_addr,
        "get_peers",
        vec![("info_hash", bytes(&[0u8; 20]))],
        lookup_id,
        now,
    );
    let out = d.drain_out();
    assert_eq!(out.len(), 1);
    let (to, q) = &out[0];
    let reply = reply_with_id(q, updated_id);
    assert!(reply.is_some());
    if let Some(r) = reply {
        assert!(d.handle(*to, &r));
    }

    assert_eq!(d.good_node_count(), 3);
    assert_eq!(
        d.good_nodes(),
        vec![initial[1], initial[2], (updated_id, target_addr)]
    );

    // At full capacity, updating an existing node does not evict a second entry.
    let full: Vec<([u8; 20], SocketAddr)> = (0..MAX_NODES as u16)
        .map(|i| (test_node_id(i), test_node_addr(i)))
        .collect();
    let existing_addr = full[0].1;
    let mut expected_full = full[1..].to_vec();
    expected_full.push((updated_id, existing_addr));

    let mut d_full = Dht::new(vec![existing_addr], full);
    d_full.allow_private = true;
    let lookup_id_full = d_full.lookup([0u8; 20], None, now);
    d_full.query(
        existing_addr,
        "get_peers",
        vec![("info_hash", bytes(&[0u8; 20]))],
        lookup_id_full,
        now,
    );
    let out_full = d_full.drain_out();
    assert_eq!(out_full.len(), 1);
    let (to, q) = &out_full[0];
    let reply = reply_with_id(q, updated_id);
    assert!(reply.is_some());
    if let Some(r) = reply {
        assert!(d_full.handle(*to, &r));
    }

    assert_eq!(d_full.good_node_count(), MAX_NODES);
    assert_eq!(d_full.good_nodes(), expected_full);
}

#[test]
fn pending_retain_gate_skips_unexpired_and_advances_on_partial_expiry() {
    let mut d = Dht::new(Vec::new(), Vec::new());
    let ttl = QUERY_TIMEOUT * 2;
    let t0 = Instant::now();

    // Empty pending stays None across ticks.
    assert!(d.pending.is_empty());
    assert_eq!(d.next_pending_expire, None);
    d.tick(t0);
    assert!(d.pending.is_empty());
    assert_eq!(d.next_pending_expire, None);

    // Insert first query at t0; tick before expiry keeps entry and cached deadline.
    let addr1 = test_node_addr(1);
    d.query(
        addr1,
        "get_peers",
        vec![("info_hash", bytes(&[1u8; 20]))],
        1,
        t0,
    );
    assert_eq!(d.pending.len(), 1);
    assert_eq!(d.next_pending_expire, Some(t0 + ttl));
    d.tick(t0 + QUERY_TIMEOUT);
    assert_eq!(d.pending.len(), 1);
    assert_eq!(d.next_pending_expire, Some(t0 + ttl));

    // Exact boundary expiry sweeps and clears next_pending_expire.
    d.tick(t0 + ttl);
    assert!(d.pending.is_empty());
    assert_eq!(d.next_pending_expire, None);

    // Partial expiry advances next_pending_expire to the next remaining query.
    let t1 = t0 + Duration::from_secs(1);
    let addr2 = test_node_addr(2);
    d.query(
        addr1,
        "get_peers",
        vec![("info_hash", bytes(&[1u8; 20]))],
        1,
        t0,
    );
    d.query(
        addr2,
        "get_peers",
        vec![("info_hash", bytes(&[2u8; 20]))],
        2,
        t1,
    );
    assert_eq!(d.pending.len(), 2);
    assert_eq!(d.next_pending_expire, Some(t0 + ttl));

    d.tick(t0 + ttl);
    assert_eq!(d.pending.len(), 1);
    assert_eq!(d.next_pending_expire, Some(t1 + ttl));

    d.tick(t1 + ttl);
    assert!(d.pending.is_empty());
    assert_eq!(d.next_pending_expire, None);
}

fn reply_with_r(query: &[u8], r_entries: Vec<(&str, B)>) -> Option<Vec<u8>> {
    let decoded = B::decode(query)?;
    let tx = decoded.get("t")?.bytes()?.to_vec();
    let msg = dict(vec![
        ("t", B::Bytes(tx)),
        ("y", B::Bytes(b"r".to_vec())),
        ("r", dict(r_entries)),
    ]);
    Some(msg.to_vec())
}

#[test]
fn reply_skip_sort_preserves_order_and_resorts_on_dist_change() {
    let target = [0u8; 20];
    let a1 = test_node_addr(11);
    let a2 = test_node_addr(12);
    let a3 = test_node_addr(13);
    let id1 = [1u8; 20];
    let id2 = [2u8; 20];
    let id3 = [3u8; 20];
    let now = Instant::now();

    let mut d = Dht::new(Vec::new(), Vec::new());
    d.allow_private = true;
    d.lookups.push(Lookup {
        id: 7,
        target,
        announce: None,
        started: now,
        cands: Vec::new(),
        values: 0,
        evicted: 0,
        seeded: false,
    });
    d.lookups[0].add(a1, Some(id1), true);
    d.lookups[0].add(a2, Some(id2), true);
    d.lookups[0].add(a3, Some(id3), true);
    assert_eq!(
        d.lookups[0]
            .cands
            .iter()
            .map(|c| c.addr)
            .collect::<Vec<_>>(),
        vec![a1, a2, a3]
    );

    // 1. Reply with node == None preserves sorted order and marks Replied.
    d.query(a2, "get_peers", vec![("info_hash", bytes(&target))], 7, now);
    let (to, q) = &d.drain_out()[0];
    let Some(reply_none) = reply_with_r(q, vec![]) else {
        panic!("failed to encode reply without id");
    };
    assert!(d.handle(*to, &reply_none));
    assert_eq!(
        d.lookups[0]
            .cands
            .iter()
            .map(|c| c.addr)
            .collect::<Vec<_>>(),
        vec![a1, a2, a3]
    );
    assert_eq!(d.lookups[0].cands[1].ask, Ask::Replied);

    // 2. Reply with unchanged node id preserves order and distance.
    d.query(a1, "get_peers", vec![("info_hash", bytes(&target))], 7, now);
    let (to, q) = &d.drain_out()[0];
    let Some(reply_same) = reply_with_id(q, id1) else {
        panic!("failed to encode reply with same id");
    };
    assert!(d.handle(*to, &reply_same));
    assert_eq!(
        d.lookups[0]
            .cands
            .iter()
            .map(|c| c.addr)
            .collect::<Vec<_>>(),
        vec![a1, a2, a3]
    );

    // 3. Reply changing a3's node id to [0; 20] triggers re-sort so a3 moves to front.
    d.query(a3, "get_peers", vec![("info_hash", bytes(&target))], 7, now);
    let (to, q) = &d.drain_out()[0];
    let Some(reply_closer) = reply_with_id(q, [0u8; 20]) else {
        panic!("failed to encode reply with closer id");
    };
    assert!(d.handle(*to, &reply_closer));
    assert_eq!(
        d.lookups[0]
            .cands
            .iter()
            .map(|c| c.addr)
            .collect::<Vec<_>>(),
        vec![a3, a1, a2]
    );

    // 4. Reply carrying a compact `nodes` entry inserts it in sorted order via Lookup::add.
    let a4 = test_node_addr(14);
    let SocketAddr::V4(a4_v4) = a4 else {
        panic!("expected IPv4 test address");
    };
    let mut compact_node = [0u8; 26];
    compact_node[19] = 1;
    compact_node[20..26].copy_from_slice(&to_compact(a4_v4));
    d.query(a2, "get_peers", vec![("info_hash", bytes(&target))], 7, now);
    let (to, q) = &d.drain_out()[0];
    let Some(reply_nodes) = reply_with_r(q, vec![("nodes", bytes(&compact_node))]) else {
        panic!("failed to encode reply with nodes");
    };
    assert!(d.handle(*to, &reply_nodes));
    assert_eq!(
        d.lookups[0]
            .cands
            .iter()
            .map(|c| c.addr)
            .collect::<Vec<_>>(),
        vec![a3, a4, a1, a2]
    );
}

#[test]
fn lookup_seeds_closest_cached_nodes_in_sorted_order() {
    let target = [0u8; 20];
    let nodes: Vec<([u8; 20], SocketAddr)> = (0..(MAX_CACHED_LOOKUP + 12) as u16)
        .rev()
        .map(|i| {
            let mut id = [0u8; 20];
            id[19] = (i & 0xff) as u8;
            id[18] = (i >> 8) as u8;
            (id, test_node_addr(i))
        })
        .collect();
    let mut expected: Vec<([u8; 20], SocketAddr, [u8; 20])> = nodes
        .iter()
        .map(|&(n, a)| (std::array::from_fn(|i| n[i] ^ target[i]), a, n))
        .collect();
    expected.sort_by_key(|(dist, _, n)| (*dist, *n));
    let expected_addrs: Vec<SocketAddr> = expected
        .into_iter()
        .take(MAX_CACHED_LOOKUP)
        .map(|(_, a, _)| a)
        .collect();

    let mut d = Dht::new(Vec::new(), nodes);
    d.allow_private = true;
    d.lookup(target, None, Instant::now());
    let actual_addrs: Vec<SocketAddr> = d.lookups[0].cands.iter().map(|c| c.addr).collect();
    assert_eq!(actual_addrs, expected_addrs);
}

#[test]
fn forged_id_is_rejected_evicted_and_values_ignored() {
    let target = [0xAA; 20];
    let advertised_id = [0x44; 20];
    let forged_id = [0x55; 20]; // Mismatches advertised_id even without being close.
    let crawler = SocketAddr::from(([203, 0, 113, 10], 6881));
    let fake_peer = SocketAddrV4::new([198, 51, 100, 55].into(), 4444);
    let injected_node = SocketAddrV4::new([203, 0, 113, 99].into(), 6881);
    let mut compact_node = [0u8; 26];
    compact_node[..20].copy_from_slice(&[0x33; 20]);
    compact_node[20..26].copy_from_slice(&to_compact(injected_node));

    let mut d = Dht::new(Vec::new(), vec![(advertised_id, crawler)]);
    let now = Instant::now();
    d.lookup(target, Some(5000), now);
    d.tick(now);
    let out = d.drain_out();
    assert_eq!(out.len(), 1);
    let (to, q) = &out[0];
    assert_eq!(*to, crawler);

    let Some(reply) = reply_with_r(
        q,
        vec![
            ("id", bytes(&forged_id)),
            ("token", bytes(b"tok")),
            ("nodes", bytes(&compact_node)),
            ("values", B::List(vec![bytes(&to_compact(fake_peer))])),
        ],
    ) else {
        panic!("failed to encode forged reply");
    };
    assert!(d.handle(*to, &reply));
    assert!(d.good_nodes().is_empty(), "forged node must be evicted");
    assert!(d.drain_found().is_empty(), "forged values must be ignored");
    assert_eq!(d.lookups[0].evicted, 1);
    assert_eq!(d.lookups[0].cands.len(), 1, "forged nodes must be ignored");
    assert_eq!(d.lookups[0].cands[0].ask, Ask::Failed);

    let done = d.tick(now);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].replied, 0);
    assert_eq!(done[0].announced, 0);
    assert_eq!(done[0].evicted, 1);
    assert!(d.drain_out().is_empty(), "must not announce to forged node");
}

#[test]
fn impossibly_close_id_is_rejected_on_public_dht() {
    let target = [0xAB; 20];
    let mut close_id = [0x99; 20];
    close_id[..4].copy_from_slice(&target[..4]); // dist[..4] == [0, 0, 0, 0]
    let seed = SocketAddr::from(([203, 0, 113, 20], 6881));
    let advertised_close = SocketAddr::from(([203, 0, 113, 21], 6881));
    let fake_peer = SocketAddrV4::new([198, 51, 100, 66].into(), 5555);
    let injected_node = SocketAddrV4::new([203, 0, 113, 22].into(), 6881);
    let mut compact_node = [0u8; 26];
    compact_node[..20].copy_from_slice(&[0x77; 20]);
    compact_node[20..26].copy_from_slice(&to_compact(injected_node));

    let mut d = Dht::new(vec![seed], Vec::new());
    let now = Instant::now();
    d.lookup(target, Some(5000), now);
    // Lookup::add skips impossibly-close advertised IDs on public DHT.
    d.lookups[0].add(advertised_close, Some(close_id), false);
    assert_eq!(d.lookups[0].cands.len(), 1);
    assert_eq!(d.lookups[0].cands[0].addr, seed);
    // Private/local test mode still accepts them.
    d.lookups[0].add(advertised_close, Some(close_id), true);
    assert_eq!(d.lookups[0].cands.len(), 2);
    d.lookups[0].cands.retain(|c| c.addr == seed);

    d.tick(now);
    let out = d.drain_out();
    assert_eq!(out.len(), 1);
    let (to, q) = &out[0];
    let Some(reply) = reply_with_r(
        q,
        vec![
            ("id", bytes(&close_id)),
            ("token", bytes(b"tok")),
            ("nodes", bytes(&compact_node)),
            ("values", B::List(vec![bytes(&to_compact(fake_peer))])),
        ],
    ) else {
        panic!("failed to encode impossibly-close reply");
    };
    assert!(d.handle(*to, &reply));
    assert!(d.good_nodes().is_empty());
    assert!(d.drain_found().is_empty());
    assert_eq!(d.lookups[0].cands.len(), 1);
    assert_eq!(d.lookups[0].cands[0].ask, Ask::Failed);

    let done = d.tick(now);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].announced, 0);
    assert!(d.drain_out().is_empty());
}

#[test]
fn sybil_ids_and_same_slash24_are_deduplicated_on_public_dht() {
    let target = [0u8; 20];
    let now = Instant::now();
    let mut d = Dht::new(Vec::new(), Vec::new());
    let id = d.lookup(target, Some(5000), now);

    // Duplicate ID across different /24s (closest wins).
    let dup_id = [0x01; 20];
    let dup_id_a = SocketAddr::from(([203, 0, 10, 1], 6881));
    let dup_id_b = SocketAddr::from(([203, 0, 11, 1], 6881));
    // Three distinct IDs sharing the same /24 prefix (closest wins).
    let pfx_a = SocketAddr::from(([203, 0, 20, 1], 6881));
    let pfx_b = SocketAddr::from(([203, 0, 20, 2], 6881));
    let pfx_c = SocketAddr::from(([203, 0, 20, 3], 6881));
    d.lookups[0].add(dup_id_a, Some(dup_id), false);
    d.lookups[0].add(dup_id_b, Some(dup_id), false);
    d.lookups[0].add(pfx_a, Some([0x02; 20]), false);
    d.lookups[0].add(pfx_b, Some([0x03; 20]), false);
    d.lookups[0].add(pfx_c, Some([0x04; 20]), false);

    // 18 unique-ID, unique-/24 nodes so announcing must cap at ANNOUNCE_K (16).
    for i in 0u8..18 {
        let addr = SocketAddr::from(([203, 0, 30 + i, 1], 6881));
        d.lookups[0].add(addr, Some([0x10 + i; 20]), false);
    }

    // Mark all candidates as already replied with tokens to test dedup & ANNOUNCE_K cap.
    for c in &mut d.lookups[0].cands {
        c.ask = Ask::Replied;
        c.replied_id = c.expected_id;
        c.token = Some(b"tok".to_vec());
    }

    let done = d.tick(now);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].id, id);
    assert_eq!(done[0].announced, ANNOUNCE_K);
    let announced_addrs: Vec<SocketAddr> = d.drain_out().into_iter().map(|(to, _)| to).collect();
    assert_eq!(announced_addrs.len(), ANNOUNCE_K);
    assert!(announced_addrs.contains(&dup_id_a));
    assert!(!announced_addrs.contains(&dup_id_b));
    assert!(announced_addrs.contains(&pfx_a));
    assert!(!announced_addrs.contains(&pfx_b));
    assert!(!announced_addrs.contains(&pfx_c));

    // Loopback / local test mode (allow_private = true) keeps same-/24 nodes.
    let mut local = Dht::new(Vec::new(), Vec::new());
    local.allow_private = true;
    local.lookup(target, Some(5000), now);
    let l1 = SocketAddr::from(([127, 0, 0, 1], 16881));
    let l2 = SocketAddr::from(([127, 0, 0, 1], 16882));
    local.lookups[0].add(l1, Some([0x05; 20]), true);
    local.lookups[0].add(l2, Some([0x06; 20]), true);
    for c in &mut local.lookups[0].cands {
        c.ask = Ask::Replied;
        c.replied_id = c.expected_id;
        c.token = Some(b"tok".to_vec());
    }
    let local_done = local.tick(now);
    assert_eq!(local_done.len(), 1);
    assert_eq!(local_done[0].announced, 2);
}

#[test]
fn lookup_add_skips_impossibly_close_id_on_public_dht() {
    let target = [0xCD; 20];
    let mut close_id = [0x11; 20];
    close_id[..4].copy_from_slice(&target[..4]); // dist[..4] == [0, 0, 0, 0]
    let mut ok_id = close_id;
    ok_id[3] ^= 1; // 31 leading zero bits, allowed.
    let close_addr = SocketAddr::from(([203, 0, 113, 40], 6881));
    let ok_addr = SocketAddr::from(([203, 0, 113, 41], 6881));

    let mut d = Dht::new(Vec::new(), Vec::new());
    d.lookup(target, None, Instant::now());

    d.lookups[0].add(close_addr, Some(close_id), false);
    assert!(d.lookups[0].cands.is_empty());

    d.lookups[0].add(ok_addr, Some(ok_id), false);
    assert_eq!(d.lookups[0].cands.len(), 1);
    assert_eq!(d.lookups[0].cands[0].addr, ok_addr);

    d.lookups[0].add(close_addr, Some(close_id), true);
    assert_eq!(d.lookups[0].cands.len(), 2);
    assert_eq!(d.lookups[0].cands[0].addr, close_addr);
}

#[test]
fn missing_or_malformed_id_is_rejected_on_public_dht() {
    let target = [0xEE; 20];
    let advertised_id = [0x44; 20];
    let cached_node = SocketAddr::from(([203, 0, 113, 50], 6881));
    let seed_node = SocketAddr::from(([203, 0, 114, 51], 6881));
    let fake_peer = SocketAddrV4::new([198, 51, 100, 77].into(), 4567);
    let injected_node = SocketAddrV4::new([203, 0, 115, 52].into(), 6881);
    let mut compact_node = [0u8; 26];
    compact_node[..20].copy_from_slice(&[0x33; 20]);
    compact_node[20..26].copy_from_slice(&to_compact(injected_node));

    let mut d = Dht::new(vec![seed_node], vec![(advertised_id, cached_node)]);
    let now = Instant::now();
    d.lookup(target, Some(5000), now);
    d.tick(now);
    let out = d.drain_out();
    assert_eq!(out.len(), 2);

    // Cached node replies without `id`, attempting to bypass expected_id check.
    let (to_cached, q_cached) = out.iter().find(|(a, _)| *a == cached_node).unwrap();
    let Some(reply_missing) = reply_with_r(
        q_cached,
        vec![
            ("token", bytes(b"tok")),
            ("nodes", bytes(&compact_node)),
            ("values", B::List(vec![bytes(&to_compact(fake_peer))])),
        ],
    ) else {
        panic!("failed to encode reply without id");
    };
    assert!(d.handle(*to_cached, &reply_missing));
    assert!(
        d.good_nodes().is_empty(),
        "node omitting id must be evicted"
    );
    assert!(
        d.drain_found().is_empty(),
        "values from reply without id must be ignored"
    );
    assert_eq!(d.lookups[0].evicted, 1);

    // Seed node replies with a wrong-length (19-byte) `id`.
    let (to_seed, q_seed) = out.iter().find(|(a, _)| *a == seed_node).unwrap();
    let Some(reply_short) = reply_with_r(
        q_seed,
        vec![
            ("id", bytes(&[0x11; 19])),
            ("token", bytes(b"tok")),
            ("nodes", bytes(&compact_node)),
            ("values", B::List(vec![bytes(&to_compact(fake_peer))])),
        ],
    ) else {
        panic!("failed to encode reply with short id");
    };
    assert!(d.handle(*to_seed, &reply_short));
    assert!(d.drain_found().is_empty());
    assert_eq!(
        d.lookups[0].cands.len(),
        2,
        "injected nodes must be ignored"
    );
    assert!(d.lookups[0].cands.iter().all(|c| c.ask == Ask::Failed));

    let done = d.tick(now);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].replied, 0);
    assert_eq!(done[0].announced, 0);
    assert_eq!(done[0].evicted, 1);
    assert!(d.drain_out().is_empty());
}
