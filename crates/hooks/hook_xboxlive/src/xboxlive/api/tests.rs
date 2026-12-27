use super::*;

fn dir() -> Directory {
    Directory {
        me: Player {
            xuid: 2533274800000001,
            name: "Timber".into(),
            quiet: false,
        },
        peers: vec![
            Player {
                xuid: 2533274800000002,
                name: "Timber (2)".into(),
                quiet: false,
            },
            Player {
                xuid: 2533274800000003,
                name: "A very long LAN player name".into(),
                quiet: false,
            },
        ],
        title_id: 0x12345678,
        title_name: "Sample Game".into(),
        now: "2026-11-01T18:00:00.000Z".into(),
    }
}

fn call(service: &str, method: &str, path: &str, body: &str) -> (u16, Json) {
    let body = Json::parse(body).unwrap_or(Json::Null);
    let (status, text) = route(service, method, path, &body, &dir());
    (status, Json::parse(&text).unwrap_or(Json::Null))
}

#[test]
fn friends_list_is_the_lan() {
    let (status, j) = call(
        "social",
        "GET",
        "/users/xuid(2533274800000001)/people?view=FriendList&maxItems=100",
        "",
    );
    assert_eq!(status, 200);
    assert_eq!(j.get("totalCount"), &Json::Num(2.0));
    let people = j.get("people").as_arr();
    assert_eq!(people.len(), 2);
    // XSAPI's XblSocialRelationshipResult::Deserialize: a string xuid, isFriend, isFavorite.
    assert_eq!(people[0].get("xuid").as_str(), Some("2533274800000002"));
    assert_eq!(people[0].get("isFriend"), &Json::Bool(true));
    assert_eq!(people[0].get("isFollowingCaller"), &Json::Bool(true));
    assert_eq!(people[0].get("isFavorite"), &Json::Bool(false));
    assert_eq!(people[0].get("socialNetworks").as_arr().len(), 1);
    // The requester isn't their own friend; `me` works as the requester too.
    let (_, j) = call("social", "GET", "/users/me/people", "");
    assert!(
        j.get("people")
            .as_arr()
            .iter()
            .all(|p| p.get("xuid").as_str() != Some("2533274800000001"))
    );
    // Paging, and no favourites.
    let (_, j) = call(
        "social",
        "GET",
        "/users/xuid(2533274800000001)/people?view=FriendList&startIndex=1&maxItems=5",
        "",
    );
    assert_eq!(j.get("people").as_arr().len(), 1);
    assert_eq!(j.get("totalCount"), &Json::Num(2.0));
    let (_, j) = call(
        "social",
        "GET",
        "/users/xuid(2533274800000001)/people?view=Favorite",
        "",
    );
    assert!(j.get("people").as_arr().is_empty());
    // A friend's friends include this copy's player.
    let (_, j) = call("social", "GET", "/users/xuid(2533274800000002)/people", "");
    assert!(
        j.get("people")
            .as_arr()
            .iter()
            .any(|p| p.get("xuid").as_str() == Some("2533274800000001"))
    );
}

#[test]
fn profiles_carry_lan_names() {
    let body = r#"{"userIds":["2533274800000002","2533274800000003","2533274899999999"],"settings":["AppDisplayName","AppDisplayPicRaw","GameDisplayName","GameDisplayPicRaw","Gamerscore","Gamertag","ModernGamertag","ModernGamertagSuffix","UniqueModernGamertag"]}"#;
    let (status, j) = call("profile", "POST", "/users/batch/profile/settings", body);
    assert_eq!(status, 200);
    let users = j.get("profileUsers").as_arr();
    assert_eq!(users.len(), 2, "unknown XUIDs are left out");
    assert_eq!(users[0].get("id").as_str(), Some("2533274800000002"));
    let value = |u: &Json, id: &str| {
        u.get("settings")
            .as_arr()
            .iter()
            .find(|s| s.get("id").as_str() == Some(id))
            .and_then(|s| s.get("value").as_str())
            .map(str::to_string)
    };
    assert_eq!(
        users[0].get("settings").as_arr().len(),
        9,
        "every setting asked for, each with id and value"
    );
    assert_eq!(value(&users[0], "Gamertag").as_deref(), Some("Timber (2)"));
    assert_eq!(
        value(&users[0], "GameDisplayName").as_deref(),
        Some("Timber (2)")
    );
    assert_eq!(
        value(&users[0], "ModernGamertagSuffix").as_deref(),
        Some("")
    );
    // A legacy gamertag fits XSAPI's 16-byte buffer.
    assert_eq!(
        value(&users[1], "Gamertag").as_deref(),
        Some("A very long LAN")
    );
    assert_eq!(
        value(&users[1], "ModernGamertag").as_deref(),
        Some("A very long LAN player name")
    );
    // One user by path, and the requester's own profile.
    let (_, j) = call(
        "profile",
        "GET",
        "/users/me/profile/settings?settings=Gamertag",
        "",
    );
    assert_eq!(
        j.get("profileUsers").as_arr()[0]
            .get("settings")
            .as_arr()
            .len(),
        1
    );
    assert_eq!(
        value(&j.get("profileUsers").as_arr()[0], "Gamertag").as_deref(),
        Some("Timber")
    );
    let (_, j) = call(
        "profile",
        "GET",
        "/users/me/profile/settings/people/People?settings=Gamertag,GameDisplayName",
        "",
    );
    assert_eq!(j.get("profileUsers").as_arr().len(), 2);
    let (_, j) = call(
        "profile",
        "GET",
        "/users/me/profile/settings/people/Favorites?settings=Gamertag",
        "",
    );
    assert!(j.get("profileUsers").as_arr().is_empty());
}

#[test]
fn presence_batch_says_online_in_this_title() {
    let body = r#"{"users":["2533274800000002","2533274899999999"],"level":"all","onlineOnly":false,"broadcastingOnly":false}"#;
    let (status, j) = call("userpresence", "POST", "/users/batch", body);
    assert_eq!(status, 200);
    let records = j.as_arr();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].get("xuid").as_str(), Some("2533274800000002"));
    assert_eq!(records[0].get("state").as_str(), Some("Online"));
    let device = &records[0].get("devices").as_arr()[0];
    assert_eq!(device.get("type").as_str(), Some("WindowsOneCore"));
    let title = &device.get("titles").as_arr()[0];
    // XblPresenceRecord::IsUserPlayingTitle: the decimal title id, state "active".
    assert_eq!(title.get("id").as_str(), Some("305419896"));
    assert_eq!(title.get("state").as_str(), Some("Active"));
    assert_eq!(title.get("name").as_str(), Some("Sample Game"));
    assert!(title.get("lastModified").as_str().is_some());
    assert_eq!(title.get("placement").as_str(), Some("Full"));
    assert!(title.get("activity").get("richPresence").as_str().is_some());
    assert_eq!(records[1].get("state").as_str(), Some("Offline"));
    // onlineOnly drops strangers; a social group lists the LAN.
    let (_, j) = call(
        "userpresence",
        "POST",
        "/users/batch",
        r#"{"users":["2533274800000002","2533274899999999"],"onlineOnly":true}"#,
    );
    assert_eq!(j.as_arr().len(), 1);
    let (_, j) = call(
        "userpresence",
        "POST",
        "/users/batch",
        r#"{"group":"People","groupXuid":"2533274800000001","level":"all","onlineOnly":true}"#,
    );
    assert_eq!(j.as_arr().len(), 2);
    let (_, j) = call(
        "userpresence",
        "POST",
        "/users/batch",
        r#"{"group":"Favorites","groupXuid":"2533274800000001","level":"all"}"#,
    );
    assert!(j.as_arr().is_empty());
    let (_, j) = call(
        "userpresence",
        "POST",
        "/users/batch",
        r#"{"group":"People","groupXuid":2533274800000002,"level":"all"}"#,
    );
    assert!(
        j.as_arr()
            .iter()
            .any(|r| r.get("xuid").as_str() == Some("2533274800000001"))
    );
    let (_, j) = call(
        "userpresence",
        "GET",
        "/users/xuid(2533274800000001)/groups/Favorites?level=all",
        "",
    );
    assert!(j.as_arr().is_empty());
    // One user, and the title's own presence writes.
    let (status, j) = call(
        "userpresence",
        "GET",
        "/users/xuid(2533274800000003)?level=all",
        "",
    );
    assert_eq!((status, j.get("state").as_str()), (200, Some("Online")));
    let (status, _) = call(
        "userpresence",
        "POST",
        "/users/xuid(2533274800000001)/devices/current/titles/current",
        r#"{"state":"active"}"#,
    );
    assert_eq!(status, 200);
}

#[test]
fn privacy_allows_everything() {
    let (status, j) = call(
        "privacy",
        "GET",
        "/users/xuid(2533274800000001)/people/avoid",
        "",
    );
    assert_eq!(status, 200);
    assert!(j.get("users").as_arr().is_empty());
    let (_, j) = call(
        "privacy",
        "GET",
        "/users/xuid(2533274800000001)/permission/validate?setting=PlayMultiplayer&target=xuid(2533274800000002)",
        "",
    );
    assert_eq!(j.get("isAllowed"), &Json::Bool(true));
    let body = r#"{"users":[{"xuid":"2533274800000002"},{"anonymousUser":"crossNetworkUser"}],"permissions":["PlayMultiplayer","CommunicateUsingVoice"]}"#;
    let (_, j) = call(
        "privacy",
        "POST",
        "/users/xuid(2533274800000001)/permission/validate",
        body,
    );
    let responses = j.get("responses").as_arr();
    assert_eq!(responses.len(), 2);
    assert_eq!(
        responses[0].get("user").get("xuid").as_str(),
        Some("2533274800000002")
    );
    // BatchDeserialize needs one result per permission asked.
    assert_eq!(responses[1].get("permissions").as_arr().len(), 2);
    assert_eq!(
        responses[1].get("permissions").as_arr()[0].get("isAllowed"),
        &Json::Bool(true)
    );
}

/// With voice and chat with strangers off, a game that asks whether it may carry
/// speech or text to a public player is told no, and nothing else changes.
#[test]
fn strangers_are_muted_while_chat_with_them_is_off() {
    let mut d = dir();
    d.peers[1].quiet = true;
    let ask = |method: &str, path: &str, body: &str| {
        let (status, text) = route(
            "privacy",
            method,
            path,
            &Json::parse(body).unwrap_or(Json::Null),
            &d,
        );
        assert_eq!(status, 200);
        Json::parse(&text).unwrap()
    };
    let me = "/users/xuid(2533274800000001)";
    let muted = ask("GET", &format!("{me}/people/mute"), "");
    assert_eq!(muted.get("users").as_arr().len(), 1);
    assert_eq!(
        muted.get("users").as_arr()[0].get("xuid").as_str(),
        Some("2533274800000003")
    );
    assert!(
        ask("GET", &format!("{me}/people/avoid"), "")
            .get("users")
            .as_arr()
            .is_empty()
    );
    for (setting, target, want) in [
        ("CommunicateUsingVoice", "2533274800000003", false),
        ("CommunicateUsingText", "2533274800000003", false),
        ("PlayMultiplayer", "2533274800000003", true),
        ("CommunicateUsingVoice", "2533274800000002", true),
    ] {
        let j = ask(
            "GET",
            &format!("{me}/permission/validate?setting={setting}&target=xuid({target})"),
            "",
        );
        assert_eq!(
            j.get("isAllowed"),
            &Json::Bool(want),
            "{setting} with {target}"
        );
        assert_eq!(j.get("reasons").as_arr().len(), usize::from(!want));
    }
    let body = r#"{"users":[{"xuid":"2533274800000003"},{"xuid":"2533274800000002"}],"permissions":["PlayMultiplayer","CommunicateUsingVoice"]}"#;
    let j = ask("POST", &format!("{me}/permission/validate"), body);
    let answers: Vec<Vec<bool>> = j
        .get("responses")
        .as_arr()
        .iter()
        .map(|r| {
            r.get("permissions")
                .as_arr()
                .iter()
                .map(|p| p.get("isAllowed") == &Json::Bool(true))
                .collect()
        })
        .collect();
    assert_eq!(answers, [[true, false], [true, true]]);
}

/// The real service's word on the same request: its block list joins ours, and a
/// permission it refuses (a child account, a block) is refused, with its reasons.
#[test]
fn the_real_services_refusals_win() {
    let mut d = dir();
    d.peers[1].quiet = true;
    let me = "/users/xuid(2533274800000001)";
    let ours = |method: &str, path: &str, body: &str| {
        route(
            "privacy",
            method,
            path,
            &Json::parse(body).unwrap_or(Json::Null),
            &d,
        )
        .1
    };
    let path = format!("{me}/people/mute");
    let merged = merge_privacy(
        "GET",
        &path,
        &ours("GET", &path, ""),
        r#"{"users":[{"xuid":"2533274800000007"},{"xuid":2533274800000003}]}"#,
    )
    .unwrap();
    let ids = xuids(&Json::Arr(
        Json::parse(&merged)
            .unwrap()
            .get("users")
            .as_arr()
            .iter()
            .map(|u| u.get("xuid").clone())
            .collect(),
    ));
    assert_eq!(
        ids,
        [2533274800000003, 2533274800000007],
        "joined, each once"
    );

    let path = format!(
        "{me}/permission/validate?setting=CommunicateUsingVoice&target=xuid(2533274800000002)"
    );
    let refused = r#"{"isAllowed":false,"reasons":[{"reason":"PrivilegeRestrictsTarget","restrictedPrivilege":"Communications"}]}"#;
    let j = Json::parse(&merge_privacy("GET", &path, &ours("GET", &path, ""), refused).unwrap())
        .unwrap();
    assert_eq!(j.get("isAllowed"), &Json::Bool(false));
    assert_eq!(
        j.get("reasons").as_arr()[0].get("reason").as_str(),
        Some("PrivilegeRestrictsTarget")
    );
    // Allowed there, but not here: ours stands.
    let path = format!(
        "{me}/permission/validate?setting=CommunicateUsingVoice&target=xuid(2533274800000003)"
    );
    let j = Json::parse(
        &merge_privacy(
            "GET",
            &path,
            &ours("GET", &path, ""),
            r#"{"isAllowed":true}"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(j.get("isAllowed"), &Json::Bool(false));

    let path = format!("{me}/permission/validate");
    let body = r#"{"users":[{"xuid":"2533274800000002"},{"xuid":"2533274800000003"}],"permissions":["PlayMultiplayer","CommunicateUsingVoice"]}"#;
    let real = r#"{"responses":[{"user":{"xuid":"2533274800000002"},"permissions":[{"isAllowed":false,"reasons":[{"reason":"BlockListRestrictsTarget"}]},{"isAllowed":false,"reasons":[{"reason":"BlockListRestrictsTarget"}]}]},{"user":{"xuid":"2533274800000003"},"permissions":[{"isAllowed":true},{"isAllowed":true}]}]}"#;
    let j = Json::parse(&merge_privacy("POST", &path, &ours("POST", &path, body), real).unwrap())
        .unwrap();
    let answers: Vec<Vec<bool>> = j
        .get("responses")
        .as_arr()
        .iter()
        .map(|r| {
            r.get("permissions")
                .as_arr()
                .iter()
                .map(|p| p.get("isAllowed") == &Json::Bool(true))
                .collect()
        })
        .collect();
    assert_eq!(answers, [[false, false], [true, false]]);
    assert_eq!(
        merge_privacy("GET", "/users/xuid(1)/people", "{}", "{}"),
        None
    );
}

#[test]
fn unknown_paths_are_not_found() {
    assert_eq!(call("social", "GET", "/users/xuid(1)/summary", "").0, 404);
    assert_eq!(
        call("profile", "DELETE", "/users/batch/profile/settings", "").0,
        404
    );
    assert_eq!(parse_xuid("xuid(42)"), Some(42));
    assert_eq!(parse_xuid("xuid%2842%29"), Some(42));
    assert_eq!(parse_xuid("gt(42)"), None);
}

#[test]
fn percent_encoded_queries_and_empty_presence_batch() {
    let mut d = dir();
    d.peers[1].quiet = true;
    let (status, text) = route(
        "privacy",
        "GET",
        "/users/xuid(2533274800000001)/permission/validate?setting=CommunicateUsingVoice&target=xuid%282533274800000003%29",
        &Json::Null,
        &d,
    );
    assert_eq!(status, 200);
    assert_eq!(
        Json::parse(&text).unwrap().get("isAllowed"),
        &Json::Bool(false)
    );

    let (status, j) = call(
        "profile",
        "GET",
        "/users/me/profile/settings?settings=Gamertag%2CGameDisplayName",
        "",
    );
    assert_eq!(status, 200);
    assert_eq!(
        j.get("profileUsers").as_arr()[0]
            .get("settings")
            .as_arr()
            .len(),
        2
    );

    let (status, j) = call("userpresence", "POST", "/users/batch", r#"{"users":[]}"#);
    assert_eq!(status, 200);
    assert!(j.as_arr().is_empty());

    // Empty or whitespace-padded profile settings queries fall back cleanly.
    let (status, j) = call("profile", "GET", "/users/me/profile/settings?settings=", "");
    assert_eq!(status, 200);
    assert_eq!(
        j.get("profileUsers").as_arr()[0]
            .get("settings")
            .as_arr()
            .len(),
        SETTINGS.len()
    );
    let (status, j) = call(
        "profile",
        "GET",
        "/users/me/profile/settings?settings=%20Gamertag%20,%20GameDisplayName%20,",
        "",
    );
    assert_eq!(status, 200);
    assert_eq!(
        j.get("profileUsers").as_arr()[0]
            .get("settings")
            .as_arr()
            .len(),
        2
    );
}

#[test]
fn communicate_using_permission_prefix_check() {
    for (perm, expected) in [
        ("CommunicateUsingVoice", true),
        ("COMMUNICATEUSINGTEXT", true),
        ("communicateusing", true),
        ("PlayMultiplayer", false),
        ("short", false),
        ("", false),
        ("Communicate\u{00e9}1234", false),
        ("x\u{0130}mmunicateusing", false),
        ("CommunicateUsing\u{00e9}", true),
        (
            "\u{00e9}\u{00e9}\u{00e9}\u{00e9}\u{00e9}\u{00e9}\u{00e9}\u{00e9}",
            false,
        ),
    ] {
        assert_eq!(
            is_communicate_using_permission(perm),
            expected,
            "permission={perm:?}"
        );
    }
}

#[test]
fn merge_privacy_dedups_and_preserves_order_and_rejects_long_path() {
    let ours = r#"{"users":[{"xuid":"100"},{"xuid":200}]}"#;
    let real = r#"{"users":[{"xuid":"200"},{"xuid":"300"},{"xuid":"300"},{"xuid":"bad"}]}"#;
    let merged = merge_privacy("GET", "/users/me/people/avoid", ours, real);
    assert_eq!(
        merged.as_deref(),
        Some(r#"{"users":[{"xuid":"100"},{"xuid":200},{"xuid":"300"}]}"#)
    );
    assert_eq!(
        merge_privacy("GET", "/users/me/people/avoid/extra", ours, real),
        None
    );
}
