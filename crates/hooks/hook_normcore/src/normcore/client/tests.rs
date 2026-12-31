use super::*;

fn sample_room(name: &str) -> room::RoomRec {
    room::RoomRec {
        room_name: name.into(),
        region: "us-east".into(),
        app_key: "app".into(),
        quickmatch_group: "classic".into(),
        quickmatch_code: "ABC123".into(),
        capacity: 4,
        created_at: 1000,
        members: vec![42],
        lan_id: Some("lan-1".into()),
        lan_lobby: None,
        owner_client_id: 42,
    }
}

#[test]
fn roundtrips_server_answer_token() {
    let rec = sample_room("classic-ABC123");
    let encoded = encode_server_answer(&rec, 42);
    let decoded = decode_server_answer(&encoded).expect("valid token");
    assert_eq!(decoded.room_name, "classic-ABC123");
    assert_eq!(decoded.lan_id, "lan-1");
    assert_eq!(decoded.client_id, 42);
    assert_eq!(decoded.owner_id, 42);
    assert_eq!(decoded.created_at, 1000);
    assert!(decode_server_answer("not-our-sdp").is_none());
    let overflow_cid = format!(
        r#"{{"ppnc":1,"room":"r","lanId":"l","clientId":{},"ownerId":1}}"#,
        i64::from(i32::MAX) + 1
    );
    assert!(decode_server_answer(&overflow_cid).is_none());
    let overflow_owner = format!(
        r#"{{"ppnc":1,"room":"r","lanId":"l","clientId":1,"ownerId":{}}}"#,
        i64::from(i32::MIN) - 1
    );
    assert!(decode_server_answer(&overflow_owner).is_none());
}

#[test]
fn solo_connect_emits_connected_initial_snapshot_and_echoes_persistence() {
    let h = create();
    let rec = sample_room("solo-room-1");
    let answer = encode_server_answer(&rec, 77);
    assert!(connect(h, &answer));
    assert_eq!(client_id(h), 77);

    let e1 = poll_state_event(h).expect("connecting");
    assert_eq!(e1.code, EVENT_CONNECTING);
    let e2 = poll_state_event(h).expect("connected");
    assert_eq!(e2.code, EVENT_CONNECTED);
    assert!(poll_state_event(h).is_none());

    // Initial empty reliable snapshot moves Room -> Ready.
    let (cid, len, rel) = poll_persistence(h).expect("initial snapshot");
    assert_eq!(cid, -1);
    assert_eq!(len, 0);
    assert!(rel);
    assert_eq!(
        take_persistence_data_if_fits(h, usize::MAX, true).expect("data"),
        Vec::<u8>::new()
    );

    // Persistence send echoes back to self so Datastore ACKs updateID.
    assert!(send_persistence(h, &[1, 2, 3, 4], true));
    let (cid2, len2, rel2) = poll_persistence(h).expect("echoed delta");
    assert_eq!(cid2, 77);
    assert_eq!(len2, 4);
    assert!(rel2);
    assert_eq!(
        take_persistence_data_if_fits(h, usize::MAX, true).expect("echo data"),
        vec![1, 2, 3, 4]
    );

    // RPC send does not echo to self.
    assert!(send_rpc(h, &[9, 8], true));
    assert!(poll_rpc(h).is_none());

    disconnect(h);
    assert_eq!(client_id(h), -1);
    let e3 = poll_state_event(h).expect("disconnected");
    assert_eq!(e3.code, EVENT_DISCONNECTED_BY_USER);
    delete(h);
    assert!(!is_managed_handle(h));
}

#[test]
fn wire_packets_deliver_remote_persistence_rpc_and_sync_history() {
    let h = create();
    let rec = sample_room("multi-room-1");
    let answer = encode_server_answer(&rec, 100);
    assert!(connect(h, &answer));
    // Drain initial snapshot.
    assert!(poll_persistence(h).is_some());
    let _ = take_persistence_data_if_fits(h, usize::MAX, true);

    let peer = PeerId([0xAA; 16]);
    let p_pkt = encode_data_msg(MSG_PERSISTENCE, 200, true, "multi-room-1", &[0xDE, 0xAD]);
    on_lan_packet(peer, &p_pkt);
    let (cid, len, rel) = poll_persistence(h).expect("remote persistence");
    assert_eq!((cid, len, rel), (200, 2, true));
    assert_eq!(
        take_persistence_data_if_fits(h, usize::MAX, true).expect("bytes"),
        vec![0xDE, 0xAD]
    );

    let r_pkt = encode_data_msg(MSG_RPC, 200, false, "multi-room-1", &[0xBE, 0xEF]);
    on_lan_packet(peer, &r_pkt);
    let (rcid, rlen, rrel) = poll_rpc(h).expect("remote rpc");
    assert_eq!((rcid, rlen, rrel), (200, 2, false));
    assert_eq!(
        take_rpc_data_if_fits(h, usize::MAX, true).expect("rpc bytes"),
        vec![0xBE, 0xEF]
    );

    delete(h);
}

#[test]
fn wire_decode_rejects_truncated_and_bad_magic() {
    assert!(decode_wire(&[]).is_none());
    assert!(decode_wire(&[0, 1, 1, 0, 0, 0, 0, 1, 0, 0]).is_none());
    let valid_done = encode_sync_done(12345, "room-x");
    let decoded = decode_wire(&valid_done).expect("valid sync done");
    assert_eq!(decoded.room_name, "room-x");
    match decoded.kind {
        WireKind::SyncDone { room_time_ms } => assert_eq!(room_time_ms, 12345),
        _ => panic!("expected SyncDone"),
    }
    let oversized = vec![0xAA; MAX_MSG_BYTES + 1];
    let big_pkt = encode_data_msg(MSG_PERSISTENCE, 1, true, "room-x", &oversized);
    assert!(decode_wire(&big_pkt).is_none());
    let big_hist = encode_sync_history(1, "room-x", &oversized);
    assert!(decode_wire(&big_hist).is_none());
}

#[test]
fn late_joiner_sync_pins_single_responder_and_orders_history_before_live() {
    let h = create();
    let rec = sample_room("sync-room-1");
    let answer = encode_server_answer(&rec, 300);
    assert!(connect(h, &answer));

    // Put client back into awaiting-initial-sync state (simulating remote join).
    {
        let mut reg = lock_ordered(registry(), LockLevel::SdkState, "normcore.client");
        let c = reg.clients.get_mut(&h).expect("handle");
        c.reset_session_state();
        c.connected_at = Some(Instant::now());
        c.sync_deadline = Some(Instant::now() + Duration::from_secs(10));
    }

    let peer_a = PeerId([0x11; 16]);
    let peer_b = PeerId([0x22; 16]);

    // Live persistence arrives before history finishes.
    let live_pkt = encode_data_msg(MSG_PERSISTENCE, 100, true, "sync-room-1", &[0x99]);
    on_lan_packet(peer_a, &live_pkt);

    // Two peers both answer SyncReq; only the first responder (peer_a) must be accepted.
    let hist_a1 = encode_sync_history(100, "sync-room-1", &[0x01]);
    let hist_b1 = encode_sync_history(100, "sync-room-1", &[0xB1]);
    let hist_a2 = encode_sync_history(200, "sync-room-1", &[0x02]);
    let done_b = encode_sync_done(999_000, "sync-room-1");
    let done_a = encode_sync_done(5_000, "sync-room-1");

    on_lan_packet(peer_a, &hist_a1);
    on_lan_packet(peer_b, &hist_b1);
    on_lan_packet(peer_b, &done_b);
    assert!(poll_persistence(h).is_none());

    on_lan_packet(peer_a, &hist_a2);
    on_lan_packet(peer_a, &done_a);

    // Post-SyncDone history from peer_b must also be ignored.
    let late_b = encode_sync_history(100, "sync-room-1", &[0xB2]);
    on_lan_packet(peer_b, &late_b);

    // Delivery order: empty initial snapshot, hist_a1, hist_a2, live_pkt.
    let (c0, l0, r0) = poll_persistence(h).expect("initial snapshot");
    assert_eq!((c0, l0, r0), (-1, 0, true));
    assert_eq!(
        take_persistence_data_if_fits(h, usize::MAX, true).expect("snap"),
        Vec::<u8>::new()
    );

    let (c1, _, _) = poll_persistence(h).expect("hist 1");
    assert_eq!(c1, 100);
    assert_eq!(
        take_persistence_data_if_fits(h, usize::MAX, true).expect("h1"),
        vec![0x01]
    );

    let (c2, _, _) = poll_persistence(h).expect("hist 2");
    assert_eq!(c2, 200);
    assert_eq!(
        take_persistence_data_if_fits(h, usize::MAX, true).expect("h2"),
        vec![0x02]
    );

    let (c3, _, _) = poll_persistence(h).expect("live");
    assert_eq!(c3, 100);
    assert_eq!(
        take_persistence_data_if_fits(h, usize::MAX, true).expect("live bytes"),
        vec![0x99]
    );

    assert!(poll_persistence(h).is_none());
    assert!(room_time(h) >= 5.0 && room_time(h) < 100.0);

    delete(h);
}

#[test]
fn disconnect_resets_room_time_and_queues_and_short_buffer_preserves_staged() {
    let h = create();
    let rec = sample_room("lifecycle-room-1");
    let answer = encode_server_answer(&rec, 55);
    assert!(connect(h, &answer));
    // Drain initial snapshot.
    assert!(poll_persistence(h).is_some());
    let _ = take_persistence_data_if_fits(h, usize::MAX, true);

    assert!(send_persistence(h, &[10, 20, 30, 40], true));
    assert_eq!(poll_persistence(h), Some((55, 4, true)));

    // Undersized or null buffer must not drop the staged payload.
    assert!(take_persistence_data_if_fits(h, 2, true).is_none());
    assert!(take_persistence_data_if_fits(h, 4, false).is_none());
    assert_eq!(
        take_persistence_data_if_fits(h, 4, true).expect("retry succeeds"),
        vec![10, 20, 30, 40]
    );

    // Queue another message, then disconnect: room_time resets to 0 and queues clear.
    assert!(send_persistence(h, &[1, 2], true));
    disconnect(h);
    assert_eq!(room_time(h), 0.0);
    assert!(poll_persistence(h).is_none());

    delete(h);
}
