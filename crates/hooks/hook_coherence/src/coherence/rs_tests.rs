use super::*;

#[test]
fn tend_header_unreliable_and_reliable_roundtrip() {
    let mut buf = Vec::new();
    let un = TendHeader {
        is_reliable: false,
        packet_id: 0,
        received_id: 0,
        receive_mask: 0,
    };
    un.encode(&mut buf);
    assert_eq!(buf, [0x00]);
    assert_eq!(TendHeader::decode(&buf), Some((un, 1)));

    buf.clear();
    let rel = TendHeader {
        is_reliable: true,
        packet_id: 0x5A5,
        received_id: 0x3C3,
        receive_mask: 0xDEAD_BEEF,
    };
    rel.encode(&mut buf);
    assert_eq!(buf.len(), 7);
    assert_eq!(buf[0] & 0x80, 0x80);
    assert_eq!(TendHeader::decode(&buf), Some((rel, 7)));
}

#[test]
fn brisk_connect_request_parses_and_replies_connect_response() {
    let mut req = Vec::new();
    TendHeader {
        is_reliable: false,
        packet_id: 0,
        received_id: 0,
        receive_mask: 0,
    }
    .encode(&mut req);
    req.push(BRISK_MODE_OOB);
    req.push(OOB_CONNECT_REQ);
    req.extend_from_slice(&12u32.to_le_bytes()); // protocol_version
    req.extend_from_slice(&424242u64.to_le_bytes()); // room_uid
    req.push(4);
    req.extend_from_slice(b"sch1"); // schema_id
    req.extend_from_slice(&5u16.to_le_bytes());
    req.extend_from_slice(b"tok99"); // auth_token
    req.push(3);
    req.extend_from_slice(b"sec"); // room_secret
    req.push(0); // is_simulator
    req.extend_from_slice(&0u32.to_le_bytes()); // scene
    req.push(5);
    req.extend_from_slice(b"1.0.0"); // rs_version
    req.extend_from_slice(&1300u16.to_le_bytes()); // mtu
    req.extend_from_slice(&0u16.to_le_bytes()); // empty custom payload

    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(64);
    let cid = handle_rs_packet(&req, ClientSink::Tcp(tx), None, 0);
    assert!(cid.is_some());

    let resp = rx.try_recv().expect("ConnectResponse packet");
    let (hdr, len) = TendHeader::decode(&resp).expect("tend");
    assert!(!hdr.is_reliable);
    assert_eq!(resp[len], BRISK_MODE_OOB);
    assert_eq!(resp[len + 1], OOB_CONNECT_RESP);
    let resp_cid = u32::from_le_bytes([resp[len + 2], resp[len + 3], resp[len + 4], resp[len + 5]]);
    assert_eq!(Some(resp_cid), cid);
    assert_eq!(resp[len + 6], DEFAULT_SEND_FREQ);
}

#[test]
fn ping_server_echoes_single_byte() {
    let (ip, port) = ping_endpoint();
    assert_ne!(port, 0);
    let client = UdpSocket::bind("127.0.0.1:0").expect("client udp");
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    client
        .send_to(&[0x42], format!("{ip}:{port}"))
        .expect("send");
    let mut buf = [0u8; 8];
    let (n, _) = client.recv_from(&mut buf).expect("recv");
    assert_eq!(n, 1);
    assert_eq!(buf[0], 0x42);
}

#[test]
fn record_incoming_reliable_sets_bit_31_at_distance_32() {
    let (tx, _rx) = mpsc::sync_channel::<Vec<u8>>(64);
    let mut client = RsClient {
        room_uid: 1,
        is_simulator: false,
        send_freq: DEFAULT_SEND_FREQ,
        next_out_seq: 1,
        last_in_seq: 0,
        in_mask: 0,
        has_in_seq: false,
        last_seen: Instant::now(),
        sink: ClientSink::Tcp(tx),
    };
    client.record_incoming_reliable(10);
    client.record_incoming_reliable(42);
    assert_eq!(client.last_in_seq, 42);
    assert_eq!(client.in_mask, 1u32 << 31);
}

#[test]
fn kick_request_requires_same_room_authenticated_sender() {
    let make_connect = |room_uid: u64| {
        let mut req = Vec::new();
        TendHeader {
            is_reliable: false,
            packet_id: 0,
            received_id: 0,
            receive_mask: 0,
        }
        .encode(&mut req);
        req.push(BRISK_MODE_OOB);
        req.push(OOB_CONNECT_REQ);
        req.extend_from_slice(&12u32.to_le_bytes());
        req.extend_from_slice(&room_uid.to_le_bytes());
        req.push(0);
        req.extend_from_slice(&0u16.to_le_bytes());
        req.push(0);
        req.push(0);
        req.extend_from_slice(&0u32.to_le_bytes());
        req.push(0);
        req.extend_from_slice(&DEFAULT_MTU.to_le_bytes());
        req.extend_from_slice(&0u16.to_le_bytes());
        req
    };

    let room_a = next_room_uid();
    let room_b = next_room_uid();
    let (tx_a, _rx_a) = mpsc::sync_channel::<Vec<u8>>(64);
    let (tx_b, _rx_b) = mpsc::sync_channel::<Vec<u8>>(64);
    let cid_a = handle_rs_packet(
        &make_connect(room_a),
        ClientSink::Tcp(tx_a.clone()),
        None,
        0,
    )
    .expect("cid_a");
    let cid_b = handle_rs_packet(
        &make_connect(room_b),
        ClientSink::Tcp(tx_b.clone()),
        None,
        0,
    )
    .expect("cid_b");

    let mut kick = Vec::new();
    TendHeader {
        is_reliable: false,
        packet_id: 0,
        received_id: 0,
        receive_mask: 0,
    }
    .encode(&mut kick);
    kick.push(BRISK_MODE_OOB);
    kick.push(OOB_KICK_REQUEST);
    kick.extend_from_slice(&cid_a.to_le_bytes());

    // Unauthenticated sender and cross-room sender must not kick cid_a.
    handle_rs_packet(&kick, ClientSink::Tcp(tx_b.clone()), None, room_a);
    assert_eq!(connected_players_for_room(room_a), 1);
    handle_rs_packet(&kick, ClientSink::Tcp(tx_b), Some(cid_b), room_b);
    assert_eq!(connected_players_for_room(room_a), 1);

    // Same-room sender can kick cid_a.
    handle_rs_packet(&kick, ClientSink::Tcp(tx_a), Some(cid_a), room_a);
    assert_eq!(connected_players_for_room(room_a), 0);

    // Cleanup cid_b
    let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
    let _ = remove_client(&mut st, cid_b);
}

#[test]
fn kick_request_enforces_room_host_authority() {
    let make_connect = |room_uid: u64, is_simulator: bool| {
        let mut req = Vec::new();
        TendHeader {
            is_reliable: false,
            packet_id: 0,
            received_id: 0,
            receive_mask: 0,
        }
        .encode(&mut req);
        req.push(BRISK_MODE_OOB);
        req.push(OOB_CONNECT_REQ);
        req.extend_from_slice(&12u32.to_le_bytes());
        req.extend_from_slice(&room_uid.to_le_bytes());
        req.push(0); // schema_id len
        req.extend_from_slice(&0u16.to_le_bytes()); // auth_token len
        req.push(0); // room_secret len
        req.push(u8::from(is_simulator));
        req.extend_from_slice(&0u32.to_le_bytes()); // scene
        req.push(0); // rs_version len
        req.extend_from_slice(&DEFAULT_MTU.to_le_bytes());
        req.extend_from_slice(&0u16.to_le_bytes()); // custom payload len
        req
    };
    let make_kick = |target_cid: u32| {
        let mut kick = Vec::new();
        TendHeader {
            is_reliable: false,
            packet_id: 0,
            received_id: 0,
            receive_mask: 0,
        }
        .encode(&mut kick);
        kick.push(BRISK_MODE_OOB);
        kick.push(OOB_KICK_REQUEST);
        kick.extend_from_slice(&target_cid.to_le_bytes());
        kick
    };

    let room = next_room_uid();
    let (tx_host, _rx_host) = mpsc::sync_channel::<Vec<u8>>(64);
    let (tx_p1, _rx_p1) = mpsc::sync_channel::<Vec<u8>>(64);
    let (tx_p2, _rx_p2) = mpsc::sync_channel::<Vec<u8>>(64);

    let cid_host = handle_rs_packet(
        &make_connect(room, true),
        ClientSink::Tcp(tx_host.clone()),
        None,
        0,
    )
    .expect("cid_host");
    let cid_p1 = handle_rs_packet(
        &make_connect(room, false),
        ClientSink::Tcp(tx_p1.clone()),
        None,
        0,
    )
    .expect("cid_p1");
    // Late joiner claiming is_simulator=true must not steal host authority.
    let cid_p2 = handle_rs_packet(
        &make_connect(room, true),
        ClientSink::Tcp(tx_p2.clone()),
        None,
        0,
    )
    .expect("cid_p2");
    assert_eq!(connected_players_for_room(room), 3);

    // Non-host peer cannot kick the host or another peer.
    handle_rs_packet(
        &make_kick(cid_host),
        ClientSink::Tcp(tx_p1.clone()),
        Some(cid_p1),
        room,
    );
    assert_eq!(connected_players_for_room(room), 3);
    handle_rs_packet(
        &make_kick(cid_p2),
        ClientSink::Tcp(tx_p1.clone()),
        Some(cid_p1),
        room,
    );
    assert_eq!(connected_players_for_room(room), 3);

    // Late joiner with spoofed is_simulator=true still cannot kick the real host.
    handle_rs_packet(
        &make_kick(cid_host),
        ClientSink::Tcp(tx_p2.clone()),
        Some(cid_p2),
        room,
    );
    assert_eq!(connected_players_for_room(room), 3);

    // Non-host peer may kick itself.
    handle_rs_packet(
        &make_kick(cid_p1),
        ClientSink::Tcp(tx_p1),
        Some(cid_p1),
        room,
    );
    assert_eq!(connected_players_for_room(room), 2);

    // Host may kick another peer in the same room.
    handle_rs_packet(
        &make_kick(cid_p2),
        ClientSink::Tcp(tx_host.clone()),
        Some(cid_host),
        room,
    );
    assert_eq!(connected_players_for_room(room), 1);

    // Cleanup host and verify room_hosts entry is removed.
    let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
    let _ = remove_client(&mut st, cid_host);
    assert!(!st.room_hosts.contains_key(&room));
}

#[test]
fn tcp_oversized_frame_cleans_up_client_entry() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            serve_tcp_rs_client(stream);
        }
    });

    let room_uid = next_room_uid();
    let mut client = TcpStream::connect(addr).expect("connect");
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");

    let mut hs = Vec::with_capacity(10);
    hs.extend_from_slice(&TCP_MAGIC_CODE.to_le_bytes());
    hs.extend_from_slice(&room_uid.to_le_bytes());
    client.write_all(&hs).expect("handshake");

    // Send minimal ConnectRequest so serve_tcp_rs_client registers a client_id.
    let mut connect = Vec::new();
    TendHeader {
        is_reliable: false,
        packet_id: 0,
        received_id: 0,
        receive_mask: 0,
    }
    .encode(&mut connect);
    connect.push(BRISK_MODE_OOB);
    connect.push(OOB_CONNECT_REQ);
    client
        .write_all(&(connect.len() as u16).to_le_bytes())
        .expect("len");
    client.write_all(&connect).expect("connect");
    client.flush().expect("flush");

    // Wait for ConnectResponse so client_id is definitely registered.
    let mut resp_len = [0u8; 2];
    client.read_exact(&mut resp_len).expect("resp len");
    let rlen = usize::from(u16::from_le_bytes(resp_len));
    let mut resp = vec![0u8; rlen];
    client.read_exact(&mut resp).expect("resp body");
    assert_eq!(connected_players_for_room(room_uid), 1);

    // Send an oversized length prefix (> MAX_RS_PACKET); server must disconnect and clean up.
    let bad_len = (MAX_RS_PACKET as u16 + 1).to_le_bytes();
    let _ = client.write_all(&bad_len);
    let _ = client.flush();
    drop(client);

    server.join().expect("server thread");
    assert_eq!(connected_players_for_room(room_uid), 0);
}
