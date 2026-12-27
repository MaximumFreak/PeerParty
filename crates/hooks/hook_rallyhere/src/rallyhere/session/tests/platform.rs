use super::joins::code_of;
use super::notify::cursor_now;
use super::*;
use crate::rallyhere::notify;
use crate::util::encoding;

#[test]
fn two_members_get_one_voice_room_and_each_their_own_product_user_id() {
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:rallyhere:voip:{}", std::process::id());
    let (a, b, c) = (
        start(&game, port, "a"),
        start(&game, port, "b"),
        start(&game, port, "c"),
    );
    pump(&[&a, &b, &c], "the copies to meet", || {
        [&a, &b, &c].iter().all(|l| l.peers().len() >= 2)
    });
    let (_pa, _pb, _pc) = (Pumped::of(&a), Pumped::of(&b), Pumped::of(&c));
    let (wa, wb, wc) = (
        world_of(&a, &[&b, &c]),
        world_of(&b, &[&a, &c]),
        world_of(&c, &[&a, &b]),
    );
    let (mut sa, mut sb, mut sc) = (state(), state(), state());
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
    let r = req(
        &wb,
        &mut sb,
        "POST",
        &format!("/session/v1/session/{id}/player/me"),
        "{}",
    );
    assert_eq!(r.status, 200, "{}", r.body);
    wait_until("the join", || {
        a.lobby(&id).is_some_and(|l| l.members.len() == 2)
    });
    let path =
        format!("/session/v1/session/{id}/player/me/voip/epic:join?voip_session_type=session");

    let ra = req(&wa, &mut sa, "GET", &path, "");
    let rb = req(&wb, &mut sb, "GET", &path, "");
    assert_eq!(
        (ra.status, rb.status),
        (200, 200),
        "{} {}",
        ra.body,
        rb.body
    );
    let (ja, jb) = (json(&ra.body), json(&rb.body));
    // The same room for both, the one `voip::room_name` gives; stable across calls.
    assert_eq!(
        ja.get("room_id").as_str(),
        Some(crate::rallyhere::voip::room_name(&id).as_str())
    );
    assert_eq!(ja.get("room_id").as_str(), jb.get("room_id").as_str());
    assert_eq!(req(&wa, &mut sa, "GET", &path, "").body, ra.body);
    // Each its own ProductUserId, as the EOS layer gives it to that copy.
    assert_eq!(
        ja.get("product_user_id").as_str(),
        Some(crate::eos::product_user_id(a.me()).as_str())
    );
    assert_eq!(
        jb.get("product_user_id").as_str(),
        Some(crate::eos::product_user_id(b.me()).as_str())
    );
    assert_ne!(
        ja.get("product_user_id").as_str(),
        jb.get("product_user_id").as_str()
    );
    // By id in capitals: the same room. No query: the session type.
    let by_id = req(
        &wb,
        &mut sb,
        "GET",
        &format!(
            "/session/v1/session/{}/player/me/voip/epic:join",
            id.to_uppercase()
        ),
        "",
    );
    assert_eq!(
        json(&by_id.body).get("room_id").as_str(),
        ja.get("room_id").as_str()
    );
    // Placeholders: not empty, not a URL.
    for key in ["participant_token", "client_base_url"] {
        let v = ja.get(key).as_str().unwrap();
        assert!(
            !v.is_empty() && !v.contains("://") && !v.contains('.'),
            "{key}: {v}"
        );
    }

    // A copy that is not in the session, and one that does not know it: 404 session_not_found.
    let r = req(&wc, &mut sc, "GET", &path, "");
    assert_eq!((r.status, code_of(&r).as_str()), (404, "session_not_found"));
    let unknown =
        "/session/v1/session/00000000-0000-4000-8000-000000000000/player/me/voip/epic:join";
    let r = req(&wa, &mut sa, "GET", unknown, "");
    assert_eq!((r.status, code_of(&r).as_str()), (404, "session_not_found"));

    // Another voice type or route is a gap (the unknown-route answer), as is a bearer this copy didn't issue.
    for p in [
        format!("/session/v1/session/{id}/player/me/voip/epic:join?voip_session_type=team"),
        format!("/session/v1/session/{id}/player/me/voip/vivox:join"),
    ] {
        let r = req(&wa, &mut sa, "GET", &p, "");
        assert_eq!(
            (r.status, code_of(&r).as_str()),
            (404, "not_implemented"),
            "{p}"
        );
    }
    let r = authed(&wa, &mut sa, "nope", "GET", &path, "");
    assert_eq!(r.status, 401);
    // Once the member left, the session is no longer its own.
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
    let r = req(&wb, &mut sb, "GET", &path, "");
    assert_eq!((r.status, code_of(&r).as_str()), (404, "session_not_found"));
}

/// The access token of a sign-in on `world`'s copy.
fn sign_in(world: &World, st: &mut State) -> String {
    let r = req(
        world,
        st,
        "POST",
        "/users/v1/login",
        r#"{"grant_type":"steam"}"#,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    json(&r.body)
        .get("access_token")
        .as_str()
        .unwrap()
        .to_string()
}

/// A request with the bearer token of a sign-in.
fn authed(
    world: &World,
    st: &mut State,
    token: &str,
    method: &str,
    path: &str,
    body: &str,
) -> Reply {
    call_with(
        world,
        st,
        method,
        path,
        &[("Authorization", &format!("Bearer {token}"))],
        body,
    )
}

/// Long-polls the route of the player of `world` from `cursor` (moved on) until a `want`
/// notification comes.
fn poll_for(world: &World, st: &mut State, token: &str, cursor: &mut String, want: &str) -> Json {
    let me = player_uuid(world.me);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let path = format!(
            "/notification/v1/player/{me}/stream/notification/lp?exclude_before={cursor}&offset_reset_strategy=latest&deadline=2"
        );
        let j = json(&authed(world, st, token, "GET", &path, "").body);
        *cursor = j.get("cursor").as_str().unwrap().to_string();
        if let Some(n) = j
            .get("notifications")
            .as_arr()
            .iter()
            .find(|n| n.get("message").as_str() == Some(want))
        {
            return n.clone();
        }
        assert!(Instant::now() < deadline, "no {want} for {me}");
    }
}

#[test]
fn two_copies_sign_in_create_join_and_notify() {
    use notify::{INSTANCE_UPDATED, PLAYER_ADDED, SESSION_UPDATED};
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:rallyhere:integration:{}", std::process::id());
    let (a, b) = (start(&game, port, "a"), start(&game, port, "b"));
    pump(&[&a, &b], "the copies to meet", || {
        a.peers().iter().any(|(p, _)| *p == b.me()) && b.peers().iter().any(|(p, _)| *p == a.me())
    });
    let (_pa, _pb) = (Pumped::of(&a), Pumped::of(&b));
    let (wa, wb) = (world_of(&a, &[&b]), world_of(&b, &[&a]));
    let (mut sa, mut sb) = (state(), state());
    let (ta, tb) = (sign_in(&wa, &mut sa), sign_in(&wb, &mut sb));
    let mut ca = cursor_now();

    // A creates a session and an instance whose strings are on A's own PC.
    let r = authed(
        &wa,
        &mut sa,
        &ta,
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
    let ipath = format!("/session/v1/session/{id}/instance");
    assert_eq!(
        authed(
            &wa,
            &mut sa,
            &ta,
            "POST",
            &ipath,
            r#"{"instance_startup_params":{"map":"m1"}}"#
        )
        .status,
        200
    );
    let r = authed(
        &wa,
        &mut sa,
        &ta,
        "PATCH",
        &ipath,
        r#"{"join_status":"joinable","join_params":{"public_conn_str":"0.0.0.0:7777?team=1","private_conn_str":"unreal://EOS:0123456789abcdef0123456789abcdef:GameNetDriver:3"}}"#,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    poll_for(&wa, &mut sa, &ta, &mut ca, INSTANCE_UPDATED);

    // B joins by id: A's long-poll returns `session_player_added` for the session.
    let r = authed(
        &wb,
        &mut sb,
        &tb,
        "POST",
        &format!("/session/v1/session/{id}/player/me"),
        r#"{"client_version":"1.0.0"}"#,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let n = poll_for(&wa, &mut sa, &ta, &mut ca, PLAYER_ADDED);
    assert_eq!(
        n.get("rh_url").as_str(),
        Some(format!("session/v1/session/{id}").as_str())
    );
    wait_until("both players and the instance in both copies", || {
        let seen = |l: Option<Lobby>| {
            l.is_some_and(|l| {
                l.members.len() == 2
                    && l.members.iter().all(|m| !m.attrs.is_empty())
                    && Session::from_lobby(&l).instance.is_some()
            })
        };
        seen(a.lobby(&id)) && seen(b.lobby(&id))
    });

    // A patches the joinability: B's long-poll returns `session_updated`.
    let (a2, b2, tb2, cb2) = (a.clone(), b.clone(), tb.clone(), cursor_now());
    let waiter = std::thread::spawn(move || {
        let (mut st, mut c) = (state(), cb2);
        st.access = std::collections::VecDeque::from([tb2.clone()]);
        poll_for(
            &world_of(&b2, &[&a2]),
            &mut st,
            &tb2,
            &mut c,
            SESSION_UPDATED,
        )
    });
    let r = authed(
        &wa,
        &mut sa,
        &ta,
        "PATCH",
        &format!("/session/v1/session/{id}"),
        r#"{"joinability":{"open":false,"friends":true}}"#,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let n = waiter.join().unwrap();
    assert_eq!(n.get("message").as_str(), Some(SESSION_UPDATED));

    // B's GET shows both players and the instance, rewritten to A as B reaches it.
    let g = authed(
        &wb,
        &mut sb,
        &tb,
        "GET",
        &format!("/session/v1/session/{id}"),
        "",
    );
    assert_eq!(g.status, 200, "{}", g.body);
    let j = json(&g.body);
    assert_eq!(players(&j, 0).len(), 2);
    let reach = match b.game_address(a.me()) {
        Some(std::net::IpAddr::V4(v)) => v,
        _ => peerparty_core::fwd::Forwarder::address_of(a.me()),
    };
    let i = j.get("instance");
    assert_eq!(i.get("join_status").as_str(), Some("joinable"));
    assert_eq!(
        i.get("join_params").get("public_conn_str").as_str(),
        Some(format!("{reach}:7777?team=1").as_str())
    );
    assert_ne!(
        i.get("join_params").get("public_conn_str").as_str(),
        Some("0.0.0.0:7777?team=1"),
        "the host's own address is no use to B"
    );
    assert_eq!(
        i.get("join_params").get("private_conn_str").as_str(),
        Some("unreal://EOS:0123456789abcdef0123456789abcdef:GameNetDriver:3")
    );
    assert_eq!(
        json(&authed(&wb, &mut sb, &tb, "GET", &ipath, "").body)
            .get("join_params")
            .get("public_conn_str")
            .as_str(),
        i.get("join_params").get("public_conn_str").as_str()
    );
    // A reads its own strings as it wrote them.
    let ga = json(
        &authed(
            &wa,
            &mut sa,
            &ta,
            "GET",
            &format!("/session/v1/session/{id}"),
            "",
        )
        .body,
    );
    assert_eq!(
        ga.get("instance")
            .get("join_params")
            .get("public_conn_str")
            .as_str(),
        Some("0.0.0.0:7777?team=1")
    );

    // B isn't the leader: every write of the instance is refused.
    for (method, path, body) in [
        ("POST", ipath.clone(), "{}"),
        ("PATCH", ipath.clone(), r#"{"join_status":"full"}"#),
        ("DELETE", ipath.clone(), ""),
        (
            "POST",
            format!("{ipath}/health"),
            r#"{"instance_health":"healthy"}"#,
        ),
    ] {
        let r = authed(&wb, &mut sb, &tb, method, &path, body);
        assert_eq!(
            (r.status, json(&r.body).get("error_code").as_str()),
            (404, Some("not_owner")),
            "{method} {path}"
        );
    }
    // The strings are read toward the instance's host player, not the lobby's owner: with
    // B as host, A reads B's own strings rewritten and B reads them as they are; with a
    // host who isn't in the session, nobody rewrites them.
    let set_host = |uuid: &str| {
        let l = a.lobby(&id).unwrap();
        let mut s = Session::from_lobby(&l);
        let Some(Json::Obj(pairs)) = s.instance.take() else {
            panic!("no instance")
        };
        s.instance = Some(Json::Obj(
            pairs
                .into_iter()
                .map(|(k, v)| {
                    if k == "host_player_uuid" {
                        (k, Json::str(uuid))
                    } else {
                        (k, v)
                    }
                })
                .collect(),
        ));
        let mut edited = l.clone();
        edited.attrs = s.to_attrs();
        told(&a, &id, Why::Other, || apply(&a, &id, &edited)).unwrap();
    };
    let public = |w: &World, s: &mut State, t: &str| {
        json(&authed(w, s, t, "GET", &format!("/session/v1/session/{id}"), "").body)
            .get("instance")
            .get("join_params")
            .get("public_conn_str")
            .as_str()
            .unwrap()
            .to_string()
    };
    set_host(&player_uuid(b.me()));
    wait_until("B as the host", || {
        Session::from_lobby(&b.lobby(&id).unwrap())
            .instance
            .is_some_and(|i| {
                i.get("host_player_uuid").as_str() == Some(player_uuid(b.me()).as_str())
            })
    });
    let toward_b = match a.game_address(b.me()) {
        Some(std::net::IpAddr::V4(v)) => v,
        _ => peerparty_core::fwd::Forwarder::address_of(b.me()),
    };
    assert_eq!(public(&wa, &mut sa, &ta), format!("{toward_b}:7777?team=1"));
    assert_eq!(public(&wb, &mut sb, &tb), "0.0.0.0:7777?team=1");
    set_host("00000000-0000-4000-8000-000000000000");
    wait_until("a host that left", || {
        Session::from_lobby(&b.lobby(&id).unwrap())
            .instance
            .is_some_and(|i| {
                i.get("host_player_uuid").as_str() == Some("00000000-0000-4000-8000-000000000000")
            })
    });
    assert_eq!(public(&wb, &mut sb, &tb), "0.0.0.0:7777?team=1");
    assert_eq!(public(&wa, &mut sa, &ta), "0.0.0.0:7777?team=1");
    assert_eq!(authed(&wa, &mut sa, &ta, "DELETE", &ipath, "").status, 204);
}

#[test]
fn two_copies_link_a_platform_session_and_a_stranger_finds_it() {
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:rallyhere:platform:{}", std::process::id());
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
        r#"{"session_type":"example_match"}"#,
    );
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    let psid = encoding::base64(b"STEAM:109775244200441988");
    let link = format!("/session/v1/platform/Steam/platform-session/{psid}/session/{id}");
    let lookup = format!("/session/v1/platform/Steam/session/{psid}");

    // Nothing is linked yet: the lookup finds none, the unlink is a 404.
    assert_eq!(
        code(&req(&wb, &mut sb, "GET", &lookup, "")).as_deref(),
        Some("session_not_found")
    );
    let r = req(&wa, &mut sa, "DELETE", &link, "");
    assert_eq!(
        (r.status, code(&r).as_deref()),
        (404, Some("platform_session_not_found"))
    );
    // Garbage ids and a stranger's write.
    assert_eq!(
        code(&req(
            &wa,
            &mut sa,
            "POST",
            &format!("/session/v1/platform/Steam/platform-session/!!!/session/{id}"),
            ""
        ))
        .as_deref(),
        Some("invalid_request")
    );
    assert_eq!(
        req(
            &wa,
            &mut sa,
            "POST",
            &format!(
                "/session/v1/platform/Steam/platform-session/{}/session/{id}",
                "QUJD".repeat(40)
            ),
            ""
        )
        .status,
        400
    );
    assert_eq!(req(&wa, &mut sa, "POST", &format!("/session/v1/platform/Steam/platform-session/{psid}/session/00000000-0000-4000-8000-000000000000"), "").status, 404);

    let r = req(&wa, &mut sa, "POST", &link, "");
    assert_eq!(r.status, 200, "{}", r.body);
    let j = json(&r.body);
    assert_eq!(
        (
            j.get("platform").as_str(),
            j.get("platform_session_type").as_str(),
            j.get("platform_session_id_base64").as_str()
        ),
        (Some("Steam"), Some("example_match"), Some(psid.as_str()))
    );
    assert_eq!(j.get("players").as_arr().len(), 0);
    let shown = |w: &World, st: &mut State| {
        json(&req(w, st, "GET", &format!("/session/v1/session/{id}"), "").body)
            .get("platform_session")
            .to_string()
    };
    assert_eq!(shown(&wa, &mut sa), format!("[{}]", r.body));

    // A copy that isn't in the session finds it by the link, in any case of the id.
    wait_until("the link to reach b", || {
        req(
            &wb,
            &mut state(),
            "GET",
            &format!(
                "/session/v1/platform/steam/session/{}",
                encoding::base64(b"steam:109775244200441988")
            ),
            "",
        )
        .status
            == 200
    });
    let r = req(&wb, &mut sb, "GET", &lookup, "");
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json(&r.body).get("session_id").as_str(), Some(id.as_str()));
    assert_eq!(
        json(&r.body).get("platform_session").to_string(),
        format!(
            "[{}]",
            json(
                &req(
                    &wa,
                    &mut sa,
                    "GET",
                    &format!("/session/v1/session/{id}"),
                    ""
                )
                .body
            )
            .get("platform_session")
            .as_arr()[0]
        )
    );
    // The leader finds it too, without a search; another id finds none.
    assert_eq!(
        json(&req(&wa, &mut sa, "GET", &lookup, "").body)
            .get("session_id")
            .as_str(),
        Some(id.as_str())
    );
    assert_eq!(
        req(
            &wb,
            &mut sb,
            "GET",
            &format!(
                "/session/v1/platform/Steam/session/{}",
                encoding::base64(b"STEAM:7")
            ),
            ""
        )
        .status,
        404
    );

    // Members see it in the session JSON; only the leader writes it.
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
    wait_until("b to show the link", || {
        shown(&wb, &mut state()).contains(&psid)
    });
    assert_eq!(req(&wb, &mut sb, "DELETE", &link, "").status, 404);
    let r = req(&wb, &mut sb, "POST", &link, "");
    assert_eq!(code(&r).as_deref(), Some("not_owner"));

    // Unlinking: another psid or another platform is a 404, the right one a 204, then it is gone.
    let other = encoding::base64(b"STEAM:7");
    let r = req(
        &wa,
        &mut sa,
        "DELETE",
        &format!("/session/v1/platform/Steam/platform-session/{other}/session/{id}"),
        "",
    );
    assert_eq!(code(&r).as_deref(), Some("platform_session_not_found"));
    let r = req(
        &wa,
        &mut sa,
        "DELETE",
        &format!("/session/v1/platform/Xbox/platform-session/{psid}/session/{id}"),
        "",
    );
    assert_eq!(code(&r).as_deref(), Some("platform_session_not_found"));
    let r = req(&wa, &mut sa, "DELETE", &link, "");
    assert_eq!((r.status, r.body.as_str()), (204, ""));
    assert_eq!(shown(&wa, &mut sa), "null");
    assert_eq!(req(&wa, &mut sa, "GET", &lookup, "").status, 404);
    assert_eq!(req(&wa, &mut sa, "DELETE", &link, "").status, 404);

    // Any other platform route is the unknown-route answer.
    let r = req(
        &wa,
        &mut sa,
        "GET",
        &format!("/session/v1/platform/Steam/platform-session/{psid}"),
        "",
    );
    assert_eq!(
        (r.status, code(&r).as_deref()),
        (404, Some("not_implemented"))
    );
    let r = req(
        &wa,
        &mut sa,
        "PUT",
        &format!("/session/v1/platform/Steam/session/{psid}"),
        "",
    );
    assert_eq!(
        (r.status, code(&r).as_deref()),
        (404, Some("not_implemented"))
    );
}

#[test]
fn a_player_accepting_a_platform_invite_joins_the_linked_session() {
    use notify::{INSTANCE_UPDATED, PLAYER_ADDED, PLAYER_REMOVED};
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:rallyhere:platjoin:{}", std::process::id());
    let (a, b) = (start(&game, port, "a"), start(&game, port, "b"));
    pump(&[&a, &b], "the copies to meet", || {
        a.peers().iter().any(|(p, _)| *p == b.me()) && b.peers().iter().any(|(p, _)| *p == a.me())
    });
    let (_pa, _pb) = (Pumped::of(&a), Pumped::of(&b));
    let (wa, wb) = (world_of(&a, &[&b]), world_of(&b, &[&a]));
    let (mut sa, mut sb) = (state(), state());
    let (ta, tb) = (sign_in(&wa, &mut sa), sign_in(&wb, &mut sb));
    let mut ca = cursor_now();
    let r = authed(
        &wa,
        &mut sa,
        &ta,
        "POST",
        "/session/v1/session",
        r#"{"session_type":"example_match","client_version":"1.0.0","client_settings":{"platform":"Steam","input":"gamepad"}}"#,
    );
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    let ipath = format!("/session/v1/session/{id}/instance");
    assert_eq!(
        authed(&wa, &mut sa, &ta, "POST", &ipath, r#"{}"#).status,
        200
    );
    assert_eq!(
        authed(
            &wa,
            &mut sa,
            &ta,
            "PATCH",
            &ipath,
            r#"{"join_status":"joinable","join_params":{"public_conn_str":"0.0.0.0:7777"}}"#
        )
        .status,
        200
    );
    poll_for(&wa, &mut sa, &ta, &mut ca, INSTANCE_UPDATED);
    let psid = encoding::base64(b"STEAM:109775244200441988");
    assert_eq!(
        authed(
            &wa,
            &mut sa,
            &ta,
            "POST",
            &format!("/session/v1/platform/Steam/platform-session/{psid}/session/{id}"),
            ""
        )
        .status,
        200
    );

    // Unknown and garbage ids.
    let join = |w: &World, st: &mut State, t: &str, p: &str| {
        authed(
            w,
            st,
            t,
            "POST",
            &format!("/session/v1/platform/Steam/platform-session/{p}/player/me"),
            r#"{"client_version":"1.0.0","client_settings":{"platform":"Steam","input":"keyboardandmouse"},"team_id":0}"#,
        )
    };
    let r = join(&wb, &mut sb, &tb, &encoding::base64(b"STEAM:7"));
    assert_eq!(
        (r.status, code(&r).as_deref()),
        (404, Some("session_not_found"))
    );
    assert!(b.lobby(&id).is_none());
    let r = join(&wb, &mut sb, &tb, "!!!");
    assert_eq!(
        (r.status, code(&r).as_deref()),
        (400, Some("invalid_request"))
    );

    // B accepts the invite: it joins, A hears it and the answer is the session as B reads it.
    let r = join(&wb, &mut sb, &tb, &psid);
    assert_eq!(r.status, 200, "{}", r.body);
    let n = poll_for(&wa, &mut sa, &ta, &mut ca, PLAYER_ADDED);
    assert_eq!(
        n.get("rh_url").as_str(),
        Some(format!("session/v1/session/{id}").as_str())
    );
    let j = json(&r.body);
    assert_eq!(j.get("session_id").as_str(), Some(id.as_str()));
    assert_eq!(players(&j, 0).len(), 2);
    assert_eq!(
        j.get("instance").get("join_status").as_str(),
        Some("joinable")
    );
    wait_until("both players in both copies", || {
        [a.lobby(&id), b.lobby(&id)].iter().all(|l| {
            l.as_ref().is_some_and(|l| {
                l.members.len() == 2 && l.members.iter().all(|m| !m.attrs.is_empty())
            })
        })
    });
    let g = json(
        &authed(
            &wb,
            &mut sb,
            &tb,
            "GET",
            &format!("/session/v1/session/{id}"),
            "",
        )
        .body,
    );
    assert_eq!(players(&g, 0).len(), 2);
    assert!(
        g.get("instance")
            .get("join_params")
            .get("public_conn_str")
            .as_str()
            .is_some()
    );
    // Joining again is the join's own error.
    assert_eq!(join(&wb, &mut sb, &tb, &psid).status, 400);

    // B leaves through the platform session.
    let leave_path = format!("/session/v1/platform/Steam/platform-session/{psid}/player/me");
    let r = authed(&wb, &mut sb, &tb, "DELETE", &leave_path, "");
    assert_eq!((r.status, r.body.as_str()), (204, ""));
    poll_for(&wa, &mut sa, &ta, &mut ca, PLAYER_REMOVED);
    assert_eq!(
        authed(&wb, &mut sb, &tb, "DELETE", &leave_path, "").status,
        404
    );
}

#[test]
fn a_stranger_browses_a_session_with_the_health_its_leader_reports() {
    let port = peerparty_core::test_ports::claim(1);
    let game = format!("test:rallyhere:health:{}", std::process::id());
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
        r#"{"session_type":"example_match"}"#,
    );
    let id = json(&r.body)
        .get("session_id")
        .as_str()
        .unwrap()
        .to_string();
    let browse = |w: &World, s: &mut State| {
        json(
            &req(
                w,
                s,
                "GET",
                "/session/v1/browser?session_type=example_match&cursor=0&region_id=1",
                "",
            )
            .body,
        )
        .get("browser_sessions")
        .as_arr()
        .to_vec()
    };
    req(
        &wa,
        &mut sa,
        "POST",
        &format!("/session/v1/session/{id}/browser"),
        r#"{"custom_data":{"leader_name":"x"}}"#,
    );
    assert!(
        browse(&wb, &mut sb).is_empty(),
        "no instance yet: not listed"
    );
    assert_eq!(
        req(
            &wa,
            &mut sa,
            "POST",
            &format!("/session/v1/session/{id}/instance"),
            "{}"
        )
        .status,
        200
    );
    let secret = r#"{"join_params":{"public_conn_str":"unreal://EOS:SECRETCONN:GameNetDriver:1","custom_data":{"rh.SessionSecurityToken":"SECRETTOKEN"}}}"#;
    assert_eq!(
        req(
            &wa,
            &mut sa,
            "PATCH",
            &format!("/session/v1/session/{id}/instance"),
            secret
        )
        .status,
        200
    );
    let seen = browse(&wb, &mut sb);
    assert_eq!(
        (seen.len(), seen[0].get("instance_health").as_str()),
        (1, Some("unknown")),
        "the instance's own state, until it reports"
    );
    let h = req(
        &wa,
        &mut sa,
        "POST",
        &format!("/session/v1/session/{id}/instance/health"),
        r#"{"instance_health":"healthy"}"#,
    );
    assert_eq!(h.status, 200, "{}", h.body);
    let raw = req(
        &wb,
        &mut sb,
        "GET",
        "/session/v1/browser?session_type=example_match",
        "",
    )
    .body;
    let seen = json(&raw).get("browser_sessions").as_arr().to_vec();
    assert_eq!(
        (
            seen.len(),
            seen[0].get("instance_health").as_str(),
            seen[0].get("session_id").as_str()
        ),
        (1, Some("healthy"), Some(id.as_str()))
    );
    assert_eq!(
        seen[0].get("custom_data").get("leader_name").as_str(),
        Some("x")
    );
    assert!(
        !raw.contains("SECRET"),
        "nothing of the join parameters reaches a stranger: {raw}"
    );
    // What a stranger's search gets holds the state and not the instance.
    let found = search_all(&b);
    let public = found.iter().find(|l| l.id == id).unwrap();
    assert!(public.attr(K_INSTANCE).is_none() && public.attr(K_INSTANCE_STATE).is_some());
    assert!(
        !public
            .attr(K_INSTANCE_STATE)
            .unwrap()
            .value
            .text()
            .contains("SECRET")
    );
    // The instance goes: the session isn't listed any more.
    assert_eq!(
        req(
            &wa,
            &mut sa,
            "DELETE",
            &format!("/session/v1/session/{id}/instance"),
            ""
        )
        .status,
        204
    );
    assert!(browse(&wb, &mut sb).is_empty());
    assert!(a.lobby(&id).unwrap().attr(K_INSTANCE_STATE).is_none());
}

fn search_all(lan: &Lan) -> Vec<Lobby> {
    search(lan, Query::new(NS), Instant::now() + Duration::from_secs(5))
}

#[test]
fn the_published_instance_state_is_bounded_and_never_the_instance() {
    let mut s = session();
    s.instance = Some(json(&format!(
        r#"{{"instance_health":"{0}","join_status":"{0}","join_params":{{"public_conn_str":"unreal://SECRET"}},"host_player_uuid":"u"}}"#,
        "h".repeat(5000)
    )));
    let l = lobby(&s, vec![]);
    let published = l.attr(K_INSTANCE_STATE).expect("published").value.text();
    assert!(
        l.attr(K_INSTANCE_STATE).unwrap().public
            && !published.contains("SECRET")
            && !published.contains("host_player"),
        "{published}"
    );
    let (health, status) = instance_state(&l.attrs).unwrap();
    assert_eq!((health.len(), status.len()), (MAX_TEXT, MAX_TEXT));
    // Wrong types and oversize read as nothing.
    for v in [
        Value::Int(3),
        Value::Str("[1]".into()),
        Value::Str("x".repeat(MAX_ATTR + 1)),
    ] {
        assert_eq!(instance_state(&[attr(K_INSTANCE_STATE, v)]), None);
    }
}
