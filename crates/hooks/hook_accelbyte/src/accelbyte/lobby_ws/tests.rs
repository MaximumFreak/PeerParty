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
        let mut l = Lobby::new(GAME_SESSION_NS);
        l.id = "early-sess".into();
        searches().complete(sid, vec![l]);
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
    let resp = crate::util::ws::handshake_response(&req, true).unwrap();
    assert!(resp.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
    assert!(resp.contains("Sec-WebSocket-Protocol: v1.lobby\r\n"));
    assert!(resp.ends_with("\r\n\r\n"));

    req.headers.pop();
    let resp_no_proto = crate::util::ws::handshake_response(&req, true).unwrap();
    assert!(!resp_no_proto.contains("Sec-WebSocket-Protocol"));
    assert!(resp_no_proto.ends_with("\r\n\r\n"));
}

fn broadcast_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    TEST_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn broadcast_raw_with_no_sockets_is_a_noop() {
    let _guard = broadcast_test_lock();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        st.sockets.clear();
    }
    broadcast_raw("x".repeat(4096));
    broadcast_raw(String::new());
}

#[test]
fn broadcast_raw_shares_arc_across_max_sockets_and_skips_dropped() {
    let _guard = broadcast_test_lock();
    let mut ids = Vec::with_capacity(MAX_SOCKETS);
    let mut active_rxs = Vec::with_capacity(MAX_SOCKETS);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        st.sockets.clear();
        for _ in 0..MAX_SOCKETS {
            let id = next_conn_id();
            let (tx, rx) = mpsc::channel();
            st.sockets.insert(id, tx);
            ids.push(id);
            active_rxs.push(rx);
        }
    }

    let payload = format!("type: testNotif\npayload: {}\n", "a".repeat(4096));
    broadcast_raw(payload.clone());
    let mut first: Option<Arc<str>> = None;
    for rx in &active_rxs {
        let Out::Text(msg) = rx.try_recv().expect("expected broadcast message");
        assert_eq!(&*msg, payload.as_str());
        if let Some(f) = &first {
            assert!(Arc::ptr_eq(f, &msg));
        } else {
            first = Some(msg);
        }
    }
    drop(first);

    // Drop half the receivers and verify active sockets still receive shared Arc<str>.
    let kept: Vec<_> = active_rxs
        .into_iter()
        .enumerate()
        .filter_map(|(i, rx)| if i % 2 == 0 { Some(rx) } else { None })
        .collect();
    let payload2 = format!("type: testNotif\npayload: {}\n", "b".repeat(4096));
    broadcast_raw(payload2.clone());
    let mut delivered = Vec::with_capacity(kept.len());
    for rx in &kept {
        let Out::Text(msg) = rx.try_recv().expect("active socket should receive message");
        assert_eq!(&*msg, payload2.as_str());
        delivered.push(msg);
    }
    if let Some(f) = delivered.first() {
        assert_eq!(Arc::strong_count(f), kept.len());
        assert!(delivered.iter().all(|m| Arc::ptr_eq(f, m)));
    }

    let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
    for id in ids {
        st.sockets.remove(&id);
    }
}

#[test]
fn encode_lobby_message_handles_clean_dirty_utf8_and_empty() {
    assert_eq!(encode_lobby_message(&[]), "");

    let clean = encode_lobby_message(&[
        ("type", "messageNotif"),
        ("id", "req-100"),
        ("topic", "OnSessionMembersChanged"),
        ("payload", "eyJvayI6dHJ1ZX0="),
        ("sentAt", "2026-12-26T16:26:33Z"),
        ("code", "0"),
    ]);
    assert_eq!(
        clean,
        concat!(
            "type: messageNotif\n",
            "id: req-100\n",
            "topic: OnSessionMembersChanged\n",
            "payload: eyJvayI6dHJ1ZX0=\n",
            "sentAt: 2026-12-26T16:26:33Z\n",
            "code: 0\n",
        ),
    );
    assert_eq!(clean.capacity(), clean.len());

    let dirty = encode_lobby_message(&[
        ("cr", "ab\rcd"),
        ("lf", "ef\ngh"),
        ("crlf", "ij\r\nkl"),
        ("only", "\r\n\r\n"),
    ]);
    assert_eq!(dirty, "cr: abcd\nlf: efgh\ncrlf: ijkl\nonly: \n");

    let utf8 = encode_lobby_message(&[
        ("clean_utf8", "caf\u{00e9} \u{65e5}\u{672c}\u{8a9e}"),
        ("dirty_utf8", "h\u{00e9}\r\nllo \u{1f389}\rworld\n!"),
    ]);
    assert_eq!(
        utf8,
        concat!(
            "clean_utf8: caf\u{00e9} \u{65e5}\u{672c}\u{8a9e}\n",
            "dirty_utf8: h\u{00e9}llo \u{1f389}world!\n",
        ),
    );
}
