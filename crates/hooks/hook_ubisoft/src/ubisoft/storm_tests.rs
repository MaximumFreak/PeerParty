use super::*;

struct Duplex {
    rx: io::Cursor<Vec<u8>>,
    tx: Vec<u8>,
    flushes: usize,
}

impl Read for Duplex {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.rx.read(buf)
    }
}

impl Write for Duplex {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

fn ws_req() -> Request {
    Request {
        method: "GET".into(),
        path: "/v1/notifications".into(),
        headers: vec![(
            "Sec-WebSocket-Key".into(),
            "dGhlIHNhbXBsZSBub25jZQ==".into(),
        )],
        body: Vec::new(),
    }
}

#[test]
fn orphan_continuation_closes_with_1002_and_flushes() {
    let mut sock = Duplex {
        rx: io::Cursor::new(Vec::new()),
        tx: Vec::new(),
        flushes: 0,
    };
    serve_ws(&mut sock, &ws_req(), frame(0, b"stray"), |_, _| {});
    assert!(sock.flushes >= 2);
    let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
    let (fin, op, payload, _) = parse_frame(&sock.tx[head_end..]).expect("close");
    assert!(fin);
    assert_eq!(op, OP_CLOSE);
    assert_eq!(payload, 1002u16.to_be_bytes());
}

#[test]
fn oversized_ping_closes_with_flush() {
    let mut sock = Duplex {
        rx: io::Cursor::new(Vec::new()),
        tx: Vec::new(),
        flushes: 0,
    };
    serve_ws(&mut sock, &ws_req(), frame(OP_PING, &[1u8; 126]), |_, _| {});
    assert!(sock.flushes >= 2);
    let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
    let (fin, op, _, _) = parse_frame(&sock.tx[head_end..]).expect("close");
    assert!(fin);
    assert_eq!(op, OP_CLOSE);
}

#[test]
fn fragmented_message_reassembles_then_answers_ping() {
    let mut pending = vec![0x01, 3]; // FIN=0, OP_TEXT
    pending.extend_from_slice(b"abc");
    pending.extend_from_slice(&[0x80, 3]); // FIN=1, OP_CONT
    pending.extend_from_slice(b"def");
    pending.extend_from_slice(&frame(OP_PING, b"ok"));
    pending.extend_from_slice(&frame(OP_CLOSE, &[]));
    let mut sock = Duplex {
        rx: io::Cursor::new(Vec::new()),
        tx: Vec::new(),
        flushes: 0,
    };
    serve_ws(&mut sock, &ws_req(), pending, |_, _| {});
    assert!(sock.flushes >= 3);
    let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
    let (fin1, op1, p1, n1) = parse_frame(&sock.tx[head_end..]).expect("pong");
    assert!(fin1);
    assert_eq!((op1, p1.as_slice()), (OP_PONG, b"ok".as_slice()));
    let (fin2, op2, _, _) = parse_frame(&sock.tx[head_end + n1..]).expect("close");
    assert!(fin2);
    assert_eq!(op2, OP_CLOSE);
}

#[test]
fn interleaved_data_frame_closes_with_1002_and_flushes() {
    let mut pending = vec![0x01, 3]; // FIN=0, OP_TEXT
    pending.extend_from_slice(b"abc");
    pending.extend_from_slice(&frame(OP_BINARY, b"interleaved"));
    let mut sock = Duplex {
        rx: io::Cursor::new(Vec::new()),
        tx: Vec::new(),
        flushes: 0,
    };
    serve_ws(&mut sock, &ws_req(), pending, |_, _| {});
    assert!(sock.flushes >= 2);
    let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
    let (fin, op, payload, _) = parse_frame(&sock.tx[head_end..]).expect("close");
    assert!(fin);
    assert_eq!(op, OP_CLOSE);
    assert_eq!(payload, 1002u16.to_be_bytes());
}

#[test]
fn is_store_path_matches_whole_segments_only() {
    assert!(is_store_path("/v1/store/items"));
    assert!(is_store_path("/v2/commerce"));
    assert!(is_store_path("/v1/users/me/wallet/balance"));
    assert!(is_store_path("/checkout"));
    assert!(is_store_path("/v1/subscriptions/active"));
    assert!(!is_store_path("/v1/storefront_meta"));
    assert!(!is_store_path("/v1/catalogs_info"));
    assert!(!is_store_path("/v1/orders_history"));
    assert!(!is_store_path("/v1/profiles/sessions"));
}

#[test]
fn handle_http_rejects_encoded_params_and_nul_store_paths() {
    for path in [
        "/v1/%73tore/offers",
        "/v1/store;v=1/offers",
        "/v1/commerce%2Fcheckout",
        "/v1/store%00/offers",
    ] {
        let req = Request {
            method: "GET".into(),
            path: path.into(),
            headers: vec![],
            body: Vec::new(),
        };
        let (status, _) = handle_http(&req, Ipv4Addr::LOCALHOST, 21000, 21037);
        assert_eq!(status, 403, "{path}");
    }
}

#[test]
fn render_session_json_parity_and_escaping() {
    let mut cases: Vec<String> = [
        "",
        "plain ascii 123",
        "quote\"slash\\nl\ncr\rtab\t",
        "café 日本語 🎮",
        "mix\x00\x08\x0c\x1f\"\\✓",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    cases.extend((0u8..0x20).map(|b| (b as char).to_string()));
    let mut buf = String::new();
    for s in &cases {
        buf.clear();
        crate::util::json::push_json_str(&mut buf, s);
        assert_eq!(
            Json::parse(&buf).as_ref().and_then(Json::as_str),
            Some(s.as_str()),
            "round-trip mismatch for {s:?}: {buf}"
        );
    }
    let rec = quazal::SessionRecord {
        session_id: 42,
        session_uuid: Some("123e4567-e89b-12d3-a456-426614174000".into()),
        type_id: 7,
        host_pid: 1001,
        host_url: "udp:/address=127.0.0.1;port=21037\\path".into(),
        name: "Room \"A\"\n日本語".into(),
        max_players: 8,
        participants: vec![1001, 2002],
        lobby_id: None,
        attrs: HashMap::from([("k\"\\1".into(), "v\n\r\t\x00\x1f café".into())]),
    };
    let got = render_session_json(&rec);
    let expected = concat!(
        r#"{"sessionId":42,"typeId":7,"name":"Room \"A\"\n日本語","#,
        r#""hostPid":1001,"hostPeerUrl":"udp:/address=127.0.0.1;port=21037\\path","#,
        r#""maxPlayers":8,"players":[1001,2002],"#,
        r#""attributes":{"k\"\\1":"v\n\r\t\u0000\u001f café"},"#,
        r#""sessionUuid":"123e4567-e89b-12d3-a456-426614174000"}"#,
    );
    assert_eq!(got, expected);
    assert!(Json::parse(&got).is_some());
}

#[test]
fn render_session_json_empty_players_and_sorted_attrs() {
    let empty = quazal::SessionRecord {
        session_id: 1,
        session_uuid: None,
        type_id: 2,
        host_pid: 3,
        host_url: "udp:/address=10.0.0.1;port=21037".into(),
        name: "empty".into(),
        max_players: 4,
        participants: Vec::new(),
        lobby_id: None,
        attrs: HashMap::new(),
    };
    assert_eq!(
        render_session_json(&empty),
        r#"{"sessionId":1,"typeId":2,"name":"empty","hostPid":3,"hostPeerUrl":"udp:/address=10.0.0.1;port=21037","maxPlayers":4,"players":[],"attributes":{}}"#
    );
    let sorted = quazal::SessionRecord {
        participants: vec![10, 20, 30],
        attrs: [("z", "4"), ("a", "1"), ("m", "3"), ("b", "2")]
            .map(|(k, v)| (k.into(), v.into()))
            .into(),
        ..empty
    };
    assert_eq!(
        render_session_json(&sorted),
        r#"{"sessionId":1,"typeId":2,"name":"empty","hostPid":3,"hostPeerUrl":"udp:/address=10.0.0.1;port=21037","maxPlayers":4,"players":[10,20,30],"attributes":{"a":"1","b":"2","m":"3","z":"4"}}"#
    );
}

#[test]
fn record_and_targets_at_preserves_ttl_order_and_cap_semantics() {
    let mut relay = RelayPeers::new();
    let t0 = Instant::now();
    let a = SocketAddr::from(([127, 0, 0, 1], 10001));
    let b = SocketAddr::from(([127, 0, 0, 1], 10002));
    let c = SocketAddr::from(([127, 0, 0, 1], 10003));

    assert!(relay.record_and_targets_at(a, t0).is_empty());
    assert_eq!(relay.record_and_targets_at(b, t0), vec![a]);
    assert_eq!(relay.order.len(), 2);

    // Known fresh sender refreshes in place without duplicating order entry.
    let t1 = t0 + Duration::from_secs(10);
    let targets = relay.record_and_targets_at(b, t1);
    assert_eq!(targets, vec![a]);
    assert_eq!(relay.order.len(), 2);

    // At t0 + RELAY_PEER_TTL, `a` is expired and excluded from targets even on `b` fast path.
    let t_exp = t0 + RELAY_PEER_TTL;
    assert!(relay.record_and_targets_at(b, t_exp).is_empty());

    // A new sender `c` prunes expired `a` from both `peers` and `order`.
    assert_eq!(relay.record_and_targets_at(c, t_exp), vec![b]);
    assert!(!relay.peers.contains_key(&a));
    assert!(!relay.order.contains(&a));
    assert_eq!(relay.order.len(), 2);

    // Capacity cap evicts the oldest peer once MAX_RELAY_PEERS is reached.
    let mut capped = RelayPeers::new();
    for i in 0..(MAX_RELAY_PEERS as u16 + 1) {
        let addr = SocketAddr::from(([127, 0, 0, 1], 20000 + i));
        let _ = capped.record_and_targets_at(addr, t0);
    }
    assert_eq!(capped.peers.len(), MAX_RELAY_PEERS);
    assert_eq!(capped.order.len(), MAX_RELAY_PEERS);
    let first = SocketAddr::from(([127, 0, 0, 1], 20000));
    assert!(!capped.peers.contains_key(&first));
}
