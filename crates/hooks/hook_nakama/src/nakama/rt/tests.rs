use super::handlers::parse_i64_field;
use super::lan_sync::*;
use super::*;

#[test]
fn match_party_and_chat_packet_roundtrip_and_bounds() {
    let pkt = encode_match_packet("m1.peerparty", -42, true, b"hello");
    let (mid, op, rel, data) = decode_match_packet(&pkt).expect("decode match");
    assert_eq!(
        (mid, op, rel, data),
        ("m1.peerparty", -42, true, b"hello".as_slice())
    );

    let ppkt = encode_party_packet("p1.peerparty", 7, b"ping");
    let (pid, pop, pdata) = decode_party_packet(&ppkt).expect("decode party");
    assert_eq!((pid, pop, pdata), ("p1.peerparty", 7, b"ping".as_slice()));

    let cpkt = encode_chat_packet("1.global", "msg-1", r#"{"t":"hi"}"#);
    let (cid, mid2, content) = decode_chat_packet(&cpkt).expect("decode chat");
    assert_eq!((cid, mid2, content), ("1.global", "msg-1", r#"{"t":"hi"}"#));

    // Oversized payload is rejected.
    let huge = encode_match_packet("m1", 1, true, &vec![0u8; MAX_RELAY_PAYLOAD + 1]);
    assert!(decode_match_packet(&huge).is_none());
    assert!(decode_match_packet(b"truncated").is_none());
}

#[test]
fn ping_and_rpc_envelopes_reply_with_cid() {
    let pong = handle_envelope(999, "sid-1", r#"{"cid":"7","ping":{}}"#).expect("pong");
    let j = Json::parse(&pong).unwrap();
    assert_eq!(j.get_str("cid"), Some("7"));
    assert!(!j.get("pong").is_null());

    let rpc =
        handle_envelope(999, "sid-1", r#"{"cid":"8","rpc":{"id":"my_fn"}}"#).expect("rpc err");
    let j2 = Json::parse(&rpc).unwrap();
    assert_eq!(j2.get_str("cid"), Some("8"));
    assert_eq!(j2.get("error").get("code").as_i64(), Some(6));
}

#[test]
fn protojson_int64_accepts_string_and_number() {
    let s = Json::parse(r#"{"op_code":"12345"}"#).unwrap();
    let n = Json::parse(r#"{"op_code":67890}"#).unwrap();
    assert_eq!(parse_i64_field(&s, "op_code"), 12345);
    assert_eq!(parse_i64_field(&n, "op_code"), 67890);
}

use crate::util::ws::DuplexMock;

fn ws_req() -> Request {
    Request {
        method: "GET".into(),
        path: "/ws".into(),
        headers: vec![(
            "Sec-WebSocket-Key".into(),
            "dGhlIHNhbXBsZSBub25jZQ==".into(),
        )],
        body: Vec::new(),
    }
}

#[test]
fn ws_rejects_orphan_continuation_with_1002() {
    let mut sock = DuplexMock {
        read_buf: std::io::Cursor::new(Vec::new()),
        written: Vec::new(),
    };
    let orphan = crate::util::ws::frame(0, b"stray");
    serve_stream(&mut sock, &ws_req(), orphan);
    let head_end = crate::util::http::find(&sock.written, b"\r\n\r\n").expect("http head") + 4;
    let (fin, op, payload, _) =
        crate::util::ws::parse_frame(&sock.written[head_end..]).expect("close");
    assert!(fin);
    assert_eq!(op, crate::util::ws::OP_CLOSE);
    assert_eq!(payload, 1002u16.to_be_bytes());
}

#[test]
fn ws_reassembles_fragmented_ping_envelope() {
    let mut pending = vec![0x01, 12]; // FIN=0, OP_TEXT, len=12
    pending.extend_from_slice(br#"{"cid":"9",""#);
    pending.extend_from_slice(&[0x80, 9]); // FIN=1, OP_CONT, len=9
    pending.extend_from_slice(br#"ping":{}}"#);

    let mut sock = DuplexMock {
        read_buf: std::io::Cursor::new(Vec::new()),
        written: Vec::new(),
    };
    serve_stream(&mut sock, &ws_req(), pending);
    let head_end = crate::util::http::find(&sock.written, b"\r\n\r\n").expect("http head") + 4;
    let (fin, op, payload, _) =
        crate::util::ws::parse_frame(&sock.written[head_end..]).expect("pong");
    assert!(fin);
    assert_eq!(op, crate::util::ws::OP_TEXT);
    let j = Json::parse(std::str::from_utf8(&payload).unwrap()).unwrap();
    assert_eq!(j.get_str("cid"), Some("9"));
    assert!(!j.get("pong").is_null());
}

#[test]
fn matchmaker_matched_sets_only_token_oneof_arm() {
    let matched = build_matchmaker_matched(
        "ticket-1",
        "mm-abc.peerparty",
        Vec::new(),
        Json::obj(vec![]),
    );
    assert_eq!(matched.get_str("ticket"), Some("ticket-1"));
    assert_eq!(matched.get_str("token"), Some("mm-abc.peerparty"));
    assert!(matched.get("match_id").is_null());
}

fn pid(n: u64) -> peerparty_core::PeerId {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&n.to_le_bytes());
    peerparty_core::PeerId(bytes)
}

fn mm_lobby(id: &str, ns: &str, owner: u64, query: &str) -> Lobby {
    let mut lobby = Lobby::new(ns);
    lobby.id = id.to_owned();
    lobby.owner = pid(owner);
    lobby.attrs.push(peerparty_core::Attr {
        key: "query".to_owned(),
        value: peerparty_core::Value::Str(query.to_owned()),
        public: true,
    });
    lobby
}

#[test]
fn collect_matchmaker_candidates_small_dedups_and_preserves_order() {
    let me = pid(10);
    let found = vec![
        mm_lobby("me-dup", MM_NS, 10, "mode:a"),
        mm_lobby("p30-first", MM_NS, 30, "mode:a"),
        mm_lobby("wrong-ns", MATCH_NS, 40, "mode:a"),
        mm_lobby("wrong-q", MM_NS, 50, "mode:b"),
        mm_lobby("p20-first", MM_NS, 20, "*"),
        mm_lobby("p30-second", MM_NS, 30, "mode:a"),
        mm_lobby("p20-second", MM_NS, 20, "mode:a"),
    ];
    let got = collect_matchmaker_candidates(me, "my-ticket-lobby", "mode:a", &found);
    assert_eq!(
        got,
        vec![
            (pid(10), "my-ticket-lobby".to_owned()),
            (pid(30), "p30-first".to_owned()),
            (pid(20), "p20-first".to_owned()),
        ]
    );
}

#[test]
fn collect_matchmaker_candidates_large_uses_hashset_and_preserves_order() {
    let me = pid(1);
    let mut found = Vec::with_capacity(512);
    let mut expected = vec![(me, "self-lobby".to_owned())];
    for i in 0..512u64 {
        let owner = (i % 128) + 1;
        let id = format!("lob-{i}");
        let ns = if i % 17 == 0 { MATCH_NS } else { MM_NS };
        let q = if i % 13 == 0 { "other" } else { "ranked" };
        found.push(mm_lobby(&id, ns, owner, q));
        let owner_id = pid(owner);
        if ns == MM_NS && q == "ranked" && !expected.iter().any(|(p, _)| *p == owner_id) {
            expected.push((owner_id, id));
        }
    }
    let got = collect_matchmaker_candidates(me, "self-lobby", "ranked", &found);
    assert_eq!(got, expected);
}

#[test]
fn select_matchmaker_candidates_skips_when_local_peer_is_truncated_out() {
    let found = vec![
        mm_lobby("p1", MM_NS, 1, "ranked"),
        mm_lobby("p2", MM_NS, 2, "ranked"),
        mm_lobby("p3", MM_NS, 3, "ranked"),
    ];

    // Local peer with higher PeerId is truncated out of max_count=2; ticket stays queued.
    assert!(select_matchmaker_candidates(pid(10), "self-lobby", "ranked", 2, 2, &found).is_none());

    // Local peer within lowest max_count=2 peers still completes.
    let got = select_matchmaker_candidates(pid(2), "self-lobby", "ranked", 2, 2, &found)
        .expect("local peer within max_count should match");
    assert_eq!(
        got,
        vec![(pid(1), "p1".to_owned()), (pid(2), "self-lobby".to_owned()),]
    );
}

#[test]
fn pending_join_enforces_caps_and_rolls_back_only_failed_waiter() {
    let joins = Mutex::new("nakama.rt.joins.test", HashMap::new());
    let mut joined_calls = 0usize;

    // Fill per-lobby waiter cap and confirm the next registration is rejected before joining.
    for i in 0..MAX_WAITERS_PER_LOBBY {
        let tok = register_pending_join(
            &joins,
            (i + 1) as u64,
            "m-cap",
            (i + 1) as u64,
            Some("c"),
            "sid",
            JoinKind::Match {
                create_on_not_found: false,
            },
        );
        assert_eq!(tok, Some((i + 1) as u64));
    }
    let rejected = register_pending_join(
        &joins,
        999,
        "m-cap",
        999,
        Some("overflow"),
        "sid",
        JoinKind::Match {
            create_on_not_found: false,
        },
    );
    if rejected.is_some() {
        joined_calls += 1;
    }
    assert!(rejected.is_none());
    assert_eq!(joined_calls, 0);
    assert_eq!(
        lock_ordered(&joins, LockLevel::SdkState, "nakama.rt.joins.test")["m-cap"].len(),
        MAX_WAITERS_PER_LOBBY
    );

    // Roll back only the failed waiter token, leaving sibling waiters intact.
    assert!(rollback_pending_join(&joins, "m-cap", 1));
    assert!(!rollback_pending_join(&joins, "m-cap", 1));
    {
        let map = lock_ordered(&joins, LockLevel::SdkState, "nakama.rt.joins.test");
        assert_eq!(map["m-cap"].len(), MAX_WAITERS_PER_LOBBY - 1);
        assert!(map["m-cap"].iter().all(|w| w.token != 1));
        assert!(map["m-cap"].iter().any(|w| w.token == 2));
    }

    // Fill total pending-lobby cap and confirm new lobby is rejected.
    for i in 1..MAX_PENDING_JOINS {
        let id = format!("lob-{i}");
        let tok = register_pending_join(
            &joins,
            (1000 + i) as u64,
            &id,
            1,
            Some("c"),
            "sid",
            JoinKind::Party,
        );
        assert!(tok.is_some());
    }
    assert!(
        register_pending_join(
            &joins,
            5000,
            "lob-over",
            1,
            Some("c"),
            "sid",
            JoinKind::Party
        )
        .is_none()
    );
}

#[test]
fn pending_join_rollback_is_noop_after_concurrent_consume() {
    let joins = Mutex::new("nakama.rt.joins.test", HashMap::new());
    let tok = register_pending_join(&joins, 42, "m-race", 7, Some("1"), "sid", JoinKind::Party)
        .expect("register");
    // Simulate `handle_join_done` removing the waiter before `lan.join_by_id` returns `Err`.
    let consumed = lock_ordered(&joins, LockLevel::SdkState, "nakama.rt.joins.test")
        .remove("m-race")
        .expect("consumed");
    assert_eq!(consumed.len(), 1);
    assert_eq!(consumed[0].token, tok);
    // Rollback must report false (harmless no-op, so caller does not emit a duplicate reply).
    assert!(!rollback_pending_join(&joins, "m-race", tok));
    assert!(
        !lock_ordered(&joins, LockLevel::SdkState, "nakama.rt.joins.test").contains_key("m-race")
    );
}
