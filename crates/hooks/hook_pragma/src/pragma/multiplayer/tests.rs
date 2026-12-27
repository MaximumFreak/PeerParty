use super::*;

fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn party_create_invite_code_join_and_leave() {
    let _g = test_guard();
    let (c1, b1) = handle_rpc(1, "PartyRpc.CreateV1Request", &Json::obj(vec![]));
    assert_eq!(c1, 200);
    let j1 = Json::parse(&b1).expect("json");
    let party = j1.get("response").get("payload").get("party");
    let code = party.get_str("inviteCode").expect("inviteCode").to_string();
    assert_eq!(code.len(), INVITE_CODE_LEN);
    assert!(
        code.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    );

    // Case-sensitive invite code check: lowercase must fail with 404.
    let lower = code.to_ascii_lowercase();
    let (c_bad, _) = handle_rpc(
        2,
        "PartyRpc.JoinWithInviteCodeV1Request",
        &Json::obj(vec![("inviteCode", Json::str(lower))]),
    );
    assert_eq!(c_bad, 404);

    let (c_ok, _) = handle_rpc(
        3,
        "PartyRpc.JoinWithInviteCodeV1Request",
        &Json::obj(vec![("inviteCode", Json::str(code))]),
    );
    assert_eq!(c_ok, 200);

    let (c_mm, b_mm) = handle_rpc(4, "PartyRpc.EnterMatchmakingV1Request", &Json::obj(vec![]));
    assert_eq!(c_mm, 200);
    let j_mm = Json::parse(&b_mm).expect("json");
    assert!(
        j_mm.get("response")
            .get("payload")
            .get_str("gameInstanceId")
            .is_some()
    );

    let (c_sync, b_sync) = handle_rpc(5, "GameInstanceRpc.SyncV1Request", &Json::obj(vec![]));
    assert_eq!(c_sync, 200);
    let j_sync = Json::parse(&b_sync).expect("json");
    let conn = j_sync
        .get("response")
        .get("payload")
        .get("hostConnectionDetails");
    assert!(conn.get_str("hostIp").is_some_and(|ip| !ip.is_empty()));
    assert_eq!(
        conn.get("port").as_i64(),
        Some(i64::from(DEFAULT_GAME_PORT))
    );

    let (c_leave, _) = handle_rpc(6, "PartyRpc.LeaveV1Request", &Json::obj(vec![]));
    assert_eq!(c_leave, 200);
}

#[test]
fn respond_to_invite_returns_respond_response_type_and_joins_party() {
    let _g = test_guard();
    let (c1, b1) = handle_rpc(10, "PartyRpc.CreateV1Request", &Json::obj(vec![]));
    assert_eq!(c1, 200);
    let party_id = Json::parse(&b1)
        .expect("json")
        .get("response")
        .get("payload")
        .get("party")
        .get_str("partyId")
        .expect("partyId")
        .to_string();

    let (c_inv, b_inv) = handle_rpc(
        11,
        "PartyRpc.SendInviteV1Request",
        &Json::obj(vec![("inviteeId", Json::str("peer-2"))]),
    );
    assert_eq!(c_inv, 200);
    let invite_id = Json::parse(&b_inv)
        .expect("json")
        .get("response")
        .get("payload")
        .get_str("inviteId")
        .expect("inviteId")
        .to_string();

    let (c_resp, b_resp) = handle_rpc(
        12,
        "PartyRpc.RespondToInviteV1Request",
        &Json::obj(vec![
            ("inviteId", Json::str(invite_id)),
            ("accept", Json::Bool(true)),
        ]),
    );
    assert_eq!(c_resp, 200);
    let j_resp = Json::parse(&b_resp).expect("json");
    assert_eq!(
        j_resp.get("response").get_str("type"),
        Some("PartyRpc.RespondToInviteV1Response")
    );
    assert_eq!(
        j_resp
            .get("response")
            .get("payload")
            .get("party")
            .get_str("partyId"),
        Some(party_id.as_str())
    );

    let _ = handle_rpc(13, "PartyRpc.LeaveV1Request", &Json::obj(vec![]));
}

#[test]
fn kick_self_clears_current_party_and_create_game_honors_port() {
    let _g = test_guard();
    let (local_peer, _, _, _) = local_identity();
    let local_pid = player_id_of(local_peer);

    let (c1, _) = handle_rpc(20, "PartyRpc.CreateV1Request", &Json::obj(vec![]));
    assert_eq!(c1, 200);

    let (c_kick, _) = handle_rpc(
        21,
        "PartyRpc.KickV1Request",
        &Json::obj(vec![("playerId", Json::str(local_pid))]),
    );
    assert_eq!(c_kick, 200);

    let (c_sync, b_sync) = handle_rpc(22, "PartyRpc.SyncV1Request", &Json::obj(vec![]));
    assert_eq!(c_sync, 200);
    let j_sync = Json::parse(&b_sync).expect("json");
    assert!(j_sync.get("response").get("payload").get("party").is_null());

    let (c_gi, b_gi) = handle_rpc(
        23,
        "GameInstanceRpc.CreateV1Request",
        &Json::obj(vec![
            ("port", Json::int(9001)),
            ("ext", Json::obj(vec![("mode", Json::str("coop"))])),
        ]),
    );
    assert_eq!(c_gi, 200);
    let j_gi = Json::parse(&b_gi).expect("json");
    assert_eq!(
        j_gi.get("response")
            .get("payload")
            .get("hostConnectionDetails")
            .get("port")
            .as_i64(),
        Some(9001)
    );
}

#[test]
fn from_lan_lobby_prunes_departed_members_promotes_leader_and_keeps_metadata() {
    let peer_a = PeerId([0x11; 16]);
    let peer_b = PeerId([0x22; 16]);
    let pid_a = player_id_of(peer_a);
    let pid_b = player_id_of(peer_b);

    let players_json = Json::Arr(vec![
        PartyPlayerRec {
            player_id: pid_a.clone(),
            social_id: pid_a,
            display_name: "Alice".to_string(),
            discriminator: "0001".to_string(),
            is_leader: true,
            is_ready: true,
            team_number: 0,
            ext: "{}".to_string(),
            zone_pings: BTreeMap::new(),
        }
        .to_json(),
        PartyPlayerRec {
            player_id: pid_b.clone(),
            social_id: pid_b.clone(),
            display_name: "Bob".to_string(),
            discriminator: "0002".to_string(),
            is_leader: false,
            is_ready: true,
            team_number: 1,
            ext: "{}".to_string(),
            zone_pings: BTreeMap::new(),
        }
        .to_json(),
    ])
    .to_string();

    let mut lob = Lobby::new(PARTY_NS);
    lob.id = "lan-1".to_string();
    lob.attrs = vec![
        pub_attr("pragma_party_id", "party-1"),
        pub_attr("pragma_invite_code", "ABCDEF"),
        pub_attr("pragma_version", "3"),
        pub_attr("pragma_ext", "{}"),
        pub_attr("pragma_players", &players_json),
        pub_attr("pragma_zones", r#"["us-east","eu-west"]"#),
        pub_attr("pragma_in_matchmaking", "true"),
    ];
    // Only peer_b remains in the LAN lobby; former leader peer_a departed.
    lob.members = vec![peerparty_core::Member {
        id: peer_b,
        attrs: Vec::new(),
    }];

    let rec = PartyRec::from_lan_lobby(&lob).expect("party");
    assert_eq!(rec.players.len(), 1);
    assert_eq!(rec.players[0].player_id, pid_b);
    assert!(rec.players[0].is_leader);
    assert_eq!(rec.preferred_zones, vec!["us-east", "eu-west"]);
    assert!(rec.in_matchmaking);
}

#[test]
fn non_host_cannot_mutate_or_end_game_instance() {
    let _g = test_guard();
    let other_host = player_id_of(PeerId([0x77; 16]));
    let gid = "gi-non-host-auth".to_string();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        st.insert_game(GameInstanceRec {
            game_instance_id: gid.clone(),
            lan_id: None,
            host_player_id: other_host.clone(),
            host_ip: "10.0.0.5".to_string(),
            host_port: 7777,
            version: 1,
            ext: "{}".to_string(),
            players: vec![other_host],
            linked: true,
        });
    }
    let payload = Json::obj(vec![
        ("gameInstanceId", Json::str(&gid)),
        ("port", Json::int(9999)),
        ("ext", Json::obj(vec![("pwn", Json::Bool(true))])),
    ]);
    for rpc in [
        "GameInstanceRpc.UpdateGameInstanceV1Request",
        "GameInstanceRpc.EndGameV1Request",
        "GameInstanceRpc.LeaveV1Request",
        "GameInstanceRpc.DeclineReconnectV1Request",
        "GameInstanceRpc.LinkV1Request",
        "GameInstanceRpc.UnlinkV1Request",
        "GameInstanceRpc.ConnectPlayersV1Request",
        "GameInstanceRpc.ConnectMorePlayersV1Request",
    ] {
        let (code, _) = handle_rpc(99, rpc, &payload);
        assert_eq!(code, 403, "{rpc} must reject unauthorized caller");
    }
    let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
    let g = st.games.get(&gid).expect("game must remain intact");
    assert_eq!(g.host_port, 7777);
    assert!(g.linked);
    st.game_order.retain(|k| k != &gid);
    st.games.remove(&gid);
    if st.current_game_id.as_deref() == Some(gid.as_str()) {
        st.current_game_id = None;
    }
}

#[test]
fn party_from_lan_lobby_caps_players_at_max() {
    let players: Vec<Json> = (0..(MAX_PARTY_PLAYERS + 16))
        .map(|i| {
            Json::obj(vec![
                ("playerId", Json::str(format!("p-{i}"))),
                ("socialId", Json::str(format!("s-{i}"))),
                (
                    "displayName",
                    Json::obj(vec![
                        ("displayName", Json::str(format!("Player{i}"))),
                        ("discriminator", Json::str("0001")),
                    ]),
                ),
            ])
        })
        .collect();
    let mut lobby = Lobby::new(PARTY_NS);
    lobby.id = "lan-cap-test".to_string();
    lobby.attrs = vec![
        pub_attr("pragma_party_id", "party-cap-test"),
        pub_attr("pragma_players", &Json::Arr(players).to_string()),
    ];
    let rec = PartyRec::from_lan_lobby(&lobby).expect("party parsed");
    assert_eq!(rec.players.len(), MAX_PARTY_PLAYERS);
}
