use super::*;

/// Photon Bolt over Photon (udpkit.platform.photon): the joiner says hello to the
/// master client (event 82, a string), punch info goes as event 80, and with punching
/// failed (no STUN on a LAN without internet) all Bolt traffic is relayed as unreliable
/// event 150 carrying a byte[] to one target actor, the receiver reading the sender from
/// parameter 254. Nobody else in the room may see it.
#[test]
fn bolt_relay_events_reach_only_their_target() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    let mut a = to_game("A", ns, "a", Proto::V18, op::CREATE_GAME, "bolt", None);
    a.event(ev::JOIN);
    let mut b = to_game("B", ns, "b", Proto::V18, op::JOIN_GAME, "bolt", None);
    a.event(ev::JOIN);
    let mut c = to_game("C", ns, "c", Proto::V18, op::JOIN_GAME, "bolt", None);
    a.event(ev::JOIN);
    b.event(ev::JOIN);
    b.raise_to(82, Value::Str(String::new()), &[1], true);
    let hello = a.event(82);
    assert_eq!(param(&hello.params, key::ACTOR_NR), Some(&Value::Int(2)));
    b.raise_to(80, Value::Str("punch info".into()), &[1], true);
    assert_eq!(
        param(&a.event(80).params, key::DATA),
        Some(&Value::Str("punch info".into()))
    );
    // Bolt packets both ways, unreliable.
    let packet: Vec<u8> = (0..=255u8).cycle().take(1100).collect();
    for i in 0..20u8 {
        let mut p = packet.clone();
        p[0] = i;
        a.raise_to(150, Value::Bytes(p), &[2], false);
    }
    let e = b.event(150);
    assert_eq!(param(&e.params, key::ACTOR_NR), Some(&Value::Int(1)));
    assert_eq!(
        param(&e.params, key::DATA)
            .and_then(Value::as_bytes)
            .map(|d| d.len()),
        Some(1100)
    );
    b.raise_to(150, Value::Bytes(vec![9; 40]), &[1], false);
    let e = a.event(150);
    assert_eq!(param(&e.params, key::ACTOR_NR), Some(&Value::Int(2)));
    assert_eq!(
        param(&e.params, key::DATA),
        Some(&Value::Bytes(vec![9; 40]))
    );
    // C saw none of it.
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        c.pump();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !c.inbox
            .iter()
            .any(|(m, _)| matches!(m, Msg::Event(e) if e.code == 150 || e.code == 82)),
        "C got another player's Bolt traffic"
    );
    host.stop();
}

/// Photon Fusion in Host mode: the room asks for the Fusion plugin, and PeerParty's
/// answers as actor 0 (fusion.rs): Join confirmations, Start naming the host, the
/// client's and host's addresses passed across; then game data relays as event 101.
#[test]
fn fusion_host_and_client_meet_through_the_plugin() {
    use super::super::fusion::{self, Body, Message, Version};
    let v = Version {
        protocol: 6,
        fusion: (2, 0, 6),
    };
    let send = |c: &mut Client, body: Body| {
        c.raise_to(
            100,
            Value::Bytes(fusion::encode(&Message::new(v, body))),
            &[0],
            true,
        );
    };
    let recv = |c: &mut Client| -> Vec<Body> {
        let e = c.event(100);
        assert_eq!(
            param(&e.params, key::ACTOR_NR),
            None,
            "plugin events have no sender"
        );
        fusion::decode(
            param(&e.params, key::DATA)
                .and_then(Value::as_bytes)
                .unwrap(),
        )
        .into_iter()
        .map(|m| m.body)
        .collect()
    };
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    let mut a = to_game("A", ns, "a", Proto::V18, op::CREATE_GAME, "fusion", None);
    send(
        &mut a,
        Body::Join {
            kind: 1,
            game_mode: fusion::CLIENT_SERVER,
            peer_mode: fusion::PEER_SERVER,
            requests: 0,
            unique_id: None,
            player_ref: -1,
            player_counter: 0,
        },
    );
    assert!(matches!(recv(&mut a)[..], [Body::Join { kind: 2, .. }]));
    assert!(matches!(
        recv(&mut a)[..],
        [Body::Start {
            remote_server: 1,
            ..
        }]
    ));
    send(
        &mut a,
        Body::ReflexiveInfo {
            actor: 1,
            public: [0; 3],
            private: [7, 0, 0],
            nat: 2,
            unique_id: None,
        },
    );
    let mut b = to_game("B", ns, "b", Proto::V18, op::JOIN_GAME, "fusion", None);
    send(
        &mut b,
        Body::Join {
            kind: 1,
            game_mode: fusion::CLIENT_SERVER,
            peer_mode: fusion::PEER_CLIENT,
            requests: 0,
            unique_id: None,
            player_ref: -1,
            player_counter: 0,
        },
    );
    assert!(matches!(recv(&mut b)[..], [Body::Join { kind: 2, .. }]));
    assert!(matches!(
        recv(&mut b)[..],
        [Body::Start {
            remote_server: 1,
            ..
        }]
    ));
    send(
        &mut b,
        Body::ReflexiveInfo {
            actor: 2,
            public: [0; 3],
            private: [8, 0, 0],
            nat: 2,
            unique_id: None,
        },
    );
    assert!(matches!(
        recv(&mut a)[..],
        [Body::ReflexiveInfo {
            actor: 2,
            private: [8, 0, 0],
            ..
        }]
    ));
    assert!(matches!(
        recv(&mut b)[..],
        [Body::ReflexiveInfo {
            actor: 1,
            private: [7, 0, 0],
            ..
        }]
    ));
    // Relayed game data.
    b.raise_to(101, Value::Bytes(vec![1, 2, 3]), &[1], false);
    let e = a.event(101);
    assert_eq!(param(&e.params, key::ACTOR_NR), Some(&Value::Int(2)));
    assert_eq!(
        param(&e.params, key::DATA),
        Some(&Value::Bytes(vec![1, 2, 3]))
    );
    let logs = logs.lock().join("\n");
    assert!(logs.contains("Fusion host joined as actor 1"), "{logs}");
    host.stop();
}

/// Fusion Shared mode end to end: two peers join, connect to the plugin's server through
/// the room (event 101 to actor 0) and get its state packets every tick.
#[test]
fn fusion_shared_peers_connect_to_the_plugin_server() {
    use super::super::fusion::{self, Body, Message, Version};
    let v = Version {
        protocol: 6,
        fusion: (2, 0, 6),
    };
    let send = |c: &mut Client, body: Body| {
        c.raise_to(
            100,
            Value::Bytes(fusion::encode(&Message::new(v, body))),
            &[0],
            true,
        );
    };
    let recv = |c: &mut Client| -> Vec<Body> {
        let e = c.event(100);
        fusion::decode(
            param(&e.params, key::DATA)
                .and_then(Value::as_bytes)
                .unwrap(),
        )
        .into_iter()
        .map(|m| m.body)
        .collect()
    };
    let relay = |c: &mut Client| -> Vec<u8> {
        let e = c.event(101);
        assert_eq!(
            param(&e.params, key::ACTOR_NR),
            Some(&Value::Int(0)),
            "the server's packets come from actor 0"
        );
        param(&e.params, key::DATA)
            .and_then(Value::as_bytes)
            .unwrap()
            .to_vec()
    };
    let connect = |id: u8| {
        let mut b = vec![0u8; 152];
        b[0] = 1;
        b[1] = 1;
        b[8] = id;
        Value::Bytes(b)
    };
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    let mut a = to_game("A", ns, "a", Proto::V18, op::CREATE_GAME, "fusion", None);
    send(
        &mut a,
        Body::Join {
            kind: 1,
            game_mode: fusion::SHARED,
            peer_mode: fusion::PEER_CLIENT,
            requests: 0,
            unique_id: None,
            player_ref: -1,
            player_counter: 0,
        },
    );
    assert!(matches!(recv(&mut a)[..], [Body::Join { kind: 2, .. }]));
    assert!(matches!(
        recv(&mut a)[..],
        [Body::Start {
            requests: fusion::start_requests::CONNECT_TO_SHARED,
            ..
        }]
    ));
    let mut b = to_game("B", ns, "b", Proto::V18, op::JOIN_GAME, "fusion", None);
    send(
        &mut b,
        Body::Join {
            kind: 1,
            game_mode: fusion::SHARED,
            peer_mode: fusion::PEER_CLIENT,
            requests: 0,
            unique_id: None,
            player_ref: -1,
            player_counter: 0,
        },
    );
    assert!(matches!(recv(&mut b)[..], [Body::Join { kind: 2, .. }]));
    assert!(matches!(recv(&mut b)[..], [Body::Start { .. }]));
    a.raise_to(101, connect(0xa1), &[0], false);
    let accepted = relay(&mut a);
    assert_eq!((accepted[0], accepted[1], accepted[16]), (1, 2, 0xa1));
    b.raise_to(101, connect(0xb2), &[0], false);
    let accepted = relay(&mut b);
    assert_eq!((accepted[0], accepted[1], accepted[16]), (1, 2, 0xb2));
    assert_ne!(accepted[24], 0);
    // State packets (notify data) follow on the server's own clock.
    let state = relay(&mut a);
    assert_eq!(state[0], 3, "a notify data packet");
    let logs = logs.lock().join("\n");
    assert!(logs.contains("Fusion Shared server up"), "{logs}");
    assert!(logs.contains("Fusion Shared player 1 is actor 2"), "{logs}");
    // Fusion's client sizes its player list from the room's MaxPlayers, sent as an int:
    // a room left at "any" made a Fusion client throw IndexOutOfRange on the Accepted and
    // shut down.
    assert!(
        logs.contains("created room 'fusion' as actor 1 (1/2 players)"),
        "{logs}"
    );
    host.stop();
}

/// Fusion 2.1 Shared mode: a peer's request to make another the master client
/// (`NetworkRunner.SetMasterClient`, ChangeMasterClient to the plugin) makes it the
/// room's master client, which every peer sees as a room property change.
#[test]
fn fusion_2_1_master_client_requests_change_the_rooms_master_client() {
    use super::super::fusion::{self, Body, Message, Version};
    let v = Version {
        protocol: 12,
        fusion: (2, 1, 1),
    };
    let send = |c: &mut Client, body: Body| {
        c.raise_to(
            100,
            Value::Bytes(fusion::encode(&Message::new(v, body))),
            &[0],
            true,
        );
    };
    let join = || Body::Join {
        kind: 1,
        game_mode: fusion::SHARED,
        peer_mode: fusion::PEER_CLIENT,
        requests: 0,
        unique_id: None,
        player_ref: 0,
        player_counter: 0,
    };
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    let mut a = to_game("A", ns, "a", Proto::V18, op::CREATE_GAME, "fusion", None);
    send(&mut a, join());
    a.event(100);
    let mut b = to_game("B", ns, "b", Proto::V18, op::JOIN_GAME, "fusion", None);
    send(&mut b, join());
    b.event(100);
    send(&mut a, Body::ChangeMasterClient { candidate: 2 });
    for c in [&mut a, &mut b] {
        let e = c.event(ev::PROPERTIES_CHANGED);
        let props = param(&e.params, key::PROPERTIES)
            .and_then(Value::as_table)
            .unwrap()
            .clone();
        assert_eq!(table_get(&props, &Value::Byte(248)), Some(&Value::Int(2)));
    }
    let logs = logs.lock().join("\n");
    assert!(
        logs.contains("actor 2 is the master client of room 'fusion' now"),
        "{logs}"
    );
    host.stop();
}

/// Requesting a Quantum/Deterministic plugin attaches the Quantum deterministic plugin
/// and completes the Join -> Joined + config request handshake over event 100.
#[test]
fn quantum_plugin_attaches_and_completes_join_handshake() {
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    // Captured Quantum 1.2.2.0 Join packet (event 100, TargetActors = [0]).
    let join_v122: Vec<u8> = vec![
        0x01, 0x48, 0x00, 0xca, 0x60, 0x70, 0x64, 0x72, 0x70, 0x6e, 0x70, 0x5a, 0x72, 0x66, 0x72,
        0xca, 0x5a, 0x68, 0x68, 0x62, 0xc6, 0x5a, 0xc4, 0x60, 0x6a, 0xc4, 0x5a, 0x62, 0x6c, 0xc2,
        0xc2, 0x6a, 0xcc, 0xc4, 0x68, 0x64, 0x6a, 0x72, 0x68, 0x1c, 0x00, 0xc4, 0xb8, 0xc8, 0xb8,
        0xc8, 0xb8, 0xc0, 0x04, 0x00, 0x00, 0x00, 0x00,
    ];

    for (room, plugin) in [("q-det", "DeterministicPlugin"), ("q-plg", "QuantumPlugin")] {
        let mut m = auth_to_master("Q", ns, room, Proto::V18);
        let cr = m.ok(
            op::CREATE_GAME,
            vec![(key::GAME_ID, Value::Str(room.into()))],
        );
        let (gs, tok) = (
            addr(&str_param(&cr, key::ADDRESS)),
            str_param(&cr, key::TOKEN),
        );
        m.leave();
        let mut g = Client::connect("Q-gs", gs, Proto::V18, None);
        g.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok))]);
        g.ok(
            op::CREATE_GAME,
            vec![
                (key::GAME_ID, Value::Str(room.into())),
                (key::PLUGINS, Value::Strs(vec![plugin.into()])),
            ],
        );
        g.raise_to(100, Value::Bytes(join_v122.clone()), &[0], true);
        let mut got_joined = false;
        let mut got_session_req = false;
        let mut got_runtime_req = false;
        for _ in 0..3 {
            let ev = g.event(100);
            if let Some(Value::Bytes(b)) = param(&ev.params, key::DATA)
                && let Some(&msg_id) = b.first()
            {
                match msg_id {
                    2 => got_joined = true,
                    3 => got_session_req = true,
                    4 => got_runtime_req = true,
                    _ => {}
                }
            }
        }
        assert!(
            got_joined && got_session_req && got_runtime_req,
            "expected Joined + SessionConfig(req) + RuntimeConfig(req) for {plugin}"
        );
        g.leave();
    }

    std::thread::sleep(Duration::from_millis(100));
    let logs = logs.lock().join("\n");
    assert!(
        logs.contains("attaching Quantum deterministic plugin")
            && logs.contains("DeterministicPlugin")
            && logs.contains("QuantumPlugin"),
        "{logs}"
    );
    host.stop();
}

/// Two chat clients: a channel message, a private one, and a friend's status.
#[test]
fn photon_chat_channels_and_private_messages() {
    use super::super::chat::{ev as cev, key as ckey, op as cop};
    let (host, logs) = start();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut a = chat_client("ann", ip, host.ports[0][0], "ann");
    let mut b = chat_client("bob", ip, host.ports[0][0], "bob");
    for c in [&mut a, &mut b] {
        c.ok(
            cop::SUBSCRIBE,
            vec![(ckey::CHANNELS, Value::Strs(vec!["global".into()]))],
        );
        let e = c.event(cev::SUBSCRIBE);
        assert_eq!(
            param(&e.params, ckey::SUBSCRIBE_RESULTS),
            Some(&Value::Bools(vec![true]))
        );
    }
    a.ok(
        cop::PUBLISH,
        vec![
            (ckey::CHANNEL, Value::Str("global".into())),
            (ckey::MESSAGE, Value::Str("hello".into())),
        ],
    );
    let e = b.event(cev::CHAT_MESSAGES);
    assert_eq!(
        param(&e.params, ckey::MESSAGES),
        Some(&Value::Objects(vec![Value::Str("hello".into())]))
    );
    assert_eq!(
        param(&e.params, ckey::SENDERS),
        Some(&Value::Strs(vec!["ann".into()]))
    );
    b.ok(
        cop::SEND_PRIVATE,
        vec![
            (ckey::USER_ID, Value::Str("ann".into())),
            (ckey::MESSAGE, Value::Str("hi ann".into())),
        ],
    );
    let e = a.event(cev::PRIVATE_MESSAGE);
    assert_eq!(
        param(&e.params, ckey::SENDER),
        Some(&Value::Str("bob".into()))
    );
    a.ok(
        cop::ADD_FRIENDS,
        vec![(ckey::FRIENDS, Value::Strs(vec!["bob".into()]))],
    );
    let e = a.event(cev::STATUS_UPDATE);
    assert_eq!(
        param(&e.params, ckey::STATUS),
        Some(&Value::Int(super::super::chat::ONLINE))
    );
    let logs = logs.lock().join("\n");
    assert!(logs.contains("Photon Chat"), "{logs}");
    host.stop();
}

/// Photon Chat `SET_PROPERTIES` (op 8 -> ev 7) and multi-channel `SUBSCRIBE`.
#[test]
fn photon_chat_set_properties_and_multi_channel_subscribe() {
    use super::super::chat::{ev as cev, key as ckey, op as cop};
    let (host, _logs) = start();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut ann = chat_client("ann", ip, host.ports[0][0], "ann");
    let mut bob = chat_client("bob", ip, host.ports[0][0], "bob");

    ann.ok(
        cop::SUBSCRIBE,
        vec![(
            ckey::CHANNELS,
            Value::Strs(vec!["lobby".into(), "trade".into(), "guild".into()]),
        )],
    );
    let sub_a = ann.event(cev::SUBSCRIBE);
    assert_eq!(
        param(&sub_a.params, ckey::SUBSCRIBE_RESULTS),
        Some(&Value::Bools(vec![true, true, true]))
    );
    assert_eq!(
        param(&sub_a.params, ckey::CHANNELS),
        Some(&Value::Strs(vec![
            "lobby".into(),
            "trade".into(),
            "guild".into()
        ]))
    );

    bob.ok(
        cop::SUBSCRIBE,
        vec![(
            ckey::CHANNELS,
            Value::Strs(vec!["lobby".into(), "guild".into()]),
        )],
    );
    let sub_b = bob.event(cev::SUBSCRIBE);
    assert_eq!(
        param(&sub_b.params, ckey::SUBSCRIBE_RESULTS),
        Some(&Value::Bools(vec![true, true]))
    );

    ann.ok(
        cop::SET_PROPERTIES,
        vec![
            (ckey::CHANNEL, Value::Str("lobby".into())),
            (
                ckey::PROPERTIES,
                Value::Hashtable(vec![
                    (Value::Str("topic".into()), Value::Str("welcome".into())),
                    (Value::Str("locked".into()), Value::Bool(false)),
                ]),
            ),
        ],
    );
    for c in [&mut ann, &mut bob] {
        let e = c.event(cev::PROPERTIES_CHANGED);
        assert_eq!(
            param(&e.params, ckey::CHANNEL),
            Some(&Value::Str("lobby".into()))
        );
        assert_eq!(
            param(&e.params, ckey::SENDER),
            Some(&Value::Str("ann".into()))
        );
        let props = match param(&e.params, ckey::PROPERTIES) {
            Some(Value::Dict(_, t) | Value::Hashtable(t)) => t,
            other => panic!("expected Dict/Hashtable properties, got {other:?}"),
        };
        assert_eq!(
            table_get(props, &Value::Str("topic".into())),
            Some(&Value::Str("welcome".into()))
        );
        assert_eq!(
            table_get(props, &Value::Str("locked".into())),
            Some(&Value::Bool(false))
        );
    }

    ann.ok(
        cop::PUBLISH,
        vec![
            (ckey::CHANNEL, Value::Str("guild".into())),
            (ckey::MESSAGE, Value::Str("raid ready".into())),
        ],
    );
    let msg = bob.event(cev::CHAT_MESSAGES);
    assert_eq!(
        param(&msg.params, ckey::CHANNEL),
        Some(&Value::Str("guild".into()))
    );
    assert_eq!(
        param(&msg.params, ckey::MESSAGES),
        Some(&Value::Objects(vec![Value::Str("raid ready".into())]))
    );

    ann.leave();
    bob.leave();
    host.stop();
}

/// WebRpc (op 219) succeeds cleanly on both Master and Game servers over v16 and v18.
#[test]
fn web_rpc_succeeds_on_master_and_game_over_v16_and_v18() {
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    for (proto, tag) in [(Proto::V16, "v16"), (Proto::V18, "v18")] {
        let mut m = auth_to_master("W", ns, &format!("user-{tag}"), proto);
        let r_master = m.ok(
            op::WEB_RPC,
            vec![(key::URI_PATH, Value::Str(format!("MasterRpc/{tag}")))],
        );
        assert_eq!(
            param(&r_master.params, key::URI_PATH),
            Some(&Value::Str(format!("MasterRpc/{tag}")))
        );
        assert_eq!(
            param(&r_master.params, key::WEB_RPC_RETURN_CODE),
            Some(&Value::Byte(0))
        );
        assert_eq!(
            param(&r_master.params, key::WEB_RPC_RETURN_MESSAGE),
            Some(&Value::Str(String::new()))
        );
        assert_eq!(
            param(&r_master.params, key::WEB_RPC_PARAMETERS),
            Some(&Value::Dict(
                DictTy {
                    key: Ty::Str,
                    val: Ty::Any,
                },
                vec![],
            ))
        );

        let room = format!("webrpc-{tag}");
        let cr = m.ok(
            op::CREATE_GAME,
            vec![(key::GAME_ID, Value::Str(room.clone()))],
        );
        let (gs, tok) = (
            addr(&str_param(&cr, key::ADDRESS)),
            str_param(&cr, key::TOKEN),
        );
        m.leave();

        let mut g = Client::connect("W-gs", gs, proto, None);
        g.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok))]);
        g.ok(op::CREATE_GAME, vec![(key::GAME_ID, Value::Str(room))]);

        let r_game = g.ok(
            op::WEB_RPC,
            vec![(key::URI_PATH, Value::Str(format!("GameRpc/{tag}")))],
        );
        assert_eq!(
            param(&r_game.params, key::URI_PATH),
            Some(&Value::Str(format!("GameRpc/{tag}")))
        );
        assert_eq!(
            param(&r_game.params, key::WEB_RPC_RETURN_CODE),
            Some(&Value::Byte(0))
        );
        assert_eq!(
            param(&r_game.params, key::WEB_RPC_RETURN_MESSAGE),
            Some(&Value::Str(String::new()))
        );
        assert_eq!(
            param(&r_game.params, key::WEB_RPC_PARAMETERS),
            Some(&Value::Dict(
                DictTy {
                    key: Ty::Str,
                    val: Ty::Any,
                },
                vec![],
            ))
        );
        g.leave();
    }

    std::thread::sleep(Duration::from_millis(50));
    let logs = logs.lock().join("\n");
    assert!(
        logs.contains("photon: WebRpc 'MasterRpc/v16' from")
            && logs.contains("photon: WebRpc 'GameRpc/v18' from"),
        "{logs}"
    );
    host.stop();
}
