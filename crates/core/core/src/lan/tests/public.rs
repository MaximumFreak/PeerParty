use super::*;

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
fn listening_ports_format_parse_and_bounds() {
    assert_eq!(format_listening_ports(&[]), "");
    assert_eq!(format_listening_ports(&[(true, 0), (false, 0)]), "");

    let raw = vec![
        (false, 30814),
        (true, 30814),
        (true, 27015),
        (true, 27015),
        (false, 0),
        (false, 7777),
        (true, 10001),
        (true, 10002),
        (true, 10003),
        (true, 10004),
        (true, 10005),
        (true, 10006),
    ];
    let formatted = format_listening_ports(&raw);
    assert_eq!(
        formatted,
        "t:10001,t:10002,t:10003,t:10004,t:10005,t:10006,t:27015,t:30814"
    );
    let parsed = parse_listening_ports(&formatted);
    assert_eq!(parsed.len(), MAX_PUBLISHED_PORTS);
    assert_eq!(parsed[0], (true, 10001));
    assert_eq!(parsed[7], (true, 30814));

    // Strict parsing rejects malformed entries, bad prefixes, zero, and overflow.
    assert_eq!(
        parse_listening_ports("u:7777, t:27015, x:1234, t:0, u:99999, t:abc, , u:7777, t:+5"),
        vec![(true, 27015), (false, 7777)]
    );
}

#[test]
fn public_presence_strips_listening_ports() {
    let stand_in = std::net::Ipv4Addr::new(198, 18, 7, 7);
    let mut msg = Msg::Presence {
        kv: vec![
            (PORTS_PRESENCE_KEY.into(), "t:30814,u:30814".into()),
            ("status".into(), "Hosting".into()),
        ],
    };

    // Outbound scrubbing removes ports for public peers while keeping benign keys.
    let outbound = scrub_outbound(&msg, stand_in).expect("presence is scrubbed");
    let Msg::Presence { kv: out_kv } = outbound else {
        unreachable!()
    };
    assert_eq!(out_kv, vec![("status".into(), "Hosting".into())]);

    // Inbound scrubbing removes ports from public strangers too.
    scrub_public(&mut msg, stand_in);
    let Msg::Presence { kv: in_kv } = msg else {
        unreachable!()
    };
    assert_eq!(in_kv, vec![("status".into(), "Hosting".into())]);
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
