use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::board::directed_broadcast;
use super::conn::{Conn, PUBLIC_FRAME_MAX, UDP_V4_PRESENT, pack_udp_v4, unpack_udp_v4};
use super::datagram::{
    UdpRecvBuf, elsewhere, foreign_ok, handle_datagram, parse_caps, parse_datagram, parse_seq,
    pump_udp_once, seq_body,
};
use super::framing::{
    FRAME_PREALLOC, WRITE_BATCH_MAX, read_frame_into, read_frame_max, run_writer, write_frame,
};
use super::transport::{HELLO_MAX, KEEPALIVE_EVERY, KEEPALIVE_IDLE};
use super::types::{
    CAP_SEQ, DGRAM_MSG, DGRAM_PING, DGRAM_PONG, DGRAM_SEQ, MAX_DATAGRAM, PeerSeq, SeqWindow,
    TransportHandle, WireFrame, caps_body, datagram, encode_unreliable_chan, set_seq,
};
use super::{
    Config, Dialing, DialingGuard, HANDSHAKE_TIMEOUT, LAN_UPGRADE_EVERY, Sink, Upgrades,
    WaitingGuard, start, subnet_broadcasts,
};
use crate::id::PeerId;
use crate::inet::dgram_wire::{SEND_QUEUE_MAX, unreliable_datagram};
use crate::sync::{Condvar, Mutex};
use crate::sys::keepalive;
use crate::wire::{MAX_FRAME, Msg};

mod writer;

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
        game: String::new(),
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
        ping_wake: Condvar::new(),
        pings: AtomicU32::new(0),
        retired: AtomicBool::new(false),
        since: Instant::now(),
        epoch: 1,
        seq: AtomicU32::new(0),
        seq_in: Mutex::new(PeerSeq::default()),
        peer_seq: AtomicBool::new(false),
        dgram_drops: AtomicU64::new(0),
        last_reprobe_ms: AtomicU64::new(0),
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
    // Under Miri, avoid allocating/copying a 2 MiB buffer (85s+ interpreted) while
    // still verifying refusal unread at PUBLIC_FRAME_MAX + 1 and full-frame acceptance.
    if cfg!(miri) {
        let mut hdr = ((PUBLIC_FRAME_MAX + 1) as u32).to_le_bytes().to_vec();
        hdr.extend_from_slice(&[1; 32]);
        let mut r = &hdr[..];
        assert_eq!(
            read_frame_max(&mut r, PUBLIC_FRAME_MAX).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(r.len(), hdr.len() - 4, "nothing past the length was read");
        assert_eq!(
            read_frame_max(&mut &hdr[..], MAX_FRAME).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    } else {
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
    }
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
        game: String::new(),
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
        ping_wake: Condvar::new(),
        pings: AtomicU32::new(0),
        retired: AtomicBool::new(false),
        since: Instant::now(),
        epoch: 7,
        seq: AtomicU32::new(0),
        seq_in: Mutex::new(PeerSeq::default()),
        peer_seq: AtomicBool::new(false),
        dgram_drops: AtomicU64::new(0),
        last_reprobe_ms: AtomicU64::new(0),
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

#[test]
fn wanted_large_session_enforces_4096_cap_and_lazy_expiry() {
    struct UpgradeSink;
    impl Sink for UpgradeSink {
        fn connected(&self, _: &Arc<Conn>, _: String) -> bool {
            true
        }
        fn message(&self, _: &Arc<Conn>, _: Msg, _: bool) {}
        fn disconnected(&self, _: &Arc<Conn>) {}
        fn knows(&self, _: PeerId) -> bool {
            true
        }
        fn upgradable(&self, _: PeerId) -> bool {
            true
        }
        fn conn(&self, _: PeerId) -> Option<Arc<Conn>> {
            None
        }
        fn other_version(&self, _: PeerId, _: u16) {}
        fn log(&self, _: &str) {}
    }

    let make_id = |i: u32| {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&i.to_be_bytes());
        PeerId(b)
    };
    let key = Arc::new(crate::identity_key::IdentityKey::generate());
    let cfg = Config {
        game: "test:wanted-cap".into(),
        me: make_id(0),
        key,
        name: "me".into(),
        discovery_port: 0,
        extra_targets: Vec::new(),
        lan_discovery: AtomicBool::new(false),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        lan_upgrade_every: Duration::from_secs(60),
    };
    let sink: Arc<dyn Sink> = Arc::new(UpgradeSink);
    let upgrades = Upgrades::default();

    // Fill to the strict 4,096 cap with active entries.
    for i in 1..=4096u32 {
        assert!(super::wanted(make_id(i), &cfg, &sink, &upgrades));
    }
    assert_eq!(upgrades.last.lock().len(), 4096);

    // A 4,097th peer is rejected while all 4,096 entries are active.
    let overflow = make_id(9000);
    assert!(!super::wanted(overflow, &cfg, &sink, &upgrades));
    assert_eq!(upgrades.last.lock().len(), 4096);

    // Backdate 100 entries past lan_upgrade_every.
    let stale = Instant::now() - Duration::from_secs(120);
    {
        let mut last = upgrades.last.lock();
        for i in 1..=100u32 {
            last.insert(make_id(i), stale);
        }
    }

    // Re-checking a single stale peer lazily expires only that key (no full sweep).
    assert!(super::wanted(make_id(1), &cfg, &sink, &upgrades));
    assert_eq!(upgrades.last.lock().len(), 4096);
    assert!(upgrades.last.lock().contains_key(&make_id(2)));

    // A brand-new peer at capacity triggers retain, evicting the remaining 99 stale entries.
    assert!(super::wanted(overflow, &cfg, &sink, &upgrades));
    assert_eq!(upgrades.last.lock().len(), 4096 - 99 + 1);
    assert!(!upgrades.last.lock().contains_key(&make_id(2)));
    assert!(upgrades.last.lock().contains_key(&overflow));
}

#[test]
fn wanted_nat_churn_backoff_and_immediate_retry_after_expiry() {
    struct UpgradeSink;
    impl Sink for UpgradeSink {
        fn connected(&self, _: &Arc<Conn>, _: String) -> bool {
            true
        }
        fn message(&self, _: &Arc<Conn>, _: Msg, _: bool) {}
        fn disconnected(&self, _: &Arc<Conn>) {}
        fn knows(&self, _: PeerId) -> bool {
            true
        }
        fn upgradable(&self, _: PeerId) -> bool {
            true
        }
        fn conn(&self, _: PeerId) -> Option<Arc<Conn>> {
            None
        }
        fn other_version(&self, _: PeerId, _: u16) {}
        fn log(&self, _: &str) {}
    }

    let make_id = |i: u32| {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&i.to_be_bytes());
        PeerId(b)
    };
    let key = Arc::new(crate::identity_key::IdentityKey::generate());
    let interval = Duration::from_millis(40);
    let cfg = Config {
        game: "test:wanted-churn".into(),
        me: make_id(10),
        key,
        name: "me".into(),
        discovery_port: 0,
        extra_targets: Vec::new(),
        lan_discovery: AtomicBool::new(false),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        lan_upgrade_every: interval,
    };
    let sink: Arc<dyn Sink> = Arc::new(UpgradeSink);
    let upgrades = Upgrades::default();

    // Lower peer ID never initiates upgrade from our side.
    assert!(!super::wanted(make_id(5), &cfg, &sink, &upgrades));

    // Pre-populate unrelated stale entries below the 4,096 cap.
    let stale = Instant::now() - Duration::from_secs(60);
    {
        let mut last = upgrades.last.lock();
        for i in 100..612u32 {
            last.insert(make_id(i), stale);
        }
    }
    let peer = make_id(20);
    assert!(super::wanted(peer, &cfg, &sink, &upgrades));
    assert_eq!(upgrades.tries.load(Ordering::Relaxed), 1);

    // Continuous beacons inside the backoff window are suppressed without sweeping.
    for _ in 0..50 {
        assert!(!super::wanted(peer, &cfg, &sink, &upgrades));
    }
    assert_eq!(upgrades.tries.load(Ordering::Relaxed), 1);
    assert_eq!(upgrades.last.lock().len(), 513);

    // Once lan_upgrade_every expires, retry is allowed immediately without a full sweep.
    thread::sleep(interval + Duration::from_millis(20));
    assert!(super::wanted(peer, &cfg, &sink, &upgrades));
    assert_eq!(upgrades.tries.load(Ordering::Relaxed), 2);
    assert_eq!(upgrades.last.lock().len(), 513);
    assert!(!super::wanted(peer, &cfg, &sink, &upgrades));
}

#[cfg(not(miri))]
#[test]
fn ping_does_not_overwrite_established_epoch_once_udp_ok() {
    struct NoopSink;
    impl Sink for NoopSink {
        fn connected(&self, _: &Arc<Conn>, _: String) -> bool {
            true
        }
        fn message(&self, _: &Arc<Conn>, _: Msg, _: bool) {}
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

    let (conn, _rx, _queued) = Conn::test_with_channel(PeerId([1; 16]), PeerId([2; 16]));
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sink: Arc<dyn Sink> = Arc::new(NoopSink);
    let body_initial = caps_body(0x1111, None);
    let body_spoof = caps_body(0x9999, None);

    // Before `udp_ok`, pings establish the peer's epoch.
    handle_datagram(
        super::datagram::IncomingDgram {
            kind: DGRAM_PING,
            peer: conn.peer,
            body: &body_initial,
            from: None,
            elsewhere: false,
        },
        &conn,
        &sock,
        &sink,
    );
    assert_eq!(conn.seq_in.lock().epoch(), Some(0x1111));

    // Once `udp_ok` is true and an epoch is established, an unauthenticated
    // `DGRAM_PING` must not overwrite `conn.seq_in.epoch`.
    conn.udp_ok.store(true, Ordering::Release);
    handle_datagram(
        super::datagram::IncomingDgram {
            kind: DGRAM_PING,
            peer: conn.peer,
            body: &body_spoof,
            from: None,
            elsewhere: false,
        },
        &conn,
        &sock,
        &sink,
    );
    assert_eq!(conn.seq_in.lock().epoch(), Some(0x1111));
    assert_ne!(conn.last_reprobe_ms.load(Ordering::Relaxed), 0);
}

#[cfg(not(miri))]
#[test]
fn public_conn_send_queue_max_scales_with_frame_max() {
    let (conn, _rx, _queued) = Conn::test_with_channel(PeerId([3; 16]), PeerId([4; 16]));
    assert_eq!(conn.send_queue_max(), 4 * MAX_FRAME);
    conn.scrub_as(Ipv4Addr::LOCALHOST, |_, _| None);
    assert_eq!(conn.frame_max(), PUBLIC_FRAME_MAX);
    assert_eq!(conn.send_queue_max(), 4 * PUBLIC_FRAME_MAX);
}

#[cfg(not(miri))]
#[test]
fn deliver_direct_dgrams_handles_single_stack_and_heap_batches() {
    struct CaptureSink {
        conn: Arc<Conn>,
        batches: std::sync::Mutex<Vec<usize>>,
        received: std::sync::Mutex<Vec<u8>>,
    }
    impl Sink for CaptureSink {
        fn connected(&self, _: &Arc<Conn>, _: String) -> bool {
            true
        }
        fn message(&self, _: &Arc<Conn>, _: Msg, _: bool) {}
        fn chan_data(&self, _: &Arc<Conn>, _: &str, _: u8, _: bool, data: &[u8]) {
            if let (Ok(mut batches), Ok(mut rx)) = (self.batches.lock(), self.received.lock()) {
                batches.push(1);
                rx.extend_from_slice(data);
            }
        }
        fn chan_data_batch(&self, items: &[super::sink::ChanDataItem<'_>]) {
            if let (Ok(mut batches), Ok(mut rx)) = (self.batches.lock(), self.received.lock()) {
                batches.push(items.len());
                for item in items {
                    rx.extend_from_slice(item.data);
                }
            }
        }
        fn disconnected(&self, _: &Arc<Conn>) {}
        fn knows(&self, _: PeerId) -> bool {
            true
        }
        fn upgradable(&self, _: PeerId) -> bool {
            false
        }
        fn conn(&self, peer: PeerId) -> Option<Arc<Conn>> {
            (peer == self.conn.peer).then(|| Arc::clone(&self.conn))
        }
        fn other_version(&self, _: PeerId, _: u16) {}
        fn log(&self, _: &str) {}
    }

    let (conn, _rx, _queued) = Conn::test_with_channel(PeerId([5; 16]), PeerId([6; 16]));
    let mesh_addr = conn.addr;
    let Ok(sock) = UdpSocket::bind("127.0.0.1:0") else {
        return;
    };
    let capture = Arc::new(CaptureSink {
        conn: Arc::clone(&conn),
        batches: std::sync::Mutex::new(Vec::new()),
        received: std::sync::Mutex::new(Vec::new()),
    });
    let sink: Arc<dyn Sink> = capture.clone();

    let make_pkt = |tag: u8| -> Vec<u8> {
        let mut buf = [0u8; 64];
        let n =
            super::types::encode_unreliable_chan(conn.peer, None, "s", 0, false, &[tag], &mut buf)
                .unwrap_or(0);
        buf.get(..n).unwrap_or(&[]).to_vec()
    };

    // Single datagram (stack 1-element slice).
    let p1 = make_pkt(1);
    super::datagram::deliver_direct_dgrams(&[(mesh_addr, &p1)], &sock, &sink);

    // Multi-datagram within UDP_RECV_BATCH (16 -> stack array).
    let pkts_small: Vec<Vec<u8>> = (10u8..26).map(make_pkt).collect();
    let refs_small: Vec<(SocketAddr, &[u8])> = pkts_small
        .iter()
        .map(|p| (mesh_addr, p.as_slice()))
        .collect();
    super::datagram::deliver_direct_dgrams(&refs_small, &sock, &sink);

    // Batch > UDP_RECV_BATCH (18 -> heap fallback).
    let pkts_large: Vec<Vec<u8>> = (30u8..48).map(make_pkt).collect();
    let refs_large: Vec<(SocketAddr, &[u8])> = pkts_large
        .iter()
        .map(|p| (mesh_addr, p.as_slice()))
        .collect();
    super::datagram::deliver_direct_dgrams(&refs_large, &sock, &sink);

    let batches = capture
        .batches
        .lock()
        .map(|b| b.clone())
        .unwrap_or_default();
    let got_len = capture.received.lock().map(|r| r.len()).unwrap_or(0);
    assert_eq!(batches, vec![1, 16, 18]);
    assert_eq!(got_len, 1 + 16 + 18);
}
