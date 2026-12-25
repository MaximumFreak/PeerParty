use super::*;

#[test]
fn three_public_players_find_each_other_and_their_lobbies() {
    let own = own_log!();
    let node = Node::start();
    let game = format!("test:public:{}", std::process::id());
    let ports = [base_port(0), base_port(1), base_port(2)];
    // LAN-side names hold an address and junk: public peers must never see them.
    let a = start(
        &game,
        "10.1.2.3",
        base_port(3),
        public_cfg("Alice", ports[0], Some(node.addr), Vec::new()),
    );
    let b = start(
        &game,
        "bob\u{202e}evil",
        base_port(4),
        public_cfg("Bob", ports[1], Some(node.addr), Vec::new()),
    );
    let c = start(
        &game,
        "carol",
        base_port(5),
        public_cfg("Carol", ports[2], Some(node.addr), Vec::new()),
    );
    let lans = [&a, &b, &c];
    let mut seen = vec![Vec::new(), Vec::new(), Vec::new()];
    let ids = [a.me(), b.me(), c.me()];
    wait_all(&lans, &mut seen, 60, |s| {
        (0..3).all(|i| (0..3).filter(|&j| j != i).all(|j| joined(&s[i], ids[j])))
    });

    // Who's who: the signed public names, each peer a public one with a key, at a stand-in.
    let names = ["Alice", "Bob", "Carol"];
    for (i, l) in lans.iter().enumerate() {
        for j in (0..3).filter(|&j| j != i) {
            assert_eq!(
                l.peer_name(ids[j]).as_deref(),
                Some(names[j]),
                "{i} sees {j}"
            );
            assert_eq!(l.peer_trust(ids[j]), Some(Trust::Public));
            assert!(l.peer_key(ids[j]).is_some());
            let ip = l.peer_ip(ids[j]).unwrap();
            assert!(is_stand_in(ip), "{ip}");
        }
        let st = l.public_status().unwrap();
        assert!(st.public_mode);
        assert!(st.dht_replies > 0, "{st:#?}");
        assert_eq!(
            st.peers.iter().filter(|p| p.connected).count(),
            2,
            "{st:#?}"
        );
    }

    // A hosts; B and C find it in a search, and join.
    let mut spec = Lobby::new("eos.lobby");
    spec.bucket = "pub".into();
    let hosted = a.create_lobby(spec).unwrap();
    for (k, l) in [(1usize, &b), (2, &c)] {
        let mut q = Query::new("eos.lobby");
        q.filters.push(Filter::Bucket {
            op: Op::Eq,
            value: "pub".into(),
        });
        let search = l.search(q);
        let results = crate::wait_for(Duration::from_secs(15), || {
            pump(&lans, &mut seen);
            seen[k].iter().find_map(|e| match e {
                Event::SearchDone { search: s, results } if *s == search => Some(results.clone()),
                _ => None,
            })
        })
        .unwrap_or_else(|| panic!("no search result on {k}"));
        assert_eq!(results.len(), 1, "{results:#?}");
        assert_eq!(results[0].id, hosted.id);
        // Nothing in the lobby a game sees holds an address.
        let shown = format!("{:?}", results[0]);
        assert!(
            !redact::has_address(&shown) && !shown.contains("127.0.0.1"),
            "{shown}"
        );
        l.join(&results[0]).unwrap();
    }
    wait_all(&lans, &mut seen, 15, |s| {
        [1usize, 2].iter().all(|&k| {
            s[k].iter().any(|e| {
                *e == Event::JoinDone {
                    lobby: hosted.id.clone(),
                    result: JoinResult::Ok,
                }
            })
        })
    });

    // Nothing UI-facing holds an address: names, status, logs.
    for l in lans {
        for (_, n) in l.peers() {
            assert!(!redact::has_address(&n), "{n}");
        }
        let st = format!("{:?}", l.public_status().unwrap());
        assert!(!st.contains("127.0.0.1"), "{st}");
    }
    let logs = own.lock().unwrap().join("\n");
    for p in ports {
        assert!(
            !logs.contains(&format!("127.0.0.1:{p}")),
            "a public address in the log"
        );
    }
    assert!(
        logs.contains("connected to public player"),
        "no connect line logged"
    );
    for l in lans {
        l.shutdown();
    }
}

/// Two public players on this PC meeting through the real public DHT under a random game
/// name (so no stranger shares the topic). Needs `PEERPARTY_LOOPBACK=0`. Private addresses
/// are allowed so the copy on this PC is reached when the router doesn't hairpin.
#[test]
#[ignore = "needs the internet"]
fn real_dht_two_public_players_on_this_pc() {
    let own = own_log!();
    assert_eq!(
        std::env::var("PEERPARTY_LOOPBACK").as_deref(),
        Ok("0"),
        "run with PEERPARTY_LOOPBACK=0"
    );
    let game = format!(
        "test:public-real:{}:{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let cfg = |name: &str| {
        let mut c = inet::Config::public(public::PublicCfg::ephemeral(name));
        c.node_cache = None;
        c.allow_private = true;
        c
    };
    let a = start(&game, "a", base_port(61), cfg("RealA"));
    let b = start(&game, "b", base_port(62), cfg("RealB"));
    let lans = [&a, &b];
    let mut seen = vec![Vec::new(), Vec::new()];
    let (ia, ib) = (a.me(), b.me());
    wait_all(&lans, &mut seen, 150, |s| {
        joined(&s[0], ib) && joined(&s[1], ia)
    });
    assert_eq!(a.peer_trust(ib), Some(Trust::Public));
    assert!(is_stand_in(a.peer_ip(ib).unwrap()));
    let st = format!("{:?}", a.public_status().unwrap());
    assert!(!redact::has_address(&st), "{st}");
    println!("{st}");
    for l in own
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.contains("connected to public player"))
    {
        println!("{l}");
    }
    a.shutdown();
    b.shutdown();
}

/// Stale addresses (a full set of them that never answer, like old DHT finds) can't fill
/// the session table and lock out a live player: B punches 30 dead addresses, then A
/// punches B and the two meet within seconds. Before, B's 16 sessions were all taken by
/// the dead punches for 40 s at a time and A's handshake was dropped without a word.
#[test]
fn many_dead_addresses_dont_lock_out_a_live_player() {
    let own = own_log!();
    let game = format!("test:public:stale:{}", std::process::id());
    // Bound but silent, so no "port unreachable" ends the punches early.
    let dead: Vec<UdpSocket> = (0..30)
        .map(|_| UdpSocket::bind("127.0.0.1:0").unwrap())
        .collect();
    let dead_addrs: Vec<String> = dead
        .iter()
        .map(|s| s.local_addr().unwrap().to_string())
        .collect();
    let (pa, pb) = (base_port(34), base_port(35));
    let b = start(
        &game,
        "b",
        base_port(36),
        public_cfg("Bob", pb, None, dead_addrs),
    );
    let mut seen = vec![Vec::new(), Vec::new()];
    // Let B start punching the dead addresses first.
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        pump(&[&b], &mut seen[1..]);
        std::thread::sleep(Duration::from_millis(20));
    }
    let a = start(
        &game,
        "a",
        base_port(37),
        public_cfg("Alice", pa, None, vec![format!("127.0.0.1:{pb}")]),
    );
    let (ia, ib) = (a.me(), b.me());
    wait_all(&[&a, &b], &mut seen, 12, |s| {
        joined(&s[0], ib) && joined(&s[1], ia)
    });
    let st = b.public_status().unwrap();
    assert!(st.peers.len() <= 16, "{st:#?}");
    assert!(st.peers.iter().any(|p| p.connected), "{st:#?}");
    let logs = own.lock().unwrap();
    assert!(
        !logs.iter().any(|l| l.contains("sessions are in use")),
        "a handshake was turned away"
    );
    drop(logs);
    // Shut down both peers before releasing the silent `dead` sockets so no in-flight
    // punch datagrams hit a sibling test that reuses one of those ephemeral ports.
    a.shutdown();
    b.shutdown();
    drop(dead);
}

/// A player whose game restarts (same key and id, new port) while its old session has
/// gone quiet replaces that session instead of waiting out the 30 s timeout; a second
/// copy while the old session is still fresh is turned away.
#[test]
fn a_restarted_player_replaces_its_quiet_old_session() {
    let own = own_log!();
    // Production waits 10s of silence. The same rule, on a shorter interval.
    let quiet = Duration::from_millis(500);
    let _timing = TestTiming::install(TestIntervals {
        replace_quiet: Some(quiet),
        ..TestIntervals::NONE
    });
    let game = format!("test:public:restart:{}", std::process::id());
    let pa = base_port(38);
    let a = start(
        &game,
        "a",
        base_port(39),
        public_cfg("Ann", pa, None, Vec::new()),
    );
    let target: SocketAddr = format!("127.0.0.1:{pa}").parse().unwrap();
    let key = public::IdentityKey::generate();
    let id = PeerId::of_key(&key.public());
    let has = |s: &str| own.lock().unwrap().iter().any(|l| l.contains(s));
    let wait_log = |s: &str, secs: u64| {
        crate::wait_until(Duration::from_secs(secs), || {
            a.tick();
            a.poll();
            has(s)
        })
    };
    let first = raw_connect_as(&a, target, &game, &key, id, "Relaunch", 5);
    assert!(first.connected, "{:#?}", a.public_status());
    // At once: the old session is fresh, so the new copy is turned away.
    let _second = raw_connect_as(&a, target, &game, &key, id, "Relaunch", 1);
    assert!(
        wait_log("is Relaunch again (already connected", 5),
        "a second copy wasn't turned away"
    );
    assert!(
        !has("is Relaunch again; its old session"),
        "a fresh session was replaced"
    );
    // The first copy says nothing more (its game is gone); once it has been quiet past
    // the limit, a third copy takes its place.
    let t0 = Instant::now();
    while t0.elapsed() < quiet + Duration::from_millis(200) {
        a.tick();
        a.poll();
        std::thread::sleep(Duration::from_millis(20));
    }
    let _third = raw_connect_as(&a, target, &game, &key, id, "Relaunch", 2);
    assert!(
        wait_log("is Relaunch again; its old session", 5),
        "the quiet old session wasn't replaced"
    );
    let fp = public::fingerprint(&key.public());
    let st = a.public_status().unwrap();
    let n = st
        .peers
        .iter()
        .filter(|p| p.connected && p.key.as_deref() == Some(&fp))
        .count();
    assert_eq!(n, 1, "{st:#?}");
    a.shutdown();
}
