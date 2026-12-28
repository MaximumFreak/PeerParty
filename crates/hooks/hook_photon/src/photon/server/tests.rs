mod extra;

use super::*;
use std::net::IpAddr;

fn actor(nr: i32, user: &str, player: Option<Player>, inactive: bool) -> Actor {
    Actor {
        conn: 0,
        nr,
        props: Table::default(),
        groups: [1, 0, 0, 0],
        user_id: user.into(),
        ip: IpAddr::from([127, 0, 0, 1]),
        player,
        inactive_until: inactive.then_some(60_000),
    }
}

#[test]
fn only_the_player_an_actor_was_takes_it_back() {
    let mut g = Game::new(((String::new(), String::new()), String::new(), 0), 0);
    g.created = true;
    let (alice, mallory) = ([1u8; 16], [2u8; 16]);
    g.actors.push(actor(1, "alice", Some(alice), true));
    g.actors.push(actor(2, "nobody-knew", None, true));
    assert_eq!(g.validate_rejoin("alice", Some(alice)), Ok(1));
    assert_eq!(
        g.validate_rejoin("alice", Some(mallory)).unwrap_err().0,
        err::REJOINER_NOT_FOUND,
        "another player with her user id"
    );
    assert_eq!(
        g.validate_rejoin("alice", None).unwrap_err().0,
        err::REJOINER_NOT_FOUND,
        "a client no player is known for"
    );
    // An actor that joined with no player known goes by its user id, as before.
    assert_eq!(g.validate_rejoin("nobody-knew", Some(mallory)), Ok(2));
}

fn test_server() -> Server {
    Server::new(Config {
        ports: PORTS,
        tcp_ports: TCP_PORTS,
        ws_ports: WS_PORTS,
        advertise: Box::new(|_| "127.0.0.1".into()),
        player: Box::new(|_| None),
        log: Box::new(|_| {}),
    })
}

fn dummy_conn(sock: usize, port: u16, app: &str, user_id: &str) -> Conn {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut enet = Peer::connect(1, 2, 0);
    let _ = enet.flush(0);
    enet.state = State::Connected;
    Conn {
        sock,
        addr,
        enet,
        proto: Some(Proto::V18),
        init_app: String::new(),
        aes: None,
        token: Some(format!("tok-{port}")),
        user_id: user_id.into(),
        app: Some((app.into(), "1.0".into())),
        lobby: None,
        pending_list: BTreeMap::new(),
        game: None,
        actor: 0,
        left: false,
        kill_at: None,
    }
}

#[test]
fn find_friends_is_scoped_to_caller_app_id() {
    let mut srv = test_server();
    let master_sock = socket_index(Role::Master, false);
    let game_sock = socket_index(Role::Game, false);

    srv.conns
        .insert(1, dummy_conn(master_sock, 40001, "app-a", "alice"));
    let mut bob_same = dummy_conn(game_sock, 40002, "app-a", "bob");
    bob_same.actor = 1;
    bob_same.game = Some((("app-a".into(), "1.0".into()), "room-a".into()));
    srv.conns.insert(2, bob_same);

    let mut carol_other = dummy_conn(game_sock, 40003, "app-b", "carol");
    carol_other.actor = 1;
    carol_other.game = Some((("app-b".into(), "1.0".into()), "room-b".into()));
    srv.conns.insert(3, carol_other);

    let req = Request {
        code: op::FIND_FRIENDS,
        params: vec![(1, Value::Strs(vec!["bob".into(), "carol".into()]))],
    };
    srv.on_find_friends(1, &req);

    let sent = srv.conns.get_mut(&1).unwrap().enet.flush(0);
    assert!(!sent.is_empty(), "FindFriends response should be queued");
    let (_, cmds) = enet::parse(&sent[0]).unwrap();
    let payload = cmds
        .into_iter()
        .find_map(|c| (c.ch == 0 && !c.payload.is_empty()).then_some(c.payload))
        .unwrap();
    let (Msg::Response(r), _) = Proto::V18.decode(&payload, None).unwrap() else {
        panic!("expected Response");
    };
    assert_eq!(param(&r.params, 1), Some(&Value::Bools(vec![true, false])));
    assert_eq!(
        param(&r.params, 2),
        Some(&Value::Strs(vec!["room-a".into(), String::new()]))
    );
}

#[test]
fn raise_event_with_interest_group_respects_receiver_and_targets() {
    let mut srv = test_server();
    let game_sock = socket_index(Role::Game, false);
    let app = ("app".into(), "1.0".into());
    let gk = (app.clone(), "room".into());
    let mut g = Game::new((app, String::new(), 0), 0);
    g.created = true;
    g.master = 2;

    for nr in 1..=3 {
        let mut c = dummy_conn(game_sock, 41000 + nr as u16, "app", &format!("u{nr}"));
        c.game = Some(gk.clone());
        c.actor = nr;
        srv.conns.insert(nr as u64, c);
        let mut a = actor(nr, &format!("u{nr}"), None, false);
        a.conn = nr as u64;
        // All three actors subscribe to interest group 5.
        a.groups[0] |= 1u64 << 5;
        g.actors.push(a);
    }
    srv.games.insert(gk, g);

    // RaiseEvent from actor 1 to MasterClient (2) in group 5: only actor 2 receives it.
    let req_master = Request {
        code: op::RAISE_EVENT,
        params: vec![
            (key::CODE, Value::Byte(10)),
            (key::GROUP, Value::Byte(5)),
            (key::RECEIVER_GROUP, Value::Byte(2)),
        ],
    };
    srv.on_raise_event(1, req_master, 0, true, 0);
    assert!(!srv.conns[&1].enet.has_outgoing());
    assert!(srv.conns[&2].enet.has_outgoing());
    assert!(!srv.conns[&3].enet.has_outgoing());

    // Drain actor 2's queue, then send to explicit target [3] in group 5: only actor 3 gets it.
    let _ = srv.conns.get_mut(&2).unwrap().enet.flush(0);
    let req_target = Request {
        code: op::RAISE_EVENT,
        params: vec![
            (key::CODE, Value::Byte(11)),
            (key::GROUP, Value::Byte(5)),
            (key::ACTOR_LIST, Value::Ints(vec![3])),
        ],
    };
    srv.on_raise_event(1, req_target, 0, true, 0);
    assert!(!srv.conns[&1].enet.has_outgoing());
    assert!(!srv.conns[&2].enet.has_outgoing());
    assert!(srv.conns[&3].enet.has_outgoing());
}

fn decode_msgs(c: &mut Conn) -> Vec<Msg> {
    let mut out = Vec::new();
    for pkt in c.enet.flush(0) {
        let Ok((_, cmds)) = enet::parse(&pkt) else {
            continue;
        };
        for cmd in cmds {
            if !cmd.payload.is_empty()
                && let Ok((m, _)) = Proto::V18.decode(&cmd.payload, None)
            {
                out.push(m);
            }
        }
    }
    out
}

#[test]
fn join_or_rejoin_rejoins_inactive_and_falls_back_to_normal_join() {
    let mut srv = test_server();
    let master_sock = socket_index(Role::Master, false);
    let game_sock = socket_index(Role::Game, false);
    let app = ("app".into(), "1.0".into());
    let gk = (app.clone(), "room".into());
    let mut g = Game::new((app.clone(), String::new(), 0), 0);
    g.created = true;
    g.max_players = 4;
    g.last_actor = 1;
    g.actors.push(actor(1, "alice", None, true));
    srv.games.insert(gk.clone(), g);

    // Master: alice rejoins via JoinOrRejoin (2), bob joins normally via JoinOrRejoin (2).
    srv.conns
        .insert(1, dummy_conn(master_sock, 42001, "app", "alice"));
    srv.conns
        .insert(2, dummy_conn(master_sock, 42002, "app", "bob"));
    for id in [1u64, 2u64] {
        let req = Request {
            code: op::JOIN_GAME,
            params: vec![
                (key::GAME_ID, Value::Str("room".into())),
                (key::JOIN_MODE, Value::Byte(JOIN_MODE_JOIN_OR_REJOIN)),
            ],
        };
        srv.on_matchmaking(id, &req, 0);
        let msgs = decode_msgs(srv.conns.get_mut(&id).unwrap());
        let Some(Msg::Response(r)) = msgs.first() else {
            panic!("expected response");
        };
        assert_eq!(r.ret, err::OK);
    }

    // GameServer: alice takes back actor 1, bob gets new actor 2.
    let mut gs_alice = dummy_conn(game_sock, 42003, "app", "alice");
    gs_alice.game = Some(gk.clone());
    srv.conns.insert(3, gs_alice);
    let mut gs_bob = dummy_conn(game_sock, 42004, "app", "bob");
    gs_bob.game = Some(gk.clone());
    srv.conns.insert(4, gs_bob);

    let req = Request {
        code: op::JOIN_GAME,
        params: vec![
            (key::GAME_ID, Value::Str("room".into())),
            (key::JOIN_MODE, Value::Byte(JOIN_MODE_JOIN_OR_REJOIN)),
        ],
    };
    srv.on_gs_join(3, &req, 0);
    srv.on_gs_join(4, &req, 0);
    assert_eq!(srv.conns[&3].actor, 1);
    assert_eq!(srv.conns[&4].actor, 2);
    assert!(srv.games[&gk].is_active(1));
    assert!(srv.games[&gk].is_active(2));
}

#[test]
fn lobby_key_preserves_type_and_get_game_list_falls_back_across_version() {
    let mut srv = test_server();
    let master_sock = socket_index(Role::Master, false);
    srv.conns
        .insert(1, dummy_conn(master_sock, 43001, "app", "alice"));
    // Unnamed SqlLobby (type 2).
    let lk = srv.lobby_key(1, &vec![(key::LOBBY_TYPE, Value::Byte(2))]);
    assert_eq!(lk, (("app".into(), "1.0".into()), String::new(), 2));

    // Room in app_version "2.0" unnamed SQL lobby is found from "1.0".
    let v2_lk = (("app".into(), "2.0".into()), String::new(), 2);
    let v2_gk = (("app".into(), "2.0".into()), "sql-room".into());
    let mut g = Game::new(v2_lk.clone(), 0);
    g.created = true;
    g.visible = true;
    g.custom.push((Value::Str("C0".into()), Value::Int(42)));
    srv.games.insert(v2_gk, g);
    srv.lobbies
        .entry(v2_lk)
        .or_default()
        .games
        .insert("sql-room".into());

    let list = srv.game_list_where(&lk, None);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].0, Value::Str("sql-room".into()));
}

#[test]
fn direct_to_master_auth_once_does_not_set_aes_and_settings_sends_lobby_stats() {
    let mut srv = test_server();
    let master_sock = socket_index(Role::Master, false);
    let mut c = dummy_conn(master_sock, 44001, "app", "");
    c.token = None;
    c.app = None;
    srv.conns.insert(1, c);

    let auth_req = Request {
        code: op::AUTHENTICATE_ONCE,
        params: vec![
            (key::APPLICATION_ID, Value::Str("app".into())),
            (key::APP_VERSION, Value::Str("1.0".into())),
            (key::USER_ID, Value::Str("alice".into())),
        ],
    };
    srv.on_op(1, auth_req, 0, true, false, 0);
    assert!(srv.conns[&1].aes.is_none());
    let _ = decode_msgs(srv.conns.get_mut(&1).unwrap());

    // SETTINGS with LOBBY_STATS = true sends ev::LOBBY_STATS.
    let settings_req = Request {
        code: op::SETTINGS,
        params: vec![(key::LOBBY_STATS, Value::Bool(true))],
    };
    srv.on_op(1, settings_req, 0, true, false, 0);
    let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
    assert!(
        msgs.iter()
            .any(|m| matches!(m, Msg::Event(e) if e.code == ev::LOBBY_STATS))
    );

    // LOBBY_STATS with LOBBY_NAME only defaults LOBBY_TYPE to 0.
    let lk = (("app".into(), "1.0".into()), "main".into(), 0);
    srv.lobbies.entry(lk).or_default().members.insert(1);
    let ls_req = Request {
        code: op::LOBBY_STATS,
        params: vec![(key::LOBBY_NAME, Value::Strs(vec!["main".into()]))],
    };
    srv.on_lobby_stats(1, &ls_req);
    let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
    let Some(Msg::Response(r)) = msgs.first() else {
        panic!("expected lobby stats response");
    };
    assert_eq!(
        param(&r.params, key::LOBBY_NAME),
        Some(&Value::Strs(vec!["main".into()]))
    );

    // Filter matches exact (name, type) pairs and supports Value::Objects name lists.
    let lk_sql = (("app".into(), "1.0".into()), "sql".into(), 2);
    srv.lobbies.entry(lk_sql).or_default().members.insert(1);
    let lk_other = (("app".into(), "1.0".into()), "main".into(), 2);
    srv.lobbies.entry(lk_other).or_default().members.insert(1);
    let filtered = Request {
        code: op::LOBBY_STATS,
        params: vec![
            (
                key::LOBBY_NAME,
                Value::Objects(vec![Value::Str("sql".into()), Value::Str("main".into())]),
            ),
            (key::LOBBY_TYPE, Value::Bytes(vec![2, 0])),
        ],
    };
    srv.on_lobby_stats(1, &filtered);
    let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
    let Some(Msg::Response(r)) = msgs.first() else {
        panic!("expected filtered lobby stats response");
    };
    assert_eq!(
        param(&r.params, key::LOBBY_NAME),
        Some(&Value::Strs(vec!["main".into(), "sql".into()]))
    );
    assert_eq!(
        param(&r.params, key::LOBBY_TYPE),
        Some(&Value::Bytes(vec![0, 2]))
    );
}

#[test]
fn cache_slices_non_zero_group_get_properties_and_change_groups_guard() {
    let mut srv = test_server();
    let game_sock = socket_index(Role::Game, false);
    let app = ("app".into(), "1.0".into());
    let gk = (app.clone(), "room".into());
    let mut g = Game::new((app, String::new(), 0), 0);
    g.created = true;
    g.custom
        .push((Value::Str("map".into()), Value::Str("a".into())));
    let mut a1 = actor(1, "u1", None, false);
    a1.conn = 1;
    a1.props.push((Value::Str("hp".into()), Value::Int(100)));
    a1.groups[0] |= 1u64 << 3;
    g.actors.push(a1);
    srv.games.insert(gk.clone(), g);

    let mut c1 = dummy_conn(game_sock, 45001, "app", "u1");
    c1.game = Some(gk.clone());
    c1.actor = 1;
    srv.conns.insert(1, c1);

    // Cache event in slice 0 on non-zero interest group 3.
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![
                (key::CODE, Value::Byte(1)),
                (key::CACHE, Value::Byte(4)),
                (key::GROUP, Value::Byte(3)),
            ],
        },
        0,
        true,
        0,
    );
    assert_eq!(srv.games[&gk].cache.len(), 1);
    assert_eq!(srv.games[&gk].cache[0].slice, 0);
    assert_eq!(srv.games[&gk].cache[0].group, 3);

    // SliceIncreaseIndex -> slice 1, cache event 2.
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![(key::CACHE, Value::Byte(10))],
        },
        0,
        true,
        0,
    );
    assert_eq!(srv.games[&gk].cache_slice, 1);
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![(key::CODE, Value::Byte(2)), (key::CACHE, Value::Byte(4))],
        },
        0,
        true,
        0,
    );
    // SliceSetIndex -> 5, cache event 3.
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![
                (key::CACHE, Value::Byte(11)),
                (key::CACHE_SLICE_INDEX, Value::Int(5)),
            ],
        },
        0,
        true,
        0,
    );
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![(key::CODE, Value::Byte(3)), (key::CACHE, Value::Byte(4))],
        },
        0,
        true,
        0,
    );
    assert_eq!(srv.games[&gk].cache.len(), 3);

    // SlicePurgeIndex(1) removes only slice 1.
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![
                (key::CACHE, Value::Byte(12)),
                (key::CACHE_SLICE_INDEX, Value::Int(1)),
            ],
        },
        0,
        true,
        0,
    );
    assert_eq!(
        srv.games[&gk]
            .cache
            .iter()
            .map(|c| c.code)
            .collect::<Vec<_>>(),
        vec![1, 3]
    );

    // SlicePurgeUpToIndex(0) removes slice <= 0, leaving only slice 5 (event 3).
    srv.on_raise_event(
        1,
        Request {
            code: op::RAISE_EVENT,
            params: vec![
                (key::CACHE, Value::Byte(13)),
                (key::CACHE_SLICE_INDEX, Value::Int(0)),
            ],
        },
        0,
        true,
        0,
    );
    assert_eq!(
        srv.games[&gk]
            .cache
            .iter()
            .map(|c| c.code)
            .collect::<Vec<_>>(),
        vec![3]
    );

    // GetProperties (op 251) with game + actor filter.
    srv.on_get_properties(
        1,
        &Request {
            code: op::GET_PROPERTIES,
            params: vec![
                (key::PROPERTIES, Value::Byte(3)),
                (key::GAME_PROPERTIES, Value::Strs(vec!["map".into()])),
                (key::PLAYER_PROPERTIES, Value::Strs(vec!["hp".into()])),
                (key::ACTOR_LIST, Value::Ints(vec![1])),
            ],
        },
    );
    let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
    let Some(Msg::Response(r)) = msgs.first() else {
        panic!("expected GetProperties response");
    };
    assert_eq!(r.ret, err::OK);
    let gp = param(&r.params, key::GAME_PROPERTIES)
        .and_then(Value::as_table)
        .unwrap();
    assert_eq!(
        table_get(gp, &Value::Str("map".into())),
        Some(&Value::Str("a".into()))
    );
    assert_eq!(gp.len(), 1);

    // on_change_groups when me == 0 returns OPERATION_INVALID.
    let c2 = dummy_conn(game_sock, 45002, "app", "u2");
    srv.conns.insert(2, c2);
    srv.on_change_groups(
        2,
        &Request {
            code: op::CHANGE_GROUPS,
            params: vec![],
        },
    );
    let msgs = decode_msgs(srv.conns.get_mut(&2).unwrap());
    let Some(Msg::Response(r)) = msgs.first() else {
        panic!("expected ChangeGroups response");
    };
    assert_eq!(r.ret, err::OPERATION_INVALID);
}

#[test]
fn find_friends_options_and_chat_excluded_from_app_stats() {
    let mut srv = test_server();
    let master_sock = socket_index(Role::Master, false);
    let game_sock = socket_index(Role::Game, false);
    let app = ("app".into(), "1.0".into());

    srv.conns
        .insert(1, dummy_conn(master_sock, 46001, "app", "alice"));
    let gk = (app.clone(), "hidden-room".into());
    let mut g = Game::new((app, String::new(), 0), 0);
    g.created = true;
    g.visible = false;
    g.open = true;
    srv.games.insert(gk.clone(), g);

    let mut bob = dummy_conn(game_sock, 46002, "app", "bob");
    bob.actor = 1;
    bob.game = Some(gk);
    srv.conns.insert(2, bob);

    // FindFriends with Visible (0x2) hides bob's invisible room, while Open (0x4) shows it.
    srv.on_find_friends(
        1,
        &Request {
            code: op::FIND_FRIENDS,
            params: vec![(1, Value::Strs(vec!["bob".into()])), (2, Value::Int(0x2))],
        },
    );
    let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
    let Some(Msg::Response(r)) = msgs.first() else {
        panic!("expected FindFriends response");
    };
    assert_eq!(param(&r.params, 2), Some(&Value::Strs(vec![String::new()])));

    srv.on_find_friends(
        1,
        &Request {
            code: op::FIND_FRIENDS,
            params: vec![(1, Value::Strs(vec!["bob".into()])), (2, Value::Int(0x4))],
        },
    );
    let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
    let Some(Msg::Response(r)) = msgs.first() else {
        panic!("expected FindFriends response");
    };
    assert_eq!(
        param(&r.params, 2),
        Some(&Value::Strs(vec!["hidden-room".into()]))
    );

    // Chat connection on master socket is excluded from APP_STATS.
    srv.conns
        .insert(3, dummy_conn(master_sock, 46003, "app", "chat-user"));
    srv.chat.signed_in(3, "app", "chat-user", None);
    srv.send_app_stats();
    assert!(!srv.conns[&3].enet.has_outgoing());
    let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
    let Some(Msg::Event(e)) = msgs.first() else {
        panic!("expected AppStats event");
    };
    assert_eq!(e.code, ev::APP_STATS);
    assert_eq!(
        param(&e.params, key::MASTER_PEER_COUNT),
        Some(&Value::Int(1))
    );
}

#[test]
fn on_matchmaking_rejects_when_game_or_lobby_cap_is_reached() {
    let mut srv = test_server();
    let master_sock = socket_index(Role::Master, false);
    let app = ("app".to_string(), "1.0".to_string());
    let lk = (app.clone(), String::new(), 0);
    srv.conns
        .insert(1, dummy_conn(master_sock, 47001, "app", "alice"));
    let tok = srv.conns[&1].token.clone().unwrap();
    srv.tokens.insert(
        tok.clone(),
        Persist {
            app: app.clone(),
            user_id: "alice".into(),
            encryption: None,
            invite: None,
            refs: 1,
            released: 0,
        },
    );

    // Fill MAX_GAMES = 256 in the default lobby.
    for i in 0..256 {
        assert!(srv.reserve(&lk, &format!("room-{i}"), 0));
    }
    assert!(!srv.reserve(&lk, "room-overflow", 0));

    // CREATE_GAME returns SERVER_FORBIDDEN instead of OK and does not set invite.
    srv.on_matchmaking(
        1,
        &Request {
            code: op::CREATE_GAME,
            params: vec![(key::GAME_ID, Value::Str("new-create".into()))],
        },
        0,
    );
    let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
    let Some(Msg::Response(r)) = msgs.first() else {
        panic!("expected CREATE_GAME response");
    };
    assert_eq!(r.code, op::CREATE_GAME);
    assert_eq!(r.ret, err::SERVER_FORBIDDEN);
    assert!(srv.tokens[&tok].invite.is_none());

    // JOIN_GAME with CreateIfNotExists (mode == 1) also fails with SERVER_FORBIDDEN.
    srv.on_matchmaking(
        1,
        &Request {
            code: op::JOIN_GAME,
            params: vec![
                (key::GAME_ID, Value::Str("new-join".into())),
                (key::JOIN_MODE, Value::Byte(1)),
            ],
        },
        0,
    );
    let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
    let Some(Msg::Response(r)) = msgs.first() else {
        panic!("expected JOIN_GAME response");
    };
    assert_eq!(r.code, op::JOIN_GAME);
    assert_eq!(r.ret, err::SERVER_FORBIDDEN);
    assert!(srv.tokens[&tok].invite.is_none());

    // JOIN_RANDOM_GAME with CreateIfNotExists (mode == 1) also fails with SERVER_FORBIDDEN.
    srv.on_matchmaking(
        1,
        &Request {
            code: op::JOIN_RANDOM_GAME,
            params: vec![(key::JOIN_MODE, Value::Byte(1))],
        },
        0,
    );
    let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
    let Some(Msg::Response(r)) = msgs.first() else {
        panic!("expected JOIN_RANDOM_GAME response");
    };
    assert_eq!(r.code, op::JOIN_RANDOM_GAME);
    assert_eq!(r.ret, err::SERVER_FORBIDDEN);
    assert!(srv.tokens[&tok].invite.is_none());

    // Also verify MAX_LOBBIES = 256 cap rejects reserving into a new lobby.
    let mut srv_lobbies = test_server();
    for i in 0..256 {
        let other_lk = (app.clone(), format!("lobby-{i}"), 0);
        assert!(srv_lobbies.reserve(&other_lk, "r", 0));
    }
    let overflow_lk = (app, "lobby-overflow".into(), 0);
    assert!(!srv_lobbies.reserve(&overflow_lk, "r", 0));
}
