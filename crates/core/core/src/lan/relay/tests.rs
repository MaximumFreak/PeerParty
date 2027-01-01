use super::*;

/// The two ends key a connection between themselves: an offer or answer holds only
/// for its signer, the two ids, the stream and the connection it names, and what one
/// seals only the other opens, once and in order.
#[test]
fn only_the_two_ends_key_and_read_a_relayed_connection() {
    let (ka, kb, kc) = (
        public::IdentityKey::generate(),
        public::IdentityKey::generate(),
        public::IdentityKey::generate(),
    );
    let (a, b) = (PeerId::of_key(&ka.public()), PeerId::of_key(&kb.public()));
    let (stream, lost) = (7u64, ([1u8; 16], [2u8; 16]));
    let offer_eph = Ephemeral::new();
    let t = offer_transcript("g", a, b, stream, &offer_eph.blob, (&lost.0, &lost.1));
    let sig = ka.sign_relay(&t);
    assert!(public::relay_proves(&ka.public(), &sig, &t));
    assert!(
        !public::relay_proves(&kc.public(), &sig, &t),
        "another player's key"
    );
    assert!(
        !public::relay_proves(&ka.public(), &kc.sign_relay(&t), &t),
        "signed by another player"
    );
    for other in [
        offer_transcript("g", a, b, stream + 1, &offer_eph.blob, (&lost.0, &lost.1)),
        offer_transcript("g", b, a, stream, &offer_eph.blob, (&lost.0, &lost.1)),
        offer_transcript("g", a, b, stream, &offer_eph.blob, (&lost.1, &lost.0)),
        offer_transcript("h", a, b, stream, &offer_eph.blob, (&lost.0, &lost.1)),
    ] {
        assert!(!public::relay_proves(&ka.public(), &sig, &other));
    }
    // Not a mesh hello's proof either.
    assert!(!public::hello_proves(
        &ka.public(),
        &sig,
        "g",
        (a, &lost.0),
        (b, &lost.1)
    ));
    let answer_eph = Ephemeral::new();
    let at = answer_transcript("g", b, a, stream, &answer_eph.blob, &offer_eph.blob);
    assert!(public::relay_proves(&kb.public(), &kb.sign_relay(&at), &at));
    assert!(
        !public::relay_proves(&kb.public(), &kb.sign_relay(&at), &t),
        "an answer isn't an offer"
    );
    let ours = Keys::derive(&psk(a, b, stream), &offer_eph, &answer_eph.blob).unwrap();
    let theirs = Keys::derive(&psk(a, b, stream), &answer_eph, &offer_eph.blob).unwrap();
    let ad = stream.to_le_bytes();
    let sealed = ours.seal(0, &ad, b"mesh bytes");
    assert_eq!(
        theirs.open(0, &ad, &sealed).as_deref(),
        Some(&b"mesh bytes"[..])
    );
    assert!(
        theirs.open(1, &ad, &sealed).is_none(),
        "out of order or again"
    );
    assert!(ours.open(0, &ad, &sealed).is_none(), "our own, reflected");
    let mut bent = sealed.clone();
    bent[0] ^= 1;
    assert!(theirs.open(0, &ad, &bent).is_none());
    // Another stream's keys open nothing of this one's.
    let other = Keys::derive(&psk(a, b, stream + 1), &answer_eph, &offer_eph.blob).unwrap();
    assert!(other.open(0, &ad, &sealed).is_none());
    let mut offer = vec![OFFER];
    offer.extend_from_slice(&offer_eph.blob);
    offer.extend_from_slice(&lost.0);
    offer.extend_from_slice(&lost.1);
    offer.extend_from_slice(&sig);
    assert_eq!(
        parse_offer(&offer),
        Some((offer_eph.blob, lost.0, lost.1, sig))
    );
    assert!(parse_offer(&offer[..OFFER_LEN - 1]).is_none() && parse_answer(&offer).is_none());
}

#[test]
fn enqueue_end_bounds_tiny_frames_and_rolls_back_on_overflow_or_close() {
    let (tx, rx) = mpsc::channel();
    let queued = AtomicUsize::new(0);

    // Normal enqueue and dequeue charge/release the exact payload + overhead.
    assert!(enqueue_end(&tx, &queued, vec![1u8; 100]));
    assert_eq!(queued.load(Ordering::Relaxed), end_queue_charge(100));
    let got = rx.recv().unwrap();
    queued.fetch_sub(end_queue_charge(got.len()), Ordering::Relaxed);
    assert_eq!(queued.load(Ordering::Relaxed), 0);

    // Tiny (1-byte) frames still incur per-message overhead so they hit HOP_QUEUE_MAX
    // well before millions of Vec/node allocations accumulate.
    let one_byte_charge = end_queue_charge(1);
    let max_tiny = HOP_QUEUE_MAX / one_byte_charge;
    for _ in 0..max_tiny {
        assert!(enqueue_end(&tx, &queued, vec![0u8; 1]));
    }
    let at_cap = queued.load(Ordering::Relaxed);
    assert_eq!(at_cap, max_tiny * one_byte_charge);
    assert!(!enqueue_end(&tx, &queued, vec![0u8; 1]));
    assert_eq!(queued.load(Ordering::Relaxed), at_cap);

    // Drain everything and verify queued returns to 0.
    while let Ok(buf) = rx.try_recv() {
        queued.fetch_sub(end_queue_charge(buf.len()), Ordering::Relaxed);
    }
    assert_eq!(queued.load(Ordering::Relaxed), 0);

    // Receiver drop rolls back queued bytes cleanly.
    drop(rx);
    assert!(!enqueue_end(&tx, &queued, vec![2u8; 32]));
    assert_eq!(queued.load(Ordering::Relaxed), 0);
}

#[test]
fn shutdown_wakes_and_stops_waiting_relay_pump_while_lan_stays_alive() {
    let port = crate::test_ports::claim(1);
    let lan = crate::lan::Lan::start(crate::lan::Options {
        game: "test-relay-shutdown".into(),
        identity: crate::id::Identity::ephemeral("host"),
        discovery_port: port,
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: false,
        public_voice: None,
    })
    .expect("start lan");

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let mut client = TcpStream::connect(addr).expect("connect");
    let (server, _) = listener.accept().expect("accept");
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("read timeout");

    let key: EndKey = (PeerId([1; 16]), PeerId([2; 16]), 42);
    let (tx, rx) = mpsc::channel();
    let queued = Arc::new(AtomicUsize::new(0));
    let rx_keys = Arc::new(OnceLock::new());
    lan.inner.state.lock().relay.ends.insert(
        key,
        End {
            tx,
            queued: queued.clone(),
            rx_keys: Arc::clone(&rx_keys),
            crypt: Crypt::Offered(Ephemeral::new()),
        },
    );

    let (done_tx, done_rx) = mpsc::channel();
    let weak = Arc::downgrade(&lan.inner);
    let handle = thread::spawn(move || {
        pump(weak, key, addr, server, rx, queued, rx_keys);
        let _ = done_tx.send(());
    });

    // Push data so `pump` reads it and parks in `Out::Wait` on `inner.wake`.
    client.write_all(b"mesh-bytes").expect("write");
    thread::sleep(Duration::from_millis(25));

    // Keep `lan` alive (as `GLOBAL` does) while shutting it down.
    lan.shutdown();

    assert!(lan.inner.state.lock().relay.ends.is_empty());
    assert!(
        done_rx.recv_timeout(Duration::from_secs(3)).is_ok(),
        "relay pump stayed stuck after Lan::shutdown()"
    );
    let mut buf = [0u8; 16];
    let closed = matches!(client.read(&mut buf), Ok(0) | Err(_));
    assert!(closed, "loopback relay socket stayed open after shutdown");
    handle.join().expect("join relay pump");
    drop(lan);
}

#[test]
fn arrived_handles_missing_and_invalid_offered_and_keyed_ends() {
    let port = crate::test_ports::claim(1);
    let Ok(lan) = crate::lan::Lan::start(crate::lan::Options {
        game: "test-relay-arrived".into(),
        identity: crate::id::Identity::ephemeral("host"),
        discovery_port: port,
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: false,
        public_voice: None,
    }) else {
        panic!("start lan");
    };

    let hop = PeerId([1; 16]);
    let far = PeerId([2; 16]);
    let me = lan.me();
    let offered_key: EndKey = (hop, far, 100);
    let keyed_key: EndKey = (hop, far, 101);
    let missing_key: EndKey = (hop, far, 102);

    let (tx1, _rx1) = mpsc::channel();
    let (tx2, _rx2) = mpsc::channel();
    let keys = Keys::derive(&[7u8; 32], &Ephemeral::new(), &Ephemeral::new().blob);
    let Some(keys) = keys else {
        panic!("derive keys");
    };

    {
        let mut s = lan.inner.state.lock();
        s.relay.ends.insert(
            offered_key,
            End {
                tx: tx1,
                queued: Arc::new(AtomicUsize::new(0)),
                rx_keys: Arc::new(OnceLock::new()),
                crypt: Crypt::Offered(Ephemeral::new()),
            },
        );
        s.relay.ends.insert(
            keyed_key,
            End {
                tx: tx2,
                queued: Arc::new(AtomicUsize::new(0)),
                rx_keys: Arc::new(OnceLock::new()),
                crypt: Crypt::Keyed {
                    keys: Arc::new(keys),
                },
            },
        );
        // Enqueue invalid ANSWER for Offered, invalid DATA for Keyed, and unknown stream (missing).
        s.relay.inbox.push((
            hop,
            Msg::Relay {
                stream: offered_key.2,
                from: far,
                to: me,
                data: vec![ANSWER, 0, 1, 2],
            },
        ));
        s.relay.inbox.push((
            hop,
            Msg::Relay {
                stream: keyed_key.2,
                from: far,
                to: me,
                data: vec![DATA, 0xde, 0xad, 0xbe, 0xef],
            },
        ));
        s.relay.inbox.push((
            hop,
            Msg::Relay {
                stream: missing_key.2,
                from: far,
                to: me,
                data: vec![OFFER, 0, 1],
            },
        ));
        drain(&lan.inner, &mut s);
        assert!(!s.relay.ends.contains_key(&offered_key));
        assert!(!s.relay.ends.contains_key(&keyed_key));
        assert!(!s.relay.ends.contains_key(&missing_key));
    }

    lan.shutdown();
}
