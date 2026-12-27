use super::*;

#[test]
fn presence_value_matches_first_key_hit_miss_empty_and_duplicate() {
    let mut s = State::default();
    let peer = PeerId([1; 16]);
    s.presence.insert(
        peer,
        vec![
            ("first".into(), "one".into()),
            ("empty".into(), String::new()),
            ("dup".into(), "first_val".into()),
            ("dup".into(), "second_val".into()),
        ],
    );

    assert_eq!(presence_value_in(&s, peer, "first").as_deref(), Some("one"));
    assert_eq!(presence_value_in(&s, peer, "empty").as_deref(), Some(""));
    assert_eq!(
        presence_value_in(&s, peer, "dup").as_deref(),
        Some("first_val")
    );
    assert_eq!(presence_value_in(&s, peer, "missing"), None);
    assert_eq!(presence_value_in(&s, PeerId([9; 16]), "first"), None);
}

#[test]
fn find_peer_by_presence_excludes_self_and_disconnected_peers() {
    let mut s = State::default();
    let me = PeerId([1; 16]);
    let disconnected = PeerId([2; 16]);
    let key = "peerparty:xuid";
    let val = "123456";

    s.presence.insert(me, vec![(key.into(), val.into())]);
    s.presence
        .insert(disconnected, vec![(key.into(), val.into())]);

    // Self is excluded and peers not in s.peers are excluded.
    assert_eq!(find_peer_by_presence_in(&s, me, key, val), None);
    assert_eq!(find_peer_by_presence_in(&s, me, key, "other"), None);
}

#[test]
fn peers_matching_presence_ci_excludes_self_and_disconnected_peers() {
    let mut s = State::default();
    let me = PeerId([1; 16]);
    let disconnected = PeerId([2; 16]);
    let key = "peerparty:host";
    let val = "aabbccdd";

    s.presence.insert(me, vec![(key.into(), val.into())]);
    s.presence
        .insert(disconnected, vec![(key.into(), "AABBCCDD".into())]);

    assert!(peers_matching_presence_ci_in(&s, me, key, val).is_empty());
    assert!(peers_matching_presence_ci_in(&s, me, key, "other").is_empty());
}

#[test]
fn lan_helpers_handle_self_and_missing_peer_without_connecting() {
    let port = crate::test_ports::claim(1);
    let Ok(lan) = Lan::start(Options {
        game: "test-presence-helpers".into(),
        identity: Identity::ephemeral("presence-helper-test"),
        discovery_port: port,
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: false,
        public_voice: None,
    }) else {
        panic!("Lan::start must succeed in test");
    };
    let me = lan.me();
    let missing = PeerId([0xEE; 16]);

    assert!(lan.has_peer(me));
    assert!(!lan.has_peer(missing));
    assert!(!lan.any_peer_has_ip(IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 1))));
    assert!(
        lan.peers_matching_presence_ci("peerparty:host", "deadbeef")
            .is_empty()
    );
    assert_eq!(lan.presence_value(missing, "peerparty:version"), None);
    assert!(lan.peer_ids().is_empty());
    assert_eq!(lan.find_peer(|_| true), None);
    assert_eq!(lan.find_peer_with_name(|_| true), None);
    assert!(lan.presence_values_with_prefix("dw:").is_empty());
    assert!(!lan.any_presence_with_prefix("dw:", |_| true));
    lan.shutdown();
}

#[test]
fn prefix_helpers_exclude_self_and_disconnected_peers() {
    let mut s = State::default();
    let me = PeerId([1; 16]);
    let disconnected = PeerId([2; 16]);
    s.presence.insert(me, vec![("dw:1".into(), "self".into())]);
    s.presence
        .insert(disconnected, vec![("dw:2".into(), "gone".into())]);

    assert!(presence_values_with_prefix_in(&s, me, "dw:").is_empty());
    assert!(!any_presence_with_prefix_in(&s, me, "dw:", |_| true));
}
