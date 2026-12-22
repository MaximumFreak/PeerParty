use super::notify::messages;
use super::*;

#[test]
fn the_instance_routes_follow_the_api() {
    let port = peerparty_core::test_ports::claim(1);
    let lan = start(
        &format!("test:rallyhere:instance:{}", std::process::id()),
        port,
        "a",
    );
    let world = world_of(&lan, &[]);
    let mut st = state();
    let r = req(
        &world,
        &mut st,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_match"}"#,
    );
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/session/v1/session/{id}/instance");
    let err = |r: &Reply| {
        (
            r.status,
            json(&r.body).get("error_code").as_str().map(str::to_string),
        )
    };

    // None yet.
    assert_eq!(
        err(&req(&world, &mut st, "GET", &path, "")),
        (404, Some("session_instance_not_found".into()))
    );
    assert_eq!(
        err(&req(&world, &mut st, "DELETE", &path, "")),
        (404, Some("instance_not_found".into()))
    );
    assert_eq!(
        err(&req(
            &world,
            &mut st,
            "PATCH",
            &path,
            r#"{"join_status":"pending"}"#
        )),
        (404, Some("session_instance_not_found".into()))
    );
    assert_eq!(
        err(&req(
            &world,
            &mut st,
            "POST",
            &format!("{path}/health"),
            r#"{"instance_health":"healthy"}"#
        )),
        (404, Some("session_instance_not_found".into()))
    );
    assert_eq!(
        err(&req(
            &world,
            &mut st,
            "POST",
            "/session/v1/session/nope/instance",
            "{}"
        )),
        (404, Some("session_not_found".into()))
    );

    // POST: the caller hosts, requested, health unknown, no version or match yet.
    let r = req(
        &world,
        &mut st,
        "POST",
        &path,
        r#"{"instance_id":"inst-1","host_type":"player","host_player_uuid":"someone-else","instance_startup_params":{"map":"m1","mode":"duel","misc_params":{"a":"b"},"ignored":1}}"#,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let i = json(&r.body);
    assert_eq!(i.get("instance_id").as_str(), Some("inst-1"));
    assert_eq!(i.get("host_type").as_str(), Some("player"));
    assert_eq!(
        i.get("host_player_uuid").as_str(),
        Some(player_uuid(lan.me()).as_str())
    );
    assert_eq!(i.get("host_player_id").as_i64(), Some(player_id(lan.me())));
    assert_eq!(
        (
            i.get("join_status").as_str(),
            i.get("instance_health").as_str()
        ),
        (Some("requested"), Some("unknown"))
    );
    assert_eq!(
        i.get("instance_startup_params").get("map").as_str(),
        Some("m1")
    );
    assert_eq!(
        i.get("instance_startup_params")
            .get("misc_params")
            .get("a")
            .as_str(),
        Some("b")
    );
    assert!(i.get("instance_startup_params").get("ignored").is_null());
    assert!(
        i.get("version").is_null() && i.get("match_id").is_null() && i.get("join_params").is_null()
    );
    assert!(!i.get("created").as_str().unwrap_or_default().is_empty());
    // A POST without anything: a fresh id and the defaults.
    let again = json(&req(&world, &mut st, "POST", &path, "{}").body);
    assert_ne!(again.get("instance_id").as_str(), Some("inst-1"));
    assert_eq!(again.get("host_type").as_str(), Some("player"));
    assert!(again.get("instance_startup_params").is_null());
    assert_eq!(
        messages(&lan),
        ["session_instance_updated", "session_instance_updated"]
    );

    // PATCH: pending, then joinable with join params; version and match id appear once set.
    let r = req(
        &world,
        &mut st,
        "PATCH",
        &path,
        r#"{"join_status":"pending"}"#,
    );
    assert_eq!(json(&r.body).get("join_status").as_str(), Some("pending"));
    let r = req(
        &world,
        &mut st,
        "PATCH",
        &path,
        r#"{"join_status":"joinable","version":"1.2","match_id":"m-9","join_params":{"public_conn_str":"0.0.0.0:7777","private_conn_str":"unreal://EOS:ab:G:1","custom_data":{"k":"v"}}}"#,
    );
    let i = json(&r.body);
    assert_eq!(
        (
            i.get("join_status").as_str(),
            i.get("version").as_str(),
            i.get("match_id").as_str()
        ),
        (Some("joinable"), Some("1.2"), Some("m-9"))
    );
    // A later PATCH merges: the other string and custom data keys stay.
    let r = req(
        &world,
        &mut st,
        "PATCH",
        &path,
        r#"{"join_params":{"public_conn_str":"127.0.0.1:7778","custom_data":{"k2":"v2"}}}"#,
    );
    let p = json(&r.body);
    let p = p.get("join_params");
    assert_eq!(
        (
            p.get("public_conn_str").as_str(),
            p.get("private_conn_str").as_str()
        ),
        (Some("127.0.0.1:7778"), Some("unreal://EOS:ab:G:1"))
    );
    assert_eq!(
        (
            p.get("custom_data").get("k").as_str(),
            p.get("custom_data").get("k2").as_str()
        ),
        (Some("v"), Some("v2"))
    );
    assert_eq!(messages(&lan).len(), 5);

    // GET (and the session's own) show it; the host reads its own strings as written.
    let g = req(&world, &mut st, "GET", &path, "");
    assert_eq!(g.status, 200);
    assert_eq!(
        json(&g.body)
            .get("join_params")
            .get("public_conn_str")
            .as_str(),
        Some("127.0.0.1:7778")
    );
    assert_eq!(req(&world, &mut st, "GET", &path, "").etag, g.etag);
    let s = req(
        &world,
        &mut st,
        "GET",
        &format!("/session/v1/session/{id}"),
        "",
    );
    assert_eq!(
        json(&s.body).get("instance").get("instance_id").as_str(),
        json(&g.body).get("instance_id").as_str()
    );

    // Health: answered, kept, and not told.
    let told_before = messages(&lan).len();
    let h = req(
        &world,
        &mut st,
        "POST",
        &format!("{path}/health"),
        &format!(
            r#"{{"instance_id":"{}","instance_health":"healthy"}}"#,
            json(&g.body).get("instance_id").as_str().unwrap()
        ),
    );
    assert_eq!(
        (
            h.status,
            json(&h.body).get("updated_instance_health").as_str()
        ),
        (200, Some("healthy"))
    );
    assert_eq!(
        json(&req(&world, &mut st, "GET", &path, "").body)
            .get("instance_health")
            .as_str(),
        Some("healthy")
    );
    assert_eq!(
        err(&req(
            &world,
            &mut st,
            "POST",
            &format!("{path}/health"),
            r#"{"instance_id":"other","instance_health":"healthy"}"#
        )),
        (404, Some("session_instance_not_found".into()))
    );
    assert_eq!(
        req(&world, &mut st, "POST", &format!("{path}/health"), "{}").status,
        400
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(messages(&lan).len(), told_before, "{:?}", messages(&lan));

    // An instance too large for a lobby attribute is refused, and the old one stays.
    let big = |p: &str| {
        (0..64)
            .map(|i| format!(r#""{p}{i:0>58}":"{}""#, "x".repeat(1024)))
            .collect::<Vec<_>>()
            .join(",")
    };
    let huge = req(
        &world,
        &mut st,
        "POST",
        &path,
        &[
            "{\"instance_startup_params\":{\"misc_params\":{",
            &big("m"),
            "}}}",
        ]
        .concat(),
    );
    assert_eq!(huge.status, 200, "one big map still fits");
    let before = json(&req(&world, &mut st, "GET", &path, "").body)
        .get("instance_id")
        .as_str()
        .unwrap()
        .to_string();
    let r = req(
        &world,
        &mut st,
        "PATCH",
        &path,
        &["{\"join_params\":{\"custom_data\":{", &big("c"), "}}}"].concat(),
    );
    assert_eq!(
        err(&r),
        (413, Some("payload_too_large".into())),
        "{}",
        r.body
    );
    let kept = json(&req(&world, &mut st, "GET", &path, "").body);
    assert_eq!(kept.get("instance_id").as_str(), Some(before.as_str()));
    assert!(
        kept.get("join_params").is_null(),
        "the refused patch changed nothing"
    );
    let told_before = messages(&lan).len();

    // DELETE: gone, and told.
    assert_eq!(req(&world, &mut st, "DELETE", &path, "").status, 204);
    assert_eq!(
        err(&req(&world, &mut st, "GET", &path, "")),
        (404, Some("session_instance_not_found".into()))
    );
    assert_eq!(
        err(&req(&world, &mut st, "DELETE", &path, "")),
        (404, Some("instance_not_found".into()))
    );
    assert_eq!(messages(&lan).len(), told_before + 1);
    assert!(
        json(
            &req(
                &world,
                &mut st,
                "GET",
                &format!("/session/v1/session/{id}"),
                ""
            )
            .body
        )
        .get("instance")
        .is_null()
    );
}

/// A public session's players read a lobby value of core's cap at most: while the copy
/// plays public sessions, an instance that long is refused instead of reaching joiners as
/// none; a usual one is stored, and on the LAN alone the long one still is.
#[test]
fn an_instance_too_long_for_a_public_session_is_refused_there() {
    struct Public;
    impl Drop for Public {
        fn drop(&mut self) {
            crate::rallyhere::instance::TEST_PUBLIC.with(|p| p.set(false));
        }
    }
    let port = peerparty_core::test_ports::claim(1);
    let lan = start(
        &format!("test:rallyhere:public-instance:{}", std::process::id()),
        port,
        "a",
    );
    let world = world_of(&lan, &[]);
    let mut st = state();
    let r = req(
        &world,
        &mut st,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_match"}"#,
    );
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/session/v1/session/{id}/instance");
    let err = |r: &Reply| {
        (
            r.status,
            json(&r.body).get("error_code").as_str().map(str::to_string),
            json(&r.body).get("auth_success").as_bool(),
        )
    };
    // Values are capped at MAX_VALUE each, so a map of them reaches past the public cap.
    let n = peerparty_core::PUBLIC_VALUE_BYTES_LONG / MAX_VALUE + 2;
    let many = |c: &str| {
        (0..n)
            .map(|i| format!(r#""k{i}":"{}""#, c.repeat(MAX_VALUE)))
            .collect::<Vec<_>>()
            .join(",")
    };
    let long = format!(
        r#"{{"instance_startup_params":{{"map":"m","misc_params":{{{}}}}}}}"#,
        many("x")
    );

    let _public = Public;
    crate::rallyhere::instance::TEST_PUBLIC.with(|p| p.set(true));
    // Too long for a stranger: refused with the API's envelope, and nothing stored.
    assert_eq!(
        err(&req(&world, &mut st, "POST", &path, &long)),
        (413, Some("payload_too_large".into()), Some(true))
    );
    assert_eq!(
        req(&world, &mut st, "GET", &path, "").status,
        404,
        "no instance a joiner would read as none"
    );
    // A usual instance is stored, patched and read back whole.
    assert_eq!(
        req(
            &world,
            &mut st,
            "POST",
            &path,
            r#"{"instance_startup_params":{"map":"m","mode":"x","misc_params":"?listen"}}"#
        )
        .status,
        200
    );
    let r = req(
        &world,
        &mut st,
        "PATCH",
        &path,
        r#"{"join_status":"joinable","join_params":{"public_conn_str":"0.0.0.0:7777","custom_data":{"rh.SessionSecurityToken":"0123456789abcdef0123456789abcdef"}}}"#,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        Session::from_lobby(&lan.lobby(&id).unwrap())
            .instance
            .is_some()
    );
    // A PATCH that would make it too long is refused and changes nothing.
    let grow = format!(r#"{{"join_params":{{"custom_data":{{{}}}}}}}"#, many("y"));
    assert_eq!(
        err(&req(&world, &mut st, "PATCH", &path, &grow)),
        (413, Some("payload_too_large".into()), Some(true))
    );
    let kept = json(&req(&world, &mut st, "GET", &path, "").body);
    assert_eq!(kept.get("join_status").as_str(), Some("joinable"));
    assert!(
        kept.get("join_params")
            .get("custom_data")
            .get("k0")
            .is_null()
    );

    // On the LAN alone, the long one is stored as before.
    crate::rallyhere::instance::TEST_PUBLIC.with(|p| p.set(false));
    assert_eq!(req(&world, &mut st, "POST", &path, &long).status, 200);
    let i = json(&req(&world, &mut st, "GET", &path, "").body);
    assert_eq!(
        i.get("instance_startup_params")
            .get("misc_params")
            .as_obj()
            .len(),
        n
    );
}

#[test]
fn the_title_defaults_complete_the_instance_on_every_route() {
    let d = crate::rallyhere::config::instance_value(
        &Json::parse(
            r#"{"instance_startup_params": {"map": "", "mode": "", "misc_params": ""},
            "join_params": {"custom_data": {}, "private_conn_str": "", "public_conn_str": ""}}"#,
        )
        .unwrap(),
    )
    .unwrap();
    crate::rallyhere::instance::TEST_DEFAULTS.with(|t| *t.borrow_mut() = Some(d));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            crate::rallyhere::instance::TEST_DEFAULTS.with(|t| *t.borrow_mut() = None);
        }
    }
    let _reset = Reset;
    let port = peerparty_core::test_ports::claim(1);
    let lan = start(
        &format!("test:rallyhere:instdefaults:{}", std::process::id()),
        port,
        "a",
    );
    let world = world_of(&lan, &[]);
    let mut st = state();
    let r = req(
        &world,
        &mut st,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_match"}"#,
    );
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/session/v1/session/{id}/instance");
    let startup = r#"{"map":"/Game/Maps/X","misc_params":"","mode":""}"#;
    let join_empty = r#"{"custom_data":{},"private_conn_str":"","public_conn_str":""}"#;
    let sorted = |j: &Json| {
        let mut v: Vec<String> = j.as_obj().iter().map(|(k, x)| format!("{k}={x}")).collect();
        v.sort();
        v
    };
    let expect = |j: &Json, s: &str| assert_eq!(sorted(j), sorted(&json(s)), "{j}");

    let r = req(
        &world,
        &mut st,
        "POST",
        &path,
        r#"{"instance_startup_params":{"map":"/Game/Maps/X","misc_params":""},"host_type":"player"}"#,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let i = json(&r.body);
    expect(i.get("instance_startup_params"), startup);
    expect(i.get("join_params"), join_empty);

    let r = req(
        &world,
        &mut st,
        "PATCH",
        &path,
        r#"{"join_status":"pending","version":"1.0"}"#,
    );
    let i = json(&r.body);
    expect(i.get("instance_startup_params"), startup);
    expect(i.get("join_params"), join_empty);

    // Once joinable the game's strings and custom data win over the defaults.
    let r = req(
        &world,
        &mut st,
        "PATCH",
        &path,
        r#"{"join_status":"joinable","join_params":{"public_conn_str":"127.0.0.1:7777","custom_data":{"k":"v"}}}"#,
    );
    let p = json(&r.body);
    assert_eq!(
        p.get("join_params").get("public_conn_str").as_str(),
        Some("127.0.0.1:7777")
    );
    assert_eq!(
        p.get("join_params").get("private_conn_str").as_str(),
        Some("")
    );
    assert_eq!(
        p.get("join_params").get("custom_data").get("k").as_str(),
        Some("v")
    );

    let g = json(&req(&world, &mut st, "GET", &path, "").body);
    expect(g.get("instance_startup_params"), startup);
    assert_eq!(
        g.get("join_params").get("private_conn_str").as_str(),
        Some("")
    );
    let s = json(
        &req(
            &world,
            &mut st,
            "GET",
            &format!("/session/v1/session/{id}"),
            "",
        )
        .body,
    );
    expect(s.get("instance").get("instance_startup_params"), startup);
    assert_eq!(
        s.get("instance")
            .get("join_params")
            .get("public_conn_str")
            .as_str(),
        Some("127.0.0.1:7777")
    );

    // A new instance with nothing sent: the defaults alone, and nothing stored for them.
    assert_eq!(req(&world, &mut st, "POST", &path, "{}").status, 200);
    let g = json(&req(&world, &mut st, "GET", &path, "").body);
    expect(
        g.get("instance_startup_params"),
        r#"{"map":"","mode":"","misc_params":""}"#,
    );
    let l = find(&lan, &id).unwrap();
    assert!(
        Session::from_lobby(&l)
            .instance
            .unwrap()
            .get("instance_startup_params")
            .is_null(),
        "defaults belong to the config, not the lobby"
    );
}
