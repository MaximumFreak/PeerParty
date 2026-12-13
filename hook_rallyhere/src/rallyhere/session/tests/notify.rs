#[allow(unused_imports)]
use super::*;
use crate::rallyhere::notify;

// ---- Notifications ----

#[test]
fn each_change_gives_its_notification() {
    use notify::{
        BROWSER_UPDATED, INSTANCE_UPDATED, PLAYER_ADDED, PLAYER_REMOVED, SESSION_UPDATED,
    };
    let s = session();
    let own = |v: &str| PlayerFields {
        team: Some(0),
        version: Some(v.into()),
        ..Default::default()
    };
    let base = lobby(&s, vec![member(A, own("1")), member(B, own("2"))]);
    let edited = |f: &dyn Fn(&mut Session)| {
        let mut s = s.clone();
        f(&mut s);
        let mut l = base.clone();
        l.attrs = s.to_attrs();
        l
    };
    assert!(
        changes(&base, &base).is_empty(),
        "no change, nothing to tell"
    );
    // What a PATCH changes, a short code, a platform session, what the leader sets for a player.
    let edits: [&dyn Fn(&mut Session); 7] = [
        &|s| s.region = "2".into(),
        &|s| s.joinability.open = true,
        &|s| s.joinability = Joinability::default(),
        &|s| s.teams[1].max_size = 3,
        &|s| s.platform_session = Some(json(r#"[{"platform":"Steam"}]"#)),
        &|s| s.short_code = Some("AB12C".into()),
        &|s| {
            s.overrides = vec![(
                player_uuid(B),
                PlayerFields {
                    version: Some("9".into()),
                    ..Default::default()
                },
            )]
        },
    ];
    for (i, e) in edits.iter().enumerate() {
        assert_eq!(changes(&base, &edited(e)), [SESSION_UPDATED], "edit {i}");
    }
    // A member's own fields.
    let mut l = base.clone();
    l.members[1] = member(B, own("3"));
    assert_eq!(changes(&base, &l), [SESSION_UPDATED]);
    // The instance and the browser info have their own.
    assert_eq!(
        changes(
            &base,
            &edited(&|s| s.instance = Some(json(r#"{"instance_id":"i1","join_status":"pending"}"#)))
        ),
        [INSTANCE_UPDATED]
    );
    assert_eq!(
        changes(
            &base,
            &edited(&|s| s.browser = Some(json(
                r#"{"custom_data":{"map":"x"},"created_timestamp":"t"}"#
            )))
        ),
        [BROWSER_UPDATED]
    );
    // A join; the joiner's own fields arrive just after it: part of the join.
    let mut joined = base.clone();
    joined.members.push(Member {
        id: C,
        attrs: Vec::new(),
    });
    assert_eq!(changes(&base, &joined), [PLAYER_ADDED]);
    let mut fields = joined.clone();
    fields.members[2] = member(C, own("4"));
    assert!(changes(&joined, &fields).is_empty());
    assert_eq!(changes(&base, &fields), [PLAYER_ADDED]);
    // A player leaving or removed, with what the leader set for it going too.
    let with_override = edited(&|s| {
        s.overrides = vec![(
            player_uuid(B),
            PlayerFields {
                version: Some("9".into()),
                ..Default::default()
            },
        )]
    });
    let mut gone = base.clone();
    gone.members.truncate(1);
    assert_eq!(changes(&with_override, &gone), [PLAYER_REMOVED]);
    // The leader leaving: the next one leading is part of it. Leading while staying isn't.
    let mut left = base.clone();
    left.members.remove(0);
    left.owner = B;
    assert_eq!(changes(&base, &left), [PLAYER_REMOVED]);
    let mut promoted = base.clone();
    promoted.owner = B;
    assert_eq!(changes(&base, &promoted), [SESSION_UPDATED]);
    // Several at once: one each.
    let mut many = edited(&|s| s.instance = Some(json(r#"{"instance_id":"i1"}"#)));
    many.members.push(Member {
        id: D,
        attrs: Vec::new(),
    });
    assert_eq!(changes(&base, &many), [PLAYER_ADDED, INSTANCE_UPDATED]);
}

/// The messages `lan`'s player has been told, oldest first.
fn messages(lan: &Lan) -> Vec<String> {
    notify::queued(&player_uuid(lan.me()))
        .iter()
        .map(|n| n.get("message").as_str().unwrap().to_string())
        .collect()
}

/// A long-poll cursor for now (a millisecond back, so nothing made now is skipped).
pub(super) fn cursor_now() -> String {
    format!(
        "{}-0",
        crate::util::time::millis(std::time::SystemTime::now()) - 1
    )
}

/// Long-polls `lan`'s player from `cursor` (moved on) until a `want` notification comes.
fn hear(lan: &Lan, cursor: &mut String, want: &str) -> Json {
    let me = player_uuid(lan.me());
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let r = notify::long_poll(
            &me,
            &me,
            &[
                ("exclude_before".into(), cursor.clone()),
                ("deadline".into(), "2".into()),
            ],
        );
        let j = json(&r.body);
        *cursor = j.get("cursor").as_str().unwrap().to_string();
        if let Some(n) = j
            .get("notifications")
            .as_arr()
            .iter()
            .find(|n| n.get("message").as_str() == Some(want))
        {
            return n.clone();
        }
        assert!(
            Instant::now() < deadline,
            "no {want} for {me}: {:?}",
            messages(lan)
        );
    }
}

/// An instance set by the leader (the instance routes stand in here).
fn set_instance(lan: &Lan, id: &str, status: &str) {
    let l = lan.lobby(id).unwrap();
    let mut s = Session::from_lobby(&l);
    s.instance = Some(json(&format!(
        r#"{{"instance_id":"i1","join_status":"{status}"}}"#
    )));
    let mut edited = l.clone();
    edited.attrs = s.to_attrs();
    told(lan, id, Why::Other, || apply(lan, id, &edited)).unwrap();
}

#[test]
fn one_copy_tells_its_player_of_its_own_changes() {
    let port = peerparty_core::test_ports::claim(1);
    let lan = start(
        &format!("test:rallyhere:told:{}", std::process::id()),
        port,
        "a",
    );
    let world = world_of(&lan, &[]);
    let mut st = state();
    let me = player_uuid(lan.me());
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
    assert!(messages(&lan).is_empty(), "making a session tells nothing");

    let r = req(
        &world,
        &mut st,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        r#"{"region_id":"2"}"#,
    );
    let told = notify::queued(&me);
    assert_eq!(told.len(), 1);
    assert_eq!(
        (
            told[0].get("message").as_str(),
            told[0].get("etag").as_str()
        ),
        (Some("session_updated"), r.etag.as_deref())
    );
    assert_eq!(
        told[0].get("rh_url").as_str(),
        Some(format!("session/v1/session/{id}").as_str())
    );
    // The PATCH a game sends right after making a session tells, even if nothing changed.
    let r = req(
        &world,
        &mut st,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        "{}",
    );
    assert_eq!(r.status, 200);
    assert_eq!(messages(&lan), ["session_updated", "session_updated"]);
    assert_eq!(
        req(
            &world,
            &mut st,
            "PATCH",
            &format!("/session/v1/session/{id}/browser"),
            r#"{"custom_data":{"map":"x"}}"#
        )
        .status,
        200
    );
    assert_eq!(
        req(
            &world,
            &mut st,
            "POST",
            &format!("/session/v1/session/{id}/browser"),
            r#"{"custom_data":{"map":"y"}}"#
        )
        .status,
        200
    );
    set_instance(&lan, &id, "pending");
    assert_eq!(
        req(
            &world,
            &mut st,
            "POST",
            &format!("/session/v1/session/{id}:generate-short-code"),
            ""
        )
        .status,
        200
    );
    let all = [
        "session_updated",
        "session_updated",
        "session_browser_info_updated",
        "session_browser_info_updated",
        "session_instance_updated",
        "session_updated",
    ];
    assert_eq!(messages(&lan), all);
    // The pump looking again finds nothing more; leaving tells nothing.
    assert_eq!(
        on_events(&lan, &[Event::LobbyUpdated { lobby: id.clone() }]),
        std::slice::from_ref(&id)
    );
    assert_eq!(
        req(
            &world,
            &mut st,
            "DELETE",
            &format!("/session/v1/session/{id}/player/me"),
            ""
        )
        .status,
        204
    );
    assert_eq!(messages(&lan), all);

    // The long-poll route: what was told, oldest first; another player's stream is refused.
    let path = format!(
        "/notification/v1/player/{}/stream/notification/lp?exclude_before=&offset_reset_strategy=latest&deadline=25",
        me.to_uppercase()
    );
    let r = req(&world, &mut st, "GET", &path, "");
    assert_eq!(r.status, 200, "{}", r.body);
    let got: Vec<String> = json(&r.body)
        .get("notifications")
        .as_arr()
        .iter()
        .map(|n| n.get("message").as_str().unwrap().to_string())
        .collect();
    assert_eq!(got, all);
    let r = req(
        &world,
        &mut st,
        "GET",
        &format!(
            "/notification/v1/player/{}/stream/notification/lp",
            player_uuid(D)
        ),
        "",
    );
    assert_eq!(r.status, 401);
}

#[test]
fn each_members_copy_hears_the_others_changes() {
    use notify::{
        BROWSER_UPDATED, INSTANCE_UPDATED, PLAYER_ADDED, PLAYER_REMOVED, SESSION_UPDATED,
    };
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:rallyhere:notify:{}", std::process::id());
    let (a, b) = (start(&game, port, "a"), start(&game, port, "b"));
    pump(&[&a, &b], "the copies to meet", || {
        a.peers().iter().any(|(p, _)| *p == b.me()) && b.peers().iter().any(|(p, _)| *p == a.me())
    });
    let (_pa, _pb) = (Pumped::of(&a), Pumped::of(&b));
    let (wa, wb) = (world_of(&a, &[&b]), world_of(&b, &[&a]));
    let (mut sa, mut sb) = (state(), state());
    let ub = player_uuid(b.me());
    let r = req(
        &wa,
        &mut sa,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_match"}"#,
    );
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    let settled = |id: &str| {
        let seen = |l: Option<Lobby>| {
            l.is_some_and(|l| l.members.len() == 2 && l.members.iter().all(|m| !m.attrs.is_empty()))
        };
        seen(a.lobby(id)) && seen(b.lobby(id))
    };
    let (mut ca, mut cb) = (cursor_now(), cursor_now());

    // B joins: both copies hear a player came.
    assert_eq!(
        req(
            &wb,
            &mut sb,
            "POST",
            &format!("/session/v1/session/{id}/player/me"),
            "{}"
        )
        .status,
        200
    );
    let n = hear(&a, &mut ca, PLAYER_ADDED);
    assert_eq!(
        n.get("rh_url").as_str(),
        Some(format!("session/v1/session/{id}").as_str())
    );
    hear(&b, &mut cb, PLAYER_ADDED);
    wait_until("the join to settle", || settled(&id));

    // A changes the joinability while B's long-poll waits: B hears it within a second,
    // with the session's ETag after it.
    cb = cursor_now();
    let (b2, c2) = (b.clone(), cb.clone());
    let waiter = std::thread::spawn(move || {
        let mut c = c2;
        let n = hear(&b2, &mut c, SESSION_UPDATED);
        (n, Instant::now(), c)
    });
    wait_until("B's long-poll to wait", || notify::waiting(&ub) > 0);
    let t = Instant::now();
    let r = req(
        &wa,
        &mut sa,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        r#"{"joinability":{"open":false,"friends":true}}"#,
    );
    assert_eq!(r.status, 200);
    let (n, at, c) = waiter.join().unwrap();
    cb = c;
    assert!(
        at.duration_since(t) < Duration::from_secs(1),
        "{:?}",
        at.duration_since(t)
    );
    assert_eq!(n.get("etag").as_str(), r.etag.as_deref());
    hear(&a, &mut ca, SESSION_UPDATED);

    // The instance and the browser info.
    set_instance(&a, &id, "joinable");
    hear(&b, &mut cb, INSTANCE_UPDATED);
    hear(&a, &mut ca, INSTANCE_UPDATED);
    assert_eq!(
        req(
            &wa,
            &mut sa,
            "PATCH",
            &format!("/session/v1/session/{id}/browser"),
            r#"{"custom_data":{"map":"x"}}"#
        )
        .status,
        200
    );
    hear(&b, &mut cb, BROWSER_UPDATED);

    // B leaves: A hears it; B, who left, is told nothing.
    let told_b = notify::queued(&ub).len();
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
    hear(&a, &mut ca, PLAYER_REMOVED);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(notify::queued(&ub).len(), told_b, "{:?}", messages(&b));

    // B joins again and A removes B: both hear it.
    assert_eq!(
        req(
            &wb,
            &mut sb,
            "POST",
            &format!("/session/v1/session/{id}/player/me"),
            "{}"
        )
        .status,
        200
    );
    hear(&a, &mut ca, PLAYER_ADDED);
    hear(&b, &mut cb, PLAYER_ADDED);
    wait_until("the second join to settle", || settled(&id));
    assert_eq!(
        req(
            &wa,
            &mut sa,
            "DELETE",
            &format!("/session/v1/session/{id}/player/uuid/{ub}"),
            ""
        )
        .status,
        204
    );
    hear(&a, &mut ca, PLAYER_REMOVED);
    hear(&b, &mut cb, PLAYER_REMOVED);
}

#[test]
fn health_alone_is_not_an_instance_change() {
    let mut s = session();
    s.instance = Some(json(
        r#"{"instance_id":"i1","join_status":"joinable","instance_health":"unknown"}"#,
    ));
    let old = lobby(&s, vec![member(A, PlayerFields::default())]);
    s.instance = Some(json(
        r#"{"instance_id":"i1","join_status":"joinable","instance_health":"healthy"}"#,
    ));
    let healthy = lobby(&s, vec![member(A, PlayerFields::default())]);
    assert!(changes(&old, &healthy).is_empty());
    s.instance = Some(json(
        r#"{"instance_id":"i1","join_status":"full","instance_health":"healthy"}"#,
    ));
    let full = lobby(&s, vec![member(A, PlayerFields::default())]);
    assert_eq!(changes(&healthy, &full), [notify::INSTANCE_UPDATED]);
}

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
            instance::TEST_PUBLIC.with(|p| p.set(false));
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
    instance::TEST_PUBLIC.with(|p| p.set(true));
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
    instance::TEST_PUBLIC.with(|p| p.set(false));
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
    instance::TEST_DEFAULTS.with(|t| *t.borrow_mut() = Some(d));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            instance::TEST_DEFAULTS.with(|t| *t.borrow_mut() = None);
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
