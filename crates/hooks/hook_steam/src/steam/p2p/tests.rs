use super::ext::EXT_CHANNEL;
use super::*;

#[test]
fn structs_have_steams_layout() {
    assert_eq!(size_of::<SessionRequest>(), 8);
    assert_eq!(size_of::<ConnectFail>(), 9);
    assert_eq!(size_of::<SessionState>(), 20);
    assert_eq!(size_of::<AuthResponse>(), 20);
}

#[test]
fn game_connection_slots_resolve_across_steam_user_versions() {
    for v in 12..=23 {
        let iface = format!("SteamUser{v:03}");
        assert_eq!(
            crate::steam::obj::slot(&iface, "InitiateGameConnection"),
            Some(3),
            "{iface} InitiateGameConnection slot"
        );
        assert_eq!(
            crate::steam::obj::slot(&iface, "TerminateGameConnection"),
            Some(4),
            "{iface} TerminateGameConnection slot"
        );
    }
}

#[test]
fn game_conn_blob_round_trip_and_tamper_rejection() {
    let key = peerparty_core::identity_key::IdentityKey::generate();
    let peer = peerparty_core::PeerId::of_key(&key.public());
    let id = crate::steam::ids::lan_steam_id(peer);
    let nonce = [0x5Au8; 16];
    let sig = key.sign_ticket("", &nonce);
    let mut proof = Vec::with_capacity(PPAT_LEN);
    proof.extend_from_slice(PPAT_MAGIC);
    proof.extend_from_slice(&key.public());
    proof.extend_from_slice(&nonce);
    proof.extend_from_slice(&sig);

    let mut buf = [0u8; 256];
    let n = write_game_conn_blob(buf.as_mut_ptr(), buf.len() as i32, id, &proof);
    assert_eq!(n as usize, GAME_CONN_LEN);
    assert_eq!(
        verify_game_conn_blob(&buf[..n as usize]),
        GameConnBlob::Valid(peer)
    );
    // Trailing padding (fixed-size buffer) still verifies cleanly.
    assert_eq!(verify_game_conn_blob(&buf), GameConnBlob::Valid(peer));

    // Tampered signature is rejected as Invalid (never NotOurs).
    let mut bad_sig = buf;
    bad_sig[GAME_CONN_LEN - 1] ^= 0xFF;
    assert_eq!(
        verify_game_conn_blob(&bad_sig[..n as usize]),
        GameConnBlob::Invalid
    );

    // Mismatched claimed SteamID is rejected as Invalid even with a valid signature.
    let mut bad_id = buf;
    bad_id[4] ^= 0x01;
    assert_eq!(
        verify_game_conn_blob(&bad_id[..n as usize]),
        GameConnBlob::Invalid
    );

    // Truncated PPGC blob is rejected as Invalid.
    assert_eq!(verify_game_conn_blob(&buf[..20]), GameConnBlob::Invalid);

    // Zero SteamID is rejected.
    assert_eq!(
        write_game_conn_blob(buf.as_mut_ptr(), buf.len() as i32, 0, &proof),
        0
    );
    // Buffer smaller than GAME_CONN_LEN writes nothing.
    assert_eq!(
        write_game_conn_blob(buf.as_mut_ptr(), (GAME_CONN_LEN - 1) as i32, id, &proof),
        0
    );
    // Non-PeerParty blob falls through cleanly as NotOurs.
    assert_eq!(
        verify_game_conn_blob(b"real-steam-blob"),
        GameConnBlob::NotOurs
    );
    assert_eq!(verify_game_conn_blob(&[]), GameConnBlob::NotOurs);
}

#[test]
fn p2p_channel_encoding_preserves_32bit_channels_without_colliding() {
    assert_eq!(
        encode_channel_packet(0, b"hi"),
        (0, std::borrow::Cow::Borrowed(&b"hi"[..]))
    );
    assert_eq!(
        encode_channel_packet(254, b"ok"),
        (254, std::borrow::Cow::Borrowed(&b"ok"[..]))
    );

    for &ch in &[255, 256, -1, 11_525_103, 11_525_359] {
        let (wire_chan, wire_body) = encode_channel_packet(ch, b"payload");
        assert_eq!(wire_chan, EXT_CHANNEL);
        assert_eq!(&wire_body[..4], &ch.to_le_bytes());
        assert_eq!(&wire_body[4..], b"payload");
    }
}

#[test]
fn ext_inbox_demuxes_bounds_and_drops_cleanly() {
    let p1 = peerparty_core::PeerId([1u8; 16]);
    let p2 = peerparty_core::PeerId([2u8; 16]);
    let mk = |peer, chan: i32, data: &[u8]| {
        let (_, framed) = encode_channel_packet(chan, data);
        peerparty_core::Packet {
            peer,
            socket: SOCKET.into(),
            channel: EXT_CHANNEL,
            ordered: true,
            data: framed.into_owned(),
        }
    };

    let mut inbox = ExtInbox::default();
    // Two channels sharing low byte 0xEF stay separate, and channel 256 stays off channel 0.
    inbox.push(false, mk(p1, 11_525_103, b"aaa"));
    inbox.push(false, mk(p2, 11_525_359, b"bbbb"));
    inbox.push(false, mk(p1, 256, b"cc"));
    // Malformed (< 4 bytes) is dropped silently.
    inbox.push(
        false,
        peerparty_core::Packet {
            peer: p1,
            socket: SOCKET.into(),
            channel: EXT_CHANNEL,
            ordered: true,
            data: vec![1, 2, 3],
        },
    );

    assert_eq!(inbox.peek_len(false, 11_525_103), Some(3));
    assert_eq!(inbox.peek_len(false, 11_525_359), Some(4));
    assert_eq!(inbox.peek_len(false, 256), Some(2));
    assert_eq!(inbox.peek_len(true, 11_525_103), None);

    let got = inbox.take(false, 11_525_359).unwrap();
    assert_eq!(got.packet.peer, p2);
    assert_eq!(got.payload(), b"bbbb");
    assert_eq!(inbox.peek_len(false, 11_525_359), None);

    // Direct channel numbers smuggled onto EXT_CHANNEL are rejected.
    let mut smuggled = Vec::from(0i32.to_le_bytes());
    smuggled.extend_from_slice(b"bad");
    inbox.push(
        false,
        peerparty_core::Packet {
            peer: p1,
            socket: SOCKET.into(),
            channel: EXT_CHANNEL,
            ordered: true,
            data: smuggled,
        },
    );
    assert_eq!(inbox.peek_len(false, 0), None);

    // Socket-scoped drop_peer / drop_channel keep SOCKET and TO_CLIENT isolated for the same peer.
    let (_, framed_gc) = encode_channel_packet(256, b"gs-reply");
    inbox.push(
        false,
        peerparty_core::Packet {
            peer: p1,
            socket: TO_CLIENT.into(),
            channel: EXT_CHANNEL,
            ordered: true,
            data: framed_gc.into_owned(),
        },
    );
    inbox.drop_channel(false, p1, Some(SOCKET), 256);
    assert_eq!(inbox.peek_len(false, 256), Some(8));
    inbox.drop_peer(false, p1, Some(SOCKET));
    assert_eq!(inbox.peek_len(false, 11_525_103), None);
    assert_eq!(inbox.peek_len(false, 256), Some(8));
    inbox.drop_peer(false, p1, Some(TO_CLIENT));
    assert_eq!(inbox.peek_len(false, 256), None);
    assert_eq!(inbox.total_packets, 0);
    assert_eq!(inbox.total_bytes, 0);
    assert!(inbox.peers.is_empty());

    // Per-peer channel and packet caps prevent one peer from starving another.
    for ch in 1000..(1000 + MAX_EXT_PEER_CHANNELS as i32 + 10) {
        inbox.push(false, mk(p1, ch, b"x"));
    }
    assert_eq!(
        inbox.peers.get(&p1).unwrap().channels.len(),
        MAX_EXT_PEER_CHANNELS
    );
    assert_eq!(inbox.total_packets, MAX_EXT_PEER_CHANNELS);
    inbox.push(false, mk(p2, 9999, b"friend"));
    assert_eq!(inbox.peek_len(false, 9999), Some(6));

    for _ in 0..(MAX_EXT_PEER_PACKETS + 20) {
        inbox.push(false, mk(p1, 1000, b"y"));
    }
    assert_eq!(inbox.peers.get(&p1).unwrap().packets, MAX_EXT_PEER_PACKETS);
    inbox.push(false, mk(p2, 9998, b"still-fits"));
    assert_eq!(inbox.peek_len(false, 9998), Some(10));
}

#[test]
fn cancel_auth_ticket_slot_resolves() {
    for v in 15..=23 {
        let iface = format!("SteamUser{v:03}");
        assert!(
            crate::steam::obj::slot(&iface, "CancelAuthTicket").is_some(),
            "{iface} CancelAuthTicket slot"
        );
    }
    assert!(crate::steam::lan::is_synthetic_auth_ticket(0x5050_0001));
    assert!(crate::steam::lan::is_synthetic_auth_ticket(0x5050_0002));
    assert!(!crate::steam::lan::is_synthetic_auth_ticket(0xfa0));
}

#[test]
fn peer_left_clears_contacted_and_used_state() {
    let key = peerparty_core::identity_key::IdentityKey::generate();
    let peer = peerparty_core::PeerId::of_key(&key.public());
    let remote = steam_id(peer);
    let remembered_real = 0x0110_0001_0000_1234u64;
    crate::steam::lan::note_steam_id(remembered_real, peer);
    let [server_id, anon_server_id] = crate::steam::gs::server_ids_of(peer);
    let all_ids = [remote, remembered_real, server_id, anon_server_id];

    crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted").insert(peer);
    {
        let mut used = crate::steam::lock_sdk(&STATE.used, "steam.p2p.used");
        for id in all_ids {
            used.insert((false, id), std::collections::HashSet::from([0]));
            used.insert((true, id), std::collections::HashSet::from([1]));
        }
    }
    {
        let mut fail = crate::steam::lock_sdk(&STATE.last_failure, "steam.p2p.last_failure");
        for id in all_ids {
            fail.insert((false, id), std::time::Instant::now());
            fail.insert((true, id), std::time::Instant::now());
        }
    }

    on_event(&Event::PeerLeft(peer));

    assert!(!crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted").contains(&peer));
    for id in all_ids {
        assert!(!crate::steam::lock_sdk(&STATE.used, "steam.p2p.used").contains_key(&(false, id)));
        assert!(!crate::steam::lock_sdk(&STATE.used, "steam.p2p.used").contains_key(&(true, id)));
        assert!(
            !crate::steam::lock_sdk(&STATE.last_failure, "steam.p2p.last_failure")
                .contains_key(&(false, id))
        );
        assert!(
            !crate::steam::lock_sdk(&STATE.last_failure, "steam.p2p.last_failure")
                .contains_key(&(true, id))
        );
    }
}

#[test]
fn get_steam_id_tolerates_null_out_pointer() {
    // SAFETY: `get_steam_id` explicitly tolerates a null hidden sret pointer.
    assert!(unsafe { get_steam_id(0, std::ptr::null_mut()) }.is_null());
}

#[test]
fn connect_fail_matches_steamworks_abi() {
    assert_eq!(size_of::<ConnectFail>(), 9);
    assert_eq!(align_of::<ConnectFail>(), 1);
    assert_eq!(std::mem::offset_of!(ConnectFail, remote), 0);
    assert_eq!(std::mem::offset_of!(ConnectFail, error), 8);
    let msg = ConnectFail {
        remote: 0x0110_0001_1234_5678,
        error: P2P_TIMEOUT,
    };
    let raw = bytes(&msg);
    assert_eq!(raw.len(), 9);
    assert_eq!(&raw[..8], &0x0110_0001_1234_5678u64.to_le_bytes());
    assert_eq!(raw[8], P2P_TIMEOUT);
}

#[test]
fn get_steam_id_handles_unaligned_csteamid_sret_pointer() {
    let mut buf = [0xAAu8; 16];
    // SAFETY: `buf` is 16 bytes, so offset 1 leaves 15 valid bytes for an unaligned `u64`.
    let unaligned = unsafe { buf.as_mut_ptr().add(1) }.cast::<u64>();
    // SAFETY: `get_steam_id` writes via `write_unaligned` into the 8 bytes at `unaligned`.
    let ret = unsafe { get_steam_id(0, unaligned) };
    assert_eq!(ret, unaligned);
    assert_eq!(buf[0], 0xAA);
    assert_eq!(buf[9], 0xAA);
}

#[test]
fn record_failure_at_preserves_window_and_lazy_retain_semantics() {
    let mut m = std::collections::HashMap::new();
    let t0 = std::time::Instant::now();
    let key = (false, 100u64);
    let other_side = (true, 100u64);

    // First failure reports true; distinct side is tracked independently.
    assert!(record_failure_at(&mut m, key, t0));
    assert!(record_failure_at(&mut m, other_side, t0));

    // Repeat within < 2s returns false and refreshes the stored timestamp.
    let t1 = t0 + std::time::Duration::from_millis(1500);
    assert!(!record_failure_at(&mut m, key, t1));
    assert_eq!(m.get(&key), Some(&t1));

    // 1.5s after t1 (3.0s after t0) is still within the refreshed window -> false.
    let t2 = t1 + std::time::Duration::from_millis(1500);
    assert!(!record_failure_at(&mut m, key, t2));
    assert_eq!(m.get(&key), Some(&t2));

    // Exactly >= 2s after t2 reports true and refreshes the timestamp.
    let t3 = t2 + FAILURE_WINDOW;
    assert!(record_failure_at(&mut m, key, t3));
    assert_eq!(m.get(&key), Some(&t3));

    // Lazy retain does not run below FAILURE_RETAIN_THRESHOLD.
    m.clear();
    for id in 0..FAILURE_RETAIN_THRESHOLD as u64 {
        assert!(record_failure_at(&mut m, (false, id), t0));
    }
    assert_eq!(m.len(), FAILURE_RETAIN_THRESHOLD);

    // Inserting a new key at len >= FAILURE_RETAIN_THRESHOLD prunes expired entries first.
    let t_expired = t0 + FAILURE_WINDOW;
    assert!(record_failure_at(
        &mut m,
        (false, FAILURE_RETAIN_THRESHOLD as u64),
        t_expired
    ));
    assert_eq!(m.len(), 1);
    assert!(m.contains_key(&(false, FAILURE_RETAIN_THRESHOLD as u64)));
}

#[test]
fn aggregate_session_state_single_pass_parity() {
    use peerparty_core::{ChanInfo, ChanState};
    let v4 = std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 7));

    // Requested is ignored for non-self peers -> None, and peer_ip is not called.
    let res = aggregate_session_state(
        [ChanInfo {
            state: ChanState::Requested,
            held_packets: 1,
            held_bytes: 10,
        }],
        false,
        || {
            panic!("peer_ip should not be called when not open");
        },
    );
    assert!(res.is_none());

    // Requested counts as connecting for self, with ip = 0.
    let res = aggregate_session_state(
        [ChanInfo {
            state: ChanState::Requested,
            held_packets: 2,
            held_bytes: 25,
        }],
        true,
        || {
            panic!("peer_ip should not be called when only connecting");
        },
    );
    assert!(res.is_some_and(|s| {
        s.active == 0
            && s.connecting == 1
            && s.packets_queued == 2
            && s.bytes_queued == 25
            && s.ip == 0
    }));

    // Mixed Open + Pending reports open with summed queued counts and clamped i32::MAX.
    let res = aggregate_session_state(
        [
            ChanInfo {
                state: ChanState::Pending,
                held_packets: 3,
                held_bytes: usize::MAX,
            },
            ChanInfo {
                state: ChanState::Open,
                held_packets: 4,
                held_bytes: 10,
            },
        ],
        false,
        || Some(v4),
    );
    assert!(res.is_some_and(|s| {
        s.active == 1
            && s.connecting == 0
            && s.packets_queued == 7
            && s.bytes_queued == i32::MAX
            && s.ip == u32::from(std::net::Ipv4Addr::new(10, 0, 0, 7))
    }));
}

#[test]
fn record_used_single_lookup_enforces_caps() {
    let mut m = std::collections::HashMap::new();
    for remote in 0..256u64 {
        record_used(&mut m, false, remote, 1);
    }
    assert_eq!(m.len(), 256);
    // New remote beyond cap is rejected.
    record_used(&mut m, false, 999, 1);
    assert!(!m.contains_key(&(false, 999)));
    // Existing remote still accepts additional channels up to cap.
    for ch in 1..300 {
        record_used(&mut m, false, 0, ch);
    }
    assert_eq!(
        m.get(&(false, 0)).map(std::collections::HashSet::len),
        Some(256)
    );
}

#[test]
fn ext_inbox_push_and_take_avoid_orphan_queues() {
    let mk = |peer: peerparty_core::PeerId, chan: i32, payload: &[u8]| {
        let (_, framed) = encode_channel_packet(chan, payload);
        peerparty_core::Packet {
            peer,
            socket: SOCKET.into(),
            channel: EXT_CHANNEL,
            ordered: true,
            data: framed.into_owned(),
        }
    };
    let p1 = peerparty_core::PeerId::of_key(&[1u8; 32]);
    let mut inbox = ExtInbox::default();
    for ch in 500..(500 + MAX_EXT_PEER_CHANNELS as i32) {
        inbox.push(false, mk(p1, ch, b"a"));
    }
    // Rejected new channel at per-peer cap must not leave an empty queue behind.
    inbox.push(false, mk(p1, 9000, b"nope"));
    assert!(!inbox.queues.contains_key(&(false, 9000)));
    // Hit path pushes a second packet on channel 500; first take keeps queue, second removes it.
    inbox.push(false, mk(p1, 500, b"bb"));
    assert_eq!(inbox.take(false, 500).map(|p| p.data), Some(b"a".to_vec()));
    assert!(inbox.queues.contains_key(&(false, 500)));
    assert_eq!(inbox.take(false, 500).map(|p| p.data), Some(b"bb".to_vec()));
    assert!(!inbox.queues.contains_key(&(false, 500)));

    // A brand-new peer sending a single packet over MAX_EXT_PEER_BYTES is rejected cleanly.
    let p2 = peerparty_core::PeerId::of_key(&[2u8; 32]);
    let oversized = vec![0x42u8; super::ext::MAX_EXT_PEER_BYTES + 1];
    inbox.push(false, mk(p2, 9100, &oversized));
    assert!(!inbox.peers.contains_key(&p2));
    assert!(!inbox.queues.contains_key(&(false, 9100)));
}
