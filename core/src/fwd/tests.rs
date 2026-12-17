use super::*;

/// Dropping the last handle to a forwarder whose pump runs drops it (and the `Lan`
/// it holds), and the pump thread ends.
#[test]
fn a_dropped_forwarder_stops_its_pump() {
    fn quiet(_: &str) {}
    let lan = Lan::start(crate::Options {
        game: format!("fwdtest:drop:{}", std::process::id()),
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
    f.ensure_pump();
    let (weak, pump) = (Arc::downgrade(&f), f.pump.clone());
    // The pump is running: it has taken the forwarder in hand at least once.
    std::thread::sleep(Duration::from_millis(50));
    assert!(!pump.done.load(Ordering::Acquire));
    drop(f);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pump.done.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "the pump still runs");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        pump.stop.load(Ordering::Acquire),
        "dropped, which tells the pump to stop"
    );
    assert_eq!(weak.strong_count(), 0, "nothing holds the forwarder");
    lan.shutdown();
}

/// The socket tables name this process's own listeners and sockets.
#[cfg(any(windows, target_os = "linux"))]
#[test]
fn reads_this_processes_open_ports() {
    let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let (t, u) = (
        tcp.local_addr().unwrap().port(),
        udp.local_addr().unwrap().port(),
    );
    let owned = Owned::read();
    let local = Some(Port {
        ip: Ipv4Addr::LOCALHOST,
        loopback4: true,
        loopback6: false,
        v4: true,
        v6: false,
    });
    assert_eq!(owned.get(Proto::Tcp, t), local);
    assert_eq!(owned.get(Proto::Udp, u), local);
    assert!(!owned.all);
}

/// Which of the game's ports are kept to this PC: a socket on loopback alone makes
/// it so for its address family; "any", a LAN address and IPv6 "any" don't, and
/// `[::1]` is only tried when the game has an IPv6 socket there. (Which rows are this
/// process's is `sys`'s: its tests.)
#[test]
fn loopback_only_ports_are_told_from_the_tables() {
    let any6 = Ipv6Addr::UNSPECIFIED;
    let mapped = Ipv4Addr::LOCALHOST.to_ipv6_mapped();
    let v4 = |ip: [u8; 4], port: u16| SocketAddr::from((ip, port));
    let v6 = |ip: Ipv6Addr, port: u16| SocketAddr::from((ip, port));
    for tcp in [true, false] {
        let proto = if tcp { Proto::Tcp } else { Proto::Udp };
        let socks = [
            v4([127, 0, 0, 1], 1000),
            v4([0, 0, 0, 0], 1001),
            v4([10, 1, 2, 3], 1002),
            v4([0, 0, 0, 0], 1005),
            v4([127, 0, 0, 1], 1005),
            v4([127, 9, 9, 9], 1007),
            v6(Ipv6Addr::LOCALHOST, 1001),
            v6(any6, 1004),
            v6(mapped, 1006),
            v6(any6, 1002),
        ];
        let mut owned = Owned::default();
        owned.add(proto, &socks.map(Row::of));
        let get = |port| owned.get(proto, port);
        let lo = Ipv4Addr::LOCALHOST;
        let (v4lo, v6lo) = (IpAddr::V4(lo), IpAddr::V6(Ipv6Addr::LOCALHOST));
        let port = |ip, loopback4, loopback6, v4, v6| {
            Some(Port {
                ip,
                loopback4,
                loopback6,
                v4,
                v6,
            })
        };
        assert_eq!(get(1000), port(lo, true, false, true, false));
        assert_eq!(
            get(1001),
            port(lo, false, true, true, true),
            "IPv4 any, IPv6 loopback"
        );
        assert_eq!(
            get(1002),
            port(Ipv4Addr::new(10, 1, 2, 3), false, false, true, true)
        );
        assert_eq!(get(1003), None, "not the game's");
        assert_eq!(get(1004), port(lo, false, false, false, true));
        assert_eq!(
            get(1005),
            port(lo, true, false, true, false),
            "loopback beside any"
        );
        assert_eq!(
            get(1006).map(|p| p.kept_local()),
            Some(true),
            "IPv4-mapped loopback"
        );
        assert_eq!(
            get(1007).map(|p| p.kept_local()),
            Some(true),
            "all of 127/8"
        );
        let p = |n| get(n).unwrap();
        assert!(
            p(1000).kept_local()
                && !p(1001).kept_local()
                && !p(1002).kept_local()
                && !p(1004).kept_local()
        );
        // A friend gets everything the game has; a stranger only what isn't kept.
        assert_eq!(
            p(1000).connect_to(false),
            vec![v4lo],
            "no [::1] the game doesn't have"
        );
        assert_eq!(p(1000).connect_to(true), Vec::<IpAddr>::new());
        assert_eq!(p(1001).connect_to(false), vec![v4lo, v6lo]);
        assert_eq!(
            p(1001).connect_to(true),
            vec![v4lo],
            "not on to the IPv6 loopback socket"
        );
        assert_eq!(p(1004).connect_to(true), vec![v6lo]);
        assert_eq!(p(1005).connect_to(true), Vec::<IpAddr>::new());
    }
}

#[test]
fn tcp_receive_queue_is_bounded() {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let _peer = l.accept().unwrap();
    let (tx, _rx) = mpsc::channel::<Vec<u8>>();
    let t = Tcp {
        peer: PeerId([1; 16]),
        socket: "peerparty-ip:t:7777:1".into(),
        stream: s,
        opener: false,
        local_addr: None,
        out: Mutex::new(Some(tx)),
        queued: AtomicUsize::new(0),
        acked: AtomicU64::new(0),
        closed: AtomicBool::new(false),
        flow: Mutex::new(Flow {
            sent: 0,
            acked: 0,
            state: FlowState::Open,
            reading: true,
            writing: true,
            peer_done: false,
        }),
        cv: Condvar::new(),
    };
    let chunk = 64 << 10;
    let mut accepted = 0usize;
    while t.enqueue(vec![0u8; chunk]) {
        accepted += chunk;
        assert!(accepted <= RECV_QUEUE_MAX, "exceeded cap without cutting");
    }
    assert!(t.flow.lock().state == FlowState::Closed);
    assert!(t.queued.load(Ordering::Relaxed) <= RECV_QUEUE_MAX);
}

#[test]
fn excluded_broadcast_filters_infrastructure_ports() {
    let b = Ipv4Addr::BROADCAST;
    assert!(is_excluded_broadcast(SocketAddrV4::new(b, 0)));
    assert!(is_excluded_broadcast(SocketAddrV4::new(
        b,
        crate::mesh::DISCOVERY_PORT
    )));
    assert!(is_excluded_broadcast(SocketAddrV4::new(
        Ipv4Addr::new(239, 255, 255, 250),
        1900
    )));
    assert!(is_excluded_broadcast(SocketAddrV4::new(
        Ipv4Addr::new(224, 0, 0, 251),
        5353
    )));
    assert!(is_excluded_broadcast(SocketAddrV4::new(
        Ipv4Addr::new(224, 0, 0, 252),
        5355
    )));
    assert!(is_excluded_broadcast(SocketAddrV4::new(b, 137)));
    assert!(is_excluded_broadcast(SocketAddrV4::new(b, 138)));
    assert!(!is_excluded_broadcast(SocketAddrV4::new(b, 27015)));
    assert!(!is_excluded_broadcast(SocketAddrV4::new(
        Ipv4Addr::new(239, 1, 2, 3),
        7777
    )));
}

#[test]
fn port_udp_target_uses_ipv6_loopback_when_ipv6_only() {
    let v4_only = Port {
        ip: Ipv4Addr::new(192, 168, 1, 5),
        loopback4: false,
        loopback6: false,
        v4: true,
        v6: false,
    };
    assert_eq!(
        v4_only.udp_target(),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5))
    );
    let v6_only = Port {
        ip: Ipv4Addr::LOCALHOST,
        loopback4: false,
        loopback6: false,
        v4: false,
        v6: true,
    };
    assert_eq!(v6_only.udp_target(), IpAddr::V6(Ipv6Addr::LOCALHOST));
}

#[test]
fn vlan_backing_sockets_are_network_exposed_while_slot_loopbacks_stay_private() {
    let mut owned = Owned::default();
    let rows = [
        // Virtual LAN backing address (originally 0.0.0.0:7777) -> network-exposed.
        Row::of(SocketAddr::from(([127, 100, 0, 1], 7777))),
        Row::of(SocketAddr::from(([127, 100, 0, 16], 7778))),
        // Genuine loopback & slot-namespaced loopback bridge -> private to this PC.
        Row::of(SocketAddr::from(([127, 0, 0, 1], 8080))),
        Row::of(SocketAddr::from(([127, 19, 1, 2], 8081))),
        Row::of(SocketAddr::from(([127, 100, 0, 17], 8082))),
        Row::of(SocketAddr::from(([127, 80, 1, 2], 443))),
    ];
    owned.add(Proto::Udp, &rows);
    owned.add(Proto::Tcp, &rows);
    for proto in [Proto::Udp, Proto::Tcp] {
        let p7777 = owned.get(proto, 7777).unwrap();
        assert!(
            !p7777.kept_local(),
            "vlan backing slot 0 is reachable by public peers"
        );
        assert_eq!(
            p7777.connect_to(true),
            vec![IpAddr::V4(Ipv4Addr::new(127, 100, 0, 1))]
        );
        let p7778 = owned.get(proto, 7778).unwrap();
        assert!(
            !p7778.kept_local(),
            "vlan backing slot 15 is reachable by public peers"
        );
        for private_port in [8080, 8081, 8082, 443] {
            let p = owned.get(proto, private_port).unwrap();
            assert!(p.kept_local(), "port {private_port} stays loopback-only");
            assert!(
                p.connect_to(true).is_empty(),
                "public peers blocked from port {private_port}"
            );
        }
    }
}

#[test]
fn parse_udp_frame_validates_bounds_and_ports() {
    assert_eq!(parse_udp_frame(&[]), None);
    assert_eq!(parse_udp_frame(&[0, 1, 2]), None);
    assert_eq!(
        parse_udp_frame(&[0, 0, 0x1e, 0x61, 1]),
        None,
        "zero dst port rejected"
    );
    let mut stack = [0u8; 64];
    let framed = frame_udp_into(7777, 12345, b"hello", &mut stack).unwrap();
    assert_eq!(parse_udp_frame(framed), Some((7777, 12345, &b"hello"[..])));
    let mut short = [0u8; 8];
    assert_eq!(
        frame_udp_into(7777, 12345, b"hello", &mut short),
        None,
        "short buffer rejected"
    );
    let oversized = vec![0x1e; 4 + MAX_UDP_PAYLOAD + 1];
    assert_eq!(parse_udp_frame(&oversized), None);
}

#[test]
fn ack_frame_encodes_tag_and_big_endian_count() {
    assert_eq!(ack_frame(0), [ACK, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(ack_frame(ACK_EVERY), [ACK, 0, 0, 0, 0, 0, 1, 0, 0]);
    assert_eq!(
        ack_frame(0x0102_0304_0506_0708),
        [ACK, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]
    );
}

struct CountingWriter {
    out: Vec<u8>,
    writes: usize,
    vectored_calls: usize,
    max_per_write: Option<usize>,
    fail_after: Option<usize>,
}

impl CountingWriter {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            writes: 0,
            vectored_calls: 0,
            max_per_write: None,
            fail_after: None,
        }
    }
}

impl Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.fail_after.is_some_and(|n| self.writes >= n) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "closed",
            ));
        }
        self.writes += 1;
        let n = self
            .max_per_write
            .map_or(buf.len(), |cap| cap.min(buf.len()));
        self.out.extend_from_slice(&buf[..n]);
        Ok(n)
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> std::io::Result<usize> {
        if self.fail_after.is_some_and(|n| self.writes >= n) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "closed",
            ));
        }
        self.writes += 1;
        self.vectored_calls += 1;
        let mut budget = self.max_per_write.unwrap_or(usize::MAX);
        let mut total = 0usize;
        for b in bufs {
            if budget == 0 {
                break;
            }
            let take = b.len().min(budget);
            self.out.extend_from_slice(&b[..take]);
            total += take;
            budget -= take;
        }
        Ok(total)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn tcp_writer_batches_vectored_writes_and_handles_eof_sentinel() {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let chunks = [
        b"alpha-".to_vec(),
        b"bravo-".to_vec(),
        b"charlie-".to_vec(),
        b"delta".to_vec(),
    ];
    let total: usize = chunks.iter().map(Vec::len).sum();
    let queued = AtomicUsize::new(total);
    for c in chunks {
        tx.send(c).unwrap();
    }
    // Empty Vec is the EOF sentinel right after queued data chunks.
    tx.send(Vec::new()).unwrap();

    let mut w = CountingWriter::new();
    let mut acks = Vec::new();
    let outcome = run_tcp_writer(&mut w, &rx, &queued, |m| acks.push(m));
    assert_eq!(outcome, TcpWriteOutcome::Eof);
    assert_eq!(w.out, b"alpha-bravo-charlie-delta");
    assert_eq!(
        w.writes, 1,
        "all 4 chunks coalesced into one vectored write"
    );
    assert_eq!(w.vectored_calls, 1);
    assert_eq!(queued.load(Ordering::Relaxed), 0);
    assert!(acks.is_empty());

    // Partial vectored writes across IoSlice boundaries must preserve every byte.
    let (tx2, rx2) = mpsc::channel::<Vec<u8>>();
    let c1 = b"0123456789".to_vec();
    let c2 = b"abcdefghij".to_vec();
    let c3 = b"KLMNOPQRST".to_vec();
    let queued2 = AtomicUsize::new(c1.len() + c2.len() + c3.len());
    tx2.send(c1).unwrap();
    tx2.send(c2).unwrap();
    tx2.send(c3).unwrap();
    tx2.send(Vec::new()).unwrap();

    let mut w2 = CountingWriter::new();
    w2.max_per_write = Some(7);
    let outcome2 = run_tcp_writer(&mut w2, &rx2, &queued2, |_| {});
    assert_eq!(outcome2, TcpWriteOutcome::Eof);
    assert_eq!(w2.out, b"0123456789abcdefghijKLMNOPQRST");
    assert_eq!(queued2.load(Ordering::Relaxed), 0);
}

#[test]
fn tcp_writer_emits_stack_acks_and_accounts_queued_on_error() {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let part = 32 << 10;
    let queued = AtomicUsize::new(part * 3);
    for b in [1u8, 2, 3] {
        tx.send(vec![b; part]).unwrap();
    }
    drop(tx);

    let mut w = CountingWriter::new();
    let mut acks = Vec::new();
    let outcome = run_tcp_writer(&mut w, &rx, &queued, |m| acks.push(m));
    assert_eq!(outcome, TcpWriteOutcome::Disconnected);
    assert_eq!(w.out.len(), part * 3);
    assert_eq!(w.writes, 1);
    assert_eq!(queued.load(Ordering::Relaxed), 0);
    assert_eq!(acks, vec![ack_frame((part * 3) as u64)]);

    // Write error must still subtract all dequeued batch bytes from `queued`.
    let (tx_err, rx_err) = mpsc::channel::<Vec<u8>>();
    let queued_err = AtomicUsize::new(30);
    tx_err.send(vec![0u8; 10]).unwrap();
    tx_err.send(vec![0u8; 20]).unwrap();
    let mut w_err = CountingWriter::new();
    w_err.fail_after = Some(0);
    let outcome_err = run_tcp_writer(&mut w_err, &rx_err, &queued_err, |_| {});
    assert_eq!(outcome_err, TcpWriteOutcome::WriteErr);
    assert_eq!(queued_err.load(Ordering::Relaxed), 0);
}

#[test]
fn tcp_key_borrows_without_string_allocation() {
    let p = PeerId([7; 16]);
    let mut set: HashSet<(PeerId, String)> = HashSet::new();
    set.insert((p, "peerparty-ip:t:7777:1".into()));
    assert!(set.contains(tcp_key(&(p, "peerparty-ip:t:7777:1"))));
    assert!(!set.contains(tcp_key(&(p, "peerparty-ip:t:7777:2"))));
    assert!(set.remove(tcp_key(&(p, "peerparty-ip:t:7777:1"))));
    assert!(set.is_empty());
}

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
    let deadline = Instant::now() + Duration::from_secs(2);
    while got.len() < 6 && Instant::now() < deadline {
        if !drain_udp_alias(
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
        ) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let expected: Vec<Vec<u8>> = (0..6u8).map(|i| vec![b'g', i]).collect();
    assert_eq!(got, expected);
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
    let deadline = Instant::now() + Duration::from_secs(10);
    while !(ma && mb) {
        assert!(Instant::now() < deadline, "engines didn't meet");
        a.tick();
        b.tick();
        ma |= a.poll().contains(&Event::PeerJoined(b.me()));
        mb |= b.poll().contains(&Event::PeerJoined(a.me()));
        std::thread::sleep(Duration::from_millis(5));
    }
    a.send(b.me(), UDP_SOCKET, CONTROL, &[0], false, true, true);
    let mut opened = false;
    while !opened {
        assert!(Instant::now() < deadline, "udp channel didn't open");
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
        std::thread::sleep(Duration::from_millis(5));
    }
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
    let deadline = Instant::now() + Duration::from_secs(5);
    while received.len() < 12 && Instant::now() < deadline {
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
        std::thread::sleep(Duration::from_millis(2));
    }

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

    let mut got = false;
    let mut batch = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !got && Instant::now() < deadline {
        a.tick();
        b.tick();
        let _ = a.poll();
        let _ = b.poll();
        batch.clear();
        b.receive_batch_where(None, 16, |s| s == UDP_SOCKET, &mut batch);
        for p in batch.drain(..) {
            if let Some((22002, src, payload)) = parse_udp_frame(&p.data)
                && src == l2
                && payload == b"wake!"
            {
                got = true;
                break;
            }
        }
        if !got {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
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

    let deadline = Instant::now() + Duration::from_secs(3);
    while f.counts().1 > 0 {
        assert!(Instant::now() < deadline, "idle alias was not evicted");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(a1.dead.load(Ordering::Relaxed));
    assert!(f.udp_from(a1.addr).is_none());
    {
        let routes = f.udp_routes.read();
        assert!(routes.udp.is_empty());
        assert!(routes.by_addr.is_empty());
    }
    // Reactor should exit cleanly once all aliases are gone.
    let deadline = Instant::now() + Duration::from_secs(2);
    while f.udp_reactor.state.lock().is_some() {
        assert!(Instant::now() < deadline, "idle reactor did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }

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
    let deadline = Instant::now() + Duration::from_secs(3);
    while !stop.load(Ordering::Acquire) || weak.strong_count() != 0 {
        assert!(
            Instant::now() < deadline,
            "dropped forwarder did not stop reactor"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    lan.shutdown();
}

#[test]
fn udp_reactor_fatal_socket_error_classification() {
    assert!(!super::udp::is_fatal_socket_error(&std::io::Error::from(
        std::io::ErrorKind::WouldBlock
    )));
    assert!(!super::udp::is_fatal_socket_error(&std::io::Error::from(
        std::io::ErrorKind::ConnectionReset
    )));
    #[cfg(unix)]
    {
        assert!(super::udp::is_fatal_socket_error(
            &std::io::Error::from_raw_os_error(libc::EBADF)
        ));
        assert!(super::udp::is_fatal_socket_error(
            &std::io::Error::from_raw_os_error(libc::ENOTSOCK)
        ));
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Networking::WinSock::WSAENOTSOCK;
        assert!(super::udp::is_fatal_socket_error(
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
        acked: AtomicU64::new(0),
        closed: AtomicBool::new(false),
        flow: Mutex::new(Flow {
            sent: 0,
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
        cache.peers = vec![(stand, peer)];
        cache.vlan_peers = vec![(vlan, peer)];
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
        cache.peers = vec![(stand, peer)];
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
        cache.peers = vec![(stand, peer)];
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
