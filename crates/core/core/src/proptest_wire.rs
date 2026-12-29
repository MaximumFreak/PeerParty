//! Property-based (`proptest`) round-trip and edge-case invariants for
//! `peerparty_core` wire messages, discovery beacons, tunnel crypto, and bencode.

use std::collections::BTreeMap;

use crate::crypto::{Ephemeral, Keys, Replay};
use crate::id::PeerId;
use crate::inet::dht::B;
use crate::wire::{
    Beacon, Msg, decode_chan_data_ref, encode_numbered_chan_data_unnumbered, stamp_numbered_frame,
};
use proptest::prelude::*;

fn arb_peer_id() -> impl Strategy<Value = PeerId> {
    any::<[u8; 16]>().prop_map(PeerId)
}

fn arb_msg() -> impl Strategy<Value = Msg> {
    prop_oneof![
        (
            any::<u16>(),
            "[a-z0-9_]{0,16}",
            arb_peer_id(),
            ".{0,24}",
            any::<u16>(),
            any::<[u8; 32]>(),
            any::<[u8; 16]>(),
        )
            .prop_map(|(version, game, id, name, udp, key, nonce)| Msg::Hello {
                version,
                game,
                id,
                name,
                udp,
                key,
                nonce,
            }),
        any::<[u8; 64]>().prop_map(|sig| Msg::Proof { sig }),
        ("[a-z0-9_-]{0,16}", ".{0,16}").prop_map(|(lobby, secret)| Msg::Join { lobby, secret }),
        "[a-z0-9_-]{0,16}".prop_map(|lobby| Msg::Leave { lobby }),
        "[a-z0-9_-]{0,16}".prop_map(|lobby| Msg::Closed { lobby }),
        "[a-z0-9_-]{0,16}".prop_map(|lobby| Msg::Kicked { lobby }),
        "[a-z0-9_-]{0,16}".prop_map(|socket| Msg::ChanRequest { socket }),
        "[a-z0-9_-]{0,16}".prop_map(|socket| Msg::ChanAccept { socket }),
        (
            "[a-z0-9_-]{0,16}",
            any::<u8>(),
            any::<bool>(),
            prop::collection::vec(any::<u8>(), 0..=128),
        )
            .prop_map(|(socket, channel, reliable, data)| Msg::ChanData {
                socket,
                channel,
                reliable,
                data,
            }),
        "[a-z0-9_-]{0,16}".prop_map(|socket| Msg::ChanClose { socket }),
        prop::collection::vec((".{0,12}", ".{0,12}"), 0..=6).prop_map(|kv| Msg::Presence { kv }),
        Just(Msg::Moved),
        (
            any::<u64>(),
            any::<u64>(),
            any::<u64>(),
            any::<u64>(),
            any::<u64>(),
        )
            .prop_map(|(mine, yours, sent, recv, first)| Msg::Session {
                mine,
                yours,
                sent,
                recv,
                first,
            }),
        any::<u64>().prop_map(|recv| Msg::Ack { recv }),
        Just(Msg::Bye),
        ("[a-z0-9_-]{0,16}", arb_peer_id())
            .prop_map(|(lobby, owner)| Msg::JoinElsewhere { lobby, owner }),
        ("[a-z0-9_-]{0,16}", arb_peer_id())
            .prop_map(|(lobby, owner)| Msg::OwnerCheck { lobby, owner }),
        "[a-z0-9_-]{0,16}".prop_map(|lobby| Msg::OwnerHere { lobby }),
        any::<u64>().prop_map(|from| Msg::Resend { from }),
        (
            any::<u64>(),
            arb_peer_id(),
            arb_peer_id(),
            prop::collection::vec(any::<u8>(), 0..=128),
        )
            .prop_map(|(stream, from, to, data)| Msg::Relay {
                stream,
                from,
                to,
                data,
            }),
        (any::<u64>(), arb_peer_id(), arb_peer_id()).prop_map(|(stream, from, to)| Msg::RelayEnd {
            stream,
            from,
            to
        }),
    ]
}

fn arb_bencode(depth: u32) -> impl Strategy<Value = B> {
    let leaf = prop_oneof![
        any::<i64>().prop_map(B::Int),
        prop::collection::vec(any::<u8>(), 0..=24).prop_map(B::Bytes),
    ];
    leaf.prop_recursive(depth, 32, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..=4).prop_map(B::List),
            prop::collection::vec((prop::collection::vec(any::<u8>(), 0..=8), inner), 0..=4)
                .prop_map(|pairs| B::Dict(pairs.into_iter().collect::<BTreeMap<_, _>>())),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(if cfg!(miri) { 16 } else { 256 }))]

    #[test]
    fn wire_msg_round_trip(msg in arb_msg()) {
        let encoded = msg.encode();
        prop_assert_eq!(Msg::decode(&encoded), Some(msg));
    }

    #[test]
    fn wire_msg_numbered_chan_data_parity(
        seq in any::<u64>(),
        socket in "[a-z0-9_-]{0,24}",
        channel in any::<u8>(),
        data in prop::collection::vec(any::<u8>(), 0..=256),
    ) {
        let mut fast = encode_numbered_chan_data_unnumbered(&socket, channel, true, &data);
        stamp_numbered_frame(&mut fast, seq);

        let expected = Msg::Numbered {
            n: seq,
            msg: Box::new(Msg::ChanData {
                socket: socket.clone(),
                channel,
                reliable: true,
                data: data.clone(),
            }),
        };
        let slow = expected.encode();
        prop_assert_eq!(&fast, &slow);
        prop_assert_eq!(Msg::decode(&fast), Some(expected));

        let inner = &fast[9..];
        let borrowed = decode_chan_data_ref(inner);
        prop_assert_eq!(borrowed, Some((socket.as_str(), channel, true, data.as_slice())));
    }

    #[test]
    fn wire_msg_decode_never_panics_or_overflows_stack(
        bytes in prop::collection::vec(any::<u8>(), 0..=256),
        nested_depth in 2usize..16,
    ) {
        let _ = Msg::decode(&bytes);

        // Nested Numbered frames (tag 25 wrapping tag 25) must be rejected immediately.
        let mut nested = Vec::with_capacity(nested_depth * 9 + 1);
        for i in 0..nested_depth {
            nested.push(25);
            nested.extend_from_slice(&(i as u64).to_le_bytes());
        }
        nested.push(24); // OwnerHere
        nested.extend_from_slice(&0u32.to_le_bytes());
        prop_assert_eq!(Msg::decode(&nested), None);
    }

    #[test]
    fn beacon_round_trip_and_fuzz(
        game in "[a-z0-9_]{0,32}",
        id in arb_peer_id(),
        port in any::<u16>(),
        junk in prop::collection::vec(any::<u8>(), 0..=128),
    ) {
        let b = Beacon {
            game: game.clone(),
            id,
            port,
        };
        let enc = b.encode();
        prop_assert_eq!(Beacon::decode(&enc), Some(b));
        prop_assert_eq!(Beacon::peek(&enc), Some((crate::wire::VERSION, game, id)));
        let _ = Beacon::decode(&junk);
        let _ = Beacon::peek(&junk);
    }

    #[test]
    fn crypto_seal_open_round_trip_and_tamper_rejection(
        psk in any::<[u8; 32]>(),
        counter in any::<u64>(),
        ad in prop::collection::vec(any::<u8>(), 0..=64),
        plain in prop::collection::vec(any::<u8>(), 0..=256),
        flip_idx in any::<usize>(),
    ) {
        let (a, b) = (Ephemeral::new(), Ephemeral::new());
        let ka = Keys::derive(&psk, &a, &b.blob);
        let kb = Keys::derive(&psk, &b, &a.blob);
        prop_assert!(ka.is_some());
        prop_assert!(kb.is_some());
        if let (Some(ka), Some(kb)) = (ka, kb) {
            let sealed = ka.seal(counter, &ad, &plain);
            prop_assert_eq!(sealed.len(), plain.len() + 16);

            // In-place slice seal produces identical ciphertext + tag.
            let mut buf = vec![0u8; ad.len() + plain.len() + 16];
            buf[..ad.len()].copy_from_slice(&ad);
            buf[ad.len()..ad.len() + plain.len()].copy_from_slice(&plain);
            let total = ka.seal_in_place_slice(counter, &mut buf, ad.len(), plain.len());
            prop_assert_eq!(total, Some(ad.len() + sealed.len()));
            if let Some(total) = total {
                prop_assert_eq!(&buf[ad.len()..total], sealed.as_slice());
            }

            // Valid open matches plaintext.
            prop_assert_eq!(kb.open(counter, &ad, &sealed), Some(plain.clone()));
            let mut open_buf = sealed.clone();
            prop_assert_eq!(
                kb.open_in_place_slice(counter, &ad, &mut open_buf),
                Some(plain.as_slice())
            );

            // Single-bit flip must always fail authentication and leave buffer intact.
            let mut tampered = sealed;
            let idx = flip_idx % tampered.len();
            tampered[idx] ^= 0x01;
            let snapshot = tampered.clone();
            prop_assert_eq!(kb.open(counter, &ad, &tampered), None);
            prop_assert_eq!(kb.open_in_place_slice(counter, &ad, &mut tampered), None);
            prop_assert_eq!(tampered, snapshot);
        }
    }

    #[test]
    fn replay_window_accepts_first_seen_and_rejects_duplicates(
        seq in prop::collection::vec(0u64..512, 1..=32),
    ) {
        let mut replay = Replay::default();
        let mut newest: Option<u64> = None;
        for c in seq {
            let fresh = replay.fresh(c);
            if let Some(n) = newest && n.saturating_sub(c) >= 128 {
                prop_assert!(!fresh);
            }
            if fresh {
                replay.commit(c);
                prop_assert!(!replay.fresh(c));
                newest = Some(newest.map_or(c, |n| n.max(c)));
            }
        }
    }

    #[test]
    fn bencode_round_trip_and_panic_freedom(
        val in arb_bencode(3),
        junk in prop::collection::vec(any::<u8>(), 0..=96),
    ) {
        let enc = val.to_vec();
        prop_assert_eq!(B::decode(&enc), Some(val));
        let _ = B::decode(&junk);
    }
}
