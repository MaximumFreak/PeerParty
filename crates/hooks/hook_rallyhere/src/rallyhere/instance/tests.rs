use super::*;
use crate::rallyhere::config;
use crate::rallyhere::instance_view::{for_reader, reach_with, rewrite};
use peerparty_core::PeerId;
use peerparty_core::fwd::Forwarder;

fn ip(s: &str) -> Ipv4Addr {
    s.parse().unwrap()
}

fn json(s: &str) -> Json {
    Json::parse(s).unwrap()
}

#[test]
fn the_ip_is_replaced_and_the_scheme_the_port_and_the_suffix_are_kept() {
    let to = ip("10.0.0.5");
    assert_eq!(rewrite("127.0.0.1:7777", to), "10.0.0.5:7777");
    assert_eq!(rewrite("0.0.0.0:7777", to), "10.0.0.5:7777");
    assert_eq!(
        rewrite("192.168.1.20:7777?name=x#y", to),
        "10.0.0.5:7777?name=x#y"
    );
    assert_eq!(rewrite("udp://127.0.0.1:7777", to), "udp://10.0.0.5:7777");
    assert_eq!(
        rewrite("unreal://0.0.0.0:7777/Game?opt=1", to),
        "unreal://10.0.0.5:7777/Game?opt=1"
    );
}

#[test]
fn anything_that_is_not_an_ipv4_and_port_passes_unchanged() {
    let to = ip("10.0.0.5");
    for s in [
        "unreal://EOS:0123456789abcdef0123456789abcdef:GameNetDriver:7",
        "EOS:0123456789abcdef0123456789abcdef:GameNetDriver:1",
        "example.test:7777",
        "localhost:7777",
        "127.0.0.1",
        "127.0.0.1:",
        "127.0.0.1:99999",
        "127.0.0.1:x",
        "999.0.0.1:7777",
        "::1:7777",
        "[::1]:7777",
        "",
        "://127.0.0.1:7777",
        "a b://127.0.0.1:7777",
    ] {
        assert_eq!(rewrite(s, to), s, "{s}");
        assert!(!owns(s, &[ip("127.0.0.1")]), "{s}");
    }
}

#[test]
fn a_connection_string_is_the_hosts_own_by_its_ip() {
    let locals = [ip("192.168.1.20")];
    for s in [
        "127.0.0.1:7777",
        "0.0.0.0:7777",
        "192.168.1.20:7777",
        "udp://192.168.1.20:7777?x=1",
    ] {
        assert!(owns(s, &locals), "{s}");
    }
    for s in ["203.0.113.9:7777", "192.168.1.21:7777"] {
        assert!(!owns(s, &locals), "{s}");
    }
}

/// An instance as the host's copy stores it after its PATCH.
fn stored(body: &str, locals: &[Ipv4Addr]) -> Json {
    let old = json(r#"{"instance_id":"i","host_player_uuid":"u","join_status":"requested"}"#);
    patched(old.as_obj().to_vec(), &json(body), locals)
}

#[test]
fn the_host_marks_its_own_strings_and_a_reader_on_a_tunnel_gets_its_stand_in() {
    // The host's LAN address is 192.168.1.20: a reader through a tunnel can't use it.
    let raw = stored(
        r#"{"join_params":{"public_conn_str":"192.168.1.20:7777?team=1","private_conn_str":"unreal://EOS:0123456789abcdef0123456789abcdef:GameNetDriver:3","custom_data":{"k":"192.168.1.20:1"}}}"#,
        &[ip("192.168.1.20")],
    );
    let host = PeerId([7; 16]);
    let stand_in = Forwarder::address_of(host);
    let shown = for_reader(&raw, stand_in);
    let p = shown.get("join_params");
    assert_eq!(
        p.get("public_conn_str").as_str(),
        Some(format!("{stand_in}:7777?team=1").as_str())
    );
    assert_eq!(
        p.get("private_conn_str").as_str(),
        Some("unreal://EOS:0123456789abcdef0123456789abcdef:GameNetDriver:3")
    );
    assert_eq!(
        p.get("custom_data").get("k").as_str(),
        Some("192.168.1.20:1")
    );
    assert!(shown.get(MARK).is_null() && visible(raw.clone()).get(MARK).is_null());
    // A third-party server's address and a name aren't the host's: unchanged.
    let raw = stored(
        r#"{"join_params":{"public_conn_str":"203.0.113.9:7777","private_conn_str":"example.test:7777"}}"#,
        &[ip("192.168.1.20")],
    );
    let p = for_reader(&raw, stand_in);
    assert_eq!(
        (
            p.get("join_params").get("public_conn_str").as_str(),
            p.get("join_params").get("private_conn_str").as_str()
        ),
        (Some("203.0.113.9:7777"), Some("example.test:7777"))
    );
    // A later PATCH of one string re-decides it alone; the other keeps its mark.
    let both = stored(
        r#"{"join_params":{"public_conn_str":"127.0.0.1:1","private_conn_str":"0.0.0.0:2"}}"#,
        &[],
    );
    let then = patched(
        both.as_obj().to_vec(),
        &json(r#"{"join_params":{"public_conn_str":"203.0.113.9:1"}}"#),
        &[],
    );
    let p = for_reader(&then, stand_in);
    assert_eq!(
        (
            p.get("join_params").get("public_conn_str").as_str(),
            p.get("join_params").get("private_conn_str").as_str()
        ),
        (
            Some("203.0.113.9:1"),
            Some(format!("{stand_in}:2").as_str())
        )
    );
}

#[test]
fn an_instance_fits_a_public_session_unless_too_long_with_its_stand_ins() {
    // A full instance as a game hosts one, connection strings and token included.
    let mut full = stored(
        r#"{"join_status":"joinable","version":"1.0.123456","match_id":"0b2c5e9a-1111-4222-8333-444455556666",
          "join_params":{"public_conn_str":"192.168.1.20:7777","private_conn_str":"unreal://EOS:0123456789abcdef0123456789abcdef:GameNetDriver:3",
          "custom_data":{"rh.SessionSecurityToken":"0123456789abcdef0123456789abcdef"}}}"#,
        &[ip("192.168.1.20")],
    );
    if let Json::Obj(p) = &mut full {
        p.push(("instance_startup_params".into(), json(r#"{"map":"/Game/Maps/Example/ExampleMap_P","mode":"example_mode","misc_params":"?listen?bIsLanMatch=1"}"#)));
        p.push(("created".into(), Json::str("2026-11-27T10:00:00.000000Z")));
    }
    assert!(
        fits_public(&full.to_string()),
        "{} bytes",
        full.to_string().len()
    );
    // At the cap it fits; one byte over doesn't.
    let at = "x".repeat(PUBLIC_VALUE_BYTES_LONG);
    assert!(fits_public(&at) && !fits_public(&format!("{at}x")));
    // Addresses count as long as the stand-in our copy writes over them for a stranger.
    let near = format!(
        "{}\"1.2.3.4:7777\"",
        "x".repeat(PUBLIC_VALUE_BYTES_LONG - 20)
    );
    assert!(
        near.len() <= PUBLIC_VALUE_BYTES_LONG && !fits_public(&near),
        "{near}"
    );
}

/// Runs `f` with the title's instance defaults: `config`'s `instance`, an instance file.
fn with_defaults<R>(config: &str, f: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_DEFAULTS.with(|t| *t.borrow_mut() = None);
        }
    }
    let _reset = Reset;
    let d = config::instance_value(Json::parse(config).unwrap().get("instance")).unwrap();
    TEST_DEFAULTS.with(|t| *t.borrow_mut() = Some(d));
    f()
}

const DEFAULTS: &str = r#"{"instance": {
    "instance_startup_params": {"map": "", "mode": "", "misc_params": ""},
    "join_params": {"custom_data": {}, "private_conn_str": "", "public_conn_str": ""}}}"#;

#[test]
fn defaults_complete_what_the_game_sent_and_never_replace_it() {
    with_defaults(DEFAULTS, || {
        let sent = json(
            r#"{"instance_id":"i","instance_startup_params":{"map":"/Game/Maps/X","misc_params":"?a=1"},"join_params":{"public_conn_str":"1.2.3.4:7777","custom_data":{"k":"v"}}}"#,
        );
        let shown = visible(sent);
        assert_eq!(
            shown.get("instance_startup_params").to_string(),
            r#"{"map":"/Game/Maps/X","misc_params":"?a=1","mode":""}"#
        );
        assert_eq!(
            shown.get("join_params").to_string(),
            r#"{"public_conn_str":"1.2.3.4:7777","custom_data":{"k":"v"},"private_conn_str":""}"#
        );
        // Nothing sent yet: both objects are the defaults.
        let shown = visible(json(
            r#"{"instance_id":"i","own_conn":["public_conn_str"]}"#,
        ));
        assert_eq!(
            shown.get("instance_startup_params").to_string(),
            r#"{"map":"","mode":"","misc_params":""}"#
        );
        assert_eq!(
            shown.get("join_params").to_string(),
            r#"{"custom_data":{},"private_conn_str":"","public_conn_str":""}"#
        );
        assert!(shown.get(MARK).is_null(), "the marker stays private");
        // A sent object for a default string is still the game's.
        let shown = visible(json(
            r#"{"instance_startup_params":{"misc_params":{"a":"b"}}}"#,
        ));
        assert_eq!(
            shown
                .get("instance_startup_params")
                .get("misc_params")
                .get("a")
                .as_str(),
            Some("b")
        );
        // Not an object: not an instance, left alone.
        assert_eq!(visible(Json::Null), Json::Null);
    });
}

#[test]
fn without_defaults_the_output_is_unchanged() {
    let sent = json(r#"{"instance_id":"i","instance_startup_params":{"map":"m"},"own_conn":[]}"#);
    assert_eq!(
        visible(sent).to_string(),
        r#"{"instance_id":"i","instance_startup_params":{"map":"m"}}"#
    );
    assert_eq!(
        visible(json(r#"{"instance_id":"i"}"#)).to_string(),
        r#"{"instance_id":"i"}"#
    );
    with_defaults(
        r#"{"instance": {"join_params": {"custom_data": {}}}}"#,
        || {
            let shown = visible(json(r#"{"instance_id":"i"}"#));
            assert!(
                shown.get("instance_startup_params").is_null(),
                "one object configured, the other not invented"
            );
            assert_eq!(
                shown.get("join_params").to_string(),
                r#"{"custom_data":{}}"#
            );
        },
    );
}

#[test]
fn a_string_misc_params_is_kept_and_bounded() {
    let d = config::instance_value(&json(r#"{"instance_startup_params": {"extra": ""}}"#)).unwrap();
    let p = startup_params(
        &json(r#"{"map":"m","mode":"x","misc_params":"?listen","extra":"e","ignored":1}"#),
        &d,
    );
    assert_eq!(
        p.to_string(),
        r#"{"map":"m","mode":"x","misc_params":"?listen","extra":"e"}"#
    );
    let p = startup_params(
        &json(r#"{"misc_params":{"a":"b","c":{"no":1}},"map":{"x":1},"extra":{"k":"v"}}"#),
        &InstanceDefaults::default(),
    );
    assert_eq!(
        p.to_string(),
        r#"{"misc_params":{"a":"b"}}"#,
        "a map of text stays one, nothing else is invented"
    );
    let long = "x".repeat(MAX_VALUE + 50);
    let p = startup_params(
        &Json::obj(vec![
            ("misc_params", Json::str(long.clone())),
            ("map", Json::str(long)),
        ]),
        &InstanceDefaults::default(),
    );
    assert_eq!(p.get("misc_params").as_str().unwrap().len(), MAX_VALUE);
    assert!(p.get("map").as_str().unwrap().len() <= MAX_TEXT);
}

#[test]
fn a_reader_rewrites_the_hosts_strings_and_not_the_defaults() {
    with_defaults(
        r#"{"instance": {"join_params": {"private_conn_str": "", "public_conn_str": "", "custom_data": {}}}}"#,
        || {
            let raw = stored(
                r#"{"join_params":{"public_conn_str":"127.0.0.1:7777"}}"#,
                &[],
            );
            let shown = for_reader(&raw, ip("10.0.0.9"));
            assert_eq!(
                shown.get("join_params").get("public_conn_str").as_str(),
                Some("10.0.0.9:7777")
            );
            assert_eq!(
                shown.get("join_params").get("private_conn_str").as_str(),
                Some(""),
                "an empty default stays empty"
            );
            assert!(
                shown
                    .get("join_params")
                    .get("custom_data")
                    .as_obj()
                    .is_empty()
            );
            let first = for_reader(&json(r#"{"instance_id":"i"}"#), ip("10.0.0.9"));
            assert_eq!(
                first.get("join_params").get("public_conn_str").as_str(),
                Some(""),
                "present before the host patches"
            );
        },
    );
}

#[test]
fn a_hostile_instance_never_panics_the_rewrite() {
    // The owner's strings and marker are anything; the rewrite and the check hold.
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let pieces = [
        "127.0.0.1",
        ":",
        "7777",
        "://",
        "unreal",
        "é",
        "999",
        "0.0.0.0",
        "::",
        "[",
        "]",
        " ",
        "\u{0}",
        "1.2.3",
        "99999",
        "-1",
        "a",
        "/",
    ];
    for _ in 0..2000 {
        let s: String = (0..(next() % 12))
            .map(|_| pieces[next() as usize % pieces.len()])
            .collect();
        let out = rewrite(&s, ip("198.18.0.1"));
        assert!(out == s || address_in(&s).is_some(), "{s:?} -> {out:?}");
        let _ = owns(&s, &[ip("1.2.3.4")]);
        let raw = Json::obj(vec![
            (
                "join_params",
                Json::obj(vec![
                    ("public_conn_str", Json::str(&s)),
                    ("private_conn_str", Json::Int(5)),
                ]),
            ),
            (
                MARK,
                if next() % 2 == 0 {
                    Json::str(&s)
                } else {
                    Json::Arr(vec![
                        Json::str("public_conn_str"),
                        Json::Null,
                        Json::str(&s),
                    ])
                },
            ),
        ]);
        let shown = for_reader(&raw, ip("198.18.0.1"));
        assert!(shown.get(MARK).is_null());
    }
    for odd in [Json::Null, Json::str("x"), Json::Arr(vec![])] {
        let _ = for_reader(&odd, ip("198.18.0.1"));
    }
}

#[test]
fn virtual_lan_ip_is_marked_host_owned_and_preferred_in_reach() {
    let vip = ip("10.240.0.2");
    let locals = local_addrs_with(vec![ip("192.168.1.20")], Some(vip));
    assert_eq!(locals, vec![ip("192.168.1.20"), vip]);
    assert_eq!(local_addrs_with(locals.clone(), Some(vip)), locals);

    let raw = stored(
        r#"{"join_params":{"public_conn_str":"10.240.0.2:7777?team=1"}}"#,
        &locals,
    );
    let host = PeerId([9; 16]);
    let stand_in = Forwarder::address_of(host);
    let shown = for_reader(&raw, stand_in);
    assert_eq!(
        shown.get("join_params").get("public_conn_str").as_str(),
        Some(format!("{stand_in}:7777?team=1").as_str())
    );

    let peer_vip = ip("10.240.0.3");
    let lan_ip = ip("192.168.1.40");
    assert_eq!(
        reach_with(Some(peer_vip), Some(std::net::IpAddr::V4(lan_ip)), host),
        peer_vip
    );
    assert_eq!(
        reach_with(None, Some(std::net::IpAddr::V4(lan_ip)), host),
        lan_ip
    );
    assert_eq!(reach_with(None, None, host), stand_in);
}
