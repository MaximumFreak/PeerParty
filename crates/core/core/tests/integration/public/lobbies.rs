use super::*;

/// What a game puts in lobby and member attributes, presence and invites reaches a public
/// player with every real address (LAN or internet, v4 or v6) swapped for the sender's
/// stand-in, ports kept, versions left alone; the stand-in is the one the receiver's
/// games reach the sender at.
#[test]
fn public_lobby_data_never_carries_an_address() {
    let node = Node::start();
    let game = format!("test:public-scrub:{}", std::process::id());
    let a = start(
        &game,
        "a",
        base_port(20),
        public_cfg("Ann", base_port(21), Some(node.addr), Vec::new()),
    );
    let b = start(
        &game,
        "b",
        base_port(22),
        public_cfg("Ben", base_port(23), Some(node.addr), Vec::new()),
    );
    let lans = [&a, &b];
    let mut seen = vec![Vec::new(), Vec::new()];
    let (ia, ib) = (a.me(), b.me());
    wait_all(&lans, &mut seen, 60, |s| {
        joined(&s[0], ib) && joined(&s[1], ia)
    });
    let a_at = b.peer_ip(ia).unwrap().to_string();
    assert!(is_stand_in(b.peer_ip(ia).unwrap()));

    a.set_presence(vec![
        ("connect".into(), "+connect 192.168.1.20:27015".into()),
        ("status".into(), "In a match on 1.0.7.2".into()),
    ]);
    let attr = |k: &str, v: &str| Attr {
        key: k.into(),
        value: Value::Str(v.into()),
        public: true,
    };
    let mut spec = Lobby::new("eos.lobby");
    spec.bucket = "scrub".into();
    spec.attrs = vec![
        attr("host", "203.0.113.5:7777"),
        attr("lan", "10.0.0.4"),
        attr("v6", "[2001:db8::7]:7777"),
        attr("version", "1.0.7.2"),
    ];
    let hosted = a.create_lobby(spec).unwrap();
    a.invite(Some(ib), "+connect 10.0.0.4:27015", Some(&hosted));

    let mut q = Query::new("eos.lobby");
    q.filters.push(Filter::Bucket {
        op: Op::Eq,
        value: "scrub".into(),
    });
    let search = b.search(q);
    wait_all(&lans, &mut seen, 15, |s| {
        s[1].iter()
            .any(|e| matches!(e, Event::SearchDone { search: x, .. } if *x == search))
            && s[1].iter().any(|e| matches!(e, Event::Invite { .. }))
            && !b.presence(ia).is_empty()
    });
    let results = seen[1]
        .iter()
        .find_map(|e| match e {
            Event::SearchDone { search: x, results } if *x == search => Some(results.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(results.len(), 1, "{results:#?}");
    let get = |k: &str| {
        results[0]
            .attrs
            .iter()
            .find(|x| x.key == k)
            .map(|x| x.value.clone())
    };
    assert_eq!(get("host"), Some(Value::Str(format!("{a_at}:7777"))));
    assert_eq!(get("lan"), Some(Value::Str(a_at.clone())));
    assert_eq!(get("v6"), Some(Value::Str(format!("{a_at}:7777"))));
    assert_eq!(get("version"), Some(Value::Str("1.0.7.2".into())));
    let pres = b.presence(ia);
    assert!(
        pres.contains(&("connect".into(), format!("+connect {a_at}:27015"))),
        "{pres:?}"
    );
    assert!(
        pres.contains(&("status".into(), "In a match on 1.0.7.2".into())),
        "{pres:?}"
    );
    let inv = seen[1]
        .iter()
        .find(|e| matches!(e, Event::Invite { .. }))
        .unwrap();
    let Event::Invite { connect, lobby, .. } = inv else {
        unreachable!()
    };
    assert_eq!(connect, &format!("+connect {a_at}:27015"));
    let shown = format!("{lobby:?}");
    assert!(
        !shown.contains("203.0.113.5")
            && !shown.contains("10.0.0.4")
            && !shown.contains("2001:db8"),
        "{shown}"
    );
    // The host's own copy is untouched: only what crosses to strangers changes.
    assert_eq!(
        a.lobby(&hosted.id).unwrap().attrs[0].value,
        Value::Str("203.0.113.5:7777".into())
    );
    for l in lans {
        l.shutdown();
    }
}

/// A join by id goes to every peer and only the owner should answer, but any peer can: a
/// stranger hosting a lobby under a friend's lobby's id doesn't get to answer for it. The
/// friend's answer counts, "full" too (not a timeout), and the stranger, which let us in,
/// hears that we aren't coming. A stranger's own lobby can still be joined by id.
#[test]
fn a_stranger_cant_answer_a_join_for_a_friends_lobby() {
    let game = format!("test:public-claim:{}", std::process::id());
    let (pj, ps) = (base_port(54), base_port(55));
    crate::take_turn();
    let lan = |name: &str, disc: u16, lan_discovery: bool, public: Option<inet::Config>| {
        Lan::start(Options {
            game: game.clone(),
            identity: Identity::ephemeral(name),
            discovery_port: disc,
            extra_targets: Vec::new(),
            log: test_log(),
            internet: None,
            public,
            lan_discovery,
            public_voice: None,
        })
        .expect("start")
    };
    let o = lan("o", base_port(52), true, None);
    let j = lan(
        "j",
        base_port(52),
        true,
        Some(public_cfg("Jo", pj, None, vec![format!("127.0.0.1:{ps}")])),
    );
    let s = lan(
        "s",
        base_port(53),
        false,
        Some(public_cfg("Sam", ps, None, vec![format!("127.0.0.1:{pj}")])),
    );
    let lans = [&o, &j, &s];
    let mut seen = vec![Vec::new(), Vec::new(), Vec::new()];
    let (io, ij, is) = (o.me(), j.me(), s.me());
    wait_all(&lans, &mut seen, 60, |e| {
        joined(&e[1], io) && joined(&e[1], is)
    });
    assert_eq!(j.peer_trust(io), Some(Trust::Lan));
    assert_eq!(j.peer_trust(is), Some(Trust::Public));
    assert!(o.peer_trust(is).is_none(), "the friend met the stranger");

    // O's lobby only fits O; S hosts one under the same id, with room.
    let id = format!("claimed-{}", std::process::id());
    let lobby = |max: u32| {
        let mut l = Lobby::new("test.lobby");
        l.id = id.clone();
        l.max_members = max;
        l.join_by_id = true;
        l
    };
    o.create_lobby(lobby(1)).unwrap();
    s.create_lobby(lobby(4)).unwrap();
    let t0 = Instant::now();
    j.join_by_id("test.lobby", &id).unwrap();
    assert_eq!(
        join_result(&lans, &mut seen, 1, &id, 10),
        JoinResult::Full,
        "the stranger's answer was taken"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "a full lobby took {:?} to say so",
        t0.elapsed()
    );
    assert!(j.lobby(&id).is_none());
    let left = |e: &[Vec<Event>]| {
        e[2].iter().any(|e| matches!(e, Event::MemberStatus { lobby, member, status: MemberStatus::Left } if *lobby == id && *member == ij))
    };
    wait_all(&lans, &mut seen, 10, left);
    assert!(
        s.lobby(&id).unwrap().member(ij).is_none(),
        "a ghost member in the stranger's lobby"
    );

    // A lobby only the stranger has: its answer counts once nobody else's did.
    let own = format!("strangers-{}", std::process::id());
    let mut l = Lobby::new("test.lobby");
    l.id = own.clone();
    l.join_by_id = true;
    s.create_lobby(l).unwrap();
    j.join_by_id("test.lobby", &own).unwrap();
    assert_eq!(join_result(&lans, &mut seen, 1, &own, 10), JoinResult::Ok);
    assert_eq!(j.lobby(&own).map(|l| l.owner), Some(is));
    for l in lans {
        l.shutdown();
    }
}

/// A join by id that two LAN players answer for under different keys (one hosts a lobby
/// of its own under the other's lobby's id): neither is taken, and neither keeps us as a
/// member. With only the real one left it goes through, and as soon as everyone has
/// answered.
#[test]
fn a_join_by_id_two_lan_players_answer_for_goes_nowhere() {
    let game = format!("test:public-dispute:{}", std::process::id());
    crate::take_turn();
    let lan = |name: &str| {
        Lan::start(Options {
            game: game.clone(),
            identity: Identity::ephemeral(name),
            discovery_port: base_port(60),
            extra_targets: Vec::new(),
            log: test_log(),
            internet: None,
            public: None,
            lan_discovery: true,
            public_voice: None,
        })
        .expect("start")
    };
    let (o, f, j) = (lan("o"), lan("f"), lan("j"));
    let lans = [&o, &f, &j];
    let mut seen = vec![Vec::new(), Vec::new(), Vec::new()];
    let (io, i_f, ij) = (o.me(), f.me(), j.me());
    wait_all(&lans, &mut seen, 60, |e| {
        joined(&e[2], io) && joined(&e[2], i_f) && joined(&e[1], io)
    });
    let id = format!("disputed-{}", std::process::id());
    let lobby = || {
        let mut l = Lobby::new("test.lobby");
        l.id = id.clone();
        l.max_members = 4;
        l.join_by_id = true;
        l
    };
    o.create_lobby(lobby()).unwrap();
    f.create_lobby(lobby()).unwrap();
    j.join_by_id("test.lobby", &id).unwrap();
    assert_eq!(
        join_result(&lans, &mut seen, 2, &id, 10),
        JoinResult::NotFound,
        "one of two answers was taken"
    );
    assert!(j.lobby(&id).is_none());
    wait_all(&lans, &mut seen, 10, |_| {
        o.lobby(&id).is_some_and(|l| l.member(ij).is_none())
            && f.lobby(&id).is_some_and(|l| l.member(ij).is_none())
    });

    f.leave(&id).unwrap();
    let t0 = Instant::now();
    j.join_by_id("test.lobby", &id).unwrap();
    assert_eq!(join_result(&lans, &mut seen, 2, &id, 10), JoinResult::Ok);
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "everyone answered, yet it took {:?}",
        t0.elapsed()
    );
    assert_eq!(j.lobby(&id).map(|l| l.owner), Some(io));
    for l in lans {
        l.shutdown();
    }
}

/// What a game makes a lobby (friends only, invite only) holds for strangers. Every
/// public player has every other's id, and a search by member or by id used to hand
/// over such a lobby, which the owner then let anyone into.
#[test]
fn strangers_get_into_private_lobbies_only_when_invited_or_from_a_shared_one() {
    let game = format!("test:public-private:{}", std::process::id());
    let (pa, pb) = (base_port(42), base_port(43));
    let a = start(
        &game,
        "a",
        base_port(44),
        public_cfg("Ann", pa, None, vec![format!("127.0.0.1:{pb}")]),
    );
    let b = start(
        &game,
        "b",
        base_port(45),
        public_cfg("Ben", pb, None, vec![format!("127.0.0.1:{pa}")]),
    );
    let lans = [&a, &b];
    let mut seen = vec![Vec::new(), Vec::new()];
    let (ida, idb) = (a.me(), b.me());
    wait_all(&lans, &mut seen, 30, |s| {
        joined(&s[0], idb) && joined(&s[1], ida)
    });
    assert!(!a.knows(idb) && !b.knows(ida));

    let make = |permission: Permission| {
        let mut l = Lobby::new("steam.lobby");
        l.permission = permission;
        l.join_by_id = true;
        a.create_lobby(l).unwrap()
    };
    let (invite_only, friends, open) = (
        make(Permission::InviteOnly),
        make(Permission::Presence),
        make(Permission::Public),
    );
    // "Friends" is listed like a public lobby, for everyone but strangers.
    let listed = make(Permission::Friends);

    // Looking for the host's lobbies, or for one by its id, finds only the public one.
    let mut by_member = Query::new("steam.lobby");
    by_member.member = Some(ida);
    let found: Vec<String> = search(&lans, &mut seen, 1, by_member.clone())
        .into_iter()
        .map(|l| l.id)
        .collect();
    assert_eq!(found, std::slice::from_ref(&open.id));
    let mut by_id = Query::new("steam.lobby");
    by_id.lobby_id = Some(invite_only.id.clone());
    assert!(search(&lans, &mut seen, 1, by_id).is_empty());

    // Knowing the id anyway (ids get about) doesn't get a stranger in.
    assert!(
        search(&lans, &mut seen, 1, Query::new("steam.lobby"))
            .iter()
            .all(|l| l.id == open.id)
    );
    // All three at once, each way: a refused join waits out the host's JOIN_WAIT, and
    // one after another they took 12 s.
    let private = [&invite_only, &friends, &listed];
    let from = seen[1].len();
    for l in private {
        b.join(l).unwrap();
    }
    for (l, r) in private
        .iter()
        .zip(join_results(&lans, &mut seen, 1, from, &private, 10))
    {
        assert_eq!(r, JoinResult::NotAllowed, "{}", l.id);
    }
    let from = seen[1].len();
    for l in private {
        b.join_by_id("steam.lobby", &l.id).unwrap();
    }
    for (l, r) in private
        .iter()
        .zip(join_results(&lans, &mut seen, 1, from, &private, 10))
    {
        assert_ne!(r, JoinResult::Ok, "{}", l.id);
        assert_eq!(a.lobby(&l.id).unwrap().members.len(), 1);
    }

    // The host invites: now this player may come in, and finds the lobby by its id.
    assert_eq!(a.invite(Some(idb), "", Some(&invite_only)), 1);
    assert!(a.knows(idb));
    b.join_by_id("steam.lobby", &invite_only.id).unwrap();
    assert_eq!(
        join_result(&lans, &mut seen, 1, &invite_only.id, 10),
        JoinResult::Ok
    );
    // ... and being kicked takes the invite back (the lobby they shared is gone too).
    a.kick(&invite_only.id, idb).unwrap();
    wait_all(&lans, &mut seen, 10, |_| b.lobby(&invite_only.id).is_none());
    assert!(!a.knows(idb));
    b.join(&friends).unwrap();
    assert_eq!(
        join_result(&lans, &mut seen, 1, &friends.id, 10),
        JoinResult::NotAllowed
    );

    // From a lobby they share (the public one), the others open: a game's voice or
    // party network behind its public lobby.
    b.join(&open).unwrap();
    assert_eq!(
        join_result(&lans, &mut seen, 1, &open.id, 10),
        JoinResult::Ok
    );
    assert!(a.knows(idb) && b.knows(ida));
    assert_eq!(search(&lans, &mut seen, 1, by_member).len(), 4);
    assert_eq!(
        search(&lans, &mut seen, 1, Query::new("steam.lobby")).len(),
        2,
        "the public one and the friends one"
    );
    b.join(&friends).unwrap();
    assert_eq!(
        join_result(&lans, &mut seen, 1, &friends.id, 10),
        JoinResult::Ok
    );
    for l in lans {
        l.shutdown();
    }
}
