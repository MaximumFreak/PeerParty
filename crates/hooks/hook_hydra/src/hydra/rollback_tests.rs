use super::*;

#[test]
fn parses_new_connection_and_input_packets() {
    let mut raw = Vec::new();
    raw.push(ClientMsgType::NewConnection as u8);
    raw.extend_from_slice(&7u32.to_le_bytes());
    raw.extend_from_slice(&1u16.to_le_bytes()); // version
    raw.extend_from_slice(&0u16.to_le_bytes()); // team
    raw.extend_from_slice(&1u16.to_le_bytes()); // player_index
    let mut mid = [0u8; 25];
    mid[..6].copy_from_slice(b"match1");
    raw.extend_from_slice(&mid);
    let mut key = [0u8; 45];
    key[..4].copy_from_slice(b"key1");
    raw.extend_from_slice(&key);
    let mut env = [0u8; 25];
    env[..3].copy_from_slice(b"lan");
    raw.extend_from_slice(&env);

    let (seq, pkt) = parse_client_packet(&raw).expect("parse new conn");
    assert_eq!(seq, 7);
    assert_eq!(
        pkt,
        ClientPacket::NewConnection {
            version: 1,
            team_id: 0,
            player_index: 1,
            match_id: "match1".into(),
            key: "key1".into(),
            env_id: "lan".into(),
        }
    );

    let mut inp = Vec::new();
    inp.push(ClientMsgType::Input as u8);
    inp.extend_from_slice(&8u32.to_le_bytes());
    inp.extend_from_slice(&10u32.to_le_bytes()); // start_frame
    inp.extend_from_slice(&11u32.to_le_bytes()); // client_frame
    inp.push(2); // num_frames
    inp.push(1); // num_checksums
    inp.extend_from_slice(&0x1122_3344u32.to_le_bytes());
    inp.extend_from_slice(&0x5566_7788u32.to_le_bytes());
    inp.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes());

    let (seq2, pkt2) = parse_client_packet(&inp).expect("parse input");
    assert_eq!(seq2, 8);
    assert_eq!(
        pkt2,
        ClientPacket::Input {
            start_frame: 10,
            client_frame: 11,
            inputs: vec![0x1122_3344, 0x5566_7788],
            checksums: vec![0xDEAD_BEEF],
        }
    );
}

#[test]
fn encodes_server_packets_with_expected_lengths() {
    let reply = encode_new_connection_reply(1, 1, 2, 0, MATCH_DURATION_FRAMES);
    assert_eq!(reply.len(), 5 + 9);
    assert_eq!(reply[0], ServerMsgType::NewConnectionReply as u8);

    let pi = encode_player_input(2, 2, &[10, 10], &[vec![1, 2], vec![3]], 10);
    assert_eq!(pi[0], ServerMsgType::PlayerInput as u8);
    assert_eq!(pi[5], 2);
    // 5 header + 1 num_players + 2*4 start_frames + 2*1 num_frames + 14 footer + 3*4 inputs
    assert_eq!(pi.len(), 5 + 1 + 8 + 2 + 14 + 12);
}

#[test]
fn rejects_truncated_packets() {
    // Truncated NewConnection (missing env_id bytes).
    let mut short_conn = vec![ClientMsgType::NewConnection as u8];
    short_conn.extend_from_slice(&1u32.to_le_bytes());
    short_conn.extend_from_slice(&[0u8; 6 + 25 + 45 + 10]);
    assert!(parse_client_packet(&short_conn).is_none());

    // Truncated Input claiming 2 frames but supplying only 1.
    let mut short_inp = vec![ClientMsgType::Input as u8];
    short_inp.extend_from_slice(&2u32.to_le_bytes());
    short_inp.extend_from_slice(&0u32.to_le_bytes());
    short_inp.extend_from_slice(&0u32.to_le_bytes());
    short_inp.push(2);
    short_inp.push(0);
    short_inp.extend_from_slice(&0x1234u32.to_le_bytes());
    assert!(parse_client_packet(&short_inp).is_none());

    // Truncated PlayerInputAck missing server_seq.
    let mut short_ack = vec![ClientMsgType::PlayerInputAck as u8];
    short_ack.extend_from_slice(&3u32.to_le_bytes());
    short_ack.push(1);
    short_ack.extend_from_slice(&5u32.to_le_bytes());
    assert!(parse_client_packet(&short_ack).is_none());
}

#[test]
fn evict_idle_matches_preserves_live_and_cleans_expired() {
    let mut st = RollbackState::default();
    let base = Instant::now();
    let live_addr = SocketAddr::from(([127, 0, 0, 1], 40001));
    let stale_addr = SocketAddr::from(([127, 0, 0, 1], 40002));

    // Empty map stays None without panicking.
    evict_idle_matches_at(&mut st, base);
    assert!(st.next_expire.is_none());

    st.matches.insert(
        "live".to_string(),
        RollbackMatch {
            expected_players: 2,
            expected_key: None,
            started: false,
            server_seq: 0,
            last_activity: base,
            players: Vec::new(),
        },
    );
    st.addr_to_match.insert(live_addr, "live".to_string());
    st.note_activity(base);
    let live_exp = base + MATCH_IDLE_TTL;
    assert_eq!(st.next_expire, Some(live_exp));

    // Unexpired fast-path: just before deadline keeps entry and cached next_expire.
    evict_idle_matches_at(&mut st, base + MATCH_IDLE_TTL - Duration::from_millis(1));
    assert_eq!(st.matches.len(), 1);
    assert_eq!(st.next_expire, Some(live_exp));

    // Exact boundary expiry (now == last_activity + MATCH_IDLE_TTL): evicts entry.
    evict_idle_matches_at(&mut st, live_exp);
    assert!(st.matches.is_empty());
    assert!(st.addr_to_match.is_empty());
    assert!(st.next_expire.is_none());

    // Partial expiry advances next_expire to the earliest surviving match.
    let t1 = base + Duration::from_secs(10);
    let t2 = base + Duration::from_secs(50);
    st.matches.insert(
        "stale".to_string(),
        RollbackMatch {
            expected_players: 2,
            expected_key: None,
            started: false,
            server_seq: 0,
            last_activity: t1,
            players: Vec::new(),
        },
    );
    st.addr_to_match.insert(stale_addr, "stale".to_string());
    st.note_activity(t1);
    st.matches.insert(
        "live".to_string(),
        RollbackMatch {
            expected_players: 2,
            expected_key: None,
            started: false,
            server_seq: 0,
            last_activity: t2,
            players: Vec::new(),
        },
    );
    st.addr_to_match.insert(live_addr, "live".to_string());
    st.note_activity(t2);
    assert_eq!(st.next_expire, Some(t1 + MATCH_IDLE_TTL));

    evict_idle_matches_at(&mut st, t1 + MATCH_IDLE_TTL);
    assert_eq!(st.matches.len(), 1);
    assert!(st.matches.contains_key("live"));
    assert!(!st.matches.contains_key("stale"));
    assert!(!st.addr_to_match.contains_key(&stale_addr));
    assert_eq!(st.next_expire, Some(t2 + MATCH_IDLE_TTL));

    // Refresh-before-expiry: old deadline sweeps safely and advances next_expire.
    let refreshed = t2 + Duration::from_secs(40);
    if let Some(m) = st.matches.get_mut("live") {
        m.last_activity = refreshed;
    }
    st.note_activity(refreshed);
    assert_eq!(st.next_expire, Some(t2 + MATCH_IDLE_TTL));

    evict_idle_matches_at(&mut st, t2 + MATCH_IDLE_TTL);
    assert_eq!(st.matches.len(), 1);
    assert!(st.matches.contains_key("live"));
    assert_eq!(st.next_expire, Some(refreshed + MATCH_IDLE_TTL));
}

#[test]
fn register_match_keeps_existing_entry_without_overwrite() {
    let id = "r114-idempotent-match";
    register_match(id, 3, Some("key-1"));
    register_match(id, 1, Some("key-2"));
    let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.rollback");
    assert_eq!(st.matches.get(id).map(|m| m.expected_players), Some(3));
    assert_eq!(
        st.matches.get(id).and_then(|m| m.expected_key.as_deref()),
        Some("key-1")
    );
    st.matches.remove(id);
}

#[test]
fn rejected_new_connection_preserves_prior_match() {
    let mut st = RollbackState::default();
    let client = SocketAddr::from(([127, 0, 0, 1], 41001));
    let replies = handle_new_connection(&mut st, client, 0, "prior".into(), String::new());
    assert_eq!(replies.len(), 2);
    assert_eq!(
        st.addr_to_match.get(&client).map(String::as_str),
        Some("prior")
    );

    for i in 1..MAX_UNVERIFIED_MATCHES {
        let other = SocketAddr::from(([127, 0, 0, 1], 41010 + i as u16));
        let r = handle_new_connection(&mut st, other, 0, format!("uv-{i}"), String::new());
        assert_eq!(r.len(), 2);
    }
    assert_eq!(st.matches.len(), MAX_UNVERIFIED_MATCHES);

    // Rejected auto-create when MAX_UNVERIFIED_MATCHES is full must keep prior membership.
    let rejected = handle_new_connection(&mut st, client, 0, "overflow".into(), String::new());
    assert!(rejected.is_empty());
    assert_eq!(
        st.addr_to_match.get(&client).map(String::as_str),
        Some("prior")
    );
    assert!(
        st.matches
            .get("prior")
            .is_some_and(|m| m.players.iter().any(|p| p.addr == client))
    );
    assert!(!st.matches.contains_key("overflow"));

    // Joining a full existing match must also preserve prior membership.
    let now = Instant::now();
    let full_players = (0..MAX_SLOTS)
        .map(|idx| RollbackPlayer {
            addr: SocketAddr::from(([127, 0, 0, 1], 42000 + idx as u16)),
            player_index: idx as u8,
            ready: false,
            last_frame: 0,
            frames: BTreeMap::new(),
        })
        .collect();
    st.matches.insert(
        "full".to_string(),
        RollbackMatch {
            expected_players: MAX_SLOTS as u8,
            expected_key: None,
            started: false,
            server_seq: 0,
            last_activity: now,
            players: full_players,
        },
    );
    let rejected_full = handle_new_connection(&mut st, client, 0, "full".into(), String::new());
    assert!(rejected_full.is_empty());
    assert_eq!(
        st.addr_to_match.get(&client).map(String::as_str),
        Some("prior")
    );
    assert!(
        st.matches
            .get("prior")
            .is_some_and(|m| m.players.iter().any(|p| p.addr == client))
    );
}

#[test]
fn ready_to_start_waits_for_expected_players() {
    let mid = "w18-wait-expected-match";
    register_match(mid, 2, None);
    let p1 = SocketAddr::from(([127, 0, 0, 1], 43001));
    let p2 = SocketAddr::from(([127, 0, 0, 1], 43002));

    let r1 = handle_packet(
        p1,
        ClientPacket::NewConnection {
            version: 1,
            team_id: 0,
            player_index: 0,
            match_id: mid.into(),
            key: String::new(),
            env_id: "lan".into(),
        },
    );
    assert_eq!(r1.len(), 2);

    // Player 1 readies before player 2 connects: match must not start prematurely.
    let early = handle_packet(p1, ClientPacket::ReadyToStartMatch { ready: 1 });
    assert!(early.is_empty(), "must wait for expected_players");
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "hydra.rollback");
        let m = st.matches.get(mid).expect("match exists");
        assert!(!m.started);
        assert_eq!(m.players.len(), 1);
    }

    // Player 2 connects and readies: match starts for both players with num_players = 2.
    let r2 = handle_packet(
        p2,
        ClientPacket::NewConnection {
            version: 1,
            team_id: 1,
            player_index: 1,
            match_id: mid.into(),
            key: String::new(),
            env_id: "lan".into(),
        },
    );
    assert_eq!(r2.len(), 2);

    let start = handle_packet(p2, ClientPacket::ReadyToStartMatch { ready: 1 });
    assert_eq!(start.len(), 4, "PlayersConfig + StartGame for each player");
    assert!(start.iter().any(|(dst, pkt)| {
        *dst == p1 && pkt[0] == ServerMsgType::PlayersConfigurationData as u8 && pkt[5] == 2
    }));
    assert!(
        start
            .iter()
            .any(|(dst, pkt)| *dst == p1 && pkt[0] == ServerMsgType::StartGame as u8)
    );
    assert!(
        start
            .iter()
            .any(|(dst, pkt)| *dst == p2 && pkt[0] == ServerMsgType::StartGame as u8)
    );

    let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.rollback");
    assert!(st.matches.get(mid).is_some_and(|m| m.started));
    st.matches.remove(mid);
    st.addr_to_match.remove(&p1);
    st.addr_to_match.remove(&p2);
}
