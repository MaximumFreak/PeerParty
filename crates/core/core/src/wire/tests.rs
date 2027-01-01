use super::codec::PREALLOC;
use super::*;
use crate::lobby::{Filter, Member, Op, Permission, Value};

#[test]
fn every_message_round_trips() {
    let mut lobby = Lobby::new("eos.lobby");
    lobby.id = "x".into();
    lobby.members.push(Member {
        id: PeerId([7; 16]),
        attrs: vec![Attr {
            key: "k".into(),
            value: Value::Double(1.5),
            public: false,
        }],
    });
    let mut query = Query::new("eos.lobby");
    query.member = Some(PeerId([3; 16]));
    query.filters = vec![
        Filter::Bucket {
            op: Op::Eq,
            value: "b".into(),
        },
        Filter::MinSlots(2),
        Filter::Attr {
            key: "m".into(),
            op: Op::Contains,
            value: Value::Str("v".into()),
        },
    ];
    let all = [
        Msg::Hello {
            version: VERSION,
            game: "g".into(),
            id: PeerId([1; 16]),
            name: "n".into(),
            udp: 50000,
            key: [7; 32],
            nonce: [8; 16],
        },
        Msg::Proof { sig: [9; 64] },
        Msg::Search { search: 9, query },
        Msg::SearchReply {
            search: 9,
            lobbies: vec![lobby.clone()],
        },
        Msg::JoinReply {
            lobby: "x".into(),
            result: JoinResult::Full,
            claim: Claim::make(&[3; 32], "x", PeerId([1; 16]), 2),
        },
        Msg::State {
            lobby: lobby.clone(),
            secret: [5; 32],
        },
        Msg::ChanData {
            socket: "s".into(),
            channel: 3,
            reliable: true,
            data: vec![1, 2, 3],
        },
        Msg::Presence {
            kv: vec![
                ("connect".into(), "abc".into()),
                ("status".into(), "".into()),
            ],
        },
        Msg::Invite {
            connect: "abc".into(),
            lobby: Some(lobby),
        },
        Msg::Invite {
            connect: String::new(),
            lobby: None,
        },
        Msg::Moved,
        Msg::Session {
            mine: 1,
            yours: 2,
            sent: 3,
            recv: 4,
            first: 5,
        },
        Msg::Ack { recv: u64::MAX },
        Msg::Bye,
        Msg::JoinElsewhere {
            lobby: "x".into(),
            owner: PeerId([9; 16]),
        },
        Msg::OwnerCheck {
            lobby: "x".into(),
            owner: PeerId([8; 16]),
        },
        Msg::OwnerHere { lobby: "x".into() },
        Msg::Numbered {
            n: 7,
            msg: Box::new(Msg::Leave { lobby: "x".into() }),
        },
        Msg::Resend { from: 9 },
        Msg::Relay {
            stream: 3,
            from: PeerId([1; 16]),
            to: PeerId([2; 16]),
            data: vec![4, 5],
        },
        Msg::RelayEnd {
            stream: 3,
            from: PeerId([1; 16]),
            to: PeerId([2; 16]),
        },
    ];
    for m in all {
        assert_eq!(Msg::decode(&m.encode()), Some(m));
    }
}

/// A number goes only around one message that counts: not around another number,
/// nor around what is about the stream itself.
#[test]
fn numbers_wrap_one_counted_message() {
    let wrap = |inner: &Msg| {
        let mut b = Msg::numbered_head(4, 0);
        b.extend_from_slice(&inner.encode());
        b
    };
    let leave = Msg::Leave { lobby: "x".into() };
    assert_eq!(
        Msg::decode(&wrap(&leave)),
        Some(Msg::Numbered {
            n: 4,
            msg: Box::new(leave.clone())
        })
    );
    assert_eq!(
        wrap(&leave),
        Msg::Numbered {
            n: 4,
            msg: Box::new(leave.clone())
        }
        .encode()
    );
    for not in [
        Msg::Ack { recv: 1 },
        Msg::Bye,
        Msg::Numbered {
            n: 1,
            msg: Box::new(leave),
        },
    ] {
        assert!(Msg::decode(&wrap(&not)).is_none(), "{not:?}");
    }
    // Numbers nested as deep as a stranger's largest frame allows are refused, not
    // decoded one level at a time until the stack runs out.
    let deep = Msg::numbered_head(1, 0).repeat(2 * 1024 * 1024 / 9);
    assert!(Msg::decode(&deep).is_none());
}

#[test]
fn a_claim_holds_only_for_its_lobby_owner_and_term() {
    let secret = crate::lobby::new_lobby_secret();
    let c = Claim::make(&secret, "lobby", PeerId([1; 16]), 3);
    assert_eq!(c.key, crate::lobby::lobby_key(&secret));
    assert!(c.holds("lobby", PeerId([1; 16])));
    assert!(!c.holds("lobby", PeerId([2; 16])));
    assert!(!c.holds("other", PeerId([1; 16])));
    assert!(!Claim { term: 4, ..c }.holds("lobby", PeerId([1; 16])));
    assert!(!Claim::default().holds("lobby", PeerId::default()));
}

/// A lobby whose permission is a number we don't know is refused, not taken as public.
#[test]
fn unknown_permissions_are_dropped() {
    let state = |permission| {
        let mut lobby = Lobby::new("eos.lobby");
        lobby.id = "x".into();
        lobby.permission = permission;
        Msg::State {
            lobby,
            secret: [0; 32],
        }
        .encode()
    };
    let (public, unlisted) = (state(Permission::Public), state(Permission::Unlisted));
    let at: Vec<usize> = (0..public.len())
        .filter(|&i| public[i] != unlisted[i])
        .collect();
    assert_eq!(at.len(), 1, "one byte holds the permission");
    assert!(Msg::decode(&unlisted).is_some());
    for bad in [5, 0x80, u8::MAX] {
        let mut m = public.clone();
        m[at[0]] = bad;
        assert!(Msg::decode(&m).is_none(), "permission {bad}");
    }
}

#[test]
fn truncated_or_padded_messages_are_dropped() {
    let m = Msg::Leave {
        lobby: "abc".into(),
    }
    .encode();
    assert!(Msg::decode(&m[..m.len() - 1]).is_none());
    let mut padded = m.clone();
    padded.push(0);
    assert!(Msg::decode(&padded).is_none());
    // A count far larger than the frame.
    assert!(Msg::decode(&[3, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0x7f]).is_none());
}

/// A list longer than the room set aside up front still decodes whole.
#[test]
fn long_lists_outgrow_the_room_set_aside() {
    let n = PREALLOC * 4 + 3;
    let kv: Vec<(String, String)> = (0..n).map(|i| (format!("k{i}"), "v".into())).collect();
    let m = Msg::Presence { kv };
    assert_eq!(Msg::decode(&m.encode()), Some(m));
    let mut lobby = Lobby::new("eos.lobby");
    lobby.attrs = (0..n)
        .map(|i| Attr {
            key: format!("a{i}"),
            value: Value::Int(i as i64),
            public: true,
        })
        .collect();
    lobby.members = (0..n)
        .map(|i| Member {
            id: PeerId([i as u8; 16]),
            attrs: Vec::new(),
        })
        .collect();
    let m = Msg::SearchReply {
        search: 1,
        lobbies: vec![lobby; 3],
    };
    assert_eq!(Msg::decode(&m.encode()), Some(m));
}

/// A frame packed with the smallest elements there are (an attribute with no key and
/// a bool is 7 bytes, and far more once decoded) is refused once that would pass the
/// decode budget; a few of them are fine.
#[test]
fn tiny_elements_cant_blow_up_in_memory() {
    let tiny = |n: usize| Msg::MemberAttrs {
        lobby: "x".into(),
        attrs: (0..n)
            .map(|_| Attr {
                key: String::new(),
                value: Value::Bool(true),
                public: true,
            })
            .collect(),
    };
    assert!(Msg::decode(&tiny(100).encode()).is_some());
    assert!(Msg::decode(&tiny(200_000).encode()).is_none());
}

/// A frame that claims as many elements as it has bytes, with none of them there, is
/// dropped without room for them being set aside first (16 million lobbies would be
/// gigabytes: more than a 32-bit game has).
#[test]
fn a_count_without_its_elements_costs_nothing() {
    for kind in [3u8, 15] {
        let mut frame = vec![kind];
        if kind == 3 {
            frame.extend_from_slice(&0u64.to_le_bytes());
        }
        let rest = MAX_FRAME - frame.len() - 4;
        frame.extend_from_slice(&(rest as u32).to_le_bytes());
        frame.resize(frame.len() + rest, 0xff);
        assert_eq!(frame.len(), MAX_FRAME);
        assert!(Msg::decode(&frame).is_none());
    }
}

#[test]
fn beacon_round_trips() {
    let b = Beacon {
        game: "eos:abc".into(),
        id: PeerId([4; 16]),
        port: 5000,
    };
    assert_eq!(
        Beacon::peek(&b.encode()),
        Some((VERSION, b.game.clone(), b.id))
    );
    assert_eq!(Beacon::decode(&b.encode()), Some(b.clone()));
    let mut trailing = b.encode();
    trailing.push(0x00);
    assert!(Beacon::decode(&trailing).is_none());
    assert!(Beacon::decode(b"nope").is_none());
    // Another version's: not a beacon to answer, but seen for what it is.
    let mut other = b.encode();
    other[4..6].copy_from_slice(&(VERSION - 1).to_le_bytes());
    assert!(Beacon::decode(&other).is_none());
    assert_eq!(Beacon::peek(&other), Some((VERSION - 1, b.game, b.id)));
}

#[test]
fn decode_chan_data_ref_matches_msg_decode() {
    let valid = [
        Msg::ChanData {
            socket: String::new(),
            channel: 0,
            reliable: false,
            data: Vec::new(),
        },
        Msg::ChanData {
            socket: "steam:p2p".into(),
            channel: 7,
            reliable: false,
            data: b"hello".to_vec(),
        },
        Msg::ChanData {
            socket: "rtc:room-1".into(),
            channel: 255,
            reliable: true,
            data: vec![0, 1, 2, 255],
        },
    ];
    for msg in valid {
        let encoded = msg.encode();
        let Msg::ChanData {
            socket,
            channel,
            reliable,
            data,
        } = &msg
        else {
            unreachable!()
        };
        assert_eq!(
            decode_chan_data_ref(&encoded),
            Some((socket.as_str(), *channel, *reliable, data.as_slice()))
        );
        // Every strict prefix is rejected by both decoders.
        for cut in 0..encoded.len() {
            assert_eq!(decode_chan_data_ref(&encoded[..cut]), None);
            assert_eq!(Msg::decode(&encoded[..cut]), None);
        }
        // Trailing bytes are rejected by both decoders.
        let mut padded = encoded.clone();
        padded.push(0);
        assert_eq!(decode_chan_data_ref(&padded), None);
        assert_eq!(Msg::decode(&padded), None);
    }

    // Any non-zero reliable byte decodes as true, matching Msg::decode.
    let mut nonzero_reliable = Msg::ChanData {
        socket: "s".into(),
        channel: 2,
        reliable: true,
        data: vec![9, 8],
    }
    .encode();
    // tag(1) + socket_len(4) + socket(1) + channel(1) = index 7 is reliable.
    nonzero_reliable[7] = 0x42;
    assert_eq!(
        decode_chan_data_ref(&nonzero_reliable),
        Some(("s", 2, true, &[9, 8][..]))
    );
    assert_eq!(
        Msg::decode(&nonzero_reliable),
        Some(Msg::ChanData {
            socket: "s".into(),
            channel: 2,
            reliable: true,
            data: vec![9, 8]
        })
    );

    // Invalid UTF-8 in socket name is rejected by both decoders.
    let mut bad_utf8 = Msg::ChanData {
        socket: "ab".into(),
        channel: 0,
        reliable: false,
        data: vec![1],
    }
    .encode();
    bad_utf8[5] = 0xff;
    bad_utf8[6] = 0xfe;
    assert_eq!(decode_chan_data_ref(&bad_utf8), None);
    assert_eq!(Msg::decode(&bad_utf8), None);

    // Lying lengths (huge u32) are rejected without panicking.
    assert_eq!(decode_chan_data_ref(&[13, 0xff, 0xff, 0xff, 0xff]), None);
    assert_eq!(
        decode_chan_data_ref(&[13, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]),
        None
    );

    // Non-ChanData messages return None.
    for other in [
        Msg::Bye,
        Msg::Ack { recv: 42 },
        Msg::ChanRequest { socket: "s".into() },
        Msg::Numbered {
            n: 1,
            msg: Box::new(Msg::ChanData {
                socket: "s".into(),
                channel: 0,
                reliable: true,
                data: vec![1],
            }),
        },
    ] {
        assert_eq!(decode_chan_data_ref(&other.encode()), None);
    }
}

#[test]
fn encode_numbered_chan_data_matches_msg_encode() {
    for (n, socket, channel, reliable, payload) in [
        (1u64, "udp", 0u8, true, b"".as_slice()),
        (42, "steam:p2p", 7, true, b"hello reliable world".as_slice()),
        (
            u64::MAX,
            "ipfwd:tcp:1",
            255,
            true,
            &[0xde, 0xad, 0xbe, 0xef],
        ),
    ] {
        let mut fast = encode_numbered_chan_data_unnumbered(socket, channel, reliable, payload);
        stamp_numbered_frame(&mut fast, n);
        let expected = Msg::Numbered {
            n,
            msg: Box::new(Msg::ChanData {
                socket: socket.into(),
                channel,
                reliable,
                data: payload.to_vec(),
            }),
        };
        assert_eq!(fast, expected.encode());
        assert_eq!(Msg::decode(&fast), Some(expected));
    }
}

#[test]
fn encode_numbered_relay_matches_msg_encode() {
    let large = vec![0x5a; 32 * 1024];
    for (n, stream, from, to, payload) in [
        (1u64, 0u64, PeerId([1; 16]), PeerId([2; 16]), b"".as_slice()),
        (
            42,
            7,
            PeerId([0xaa; 16]),
            PeerId([0xbb; 16]),
            b"hello relay world".as_slice(),
        ),
        (
            u64::MAX,
            u64::MAX,
            PeerId([0x10; 16]),
            PeerId([0x20; 16]),
            large.as_slice(),
        ),
    ] {
        let mut fast = encode_numbered_relay_unnumbered(stream, &from, &to, payload);
        stamp_numbered_frame(&mut fast, n);
        let expected = Msg::Numbered {
            n,
            msg: Box::new(Msg::Relay {
                stream,
                from,
                to,
                data: payload.to_vec(),
            }),
        };
        assert_eq!(fast, expected.encode());
        assert_eq!(Msg::decode(&fast), Some(expected));
    }
}
