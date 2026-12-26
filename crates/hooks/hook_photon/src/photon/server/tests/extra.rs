use super::*;

#[test]
fn wss_redirects_and_get_regions_keep_wss_scheme() {
    let mut srv = test_server();
    let wss_ns = dummy_conn(WSS_BASE, 47001, "app", "alice");
    let wss_master = dummy_conn(WSS_BASE + 1, 47002, "app", "alice");
    let ws_ns = dummy_conn(WS_BASE, 47003, "app", "bob");
    let udp_ns = dummy_conn(0, 47004, "app", "carol");

    // WSS connections get wss:// hostnames matching *.photonengine.io.
    assert_eq!(
        srv.address(&wss_ns, Role::Master),
        "wss://master.photonengine.io:19090"
    );
    assert_eq!(
        srv.address(&wss_master, Role::Game),
        "wss://game.photonengine.io:19091"
    );

    // AuthOnceWss ExpectedProtocol: 0=UDP, 1=TCP, 4=ws://, 5/None=wss://.
    assert_eq!(
        srv.address_for(&wss_ns, Role::Master, Some(0)),
        "127.0.0.1:5055"
    );
    assert_eq!(
        srv.address_for(&wss_ns, Role::Master, Some(1)),
        "127.0.0.1:4530"
    );
    assert_eq!(
        srv.address_for(&wss_ns, Role::Master, Some(4)),
        "ws://127.0.0.1:9090"
    );
    assert_eq!(
        srv.address_for(&wss_ns, Role::Master, Some(5)),
        "wss://master.photonengine.io:19090"
    );
    assert_eq!(
        srv.address_for(&wss_ns, Role::Master, None),
        "wss://master.photonengine.io:19090"
    );
    assert_eq!(
        srv.address_for(&wss_ns, Role::Game, Some(5)),
        "wss://game.photonengine.io:19091"
    );

    // on_get_regions returns wss:// for WSS, ws:// for plain WS, and ip:port for UDP.
    srv.conns.insert(1, wss_ns);
    srv.conns.insert(2, ws_ns);
    srv.conns.insert(3, udp_ns);
    for (id, want) in [
        (1u64, "wss://master.photonengine.io:19090"),
        (2u64, "ws://127.0.0.1:9090"),
        (3u64, "127.0.0.1:5055"),
    ] {
        srv.on_get_regions(id);
        let msgs = decode_msgs(srv.conns.get_mut(&id).unwrap());
        let Some(Msg::Response(r)) = msgs.first() else {
            panic!("expected GetRegions response for {id}");
        };
        assert_eq!(r.ret, err::OK);
        let Some(Value::Strs(addrs)) = param(&r.params, key::ADDRESS) else {
            panic!("expected address list for {id}");
        };
        assert!(!addrs.is_empty());
        assert!(addrs.iter().all(|a| a == want), "got {addrs:?}");
    }
}

#[test]
fn on_datagram_ignores_out_of_range_socket_index() {
    let mut srv = test_server();
    let peer = SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 47100);
    let mut client = Peer::connect(0x1234_5678, 255, 0);
    let dgs = client.flush(0);
    assert!(!dgs.is_empty());

    assert!(srv.on_datagram(WSS_BASE + 3, peer, &dgs[0], 0).is_empty());
    assert!(!srv.has_conn(WSS_BASE + 3, peer));
    assert_eq!(srv.connection_count(), 0);

    let outs = srv.on_datagram(1, peer, &dgs[0], 0);
    assert!(!outs.is_empty());
    assert!(srv.has_conn(1, peer));
}

#[test]
fn auth_once_datagram_encryption_negotiation_and_fallback() {
    let mut srv = test_server();
    let ns_udp = socket_index(Role::Name, false);
    let ns_wss = WSS_BASE + socket_index(Role::Name, false);
    let ns_tcp = TCP_BASE + socket_index(Role::Name, false);

    for (idx, (sock, expected, req_mode, want_mode, want_hmac)) in [
        (ns_udp, None, 10u8, 10u8, true),
        (ns_udp, None, 11u8, 11u8, true),
        (ns_wss, Some(0u8), 11u8, 11u8, true),
        (ns_udp, None, 13u8, 0u8, false),
        (ns_tcp, None, 10u8, 0u8, false),
        (ns_wss, Some(5u8), 10u8, 0u8, false),
    ]
    .into_iter()
    .enumerate()
    {
        let id = (idx + 1) as u64;
        let mut c = dummy_conn(sock, 48000 + idx as u16, "app", "");
        c.token = None;
        c.app = None;
        srv.conns.insert(id, c);

        let mut params = vec![
            (key::APPLICATION_ID, Value::Str("app".into())),
            (key::APP_VERSION, Value::Str("1.0".into())),
            (key::USER_ID, Value::Str(format!("u{id}"))),
            (key::ENCRYPTION_MODE, Value::Byte(req_mode)),
        ];
        if let Some(ep) = expected {
            params.push((key::EXPECTED_PROTOCOL, Value::Byte(ep)));
        }
        srv.on_op(
            id,
            Request {
                code: op::AUTHENTICATE_ONCE,
                params,
            },
            0,
            true,
            false,
            0,
        );
        let msgs = decode_msgs(srv.conns.get_mut(&id).unwrap());
        let Some(Msg::Response(r)) = msgs.first() else {
            panic!("expected AuthOnce response for case {idx}");
        };
        assert_eq!(r.ret, err::OK);
        let Some(Value::Dict(_, entries)) = param(&r.params, key::ENCRYPTION_DATA) else {
            panic!("expected ENCRYPTION_DATA for case {idx}");
        };
        assert_eq!(
            entries
                .iter()
                .find(|(k, _)| *k == Value::Byte(0))
                .map(|(_, v)| v),
            Some(&Value::Byte(want_mode))
        );
        let has_hmac = entries
            .iter()
            .any(|(k, v)| *k == Value::Byte(2) && matches!(v, Value::Bytes(b) if b.len() == 32));
        assert_eq!(has_hmac, want_hmac, "case {idx}");
    }
}

#[test]
fn master_init_with_datagram_token_encrypts_init_response_without_double_encrypt() {
    let mut srv = test_server();
    let enc = [0x42u8; 32];
    let hmac = [0x24u8; 32];
    srv.tokens.insert(
        "dg-tok".into(),
        Persist {
            app: ("app".into(), "1.0".into()),
            user_id: "alice".into(),
            encryption: Some(Encryption::Datagram {
                enc,
                hmac,
                random_seq: true,
            }),
            invite: None,
            refs: 0,
            released: 0,
        },
    );
    let master_sock = socket_index(Role::Master, false);
    let mut c = dummy_conn(master_sock, 48100, "app", "");
    c.proto = None;
    c.token = None;
    c.app = None;
    srv.conns.insert(1, c);

    // Build an HTTP-style AuthOnce Init payload carrying token "dg-tok" (GpBinaryV18 string: type 7, len 6).
    let mut init =
        b"POST /?init&app=app&clientversion=4.1.0.0&protocol=GpBinaryV18 HTTP/1.1\r\n\r\n".to_vec();
    init.extend_from_slice(&[7, 6]);
    init.extend_from_slice(b"dg-tok");

    srv.on_hello(
        1,
        &enet::Delivery {
            channel: 0,
            reliable: true,
            payload: init,
        },
        10,
    );
    let conn = srv.conns.get_mut(&1).unwrap();
    assert!(conn.enet.is_datagram_encrypted());
    assert!(conn.aes.is_none(), "must not also enable payload AES");
    let dgs = conn.enet.flush(11);
    assert!(!dgs.is_empty());
    assert_eq!(dgs[0][2], 1, "InitResponse datagram must be encrypted");
    let (_, cmds) = conn.enet.parse_datagram(&dgs[0]).unwrap();
    assert!(cmds.iter().any(|cmd| cmd.seq == enc[0] as u32 + 1));
}

#[test]
fn web_rpc_succeeds_on_master_and_game_servers_with_expected_schema() {
    let mut srv = test_server();
    let master_sock = socket_index(Role::Master, false);
    let game_sock = socket_index(Role::Game, false);
    let name_sock = socket_index(Role::Name, false);

    srv.conns
        .insert(1, dummy_conn(master_sock, 48201, "app", "alice"));
    srv.conns
        .insert(2, dummy_conn(game_sock, 48202, "app", "alice"));
    srv.conns
        .insert(3, dummy_conn(name_sock, 48203, "app", "alice"));

    for (id, uri_param, expected_uri) in [
        (1u64, Some("GetData"), "GetData"),
        (1u64, None, ""),
        (2u64, Some("SaveProgress"), "SaveProgress"),
        (2u64, None, ""),
    ] {
        let mut params = Vec::new();
        if let Some(uri) = uri_param {
            params.push((key::URI_PATH, Value::Str(uri.into())));
        }
        srv.on_op(
            id,
            Request {
                code: op::WEB_RPC,
                params,
            },
            0,
            true,
            false,
            0,
        );
        let msgs = decode_msgs(srv.conns.get_mut(&id).unwrap());
        let Some(Msg::Response(r)) = msgs.first() else {
            panic!("expected WebRpc response for id={id}");
        };
        assert_eq!(r.code, op::WEB_RPC);
        assert_eq!(r.ret, err::OK);
        assert_eq!(
            param(&r.params, key::URI_PATH),
            Some(&Value::Str(expected_uri.into()))
        );
        assert_eq!(
            param(&r.params, key::WEB_RPC_RETURN_CODE),
            Some(&Value::Byte(0))
        );
        assert_eq!(
            param(&r.params, key::WEB_RPC_RETURN_MESSAGE),
            Some(&Value::Str(String::new()))
        );
        assert_eq!(
            param(&r.params, key::WEB_RPC_PARAMETERS),
            Some(&Value::Dict(
                DictTy {
                    key: Ty::Str,
                    val: Ty::Any,
                },
                vec![],
            ))
        );
    }

    // Name server does not accept WebRpc.
    srv.on_op(
        3,
        Request {
            code: op::WEB_RPC,
            params: vec![(key::URI_PATH, Value::Str("Nope".into()))],
        },
        0,
        true,
        false,
        0,
    );
    let msgs = decode_msgs(srv.conns.get_mut(&3).unwrap());
    let Some(Msg::Response(r)) = msgs.first() else {
        panic!("expected error response on name server");
    };
    assert_eq!(r.code, op::WEB_RPC);
    assert_eq!(r.ret, err::OPERATION_INVALID);
}

#[test]
fn late_join_skips_nonzero_group_cache_and_voice_event_202_uses_groups() {
    let mut srv = test_server();
    let game_sock = socket_index(Role::Game, false);
    let app = ("voice-app".into(), "1.0".into());
    let gk = (app.clone(), "room".into());
    let mut g = Game::new((app.clone(), String::new(), 0), 0);
    g.created = true;
    g.last_actor = 1;
    let mut a1 = actor(1, "u1", None, false);
    a1.conn = 1;
    a1.groups[0] |= 1u64 << 5;
    g.actors.push(a1);
    srv.games.insert(gk.clone(), g);

    let mut c1 = dummy_conn(game_sock, 45101, "voice-app", "u1");
    c1.game = Some(gk.clone());
    c1.actor = 1;
    srv.conns.insert(1, c1);

    // Cache one event in group 0 and one in group 5.
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![(key::CODE, Value::Byte(41)), (key::CACHE, Value::Byte(4))],
        },
        0,
        true,
        0,
    );
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![
                (key::CODE, Value::Byte(42)),
                (key::CACHE, Value::Byte(4)),
                (key::GROUP, Value::Byte(5)),
            ],
        },
        0,
        true,
        0,
    );

    // Actor 2 joins late -> should receive cached event 41 (group 0) but NOT 42 (group 5).
    let mut c2 = dummy_conn(game_sock, 45102, "voice-app", "u2");
    c2.game = Some(gk.clone());
    srv.conns.insert(2, c2);
    srv.on_op(
        2,
        Request {
            code: op::JOIN_GAME,
            params: vec![(key::GAME_ID, Value::Str("room".into()))],
        },
        0,
        true,
        false,
        10,
    );
    let join_ev_codes: Vec<u8> = decode_msgs(srv.conns.get_mut(&2).unwrap())
        .into_iter()
        .filter_map(|m| match m {
            Msg::Event(e) => Some(e.code),
            _ => None,
        })
        .collect();
    assert!(join_ev_codes.contains(&41), "group-0 cached event replayed");
    assert!(
        !join_ev_codes.contains(&42),
        "non-zero group cached event must not replay on join"
    );
    let _ = decode_msgs(srv.conns.get_mut(&1).unwrap());

    // Voice event 202 on group 5, channel 1 (unreliable): actor 2 not in group 5 yet -> dropped.
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![
                (key::CODE, Value::Byte(202)),
                (key::GROUP, Value::Byte(5)),
                (key::DATA, Value::Bytes(vec![1, 2, 3])),
            ],
        },
        1,
        false,
        20,
    );
    assert!(decode_msgs(srv.conns.get_mut(&2).unwrap()).is_empty());

    // Actor 2 subscribes to group 5 via CHANGE_GROUPS -> receives voice event 202 on channel 1.
    srv.on_op(
        2,
        Request {
            code: op::CHANGE_GROUPS,
            params: vec![(key::ADD, Value::Bytes(vec![5]))],
        },
        0,
        true,
        false,
        30,
    );
    let _ = decode_msgs(srv.conns.get_mut(&2).unwrap());
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![
                (key::CODE, Value::Byte(202)),
                (key::GROUP, Value::Byte(5)),
                (key::DATA, Value::Bytes(vec![4, 5, 6])),
            ],
        },
        1,
        false,
        40,
    );
    let voice_msgs = decode_msgs(srv.conns.get_mut(&2).unwrap());
    assert!(
        voice_msgs
            .iter()
            .any(|m| matches!(m, Msg::Event(e) if e.code == 202)),
        "subscribed actor should receive voice event 202"
    );

    // Empty REMOVE array unsubscribes from all non-zero groups.
    srv.on_op(
        2,
        Request {
            code: op::CHANGE_GROUPS,
            params: vec![(key::REMOVE, Value::Bytes(vec![]))],
        },
        0,
        true,
        false,
        50,
    );
    let _ = decode_msgs(srv.conns.get_mut(&2).unwrap());
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![
                (key::CODE, Value::Byte(202)),
                (key::GROUP, Value::Byte(5)),
                (key::DATA, Value::Bytes(vec![7, 8, 9])),
            ],
        },
        1,
        false,
        60,
    );
    assert!(decode_msgs(srv.conns.get_mut(&2).unwrap()).is_empty());
}

/// Verifies the `!g.has_active_actors()` early-return branch of `remove_actor`:
/// `keep_until` is set to `now + empty_ttl` and no spurious fusion/quantum leave
/// events are queued when neither plugin has tracked peers.
#[test]
fn remove_actor_sets_empty_ttl_when_only_inactive_actor_remains() {
    let mut srv = test_server();
    let game_sock = socket_index(Role::Game, false);
    let app = ("fusion-leave".into(), "1.0".into());
    let gk = (app.clone(), "room".into());
    let mut g = Game::new((app.clone(), String::new(), 0), 0);
    g.created = true;
    g.player_ttl = 10_000;
    g.empty_ttl = 10_000;
    g.master = 1;
    g.fusion = Some(crate::photon::fusion::Plugin::default());
    g.quantum = Some(crate::photon::quantum::Plugin::new());

    let mut a1 = actor(1, "u1", None, false);
    a1.conn = 1;
    let mut a2 = actor(2, "u2", None, false);
    a2.conn = 2;
    a2.inactive_until = Some(100_000);
    g.actors.push(a1);
    g.actors.push(a2);
    srv.games.insert(gk.clone(), g);

    let mut c1 = dummy_conn(game_sock, 46101, "fusion-leave", "u1");
    c1.game = Some(gk.clone());
    c1.actor = 1;
    let mut c2 = dummy_conn(game_sock, 46102, "fusion-leave", "u2");
    c2.game = Some(gk.clone());
    c2.actor = 2;
    srv.conns.insert(1, c1);
    srv.conns.insert(2, c2);

    // Removing actor 1 leaves only inactive actor 2 -> !g.has_active_actors() early return path.
    srv.remove_actor(&gk, 1, 50);

    assert!(srv.games.get(&gk).is_some_and(|g| !g.has_active_actors()));
    assert_eq!(srv.games[&gk].keep_until, 50 + 10_000);
    assert!(decode_msgs(srv.conns.get_mut(&2).unwrap()).is_empty());
}
