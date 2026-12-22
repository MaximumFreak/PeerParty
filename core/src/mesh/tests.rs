use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::board::directed_broadcast;
use super::conn::{Conn, PUBLIC_FRAME_MAX, UDP_V4_PRESENT, WireFrame, pack_udp_v4, unpack_udp_v4};
use super::datagram::{
    CAP_SEQ, DGRAM_MSG, DGRAM_PING, DGRAM_PONG, DGRAM_SEQ, MAX_DATAGRAM, PeerSeq, SeqWindow,
    UdpRecvBuf, caps_body, datagram, elsewhere, encode_unreliable_chan, foreign_ok,
    handle_datagram, parse_caps, parse_datagram, parse_seq, pump_udp_once, seq_body, set_seq,
};
use super::framing::{
    FRAME_PREALLOC, WRITE_BATCH_MAX, read_frame_into, read_frame_max, run_writer, write_frame,
};
use super::transport::{HELLO_MAX, KEEPALIVE_EVERY, KEEPALIVE_IDLE, TransportHandle};
use super::{
    Config, Dialing, DialingGuard, HANDSHAKE_TIMEOUT, LAN_UPGRADE_EVERY, SEND_QUEUE_MAX, Sink,
    Upgrades, WaitingGuard, start, subnet_broadcasts, unreliable_datagram,
};
use crate::id::PeerId;
use crate::sync::Mutex;
use crate::sys::keepalive;
use crate::wire::{MAX_FRAME, Msg};

#[test]
fn each_network_gets_its_own_broadcast() {
    assert_eq!(
        directed_broadcast([192, 168, 1, 20], [255, 255, 255, 0]),
        Some(Ipv4Addr::new(192, 168, 1, 255))
    );
    assert_eq!(
        directed_broadcast([10, 7, 3, 4], [255, 255, 0, 0]),
        Some(Ipv4Addr::new(10, 7, 255, 255))
    );
    assert_eq!(directed_broadcast([127, 0, 0, 1], [255, 0, 0, 0]), None);
    assert_eq!(
        directed_broadcast([100, 64, 1, 2], [255, 255, 255, 255]),
        None
    );
    // This PC's own: whatever they are, none is loopback.
    assert!(subnet_broadcasts().iter().all(|b| !b.is_loopback()));
}

#[test]
fn lan_dial_timeouts_in_a_row_mark_a_peer_unreachable_until_one_connects() {
    let u = Upgrades::default();
    let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
    for _ in 0..3 {
        u.dialed(a, true);
    }
    u.dialed(b, true);
    assert_eq!(u.timed_out(3, Duration::from_secs(60)), vec![(a, 3)]);
    // One that gets through resets the run.
    u.dialed(a, false);
    assert!(
        u.timed_out(1, Duration::from_secs(60))
            .iter()
            .all(|(p, _)| *p != a)
    );
    // And old ones age out.
    assert!(u.timed_out(1, Duration::ZERO).is_empty());
}

#[test]
fn datagrams_from_another_address_need_an_epoch() {
    let (ours, theirs) = (0x1111_1111, 0x2222_2222);
    // A pong that echoes our ping counts; one that doesn't, or has no echo, doesn't.
    assert!(foreign_ok(
        DGRAM_PONG,
        &caps_body(theirs, Some(ours)),
        ours,
        None
    ));
    assert!(!foreign_ok(
        DGRAM_PONG,
        &caps_body(theirs, Some(7)),
        ours,
        None
    ));
    assert!(!foreign_ok(
        DGRAM_PONG,
        &caps_body(theirs, None),
        ours,
        None
    ));
    // Pings and sequenced data only once the peer's epoch is known, and only with it.
    assert!(!foreign_ok(
        DGRAM_PING,
        &caps_body(theirs, None),
        ours,
        None
    ));
    assert!(foreign_ok(
        DGRAM_PING,
        &caps_body(theirs, None),
        ours,
        Some(theirs)
    ));
    assert!(!foreign_ok(
        DGRAM_PING,
        &caps_body(9, None),
        ours,
        Some(theirs)
    ));
    assert!(foreign_ok(
        DGRAM_SEQ,
        &seq_body(theirs, 1, b"x"),
        ours,
        Some(theirs)
    ));
    assert!(!foreign_ok(
        DGRAM_SEQ,
        &seq_body(9, 1, b"x"),
        ours,
        Some(theirs)
    ));
    // Unsequenced data carries nothing to check.
    assert!(!foreign_ok(DGRAM_MSG, b"anything", ours, Some(theirs)));
}

/// A loopback TCP pair: (ours, the peer's end).
fn tcp_pair() -> (TcpStream, TcpStream) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let (b, _) = l.accept().unwrap();
    (a, b)
}

#[test]
fn keepalive_is_accepted() {
    let (a, _b) = tcp_pair();
    keepalive(&a, KEEPALIVE_IDLE, KEEPALIVE_EVERY).unwrap();
}

/// A peer that stops taking data is cut once SEND_QUEUE_MAX is queued, not kept
/// growing our memory.
#[test]
fn a_peer_that_stops_reading_is_cut() {
    let (a, mut b) = tcp_pair();
    let (tx, rx) = mpsc::channel::<WireFrame>();
    let conn = Conn {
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
        queued: Arc::new(AtomicUsize::new(0)),
        overflowed: AtomicBool::new(false),
        ending: Arc::new(AtomicBool::new(false)),
        scrub: std::sync::OnceLock::new(),
        is_public: AtomicBool::new(false),
    };
    let msg = Msg::ChanData {
        socket: "s".into(),
        channel: 0,
        reliable: true,
        data: vec![7; 1 << 20],
    };
    let mut sent = 0;
    while !conn.overflowed.load(Ordering::Relaxed) {
        conn.send(&msg);
        sent += 1;
        assert!(sent < 200, "never cut");
    }
    assert!(conn.queued.load(Ordering::Relaxed) <= SEND_QUEUE_MAX);
    assert!(conn.tx.lock().is_none(), "the queue is closed");
    assert_eq!(
        rx.try_iter().count(),
        sent - 1,
        "the frame that didn't fit wasn't queued"
    );
    // The connection is shut: the peer sees the end.
    b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut buf = [0u8; 16];
    assert_eq!(b.read(&mut buf).unwrap_or(0), 0);
    conn.send(&msg); // a cut connection ignores more
}

#[test]
fn seq_window_drops_duplicates_and_stale() {
    let mut w = SeqWindow::default();
    assert!(w.accept(10));
    assert!(!w.accept(10), "duplicate");
    assert!(w.accept(12));
    assert!(w.accept(11), "reordered inside the window");
    assert!(!w.accept(11));
    assert!(w.accept(12 + 63));
    assert!(!w.accept(12), "63 behind and already seen");
    assert!(!w.accept(11), "64 behind is too old");
    assert!(w.accept(13), "62 behind is still in the window");
    assert!(w.accept(1000), "a jump forward");
    assert!(!w.accept(999 - 64));
    assert!(w.accept(999));
}

#[test]
fn seq_window_wraps() {
    let mut w = SeqWindow::default();
    assert!(w.accept(u32::MAX - 1));
    assert!(w.accept(u32::MAX));
    assert!(w.accept(0));
    assert!(w.accept(1));
    assert!(!w.accept(u32::MAX));
    assert!(
        w.accept(u32::MAX - 2),
        "behind across the wrap, in the window"
    );
}

#[test]
fn a_new_peer_epoch_starts_the_window_over() {
    let mut s = PeerSeq::default();
    assert!(!s.accept(1, 0), "no epoch yet");
    s.set_epoch(1);
    for n in 0..1000 {
        assert!(s.accept(1, n));
    }
    assert!(!s.accept(2, 1000), "another epoch's datagram");
    // The same epoch again (every ping says it) keeps the window.
    s.set_epoch(1);
    assert!(!s.accept(1, 999), "still a duplicate");
    // A new epoch's sequence starts at 0, far behind the old one's newest.
    s.set_epoch(2);
    assert!(s.accept(2, 0));
    assert!(s.accept(2, 1));
    assert!(!s.accept(2, 0));
    assert!(!s.accept(1, 1000), "the old epoch's are foreign now");
}

#[test]
fn a_datagram_from_another_port_on_this_pc_is_from_elsewhere() {
    let at = |s: &str| s.parse::<SocketAddr>().unwrap();
    // Across a network: the address decides, any port.
    assert!(!elsewhere(
        at("192.168.1.7:4000"),
        at("192.168.1.7:51000"),
        Some(at("192.168.1.7:4000"))
    ));
    assert!(!elsewhere(
        at("192.168.1.7:4001"),
        at("192.168.1.7:51000"),
        Some(at("192.168.1.7:4000"))
    ));
    assert!(elsewhere(
        at("192.168.1.8:4000"),
        at("192.168.1.7:51000"),
        Some(at("192.168.1.7:4000"))
    ));
    // On this PC every peer is 127.0.0.1: only the port its Hello named is the peer.
    assert!(!elsewhere(
        at("127.0.0.1:4000"),
        at("127.0.0.1:51000"),
        Some(at("127.0.0.1:4000"))
    ));
    assert!(elsewhere(
        at("127.0.0.1:4001"),
        at("127.0.0.1:51000"),
        Some(at("127.0.0.1:4000"))
    ));
    // A copy on loopback that named no UDP port (e.g. a relayed peer) must not
    // accept datagrams from arbitrary loopback ports without an epoch.
    assert!(elsewhere(at("127.0.0.1:4001"), at("127.0.0.1:51000"), None));
}

#[test]
fn unreliable_datagrams_parse_back() {
    let msg = Msg::ChanData {
        socket: "party:g".into(),
        channel: 3,
        reliable: false,
        data: vec![1, 2, 3, 4],
    };
    let me = PeerId([7; 16]);
    let mut d = unreliable_datagram(me, Some(0xA1B2_C3D4), &msg);
    set_seq(&mut d, 42);
    let (kind, from, body) = parse_datagram(&d).unwrap();
    assert_eq!((kind, from), (DGRAM_SEQ, me));
    let (epoch, seq, inner) = parse_seq(body).unwrap();
    assert_eq!((epoch, seq), (0xA1B2_C3D4, 42));
    assert_eq!(Msg::decode(inner), Some(msg.clone()));
    assert_eq!(
        d,
        datagram(DGRAM_SEQ, me, &seq_body(0xA1B2_C3D4, 42, &msg.encode()))
    );

    let d = unreliable_datagram(me, None, &msg);
    assert_eq!(d, datagram(DGRAM_MSG, me, &msg.encode()));
}

/// Takes at most `max` bytes per write, like a socket with a full buffer.
struct Trickle {
    out: Vec<u8>,
    max: usize,
}

impl Write for Trickle {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = b.len().min(self.max);
        self.out.extend_from_slice(&b[..n]);
        Ok(n)
    }
    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        let mut n = 0;
        for b in bufs {
            let take = b.len().min(self.max - n);
            self.out.extend_from_slice(&b[..take]);
            n += take;
            if n == self.max {
                break;
            }
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn frames_survive_short_writes() {
    let body: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
    for max in [1, 2, 3, 4, 5, 7, 1000, 2000] {
        let mut w = Trickle {
            out: Vec::new(),
            max,
        };
        write_frame(&mut w, &body).unwrap();
        write_frame(&mut w, &[]).unwrap();
        let mut r = &w.out[..];
        assert_eq!(
            read_frame_max(&mut r, MAX_FRAME).unwrap(),
            body,
            "max {max}"
        );
        assert_eq!(read_frame_max(&mut r, MAX_FRAME).unwrap(), Vec::<u8>::new());
        assert!(r.is_empty());
    }
    // One buffer for a connection's frames: each read replaces the last, and a big
    // one doesn't keep its room.
    let mut w = Vec::new();
    write_frame(&mut w, &[1; 300_000]).unwrap();
    write_frame(&mut w, &[2, 3]).unwrap();
    write_frame(&mut w, &[]).unwrap();
    let (mut r, mut frame) = (&w[..], Vec::new());
    read_frame_into(&mut r, MAX_FRAME, &mut frame).unwrap();
    assert_eq!(frame.len(), 300_000);
    read_frame_into(&mut r, MAX_FRAME, &mut frame).unwrap();
    assert_eq!(frame, [2, 3]);
    assert!(frame.capacity() <= FRAME_PREALLOC, "{}", frame.capacity());
    read_frame_into(&mut r, MAX_FRAME, &mut frame).unwrap();
    assert!(frame.is_empty());
}

/// A frame that says it's bigger than allowed is refused from its length alone.
#[test]
fn an_oversized_frame_is_refused_unread() {
    let mut big = ((HELLO_MAX + 1) as u32).to_le_bytes().to_vec();
    big.extend_from_slice(b"only a few bytes follow");
    let mut r = &big[..];
    let e = read_frame_max(&mut r, HELLO_MAX).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    assert_eq!(r.len(), big.len() - 4, "nothing past the length was read");
    // The same length is fine for an ordinary frame (it then needs its bytes).
    let mut r = &big[..];
    assert_eq!(
        read_frame_max(&mut r, MAX_FRAME).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    let mut ok = (HELLO_MAX as u32).to_le_bytes().to_vec();
    ok.resize(4 + HELLO_MAX, 7);
    assert_eq!(
        read_frame_max(&mut &ok[..], HELLO_MAX).unwrap().len(),
        HELLO_MAX
    );
    // A public stranger's frames stop at PUBLIC_FRAME_MAX.
    let mut big = ((PUBLIC_FRAME_MAX + 1) as u32).to_le_bytes().to_vec();
    big.resize(4 + PUBLIC_FRAME_MAX + 1, 1);
    assert_eq!(
        read_frame_max(&mut &big[..], PUBLIC_FRAME_MAX)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        read_frame_max(&mut &big[..], MAX_FRAME).unwrap().len(),
        PUBLIC_FRAME_MAX + 1
    );
    // The largest length with nothing behind it: an error, not 16 MiB set aside.
    let mut lie = (MAX_FRAME as u32).to_le_bytes().to_vec();
    lie.extend_from_slice(&[0; 100]);
    assert_eq!(
        read_frame_max(&mut &lie[..], MAX_FRAME).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
}

#[test]
fn caps_and_seq_bodies_round_trip() {
    assert_eq!(parse_caps(&[]), None, "an older copy's empty body");
    assert_eq!(parse_caps(&caps_body(7, None)), Some((CAP_SEQ, 7, None)));
    assert_eq!(
        parse_caps(&caps_body(7, Some(9))),
        Some((CAP_SEQ, 7, Some(9)))
    );
    let b = seq_body(5, 6, b"msg");
    assert_eq!(parse_seq(&b), Some((5, 6, &b"msg"[..])));
    assert_eq!(parse_seq(&b[..7]), None);
    let d = datagram(DGRAM_SEQ, PeerId([3; 16]), &b);
    let (kind, from, body) = parse_datagram(&d).unwrap();
    assert_eq!((kind, from), (DGRAM_SEQ, PeerId([3; 16])));
    assert_eq!(body, &b[..]);
}

#[test]
fn stack_encoded_unreliable_chan_matches_wire_encoder() {
    let me = PeerId([0x42; 16]);
    let payload = b"hello unreliable udp";
    for epoch in [None, Some(0x1234_5678)] {
        let msg = Msg::ChanData {
            socket: "udp".into(),
            channel: 2,
            reliable: false,
            data: payload.to_vec(),
        };
        let expected = unreliable_datagram(me, epoch, &msg);
        let mut buf = [0u8; MAX_DATAGRAM];
        let n = encode_unreliable_chan(me, epoch, "udp", 2, false, payload, &mut buf).unwrap();
        assert_eq!(&buf[..n], expected.as_slice());
    }
    let mut small = [0u8; 16];
    assert_eq!(
        encode_unreliable_chan(me, Some(1), "udp", 0, false, payload, &mut small),
        None
    );
}

#[test]
fn waiting_and_dialing_guards_clean_up_on_unwind() {
    let waiting = Arc::new(AtomicUsize::new(1));
    let w = waiting.clone();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = WaitingGuard(w);
        panic!("boom");
    }));
    assert_eq!(waiting.load(Ordering::Relaxed), 0);

    let dialing: Dialing = Arc::new(Mutex::new(HashSet::new()));
    let key = (
        PeerId([0x11; 16]),
        SocketAddr::from(([127, 0, 0, 1], 12345)),
    );
    dialing.lock().insert(key);
    let d = dialing.clone();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = DialingGuard { dialing: d, key };
        panic!("boom");
    }));
    assert!(dialing.lock().is_empty());
}

#[test]
fn direct_tunnel_ignores_os_udp_datagrams() {
    struct DirectSink {
        conn: Arc<Conn>,
        msgs: AtomicUsize,
    }
    impl Sink for DirectSink {
        fn connected(&self, _: &Arc<Conn>, _: String) -> bool {
            true
        }
        fn message(&self, _: &Arc<Conn>, _: Msg, _: bool) {
            self.msgs.fetch_add(1, Ordering::Relaxed);
        }
        fn disconnected(&self, _: &Arc<Conn>) {}
        fn knows(&self, p: PeerId) -> bool {
            p == self.conn.peer
        }
        fn upgradable(&self, _: PeerId) -> bool {
            false
        }
        fn conn(&self, p: PeerId) -> Option<Arc<Conn>> {
            (p == self.conn.peer).then(|| self.conn.clone())
        }
        fn other_version(&self, _: PeerId, _: u16) {}
        fn log(&self, _: &str) {}
    }

    let key = Arc::new(crate::identity_key::IdentityKey::generate());
    let me = PeerId::of_key(&key.public());
    let peer = PeerId::random();
    let addr: SocketAddr = "127.128.0.1:4242".parse().unwrap();
    let (a, _b) = tcp_pair();
    let (tx, _rx) = mpsc::channel::<WireFrame>();
    let conn = Arc::new(Conn {
        peer,
        initiator: me,
        addr,
        key: [0; 32],
        nonces: ([0; 16], [0; 16]),
        tx: Mutex::new(Some(tx)),
        stream: TransportHandle::Tcp(a),
        local: me,
        data: Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap()),
        dgram_tx: Some(Arc::new(|_| {})),
        udp: Mutex::new(None),
        udp_v4: AtomicU64::new(0),
        udp_said: None,
        udp_ok: AtomicBool::new(false),
        pings: AtomicU32::new(0),
        retired: AtomicBool::new(false),
        since: Instant::now(),
        epoch: 7,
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
    // Even if the peer's epoch is known (which would satisfy `foreign_ok` for a
    // LAN peer), an OS UDP socket must never inject datagrams for a direct tunnel.
    conn.seq_in.lock().set_epoch(99);
    let sink = Arc::new(DirectSink {
        conn: conn.clone(),
        msgs: AtomicUsize::new(0),
    });
    let mesh = start(
        Config {
            game: "test:direct-udp".into(),
            me,
            key,
            name: "me".into(),
            discovery_port: 0,
            extra_targets: Vec::new(),
            lan_discovery: AtomicBool::new(false),
            handshake_timeout: HANDSHAKE_TIMEOUT,
            lan_upgrade_every: LAN_UPGRADE_EVERY,
        },
        sink.clone(),
    )
    .unwrap();

    let msg = Msg::ChanData {
        socket: "game".into(),
        channel: 0,
        reliable: false,
        data: b"spoofed".to_vec(),
    };
    let pkt = datagram(DGRAM_SEQ, peer, &seq_body(99, 1, &msg.encode()));
    let attacker = UdpSocket::bind("127.0.0.1:0").unwrap();
    let data_port = mesh.data.local_addr().unwrap().port();
    attacker
        .send_to(&pkt, (Ipv4Addr::LOCALHOST, data_port))
        .unwrap();
    thread::sleep(Duration::from_millis(80)); // Negative dwell: confirm OS UDP datagram is ignored.
    assert_eq!(
        sink.msgs.load(Ordering::Relaxed),
        0,
        "OS UDP datagrams must be ignored for direct tunnels"
    );

    // Authenticated in-process delivery through `deliver_dgram` still works.
    mesh.deliver_dgram(addr, &pkt);
    assert_eq!(sink.msgs.load(Ordering::Relaxed), 1);
    mesh.stop();
}

/// Counts write/write_vectored calls while capturing every written byte.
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
        let mut total = 0;
        for b in bufs {
            self.out.extend_from_slice(b);
            total += b.len();
        }
        Ok(total)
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
        fn chan_data_batch(&self, items: &[super::ChanDataItem<'_>]) {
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
