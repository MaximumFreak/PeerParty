use super::*;

#[test]
fn parses_and_encodes_lobby_text_frames() {
    let raw = "type: setSessionAttributeRequest\nid: req-1\nkey: map\nvalue: arena\n";
    let parsed = parse_lobby_message(raw);
    assert_eq!(
        parsed.get("type").map(String::as_str),
        Some("setSessionAttributeRequest")
    );
    assert_eq!(parsed.get("id").map(String::as_str), Some("req-1"));
    assert_eq!(parsed.get("key").map(String::as_str), Some("map"));
    assert_eq!(parsed.get("value").map(String::as_str), Some("arena"));

    let enc = encode_lobby_message(&[("type", "test"), ("val", "a\nb\rc")]);
    assert_eq!(enc, "type: test\nval: abc\n");
}

#[test]
fn session_attribute_and_channel_requests_reply_with_code_zero() {
    let set_reply =
        handle_lobby_message("type: setSessionAttributeRequest\nid: 42\nkey: region\nvalue: lan\n")
            .unwrap();
    let p = parse_lobby_message(&set_reply);
    assert_eq!(
        p.get("type").map(String::as_str),
        Some("setSessionAttributeResponse")
    );
    assert_eq!(p.get("id").map(String::as_str), Some("42"));
    assert_eq!(p.get("code").map(String::as_str), Some("0"));

    let get_reply =
        handle_lobby_message("type: getSessionAttributeRequest\nid: 43\nkey: region\n").unwrap();
    let gp = parse_lobby_message(&get_reply);
    assert_eq!(gp.get("value").map(String::as_str), Some("lan"));
}

#[test]
fn waiters_clean_up_on_drop_and_deliver_early_search_results() {
    let lobby_id = "waiter-drop-test-lobby";
    {
        let _w = register_join_waiter(lobby_id);
        let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        assert!(st.join_waiters.contains_key(lobby_id));
    }
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        assert!(!st.join_waiters.contains_key(lobby_id));
    }

    let sid = 987_654_321u64;
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        let mut l = Lobby::new(GAME_SESSION_NS);
        l.id = "early-sess".into();
        st.early_searches.insert(sid, (Instant::now(), vec![l]));
    }
    let waiter = register_search_waiter(sid);
    let got = waiter.recv_timeout(Duration::from_millis(50)).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, "early-sess");
}

#[test]
fn insert_match_ticket_prunes_matched_tickets_when_full() {
    let prefix = "prune-test-";
    for i in 0..MAX_TICKETS {
        let tid = format!("{prefix}{i}");
        assert!(insert_match_ticket(MatchTicket {
            ticket_id: tid,
            match_pool: "quick".into(),
            namespace: "ns".into(),
            lobby_id: format!("mm-{i}"),
            created_at: String::new(),
            min_players: 2,
            max_players: 4,
            attributes_json: "{}".into(),
            matched_session_id: Some(format!("sess-{i}")),
        }));
    }
    let extra = format!("{prefix}extra");
    assert!(insert_match_ticket(MatchTicket {
        ticket_id: extra.clone(),
        match_pool: "quick".into(),
        namespace: "ns".into(),
        lobby_id: "mm-extra".into(),
        created_at: String::new(),
        min_players: 2,
        max_players: 4,
        attributes_json: "{}".into(),
        matched_session_id: None,
    }));
    assert!(remove_match_ticket(&extra).is_some());
}

#[test]
fn handshake_response_echoes_sec_websocket_protocol() {
    let mut req = Request {
        method: "GET".into(),
        path: "/lobby/".into(),
        headers: vec![
            (
                "sec-websocket-key".into(),
                "dGhlIHNhbXBsZSBub25jZQ==".into(),
            ),
            ("sec-websocket-protocol".into(), "v1.lobby, v2.lobby".into()),
        ],
        body: Vec::new(),
    };
    let resp = handshake_response(&req).unwrap();
    assert!(resp.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
    assert!(resp.contains("Sec-WebSocket-Protocol: v1.lobby\r\n"));
    assert!(resp.ends_with("\r\n\r\n"));

    req.headers.pop();
    let resp_no_proto = handshake_response(&req).unwrap();
    assert!(!resp_no_proto.contains("Sec-WebSocket-Protocol"));
    assert!(resp_no_proto.ends_with("\r\n\r\n"));
}
