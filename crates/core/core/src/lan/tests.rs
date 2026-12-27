use super::*;

mod inbox;
mod lobby_keys;
mod presence;

const SECRET: [u8; 32] = [42; 32];

/// `l` under its owner's claim for `term`, signed with SECRET.
fn signed(mut l: Lobby, term: u64) -> Lobby {
    l.claim = crate::lobby::Claim::make(&SECRET, &l.id, l.owner, term);
    l
}

fn state(l: &Lobby) -> Msg {
    Msg::State {
        lobby: l.clone(),
        secret: SECRET,
    }
}

#[test]
fn a_relay_between_lan_players_isnt_the_internet() {
    let entry = |public, relayed| TunnelEntry {
        tunnel: inet::Tunnel {
            id: PeerId::default(),
            public,
            key: None,
            name: String::new(),
        },
        down: None,
        closed: None,
        relayed,
    };
    assert!(!crosses_internet(&entry(false, Some(Trust::Lan))));
    assert!(crosses_internet(&entry(false, Some(Trust::Room))));
    assert!(crosses_internet(&entry(true, Some(Trust::Public))));
    assert!(crosses_internet(&entry(false, None)));
    assert!(crosses_internet(&entry(true, None)));
}

#[test]
fn numbered_messages_weigh_what_they_carry() {
    let data = Msg::ChanData {
        socket: "s".into(),
        channel: 0,
        reliable: true,
        data: vec![0; 1 << 20],
    };
    let alone = weight(&data);
    assert!(alone > 1 << 20);
    assert_eq!(
        weight(&Msg::Numbered {
            n: 1,
            msg: Box::new(data)
        }),
        alone
    );
}

#[test]
fn public_messages_lose_their_addresses() {
    let w = std::net::Ipv4Addr::new(198, 18, 7, 7);
    let attr = |k: &str, v: &str| Attr {
        key: k.into(),
        value: crate::lobby::Value::Str(v.into()),
        public: true,
    };
    let mut l = Lobby::new("eos.lobby");
    l.attrs = vec![
        attr("host", "192.168.1.20:7777"),
        attr("version", "1.0.7.2"),
        attr("n", "x"),
    ];
    l.members.push(Member {
        id: PeerId::default(),
        attrs: vec![attr("addr", "[2001:db8::5]:9000")],
    });
    let mut msgs = vec![
        Msg::Presence {
            kv: vec![("connect".into(), "+connect 203.0.113.5:27015".into())],
        },
        Msg::SearchReply {
            search: 1,
            lobbies: vec![l.clone()],
        },
        Msg::State {
            lobby: l.clone(),
            secret: [0; 32],
        },
        Msg::MemberAttrs {
            lobby: "x".into(),
            attrs: vec![attr("ip", "10.0.0.9")],
        },
        Msg::Invite {
            connect: "+connect 10.0.0.9:27015".into(),
            lobby: Some(l),
        },
    ];
    for m in &mut msgs {
        assert!(may_carry_addresses(m));
        scrub_public(m, w);
        let shown = format!("{m:?}");
        for real in ["192.168.1.20", "2001:db8", "203.0.113.5", "10.0.0.9"] {
            assert!(!shown.contains(real), "{shown}");
        }
        assert!(shown.contains("198.18.7.7"), "{shown}");
    }
    let Msg::State { lobby, .. } = &msgs[2] else {
        unreachable!()
    };
    assert_eq!(
        lobby.attrs[0].value,
        crate::lobby::Value::Str("198.18.7.7:7777".into())
    );
    assert_eq!(
        lobby.attrs[1].value,
        crate::lobby::Value::Str("1.0.7.2".into()),
        "a version was taken for an address"
    );
    assert_eq!(
        lobby.members[0].attrs[0].value,
        crate::lobby::Value::Str("198.18.7.7:9000".into())
    );
    // A member the owner relays keeps its own stand-in, not the owner's.
    let relayed = PeerId::random();
    let mut l = Lobby::new("eos.lobby");
    l.members.push(Member {
        id: relayed,
        attrs: vec![attr("addr", "192.168.1.30:7777")],
    });
    let mut m = Msg::State {
        lobby: l,
        secret: [0; 32],
    };
    scrub_public(&mut m, w);
    let Msg::State { lobby, .. } = &m else {
        unreachable!()
    };
    let want = format!("{}:7777", crate::redact::stand_in(&relayed.0));
    assert_eq!(
        lobby.members[0].attrs[0].value,
        crate::lobby::Value::Str(want)
    );
    assert!(!may_carry_addresses(&Msg::ChanData {
        socket: "s".into(),
        channel: 0,
        reliable: true,
        data: Vec::new()
    }));
}

#[test]
fn public_lobbies_are_bounded() {
    let attr = |k: &str, v: crate::lobby::Value| Attr {
        key: k.into(),
        value: v,
        public: true,
    };
    let mut l = Lobby::new("eos.lobby");
    l.id = "x".into();
    l.max_members = 1000;
    l.attrs = vec![
        attr("ok", crate::lobby::Value::Str("fine".into())),
        attr(
            "huge",
            crate::lobby::Value::Str("v".repeat(PUBLIC_VALUE_BYTES + 1)),
        ),
        attr(&"k".repeat(300), crate::lobby::Value::Int(1)),
        attr("nan", crate::lobby::Value::Double(f64::NAN)),
    ];
    l.attrs
        .extend((0..500).map(|i| attr(&format!("a{i}"), crate::lobby::Value::Bool(true))));
    l.members = vec![Member {
        id: PeerId([1; 16]),
        attrs: vec![attr(
            "big",
            crate::lobby::Value::Str("m".repeat(PUBLIC_VALUE_BYTES + 1)),
        )],
    }];
    let mut m = Msg::State {
        lobby: l.clone(),
        secret: [0; 32],
    };
    assert!(cap_public(&mut m));
    let Msg::State { lobby: got, .. } = m else {
        unreachable!()
    };
    assert_eq!(got.attrs.len(), PUBLIC_ATTRS);
    assert_eq!(got.attrs[0].key, "ok");
    assert!(
        got.attrs
            .iter()
            .all(|a| a.key != "huge" && a.key != "nan" && a.key.len() <= PUBLIC_KEY_BYTES)
    );
    assert!(got.members[0].attrs.is_empty());
    assert_eq!(got.max_members, PUBLIC_MEMBERS as u32);

    let mut crowded = l.clone();
    crowded.members = (0..100)
        .map(|i| Member {
            id: PeerId([i; 16]),
            attrs: Vec::new(),
        })
        .collect();
    assert!(!cap_public(&mut Msg::State {
        lobby: crowded.clone(),
        secret: [0; 32]
    }));
    let mut reply = Msg::SearchReply {
        search: 1,
        lobbies: vec![crowded.clone(), l.clone()],
    };
    assert!(cap_public(&mut reply));
    let Msg::SearchReply { lobbies, .. } = reply else {
        unreachable!()
    };
    assert_eq!(lobbies.len(), 1, "the crowded lobby is dropped");
    let mut invite = Msg::Invite {
        connect: "c".into(),
        lobby: Some(crowded),
    };
    assert!(cap_public(&mut invite));
    assert!(matches!(invite, Msg::Invite { lobby: None, .. }));
    assert!(!cap_public(&mut Msg::Invite {
        connect: "c".repeat(5000),
        lobby: None
    }));
    assert!(cap_public(&mut Msg::Invite {
        connect: "+connect 198.18.0.5:27015".into(),
        lobby: None
    }));
    assert!(cap_public(&mut Msg::Invite {
        connect: "lobby:123456".into(),
        lobby: None
    }));
    assert!(!cap_public(&mut Msg::Invite {
        connect: "+connect 1.2.3.4 +exec evil".into(),
        lobby: None
    }));
    assert!(!cap_public(&mut Msg::Invite {
        connect: "+connect 1.2.3.4;quit".into(),
        lobby: None
    }));
    assert!(!cap_public(&mut Msg::Invite {
        connect: "+connect 1.2.3.4\n+exec x".into(),
        lobby: None
    }));
}

#[test]
fn public_joins_are_bounded() {
    assert!(cap_public(&mut Msg::Join {
        lobby: "x".into(),
        secret: "letmein".into()
    }));
    assert!(cap_public(&mut Msg::Join {
        lobby: "l".repeat(PUBLIC_ID_BYTES),
        secret: "s".repeat(PUBLIC_JOIN_SECRET_BYTES)
    }));
    assert!(!cap_public(&mut Msg::Join {
        lobby: "x".into(),
        secret: "s".repeat(PUBLIC_JOIN_SECRET_BYTES + 1)
    }));
    assert!(!cap_public(&mut Msg::Join {
        lobby: "l".repeat(PUBLIC_ID_BYTES + 1),
        secret: "letmein".into()
    }));
}

/// A layer may raise the text cap for its own namespace. Every other lobby, and a
/// member update for a lobby we don't know, stays at the usual cap.
#[test]
fn a_layer_can_raise_only_its_own_namespace() {
    let attr = |k: &str, n: usize| Attr {
        key: k.into(),
        value: crate::lobby::Value::Str("v".repeat(n)),
        public: true,
    };
    let lobby = |ns: &str, n: usize, member: usize| {
        let mut l = Lobby::new(ns);
        l.id = "x".into();
        l.attrs = vec![attr("body", n)];
        l.members = vec![Member {
            id: PeerId([1; 16]),
            attrs: vec![attr("mine", member)],
        }];
        l
    };
    let kept = |ns: &str, n: usize, member: usize| {
        let mut m = Msg::State {
            lobby: lobby(ns, n, member),
            secret: [0; 32],
        };
        assert!(cap_public(&mut m));
        let Msg::State { lobby, .. } = m else {
            unreachable!()
        };
        (lobby.attrs.len(), lobby.members[0].attrs.len())
    };
    assert_eq!(
        kept("rallyhere.session", 5_000, 2_000),
        (0, 0),
        "until the layer asks, the usual cap"
    );
    assert_eq!(member_value_limit(None), PUBLIC_VALUE_BYTES);
    allow_longer_public_values("rallyhere.session", PUBLIC_VALUE_BYTES_LONG);
    assert_eq!(kept("rallyhere.session", 5_000, 2_000), (1, 1));
    assert_eq!(
        kept("rallyhere.session", PUBLIC_VALUE_BYTES_LONG + 1, 1),
        (0, 1)
    );
    assert_eq!(
        kept("eos.lobby", PUBLIC_VALUE_BYTES + 1, PUBLIC_VALUE_BYTES + 1),
        (0, 0)
    );
    assert_eq!(member_value_limit(Some("eos.lobby")), PUBLIC_VALUE_BYTES);
    assert_eq!(
        member_value_limit(Some("rallyhere.session")),
        PUBLIC_VALUE_BYTES_LONG
    );
}

/// A snapshot held back for a stranger's quick attribute changes goes out once its
/// time is up; held-back state for a lobby we no longer host is forgotten.
#[test]
fn a_strangers_held_back_snapshot_goes_out_later() {
    let mut l = Lobby::new("eos.lobby");
    l.id = "x".into();
    let mut s = State::default();
    s.lobbies.insert("x".into(), Held::new(l, Role::Hosting));
    let now = Instant::now();
    s.stranger_casts.insert("x".into(), (now, true));
    s.stranger_casts.insert("gone".into(), (now, true));
    s.send_owed_casts(now + STRANGER_CAST_EVERY / 2);
    assert_eq!(s.stranger_casts.get("x"), Some(&(now, true)), "not yet");
    assert!(!s.stranger_casts.contains_key("gone"));
    let later = now + STRANGER_CAST_EVERY;
    s.send_owed_casts(later);
    assert_eq!(s.stranger_casts.get("x"), Some(&(later, false)), "sent");
    s.send_owed_casts(later + Duration::from_secs(11));
    assert!(s.stranger_casts.is_empty(), "quiet for a while: forgotten");
}

/// A stranger's join that waits for a lobby closed meanwhile, or from a player who
/// left, is let go: it doesn't keep one of the JOINS_WAITING places for good.
#[test]
fn waiting_joins_with_nobody_to_answer_go() {
    let mut s = State::default();
    let (me, gone) = (PeerId([1; 16]), PeerId([2; 16]));
    let now = Instant::now();
    let mut l = Lobby::new("eos.lobby");
    l.id = "hosted".into();
    s.lobbies.insert(l.id.clone(), Held::new(l, Role::Hosting));
    for i in 0..JOINS_WAITING {
        s.waiting
            .push((gone, format!("closed {i}"), now + JOIN_WAIT));
    }
    s.waiting.push((gone, "hosted".into(), now + JOIN_WAIT));
    s.answer_waiting_joins(me, now);
    assert!(s.waiting.is_empty(), "{:?}", s.waiting);
    assert!(s.events.is_empty());
}
/// The heir's first State, sent as soon as it noticed the owner gone, isn't lost on a
/// member that notices a moment later; one from any other member, or while the owner
/// is still here, changes nothing.
#[test]
fn the_heirs_first_state_waits_for_the_owners_loss() {
    let (heir, me, owner, other) = (
        PeerId([2; 16]),
        PeerId([6; 16]),
        PeerId([5; 16]),
        PeerId([7; 16]),
    );
    let member = |id| Member {
        id,
        attrs: Vec::new(),
    };
    let mut l = Lobby::new("eos.lobby");
    l.id = "x".into();
    l.owner = owner;
    l.members = vec![member(owner), member(heir), member(me), member(other)];
    let l = signed(l, 1);
    let mut s = State::default();
    s.lobbies
        .insert(l.id.clone(), Held::new(l.clone(), Role::Joined));

    let mut by_heir = l.clone();
    by_heir.owner = heir;
    by_heir.members.retain(|m| m.id != owner);
    by_heir.attrs.push(Attr {
        key: "map".into(),
        value: crate::lobby::Value::Str("new".into()),
        public: true,
    });
    let by_heir = signed(by_heir, 2);
    let mut by_other = by_heir.clone();
    by_other.owner = other;
    let by_other = signed(by_other, 2);
    s.handle(me, other, state(&by_other), true);
    s.handle(me, heir, state(&by_heir), true);
    assert_eq!(
        s.lobbies["x"].lobby, l,
        "nothing changes while the owner is here"
    );
    assert!(s.events.is_empty());

    s.peer_lost(me, owner);
    assert_eq!(
        s.lobbies["x"].lobby, by_heir,
        "the heir's snapshot, attributes and all"
    );
    let events: Vec<_> = s.events.drain(..).collect();
    assert!(events.iter().any(|e| matches!(e, Event::MemberStatus { member, status: MemberStatus::Disconnected, .. } if *member == owner)));
    assert!(events.iter().any(|e| matches!(e, Event::MemberStatus { member, status: MemberStatus::Promoted, .. } if *member == heir)));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::LobbyUpdated { .. })),
        "{events:?}"
    );
}

/// Member attributes sent to an owner that hands the lobby on before reading them
/// aren't lost: they go to the new owner, or apply here when that's us (M-12).
#[test]
fn member_attributes_survive_a_hand_off() {
    let (owner, heir, me) = (PeerId([5; 16]), PeerId([2; 16]), PeerId([6; 16]));
    let ready = vec![Attr {
        key: "ready".into(),
        value: crate::lobby::Value::Str("1".into()),
        public: true,
    }];
    let member = |id| Member {
        id,
        attrs: Vec::new(),
    };
    let mut l = Lobby::new("eos.lobby");
    l.id = "x".into();
    l.owner = owner;
    l.host_migration = true;
    l.members = vec![member(owner), member(heir), member(me)];
    let l = signed(l, 1);
    let mut s = State::default();
    s.lobbies.insert(
        l.id.clone(),
        Held {
            wanted: Some(ready.clone()),
            ..Held::new(l.clone(), Role::Joined)
        },
    );
    // The old owner names its heir without our attributes: still wanted (sent on).
    let mut handed = l.clone();
    handed.owner = heir;
    handed.members.retain(|m| m.id != owner);
    let handed = signed(handed, 2);
    s.handle(me, owner, state(&handed), true);
    assert_eq!(s.lobbies["x"].lobby.owner, heir);
    assert_eq!(s.lobbies["x"].wanted.as_ref(), Some(&ready));
    // Once a State shows them, nothing more is sent at the next hand-off.
    let mut shown = handed.clone();
    shown.member_mut(me).unwrap().attrs = ready.clone();
    s.handle(me, heir, state(&shown), true);
    let mut again = shown.clone();
    again.owner = owner;
    s.handle(me, heir, state(&signed(again, 3)), true);
    assert_eq!(s.lobbies["x"].wanted, None);

    // We inherit: our attributes apply here.
    let mut s = State::default();
    s.lobbies.insert(
        l.id.clone(),
        Held {
            wanted: Some(ready.clone()),
            ..Held::new(l.clone(), Role::Joined)
        },
    );
    let mut to_me = l.clone();
    to_me.owner = me;
    to_me.members.retain(|m| m.id != owner);
    s.handle(me, owner, state(&signed(to_me, 2)), true);
    assert_eq!(s.lobbies["x"].role, Role::Hosting);
    assert_eq!(s.lobbies["x"].lobby.member(me).unwrap().attrs, ready);
    assert!(
        s.events
            .iter()
            .any(|e| matches!(e, Event::MemberUpdated { member, .. } if *member == me))
    );
}

/// A stand-in address goes to the most trusted peer, then the one here longest: a
/// stranger who came first doesn't keep it from a friend or a LAN player.
#[test]
fn peers_stand_by_trust_then_time() {
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    let id = |b: u8| PeerId([b; 16]);
    let order = by_standing(
        [
            (Trust::Public, false, at(0), id(1)),
            (Trust::Room, false, at(5), id(2)),
            (Trust::Lan, false, at(9), id(3)),
            (Trust::Room, false, at(1), id(4)),
            (Trust::Public, false, at(3), id(5)),
            (Trust::Lan, false, at(2), id(6)),
        ]
        .into_iter(),
    );
    assert_eq!(order, [id(6), id(3), id(4), id(2), id(1), id(5)]);
}

/// A member asking to join again (its answer was lost) is answered without the
/// others being told it joined twice.
#[test]
fn a_repeated_join_is_quiet() {
    let (me, guest) = (PeerId([1; 16]), PeerId([2; 16]));
    let mut l = Lobby::new("eos.lobby");
    l.id = "x".into();
    l.owner = me;
    l.members = vec![
        Member {
            id: me,
            attrs: Vec::new(),
        },
        Member {
            id: guest,
            attrs: Vec::new(),
        },
    ];
    let mut s = State::default();
    s.lobbies
        .insert(l.id.clone(), Held::new(l.clone(), Role::Hosting));
    s.handle(
        me,
        guest,
        Msg::Join {
            lobby: "x".into(),
            secret: String::new(),
        },
        true,
    );
    assert!(s.events.is_empty(), "{:?}", s.events);
    assert_eq!(s.lobbies["x"].lobby, l);
}

/// When an already-joined member re-sends `Msg::Join` (e.g. after losing its initial
/// `JoinReply` and `Msg::State`), the host sends both `JoinReply(Ok)` and `Msg::State`
/// so the member's roster, attrs, and migration secret catch up without emitting a
/// duplicate `MemberStatus::Joined` event.
#[test]
fn a_repeated_join_resends_state_to_requester() {
    let port = crate::test_ports::claim(1);
    let make = |name: &str| {
        Lan::start(Options {
            game: "test-repeated-join-state".into(),
            identity: Identity::ephemeral(name),
            discovery_port: port,
            extra_targets: Vec::new(),
            log: |_| {},
            internet: None,
            public: None,
            lan_discovery: true,
            public_voice: None,
        })
        .expect("start")
    };
    fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while !check() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
    let host = make("host");
    let guest = make("guest");
    let connected = wait_until(Duration::from_secs(10), || {
        host.tick();
        guest.tick();
        let _ = host.poll();
        let _ = guest.poll();
        host.peer_ip(guest.me()).is_some() && guest.peer_ip(host.me()).is_some()
    });
    assert!(connected, "peers never connected");

    let mut lobby = Lobby::new("steam.lobby");
    lobby.host_migration = true;
    lobby.attrs.push(Attr {
        key: "mode".into(),
        value: crate::lobby::Value::Str("coop".into()),
        public: true,
    });
    let created = host.create_lobby(lobby).expect("create_lobby");
    guest.join(&created).expect("initial join");

    let is_ok = |ev: &Event| matches!(ev, Event::JoinDone { lobby, result: JoinResult::Ok } if *lobby == created.id);
    let is_host_join = |ev: &Event| {
        matches!(ev, Event::MemberStatus { lobby, member, status: MemberStatus::Joined }
            if *lobby == created.id && *member == guest.me())
    };
    let (mut joined, mut host_joined) = (false, false);
    let ok = wait_until(Duration::from_secs(10), || {
        host.tick();
        guest.tick();
        host_joined |= host.poll().iter().any(is_host_join);
        joined |= guest.poll().iter().any(is_ok);
        // Wait for the initial Msg::State to arrive on `guest` too; otherwise removing
        // `created.id` below can race with the in-flight Msg::State and make `handle_state`
        // emit a spurious Msg::Leave, causing `host` to drop `guest` and re-add it on re-join.
        joined
            && host_joined
            && guest
                .lobby(&created.id)
                .is_some_and(|l| l.member(guest.me()).is_some())
    });
    assert!(
        ok,
        "initial join timed out (joined={joined}, host_joined={host_joined})"
    );

    // Drop the guest's local lobby state and re-join with an empty placeholder
    // (as if the initial JoinReply + Msg::State were lost).
    guest.inner.state.lock().lobbies.remove(&created.id);
    let mut placeholder = Lobby::new("steam.lobby");
    placeholder.id = created.id.clone();
    placeholder.owner = host.me();
    guest.join(&placeholder).expect("re-join");

    let (mut rejoined, mut host_dup_join) = (false, false);
    let got_state = wait_until(Duration::from_secs(10), || {
        host.tick();
        guest.tick();
        host_dup_join |= host.poll().iter().any(is_host_join);
        rejoined |= guest.poll().iter().any(is_ok);
        rejoined
            && guest
                .lobby(&created.id)
                .is_some_and(|l| l.member(guest.me()).is_some())
    });
    assert!(
        got_state,
        "re-join did not receive Msg::State (rejoined={rejoined}, lobby={:?})",
        guest.lobby(&created.id)
    );

    assert!(
        !host_dup_join,
        "host emitted duplicate MemberStatus::Joined"
    );
    let got = guest.lobby(&created.id).expect("guest lobby");
    assert!(got.member(host.me()).is_some());
    assert!(got.member(guest.me()).is_some());
    assert!(got.attrs.iter().any(|a| a.key == "mode"));
    assert!(
        guest.inner.state.lock().lobbies[&created.id]
            .secret
            .is_some(),
        "trusted member should receive migration secret on repeated join"
    );
}

/// The owner's front end decides on the secret a join comes with; a refused joiner
/// isn't added, an accepted one is.
#[test]
fn the_owners_join_check_decides_on_the_secret() {
    fn check(_: &Lobby, _: PeerId, secret: &str) -> Option<JoinResult> {
        (secret != "letmein").then_some(JoinResult::WrongSecret)
    }
    let (me, guest) = (PeerId([1; 16]), PeerId([2; 16]));
    let mut l = Lobby::new("ugs.lobby");
    l.id = "x".into();
    l.owner = me;
    l.permission = crate::lobby::Permission::Public;
    l.members = vec![Member {
        id: me,
        attrs: Vec::new(),
    }];
    let mut s = State::default();
    s.join_checks.insert("ugs.lobby".into(), check);
    s.lobbies
        .insert(l.id.clone(), Held::new(l.clone(), Role::Hosting));
    s.handle(
        me,
        guest,
        Msg::Join {
            lobby: "x".into(),
            secret: "guess".into(),
        },
        true,
    );
    assert!(s.lobbies["x"].lobby.member(guest).is_none());
    assert!(s.events.is_empty(), "{:?}", s.events);
    s.handle(
        me,
        guest,
        Msg::Join {
            lobby: "x".into(),
            secret: "letmein".into(),
        },
        true,
    );
    assert!(s.lobbies["x"].lobby.member(guest).is_some());
    // Another namespace's lobbies aren't this check's.
    s.lobbies.get_mut("x").unwrap().lobby.namespace = "eos.lobby".into();
    let other = PeerId([3; 16]);
    s.handle(
        me,
        other,
        Msg::Join {
            lobby: "x".into(),
            secret: String::new(),
        },
        true,
    );
    assert!(s.lobbies["x"].lobby.member(other).is_some());
}

fn assert_ration_behavior(burst: f32, every: Duration) {
    let t0 = Instant::now();
    let mut r = Ration::new(burst, t0);
    let mut take = |now: Instant| r.take(now, burst, every);
    assert_eq!(
        (0..100).filter(|_| take(t0)).count(),
        burst as usize,
        "a burst, then no more"
    );
    assert!(!take(t0 + every / 2));
    assert!(take(t0 + every * 2), "one more after a wait");
    // A long wait doesn't save up more than the burst.
    let later = t0 + Duration::from_secs(3600);
    assert_eq!((0..100).filter(|_| take(later)).count(), burst as usize);
}

#[test]
fn a_public_players_invites_are_rationed() {
    assert_ration_behavior(PUBLIC_INVITE_BURST, PUBLIC_INVITE_EVERY);
}

#[test]
fn a_public_players_joins_are_rationed() {
    assert_ration_behavior(PUBLIC_JOIN_BURST, PUBLIC_JOIN_EVERY);
}

#[test]
fn gap_buffered_ordered_messages_drain_atomically_in_order() {
    let port = crate::test_ports::claim(1);
    let make = |name: &str| {
        Lan::start(Options {
            game: "test-gap-order".into(),
            identity: Identity::ephemeral(name),
            discovery_port: port,
            extra_targets: Vec::new(),
            log: |_| {},
            internet: None,
            public: None,
            lan_discovery: true,
            public_voice: None,
        })
        .expect("start")
    };
    let host = make("host");
    let guest = make("guest");
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.peer_ip(guest.me()).is_none() || guest.peer_ip(host.me()).is_none() {
        assert!(Instant::now() < deadline, "peers never connected");
        host.tick();
        guest.tick();
        let _ = host.poll();
        let _ = guest.poll();
        std::thread::sleep(Duration::from_millis(5));
    }

    let peer = guest.me();
    let conn = {
        let mut s = host.inner.state.lock();
        s.insert_chan(
            (peer, "gap:order".into()),
            Chan::new(ChanState::Open, "gap:order"),
        );
        s.peers.get(&peer).expect("peer").conn.clone()
    };
    let numbered = |n: u64| Msg::Numbered {
        n,
        msg: Box::new(Msg::ChanData {
            socket: "gap:order".into(),
            channel: 0,
            reliable: true,
            data: n.to_le_bytes().to_vec(),
        }),
    };

    for round in 0..64u64 {
        let base = host
            .inner
            .state
            .lock()
            .peers
            .get(&peer)
            .expect("peer")
            .link
            .recv();
        host.inner.receive(&conn, numbered(base + 2), true, None);
        host.inner.receive(&conn, numbered(base + 3), true, None);
        {
            let s = host.inner.state.lock();
            let p = s.peers.get(&peer).expect("peer");
            assert_eq!(p.gap.len(), 2, "round {round}: expected 2 gap items");
            assert_eq!(p.link.recv(), base);
        }

        let barrier = std::sync::Barrier::new(2);
        let (a_inner, b_inner) = (Arc::clone(&host.inner), Arc::clone(&host.inner));
        let (a_conn, b_conn) = (Arc::clone(&conn), Arc::clone(&conn));
        let (m1, m4) = (numbered(base + 1), numbered(base + 4));
        std::thread::scope(|scope| {
            let t1 = scope.spawn(|| {
                barrier.wait();
                a_inner.receive(&a_conn, m1, true, None);
            });
            let t2 = scope.spawn(|| {
                barrier.wait();
                b_inner.receive(&b_conn, m4, true, None);
            });
            t1.join().expect("thread 1");
            t2.join().expect("thread 2");
        });

        let mut got = Vec::new();
        {
            let mut s = host.inner.state.lock();
            assert!(
                s.peers.get(&peer).expect("peer").gap.is_empty(),
                "round {round}: gap not drained"
            );
            while let Some(pkt) = s.inbox.take(Some(0), |sock| sock == "gap:order") {
                let bytes: [u8; 8] = pkt.data.try_into().expect("8-byte seq");
                got.push(u64::from_le_bytes(bytes));
            }
        }
        assert_eq!(
            got,
            vec![base + 1, base + 2, base + 3, base + 4],
            "round {round}: out-of-order delivery detected"
        );
    }
}

#[test]
fn gap_overflow_drains_unlocked_messages_immediately() {
    let port = crate::test_ports::claim(1);
    let make = |name: &str| {
        Lan::start(Options {
            game: "test-gap-overflow".into(),
            identity: Identity::ephemeral(name),
            discovery_port: port,
            extra_targets: Vec::new(),
            log: |_| {},
            internet: None,
            public: None,
            lan_discovery: true,
            public_voice: None,
        })
        .expect("start")
    };
    let host = make("host");
    let guest = make("guest");
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.peer_ip(guest.me()).is_none() || guest.peer_ip(host.me()).is_none() {
        assert!(Instant::now() < deadline, "peers never connected");
        host.tick();
        guest.tick();
        let _ = host.poll();
        let _ = guest.poll();
        std::thread::sleep(Duration::from_millis(5));
    }

    let peer = guest.me();
    let conn = {
        let mut s = host.inner.state.lock();
        s.insert_chan(
            (peer, "gap:overflow".into()),
            Chan::new(ChanState::Open, "gap:overflow"),
        );
        s.peers.get(&peer).expect("peer").conn.clone()
    };
    let base = host
        .inner
        .state
        .lock()
        .peers
        .get(&peer)
        .expect("peer")
        .link
        .recv();
    let big = |n: u64| Msg::Numbered {
        n,
        msg: Box::new(Msg::ChanData {
            socket: "gap:overflow".into(),
            channel: 0,
            reliable: true,
            // Each payload is MOVE_HOLD_BYTES / 2 so two fit within INBOX_MAX_BYTES
            // while their combined weight() exceeds MOVE_HOLD_BYTES.
            data: vec![n as u8; MOVE_HOLD_BYTES / 2],
        }),
    };

    // First message past the gap stays buffered under MOVE_HOLD_BYTES.
    host.inner.receive(&conn, big(base + 2), true, None);
    {
        let s = host.inner.state.lock();
        let p = s.peers.get(&peer).expect("peer");
        assert_eq!(p.gap.len(), 1);
        assert_eq!(p.link.recv(), base);
    }

    // Second message pushes p.gap_bytes past MOVE_HOLD_BYTES, triggering give_up_gap()
    // inside accept_ordered_msg; receive() must drain p.gap immediately.
    host.inner.receive(&conn, big(base + 3), true, None);
    {
        let mut s = host.inner.state.lock();
        let p = s.peers.get(&peer).expect("peer");
        assert_eq!(p.link.recv(), base + 3);
        assert!(p.gap.is_empty(), "gap entries left stranded after overflow");
        assert_eq!(p.gap_bytes, 0, "gap_bytes not cleared after overflow");
        let mut got = Vec::new();
        while let Some(pkt) = s.inbox.take(Some(0), |sock| sock == "gap:overflow") {
            assert_eq!(pkt.data.len(), MOVE_HOLD_BYTES / 2);
            got.push(pkt.data[0]);
        }
        assert_eq!(
            got,
            vec![(base + 2) as u8, (base + 3) as u8],
            "drained payloads missing or out of order"
        );
    }
}
