use super::*;
use crate::util::ws::DuplexMock;

#[test]
fn handshake_sends_push_token_and_config_and_heartbeat_replies_pong() {
    let (tx, rx) = mpsc::sync_channel(OUT_QUEUE_CAP);
    let mut authed = false;

    // First frame triggers atomic Batch(PushToken, PushMessageHeader(CONFIG), PushConfigurationMessage).
    handle_client_binary(b"\x08\x01", &tx, &mut authed);
    assert!(authed);
    let Out::Batch(frames) = rx.try_recv().unwrap() else {
        panic!("expected atomic Batch for handshake");
    };
    assert_eq!(frames.len(), 3);
    assert!(frames.iter().all(|b| !b.is_empty()));

    // Heartbeat frame -> SERVER_PONG header.
    let mut hb = PbWriter::new();
    hb.write_i32(1, CLIENT_MSG_HEARTBEAT);
    handle_client_binary(&hb.into_bytes(), &tx, &mut authed);
    let Out::Single(pong) = rx.try_recv().unwrap() else {
        panic!("expected Single frame for pong");
    };
    let mut r = PbReader::new(&pong);
    let mut msg_type = 0;
    while let Some((f, wire)) = r.next_tag() {
        if f == 2 && wire == WIRE_VARINT {
            msg_type = r.read_i32().unwrap();
        } else {
            r.skip(wire);
        }
    }
    assert_eq!(msg_type, PUSH_MSG_SERVER_PONG);
}

fn join_waiter_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    TEST_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn join_waiter_cleans_up_on_drop() {
    let _guard = join_waiter_test_lock();
    let lobby_id = "pros-test-drop-lobby";
    {
        let _waiter = register_join_waiter(lobby_id);
        let st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
        assert!(st.join_waiters.contains_key(lobby_id));
    }
    let st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
    assert!(!st.join_waiters.contains_key(lobby_id));
}

#[test]
fn signaling_target_extracts_field_4() {
    let mut sig = PbWriter::new();
    sig.write_string(1, "msg-1");
    sig.write_i32(2, 10); // REDSTONE
    sig.write_string(4, "0123456789abcdef0123456789abcdef");
    sig.write_bytes(5, b"offer");
    let raw = sig.into_bytes();
    assert_eq!(
        signaling_target_user_id(&raw).as_deref(),
        Some("0123456789abcdef0123456789abcdef")
    );
}

#[test]
fn ensure_signaling_sender_overwrites_spoofed_field_3() {
    let mut sig = PbWriter::new();
    sig.write_string(1, "msg-1");
    sig.write_string(3, "spoofed-sender");
    sig.write_string(4, "target-uid");
    sig.write_bytes(5, b"offer");
    let raw = sig.into_bytes();
    let patched = ensure_signaling_sender(&raw, "real-sender").unwrap();
    assert_eq!(
        signaling_target_user_id(&patched).as_deref(),
        Some("target-uid")
    );
    let mut r = PbReader::new(&patched);
    let mut senders = Vec::new();
    while let Some((f, wire)) = r.next_tag() {
        if f == 3 && wire == WIRE_LEN {
            senders.push(r.read_string().unwrap());
        } else {
            r.skip(wire).unwrap();
        }
    }
    assert_eq!(senders, vec!["real-sender".to_string()]);
}

#[test]
fn ensure_signaling_sender_rejects_malformed_or_unknown_wire_type() {
    let mut sig = PbWriter::new();
    sig.write_string(1, "msg-1");
    let mut raw = sig.into_bytes();
    // Unsupported wire type 3 (start group) before a spoofed field 3 must be rejected.
    raw.push((15u8 << 3) | 3);
    let mut spoof = PbWriter::new();
    spoof.write_string(3, "spoofed-sender");
    raw.extend_from_slice(&spoof.into_bytes());
    assert!(ensure_signaling_sender(&raw, "real-sender").is_none());
}

#[test]
fn broadcast_push_shares_arc_across_max_sockets_and_skips_dropped() {
    let mut txs = Vec::with_capacity(MAX_SOCKETS);
    let mut rxs = Vec::with_capacity(MAX_SOCKETS);
    for _ in 0..MAX_SOCKETS {
        let (tx, rx) = mpsc::sync_channel(OUT_QUEUE_CAP);
        txs.push(tx);
        rxs.push(rx);
    }

    let body = vec![0x42u8; 4096];
    broadcast_to_sockets(&txs, PUSH_MSG_SIGNALING, Some(&body));
    let mut first_hdr: Option<Arc<[u8]>> = None;
    let mut first_body: Option<Arc<[u8]>> = None;
    for rx in &rxs {
        let Out::Batch(frames) = rx.try_recv().expect("expected batch push") else {
            panic!("expected Batch for push with payload");
        };
        assert_eq!(frames.len(), 2);
        assert_eq!(&*frames[1], body.as_slice());
        if let (Some(fh), Some(fb)) = (&first_hdr, &first_body) {
            assert!(Arc::ptr_eq(fh, &frames[0]));
            assert!(Arc::ptr_eq(fb, &frames[1]));
        } else {
            first_hdr = Some(Arc::clone(&frames[0]));
            first_body = Some(Arc::clone(&frames[1]));
        }
    }
    drop(first_hdr);
    drop(first_body);

    // Drop half the receivers and verify active sockets still receive shared Arc<[u8]>.
    let kept: Vec<_> = rxs
        .into_iter()
        .enumerate()
        .filter_map(|(i, rx)| if i % 2 == 0 { Some(rx) } else { None })
        .collect();
    let body2 = vec![0x99u8; 4096];
    broadcast_to_sockets(&txs, PUSH_MSG_SIGNALING, Some(&body2));
    let mut delivered_hdrs = Vec::with_capacity(kept.len());
    let mut delivered_bodies = Vec::with_capacity(kept.len());
    for rx in &kept {
        let Out::Batch(frames) = rx.try_recv().expect("active socket should receive push") else {
            panic!("expected Batch for push with payload");
        };
        assert_eq!(&*frames[1], body2.as_slice());
        delivered_hdrs.push(Arc::clone(&frames[0]));
        delivered_bodies.push(Arc::clone(&frames[1]));
    }
    if let (Some(fh), Some(fb)) = (delivered_hdrs.first(), delivered_bodies.first()) {
        assert_eq!(Arc::strong_count(fh), kept.len());
        assert_eq!(Arc::strong_count(fb), kept.len());
        assert!(delivered_hdrs.iter().all(|h| Arc::ptr_eq(fh, h)));
        assert!(delivered_bodies.iter().all(|b| Arc::ptr_eq(fb, b)));
    }
}

#[test]
fn serve_stream_rejects_orphan_continuation_with_1002() {
    let req = Request {
        method: "GET".into(),
        path: "/push".into(),
        headers: vec![(
            "Sec-WebSocket-Key".into(),
            "dGhlIHNhbXBsZSBub25jZQ==".into(),
        )],
        body: Vec::new(),
    };
    let mut sock = DuplexMock {
        read_buf: std::io::Cursor::new(Vec::new()),
        written: Vec::new(),
    };
    let orphan = frame(0, b"stray");
    serve_stream(&mut sock, &req, orphan, |_, _| {});
    let head_end = crate::util::http::find(&sock.written, b"\r\n\r\n").expect("http head") + 4;
    let (fin, op, payload, _) =
        crate::util::ws::parse_frame(&sock.written[head_end..]).expect("close");
    assert!(fin);
    assert_eq!(op, crate::util::ws::OP_CLOSE);
    assert_eq!(payload, 1002u16.to_be_bytes());
}

#[test]
fn serve_stream_reassembles_fragmented_handshake() {
    let req = Request {
        method: "GET".into(),
        path: "/push".into(),
        headers: vec![(
            "Sec-WebSocket-Key".into(),
            "dGhlIHNhbXBsZSBub25jZQ==".into(),
        )],
        body: Vec::new(),
    };
    let mut pending = vec![0x02, 1, 0x08]; // FIN=0, OP_BINARY
    pending.extend_from_slice(&[0x80, 1, 0x01]); // FIN=1, OP_CONT
    let mut sock = DuplexMock {
        read_buf: std::io::Cursor::new(Vec::new()),
        written: Vec::new(),
    };
    serve_stream(&mut sock, &req, pending, |_, _| {});
    let head_end = crate::util::http::find(&sock.written, b"\r\n\r\n").expect("http head") + 4;
    let (fin, op, _, _) =
        crate::util::ws::parse_frame(&sock.written[head_end..]).expect("token frame");
    assert!(fin);
    assert_eq!(op, OP_BINARY);
}

#[test]
fn register_join_waiter_evicts_oldest_in_fifo_order() {
    let _guard = join_waiter_test_lock();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
        st.join_waiters.clear();
        st.join_waiter_order.clear();
    }
    let mut guards = Vec::with_capacity(MAX_PENDING_JOINS + 1);
    for i in 0..=MAX_PENDING_JOINS {
        guards.push(register_join_waiter(&format!("fifo-lobby-{i}")));
    }
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
        assert_eq!(st.join_waiters.len(), MAX_PENDING_JOINS);
        assert!(!st.join_waiters.contains_key("fifo-lobby-0"));
        assert!(st.join_waiters.contains_key("fifo-lobby-1"));
        assert!(
            st.join_waiters
                .contains_key(&format!("fifo-lobby-{MAX_PENDING_JOINS}"))
        );
    }
    drop(guards);
}

#[test]
fn register_join_waiter_same_lobby_evicts_oldest_waiter() {
    let _guard = join_waiter_test_lock();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
        st.join_waiters.clear();
        st.join_waiter_order.clear();
    }
    let mut guards = Vec::with_capacity(MAX_WAITERS_PER_LOBBY + 1);
    for _ in 0..=MAX_WAITERS_PER_LOBBY {
        guards.push(register_join_waiter("same-lobby"));
    }
    let first_token = guards[0].token;
    let second_token = guards[1].token;
    let last_token = guards[MAX_WAITERS_PER_LOBBY].token;
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
        let list = st.join_waiters.get("same-lobby");
        assert_eq!(list.map(|q| q.len()), Some(MAX_WAITERS_PER_LOBBY));
        if let Some(q) = list {
            assert!(!q.iter().any(|(tok, _)| *tok == first_token));
            assert_eq!(q.front().map(|(tok, _)| *tok), Some(second_token));
            assert_eq!(q.back().map(|(tok, _)| *tok), Some(last_token));
        }
    }
    drop(guards);
}

#[test]
fn note_joined_evicts_oldest_in_fifo_order_and_prunes_on_left() {
    let mut set = HashSet::new();
    let mut order = VecDeque::new();
    for i in 0..MAX_TRACKED_LOBBIES {
        note_joined(&mut set, &mut order, &format!("lobby-{i}"));
    }
    // Re-inserting an existing ID must not duplicate or change eviction order.
    note_joined(&mut set, &mut order, "lobby-0");
    assert_eq!(set.len(), MAX_TRACKED_LOBBIES);
    assert_eq!(order.len(), MAX_TRACKED_LOBBIES);
    note_left(&mut set, &mut order, "lobby-1");
    assert_eq!(set.len(), MAX_TRACKED_LOBBIES - 1);
    assert_eq!(order.len(), MAX_TRACKED_LOBBIES - 1);
    note_joined(&mut set, &mut order, "lobby-new-1");
    note_joined(&mut set, &mut order, "lobby-new-2");
    assert_eq!(set.len(), MAX_TRACKED_LOBBIES);
    assert!(!set.contains("lobby-0"));
    assert!(set.contains("lobby-2"));
    assert!(set.contains("lobby-new-1"));
    assert!(set.contains("lobby-new-2"));
}
