use super::super::routes::*;
use super::joins::code_of;
use super::*;

#[test]
fn a_join_already_running_is_refused() {
    let port = peerparty_core::test_ports::claim(1);
    let lan = start(
        &format!("test:rallyhere:running:{}", std::process::id()),
        port,
        "a",
    );
    let world = world_of(&lan, &[]);
    let st = Mutex::new("rallyhere.test.state", state());
    let key = "0b2c5e9a-1111-4222-8333-444455556666".to_string();
    crate::sys::lock(&JOINING).push((lan.me(), key.clone()));
    let r = join(&world, &st, &key.to_uppercase(), &Json::Null);
    assert_eq!(
        (r.status, code_of(&r).as_str()),
        (400, "session_join_already_in_progress")
    );
    crate::sys::lock(&JOINING).retain(|(p, _)| *p != lan.me());
}

/// A join waits on the LAN for seconds: the copy's state stays free meanwhile, so its
/// other requests (a sign-in, the regions) are answered at once.
#[test]
fn other_requests_are_answered_while_a_join_waits() {
    use crate::rallyhere::route;
    use crate::rallyhere::tests_support::request;
    let port = peerparty_core::test_ports::claim(1);
    let lan = start(
        &format!("test:rallyhere:waiting:{}", std::process::id()),
        port,
        "a",
    );
    let world = world_of(&lan, &[]);
    let shared = Mutex::new("rallyhere.test.state", state());
    std::thread::scope(|s| {
        // Nobody answers the search for the code (no pump hands results over): the join
        // waits until its deadline.
        let joining = s.spawn(|| {
            let t = Instant::now();
            (
                route(
                    &world,
                    &shared,
                    &request("POST", "/session/v1/session/ZZZZZ/player/me", &[], "{}"),
                ),
                t.elapsed(),
            )
        });
        wait_until("the join to start", || {
            crate::sys::lock(&JOINING)
                .iter()
                .any(|(p, _)| *p == lan.me())
        });
        let t = Instant::now();
        let login = route(
            &world,
            &shared,
            &request("POST", "/users/v1/login", &[], r#"{"grant_type":"steam"}"#),
        );
        let regions = route(
            &world,
            &shared,
            &request("GET", "/session/v1/regions", &[], ""),
        );
        let quick = t.elapsed();
        assert_eq!(
            (login.status, regions.status),
            (200, 200),
            "{} {}",
            login.body,
            regions.body
        );
        assert!(
            !joining.is_finished(),
            "the join was still waiting when they were answered"
        );
        assert!(quick < Duration::from_millis(500), "answered in {quick:?}");
        let (r, took) = joining.join().unwrap();
        assert_eq!(
            (r.status, code(&r).as_deref()),
            (404, Some("session_not_found"))
        );
        assert!(
            took >= JOIN_WAIT - Duration::from_millis(100),
            "the join waited: {took:?}"
        );
    });
    assert!(
        crate::sys::lock(&shared).platform_name() == "Steam",
        "the sign-in during the join was kept"
    );
}

#[test]
fn a_patch_by_a_copy_that_no_longer_leads_is_not_owner() {
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:rallyhere:owner:{}", std::process::id());
    let (a, b) = (start(&game, port, "a"), start(&game, port, "b"));
    pump(&[&a, &b], "the copies to meet", || {
        a.peers().iter().any(|(p, _)| *p == b.me()) && b.peers().iter().any(|(p, _)| *p == a.me())
    });
    let wa = world_of(&a, &[&b]);
    let mut sa = state();
    let r = req(
        &wa,
        &mut sa,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_party"}"#,
    );
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    b.join_by_id(NS, &id).unwrap();
    pump(&[&a, &b], "the join", || {
        b.lobby(&id).is_some_and(|l| l.members.len() == 2)
    });
    // B is a member that isn't the owner: the LAN takes the edit as a no-op.
    let l = b.lobby(&id).unwrap();
    let r = apply(&b, &id, &l).unwrap_err();
    assert_eq!((r.status, code_of(&r).as_str()), (404, "not_owner"));
}

#[test]
fn what_other_copies_put_in_a_lobby_is_bounded() {
    let big = "x".repeat(100_000);
    let teams: Vec<Json> = (0..40)
        .map(|i| {
            Json::obj(vec![
                ("team_id", Json::int(i)),
                ("max_size", Json::int(1_000_000)),
            ])
        })
        .collect();
    let custom: Vec<(String, Json)> = (0..90)
        .map(|i| {
            (
                format!("{i}{}", "k".repeat(100)),
                Json::str("v".repeat(1100)),
            )
        })
        .collect();
    let mut l = Lobby::new(NS);
    l.id = "i".repeat(500);
    l.attrs = vec![
        attr(K_TYPE, Value::Str(big.clone())),
        attr(K_TEAMS, Value::Str(Json::Arr(teams).to_string())),
        attr(K_SHORT_CODE, Value::Str(big.clone())),
        attr(
            K_BROWSER,
            Value::Str(Json::obj(vec![("custom_data", Json::Obj(custom.clone()))]).to_string()),
        ),
        attr(
            K_INSTANCE,
            Value::Str(
                Json::obj(vec![(
                    "join_params",
                    Json::obj(vec![
                        ("public_conn_str", Json::str("c".repeat(2000))),
                        ("private_conn_str", Json::str("c".repeat(2000))),
                        ("custom_data", Json::Obj(custom)),
                    ]),
                )])
                .to_string(),
            ),
        ),
        attr(K_PLAYERS, Value::Str(big.clone())),
    ];
    l.members = (0..300u16)
        .map(|i| Member {
            id: PeerId([(i % 250) as u8 + 1; 16]),
            attrs: vec![
                attr(M_VERSION, Value::Str(big.clone())),
                attr(
                    M_CLIENT_SETTINGS,
                    Value::Str(
                        Json::obj(vec![
                            ("platform", Json::str(&big)),
                            ("input", Json::str("pad")),
                            ("extra", Json::Arr(vec![Json::Null; 100])),
                        ])
                        .to_string(),
                    ),
                ),
            ],
        })
        .collect();
    let s = Session::from_lobby(&l);
    assert_eq!(s.teams.len(), 16);
    assert!(s.teams.iter().all(|t| t.max_size == MAX_TEAM_SIZE));
    assert_eq!(s.short_code.as_deref().map(str::len), Some(MAX_SHORT_CODE));
    assert!(s.kind.len() <= MAX_TEXT);
    let browser = s.browser.unwrap();
    let cd = browser.get("custom_data").as_obj();
    assert_eq!(cd.len(), MAX_ENTRIES);
    assert!(
        cd.iter()
            .all(|(k, v)| k.len() <= MAX_KEY && v.as_str().is_some_and(|v| v.len() <= MAX_VALUE))
    );
    let jp = s.instance.unwrap();
    let jp = jp.get("join_params");
    assert!(
        jp.get("public_conn_str").as_str().unwrap().len() <= MAX_CONN
            && jp.get("private_conn_str").as_str().unwrap().len() <= MAX_CONN
    );
    assert_eq!(jp.get("custom_data").as_obj().len(), MAX_ENTRIES);
    let j = render(&l);
    let rendered: usize = j
        .get("teams")
        .as_arr()
        .iter()
        .map(|t| t.get("players").as_arr().len())
        .sum();
    assert_eq!(rendered, MAX_PLAYERS);
    let p = &players(&j, 0)[0];
    assert!(p.get("version").as_str().unwrap().len() <= MAX_TEXT);
    assert_eq!(
        p.get("client_settings").as_obj().len(),
        2,
        "known keys only"
    );
    assert!(
        p.get("client_settings")
            .get("platform")
            .as_str()
            .unwrap()
            .len()
            <= MAX_TEXT
    );
    assert!(j.to_string().len() < MAX_ATTR, "{}", j.to_string().len());
    assert_eq!(
        browser_entry(&l).get("player_count").as_i64(),
        Some(MAX_PLAYERS as i64)
    );
}

#[test]
fn omitting_team_id_joins_the_sessions_first_nonzero_team() {
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:rallyhere:firstteam:{}", std::process::id());
    let (a, b) = (start(&game, port, "a"), start(&game, port, "b"));
    pump(&[&a, &b], "the copies to meet", || {
        a.peers().iter().any(|(p, _)| *p == b.me()) && b.peers().iter().any(|(p, _)| *p == a.me())
    });
    let (_pa, _pb) = (Pumped::of(&a), Pumped::of(&b));
    let (wa, wb) = (world_of(&a, &[&b]), world_of(&b, &[&a]));
    let (mut sa, mut sb) = (state(), state());

    // Create a session whose only team has non-zero id 2.
    let r = req(
        &wa,
        &mut sa,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_party"}"#,
    );
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    let mut l = a.lobby(&id).unwrap();
    let mut s = Session::from_lobby(&l);
    s.teams = vec![Team { id: 2, max_size: 4 }];
    l.attrs = s.to_attrs();
    a.update(&id, Some(&l), &[], &[]).unwrap();

    // Joining without `team_id` sends an empty secret and lands on team 2.
    let r = req(
        &wb,
        &mut sb,
        "POST",
        &format!("/session/v1/session/{id}/player/me"),
        "{}",
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json(&r.body).get("team_id").as_i64(), Some(2));
}
