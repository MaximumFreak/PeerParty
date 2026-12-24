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
        "203.0.113.2:6881".parse().unwrap(),
        "203.0.113.3:6881".parse().unwrap(),
    ];
    let me: SocketAddr = "198.51.100.7:5000".parse().unwrap();
    let friend: SocketAddr = "198.51.100.77:5555".parse().unwrap();
    let mut d = Dht::new(nodes.to_vec(), Vec::new());
    d.told_address(nodes[0].ip(), friend);
    d.told_address(nodes[0].ip(), friend);
    assert_eq!(d.external, None, "one node, however often it says so");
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
    let dict = |pairs: Vec<(&str, B)>| {
        B::Dict(
            pairs
                .into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
        )
    };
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
