use super::super::routes::*;
use super::*;

#[test]
fn short_codes_are_five_of_a_to_z_and_digits_and_never_taken_ones() {
    for _ in 0..200 {
        let c = new_code(&[]).unwrap();
        assert!(
            c.len() == CODE_LEN
                && c.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
            "{c}"
        );
    }
    // Every code but one taken (any case): the free one is found, or none.
    let taken: Vec<String> = CODE_ALPHABET
        .iter()
        .map(|b| format!("{0}{0}{0}{0}{0}", *b as char))
        .collect();
    assert!(new_code(&taken).is_some());
    assert!(
        is_uuid("0b2c5e9a-1111-4222-8333-444455556666")
            && is_uuid("0B2C5E9A-1111-4222-8333-444455556666")
    );
    assert!(!is_uuid("QX7K2") && !is_uuid("0b2c5e9a-1111-4222-8333-44445555666g") && !is_uuid(""));
    // The code a lobby carries is cut to 8 and found in any case.
    let mut l = lobby(&session(), vec![member(A, PlayerFields::default())]);
    l.attrs
        .push(attr(K_SHORT_CODE, Value::Str("ABCDEFGHIJKL".into())));
    assert_eq!(code_attr(&l.attrs).as_deref(), Some("ABCDEFGH"));
}

#[test]
fn a_join_is_checked_for_team_room_and_joinability() {
    let mut s = session();
    let mut on_team_one = PlayerFields {
        team: Some(1),
        ..Default::default()
    };
    let l = lobby(
        &s,
        vec![
            member(
                A,
                PlayerFields {
                    team: Some(0),
                    ..Default::default()
                },
            ),
            member(B, on_team_one.clone()),
        ],
    );
    assert_eq!(join_check(&l, C, "0"), None);
    assert_eq!(join_check(&l, C, ""), None, "no team asked: the first");
    assert_eq!(
        join_check(&l, C, "7"),
        Some(JoinResult::WrongSecret),
        "a team the session lacks"
    );
    assert_eq!(join_check(&l, C, "x"), Some(JoinResult::WrongSecret));
    assert_eq!(join_check(&l, C, "1"), None, "team 1 holds 2, one is on it");
    let l2 = lobby(
        &s,
        vec![
            member(
                A,
                PlayerFields {
                    team: Some(0),
                    ..Default::default()
                },
            ),
            member(B, on_team_one.clone()),
            member(D, on_team_one.clone()),
        ],
    );
    assert_eq!(join_check(&l2, C, "1"), Some(JoinResult::Full));
    assert_eq!(
        join_check(&l2, D, "1"),
        None,
        "a member asking again isn't counted against itself"
    );
    on_team_one.team = Some(0);
    s.joinability = Joinability::default();
    assert_eq!(
        join_check(&lobby(&s, vec![]), C, "0"),
        Some(JoinResult::NotAllowed)
    );
}

#[test]
fn a_refused_join_answers_the_error_of_the_api() {
    for (r, status, code) in [
        (JoinResult::Full, 400, "session_full"),
        (JoinResult::WrongSecret, 400, "team_not_found"),
        (JoinResult::NotAllowed, 400, "session_not_joinable"),
        (JoinResult::NotFound, 404, "session_not_found"),
        (JoinResult::TimedOut, 404, "session_not_found"),
    ] {
        let e = join_error(r);
        assert_eq!((e.status, code_of(&e).as_str()), (status, code));
        if status == 400 {
            assert_eq!(
                json(&e.body).get("desc").as_str(),
                Some("Join rejected by host")
            );
        }
    }
}

pub(super) fn code_of(r: &Reply) -> String {
    code(r).unwrap_or_default()
}

#[test]
fn sessions_group_by_type_and_the_small_routes_answer() {
    let g = group_by_type(vec![
        ("a".into(), "1".into()),
        ("b".into(), "2".into()),
        ("a".into(), "3".into()),
    ]);
    assert_eq!(
        g.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(
        g[0].1.to_string(),
        r#"{"type":"a","session_ids":["1","3"]}"#
    );
    let world = test_world(A, "me", &[]);
    let mut st = state();
    let r = req(&world, &mut st, "GET", "/session/v1/regions", "");
    assert_eq!(
        r.body,
        r#"{"regions":[{"region_id":"1","sort_order":1,"custom_only":false,"description":"PeerParty"}],"cursor":0}"#
    );
    // Harvested regions (harvest.rs) are what the route serves instead.
    let mut harvested = state();
    harvested.regions = crate::rallyhere::config::regions_value(
        &Json::parse(r#"[{"region_id":"eu","sort_order":2},{"region_id":"us"}]"#).unwrap(),
    )
    .unwrap();
    let r = req(&world, &mut harvested, "GET", "/session/v1/regions", "");
    assert_eq!(
        r.body,
        r#"{"regions":[{"region_id":"eu","sort_order":2},{"region_id":"us"}],"cursor":0}"#
    );
    let q = req(
        &world,
        &mut st,
        "GET",
        "/session/v2/queues?cursor=0&page_size=10",
        "",
    );
    assert_eq!((q.status, q.body.as_str()), (200, r#"{"queues":[]}"#));
    let again = call_with(
        &world,
        &mut st,
        "GET",
        "/session/v2/queues",
        &[("If-None-Match", q.etag.as_deref().unwrap())],
        "",
    );
    assert_eq!((again.status, again.body.as_str()), (304, ""));
    let a = req(
        &world,
        &mut st,
        "POST",
        "/session/v1/audit",
        r#"{"event_name":"x","session_id":"y"}"#,
    );
    assert_eq!((a.status, a.body.as_str()), (200, ""));
    let h = req(
        &world,
        &mut st,
        "GET",
        "/session/v1/instance/health/config",
        "",
    );
    assert_eq!(
        h.body,
        r#"{"cadence_seconds":10,"unhealthy_health_check_percentage":0.5,"missed_checks_before_unknown":3}"#
    );
    // No LAN: the routes that need one say so; another action is a 400.
    assert_eq!(
        req(
            &world,
            &mut st,
            "POST",
            "/session/v1/session/abc/player/me",
            "{}"
        )
        .status,
        503
    );
    assert_eq!(
        req(&world, &mut st, "GET", "/session/v1/browser", "").status,
        503
    );
    let bad = req(
        &world,
        &mut st,
        "POST",
        "/session/v1/session/abc:explode",
        "",
    );
    assert_eq!(
        (bad.status, code_of(&bad).as_str()),
        (400, "session_action_error")
    );
    assert_eq!(
        json(&bad.body).get("desc").as_str(),
        Some("Session action \"explode\" not supported.")
    );
}

#[test]
fn one_copy_browses_its_sessions_by_type_region_and_page() {
    let port = peerparty_core::test_ports::claim(1);
    let lan = start(
        &format!("test:rallyhere:browse:{}", std::process::id()),
        port,
        "a",
    );
    let _pump = Pumped::of(&lan);
    let world = world_of(&lan, &[]);
    let mut st = state();
    let mut ids = Vec::new();
    for (kind, region) in [
        ("example_match", "eu"),
        ("example_party", "eu"),
        ("example_party", "us"),
    ] {
        // One session of a type per player: a second type is made by another type.
        let r = req(
            &world,
            &mut st,
            "POST",
            "/session/v1/session",
            &format!(r#"{{"session_type":"{kind}","region_id":"{region}"}}"#),
        );
        let id = json(&r.body)
            .get("session_id")
            .as_str()
            .unwrap()
            .to_string();
        if ids.len() == 2 {
            req(
                &world,
                &mut st,
                "DELETE",
                &format!("/session/v1/session/{}/player/me", ids[1]),
                "",
            );
            let r = req(
                &world,
                &mut st,
                "POST",
                "/session/v1/session",
                &format!(r#"{{"session_type":"{kind}","region_id":"{region}"}}"#),
            );
            ids.push(
                json(&r.body)
                    .get("session_id")
                    .as_str()
                    .unwrap()
                    .to_string(),
            );
        } else {
            ids.push(id);
        }
    }
    // None is in the browser yet.
    let none = json(&req(&world, &mut st, "GET", "/session/v1/browser", "").body);
    assert_eq!(none.get("browser_sessions").as_arr().len(), 0);
    // A leader puts two in: POST replaces, PATCH merges.
    let r = req(
        &world,
        &mut st,
        "POST",
        &format!("/session/v1/session/{}/browser", ids[0]),
        r#"{"custom_data":{"map":"m1","n":5,"deep":{"x":1}},"created_timestamp":"2025-01-02T03:04:05Z"}"#,
    );
    assert_eq!(
        r.body,
        r#"{"custom_data":{"map":"m1","n":"5"},"created_timestamp":"2025-01-02T03:04:05Z"}"#,
        "scalars as text, objects dropped"
    );
    let r = req(
        &world,
        &mut st,
        "PATCH",
        &format!("/session/v1/session/{}/browser", ids[0]),
        r#"{"custom_data":{"map":"m2","mode":"x"}}"#,
    );
    assert_eq!(
        r.body,
        r#"{"custom_data":{"map":"m2","n":"5","mode":"x"},"created_timestamp":"2025-01-02T03:04:05Z"}"#
    );
    let r = req(
        &world,
        &mut st,
        "POST",
        &format!("/session/v1/session/{}/browser", ids[2]),
        "{}",
    );
    assert_eq!(json(&r.body).get("custom_data").as_obj().len(), 0);
    assert!(
        json(&r.body)
            .get("created_timestamp")
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );
    assert_eq!(
        req(
            &world,
            &mut st,
            "POST",
            "/session/v1/session/00000000-0000-4000-8000-000000000000/browser",
            "{}"
        )
        .status,
        404
    );

    // Only sessions with an instance are listed.
    assert_eq!(
        json(&req(&world, &mut st, "GET", "/session/v1/browser", "").body)
            .get("browser_sessions")
            .as_arr()
            .len(),
        0
    );
    for i in [0, 2] {
        assert_eq!(
            req(
                &world,
                &mut st,
                "POST",
                &format!("/session/v1/session/{}/instance", ids[i]),
                "{}"
            )
            .status,
            200
        );
    }
    let mut list = |q: &str| {
        json(
            &req(
                &world,
                &mut st,
                "GET",
                &format!("/session/v1/browser{q}"),
                "",
            )
            .body,
        )
    };
    let all = list("");
    assert_eq!(all.get("cursor").as_i64(), Some(0));
    assert_eq!(all.get("browser_sessions").as_arr().len(), 2);
    let e = all
        .get("browser_sessions")
        .as_arr()
        .iter()
        .find(|e| e.get("session_id").as_str() == Some(ids[0].as_str()))
        .unwrap()
        .clone();
    assert_eq!(e.get("instance_health").as_str(), Some("unknown"));
    assert_eq!(
        (
            e.get("player_count").as_i64(),
            e.get("max_player_count").as_i64()
        ),
        (Some(1), Some(6))
    );
    assert_eq!(e.get("custom_data").get("map").as_str(), Some("m2"));
    assert_eq!(
        list("?session_type=example_match")
            .get("browser_sessions")
            .as_arr()
            .len(),
        1
    );
    assert_eq!(
        list("?session_type=example_party&region_id=us")
            .get("browser_sessions")
            .as_arr()
            .len(),
        1
    );
    assert_eq!(
        list("?session_type=example_party&region_id=eu")
            .get("browser_sessions")
            .as_arr()
            .len(),
        0
    );
    // The page size is 1..=50, the cursor is echoed and skips.
    assert_eq!(
        list("?page_size=1").get("browser_sessions").as_arr().len(),
        1
    );
    assert_eq!(
        list("?page_size=0").get("browser_sessions").as_arr().len(),
        1
    );
    assert_eq!(
        list("?page_size=-4").get("browser_sessions").as_arr().len(),
        1
    );
    assert_eq!(
        list("?page_size=999")
            .get("browser_sessions")
            .as_arr()
            .len(),
        2
    );
    assert_eq!(
        list("?page_size=x").get("browser_sessions").as_arr().len(),
        2
    );
    let second = list("?page_size=1&cursor=1");
    assert_eq!(
        (
            second.get("cursor").as_i64(),
            second.get("browser_sessions").as_arr().len()
        ),
        (Some(1), 1)
    );
    assert_eq!(list("?cursor=9").get("browser_sessions").as_arr().len(), 0);
}

#[test]
fn two_copies_join_by_id_and_short_code_and_are_refused_with_the_apis_errors() {
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:rallyhere:join:{}", std::process::id());
    let (a, b) = (start(&game, port, "a"), start(&game, port, "b"));
    pump(&[&a, &b], "the copies to meet", || {
        a.peers().iter().any(|(p, _)| *p == b.me()) && b.peers().iter().any(|(p, _)| *p == a.me())
    });
    let (_pa, _pb) = (Pumped::of(&a), Pumped::of(&b));
    let (wa, wb) = (world_of(&a, &[&b]), world_of(&b, &[&a]));
    let (mut sa, mut sb) = (state(), state());

    let r = req(
        &wa,
        &mut sa,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_match","client_settings":{"platform":"Steam","input":"gamepad"}}"#,
    );
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    // A short code, only by the leader.
    let denied = req(
        &wb,
        &mut sb,
        "POST",
        &format!("/session/v1/session/{id}:generate-short-code"),
        "",
    );
    assert_eq!(denied.status, 404);
    let g = req(
        &wa,
        &mut sa,
        "POST",
        &format!("/session/v1/session/{id}:generate-short-code"),
        "",
    );
    assert_eq!(g.status, 200, "{}", g.body);
    let short_code = json(&g.body)
        .get("short_code")
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(short_code.len(), 5);
    assert_eq!(
        json(
            &req(
                &wa,
                &mut sa,
                "GET",
                &format!("/session/v1/session/{}", short_code.to_lowercase()),
                ""
            )
            .body
        )
        .get("short_code")
        .as_str(),
        Some(short_code.as_str())
    );

    // Unknown team and unknown session.
    let r = req(
        &wb,
        &mut sb,
        "POST",
        &format!("/session/v1/session/{id}/player/me"),
        r#"{"team_id":9}"#,
    );
    assert_eq!((r.status, code_of(&r).as_str()), (400, "team_not_found"));
    assert!(
        b.lobby(&id).is_none(),
        "a refused join leaves nothing behind"
    );
    let r = req(
        &wb,
        &mut sb,
        "POST",
        "/session/v1/session/00000000-0000-4000-8000-000000000000/player/me",
        "{}",
    );
    assert_eq!((r.status, code_of(&r).as_str()), (404, "session_not_found"));
    let r = req(
        &wb,
        &mut sb,
        "POST",
        "/session/v1/session/ZZZZZ/player/me",
        "{}",
    );
    assert_eq!((r.status, code_of(&r).as_str()), (404, "session_not_found"));

    // B joins by code, in team 1.
    let uuid_b = player_uuid(b.me());
    let r = req(
        &wb,
        &mut sb,
        "POST",
        &format!(
            "/session/v1/session/{}/player/me",
            short_code.to_lowercase()
        ),
        r#"{"client_version":"2.0","team_id":1}"#,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.body,
        format!(r#"{{"player_uuid":"{uuid_b}","status":"member","team_id":1}}"#)
    );
    wait_until("the join to reach both copies", || {
        let seen = |l: Option<Lobby>| {
            l.is_some_and(|l| {
                l.members.len() == 2
                    && l.members
                        .iter()
                        .any(|m| m.id == b.me() && !m.attrs.is_empty())
            })
        };
        seen(a.lobby(&id)) && seen(b.lobby(&id))
    });
    let j = json(
        &req(
            &wa,
            &mut sa,
            "GET",
            &format!("/session/v1/session/{id}"),
            "",
        )
        .body,
    );
    let on_one = players(&j, 1);
    assert_eq!(
        (
            on_one.len(),
            on_one[0].get("player_uuid").as_str(),
            on_one[0].get("status").as_str(),
            on_one[0].get("version").as_str()
        ),
        (1, Some(uuid_b.as_str()), Some("member"), Some("2.0"))
    );
    assert!(
        on_one[0]
            .get("client_settings")
            .get("platform")
            .as_str()
            .is_some(),
        "the platform scouts list a joiner too"
    );
    let r = req(
        &wb,
        &mut sb,
        "POST",
        &format!("/session/v1/session/{id}/player/me"),
        "{}",
    );
    assert_eq!(
        (r.status, code_of(&r).as_str()),
        (400, "already_in_session")
    );
    // me/session on B.
    let mine = json(&req(&wb, &mut sb, "GET", "/session/v1/player/me/session", "").body);
    assert_eq!(
        mine.get("sessions")
            .get("example_match")
            .get("session_ids")
            .as_arr(),
        [Json::str(&id)]
    );

    // What the leader sets for B goes when B leaves, and a rejoin starts from B's own.
    let body = format!(
        r#"{{"teams":[{{"team_id":1,"players":[{{"player_uuid":"{uuid_b}","version":"leader-says"}}]}}]}}"#
    );
    let r = req(
        &wa,
        &mut sa,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        &body,
    );
    assert_eq!(
        players(&json(&r.body), 1)[0].get("version").as_str(),
        Some("leader-says")
    );
    assert_eq!(
        req(
            &wb,
            &mut sb,
            "DELETE",
            &format!("/session/v1/session/{id}/player/me"),
            ""
        )
        .status,
        204
    );
    wait_until("the override to go with B", || {
        a.lobby(&id)
            .is_some_and(|l| l.members.len() == 1 && Session::from_lobby(&l).overrides.is_empty())
    });
    let r = req(
        &wb,
        &mut sb,
        "POST",
        &format!("/session/v1/session/{id}/player/me"),
        r#"{"client_version":"2.1","team_id":0}"#,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    wait_until("B's own fields", || {
        a.lobby(&id).is_some_and(|l| {
            l.members.len() == 2
                && l.members
                    .iter()
                    .any(|m| player_uuid(m.id) == uuid_b && !m.attrs.is_empty())
        })
    });
    let j = json(
        &req(
            &wa,
            &mut sa,
            "GET",
            &format!("/session/v1/session/{id}"),
            "",
        )
        .body,
    );
    let b_json = players(&j, 0)
        .into_iter()
        .find(|p| p.get("player_uuid").as_str() == Some(uuid_b.as_str()))
        .unwrap();
    assert_eq!(b_json.get("version").as_str(), Some("2.1"));

    // A full team: team 0 shrunk to 1 holds the leader, B is refused. B leaves first.
    assert_eq!(
        req(
            &wb,
            &mut sb,
            "DELETE",
            &format!("/session/v1/session/{id}/player/me"),
            ""
        )
        .status,
        204
    );
    wait_until("B gone", || {
        a.lobby(&id).is_some_and(|l| l.members.len() == 1)
    });
    let r = req(
        &wa,
        &mut sa,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        r#"{"teams":[{"team_id":0,"max_size":1}]}"#,
    );
    assert_eq!(r.status, 200);
    let r = req(
        &wb,
        &mut sb,
        "POST",
        &format!("/session/v1/session/{id}/player/me"),
        r#"{"team_id":0}"#,
    );
    assert_eq!(
        (r.status, code_of(&r).as_str()),
        (400, "session_full"),
        "{}",
        r.body
    );
    // A closed session isn't joined.
    let r = req(
        &wa,
        &mut sa,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        r#"{"joinable":false}"#,
    );
    assert_eq!(r.status, 200);
    let r = req(
        &wb,
        &mut sb,
        "POST",
        &format!("/session/v1/session/{id}/player/me"),
        r#"{"team_id":1}"#,
    );
    assert!(
        matches!(
            (r.status, code_of(&r).as_str()),
            (400, "session_not_joinable") | (404, "session_not_found")
        ),
        "{} {}",
        r.status,
        r.body
    );

    // Another edit by a copy that no longer leads is refused after the update, not
    // answered as made.
    let l = a.lobby(&id).unwrap();
    assert!(apply(&b, &id, &l).is_err(), "B isn't in it: not found");
    assert!(apply(&a, &id, &l).is_ok());
}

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
