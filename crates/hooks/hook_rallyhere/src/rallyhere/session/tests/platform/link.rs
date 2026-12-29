use super::super::notify::cursor_now;
use super::super::*;
use super::{authed, poll_for, search_all, sign_in};
use crate::rallyhere::notify;
use crate::util::encoding;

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
