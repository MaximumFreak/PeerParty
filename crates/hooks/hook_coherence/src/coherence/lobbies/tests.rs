use super::*;

static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn lobby_filter_evaluates_nested_logic_and_aggregations() {
    let lobby = LobbyRec {
        id: "lob-1".into(),
        name: "Coop Run".into(),
        region: "lan".into(),
        tag: "ranked".into(),
        max_players: 4,
        closed: false,
        unlisted: false,
        is_private: false,
        secret: String::new(),
        invite_permissions: "owner".into(),
        join_code: "ABC123".into(),
        hide_from_presence: false,
        max_reservations_per_req: 2,
        max_reservation_timeout_secs: 30,
        owner_id: "p1".into(),
        sim_slug: String::new(),
        room: None,
        players: vec![
            LobbyPlayerRec {
                player_id: "p1".into(),
                username: "a".into(),
                display_name: "a".into(),
                avatar_url: String::new(),
                attributes: vec![CloudAttr {
                    key: "mmr".into(),
                    val: Json::int(1200),
                    is_public: Some(true),
                    idx: Some("int1".into()),
                    aggr: Some("avg".into()),
                }],
            },
            LobbyPlayerRec {
                player_id: "p2".into(),
                username: "b".into(),
                display_name: "b".into(),
                avatar_url: String::new(),
                attributes: vec![CloudAttr {
                    key: "mmr".into(),
                    val: Json::int(1600),
                    is_public: Some(true),
                    idx: Some("int1".into()),
                    aggr: Some("avg".into()),
                }],
            },
        ],
        attributes: vec![CloudAttr {
            key: "mode".into(),
            val: Json::str("hardcore"),
            is_public: Some(true),
            idx: Some("str1".into()),
            aggr: None,
        }],
        reservations: Vec::new(),
        created_at: 1_700_000_000,
        lan_lobby_id: None,
    };

    let matching = Json::parse(
        r#"{"op":"and","value":[
            {"op":"=","key":"region","value":["lan"]},
            {"op":"between","key":"int1","value":[1300,1500]},
            {"op":"any","key":"str1","value":["casual","hardcore"]}
        ]}"#,
    )
    .expect("filter");
    assert!(eval_filter(&lobby, &matching, 0));

    let non_matching = Json::parse(r#"{"op":">","key":"int1","value":[1500]}"#).expect("f");
    assert!(!eval_filter(&lobby, &non_matching, 0));
}

#[test]
fn lobby_create_search_invite_play_and_leave_roundtrip() {
    let _lock = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (c1, b1) = handle_lobbies(
        "POST",
        "/lobbies",
        r#"{"name":"Squad","region":"lan","max_players":4,"attributes":[{"key":"map","val":"forest","pub":true,"idx":"str1"}]}"#,
    );
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("lobby");
    let id = j1.get_str("id").expect("id").to_string();
    let owner = j1.get_str("owner_id").expect("owner").to_string();

    let (c2, b2) = handle_lobbies(
        "POST",
        "/lobbies/search",
        r#"{"filter":{"op":"=","key":"str1","value":["forest"]}}"#,
    );
    assert_eq!(c2, 200);
    assert!(b2.contains(&id));

    let (c3, b3) = handle_lobbies("POST", &format!("/lobbies/{id}/play"), "{}");
    assert_eq!(c3, 200);
    let j3 = Json::parse(&b3).expect("play");
    assert!(j3.get("room").get_u64("unique_id").is_some());

    let (c4, _) = handle_lobbies("DELETE", &format!("/lobbies/{id}/players/{owner}"), "");
    assert_eq!(c4, 200);
}

#[test]
fn join_and_invite_resolve_after_play_do_not_invert_lock_order() {
    let _lock = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (c1, b1) = handle_lobbies("POST", "/lobbies", r#"{"name":"LockTest","max_players":4}"#);
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("lobby");
    let id = j1.get_str("id").expect("id").to_string();
    let owner = j1.get_str("owner_id").expect("owner").to_string();

    let (c2, _) = handle_lobbies("POST", &format!("/lobbies/{id}/play"), "{}");
    assert_eq!(c2, 200);

    let (c3, b3) = handle_lobbies("POST", &format!("/lobbies/{id}/invite-token"), "{}");
    assert_eq!(c3, 200);
    let token = Json::parse(&b3)
        .expect("tok")
        .get_str("token")
        .expect("token")
        .to_string();

    // Both endpoints serialize lobby.room (locking coherence.rs) and must drop coherence.lobbies first.
    let (c4, _) = handle_lobbies(
        "POST",
        "/lobbies/invites/resolve",
        &format!(r#"{{"token":"{token}"}}"#),
    );
    assert_eq!(c4, 200);

    let (c5, _) = handle_lobbies("POST", &format!("/lobbies/{id}/players"), "{}");
    assert_eq!(c5, 200);

    let (c6, _) = handle_lobbies("DELETE", &format!("/lobbies/{id}/players/{owner}"), "");
    assert_eq!(c6, 200);
}

#[test]
fn filter_ne_on_missing_key_and_saturating_sum() {
    let lobby = LobbyRec {
        id: "lob-edge".into(),
        name: "Edge".into(),
        region: "lan".into(),
        tag: String::new(),
        max_players: 4,
        closed: false,
        unlisted: false,
        is_private: false,
        secret: String::new(),
        invite_permissions: "owner".into(),
        join_code: "XYZ789".into(),
        hide_from_presence: false,
        max_reservations_per_req: 0,
        max_reservation_timeout_secs: 30,
        owner_id: "p1".into(),
        sim_slug: String::new(),
        room: None,
        players: vec![
            LobbyPlayerRec {
                player_id: "p1".into(),
                username: "a".into(),
                display_name: "a".into(),
                avatar_url: String::new(),
                attributes: vec![CloudAttr {
                    key: "score".into(),
                    val: Json::int(i64::MAX),
                    is_public: Some(true),
                    idx: Some("int1".into()),
                    aggr: Some("sum".into()),
                }],
            },
            LobbyPlayerRec {
                player_id: "p2".into(),
                username: "b".into(),
                display_name: "b".into(),
                avatar_url: String::new(),
                attributes: vec![CloudAttr {
                    key: "score".into(),
                    val: Json::int(10),
                    is_public: Some(true),
                    idx: Some("int1".into()),
                    aggr: Some("sum".into()),
                }],
            },
        ],
        attributes: Vec::new(),
        reservations: Vec::new(),
        created_at: 0,
        lan_lobby_id: None,
    };

    let ne_missing = Json::parse(r#"{"op":"ne","key":"missing_attr","value":["x"]}"#).expect("f");
    assert!(eval_filter(&lobby, &ne_missing, 0));
    assert_eq!(
        resolve_lobby_field(&lobby, "int1"),
        Some(Json::int(i64::MAX))
    );
}

#[test]
fn find_lobby_by_id_and_code_match_local_state_and_prune_expired_reservations() {
    let _lock = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let id = "lob-direct-lookup-test".to_string();
    let code = "DRCT99".to_string();
    let rec = LobbyRec {
        id: id.clone(),
        name: "Direct".into(),
        region: "lan".into(),
        tag: String::new(),
        max_players: 4,
        closed: false,
        unlisted: false,
        is_private: false,
        secret: String::new(),
        invite_permissions: "owner".into(),
        join_code: code.clone(),
        hide_from_presence: false,
        max_reservations_per_req: 0,
        max_reservation_timeout_secs: 30,
        owner_id: "p1".into(),
        sim_slug: String::new(),
        room: None,
        players: Vec::new(),
        attributes: Vec::new(),
        reservations: vec![
            ReservationRec {
                player_id: "expired-p".into(),
                expires_at: 1,
            },
            ReservationRec {
                player_id: "live-p".into(),
                expires_at: i64::MAX,
            },
        ],
        created_at: 0,
        lan_lobby_id: None,
    };

    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        st.lobbies.insert(id.clone(), rec);
    }

    // Local hit by ID prunes expired reservation and keeps the live one.
    let by_id = find_lobby_by_id(&id);
    assert!(by_id.is_some());
    if let Some(l) = by_id {
        assert_eq!(l.id, id);
        assert_eq!(l.reservations.len(), 1);
        assert_eq!(l.reservations[0].player_id, "live-p");
    }

    // Local hit by join code is case-insensitive and matches parity with discover_all_lobbies.
    let by_code = find_lobby_by_join_code("drct99");
    let expected = discover_all_lobbies()
        .into_iter()
        .find(|l| l.join_code.eq_ignore_ascii_case(&code));
    assert_eq!(
        by_code.as_ref().map(|l| l.id.as_str()),
        expected.as_ref().map(|l| l.id.as_str())
    );
    assert_eq!(
        by_code.as_ref().map(|l| l.reservations.len()),
        expected.as_ref().map(|l| l.reservations.len())
    );

    // Missing ID and code return None.
    assert!(find_lobby_by_id("lob-does-not-exist-direct-test").is_none());
    assert!(find_lobby_by_join_code("NOPE00").is_none());

    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        st.lobbies.remove(&id);
    }
}

#[test]
fn notify_peer_presence_updates_existing_and_caps_new_entries() {
    let _lock = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut keys = Vec::with_capacity(256);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        st.peer_presence.clear();
    }
    let first_peer = PeerId([1; 16]);
    let first_pid = player_id_of(first_peer);
    notify_peer_presence(first_peer, true);
    keys.push(first_pid.clone());
    for i in 1..256u16 {
        let mut raw = [0u8; 16];
        raw[..2].copy_from_slice(&i.to_le_bytes());
        let p = PeerId(raw);
        let pid = player_id_of(p);
        notify_peer_presence(p, true);
        keys.push(pid);
    }
    // Existing peer updates in place even when at cap.
    notify_peer_presence(first_peer, false);
    // New peer is ignored when at cap.
    let overflow_peer = PeerId([0xEE; 16]);
    let overflow_pid = player_id_of(overflow_peer);
    notify_peer_presence(overflow_peer, true);

    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        assert_eq!(st.peer_presence.len(), 256);
        assert_eq!(
            st.peer_presence.get(&first_pid).map(|(_, o)| *o),
            Some(false)
        );
        assert!(!st.peer_presence.contains_key(&overflow_pid));
        for k in &keys {
            st.peer_presence.remove(k);
        }
    }
}

#[test]
fn lobbies_stats_returns_counts_with_sort_key_present() {
    let _lock = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let id1 = "lob-stats-test-1".to_string();
    let id2 = "lob-stats-test-2".to_string();
    let id3 = "lob-stats-test-3".to_string();
    let make = |id: &str, name: &str, region: &str, players: usize| LobbyRec {
        id: id.to_string(),
        name: name.to_string(),
        region: region.into(),
        tag: "stats-t".into(),
        max_players: 4,
        closed: false,
        unlisted: false,
        is_private: false,
        secret: String::new(),
        invite_permissions: "owner".into(),
        join_code: "ST0001".into(),
        hide_from_presence: false,
        max_reservations_per_req: 0,
        max_reservation_timeout_secs: 30,
        owner_id: "p1".into(),
        sim_slug: String::new(),
        room: None,
        players: (0..players)
            .map(|i| LobbyPlayerRec {
                player_id: format!("{id}-p{i}"),
                username: "u".into(),
                display_name: "u".into(),
                avatar_url: String::new(),
                attributes: Vec::new(),
            })
            .collect(),
        attributes: Vec::new(),
        reservations: Vec::new(),
        created_at: 0,
        lan_lobby_id: None,
    };
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        st.lobbies
            .insert(id1.clone(), make(&id1, "z-lobby", "stats-r", 2));
        st.lobbies
            .insert(id2.clone(), make(&id2, "a-lobby", "stats-r", 3));
        st.lobbies
            .insert(id3.clone(), make(&id3, "other-lobby", "other-r", 7));
    }
    let body = r#"{"filter":{"op":"and","value":[{"op":"eq","key":"region","value":["stats-r"]}]},"sort":{"key":"name","order":"desc"}}"#;
    let (code, resp) = handle_lobbies("POST", "/lobbies/stats", body);
    assert_eq!(code, 200);
    let parsed = Json::parse(&resp);
    assert_eq!(
        parsed.as_ref().and_then(|j| j.get("lobbies").as_u64()),
        Some(2)
    );
    assert_eq!(
        parsed.as_ref().and_then(|j| j.get("players").as_u64()),
        Some(5)
    );
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.lobbies");
        st.lobbies.remove(&id1);
        st.lobbies.remove(&id2);
        st.lobbies.remove(&id3);
    }
}

#[test]
fn apply_lan_lobby_id_writes_back_only_when_present() {
    let mut lobbies = HashMap::new();
    let rec = LobbyRec {
        id: "lob-lan-sync".to_string(),
        name: "n".into(),
        region: "lan".into(),
        tag: String::new(),
        max_players: 4,
        closed: false,
        unlisted: false,
        is_private: false,
        secret: String::new(),
        invite_permissions: "owner".into(),
        join_code: "LN0001".into(),
        hide_from_presence: false,
        max_reservations_per_req: 0,
        max_reservation_timeout_secs: 30,
        owner_id: "p1".into(),
        sim_slug: String::new(),
        room: None,
        players: Vec::new(),
        attributes: Vec::new(),
        reservations: Vec::new(),
        created_at: 0,
        lan_lobby_id: None,
    };
    lobbies.insert(rec.id.clone(), rec);
    apply_lan_lobby_id(&mut lobbies, "lob-lan-sync", Some("lan-42".to_string()));
    assert_eq!(
        lobbies
            .get("lob-lan-sync")
            .and_then(|l| l.lan_lobby_id.as_deref()),
        Some("lan-42")
    );
    // Removed lobby must not be resurrected.
    apply_lan_lobby_id(&mut lobbies, "missing-lobby", Some("lan-99".to_string()));
    assert!(!lobbies.contains_key("missing-lobby"));
}
