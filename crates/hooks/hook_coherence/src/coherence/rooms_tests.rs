use super::*;

#[test]
fn regions_and_worlds_return_local_endpoints() {
    let (c1, b1) = handle_regions();
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("regions json");
    assert_eq!(j1.get("regions").as_arr()[0].as_str(), Some("lan"));
    assert!(!j1.get("ping_servers").as_arr().is_empty());

    let (c2, b2) = handle_worlds();
    assert_eq!(c2, 200);
    let j2 = Json::parse(&b2).expect("worlds json");
    assert!(!j2.as_arr().is_empty());
    assert_eq!(j2.as_arr()[0].get_str("region"), Some("lan"));
}

#[test]
fn room_create_list_unlist_and_delete_roundtrip() {
    let (c1, b1) = handle_rooms(
        "POST",
        "/rooms",
        r#"{"region":"lan","max_players":8,"tags":["coop"],"kv":{"name":"My Room"}}"#,
    );
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("room json");
    let uid = j1.get("room").get_u64("unique_id").expect("uid");
    let secret = j1
        .get("room")
        .get_str("secret")
        .expect("secret")
        .to_string();
    assert_eq!(j1.get("room").get("kv").get_str("name"), Some("My Room"));

    let (c2, b2) = handle_rooms("GET", "/rooms?region=lan&tags=coop", "");
    assert_eq!(c2, 200);
    assert!(b2.contains(&uid.to_string()));

    let (c3, _) = handle_rooms(
        "PATCH",
        &format!("/rooms/{uid}/unlist"),
        &format!(r#"{{"secret":"{secret}"}}"#),
    );
    assert_eq!(c3, 200);

    // Wrong secret rejected with 403
    let (c4, _) = handle_rooms("DELETE", &format!("/rooms/{uid}/wrong"), "");
    assert_eq!(c4, 403);

    // Correct secret deletes room
    let (c5, _) = handle_rooms("DELETE", &format!("/rooms/{uid}/{secret}"), "");
    assert_eq!(c5, 200);
}

#[test]
fn room_match_filters_and_invalid_uids_return_expected_errors() {
    assert_eq!(
        handle_rooms("PATCH", "/rooms/not-a-number/unlist", "").0,
        400
    );
    assert_eq!(handle_rooms("DELETE", "/rooms/not-a-number/sec", "").0, 400);
    assert_eq!(handle_rooms("PATCH", "/rooms/999999999/unlist", "").0, 404);
    assert_eq!(handle_rooms("DELETE", "/rooms/999999999/sec", "").0, 404);

    // create_if_none: false on non-matching filter -> 404
    let (c, _) = handle_rooms(
        "POST",
        "/rooms/match",
        r#"{"region":"nonexistent-region-xyz","create_if_none":false}"#,
    );
    assert_eq!(c, 404);
}

#[test]
fn gameserver_lifecycle_roundtrip() {
    let (c1, b1) = handle_gameservers("POST", "/gameservers", r#"{"region":"lan"}"#);
    assert_eq!(c1, 200);
    let id = Json::parse(&b1)
        .expect("gs json")
        .get_str("id")
        .expect("id")
        .to_string();

    let (c2, b2) = handle_gameservers("GET", &format!("/gameservers/{id}"), "");
    assert_eq!(c2, 200);
    assert_eq!(
        Json::parse(&b2).expect("gs").get_str("status"),
        Some("ready")
    );

    let (c3, b3) = handle_gameservers(
        "PATCH",
        &format!("/gameservers/{id}/status"),
        r#"{"status":"busy"}"#,
    );
    assert_eq!(c3, 200);
    assert_eq!(
        Json::parse(&b3).expect("gs").get_str("status"),
        Some("busy")
    );

    let (c4, _) = handle_gameservers("DELETE", &format!("/gameservers/{id}"), "");
    assert_eq!(c4, 200);
    assert_eq!(
        handle_gameservers("GET", &format!("/gameservers/{id}"), "").0,
        404
    );
}

#[test]
fn parse_room_query_matches_reference_and_edge_cases() {
    let cases = [
        "/rooms",
        "/rooms?",
        "/rooms?region=lan&sim_slug=demo&tags=coop,pvp",
        "/rooms?REGION=eu&SIM_SLUG=s1&TAGS=a,,b,",
        "/rooms?region=first&REGION=second&sim_slug=one&sim_slug=two",
        "/rooms?&flag&&region=us&other=ignored&",
        "/rooms?%72egion=na%20west&sim_slug=a+b&tags=one%2Ctwo",
        "/rooms?region&sim_slug&tags",
    ];

    for raw in cases {
        let actual = parse_room_query(raw);
        let (_, ref_q) = crate::util::http::split_path_query(raw);
        let ref_region = crate::util::http::query_one_ignore_case(&ref_q, "region");
        let ref_sim_slug = crate::util::http::query_one_ignore_case(&ref_q, "sim_slug");
        let ref_tags: Vec<String> = crate::util::http::query_one_ignore_case(&ref_q, "tags")
            .map(|t| {
                t.split(',')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();

        assert_eq!(actual.region.as_deref(), ref_region, "raw={raw:?}");
        assert_eq!(actual.sim_slug.as_deref(), ref_sim_slug, "raw={raw:?}");
        assert_eq!(actual.tags, ref_tags, "raw={raw:?}");
    }

    // Unencoded values are borrowed (zero allocation for region/sim_slug).
    let borrowed = parse_room_query("/rooms?region=lan&sim_slug=abc");
    assert!(matches!(
        borrowed.region,
        Some(std::borrow::Cow::Borrowed("lan"))
    ));
    assert!(matches!(
        borrowed.sim_slug,
        Some(std::borrow::Cow::Borrowed("abc"))
    ));
}

#[test]
fn merge_visible_rooms_filters_unlisted_and_shadows_lan() {
    let mk = |uid: u64, unlisted: bool| RoomRecord {
        room_id: uid as u16,
        unique_id: uid,
        host_ip: String::from("127.0.0.1"),
        host_port: 32001,
        region: String::from("lan"),
        rs_version: String::new(),
        max_players: 4,
        kv: HashMap::new(),
        tags: Vec::new(),
        sim_slug: String::from("demo"),
        secret: String::new(),
        created_at: String::new(),
        unlisted,
        lan_lobby_id: None,
    };
    let lan = vec![mk(10, false), mk(20, true), mk(30, false)];
    let mut local = HashMap::new();
    // Local unlisted room shadows a listed LAN room with the same unique_id.
    local.insert(10, mk(10, true));
    local.insert(40, mk(40, false));
    local.insert(50, mk(50, true));

    let visible = merge_visible_rooms(lan, &local);
    let ids: Vec<u64> = visible.into_iter().map(|r| r.unique_id).collect();
    assert_eq!(ids, vec![30, 40]);
}

#[test]
fn ensure_lan_room_membership_handles_owner_cached_and_errors() {
    let mut called = false;
    assert!(ensure_lan_room_membership(true, false, || {
        called = true;
        Ok(())
    }));
    assert!(!called);

    assert!(ensure_lan_room_membership(false, true, || {
        called = true;
        Ok(())
    }));
    assert!(!called);

    assert!(ensure_lan_room_membership(false, false, || {
        called = true;
        Ok(())
    }));
    assert!(called);

    assert!(ensure_lan_room_membership(false, false, || {
        Err(peerparty_core::LobbyError::AlreadyIn)
    }));
    assert!(!ensure_lan_room_membership(false, false, || {
        Err(peerparty_core::LobbyError::NotFound)
    }));
}

#[test]
fn persist_and_leave_remote_room_preserves_local_owned_rooms() {
    let remote_uid = 999_001_001;
    let local_uid = 999_001_002;
    let mk = |uid: u64, secret: &str, lan_id: &str| RoomRecord {
        room_id: (uid & 0xFFFF).max(1) as u16,
        unique_id: uid,
        host_ip: String::from("127.0.0.1"),
        host_port: 32001,
        region: String::from("lan"),
        rs_version: String::new(),
        max_players: 4,
        kv: HashMap::new(),
        tags: Vec::new(),
        sim_slug: String::from("demo"),
        secret: secret.to_string(),
        created_at: String::new(),
        unlisted: false,
        lan_lobby_id: Some(lan_id.to_string()),
    };

    // Remote room (empty secret) is persisted and later removed on leave_room_if_remote.
    persist_remote_room(mk(remote_uid, "", "coh-lan-remote"));
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
        let rec = st.rooms.get(&remote_uid).expect("remote room persisted");
        assert_eq!(rec.lan_lobby_id.as_deref(), Some("coh-lan-remote"));
    }
    leave_room_if_remote(remote_uid);
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
        assert!(!st.rooms.contains_key(&remote_uid));
    }

    // Local room (non-empty secret) is NOT overwritten or removed by remote helpers.
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
        st.insert_room(local_uid, mk(local_uid, "owner-secret", "coh-lan-local"));
    }
    persist_remote_room(mk(local_uid, "", "coh-lan-spoof"));
    leave_room_if_remote(local_uid);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.rooms");
        let rec = st.rooms.get(&local_uid).expect("local room preserved");
        assert_eq!(rec.secret, "owner-secret");
        assert_eq!(rec.lan_lobby_id.as_deref(), Some("coh-lan-local"));
        st.remove_room(local_uid);
    }
}

#[test]
fn should_leave_remote_room_requires_remote_and_zero_clients() {
    assert!(should_leave_remote_room(true, 0));
    assert!(!should_leave_remote_room(true, 1));
    assert!(!should_leave_remote_room(false, 0));
    assert!(!should_leave_remote_room(false, 2));
}
