use super::*;
use crate::rallyhere::tests_support::temp_dir;

fn take(method: &str, path: &str, body: &str) -> Option<(Resource, Json)> {
    filter(method, path, body.as_bytes()).unwrap_or_else(|(r, e)| panic!("{r:?} dropped: {e}"))
}

fn dropped(method: &str, path: &str, body: &str) -> String {
    match filter(method, path, body.as_bytes()) {
        Err((_, why)) => why.to_string(),
        Ok(v) => panic!("kept {v:?}"),
    }
}

/// A made-up service's template list, with fields nobody asked for.
const TEMPLATES: &str = r#"{"templates": {
        "example_party": {"session_type": "example_party", "engine_session_type": "example_party",
          "can_be_created_by_players_directly": true, "players_per_team": 4, "custom_data": null,
          "owner_player_uuid": "11111111-2222-3333-4444-555555555555", "internal_note": "x",
          "platform_templates": {"Steam": {"platform": "Steam", "platform_id": 5, "platform_session_type": "p", "secret": "s"}}},
        "example_broken": {"num_teams": "two"},
        "_note": {"joinable": true}}}"#;

#[test]
fn templates_keep_their_known_fields_only() {
    let (r, v) = take("GET", "/session/v1/template", TEMPLATES).unwrap();
    assert_eq!(r, Resource::Templates);
    let t = v.get("example_party");
    assert_eq!(t.get("players_per_team").as_i64(), Some(4));
    assert_eq!(
        t.get("platform_templates")
            .get("Steam")
            .get("platform_id")
            .as_i64(),
        Some(5)
    );
    for gone in ["owner_player_uuid", "internal_note", "custom_data"] {
        assert!(t.get(gone).is_null(), "{gone} kept");
    }
    assert!(
        t.get("platform_templates")
            .get("Steam")
            .get("secret")
            .is_null()
    );
    assert!(
        v.get("example_broken").is_null(),
        "a template that doesn't validate is left out"
    );
    assert!(v.get("_note").is_null());
    assert!(!v.to_string().contains("1111"), "no id");
    // What is written reads back as a template file of the config folder.
    assert_eq!(config::templates_value(&v).unwrap().len(), 1);
    // The ETag's 304 has no body: nothing to keep.
    assert_eq!(take("GET", "/session/v1/template", ""), None);
    assert_eq!(
        take("POST", "/session/v1/template", TEMPLATES),
        None,
        "only a read"
    );
}

#[test]
fn kv_comes_from_kvs_and_a_flat_object_is_dropped() {
    let (r, v) = take("GET", "/config/v2/kv?x=1", r#"{"kvs": {"motd": "hello", "n": 5, "_c": "note"}, "kick_before_hint": "2020-01-01T00:00:00Z"}"#).unwrap();
    assert_eq!(r, Resource::Kv);
    assert_eq!(
        v.to_string(),
        r#"{"motd":"hello"}"#,
        "strings only; the hint is no kv"
    );
    assert!(
        dropped(
            "GET",
            "/config/v2/kv",
            r#"{"motd": "hello", "feature": "on"}"#
        )
        .contains("no kvs"),
        "a flat object can't be told from an error body"
    );
    assert_eq!(
        take("GET", "/config/v2/kv", r#"{"kvs": {}}"#),
        None,
        "nothing to keep"
    );
    let long = "x".repeat(config::MAX_STR + 1);
    let (_, v) = take(
        "GET",
        "/config/v2/kv",
        &format!(r#"{{"kvs": {{"a": "{long}", "b": "v"}}}}"#),
    )
    .unwrap();
    assert_eq!(
        v.to_string(),
        r#"{"b":"v"}"#,
        "an entry over the bound is left out"
    );
}

#[test]
fn regions_keep_their_known_fields_and_the_first_page_only() {
    let body = r#"{"regions": [{"region_id": "eu", "sort_order": 2, "custom_only": false, "description": "Europe", "ip": "203.0.113.9", "ping_host": "x.example.test"},
            {"sort_order": 3}, {"region_id": "us", "description": null}], "cursor": 2}"#;
    let (r, v) = take("GET", "/session/v1/regions", body).unwrap();
    assert_eq!(r, Resource::Regions);
    assert_eq!(
        v.to_string(),
        r#"[{"region_id":"eu","sort_order":2,"custom_only":false,"description":"Europe"},{"region_id":"us"}]"#
    );
    assert_eq!(
        take("GET", "/session/v1/regions?cursor=0", body).map(|(r, _)| r),
        Some(Resource::Regions)
    );
    assert_eq!(
        take("GET", "/session/v1/regions?cursor=2&page_size=10", body),
        None,
        "a later page would replace the list"
    );
}

/// A made-up instance as the service answers it, every value the session's own.
const INSTANCE: &str = r#"{"instance_id": "a1b2c3", "host_type": "player", "host_player_uuid": "11111111-2222-3333-4444-555555555555",
        "join_status": "joinable", "version": "1.2.3", "match_id": "m-77", "created": "2026-11-27T10:00:00Z",
        "instance_startup_params": {"map": "/Game/Maps/Example", "mode": "example", "misc_params": "?Name=Player1", "extra": {"seed": "42"}, "count": 3},
        "join_params": {"public_conn_str": "203.0.113.9:7777", "private_conn_str": "192.168.1.20:7777",
          "custom_data": {"rh.SessionSecurityToken": "0123456789abcdef0123456789abcdef"}, "other": "x"}}"#;

#[test]
fn an_instance_keeps_its_keys_with_every_value_blanked() {
    let (r, v) = take("POST", "/session/v1/session/s-1/instance", INSTANCE).unwrap();
    assert_eq!(r, Resource::Instance);
    assert_eq!(
        v.to_string(),
        r#"{"instance_startup_params":{"map":"","mode":"","misc_params":"","extra":{"seed":""}},"join_params":{"custom_data":{"rh.SessionSecurityToken":""},"private_conn_str":"","public_conn_str":""}}"#
    );
    for secret in [
        "a1b2", "1111", "203.0", "192.168", "0123", "Player1", "m-77", "1.2.3", "2026", "Example",
    ] {
        assert!(!v.to_string().contains(secret), "{secret} kept");
    }
    // A session's instance, on the session routes.
    let session = format!(
        r#"{{"session_id": "s-1", "type": "example_party", "instance": {INSTANCE}, "teams": []}}"#
    );
    for (m, p) in [
        ("GET", "/session/v1/session/s-1"),
        ("PATCH", "/session/v1/session/s-1"),
        ("POST", "/session/v1/session"),
        ("POST", "/session/v1/session/s-1/player/me"),
    ] {
        assert_eq!(
            take(m, p, &session),
            Some((Resource::Instance, v.clone())),
            "{m} {p}"
        );
    }
    assert_eq!(
        take("GET", "/session/v1/session/s-1", r#"{"session_id": "s-1"}"#),
        None,
        "no instance yet"
    );
    assert_eq!(
        take("DELETE", "/session/v1/session/s-1/instance", INSTANCE),
        None
    );
    assert_eq!(
        take(
            "POST",
            "/session/v1/session/s-1/instance/health",
            r#"{"updated_instance_health": "healthy"}"#
        ),
        None
    );
}

#[test]
fn keys_that_name_a_player_or_an_address_are_dropped() {
    for personal in [
        "11111111-2222-3333-4444-555555555555",
        "{11111111-2222-3333-4444-555555555555}",
        "player.11111111-2222-3333-4444-555555555555.team",
        "0123456789abcdef",
        "76561190000000001",
        "eos:0123456789abcdef0123456789abcdef",
        "203.0.113.9",
        "203.0.113.9:7777",
        "host_198.51.100.20",
        "2001:db8::1",
        "[2001:db8::1]:7777",
        "fe80::1%4",
    ] {
        assert!(personal_key(personal), "{personal}");
    }
    for field in [
        "rh.SessionSecurityToken",
        "map",
        "misc_params",
        "deadbeef",
        "team-1",
        "version.1.2.3",
        "v1.2",
        "a:b:c",
        "ab:cd",
        "max_players_16",
    ] {
        assert!(!personal_key(field), "{field}");
    }
    let body = r#"{"instance_startup_params": {"map": "", "203.0.113.9": "x", "extra": {"seed": "1", "11111111-2222-3333-4444-555555555555": "ready"}},
            "join_params": {"custom_data": {"rh.SessionSecurityToken": "t", "0123456789abcdef0123": "p", "[2001:db8::1]:7777": "a"}}}"#;
    let (_, v) = take("PATCH", "/session/v1/session/s/instance", body).unwrap();
    assert_eq!(
        v.to_string(),
        r#"{"instance_startup_params":{"map":"","extra":{"seed":""}},"join_params":{"custom_data":{"rh.SessionSecurityToken":""}}}"#
    );
}

#[test]
fn personal_routes_are_never_watched_or_kept() {
    let tokens = r#"{"access_token": "eyJ.x.y", "refresh_token": "r", "kvs": {"a": "b"}, "templates": {"t": {}}}"#;
    for path in [
        "/users/v1/login",
        "/users/v2/player/x/links",
        "/inventory/v1/player/me/inventory",
        "/friends/v2/player/x/friend",
        "/presence/v1/player/me/presence",
        "/session/v1/player/me/session",
        "/notification/v1/player/x/stream/notification/lp",
    ] {
        assert_eq!(route(path), None, "{path}");
        assert_eq!(take("GET", path, tokens), None, "{path}");
    }
}

#[test]
fn an_error_or_a_wrong_shape_is_dropped() {
    let error = r#"{"auth_success": true, "error_code": "session_not_found", "desc": "Session not found."}"#;
    for path in [
        "/session/v1/template",
        "/config/v2/kv",
        "/session/v1/regions",
        "/session/v1/session/s/instance",
    ] {
        assert!(!dropped("GET", path, error).is_empty(), "{path}");
    }
    for all_strings in [
        r#"{"error_code": "x", "desc": "y"}"#,
        r#"{"detail": "Not Found"}"#,
        r#"{"message": "Forbidden"}"#,
    ] {
        for path in [
            "/session/v1/template",
            "/config/v2/kv",
            "/session/v1/regions",
            "/session/v1/session/s/instance",
        ] {
            assert!(
                !dropped("GET", path, all_strings).is_empty(),
                "{path} {all_strings}"
            );
        }
    }
    assert!(!dropped("GET", "/session/v1/template", r#"{"templates": []}"#).is_empty());
    assert!(
        !dropped(
            "GET",
            "/session/v1/template",
            r#"{"templates": {"t": {"num_teams": -1}}}"#
        )
        .is_empty()
    );
    assert!(
        !dropped(
            "GET",
            "/session/v1/regions",
            r#"{"regions": [{"region_id": 5}]}"#
        )
        .is_empty()
    );
    assert!(!dropped("GET", "/session/v1/template", "[1]").is_empty());
    assert!(!dropped("GET", "/session/v1/template", "<html>").is_empty());
    assert!(dropped("GET", "/session/v1/template", "\u{fffd}").contains("not JSON"));
    assert!(filter("GET", "/session/v1/template", &[0xff, 0xfe]).is_err());
}

#[test]
fn bounds_refuse_an_answer() {
    let big = format!(r#"{{"kvs": {{"a": "{}"}}}}"#, " ".repeat(MAX_BODY));
    assert!(dropped("GET", "/config/v2/kv", &big).contains("larger"));
    let kv = |n: usize| {
        format!(
            r#"{{"kvs": {{{}}}}}"#,
            (0..n)
                .map(|i| format!("\"k{i}\": \"v\""))
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    assert!(take("GET", "/config/v2/kv", &kv(config::MAX_KV)).is_some());
    assert!(dropped("GET", "/config/v2/kv", &kv(config::MAX_KV + 1)).contains("more than"));
    let templates = |n: usize| {
        format!(
            r#"{{"templates": {{{}}}}}"#,
            (0..n)
                .map(|i| format!("\"t{i}\": {{}}"))
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    assert!(
        take(
            "GET",
            "/session/v1/template",
            &templates(config::MAX_TEMPLATES)
        )
        .is_some()
    );
    assert!(
        dropped(
            "GET",
            "/session/v1/template",
            &templates(config::MAX_TEMPLATES + 1)
        )
        .contains("more than")
    );
    let regions = |n: usize| {
        format!(
            r#"{{"regions": [{}]}}"#,
            (0..n)
                .map(|i| format!("{{\"region_id\": \"r{i}\"}}"))
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    assert!(take("GET", "/session/v1/regions", &regions(config::MAX_REGIONS)).is_some());
    assert!(
        dropped(
            "GET",
            "/session/v1/regions",
            &regions(config::MAX_REGIONS + 1)
        )
        .contains("more than")
    );
    let params = |n: usize| {
        format!(
            r#"{{"instance_startup_params": {{{}}}}}"#,
            (0..n)
                .map(|i| format!("\"k{i}\": \"v\""))
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    assert!(
        take(
            "GET",
            "/session/v1/session/s/instance",
            &params(config::MAX_KV)
        )
        .is_some()
    );
    assert!(
        dropped(
            "GET",
            "/session/v1/session/s/instance",
            &params(config::MAX_KV + 1)
        )
        .contains("more than")
    );
}

#[test]
fn files_are_written_atomically_once_and_validated() {
    let dir = temp_dir("harvest-write");
    let (r, v) = take("GET", "/config/v2/kv", r#"{"kvs": {"motd": "hello"}}"#).unwrap();
    assert_eq!(keep(&dir, r, v.clone()), Ok(true));
    let path = config::KV_FILE.path(&dir);
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        r#"{"motd":"hello"}"#
    );
    assert_eq!(
        keep(&dir, r, v),
        Ok(false),
        "an identical file isn't rewritten"
    );
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), stamp);
    let names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["kv.json"], "no temporary file left");
    // Never written without validating.
    assert!(keep(&dir, Resource::Kv, Json::parse(r#"{"a": 1}"#).unwrap()).is_err());
    assert!(
        keep(
            &dir,
            Resource::Regions,
            Json::parse(r#"[{"description": "x"}]"#).unwrap()
        )
        .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        r#"{"motd":"hello"}"#
    );
    // The instance shape grows with what is seen, and keeps what it had.
    let first = take(
        "POST",
        "/session/v1/session/s/instance",
        r#"{"instance_startup_params": {"map": "m", "extra": {"a": "1"}}}"#,
    )
    .unwrap()
    .1;
    let then = take("PATCH", "/session/v1/session/s/instance", r#"{"instance_startup_params": {"mode": "x", "extra": {"b": "2"}}, "join_params": {"public_conn_str": "198.51.100.1:1"}}"#).unwrap().1;
    assert_eq!(keep(&dir, Resource::Instance, first), Ok(true));
    assert_eq!(keep(&dir, Resource::Instance, then.clone()), Ok(true));
    assert_eq!(
        std::fs::read_to_string(config::INSTANCE_FILE.path(&dir)).unwrap(),
        r#"{"instance_startup_params":{"map":"","extra":{"a":"","b":""},"mode":""},"join_params":{"public_conn_str":""}}"#
    );
    assert_eq!(
        keep(&dir, Resource::Instance, then),
        Ok(false),
        "nothing new"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nothing_is_written_outside_official_mode() {
    let dir = temp_dir("harvest-lan");
    observe(
        false,
        Some(&dir),
        "GET",
        "/config/v2/kv",
        br#"{"kvs": {"motd": "hello"}}"#,
    );
    assert!(!config::KV_FILE.path(&dir).exists());
    observe(
        true,
        Some(&dir),
        "GET",
        "/config/v2/kv",
        br#"{"kvs": {"motd": "hello"}}"#,
    );
    assert!(
        config::KV_FILE.path(&dir).exists(),
        "in the folder of its API"
    );
    // A later error answer leaves the file as it was.
    observe(
        true,
        Some(&dir),
        "GET",
        "/config/v2/kv",
        br#"{"auth_success": false, "error_code": "unauthorized"}"#,
    );
    observe(true, Some(&dir), "GET", "/config/v2/kv", b"");
    assert_eq!(
        std::fs::read_to_string(config::KV_FILE.path(&dir)).unwrap(),
        r#"{"motd":"hello"}"#
    );
    // This thread has no test setup and the run's mode is LAN: nothing is watched.
    assert!(!active());
    assert!(!watches("api.example.test", "/config/v2/kv"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Writes `text` as `r`'s file under `dir`.
fn put(dir: &Path, r: Resource, text: &str) {
    let path = r.file().path(dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

#[test]
fn title_data_is_read_per_resource_from_the_first_folder_that_has_it() {
    let base = temp_dir("title-data");
    let (mine, harvested) = (base.join("config"), base.join("harvested"));
    let all = || resolve(&[(Some(&mine), "config"), (Some(&harvested), "harvested")]);
    assert_eq!(all(), TitleData::default(), "nothing anywhere");
    assert_eq!(
        resolve(&[(None, "config")]),
        TitleData::default(),
        "no folder"
    );
    // Only what official mode kept.
    put(&harvested, Resource::Templates, r#"{"harvested_party":{}}"#);
    put(&harvested, Resource::Kv, r#"{"motd":"harvested"}"#);
    put(&harvested, Resource::Regions, r#"[{"region_id":"eu"}]"#);
    put(
        &harvested,
        Resource::Instance,
        r#"{"join_params":{"public_conn_str":""}}"#,
    );
    let d = all();
    assert_eq!(
        (
            d.templates[0].0.as_str(),
            d.kv[0].1.as_str(),
            d.regions.len(),
            d.instance.join[0].0.as_str()
        ),
        ("harvested_party", "harvested", 1, "public_conn_str")
    );
    // The player's own file comes first, per resource.
    put(&mine, Resource::Kv, r#"{"motd":"mine"}"#);
    let d = all();
    assert_eq!(d.kv[0].1, "mine");
    assert_eq!(
        d.templates[0].0, "harvested_party",
        "per resource: the player has no templates"
    );
    // A file in the old flat layout is no file.
    std::fs::write(mine.join("template.json"), r#"{"flat_party":{}}"#).unwrap();
    assert_eq!(all().templates[0].0, "harvested_party");
    // A refused file counts as absent; an oversized one too.
    put(&mine, Resource::Kv, r#"{"motd": 1}"#);
    assert_eq!(all().kv[0].1, "harvested");
    put(
        &harvested,
        Resource::Kv,
        &" ".repeat(config::MAX_FILE as usize + 1),
    );
    assert!(all().kv.is_empty());
    put(&harvested, Resource::Regions, "[");
    assert!(all().regions.is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn blank_map_dedups_preserves_order_and_enforces_cap() {
    let pairs = vec![
        ("b".into(), Json::str("one")),
        ("a".into(), Json::str("two")),
        ("b".into(), Json::str("three")),
        ("c".into(), Json::str("four")),
        ("a".into(), Json::str("five")),
    ];
    let res = blank_map(&pairs);
    let expected = Json::Obj(vec![
        ("b".into(), Json::str("")),
        ("a".into(), Json::str("")),
        ("c".into(), Json::str("")),
    ]);
    assert_eq!(res, Ok(expected));
    if let Ok(obj) = &res {
        assert_eq!(obj.get("b").as_str(), Some(""));
        assert_eq!(obj.get("a").as_str(), Some(""));
        assert_eq!(obj.get("c").as_str(), Some(""));
    }

    let exact: Vec<(String, Json)> = (0..config::MAX_KV)
        .map(|i| (format!("k{i}"), Json::str("v")))
        .collect();
    let ok = blank_map(&exact);
    assert!(matches!(&ok, Ok(Json::Obj(v)) if v.len() == config::MAX_KV));

    let mut over = exact;
    over.push(("k0".into(), Json::str("dup")));
    assert_eq!(
        blank_map(&over),
        Err(HarvestError::TooManyEntries(config::MAX_KV))
    );
}
