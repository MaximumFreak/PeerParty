use super::*;

#[test]
fn party_create_metadata_promote_and_leave() {
    let (c1, b1) = handle_parties(
        "POST",
        "/api/parties",
        r#"{"restriction":"Open","maxSize":4}"#,
    );
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("json");
    let id = j1.get_str("id").expect("id").to_string();

    let (c2, b2) = handle_parties(
        "PUT",
        &format!("/api/parties/{id}/metadata"),
        r#"{"restriction":"Closed","maxSize":2}"#,
    );
    assert_eq!(c2, 200);
    assert_eq!(
        Json::parse(&b2).expect("json").get_str("restriction"),
        Some("Closed")
    );

    let (c3, _) = handle_parties("DELETE", &format!("/api/parties/{id}/members"), "{}");
    assert_eq!(c3, 200);
}

#[test]
fn presence_and_chat_roundtrip() {
    let (c1, b1) = handle_presence(
        "PUT",
        "/api/players/1001/presence/status",
        r#"{"status":"Away","description":"In Menu"}"#,
    );
    assert_eq!(c1, 200);
    assert_eq!(
        Json::parse(&b1).expect("json").get_str("status"),
        Some("Away")
    );

    let (c2, b2) = handle_chat(
        "POST",
        "/object/chatV2/1001/messages",
        r#"{"roomId":"r1","content":"hello lan"}"#,
    );
    assert_eq!(c2, 200);
    assert_eq!(
        Json::parse(&b2)
            .expect("json")
            .get("message")
            .get_str("content"),
        Some("hello lan")
    );

    let (c3, _) = handle_chat("GET", "/object/chatv2/1001/rooms", "");
    assert_eq!(c3, 200);
}

#[test]
fn from_lan_lobby_preserves_remote_party_and_members() {
    let mut lob = Lobby::new(PARTY_NS);
    lob.id = "remote-party-1".to_string();
    lob.max_members = 4;
    lob.attrs = vec![
        pub_attr("beam_party_id", "remote-party-1"),
        pub_attr("beam_party_leader", "1000000001"),
    ];
    let peer = peerparty_core::PeerId([0x22; 16]);
    lob.members.push(peerparty_core::Member {
        id: peer,
        attrs: Vec::new(),
    });

    let rec = PartyRec::from_lan_lobby(&lob).expect("parsed party");
    assert_eq!(rec.lan_id.as_deref(), Some("remote-party-1"));
    assert!(rec.lan_lobby.is_some());
    let peer_tag = gamer_tag_of(peer).to_string();
    assert!(rec.members.iter().any(|m| m == &peer_tag));
}

fn make_peer(index: u32) -> peerparty_core::PeerId {
    let mut bytes = [0u8; 16];
    bytes[..4].copy_from_slice(&index.to_le_bytes());
    peerparty_core::PeerId(bytes)
}

#[test]
fn from_lan_lobby_dedup_small_preserves_order() {
    let p1 = make_peer(1);
    let p2 = make_peer(2);
    let p3 = make_peer(3);
    let t1 = gamer_tag_of(p1).to_string();
    let t2 = gamer_tag_of(p2).to_string();
    let t3 = gamer_tag_of(p3).to_string();
    let initial_json = Json::Arr(vec![Json::str("seed-0"), Json::str(&t1)]).to_string();

    let mut lob = Lobby::new(PARTY_NS);
    lob.id = "small-dedup".to_string();
    lob.max_members = 8;
    lob.attrs = vec![
        pub_attr("beam_party_id", "small-dedup"),
        pub_attr("beam_party_members", &initial_json),
    ];
    for peer in [p2, p1, p3, p2, p3] {
        lob.members.push(peerparty_core::Member {
            id: peer,
            attrs: Vec::new(),
        });
    }

    let Some(rec) = PartyRec::from_lan_lobby(&lob) else {
        panic!("parsed party");
    };
    assert_eq!(rec.members, vec!["seed-0".to_string(), t1, t2, t3]);
}

#[test]
fn from_lan_lobby_dedup_large_preserves_order_and_suppresses_dups() {
    let mut expected = Vec::new();
    let mut initial_json_items = Vec::new();
    let mut seed_peers = Vec::new();
    for i in 0..32u32 {
        let peer = make_peer(i);
        let tag = gamer_tag_of(peer).to_string();
        if i % 2 == 0 {
            initial_json_items.push(Json::str(&tag));
            expected.push(tag);
            seed_peers.push(peer);
        }
    }
    let initial_json = Json::Arr(initial_json_items).to_string();

    let mut lob = Lobby::new(PARTY_NS);
    lob.id = "large-dedup".to_string();
    lob.max_members = 64;
    lob.attrs = vec![
        pub_attr("beam_party_id", "large-dedup"),
        pub_attr("beam_party_members", &initial_json),
    ];

    // Push duplicates of initial members first.
    for peer in &seed_peers {
        lob.members.push(peerparty_core::Member {
            id: *peer,
            attrs: Vec::new(),
        });
    }
    // Push 512 distinct peers, tracking expected order and repeating some entries.
    let mut seen = HashSet::new();
    for t in &expected {
        seen.insert(t.clone());
    }
    for i in 100..612u32 {
        let peer = make_peer(i);
        let tag = gamer_tag_of(peer).to_string();
        lob.members.push(peerparty_core::Member {
            id: peer,
            attrs: Vec::new(),
        });
        if seen.insert(tag.clone()) {
            expected.push(tag);
        }
        if i % 17 == 0 {
            lob.members.push(peerparty_core::Member {
                id: peer,
                attrs: Vec::new(),
            });
        }
    }

    let Some(rec) = PartyRec::from_lan_lobby(&lob) else {
        panic!("parsed party");
    };
    assert_eq!(rec.members, expected);
}

#[test]
fn format_i64_stack_handles_boundaries() {
    let mut buf = [0u8; 20];
    assert_eq!(format_i64_stack(0, &mut buf), "0");
    assert_eq!(format_i64_stack(-1, &mut buf), "-1");
    assert_eq!(format_i64_stack(1_000_000_000, &mut buf), "1000000000");
    assert_eq!(format_i64_stack(i64::MAX, &mut buf), "9223372036854775807");
    assert_eq!(format_i64_stack(i64::MIN, &mut buf), "-9223372036854775808");
}

#[test]
fn find_party_by_id_matches_discover_for_local_hit_and_missing() {
    let id = "party-direct-lookup-test".to_string();
    let rec = PartyRec {
        id: id.clone(),
        restriction: "Unrestricted".into(),
        leader: "leader-1".into(),
        max_size: 4,
        members: vec!["leader-1".into()],
        lan_id: None,
        lan_lobby: None,
        pending_invites: Vec::new(),
    };
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.parties.insert(id.clone(), rec);
    }

    let got = find_party_by_id(&id);
    let expected = discover_all_parties().into_iter().find(|p| p.id == id);
    assert_eq!(
        got.as_ref().map(|p| p.id.as_str()),
        expected.as_ref().map(|p| p.id.as_str())
    );
    assert_eq!(
        got.as_ref().map(|p| p.leader.as_str()),
        expected.as_ref().map(|p| p.leader.as_str())
    );
    assert_eq!(
        got.as_ref().map(|p| p.max_size),
        expected.as_ref().map(|p| p.max_size)
    );

    assert!(find_party_by_id("party-missing-direct-lookup-test").is_none());

    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.parties.remove(&id);
    }
}

#[test]
fn get_player_party_direct_lookup_matches_local_hit_and_missing() {
    let id = "party-player-direct-lookup-test".to_string();
    let player_id = "player-direct-lookup-1";
    let rec = PartyRec {
        id: id.clone(),
        restriction: "Unrestricted".into(),
        leader: player_id.into(),
        max_size: 4,
        members: vec![player_id.into()],
        lan_id: None,
        lan_lobby: None,
        pending_invites: Vec::new(),
    };
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.parties.insert(id.clone(), rec);
    }

    let (status_hit, body_hit) =
        handle_parties("GET", "/api/players/player-direct-lookup-1/parties", "");
    assert_eq!(status_hit, 200);
    let Some(parsed) = Json::parse(&body_hit) else {
        panic!("expected valid json body: {body_hit}");
    };
    assert_eq!(parsed.get_str("id"), Some(id.as_str()));

    let (status_miss, _) = handle_parties(
        "GET",
        "/api/players/player-missing-direct-lookup-test/parties",
        "",
    );
    assert_eq!(status_miss, 404);

    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.parties.remove(&id);
    }
}

#[test]
fn delete_player_party_propagates_forbidden_error() {
    let id = "party-delete-forbidden-test".to_string();
    let other_player = "other-player-forbidden-test";
    let rec = PartyRec {
        id: id.clone(),
        restriction: "Unrestricted".into(),
        leader: other_player.into(),
        max_size: 4,
        members: vec![other_player.into()],
        lan_id: None,
        lan_lobby: None,
        pending_invites: Vec::new(),
    };
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.parties.insert(id.clone(), rec);
    }

    let (status, _) = handle_parties(
        "DELETE",
        "/api/players/other-player-forbidden-test/parties",
        "",
    );
    assert_eq!(status, 403);

    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        assert!(st.parties.contains_key(&id));
        st.parties.remove(&id);
    }
}

#[test]
fn remove_member_self_leave_transfers_leader_and_publishes_to_lan() {
    let id = "party-self-leave-leader-handoff".to_string();
    let rec = PartyRec {
        id: id.clone(),
        restriction: "Open".into(),
        leader: "m1".into(),
        max_size: 4,
        members: vec!["m1".into(), "m2".into()],
        lan_id: Some("lan-party-handoff".into()),
        lan_lobby: None,
        pending_invites: Vec::new(),
    };
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.insert_party(id.clone(), rec);
    }

    let mut published: Option<(String, Vec<String>)> = None;
    let (code, _) = party::remove_member_from_party_with(&id, "m1", "m1", false, |snap| {
        published = Some((snap.leader.clone(), snap.members.clone()));
        Ok(())
    });
    assert_eq!(code, 200);
    assert_eq!(published, Some(("m2".to_string(), vec!["m2".to_string()])));

    let still_present = {
        let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.parties.contains_key(&id)
    };
    assert!(!still_present);
}

#[test]
fn remove_member_self_leave_without_lan_id_skips_publish() {
    let id = "party-self-leave-no-lan-id".to_string();
    let rec = PartyRec {
        id: id.clone(),
        restriction: "Open".into(),
        leader: "m1".into(),
        max_size: 4,
        members: vec!["m1".into(), "m2".into()],
        lan_id: None,
        lan_lobby: None,
        pending_invites: Vec::new(),
    };
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.insert_party(id.clone(), rec);
    }

    let mut called = false;
    let (code, _) = party::remove_member_from_party_with(&id, "m1", "m1", false, |_| {
        called = true;
        Ok(())
    });
    assert_eq!(code, 200);
    assert!(!called);

    let still_present = {
        let st = lock_ordered(state(), LockLevel::SdkState, "beamable.social");
        st.parties.contains_key(&id)
    };
    assert!(!still_present);
}
