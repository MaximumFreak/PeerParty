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
            )];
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
        )];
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
pub(super) fn messages(lan: &Lan) -> Vec<String> {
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
