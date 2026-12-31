use super::*;

#[test]
fn lobby_create_passcode_join_metadata_and_leave() {
    let (c1, b1) = handle_lobbies(
        "POST",
        "/api/lobbies",
        r#"{"name":"Co-op Room","restriction":"Closed","passcodeLength":6,"maxPlayers":4,"data":{"map":"arena"}}"#,
    );
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("lobby json");
    let id = j1.get_str("lobbyId").expect("lobbyId").to_string();
    let code = j1.get_str("passcode").expect("passcode").to_string();
    assert_eq!(code.len(), 6);
    assert_eq!(j1.get("data").get_str("map"), Some("arena"));

    let (c2, b2) = handle_lobbies(
        "PUT",
        "/api/lobbies/passcode",
        &format!(r#"{{"passcode":"{code}"}}"#),
    );
    assert_eq!(c2, 200);
    assert_eq!(
        Json::parse(&b2).expect("json").get_str("lobbyId"),
        Some(id.as_str())
    );

    let (c3, b3) = handle_lobbies(
        "PUT",
        &format!("/api/lobbies/{id}/metadata"),
        r#"{"name":"Renamed","data":{"updates":{"mode":"hard"},"deletes":["map"]}}"#,
    );
    assert_eq!(c3, 200);
    let j3 = Json::parse(&b3).expect("json");
    assert_eq!(j3.get_str("name"), Some("Renamed"));
    assert_eq!(j3.get("data").get_str("mode"), Some("hard"));
    assert_eq!(j3.get("data").get_str("map"), None);

    let (c4, _) = handle_lobbies("DELETE", &format!("/api/lobbies/{id}"), "{}");
    assert_eq!(c4, 200);
}

#[test]
fn matchmaking_ticket_resolves_match_and_cancels() {
    let (c1, b1) = handle_matchmaking(
        "POST",
        "/api/matchmaking/tickets",
        r#"{"matchTypes":["game_types.coop"]}"#,
    );
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("json");
    let ticket = j1.get("tickets").as_arr().first().expect("ticket");
    let tid = ticket.get_str("ticketId").expect("ticketId").to_string();
    let mid = ticket.get_str("matchId").expect("matchId").to_string();

    let (c2, b2) = handle_matchmaking("GET", &format!("/api/matchmaking/matches/{mid}"), "");
    assert_eq!(c2, 200);
    assert_eq!(
        Json::parse(&b2).expect("json").get_str("matchId"),
        Some(mid.as_str())
    );

    let (c3, _) = handle_matchmaking("DELETE", &format!("/api/matchmaking/tickets/{tid}"), "");
    assert_eq!(c3, 204);
}

#[test]
fn from_lan_lobby_preserves_remote_lobby_and_members() {
    let mut lob = Lobby::new(LOBBY_NS);
    lob.id = "remote-lob-1".to_string();
    lob.max_members = 4;
    lob.attrs = vec![
        pub_attr("beam_lobby_id", "remote-lob-1"),
        pub_attr("beam_name", "Remote Room"),
        pub_attr("beam_host", "1000000001"),
    ];
    let peer = peerparty_core::PeerId([0x11; 16]);
    lob.members.push(peerparty_core::Member {
        id: peer,
        attrs: Vec::new(),
    });

    let rec = LobbyRec::from_lan_lobby(&lob).expect("parsed lobby");
    assert_eq!(rec.lan_id.as_deref(), Some("remote-lob-1"));
    assert!(rec.lan_lobby.is_some());
    let peer_tag = gamer_tag_of(peer).to_string();
    assert!(rec.players.iter().any(|p| p.player_id == peer_tag));
}

fn make_peer(seed: u16) -> peerparty_core::PeerId {
    let mut id = [0u8; 16];
    id[..2].copy_from_slice(&seed.to_le_bytes());
    peerparty_core::PeerId(id)
}

#[test]
fn from_lan_lobby_dedups_small_list_preserving_order() {
    let dup_peer = make_peer(1);
    let new_a = make_peer(2);
    let new_b = make_peer(3);
    let dup_tag = gamer_tag_of(dup_peer).to_string();
    let new_a_tag = gamer_tag_of(new_a).to_string();
    let new_b_tag = gamer_tag_of(new_b).to_string();

    let players_json = Json::Arr(vec![
        Json::obj(vec![
            ("playerId", Json::str("1000000001")),
            ("tags", Json::Arr(Vec::new())),
            ("joined", Json::str("2026-01-01T00:00:00Z")),
        ]),
        Json::obj(vec![
            ("playerId", Json::str(&dup_tag)),
            (
                "tags",
                Json::Arr(vec![Json::obj(vec![
                    ("name", Json::str("role")),
                    ("value", Json::str("host")),
                ])]),
            ),
            ("joined", Json::str("2026-01-01T00:00:01Z")),
        ]),
    ])
    .to_string();

    let mut lob = Lobby::new(LOBBY_NS);
    lob.id = "small-dedup".to_string();
    lob.max_members = 8;
    lob.attrs = vec![
        pub_attr("beam_lobby_id", "small-dedup"),
        pub_attr("beam_created", "2026-01-01T00:00:10Z"),
        pub_attr("beam_players", &players_json),
    ];
    for p in [dup_peer, new_a, new_a, new_b, dup_peer] {
        lob.members.push(peerparty_core::Member {
            id: p,
            attrs: Vec::new(),
        });
    }

    let Some(rec) = LobbyRec::from_lan_lobby(&lob) else {
        panic!("parsed lobby");
    };
    let ids: Vec<&str> = rec.players.iter().map(|p| p.player_id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "1000000001",
            dup_tag.as_str(),
            new_a_tag.as_str(),
            new_b_tag.as_str(),
        ]
    );
    assert_eq!(
        rec.players[1].tags.get("role").map(String::as_str),
        Some("host")
    );
    assert_eq!(rec.players[1].joined, "2026-01-01T00:00:01Z");
    assert_eq!(rec.players[2].joined, "2026-01-01T00:00:10Z");
}

#[test]
fn from_lan_lobby_dedups_large_list_preserving_order() {
    let mut expected: Vec<String> = Vec::new();
    let mut players_arr: Vec<Json> = Vec::new();
    let mut dup_from_players = Vec::new();

    for i in 0u16..12 {
        let p = make_peer(100 + i);
        let tag = gamer_tag_of(p).to_string();
        if i % 3 == 0 {
            dup_from_players.push(p);
        }
        players_arr.push(Json::obj(vec![
            ("playerId", Json::str(&tag)),
            ("tags", Json::Arr(Vec::new())),
            ("joined", Json::str("2026-01-01T00:00:00Z")),
        ]));
        expected.push(tag);
    }

    let mut lob = Lobby::new(LOBBY_NS);
    lob.id = "large-dedup".to_string();
    lob.max_members = 100;
    lob.attrs = vec![
        pub_attr("beam_lobby_id", "large-dedup"),
        pub_attr("beam_created", "2026-01-01T00:01:00Z"),
        pub_attr("beam_players", &Json::Arr(players_arr).to_string()),
    ];

    for p in dup_from_players {
        lob.members.push(peerparty_core::Member {
            id: p,
            attrs: Vec::new(),
        });
    }
    let mut seen_new = std::collections::HashSet::new();
    for i in 0u16..40 {
        let p = make_peer(200 + i);
        let tag = gamer_tag_of(p).to_string();
        lob.members.push(peerparty_core::Member {
            id: p,
            attrs: Vec::new(),
        });
        if i % 2 == 0 {
            lob.members.push(peerparty_core::Member {
                id: p,
                attrs: Vec::new(),
            });
        }
        if seen_new.insert(tag.clone()) {
            expected.push(tag);
        }
    }

    let Some(rec) = LobbyRec::from_lan_lobby(&lob) else {
        panic!("parsed lobby");
    };
    let actual: Vec<String> = rec.players.iter().map(|p| p.player_id.clone()).collect();
    assert_eq!(actual, expected);

    // Scale check: 512 members with periodic duplicates must cap at 100 unique entries in order.
    let mut big = Lobby::new(LOBBY_NS);
    big.id = "scale-512".to_string();
    big.max_members = 100;
    big.attrs = vec![
        pub_attr("beam_lobby_id", "scale-512"),
        pub_attr("beam_created", "2026-01-01T00:02:00Z"),
    ];
    let mut big_expected = Vec::with_capacity(512);
    let mut seen = std::collections::HashSet::new();
    for i in 0u16..512 {
        let p = make_peer(1000 + i);
        let tag = gamer_tag_of(p).to_string();
        big.members.push(peerparty_core::Member {
            id: p,
            attrs: Vec::new(),
        });
        if i > 0 && i % 4 == 0 {
            big.members.push(peerparty_core::Member {
                id: make_peer(1000 + i - 1),
                attrs: Vec::new(),
            });
        }
        if seen.insert(tag.clone()) {
            big_expected.push(tag);
        }
    }
    let Some(big_rec) = LobbyRec::from_lan_lobby(&big) else {
        panic!("parsed lobby");
    };
    let big_actual: Vec<String> = big_rec
        .players
        .iter()
        .map(|p| p.player_id.clone())
        .collect();
    assert_eq!(big_actual, &big_expected[..100]);
}

#[test]
fn find_lobby_by_id_matches_local_hit_and_missing_id() {
    let hit_id = "test-find-by-id-direct-hit";
    let miss_id = "test-find-by-id-direct-miss";
    let mut lob = Lobby::new(LOBBY_NS);
    lob.id = hit_id.to_string();
    lob.max_members = 4;
    lob.attrs = vec![
        pub_attr("beam_lobby_id", hit_id),
        pub_attr("beam_created", "2026-01-01T00:05:00Z"),
        pub_attr("beam_name", "direct-lookup-test"),
    ];
    let Some(rec) = LobbyRec::from_lan_lobby(&lob) else {
        panic!("parsed lobby");
    };
    {
        let mut st = crate::sys::lock_order::lock_ordered(
            state(),
            crate::sys::lock_order::LockLevel::SdkState,
            "beamable.lobbies",
        );
        st.lobbies.insert(hit_id.to_string(), rec);
    }

    let found = find_lobby_by_id(hit_id);
    let missing = find_lobby_by_id(miss_id);

    {
        let mut st = crate::sys::lock_order::lock_ordered(
            state(),
            crate::sys::lock_order::LockLevel::SdkState,
            "beamable.lobbies",
        );
        st.lobbies.remove(hit_id);
    }

    let Some(found_rec) = found else {
        panic!("expected local lobby hit");
    };
    assert_eq!(found_rec.lobby_id, hit_id);
    assert_eq!(found_rec.name, "direct-lookup-test");
    assert!(missing.is_none());
}

#[test]
fn find_lobby_by_passcode_matches_case_insensitive_hit_and_missing_code() {
    let hit_id = "test-find-by-passcode-direct-hit";
    let mut lob = Lobby::new(LOBBY_NS);
    lob.id = hit_id.to_string();
    lob.max_members = 4;
    lob.attrs = vec![
        pub_attr("beam_lobby_id", hit_id),
        pub_attr("beam_created", "2026-01-01T00:06:00Z"),
        pub_attr("beam_name", "passcode-lookup-test"),
        pub_attr("beam_passcode", "AbC9Xy"),
    ];
    let Some(rec) = LobbyRec::from_lan_lobby(&lob) else {
        panic!("parsed lobby");
    };
    {
        let mut st = crate::sys::lock_order::lock_ordered(
            state(),
            crate::sys::lock_order::LockLevel::SdkState,
            "beamable.lobbies",
        );
        st.lobbies.insert(hit_id.to_string(), rec);
    }

    let found = find_lobby_by_passcode("abc9xy");
    let missing = find_lobby_by_passcode("nope00");

    {
        let mut st = crate::sys::lock_order::lock_ordered(
            state(),
            crate::sys::lock_order::LockLevel::SdkState,
            "beamable.lobbies",
        );
        st.lobbies.remove(hit_id);
    }

    let Some(found_rec) = found else {
        panic!("expected local passcode hit");
    };
    assert_eq!(found_rec.lobby_id, hit_id);
    assert_eq!(found_rec.name, "passcode-lookup-test");
    assert!(missing.is_none());
}

#[test]
fn find_lobby_by_player_matches_local_hit_and_missing_player() {
    let hit_id = "test-find-by-player-direct-hit";
    let hit_pid = "9000000042";
    let miss_pid = "9000000099";
    let players_json = Json::Arr(vec![Json::obj(vec![
        ("playerId", Json::str(hit_pid)),
        ("tags", Json::Arr(Vec::new())),
        ("joined", Json::str("2026-01-01T00:07:00Z")),
    ])])
    .to_string();
    let mut lob = Lobby::new(LOBBY_NS);
    lob.id = hit_id.to_string();
    lob.max_members = 4;
    lob.attrs = vec![
        pub_attr("beam_lobby_id", hit_id),
        pub_attr("beam_created", "2026-01-01T00:07:00Z"),
        pub_attr("beam_name", "player-lookup-test"),
        pub_attr("beam_players", &players_json),
    ];
    let Some(rec) = LobbyRec::from_lan_lobby(&lob) else {
        panic!("parsed lobby");
    };
    {
        let mut st = crate::sys::lock_order::lock_ordered(
            state(),
            crate::sys::lock_order::LockLevel::SdkState,
            "beamable.lobbies",
        );
        st.lobbies.insert(hit_id.to_string(), rec);
    }

    let found = find_lobby_by_player(hit_pid);
    let missing = find_lobby_by_player(miss_pid);

    {
        let mut st = crate::sys::lock_order::lock_ordered(
            state(),
            crate::sys::lock_order::LockLevel::SdkState,
            "beamable.lobbies",
        );
        st.lobbies.remove(hit_id);
    }

    let Some(found_rec) = found else {
        panic!("expected local player lobby hit");
    };
    assert_eq!(found_rec.lobby_id, hit_id);
    assert_eq!(found_rec.name, "player-lookup-test");
    assert!(missing.is_none());
}

#[test]
fn from_lan_lobby_caps_oversized_players_and_members() {
    let mut lobby = Lobby::new(LOBBY_NS);
    lobby.id = "beam-cap-test".to_string();
    lobby.max_members = 3;
    let players_json = Json::Arr(
        (0..10)
            .map(|i| Json::obj(vec![("playerId", Json::str(format!("p{i}")))]))
            .collect(),
    )
    .to_string();
    lobby.attrs = vec![
        pub_attr("beam_lobby_id", "beam-cap-test"),
        pub_attr("beam_players", &players_json),
    ];
    for i in 0u8..8 {
        lobby.members.push(peerparty_core::Member {
            id: peerparty_core::PeerId([i; 16]),
            attrs: Vec::new(),
        });
    }
    let rec = LobbyRec::from_lan_lobby(&lobby).expect("lobby rec");
    assert_eq!(rec.max_players, 3);
    assert_eq!(rec.players.len(), 3);
    assert_eq!(rec.players[0].player_id, "p0");
    assert_eq!(rec.players[2].player_id, "p2");

    // Also verify capping when beam_players has fewer entries than max_members and members overflows.
    let small_json = Json::Arr(vec![Json::obj(vec![("playerId", Json::str("seed"))])]).to_string();
    lobby.attrs = vec![
        pub_attr("beam_lobby_id", "beam-cap-test-2"),
        pub_attr("beam_players", &small_json),
    ];
    let rec2 = LobbyRec::from_lan_lobby(&lobby).expect("lobby rec");
    assert_eq!(rec2.players.len(), 3);
}
