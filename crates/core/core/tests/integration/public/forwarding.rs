use super::*;

/// What a game typing an address reaches over a public session: each API hands out the
/// host's stand-in (EOS host address, Steam server list and join-by-IP, Unity Relay
/// join, Photon all use `game_address`), and TCP and UDP to it reach the host's game,
/// which can tell which player a forwarded connection is from.
#[test]
fn typed_ip_games_reach_a_public_player() {
    let own = own_log!();
    use peerparty_core::fwd::Forwarder;
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
    let node = Node::start();
    let game = format!("test:public-typed:{}", std::process::id());
    let a = start(
        &game,
        "a",
        base_port(26),
        public_cfg("Ann", base_port(27), Some(node.addr), Vec::new()),
    );
    let b = start(
        &game,
        "b",
        base_port(28),
        public_cfg("Ben", base_port(29), Some(node.addr), Vec::new()),
    );
    let lans = [&a, &b];
    let mut seen = vec![Vec::new(), Vec::new()];
    let (ia, ib) = (a.me(), b.me());
    wait_all(&lans, &mut seen, 60, |s| {
        joined(&s[0], ib) && joined(&s[1], ia)
    });
    let (sa, sb) = (Forwarder::address_of(ia), Forwarder::address_of(ib));
    let at = std::net::IpAddr::V4(sa);
    assert_eq!(b.peer_direct_ip(ia), None);
    assert_eq!(b.game_address(ia), Some(at));
    assert_eq!(b.peer_ip(ia), Some(at));
    assert!(b.peer_has_ip(ia, at));
    assert!(!b.peer_has_ip(ia, std::net::IpAddr::V4(Ipv4Addr::LOCALHOST)));

    let fa = Forwarder::new(a.clone(), None, test_log());
    let fb = Forwarder::new(b.clone(), None, test_log());
    fa.ensure_pump();
    fb.ensure_pump();

    // TCP: A's game server; B's game connects to A's stand-in.
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let sport = server.local_addr().unwrap().port();
    let fa2 = fa.clone();
    let echo = std::thread::spawn(move || {
        let (mut s, from) = server.accept().unwrap();
        let mut buf = [0u8; 5];
        s.read_exact(&mut buf).unwrap();
        let who = fa2.forwarded_peer(from);
        s.write_all(&buf).unwrap();
        who
    });
    let to = fb
        .tcp_dest(SocketAddrV4::new(sa, sport))
        .expect("a stand-in");
    let mut c = TcpStream::connect(to).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    c.write_all(b"hello").unwrap();
    let mut back = [0u8; 5];
    c.read_exact(&mut back).unwrap();
    assert_eq!(&back, b"hello");
    assert_eq!(
        echo.join().unwrap(),
        Some(ib),
        "the server couldn't tell who connected"
    );

    // UDP: B's game sends to A's stand-in; A's game sees B at its stand-in and answers.
    let ga = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let gb = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    ga.set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    gb.set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let (pp, pb) = (
        ga.local_addr().unwrap().port(),
        gb.local_addr().unwrap().port(),
    );
    let mut buf = [0u8; 2048];
    let deadline = Instant::now() + Duration::from_secs(15);
    let alias = loop {
        let via = fb.udp_dest(SocketAddrV4::new(sa, pp), pb).unwrap();
        gb.send_to(b"ping", via).unwrap();
        if let Ok((n, from)) = ga.recv_from(&mut buf) {
            assert_eq!(&buf[..n], b"ping");
            break from;
        }
        assert!(Instant::now() < deadline, "the datagram never arrived");
    };
    assert_eq!(fa.udp_from(alias), Some(SocketAddrV4::new(sb, pb)));
    assert_eq!(fa.forwarded_peer(alias), Some(ib));
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        ga.send_to(b"pong", alias).unwrap();
        if let Ok((n, _)) = gb.recv_from(&mut buf) {
            assert_eq!(&buf[..n], b"pong");
            break;
        }
        assert!(Instant::now() < deadline, "the reply never arrived");
    }

    // What A's game keeps to its own PC (a socket bound to loopback only: a debug
    // console, an admin page) isn't for a stranger. Everything binds loopback in the
    // tests, so the check is turned on here; above, it was off.
    fa.keep_loopback_private(true);
    let private = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    private.set_nonblocking(true).unwrap();
    let tq = private.local_addr().unwrap().port();
    let gq = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    gq.set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let pq = gq.local_addr().unwrap().port();
    // Sockets opened in the last 50 ms aren't looked for (fwd.rs OWNER_REFRESH): these
    // are refused for being kept to this PC, not for being too new.
    std::thread::sleep(Duration::from_millis(200));
    let to = fb.tcp_dest(SocketAddrV4::new(sa, tq)).unwrap();
    let mut c = TcpStream::connect(to).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    assert!(
        matches!(c.read(&mut back), Ok(0) | Err(_)),
        "a stream to a loopback-only listener stayed open"
    );
    assert!(
        private.accept().is_err(),
        "a public player was connected to a loopback-only listener"
    );
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        let via = fb.udp_dest(SocketAddrV4::new(sa, pq), pb).unwrap();
        gb.send_to(b"poke", via).unwrap();
        assert!(
            gq.recv_from(&mut buf).is_err(),
            "a public player's datagram reached a loopback-only socket"
        );
    }
    // A conversation under way keeps going (with the check on from the start, as it is
    // outside the tests, only one the game started: a stranger's first datagram to a
    // port like this never makes one).
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        ga.send_to(b"again", alias).unwrap();
        if let Ok((n, _)) = gb.recv_from(&mut buf)
            && &buf[..n] == b"again"
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the game's own conversation stopped"
        );
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        gb.send_to(
            b"answer",
            fb.udp_dest(SocketAddrV4::new(sa, pp), pb).unwrap(),
        )
        .unwrap();
        if let Ok((n, _)) = ga.recv_from(&mut buf)
            && &buf[..n] == b"answer"
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "an answer to the game's own datagrams was dropped"
        );
    }
    let logs = own.lock().unwrap().join("\n");
    assert!(
        logs.contains(&format!(
            "refused a TCP stream to port {tq}: the game keeps that port to this PC"
        )),
        "no TCP refusal line"
    );
    assert!(
        logs.contains(&format!(
            "dropped datagrams for port {pq}: the game keeps that port to this PC"
        )),
        "no UDP refusal line"
    );
    for p in [base_port(27), base_port(29)] {
        assert!(
            !logs.contains(&format!("127.0.0.1:{p}")),
            "a public address in the log"
        );
    }
    for l in lans {
        l.shutdown();
    }
}

/// PlayFab Party game data (`party:<guid>`) is game traffic: it flows with public
/// players both ways, whatever the voice setting. Voice (`rtc:`, PlayFab Party / Xbox
/// chat included) flows once voice with public players is on (`PEERPARTY_PUBLIC_VOICE=1`,
/// the launcher's setting), and not at all while it's off, which is how it starts.
#[test]
fn public_players_get_party_game_data_and_voice_unless_voice_is_off() {
    let own = own_log!();
    let game = format!("test:public-party:{}", std::process::id());
    let (pa, pb) = (base_port(30), base_port(31));
    let a = start(
        &game,
        "a",
        base_port(32),
        public_cfg("Ann", pa, None, vec![format!("127.0.0.1:{pb}")]),
    );
    let b = start(
        &game,
        "b",
        base_port(33),
        public_cfg("Ben", pb, None, vec![format!("127.0.0.1:{pa}")]),
    );
    let lans = [&a, &b];
    let mut seen = vec![Vec::new(), Vec::new()];
    let (ida, idb) = (a.me(), b.me());
    wait_all(&lans, &mut seen, 30, |s| {
        joined(&s[0], idb) && joined(&s[1], ida)
    });
    assert_eq!(a.peer_trust(idb), Some(Trust::Public));
    assert!(
        !a.public_voice() && !b.public_voice(),
        "voice with public players is off until it's turned on"
    );

    // Party game data, both ways (reliable and not).
    let game_sock = "party:6a1f2c3d-0000-4000-8000-000000000001";
    assert_ne!(
        a.send(
            idb,
            game_sock,
            0,
            b"\x01host says hi",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Dropped
    );
    assert_eq!(
        arrives(&lans, 1, game_sock, 10).as_deref(),
        Some(&b"\x01host says hi"[..])
    );
    assert_ne!(
        b.send(
            ida,
            game_sock,
            0,
            b"\x01client says hi",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Dropped
    );
    assert_eq!(
        arrives(&lans, 0, game_sock, 10).as_deref(),
        Some(&b"\x01client says hi"[..])
    );
    assert_eq!(
        b.send(
            ida,
            game_sock,
            0,
            b"\x00datagram",
            peerparty_core::SendOpts {
                reliable: false,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Sent
    );
    assert_eq!(
        arrives(&lans, 0, game_sock, 10).as_deref(),
        Some(&b"\x00datagram"[..])
    );

    // Voice (PlayFab Party chat's room): not as things start, at either end.
    let voice_sock = "rtc:party:6a1f2c3d-0000-4000-8000-000000000001";
    assert_eq!(
        a.send(
            idb,
            "rtc:early",
            1,
            b"early",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Dropped
    );
    a.set_public_voice(true);
    let _ = a.send(
        idb,
        "rtc:early",
        1,
        b"early",
        peerparty_core::SendOpts {
            reliable: true,
            allow_delayed: true,
            auto_accept: true,
        },
    );
    assert_eq!(
        arrives(&lans, 1, "rtc:early", 2),
        None,
        "voice got through to a player who hasn't turned it on"
    );
    // Both turn it on.
    b.set_public_voice(true);
    assert_ne!(
        a.send(
            idb,
            voice_sock,
            1,
            b"audio",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Dropped
    );
    assert_eq!(
        arrives(&lans, 1, voice_sock, 10).as_deref(),
        Some(&b"audio"[..])
    );

    // Voice off at B: B sends none and takes none, on open channels or new ones.
    b.set_public_voice(false);
    assert_eq!(
        b.send(
            ida,
            voice_sock,
            1,
            b"mine",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Dropped
    );
    assert_eq!(
        b.send(
            ida,
            "rtc:lobby:peerparty-voice",
            1,
            b"mine",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Dropped
    );
    assert_eq!(
        a.send(
            idb,
            voice_sock,
            1,
            b"more audio",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Sent
    );
    let _ = a.send(
        idb,
        "rtc:other-room",
        1,
        b"new room",
        peerparty_core::SendOpts {
            reliable: true,
            allow_delayed: true,
            auto_accept: true,
        },
    );
    assert_eq!(
        arrives(&lans, 1, voice_sock, 3),
        None,
        "voice got through with voice off"
    );
    assert_eq!(
        arrives(&lans, 1, "rtc:other-room", 1),
        None,
        "voice got through with voice off"
    );
    // ... while game data still flows both ways.
    assert_eq!(
        a.send(
            idb,
            game_sock,
            0,
            b"\x01still here",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Sent
    );
    assert_eq!(
        arrives(&lans, 1, game_sock, 10).as_deref(),
        Some(&b"\x01still here"[..])
    );
    assert_eq!(
        b.send(
            ida,
            game_sock,
            0,
            b"\x01me too",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Sent
    );
    assert_eq!(
        arrives(&lans, 0, game_sock, 10).as_deref(),
        Some(&b"\x01me too"[..])
    );
    // Each drop is logged, once per player and socket.
    let logs = own.lock().unwrap();
    let dropped = |sock: &str| {
        logs.iter()
            .filter(|l| l.contains(sock) && l.contains("voice chat with public players is off"))
            .count()
    };
    assert!(
        dropped(voice_sock) >= 1 && dropped(voice_sock) <= 2,
        "{:?}",
        logs.iter()
            .filter(|l| l.contains("rtc:"))
            .collect::<Vec<_>>()
    );
    drop(logs);
    for l in lans {
        l.shutdown();
    }
}

/// Frames to and from a public player stop at 2 MiB (mesh.rs PUBLIC_FRAME_MAX): a bigger
/// message is dropped by its sender, rather than getting the session cut at the other
/// end, and what's sent after it still arrives.
#[test]
fn a_public_players_messages_stop_at_the_public_frame_size() {
    let game = format!("test:public-frames:{}", std::process::id());
    let (pa, pb) = (base_port(56), base_port(57));
    let a = start(
        &game,
        "a",
        base_port(58),
        public_cfg("Ann", pa, None, vec![format!("127.0.0.1:{pb}")]),
    );
    let b = start(
        &game,
        "b",
        base_port(59),
        public_cfg("Ben", pb, None, vec![format!("127.0.0.1:{pa}")]),
    );
    let lans = [&a, &b];
    let mut seen = vec![Vec::new(), Vec::new()];
    let (ida, idb) = (a.me(), b.me());
    wait_all(&lans, &mut seen, 30, |s| {
        joined(&s[0], idb) && joined(&s[1], ida)
    });
    let sock = "test:big";
    let big = vec![7u8; 1 << 20];
    assert_ne!(
        a.send(
            idb,
            sock,
            0,
            &big,
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Dropped
    );
    assert_eq!(
        arrives(&lans, 1, sock, 30).map(|d| d.len()),
        Some(big.len()),
        "a 1 MiB message didn't arrive"
    );
    let _ = a.send(
        idb,
        sock,
        0,
        &vec![8u8; 3 << 20],
        peerparty_core::SendOpts {
            reliable: true,
            allow_delayed: true,
            auto_accept: true,
        },
    );
    assert_ne!(
        a.send(
            idb,
            sock,
            0,
            b"after",
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        ),
        SendResult::Dropped
    );
    let got = arrives(&lans, 1, sock, 30);
    assert!(
        got.as_deref() == Some(&b"after"[..]),
        "a 3 MiB message went through to a public player (got {:?} bytes)",
        got.map(|d| d.len())
    );
    assert!(
        b.peers().iter().any(|(p, _)| *p == ida),
        "the session was cut"
    );
    for l in lans {
        l.shutdown();
    }
}

/// Public players using virtual LAN mode (`10.240.0.0/12`): broadcasts and UDP/TCP
/// traffic reach network-exposed virtual LAN backing sockets (`127.100.0.x`), report the
/// peer's synthetic virtual LAN IP, keep genuine loopback sockets (`127.0.0.1`,
/// `127.19.1.2`) blocked from public peers, and rate-limit unsolicited UDP floods.
#[test]
fn public_vlan_forwarder_isolates_loopback_and_relays_in_virtual_subnet() {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};

    let game = format!("test:public-vlan:{}", std::process::id());
    let base = peerparty_core::test_ports::claim(4);
    let (pa, pb) = (base, base + 1);
    let a = start(
        &game,
        "a",
        base + 2,
        public_cfg("Ann", pa, None, vec![format!("127.0.0.1:{pb}")]),
    );
    let b = start(
        &game,
        "b",
        base + 3,
        public_cfg("Ben", pb, None, vec![format!("127.0.0.1:{pa}")]),
    );
    let lans = [&a, &b];
    let mut seen = vec![Vec::new(), Vec::new()];
    let (ida, idb) = (a.me(), b.me());
    wait_all(&lans, &mut seen, 30, |s| {
        joined(&s[0], idb) && joined(&s[1], ida)
    });

    let fa = fwd::Forwarder::new(a.clone(), None, test_log());
    let fb = fwd::Forwarder::new(b.clone(), None, test_log());
    fa.set_vlan_mode(true);
    fb.set_vlan_mode(true);
    // Enforce the public loopback-only restriction even though tests run with PEERPARTY_LOOPBACK=1.
    fa.keep_loopback_private(true);
    fb.keep_loopback_private(true);
    fa.ensure_pump();
    fb.ensure_pump();

    // Ann binds a network-exposed virtual LAN backing UDP + TCP port (127.100.0.1) AND
    // a private slot-namespaced loopback bridge port (127.19.1.2).
    let ann_udp = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::new(127, 100, 0, 1), 0)).unwrap();
    ann_udp
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let ann_udp_port = ann_udp.local_addr().unwrap().port();

    let ann_priv_udp = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::new(127, 19, 1, 2), 0)).unwrap();
    ann_priv_udp
        .set_read_timeout(Some(Duration::from_millis(400)))
        .unwrap();
    let ann_priv_port = ann_priv_udp.local_addr().unwrap().port();

    let ann_tcp = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::new(127, 100, 0, 1), 0)).unwrap();
    let ann_tcp_port = ann_tcp.local_addr().unwrap().port();

    let ann_priv_tcp =
        TcpListener::bind(SocketAddrV4::new(Ipv4Addr::new(127, 19, 1, 2), 0)).unwrap();
    let ann_priv_tcp_port = ann_priv_tcp.local_addr().unwrap().port();

    // 1. Broadcast relay from Ben -> Ann arrives on Ann's virtual LAN backing socket and
    //    reports Ben's synthetic virtual LAN IP (10.241..255.x.y).
    let ben_udp = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::new(127, 100, 0, 2), 0)).unwrap();
    ben_udp
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let ben_udp_port = ben_udp.local_addr().unwrap().port();
    let mut buf = [0u8; 64];
    ann_udp
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let (n, from) = loop {
        fb.relay_broadcast(
            ben_udp_port,
            SocketAddrV4::new(Ipv4Addr::new(10, 255, 255, 255), ann_udp_port),
            b"lan-ping",
        );
        match ann_udp.recv_from(&mut buf) {
            Ok(pair) => break pair,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) && std::time::Instant::now() < deadline => {}
            Err(e) => panic!("relayed broadcast arrives on 127.100.0.1: {e}"),
        }
    };
    ann_udp
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(&buf[..n], b"lan-ping");
    let shown = fa
        .udp_from(from)
        .expect("alias maps to peer virtual LAN address");
    assert_eq!(*shown.ip(), fwd::Forwarder::vlan_address_of(idb));
    assert!(fwd::is_vlan_ip(*shown.ip()));
    assert_eq!(shown.port(), ben_udp_port);

    // 2. Direct UDP reply to Ben's virtual LAN address reaches Ben cleanly.
    let via_ben = fa
        .udp_dest(shown, ann_udp_port)
        .expect("routes back to Ben");
    ben_udp
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let (n, from_ann) = loop {
        ann_udp.send_to(b"lan-pong", via_ben).unwrap();
        match ben_udp.recv_from(&mut buf) {
            Ok(pair) => break pair,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) && std::time::Instant::now() < deadline => {}
            Err(e) => panic!("reply arrives on Ben: {e}"),
        }
    };
    ben_udp
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(&buf[..n], b"lan-pong");
    let ann_shown = fb.udp_from(from_ann).expect("maps to Ann virtual LAN IP");
    assert_eq!(*ann_shown.ip(), fwd::Forwarder::vlan_address_of(ida));

    // 3. TCP connection to Ann's virtual LAN IP reaches Ann's 127.100.0.1 listener.
    let ann_vlan = fwd::Forwarder::vlan_address_of(ida);
    let via_tcp = fb
        .tcp_dest(SocketAddrV4::new(ann_vlan, ann_tcp_port))
        .expect("tcp dest");
    let mut client = TcpStream::connect(via_tcp).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    let (mut server, srv_peer) = ann_tcp.accept().unwrap();
    assert_eq!(fa.forwarded_tcp_peer(srv_peer), Some(idb));
    client.write_all(b"join-match").unwrap();
    let mut tcp_buf = [0u8; 10];
    server.read_exact(&mut tcp_buf).unwrap();
    assert_eq!(&tcp_buf, b"join-match");

    // 4. Public peer CANNOT reach Ann's private loopback bridge (127.19.1.2) via UDP or TCP.
    let via_priv_udp = fb
        .udp_dest(SocketAddrV4::new(ann_vlan, ann_priv_port), ben_udp_port)
        .unwrap();
    ben_udp.send_to(b"blocked", via_priv_udp).unwrap();
    assert!(
        ann_priv_udp.recv_from(&mut buf).is_err(),
        "public peer must not reach 127.19.1.2 UDP"
    );

    let via_priv_tcp = fb
        .tcp_dest(SocketAddrV4::new(ann_vlan, ann_priv_tcp_port))
        .unwrap();
    let mut blocked_tcp = TcpStream::connect(via_priv_tcp).unwrap();
    blocked_tcp
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut b1 = [0u8; 1];
    assert!(
        matches!(blocked_tcp.read(&mut b1), Ok(0) | Err(_)),
        "public peer must not reach 127.19.1.2 TCP"
    );

    drop(fa);
    drop(fb);
    for l in lans {
        l.shutdown();
    }
}
