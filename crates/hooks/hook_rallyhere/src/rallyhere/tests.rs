use super::*;

fn list(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn the_layer_is_on_only_with_hosts_and_not_switched_off() {
    // (switch, hosts known) -> decision
    assert_eq!(decide(None, true), Decision::On);
    assert_eq!(decide(Some(true), true), Decision::On);
    assert_eq!(decide(Some(false), true), Decision::Off);
    assert_eq!(decide(None, false), Decision::Off);
    assert_eq!(decide(Some(false), false), Decision::Off);
    assert_eq!(decide(Some(true), false), Decision::MissingHosts);
}

#[test]
fn hosts_come_from_the_environment_or_else_the_file() {
    let file = list(&["File.Example.Test"]);
    assert_eq!(pick_hosts(&[], &file), ["file.example.test"]);
    assert_eq!(
        pick_hosts(
            &list(&["a.example.test", "B.Example.Test:443", "a.example.test."]),
            &file
        ),
        ["a.example.test", "b.example.test"],
        "the environment replaces the file's"
    );
    assert!(pick_hosts(&[], &[]).is_empty(), "no host is built in");
    let many: Vec<String> = (0..40).map(|i| format!("h{i}.example.test")).collect();
    assert_eq!(pick_hosts(&many, &[]).len(), config::MAX_HOSTS);
}

#[test]
fn a_refused_config_keeps_the_layer_off() {
    let local = Config {
        hosts: list(&["local.example.test"]),
        ..Config::default()
    };
    assert!(
        choose_hosts(&[], Some(&Config::default())).is_empty(),
        "no hosts anywhere"
    );
    assert_eq!(choose_hosts(&[], Some(&local)), ["local.example.test"]);
    assert_eq!(
        choose_hosts(&list(&["env.example.test"]), Some(&local)),
        ["env.example.test"]
    );
    // config.json there but refused: off, whatever the environment says.
    assert!(choose_hosts(&list(&["env.example.test"]), None).is_empty());
}

#[test]
fn hosts_match_without_case_port_or_trailing_dot() {
    let hosts = list(&["api.example.test"]);
    for h in [
        "api.example.test",
        "API.Example.TEST",
        "api.example.test:8443",
        "api.example.test.",
        "Api.Example.Test.:443",
    ] {
        assert!(matches(&hosts, h), "{h}");
    }
    for h in [
        "",
        "example.test",
        "x.api.example.test",
        "api.example.test.evil.test",
    ] {
        assert!(!matches(&hosts, h), "{h}");
    }
    assert!(!matches(&[], "api.example.test"));
}

#[test]
fn without_hosts_nothing_is_answered() {
    // No config in the test environment: no hosts, so no lookup is redirected.
    assert!(!is_host("api.example.test"));
    assert_eq!(redirect("api.example.test"), None);
    assert!(!wanted());
}

#[test]
fn query_and_path_text_are_decoded() {
    assert_eq!(crate::util::http::percent_decode("a%20b+c%2"), "a b+c%2");
    assert_eq!(crate::util::http::url_decode("a%20b+c"), "a b c");
    assert_eq!(crate::util::http::url_decode("%zz%"), "%zz%");
    assert_eq!(
        query("/x?a=1&b=x%20y+z&c&d=%41"),
        [("a", "1"), ("b", "x y z"), ("c", ""), ("d", "A")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
    );
    assert!(query("/x").is_empty());
}

#[test]
fn an_unknown_route_gets_the_error_envelope() {
    let req = Request {
        method: "GET".into(),
        path: "/session/v1/session/abc/player/me/voip/token?x=1".into(),
        headers: vec![("Host".into(), "API.Example.Test:443".into())],
        body: Vec::new(),
    };
    let world = tests_support::test_world(PeerId([1; 16]), "Me", &[]);
    let r = route(
        &world,
        &Mutex::new("rallyhere.test.state", State::new(None)),
        &req,
    );
    assert_eq!(r.status, 404);
    let j = Json::parse(&r.body).unwrap();
    assert_eq!(j.get("auth_success"), &Json::Bool(true));
    assert_eq!(j.get("error_code").as_str(), Some("not_implemented"));
    assert!(j.get("desc").as_str().is_some_and(|d| !d.is_empty()));
    assert_eq!(
        error_body(false, "error_no_auth", "x"),
        r#"{"auth_success":false,"error_code":"error_no_auth","desc":"x"}"#
    );
}

#[test]
fn write_atomic_replaces_file_without_leaving_temp_files() {
    let dir = std::env::temp_dir().join(format!(
        "peerparty-rh-atomic-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let path = dir.join("sub").join("matches.json");
    crate::util::local_store::write_atomic(&path, b"[1]").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[1]");
    crate::util::local_store::write_atomic(&path, b"[1,2]").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[1,2]");
    let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(entries.len(), 1, "no leftover temp files");
    let _ = std::fs::remove_dir_all(&dir);
}
