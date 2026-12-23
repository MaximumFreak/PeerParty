use super::*;

fn connect_alice_v16_room(ns: SocketAddr, host: &Host) -> Client {
    // --- A: v1.6, DH encryption, classic Authenticate.
    let mut a = Client::connect("A", ns, Proto::V16, None);
    let regions = a.ok(
        op::GET_REGIONS,
        vec![(key::APPLICATION_ID, Value::Str(APP.into()))],
    );
    let codes = param(&regions.params, key::REGION)
        .unwrap()
        .as_strs()
        .unwrap();
    assert!(codes.contains(&"eu".to_string()));
    a.establish_encryption();
    let auth = a.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("1.0_1.0".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::REGION, Value::Str("eu".into())),
            (key::USER_ID, Value::Str("alice".into())),
        ],
    );
    assert_eq!(str_param(&auth, key::USER_ID), "alice");
    let master = addr(&str_param(&auth, key::ADDRESS));
    assert_eq!(master.port(), host.ports[0][1]);
    let token = str_param(&auth, key::TOKEN);
    a.leave();

    let mut a = Client::connect("A", master, Proto::V16, None);
    a.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    a.ok(op::JOIN_LOBBY, vec![]);
    let list = a.event(ev::GAME_LIST);
    assert_eq!(
        param(&list.params, key::GAME_LIST),
        Some(&Value::Hashtable(vec![]))
    );
    let created = a.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("room1".into()))],
    );
    let gs = addr(&str_param(&created, key::ADDRESS));
    assert_eq!(gs.port(), host.ports[0][2]);
    let token = str_param(&created, key::TOKEN);
    a.leave();

    let mut a = Client::connect("A", gs, Proto::V16, None);
    a.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    let room_props = vec![
        (Value::Byte(253), Value::Bool(true)),
        (Value::Byte(254), Value::Bool(true)),
        (Value::Byte(255), Value::Byte(4)),
        (Value::Byte(250), Value::Strs(vec!["map".into()])),
        (Value::Str("map".into()), Value::Str("forest".into())),
    ];
    let joined = a.ok(
        op::CREATE_GAME,
        vec![
            (key::GAME_ID, Value::Str("room1".into())),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![(Value::Byte(255), Value::Str("Alice".into()))]),
            ),
            (key::BROADCAST, Value::Bool(true)),
            (key::GAME_PROPERTIES, Value::Hashtable(room_props)),
            (key::CLEANUP_CACHE_ON_LEAVE, Value::Bool(true)),
            (key::CHECK_USER_ON_JOIN, Value::Bool(true)),
            (key::GAME_FLAGS, Value::Int(1 | 2 | 0x20)),
        ],
    );
    assert_eq!(param(&joined.params, key::ACTOR_NR), Some(&Value::Int(1)));
    let gp = param(&joined.params, key::GAME_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap()
        .clone();
    assert_eq!(
        table_get(&gp, &Value::Str("map".into())),
        Some(&Value::Str("forest".into()))
    );
    assert_eq!(table_get(&gp, &Value::Byte(255)), Some(&Value::Byte(4)));
    a.event(ev::JOIN);
    // A cached event for whoever joins later.
    a.raise(7, Value::Str("cached hello".into()), 4, true);
    a
}

fn connect_bob_v18_room(ns: SocketAddr) -> Client {
    // --- B: v1.8, AuthOnce with the token in an HTTP init and payload encryption.
    let mut b = Client::connect("B", ns, Proto::V18, None);
    let auth = b.ok(
        op::AUTHENTICATE_ONCE,
        vec![
            (key::APP_VERSION, Value::Str("1.0_1.0".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::REGION, Value::Str("eu".into())),
            (195, Value::Byte(1)),
            (193, Value::Byte(0)),
        ],
    );
    let Some(Value::Dict(_, enc)) = param(&auth.params, key::ENCRYPTION_DATA) else {
        panic!("no EncryptionData: {auth:?}")
    };
    let secret: [u8; 32] = enc
        .iter()
        .find(|(k, _)| *k == Value::Byte(1))
        .unwrap()
        .1
        .as_bytes()
        .unwrap()
        .try_into()
        .unwrap();
    let master = addr(&str_param(&auth, key::ADDRESS));
    let token = str_param(&auth, key::TOKEN);
    b.leave();

    let mut b = Client::connect("B", master, Proto::V18, Some(http_init(Proto::V18, &token)));
    let Msg::Response(r) =
        b.wait(|m| matches!(m, Msg::Response(r) if r.code == op::AUTHENTICATE_ONCE))
    else {
        unreachable!()
    };
    assert_eq!(r.ret, 0, "{r:?}");
    b.aes = Some(Aes256::new(&secret));
    b.ok(op::JOIN_LOBBY, vec![]);
    let list = b.event(ev::GAME_LIST);
    let rooms = param(&list.params, key::GAME_LIST)
        .unwrap()
        .as_table()
        .unwrap()
        .clone();
    let room1 = table_get(&rooms, &Value::Str("room1".into()))
        .expect("room1 listed")
        .as_table()
        .unwrap()
        .clone();
    assert_eq!(table_get(&room1, &Value::Byte(252)), Some(&Value::Byte(1)));
    assert_eq!(
        table_get(&room1, &Value::Str("map".into())),
        Some(&Value::Str("forest".into()))
    );
    let found = b.ok(
        op::JOIN_RANDOM_GAME,
        vec![(
            key::GAME_PROPERTIES,
            Value::Hashtable(vec![(
                Value::Str("map".into()),
                Value::Str("forest".into()),
            )]),
        )],
    );
    assert_eq!(str_param(&found, key::GAME_ID), "room1");
    let gs = addr(&str_param(&found, key::ADDRESS));
    let token = str_param(&found, key::TOKEN);
    b.leave();

    let mut b = Client::connect("B", gs, Proto::V18, Some(http_init(Proto::V18, &token)));
    let Msg::Response(r) =
        b.wait(|m| matches!(m, Msg::Response(r) if r.code == op::AUTHENTICATE_ONCE))
    else {
        unreachable!()
    };
    assert_eq!(r.ret, 0, "{r:?}");
    b.aes = Some(Aes256::new(&secret));
    let joined = b.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("room1".into())),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![(Value::Byte(255), Value::Str("Bob".into()))]),
            ),
            (key::BROADCAST, Value::Bool(true)),
        ],
    );
    assert_eq!(param(&joined.params, key::ACTOR_NR), Some(&Value::Int(2)));
    assert_eq!(
        param(&joined.params, key::ACTOR_LIST),
        Some(&Value::Ints(vec![1, 2]))
    );
    let others = param(&joined.params, key::PLAYER_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap()
        .clone();
    let alice = table_get(&others, &Value::Int(1))
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(
        table_get(alice, &Value::Byte(255)),
        Some(&Value::Str("Alice".into()))
    );
    b
}

#[test]
fn two_clients_play_through_name_master_and_game_servers() {
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    // Region ping echo on the master port.
    echo_region_ping(ns.ip(), host.ports[0][1]);

    let mut a = connect_alice_v16_room(ns, &host);
    let mut b = connect_bob_v18_room(ns);
    // B gets the cached event from A; A sees B join.
    let cached = b.event(7);
    assert_eq!(param(&cached.params, key::ACTOR_NR), Some(&Value::Int(1)));
    assert_eq!(
        param(&cached.params, key::DATA),
        Some(&Value::Str("cached hello".into()))
    );
    let join = a.event(ev::JOIN);
    assert_eq!(param(&join.params, key::ACTOR_NR), Some(&Value::Int(2)));

    // RaiseEvent both ways, reliable and not.
    b.raise(1, Value::Floats(vec![1.0, 2.5]), 0, true);
    let e = a.event(1);
    assert_eq!(param(&e.params, key::ACTOR_NR), Some(&Value::Int(2)));
    assert_eq!(
        param(&e.params, key::DATA),
        Some(&Value::Floats(vec![1.0, 2.5]))
    );
    a.raise(2, Value::Custom(b'V', vec![0; 12]), 0, false);
    let e = b.event(2);
    assert_eq!(
        param(&e.params, key::DATA),
        Some(&Value::Custom(b'V', vec![0; 12]))
    );

    // Room property change reaches everyone (BroadcastPropsChangeToAll).
    a.ok(
        op::SET_PROPERTIES,
        vec![
            (
                key::PROPERTIES,
                Value::Hashtable(vec![(Value::Str("round".into()), Value::Int(2))]),
            ),
            (key::BROADCAST, Value::Bool(true)),
        ],
    );
    for c in [&mut a, &mut b] {
        let e = c.event(ev::PROPERTIES_CHANGED);
        assert_eq!(param(&e.params, key::TARGET_ACTOR), Some(&Value::Int(0)));
    }

    // A (master client) leaves: B gets Leave with the new master.
    let r = a.ok(op::LEAVE, vec![]);
    assert_eq!(r.ret, 0);
    a.leave();
    let left = b.event(ev::LEAVE);
    assert_eq!(param(&left.params, key::ACTOR_NR), Some(&Value::Int(1)));
    assert_eq!(
        param(&left.params, key::MASTER_CLIENT_ID),
        Some(&Value::Int(2))
    );
    b.leave();

    std::thread::sleep(Duration::from_millis(300));
    let logs = logs.lock().join("\n");
    assert!(logs.contains("photon: serving on 127.0.0.1"), "{logs}");
    assert!(logs.contains("created room 'room1' as actor 1"), "{logs}");
    assert!(logs.contains("joined room 'room1' as actor 2"), "{logs}");
    assert!(logs.contains("encryption established"), "{logs}");
    host.stop();
}

#[test]
fn bad_tokens_are_refused_cleanly() {
    let (host, logs) = start();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    // Unknown token on the master.
    let mut d = Client::connect(
        "tok",
        SocketAddr::new(ip, host.ports[0][1]),
        Proto::V16,
        None,
    );
    let r = d.request(
        op::AUTHENTICATE,
        vec![(key::TOKEN, Value::Str("nope".into()))],
    );
    assert_eq!(r.ret, 32753);
    // Game server without an invitation.
    let mut n = Client::connect(
        "ns",
        SocketAddr::new(ip, host.ports[0][0]),
        Proto::V16,
        None,
    );
    let auth = n.ok(
        op::AUTHENTICATE,
        vec![
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::APP_VERSION, Value::Str("1".into())),
        ],
    );
    let token = str_param(&auth, key::TOKEN);
    let mut g = Client::connect(
        "gs",
        SocketAddr::new(ip, host.ports[0][2]),
        Proto::V16,
        None,
    );
    let r = g.request(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    assert_eq!(r.ret, 32761);
    // Alternative ports serve too.
    let mut alt = Client::connect(
        "alt",
        SocketAddr::new(ip, host.ports[1][0]),
        Proto::V18,
        None,
    );
    let auth = alt.ok(
        op::AUTHENTICATE,
        vec![
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::APP_VERSION, Value::Str("1".into())),
        ],
    );
    assert_eq!(
        addr(&str_param(&auth, key::ADDRESS)).port(),
        host.ports[1][1]
    );
    // Unsupported op: -2 with a message.
    let r = alt.request(199, vec![]);
    assert_eq!(r.ret, -2);
    let logs = logs.lock().join("\n");
    assert!(logs.contains("unsupported operation 199"), "{logs}");
    host.stop();
}

/// A room the master has handed its creator but that isn't made yet can't be taken by
/// another client naming it on the game server (it would make it with its own options,
/// as its master); once made, it is joined as any room.
#[test]
fn a_room_being_created_is_its_creators() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    let master_of = |name: &'static str, user: &str| {
        let mut c = Client::connect(name, ns, Proto::V18, None);
        let auth = c.ok(
            op::AUTHENTICATE,
            vec![
                (key::APP_VERSION, Value::Str("v".into())),
                (key::APPLICATION_ID, Value::Str(APP.into())),
                (key::USER_ID, Value::Str(user.into())),
            ],
        );
        let (master, token) = (
            addr(&str_param(&auth, key::ADDRESS)),
            str_param(&auth, key::TOKEN),
        );
        c.leave();
        let mut c = Client::connect(name, master, Proto::V18, None);
        c.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
        c
    };
    let to_gs = |name: &'static str, r: &Response| {
        let (gs, token) = (addr(&str_param(r, key::ADDRESS)), str_param(r, key::TOKEN));
        let mut c = Client::connect(name, gs, Proto::V18, None);
        c.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
        c
    };
    let mut a = master_of("A", "alice");
    let ra = a.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("hers".into()))],
    );
    let mut b = master_of("B", "bob");
    let rb = b.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("his".into()))],
    );
    let mut b_gs = to_gs("B", &rb);
    let taken = b_gs.request(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("hers".into()))],
    );
    assert_eq!(taken.ret, err::GAME_DOES_NOT_EXIST, "a room only reserved");
    let mut a_gs = to_gs("A", &ra);
    a_gs.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("hers".into()))],
    );
    // Made now: B may name it (the usual join checks apply).
    b_gs.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("hers".into()))],
    );
    for c in [a, b, a_gs, b_gs] {
        c.leave();
    }
}

#[test]
fn lobby_updates_room_expiry_cache_removal_and_groups() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);
    // A watcher in the default lobby.
    let mut w = Client::connect("W", ns, Proto::V18, None);
    let auth = w.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("v".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
        ],
    );
    let (master, token) = (
        addr(&str_param(&auth, key::ADDRESS)),
        str_param(&auth, key::TOKEN),
    );
    w.leave();
    let mut w = Client::connect("W", master, Proto::V18, None);
    w.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    w.ok(op::JOIN_LOBBY, vec![]);
    w.event(ev::GAME_LIST);

    let mut a = to_game("A", ns, "a", Proto::V16, op::CREATE_GAME, "duo", None);
    let upd = w.event(ev::GAME_LIST_UPDATE);
    let list = param(&upd.params, key::GAME_LIST)
        .unwrap()
        .as_table()
        .unwrap()
        .clone();
    assert!(
        table_get(&list, &Value::Str("duo".into())).is_some(),
        "{upd:?}"
    );

    // Cache two events, remove one by code, then B joins and only sees the other.
    a.raise(10, Value::Int(1), 4, true);
    a.raise(11, Value::Int(2), 4, true);
    a.raise(10, Value::Null, 6, true);
    std::thread::sleep(Duration::from_millis(100));
    let mut b = to_game("B", ns, "b", Proto::V18, op::JOIN_GAME, "duo", None);
    let e = b.event(11);
    assert_eq!(param(&e.params, key::DATA), Some(&Value::Int(2)));
    std::thread::sleep(Duration::from_millis(200));
    b.pump();
    assert!(
        !b.inbox
            .iter()
            .any(|(m, _)| matches!(m, Msg::Event(e) if e.code == 10)),
        "{:?}",
        b.inbox
    );

    // The room is full (max 2): a third player is refused on the master.
    let mut c = Client::connect("C", ns, Proto::V16, None);
    let auth = c.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("v".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
        ],
    );
    let (master, token) = (
        addr(&str_param(&auth, key::ADDRESS)),
        str_param(&auth, key::TOKEN),
    );
    c.leave();
    let mut c = Client::connect("C", master, Proto::V16, None);
    c.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    assert_eq!(
        c.request(
            op::JOIN_GAME,
            vec![(key::GAME_ID, Value::Str("duo".into()))]
        )
        .ret,
        32765
    );
    assert_eq!(c.request(op::JOIN_RANDOM_GAME, vec![]).ret, 32760);
    assert_eq!(
        c.request(
            op::CREATE_GAME,
            vec![(key::GAME_ID, Value::Str("duo".into()))]
        )
        .ret,
        32766
    );
    let friends = c.ok(
        op::FIND_FRIENDS,
        vec![(1, Value::Strs(vec!["a".into(), "zed".into()]))],
    );
    assert_eq!(
        param(&friends.params, 1),
        Some(&Value::Bools(vec![true, false]))
    );
    assert_eq!(
        param(&friends.params, 2),
        Some(&Value::Strs(vec!["duo".into(), String::new()]))
    );

    // Interest groups: B listens to group 5 only; A sends to group 5 and group 6.
    b.ok(op::CHANGE_GROUPS, vec![(key::ADD, Value::Bytes(vec![5]))]);
    for (g, v) in [(6u8, 60), (5, 50)] {
        let p = vec![
            (key::CODE, Value::Byte(20)),
            (key::DATA, Value::Int(v)),
            (key::GROUP, Value::Byte(g)),
        ];
        let bytes = a
            .proto
            .encode(
                &Msg::Request(Request {
                    code: op::RAISE_EVENT,
                    params: p,
                }),
                None,
            )
            .unwrap();
        a.peer.send(0, &bytes, true, false);
        a.pump();
    }
    let e = b.event(20);
    assert_eq!(param(&e.params, key::DATA), Some(&Value::Int(50)));

    // Both leave by disconnecting: the room empties (EmptyRoomTtl 0) and the watcher
    // gets it removed from the list.
    a.leave();
    b.leave();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(
            Instant::now() < deadline,
            "room removal never reached the lobby"
        );
        let upd = w.event(ev::GAME_LIST_UPDATE);
        let list = param(&upd.params, key::GAME_LIST)
            .unwrap()
            .as_table()
            .unwrap()
            .clone();
        if let Some(Value::Hashtable(v)) = table_get(&list, &Value::Str("duo".into()))
            && table_get(v, &Value::Byte(251)) == Some(&Value::Bool(true))
        {
            break;
        }
    }
    host.stop();
}

#[test]
fn tcp_clients_sign_in_and_are_redirected_over_tcp() {
    use std::io::{Read, Write};
    let (host, logs) = start();
    assert!(host.tcp_ports.iter().all(|p| *p != 0));
    let mut n = TcpClient::connect(host.tcp_ports[0], Proto::V18);
    // Ping: 5 bytes out, 9 back with our time in the last four.
    n.s.write_all(&[0xF0, 0, 0, 0x30, 0x39]).unwrap();
    let mut pong = [0u8; 9];
    n.s.read_exact(&mut pong).unwrap();
    assert_eq!((pong[0], &pong[5..]), (0xF0, &[0u8, 0, 0x30, 0x39][..]));
    let auth = n.request(
        op::AUTHENTICATE,
        vec![
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::APP_VERSION, Value::Str("1".into())),
        ],
    );
    assert_eq!(auth.ret, 0, "{:?}", auth.debug);
    let master = addr(&str_param(&auth, key::ADDRESS));
    assert_eq!(
        master.port(),
        host.tcp_ports[1],
        "a TCP client is sent to the master's TCP port"
    );
    let token = str_param(&auth, key::TOKEN);
    let mut m = TcpClient::connect(master.port(), Proto::V18);
    let r = m.request(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(token))]);
    assert_eq!(r.ret, 0);
    let r = m.request(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("tcproom".into()))],
    );
    assert_eq!(r.ret, 0, "{:?}", r.debug);
    assert_eq!(addr(&str_param(&r, key::ADDRESS)).port(), host.tcp_ports[2]);
    let logs = logs.lock().join("\n");
    assert!(logs.contains("TCP"), "{logs}");
    host.stop();
}

#[test]
fn a_websocket_sign_in_is_sent_on_with_the_protocol_it_expects() {
    let (host, _logs) = start();
    assert!(host.ws_ports[0] != 0);
    let once = |expected: u8| {
        vec![
            (key::APP_VERSION, Value::Str("1.0".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::REGION, Value::Str("eu".into())),
            (key::EXPECTED_PROTOCOL, Value::Byte(expected)),
            (193, Value::Byte(0)),
        ]
    };
    // AuthOnceWss with UDP next (Realtime v5's default): the master's UDP address.
    let mut n = WsClient::connect(host.ws_ports[0]);
    let auth = n.request(op::AUTHENTICATE_ONCE, once(0));
    assert_eq!(auth.ret, 0, "{:?}", auth.debug);
    let master = addr(&str_param(&auth, key::ADDRESS));
    assert_eq!(
        master.port(),
        host.ports[0][1],
        "a UDP client is sent to the master's UDP port"
    );
    let Some(Value::Dict(_, enc)) = param(&auth.params, key::ENCRYPTION_DATA) else {
        panic!("no EncryptionData: {auth:?}")
    };
    let secret: [u8; 32] = enc
        .iter()
        .find(|(k, _)| *k == Value::Byte(1))
        .unwrap()
        .1
        .as_bytes()
        .unwrap()
        .try_into()
        .unwrap();
    let token = str_param(&auth, key::TOKEN);
    // ... where its token signs it in over UDP.
    let mut m = Client::connect(
        "v5",
        master,
        Proto::V18,
        Some(http_init(Proto::V18, &token)),
    );
    let Msg::Response(r) =
        m.wait(|m| matches!(m, Msg::Response(r) if r.code == op::AUTHENTICATE_ONCE))
    else {
        unreachable!()
    };
    assert_eq!(r.ret, 0, "{r:?}");
    m.aes = Some(Aes256::new(&secret));
    m.ok(op::JOIN_LOBBY, vec![]);
    // TCP next: the master's TCP port; WebSocket next (or none said): its ws:// address.
    let mut n = WsClient::connect(host.ws_ports[0]);
    let auth = n.request(op::AUTHENTICATE_ONCE, once(1));
    assert_eq!(
        addr(&str_param(&auth, key::ADDRESS)).port(),
        host.tcp_ports[1]
    );
    for expected in [4, 5] {
        let mut n = WsClient::connect(host.ws_ports[0]);
        let auth = n.request(op::AUTHENTICATE_ONCE, once(expected));
        assert_eq!(
            str_param(&auth, key::ADDRESS),
            format!("ws://127.0.0.1:{}", host.ws_ports[1])
        );
    }
    host.stop();
}
