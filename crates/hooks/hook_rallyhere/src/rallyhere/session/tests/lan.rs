use super::*;

#[test]
fn one_copy_creates_gets_patches_and_leaves() {
    let port = peerparty_core::test_ports::claim(1);
    let lan = start(
        &format!("test:rallyhere:one:{}", std::process::id()),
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
        r#"{"session_type":"example_match","client_version":"1.0.0","client_settings":{"platform":"Steam","input":"gamepad"}}"#,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(json(&r.body).as_obj().len(), 1);
    let l = lan.lobby(&id).unwrap();
    assert_eq!(
        (l.namespace.as_str(), l.owner, l.max_members, l.permission),
        (NS, lan.me(), 6, Permission::Public)
    );
    // The same type again: the session we are in.
    let again = req(
        &world,
        &mut st,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_match"}"#,
    );
    assert_eq!(
        json(&again.body).get("session_id").as_str(),
        Some(id.as_str())
    );
    // A party: no region given is "1", not public is friends.
    let party = req(
        &world,
        &mut st,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_party","region_id":"unknown-region"}"#,
    );
    let party_id = json(&party.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lan.lobby(&party_id).unwrap().permission,
        Permission::Friends
    );

    let r = req(
        &world,
        &mut st,
        "GET",
        &format!("/session/v1/session/{}?refresh_ttl=true", id.to_uppercase()),
        "",
    );
    assert_eq!(r.status, 200);
    let j = json(&r.body);
    assert_eq!(
        (
            j.get("type").as_str(),
            j.get("region_id").as_str(),
            j.get("joinable")
        ),
        (Some("example_match"), Some("1"), &Json::Bool(true))
    );
    assert_eq!(j.get("teams").as_arr().len(), 2);
    let me = &players(&j, 0)[0];
    assert_eq!(
        (me.get("status").as_str(), me.get("version").as_str()),
        (Some("leader"), Some("1.0.0"))
    );
    assert_eq!(
        me.get("client_settings").to_string(),
        r#"{"platform":"Steam","input":"gamepad"}"#
    );
    assert!(me.get("joined").as_str().is_some());
    assert_eq!(
        render(&lan.lobby(&party_id).unwrap())
            .get("region_id")
            .as_str(),
        Some("unknown-region")
    );
    let etag = r.etag.clone().unwrap();
    let cached = call_with(
        &world,
        &mut st,
        "GET",
        &format!("/session/v1/session/{id}"),
        &[("If-None-Match", etag.as_str())],
        "",
    );
    assert_eq!((cached.status, cached.body.as_str()), (304, ""));
    assert_eq!(
        req(
            &world,
            &mut st,
            "GET",
            "/session/v1/session/00000000-0000-4000-8000-000000000000",
            ""
        )
        .status,
        404
    );

    let r = req(
        &world,
        &mut st,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        r#"{"joinability":{"open":false,"friends":true},"region_id":"2"}"#,
    );
    assert_eq!(r.status, 200);
    assert_eq!(json(&r.body).get("region_id").as_str(), Some("2"));
    assert_ne!(r.etag.as_deref(), Some(etag.as_str()));
    assert_eq!(lan.lobby(&id).unwrap().permission, Permission::Friends);
    let fresh = call_with(
        &world,
        &mut st,
        "GET",
        &format!("/session/v1/session/{id}"),
        &[("If-None-Match", etag.as_str())],
        "",
    );
    assert_eq!((fresh.status, fresh.etag), (200, r.etag));

    // me/session, then leave and kick ourselves out of the other.
    let mine = req(&world, &mut st, "GET", "/session/v1/player/me/session", "");
    let j = json(&mine.body);
    assert_eq!(
        j.get("sessions")
            .get("example_match")
            .get("session_ids")
            .as_arr(),
        [Json::str(&id)]
    );
    assert_eq!(
        j.get("sessions").get("example_party").get("type").as_str(),
        Some("example_party")
    );
    assert!(j.get("last_updated_timestamp").as_str().is_some());
    let same = call_with(
        &world,
        &mut st,
        "GET",
        "/session/v1/player/me/session",
        &[("If-None-Match", mine.etag.as_deref().unwrap())],
        "",
    );
    assert_eq!(same.status, 304, "an unchanged list keeps its ETag");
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
    assert_eq!(
        req(
            &world,
            &mut st,
            "DELETE",
            &format!("/session/v1/session/{id}/player/me"),
            ""
        )
        .status,
        404
    );
    let r = req(
        &world,
        &mut st,
        "DELETE",
        &format!(
            "/session/v1/session/{party_id}/player/uuid/{}",
            player_uuid(PeerId([9; 16]))
        ),
        "",
    );
    assert_eq!(
        (r.status, json(&r.body).get("error_code").as_str()),
        (404, Some("session_player_not_found"))
    );
    let r = req(
        &world,
        &mut st,
        "DELETE",
        &format!(
            "/session/v1/session/{party_id}/player/uuid/{}",
            player_uuid(lan.me()).to_uppercase()
        ),
        "",
    );
    assert_eq!((r.status, r.body.as_str()), (204, ""));
    let none = req(&world, &mut st, "GET", "/session/v1/player/me/session", "");
    assert_eq!((none.status, none.body.as_str()), (200, "{}"));
    assert_eq!(
        req(
            &world,
            &mut st,
            "GET",
            &format!("/session/v1/session/{id}"),
            ""
        )
        .status,
        404
    );
}

#[test]
fn two_copies_share_a_session_and_its_leader_moves_on() {
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:rallyhere:two:{}", std::process::id());
    let (a, b) = (start(&game, port, "a"), start(&game, port, "b"));
    pump(&[&a, &b], "the copies to meet", || {
        a.peers().iter().any(|(p, _)| *p == b.me()) && b.peers().iter().any(|(p, _)| *p == a.me())
    });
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
    // The LAN's own join stands in for the join route here.
    b.join_by_id(NS, &id).unwrap();
    pump(&[&a, &b], "the join", || {
        b.lobby(&id).is_some_and(|l| l.members.len() == 2)
            && a.lobby(&id).is_some_and(|l| l.members.len() == 2)
    });
    // A short code set by the leader.
    let mut l = a.lobby(&id).unwrap();
    peerparty_core::set_attr(&mut l.attrs, attr(K_SHORT_CODE, Value::Str("QX7K2".into())));
    a.update(&id, Some(&l), &[], &[]).unwrap();
    pump(&[&a, &b], "the code", || {
        b.lobby(&id).is_some_and(|l| l.attr(K_SHORT_CODE).is_some())
    });

    // Every copy answers the same JSON and ETag, by id and by short code.
    let ga = req(
        &wa,
        &mut sa,
        "GET",
        &format!("/session/v1/session/{id}"),
        "",
    );
    for (w, s) in [(&wa, &mut sa), (&wb, &mut sb)] {
        for key in [id.as_str(), "qx7k2"] {
            let g = req(w, s, "GET", &format!("/session/v1/session/{key}"), "");
            assert_eq!((g.status, &g.body, &g.etag), (200, &ga.body, &ga.etag));
        }
    }
    let j = json(&ga.body);
    let team = players(&j, 0);
    let statuses: Vec<&str> = team
        .iter()
        .map(|p| p.get("status").as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["leader", "member"]);

    // Only the leader patches or removes others.
    let bpatch = req(
        &wb,
        &mut sb,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        r#"{"region_id":"9"}"#,
    );
    assert_eq!(
        (bpatch.status, json(&bpatch.body).get("error_code").as_str()),
        (404, Some("not_owner"))
    );
    let bkick = req(
        &wb,
        &mut sb,
        "DELETE",
        &format!(
            "/session/v1/session/{id}/player/uuid/{}",
            player_uuid(a.me())
        ),
        "",
    );
    assert_eq!(
        (bkick.status, json(&bkick.body).get("error_code").as_str()),
        (404, Some("not_owner"))
    );
    let body = format!(
        r#"{{"region_id":"9","teams":[{{"team_id":1,"players":[{{"player_uuid":"{}","version":"3"}}]}}]}}"#,
        player_uuid(b.me())
    );
    let apatch = req(
        &wa,
        &mut sa,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        &body,
    );
    assert_eq!(apatch.status, 200);
    assert_eq!(
        players(&json(&apatch.body), 1)[0].get("version").as_str(),
        Some("3")
    );
    pump(&[&a, &b], "the patch", || {
        b.lobby(&id)
            .is_some_and(|l| etag(&l) == apatch.etag.clone().unwrap())
    });
    assert_eq!(
        req(
            &wb,
            &mut sb,
            "GET",
            &format!("/session/v1/session/{id}"),
            ""
        )
        .body,
        apatch.body
    );

    // The leader removes B: gone from B's sessions.
    assert_eq!(
        req(
            &wa,
            &mut sa,
            "DELETE",
            &format!(
                "/session/v1/session/{id}/player/uuid/{}",
                player_uuid(b.me())
            ),
            ""
        )
        .status,
        204
    );
    pump(&[&a, &b], "the kick", || b.lobby(&id).is_none());
    assert_eq!(
        req(&wb, &mut sb, "GET", "/session/v1/player/me/session", "").body,
        "{}"
    );
    assert!(
        Session::from_lobby(&a.lobby(&id).unwrap())
            .overrides
            .is_empty(),
        "what the leader set for B goes with B"
    );

    // A second session: its leader leaves and the other copy leads it.
    let r = req(
        &wa,
        &mut sa,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_party"}"#,
    );
    let party = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    b.join_by_id(NS, &party).unwrap();
    pump(&[&a, &b], "the second join", || {
        b.lobby(&party).is_some_and(|l| l.members.len() == 2)
    });
    assert_eq!(
        req(
            &wa,
            &mut sa,
            "DELETE",
            &format!("/session/v1/session/{party}/player/me"),
            ""
        )
        .status,
        204
    );
    pump(&[&a, &b], "the new leader", || {
        b.lobby(&party)
            .is_some_and(|l| l.owner == b.me() && l.members.len() == 1)
    });
    let g = req(
        &wb,
        &mut sb,
        "GET",
        &format!("/session/v1/session/{party}"),
        "",
    );
    let ps = players(&json(&g.body), 0);
    assert_eq!(
        (
            ps.len(),
            ps[0].get("player_uuid").as_str(),
            ps[0].get("status").as_str()
        ),
        (1, Some(player_uuid(b.me()).as_str()), Some("leader"))
    );
    let mine = json(&req(&wa, &mut sa, "GET", "/session/v1/player/me/session", "").body);
    assert!(mine.get("sessions").get("example_party").is_null());
    assert_eq!(
        on_events(
            &b,
            &[
                Event::LobbyUpdated {
                    lobby: party.clone()
                },
                Event::LobbyUpdated {
                    lobby: party.clone()
                },
                Event::LobbyUpdated {
                    lobby: "other".into()
                }
            ]
        ),
        [party]
    );
}
