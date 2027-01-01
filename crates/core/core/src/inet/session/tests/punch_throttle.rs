use super::*;

#[test]
fn ourselves_confirm_cools_down_and_drops_followup_inits_without_looping() {
    let now = Instant::now();
    let sh = test_shared(now);
    let from: SocketAddr = "127.0.0.1:45700".parse().unwrap();
    let peer_eph = Ephemeral::new();
    let init = crate::inet::testing::init(&sh.cfg.room, &peer_eph);

    let acts = on_packet(&sh, from, &mut init.clone(), now);
    assert!(
        acts.iter()
            .any(|a| matches!(a, Act::Log(s) if s.contains("is punching through to us")))
    );
    let our_blob = sh.sessions.read().get(&from).unwrap().inner.lock().eph.blob;

    // Send a CONFIRM advertising our own PeerId.
    let self_key = public::IdentityKey::generate();
    let self_info = PeerInfo {
        id: sh.me.id,
        game: "test:g".into(),
        name: "me".into(),
    };
    let body = public::advert(
        &self_key,
        &sh.cfg.room.room_id(),
        &peer_eph.blob,
        &our_blob,
        &self_info.encode(),
    );
    let mut confirm =
        crate::inet::testing::confirm(&sh.cfg.room, &peer_eph, &our_blob, &body).unwrap();
    let acts = on_packet(&sh, from, &mut confirm, now);
    assert!(sh.sessions.read().is_empty());
    assert!(acts.iter().any(|a| matches!(a, Act::Ban(a) if *a == from)));
    assert!(
        acts.iter()
            .any(|a| matches!(a, Act::Log(s) if s.contains("is ourselves")))
    );

    // Follow-up INITs from the same endpoint must be dropped silently (no session, no log, no outbound punch).
    for i in 1..=10 {
        let t = now + Duration::from_millis(i * 100);
        let acts = on_packet(&sh, from, &mut init.clone(), t);
        assert!(acts.is_empty());
        assert!(sh.sessions.read().is_empty());
        assert!(!crate::inet::disc::punch(&sh, from, Duration::from_secs(5)));
    }
}

#[test]
fn duplicate_peer_confirm_cools_down_throttles_and_clears_on_drop() {
    let now = Instant::now();
    let sh = test_shared(now);
    let addr1: SocketAddr = "127.0.0.1:45710".parse().unwrap();
    let addr2: SocketAddr = "127.0.0.1:45711".parse().unwrap();
    let peer_key = public::IdentityKey::generate();
    let peer_id = PeerId::of_key(&peer_key.public());
    let peer_info = PeerInfo {
        id: peer_id,
        game: "test:g".into(),
        name: "peer".into(),
    };

    // Establish an active confirmed session at addr1.
    let eph1 = Ephemeral::new();
    let mut s1 = Session::new(addr1, 1, now, false, Mode::Room);
    let keys1 = Keys::derive(&sh.psk, &s1.eph, &eph1.blob).unwrap();
    s1.handshake = Handshake::Confirmed {
        peer: eph1.blob,
        keys: Arc::new(keys1),
    };
    s1.last_rx = now;
    s1.info = Some(peer_info.clone());
    sh.sessions.write().insert(addr1, SessionSlot::new(s1));

    // Duplicate punch from addr2 completes handshake and is rejected as already connected.
    let eph2 = Ephemeral::new();
    let mut init2 = crate::inet::testing::init(&sh.cfg.room, &eph2);
    let _ = on_packet(&sh, addr2, &mut init2.clone(), now);
    let blob2 = sh
        .sessions
        .read()
        .get(&addr2)
        .unwrap()
        .inner
        .lock()
        .eph
        .blob;
    let body2 = public::advert(
        &peer_key,
        &sh.cfg.room.room_id(),
        &eph2.blob,
        &blob2,
        &peer_info.encode(),
    );
    let mut confirm2 = crate::inet::testing::confirm(&sh.cfg.room, &eph2, &blob2, &body2).unwrap();
    let acts = on_packet(&sh, addr2, &mut confirm2, now);
    assert!(
        acts.iter()
            .any(|a| matches!(a, Act::Log(s) if s.contains("already connected at")))
    );
    assert!(!sh.sessions.read().contains_key(&addr2));

    // Immediate retry from addr2 must be dropped without creating a session or logging.
    let acts = on_packet(
        &sh,
        addr2,
        &mut init2.clone(),
        now + Duration::from_millis(50),
    );
    assert!(acts.is_empty());
    assert!(!sh.sessions.read().contains_key(&addr2));

    // When the confirmed session drops, duplicate cooldowns clear so addr2 can reconnect immediately.
    sh.clear_dup_rejections();
    let acts = on_packet(&sh, addr2, &mut init2, now + Duration::from_millis(100));
    assert!(sh.sessions.read().contains_key(&addr2));
    // Re-admission log is still throttled within the 30s window.
    assert!(
        acts.iter()
            .all(|a| !matches!(a, Act::Log(s) if s.contains("is punching through to us")))
    );
}

#[test]
fn normal_inbound_punch_and_reconnect_still_work() {
    let now = Instant::now();
    let sh = test_shared(now);
    let from: SocketAddr = "127.0.0.1:45720".parse().unwrap();
    let eph = Ephemeral::new();
    let mut init = crate::inet::testing::init(&sh.cfg.room, &eph);

    let acts = on_packet(&sh, from, &mut init.clone(), now);
    assert!(
        acts.iter()
            .any(|a| matches!(a, Act::Log(s) if s.contains("is punching through to us")))
    );
    assert!(sh.sessions.read().contains_key(&from));

    // After removing the session normally (peer disconnected), it is not cooled down.
    let slot = sh.sessions.read().get(&from).cloned().unwrap();
    SessionRegistry::new(&sh).remove_slot(from, &slot);
    let _ = on_packet(&sh, from, &mut init, now + Duration::from_millis(50));
    assert!(sh.sessions.read().contains_key(&from));
}

#[test]
fn predicted_port_ourselves_confirm_does_not_reject_original_addr() {
    let now = Instant::now();
    let sh = test_shared(now);
    let orig: SocketAddr = "127.0.0.1:45730".parse().unwrap();
    let predicted: SocketAddr = "127.0.0.1:45731".parse().unwrap();

    let mut s = Session::new(orig, 1, now, false, Mode::Room);
    s.punch_fanned = true;
    s.punch_alts = vec![predicted];
    let our_blob = s.eph.blob;
    sh.sessions.write().insert(orig, SessionSlot::new(s));

    // A stray predicted-port CONFIRM advertising ourselves arrives from `predicted != orig`.
    let peer_eph = Ephemeral::new();
    let self_key = public::IdentityKey::generate();
    let self_info = PeerInfo {
        id: sh.me.id,
        game: "test:g".into(),
        name: "me".into(),
    };
    let body = public::advert(
        &self_key,
        &sh.cfg.room.room_id(),
        &peer_eph.blob,
        &our_blob,
        &self_info.encode(),
    );
    let mut confirm =
        crate::inet::testing::confirm(&sh.cfg.room, &peer_eph, &our_blob, &body).unwrap();
    let acts = on_packet(&sh, predicted, &mut confirm, now);

    assert!(sh.sessions.read().is_empty());
    assert!(
        acts.iter()
            .any(|a| matches!(a, Act::Ban(a) if *a == predicted))
    );
    assert!(acts.iter().any(|a| matches!(a, Act::Ban(a) if *a == orig)));

    // Follow-up INITs from the offending `predicted` endpoint must be dropped.
    let init = crate::inet::testing::init(&sh.cfg.room, &peer_eph);
    let acts_pred = on_packet(
        &sh,
        predicted,
        &mut init.clone(),
        now + Duration::from_secs(1),
    );
    assert!(acts_pred.is_empty());
    assert!(!sh.sessions.read().contains_key(&predicted));

    // The original target `orig` must NOT be poisoned with a 600s inbound-drop cooldown.
    let orig_eph = Ephemeral::new();
    let mut orig_init = crate::inet::testing::init(&sh.cfg.room, &orig_eph);
    let acts_orig = on_packet(&sh, orig, &mut orig_init, now + Duration::from_secs(1));
    assert!(sh.sessions.read().contains_key(&orig));
    assert!(
        acts_orig
            .iter()
            .any(|a| matches!(a, Act::Log(s) if s.contains("is punching through to us")))
    );
}
