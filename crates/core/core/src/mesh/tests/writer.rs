//! Writer and datagram fast-path tests split out from `mesh::tests`.

use super::*;

struct CountingWriter {
    out: Vec<u8>,
    writes: usize,
    fail_after: Option<usize>,
}

impl CountingWriter {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            writes: 0,
            fail_after: None,
        }
    }
}

impl Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.fail_after.is_some_and(|n| self.writes >= n) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
        }
        self.writes += 1;
        self.out.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        if self.fail_after.is_some_and(|n| self.writes >= n) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
        }
        self.writes += 1;
        let mut n = 0;
        for b in bufs {
            self.out.extend_from_slice(b);
            n += b.len();
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn writer_coalesces_queued_frames_and_preserves_order_and_boundaries() {
    let (tx, rx) = mpsc::channel::<WireFrame>();
    let queued = AtomicUsize::new(0);
    let frames: Vec<Vec<u8>> = (0..20)
        .map(|i| {
            Msg::ChanData {
                socket: "udp".into(),
                channel: i as u8,
                reliable: true,
                data: vec![i as u8; 32],
            }
            .encode()
        })
        .collect();
    for f in &frames {
        queued.fetch_add(f.len(), Ordering::Relaxed);
        tx.send(WireFrame::Owned(f.clone())).unwrap();
    }
    drop(tx);

    let mut w = CountingWriter::new();
    assert!(run_writer(&mut w, rx, &queued));
    assert_eq!(queued.load(Ordering::Relaxed), 0);
    assert_eq!(
        w.writes, 1,
        "20 small queued frames should coalesce into 1 write"
    );

    let mut r = &w.out[..];
    for expected in &frames {
        assert_eq!(&read_frame_max(&mut r, MAX_FRAME).unwrap(), expected);
    }
    assert!(r.is_empty());
}

#[test]
fn writer_respects_batch_cap_and_handles_oversized_frames_in_order() {
    let (tx, rx) = mpsc::channel::<WireFrame>();
    let queued = AtomicUsize::new(0);
    // Mix small frames, a burst exceeding WRITE_BATCH_MAX, an oversized frame, and trailing small frames.
    let mut frames = Vec::new();
    for i in 0..80u8 {
        frames.push(vec![i; 1000]);
    }
    frames.push(vec![0xAA; WRITE_BATCH_MAX + 512]);
    for i in 0..5u8 {
        frames.push(vec![0xF0 + i; 200]);
    }
    for f in &frames {
        queued.fetch_add(f.len(), Ordering::Relaxed);
        tx.send(WireFrame::Owned(f.clone())).unwrap();
    }
    drop(tx);

    let mut w = CountingWriter::new();
    assert!(run_writer(&mut w, rx, &queued));
    assert_eq!(queued.load(Ordering::Relaxed), 0);
    // 80*1004 = 80320 bytes -> 2 batches, plus 1 oversized write, plus 1 batch for the 5 trailing frames = 4 writes.
    assert_eq!(w.writes, 4, "expected 4 writes, got {}", w.writes);

    let mut r = &w.out[..];
    for expected in &frames {
        assert_eq!(&read_frame_max(&mut r, MAX_FRAME).unwrap(), expected);
    }
    assert!(r.is_empty());
}

#[test]
fn writer_reports_write_errors_and_accounts_for_pending() {
    let (tx, rx) = mpsc::channel::<WireFrame>();
    let queued = AtomicUsize::new(0);
    // Queue enough frames to leave a `pending` frame when the first batch fails.
    for i in 0..70u8 {
        let f = vec![i; 1000];
        queued.fetch_add(f.len(), Ordering::Relaxed);
        tx.send(WireFrame::Owned(f)).unwrap();
    }
    let mut w = CountingWriter {
        out: Vec::new(),
        writes: 0,
        fail_after: Some(0),
    };
    assert!(!run_writer(&mut w, rx, &queued));
    // Every frame popped into the failed batch (plus any pending frame) was subtracted.
    assert!(queued.load(Ordering::Relaxed) < 70 * 1000);
}

#[test]
fn writer_drains_cleanly_on_bye_and_retire() {
    // Bye: queued messages + Msg::Bye are all delivered before stream shutdown.
    let (a, mut b) = tcp_pair();
    let mut writer = a.try_clone().unwrap();
    let (tx, rx) = mpsc::channel::<WireFrame>();
    let queued = Arc::new(AtomicUsize::new(0));
    let ending = Arc::new(AtomicBool::new(false));
    let conn = Arc::new(Conn {
        peer: PeerId::random(),
        initiator: PeerId::random(),
        addr: a.peer_addr().unwrap(),
        key: [0; 32],
        nonces: ([0; 16], [0; 16]),
        tx: Mutex::new(Some(tx)),
        stream: TransportHandle::Tcp(a),
        local: PeerId::random(),
        data: Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap()),
        dgram_tx: None,
        udp: Mutex::new(None),
        udp_v4: AtomicU64::new(0),
        udp_said: None,
        udp_ok: AtomicBool::new(false),
        pings: AtomicU32::new(0),
        retired: AtomicBool::new(false),
        since: Instant::now(),
        epoch: 1,
        seq: AtomicU32::new(0),
        seq_in: Mutex::new(PeerSeq::default()),
        peer_seq: AtomicBool::new(false),
        dgram_drops: AtomicU64::new(0),
        queued: queued.clone(),
        overflowed: AtomicBool::new(false),
        ending: ending.clone(),
        scrub: std::sync::OnceLock::new(),
        is_public: AtomicBool::new(false),
    });
    assert!(conn.send_numbered(1, &Msg::Leave { lobby: "l1".into() }));
    assert!(conn.send_numbered(2, &Msg::Leave { lobby: "l2".into() }));
    conn.bye();

    assert!(run_writer(&mut writer, rx, &queued));
    assert_eq!(queued.load(Ordering::Relaxed), 0);
    if ending.load(Ordering::Relaxed) {
        conn.stream.shutdown();
    }
    b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    assert_eq!(
        Msg::decode(&read_frame_max(&mut b, MAX_FRAME).unwrap()),
        Some(Msg::Numbered {
            n: 1,
            msg: Box::new(Msg::Leave { lobby: "l1".into() })
        })
    );
    assert_eq!(
        Msg::decode(&read_frame_max(&mut b, MAX_FRAME).unwrap()),
        Some(Msg::Numbered {
            n: 2,
            msg: Box::new(Msg::Leave { lobby: "l2".into() })
        })
    );
    assert_eq!(
        Msg::decode(&read_frame_max(&mut b, MAX_FRAME).unwrap()),
        Some(Msg::Bye)
    );
    // Stream was shut down after draining Bye, so the peer observes EOF.
    let mut eof = [0u8; 4];
    assert_eq!(b.read(&mut eof).unwrap(), 0);

    // Retire: drains queued messages cleanly and leaves stream open for the reader.
    let (a2, mut b2) = tcp_pair();
    let mut writer2 = a2.try_clone().unwrap();
    let (tx2, rx2) = mpsc::channel::<WireFrame>();
    let queued2 = Arc::new(AtomicUsize::new(0));
    let ending2 = Arc::new(AtomicBool::new(false));
    let conn2 = Arc::new(Conn {
        peer: PeerId::random(),
        initiator: PeerId::random(),
        addr: a2.peer_addr().unwrap(),
        key: [0; 32],
        nonces: ([0; 16], [0; 16]),
        tx: Mutex::new(Some(tx2)),
        stream: TransportHandle::Tcp(a2),
        local: PeerId::random(),
        data: Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap()),
        dgram_tx: None,
        udp: Mutex::new(None),
        udp_v4: AtomicU64::new(0),
        udp_said: None,
        udp_ok: AtomicBool::new(false),
        pings: AtomicU32::new(0),
        retired: AtomicBool::new(false),
        since: Instant::now(),
        epoch: 1,
        seq: AtomicU32::new(0),
        seq_in: Mutex::new(PeerSeq::default()),
        peer_seq: AtomicBool::new(false),
        dgram_drops: AtomicU64::new(0),
        queued: queued2.clone(),
        overflowed: AtomicBool::new(false),
        ending: ending2.clone(),
        scrub: std::sync::OnceLock::new(),
        is_public: AtomicBool::new(false),
    });
    assert!(conn2.send(&Msg::Moved));
    conn2.retire();
    assert!(run_writer(&mut writer2, rx2, &queued2));
    assert_eq!(queued2.load(Ordering::Relaxed), 0);
    assert!(!ending2.load(Ordering::Relaxed));
    b2.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    assert_eq!(
        Msg::decode(&read_frame_max(&mut b2, MAX_FRAME).unwrap()),
        Some(Msg::Moved)
    );
}

#[test]
fn handle_datagram_uses_borrowed_chan_data_fast_path() {
    type CapturedPacket = (String, u8, bool, Vec<u8>);
    struct CaptureSink {
        got: Mutex<Vec<CapturedPacket>>,
        fallback_msgs: AtomicUsize,
    }
    impl Sink for CaptureSink {
        fn connected(&self, _: &Arc<Conn>, _: String) -> bool {
            true
        }
        fn message(&self, _: &Arc<Conn>, _: Msg, _: bool) {
            self.fallback_msgs.fetch_add(1, Ordering::Relaxed);
        }
        fn chan_data(&self, _: &Arc<Conn>, socket: &str, channel: u8, reliable: bool, data: &[u8]) {
            self.got
                .lock()
                .push((socket.to_owned(), channel, reliable, data.to_vec()));
        }
        fn disconnected(&self, _: &Arc<Conn>) {}
        fn knows(&self, _: PeerId) -> bool {
            true
        }
        fn upgradable(&self, _: PeerId) -> bool {
            false
        }
        fn conn(&self, _: PeerId) -> Option<Arc<Conn>> {
            None
        }
        fn other_version(&self, _: PeerId, _: u16) {}
        fn log(&self, _: &str) {}
    }

    let (a, _b) = tcp_pair();
    let (tx, _rx) = mpsc::channel::<WireFrame>();
    let peer = PeerId::random();
    let data_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    let conn = Arc::new(Conn {
        peer,
        initiator: peer,
        addr: a.peer_addr().unwrap(),
        key: [0; 32],
        nonces: ([0; 16], [0; 16]),
        tx: Mutex::new(Some(tx)),
        stream: TransportHandle::Tcp(a),
        local: PeerId::random(),
        data: data_sock.clone(),
        dgram_tx: None,
        udp: Mutex::new(None),
        udp_v4: AtomicU64::new(0),
        udp_said: None,
        udp_ok: AtomicBool::new(false),
        pings: AtomicU32::new(0),
        retired: AtomicBool::new(false),
        since: Instant::now(),
        epoch: 1,
        seq: AtomicU32::new(0),
        seq_in: Mutex::new(PeerSeq::default()),
        peer_seq: AtomicBool::new(false),
        dgram_drops: AtomicU64::new(0),
        queued: Arc::new(AtomicUsize::new(0)),
        overflowed: AtomicBool::new(false),
        ending: Arc::new(AtomicBool::new(false)),
        scrub: std::sync::OnceLock::new(),
        is_public: AtomicBool::new(false),
    });
    conn.seq_in.lock().set_epoch(77);
    let sink_impl = Arc::new(CaptureSink {
        got: Mutex::new(Vec::new()),
        fallback_msgs: AtomicUsize::new(0),
    });
    let sink: Arc<dyn Sink> = sink_impl.clone();

    let m1 = Msg::ChanData {
        socket: "unseq".into(),
        channel: 1,
        reliable: false,
        data: b"abc".to_vec(),
    };
    handle_datagram(
        DGRAM_MSG,
        peer,
        &m1.encode(),
        None,
        false,
        &conn,
        &data_sock,
        &sink,
    );

    let m2 = Msg::ChanData {
        socket: "seq".into(),
        channel: 4,
        reliable: false,
        data: b"xyz".to_vec(),
    };
    let seq_b = seq_body(77, 1, &m2.encode());
    handle_datagram(
        DGRAM_SEQ, peer, &seq_b, None, false, &conn, &data_sock, &sink,
    );

    // Non-ChanData and malformed bodies are dropped without invoking Sink.
    handle_datagram(
        DGRAM_MSG,
        peer,
        &Msg::Bye.encode(),
        None,
        false,
        &conn,
        &data_sock,
        &sink,
    );
    handle_datagram(
        DGRAM_MSG,
        peer,
        &[13, 0xff, 0xff, 0xff, 0xff],
        None,
        false,
        &conn,
        &data_sock,
        &sink,
    );
    let non_chan_seq = seq_body(77, 2, &Msg::Ack { recv: 1 }.encode());
    handle_datagram(
        DGRAM_SEQ,
        peer,
        &non_chan_seq,
        None,
        false,
        &conn,
        &data_sock,
        &sink,
    );

    assert_eq!(sink_impl.fallback_msgs.load(Ordering::Relaxed), 0);
    assert_eq!(
        *sink_impl.got.lock(),
        vec![
            ("unseq".to_string(), 1, false, b"abc".to_vec()),
            ("seq".to_string(), 4, false, b"xyz".to_vec()),
        ]
    );
}

#[test]
fn udp_v4_atomic_pack_unpack_and_fallback() {
    assert_eq!(pack_udp_v4(None), 0);
    assert_eq!(unpack_udp_v4(0), None);

    let v4 = SocketAddr::from(([192, 168, 1, 42], 47590));
    let packed = pack_udp_v4(Some(v4));
    assert_ne!(packed, 0);
    assert_eq!(unpack_udp_v4(packed), Some(v4));

    let zero_v4 = SocketAddr::from(([0, 0, 0, 0], 0));
    let packed_zero = pack_udp_v4(Some(zero_v4));
    assert_eq!(packed_zero, UDP_V4_PRESENT);
    assert_eq!(unpack_udp_v4(packed_zero), Some(zero_v4));

    let max_v4 = SocketAddr::from(([255, 255, 255, 255], u16::MAX));
    assert_eq!(unpack_udp_v4(pack_udp_v4(Some(max_v4))), Some(max_v4));

    let v6 = SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 12345));
    assert_eq!(pack_udp_v4(Some(v6)), 0);

    let (a, _b) = tcp_pair();
    let (tx, _rx) = mpsc::channel::<WireFrame>();
    let peer = PeerId::random();
    let conn = Conn {
        peer,
        initiator: peer,
        addr: a.peer_addr().unwrap(),
        key: [0; 32],
        nonces: ([0; 16], [0; 16]),
        tx: Mutex::new(Some(tx)),
        stream: TransportHandle::Tcp(a),
        local: PeerId::random(),
        data: Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap()),
        dgram_tx: None,
        udp: Mutex::new(None),
        udp_v4: AtomicU64::new(0),
        udp_said: None,
        udp_ok: AtomicBool::new(false),
        pings: AtomicU32::new(0),
        retired: AtomicBool::new(false),
        since: Instant::now(),
        epoch: 1,
        seq: AtomicU32::new(0),
        seq_in: Mutex::new(PeerSeq::default()),
        peer_seq: AtomicBool::new(false),
        dgram_drops: AtomicU64::new(0),
        queued: Arc::new(AtomicUsize::new(0)),
        overflowed: AtomicBool::new(false),
        ending: Arc::new(AtomicBool::new(false)),
        scrub: std::sync::OnceLock::new(),
        is_public: AtomicBool::new(false),
    };

    assert_eq!(conn.udp_addr(), None);
    assert_eq!(conn.udp_v4.load(Ordering::Acquire), 0);

    conn.set_udp(Some(v4));
    assert_ne!(conn.udp_v4.load(Ordering::Acquire), 0);
    // Holding `conn.udp` proves the IPv4 fast path does not acquire the mutex.
    let guard = conn.udp.lock();
    assert_eq!(conn.udp_addr(), Some(v4));
    drop(guard);

    let v4_port0 = SocketAddr::from(([127, 0, 0, 1], 0));
    conn.set_udp(Some(v4_port0));
    assert_ne!(conn.udp_v4.load(Ordering::Acquire), 0);
    assert_eq!(conn.udp_addr(), Some(v4_port0));

    // IPv6 clears the atomic IPv4 cache and falls back to the mutex.
    conn.set_udp(Some(v6));
    assert_eq!(conn.udp_v4.load(Ordering::Acquire), 0);
    assert_eq!(conn.udp_addr(), Some(v6));

    // Clearing to None resets both the mutex and atomic cache.
    conn.set_udp(None);
    assert_eq!(conn.udp_v4.load(Ordering::Acquire), 0);
    assert_eq!(conn.udp_addr(), None);
}

#[test]
fn pump_udp_once_drains_burst_in_order_and_rejects_foreign() {
    struct BurstSink {
        peer: PeerId,
        conn: Arc<Conn>,
        got: Mutex<Vec<Vec<u8>>>,
        batch_calls: AtomicUsize,
        conn_calls: AtomicUsize,
    }
    impl Sink for BurstSink {
        fn connected(&self, _: &Arc<Conn>, _: String) -> bool {
            true
        }
        fn message(&self, _: &Arc<Conn>, _: Msg, _: bool) {}
        fn chan_data(&self, _: &Arc<Conn>, _: &str, _: u8, _: bool, data: &[u8]) {
            self.got.lock().push(data.to_vec());
        }
        fn chan_data_batch(&self, items: &[super::super::ChanDataItem<'_>]) {
            self.batch_calls.fetch_add(1, Ordering::Relaxed);
            let mut g = self.got.lock();
            for item in items {
                g.push(item.data.to_vec());
            }
        }
        fn disconnected(&self, _: &Arc<Conn>) {}
        fn knows(&self, id: PeerId) -> bool {
            id == self.peer
        }
        fn upgradable(&self, _: PeerId) -> bool {
            false
        }
        fn conn(&self, id: PeerId) -> Option<Arc<Conn>> {
            self.conn_calls.fetch_add(1, Ordering::Relaxed);
            (id == self.peer).then(|| self.conn.clone())
        }
        fn other_version(&self, _: PeerId, _: u16) {}
        fn log(&self, _: &str) {}
    }

    let (a, _b) = tcp_pair();
    let (tx, _rx) = mpsc::channel::<WireFrame>();
    let peer = PeerId::random();
    let rx = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let rx_addr = rx.local_addr().unwrap();
    let peer_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let foreign_sock = UdpSocket::bind("127.0.0.1:0").unwrap();

    let conn = Arc::new(Conn {
        peer,
        initiator: peer,
        addr: a.peer_addr().unwrap(),
        key: [0; 32],
        nonces: ([0; 16], [0; 16]),
        tx: Mutex::new(Some(tx)),
        stream: TransportHandle::Tcp(a),
        local: PeerId::random(),
        data: rx.clone(),
        dgram_tx: None,
        udp: Mutex::new(Some(peer_sock.local_addr().unwrap())),
        udp_v4: AtomicU64::new(pack_udp_v4(Some(peer_sock.local_addr().unwrap()))),
        udp_said: Some(peer_sock.local_addr().unwrap()),
        udp_ok: AtomicBool::new(true),
        pings: AtomicU32::new(0),
        retired: AtomicBool::new(false),
        since: Instant::now(),
        epoch: 7,
        seq: AtomicU32::new(0),
        seq_in: Mutex::new(PeerSeq::default()),
        peer_seq: AtomicBool::new(true),
        dgram_drops: AtomicU64::new(0),
        queued: Arc::new(AtomicUsize::new(0)),
        overflowed: AtomicBool::new(false),
        ending: Arc::new(AtomicBool::new(false)),
        scrub: std::sync::OnceLock::new(),
        is_public: AtomicBool::new(false),
    });
    conn.seq_in.lock().set_epoch(42);

    let sink_impl = Arc::new(BurstSink {
        peer,
        conn: conn.clone(),
        got: Mutex::new(Vec::new()),
        batch_calls: AtomicUsize::new(0),
        conn_calls: AtomicUsize::new(0),
    });
    let sink: Arc<dyn Sink> = sink_impl.clone();

    let mk_seq = |epoch: u32, seq: u32, payload: &[u8]| {
        let m = Msg::ChanData {
            socket: "s".into(),
            channel: 1,
            reliable: false,
            data: payload.to_vec(),
        };
        datagram(DGRAM_SEQ, peer, &seq_body(epoch, seq, &m.encode()))
    };
    let mk_msg = |payload: &[u8]| {
        let m = Msg::ChanData {
            socket: "s".into(),
            channel: 1,
            reliable: false,
            data: payload.to_vec(),
        };
        datagram(DGRAM_MSG, peer, &m.encode())
    };

    // Queue a burst of 5 legitimate datagrams interspersed with 2 foreign ones.
    peer_sock.send_to(&mk_seq(42, 1, b"p1"), rx_addr).unwrap();
    foreign_sock.send_to(&mk_msg(b"evil1"), rx_addr).unwrap();
    peer_sock.send_to(&mk_seq(42, 2, b"p2"), rx_addr).unwrap();
    peer_sock.send_to(&mk_seq(42, 3, b"p3"), rx_addr).unwrap();
    foreign_sock
        .send_to(&mk_seq(999, 4, b"evil2"), rx_addr)
        .unwrap();
    peer_sock.send_to(&mk_seq(42, 4, b"p4"), rx_addr).unwrap();
    peer_sock.send_to(&mk_seq(42, 5, b"p5"), rx_addr).unwrap();

    let stop = AtomicBool::new(false);
    let mut bufs = UdpRecvBuf::new();
    let mut foreign: u64 = 0;

    let first = pump_udp_once(&rx, &sink, &stop, &mut bufs, &mut foreign);
    assert!(
        first > 1,
        "expected batched drain of queued burst, got {first}"
    );
    let mut pumps = 1usize;
    let mut total = first;
    while total < 7 {
        let n = pump_udp_once(&rx, &sink, &stop, &mut bufs, &mut foreign);
        assert!(
            n > 0,
            "timed out waiting for queued burst (received {total}/7)"
        );
        pumps += 1;
        total += n;
    }

    assert_eq!(foreign, 2);
    assert!(
        sink_impl.batch_calls.load(Ordering::Relaxed) <= pumps,
        "expected at most one chan_data_batch per pump_udp_once call"
    );
    assert!(
        sink_impl.conn_calls.load(Ordering::Relaxed) <= pumps,
        "expected Sink::conn to be cached per peer within each burst"
    );
    assert_eq!(
        *sink_impl.got.lock(),
        vec![
            b"p1".to_vec(),
            b"p2".to_vec(),
            b"p3".to_vec(),
            b"p4".to_vec(),
            b"p5".to_vec(),
        ]
    );

    // When stop is set, pump_udp_once processes at most the blocking datagram and does not drain.
    peer_sock.send_to(&mk_seq(42, 6, b"p6"), rx_addr).unwrap();
    peer_sock.send_to(&mk_seq(42, 7, b"p7"), rx_addr).unwrap();
    stop.store(true, Ordering::Relaxed);
    let stopped_read = pump_udp_once(&rx, &sink, &stop, &mut bufs, &mut foreign);
    assert_eq!(stopped_read, 1);
    assert_eq!(sink_impl.got.lock().len(), 6);
}
