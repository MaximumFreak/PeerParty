use super::plugin::*;
use super::shared_server::*;
use super::*;

pub(super) const V: Version = Version {
    protocol: 6,
    fusion: (2, 0, 6),
};

pub(super) fn join(peer_mode: u8, game_mode: u8) -> Vec<u8> {
    encode(&Message::new(
        V,
        Body::Join {
            kind: 1,
            game_mode,
            peer_mode,
            requests: 0,
            unique_id: None,
            player_ref: -1,
            player_counter: 0,
        },
    ))
}

pub(super) fn reflexive(actor: i32, private: u64) -> Vec<u8> {
    encode(&Message::new(
        V,
        Body::ReflexiveInfo {
            actor,
            public: [0; 3],
            private: [private, 0, 0],
            nat: 2,
            unique_id: None,
        },
    ))
}

pub(super) fn bodies(out: &Out, to: i32) -> Vec<Body> {
    out.iter()
        .filter(|(a, _)| *a == to)
        .flat_map(|(_, d)| decode(d))
        .map(|m| m.body)
        .collect()
}

/// A Fusion 2 client takes its PlayerRef from the Join that confirms it: without it
/// (a protocol 6 answer) every client was player 0, and a second one took the first's
/// objects for its own and never got its own player going.
#[test]
fn shared_peers_get_their_player_in_the_join_and_the_connection() {
    let v10 = Version {
        protocol: 10,
        fusion: (2, 0, 9),
    };
    let join = |kind| {
        encode(&Message::new(
            v10,
            Body::Join {
                kind,
                game_mode: SHARED,
                peer_mode: PEER_CLIENT,
                requests: 0,
                unique_id: None,
                player_ref: -1,
                player_counter: 0,
            },
        ))
    };
    let mut p = Plugin::default();
    let mut log = Vec::new();
    let mut players = Vec::new();
    for actor in [1, 2] {
        let out = p.handle(actor, &join(1), || [actor as u8; 8], &mut log);
        let m: Vec<Message> = out
            .iter()
            .filter(|(a, _)| *a == actor)
            .flat_map(|(_, d)| decode(d))
            .collect();
        assert_eq!(m[0].version.protocol, 10, "answered in its own protocol");
        let Body::Join {
            kind: 2,
            player_ref,
            ..
        } = m[0].body
        else {
            panic!("{:?}", m[0])
        };
        players.push(player_ref);
    }
    assert_eq!(players, vec![0, 1]);
    // Their connections to the Shared server: actor 2 first, still player 1.
    for actor in [2, 1] {
        let mut c = vec![0u8; 152];
        c[0] = 1;
        c[1] = 1;
        let out = p.relay(actor, &c, 10, 4, 1, &mut log);
        let (_, a) = out.iter().find(|(to, _)| *to == actor).unwrap();
        assert_eq!(
            i16::from_le_bytes([a[10], a[11]]),
            actor as i16 - 1,
            "actor {actor}"
        );
    }
    // A Join at protocol 10 reads back whole.
    let m = Message::new(
        v10,
        Body::Join {
            kind: 2,
            game_mode: SHARED,
            peer_mode: PEER_CLIENT,
            requests: 2,
            unique_id: Some(vec![9; 8]),
            player_ref: 5,
            player_counter: 0,
        },
    );
    assert_eq!(decode(&encode(&m)), vec![m]);
}

#[test]
fn bit_stream_matches_fusions_layout() {
    // A bool then a byte straddles a byte boundary, low bit first.
    let mut w = BitWriter::default();
    w.bool(true);
    w.u8(0xFF);
    w.string(Some("ab"));
    assert_eq!(w.data[0], 0xFF);
    assert_eq!(w.data[1] & 1, 1);
    let mut r = BitReader::new(&w.data);
    assert_eq!(r.bool(), Some(true));
    assert_eq!(r.u8(), Some(0xFF));
    assert_eq!(r.string(), Some(Some("ab".into())));
    for m in [
        Message::new(
            V,
            Body::Join {
                kind: 2,
                game_mode: 1,
                peer_mode: 2,
                requests: 6,
                unique_id: Some(vec![1, 2, 3, 4, 5, 6, 7, 8]),
                player_ref: -1,
                player_counter: 0,
            },
        ),
        Message::new(
            V,
            Body::Start {
                remote_server: 3,
                requests: 4,
            },
        ),
        Message::new(
            V,
            Body::Snapshot {
                tick: 99,
                network_id: 7,
                kind: 2,
                size: 0,
                crc: 0,
                data: None,
            },
        ),
        Message::new(
            V,
            Body::NetworkConfig {
                kind: 2,
                config: Some("{\"x\":1}".into()),
            },
        ),
        Message::new(
            Version {
                protocol: 1,
                fusion: (0, 0, 0),
            },
            Body::Disconnect { reason: 5 },
        ),
    ] {
        assert_eq!(
            decode(&encode(&m)),
            vec![if m.version.protocol < 3 {
                Message {
                    custom: Some(String::new()),
                    ..m.clone()
                }
            } else {
                m.clone()
            }]
        );
    }
}

#[test]
fn host_and_client_are_introduced() {
    let mut p = Plugin::default();
    let mut log = Vec::new();
    let uid = || [9u8; 8];
    // The client comes first and waits for the host.
    let out = p.handle(2, &join(PEER_CLIENT, CLIENT_SERVER), uid, &mut log);
    assert!(matches!(bodies(&out, 2)[..], [Body::Join { kind: 2, .. }]));
    let out = p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), uid, &mut log);
    let host = bodies(&out, 1);
    assert!(
        matches!(host[0], Body::Join { kind: 2, requests, .. } if requests & join_requests::NETWORK_CONFIG != 0)
    );
    assert!(matches!(
        host[1],
        Body::Start {
            remote_server: 1,
            ..
        }
    ));
    assert!(matches!(
        bodies(&out, 2)[..],
        [Body::Start {
            remote_server: 1,
            requests: start_requests::WAIT_FOR_REFLEXIVE_INFO
        }]
    ));
    // Addresses: the client's reaches the host; the host's reaches the client once known.
    let out = p.handle(2, &reflexive(2, 0xC0A8), uid, &mut log);
    assert!(
        matches!(bodies(&out, 1)[..], [Body::ReflexiveInfo { actor: 2, ref unique_id, .. }] if unique_id.as_deref() == Some(&[9u8; 8][..]))
    );
    assert!(bodies(&out, 2).is_empty());
    let out = p.handle(1, &reflexive(1, 0xC0A9), uid, &mut log);
    assert!(matches!(
        bodies(&out, 2)[..],
        [Body::ReflexiveInfo {
            actor: 1,
            private: [0xC0A9, 0, 0],
            ..
        }]
    ));
    // Host-migration snapshots are confirmed.
    let snap = encode(&Message::new(
        V,
        Body::Snapshot {
            tick: 50,
            network_id: 3,
            kind: 1,
            size: 64,
            crc: 1,
            data: Some(vec![1; 10]),
        },
    ));
    let out = p.handle(1, &snap, uid, &mut log);
    assert!(matches!(
        bodies(&out, 1)[..],
        [Body::Snapshot {
            tick: 50,
            kind: 2,
            ..
        }]
    ));
}

#[test]
fn early_client_reflexive_info_reaches_host_on_join() {
    let mut p = Plugin::default();
    let mut log = Vec::new();
    let uid = || [9u8; 8];
    p.handle(2, &join(PEER_CLIENT, CLIENT_SERVER), uid, &mut log);
    // Client reports its reflexive addresses before the host has joined.
    let out = p.handle(2, &reflexive(2, 0xC0A8), uid, &mut log);
    assert!(out.is_empty());
    // When the host joins, it receives the client's cached ReflexiveInfo.
    let out = p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), uid, &mut log);
    assert!(bodies(&out, 1).iter().any(|b| matches!(
        b,
        Body::ReflexiveInfo { actor: 2, private: [0xC0A8, 0, 0], unique_id, .. }
            if unique_id.as_deref() == Some(&[9u8; 8][..])
    )));
}

#[test]
fn shared_peers_connect_to_the_plugin() {
    let mut p = Plugin::default();
    let mut log = Vec::new();
    let out = p.handle(1, &join(PEER_CLIENT, SHARED), || [1; 8], &mut log);
    assert!(matches!(
        bodies(&out, 1)[..],
        [
            Body::Join {
                kind: 2,
                requests: join_requests::NETWORK_CONFIG,
                ..
            },
            Body::Start {
                requests: start_requests::CONNECT_TO_SHARED,
                ..
            }
        ]
    ));
    // A duplicate Join from the first peer before its NetworkConfig arrives keeps
    // its server flag and config request.
    let out = p.handle(1, &join(PEER_CLIENT, SHARED), || [1; 8], &mut log);
    assert!(matches!(
        bodies(&out, 1)[..],
        [
            Body::Join {
                kind: 2,
                requests: join_requests::NETWORK_CONFIG,
                ..
            },
            Body::Start {
                requests: start_requests::CONNECT_TO_SHARED,
                ..
            }
        ]
    ));
    let out = p.handle(2, &join(PEER_CLIENT, SHARED), || [2; 8], &mut log);
    assert!(matches!(
        bodies(&out, 2)[..],
        [
            Body::Join {
                kind: 2,
                requests: 0,
                ..
            },
            Body::Start { .. }
        ]
    ));
    let config = r#"{"Simulation":{"InputDataWordCount":0,"TickRate":30,"DefaultPlayers":4}}"#;
    p.handle(
        1,
        &encode(&Message::new(
            V,
            Body::NetworkConfig {
                kind: 2,
                config: Some(config.into()),
            },
        )),
        || [1; 8],
        &mut log,
    );
    let c = config_numbers(p.config.as_deref());
    assert_eq!((c.tick_rate, c.players), (30, 4));
    // A duplicate Join after NetworkConfig keeps the server flag without re-requesting config.
    let out = p.handle(1, &join(PEER_CLIENT, SHARED), || [1; 8], &mut log);
    assert!(matches!(
        bodies(&out, 1)[..],
        [
            Body::Join {
                kind: 2,
                requests: 0,
                ..
            },
            Body::Start {
                requests: start_requests::CONNECT_TO_SHARED,
                ..
            }
        ]
    ));
    assert!(p.peers[&1].server);
    // Fusion 2's names; the selection's "Client" is read inside it, not elsewhere.
    let f2 = r#"{"PeerMode":0,"Client":5,"Simulation":{"PlayerCount":6,"TickRateSelection":{"Client":64,"ServerIndex":1,"ClientSendIndex":0,"ServerSendIndex":2}}}"#;
    let c = config_numbers(Some(f2));
    assert_eq!(
        (
            c.tick_rate,
            c.players,
            c.server_index,
            c.client_send_index,
            c.server_send_index
        ),
        (64, 6, 1, 0, 2)
    );
    assert_eq!(c.resolve_rates(), [64, 64, 32, 16]);
    // Fusion 2.1 carries explicit *Interval divisors alongside the legacy *Index fields.
    let f21 = r#"{"Simulation":{"PlayerCount":4,"TickRateSelection":{"Client":32,"ClientSendInterval":2,"ServerTickInterval":1,"ServerSendInterval":2,"ClientSendIndex":2,"ServerIndex":1,"ServerSendIndex":2}}}"#;
    assert_eq!(config_numbers(Some(f21)).resolve_rates(), [32, 16, 32, 16]);
    // A Host mode peer can't join a Shared room.
    let out = p.handle(3, &join(PEER_SERVER, CLIENT_SERVER), || [3; 8], &mut log);
    assert!(matches!(
        bodies(&out, 3)[..],
        [Body::Disconnect {
            reason: INCOMPATIBLE_CONFIGURATION
        }]
    ));
}

#[test]
fn second_hosts_are_refused() {
    let mut p = Plugin::default();
    let mut log = Vec::new();
    p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
    let out = p.handle(2, &join(PEER_SERVER, CLIENT_SERVER), || [2; 8], &mut log);
    assert!(matches!(
        bodies(&out, 2)[..],
        [Body::Disconnect {
            reason: SERVER_ALREADY_IN_ROOM
        }]
    ));
    // The host leaves: the session ended with it, nobody else takes it over; the
    // same actor rejoining does.
    assert!(p.left(1, &mut log).is_empty());
    let out = p.handle(3, &join(PEER_SERVER, CLIENT_SERVER), || [3; 8], &mut log);
    assert!(matches!(
        bodies(&out, 3)[..],
        [Body::Disconnect {
            reason: SERVER_ALREADY_IN_ROOM
        }]
    ));
    let out = p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
    assert!(
        !bodies(&out, 1)
            .iter()
            .any(|b| matches!(b, Body::Disconnect { .. })),
        "the host's own rejoin"
    );
}

#[test]
fn versioned_plugin_names_and_protocol_gaps_are_logged() {
    assert!(is_plugin_name("FusionPlugin"));
    assert!(is_plugin_name("FusionPlugin21"));
    assert!(!is_plugin_name("FusionPluginBeta"));
    assert!(!is_plugin_name("OtherPlugin"));

    let mut p = Plugin::with_name("FusionPlugin21".into());
    let mut log = Vec::new();
    let v12 = Version {
        protocol: 12,
        fusion: (2, 1, 1),
    };
    let join = Body::Join {
        kind: 1,
        game_mode: SHARED,
        peer_mode: PEER_CLIENT,
        requests: 0,
        unique_id: None,
        player_ref: -1,
        player_counter: 0,
    };
    // Fusion 2.1's own protocol (12) is spoken: no gap.
    let out = p.handle(
        1,
        &encode(&Message::new(v12, join.clone())),
        || [1; 8],
        &mut log,
    );
    assert!(!out.is_empty());
    assert!(!log.iter().any(|l| l.contains("gap:")), "{log:?}");
    // A newer one is read as 12 and said.
    let mut raw = encode(&Message::new(v12, join));
    raw[1] = 13;
    let out = p.handle(2, &raw, || [2; 8], &mut log);
    assert!(!out.is_empty());
    assert!(
        log.iter().any(|l| l.contains("gap:")
            && l.contains("protocol 13")
            && l.contains("FusionPlugin21")),
        "{log:?}"
    );

    log.clear();
    p.handle(1, &[99, 11, 2, 0, 0, 0], || [1; 8], &mut log);
    assert!(
        log.iter().any(|l| l.contains("gap:")
            && l.contains("stopped at bit 0")
            && l.contains("id=Some(99)")),
        "{log:?}"
    );
}

pub(super) const V21: Version = Version {
    protocol: 12,
    fusion: (2, 1, 1),
};

pub(super) fn join21(peer_mode: u8, game_mode: u8) -> Vec<u8> {
    encode(&Message::new(
        V21,
        Body::Join {
            kind: 1,
            game_mode,
            peer_mode,
            requests: 0,
            unique_id: None,
            player_ref: 0,
            player_counter: 0,
        },
    ))
}

#[test]
fn hex_head_and_push_hex_spaced_match_legacy_format() {
    let legacy = |b: &[u8], limit: usize| {
        let hex: Vec<String> = b.iter().take(limit).map(|x| format!("{x:02x}")).collect();
        format!(
            "{} bytes {}{}",
            b.len(),
            hex.join(" "),
            if b.len() > limit { " ..." } else { "" }
        )
    };
    let all: Vec<u8> = (0u8..=255).collect();
    for limit in [0, 1, 64, 160] {
        for slice in [
            &[][..],
            &[0x0a][..],
            &[0x00, 0x0f, 0x10, 0xff][..],
            &all[..all.len().min(limit)],
            &all[..],
        ] {
            assert_eq!(hex_head(slice, limit), legacy(slice, limit));
        }
    }
    let mut buf = String::from("prefix: ");
    push_hex_spaced(&mut buf, &all[..3], 64);
    assert_eq!(buf, "prefix: 00 01 02");
}
