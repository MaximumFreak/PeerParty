use super::*;

#[test]
fn creates_and_mutates_custom_lobby_via_ssc() {
    let (code, created) = handle_ssc("create_custom_game_lobby", &Json::obj(vec![]));
    assert_eq!(code, 200);
    assert_eq!(created.get_u64("return_code"), Some(0));
    assert!(created.get("body").get("lobby").get_str("Code").is_some());

    let (code2, updated) = handle_ssc(
        "add_custom_game_bot",
        &Json::obj(vec![
            ("TeamIndex", Json::int(1)),
            ("CharacterSlug", Json::str("fighter_a")),
        ]),
    );
    assert_eq!(code2, 200);
    assert_eq!(
        updated
            .get("body")
            .get("lobby")
            .get("Players")
            .as_arr()
            .len(),
        2
    );
}

#[test]
fn insert_lobby_bounded_caps_capacity() {
    let mut st = LobbyState::default();
    for i in 0..=MAX_LOBBIES + 4 {
        let mut l = HydraLobby::new_local(format!("acct-{i}"), true);
        l.lobby_id = format!("lobby-{i}");
        insert_lobby_bounded(&mut st, l);
    }
    assert_eq!(st.lobbies.len(), MAX_LOBBIES);
    assert!(st.active_lobby_id.is_some());
}

#[test]
fn mark_match_notified_deduplicates_and_caps_capacity() {
    let mut st = LobbyState::default();
    assert!(mark_match_notified(&mut st, "match-0"));
    assert!(!mark_match_notified(&mut st, "match-0"));
    for i in 1..=MAX_LOBBIES + 4 {
        assert!(mark_match_notified(&mut st, &format!("match-{i}")));
    }
    assert_eq!(st.notified_matches.len(), MAX_LOBBIES);
}

#[test]
fn promote_and_kick_require_lobby_leader() {
    let mut l = HydraLobby::new_local("leader".into(), true);
    l.members.push(LobbyMember::new("member-a".into(), 1));
    l.members.push(LobbyMember::new("member-b".into(), 1));

    let promote_a = Json::obj(vec![("AccountId", Json::str("member-a"))]);
    assert!(
        apply_lobby_mutation(&mut l, "promote_to_lobby_leader", "member-a", &promote_a).is_err()
    );
    assert_eq!(l.leader_id, "leader");

    let kick_b = Json::obj(vec![("AccountId", Json::str("member-b"))]);
    assert!(apply_lobby_mutation(&mut l, "kick_from_lobby", "member-a", &kick_b).is_err());
    assert!(l.members.iter().any(|m| m.account_id == "member-b"));

    assert!(apply_lobby_mutation(&mut l, "kick_from_lobby", "leader", &kick_b).is_ok());
    assert!(!l.members.iter().any(|m| m.account_id == "member-b"));

    assert!(apply_lobby_mutation(&mut l, "promote_to_lobby_leader", "leader", &promote_a).is_ok());
    assert_eq!(l.leader_id, "member-a");
}

#[test]
fn add_custom_game_bot_respects_total_member_cap() {
    let mut l = HydraLobby::new_local("p1".into(), true);
    l.members.push(LobbyMember::new("p2".into(), 1));
    let body = Json::obj(vec![
        ("TeamIndex", Json::int(1)),
        ("CharacterSlug", Json::str("fighter_a")),
    ]);

    for _ in 0..MAX_BOTS + 2 {
        assert!(apply_lobby_mutation(&mut l, "add_custom_game_bot", "p1", &body).is_ok());
    }
    assert_eq!(l.members.len(), MAX_LOBBY_MEMBERS);
    assert_eq!(
        l.members.iter().filter(|m| m.is_bot).count(),
        MAX_LOBBY_MEMBERS - 2
    );
}
