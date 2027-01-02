//! State-machine and registry unit tests split out from `inet::session::tests`.

use super::*;

struct TestCtx {
    sock: UdpSocket,
    init_key: [u8; 32],
    psk: [u8; 32],
    room_id: [u8; 8],
    me: PeerInfo,
    tx: TxBatch,
    dual_stack: bool,
}

impl TestCtx {
    fn new(dual_stack: bool) -> Self {
        let room = RoomCode::generate();
        Self {
            sock: UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
            room_id: room.room_id(),
            init_key: room.init_key(),
            psk: room.psk(),
            me: PeerInfo {
                id: PeerId::random(),
                game: "test:g".into(),
                name: "me".into(),
            },
            tx: TxBatch::default(),
            dual_stack,
        }
    }

    fn ctx(&mut self) -> Ctx<'_> {
        Ctx {
            sock: &self.sock,
            sock6: self.dual_stack.then_some(&self.sock),
            allow_private: true,
            room_id: self.room_id,
            init_key: &self.init_key,
            psk: &self.psk,
            me: &self.me,
            loss: 0,
            signer: None,
            relay: None,
            tx: Some(&mut self.tx),
        }
    }
}

#[test]
fn fsm_init_replace_quiet_guard_and_reconnect() {
    let now = Instant::now();
    let mut env = TestCtx::new(false);
    let mut cx = env.ctx();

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
    let mut env = TestCtx::new(false);
    let mut cx = env.ctx();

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
    let mut env = TestCtx::new(false);
    let mut cx = env.ctx();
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
    let mut env = TestCtx::new(true);
    let mut cx = env.ctx();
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
    let mut env = TestCtx::new(true);
    let psk = env.psk;
    let mut cx = env.ctx();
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

#[test]
fn fsm_verify_confirm_allows_cross_exe_in_room_but_rejects_in_public() {
    let now = Instant::now();
    let room = RoomCode::generate();
    let room_id = room.room_id();
    let psk = room.psk();
    let my_id = PeerId::random();
    let peer_addr: SocketAddr = "127.0.0.1:46050".parse().unwrap();

    let build_confirm = |our_blob: [u8; 48], game: &str| {
        let peer_eph = Ephemeral::new();
        let peer_key = public::IdentityKey::generate();
        let info = PeerInfo {
            id: PeerId::of_key(&peer_key.public()),
            game: game.into(),
            name: "peer".into(),
        };
        let body = public::advert(
            &peer_key,
            &room_id,
            &peer_eph.blob,
            &our_blob,
            &info.encode(),
        );
        let confirm = crate::inet::testing::confirm(&room, &peer_eph, &our_blob, &body).unwrap();
        let hdr = parse_confirm_header(&confirm, &room_id).unwrap();
        assert_eq!(hdr.sender, peer_eph.blob);
        assert_eq!(hdr.target, our_blob);
        confirm
    };

    // Private room accepts a peer with a different game key.
    let mut room_sess = Session::new(peer_addr, 1, now, false, Mode::Room);
    let mut pkt = build_confirm(room_sess.eph.blob, "exe:other");
    let (ad, sealed) = pkt.split_at_mut(CONFIRM_AD);
    let hdr_blob = ad[HEAD + 8..HEAD + 8 + 48].try_into().unwrap();
    let hdr_target = ad[HEAD + 8 + 48..HEAD + 8 + 96].try_into().unwrap();
    let room_policy = ConfirmPolicy {
        mode: Mode::Room,
        my_id,
        my_game: "exe:mine",
        my_pubkey: None,
        is_public: false,
    };
    let res = room_sess.verify_confirm(
        ConfirmInput {
            sender: hdr_blob,
            target: hdr_target,
            ad,
            sealed,
            tag: redact::RedactedAddr::new(peer_addr),
            room_id: &room_id,
            psk: &psk,
        },
        &room_policy,
    );
    assert!(matches!(res, ConfirmVerify::Verified(v) if v.info.game == "exe:other"));
    assert!(!room_sess.removed);

    // Public session still rejects and bans a peer with a different game key.
    let mut pub_sess = Session::new(peer_addr, 2, now, false, Mode::Public);
    let mut pkt = build_confirm(pub_sess.eph.blob, "exe:other");
    let (ad, sealed) = pkt.split_at_mut(CONFIRM_AD);
    let hdr_blob = ad[HEAD + 8..HEAD + 8 + 48].try_into().unwrap();
    let hdr_target = ad[HEAD + 8 + 48..HEAD + 8 + 96].try_into().unwrap();
    let pub_policy = ConfirmPolicy {
        mode: Mode::Public,
        my_id,
        my_game: "exe:mine",
        my_pubkey: None,
        is_public: true,
    };
    let res = pub_sess.verify_confirm(
        ConfirmInput {
            sender: hdr_blob,
            target: hdr_target,
            ad,
            sealed,
            tag: redact::RedactedAddr::new(peer_addr),
            room_id: &room_id,
            psk: &psk,
        },
        &pub_policy,
    );
    assert!(matches!(res, ConfirmVerify::RejectAndBan { .. }));
    assert!(pub_sess.removed);
}

#[test]
fn registry_snapshot_into_reuses_buffer_and_clears_stale_entries() {
    let now = Instant::now();
    let sh = test_shared(now);
    let reg = SessionRegistry::new(&sh);
    let addr_a = SocketAddr::from(([127, 0, 0, 1], 46060));
    let addr_b = SocketAddr::from(([127, 0, 0, 1], 46061));
    let slot_a = SessionSlot::new(Session::new(addr_a, 1, now, true, Mode::Room));
    let slot_b = SessionSlot::new(Session::new(addr_b, 2, now, true, Mode::Room));

    let mut out = Vec::with_capacity(8);
    let initial_cap = out.capacity();
    out.push((addr_a, slot_a.clone()));
    reg.snapshot_into(&mut out);
    assert!(out.is_empty(), "empty registry must clear stale entries");
    assert_eq!(out.capacity(), initial_cap);

    {
        let mut ss = sh.sessions.write();
        ss.insert(addr_a, slot_a.clone());
        ss.insert(addr_b, slot_b.clone());
    }
    reg.snapshot_into(&mut out);
    assert_eq!(out.len(), 2);
    assert_eq!(out.capacity(), initial_cap);
    assert!(
        out.iter()
            .any(|(a, s)| *a == addr_a && Arc::ptr_eq(s, &slot_a))
    );
    assert!(
        out.iter()
            .any(|(a, s)| *a == addr_b && Arc::ptr_eq(s, &slot_b))
    );

    sh.sessions.write().remove(&addr_a);
    reg.snapshot_into(&mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out.first().map(|(a, _)| *a), Some(addr_b));
    assert_eq!(out.capacity(), initial_cap);
}
