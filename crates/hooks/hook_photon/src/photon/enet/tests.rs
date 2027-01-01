use super::*;

/// Delivers every datagram from `a` to `b` (optionally dropping some).
fn pump(from: &mut Peer, to: &mut Peer, now: i64, drop: impl Fn(usize) -> bool) -> usize {
    let dgs = from.flush(now);
    let n = dgs.len();
    for (i, d) in dgs.into_iter().enumerate() {
        if drop(i) {
            continue;
        }
        let (h, cmds) = parse(&d).unwrap();
        to.handle(&h, cmds, now);
    }
    n
}

fn pair() -> (Peer, Peer) {
    let mut client = Peer::connect(0x1234_5678, 2, 0);
    let first = client.flush(0);
    let (h, cmds) = parse(&first[0]).unwrap();
    assert_eq!(h.peer_id, -1);
    let mut server = Peer::accept(&h, &cmds, 7, 0).unwrap();
    server.handle(&h, cmds, 0);
    pump(&mut server, &mut client, 1, |_| false);
    assert_eq!(client.state, State::Connected);
    assert_eq!(client.peer_id, 7);
    assert_eq!(server.state, State::Connecting);
    pump(&mut client, &mut server, 2, |_| false);
    assert_eq!(server.state, State::Connected);
    (client, server)
}

#[test]
fn datagram_round_trip_and_crc() {
    let mut c = Cmd::new(ct::FRAGMENT, 1, FLAG_RELIABLE);
    c.seq = 3;
    c.frag_start = 3;
    c.frag_count = 2;
    c.frag_total = 10;
    c.payload = vec![1, 2, 3];
    let mut a = Cmd::new(ct::ACK, 0, 0);
    a.ack_seq = 9;
    a.ack_time = 77;
    for crc in [false, true] {
        let h = Header {
            peer_id: 5,
            crc,
            sent_time: 100,
            challenge: 42,
        };
        let d = build(&h, &[c.clone(), a.clone()]);
        assert_eq!(parse(&d).unwrap(), (h, vec![c.clone(), a.clone()]));
        if crc {
            let mut bad = d.clone();
            *bad.last_mut().unwrap() ^= 1;
            assert!(parse(&bad).is_err());
        }
    }
    // Header layout per Luxon: id, type, count, time, challenge.
    let d = build(
        &Header {
            peer_id: -1,
            crc: false,
            sent_time: 1,
            challenge: 2,
        },
        &[],
    );
    assert_eq!(d, [0xFF, 0xFF, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2]);
    assert!(parse(&d[..11]).is_err());
    assert!(parse(&[0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
}

#[test]
fn handshake_and_ordered_reliable_delivery() {
    let (mut client, mut server) = pair();
    for i in 0..5u8 {
        assert!(client.send(0, &[i], true, false));
    }
    pump(&mut client, &mut server, 10, |_| false);
    let got: Vec<u8> = std::iter::from_fn(|| server.dispatch())
        .map(|d| d.payload[0])
        .collect();
    assert_eq!(got, [0, 1, 2, 3, 4]);
    // Wrong challenge is ignored.
    let d = build(
        &Header {
            peer_id: 7,
            crc: false,
            sent_time: 0,
            challenge: 1,
        },
        &[],
    );
    let (h, cmds) = parse(&d).unwrap();
    server.handle(&h, cmds, 11);
    assert_eq!(server.last_receive, 10);
}

#[test]
fn lost_reliable_is_resent_and_order_kept() {
    let (mut client, mut server) = pair();
    client.send(0, b"a", true, false);
    pump(&mut client, &mut server, 10, |_| true); // lost
    client.send(0, b"b", true, false);
    pump(&mut client, &mut server, 20, |_| false);
    assert_eq!(server.dispatch(), None, "b must wait for a");
    pump(&mut server, &mut client, 21, |_| false); // ack for b
    pump(&mut client, &mut server, 400, |_| false); // resend of a
    assert_eq!(server.dispatch().unwrap().payload, b"a");
    assert_eq!(server.dispatch().unwrap().payload, b"b");
    assert_eq!(server.dispatch(), None);
}

#[test]
fn fragments_reassemble_both_ways() {
    let (mut client, mut server) = pair();
    let big: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
    client.send(1, &big, true, false);
    client.send(1, b"after", true, false);
    let n = pump(&mut client, &mut server, 10, |_| false);
    assert!(n >= 5);
    assert_eq!(server.dispatch().unwrap().payload, big);
    assert_eq!(server.dispatch().unwrap().payload, b"after");
    server.send(0, &big, true, true);
    pump(&mut server, &mut client, 11, |_| false);
    assert_eq!(client.dispatch().unwrap().payload, big);
}

fn frag(seq: u32, run: (u32, u32, u32), no: u32, off: u32, len: usize) -> Cmd {
    let mut c = Cmd::new(ct::FRAGMENT, 0, FLAG_RELIABLE);
    (
        c.seq,
        c.frag_start,
        c.frag_count,
        c.frag_total,
        c.frag_no,
        c.frag_off,
    ) = (seq, run.0, run.1, run.2, no, off);
    c.payload = vec![7; len];
    c
}

/// Fragments that disagree about their run, and a whole command where a fragment
/// should be, were copied past the end of the buffer: a panic that ended the server.
#[test]
fn fragments_that_disagree_arent_put_together() {
    let h = Header {
        peer_id: 7,
        crc: false,
        sent_time: 5,
        challenge: 0x1234_5678,
    };
    let (_c, mut s) = pair();
    s.handle(
        &h,
        vec![
            frag(1, (1, 2, 1000), 0, 900, 100),
            frag(2, (1, 2, 10), 1, 0, 10),
        ],
        5,
    );
    assert_eq!(s.dispatch(), None);

    let (_c, mut s) = pair();
    let mut whole = Cmd::new(ct::RELIABLE, 0, FLAG_RELIABLE);
    whole.seq = 2;
    whole.payload = vec![1; 1000];
    s.handle(&h, vec![whole, frag(1, (1, 2, 10), 0, 0, 10)], 5);
    assert_eq!(s.dispatch(), None);

    // The same fragments, agreeing, are a message.
    let (_c, mut s) = pair();
    s.handle(
        &h,
        vec![
            frag(2, (1, 2, 20), 1, 10, 10),
            frag(1, (1, 2, 20), 0, 0, 10),
        ],
        5,
    );
    assert_eq!(s.dispatch().unwrap().payload, vec![7; 20]);

    // A fragment run assembled behind a missing earlier sequence ignores late
    // retransmits of its tail fragments instead of leaving orphans in in_reliable.
    let (_c, mut s) = pair();
    s.handle(
        &h,
        vec![
            frag(2, (2, 2, 20), 0, 0, 10),
            frag(3, (2, 2, 20), 1, 10, 10),
        ],
        5,
    );
    s.handle(&h, vec![frag(3, (2, 2, 20), 1, 10, 10)], 6);
    let mut first = Cmd::new(ct::RELIABLE, 0, FLAG_RELIABLE);
    first.seq = 1;
    first.payload = vec![1; 4];
    s.handle(&h, vec![first], 7);
    assert_eq!(s.dispatch().unwrap().payload, vec![1; 4]);
    assert_eq!(s.dispatch().unwrap().payload, vec![7; 20]);
    assert_eq!(s.holding(), 0);
}

#[test]
fn a_peer_holding_too_much_is_dropped() {
    let h = Header {
        peer_id: 7,
        crc: false,
        sent_time: 5,
        challenge: 0x1234_5678,
    };
    let (_c, mut s) = pair();
    // Sequence 1 never comes, so everything after it waits: on two channels, more
    // than the limit in all.
    let each = 60_000;
    for i in 0..(HOLD_MAX / each + 2) as u32 {
        let mut c = Cmd::new(ct::RELIABLE, (i % 2) as u8, FLAG_RELIABLE);
        c.seq = 2 + i / 2;
        c.payload = vec![0; each];
        s.handle(&h, vec![c], 5);
    }
    assert_eq!(s.state, State::Disconnected);
    assert_eq!(s.holding(), 0);

    // A client in step can send many times the limit.
    let (mut client, mut server) = pair();
    let big = vec![3u8; 400_000];
    for i in 0..(3 * HOLD_MAX / big.len()) as i64 {
        client.send(0, &big, true, false);
        pump(&mut client, &mut server, 10 + i, |_| false);
        assert_eq!(server.dispatch().unwrap().payload.len(), big.len());
        pump(&mut server, &mut client, 10 + i, |_| false);
    }
    assert_eq!(server.state, State::Connected);
}

#[test]
fn unreliable_and_unsequenced() {
    let (mut client, mut server) = pair();
    client.send(0, b"u1", false, false);
    client.send(0, b"u2", false, false);
    client.send(0, b"s1", false, true);
    pump(&mut client, &mut server, 10, |_| false);
    let got: Vec<Vec<u8>> = std::iter::from_fn(|| server.dispatch())
        .map(|d| d.payload)
        .collect();
    assert_eq!(got, [b"s1".to_vec(), b"u1".to_vec(), b"u2".to_vec()]);
    // A duplicate of an old unreliable is dropped.
    let mut c = Cmd::new(ct::UNRELIABLE, 0, 0);
    c.unrel_seq = 1;
    c.payload = b"dup".to_vec();
    let d = build(
        &Header {
            peer_id: 7,
            crc: false,
            sent_time: 0,
            challenge: 0x1234_5678,
        },
        &[c],
    );
    let (h, cmds) = parse(&d).unwrap();
    server.handle(&h, cmds, 11);
    assert_eq!(server.dispatch(), None);
}

/// Unsequenced group numbers can wrap: the window follows them past u32::MAX, a
/// group seen once is dropped the second time, an old one is dropped.
#[test]
fn unsequenced_groups_wrap() {
    let (_, mut server) = pair();
    let mut t = 20;
    let mut send = |server: &mut Peer, g: u32| {
        let mut c = Cmd::new(ct::UNSEQUENCED, 0, 0);
        c.flags |= FLAG_UNSEQUENCED;
        c.group = g;
        c.payload = g.to_le_bytes().to_vec();
        let d = build(
            &Header {
                peer_id: 7,
                crc: false,
                sent_time: 0,
                challenge: 0x1234_5678,
            },
            &[c],
        );
        let (h, cmds) = parse(&d).unwrap();
        t += 1;
        server.handle(&h, cmds, t);
        std::iter::from_fn(|| server.dispatch()).count()
    };
    // Up to the top in jumps of less than half the number space.
    assert_eq!(send(&mut server, 0x7000_0000), 1);
    assert_eq!(send(&mut server, 0xE000_0000), 1);
    assert_eq!(send(&mut server, 0xA000_0000), 0, "behind is old");
    assert_eq!(send(&mut server, u32::MAX - 1), 1);
    assert_eq!(send(&mut server, u32::MAX - 1), 0, "a duplicate");
    assert_eq!(send(&mut server, 3), 1, "past the wrap");
    assert_eq!(send(&mut server, u32::MAX - 300), 0, "an old one");
    assert_eq!(send(&mut server, 4), 1);
}

#[test]
fn silent_client_times_out_and_disconnect_is_seen() {
    let (_client, mut server) = pair();
    let mut t = 10;
    while server.state == State::Connected && t < 60_000 {
        server.flush(t);
        t += 100;
    }
    assert_eq!(server.state, State::TimedOut);
    let (mut client2, mut server2) = pair();
    let dgs = server2.disconnect(5);
    assert_eq!(server2.state, State::Disconnected);
    for d in dgs {
        let (h, cmds) = parse(&d).unwrap();
        client2.handle(&h, cmds, 6);
    }
    assert_eq!(client2.state, State::Disconnected);
}

#[test]
fn mismatched_command_flags_are_rejected() {
    let h = Header {
        peer_id: 7,
        crc: false,
        sent_time: 5,
        challenge: 0x1234_5678,
    };
    let (_c, mut s) = pair();

    let mut bad_frag_unrel = frag(1, (1, 2, 20), 0, 0, 10);
    bad_frag_unrel.flags = 0;
    bad_frag_unrel.unrel_seq = 1;
    let mut bad_frag_unseq = frag(1, (1, 2, 20), 0, 0, 10);
    bad_frag_unseq.flags = FLAG_RELIABLE | FLAG_UNSEQUENCED;
    let mut bad_unrel = Cmd::new(ct::UNRELIABLE, 0, FLAG_RELIABLE);
    bad_unrel.seq = 1;
    bad_unrel.payload = b"bad".to_vec();

    s.handle(&h, vec![bad_frag_unrel, bad_frag_unseq, bad_unrel], 6);
    assert_eq!(s.dispatch(), None);
    assert_eq!(s.holding(), 0);
    assert!(s.acks.is_empty(), "mismatched flags must not be ACKed");

    let mut bad_ch = Cmd::new(ct::RELIABLE, 99, FLAG_RELIABLE);
    bad_ch.seq = 1;
    bad_ch.payload = b"oob".to_vec();
    s.handle(&h, vec![bad_ch], 7);
    assert_eq!(s.dispatch(), None);
    assert!(s.acks.is_empty(), "invalid channel must not be ACKed");
}

#[test]
fn sequence_numbers_wrap_across_u32_max() {
    let h = Header {
        peer_id: 7,
        crc: false,
        sent_time: 10,
        challenge: 0x1234_5678,
    };
    let (_c, mut s) = pair();
    {
        let ch = s.channel(0).unwrap();
        ch.in_rel_seq = u32::MAX - 1;
        ch.in_unrel_seq = u32::MAX - 1;
        ch.unseq_done = u32::MAX - 1;
    }

    // Reliable across u32::MAX -> 0 -> 1 (out of order: 0 arrives before u32::MAX).
    let mut r0 = Cmd::new(ct::RELIABLE, 0, FLAG_RELIABLE);
    r0.seq = 0;
    r0.payload = b"r0".to_vec();
    let mut rmax = Cmd::new(ct::RELIABLE, 0, FLAG_RELIABLE);
    rmax.seq = u32::MAX;
    rmax.payload = b"rmax".to_vec();
    s.handle(&h, vec![r0, rmax], 11);
    assert_eq!(s.dispatch().unwrap().payload, b"rmax");
    assert_eq!(s.dispatch().unwrap().payload, b"r0");

    // Unreliable across u32::MAX -> 0 (out of order: 0 arrives before u32::MAX).
    let mut u0 = Cmd::new(ct::UNRELIABLE, 0, 0);
    u0.seq = 0;
    u0.unrel_seq = 0;
    u0.payload = b"u0".to_vec();
    let mut umax = Cmd::new(ct::UNRELIABLE, 0, 0);
    umax.seq = 0;
    umax.unrel_seq = u32::MAX;
    umax.payload = b"umax".to_vec();
    s.handle(&h, vec![u0, umax], 12);
    assert_eq!(s.dispatch().unwrap().payload, b"umax");
    assert_eq!(s.dispatch().unwrap().payload, b"u0");

    // Reliable-unsequenced across u32::MAX -> 0 -> 1.
    let mut ru0 = Cmd::new(
        ct::RELIABLE_UNSEQUENCED,
        0,
        FLAG_RELIABLE | FLAG_UNSEQUENCED,
    );
    ru0.seq = 0;
    ru0.payload = b"ru0".to_vec();
    let mut rumax = Cmd::new(
        ct::RELIABLE_UNSEQUENCED,
        0,
        FLAG_RELIABLE | FLAG_UNSEQUENCED,
    );
    rumax.seq = u32::MAX;
    rumax.payload = b"rumax".to_vec();
    s.handle(&h, vec![ru0, rumax], 13);
    assert_eq!(s.dispatch().unwrap().payload, b"ru0");
    assert_eq!(s.dispatch().unwrap().payload, b"rumax");
    assert_eq!(s.channel(0).unwrap().unseq_done, 0);
}

#[test]
fn rtt_wraps_cleanly_past_u32_max_uptime() {
    let (mut client, mut server) = pair();
    let t_send = (1i64 << 32) - 10;
    let t_ack = t_send + 40; // wraps u32: sent_time = u32::MAX - 9, now as u32 = 30
    client.send(0, b"hi", true, false);
    let dgs = client.flush(t_send);
    let (h, cmds) = parse(&dgs[0]).unwrap();
    assert_eq!(h.sent_time, t_send as u32);
    server.handle(&h, cmds, t_send + 20);
    let ack_dgs = server.flush(t_send + 20);
    let (ah, acmds) = parse(&ack_dgs[0]).unwrap();
    client.handle(&ah, acmds, t_ack);
    // Initial RTT is 200; smoothing with sample 40 moves it down to 180 (not clamped up).
    assert!(client.rtt < 200, "expected RTT < 200, got {}", client.rtt);
}

#[test]
fn encrypted_datagram_round_trip_and_hmac_check() {
    let enc_key = [0x11u8; 32];
    let hmac_key = [0x22u8; 32];
    let iv = [0x33u8; 16];
    let aes = Aes::new(&enc_key).unwrap();

    let mut c = Cmd::new(ct::RELIABLE, 0, FLAG_RELIABLE);
    c.seq = 42;
    c.payload = b"hello encrypted enet".to_vec();
    let h = Header {
        peer_id: 9,
        crc: false,
        sent_time: 12345,
        challenge: 0xDEAD_BEEF,
    };
    let dg = build_encrypted(&h, std::slice::from_ref(&c), &aes, &hmac_key, &iv);
    assert_eq!(dg[2], ENCRYPTED_TYPE);
    assert_eq!(parse_encrypted(&dg, &aes, &hmac_key).unwrap(), (h, vec![c]));

    // Plain parse rejects type 1.
    assert!(parse(&dg).is_err());

    // Tampered header, IV, ciphertext, or HMAC all fail verification.
    for idx in [0, 3, 7, 25, dg.len() - 1] {
        let mut bad = dg.clone();
        bad[idx] ^= 1;
        assert!(parse_encrypted(&bad, &aes, &hmac_key).is_err());
    }
    assert!(parse_encrypted(&dg, &aes, &[0x99u8; 32]).is_err());
    assert!(parse_encrypted(&dg[..50], &aes, &hmac_key).is_err());
}

#[test]
fn datagram_encryption_modes_10_and_11_transition_and_fragments() {
    let mut enc_key = [0u8; 32];
    for (i, b) in enc_key.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(7).wrapping_add(13);
    }
    let hmac_key = [0x5Au8; 32];

    for random_seq in [false, true] {
        let (mut client, mut server) = pair();

        // Client queues Init at seq=1 before applying randomized sequence numbers,
        // matching EnetPeer's VerifyConnect handler.
        assert!(client.send(0, b"init-with-token", true, false));
        let init_dgs = client.flush(10);
        assert_eq!(init_dgs[0][2], 0, "Init goes out unencrypted");
        if random_seq {
            // Client applies randomized sequence numbers immediately after queuing Init,
            // while still sending unencrypted until the first ty==1 server datagram.
            client.enable_datagram_encryption(enc_key, hmac_key, true);
            client.datagram_crypto = None;
        }

        // Server receives unencrypted Init, then enables datagram encryption before
        // queuing InitResponse.
        let (h, cmds) = server.parse_datagram(&init_dgs[0]).unwrap();
        server.handle(&h, cmds, 11);
        assert_eq!(server.dispatch().unwrap().payload, b"init-with-token");
        server.enable_datagram_encryption(enc_key, hmac_key, random_seq);
        // Once datagram encryption is active, plaintext and CRC datagrams are rejected.
        assert!(server.parse_datagram(&init_dgs[0]).is_err());
        let plain_crc = build(
            &Header {
                peer_id: server.peer_id,
                crc: true,
                sent_time: 12,
                challenge: server.challenge,
            },
            &[],
        );
        assert!(server.parse_datagram(&plain_crc).is_err());
        assert!(server.send(0, b"init-response", true, false));

        let resp_dgs = server.flush(12);
        assert_eq!(resp_dgs.len(), 1);
        assert_eq!(resp_dgs[0][2], ENCRYPTED_TYPE, "InitResponse is encrypted");

        // Client switches to datagramEncryptedConnection on receiving ty==1.
        client.enable_datagram_encryption(enc_key, hmac_key, false);
        let (rh, rcmds) = client.parse_datagram(&resp_dgs[0]).unwrap();
        client.handle(&rh, rcmds, 13);
        assert_eq!(client.dispatch().unwrap().payload, b"init-response");

        // Exchange fragmented reliable + unreliable messages both ways under encryption.
        let big: Vec<u8> = (0..4000u32).map(|i| (i % 251) as u8).collect();
        assert!(client.send(0, &big, true, false));
        assert!(client.send(1, b"unrel-msg", false, false));
        let c_dgs = client.flush(20);
        assert!(c_dgs.len() >= 4);
        for dg in c_dgs {
            assert_eq!(dg[2], ENCRYPTED_TYPE);
            assert!(dg.len() <= 1200, "encrypted datagram {} > MTU", dg.len());
            let (dh, dcmds) = server.parse_datagram(&dg).unwrap();
            server.handle(&dh, dcmds, 21);
        }
        let mut got = Vec::new();
        while let Some(d) = server.dispatch() {
            got.push(d.payload);
        }
        assert!(got.contains(&big));
        assert!(got.contains(&b"unrel-msg".to_vec()));
    }
}

#[test]
fn flush_orders_control_first_then_ascending_channels() {
    let mut peer = Peer::blank(7, 0x1234_5678, 1200, 8, 0);
    peer.state = State::Connected;

    // Queue data channels out of order, plus unreliable on ch 3, then a control command.
    assert!(peer.send(5, b"c5", true, false));
    assert!(peer.send(2, b"c2", true, false));
    assert!(peer.send(0, b"c0", true, false));
    assert!(peer.send(3, b"c3-rel", true, false));
    assert!(peer.send(3, b"c3-unrel", false, false));
    assert!(peer.send(7, b"c7", true, false));
    assert!(peer.send(1, b"c1", true, false));
    peer.queue_reliable(Cmd::new(ct::PING, CONTROL, FLAG_RELIABLE));

    let dgs = peer.flush(10);
    assert_eq!(dgs.len(), 1);
    let cmds = match parse(&dgs[0]) {
        Ok((_, cmds)) => cmds,
        Err(e) => panic!("failed to parse flushed datagram: {e}"),
    };
    let channels: Vec<u8> = cmds.iter().map(|c| c.ch).collect();
    assert_eq!(channels, vec![CONTROL, 0, 1, 2, 3, 3, 5, 7]);
    assert_eq!(cmds[4].payload, b"c3-rel");
    assert_eq!(cmds[5].payload, b"c3-unrel");
}

#[test]
fn dispatch_delivers_in_ascending_channel_order() {
    let mut peer = Peer::blank(7, 0x1234_5678, 1200, 8, 0);
    peer.state = State::Connected;

    for (ch_id, payload) in [
        (7u8, b"c7".as_slice()),
        (2, b"c2".as_slice()),
        (5, b"c5".as_slice()),
        (0, b"c0".as_slice()),
        (1, b"c1".as_slice()),
    ] {
        let mut cmd = Cmd::new(ct::RELIABLE, ch_id, FLAG_RELIABLE);
        cmd.seq = 1;
        cmd.payload = payload.to_vec();
        if let Some(ch) = peer.channel(ch_id) {
            ch.in_reliable.insert(1, cmd);
        }
    }

    let mut delivered = Vec::new();
    while let Some(d) = peer.dispatch() {
        delivered.push((d.channel, d.reliable, d.payload));
    }
    assert_eq!(
        delivered,
        vec![
            (0, true, b"c0".to_vec()),
            (1, true, b"c1".to_vec()),
            (2, true, b"c2".to_vec()),
            (5, true, b"c5".to_vec()),
            (7, true, b"c7".to_vec()),
        ]
    );
}
