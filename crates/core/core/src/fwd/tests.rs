use super::*;

#[path = "tests_udp.rs"]
mod udp_tests;

pub(super) fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !check() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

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
    assert!(
        wait_until(Duration::from_secs(5), || {
            pump.done.load(Ordering::Acquire)
        }),
        "the pump still runs"
    );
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
fn normalize_addr_maps_ipv4_mapped_ipv6_to_v4() {
    let mapped_lo = SocketAddr::new(IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()), 55435);
    assert_eq!(
        normalize_addr(mapped_lo),
        SocketAddr::from((Ipv4Addr::LOCALHOST, 55435))
    );
    let native_v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 55435);
    assert_eq!(normalize_addr(native_v6), native_v6);
    let v4 = SocketAddr::from((Ipv4Addr::new(192, 168, 1, 5), 7777));
    assert_eq!(normalize_addr(v4), v4);
}

#[test]
fn listening_ports_filters_own_infra_loopback_and_ephemeral_udp() {
    let _held_tcp = crate::own::tcp(31001);
    let _held_udp = crate::own::udp(31002);
    let mut owned = Owned::default();
    let any4 = |port: u16| Row::of(SocketAddr::from(([0, 0, 0, 0], port)));
    let any6 = |port: u16| Row::of(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port));
    let lo4 = |port: u16| Row::of(SocketAddr::from(([127, 0, 0, 1], port)));

    owned.add(
        Proto::Tcp,
        &[
            any4(55435),
            any6(55435),
            any4(27015),
            any4(31001), // own held TCP port -> excluded
            any4(5353),  // infra port -> excluded
            lo4(12345),  // loopback-only -> excluded when requested
        ],
    );
    owned.add(
        Proto::Udp,
        &[
            any4(55435), // high port, but TCP also listens here -> kept
            any6(55435),
            any4(51000), // ephemeral UDP without TCP listener -> excluded
            any4(7777),
            any4(31002), // own held UDP port -> excluded
            any4(1900),  // SSDP -> excluded
            any4(5355),  // LLMNR -> excluded
            lo4(9999),   // loopback-only -> excluded when requested
        ],
    );

    assert_eq!(
        owned.listening_ports_from(true),
        vec![(true, 27015), (true, 55435), (false, 7777), (false, 55435)]
    );
    assert_eq!(
        owned.listening_ports_from(false),
        vec![
            (true, 12345),
            (true, 27015),
            (true, 55435),
            (false, 7777),
            (false, 9999),
            (false, 55435),
        ]
    );

    // Unreadable socket tables yield an empty list and fail closed for public peers
    // while remaining usable on loopback for Room/LAN peers.
    let unreadable = Owned {
        ports: HashMap::new(),
        all: true,
    };
    assert!(unreadable.listening_ports_from(true).is_empty());
    let fallback = unreadable.get(Proto::Tcp, 7777).expect("fallback port");
    assert!(fallback.kept_local());
    assert!(fallback.connect_to(true).is_empty());
    assert_eq!(
        fallback.connect_to(false),
        vec![
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ]
    );

    // Cap at MAX_LISTENING_PORTS (8), keeping TCP listeners ahead of UDP.
    let mut many = Owned::default();
    for p in 20000..20012 {
        many.add(Proto::Udp, &[any4(p)]);
    }
    many.add(Proto::Tcp, &[any4(55435)]);
    let capped = many.listening_ports_from(true);
    assert_eq!(capped.len(), MAX_LISTENING_PORTS);
    assert_eq!(capped.first(), Some(&(true, 55435)));
}

#[test]
fn off_primary_subnet_lan_peers_get_broadcast_relay() {
    let primary = Some((
        Ipv4Addr::new(192, 168, 0, 101),
        Ipv4Addr::new(255, 255, 255, 0),
    ));
    let same_subnet = Some(IpAddr::V4(Ipv4Addr::new(192, 168, 0, 50)));
    let off_subnet = Some(IpAddr::V4(Ipv4Addr::new(192, 168, 218, 11)));
    let mapped_same = Some(IpAddr::V6(Ipv4Addr::new(192, 168, 0, 50).to_ipv6_mapped()));
    let mapped_off = Some(IpAddr::V6(
        Ipv4Addr::new(192, 168, 218, 11).to_ipv6_mapped(),
    ));
    let loopback = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let unspec = Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED));

    // Same-subnet LAN peer is already reached by OS 255.255.255.255 broadcast.
    assert!(!should_relay_peer(
        false,
        same_subnet,
        false,
        false,
        primary
    ));
    assert!(!should_relay_peer(
        false,
        mapped_same,
        false,
        false,
        primary
    ));

    // Off-primary-subnet LAN peer (secondary NIC / VPN / virtual LAN) needs relay.
    assert!(should_relay_peer(false, off_subnet, false, false, primary));
    assert!(should_relay_peer(false, mapped_off, false, false, primary));

    // Loopback, unspecified, missing peer IP, or unknown primary route do not relay when vlan is off.
    assert!(!should_relay_peer(false, loopback, false, false, primary));
    assert!(!should_relay_peer(false, unspec, false, false, primary));
    assert!(!should_relay_peer(false, None, false, false, primary));
    assert!(!should_relay_peer(false, off_subnet, false, false, None));

    // Local virtual LAN slots never relay even if off-subnet.
    assert!(!should_relay_peer(false, off_subnet, true, false, primary));
    assert!(!should_relay_peer(false, off_subnet, true, true, primary));

    // Internet peers always relay; vlan mode relays non-local peers including same-subnet.
    assert!(should_relay_peer(true, same_subnet, false, false, primary));
    assert!(should_relay_peer(false, same_subnet, false, true, primary));

    // Subnet mask is respected (same /16 vs different /24).
    let primary_16 = Some((Ipv4Addr::new(10, 10, 1, 5), Ipv4Addr::new(255, 255, 0, 0)));
    let peer_10_10 = Some(IpAddr::V4(Ipv4Addr::new(10, 10, 2, 5)));
    assert!(!should_relay_peer(
        false, peer_10_10, false, false, primary_16
    ));
    let primary_24 = Some((Ipv4Addr::new(10, 10, 1, 5), Ipv4Addr::new(255, 255, 255, 0)));
    assert!(should_relay_peer(
        false, peer_10_10, false, false, primary_24
    ));
}

#[test]
fn loopback_lan_peer_does_not_set_has_relay_peers_without_vlan() {
    fn quiet(_: &str) {}
    let port = crate::test_ports::claim(1);
    let game = format!("fwdtest:relayflag:{}", std::process::id());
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
    let fa = Forwarder::new(a.clone(), None, quiet);
    {
        let mut st = fa.st.lock();
        st.primary_net = Some((
            Ipv4Addr::new(192, 168, 0, 101),
            Ipv4Addr::new(255, 255, 255, 0),
        ));
        st.primary_net_at = Some(Instant::now());
    }
    fa.refresh_relay_flags();
    assert!(
        !fa.has_relay_peers(),
        "loopback LAN peer must not trigger broadcast relay when vlan is off"
    );
    drop(fa);
    a.shutdown();
    b.shutdown();
}

#[test]
fn vlan_overlap_detection_matches_rfc1918_conflicts_only() {
    let net = |ip: [u8; 4], mask: [u8; 4]| (ip, mask);
    // Unrelated LAN / loopback / backing / unspecified addresses must not trigger fallback.
    assert!(!ipv4_networks_overlap_vlan(&[]));
    assert!(!ipv4_networks_overlap_vlan(&[
        net([192, 168, 1, 10], [255, 255, 255, 0]),
        net([10, 0, 0, 5], [255, 255, 255, 0]),
        net([10, 1, 0, 5], [255, 255, 0, 0]),
        net([10, 239, 255, 1], [255, 255, 255, 0]),
        net([172, 16, 0, 5], [255, 240, 0, 0]),
        net([127, 0, 0, 1], [255, 0, 0, 0]),
        net([127, 100, 0, 1], [255, 255, 255, 255]),
        net([0, 0, 0, 0], [0, 0, 0, 0]),
        net([192, 168, 1, 1], [0, 0, 0, 0]),
    ]));
    // Direct subnet inside 10.240.0.0/12 overlaps.
    assert!(ipv4_networks_overlap_vlan(&[net(
        [10, 240, 0, 1],
        [255, 255, 255, 0]
    )]));
    assert!(ipv4_networks_overlap_vlan(&[net(
        [10, 241, 5, 2],
        [255, 255, 255, 0]
    )]));
    assert!(ipv4_networks_overlap_vlan(&[net(
        [10, 255, 255, 1],
        [255, 255, 255, 0]
    )]));
    // Supernet covering 10.240.0.0/12 (e.g. corporate 10.0.0.0/8 VPN) overlaps.
    assert!(ipv4_networks_overlap_vlan(&[net(
        [10, 0, 0, 5],
        [255, 0, 0, 0]
    )]));
    // Zero netmask falls back to checking membership in 10.240.0.0/12.
    assert!(ipv4_networks_overlap_vlan(&[net(
        [10, 241, 0, 1],
        [0, 0, 0, 0]
    )]));
}

#[test]
fn rfc1918_stand_in_mode_is_separate_from_vlan_mode_and_fallback_avoids_hijack() {
    fn quiet(_: &str) {}
    let lan = Lan::start(crate::Options {
        game: format!("fwdtest:rfc1918:{}", std::process::id()),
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
    let peer = PeerId([0x77; 16]);
    let stand = Forwarder::address_of(peer);
    let vlan = Forwarder::vlan_address_of(peer);
    assert!(is_stand_in(stand));
    assert!(is_vlan_ip(vlan));
    {
        let mut cache = f.peer_cache.write();
        cache.peers = std::collections::HashMap::from([(stand, peer)]);
        cache.vlan_peers = std::collections::HashMap::from([(vlan, peer)]);
        cache.peers_at = Some(Instant::now());
    }

    // 1. Default RFC 1918 stand-in mode with vlan_mode off: displays and routes 10.240/12
    // AND keeps 198.18/15 routable, without turning on multi-instance vlan_mode.
    f.set_vlan_mode(false);
    f.set_rfc1918_stand_in(true);
    assert!(!f.vlan_mode());
    assert!(f.rfc1918_stand_in());
    assert!(f.routes_vlan_ip());
    assert_eq!(f.display_address_of(peer), vlan);
    assert!(f.is_routable_ip(stand));
    assert!(f.is_routable_ip(vlan));
    assert_eq!(f.peer_at(stand), Some(peer));
    assert_eq!(f.peer_at(vlan), Some(peer));
    assert!(f.udp_dest(SocketAddrV4::new(vlan, 7777), 12345).is_some());
    assert!(f.udp_dest(SocketAddrV4::new(stand, 7777), 12346).is_some());

    // 2. Fallback mode (local adapter overlaps 10.240/12, vlan_mode off): displays 198.18/15
    // and does NOT hijack 10.240/12 traffic.
    f.set_rfc1918_stand_in(false);
    assert!(!f.vlan_mode());
    assert!(!f.rfc1918_stand_in());
    assert!(!f.routes_vlan_ip());
    assert_eq!(f.display_address_of(peer), stand);
    assert!(f.is_routable_ip(stand));
    assert!(!f.is_routable_ip(vlan));
    assert_eq!(f.peer_at(stand), Some(peer));
    assert_eq!(f.peer_at(vlan), None);
    assert!(f.udp_dest(SocketAddrV4::new(vlan, 7777), 12347).is_none());
    assert!(f.udp_dest(SocketAddrV4::new(stand, 7777), 12348).is_some());

    // 3. Explicit vlan_mode overrides fallback: displays and routes 10.240/12 again.
    f.set_vlan_mode(true);
    assert!(f.vlan_mode());
    assert!(!f.rfc1918_stand_in());
    assert!(f.routes_vlan_ip());
    assert_eq!(f.display_address_of(peer), vlan);
    assert!(f.is_routable_ip(stand));
    assert!(f.is_routable_ip(vlan));
    assert_eq!(f.peer_at(vlan), Some(peer));
    assert_eq!(f.peer_at(stand), Some(peer));

    drop(f);
    lan.shutdown();
}
