use super::*;

#[test]
fn a_blocked_player_is_dropped_and_stays_out() {
    let game = format!("test:public-block:{}", std::process::id());
    let (pa, pb, pc) = (base_port(6), base_port(7), base_port(8));
    let peers = |me: u16| {
        [pa, pb, pc]
            .iter()
            .filter(|&&p| p != me)
            .map(|p| format!("127.0.0.1:{p}"))
            .collect()
    };
    let a = start(
        &game,
        "a",
        base_port(9),
        public_cfg("Ann", pa, None, peers(pa)),
    );
    let b = start(
        &game,
        "b",
        base_port(10),
        public_cfg("Ben", pb, None, peers(pb)),
    );
    let c = start(
        &game,
        "c",
        base_port(11),
        public_cfg("Cat", pc, None, peers(pc)),
    );
    let lans = [&a, &b, &c];
    let mut seen = vec![Vec::new(), Vec::new(), Vec::new()];
    let (ida, idb, idc) = (a.me(), b.me(), c.me());
    wait_all(&lans, &mut seen, 30, |s| {
        joined(&s[0], idb) && joined(&s[0], idc) && joined(&s[1], ida)
    });

    let fp = a.block_peer(idb).expect("block");
    assert!(!fp.is_empty());
    wait_all(&lans, &mut seen, 15, |s| {
        s[0].contains(&Event::PeerLeft(idb))
    });
    assert_eq!(a.public_status().unwrap().blocked, 1);
    // B keeps trying (it has A as a static peer); A never lets it back.
    for s in seen.iter_mut() {
        s.clear();
    }
    let until = Instant::now() + Duration::from_secs(8);
    while Instant::now() < until {
        pump(&lans, &mut seen);
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(
        !joined(&seen[0], idb),
        "a blocked player came back: {:#?}",
        seen[0]
    );
    assert!(
        a.peers().iter().any(|(id, _)| *id == idc),
        "C should still be there"
    );
    assert!(!a.peers().iter().any(|(id, _)| *id == idb));
    // A LAN-side lan_name is never what a public peer sees.
    assert_eq!(c.peer_name(ida).as_deref(), Some("Ann"));
    // Not a public player: no blocking room or LAN peers this way.
    assert!(a.block_peer(PeerId([7; 16])).is_err());
    // Undo: off the list, its address forgiven, and B is back without waiting out the
    // block's ten minutes.
    assert_eq!(a.unblock(&fp), Ok(true));
    assert_eq!(a.public_status().unwrap().blocked, 0);
    wait_all(&lans, &mut seen, 30, |s| joined(&s[0], idb));
    for l in lans {
        l.shutdown();
    }
}

/// A blocked player who comes back with a fresh key from the same internet address is
/// refused for a while; a friend from that address still gets in.
#[test]
fn a_blocked_player_with_a_new_key_is_held_off() {
    let own = own_log!();
    let game = format!("test:public-evade:{}", std::process::id());
    let pa = base_port(14);
    let mut cfg = public_cfg("Ann", pa, None, Vec::new());
    let p = cfg.public.clone().unwrap();
    cfg.public = Some(p.clone());
    let a = start(&game, "a", base_port(15), cfg);
    let target: SocketAddr = format!("127.0.0.1:{pa}").parse().unwrap();
    let (k1, k2, k3) = (
        public::IdentityKey::generate(),
        public::IdentityKey::generate(),
        public::IdentityKey::generate(),
    );
    p.blocked.add(&k1.fingerprint(), "griefer").unwrap();
    assert!(
        !raw_connect(&a, target, &game, &k1, "Grief", 2).connected,
        "a blocked key connected"
    );
    assert!(
        !raw_connect(&a, target, &game, &k2, "Grief2", 2).connected,
        "a new key right after a block connected"
    );
    p.friends.add(&k3.fingerprint(), "pal").unwrap();
    assert!(
        raw_connect(&a, target, &game, &k3, "Pal", 5).connected,
        "a friend was held off"
    );
    let logs = own.lock().unwrap().join("\n");
    assert!(
        logs.contains("from the address of a player blocked lately"),
        "no cooldown line"
    );
    a.shutdown();
}

#[test]
fn friends_only_lets_only_friends_in() {
    let game = format!("test:public-friends:{}", std::process::id());
    let pa = base_port(16);
    let mut cfg = public_cfg("Ann", pa, None, Vec::new());
    let mut p = cfg.public.clone().unwrap();
    p.friends_only = true;
    cfg.public = Some(p.clone());
    let a = start(&game, "a", base_port(17), cfg);
    let target: SocketAddr = format!("127.0.0.1:{pa}").parse().unwrap();
    let (stranger, pal) = (
        public::IdentityKey::generate(),
        public::IdentityKey::generate(),
    );
    p.friends.add(&pal.fingerprint(), "pal").unwrap();
    assert!(
        !raw_connect(&a, target, &game, &stranger, "Stranger", 2).connected,
        "a stranger got into friends-only"
    );
    assert!(
        raw_connect(&a, target, &game, &pal, "Pal", 5).connected,
        "a friend was refused"
    );
    a.shutdown();
}

/// Every tunnel ends at this PC's own address, where the mesh takes a datagram for
/// whichever player it names. One public player could so speak as another: here is the
/// tunnel refusing a datagram that names anyone but the player it was proved to be.
#[test]
fn a_public_player_cant_send_datagrams_as_another() {
    let game = format!("test:public-forged:{}", std::process::id());
    let (pa, pb) = (base_port(46), base_port(47));
    let a = start(
        &game,
        "a",
        base_port(48),
        public_cfg("Ann", pa, None, vec![format!("127.0.0.1:{pb}")]),
    );
    let b = start(
        &game,
        "b",
        base_port(49),
        public_cfg("Ben", pb, None, vec![format!("127.0.0.1:{pa}")]),
    );
    let lans = [&a, &b];
    let mut seen = vec![Vec::new(), Vec::new()];
    let (ida, idb) = (a.me(), b.me());
    wait_all(&lans, &mut seen, 30, |s| {
        joined(&s[0], idb) && joined(&s[1], ida)
    });
    // Ben and Ann talk on a channel of the game's.
    let sock = "game:forged";
    assert_ne!(
        b.send(
            ida,
            sock,
            0,
            b"really Ben",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Dropped
    );
    assert_eq!(
        arrives(&lans, 0, sock, 10).as_deref(),
        Some(&b"really Ben"[..])
    );

    // A third player, connected to Ann, sends datagrams that say they are Ben's.
    let target: SocketAddr = format!("127.0.0.1:{pa}").parse().unwrap();
    let r = raw_connect(
        &a,
        target,
        &game,
        &public::IdentityKey::generate(),
        "Mallory",
        10,
    );
    assert!(r.connected);
    let room = RoomCode::public();
    for c in 1..=20u64 {
        let forged = inet::testing::forged_datagram(idb, sock, b"not Ben");
        let own = inet::testing::forged_datagram(r.id, sock, b"as myself");
        for (i, plain) in [forged, own].iter().enumerate() {
            let p = inet::testing::data(&room, &r.eph, &r.theirs, c * 2 + i as u64, plain).unwrap();
            r.sock.send_to(&p, target).unwrap();
        }
        pump(&lans, &mut seen);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        arrives(&lans, 0, sock, 2),
        None,
        "a datagram naming another player was taken as theirs"
    );
    // Ben is still heard.
    assert_ne!(
        b.send(
            ida,
            sock,
            0,
            b"still Ben",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Dropped
    );
    assert_eq!(
        arrives(&lans, 0, sock, 10).as_deref(),
        Some(&b"still Ben"[..])
    );
    for l in lans {
        l.shutdown();
    }
}
