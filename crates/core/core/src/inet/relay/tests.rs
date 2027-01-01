use super::*;

#[test]
fn relay_frame_round_trip_and_bounds() {
    let r = [1u8; 16];
    let a = [2u8; 16];
    let b = [3u8; 16];
    let n = [4u8; 8];
    let c = [5u8; 16];

    let req = encode_challenge_req(&n);
    let ack = encode_challenge_ack(&n, &c);
    assert!(ack.len() <= req.len(), "no amplification on challenge");
    assert_eq!(decode(&req), Some(Frame::ChallengeReq { nonce: n }));
    assert_eq!(
        decode(&ack),
        Some(Frame::ChallengeAck {
            nonce: n,
            cookie: c
        })
    );

    let reg = encode_register(&r, &a, &n, &c);
    assert_eq!(
        decode(&reg),
        Some(Frame::Register {
            room_tag: r,
            token: a,
            nonce: n,
            cookie: c
        })
    );

    let fwd = encode_forward(&r, &a, &b, b"hello").unwrap();
    assert_eq!(
        decode(&fwd),
        Some(Frame::Forward {
            room_tag: r,
            src: a,
            dst: b,
            payload: b"hello"
        })
    );
    assert!(encode_forward(&r, &a, &b, &[]).is_none());
    assert!(encode_forward(&r, &a, &b, &vec![0u8; MAX_RELAY_PAYLOAD + 1]).is_none());

    let peers = encode_peers(&[a, b]);
    assert_eq!(decode(&peers), Some(Frame::Peers { tokens: vec![a, b] }));
}

#[test]
fn relay_server_requires_cookie_and_forwards_between_peers() {
    let mut srv = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let now = Instant::now();
    let pa: SocketAddr = "198.51.100.10:40001".parse().unwrap();
    let pb: SocketAddr = "203.0.113.20:40002".parse().unwrap();
    let room = [9u8; 16];
    let ta = [0x11; 16];
    let tb = [0x22; 16];

    // Unauthenticated register without valid cookie is ignored.
    let bad_reg = encode_register(&room, &ta, &[1; 8], &[0; 16]);
    assert!(srv.handle_packet(pa, &bad_reg, now).is_empty());

    // Challenge -> Register for A and B.
    let na = [1u8; 8];
    assert!(register_peer(&mut srv, pa, room, ta, na, now));
    let nb = [2u8; 8];
    assert!(register_peer(&mut srv, pb, room, tb, nb, now));

    // List returns only the other peer's token (no IP addresses).
    let list_a = srv.handle_packet(pa, &encode_list(&room, &ta), now);
    assert_eq!(
        decode(&list_a[0].1),
        Some(Frame::Peers { tokens: vec![tb] })
    );

    // Forwarding from spoofed IP fails.
    let spoof: SocketAddr = "198.51.100.99:40001".parse().unwrap();
    let pkt = encode_forward(&room, &ta, &tb, b"secret-cipher").unwrap();
    assert!(srv.handle_packet(spoof, &pkt, now).is_empty());

    // Forwarding from registered address reaches B.
    let fwd = srv.handle_packet(pa, &pkt, now);
    assert_eq!(fwd.len(), 1);
    assert_eq!(fwd[0].0, pb);
    assert_eq!(
        decode(&fwd[0].1),
        Some(Frame::Forward {
            room_tag: room,
            src: ta,
            dst: tb,
            payload: b"secret-cipher"
        })
    );

    // Idle expiry drops stale entries.
    let later = now + REG_TTL + Duration::from_secs(1);
    assert!(
        srv.handle_packet(pa, &encode_list(&room, &ta), later)
            .is_empty()
    );
}

#[test]
fn relay_server_blocks_cross_ip_takeover_and_allows_same_ip_rebind() {
    let mut srv = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let now = Instant::now();
    let pa: SocketAddr = "198.51.100.10:40001".parse().unwrap();
    let pa_rebind: SocketAddr = "198.51.100.10:40099".parse().unwrap();
    let attacker: SocketAddr = "203.0.113.55:50001".parse().unwrap();
    let room = [7u8; 16];
    let ta = [0x11; 16];

    assert!(register_peer(&mut srv, pa, room, ta, [1; 8], now));

    // Another IP with a valid cookie cannot hijack an active registration.
    assert!(!register_peer(&mut srv, attacker, room, ta, [2; 8], now));
    assert!(
        !srv.handle_packet(pa, &encode_list(&room, &ta), now)
            .is_empty()
    );

    // Same IP on a new port (NAT rebind) can update its own registration.
    assert!(register_peer(&mut srv, pa_rebind, room, ta, [3; 8], now));
    assert!(
        srv.handle_packet(pa, &encode_list(&room, &ta), now)
            .is_empty()
    );
    assert!(
        !srv.handle_packet(pa_rebind, &encode_list(&room, &ta), now)
            .is_empty()
    );

    // Once expired, another IP may register the token.
    let expired = now + REG_TTL + Duration::from_secs(1);
    assert!(register_peer(&mut srv, attacker, room, ta, [4; 8], expired));
}

#[test]
fn two_peers_connect_through_loopback_relay() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};

    struct TestHost {
        id: PeerId,
        ups: AtomicUsize,
        conns: Mutex<Vec<crate::inet::DirectTunnel>>,
    }
    impl crate::inet::Host for TestHost {
        fn me(&self) -> PeerId {
            self.id
        }
        fn name(&self) -> String {
            "p".into()
        }
        fn game(&self) -> String {
            "test:relay".into()
        }
        fn knows(&self, _: PeerId) -> bool {
            false
        }
        fn attach_tunnel(
            &self,
            tunnel: crate::inet::DirectTunnel,
            _expect: Option<PeerId>,
        ) -> std::io::Result<()> {
            self.conns.lock().unwrap().push(tunnel);
            Ok(())
        }
        fn tunnel_dgram(&self, _: SocketAddr, _: &[u8]) {}
        fn tunnel_up(&self, _: SocketAddr, _: crate::inet::Tunnel) {
            self.ups.fetch_add(1, Ordering::Relaxed);
        }
        fn tunnel_down(&self, _: SocketAddr, _: bool) {}
        fn tunnel_closed(&self, _: SocketAddr) {}
        fn log(&self, _: &str) {}
    }

    let mut srv = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let relay_addr = srv.local_addr().unwrap();
    let stop_srv = Arc::new(AtomicBool::new(false));
    let stop_srv2 = stop_srv.clone();
    let srv_thread = std::thread::spawn(move || {
        srv.run(&stop_srv2);
    });

    let ka = std::sync::Arc::new(crate::inet::public::IdentityKey::generate());
    let kb = std::sync::Arc::new(crate::inet::public::IdentityKey::generate());
    let ha = Arc::new(TestHost {
        id: PeerId::of_key(&ka.public()),
        ups: AtomicUsize::new(0),
        conns: Mutex::new(Vec::new()),
    });
    let hb = Arc::new(TestHost {
        id: PeerId::of_key(&kb.public()),
        ups: AtomicUsize::new(0),
        conns: Mutex::new(Vec::new()),
    });

    let room = crate::inet::RoomCode::generate();
    let mut ca = crate::inet::Config::new(room.clone());
    ca.dht = false;
    ca.stun = Vec::new();
    ca.portmap = false;
    ca.ipv6 = false;
    ca.allow_private = true;
    ca.relay = Some(relay_addr.to_string());
    let mut cb = ca.clone();
    ca.room_key = Some(ka);
    cb.room_key = Some(kb);
    cb.node_cache = None;
    ca.node_cache = None;

    let ia = crate::inet::Inet::start(ca, ha.clone()).unwrap();
    let ib = crate::inet::Inet::start(cb, hb.clone()).unwrap();

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut ok = false;
    while Instant::now() < deadline {
        let sa = ia.status();
        let sb = ib.status();
        if sa.relay_connected
            && sb.relay_connected
            && sa.peers.iter().any(|p| p.connected && p.relayed)
            && sb.peers.iter().any(|p| p.connected && p.relayed)
            && ha.ups.load(Ordering::Relaxed) >= 1
            && hb.ups.load(Ordering::Relaxed) >= 1
        {
            ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let sa = ia.status();
    let sb = ib.status();
    ia.stop();
    ib.stop();
    stop_srv.store(true, Ordering::Relaxed);
    let _ = srv_thread.join();
    assert!(
        ok,
        "peers did not establish relayed tunnel within timeout: sa={sa:?} sb={sb:?} ups=({}, {})",
        ha.ups.load(Ordering::Relaxed),
        hb.ups.load(Ordering::Relaxed)
    );
}

#[test]
fn relay_per_ip_limit_groups_ipv6_slash_64() {
    let mut srv = RelayServer::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let mut now = Instant::now();
    let room = [0xAAu8; 16];

    let mut register_from = |srv: &mut RelayServer, ip: &str, tok_byte: u8| -> bool {
        now += Duration::from_millis(500);
        let from: SocketAddr = format!("[{ip}]:40000").parse().unwrap();
        let mut token = [0u8; 16];
        token[0] = tok_byte;
        register_peer(srv, from, room, token, [tok_byte; 8], now)
    };

    // Fill MAX_PER_IP registrations from distinct addresses in the same IPv6 /64.
    for i in 1..=MAX_PER_IP {
        assert!(
            register_from(&mut srv, &format!("2001:db8:1:2::{i:x}"), i as u8),
            "registration {i} within /64 should succeed"
        );
    }
    // Another address in the same /64 must be refused by MAX_PER_IP.
    assert!(
        !register_from(&mut srv, "2001:db8:1:2::ff", 0xFF),
        "exceeding MAX_PER_IP within the same IPv6 /64 must be refused"
    );
    // A different /64 is still allowed.
    assert!(
        register_from(&mut srv, "2001:db8:1:3::1", 0xFE),
        "a different IPv6 /64 should still be allowed"
    );
}

fn assert_indices_consistent(srv: &RelayServer) {
    let mut expected_rooms: HashMap<[u8; 16], HashSet<[u8; 16]>> = HashMap::new();
    let mut expected_per_ip: HashMap<IpAddr, usize> = HashMap::new();
    for (&(room, token), entry) in &srv.regs {
        expected_rooms.entry(room).or_default().insert(token);
        *expected_per_ip.entry(entry.ip_key).or_insert(0) += 1;
        assert_eq!(entry.ip_key, limit_key(entry.addr.ip()));
    }
    assert_eq!(
        srv.by_room, expected_rooms,
        "by_room index drifted from regs"
    );
    assert_eq!(
        srv.per_ip, expected_per_ip,
        "per_ip index drifted from regs"
    );
}

fn register_peer(
    srv: &mut RelayServer,
    from: SocketAddr,
    room: [u8; 16],
    token: [u8; 16],
    nonce: [u8; 8],
    now: Instant,
) -> bool {
    let mut buf = [0u8; MAX_RELAY_PACKET];
    let Some((_, ack_len)) =
        srv.handle_packet_into(from, &encode_challenge_req(&nonce), now, &mut buf)
    else {
        return false;
    };
    let Some(Frame::ChallengeAck { cookie, .. }) = decode(&buf[..ack_len]) else {
        return false;
    };
    let Some((_, reg_len)) = srv.handle_packet_into(
        from,
        &encode_register(&room, &token, &nonce, &cookie),
        now,
        &mut buf,
    ) else {
        return false;
    };
    matches!(decode(&buf[..reg_len]), Some(Frame::Registered { .. }))
}

#[test]
fn relay_capacity_limits_and_index_consistency() {
    let mut srv = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let now = Instant::now();
    // Fill MAX_REGISTRATIONS (1024) across 64 rooms (16 peers per room).
    for i in 0..MAX_REGISTRATIONS {
        let mut room = [0u8; 16];
        room[0] = (i / 16) as u8;
        let mut token = [0u8; 16];
        token[0] = (i & 0xFF) as u8;
        token[1] = ((i >> 8) & 0xFF) as u8;
        let ip = Ipv4Addr::new(100, 64, ((i >> 8) & 0xFF) as u8, (i & 0xFF) as u8);
        let addr = SocketAddr::from((ip, 40000 + (i as u16 % 1000)));
        let nonce = (i as u64).to_le_bytes();
        assert!(
            register_peer(&mut srv, addr, room, token, nonce, now),
            "registration {i} should succeed"
        );
    }
    assert_eq!(srv.regs.len(), MAX_REGISTRATIONS);
    assert_eq!(srv.by_room.len(), 64);
    assert_indices_consistent(&srv);

    // 1,025th distinct registration is rejected.
    let overflow_addr: SocketAddr = "198.51.100.250:45000".parse().unwrap();
    assert!(!register_peer(
        &mut srv,
        overflow_addr,
        [99; 16],
        [0xEE; 16],
        [0xFF; 8],
        now
    ));
    assert_eq!(srv.regs.len(), MAX_REGISTRATIONS);
    assert_indices_consistent(&srv);

    // Fresh server verifies MAX_PEERS_LIST cap (32) with 40 peers in a single room.
    let mut srv2 = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let big_room = [0x42; 16];
    let mut first_addr: SocketAddr = "198.51.100.1:40000".parse().unwrap();
    let mut first_tok = [0u8; 16];
    for i in 0..40usize {
        let mut token = [0u8; 16];
        token[0] = i as u8;
        let ip = Ipv4Addr::new(100, 65, 0, i as u8);
        let addr = SocketAddr::from((ip, 41000 + i as u16));
        assert!(register_peer(
            &mut srv2,
            addr,
            big_room,
            token,
            (i as u64).to_le_bytes(),
            now
        ));
        if i == 0 {
            first_addr = addr;
            first_tok = token;
        }
    }
    let mut buf = [0u8; MAX_RELAY_PACKET];
    let (_, list_len) = srv2
        .handle_packet_into(
            first_addr,
            &encode_list(&big_room, &first_tok),
            now,
            &mut buf,
        )
        .unwrap();
    let Some(Frame::Peers { tokens }) = decode(&buf[..list_len]) else {
        panic!("expected Peers reply");
    };
    assert_eq!(tokens.len(), MAX_PEERS_LIST);
    assert!(!tokens.contains(&first_tok));
    assert_indices_consistent(&srv2);
}

#[test]
fn relay_lazy_expiry_and_sweep_keep_indices_clean() {
    let mut srv = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let t0 = Instant::now();
    let room = [0x55; 16];
    let pa: SocketAddr = "198.51.100.10:40001".parse().unwrap();
    let pb: SocketAddr = "198.51.100.20:40002".parse().unwrap();
    let ta = [0x11; 16];
    let tb = [0x22; 16];

    assert!(register_peer(&mut srv, pa, room, ta, [1; 8], t0));
    assert!(register_peer(&mut srv, pb, room, tb, [2; 8], t0));
    assert_indices_consistent(&srv);

    // Keep A alive just before expiry while B goes stale.
    let t_refresh = t0 + REG_TTL - Duration::from_secs(5);
    let mut buf = [0u8; MAX_RELAY_PACKET];
    assert!(
        srv.handle_packet_into(pa, &encode_list(&room, &ta), t_refresh, &mut buf)
            .is_some()
    );

    // Move past B's REG_TTL while A is still live; set last_sweep to t_past so
    // the check verifies lazy expiry directly without relying on the periodic sweep.
    let t_past = t0 + REG_TTL + Duration::from_millis(50);
    srv.last_sweep = t_past;
    let fwd_to_b = encode_forward(&room, &ta, &tb, b"hello").unwrap();
    assert!(
        srv.handle_packet_into(pa, &fwd_to_b, t_past, &mut buf)
            .is_none()
    );
    assert!(!srv.regs.contains_key(&(room, tb)));
    assert_indices_consistent(&srv);

    // B trying to forward after expiry is rejected immediately.
    let fwd_from_b = encode_forward(&room, &tb, &ta, b"late").unwrap();
    assert!(
        srv.handle_packet_into(pb, &fwd_from_b, t_past, &mut buf)
            .is_none()
    );

    // Advance past A's refreshed TTL (t_past, when A sent Forward) and trigger periodic sweep.
    let t_all_expired = t_past + REG_TTL + Duration::from_secs(2);
    let _ = srv.handle_packet_into(pa, &encode_list(&room, &ta), t_all_expired, &mut buf);
    assert!(srv.regs.is_empty());
    assert!(srv.by_room.is_empty());
    assert!(srv.per_ip.is_empty());
    assert_indices_consistent(&srv);
}

#[test]
fn relay_nat_rebind_and_cross_ip_preserve_indices() {
    let mut srv = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let now = Instant::now();
    let room = [0x77; 16];
    let ta = [0xA1; 16];
    let pa: SocketAddr = "203.0.113.10:40001".parse().unwrap();
    let pa_new_port: SocketAddr = "203.0.113.10:49999".parse().unwrap();
    let other_ip: SocketAddr = "203.0.113.99:40001".parse().unwrap();

    assert!(register_peer(&mut srv, pa, room, ta, [1; 8], now));
    assert_eq!(srv.per_ip.get(&limit_key(pa.ip())).copied(), Some(1));
    assert_indices_consistent(&srv);

    // Cross-IP takeover rejected while live; indices unchanged.
    assert!(!register_peer(&mut srv, other_ip, room, ta, [2; 8], now));
    assert_eq!(srv.per_ip.get(&limit_key(pa.ip())).copied(), Some(1));
    assert_eq!(srv.per_ip.get(&limit_key(other_ip.ip())), None);
    assert_indices_consistent(&srv);

    // Same-IP NAT rebind updates addr in place without incrementing per_ip.
    assert!(register_peer(&mut srv, pa_new_port, room, ta, [3; 8], now));
    assert_eq!(srv.per_ip.get(&limit_key(pa.ip())).copied(), Some(1));
    assert_eq!(srv.regs.get(&(room, ta)).map(|e| e.addr), Some(pa_new_port));
    assert_indices_consistent(&srv);

    // After expiry, other_ip can take over and old IP count drops to zero.
    let expired = now + REG_TTL + Duration::from_secs(1);
    assert!(register_peer(&mut srv, other_ip, room, ta, [4; 8], expired));
    assert_eq!(srv.per_ip.get(&limit_key(pa.ip())), None);
    assert_eq!(srv.per_ip.get(&limit_key(other_ip.ip())).copied(), Some(1));
    assert_indices_consistent(&srv);
}

#[test]
fn relay_handle_packet_into_round_trip() {
    let mut srv = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let now = Instant::now();
    let room = [0x88; 16];
    let pa: SocketAddr = "198.51.100.11:40001".parse().unwrap();
    let pb: SocketAddr = "198.51.100.12:40002".parse().unwrap();
    let ta = [0x01; 16];
    let tb = [0x02; 16];
    assert!(register_peer(&mut srv, pa, room, ta, [1; 8], now));
    assert!(register_peer(&mut srv, pb, room, tb, [2; 8], now));

    let mut buf = [0u8; MAX_RELAY_PACKET];
    let payload = vec![0xABu8; 1200];
    let fwd = encode_forward(&room, &ta, &tb, &payload).unwrap();
    let (to, len) = srv.handle_packet_into(pa, &fwd, now, &mut buf).unwrap();
    assert_eq!(to, pb);
    assert_eq!(
        decode(&buf[..len]),
        Some(Frame::Forward {
            room_tag: room,
            src: ta,
            dst: tb,
            payload: &payload
        })
    );
}

#[test]
fn relay_forward_invalid_dst_does_not_refresh_src_last_seen() {
    let mut srv = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let t0 = Instant::now();
    let t1 = t0 + Duration::from_secs(5);
    let room = [0x99; 16];
    let pa: SocketAddr = "198.51.100.21:40001".parse().unwrap();
    let ta = [0x11; 16];
    let missing_dst = [0x22; 16];
    let expired_dst = [0x33; 16];
    let pb: SocketAddr = "198.51.100.22:40002".parse().unwrap();

    assert!(register_peer(&mut srv, pa, room, ta, [1; 8], t0));
    assert!(register_peer(&mut srv, pb, room, expired_dst, [2; 8], t0));
    srv.regs.get_mut(&(room, expired_dst)).unwrap().last_seen = t0;
    srv.regs.get_mut(&(room, ta)).unwrap().last_seen = t0;

    let mut buf = [0u8; MAX_RELAY_PACKET];
    let fwd_missing = encode_forward(&room, &ta, &missing_dst, b"hi").unwrap();
    assert!(
        srv.handle_packet_into(pa, &fwd_missing, t1, &mut buf)
            .is_none()
    );
    assert_eq!(srv.regs.get(&(room, ta)).map(|e| e.last_seen), Some(t0));

    let t2 = t0 + REG_TTL + Duration::from_secs(1);
    srv.regs.get_mut(&(room, ta)).unwrap().last_seen = t2 - Duration::from_secs(1);
    let before = srv.regs.get(&(room, ta)).unwrap().last_seen;
    let fwd_expired = encode_forward(&room, &ta, &expired_dst, b"hi").unwrap();
    assert!(
        srv.handle_packet_into(pa, &fwd_expired, t2, &mut buf)
            .is_none()
    );
    assert_eq!(srv.regs.get(&(room, ta)).map(|e| e.last_seen), Some(before));
}

#[test]
fn relay_step_drains_burst_in_single_call() {
    let Ok(mut srv) = RelayServer::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))) else {
        panic!("bind relay failed");
    };
    let Ok(srv_addr) = srv.local_addr() else {
        panic!("relay local_addr failed");
    };
    let Ok(client) = UdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))) else {
        panic!("bind client failed");
    };
    if client
        .set_read_timeout(Some(Duration::from_millis(500)))
        .is_err()
    {
        panic!("set_read_timeout failed");
    }

    const BURST: u64 = 8;
    for i in 0..BURST {
        let req = encode_challenge_req(&i.to_le_bytes());
        if client.send_to(&req, srv_addr).is_err() {
            panic!("send_to failed");
        }
    }

    let mut srv_buf = vec![0u8; 2048];
    srv.step(&mut srv_buf);

    let mut rx = [0u8; MAX_RELAY_PACKET];
    let mut got = 0u64;
    while let Ok((n, _)) = client.recv_from(&mut rx) {
        if let Some(pkt) = rx.get(..n)
            && matches!(decode(pkt), Some(Frame::ChallengeAck { .. }))
        {
            got += 1;
        }
        if got == BURST {
            break;
        }
    }
    assert_eq!(got, BURST, "single step() should drain full burst");
}
