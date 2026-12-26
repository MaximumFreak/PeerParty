use super::*;
use crate::rallyhere::tests_support::{call, call_with, test_world};
use peerparty_core::PeerId;
use std::fs;

const ME: PeerId = PeerId([1; 16]);
const OTHER: PeerId = PeerId([2; 16]);

fn json(s: &str) -> Json {
    Json::parse(s).unwrap()
}

#[test]
fn time_kv_and_events() {
    let world = test_world(ME, "Me", &[]);
    let mut st = State::new(None);
    let (s, b) = call(&world, &mut st, "GET", "/config/v1/time/utc", None, "");
    assert_eq!(s, 200);
    assert!(
        json(&b)
            .as_str()
            .is_some_and(|t| t.ends_with('Z') && t.contains('T'))
    );
    // kv is empty without config, then answers the config's; ETag and 304.
    let (s, b) = call(&world, &mut st, "GET", "/config/v2/kv", None, "");
    assert_eq!(s, 200);
    assert!(json(&b).get("kvs").as_obj().is_empty());
    assert!(json(&b).get("kick_before_hint").as_str().is_some());
    st.kv = vec![("k".into(), "v".into())];
    let r = call_with(&world, &mut st, "GET", "/config/v2/kv", &[], "");
    assert_eq!(json(&r.body).get("kvs").get("k").as_str(), Some("v"));
    let etag = r.etag.clone().unwrap();
    assert!(etag.starts_with("W/\"") && etag.ends_with('"'));
    let again = call_with(
        &world,
        &mut st,
        "GET",
        "/config/v2/kv",
        &[("If-None-Match", etag.as_str())],
        "",
    );
    assert_eq!(
        (again.status, again.body.as_str(), again.etag.as_deref()),
        (304, "", Some(etag.as_str()))
    );
    st.kv = vec![("k".into(), "other".into())];
    let changed = call_with(
        &world,
        &mut st,
        "GET",
        "/config/v2/kv",
        &[("If-None-Match", etag.as_str())],
        "",
    );
    assert_eq!(changed.status, 200, "a changed kv is sent again");
    let (s, b) = call(
        &world,
        &mut st,
        "POST",
        "/events/v1/events",
        None,
        r#"{"event_list":[{"event_name":"a"},{"event_name":"b"}]}"#,
    );
    assert_eq!(
        (
            s,
            json(&b).get("posted_events").as_i64(),
            json(&b).get("errors").as_arr().len()
        ),
        (200, Some(2), 0)
    );
    let (s, _) = call(&world, &mut st, "GET", "/events/v1/events", None, "");
    assert_eq!(s, 200);
}

#[test]
fn friends_are_the_lan_players() {
    let world = test_world(ME, "Me", &[(OTHER, "Other")]);
    let mut st = State::new(None);
    let me = player_uuid(ME);
    let (s, b) = call(
        &world,
        &mut st,
        "GET",
        &format!("/friends/v2/player/{me}/friend?page=0&limit=10000"),
        None,
        "",
    );
    let j = json(&b);
    assert_eq!(s, 200);
    assert_eq!(j.get("friends").as_arr().len(), 1);
    let f = &j.get("friends").as_arr()[0];
    assert_eq!(
        (
            f.get("friend_player_uuid").as_str(),
            f.get("status").as_str()
        ),
        (Some(player_uuid(OTHER).as_str()), Some("mutual"))
    );
    assert_eq!(j.get("page").get("total").as_i64(), Some(1));
    let (_, b) = call(
        &world,
        &mut st,
        "GET",
        &format!("/friends/v2/player/{}/block", me.to_ascii_uppercase()),
        None,
        "",
    );
    assert!(json(&b).get("blocked").as_arr().is_empty());
    assert!(json(&b).get("friends").is_null());
    let (s, b) = call(
        &world,
        &mut st,
        "GET",
        &format!("/friends/v2/player/{}/friend", player_uuid(OTHER)),
        None,
        "",
    );
    assert_eq!(
        (s, json(&b).get("error_code").as_str()),
        (400, Some("error_wrong_user"))
    );
    // Paging past the list gives an empty page and the same total.
    let (_, b) = call(
        &world,
        &mut st,
        "GET",
        &format!("/friends/v2/player/{me}/friend?page=3&limit=10"),
        None,
        "",
    );
    assert_eq!(
        (
            json(&b).get("friends").as_arr().len(),
            json(&b).get("page").get("total").as_i64()
        ),
        (0, Some(1))
    );
}

#[test]
fn presence_patch_then_get_and_peers_see_it() {
    let world = test_world(ME, "Me", &[(OTHER, "Other")]);
    let mut st = State::new(None);
    let me = player_uuid(ME);
    let get = |st: &mut State, u: &str| {
        call(
            &world,
            st,
            "GET",
            &format!("/presence/v1/player/uuid/{u}/presence"),
            None,
            "",
        )
    };
    let (s, b) = get(&mut st, &me);
    assert_eq!(
        (
            s,
            json(&b).get("status").as_str(),
            json(&b).get("display_name").as_str()
        ),
        (200, Some("online"), Some("Me"))
    );
    let (s, b) = call(
        &world,
        &mut st,
        "PATCH",
        "/presence/v1/player/me/presence",
        None,
        r#"{"status":"busy","message":"in a match","custom_data":{"a":"b"},"do_not_disturb":true}"#,
    );
    assert_eq!((s, b.as_str()), (200, ""));
    let (_, b) = get(&mut st, &me);
    let j = json(&b);
    assert_eq!(
        (
            j.get("status").as_str(),
            j.get("message").as_str(),
            j.get("do_not_disturb").as_bool()
        ),
        (Some("busy"), Some("in a match"), Some(true))
    );
    assert_eq!(j.get("custom_data").get("a").as_str(), Some("b"));
    // A second patch merges: only the field it names changes.
    call(
        &world,
        &mut st,
        "PATCH",
        "/presence/v1/player/me/presence",
        None,
        r#"{"message":"lobby"}"#,
    );
    let j = json(&get(&mut st, &me).1);
    assert_eq!(
        (j.get("status").as_str(), j.get("message").as_str()),
        (Some("busy"), Some("lobby"))
    );
    // What a peer published is what its GET says; one that published nothing is online.
    let mut peer = Presence {
        status: "away".into(),
        message: "brb".into(),
        ..Presence::default()
    };
    peer.platform = "Steam".into();
    let world2 = test_world(ME, "Me", &[(OTHER, "Other")]).with_published(OTHER, &peer.encode());
    let j = json(
        &call(
            &world2,
            &mut st,
            "GET",
            &format!("/presence/v1/player/uuid/{}/presence", player_uuid(OTHER)),
            None,
            "",
        )
        .1,
    );
    assert_eq!(
        (
            j.get("status").as_str(),
            j.get("message").as_str(),
            j.get("platform").as_str()
        ),
        (Some("away"), Some("brb"), Some("Steam"))
    );
    assert_eq!(j.get("display_name").as_str(), Some("Other"));
    let j = json(&get(&mut st, &player_uuid(OTHER)).1);
    assert_eq!(j.get("status").as_str(), Some("online"));
    // ETag and 304.
    let path = format!("/presence/v1/player/uuid/{me}/presence");
    let etag = call_with(&world, &mut st, "GET", &path, &[], "")
        .etag
        .unwrap();
    assert_eq!(
        call_with(
            &world,
            &mut st,
            "GET",
            &path,
            &[("If-None-Match", etag.as_str())],
            ""
        )
        .status,
        304
    );
    // Unknown player, and bad patches.
    let (s, b) = get(&mut st, "00000000-0000-4000-8000-000000000000");
    assert_eq!(
        (s, json(&b).get("error_code").as_str()),
        (404, Some("player_not_found"))
    );
    for bad in [
        "[1]",
        r#"{"status":5}"#,
        r#"{"do_not_disturb":"yes"}"#,
        r#"{"custom_data":[1]}"#,
    ] {
        assert_eq!(
            call(
                &world,
                &mut st,
                "PATCH",
                "/presence/v1/player/me/presence",
                None,
                bad
            )
            .0,
            400,
            "{bad}"
        );
    }
    let long = format!(r#"{{"message":"{}"}}"#, "x".repeat(300));
    assert_eq!(
        call(
            &world,
            &mut st,
            "PATCH",
            "/presence/v1/player/me/presence",
            None,
            &long
        )
        .0,
        400
    );
}

#[test]
fn a_stranger_s_published_presence_is_bounded() {
    assert_eq!(Presence::decode(&"x".repeat(MAX_PUBLISHED + 1)), None);
    assert_eq!(Presence::decode("not json"), None);
    let p = Presence::decode(&format!(
        r#"{{"status":"{}","message":5,"custom_data":[1],"platform":"Nope"}}"#,
        "s".repeat(100)
    ))
    .unwrap();
    assert_eq!(p, Presence::default(), "every wrong field falls back");
    let own = Presence {
        status: "a".into(),
        message: "b".into(),
        do_not_disturb: true,
        custom_data: json(r#"{"k":1}"#),
        platform: "Epic".into(),
        portal_user_id: "42".into(),
    };
    assert_eq!(Presence::decode(&own.encode()), Some(own));
}

#[test]
fn match_patch_creates_then_merges() {
    let world = test_world(ME, "Me", &[]);
    let mut st = State::new(None);
    let path = "/match/v1/match/AAAA1111-0000-4000-8000-000000000001";
    let (s, b) = call(
        &world,
        &mut st,
        "PATCH",
        path,
        None,
        r#"{"type":"example","state":"pending","custom_data":{"a":1},"sessions":[{"session_id":"s1"}],"unknown":1}"#,
    );
    let j = json(&b);
    assert_eq!(s, 200);
    assert_eq!(
        j.get("match_id").as_str(),
        Some("AAAA1111-0000-4000-8000-000000000001")
    );
    assert_eq!(
        (j.get("type").as_str(), j.get("state").as_str()),
        (Some("example"), Some("pending"))
    );
    assert!(
        j.get("created_timestamp").as_str().is_some()
            && j.get("last_modified_timestamp").as_str().is_some()
    );
    assert!(j.get("unknown").is_null(), "only the known fields are kept");
    let created = j.get("created_timestamp").as_str().unwrap().to_string();
    // Merge, by a lower case id: the match is the same one.
    let (_, b) = call(
        &world,
        &mut st,
        "PATCH",
        &path.to_ascii_lowercase(),
        None,
        r#"{"state":"closed","players":[{"player_uuid":"p1","team_id":1}]}"#,
    );
    let j = json(&b);
    assert_eq!(
        (j.get("type").as_str(), j.get("state").as_str()),
        (Some("example"), Some("closed")),
        "merged"
    );
    assert_eq!(j.get("created_timestamp").as_str(), Some(created.as_str()));
    assert_eq!(j.get("players").as_arr().len(), 1);
    assert_eq!(st.matches.len(), 1);
    for (body, why) in [
        (r#"{"state":"weird"}"#, "state"),
        (r#"{"sessions":5}"#, "list"),
        (r#"{"players":[{"team_id":1}]}"#, "player without uuid"),
        ("[]", "not an object"),
    ] {
        assert_eq!(
            call(&world, &mut st, "PATCH", path, None, body).0,
            400,
            "{why}"
        );
    }
    assert_eq!(
        call(
            &world,
            &mut st,
            "PATCH",
            "/match/v1/match/a%20b",
            None,
            "{}"
        )
        .0,
        400,
        "bad id"
    );
}

#[test]
fn player_match_patch_merges_and_an_unknown_match_is_404() {
    let world = test_world(ME, "Me", &[]);
    let mut st = State::new(None);
    let (s, b) = call(
        &world,
        &mut st,
        "PATCH",
        "/match/v1/player/p1/match/m1",
        None,
        r#"{"team_id":1}"#,
    );
    assert_eq!(
        (s, json(&b).get("error_code").as_str()),
        (404, Some("match_not_found"))
    );
    call(
        &world,
        &mut st,
        "PATCH",
        "/match/v1/match/m1",
        None,
        r#"{"type":"t","players":[{"player_uuid":"p2"}]}"#,
    );
    let (s, b) = call(
        &world,
        &mut st,
        "PATCH",
        "/match/v1/player/P1/match/M1",
        None,
        r#"{"team_id":1,"player_uuid":"evil","placement":2}"#,
    );
    let j = json(&b);
    assert_eq!(s, 200);
    assert_eq!(
        (
            j.get("player_uuid").as_str(),
            j.get("team_id").as_i64(),
            j.get("placement").as_i64()
        ),
        (Some("p1"), Some(1), Some(2))
    );
    assert!(
        j.get("created_timestamp").as_str().is_some()
            && j.get("last_modified_timestamp").as_str().is_some()
    );
    assert_eq!(j.get("match").get("type").as_str(), Some("t"));
    assert!(
        j.get("match").get("players").is_null(),
        "the match is without its players"
    );
    let (_, b) = call(
        &world,
        &mut st,
        "PATCH",
        "/match/v1/player/p1/match/m1",
        None,
        r#"{"placement":3}"#,
    );
    let j = json(&b);
    assert_eq!(
        (j.get("team_id").as_i64(), j.get("placement").as_i64()),
        (Some(1), Some(3)),
        "merged"
    );
    assert_eq!(st.matches[0].get("players").as_arr().len(), 2);
}

#[test]
fn only_the_last_matches_are_kept() {
    let world = test_world(ME, "Me", &[]);
    let mut st = State::new(None);
    for i in 0..(MAX_MATCHES + 5) {
        call(
            &world,
            &mut st,
            "PATCH",
            &format!("/match/v1/match/m{i}"),
            None,
            "{}",
        );
    }
    assert_eq!(st.matches.len(), MAX_MATCHES);
    assert_eq!(find(&st, "m0"), None, "the oldest are dropped");
    assert!(find(&st, &format!("m{}", MAX_MATCHES + 4)).is_some());
    // Touching a match makes it the newest.
    call(&world, &mut st, "PATCH", "/match/v1/match/m5", None, "{}");
    call(&world, &mut st, "PATCH", "/match/v1/match/new", None, "{}");
    assert!(find(&st, "m5").is_some() && find(&st, "m6").is_none());
}

#[test]
fn matches_are_kept_across_runs() {
    let dir = crate::rallyhere::tests_support::temp_dir("matches");
    let world = test_world(ME, "Me", &[]);
    let mut st = State::new(Some(dir.clone()));
    call(
        &world,
        &mut st,
        "PATCH",
        "/match/v1/match/m1",
        None,
        r#"{"type":"kept"}"#,
    );
    let again = State::new(Some(dir.clone()));
    assert_eq!(again.matches.len(), 1);
    assert_eq!(again.matches[0].get("type").as_str(), Some("kept"));
    // A damaged file is ignored.
    fs::write(dir.join("matches.json"), "{ not json").unwrap();
    assert!(State::new(Some(dir.clone())).matches.is_empty());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn recently_played_lists_the_players_met() {
    let world = test_world(ME, "Me", &[]);
    let mut st = State::new(None);
    call(
        &world,
        &mut st,
        "PATCH",
        "/match/v1/match/m1",
        None,
        r#"{"players":[{"player_uuid":"a"},{"player_uuid":"b"}]}"#,
    );
    call(
        &world,
        &mut st,
        "PATCH",
        "/match/v1/match/m2",
        None,
        r#"{"players":[{"player_uuid":"a"},{"player_uuid":"c"},{"player_uuid":"b"}]}"#,
    );
    call(
        &world,
        &mut st,
        "PATCH",
        "/match/v1/match/m3",
        None,
        r#"{"players":[{"player_uuid":"x"},{"player_uuid":"y"}]}"#,
    );
    let (s, b) = call(
        &world,
        &mut st,
        "GET",
        "/match/v1/player/A/recently-played",
        None,
        "",
    );
    assert_eq!(s, 200);
    let j = json(&b);
    let ids: Vec<String> = j
        .get("players")
        .as_arr()
        .iter()
        .map(|p| p.get("player_uuid").as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        ids,
        ["c", "b"],
        "the newest match first, each once, not the player"
    );
    let (_, b) = call(
        &world,
        &mut st,
        "GET",
        "/match/v1/player/nobody/recently-played",
        None,
        "",
    );
    assert!(json(&b).get("players").as_arr().is_empty());
}

#[test]
fn recently_played_dedups_case_insensitively_preserves_casing_and_caps() {
    let world = test_world(ME, "Me", &[]);
    let mut st = State::new(None);
    // Older match repeats players with different casing and adds a new one.
    let (s, _) = call(
        &world,
        &mut st,
        "PATCH",
        "/match/v1/match/m-old",
        None,
        r#"{"players":[{"player_uuid":"SELF-ID"},{"player_uuid":"beta-id"},{"player_uuid":"ALPHA-ID"},{"player_uuid":"Gamma-Id"}]}"#,
    );
    assert_eq!(s, 200);
    // Newer match establishes first-seen casing and ordering.
    let (s, _) = call(
        &world,
        &mut st,
        "PATCH",
        "/match/v1/match/m-new",
        None,
        r#"{"players":[{"player_uuid":"self-id"},{"player_uuid":"Alpha-ID"},{"player_uuid":"BETA-id"},{"player_uuid":"alpha-id"}]}"#,
    );
    assert_eq!(s, 200);
    let (s, b) = call(
        &world,
        &mut st,
        "GET",
        "/match/v1/player/SELF-ID/recently-played",
        None,
        "",
    );
    assert_eq!(s, 200);
    let j = Json::parse(&b);
    let ids: Vec<String> = j
        .as_ref()
        .map(|v| {
            v.get("players")
                .as_arr()
                .iter()
                .filter_map(|p| p.get("player_uuid").as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(ids, ["alpha-id", "BETA-id", "Gamma-Id"]);

    // Verify 200-entry cap with mixed-case duplicates exceeding the cap across matches.
    let mut cap_st = State::new(None);
    for batch in (0..11).rev() {
        let mut players_json: Vec<String> = Vec::with_capacity(41);
        players_json.push(r#"{"player_uuid":"self-id"}"#.to_string());
        for j in 0..20 {
            let i = batch * 20 + j;
            players_json.push(format!("{{\"player_uuid\":\"peer-{i:04}-abcd\"}}"));
            players_json.push(format!("{{\"player_uuid\":\"Peer-{i:04}-AbCd\"}}"));
        }
        let body = format!("{{\"players\":[{}]}}", players_json.join(","));
        let path = format!("/match/v1/match/m-cap-{batch}");
        let (s, _) = call(&world, &mut cap_st, "PATCH", &path, None, &body);
        assert_eq!(s, 200);
    }
    let (s, b) = call(
        &world,
        &mut cap_st,
        "GET",
        "/match/v1/player/SELF-ID/recently-played",
        None,
        "",
    );
    assert_eq!(s, 200);
    let capped: Vec<String> = Json::parse(&b)
        .as_ref()
        .map(|v| {
            v.get("players")
                .as_arr()
                .iter()
                .filter_map(|p| p.get("player_uuid").as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(capped.len(), 200);
    assert_eq!(capped.first().map(String::as_str), Some("Peer-0000-AbCd"));
    assert_eq!(capped.last().map(String::as_str), Some("Peer-0199-AbCd"));
}

#[test]
fn pex_host_is_refused_and_client_is_dropped() {
    let world = test_world(ME, "Me", &[]);
    let mut st = State::new(None);
    let (s, b) = call(&world, &mut st, "POST", "/match/v1/pex/host", None, "{}");
    assert_eq!(
        (s, json(&b).get("error_code").as_str()),
        (403, Some("insufficient_permissions"))
    );
    assert_eq!(
        call(&world, &mut st, "POST", "/match/v1/pex/client", None, "{}"),
        (204, String::new())
    );
}

#[test]
fn developer_files_are_checked_then_dropped() {
    let dir = crate::rallyhere::tests_support::temp_dir("files");
    let world = test_world(ME, "Me", &[]);
    let mut st = State::new(Some(dir.clone()));
    let (s, b) = call(
        &world,
        &mut st,
        "PUT",
        "/file/v1/developer-file/match/m1/PEX_Summary_m1.json",
        None,
        r#"{"a":1}"#,
    );
    assert_eq!((s, b.as_str()), (200, "{}"));
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "nothing is written");
    let (s, _) = call(
        &world,
        &mut st,
        "PUT",
        "/file/v1/developer-file/match/m1/..%2F..%2Fescape.json",
        None,
        "{}",
    );
    assert_eq!(s, 200);
    assert_eq!(
        call(
            &world,
            &mut st,
            "PUT",
            "/file/v1/developer-file/match/m1/..",
            None,
            "{}"
        )
        .0,
        400
    );
    assert_eq!(
        call(
            &world,
            &mut st,
            "PUT",
            "/file/v1/developer-file/match/..%2Fx/f.json",
            None,
            "{}"
        )
        .0,
        400,
        "match id"
    );
    let long = "n".repeat(MAX_FILE_NAME + 1);
    assert_eq!(
        call(
            &world,
            &mut st,
            "PUT",
            &format!("/file/v1/developer-file/match/m1/{long}"),
            None,
            "{}"
        )
        .0,
        400
    );
    // The cap: exactly 1 MiB passes, one byte more does not.
    let big = "x".repeat(MAX_FILE);
    assert_eq!(
        call(
            &world,
            &mut st,
            "PUT",
            "/file/v1/developer-file/match/m1/big.json",
            None,
            &big
        )
        .0,
        200
    );
    let (s, b) = call(
        &world,
        &mut st,
        "PUT",
        "/file/v1/developer-file/match/m1/big2.json",
        None,
        &format!("{big}x"),
    );
    assert_eq!(
        (s, json(&b).get("error_code").as_str()),
        (413, Some("error_file_too_large"))
    );
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        0,
        "still nothing written"
    );
    let _ = fs::remove_dir_all(dir);
}
