use super::*;

#[test]
fn join_game_and_join_random_match_same_app_id_across_app_versions() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    // Host signs in with app_version "1.0.0_2.27" and creates room "CODE42".
    let mut a = Client::connect("A", ns, Proto::V18, None);
    let r = a.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("1.0.0_2.27".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::USER_ID, Value::Str("host-user".into())),
        ],
    );
    let master_a = addr(&str_param(&r, key::ADDRESS));
    let tok_a = str_param(&r, key::TOKEN);
    let mut ma = Client::connect("MA", master_a, Proto::V18, None);
    ma.ok(
        op::AUTHENTICATE,
        vec![(key::TOKEN, Value::Str(tok_a.clone()))],
    );
    ma.ok(op::JOIN_LOBBY, vec![]);
    let cr = ma.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    let gs_a = addr(&str_param(&cr, key::ADDRESS));
    let mut ga = Client::connect("GA", gs_a, Proto::V18, None);
    ga.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    ga.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );

    // Joiner signs in with the SAME app_id but a different app_version string:
    // creating a duplicate room with the same code is rejected, and joining "CODE42" succeeds.
    let mut b = Client::connect("B", ns, Proto::V18, None);
    let r = b.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("1.2.0-alt_2.27".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::USER_ID, Value::Str("join-user".into())),
        ],
    );
    let master_b = addr(&str_param(&r, key::ADDRESS));
    let tok_b = str_param(&r, key::TOKEN);
    let mut mb = Client::connect("MB", master_b, Proto::V18, None);
    mb.ok(
        op::AUTHENTICATE,
        vec![(key::TOKEN, Value::Str(tok_b.clone()))],
    );
    mb.ok(op::JOIN_LOBBY, vec![]);
    let dup = mb.request(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    assert_eq!(dup.ret, err::GAME_ID_ALREADY_EXISTS);
    let jr = mb.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    let gs_b = addr(&str_param(&jr, key::ADDRESS));
    let mut gb = Client::connect("GB", gs_b, Proto::V18, None);
    gb.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b))]);
    let joined = gb.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    assert_eq!(param(&joined.params, key::ACTOR_NR), Some(&Value::Int(2)));

    // A third client with another app_version under the same app_id finds and joins "CODE42" via JOIN_RANDOM_GAME.
    let mut c = Client::connect("C", ns, Proto::V18, None);
    let r = c.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("other-ver".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::USER_ID, Value::Str("rand-user".into())),
        ],
    );
    let master_c = addr(&str_param(&r, key::ADDRESS));
    let tok_c = str_param(&r, key::TOKEN);
    let mut mc = Client::connect("MC", master_c, Proto::V18, None);
    mc.ok(
        op::AUTHENTICATE,
        vec![(key::TOKEN, Value::Str(tok_c.clone()))],
    );
    mc.ok(op::JOIN_LOBBY, vec![]);
    let rr = mc.ok(op::JOIN_RANDOM_GAME, vec![]);
    assert_eq!(str_param(&rr, key::GAME_ID), "CODE42");
    let gs_c = addr(&str_param(&rr, key::ADDRESS));
    let mut gc = Client::connect("GC", gs_c, Proto::V18, None);
    gc.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_c))]);
    let joined_c = gc.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    assert_eq!(param(&joined_c.params, key::ACTOR_NR), Some(&Value::Int(3)));

    // A client under a DIFFERENT app_id must NOT see or join "CODE42".
    let mut d = Client::connect("D", ns, Proto::V18, None);
    let r = d.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("1.0.0_2.27".into())),
            (key::APPLICATION_ID, Value::Str("other-app-id".into())),
            (key::USER_ID, Value::Str("other-app-user".into())),
        ],
    );
    let master_d = addr(&str_param(&r, key::ADDRESS));
    let tok_d = str_param(&r, key::TOKEN);
    let mut md = Client::connect("MD", master_d, Proto::V18, None);
    md.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_d))]);
    md.ok(op::JOIN_LOBBY, vec![]);
    let miss_join = md.request(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("CODE42".into()))],
    );
    assert_eq!(miss_join.ret, err::GAME_DOES_NOT_EXIST);
    let miss_rand = md.request(op::JOIN_RANDOM_GAME, vec![]);
    assert_eq!(miss_rand.ret, err::NO_RANDOM_MATCH);

    host.stop();
}

/// Alternative UDP ports (`PORTS[1]` = 27000–27002): full Name -> Master -> Game flow
/// stays on the alternative port set end-to-end.
#[test]
fn alternative_udp_ports_full_flow() {
    assert_eq!(PORTS[1], [27000, 27001, 27002]);
    let (host, _logs) = start();
    let alt_ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[1][0]);

    // Client A: Name -> Master -> Game on alternative ports.
    let mut a_ns = Client::connect("A-ns", alt_ns, Proto::V18, None);
    let auth_a = a_ns.ok(
        op::AUTHENTICATE,
        vec![
            (key::APP_VERSION, Value::Str("1.0".into())),
            (key::APPLICATION_ID, Value::Str(APP.into())),
            (key::USER_ID, Value::Str("alt-a".into())),
        ],
    );
    let master_a = addr(&str_param(&auth_a, key::ADDRESS));
    assert_eq!(master_a.port(), host.ports[1][1]);
    let tok_a = str_param(&auth_a, key::TOKEN);
    a_ns.leave();

    let mut a_m = Client::connect("A-m", master_a, Proto::V18, None);
    a_m.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    let cr = a_m.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("alt-room".into()))],
    );
    let gs_a = addr(&str_param(&cr, key::ADDRESS));
    assert_eq!(gs_a.port(), host.ports[1][2]);
    let tok_a = str_param(&cr, key::TOKEN);
    a_m.leave();

    let mut a_gs = Client::connect("A-gs", gs_a, Proto::V18, None);
    a_gs.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    let joined_a = a_gs.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("alt-room".into()))],
    );
    assert_eq!(param(&joined_a.params, key::ACTOR_NR), Some(&Value::Int(1)));
    a_gs.event(ev::JOIN);

    // Client B joins the room through the alternative ports too.
    let mut b_m = auth_to_master("B", alt_ns, "alt-b", Proto::V18);
    let jr = b_m.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("alt-room".into()))],
    );
    let gs_b = addr(&str_param(&jr, key::ADDRESS));
    assert_eq!(gs_b.port(), host.ports[1][2]);
    let tok_b = str_param(&jr, key::TOKEN);
    b_m.leave();

    let mut b_gs = Client::connect("B-gs", gs_b, Proto::V18, None);
    b_gs.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b))]);
    let joined_b = b_gs.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("alt-room".into()))],
    );
    assert_eq!(param(&joined_b.params, key::ACTOR_NR), Some(&Value::Int(2)));

    a_gs.raise(5, Value::Str("alt-ping".into()), 0, true);
    let e = b_gs.event(5);
    assert_eq!(param(&e.params, key::ACTOR_NR), Some(&Value::Int(1)));
    assert_eq!(
        param(&e.params, key::DATA),
        Some(&Value::Str("alt-ping".into()))
    );

    a_gs.leave();
    b_gs.leave();
    host.stop();
}

/// `JoinMode::JoinOrRejoin (2)`: joins fresh when no inactive actor exists, and reclaims
/// the same actor number and properties after leaving inactive with `PlayerTTL > 0`.
#[test]
fn join_or_rejoin_fresh_join_and_rejoin_after_disconnect() {
    let (host, logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    // A creates a room with PlayerTTL = 60s.
    let mut a_m = auth_to_master("A", ns, "alice", Proto::V18);
    let cr = a_m.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("rejoin-room".into()))],
    );
    let (gs_a, tok_a) = (
        addr(&str_param(&cr, key::ADDRESS)),
        str_param(&cr, key::TOKEN),
    );
    a_m.leave();
    let mut a = Client::connect("A-gs", gs_a, Proto::V18, None);
    a.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    a.ok(
        op::CREATE_GAME,
        vec![
            (key::GAME_ID, Value::Str("rejoin-room".into())),
            (key::PLAYER_TTL, Value::Int(60_000)),
            (key::EMPTY_ROOM_TTL, Value::Int(60_000)),
        ],
    );
    a.event(ev::JOIN);

    // B joins with JoinMode = 2 (JoinOrRejoin) when no inactive actor exists -> fresh join as actor 2.
    let mut b_m = auth_to_master("B1", ns, "bob", Proto::V18);
    let jr = b_m.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("rejoin-room".into())),
            (key::JOIN_MODE, Value::Byte(2)),
        ],
    );
    let (gs_b, tok_b) = (
        addr(&str_param(&jr, key::ADDRESS)),
        str_param(&jr, key::TOKEN),
    );
    b_m.leave();
    let mut b = Client::connect("B1-gs", gs_b, Proto::V18, None);
    b.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b))]);
    let joined = b.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("rejoin-room".into())),
            (key::JOIN_MODE, Value::Byte(2)),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![(Value::Str("hp".into()), Value::Int(100))]),
            ),
        ],
    );
    assert_eq!(param(&joined.params, key::ACTOR_NR), Some(&Value::Int(2)));
    a.event(ev::JOIN);

    // B leaves inactive and disconnects.
    b.ok(op::LEAVE, vec![(key::IS_INACTIVE, Value::Bool(true))]);
    b.leave();
    let left = a.event(ev::LEAVE);
    assert_eq!(param(&left.params, key::ACTOR_NR), Some(&Value::Int(2)));
    assert_eq!(
        param(&left.params, key::IS_INACTIVE),
        Some(&Value::Bool(true))
    );

    // B reconnects with JoinMode = 2 (JoinOrRejoin): reclaims actor 2 with old + new props.
    let mut b2_m = auth_to_master("B2", ns, "bob", Proto::V18);
    let jr2 = b2_m.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("rejoin-room".into())),
            (key::JOIN_MODE, Value::Byte(2)),
        ],
    );
    let (gs_b2, tok_b2) = (
        addr(&str_param(&jr2, key::ADDRESS)),
        str_param(&jr2, key::TOKEN),
    );
    b2_m.leave();
    let mut b2 = Client::connect("B2-gs", gs_b2, Proto::V18, None);
    b2.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b2))]);
    let rejoined = b2.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("rejoin-room".into())),
            (key::JOIN_MODE, Value::Byte(2)),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![(Value::Str("rejoined".into()), Value::Bool(true))]),
            ),
        ],
    );
    assert_eq!(param(&rejoined.params, key::ACTOR_NR), Some(&Value::Int(2)));

    let ev_join = a.event(ev::JOIN);
    assert_eq!(param(&ev_join.params, key::ACTOR_NR), Some(&Value::Int(2)));
    let p = param(&ev_join.params, key::PLAYER_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(
        table_get(p, &Value::Str("hp".into())),
        Some(&Value::Int(100))
    );
    assert_eq!(
        table_get(p, &Value::Str("rejoined".into())),
        Some(&Value::Bool(true))
    );
    assert_eq!(table_get(p, &Value::Byte(prop::ACTOR_INACTIVE)), None);

    a.leave();
    b2.leave();
    let logs = logs.lock().join("\n");
    assert!(
        logs.contains("rejoined room 'rejoin-room' as actor 2"),
        "{logs}"
    );
    host.stop();
}

/// Event cache slices (`10..=13`) and legacy PUN Classic cache ops (`1` MergeCache,
/// `2` ReplaceCache, `3` RemoveCache) replay accurately to late joiners.
#[test]
fn event_cache_slices_and_legacy_ops_replayed_to_late_joiners() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    // A creates room with DELETE_NULL_PROPS enabled so MergeCache null-key deletion is exercised.
    let mut a_m = auth_to_master("A", ns, "alice", Proto::V18);
    let cr = a_m.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("cache-room".into()))],
    );
    let (gs_a, tok_a) = (
        addr(&str_param(&cr, key::ADDRESS)),
        str_param(&cr, key::TOKEN),
    );
    a_m.leave();
    let mut a = Client::connect("A-gs", gs_a, Proto::V18, None);
    a.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    a.ok(
        op::CREATE_GAME,
        vec![
            (key::GAME_ID, Value::Str("cache-room".into())),
            (
                key::GAME_FLAGS,
                Value::Int(
                    (flag::CHECK_USER_ON_JOIN
                        | flag::DELETE_CACHE_ON_LEAVE
                        | flag::DELETE_NULL_PROPS) as i32,
                ),
            ),
        ],
    );
    a.event(ev::JOIN);

    // B joins early to observe live broadcasts.
    let mut b = to_game(
        "B",
        ns,
        "bob",
        Proto::V18,
        op::JOIN_GAME,
        "cache-room",
        None,
    );
    b.event(ev::JOIN);
    a.event(ev::JOIN);

    // --- Cache slices (10..=13) ---
    // Slice 0: event 20
    a.raise(20, Value::Str("s0".into()), 4, true);
    b.event(20);
    // Op 10: SliceIncreaseIndex -> slice 1, event 21
    a.raise_params(vec![(key::CACHE, Value::Byte(10))], true);
    a.raise(21, Value::Str("s1".into()), 4, true);
    b.event(21);
    // Op 11: SliceSetIndex(5) -> event 22
    a.raise_params(
        vec![
            (key::CACHE, Value::Byte(11)),
            (key::CACHE_SLICE_INDEX, Value::Int(5)),
        ],
        true,
    );
    a.raise(22, Value::Str("s5".into()), 4, true);
    b.event(22);
    // Op 11: SliceSetIndex(7) -> event 23
    a.raise_params(
        vec![
            (key::CACHE, Value::Byte(11)),
            (key::CACHE_SLICE_INDEX, Value::Int(7)),
        ],
        true,
    );
    a.raise(23, Value::Str("s7".into()), 4, true);
    b.event(23);
    // Op 12: SlicePurgeIndex(5) -> purges event 22
    a.raise_params(
        vec![
            (key::CACHE, Value::Byte(12)),
            (key::CACHE_SLICE_INDEX, Value::Int(5)),
        ],
        true,
    );
    // Op 13: SlicePurgeUpToIndex(1) -> purges slices <= 1 (events 20 and 21)
    a.raise_params(
        vec![
            (key::CACHE, Value::Byte(13)),
            (key::CACHE_SLICE_INDEX, Value::Int(1)),
        ],
        true,
    );

    // --- Legacy op 1: MergeCache ---
    a.raise(
        30,
        Value::Hashtable(vec![
            (Value::Str("a".into()), Value::Int(1)),
            (Value::Str("b".into()), Value::Int(2)),
            (Value::Str("drop".into()), Value::Int(9)),
        ]),
        1,
        true,
    );
    assert_eq!(
        param(&b.event(30).params, key::ACTOR_NR),
        Some(&Value::Int(1))
    );
    a.raise(
        30,
        Value::Hashtable(vec![
            (Value::Str("b".into()), Value::Int(20)),
            (Value::Str("c".into()), Value::Int(30)),
            (Value::Str("drop".into()), Value::Null),
        ]),
        1,
        true,
    );
    assert_eq!(
        param(&b.event(30).params, key::ACTOR_NR),
        Some(&Value::Int(1))
    );

    // --- Legacy op 2: ReplaceCache ---
    a.raise(31, Value::Str("old".into()), 4, true);
    assert_eq!(
        param(&b.event(31).params, key::DATA),
        Some(&Value::Str("old".into()))
    );
    a.raise(31, Value::Str("new".into()), 2, true);
    assert_eq!(
        param(&b.event(31).params, key::DATA),
        Some(&Value::Str("new".into()))
    );

    // --- Legacy op 3: RemoveCache ---
    a.raise(32, Value::Str("gone".into()), 4, true);
    b.event(32);
    a.raise(33, Value::Str("kept".into()), 4, true);
    b.event(33);
    // Remove code 32 from A's cache (must NOT broadcast).
    a.raise_params(
        vec![(key::CODE, Value::Byte(32)), (key::CACHE, Value::Byte(3))],
        true,
    );
    // B caches two events (40, 41) then removes all its own cached events with code = 0.
    b.raise(40, Value::Str("b0".into()), 4, true);
    a.event(40);
    b.raise(41, Value::Str("b1".into()), 4, true);
    a.event(41);
    b.raise_params(
        vec![(key::CODE, Value::Byte(0)), (key::CACHE, Value::Byte(3))],
        true,
    );

    std::thread::sleep(Duration::from_millis(120));
    a.pump();
    b.pump();
    // Verify RemoveCache did not broadcast event 32 to B or event 0 to A.
    assert!(
        !b.inbox
            .iter()
            .any(|(m, _)| matches!(m, Msg::Event(e) if e.code == 32)),
        "RemoveCache must not broadcast: {:?}",
        b.inbox
    );

    // Late joiner C joins and receives only the surviving cached events.
    let mut c = to_game(
        "C",
        ns,
        "carol",
        Proto::V18,
        op::JOIN_GAME,
        "cache-room",
        None,
    );
    assert_eq!(
        param(&c.event(23).params, key::DATA),
        Some(&Value::Str("s7".into()))
    );
    let ev30 = c.event(30);
    let merged = param(&ev30.params, key::DATA).unwrap().as_table().unwrap();
    assert_eq!(
        table_get(merged, &Value::Str("a".into())),
        Some(&Value::Int(1))
    );
    assert_eq!(
        table_get(merged, &Value::Str("b".into())),
        Some(&Value::Int(20))
    );
    assert_eq!(
        table_get(merged, &Value::Str("c".into())),
        Some(&Value::Int(30))
    );
    assert_eq!(table_get(merged, &Value::Str("drop".into())), None);
    assert_eq!(
        param(&c.event(31).params, key::DATA),
        Some(&Value::Str("new".into()))
    );
    assert_eq!(
        param(&c.event(33).params, key::DATA),
        Some(&Value::Str("kept".into()))
    );

    std::thread::sleep(Duration::from_millis(150));
    c.pump();
    for removed in [20u8, 21, 22, 32, 40, 41] {
        assert!(
            !c.inbox
                .iter()
                .any(|(m, _)| matches!(m, Msg::Event(e) if e.code == removed)),
            "late joiner should not receive purged/removed event {removed}: {:?}",
            c.inbox
        );
    }

    a.leave();
    b.leave();
    c.leave();
    host.stop();
}

/// `GetProperties` (op 251) filters room properties, actor properties, and actor lists.
#[test]
fn get_properties_filters_room_and_actor_properties() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    let mut a_m = auth_to_master("A", ns, "alice", Proto::V18);
    let cr = a_m.ok(
        op::CREATE_GAME,
        vec![(key::GAME_ID, Value::Str("props-room".into()))],
    );
    let (gs_a, tok_a) = (
        addr(&str_param(&cr, key::ADDRESS)),
        str_param(&cr, key::TOKEN),
    );
    a_m.leave();
    let mut a = Client::connect("A-gs", gs_a, Proto::V18, None);
    a.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_a))]);
    a.ok(
        op::CREATE_GAME,
        vec![
            (key::GAME_ID, Value::Str("props-room".into())),
            (
                key::GAME_PROPERTIES,
                Value::Hashtable(vec![
                    (Value::Str("mode".into()), Value::Str("coop".into())),
                    (Value::Str("map".into()), Value::Str("desert".into())),
                    (Value::Str("secret".into()), Value::Int(42)),
                ]),
            ),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![
                    (Value::Byte(prop::ACTOR_NAME), Value::Str("Alice".into())),
                    (Value::Str("role".into()), Value::Str("tank".into())),
                    (Value::Str("ready".into()), Value::Bool(true)),
                ]),
            ),
        ],
    );
    a.event(ev::JOIN);

    let mut b_m = auth_to_master("B", ns, "bob", Proto::V18);
    let jr = b_m.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("props-room".into()))],
    );
    let (gs_b, tok_b) = (
        addr(&str_param(&jr, key::ADDRESS)),
        str_param(&jr, key::TOKEN),
    );
    b_m.leave();
    let mut b = Client::connect("B-gs", gs_b, Proto::V18, None);
    b.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b))]);
    b.ok(
        op::JOIN_GAME,
        vec![
            (key::GAME_ID, Value::Str("props-room".into())),
            (
                key::PLAYER_PROPERTIES,
                Value::Hashtable(vec![
                    (Value::Byte(prop::ACTOR_NAME), Value::Str("Bob".into())),
                    (Value::Str("role".into()), Value::Str("healer".into())),
                    (Value::Str("ready".into()), Value::Bool(false)),
                ]),
            ),
        ],
    );
    b.event(ev::JOIN);

    // 1) Room properties only, filtered by key list.
    let r1 = b.ok(
        op::GET_PROPERTIES,
        vec![
            (key::PROPERTIES, Value::Byte(1)),
            (
                key::GAME_PROPERTIES,
                Value::Strs(vec!["mode".into(), "map".into()]),
            ),
        ],
    );
    let gp = param(&r1.params, key::GAME_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(
        table_get(gp, &Value::Str("mode".into())),
        Some(&Value::Str("coop".into()))
    );
    assert_eq!(
        table_get(gp, &Value::Str("map".into())),
        Some(&Value::Str("desert".into()))
    );
    assert_eq!(table_get(gp, &Value::Str("secret".into())), None);
    assert_eq!(param(&r1.params, key::PLAYER_PROPERTIES), None);

    // 2) Actor properties only, filtered by actor list and key list.
    let r2 = a.ok(
        op::GET_PROPERTIES,
        vec![
            (key::PROPERTIES, Value::Byte(2)),
            (key::ACTOR_LIST, Value::Ints(vec![2])),
            (key::PLAYER_PROPERTIES, Value::Strs(vec!["role".into()])),
        ],
    );
    assert_eq!(param(&r2.params, key::GAME_PROPERTIES), None);
    let actors = param(&r2.params, key::PLAYER_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(table_get(actors, &Value::Int(1)), None);
    let bob_props = table_get(actors, &Value::Int(2))
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(
        table_get(bob_props, &Value::Str("role".into())),
        Some(&Value::Str("healer".into()))
    );
    assert_eq!(table_get(bob_props, &Value::Str("ready".into())), None);

    // 3) Unfiltered both room and actor properties (prop_type = 3).
    let r3 = a.ok(op::GET_PROPERTIES, vec![(key::PROPERTIES, Value::Byte(3))]);
    let gp3 = param(&r3.params, key::GAME_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap();
    assert_eq!(
        table_get(gp3, &Value::Str("secret".into())),
        Some(&Value::Int(42))
    );
    let actors3 = param(&r3.params, key::PLAYER_PROPERTIES)
        .unwrap()
        .as_table()
        .unwrap();
    assert!(table_get(actors3, &Value::Int(1)).is_some());
    assert!(table_get(actors3, &Value::Int(2)).is_some());

    a.leave();
    b.leave();
    host.stop();
}

/// Unnamed SQL lobby (`LOBBY_NAME` omitted, `LOBBY_TYPE = 2`) supports `GetGameList` and
/// `JoinRandomGame` with `COALESCE`, `IS TRUE`, and `||` SQL expressions.
#[test]
fn unnamed_sql_lobby_get_game_list_and_join_random() {
    let (host, _logs) = start();
    let ns = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host.ports[0][0]);

    let create_sql_room =
        |name: &'static str, user: &str, room: &str, c0: i32, c1: &str, c2: bool| {
            let mut m = auth_to_master(name, ns, user, Proto::V18);
            let cr = m.ok(
                op::CREATE_GAME,
                vec![
                    (key::GAME_ID, Value::Str(room.into())),
                    (key::LOBBY_TYPE, Value::Byte(2)),
                ],
            );
            let (gs, tok) = (
                addr(&str_param(&cr, key::ADDRESS)),
                str_param(&cr, key::TOKEN),
            );
            m.leave();
            let mut g = Client::connect(name, gs, Proto::V18, None);
            g.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok))]);
            g.ok(
                op::CREATE_GAME,
                vec![
                    (key::GAME_ID, Value::Str(room.into())),
                    (
                        key::GAME_PROPERTIES,
                        Value::Hashtable(vec![
                            (Value::Byte(prop::IS_VISIBLE), Value::Bool(true)),
                            (Value::Byte(prop::IS_OPEN), Value::Bool(true)),
                            (Value::Byte(prop::MAX_PLAYERS), Value::Byte(4)),
                            (
                                Value::Byte(prop::LOBBY_PROPERTIES),
                                Value::Strs(vec!["C0".into(), "C1".into(), "C2".into()]),
                            ),
                            (Value::Str("C0".into()), Value::Int(c0)),
                            (Value::Str("C1".into()), Value::Str(c1.into())),
                            (Value::Str("C2".into()), Value::Bool(c2)),
                        ]),
                    ),
                ],
            );
            g.event(ev::JOIN);
            g
        };

    let r_match = create_sql_room("A1", "host1", "sql-match", 5, "arena", true);
    let r_miss = create_sql_room("A2", "host2", "sql-miss", 1, "other", false);

    let filter = "COALESCE(C5, C0) >= 5 AND C2 IS TRUE AND C1 || '_v1' = 'arena_v1'";
    let mut b_m = auth_to_master("B", ns, "seeker", Proto::V18);
    let list_resp = b_m.ok(
        op::GET_GAME_LIST,
        vec![
            (key::LOBBY_TYPE, Value::Byte(2)),
            (key::SQL_FILTER, Value::Str(filter.into())),
        ],
    );
    let games = param(&list_resp.params, key::GAME_LIST)
        .unwrap()
        .as_table()
        .unwrap();
    assert!(table_get(games, &Value::Str("sql-match".into())).is_some());
    assert!(table_get(games, &Value::Str("sql-miss".into())).is_none());

    let rand_resp = b_m.ok(
        op::JOIN_RANDOM_GAME,
        vec![
            (key::LOBBY_TYPE, Value::Byte(2)),
            (key::SQL_FILTER, Value::Str(filter.into())),
        ],
    );
    assert_eq!(str_param(&rand_resp, key::GAME_ID), "sql-match");
    let (gs_b, tok_b) = (
        addr(&str_param(&rand_resp, key::ADDRESS)),
        str_param(&rand_resp, key::TOKEN),
    );
    b_m.leave();

    let mut b_gs = Client::connect("B-gs", gs_b, Proto::V18, None);
    b_gs.ok(op::AUTHENTICATE, vec![(key::TOKEN, Value::Str(tok_b))]);
    let joined = b_gs.ok(
        op::JOIN_GAME,
        vec![(key::GAME_ID, Value::Str("sql-match".into()))],
    );
    assert_eq!(param(&joined.params, key::ACTOR_NR), Some(&Value::Int(2)));

    r_match.leave();
    r_miss.leave();
    b_gs.leave();
    host.stop();
}
