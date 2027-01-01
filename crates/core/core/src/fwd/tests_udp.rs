use super::*;

#[test]
fn udp_alias_batch_drains_burst_and_filters_foreign_ports() {
    let alias = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    alias.set_nonblocking(true).unwrap();
    let game = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let foreign = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();

    let alias_addr = alias.local_addr().unwrap();
    let local_port = game.local_addr().unwrap().port();
    let remote_port = 27015u16;

    for i in 0..5u8 {
        game.send_to(&[b'g', i], alias_addr).unwrap();
    }
    foreign.send_to(b"bad", alias_addr).unwrap();
    game.send_to(&[b'g', 5], alias_addr).unwrap();

    let mut bufs = UdpAliasBuf::new();
    let mut got = Vec::new();
    assert!(
        wait_until(Duration::from_secs(2), || {
            let _ = drain_udp_alias(
                &alias,
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                remote_port,
                local_port,
                &mut bufs,
                |pkt| {
                    let (dst, src, payload) = parse_udp_frame(pkt).expect("valid udp frame");
                    assert_eq!(dst, remote_port);
                    assert_eq!(src, local_port);
                    got.push(payload.to_vec());
                },
            );
            got.len() >= 6
        }),
        "timed out waiting for 6 UDP datagrams"
    );
    let expected: Vec<Vec<u8>> = (0..6u8).map(|i| vec![b'g', i]).collect();
    assert_eq!(got, expected);
}

/// Calling `tcp_dest` repeatedly without connecting still counts pending listeners
/// toward `MAX_TCP_PER_PEER`, preventing unbounded listener/thread creation.
#[test]
fn tcp_dest_enforces_cap_including_pending_listeners() {
    let (_lan_a, lan_b, fwd_a, _fwd_b) = start_lan_pair("tcp-dest-cap");
    let peer_b = lan_b.me();
    assert!(wait_until(Duration::from_secs(5), || {
        fwd_a.peer_at(Forwarder::address_of(peer_b)) == Some(peer_b)
    }));
    let dest = SocketAddrV4::new(Forwarder::address_of(peer_b), 27015);
    let mut addrs = Vec::new();
    for _ in 0..MAX_TCP_PER_PEER {
        let addr = fwd_a.tcp_dest(dest).expect("within per-peer TCP cap");
        addrs.push(addr);
    }
    assert_eq!(
        fwd_a.tcp_dest(dest),
        None,
        "pending tcp_dest listeners must count toward MAX_TCP_PER_PEER"
    );
    assert_eq!(addrs.len(), MAX_TCP_PER_PEER);
    // Clean up pending listeners immediately by dropping their tracking entries.
    fwd_a.st.lock().tcp_dests.clear();
}

fn start_lan_pair(tag: &str) -> (Lan, Lan, Arc<Forwarder>, Arc<Forwarder>) {
    fn quiet(_: &str) {}
    let port = crate::test_ports::claim(1);
    let game = format!("fwdtest:{tag}:{}", std::process::id());
    let mk = |name: &str| {
        Lan::start(crate::Options {
            game: game.clone(),
            identity: crate::Identity::ephemeral(name),
            discovery_port: port,
            extra_targets: Vec::new(),
            log: quiet,
            internet: None,
            public: None,
            lan_discovery: true,
            public_voice: None,
        })
        .expect("start")
    };
    let a = mk("a");
    let b = mk("b");
    let (mut ma, mut mb) = (false, false);
    assert!(
        wait_until(Duration::from_secs(10), || {
            a.tick();
            b.tick();
            ma |= a.poll().contains(&Event::PeerJoined(b.me()));
            mb |= b.poll().contains(&Event::PeerJoined(a.me()));
            ma && mb
        }),
        "engines didn't meet"
    );
    a.send(
        b.me(),
        UDP_SOCKET,
        CONTROL,
        &[0],
        crate::SendOpts::UNRELIABLE,
    );
    let mut opened = false;
    assert!(
        wait_until(Duration::from_secs(10), || {
            a.tick();
            b.tick();
            for ev in b.poll() {
                if let Event::ChanRequest { peer, socket } = ev
                    && socket == UDP_SOCKET
                {
                    b.accept(peer, &socket);
                }
            }
            for ev in a.poll() {
                if let Event::ChanOpen { socket, .. } = ev
                    && socket == UDP_SOCKET
                {
                    opened = true;
                }
            }
            opened
        }),
        "udp channel didn't open"
    );
    let mut drain = Vec::new();
    b.receive_batch_where(None, 16, |s| s == UDP_SOCKET, &mut drain);
    let fa = Forwarder::new(a.clone(), None, quiet);
    let fb = Forwarder::new(b.clone(), None, quiet);
    (a, b, fa, fb)
}

#[test]
fn udp_reactor_multiplexes_concurrent_aliases() {
    let (a, b, fa, fb) = start_lan_pair("udp_mux");
    let sb = Forwarder::address_of(b.me());

    let mut games = Vec::new();
    let mut vias = Vec::new();
    for i in 0..4u16 {
        let g = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let local = g.local_addr().unwrap().port();
        let remote = 21000 + i;
        let via = fa
            .udp_dest(SocketAddrV4::new(sb, remote), local)
            .expect("alias");
        games.push((g, remote, local));
        vias.push(via);
    }
    assert_eq!(fa.counts().1, 4);
    assert_eq!(
        fa.udp_reactor.starts.load(Ordering::Relaxed),
        1,
        "all aliases share a single reactor thread"
    );

    for seq in 0..3u8 {
        for (idx, (g, _, _)) in games.iter().enumerate() {
            g.send_to(&[idx as u8, seq], vias[idx]).unwrap();
        }
    }

    let mut received: HashSet<(u16, u16, u8, u8)> = HashSet::new();
    let mut batch = Vec::new();
    let mut last_send = Instant::now();
    let _ = wait_until(Duration::from_secs(5), || {
        a.tick();
        b.tick();
        let _ = a.poll();
        let _ = b.poll();
        batch.clear();
        b.receive_batch_where(None, 32, |s| s == UDP_SOCKET, &mut batch);
        for p in batch.drain(..) {
            if let Some((dst, src, payload)) = parse_udp_frame(&p.data)
                && payload.len() == 2
            {
                received.insert((dst, src, payload[0], payload[1]));
            }
        }
        if received.len() < 12 && last_send.elapsed() >= Duration::from_millis(250) {
            for seq in 0..3u8 {
                for (idx, (g, remote, local)) in games.iter().enumerate() {
                    if !received.contains(&(*remote, *local, idx as u8, seq)) {
                        g.send_to(&[idx as u8, seq], vias[idx]).unwrap();
                    }
                }
            }
            last_send = Instant::now();
        }
        received.len() >= 12
    });

    for (idx, (_, remote, local)) in games.iter().enumerate() {
        for seq in 0..3u8 {
            assert!(
                received.contains(&(*remote, *local, idx as u8, seq)),
                "missing datagram ({remote}, {local}, {idx}, {seq})"
            );
        }
    }

    drop(fa);
    drop(fb);
    a.shutdown();
    b.shutdown();
}

#[test]
fn udp_reactor_wakes_immediately_for_new_alias() {
    let (a, b, fa, fb) = start_lan_pair("udp_wake");
    let sb = Forwarder::address_of(b.me());

    // First alias starts the reactor and lets it settle into the 1s poll sleep.
    let g1 = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let l1 = g1.local_addr().unwrap().port();
    let _via1 = fa
        .udp_dest(SocketAddrV4::new(sb, 22001), l1)
        .expect("alias 1");
    std::thread::sleep(Duration::from_millis(80));

    // Register a second alias while the reactor is sleeping and send immediately.
    let g2 = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let l2 = g2.local_addr().unwrap().port();
    let t0 = Instant::now();
    let via2 = fa
        .udp_dest(SocketAddrV4::new(sb, 22002), l2)
        .expect("alias 2");
    g2.send_to(b"wake!", via2).unwrap();
    let mut last_send = Instant::now();

    let mut batch = Vec::new();
    let got = wait_until(Duration::from_secs(3), || {
        a.tick();
        b.tick();
        let _ = a.poll();
        let _ = b.poll();
        if last_send.elapsed() >= Duration::from_millis(250) {
            let _ = g2.send_to(b"wake!", via2);
            last_send = Instant::now();
        }
        batch.clear();
        b.receive_batch_where(None, 16, |s| s == UDP_SOCKET, &mut batch);
        batch.drain(..).any(|p| {
            matches!(
                parse_udp_frame(&p.data),
                Some((22002, src, payload)) if src == l2 && payload == b"wake!"
            )
        })
    });
    let elapsed = t0.elapsed();
    assert!(got, "new alias datagram was not forwarded");
    assert!(
        elapsed < Duration::from_millis(600),
        "reactor did not wake immediately (took {elapsed:?})"
    );
    assert_eq!(fa.udp_reactor.starts.load(Ordering::Relaxed), 1);

    drop(fa);
    drop(fb);
    a.shutdown();
    b.shutdown();
}

#[test]
fn udp_reactor_evicts_idle_aliases_and_cleans_routes() {
    fn quiet(_: &str) {}
    let lan = Lan::start(crate::Options {
        game: format!("fwdtest:udp_idle:{}", std::process::id()),
        identity: crate::Identity::ephemeral("a"),
        discovery_port: crate::test_ports::claim(1),
        extra_targets: Vec::new(),
        log: quiet,
        internet: None,
        public: None,
        lan_discovery: false,
        public_voice: None,
    })
    .expect("start");
    let f = Forwarder::new(lan.clone(), None, quiet);
    f.set_udp_idle(Duration::from_millis(80));

    let a1 = f
        .alias(PeerId([3; 16]), 27015, 30001, Ipv4Addr::new(198, 18, 0, 5))
        .expect("alias 1");
    assert_eq!(f.counts().1, 1);
    assert!(f.udp_from(a1.addr).is_some());

    assert!(
        wait_until(Duration::from_secs(3), || f.counts().1 == 0),
        "idle alias was not evicted"
    );
    assert!(a1.dead.load(Ordering::Relaxed));
    assert!(f.udp_from(a1.addr).is_none());
    {
        let routes = f.udp_routes.read();
        assert!(routes.udp.is_empty());
        assert!(routes.by_addr.is_empty());
    }
    // Reactor should exit cleanly once all aliases are gone.
    assert!(
        wait_until(Duration::from_secs(2), || {
            f.udp_reactor.state.lock().is_none()
        }),
        "idle reactor did not exit"
    );

    // Creating a new alias lazily restarts the reactor, and dropping Forwarder stops it.
    let _a2 = f
        .alias(PeerId([4; 16]), 27016, 30002, Ipv4Addr::new(198, 18, 0, 6))
        .expect("alias 2");
    assert_eq!(f.udp_reactor.starts.load(Ordering::Relaxed), 2);
    // A burst larger than WakeSocket::drain's per-call cap must drain cleanly without spinning.
    for _ in 0..300 {
        f.udp_reactor.wake();
    }
    let weak = Arc::downgrade(&f);
    let stop = f.udp_reactor.stop.clone();
    drop(f);
    assert!(
        wait_until(Duration::from_secs(3), || {
            stop.load(Ordering::Acquire) && weak.strong_count() == 0
        }),
        "dropped forwarder did not stop reactor"
    );
    lan.shutdown();
}

#[test]
fn udp_reactor_fatal_socket_error_classification() {
    assert!(!crate::fwd::udp::is_fatal_socket_error(
        &std::io::Error::from(std::io::ErrorKind::WouldBlock)
    ));
    assert!(!crate::fwd::udp::is_fatal_socket_error(
        &std::io::Error::from(std::io::ErrorKind::ConnectionReset)
    ));
    #[cfg(unix)]
    {
        assert!(crate::fwd::udp::is_fatal_socket_error(
            &std::io::Error::from_raw_os_error(libc::EBADF)
        ));
        assert!(crate::fwd::udp::is_fatal_socket_error(
            &std::io::Error::from_raw_os_error(libc::ENOTSOCK)
        ));
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Networking::WinSock::WSAENOTSOCK;
        assert!(crate::fwd::udp::is_fatal_socket_error(
            &std::io::Error::from_raw_os_error(WSAENOTSOCK)
        ));
    }
}

#[test]
fn packet_cache_skips_closed_tcp_stream() {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let _peer = l.accept().unwrap();
    let (tx, _rx) = mpsc::channel::<Vec<u8>>();
    let peer = PeerId([9; 16]);
    let socket = "peerparty-ip:t:7777:1";
    let t = Arc::new(Tcp {
        peer,
        socket: socket.into(),
        stream: s,
        opener: false,
        local_addr: None,
        out: Mutex::new(Some(tx)),
        queued: AtomicUsize::new(0),
        sent: AtomicU64::new(0),
        acked: AtomicU64::new(0),
        closed: AtomicBool::new(false),
        flow: Mutex::new(Flow {
            acked: 0,
            state: FlowState::Open,
            reading: true,
            writing: true,
            peer_done: false,
        }),
        cv: Condvar::new(),
    });
    let cache = PacketCache {
        udp: None,
        tcp: Some(t.clone()),
    };
    assert!(cache.tcp_hit(peer, socket));
    assert!(!cache.tcp_hit(peer, "peerparty-ip:t:7777:2"));
    t.kill();
    assert!(t.closed.load(Ordering::Acquire));
    assert!(t.flow.lock().state == FlowState::Closed);
    assert!(
        !cache.tcp_hit(peer, socket),
        "killed stream must not hit PacketCache"
    );
}

#[test]
fn peer_cache_fresh_hit_does_not_lock_forwarder_st() {
    fn quiet(_: &str) {}
    let lan = Lan::start(crate::Options {
        game: format!("fwdtest:peercache:{}", std::process::id()),
        identity: crate::Identity::ephemeral("a"),
        discovery_port: crate::test_ports::claim(1),
        extra_targets: Vec::new(),
        log: quiet,
        internet: None,
        public: None,
        lan_discovery: false,
        public_voice: None,
    })
    .expect("start");
    let f = Forwarder::new(lan.clone(), None, quiet);
    let peer = PeerId([0xAB; 16]);
    let stand = Forwarder::address_of(peer);
    let vlan = Forwarder::vlan_address_of(peer);
    {
        let mut cache = f.peer_cache.write();
        cache.peers = std::collections::HashMap::from([(stand, peer)]);
        cache.vlan_peers = std::collections::HashMap::from([(vlan, peer)]);
        cache.peers_at = Some(Instant::now());
    }
    // Prime a UDP alias while `st` is unlocked.
    let dest = SocketAddrV4::new(stand, 7777);
    let first = f.udp_dest(dest, 12345).expect("alias allocated");
    // Hold `Forwarder::st` exclusively: fresh-hit `peer_at` and `udp_dest` must succeed
    // via `peer_cache.read()` + `udp_routes.read()` without touching `st`.
    let _st = f.st.lock();
    assert_eq!(f.peer_at(stand), Some(peer));
    assert_eq!(f.peer_at(vlan), Some(peer));
    assert_eq!(f.udp_dest(dest, 12345), Some(first));
    drop(_st);
    drop(f);
    lan.shutdown();
}

#[test]
fn inbound_lan_beacon_response_rewrites_embedded_host_ip_to_stand_in() {
    fn quiet(_: &str) {}
    let lan = Lan::start(crate::Options {
        game: format!("fwdtest:lanbeacon:{}", std::process::id()),
        identity: crate::Identity::ephemeral("client"),
        discovery_port: crate::test_ports::claim(1),
        extra_targets: Vec::new(),
        log: quiet,
        internet: None,
        public: None,
        lan_discovery: false,
        public_voice: None,
    })
    .expect("start");
    let f = Forwarder::new(lan.clone(), None, quiet);
    let peer = PeerId([0xCD; 16]);
    let stand = Forwarder::address_of(peer);
    {
        let mut cache = f.peer_cache.write();
        cache.peers = std::collections::HashMap::from([(stand, peer)]);
        cache.peers_at = Some(Instant::now());
    }
    let client_sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind client");
    client_sock
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    let client_port = client_sock.local_addr().expect("addr").port();
    // Register the UDP alias as if the client just broadcast to the host's beacon port 14001.
    let alias_addr = f
        .udp_dest(SocketAddrV4::new(stand, 14001), client_port)
        .expect("alias");

    let mut beacon = Vec::new();
    beacon.push(10);
    beacon.push(1);
    beacon.extend_from_slice(&0x1122_3344i32.to_be_bytes());
    beacon.extend_from_slice(b"SR");
    beacon.extend_from_slice(&0x5566_7788_99AA_BBCCu64.to_be_bytes());
    for s in ["host-user-1", "Host"] {
        beacon.extend_from_slice(&(s.len() as i32).to_be_bytes());
        beacon.extend_from_slice(s.as_bytes());
    }
    beacon.extend_from_slice(&0i32.to_be_bytes());
    beacon.extend_from_slice(&3i32.to_be_bytes());
    let ip_offset = beacon.len();
    beacon.extend_from_slice(&Ipv4Addr::new(192, 168, 1, 77).octets());
    beacon.extend_from_slice(&7777i32.to_be_bytes());
    let sid = "A1B2C3D4E5F60718293A4B5C6D7E8F90";
    beacon.extend_from_slice(&(sid.len() as i32).to_be_bytes());
    beacon.extend_from_slice(sid.as_bytes());

    let mut framed = vec![0u8; 4 + beacon.len()];
    framed[0..2].copy_from_slice(&client_port.to_be_bytes());
    framed[2..4].copy_from_slice(&14001u16.to_be_bytes());
    framed[4..].copy_from_slice(&beacon);

    let mut cache = PacketCache::default();
    f.packet(
        Packet {
            peer,
            socket: UDP_SOCKET.into(),
            channel: DATA,
            data: framed,
            ordered: false,
        },
        &mut cache,
    );

    let mut recv = [0u8; 512];
    let (n, from) = client_sock
        .recv_from(&mut recv)
        .expect("recv rewritten beacon");
    assert_eq!(from, alias_addr);
    assert_eq!(n, beacon.len());
    assert_eq!(&recv[ip_offset..ip_offset + 4], &stand.octets());
    assert_eq!(&recv[ip_offset + 4..ip_offset + 8], &7777i32.to_be_bytes());
    assert_eq!(f.udp_from(from), Some(SocketAddrV4::new(stand, 14001)));

    drop(f);
    lan.shutdown();
}

#[test]
fn peer_events_invalidate_peer_cache() {
    fn quiet(_: &str) {}
    let lan = Lan::start(crate::Options {
        game: format!("fwdtest:cacheinv:{}", std::process::id()),
        identity: crate::Identity::ephemeral("client"),
        discovery_port: crate::test_ports::claim(1),
        extra_targets: Vec::new(),
        log: quiet,
        internet: None,
        public: None,
        lan_discovery: false,
        public_voice: None,
    })
    .expect("start");
    let f = Forwarder::new(lan.clone(), None, quiet);
    let peer = PeerId([0xEF; 16]);
    let stand = Forwarder::address_of(peer);
    {
        let mut cache = f.peer_cache.write();
        cache.peers = std::collections::HashMap::from([(stand, peer)]);
        cache.peers_at = Some(Instant::now());
    }
    assert_eq!(f.peer_at(stand), Some(peer));

    f.event(&Event::PeerLeft(peer));
    assert!(f.peer_cache.read().peers_at.is_none());
    assert_eq!(f.peer_at(stand), None);

    f.peer_cache.write().peers_at = Some(Instant::now());
    f.event(&Event::PeerJoined(peer));
    assert!(f.peer_cache.read().peers_at.is_none());

    drop(f);
    lan.shutdown();
}
