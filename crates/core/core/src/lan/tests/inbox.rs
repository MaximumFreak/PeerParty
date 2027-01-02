//! Inbox, channel, traffic-reporting, and loopback tests split out from `lan::tests`.

use super::*;

fn packet(n: u8, len: usize) -> Packet {
    Packet {
        peer: PeerId([n; 16]),
        socket: "s".into(),
        channel: 0,
        data: vec![n; len],
        ordered: true,
    }
}

#[test]
fn inbox_drops_the_oldest_past_its_caps() {
    let mut inbox = Inbox::default();
    for n in 0..5 {
        inbox.push_capped(packet(n, 10), 3, 1000);
    }
    let kept: Vec<u8> = inbox.iter().map(|p| p.data[0]).collect();
    assert_eq!(kept, [2, 3, 4]);
    assert_eq!((inbox.bytes, inbox.dropped), (30, 2));

    let mut inbox = Inbox::default();
    inbox.push_capped(packet(1, 60), 100, 100);
    inbox.push_capped(packet(2, 60), 100, 100);
    assert_eq!(inbox.iter().map(|p| p.data[0]).collect::<Vec<_>>(), [2]);
    // One packet over the byte cap on its own is still kept.
    inbox.push_capped(packet(3, 500), 100, 100);
    assert_eq!(inbox.iter().map(|p| p.data[0]).collect::<Vec<_>>(), [3]);
    assert_eq!(inbox.bytes, 500);

    assert!(inbox.take(None, |_| true).is_some());
    assert_eq!((inbox.bytes, inbox.len, live_queues(&inbox)), (0, 0, 0));
    inbox.push(packet(4, 7));
    inbox.push(packet(5, 9));
    inbox.retain(|p| p.data[0] == 5);
    assert_eq!(inbox.bytes, 9);
    assert_eq!(inbox.per_peer.len(), 1);
    assert_eq!(inbox.per_peer[&PeerId([5; 16])], (1, 9));
}

/// A public player's packets stop at their share; the others' still go in, and the
/// share frees up as the game reads.
#[test]
fn a_strangers_share_of_the_inbox_is_bounded() {
    let mut inbox = Inbox::default();
    for _ in 0..10 {
        inbox.push_shared(packet(1, 10), 4, 1000);
    }
    assert_eq!((inbox.len, inbox.over_share), (4, 6), "count share");
    for _ in 0..3 {
        inbox.push_shared(packet(2, 400), 100, 1000);
    }
    assert_eq!(inbox.per_peer[&PeerId([2; 16])], (2, 800), "byte share");
    // A friend's packets aren't held to a share, and nothing was pushed out for them.
    for _ in 0..50 {
        inbox.push(packet(3, 10));
    }
    assert_eq!(inbox.len, 56);
    assert_eq!(inbox.dropped, 0);
    // Read one: there's room for one more.
    assert_eq!(
        inbox.take(None, |_| true).unwrap().peer,
        PeerId([1; 16]),
        "the oldest"
    );
    inbox.push_shared(packet(1, 10), 4, 1000);
    inbox.push_shared(packet(1, 10), 4, 1000);
    assert_eq!(inbox.per_peer[&PeerId([1; 16])].0, 4);
    assert_eq!(inbox.over_share, 8);
    // A first packet bigger than the byte share is still taken (as a lone one over
    // the inbox's cap is).
    inbox.push_shared(packet(4, 5000), 100, 1000);
    assert_eq!(inbox.per_peer[&PeerId([4; 16])], (1, 5000));
    assert_eq!(
        inbox.bytes,
        inbox.iter().map(|p| p.data.len()).sum::<usize>()
    );
}

/// Reads take the oldest packet of the sockets and channel asked for, whatever else
/// waits; the inbox's oldest still goes first when it is full.
#[test]
fn inbox_reads_by_socket_and_channel_in_arrival_order() {
    let p = |socket: &str, channel: u8, n: u8| Packet {
        peer: PeerId([n; 16]),
        socket: socket.into(),
        channel,
        data: vec![n],
        ordered: true,
    };
    let mut inbox = Inbox::default();
    // A channel nobody reads fills up first.
    for n in 0..100 {
        inbox.push(p("steam:p2p", 1, n));
    }
    inbox.push(p("steam:p2p", 0, 200));
    inbox.push(p("galaxy:p2p", 0, 201));
    inbox.push(p("steam:p2p", 0, 202));
    let steam = |s: &str| s.starts_with("steam:");
    assert_eq!(inbox.peek_len(Some(0), steam), Some(1));
    assert_eq!(inbox.take(Some(0), steam).unwrap().data, [200]);
    assert_eq!(inbox.take(Some(0), steam).unwrap().data, [202]);
    assert!(inbox.take(Some(0), steam).is_none());
    assert_eq!(
        inbox.take(None, |_| true).unwrap().data,
        [0],
        "any channel: the oldest"
    );
    assert_eq!(inbox.take(Some(0), |_| true).unwrap().data, [201]);
    assert_eq!((inbox.len, live_queues(&inbox)), (99, 1));
    // Full: the oldest anywhere goes, not the newest channel's.
    let mut inbox = Inbox::default();
    inbox.push_capped(p("a", 0, 1), 2, 1000);
    inbox.push_capped(p("b", 0, 2), 2, 1000);
    inbox.push_capped(p("b", 0, 3), 2, 1000);
    assert_eq!(inbox.iter().map(|p| p.data[0]).collect::<Vec<_>>(), [2, 3]);
    assert_eq!(live_queues(&inbox), 1);
}

/// A push wakes a thread waiting for packets (`Lan::wait_for_packet`) at once, not
/// when its wait runs out.
#[test]
fn a_push_wakes_a_waiting_reader() {
    let s = Arc::new(Mutex::new(Inbox::default()));
    let arrived = Arc::new(crate::sync::Condvar::new());
    let (s2, arrived2, start) = (s.clone(), arrived.clone(), Instant::now());
    let waiter = std::thread::spawn(move || {
        let mut g = s2.lock();
        g.waiting += 1;
        while g.len == 0 && start.elapsed() < Duration::from_secs(10) {
            g = arrived2.wait_timeout(g, Duration::from_secs(10)).0;
        }
        g.waiting -= 1;
        start.elapsed()
    });
    while s.lock().waiting == 0 {
        std::thread::yield_now();
    }
    {
        let mut g = s.lock();
        g.push(packet(1, 4));
        if g.waiting > 0 {
            arrived.notify_all();
        }
    }
    assert!(waiter.join().unwrap() < Duration::from_secs(5));
}

fn live_queues(inbox: &Inbox) -> usize {
    inbox.queues.values().filter(|q| !q.is_empty()).count()
}

/// A socket's emptied queue stays for its next packet, up to `KEPT_EMPTY_QUEUES` of them;
/// past that an emptied one goes, so new socket names can't pile up empty queues.
#[test]
fn inbox_keeps_a_bounded_number_of_emptied_queues() {
    let p = |socket: String| Packet {
        peer: PeerId([1; 16]),
        socket: socket.into(),
        channel: 0,
        data: vec![1],
        ordered: true,
    };
    let mut inbox = Inbox::default();
    inbox.push(p("steam:p2p".into()));
    assert!(inbox.take(None, |_| true).is_some());
    assert_eq!(inbox.queues.len(), 1, "kept for the next packet");
    inbox.push(p("steam:p2p".into()));
    assert_eq!(inbox.queues.len(), 1, "the same queue");
    assert!(inbox.take(None, |_| true).is_some());
    // Under Miri, keep iterations above KEPT_EMPTY_QUEUES without spending a minute interpreting 1,000 maps.
    let iterations = if cfg!(miri) {
        KEPT_EMPTY_QUEUES + 32
    } else {
        1000
    };
    for n in 0..iterations {
        inbox.push(p(format!("s{n}")));
        assert!(inbox.take(None, |_| true).is_some());
    }
    assert!(
        inbox.queues.len() <= KEPT_EMPTY_QUEUES + 1,
        "{} queues",
        inbox.queues.len()
    );
    assert_eq!((inbox.len, inbox.bytes, live_queues(&inbox)), (0, 0, 0));
}

#[test]
fn channel_hold_is_bounded() {
    let mut chan = Chan::new(ChanState::Pending, "s");
    assert!(chan.hold(0, true, &[1; 10], 2, 25));
    assert!(chan.hold(0, true, &[2; 10], 2, 25));
    assert!(!chan.hold(0, true, &[3; 1], 2, 25), "count cap");
    let mut chan = Chan::new(ChanState::Pending, "s");
    assert!(chan.hold(0, true, &[1; 20], 10, 25));
    assert!(!chan.hold(0, true, &[2; 6], 10, 25), "byte cap");
    assert!(chan.hold(0, true, &[2; 5], 10, 25));
    assert_eq!(chan.take_delayed().len(), 2);
    assert!(
        chan.hold(0, true, &[3; 25], 10, 25),
        "taking frees the hold"
    );
}

#[test]
fn channel_traffic_is_counted_and_reported_every_30_s() {
    let mut s = State::default();
    let peer = PeerId::random();
    let key = (peer, "steam:msg".to_string());
    s.insert_chan(key.clone(), Chan::new(ChanState::Open, key.1.as_str()));
    for _ in 0..2 {
        s.handle_chan(
            peer,
            Msg::ChanData {
                socket: "steam:msg".into(),
                channel: 0,
                reliable: true,
                data: vec![1, 2, 3],
            },
            true,
        );
    }
    assert_eq!(
        (s.chans[&key].traffic.got, s.chans[&key].traffic.got_bytes),
        (2, 6)
    );
    let t0 = Instant::now();
    assert!(
        s.traffic_report(t0).is_empty(),
        "the first call only starts the clock"
    );
    assert!(s.traffic_report(t0 + TRAFFIC_EVERY / 2).is_empty());
    let lines = s.traffic_report(t0 + TRAFFIC_EVERY);
    assert_eq!(lines.len(), 1, "{lines:?}");
    for part in [
        "lan traffic over the last 30.0 s with",
        "no longer connected",
        "steam:msg: sent 0 (0 B, the last never), got 2 (6 B",
        "2 packet(s) (6 B) wait unread",
    ] {
        assert!(lines[0].contains(part), "{part} in {}", lines[0]);
    }
    let t = s.chans[&key].traffic;
    assert_eq!((t.got, t.got_bytes), (0, 0), "counts start again");
    assert!(t.last_got.is_some(), "the times stay");
    // Unread packets keep the peer in the report; once read and quiet, it's left out.
    assert_eq!(s.traffic_report(t0 + TRAFFIC_EVERY * 2).len(), 1);
    while s.inbox.take(None, |_| true).is_some() {}
    assert!(s.traffic_report(t0 + TRAFFIC_EVERY * 3).is_empty());
    assert!(s.link_text(peer, t0, false).contains("steam:msg: sent 0"));
}

#[test]
fn spans_and_sizes_read_well() {
    assert_eq!(ago(Duration::from_millis(15)), "15 ms");
    assert_eq!(ago(Duration::from_millis(2_400)), "2400 ms");
    assert_eq!(ago(Duration::from_millis(12_340)), "12.3 s");
    assert_eq!(ago(Duration::from_secs(600)), "10 min");
    assert_eq!(size_text(512), "512 B");
    assert_eq!(size_text(4_200), "4.1 KB");
    assert_eq!(size_text(3 << 20), "3.0 MB");
}

#[test]
fn inbox_take_batch_single_queue_fast_path_and_multi_queue_order() {
    let peer = PeerId([9; 16]);
    let mk = |socket: &str, ch: u8, b: u8| Packet {
        peer,
        socket: socket.into(),
        channel: ch,
        data: vec![b],
        ordered: false,
    };

    // Single non-empty queue fast path.
    let mut inbox = Inbox::default();
    for b in 0..5u8 {
        inbox.push_quiet(mk("game", 0, b));
    }
    let mut out = Vec::new();
    assert_eq!(inbox.take_batch(Some(0), 3, |s| s == "game", &mut out), 3);
    assert_eq!(
        out.iter().map(|p| p.data[0]).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert_eq!(inbox.len, 2);
    assert_eq!(inbox.bytes, 2);
    assert_eq!(inbox.per_peer.get(&peer), Some(&(2, 2)));

    assert_eq!(inbox.take_batch(Some(0), 10, |s| s == "game", &mut out), 2);
    assert_eq!(
        out.iter().map(|p| p.data[0]).collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4]
    );
    assert_eq!(inbox.len, 0);
    assert_eq!(inbox.bytes, 0);
    assert!(!inbox.per_peer.contains_key(&peer));

    // Multi-queue fallback preserves global arrival order across sockets.
    inbox.push_quiet(mk("a", 0, 10));
    inbox.push_quiet(mk("b", 0, 11));
    inbox.push_quiet(mk("a", 0, 12));
    inbox.push_quiet(mk("b", 0, 13));
    out.clear();
    assert_eq!(inbox.take_batch(Some(0), 10, |_| true, &mut out), 4);
    assert_eq!(
        out.iter().map(|p| p.data[0]).collect::<Vec<_>>(),
        vec![10, 11, 12, 13]
    );
    assert_eq!(inbox.len, 0);

    // take_batch_where drains across multiple channels in arrival order while skipping excluded ones.
    inbox.push_quiet(mk("gns", 0, 20));
    inbox.push_quiet(mk("gns", 255, 99));
    inbox.push_quiet(mk("gns", 2, 21));
    inbox.push_quiet(mk("gns", 1, 22));
    out.clear();
    assert_eq!(
        inbox.take_batch_where(10, |ch, s| ch != 255 && s == "gns", &mut out),
        3
    );
    assert_eq!(
        out.iter()
            .map(|p| (p.channel, p.data[0]))
            .collect::<Vec<_>>(),
        vec![(0, 20), (2, 21), (1, 22)]
    );
    assert_eq!(inbox.len, 1);
    let ctrl = inbox.take(Some(255), |s| s == "gns").unwrap();
    assert_eq!(ctrl.data, vec![99]);
    assert_eq!(inbox.len, 0);
}

#[test]
fn chan_data_interns_socket_arc_across_packets() {
    let peer = PeerId([4; 16]);
    let mut s = State::default();
    let key = (peer, "steam:p2p".to_string());
    s.insert_chan(key.clone(), Chan::new(ChanState::Open, key.1.as_str()));
    let now = Instant::now();
    assert_eq!(
        s.handle_chan_data_at(
            crate::lan::channel::IncomingChanData {
                from: peer,
                socket: "steam:p2p",
                channel: 0,
                data: b"one",
                ordered: false,
                is_stranger: false,
            },
            now,
            false,
        ),
        crate::lan::channel::ChanDataOutcome::Pushed,
    );
    assert_eq!(
        s.handle_chan_data_at(
            crate::lan::channel::IncomingChanData {
                from: peer,
                socket: "steam:p2p",
                channel: 0,
                data: b"two",
                ordered: false,
                is_stranger: false,
            },
            now,
            false,
        ),
        crate::lan::channel::ChanDataOutcome::Pushed,
    );
    let p1 = s.inbox.take(Some(0), |_| true).unwrap();
    let p2 = s.inbox.take(Some(0), |_| true).unwrap();
    let chan_arc = &s.chans[&key].socket;
    assert!(Arc::ptr_eq(&p1.socket, chan_arc));
    assert!(Arc::ptr_eq(&p2.socket, chan_arc));
    assert_eq!(s.chans[&key].traffic.got, 2);
    assert_eq!(s.chans[&key].traffic.last_got, Some(now));
}

#[test]
fn loopback_channel_delivers_held_and_live_packets() {
    let port = crate::test_ports::claim(1);
    let lan = Lan::start(Options {
        game: "test-loopback".into(),
        identity: Identity::ephemeral("host"),
        discovery_port: port,
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: false,
        public_voice: None,
    })
    .expect("start");
    let me = lan.me();

    // auto_accept = false does not open a new loopback channel.
    assert_eq!(
        lan.send(
            me,
            "steam:p2p:gs",
            0,
            b"nope",
            crate::SendOpts::RELIABLE_NO_ACCEPT,
        ),
        SendResult::NoChannel
    );

    // Oversized loopback payload is dropped cleanly.
    let huge = vec![0u8; crate::wire::MAX_FRAME];
    assert_eq!(
        lan.send(me, "steam:p2p:gs", 0, &huge, crate::SendOpts::RELIABLE,),
        SendResult::Dropped
    );

    // Client -> in-process game server: first packet holds and emits ChanRequest.
    assert_eq!(
        lan.send(
            me,
            "steam:p2p:gs",
            0,
            b"hello-gs",
            crate::SendOpts::RELIABLE,
        ),
        SendResult::Held
    );
    assert!(
        lan.receive_where(Some(0), |s| s == "steam:p2p:gs")
            .is_none()
    );
    let events = lan.poll();
    assert!(events.iter().any(|e| matches!(
        e,
        Event::ChanRequest { peer, socket } if *peer == me && socket == "steam:p2p:gs"
    )));

    // Accepting the loopback channel opens it and flushes the held packet into the inbox.
    lan.accept(me, "steam:p2p:gs");
    let pkt = lan
        .receive_where(Some(0), |s| s == "steam:p2p:gs")
        .expect("held packet delivered");
    assert_eq!(pkt.peer, me);
    assert_eq!(pkt.data, b"hello-gs");
    assert!(pkt.ordered);

    // Subsequent sends deliver immediately (reliable and unreliable).
    assert_eq!(
        lan.send(me, "steam:p2p:gs", 0, b"ping", crate::SendOpts::UNRELIABLE,),
        SendResult::Sent
    );
    let pkt2 = lan
        .receive_where(Some(0), |s| s == "steam:p2p:gs")
        .expect("live packet delivered");
    assert_eq!(pkt2.data, b"ping");
    assert!(!pkt2.ordered);

    // Traffic report labels the self-channel as loopback rather than disconnected.
    let desc = lan.describe_link(me);
    assert!(desc.contains("(loopback)"), "unexpected link text: {desc}");

    // Receiver pre-accepting before sender's first packet opens immediately on send.
    lan.accept(me, "steam:p2p:gc");
    assert_eq!(
        lan.send(
            me,
            "steam:p2p:gc",
            0,
            b"reply-gc",
            crate::SendOpts::RELIABLE,
        ),
        SendResult::Sent
    );
    let reply = lan
        .receive_where(Some(0), |s| s == "steam:p2p:gc")
        .expect("pre-accepted reply delivered");
    assert_eq!(reply.peer, me);
    assert_eq!(reply.data, b"reply-gc");

    // Closing drops the channel cleanly and allows reopening.
    lan.close(me, Some("steam:p2p:gs"));
    assert!(lan.channel_info(me, "steam:p2p:gs").is_none());
    assert_eq!(
        lan.send(me, "steam:p2p:gs", 0, b"reopen", crate::SendOpts::RELIABLE,),
        SendResult::Held
    );
}

#[test]
fn inbox_take_batch_where_high_queue_counts_preserve_strict_arrival_order() {
    // Under Miri, keep one case above KEPT_EMPTY_QUEUES without interpreting ~2,000 packets.
    let queue_counts: &[usize] = if cfg!(miri) {
        &[16, KEPT_EMPTY_QUEUES + 8]
    } else {
        &[64, 256]
    };
    let per_queue = if cfg!(miri) { 3usize } else { 6usize };
    for &q in queue_counts {
        let mut inbox = Inbox::default();
        let sockets: Vec<Arc<str>> = (0..q).map(|i| Arc::from(format!("sock:{i}"))).collect();
        let total = q * per_queue;
        let mut expected_bytes = 0usize;
        for seq in 0..total {
            let peer = PeerId([(seq % 7) as u8; 16]);
            let socket = Arc::clone(&sockets[(seq * 37) % q]);
            let ch = (seq % 3) as u8;
            let mut data = (seq as u32).to_le_bytes().to_vec();
            data.resize(4 + (seq % 11), seq as u8);
            expected_bytes += data.len();
            inbox.push_quiet(Packet {
                peer,
                socket,
                channel: ch,
                data,
                ordered: false,
            });
        }
        assert_eq!(inbox.len, total);
        assert_eq!(inbox.bytes, expected_bytes);

        let mut drained_all = Vec::with_capacity(total);
        let mut batch = Vec::new();
        while inbox.len > 0 {
            batch.clear();
            let n = inbox.take_batch_where(512, |_, _| true, &mut batch);
            assert!(n > 0);
            assert_eq!(n, batch.len());
            drained_all.append(&mut batch);
        }

        assert_eq!(drained_all.len(), total);
        for (expected_seq, pkt) in drained_all.iter().enumerate() {
            let seq = u32::from_le_bytes([pkt.data[0], pkt.data[1], pkt.data[2], pkt.data[3]]);
            assert_eq!(seq as usize, expected_seq, "Q={q} broke global FIFO order");
        }
        assert_eq!(inbox.len, 0);
        assert_eq!(inbox.bytes, 0);
        assert!(inbox.per_peer.is_empty());
        assert!(inbox.queues.len() <= KEPT_EMPTY_QUEUES);
    }
}

#[test]
fn inbox_take_batch_where_accounts_correctly_under_eviction_and_bursts() {
    let mut inbox = Inbox::default();
    let max_n = 128usize;
    let max_bytes = 4096usize;
    let sockets: Vec<Arc<str>> = (0..16).map(|i| Arc::from(format!("burst:{i}"))).collect();
    let mut out = Vec::new();

    for round in 0..8usize {
        for i in 0..80usize {
            let seq = (round * 80 + i) as u32;
            let peer = PeerId([((i + round) % 5) as u8; 16]);
            let len = 32 + ((i * 19) % 160);
            let mut data = seq.to_le_bytes().to_vec();
            data.resize(len, round as u8);
            inbox.push_capped(
                Packet {
                    peer,
                    socket: Arc::clone(&sockets[i % sockets.len()]),
                    channel: (i % 4) as u8,
                    data,
                    ordered: false,
                },
                max_n,
                max_bytes,
            );
        }
        // Drain a partial batch across multiple queues.
        out.clear();
        let n = inbox.take_batch_where(23, |ch, _| ch != 3, &mut out);
        assert_eq!(n, out.len());
        let mut prev_seq = None;
        for pkt in &out {
            let seq = u32::from_le_bytes([pkt.data[0], pkt.data[1], pkt.data[2], pkt.data[3]]);
            if let Some(prev) = prev_seq {
                assert!(seq > prev, "non-ascending seq {seq} after {prev}");
            }
            prev_seq = Some(seq);
        }
        // Verify exact accounting invariants against raw queues.
        let mut raw_len = 0usize;
        let mut raw_bytes = 0usize;
        let mut raw_peer: HashMap<PeerId, (usize, usize)> = HashMap::new();
        for (_, p) in inbox.queues.values().flatten() {
            raw_len += 1;
            raw_bytes += p.data.len();
            let e = raw_peer.entry(p.peer).or_default();
            e.0 += 1;
            e.1 += p.data.len();
        }
        assert_eq!(inbox.len, raw_len);
        assert_eq!(inbox.bytes, raw_bytes);
        assert_eq!(inbox.per_peer, raw_peer);
    }

    assert!(inbox.dropped > 0);
    // Final full drain leaves zeroed counters and no negative/underflow artifacts.
    out.clear();
    inbox.take_batch_where(1024, |_, _| true, &mut out);
    assert_eq!(inbox.len, 0);
    assert_eq!(inbox.bytes, 0);
    assert!(inbox.per_peer.is_empty());
}

#[test]
fn inbox_take_batch_where_respects_kept_empty_queues_and_mid_drain_emptying() {
    let mut inbox = Inbox::default();
    let peer = PeerId([3; 16]);
    // Insert KEPT_EMPTY_QUEUES + 12 distinct queues, some with 1 packet, some with 3,
    // and pre-populate some empty queues.
    let total_queues = KEPT_EMPTY_QUEUES + 12;
    for i in 0..total_queues {
        let sock: Arc<str> = Arc::from(format!("q:{i}"));
        let count = if i % 5 == 0 {
            0
        } else if i % 2 == 0 {
            1
        } else {
            3
        };
        if count == 0 {
            inbox.queues.insert((0, sock), VecDeque::new());
            continue;
        }
        for j in 0..count {
            let seq = (i * 10 + j) as u32;
            inbox.push_quiet(Packet {
                peer,
                socket: Arc::clone(&sock),
                channel: 0,
                data: seq.to_le_bytes().to_vec(),
                ordered: false,
            });
        }
    }

    // Drain everything in small batches so many queues empty mid-drain.
    let mut out = Vec::new();
    let expected_len = inbox.len;
    let mut prev_seq = None;
    let mut total_drained = 0usize;
    while inbox.len > 0 {
        out.clear();
        let n = inbox.take_batch_where(7, |_, _| true, &mut out);
        assert!(n > 0);
        for pkt in &out {
            let seq = u32::from_le_bytes([pkt.data[0], pkt.data[1], pkt.data[2], pkt.data[3]]);
            if let Some(prev) = prev_seq {
                assert!(seq > prev);
            }
            prev_seq = Some(seq);
        }
        total_drained += n;
    }

    assert_eq!(total_drained, expected_len);
    assert_eq!(inbox.len, 0);
    assert_eq!(inbox.bytes, 0);
    assert!(inbox.per_peer.is_empty());
    // Should prune excess queues down to KEPT_EMPTY_QUEUES without dangling non-empty ones.
    assert_eq!(live_queues(&inbox), 0);
    assert!(
        inbox.queues.len() <= KEPT_EMPTY_QUEUES,
        "expected <= {KEPT_EMPTY_QUEUES} kept empty queues, got {}",
        inbox.queues.len()
    );
}

#[test]
fn inbox_take_batch_where_handles_dropped_peer_mid_drain() {
    let mut inbox = Inbox::default();
    let p_keep = PeerId([1; 16]);
    let p_drop = PeerId([2; 16]);
    for seq in 0..40u32 {
        let peer = if seq % 2 == 0 { p_keep } else { p_drop };
        let sock: Arc<str> = Arc::from(format!("peer:{}", seq % 8));
        inbox.push_quiet(Packet {
            peer,
            socket: sock,
            channel: 0,
            data: seq.to_le_bytes().to_vec(),
            ordered: false,
        });
    }

    // Drain first 10 packets, then simulate dropping p_drop via retain, then drain the rest.
    let mut out = Vec::new();
    assert_eq!(inbox.take_batch_where(10, |_, _| true, &mut out), 10);
    inbox.retain(|p| p.peer != p_drop);
    assert_eq!(inbox.per_peer.len(), 1);
    assert!(inbox.per_peer.contains_key(&p_keep));

    out.clear();
    let rest = inbox.take_batch_where(100, |_, _| true, &mut out);
    assert_eq!(rest, 15);
    assert_eq!(inbox.len, 0);
    assert_eq!(inbox.bytes, 0);
    assert!(inbox.per_peer.is_empty());
    let mut prev = None;
    for pkt in &out {
        let seq = u32::from_le_bytes([pkt.data[0], pkt.data[1], pkt.data[2], pkt.data[3]]);
        assert_eq!(seq % 2, 0);
        if let Some(p) = prev {
            assert!(seq > p);
        }
        prev = Some(seq);
    }
}

fn assert_inbox_counters_match_queues(inbox: &Inbox) {
    let mut expected_len = 0usize;
    let mut expected_bytes = 0usize;
    let mut expected_per_peer: HashMap<PeerId, (usize, usize)> = HashMap::new();
    for (_, p) in inbox.queues.values().flatten() {
        expected_len += 1;
        expected_bytes += p.data.len();
        let entry = expected_per_peer.entry(p.peer).or_default();
        entry.0 += 1;
        entry.1 += p.data.len();
    }
    assert_eq!(inbox.len, expected_len, "len mismatch");
    assert_eq!(inbox.bytes, expected_bytes, "bytes mismatch");
    assert_eq!(inbox.per_peer, expected_per_peer, "per_peer mismatch");
    assert!(
        inbox.per_peer.values().all(|(n, _)| *n > 0),
        "zero-count entry left in per_peer"
    );
    assert!(
        inbox.queues.values().all(|q| !q.is_empty()),
        "empty queue left after retain"
    );
}

#[test]
fn inbox_retain_noop_and_full_drain() {
    let mut inbox = Inbox::default();
    let sockets: Vec<Arc<str>> = (0..4).map(|i| Arc::from(format!("sock:{i}"))).collect();
    for i in 0..32usize {
        inbox.push_quiet(Packet {
            peer: PeerId([(i % 4) as u8; 16]),
            socket: Arc::clone(&sockets[i % sockets.len()]),
            channel: (i % 3) as u8,
            data: vec![i as u8; (i % 17) + 1],
            ordered: i % 2 == 0,
        });
    }
    let before = (inbox.len, inbox.bytes, inbox.per_peer.clone());

    // No-op retain preserves every packet and counter untouched.
    inbox.retain(|_| true);
    assert_eq!((inbox.len, inbox.bytes, inbox.per_peer.clone()), before);
    assert_inbox_counters_match_queues(&inbox);

    // Full drain empties queues, counters, and per_peer without underflow.
    inbox.retain(|_| false);
    assert_eq!((inbox.len, inbox.bytes), (0, 0));
    assert!(inbox.per_peer.is_empty());
    assert!(inbox.queues.is_empty());
    assert_inbox_counters_match_queues(&inbox);
}

#[test]
fn inbox_retain_large_session_and_dropped_connections() {
    let mut inbox = Inbox::default();
    let num_peers = if cfg!(miri) { 8usize } else { 16usize };
    let num_sockets = if cfg!(miri) { 8usize } else { 16usize };
    let num_channels = num_sockets * 4;
    let initial_packets = if cfg!(miri) { 128usize } else { 2_048usize };
    let burst_packets = if cfg!(miri) { 32usize } else { 256usize };
    let sockets: Vec<Arc<str>> = (0..num_sockets)
        .map(|i| Arc::from(format!("s:{i}")))
        .collect();

    // Populate packets across all (channel, socket) queues and peers.
    for i in 0..initial_packets {
        let ch = (i % 4) as u8;
        let sock = Arc::clone(&sockets[(i / 4) % sockets.len()]);
        inbox.push_quiet(Packet {
            peer: PeerId([(i % num_peers) as u8; 16]),
            socket: sock,
            channel: ch,
            data: vec![i as u8; (i % 64) + 8],
            ordered: i % 3 != 0,
        });
    }
    assert_eq!(inbox.queues.len(), num_channels);
    assert_inbox_counters_match_queues(&inbox);

    // Close individual channels repeatedly while packets remain active.
    for drop_ch in 0..4u8 {
        let drop_sock = format!("s:{drop_ch}");
        inbox.retain(|p| !(p.channel == drop_ch && p.socket.as_ref() == drop_sock));
        assert_inbox_counters_match_queues(&inbox);
    }

    // Disconnect half the peers mid-burst while the remaining peers stay active.
    for p in 0..num_peers {
        if p % 2 == 0 {
            let dead = PeerId([p as u8; 16]);
            inbox.retain(|pkt| pkt.peer != dead);
            assert!(!inbox.per_peer.contains_key(&dead));
            assert_inbox_counters_match_queues(&inbox);
        }
    }

    // Mix new bursts with further disconnects and partial channel drops.
    for i in 0..burst_packets {
        let peer_id = ((i % (num_peers / 2)) * 2 + 1) as u8;
        inbox.push_quiet(Packet {
            peer: PeerId([peer_id; 16]),
            socket: Arc::clone(&sockets[i % sockets.len()]),
            channel: (i % 4) as u8,
            data: vec![0xaa; 32],
            ordered: false,
        });
    }
    inbox.retain(|p| p.ordered);
    assert_inbox_counters_match_queues(&inbox);

    // Drain remaining packets completely.
    inbox.retain(|_| false);
    assert_eq!((inbox.len, inbox.bytes), (0, 0));
    assert!(inbox.per_peer.is_empty());
    assert!(inbox.queues.is_empty());
}

#[test]
fn has_unread_from_respects_per_peer_fast_path_and_socket_match() {
    let mut inbox = Inbox::default();
    let p1 = PeerId([1; 16]);
    let p2 = PeerId([2; 16]);

    // Case 1: Peer has 0 unread packets (even when another peer has packets queued).
    inbox.push_quiet(Packet {
        peer: p2,
        socket: Arc::from("game"),
        channel: 0,
        data: vec![1, 2, 3],
        ordered: true,
    });
    assert!(!inbox.has_unread_from(p1, "game"));
    assert!(inbox.has_unread_from(p2, "game"));

    // Case 2: Peer has unread packet on the same socket -> true.
    inbox.push_quiet(Packet {
        peer: p1,
        socket: Arc::from("game"),
        channel: 1,
        data: vec![4, 5],
        ordered: false,
    });
    assert!(inbox.has_unread_from(p1, "game"));

    // Case 3: Peer has unread packet only on a different socket -> false.
    assert!(!inbox.has_unread_from(p1, "voice"));
    inbox.push_quiet(Packet {
        peer: p1,
        socket: Arc::from("voice"),
        channel: 0,
        data: vec![6],
        ordered: false,
    });
    assert!(inbox.has_unread_from(p1, "voice"));

    // Case 4: After draining/popping unread packets -> false.
    assert!(inbox.take(Some(1), |s| s == "game").is_some());
    assert!(!inbox.has_unread_from(p1, "game"));
    assert!(inbox.has_unread_from(p1, "voice"));

    assert!(inbox.take(Some(0), |s| s == "voice").is_some());
    assert!(!inbox.has_unread_from(p1, "voice"));
    assert!(!inbox.per_peer.contains_key(&p1));
}

#[test]
fn drop_from_peer_socket_skips_missing_and_preserves_other_entries() {
    let mut inbox = Inbox::default();
    let p1 = PeerId([1; 16]);
    let p2 = PeerId([2; 16]);
    let p3 = PeerId([3; 16]);

    // p1 on game (2 channels) and voice; p2 on game.
    inbox.push_quiet(Packet {
        peer: p1,
        socket: Arc::from("game"),
        channel: 0,
        data: vec![1, 2],
        ordered: true,
    });
    inbox.push_quiet(Packet {
        peer: p1,
        socket: Arc::from("game"),
        channel: 1,
        data: vec![3, 4, 5],
        ordered: false,
    });
    inbox.push_quiet(Packet {
        peer: p1,
        socket: Arc::from("voice"),
        channel: 0,
        data: vec![6],
        ordered: false,
    });
    inbox.push_quiet(Packet {
        peer: p2,
        socket: Arc::from("game"),
        channel: 0,
        data: vec![7, 8, 9, 10],
        ordered: true,
    });

    // Peer with 0 packets is an O(1) no-op.
    inbox.drop_from_peer_socket(p3, "game");
    assert_eq!(inbox.len, 4);
    assert_inbox_counters_match_queues(&inbox);

    // Dropping (p1, game) removes both p1 game packets and leaves (p1, voice) and (p2, game).
    inbox.drop_from_peer_socket(p1, "game");
    assert_eq!(inbox.len, 2);
    assert!(!inbox.has_unread_from(p1, "game"));
    assert!(inbox.has_unread_from(p1, "voice"));
    assert!(inbox.has_unread_from(p2, "game"));
    assert_inbox_counters_match_queues(&inbox);

    // Dropping remaining (p1, voice) removes p1 from per_peer and keeps (p2, game).
    inbox.drop_from_peer_socket(p1, "voice");
    assert_eq!(inbox.len, 1);
    assert!(!inbox.per_peer.contains_key(&p1));
    assert!(inbox.has_unread_from(p2, "game"));
    assert_inbox_counters_match_queues(&inbox);
}
