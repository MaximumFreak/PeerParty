use super::packet::*;
use super::registry::*;
use super::state_machine::*;
use crate::inet::*;

struct DummyHost(PeerId);

impl Host for DummyHost {
    fn me(&self) -> PeerId {
        self.0
    }
    fn name(&self) -> String {
        "me".into()
    }
    fn game(&self) -> String {
        "test:g".into()
    }
    fn knows(&self, _: PeerId) -> bool {
        false
    }
    fn attach_tunnel(&self, _: DirectTunnel, _: Option<PeerId>) -> io::Result<()> {
        Ok(())
    }
    fn tunnel_dgram(&self, _: SocketAddr, _: &[u8]) {}
    fn tunnel_up(&self, _: SocketAddr, _: Tunnel) {}
    fn tunnel_down(&self, _: SocketAddr, _: bool) {}
    fn tunnel_closed(&self, _: SocketAddr) {}
    fn log(&self, _: &str) {}
}

struct StubTickHooks {
    own_v6: Vec<SocketAddr>,
    knows: bool,
}

impl TickHooks for StubTickHooks {
    fn own_v6(&mut self, _now: Instant) -> &[SocketAddr] {
        &self.own_v6
    }

    fn host_knows(&self, _id: PeerId) -> bool {
        self.knows
    }
}

fn test_shared(now: Instant) -> Arc<Shared> {
    let me_id = PeerId::random();
    test_shared_with_host(now, me_id, Arc::new(DummyHost(me_id)))
}

fn test_shared_with_host(now: Instant, me_id: PeerId, host: Arc<dyn Host>) -> Arc<Shared> {
    let cfg = Config::new(RoomCode::generate());
    let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let local_port = sock.local_addr().unwrap().port();
    Arc::new(Shared {
        _own: Vec::new(),
        room_id: cfg.room.room_id(),
        init_key: cfg.room.init_key(),
        psk: cfg.room.psk(),
        disc: Mutex::new(Disc {
            dht: None,
            next_lookup: now,
            started: now,
            stun_servers: Vec::new(),
            stun_tx: HashMap::new(),
            stun_mapped: HashMap::new(),
            next_stun: now,
            cands: HashMap::new(),
            statics: Vec::new(),
            selves: HashSet::new(),
            banned: HashMap::new(),
            given_up: HashMap::new(),
            next_resolve: now,
            next_save: now + Duration::from_secs(60),
            relay: RelayState::Unconfigured,
            relay_peers: HashMap::new(),
        }),
        cfg,
        host,
        sock,
        sock6: None,
        own6: Mutex::new((None, Vec::new())),
        local_port,
        me: PeerInfo {
            id: me_id,
            game: "test:g".into(),
            name: "me".into(),
        },
        stop: AtomicBool::new(false),
        sessions: RwLock::new(HashMap::new()),
        alt_sessions: RwLock::new(HashMap::new()),
        workers: Arc::new(Workers::default()),
        naps: Naps::default(),
        ended: Mutex::new(Vec::new()),
        next_gen: Mutex::new(0),
        pubs: None,
        limit: Mutex::new(public::RateLimit::new(PUBLIC_INIT_BURST, PUBLIC_INIT_RATE)),
        max_sessions: MAX_SESSIONS,
        blocked_addrs: Mutex::new(HashMap::new()),
        cooldown: Mutex::new(HashMap::new()),
        recent_blocks: Mutex::new(Vec::new()),
        mapping: Mutex::new(None),
        map_note: Mutex::new(None),
        stop_mapping: AtomicBool::new(false),
        full_logged: Mutex::new(HashSet::new()),
        room_sig: Some(RoomSig {
            key: Arc::new(public::IdentityKey::generate()),
        }),
        cookie_jar: CookieJar::new(now, COOKIE_FOR),
        cookies: Mutex::new(public::RateLimit::new(COOKIE_BURST, COOKIE_RATE)),
        relay_addr: Mutex::new(None),
        relay_addr_v4: AtomicU64::new(0),
        relay_room_tag: [0; 16],
        relay_token: [0; 16],
        nat_stride: AtomicI32::new(0),
    })
}

#[test]
fn forged_confirm_does_not_mutate_peer_or_keys() {
    let now = Instant::now();
    let sh = test_shared(now);
    let from: SocketAddr = "127.0.0.1:45678".parse().unwrap();
    let slot = SessionSlot::new(Session::new(from, 1, now, false, Mode::Room));
    let our_blob = slot.inner.lock().eph.blob;
    sh.sessions.write().insert(from, slot.clone());

    let attacker = Ephemeral::new();
    let mut forged = head(T_CONFIRM).to_vec();
    forged.extend_from_slice(&sh.room_id);
    forged.extend_from_slice(&attacker.blob);
    forged.extend_from_slice(&our_blob);
    forged.extend_from_slice(&[0xAA; 32]);

    let acts = on_packet(&sh, from, &mut forged, now);
    assert!(acts.is_empty());
    {
        let s = slot.inner.lock();
        assert!(
            s.handshake.peer().is_none(),
            "forged CONFIRM must not set handshake peer"
        );
        assert!(
            s.handshake.keys().is_none(),
            "forged CONFIRM must not set handshake keys"
        );
        assert!(!s.handshake.is_confirmed());
    }

    // Even when a session already has a peer blob, a forged CONFIRM with another
    // sender blob must not overwrite it.
    let real = Ephemeral::new();
    assert!(slot.inner.lock().set_peer(&sh.cx(), real.blob));
    let acts = on_packet(&sh, from, &mut forged, now);
    assert!(acts.is_empty());
    let s = slot.inner.lock();
    assert_eq!(
        s.handshake.peer(),
        Some(&real.blob),
        "forged CONFIRM must not overwrite handshake peer"
    );
    assert!(!s.handshake.is_confirmed());
}

#[test]
fn predicted_port_confirm_rejection_removes_original_session_and_bans_both() {
    let now = Instant::now();
    let sh = test_shared(now);
    let orig: SocketAddr = "127.0.0.1:45678".parse().unwrap();
    let predicted: SocketAddr = "127.0.0.1:45679".parse().unwrap();
    let mut sess = Session::new(orig, 1, now, false, Mode::Room);
    sess.punch_alts.push(predicted);
    let our_blob = sess.eph.blob;
    sh.sessions.write().insert(orig, SessionSlot::new(sess));

    let peer_eph = Ephemeral::new();
    let peer_key = public::IdentityKey::generate();
    let peer_info = PeerInfo {
        id: PeerId::of_key(&peer_key.public()),
        game: "test:other".into(),
        name: "p".into(),
    };
    let body = public::advert(
        &peer_key,
        &sh.room_id,
        &peer_eph.blob,
        &our_blob,
        &peer_info.encode(),
    );
    let mut confirm =
        crate::inet::testing::confirm(&sh.cfg.room, &peer_eph, &our_blob, &body).unwrap();

    let acts = on_packet(&sh, predicted, &mut confirm, now);
    assert!(
        sh.sessions.read().is_empty(),
        "rejected predicted-port CONFIRM must remove the session stored under orig"
    );
    let banned: Vec<SocketAddr> = acts
        .iter()
        .filter_map(|a| match a {
            Act::Ban(addr) => Some(*addr),
            _ => None,
        })
        .collect();
    assert!(banned.contains(&predicted), "must ban predicted address");
    assert!(
        banned.contains(&orig),
        "must also ban original candidate address"
    );
}

#[test]
fn deliver_after_eof_preserves_finish_for_drain() {
    let now = Instant::now();
    let from: SocketAddr = "127.0.0.1:45680".parse().unwrap();
    let peer_id = PeerId::random();
    let mut sess = Session::new(from, 1, now, false, Mode::Room);
    sess.info = Some(PeerInfo {
        id: peer_id,
        game: "test:g".into(),
        name: "peer".into(),
    });
    let half = PipeHalf::new();
    let w = PipeWriter { half };
    w.close_both();
    let closed = Arc::new(AtomicBool::new(false));
    let eof = Arc::new(AtomicBool::new(true));
    sess.bridge = BridgeState::Attached(Bridge {
        mesh: "127.128.0.1:2".parse().unwrap(),
        in_pipe: w,
        closed: closed.clone(),
        eof: eof.clone(),
    });
    let hello = crate::wire::Msg::Hello {
        version: crate::wire::VERSION,
        game: "test:g".into(),
        id: peer_id,
        name: "peer".into(),
        udp: 0,
        key: [0; 32],
        nonce: [0; 16],
    }
    .encode();
    let mut frame = (hello.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(&hello);

    assert!(sess.deliver(&frame).is_ok());
    assert!(
        !closed.load(Ordering::Relaxed),
        "incoming data after graceful eof must not abort FINISH_FOR drain"
    );

    // Without graceful eof, a closed pipe marks the bridge closed so tick_sessions tears it down.
    eof.store(false, Ordering::Relaxed);
    assert!(sess.deliver(b"more").is_ok());
    assert!(
        closed.load(Ordering::Relaxed),
        "closed pipe without eof must mark bridge closed"
    );
}

#[test]
fn act_gone_marks_tunnel_down_before_closing_pipe() {
    use std::io::Read;

    struct OrderingHost {
        id: PeerId,
        down: Arc<AtomicBool>,
    }
    impl Host for OrderingHost {
        fn me(&self) -> PeerId {
            self.id
        }
        fn name(&self) -> String {
            "me".into()
        }
        fn game(&self) -> String {
            "test:g".into()
        }
        fn knows(&self, _: PeerId) -> bool {
            false
        }
        fn attach_tunnel(&self, _: DirectTunnel, _: Option<PeerId>) -> io::Result<()> {
            Ok(())
        }
        fn tunnel_dgram(&self, _: SocketAddr, _: &[u8]) {}
        fn tunnel_up(&self, _: SocketAddr, _: Tunnel) {}
        fn tunnel_down(&self, _: SocketAddr, leaving: bool) {
            assert!(leaving);
            thread::sleep(Duration::from_millis(20));
            self.down.store(true, Ordering::Release);
        }
        fn tunnel_closed(&self, _: SocketAddr) {}
        fn log(&self, _: &str) {}
    }

    let now = Instant::now();
    let me_id = PeerId::random();
    let down = Arc::new(AtomicBool::new(false));
    let sh = test_shared_with_host(
        now,
        me_id,
        Arc::new(OrderingHost {
            id: me_id,
            down: down.clone(),
        }),
    );
    let half = PipeHalf::new();
    let bridge = Bridge {
        mesh: "127.128.0.1:3".parse().unwrap(),
        in_pipe: PipeWriter { half: half.clone() },
        closed: Arc::new(AtomicBool::new(false)),
        eof: Arc::new(AtomicBool::new(false)),
    };
    let mut reader = PipeReader {
        half,
        read_timeout: Some(Duration::from_secs(2)),
    };
    let down_r = down.clone();
    let t = thread::spawn(move || {
        let mut buf = [0u8; 8];
        let n = reader.read(&mut buf).unwrap();
        (n, down_r.load(Ordering::Acquire))
    });
    thread::sleep(Duration::from_millis(10));
    let mut acts = ActBuf::default();
    acts.push(Act::Gone(Some(bridge), true));
    crate::inet::run(&sh, &mut acts);
    let (n, saw_down) = t.join().unwrap();
    assert_eq!(n, 0);
    assert!(
        saw_down,
        "reader must not observe EOF before tunnel_down(leaving=true) completes"
    );
}

#[test]
fn act_buf_batches_datagrams_and_reuses_arena() {
    struct CaptureHost {
        id: PeerId,
        got: Mutex<Vec<(SocketAddr, Vec<u8>)>>,
    }
    impl Host for CaptureHost {
        fn me(&self) -> PeerId {
            self.id
        }
        fn name(&self) -> String {
            "me".into()
        }
        fn game(&self) -> String {
            "test:g".into()
        }
        fn knows(&self, _: PeerId) -> bool {
            false
        }
        fn attach_tunnel(&self, _: DirectTunnel, _: Option<PeerId>) -> io::Result<()> {
            Ok(())
        }
        fn tunnel_dgram(&self, mesh: SocketAddr, data: &[u8]) {
            self.got.lock().push((mesh, data.to_vec()));
        }
        fn tunnel_up(&self, _: SocketAddr, _: Tunnel) {}
        fn tunnel_down(&self, _: SocketAddr, _: bool) {}
        fn tunnel_closed(&self, _: SocketAddr) {}
        fn log(&self, _: &str) {}
    }

    let now = Instant::now();
    let me_id = PeerId::random();
    let host = Arc::new(CaptureHost {
        id: me_id,
        got: Mutex::new(Vec::new()),
    });
    let sh = test_shared_with_host(now, me_id, host.clone());
    let mesh_a: SocketAddr = "127.128.0.1:10".parse().unwrap();
    let mesh_b: SocketAddr = "127.128.0.1:11".parse().unwrap();

    let mut acts = ActBuf::default();
    acts.push_dgram(mesh_a, b"first");
    acts.push_dgram(mesh_b, b"second");
    let cap_before = acts.dgram_bytes.capacity();
    crate::inet::run(&sh, &mut acts);
    assert!(acts.acts.is_empty());
    assert!(acts.dgram_bytes.is_empty());
    assert_eq!(
        acts.dgram_bytes.capacity(),
        cap_before,
        "arena capacity stays warm across batches"
    );

    // Second batch reuses the same arena allocation.
    let ptr_before = acts.dgram_bytes.as_ptr();
    acts.push_dgram(mesh_a, b"third");
    assert_eq!(acts.dgram_bytes.as_ptr(), ptr_before);
    crate::inet::run(&sh, &mut acts);

    let got = host.got.lock();
    assert_eq!(
        *got,
        vec![
            (mesh_a, b"first".to_vec()),
            (mesh_b, b"second".to_vec()),
            (mesh_a, b"third".to_vec()),
        ]
    );
}

#[test]
fn tx_batch_reuses_arena_and_flushes_stream_burst_in_order() {
    let now = Instant::now();
    let sh = test_shared(now);
    let peer_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    crate::sys::udp_buffers(&peer_rx, 1 << 20);
    peer_rx
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let peer_addr = peer_rx.local_addr().unwrap();

    let peer_eph = Ephemeral::new();
    let mut sess = Session::new(peer_addr, 1, now, false, Mode::Room);
    assert!(sess.set_peer(&sh.cx(), peer_eph.blob));
    sess.handshake.confirm(None);
    let peer_keys = Keys::derive(&sh.psk, &peer_eph, &sess.eph.blob).unwrap();

    // Queue ~10 KB so `Session::flush` emits a multi-packet encrypted burst into `TxBatch`.
    let payload: Vec<u8> = (0..10_000).map(|i| (i % 251) as u8).collect();
    sess.stream.write(&payload);

    let mut tx = TxBatch::default();
    {
        let mut cx = sh.cx_batched(&mut tx);
        sess.flush(&mut cx, now);
    }
    let queued = tx.v4.len();
    assert!(queued >= 8, "expected multi-packet burst, got {queued}");
    let cap_before = tx.bytes.capacity();
    let ptr_before = tx.bytes.as_ptr();
    tx.flush(&sh.sock, sh.sock6.as_ref());
    assert!(tx.bytes.is_empty() && tx.v4.is_empty() && tx.v6.is_empty());
    assert_eq!(
        tx.bytes.capacity(),
        cap_before,
        "arena capacity stays warm across flushes"
    );

    // Second push reuses the same arena allocation without reallocating.
    tx.push(peer_addr, b"reuse");
    assert_eq!(tx.bytes.as_ptr(), ptr_before);
    tx.v4.clear();
    tx.bytes.clear();

    // Verify all encrypted packets arrived on loopback in exact counter order and decrypt cleanly.
    let mut buf = [0u8; 2048];
    let mut decrypted_len = 0usize;
    for expected_counter in 0..queued as u64 {
        let (n, _) = peer_rx.recv_from(&mut buf).unwrap();
        assert!(n >= HEAD + 8 + 16);
        assert_eq!(&buf[..HEAD], &head(T_DATA));
        let c = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
        assert_eq!(c, expected_counter);
        let plain = peer_keys
            .open(c, &buf[..HEAD + 8], &buf[HEAD + 8..n])
            .unwrap();
        assert_eq!(plain[0], F_SEG);
        let seg_len = u16::from_le_bytes([plain[5], plain[6]]) as usize;
        decrypted_len += seg_len;
    }
    assert_eq!(decrypted_len, payload.len());
}

#[test]
fn relay_addr_lock_free_fast_path_and_v6_fallback() {
    let now = Instant::now();
    let sh = test_shared(now);
    assert_eq!(sh.relay_addr(), None);
    assert!(sh.cx().relay.is_none());

    let v4: SocketAddr = "198.51.100.42:7777".parse().unwrap();
    sh.set_relay_addr(Some(v4));
    assert_eq!(sh.relay_addr(), Some(v4));
    assert_eq!(sh.cx().relay.map(|(a, _, _)| a), Some(v4));

    // While the cold mutex is held, IPv4 reads still succeed lock-free.
    {
        let _hold = sh.relay_addr.lock();
        assert_eq!(sh.relay_addr(), Some(v4));
    }

    let v6: SocketAddr = "[2001:db8::9]:8888".parse().unwrap();
    sh.set_relay_addr(Some(v6));
    assert_eq!(sh.relay_addr(), Some(v6));
    assert_eq!(sh.cx().relay.map(|(a, _, _)| a), Some(v6));

    sh.set_relay_addr(None);
    assert_eq!(sh.relay_addr(), None);
    {
        let _hold = sh.relay_addr.lock();
        assert_eq!(sh.relay_addr(), None);
    }
}

#[test]
fn session_tx_send_dgram_decoupled_from_sessions_lock() {
    let now = Instant::now();
    let sh = test_shared(now);
    let peer_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    peer_rx
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let peer_addr = peer_rx.local_addr().unwrap();

    let peer2_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    peer2_rx
        .set_read_timeout(Some(Duration::from_millis(150)))
        .unwrap();
    let peer2_addr = peer2_rx.local_addr().unwrap();

    let peer_eph = Ephemeral::new();
    let mut sess = Session::new(peer_addr, 1, now, false, Mode::Room);
    assert!(sess.set_peer(&sh.cx(), peer_eph.blob));
    sess.handshake.confirm(None);
    let peer_keys = Keys::derive(&sh.psk, &peer_eph, &sess.eph.blob).unwrap();
    let keys = sess.handshake.keys_arc().unwrap();
    let tx_state = sess.tx_state.handle();
    let slot = SessionSlot::new(sess);
    sh.sessions.write().insert(peer_addr, slot.clone());

    // Sending a datagram must not acquire `sh.sessions`, the session lock, or `sh.relay_addr`.
    let t1 = now + Duration::from_secs(1);
    {
        let _ss = sh.sessions.write();
        let _s = slot.inner.lock();
        let _ra = sh.relay_addr.lock();
        tx_state.send_dgram(&keys, &mut sh.cx(), b"dgram-0", t1);
    }

    let mut buf = [0u8; 512];
    let (n, _) = peer_rx.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..HEAD], &head(T_DATA));
    let c0 = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
    assert_eq!(c0, 0);
    let plain = peer_keys
        .open(c0, &buf[..HEAD + 8], &buf[HEAD + 8..n])
        .unwrap();
    assert_eq!(plain[0], F_DGRAM);
    assert_eq!(u16::from_le_bytes([plain[1], plain[2]]) as usize, 7);
    assert_eq!(&plain[3..], b"dgram-0");

    // Interleaved stream send and keepalive timestamp tracking share the same counter/clock.
    {
        let mut s = slot.inner.lock();
        assert!(s.last_tx() >= t1);
        s.stream.write(b"stream-1");
        s.flush(&mut sh.cx(), t1);
        s.set_path(peer2_addr);
    }
    let (n, _) = peer_rx.recv_from(&mut buf).unwrap();
    let c1 = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
    assert_eq!(c1, 1);
    let plain1 = peer_keys
        .open(c1, &buf[..HEAD + 8], &buf[HEAD + 8..n])
        .unwrap();
    assert_eq!(plain1[0], F_SEG);

    // Path migration updates `SessionTx`'s lock-free route.
    tx_state.send_dgram(&keys, &mut sh.cx(), b"dgram-2", t1);
    let (n, _) = peer2_rx.recv_from(&mut buf).unwrap();
    let c2 = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
    assert_eq!(c2, 2);
    let plain2 = peer_keys
        .open(c2, &buf[..HEAD + 8], &buf[HEAD + 8..n])
        .unwrap();
    assert_eq!(plain2[0], F_DGRAM);
    assert_eq!(&plain2[3..], b"dgram-2");

    // Dropping the session closes `SessionTx` so stale closures stop sending.
    sh.sessions.write().remove(&peer_addr);
    drop(slot);
    tx_state.send_dgram(&keys, &mut sh.cx(), b"after-drop", t1);
    assert!(peer2_rx.recv_from(&mut buf).is_err());
}

#[test]
fn per_session_locks_allow_concurrent_data_and_stream_writes() {
    use std::io::Write;

    let now = Instant::now();
    let sh = test_shared(now);

    let peer_a_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    peer_a_rx
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let peer_a_addr = peer_a_rx.local_addr().unwrap();

    let peer_b_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    peer_b_rx
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let peer_b_addr = peer_b_rx.local_addr().unwrap();

    let make_confirmed = |addr: SocketAddr, epoch: u64| {
        let peer_eph = Ephemeral::new();
        let mut sess = Session::new(addr, epoch, now, false, Mode::Room);
        assert!(sess.set_peer(&sh.cx(), peer_eph.blob));
        sess.handshake.confirm(None);
        let peer_keys = Keys::derive(&sh.psk, &peer_eph, &sess.eph.blob).unwrap();
        let slot = SessionSlot::new(sess);
        sh.sessions.write().insert(addr, slot.clone());
        (slot, peer_keys)
    };

    let (slot_a, _keys_a) = make_confirmed(peer_a_addr, 1);
    let (slot_b, keys_b) = make_confirmed(peer_b_addr, 2);

    let mut writer_b = DirectWriter {
        sh: Arc::downgrade(&sh),
        slot: slot_b,
        closed: Arc::new(AtomicBool::new(false)),
        ours: None,
        write_timeout: Some(Duration::from_secs(1)),
        tx: Box::default(),
    };

    // Hold session A's mutex while exercising session B's DirectWriter and RX path.
    let _hold_a = slot_a.inner.lock();
    writer_b.write_all(b"peer-b-stream").unwrap();

    let mut buf = [0u8; 512];
    let (n, _) = peer_b_rx.recv_from(&mut buf).unwrap();
    let c = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
    let plain = keys_b.open(c, &buf[..HEAD + 8], &buf[HEAD + 8..n]).unwrap();
    assert_eq!(plain[0], F_SEG);
    let seg_len = u16::from_le_bytes([plain[5], plain[6]]) as usize;
    assert_eq!(&plain[7..7 + seg_len], b"peer-b-stream");

    // Inbound T_DATA (F_PING) for session B also proceeds while session A is locked.
    let mut ping_pkt = head(T_DATA).to_vec();
    ping_pkt.extend_from_slice(&0u64.to_le_bytes());
    let mut ping_body = [0u8; 9];
    ping_body[0] = F_PING;
    ping_body[1..9].copy_from_slice(&42u64.to_le_bytes());
    let sealed = keys_b.seal(0, &ping_pkt, &ping_body);
    ping_pkt.extend_from_slice(&sealed);

    let acts = on_packet(&sh, peer_b_addr, &mut ping_pkt, now);
    assert!(acts.is_empty());

    let (n, _) = peer_b_rx.recv_from(&mut buf).unwrap();
    let c = u64::from_le_bytes(buf[HEAD..HEAD + 8].try_into().unwrap());
    let pong = keys_b.open(c, &buf[..HEAD + 8], &buf[HEAD + 8..n]).unwrap();
    assert_eq!(pong[0], F_PONG);
    assert_eq!(&pong[1..9], &42u64.to_le_bytes());
}

#[test]
fn direct_writer_backpressure_wakes_on_own_session_ack_and_removal() {
    use std::io::Write;

    let now = Instant::now();
    let sh = test_shared(now);
    let peer_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    crate::sys::udp_buffers(&peer_rx, 1 << 20);
    let peer_addr = peer_rx.local_addr().unwrap();

    let peer_eph = Ephemeral::new();
    let mut sess = Session::new(peer_addr, 1, now, false, Mode::Room);
    assert!(sess.set_peer(&sh.cx(), peer_eph.blob));
    sess.handshake.confirm(None);
    let peer_keys = Keys::derive(&sh.psk, &peer_eph, &sess.eph.blob).unwrap();

    // Fill stream backlog to MAX_QUEUED and flush the initial cwnd into flight.
    sess.stream.write(&vec![0x5Au8; stream::MAX_QUEUED]);
    sess.flush(&mut sh.cx(), now);
    assert!(sess.stream.backlog() >= stream::MAX_QUEUED);

    let slot = SessionSlot::new(sess);
    sh.sessions.write().insert(peer_addr, slot.clone());

    let mut writer = DirectWriter {
        sh: Arc::downgrade(&sh),
        slot: slot.clone(),
        closed: Arc::new(AtomicBool::new(false)),
        ours: None,
        write_timeout: Some(Duration::from_secs(2)),
        tx: Box::default(),
    };

    let handle = thread::spawn(move || {
        writer.write_all(b"after-ack")?;
        Ok::<DirectWriter, io::Error>(writer)
    });

    let wait_start = Instant::now();
    while slot.drain_waiters.load(Ordering::Relaxed) == 0 {
        assert!(
            wait_start.elapsed() < Duration::from_secs(1),
            "DirectWriter did not enter backpressure wait"
        );
        thread::sleep(Duration::from_millis(1));
    }

    // Deliver an F_ACK freeing the 16 in-flight segments so backlog drops below MAX_QUEUED.
    let mut ack_pkt = head(T_DATA).to_vec();
    ack_pkt.extend_from_slice(&0u64.to_le_bytes());
    let mut ack_body = [0u8; 13];
    ack_body[0] = F_ACK;
    ack_body[1..5].copy_from_slice(&16u32.to_le_bytes());
    ack_body[5..13].copy_from_slice(&0u64.to_le_bytes());
    let sealed = peer_keys.seal(0, &ack_pkt, &ack_body);
    ack_pkt.extend_from_slice(&sealed);

    on_packet(&sh, peer_addr, &mut ack_pkt, now);
    let mut writer = handle.join().unwrap().unwrap();

    // Refill backlog and verify session removal immediately wakes DirectWriter with BrokenPipe.
    {
        let mut s = slot.inner.lock();
        let need = stream::MAX_QUEUED.saturating_sub(s.stream.backlog());
        if need > 0 {
            s.stream.write(&vec![0xA5u8; need]);
        }
        assert!(s.stream.backlog() >= stream::MAX_QUEUED);
    }
    let handle = thread::spawn(move || writer.write_all(b"after-remove"));
    let wait_start = Instant::now();
    while slot.drain_waiters.load(Ordering::Relaxed) == 0 {
        assert!(
            wait_start.elapsed() < Duration::from_secs(1),
            "DirectWriter did not re-enter backpressure wait"
        );
        thread::sleep(Duration::from_millis(1));
    }
    slot.inner.lock().removed = true;
    slot.notify_all();
    let err = handle.join().unwrap().unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn confirm_migration_cleans_up_concurrently_removed_or_confirmed_slot() {
    let now = Instant::now();
    let sh = test_shared(now);
    let reg = SessionRegistry::new(&sh);
    let orig: SocketAddr = "127.0.0.1:45678".parse().unwrap();
    let predicted: SocketAddr = "127.0.0.1:45679".parse().unwrap();

    // Case 1: slot is marked `removed` before `lock_migrated_slot` locks it (e.g. concurrent
    // tick expiry or stale-punch eviction). The migrated entry at `predicted` must be removed
    // rather than leaked as a permanent zombie in `sh.sessions`.
    let mut sess = Session::new(orig, 1, now, false, Mode::Room);
    sess.removed = true;
    let dead_slot = SessionSlot::new(sess);
    sh.sessions.write().insert(orig, dead_slot.clone());

    assert!(
        reg.lock_migrated_slot(orig, predicted, &dead_slot)
            .is_none()
    );
    assert!(
        sh.sessions.read().is_empty(),
        "removed slot must not remain stranded under predicted address"
    );

    // Case 2: slot is concurrently confirmed under `orig` before `lock_migrated_slot` locks it.
    // The map entry must be restored to `orig` so `s.addr` and the map key stay in sync.
    let mut sess = Session::new(orig, 2, now, false, Mode::Room);
    let peer_eph = Ephemeral::new();
    assert!(sess.set_peer(&sh.cx(), peer_eph.blob));
    sess.handshake.confirm(None);
    let confirmed_slot = SessionSlot::new(sess);
    sh.sessions.write().insert(orig, confirmed_slot.clone());

    assert!(
        reg.lock_migrated_slot(orig, predicted, &confirmed_slot)
            .is_none()
    );
    {
        let ss = sh.sessions.read();
        assert!(!ss.contains_key(&predicted));
        assert!(
            ss.get(&orig)
                .is_some_and(|c| Arc::ptr_eq(c, &confirmed_slot))
        );
    }

    // Case 3: normal predicted-port migration moves the map key and updates `s.addr`.
    sh.sessions.write().clear();
    let mut sess = Session::new(orig, 3, now, false, Mode::Room);
    sess.punch_alts.push(predicted);
    let live_slot = SessionSlot::new(sess);
    sh.sessions.write().insert(orig, live_slot.clone());

    {
        let s = reg.lock_migrated_slot(orig, predicted, &live_slot).unwrap();
        assert_eq!(s.addr, predicted);
        assert_eq!(s.path, predicted);
        assert!(s.punch_alts.is_empty());
    }
    let ss = sh.sessions.read();
    assert!(!ss.contains_key(&orig));
    assert!(
        ss.get(&predicted)
            .is_some_and(|c| Arc::ptr_eq(c, &live_slot))
    );
}

#[test]
fn alt_sessions_indexes_ipv6_data_lookup_and_prunes_on_update_and_removal() {
    let now = Instant::now();
    let mut cfg = Config::new(RoomCode::generate());
    cfg.allow_private = true;
    let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let sock6 = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).ok();
    let Some(sock6) = sock6 else {
        return;
    };
    let local_port = sock.local_addr().unwrap().port();
    let me_id = PeerId([1; 16]);
    let sh = Arc::new(Shared {
        _own: Vec::new(),
        room_id: cfg.room.room_id(),
        init_key: cfg.room.init_key(),
        psk: cfg.room.psk(),
        disc: Mutex::new(Disc {
            dht: None,
            next_lookup: now,
            started: now,
            stun_servers: Vec::new(),
            stun_tx: HashMap::new(),
            stun_mapped: HashMap::new(),
            next_stun: now,
            cands: HashMap::new(),
            statics: Vec::new(),
            selves: HashSet::new(),
            banned: HashMap::new(),
            given_up: HashMap::new(),
            next_resolve: now,
            next_save: now + Duration::from_secs(60),
            relay: RelayState::Unconfigured,
            relay_peers: HashMap::new(),
        }),
        cfg,
        host: Arc::new(DummyHost(me_id)),
        sock,
        sock6: Some(sock6),
        own6: Mutex::new((None, Vec::new())),
        local_port,
        me: PeerInfo {
            id: me_id,
            game: "test:g".into(),
            name: "me".into(),
        },
        stop: AtomicBool::new(false),
        sessions: RwLock::new(HashMap::new()),
        alt_sessions: RwLock::new(HashMap::new()),
        workers: Arc::new(Workers::default()),
        naps: Naps::default(),
        ended: Mutex::new(Vec::new()),
        next_gen: Mutex::new(0),
        pubs: None,
        limit: Mutex::new(public::RateLimit::new(PUBLIC_INIT_BURST, PUBLIC_INIT_RATE)),
        max_sessions: MAX_SESSIONS,
        blocked_addrs: Mutex::new(HashMap::new()),
        cooldown: Mutex::new(HashMap::new()),
        recent_blocks: Mutex::new(Vec::new()),
        mapping: Mutex::new(None),
        map_note: Mutex::new(None),
        stop_mapping: AtomicBool::new(false),
        full_logged: Mutex::new(HashSet::new()),
        room_sig: Some(RoomSig {
            key: Arc::new(public::IdentityKey::generate()),
        }),
        cookie_jar: CookieJar::new(now, COOKIE_FOR),
        cookies: Mutex::new(public::RateLimit::new(COOKIE_BURST, COOKIE_RATE)),
        relay_addr: Mutex::new(None),
        relay_addr_v4: AtomicU64::new(0),
        relay_room_tag: [0; 16],
        relay_token: [0; 16],
        nat_stride: AtomicI32::new(0),
    });
    let reg = SessionRegistry::new(&sh);

    let v4: SocketAddr = "127.0.0.1:41000".parse().unwrap();
    let v6_a: SocketAddr = "[::1]:42001".parse().unwrap();
    let v6_b: SocketAddr = "[::1]:42002".parse().unwrap();
    let peer_eph = Ephemeral::new();
    let mut sess = Session::new(v4, 1, now, false, Mode::Room);
    let keys_peer = Keys::derive(&sh.psk, &peer_eph, &sess.eph.blob).unwrap();
    let keys_ours = Keys::derive(&sh.psk, &sess.eph, &peer_eph.blob).unwrap();
    sess.handshake.confirm(Some((peer_eph.blob, keys_ours)));
    let slot = SessionSlot::new(sess);
    sh.sessions.write().insert(v4, slot.clone());

    let seal_pkt = |counter: u64, plain: &[u8]| {
        let mut p = head(T_DATA).to_vec();
        p.extend_from_slice(&counter.to_le_bytes());
        let sealed = keys_peer.seal(counter, &p, plain);
        p.extend_from_slice(&sealed);
        p
    };
    let encode_addrs6 = |addrs: &[SocketAddr]| {
        let mut f = vec![F_ADDRS6, addrs.len() as u8];
        for a in addrs {
            if let SocketAddr::V6(v6) = a {
                f.extend_from_slice(&v6.ip().octets());
                f.extend_from_slice(&v6.port().to_le_bytes());
            }
        }
        f
    };

    // Advertise v6_a via F_ADDRS6 over v4 -> alt_sessions indexes v6_a.
    let mut pkt1 = seal_pkt(1, &encode_addrs6(&[v6_a]));
    on_packet(&sh, v4, &mut pkt1, now);
    assert!(sh.alt_sessions.read().get(&v6_a).is_some_and(|list| {
        list.len() == 1 && list[0].0 == v4 && Arc::ptr_eq(&list[0].1, &slot)
    }));

    // A second peer advertising the same v6_a must coexist without overwriting the first.
    let v4_other: SocketAddr = "127.0.0.1:41001".parse().unwrap();
    let other_eph = Ephemeral::new();
    let mut other_sess = Session::new(v4_other, 2, now, false, Mode::Room);
    let keys_other_peer = Keys::derive(&sh.psk, &other_eph, &other_sess.eph.blob).unwrap();
    let keys_other_ours = Keys::derive(&sh.psk, &other_sess.eph, &other_eph.blob).unwrap();
    other_sess
        .handshake
        .confirm(Some((other_eph.blob, keys_other_ours)));
    let other_slot = SessionSlot::new(other_sess);
    sh.sessions.write().insert(v4_other, other_slot.clone());
    let mut other_pkt1 = {
        let plain = encode_addrs6(&[v6_a]);
        let mut p = head(T_DATA).to_vec();
        p.extend_from_slice(&1u64.to_le_bytes());
        let sealed = keys_other_peer.seal(1, &p, &plain);
        p.extend_from_slice(&sealed);
        p
    };
    on_packet(&sh, v4_other, &mut other_pkt1, now);
    assert_eq!(sh.alt_sessions.read().get(&v6_a).map(Vec::len), Some(2));

    // Sending a T_DATA packet from v6_a resolves via alt_sessions and switches path.
    let mut ping = vec![F_PING];
    ping.extend_from_slice(&123u64.to_le_bytes());
    let mut pkt2 = seal_pkt(2, &ping);
    on_packet(&sh, v6_a, &mut pkt2, now);
    assert_eq!(slot.inner.lock().path, v6_a);

    // Removing the second peer keeps the first peer's v6_a entry intact.
    assert!(reg.remove_slot(v4_other, &other_slot));
    assert!(sh.alt_sessions.read().get(&v6_a).is_some_and(|list| {
        list.len() == 1 && list[0].0 == v4 && Arc::ptr_eq(&list[0].1, &slot)
    }));

    // Updating F_ADDRS6 over v6_a itself must not deadlock on alt_sessions, and
    // prunes v6_a while indexing v6_b.
    let mut pkt3 = seal_pkt(3, &encode_addrs6(&[v6_b]));
    on_packet(&sh, v6_a, &mut pkt3, now);
    assert!(!sh.alt_sessions.read().contains_key(&v6_a));
    assert!(sh.alt_sessions.read().contains_key(&v6_b));

    // Removing the slot prunes v6_b from alt_sessions.
    assert!(reg.remove_slot(v4, &slot));
    assert!(sh.alt_sessions.read().is_empty());
}

#[test]
fn fsm_init_replace_quiet_guard_and_reconnect() {
    let now = Instant::now();
    let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let room = RoomCode::generate();
    let room_id = room.room_id();
    let init_key = room.init_key();
    let psk = room.psk();
    let me = PeerInfo {
        id: PeerId::random(),
        game: "test:g".into(),
        name: "me".into(),
    };
    let mut tx = TxBatch::default();
    let mut cx = Ctx {
        sock: &sock,
        sock6: None,
        allow_private: true,
        room_id,
        init_key: &init_key,
        psk: &psk,
        me: &me,
        loss: 0,
        signer: None,
        relay: None,
        tx: Some(&mut tx),
    };

    let peer_addr: SocketAddr = "127.0.0.1:46001".parse().unwrap();
    let peer_a = Ephemeral::new();
    let peer_b = Ephemeral::new();
    let mut sess = Session::new(peer_addr, 1, now, false, Mode::Room);
    assert!(sess.set_peer(&cx, peer_a.blob));
    sess.handshake.confirm(None);
    sess.last_rx = now;
    sess.bridge = BridgeState::Attached(Bridge {
        mesh: "127.128.0.1:9".parse().unwrap(),
        in_pipe: PipeWriter {
            half: PipeHalf::new(),
        },
        closed: Arc::new(AtomicBool::new(false)),
        eof: Arc::new(AtomicBool::new(false)),
    });

    // While quiet < replace_quiet, a new INIT blob must be ignored and keep the session live.
    let replace_quiet = Duration::from_secs(12);
    let outcome = sess.on_init(
        peer_b.blob,
        None,
        replace_quiet,
        &mut cx,
        now + Duration::from_secs(5),
    );
    assert!(matches!(outcome, InitOutcome::Ignore));
    assert!(!sess.removed);
    assert!(sess.bridge.is_attached());

    // Once quiet >= replace_quiet, on_init marks the old session removed and returns its bridge.
    let outcome = sess.on_init(
        peer_b.blob,
        None,
        replace_quiet,
        &mut cx,
        now + Duration::from_secs(13),
    );
    assert!(matches!(
        outcome,
        InitOutcome::ReplaceConfirmed {
            old_bridge: Some(_)
        }
    ));
    assert!(sess.removed);
    assert!(!sess.bridge.is_attached());
}

#[test]
fn fsm_cookie_accepts_matching_target_and_ignores_mismatch_or_confirmed() {
    let now = Instant::now();
    let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let room = RoomCode::generate();
    let room_id = room.room_id();
    let init_key = room.init_key();
    let psk = room.psk();
    let me = PeerInfo {
        id: PeerId::random(),
        game: "test:g".into(),
        name: "me".into(),
    };
    let mut tx = TxBatch::default();
    let mut cx = Ctx {
        sock: &sock,
        sock6: None,
        allow_private: true,
        room_id,
        init_key: &init_key,
        psk: &psk,
        me: &me,
        loss: 0,
        signer: None,
        relay: None,
        tx: Some(&mut tx),
    };

    let peer_addr: SocketAddr = "127.0.0.1:46002".parse().unwrap();
    let mut sess = Session::new(peer_addr, 1, now, false, Mode::Public);
    let wrong_target = [0x55; 48];
    let cookie = [0xAB; 16];
    assert!(!sess.on_cookie(&wrong_target, cookie, &mut cx, now));
    assert!(sess.cookie.is_none());
    assert!(cx.tx.as_ref().is_some_and(|b| b.v4.is_empty()));

    let own_blob = sess.eph.blob;
    assert!(sess.on_cookie(&own_blob, cookie, &mut cx, now));
    assert_eq!(sess.cookie, Some(cookie));
    assert_eq!(cx.tx.as_ref().map(|b| b.v4.len()), Some(1));

    // Already confirmed sessions ignore late cookies.
    let peer = Ephemeral::new();
    assert!(sess.set_peer(&cx, peer.blob));
    sess.handshake.confirm(None);
    assert!(!sess.on_cookie(&own_blob, [0xCD; 16], &mut cx, now + Duration::from_secs(1)));
    assert_eq!(sess.cookie, Some(cookie));
}

#[test]
fn fsm_tick_handshake_expiry_and_nat_port_fanout() {
    let now = Instant::now();
    let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let room = RoomCode::generate();
    let room_id = room.room_id();
    let init_key = room.init_key();
    let psk = room.psk();
    let me = PeerInfo {
        id: PeerId::random(),
        game: "test:g".into(),
        name: "me".into(),
    };
    let mut tx = TxBatch::default();
    let mut cx = Ctx {
        sock: &sock,
        sock6: None,
        allow_private: true,
        room_id,
        init_key: &init_key,
        psk: &psk,
        me: &me,
        loss: 0,
        signer: None,
        relay: None,
        tx: Some(&mut tx),
    };
    let mut acts = ActBuf::default();
    let mut hooks = StubTickHooks {
        own_v6: Vec::new(),
        knows: false,
    };

    // Outbound session fans out predicted NAT ports at PREDICT_AFTER.
    let peer_addr: SocketAddr = "203.0.113.10:40000".parse().unwrap();
    let mut out = Session::new(peer_addr, 1, now, false, Mode::Room);
    assert!(matches!(
        out.tick(now + PREDICT_AFTER, Some(2), &mut cx, &mut acts, &mut hooks),
        TickOutcome::Handshaking
    ));
    assert!(out.punch_fanned);
    assert!(!out.punch_alts.is_empty());

    // Public inbound half-open session expires at PUBLIC_HALF_OPEN.
    let mut inbound = Session::new(peer_addr, 2, now, true, Mode::Public);
    let outcome = inbound.tick(now + PUBLIC_HALF_OPEN, None, &mut cx, &mut acts, &mut hooks);
    match outcome {
        TickOutcome::Remove {
            addr,
            was_up,
            reason,
            ..
        } => {
            assert_eq!(addr, peer_addr);
            assert!(!was_up);
            assert!(reason.contains("one-way path"));
        }
        _ => panic!("expected Remove on expired public inbound half-open session"),
    }
    assert!(inbound.removed);
}

#[test]
fn fsm_tick_liveness_keepalive_ipv6_fallback_and_bridge_finish() {
    let now = Instant::now();
    let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let room = RoomCode::generate();
    let room_id = room.room_id();
    let init_key = room.init_key();
    let psk = room.psk();
    let me = PeerInfo {
        id: PeerId::random(),
        game: "test:g".into(),
        name: "me".into(),
    };
    let mut tx = TxBatch::default();
    let mut cx = Ctx {
        sock: &sock,
        sock6: Some(&sock),
        allow_private: true,
        room_id,
        init_key: &init_key,
        psk: &psk,
        me: &me,
        loss: 0,
        signer: None,
        relay: None,
        tx: Some(&mut tx),
    };
    let mut acts = ActBuf::default();

    let v4: SocketAddr = "127.0.0.1:46010".parse().unwrap();
    let v6: SocketAddr = "[::1]:46011".parse().unwrap();
    let peer_id = PeerId::random();
    let peer_eph = Ephemeral::new();
    let mut sess = Session::new(v4, 7, now, false, Mode::Room);
    assert!(sess.set_peer(&cx, peer_eph.blob));
    sess.handshake.confirm(None);
    sess.info = Some(PeerInfo {
        id: peer_id,
        game: "test:g".into(),
        name: "peer".into(),
    });
    sess.set_path(v6);
    sess.path_rx = now;
    sess.last_rx = now + PATH_QUIET;

    // When host already knows the peer, Idle bridge retries are deferred; quiet IPv6 falls back.
    let mut hooks = StubTickHooks {
        own_v6: Vec::new(),
        knows: true,
    };
    let t1 = now + PATH_QUIET;
    match sess.tick(t1, None, &mut cx, &mut acts, &mut hooks) {
        TickOutcome::Active { bridge_action, .. } => assert!(bridge_action.is_none()),
        _ => panic!("expected Active"),
    }
    assert_eq!(sess.path, v4);

    // Once host no longer knows the peer and retry_at arrives, tick emits a bridge action.
    hooks.knows = false;
    let t2 = t1 + Duration::from_secs(5);
    sess.last_rx = t2;
    match sess.tick(t2, None, &mut cx, &mut acts, &mut hooks) {
        TickOutcome::Active { bridge_action, .. } => {
            assert_eq!(bridge_action, Some((v4, 7, peer_id)));
        }
        _ => panic!("expected Active with bridge_action"),
    }
    assert!(matches!(sess.bridge, BridgeState::Connecting));

    // A session with eof on an idle stream finishes immediately on tick.
    let eof = Arc::new(AtomicBool::new(true));
    sess.bridge = BridgeState::Attached(Bridge {
        mesh: "127.128.0.1:12".parse().unwrap(),
        in_pipe: PipeWriter {
            half: PipeHalf::new(),
        },
        closed: Arc::new(AtomicBool::new(false)),
        eof,
    });
    match sess.tick(t2, None, &mut cx, &mut acts, &mut hooks) {
        TickOutcome::Remove {
            addr,
            bridge,
            was_up,
            reason,
        } => {
            assert_eq!(addr, v4);
            assert!(bridge.is_some());
            assert!(was_up);
            assert!(reason.contains("finished"));
        }
        _ => panic!("expected Remove on idle eof bridge"),
    }
}

#[test]
fn fsm_data_migrates_to_ipv6_updates_alt_and_handles_close_leaving() {
    let now = Instant::now();
    let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let room = RoomCode::generate();
    let room_id = room.room_id();
    let init_key = room.init_key();
    let psk = room.psk();
    let me = PeerInfo {
        id: PeerId::random(),
        game: "test:g".into(),
        name: "me".into(),
    };
    let mut tx = TxBatch::default();
    let mut cx = Ctx {
        sock: &sock,
        sock6: Some(&sock),
        allow_private: true,
        room_id,
        init_key: &init_key,
        psk: &psk,
        me: &me,
        loss: 0,
        signer: None,
        relay: None,
        tx: Some(&mut tx),
    };
    let mut acts = ActBuf::default();

    let v4: SocketAddr = "127.0.0.1:46020".parse().unwrap();
    let v6: SocketAddr = "[::1]:46021".parse().unwrap();
    let peer_eph = Ephemeral::new();
    let mut sess = Session::new(v4, 1, now, false, Mode::Room);
    let peer_keys = Keys::derive(&psk, &peer_eph, &sess.eph.blob).unwrap();
    let our_keys = Keys::derive(&psk, &sess.eph, &peer_eph.blob).unwrap();
    sess.handshake.confirm(Some((peer_eph.blob, our_keys)));
    sess.alt.push(v6);

    // Sealed F_ADDRS6 from v6 switches path to v6 and marks alt_changed.
    let v6_next: SocketAddr = "[::1]:46022".parse().unwrap();
    let mut pkt = head(T_DATA).to_vec();
    pkt.extend_from_slice(&1u64.to_le_bytes());
    let plain = addrs6_frame(&[v6, v6_next]);
    let sealed = peer_keys.seal(1, &pkt, &plain);
    pkt.extend_from_slice(&sealed);
    let (ad, body) = pkt.split_at_mut(HEAD + 8);
    let outcome = sess.on_data(
        DataInput {
            from: v6,
            key: v4,
            c: 1,
            ad,
            sealed: body,
            now,
            require_alt: true,
        },
        &mut cx,
        &mut acts,
    );
    assert!(matches!(
        outcome,
        DataOutcome::Handled {
            alt_changed: true,
            ..
        }
    ));
    assert_eq!(sess.path, v6);
    assert_eq!(sess.alt, vec![v6, v6_next]);

    // Sealed F_CLOSE + CLOSE_LEAVING closes the session with leaving=true.
    let mut close_pkt = head(T_DATA).to_vec();
    close_pkt.extend_from_slice(&2u64.to_le_bytes());
    let sealed = peer_keys.seal(2, &close_pkt, &[F_CLOSE, CLOSE_LEAVING]);
    close_pkt.extend_from_slice(&sealed);
    let (ad, body) = close_pkt.split_at_mut(HEAD + 8);
    let outcome = sess.on_data(
        DataInput {
            from: v6,
            key: v4,
            c: 2,
            ad,
            sealed: body,
            now,
            require_alt: true,
        },
        &mut cx,
        &mut acts,
    );
    assert!(matches!(
        outcome,
        DataOutcome::Closed {
            already_removed: false,
            leaving: true,
            ..
        }
    ));
    assert!(sess.removed);
}

#[test]
fn registry_replace_slot_respects_stop_and_prunes_old_alts() {
    let now = Instant::now();
    let sh = test_shared(now);
    let reg = SessionRegistry::new(&sh);
    let addr: SocketAddr = "127.0.0.1:46030".parse().unwrap();
    let v6: SocketAddr = "[::1]:46031".parse().unwrap();

    let old_slot = SessionSlot::new(Session::new(addr, 1, now, true, Mode::Room));
    sh.sessions.write().insert(addr, old_slot.clone());
    reg.sync_alt_sessions(addr, &old_slot, &[v6]);
    assert!(sh.alt_sessions.read().contains_key(&v6));

    // Normal replacement swaps the slot and prunes old_slot from alt_sessions.
    let mid_slot = SessionSlot::new(Session::new(addr, 2, now, true, Mode::Room));
    assert!(reg.replace_slot(addr, &old_slot, mid_slot.clone()));
    assert!(
        sh.sessions
            .read()
            .get(&addr)
            .is_some_and(|cur| Arc::ptr_eq(cur, &mid_slot))
    );
    assert!(sh.alt_sessions.read().is_empty());

    // When stop is set, replace_slot must not insert a new slot.
    sh.stop.store(true, Ordering::Relaxed);
    let late_slot = SessionSlot::new(Session::new(addr, 3, now, true, Mode::Room));
    assert!(!reg.replace_slot(addr, &mid_slot, late_slot));
    assert!(
        sh.sessions
            .read()
            .get(&addr)
            .is_some_and(|cur| Arc::ptr_eq(cur, &mid_slot))
    );
}

#[test]
fn registry_remove_batch_only_removes_matching_slots_and_prunes_alts() {
    let now = Instant::now();
    let sh = test_shared(now);
    let reg = SessionRegistry::new(&sh);
    let addr_a: SocketAddr = "127.0.0.1:46040".parse().unwrap();
    let addr_b: SocketAddr = "127.0.0.1:46041".parse().unwrap();
    let v6_a: SocketAddr = "[::1]:46042".parse().unwrap();
    let v6_b: SocketAddr = "[::1]:46043".parse().unwrap();

    let slot_a_old = SessionSlot::new(Session::new(addr_a, 1, now, false, Mode::Room));
    let slot_a_new = SessionSlot::new(Session::new(addr_a, 2, now, false, Mode::Room));
    let slot_b = SessionSlot::new(Session::new(addr_b, 3, now, false, Mode::Room));

    {
        let mut ss = sh.sessions.write();
        ss.insert(addr_a, slot_a_new.clone());
        ss.insert(addr_b, slot_b.clone());
    }
    reg.sync_alt_sessions(addr_a, &slot_a_old, &[v6_a]);
    reg.sync_alt_sessions(addr_a, &slot_a_new, &[v6_a]);
    reg.sync_alt_sessions(addr_b, &slot_b, &[v6_b]);

    // Removing (addr_a, slot_a_old) must not evict slot_a_new, while (addr_b, slot_b) is removed.
    reg.remove_batch(&[(addr_a, slot_a_old), (addr_b, slot_b)]);
    {
        let ss = sh.sessions.read();
        assert!(
            ss.get(&addr_a)
                .is_some_and(|cur| Arc::ptr_eq(cur, &slot_a_new))
        );
        assert!(!ss.contains_key(&addr_b));
    }
    let alts = sh.alt_sessions.read();
    assert!(
        alts.get(&v6_a)
            .is_some_and(|list| { list.len() == 1 && Arc::ptr_eq(&list[0].1, &slot_a_new) })
    );
    assert!(!alts.contains_key(&v6_b));
}
