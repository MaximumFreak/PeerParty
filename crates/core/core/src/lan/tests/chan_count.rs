use super::*;

fn assert_counts_match_chans(s: &State) {
    let mut expected: HashMap<PeerId, usize> = HashMap::new();
    for (peer, _) in s.chans.keys() {
        *expected.entry(*peer).or_insert(0) += 1;
    }
    assert_eq!(
        s.chans_per_peer, expected,
        "chans_per_peer drifted from chans"
    );
}

#[test]
fn high_channel_count_enforces_public_limit_and_stays_consistent() {
    let mut s = State::default();
    // Seed 1,024 open channels across many unrelated peers.
    for i in 0..1024usize {
        let p = PeerId((i as u128 + 1).to_le_bytes());
        let sock = format!("other:{i}");
        s.insert_chan((p, sock.clone()), Chan::new(ChanState::Open, sock.as_str()));
    }
    let pub_peer = PeerId([0xF0; 16]);
    // Fill pub_peer up to PUBLIC_CHANNELS using ChanRequest and ChanData.
    for i in 0..PUBLIC_CHANNELS {
        let sock = format!("pub:{i}");
        let msg = if i % 2 == 0 {
            Msg::ChanRequest {
                socket: sock.clone(),
            }
        } else {
            Msg::ChanData {
                socket: sock.clone(),
                channel: 0,
                reliable: false,
                data: vec![1, 2, 3],
            }
        };
        assert!(check_public_rate(&mut s, pub_peer, &msg).is_none());
        s.handle_chan(pub_peer, msg, false);
    }
    assert_eq!(s.peer_chan_count(pub_peer), PUBLIC_CHANNELS);
    assert_counts_match_chans(&s);

    // Unopened ChanRequest and ChanData bursts must be rejected once at limit.
    let extra_req = Msg::ChanRequest {
        socket: "pub:overflow-req".into(),
    };
    let extra_data = Msg::ChanData {
        socket: "pub:overflow-data".into(),
        channel: 0,
        reliable: false,
        data: vec![9],
    };
    for _ in 0..32 {
        assert!(check_public_rate(&mut s, pub_peer, &extra_req).is_some());
        assert!(check_public_rate(&mut s, pub_peer, &extra_data).is_some());
    }

    // Traffic on an already-open socket from pub_peer is still allowed.
    let existing_data = Msg::ChanData {
        socket: "pub:0".into(),
        channel: 0,
        reliable: false,
        data: vec![42],
    };
    assert!(check_public_rate(&mut s, pub_peer, &existing_data).is_none());
    assert_counts_match_chans(&s);
}

#[test]
fn duplicate_chan_request_retries_never_double_increment() {
    let mut s = State::default();
    let peer = PeerId([0x22; 16]);
    let key = (peer, "retry:sock".to_string());
    // Direct insert_chan with duplicate key must not double-count.
    assert!(
        s.insert_chan(key.clone(), Chan::new(ChanState::Requested, "retry:sock"))
            .is_none()
    );
    assert!(
        s.insert_chan(key.clone(), Chan::new(ChanState::Open, "retry:sock"))
            .is_some()
    );
    assert_eq!(s.peer_chan_count(peer), 1);
    assert_counts_match_chans(&s);

    // Repeated ChanRequest retries on an unopened/requested socket via handle_chan.
    for _ in 0..10 {
        s.handle_chan(
            peer,
            Msg::ChanRequest {
                socket: "retry:sock2".into(),
            },
            true,
        );
    }
    assert_eq!(s.peer_chan_count(peer), 2);
    assert_counts_match_chans(&s);
}

#[test]
fn mixed_open_unopened_chan_data_handles_under_single_state_lock() {
    let mut s = State::default();
    let peer = PeerId([0x33; 16]);
    let open_sock = "open:0";
    s.insert_chan(
        (peer, open_sock.to_string()),
        Chan::new(ChanState::Open, open_sock),
    );
    let now = Instant::now();
    // Mix of open and unopened sockets processed sequentially under the same State.
    let sockets = [open_sock, "new:a", open_sock, "new:b", "new:a", open_sock];
    let mut pushed = 0usize;
    for sock in sockets {
        if !s.chans.contains_key(by(&(peer, sock))) && s.peer_chan_count(peer) >= PUBLIC_CHANNELS {
            continue;
        }
        if s.handle_chan_data_at(
            crate::lan::channel::IncomingChanData {
                from: peer,
                socket: sock,
                channel: 0,
                data: b"payload",
                ordered: false,
            },
            now,
            false,
        ) {
            pushed += 1;
        }
    }
    assert_eq!(pushed, 3);
    assert_eq!(s.peer_chan_count(peer), 3);
    assert_counts_match_chans(&s);
}

#[test]
fn peer_gone_close_and_retain_clean_up_chans_per_peer_without_leaks() {
    let mut s = State::default();
    let me = PeerId([0x01; 16]);
    let p1 = PeerId([0x11; 16]);
    let p2 = PeerId([0x12; 16]);
    let p3 = PeerId([0x13; 16]);

    for i in 0..4 {
        let sock = format!("p1:{i}");
        s.insert_chan(
            (p1, sock.clone()),
            Chan::new(ChanState::Open, sock.as_str()),
        );
    }
    for i in 0..3 {
        let sock = format!("p2:{i}");
        s.insert_chan(
            (p2, sock.clone()),
            Chan::new(ChanState::Open, sock.as_str()),
        );
    }
    for i in 0..2 {
        let sock = format!("p3:{i}");
        s.insert_chan(
            (p3, sock.clone()),
            Chan::new(ChanState::Open, sock.as_str()),
        );
    }
    assert_counts_match_chans(&s);

    // Close a single channel on p1.
    s.close_chan((p1, "p1:0".to_string()), false);
    assert_eq!(s.peer_chan_count(p1), 3);
    assert_counts_match_chans(&s);

    // Closing a non-existent channel is a no-op.
    s.close_chan((p1, "missing".to_string()), false);
    assert_eq!(s.peer_chan_count(p1), 3);
    assert_counts_match_chans(&s);

    // peer_gone removes all remaining channels for p1 and drops its counter entry.
    s.peer_gone(me, p1);
    assert_eq!(s.peer_chan_count(p1), 0);
    assert!(!s.chans_per_peer.contains_key(&p1));
    assert_counts_match_chans(&s);

    // retain_chans removes selected channels and drops zeroed PeerId entries.
    s.retain_chans(|(p, k), _| !(*p == p2 && k != "p2:0") && *p != p3);
    assert_eq!(s.peer_chan_count(p2), 1);
    assert_eq!(s.peer_chan_count(p3), 0);
    assert!(!s.chans_per_peer.contains_key(&p3));
    assert_counts_match_chans(&s);

    // Removing the final channel for p2 deletes its entry too.
    assert!(s.remove_chan(&(p2, "p2:0".to_string())).is_some());
    assert!(s.chans.is_empty());
    assert!(s.chans_per_peer.is_empty());
}
