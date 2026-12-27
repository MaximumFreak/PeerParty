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
