use super::*;

#[test]
fn sign_for_saturates_at_max_term_and_keeps_claim_valid() {
    let secret = crate::lobby::new_lobby_secret();
    let old_owner = PeerId([1; 16]);
    let new_owner = PeerId([2; 16]);
    let mut lobby = Lobby::new("test.lobby");
    lobby.id = "lobby-max-term".into();
    lobby.owner = old_owner;
    lobby.claim = crate::lobby::Claim::make(&secret, &lobby.id, old_owner, u64::MAX);

    let mut held = Held::new(lobby.clone(), Role::Joined);
    held.take_secret(&secret);
    assert!(held.secret.is_some());

    // Saturates instead of overflowing or wrapping to 0 on host migration.
    held.sign_for(new_owner);
    assert_eq!(held.lobby.claim.term, u64::MAX);
    assert!(held.lobby.claim.holds(&lobby.id, new_owner));

    // Another member still accepts the migrated owner's snapshot (`term >= have.term`).
    let peer_view = Held::new(lobby, Role::Joined);
    let mut migrated = held.lobby.clone();
    migrated.owner = new_owner;
    assert!(peer_view.speaks_for(&migrated));
}

type TestRx = (
    std::sync::mpsc::Receiver<crate::mesh::WireFrame>,
    Arc<std::sync::atomic::AtomicUsize>,
);

fn make_test_lobby(members: usize) -> (State, Lobby, [u8; 32], Vec<TestRx>) {
    let mut state = State::default();
    let local = PeerId([0xAA; 16]);
    let mut lobby = Lobby::new("test.lobby");
    lobby.id = "test-lobby-id".into();
    lobby.owner = local;
    lobby.host_migration = true;
    for a in 0..8 {
        lobby.attrs.push(Attr {
            key: format!("lobby_key_{a}"),
            value: crate::lobby::Value::Str(format!("lobby_val_{a}_payload")),
            public: true,
        });
    }
    let secret = crate::lobby::new_lobby_secret();
    let mut rxs = Vec::with_capacity(members);
    for i in 0..members {
        let mut id = [0u8; 16];
        id[0] = (i & 0xff) as u8;
        id[1] = ((i >> 8) & 0xff) as u8;
        id[2] = 0x55;
        let pid = PeerId(id);
        let (conn, rx, queued) = crate::mesh::Conn::test_with_channel(pid, local);
        let peer = Peer::new(
            conn,
            format!("peer-{i}"),
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            Trust::Lan,
            false,
        );
        state.peers.insert(pid, peer);
        rxs.push((rx, queued));
        let mut attrs = Vec::with_capacity(4);
        for a in 0..4 {
            attrs.push(Attr {
                key: format!("member_key_{a}"),
                value: crate::lobby::Value::Str(format!("val_{i}_{a}")),
                public: true,
            });
        }
        lobby.members.push(Member { id: pid, attrs });
    }
    (state, lobby, secret, rxs)
}

#[test]
fn broadcast_with_matches_per_member_wire_bytes_under_churn() {
    let (mut state, mut lobby, secret, rxs) = make_test_lobby(64);
    for round in 0..5u64 {
        lobby.attrs[0].value = crate::lobby::Value::Str(format!("round_{round}"));
        for (i, m) in lobby.members.iter_mut().enumerate() {
            m.attrs[0].value = crate::lobby::Value::Str(format!("m_{i}_r_{round}"));
        }
        state.broadcast_with(&lobby, Some(secret));
        let expected_plain = Msg::Numbered {
            n: round + 1,
            msg: Box::new(Msg::State {
                lobby: lobby.clone(),
                secret,
            }),
        }
        .encode();
        for (rx, q) in &rxs {
            let frame = rx.try_recv().expect("expected broadcast frame");
            assert_eq!(&*frame, expected_plain.as_slice());
            q.fetch_sub(frame.len(), std::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[test]
fn broadcast_with_mixed_trust_preserves_secret_and_scrubs_strangers() {
    let mut state = State::default();
    let local = PeerId([0xBB; 16]);
    let stand_in = std::net::Ipv4Addr::new(100, 64, 0, 99);
    let mut lobby = Lobby::new("mixed.lobby");
    lobby.id = "mixed-lobby-id".into();
    lobby.owner = local;
    lobby.host_migration = true;
    lobby.attrs.push(Attr {
        key: "host_ip".into(),
        value: crate::lobby::Value::Str("192.168.1.42:27015".into()),
        public: true,
    });
    let secret = crate::lobby::new_lobby_secret();

    let mut trusted_rxs = Vec::new();
    let mut stranger_rxs = Vec::new();
    for i in 0..8u8 {
        let mut id = [0u8; 16];
        id[0] = i + 1;
        let pid = PeerId(id);
        let (conn, rx, _) = crate::mesh::Conn::test_with_channel(pid, local);
        let is_stranger = i % 2 == 1;
        if is_stranger {
            conn.scrub_as(stand_in, scrub_outbound);
        }
        let trust = if is_stranger {
            Trust::Public
        } else {
            Trust::Lan
        };
        let peer = Peer::new(
            conn,
            format!("p-{i}"),
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            trust,
            false,
        );
        state.peers.insert(pid, peer);
        lobby.members.push(Member {
            id: pid,
            attrs: Vec::new(),
        });
        if is_stranger {
            stranger_rxs.push(rx);
        } else {
            trusted_rxs.push(rx);
        }
    }

    state.broadcast_with(&lobby, Some(secret));

    for rx in trusted_rxs {
        let frame = rx.try_recv().expect("trusted frame");
        let Some(Msg::Numbered { n, msg }) = Msg::decode(&frame) else {
            panic!("expected numbered frame");
        };
        assert_eq!(n, 1);
        match *msg {
            Msg::State {
                secret: got_secret, ..
            } => assert_eq!(got_secret, secret),
            other => panic!("expected State, got {other:?}"),
        }
    }

    for rx in stranger_rxs {
        let frame = rx.try_recv().expect("stranger frame");
        let Some(Msg::Numbered { n, msg }) = Msg::decode(&frame) else {
            panic!("expected numbered frame");
        };
        assert_eq!(n, 1);
        match *msg {
            Msg::State {
                lobby: got_lobby,
                secret: got_secret,
            } => {
                assert_eq!(got_secret, [0; 32], "secret leaked to public stranger");
                let ip_val = match &got_lobby.attrs[0].value {
                    crate::lobby::Value::Str(s) => s.as_str(),
                    other => panic!("expected string attr, got {other:?}"),
                };
                assert!(
                    !ip_val.contains("192.168.1.42"),
                    "real IP leaked to public stranger: {ip_val}"
                );
            }
            other => panic!("expected State, got {other:?}"),
        }
    }
}

#[test]
fn broadcast_with_replays_exact_sequence_and_state_after_grace() {
    let (mut state, mut lobby, secret, rxs) = make_test_lobby(2);
    let p0 = lobby.members[0].id;
    let p1 = lobby.members[1].id;

    // First broadcast while both are live (seq 1).
    state.broadcast_with(&lobby, Some(secret));
    assert!(rxs[0].0.try_recv().is_ok());
    assert!(rxs[1].0.try_recv().is_ok());

    // Simulate p0 dropping into Grace while p1 stays live.
    if let Some(peer0) = state.peers.get_mut(&p0) {
        peer0.phase = PeerPhase::Grace {
            until: Instant::now() + Duration::from_secs(10),
        };
    }

    // Second broadcast (seq 2): p0 receives nothing live, kept in replay buffer as Kept::Frame.
    lobby.attrs[0].value = crate::lobby::Value::Str("during_grace".into());
    state.broadcast_with(&lobby, Some(secret));
    assert!(rxs[0].0.try_recv().is_err());
    assert!(rxs[1].0.try_recv().is_ok());

    // Replay from peer0's last acked seq (1): must yield seq 2 as Kept::Frame with exact bytes.
    let replayed = state
        .peers
        .get_mut(&p0)
        .expect("peer0 exists")
        .link
        .replay(1);
    assert_eq!(replayed.len(), 1);
    let (seq, kept) = &replayed[0];
    assert_eq!(*seq, 2);
    match kept {
        crate::link::Kept::Frame(f) => {
            let expected = Msg::Numbered {
                n: 2,
                msg: Box::new(Msg::State {
                    lobby: lobby.clone(),
                    secret,
                }),
            }
            .encode();
            assert_eq!(f.as_slice(), expected.as_slice());
        }
        other => panic!("expected Kept::Frame, got {other:?}"),
    }

    // Also verify replay_raw scrubs a State frame if the resumed connection has scrub enabled.
    let (scrubbed_conn, scrubbed_rx, _) = crate::mesh::Conn::test_with_channel(p1, p0);
    scrubbed_conn.scrub_as(std::net::Ipv4Addr::new(100, 64, 0, 7), scrub_outbound);
    lobby.attrs.push(Attr {
        key: "ip".into(),
        value: crate::lobby::Value::Str("10.0.0.55:1234".into()),
        public: true,
    });
    let unscrubbed = Arc::new(
        Msg::Numbered {
            n: 7,
            msg: Box::new(Msg::State {
                lobby: lobby.clone(),
                secret: [0; 32],
            }),
        }
        .encode(),
    );
    assert!(scrubbed_conn.replay_raw(7, &unscrubbed));
    let out = scrubbed_rx.try_recv().expect("replayed scrubbed frame");
    let Some(Msg::Numbered { n, msg }) = Msg::decode(&out) else {
        panic!("expected numbered frame");
    };
    assert_eq!(n, 7);
    if let Msg::State { lobby: got, .. } = *msg {
        let last = got.attrs.last().expect("ip attr");
        if let crate::lobby::Value::Str(s) = &last.value {
            assert!(!s.contains("10.0.0.55"), "replay leaked real IP: {s}");
        }
    } else {
        panic!("expected State");
    }
}

#[test]
fn peer_lost_filters_only_affected_lobbies() {
    let mut state = State::default();
    let me = PeerId([0x01; 16]);
    let peer = PeerId([0x02; 16]);
    let other = PeerId([0x03; 16]);

    // Joining lobby owned by the lost peer: removed with JoinDone::NotFound.
    let mut joining = Lobby::new("test.joining");
    joining.id = "lobby-joining".into();
    joining.owner = peer;
    state
        .lobbies
        .insert(joining.id.clone(), Held::new(joining, Role::Joining));

    // Hosted lobby containing the lost peer: member removed with Disconnected event.
    let mut hosted = Lobby::new("test.hosted");
    hosted.id = "lobby-hosted".into();
    hosted.owner = me;
    hosted.members.push(Member {
        id: peer,
        attrs: Vec::new(),
    });
    hosted.members.push(Member {
        id: other,
        attrs: Vec::new(),
    });
    state
        .lobbies
        .insert(hosted.id.clone(), Held::new(hosted, Role::Hosting));

    // Unrelated joined lobby owned by `other`: must remain untouched.
    let mut unrelated = Lobby::new("test.unrelated");
    unrelated.id = "lobby-unrelated".into();
    unrelated.owner = other;
    unrelated.members.push(Member {
        id: other,
        attrs: Vec::new(),
    });
    state
        .lobbies
        .insert(unrelated.id.clone(), Held::new(unrelated, Role::Joined));

    state.peer_lost(me, peer);

    assert!(!state.lobbies.contains_key("lobby-joining"));
    assert!(state.lobbies.contains_key("lobby-unrelated"));
    let Some(hosted_after) = state.lobbies.get("lobby-hosted") else {
        panic!("hosted lobby must remain");
    };
    assert!(hosted_after.lobby.member(peer).is_none());
    assert!(hosted_after.lobby.member(other).is_some());
    assert!(state.events.iter().any(|e| matches!(
        e,
        Event::JoinDone { lobby, result: JoinResult::NotFound } if lobby == "lobby-joining"
    )));
    assert!(state.events.iter().any(|e| matches!(
        e,
        Event::MemberStatus {
            lobby,
            member,
            status: MemberStatus::Disconnected,
        } if lobby == "lobby-hosted" && *member == peer
    )));
}
