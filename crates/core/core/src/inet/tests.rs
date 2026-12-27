use super::*;
use crate::wire::Msg;

#[test]
fn only_usable_ipv6_addresses_are_kept() {
    let v6 = |s: &str| -> SocketAddr { s.parse().unwrap() };
    assert!(usable_v6(v6("[2406:3400::1]:5000"), false));
    assert!(!usable_v6(v6("[2406:3400::1]:0"), false));
    assert!(!usable_v6(v6("[fe80::1]:5000"), true), "link-local");
    assert!(!usable_v6(v6("[2001:0:1::1]:5000"), false), "Teredo");
    assert!(!usable_v6(v6("[2001:db8::1]:5000"), false), "documentation");
    assert!(!usable_v6(v6("[::ffff:1.2.3.4]:5000"), true), "v4-mapped");
    assert!(!usable_v6(v6("[ff02::1]:5000"), true), "multicast");
    assert!(!usable_v6(v6("[::1]:5000"), false));
    assert!(usable_v6(v6("[::1]:5000"), true));
    assert!(!usable_v6(v6("[fd00::1]:5000"), false));
    assert!(usable_v6(v6("[fd00::1]:5000"), true));
    assert!(!usable_v6(v6("1.2.3.4:5000"), true));
}

#[test]
fn a_peers_ipv6_addresses_are_checked_and_capped() {
    let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let sock6 = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).ok();
    let me = PeerInfo {
        id: PeerId::random(),
        game: "g".into(),
        name: "n".into(),
    };
    let cx = |allow_private, with6: bool| Ctx {
        sock: &sock,
        sock6: if with6 {
            sock6.as_ref().or(Some(&sock))
        } else {
            None
        },
        allow_private,
        room_id: [0; 8],
        init_key: &[0; 32],
        psk: &[0; 32],
        me: &me,
        loss: 0,
        signer: None,
        relay: None,
        tx: None,
    };
    let now = Instant::now();
    let v4: SocketAddr = "203.0.113.5:4000".parse().unwrap();
    let addrs: Vec<SocketAddr> = [
        "[fe80::1]:1",
        "[2406:3400::1]:2",
        "[::1]:3",
        "[2406:3400::2]:4",
        "[2406:3400::3]:5",
        "[2406:3400::4]:6",
        "[2406:3400::5]:7",
    ]
    .iter()
    .map(|s| s.parse().unwrap())
    .collect();
    // addrs6_frame caps what we send at MAX_ALT; build a longer one by hand.
    let mut f = vec![F_ADDRS6, addrs.len() as u8];
    for a in &addrs {
        let SocketAddr::V6(v) = a else { unreachable!() };
        f.extend_from_slice(&v.ip().octets());
        f.extend_from_slice(&v.port().to_le_bytes());
    }
    assert_eq!(addrs6_frame(&addrs).len(), 2 + MAX_ALT * 18);

    let mut s = Session::new(v4, 0, now, false, Mode::Room);
    assert!(
        frames(
            &mut s,
            &mut cx(false, true),
            &f,
            now,
            &mut ActBuf::default()
        )
        .is_ok()
    );
    assert_eq!(
        s.alt,
        addrs[1..]
            .iter()
            .filter(|a| a.port() != 3)
            .take(MAX_ALT)
            .copied()
            .collect::<Vec<_>>()
    );
    assert!(s.probe_until.is_some() && s.path == v4);

    let mut s = Session::new(v4, 0, now, false, Mode::Room);
    assert!(frames(&mut s, &mut cx(true, true), &f, now, &mut ActBuf::default()).is_ok());
    assert_eq!(s.alt[..2], addrs[1..3]);

    // No IPv6 socket here: ignored.
    let mut s = Session::new(v4, 0, now, false, Mode::Room);
    assert!(
        frames(
            &mut s,
            &mut cx(true, false),
            &f,
            now,
            &mut ActBuf::default()
        )
        .is_ok()
    );
    assert!(s.alt.is_empty() && s.probe_until.is_none());

    // Cut short: a bad frame ends the session.
    let mut s = Session::new(v4, 0, now, false, Mode::Room);
    assert!(
        frames(
            &mut s,
            &mut cx(true, true),
            &f[..f.len() - 1],
            now,
            &mut ActBuf::default()
        )
        .is_err()
    );
    assert!(
        frames(
            &mut s,
            &mut cx(true, true),
            &[F_ADDRS6],
            now,
            &mut ActBuf::default()
        )
        .is_err()
    );

    // The peer stopped listing the address we use: back to its IPv4 one.
    let mut s = Session::new(v4, 0, now, false, Mode::Room);
    s.path = addrs[1];
    assert!(
        frames(
            &mut s,
            &mut cx(false, true),
            &addrs6_frame(&addrs[3..4]),
            now,
            &mut ActBuf::default()
        )
        .is_ok()
    );
    assert_eq!((s.path, s.alt.clone()), (v4, vec![addrs[3]]));
}

#[test]
fn candidates_rank_live_and_fresh_addresses_first() {
    let now = Instant::now();
    let later = now + Duration::from_secs(30);
    let mut stale = Cand::new(true, now);
    stale.fails = 2;
    let mut old_hour = Cand::new(true, later);
    old_hour.current = false;
    let mut this_hour_old = Cand::new(true, now);
    this_hour_old.current = true;
    let mut this_hour_new = Cand::new(true, later);
    this_hour_new.current = true;
    let statik = Cand::new(false, now);
    let mut answered = Cand::new(true, now);
    answered.answered = true;
    answered.fails = 1;
    let mut v = [
        &stale,
        &old_hour,
        &this_hour_old,
        &this_hour_new,
        &statik,
        &answered,
    ];
    v.sort_by_key(|c| c.rank());
    let order: Vec<*const Cand> = v.iter().map(|c| *c as *const Cand).collect();
    let want: Vec<*const Cand> = [
        &answered,
        &statik,
        &this_hour_new,
        &this_hour_old,
        &old_hour,
        &stale,
    ]
    .iter()
    .map(|c| *c as *const Cand)
    .collect();
    assert_eq!(order, want);
    // DHT finds that never answered hold a punching slot briefly, less once failed.
    assert_eq!(Cand::new(true, now).punch_for(), PUNCH_DHT_FOR);
    assert_eq!(stale.punch_for(), PUNCH_RETRY_FOR);
    assert_eq!(statik.punch_for(), PUNCH_FOR);
    assert_eq!(answered.punch_for(), PUNCH_FOR);
}

#[test]
fn peer_info_round_trips() {
    let i = PeerInfo {
        id: PeerId::random(),
        game: "steam:1".into(),
        name: "Robin".into(),
    };
    assert_eq!(PeerInfo::decode(&i.encode()), Some(i.clone()));
    let e = i.encode();
    assert_eq!(PeerInfo::decode(&e[..e.len() - 1]), None);
}

#[test]
fn hello_filter_rewrites_only_the_first_hello() {
    let id = PeerId::random();
    let hello = Msg::Hello {
        version: 2,
        game: "g".into(),
        id,
        name: "n".into(),
        udp: 5000,
        key: [6; 32],
        nonce: [7; 16],
    }
    .encode();
    let mut bytes = (hello.len() as u32).to_le_bytes().to_vec();
    bytes.extend_from_slice(&hello);
    bytes.extend_from_slice(b"rest");
    let mut f = HelloRewriter::default();
    // Fed a byte at a time, it holds back until the whole hello is in.
    let mut out = Vec::new();
    for b in &bytes {
        out.extend(
            peer_hello(&mut f, &[*b], id, 7777, None)
                .unwrap()
                .unwrap_or_else(|| vec![*b]),
        );
    }
    let len = u32::from_le_bytes(out[..4].try_into().unwrap()) as usize;
    match Msg::decode(&out[4..4 + len]) {
        Some(Msg::Hello { udp, id: got, .. }) => {
            assert_eq!(udp, 7777);
            assert_eq!(got, id);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(&out[4 + len..], b"rest");
    assert_eq!(
        peer_hello(&mut f, b"more", id, 7777, None).unwrap(),
        None,
        "passes as it is"
    );
    // Someone else's hello is refused.
    let mut f = HelloRewriter::default();
    assert!(peer_hello(&mut f, &bytes, PeerId::random(), 7777, None).is_err());
}

fn hello_name(out: &[u8]) -> String {
    let len = u32::from_le_bytes(out[..4].try_into().unwrap()) as usize;
    match Msg::decode(&out[4..4 + len]) {
        Some(Msg::Hello { name, .. }) => name,
        other => panic!("{other:?}"),
    }
}

#[test]
fn hello_names_are_cleaned_or_replaced() {
    let id = PeerId::random();
    let frame = |name: &str| {
        let hello = Msg::Hello {
            version: 2,
            game: "g".into(),
            id,
            name: name.into(),
            udp: 5000,
            key: [6; 32],
            nonce: [7; 16],
        }
        .encode();
        let mut b = (hello.len() as u32).to_le_bytes().to_vec();
        b.extend_from_slice(&hello);
        b
    };
    // A room peer's name is cleaned up: no address, no control characters.
    let out = peer_hello(
        &mut HelloRewriter::default(),
        &frame("203.0.113.9"),
        id,
        1,
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(hello_name(&out), "Player");
    let out = peer_hello(
        &mut HelloRewriter::default(),
        &frame("Ro\u{202e}bin\n"),
        id,
        1,
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(hello_name(&out), "Robin");
    // A public player's is the one from its signed handshake.
    let out = peer_hello(
        &mut HelloRewriter::default(),
        &frame("whatever"),
        id,
        1,
        Some("Signed"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(hello_name(&out), "Signed");
    // Ours, on the way out to a public player.
    let mut udp_seen = 0;
    let out = HelloRewriter::default()
        .edit(&frame("Sam"), &mut |_, n, udp| {
            *n = "Player-abcd".into();
            udp_seen = *udp;
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert_eq!(hello_name(&out), "Player-abcd");
    assert_eq!(udp_seen, 5000);
}

#[test]
fn hello_filter_survives_junk() {
    let id = PeerId::random();
    let mut rng = 0x1234_5678u64;
    for _ in 0..2000 {
        let mut f = HelloRewriter::default();
        let n = (rng % 64) as usize;
        let mut junk = Vec::new();
        for _ in 0..n {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            junk.push(rng as u8);
        }
        let _ = peer_hello(&mut f, &junk, id, 1, None);
        let _ = peer_hello(&mut f, &junk, id, 1, Some("x"));
    }
}

#[test]
fn relay_peers_evicts_departed_tokens_and_preserves_first_seen() {
    let t0 = Instant::now();
    let t1 = t0 + Duration::from_secs(5);
    let me = [0xFF; 16];
    let a = [0x01; 16];
    let b = [0x02; 16];
    let c = [0x03; 16];
    let mut d = Disc {
        dht: None,
        next_lookup: t0,
        started: t0,
        stun_servers: Vec::new(),
        stun_tx: HashMap::new(),
        stun_mapped: HashMap::new(),
        next_stun: t0,
        cands: HashMap::new(),
        statics: Vec::new(),
        selves: HashSet::new(),
        banned: HashMap::new(),
        next_banned_expire: None,
        given_up: HashMap::new(),
        next_given_up_expire: None,
        next_cand_expire: None,
        next_resolve: t0,
        next_save: t0,
        relay: RelayState::Unconfigured,
        relay_peers: HashMap::new(),
    };

    d.update_relay_peers(me, &[me, a, b], t0);
    assert_eq!(d.relay_peers.len(), 2);
    assert_eq!(d.relay_peers.get(&a), Some(&t0));
    assert_eq!(d.relay_peers.get(&b), Some(&t0));
    assert!(!d.relay_peers.contains_key(&me));

    // Peer `a` leaves and `c` joins: `a` is evicted, `b` keeps its original first-seen
    // timestamp, and `c` is recorded at `t1`.
    d.update_relay_peers(me, &[b, c], t1);
    assert_eq!(d.relay_peers.len(), 2);
    assert!(!d.relay_peers.contains_key(&a));
    assert_eq!(d.relay_peers.get(&b), Some(&t0));
    assert_eq!(d.relay_peers.get(&c), Some(&t1));
}

#[test]
fn disc_ban_table_is_bounded_and_prunes_expired() {
    let t0 = Instant::now();
    let mut d = Disc {
        dht: None,
        next_lookup: t0,
        started: t0,
        stun_servers: Vec::new(),
        stun_tx: HashMap::new(),
        stun_mapped: HashMap::new(),
        next_stun: t0,
        cands: HashMap::new(),
        statics: Vec::new(),
        selves: HashSet::new(),
        banned: HashMap::new(),
        next_banned_expire: None,
        given_up: HashMap::new(),
        next_given_up_expire: None,
        next_cand_expire: None,
        next_resolve: t0,
        next_save: t0,
        relay: RelayState::Unconfigured,
        relay_peers: HashMap::new(),
    };

    for i in 0..4096u32 {
        let a = SocketAddr::from((
            Ipv4Addr::from(0xC633_6400 | (i >> 8)),
            10000 + (i & 0xFF) as u16,
        ));
        d.ban(a, t0);
    }
    assert_eq!(d.banned.len(), 4096);

    // At capacity while active, new addresses are not added past the cap.
    let overflow = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 99), 42000));
    d.ban(overflow, t0 + Duration::from_secs(1));
    assert_eq!(d.banned.len(), 4096);
    assert!(!d.banned.contains_key(&overflow));

    // Once existing bans expire, inserting a new ban prunes expired entries and succeeds.
    let later = t0 + Duration::from_secs(601);
    d.ban(overflow, later);
    assert_eq!(d.banned.len(), 1);
    assert!(d.banned.contains_key(&overflow));
}

#[test]
fn disc_expiry_gates_prune_exact_boundary_and_reset_empty() {
    let t0 = Instant::now();
    let mut d = Disc {
        dht: None,
        next_lookup: t0,
        started: t0,
        stun_servers: Vec::new(),
        stun_tx: HashMap::new(),
        stun_mapped: HashMap::new(),
        next_stun: t0,
        cands: HashMap::new(),
        statics: Vec::new(),
        selves: HashSet::new(),
        banned: HashMap::new(),
        next_banned_expire: None,
        given_up: HashMap::new(),
        next_given_up_expire: None,
        next_cand_expire: None,
        next_resolve: t0,
        next_save: t0,
        relay: RelayState::Unconfigured,
        relay_peers: HashMap::new(),
    };

    let a = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 1), 40001));
    let b = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 2), 40002));
    let c = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 3), 40003));

    // Earlier expiry inserted after a later expiry must still fire on time.
    d.record_given_up(a, t0 + Duration::from_secs(20), t0);
    d.record_given_up(b, t0 + Duration::from_secs(10), t0);
    assert_eq!(d.next_given_up_expire, Some(t0 + Duration::from_secs(10)));
    d.prune_given_up(t0 + Duration::from_secs(9));
    assert_eq!(d.given_up.len(), 2);
    d.prune_given_up(t0 + Duration::from_secs(10));
    assert!(!d.given_up.contains_key(&b));
    assert!(d.given_up.contains_key(&a));
    assert_eq!(d.next_given_up_expire, Some(t0 + Duration::from_secs(20)));
    d.prune_given_up(t0 + Duration::from_secs(20));
    assert!(d.given_up.is_empty());
    assert_eq!(d.next_given_up_expire, None);

    // Hard cap: prune expired entries first, then evict the earliest-expiry entry.
    for i in 0..disc::MAX_GIVEN_UP {
        let ip = Ipv4Addr::new(198, 51, ((i >> 8) & 0xff) as u8, (i & 0xff) as u8);
        let addr = SocketAddr::from((ip, 41000 + (i % 1000) as u16));
        let exp = t0 + Duration::from_secs(10 + i as u64);
        d.record_given_up(addr, exp, t0);
    }
    assert_eq!(d.given_up.len(), disc::MAX_GIVEN_UP);
    let oldest = SocketAddr::from((Ipv4Addr::new(198, 51, 0, 0), 41000));
    let second_oldest = SocketAddr::from((Ipv4Addr::new(198, 51, 0, 1), 41001));
    let extra = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 250), 45000));
    // All entries live: oldest is evicted so length stays capped at MAX_GIVEN_UP.
    d.record_given_up(extra, t0 + Duration::from_secs(10_000), t0);
    assert_eq!(d.given_up.len(), disc::MAX_GIVEN_UP);
    assert!(!d.given_up.contains_key(&oldest));
    assert!(d.given_up.contains_key(&second_oldest));
    assert!(d.given_up.contains_key(&extra));
    assert_eq!(d.next_given_up_expire, Some(t0 + Duration::from_secs(11)));
    // Once entries expire, inserting prunes expired entries before evicting live ones.
    let after_expiry = t0 + Duration::from_secs(20);
    let fresh = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 251), 45001));
    d.record_given_up(fresh, after_expiry + Duration::from_secs(60), after_expiry);
    assert!(d.given_up.len() < disc::MAX_GIVEN_UP);
    assert!(d.given_up.contains_key(&fresh));
    assert!(!d.given_up.contains_key(&second_oldest));
    d.given_up.clear();
    d.next_given_up_expire = None;

    // Candidate expiry: exact CAND_STALE boundary; static/answered kept and gate cleared.
    d.cands.insert(a, Cand::new(true, t0));
    d.note_cand_expiry(t0);
    d.cands.insert(b, Cand::new(false, t0));
    let mut answered = Cand::new(true, t0);
    answered.answered = true;
    d.cands.insert(c, answered);
    d.prune_cands(t0 + CAND_STALE - Duration::from_nanos(1));
    assert!(d.cands.contains_key(&a));
    d.prune_cands(t0 + CAND_STALE);
    assert!(!d.cands.contains_key(&a));
    assert!(d.cands.contains_key(&b));
    assert!(d.cands.contains_key(&c));
    assert_eq!(d.next_cand_expire, None);

    // Ban gate tracks minimum expiry and resets to None when empty.
    d.ban(a, t0);
    d.ban(b, t0 + Duration::from_secs(30));
    d.prune_banned(t0 + Duration::from_secs(600));
    assert!(!d.banned.contains_key(&a));
    assert!(d.banned.contains_key(&b));
    d.prune_banned(t0 + Duration::from_secs(630));
    assert!(d.banned.is_empty());
    assert_eq!(d.next_banned_expire, None);

    // Re-inserting an unanswered DHT candidate (as unblock does when `given_up` was set)
    // must arm `next_cand_expire` when it was `None` so it expires at `CAND_STALE`.
    let t_unblock = t0 + Duration::from_secs(700);
    d.cands.clear();
    d.next_cand_expire = None;
    d.cands.insert(a, Cand::new(true, t_unblock));
    d.note_cand_expiry(t_unblock);
    assert_eq!(d.next_cand_expire, Some(t_unblock + CAND_STALE));
    d.prune_cands(t_unblock + CAND_STALE - Duration::from_nanos(1));
    assert!(d.cands.contains_key(&a));
    d.prune_cands(t_unblock + CAND_STALE);
    assert!(!d.cands.contains_key(&a));
    assert_eq!(d.next_cand_expire, None);
}

#[test]
fn recv_batch_nonblocking_drains_burst_up_to_cap_without_blocking() {
    let rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let dst = rx.local_addr().unwrap();
    let src = tx.local_addr().unwrap();

    let total = RECV_BATCH + 4;
    for i in 0..total {
        tx.send_to(&[i as u8; 8], dst).unwrap();
    }

    let mut bufs: Vec<Vec<u8>> = (0..RECV_BATCH).map(|_| vec![0u8; 64]).collect();
    let mut batch = Vec::with_capacity(RECV_BATCH);

    // First wake drains up to RECV_BATCH packets (1 blocking + up to RECV_BATCH - 1 non-blocking).
    let (n, from) = rx.recv_from(&mut bufs[0]).unwrap();
    assert_eq!(from, src);
    batch.push((0, n, from));
    crate::sys::recv_batch_nonblocking(&rx, &mut bufs[1..], 1, &mut batch);
    assert!(batch.len() <= RECV_BATCH);

    let mut seen: Vec<u8> = batch
        .iter()
        .map(|&(idx, len, _)| {
            assert_eq!(len, 8);
            bufs[idx][0]
        })
        .collect();

    // Drain the remaining queued datagrams.
    while seen.len() < total {
        batch.clear();
        let (n, from) = rx.recv_from(&mut bufs[0]).unwrap();
        assert_eq!(from, src);
        batch.push((0, n, from));
        crate::sys::recv_batch_nonblocking(&rx, &mut bufs[1..], 1, &mut batch);
        for &(idx, len, _) in &batch {
            assert_eq!(len, 8);
            seen.push(bufs[idx][0]);
        }
    }
    assert_eq!(seen, (0..total as u8).collect::<Vec<_>>());

    // Empty socket must return immediately without blocking.
    batch.clear();
    let t0 = Instant::now();
    crate::sys::recv_batch_nonblocking(&rx, &mut bufs, 0, &mut batch);
    assert!(batch.is_empty());
    assert!(t0.elapsed() < Duration::from_secs(2));
}

#[test]
fn abuse_guard_blocks_cools_and_unblocks_atomically() {
    let mut g = AbuseGuard::new();
    let now = Instant::now();
    let addr: SocketAddr = "198.51.100.7:4100".parse().unwrap();
    let fp = public::IdentityKey::generate().fingerprint();

    assert!(!g.is_blocked_addr(addr, now));
    assert!(!g.new_keys_cooling(addr.ip(), now));
    assert!(g.record_full_logged(addr));
    assert!(!g.record_full_logged(addr));

    g.block_addr(addr, Some(&fp), now);
    assert!(g.is_blocked_addr(addr, now));
    assert!(g.new_keys_cooling(addr.ip(), now));

    let norm = public::normalize_fingerprint(&fp).unwrap();
    assert_eq!(g.unblock_fingerprint(&norm), vec![addr]);
    assert!(!g.is_blocked_addr(addr, now));
    assert!(!g.new_keys_cooling(addr.ip(), now));
    assert!(g.unblock_fingerprint(&norm).is_empty());
}

#[test]
fn control_state_tracks_epochs_ended_and_mapping_notes() {
    let mut c = ControlState::default();
    assert_eq!(c.next_epoch(), 1);
    assert_eq!(c.next_epoch(), 2);

    let a: SocketAddr = "198.51.100.8:5000".parse().unwrap();
    c.push_ended(a, true);
    assert_eq!(c.take_ended(), vec![(a, true)]);
    assert!(c.take_ended().is_empty());

    let now = Instant::now();
    assert_eq!(c.cached_own6(now), None);
    let v6: SocketAddr = "[2001:db8::1]:5000".parse().unwrap();
    c.set_own6(now, vec![v6]);
    assert_eq!(c.cached_own6(now), Some(vec![v6]));
    assert_eq!(c.cached_own6(now + ADVERT_EVERY), None);

    assert!(matches!(
        c.update_mapping(None, "none (test)".into(), false),
        MappingUpdate::Changed
    ));
    assert!(matches!(
        c.update_mapping(None, "none (test)".into(), false),
        MappingUpdate::Unchanged
    ));
    assert!(matches!(
        c.update_mapping(None, "none (other)".into(), true),
        MappingUpdate::Stopped(None)
    ));
}
