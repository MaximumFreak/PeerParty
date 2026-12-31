use super::*;

/// Someone who knows the (public) room code can start handshakes, but without a valid
/// signed advert over this very handshake they never become a peer: no advert, a
/// tampered one, one signed for another handshake, or one claiming another's key.
#[test]
fn forged_and_tampered_adverts_never_connect() {
    let game = format!("test:public-forge:{}", std::process::id());
    let pa = base_port(12);
    let a = start(
        &game,
        "a",
        base_port(13),
        public_cfg("Ann", pa, None, Vec::new()),
    );
    let target: SocketAddr = format!("127.0.0.1:{pa}").parse().unwrap();
    let room = RoomCode::public();
    let room_id = room.room_id();
    let new_sock = || {
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        s.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        s
    };
    let key = public::IdentityKey::generate();
    let other = public::IdentityKey::generate();
    // A player's id is its key's.
    let me = PeerId::of_key(&key.public());
    let info = inet::testing::peer_info(me, &game, "Mallory");
    let as_another = inet::testing::peer_info(PeerId::of_key(&other.public()), &game, "Mallory");

    // One handshake per forgery: returns A's blob for this attempt.
    let handshake = |sock: &UdpSocket, eph: &crypto::Ephemeral| -> [u8; 48] {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut buf = [0u8; 2048];
        // The first INIT is answered with a cookie, which the next one carries.
        let mut init = inet::testing::init(&room, eph);
        loop {
            sock.send_to(&init, target).unwrap();
            a.tick();
            if let Ok((n, _)) = sock.recv_from(&mut buf) {
                if let Some(b) = inet::testing::confirm_sender(&room, eph, &buf[..n]) {
                    return b;
                }
                if let Some(again) = inet::testing::init_answering(&room, eph, &buf[..n]) {
                    init = again;
                }
            }
            assert!(Instant::now() < deadline, "no CONFIRM from the engine");
        }
    };
    type Forge<'a> = Box<dyn Fn(&crypto::Ephemeral, &[u8; 48]) -> Vec<u8> + 'a>;
    let mut attempts: Vec<(&str, Forge)> = Vec::new();
    attempts.push(("no advert", Box::new(|_, _| info.clone())));
    attempts.push((
        "tampered",
        Box::new(|e, theirs| {
            let mut v = public::advert(&key, &room_id, &e.blob, theirs, &info);
            let n = v.len();
            v[n - 70] ^= 1;
            v
        }),
    ));
    attempts.push((
        "tampered info",
        Box::new(|e, theirs| {
            let mut v = public::advert(&key, &room_id, &e.blob, theirs, &info);
            if let Some(p) = v.windows(7).position(|w| w == b"Mallory") {
                v[p] = b'X';
            }
            v
        }),
    ));
    attempts.push((
        "another player's id",
        Box::new(|e, theirs| public::advert(&key, &room_id, &e.blob, theirs, &as_another)),
    ));
    attempts.push((
        "another handshake's",
        Box::new(|e, _| public::advert(&key, &room_id, &e.blob, &[9; 48], &info)),
    ));
    attempts.push((
        "swapped key",
        Box::new(|e, theirs| {
            let good = public::advert(&key, &room_id, &e.blob, theirs, &info);
            let bad = public::advert(&other, &room_id, &e.blob, theirs, &info);
            // Signed by `other`, but claiming `key`: [len][info][key 32][sig 64].
            let n = bad.len();
            let mut v = bad.clone();
            v[n - 96..n - 64].copy_from_slice(&good[n - 96..n - 64]);
            v
        }),
    ));
    for (what, body) in &attempts {
        let sock = new_sock();
        let eph = crypto::Ephemeral::new();
        let theirs = handshake(&sock, &eph);
        let p = inet::testing::confirm(&room, &eph, &theirs, &body(&eph, &theirs)).unwrap();
        sock.send_to(&p, target).unwrap();
        let until = Instant::now() + Duration::from_millis(600);
        while Instant::now() < until {
            a.tick();
            for e in a.poll() {
                assert!(
                    !matches!(e, Event::PeerJoined(_)),
                    "{what}: a forged advert connected"
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let st = a.public_status().unwrap();
        assert!(st.peers.iter().all(|p| !p.connected), "{what}: {st:#?}");
    }

    // The control: a correct advert does get through the handshake (it's a test peer with
    // no mesh behind it, so it only shows as connected in the status).
    let sock = new_sock();
    let eph = crypto::Ephemeral::new();
    let theirs = handshake(&sock, &eph);
    let good = public::advert(&key, &room_id, &eph.blob, &theirs, &info);
    sock.send_to(
        &inet::testing::confirm(&room, &eph, &theirs, &good).unwrap(),
        target,
    )
    .unwrap();
    let fp = public::fingerprint(&key.public());
    assert!(
        crate::wait_until(Duration::from_secs(5), || {
            a.tick();
            a.poll();
            a.public_status()
                .unwrap()
                .peers
                .iter()
                .any(|p| p.connected && p.key.as_deref() == Some(&fp))
        }),
        "a valid advert didn't connect: {:#?}",
        a.public_status().unwrap()
    );

    // Junk at the port: ignored, the engine keeps going.
    let mut x = 0x1234_5678u32;
    for _ in 0..3000 {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        let n = (x % 300) as usize;
        let mut d: Vec<u8> = (0..n)
            .map(|i| (x.rotate_left(i as u32 % 32) as u8) ^ i as u8)
            .collect();
        if d.len() > 3 {
            d[0] = 0xC7;
            d[1] = 1;
            d[2] = (x % 4) as u8;
        }
        let _ = sock.send_to(&d, target);
    }
    std::thread::sleep(Duration::from_millis(300));
    a.tick();
    a.poll();
    let st = a.public_status().unwrap();
    assert!(st.peers.len() <= 16, "{st:#?}");
    a.shutdown();
}

/// The first handshake packet, which anyone can send to a public player: mutated INITs,
/// properly MACed ones carrying junk keys (zeros, all ones, low-order points,
/// random), and noise behind a valid header. None may crash or
/// wedge the engine: a real player connects afterwards.
#[test]
fn junk_first_handshake_packets_get_nowhere() {
    let game = format!("test:public-initfuzz:{}", std::process::id());
    let pa = base_port(40);
    let a = start(
        &game,
        "a",
        base_port(41),
        public_cfg("Ann", pa, None, Vec::new()),
    );
    let target: SocketAddr = format!("127.0.0.1:{pa}").parse().unwrap();
    let room = RoomCode::public();
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let valid = inet::testing::init(&room, &crypto::Ephemeral::new());
    // Low-order Curve25519 points (their DH output is all zeros) and other odd keys.
    let mut odd: Vec<[u8; 48]> = vec![[0; 48], [0xFF; 48]];
    let mut one = [0u8; 48];
    one[0] = 1;
    odd.push(one);
    let mut order8 = [0u8; 48];
    order8[..32].copy_from_slice(&[
        0xe0, 0xeb, 0x7a, 0x7c, 0x3b, 0x41, 0xb8, 0xae, 0x16, 0x56, 0xe3, 0xfa, 0xf1, 0x9f, 0xc4,
        0x6a, 0xda, 0x09, 0x8d, 0xeb, 0x9c, 0x32, 0xb1, 0xfd, 0x86, 0x62, 0x05, 0x16, 0x5f, 0x49,
        0xb8, 0x00,
    ]);
    odd.push(order8);
    for i in 0..3000 {
        let p = match i % 4 {
            0 => {
                let mut m = valid.clone();
                for _ in 0..1 + next() % 4 {
                    let j = (next() % m.len() as u64) as usize;
                    m[j] ^= 1 << (next() % 8);
                }
                if next() % 5 == 0 {
                    m.truncate((next() % m.len() as u64) as usize);
                } else if next() % 5 == 0 {
                    m.extend((0..next() % 64).map(|_| next() as u8));
                }
                m
            }
            1 => inet::testing::init_with(&room, &odd[(next() % odd.len() as u64) as usize]),
            2 => {
                let mut blob = [0u8; 48];
                blob.iter_mut().for_each(|b| *b = next() as u8);
                inet::testing::init_with(&room, &blob)
            }
            _ => {
                let mut m = valid[..3].to_vec();
                m.extend((0..next() % 200).map(|_| next() as u8));
                m
            }
        };
        let _ = sock.send_to(&p, target);
        if i % 100 == 0 {
            a.tick();
            a.poll();
        }
    }
    // Whatever it made of them, a real player still gets in once the per-IP rate limit
    // (8/s -> 125 ms/token) and cookie bucket (32/s) refill. `raw_connect` retries every
    // 100 ms, so it connects on the first refill instead of waiting a fixed 3 s.
    let key = public::IdentityKey::generate();
    assert!(
        raw_connect(&a, target, &game, &key, "Real", 15).connected,
        "a real player couldn't connect after the junk"
    );
    a.shutdown();
}

/// A first handshake packet gets a cookie back, no bigger than itself, and no session:
/// only an INIT that comes back with its cookie, from the address it was sent to and for
/// the key it was sent for, gets one. First packets from made-up addresses (which never
/// see their cookie) so take none of the handshake slots, and a real player gets in past
/// any number of them.
#[test]
fn first_packets_get_a_cookie_and_no_session() {
    let game = format!("test:public-cookie:{}", std::process::id());
    let pa = base_port(50);
    let a = start(
        &game,
        "a",
        base_port(51),
        public_cfg("Ann", pa, None, Vec::new()),
    );
    let target: SocketAddr = format!("127.0.0.1:{pa}").parse().unwrap();
    let room = RoomCode::public();
    let mut buf = [0u8; 2048];
    // Senders that never come back with their cookie: three times the half-open slots.
    // Connect each socket to `target` and ignore any stray datagram from another source
    // (parallel integration tests reuse ephemeral UDP ports).
    let socks: Vec<UdpSocket> = (0..24)
        .map(|_| {
            let s = UdpSocket::bind("127.0.0.1:0").unwrap();
            s.connect(target).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
            s
        })
        .collect();
    let recv_from_target = |s: &UdpSocket, buf: &mut [u8], msg: &str| -> usize {
        loop {
            let (n, from) = s.recv_from(buf).expect(msg);
            if from == target {
                return n;
            }
        }
    };
    let ephs: Vec<crypto::Ephemeral> = socks.iter().map(|_| crypto::Ephemeral::new()).collect();
    let mut cookies = Vec::new();
    for (s, e) in socks.iter().zip(&ephs) {
        let init = inet::testing::init(&room, e);
        s.send(&init).unwrap();
        let n = recv_from_target(s, &mut buf, "no answer to a first INIT");
        assert!(
            n <= init.len(),
            "the answer ({n} bytes) is bigger than the INIT ({})",
            init.len()
        );
        assert!(
            inet::testing::confirm_sender(&room, e, &buf[..n]).is_none(),
            "a first INIT was answered with a CONFIRM"
        );
        cookies.push(
            inet::testing::cookie_in(&room, &e.blob, &buf[..n]).expect("the answer isn't a cookie"),
        );
    }
    // One wait for a second answer to any of them (each socket waiting its own 500 ms
    // took 12 s).
    std::thread::sleep(Duration::from_millis(500));
    for (i, s) in socks.iter().enumerate() {
        s.set_nonblocking(true).unwrap();
        while let Ok((_, from)) = s.recv_from(&mut buf) {
            assert_ne!(from, target, "more than one answer to INIT {i}");
        }
        s.set_nonblocking(false).unwrap();
    }
    a.tick();
    a.poll();
    let st = a.public_status().unwrap();
    assert!(st.peers.is_empty(), "first packets made sessions: {st:#?}");

    // A cookie works only from where it was sent and for the key it was sent for.
    let (s0, s1) = (&socks[0], &socks[1]);
    let wrong: [(&UdpSocket, Vec<u8>); 3] = [
        (
            s1,
            inet::testing::init_with_cookie(&room, &ephs[0].blob, &cookies[0]),
        ),
        (
            s0,
            inet::testing::init_with_cookie(&room, &ephs[1].blob, &cookies[0]),
        ),
        (
            s0,
            inet::testing::init_with_cookie(&room, &ephs[0].blob, &[0x5a; 16]),
        ),
    ];
    for (i, (s, p)) in wrong.iter().enumerate() {
        s.send(p).unwrap();
        let n = recv_from_target(s, &mut buf, "no answer");
        assert!(
            inet::testing::confirm_sender(&room, &ephs[0], &buf[..n]).is_none(),
            "attempt {i} got a CONFIRM"
        );
        assert!(
            inet::testing::confirm_sender(&room, &ephs[1], &buf[..n]).is_none(),
            "attempt {i} got a CONFIRM"
        );
        let st = a.public_status().unwrap();
        assert!(st.peers.is_empty(), "attempt {i} made a session: {st:#?}");
    }

    // The right one does get a CONFIRM, and the session.
    s0.send(&inet::testing::init_with_cookie(
        &room,
        &ephs[0].blob,
        &cookies[0],
    ))
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok((n, from)) = s0.recv_from(&mut buf)
            && from == target
            && inet::testing::confirm_sender(&room, &ephs[0], &buf[..n]).is_some()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the INIT with its cookie got no CONFIRM"
        );
    }
    assert_eq!(a.public_status().unwrap().peers.len(), 1);

    // And a real player gets in.
    let key = public::IdentityKey::generate();
    assert!(
        raw_connect(&a, target, &game, &key, "Real", 15).connected,
        "a real player couldn't connect"
    );
    a.shutdown();
}

/// Inside a live, verified public session the peer sends junk frames (sealed properly,
/// so they get past the crypto): random types, lengths, sequence numbers, acks,
/// datagrams. The engine ends or keeps the session, never falls over, and still takes
/// new players afterwards.
#[test]
fn malformed_frames_in_a_live_public_session() {
    let game = format!("test:public-fuzz:{}", std::process::id());
    let pa = base_port(18);
    let a = start(
        &game,
        "a",
        base_port(19),
        public_cfg("Ann", pa, None, Vec::new()),
    );
    let target: SocketAddr = format!("127.0.0.1:{pa}").parse().unwrap();
    let room = RoomCode::public();
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for round in 0..8 {
        let key = public::IdentityKey::generate();
        let r = raw_connect(&a, target, &game, &key, &format!("Fuzz{round}"), 5);
        assert!(r.connected, "round {round}: no session to fuzz");
        for c in 0..300u64 {
            let n = (next() % 1400) as usize;
            let mut plain: Vec<u8> = (0..n).map(|_| next() as u8).collect();
            // Mostly plausible frame types, with lengths that lie.
            if let Some(f) = plain.first_mut() {
                *f = (next() % 8) as u8;
            }
            if plain.len() > 7 && next() % 2 == 0 {
                let lie = (next() % 70_000) as u16;
                plain[5..7].copy_from_slice(&lie.to_le_bytes());
            }
            let counter = if next() % 10 == 0 {
                u64::MAX - (next() % 3)
            } else {
                c + 1
            };
            if let Some(p) = inet::testing::data(&room, &r.eph, &r.theirs, counter, &plain) {
                let _ = r.sock.send_to(&p, target);
            }
            if c % 50 == 0 {
                a.tick();
                a.poll();
            }
        }
        a.tick();
        a.poll();
    }
    std::thread::sleep(Duration::from_millis(200));
    a.tick();
    a.poll();
    // Still standing, and still lets a well-behaved player in.
    let ok = raw_connect(
        &a,
        target,
        &game,
        &public::IdentityKey::generate(),
        "Fine",
        5,
    );
    assert!(ok.connected, "{:#?}", a.public_status());
    a.shutdown();
}

/// A verified public player that turns hostile once on the mesh: after its hello it
/// streams lobby messages aimed at someone else's lobby (forged owner snapshots, closes,
/// kicks, huge attributes and presence, channel traffic for sockets nobody opened, a
/// second hello), mostly mutated but still decoding, then a frame that doesn't decode.
/// The lobby keeps its owner and data, the engine keeps going, and takes new players.
#[test]
fn hostile_mesh_messages_in_a_live_public_session() {
    let own = own_log!();
    let game = format!("test:public-hostile:{}", std::process::id());
    let pa = base_port(24);
    let a = start(
        &game,
        "a",
        base_port(25),
        public_cfg("Ann", pa, None, Vec::new()),
    );
    let target: SocketAddr = format!("127.0.0.1:{pa}").parse().unwrap();
    let room = RoomCode::public();
    let mut spec = Lobby::new("eos.lobby");
    // Not a lobby a stranger may simply join (asking is one of the things it sends).
    spec.permission = Permission::InviteOnly;
    spec.attrs = vec![Attr {
        key: "host".into(),
        value: Value::Str("mine".into()),
        public: true,
    }];
    let victim = a.create_lobby(spec).unwrap();
    let mut joined_any = false;
    for round in 0..4u64 {
        let key = public::IdentityKey::generate();
        let r = raw_connect(&a, target, &game, &key, &format!("Hostile{round}"), 5);
        assert!(r.connected, "round {round}: no session");
        // Hellos first, each way; this player's is then proved against the number in
        // the engine's (that it is who its key says is the one thing it can't fake).
        let mine = [round as u8 + 1; 16];
        let hello = inet::testing::mesh_hello(&key, &game, &mine);
        let mut got = Vec::new();
        let mut buf = [0u8; 2048];
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut sent = Instant::now() - Duration::from_secs(1);
        let nonce = loop {
            // Again until it is answered: nothing here acknowledges or resends.
            if sent.elapsed() > Duration::from_millis(300) {
                let _ = r.sock.send_to(
                    &inet::testing::segment(
                        &room,
                        &r.eph,
                        &r.theirs,
                        1 + got.len() as u64,
                        0,
                        &hello,
                    )
                    .unwrap(),
                    target,
                );
                sent = Instant::now();
            }
            a.tick();
            a.poll();
            if let Ok((n, _)) = r.sock.recv_from(&mut buf) {
                got.push(buf[..n].to_vec());
            }
            if let Some(n) = inet::testing::hello_nonce(&room, &r.eph, &r.theirs, &got) {
                break n;
            }
            assert!(
                Instant::now() < deadline,
                "round {round}: the engine's hello never came"
            );
        };
        let stream = inet::testing::hostile_mesh_stream(
            &key,
            &game,
            &mine,
            (a.me(), &nonce, &victim.id),
            0xC0FFEE + round,
            400,
        );
        let first = 10_000 + got.len() as u64;
        for (seq, chunk) in stream.chunks(1100).enumerate() {
            let p = inet::testing::segment(
                &room,
                &r.eph,
                &r.theirs,
                first + seq as u64,
                seq as u32 + 1,
                chunk,
            )
            .unwrap();
            let _ = r.sock.send_to(&p, target);
            if seq % 16 == 15 {
                a.tick();
                joined_any |= a.poll().contains(&Event::PeerJoined(r.id));
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let line = format!("dropped a malformed frame from {}", r.id);
        assert!(
            crate::wait_until(Duration::from_secs(10), || {
                a.tick();
                joined_any |= a.poll().contains(&Event::PeerJoined(r.id));
                own.lock().unwrap().iter().any(|l| l.contains(&line))
            }),
            "round {round}: the stream never reached its end"
        );
        let l = a.lobby(&victim.id).expect("the lobby is gone");
        assert_eq!(l.owner, a.me(), "round {round}: the owner changed");
        assert_eq!(
            l.attrs
                .iter()
                .find(|x| x.key == "host")
                .map(|x| x.value.clone()),
            Some(Value::Str("mine".into()))
        );
        assert!(
            !l.members.iter().any(|m| m.id == r.id),
            "round {round}: a stranger became a member"
        );
    }
    assert!(joined_any, "the hostile players never reached the mesh");
    let ok = raw_connect(
        &a,
        target,
        &game,
        &public::IdentityKey::generate(),
        "Fine",
        5,
    );
    assert!(ok.connected, "{:#?}", a.public_status());
    a.shutdown();
}
