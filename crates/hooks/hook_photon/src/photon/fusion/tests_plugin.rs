use super::plugin::*;
use super::shared_server::*;
use super::tests::*;
use super::*;

/// Fusion 2.1 (protocol 12, V1_7_0) adds the player counter after Join's encryption
/// keys and three messages; a client that read them as protocol 10 lost every field
/// after the keys (and the custom data string).
#[test]
fn fusion_2_1_messages_read_back_whole() {
    let join = Body::Join {
        kind: 2,
        game_mode: SHARED,
        peer_mode: PEER_CLIENT,
        requests: 2,
        unique_id: Some(vec![7; 8]),
        player_ref: 3,
        player_counter: 4,
    };
    let m = Message::new(V21, join.clone());
    assert_eq!(decode(&encode(&m)), vec![m.clone()]);
    // The counter is 32 bits, only from protocol 12 on.
    let v11 = Message::new(
        Version {
            protocol: 11,
            ..V21
        },
        join,
    );
    assert_eq!(encode(&m).len(), encode(&v11).len() + 4);
    let Body::Join { player_counter, .. } = decode(&encode(&v11))[0].body else {
        unreachable!()
    };
    assert_eq!(player_counter, 0);
    for body in [
        Body::PlayerRefMapping {
            actor: 5,
            player_ref: 2,
            unique_id: Some(vec![1, 2, 3, 4, 5, 6, 7, 8]),
        },
        Body::ChangeMasterClient { candidate: 3 },
        Body::DummyTrafficSync {
            interval: 1000,
            size: 16,
        },
    ] {
        let m = Message::new(V21, body);
        assert_eq!(decode(&encode(&m)), vec![m]);
    }
    // Several in one event, as Fusion packs them.
    let mut w = BitWriter::default();
    Message::new(V21, Body::ChangeMasterClient { candidate: 2 }).write(&mut w);
    Message::new(
        V21,
        Body::Start {
            remote_server: 0,
            requests: start_requests::CONNECT_TO_SHARED,
        },
    )
    .write(&mut w);
    assert_eq!(decode(&w.data).len(), 2);
}

/// Fusion 2.1 takes every peer's PlayerRef from its Join confirmation (Host mode
/// too), and its host throws "No PlayerRef mapping was found" for a client
/// connection the plugin didn't map; the plugin's players start at 1.
#[test]
fn fusion_2_1_host_mode_peers_get_players_and_the_host_their_mappings() {
    let mut p = Plugin::with_name("FusionPlugin21".into());
    let mut log = Vec::new();
    // A client before the host.
    let out = p.handle(3, &join21(PEER_CLIENT, CLIENT_SERVER), || [3; 8], &mut log);
    let m: Vec<Message> = out
        .iter()
        .filter(|(a, _)| *a == 3)
        .flat_map(|(_, d)| decode(d))
        .collect();
    assert_eq!(m[0].version.protocol, 12, "answered in its own protocol");
    assert!(
        matches!(
            m[0].body,
            Body::Join {
                kind: 2,
                player_ref: 1,
                player_counter: 1,
                ..
            }
        ),
        "{:?}",
        m[0]
    );
    let out = p.handle(1, &join21(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
    let host = bodies(&out, 1);
    assert!(
        matches!(
            host[0],
            Body::Join {
                kind: 2,
                player_ref: 2,
                player_counter: 2,
                ..
            }
        ),
        "{host:?}"
    );
    assert!(
        host.iter().any(|b| matches!(b, Body::PlayerRefMapping { actor: 3, player_ref: 1, unique_id } if unique_id.as_deref() == Some(&[3u8; 8][..]))),
        "{host:?}"
    );
    assert!(host.iter().any(|b| matches!(
        b,
        Body::Start {
            remote_server: 1,
            ..
        }
    )));
    // A client after the host: its mapping goes to the host at once.
    let out = p.handle(4, &join21(PEER_CLIENT, CLIENT_SERVER), || [4; 8], &mut log);
    assert!(matches!(
        bodies(&out, 4)[0],
        Body::Join {
            kind: 2,
            player_ref: 3,
            player_counter: 3,
            ..
        }
    ));
    assert!(matches!(
        bodies(&out, 1)[..],
        [Body::PlayerRefMapping {
            actor: 4,
            player_ref: 3,
            ..
        }]
    ));
    // Fusion 2.0 protocol 6 Host mode is answered as before (protocol 6, no players).
    let mut old = Plugin::default();
    let out = old.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
    let m: Vec<Message> = out.iter().flat_map(|(_, d)| decode(d)).collect();
    assert_eq!(m[0].version.protocol, 6);
    assert!(matches!(m[0].body, Body::Join { player_ref: -1, .. }));
    // Fusion 2.0 protocol 10 Host mode also gets players (starting at 0) and mappings.
    let v10 = Version {
        protocol: 10,
        fusion: (2, 0, 11),
    };
    let join10 = |peer_mode| {
        encode(&Message::new(
            v10,
            Body::Join {
                kind: 1,
                game_mode: CLIENT_SERVER,
                peer_mode,
                requests: 0,
                unique_id: None,
                player_ref: 0,
                player_counter: 0,
            },
        ))
    };
    let mut p10 = Plugin::default();
    let out = p10.handle(1, &join10(PEER_SERVER), || [1; 8], &mut log);
    let m: Vec<Message> = out
        .iter()
        .filter(|(a, _)| *a == 1)
        .flat_map(|(_, d)| decode(d))
        .collect();
    assert_eq!(m[0].version.protocol, 10);
    assert!(
        matches!(
            m[0].body,
            Body::Join {
                kind: 2,
                player_ref: 0,
                ..
            }
        ),
        "{:?}",
        m[0]
    );
    let out = p10.handle(2, &join10(PEER_CLIENT), || [2; 8], &mut log);
    assert!(matches!(
        bodies(&out, 2)[0],
        Body::Join {
            kind: 2,
            player_ref: 1,
            ..
        }
    ));
    assert!(matches!(
        bodies(&out, 1)[..],
        [Body::PlayerRefMapping {
            actor: 2,
            player_ref: 1,
            ..
        }]
    ));
}

#[test]
fn fusion_2_1_shared_players_start_at_1_and_master_client_requests_go_to_the_room() {
    let mut p = Plugin::with_name("FusionPlugin21".into());
    let mut log = Vec::new();
    let mut players = Vec::new();
    for actor in [1, 2] {
        let out = p.handle(
            actor,
            &join21(PEER_CLIENT, SHARED),
            || [actor as u8; 8],
            &mut log,
        );
        let Body::Join {
            kind: 2,
            player_ref,
            player_counter,
            ..
        } = bodies(&out, actor)[0]
        else {
            panic!()
        };
        players.push((player_ref, player_counter));
    }
    assert_eq!(players, vec![(1, 1), (2, 2)]);
    assert_eq!(p.take_master_request(), None);
    let out = p.handle(
        1,
        &encode(&Message::new(
            V21,
            Body::ChangeMasterClient { candidate: 2 },
        )),
        || [1; 8],
        &mut log,
    );
    assert!(out.is_empty());
    assert_eq!(p.take_master_request(), Some(2));
    assert_eq!(p.take_master_request(), None);
    // Unknown candidate or unknown sender must be ignored and must not overwrite.
    p.handle(
        1,
        &encode(&Message::new(
            V21,
            Body::ChangeMasterClient { candidate: 99 },
        )),
        || [1; 8],
        &mut log,
    );
    p.handle(
        99,
        &encode(&Message::new(
            V21,
            Body::ChangeMasterClient { candidate: 2 },
        )),
        || [99; 8],
        &mut log,
    );
    assert_eq!(p.take_master_request(), None);
    assert!(!log.iter().any(|l| l.contains("unhandled")), "{log:?}");
}

/// Fusion 2.1 Shared sessions get the 2.1 server (V2 transport): the 2.0 one answered
/// a 2.1 client's packets with nothing it could read.
#[test]
fn fusion_2_1_shared_sessions_get_the_2_1_server() {
    let mut p = Plugin::with_name("FusionPlugin21".into());
    let mut log = Vec::new();
    p.handle(1, &join21(PEER_CLIENT, SHARED), || [1; 8], &mut log);
    let mut c = vec![0u8; 152];
    c[0] = 1;
    c[1] = 1;
    let out = p.relay(1, &c, 10, 4, 1, &mut log);
    let (_, a) = out.iter().find(|(to, _)| *to == 1).unwrap();
    assert_eq!(
        (a[0], a[1], i16::from_le_bytes([a[10], a[11]])),
        (1, 2, 1),
        "Accepted, with the player from the Join"
    );
    let out = p.tick(100, &mut log);
    let (_, s) = out.iter().find(|(to, _)| *to == 1).expect("a state packet");
    assert_eq!((s[0], s[2]), (250, 1), "a V2 packet on the Game channel");
    assert!(
        log.iter().any(|l| l.contains("the Fusion 2.1 layout")),
        "{log:?}"
    );
    assert!(!log.iter().any(|l| l.contains("gap:")), "{log:?}");
    // Fusion 2.0 keeps the 2.0 server.
    let mut old = Plugin::default();
    old.handle(1, &join(PEER_CLIENT, SHARED), || [1; 8], &mut log);
    old.relay(1, &c, 10, 4, 1, &mut log);
    let out = old.tick(100, &mut log);
    assert!(out.iter().all(|(_, s)| s[0] != 250));
}

#[test]
fn fusion_protocol_and_hygiene_fixes() {
    let mut log = Vec::new();
    // 1. Pre-protocol-8 host must not receive PlayerRefMapping when a protocol-12 client joins.
    let mut mixed = Plugin::default();
    let _ = mixed.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
    let out = mixed.handle(2, &join21(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);
    assert!(
        !bodies(&out, 1)
            .iter()
            .any(|b| matches!(b, Body::PlayerRefMapping { .. })),
        "protocol 6 host must not receive PlayerRefMapping"
    );

    // 2. player_counter is monotonically non-decreasing across peer leaves.
    let mut p = Plugin::with_name("FusionPlugin21".into());
    let _ = p.handle(1, &join21(PEER_CLIENT, SHARED), || [1; 8], &mut log);
    let _ = p.handle(2, &join21(PEER_CLIENT, SHARED), || [2; 8], &mut log);
    p.left(2, &mut log);
    let out = p.handle(3, &join21(PEER_CLIENT, SHARED), || [3; 8], &mut log);
    assert!(matches!(
        bodies(&out, 3)[0],
        Body::Join {
            kind: 2,
            player_ref: 2,
            player_counter: 2,
            ..
        }
    ));
    p.left(2, &mut log);
    p.left(3, &mut log);
    let out = p.handle(4, &join21(PEER_CLIENT, SHARED), || [4; 8], &mut log);
    assert!(matches!(
        bodies(&out, 4)[0],
        Body::Join {
            kind: 2,
            player_counter: 2,
            ..
        }
    ));

    // 3. Disconnect and Snapshot ACK preserve the peer's negotiated protocol version.
    let mut hp = Plugin::with_name("FusionPlugin21".into());
    let _ = hp.handle(1, &join21(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
    let snap = encode(&Message::new(
        V21,
        Body::Snapshot {
            tick: 10,
            network_id: 1,
            kind: 1,
            size: 0,
            crc: 0,
            data: None,
        },
    ));
    let out = hp.handle(1, &snap, || [1; 8], &mut log);
    let ack_msgs: Vec<Message> = out
        .iter()
        .filter(|(a, _)| *a == 1)
        .flat_map(|(_, d)| decode(d))
        .collect();
    assert_eq!(ack_msgs.len(), 1);
    assert_eq!(ack_msgs[0].version.protocol, 12);
    let disc_out = hp.handle(2, &join21(PEER_SERVER, CLIENT_SERVER), || [2; 8], &mut log);
    let disc_msgs: Vec<Message> = disc_out
        .iter()
        .filter(|(a, _)| *a == 2)
        .flat_map(|(_, d)| decode(d))
        .collect();
    assert_eq!(disc_msgs.len(), 1);
    assert_eq!(disc_msgs[0].version.protocol, 12);
    assert!(matches!(disc_msgs[0].body, Body::Disconnect { .. }));

    // 4. Capture::open stays disabled when photon_trace is false (default).
    assert!(Capture::open(0, &mut log).is_none());
}

fn snapshot_msg(
    v: Version,
    tick: i32,
    network_id: u32,
    kind: u8,
    size: i32,
    crc: u64,
    data: Option<Vec<u8>>,
) -> Vec<u8> {
    encode(&Message::new(
        v,
        Body::Snapshot {
            tick,
            network_id,
            kind,
            size,
            crc,
            data,
        },
    ))
}

#[test]
fn host_migration_full_sequence_and_promotion() {
    let mut p = Plugin::with_name("FusionPlugin21".into());
    let mut log = Vec::new();
    // Host (actor 1) + two clients (actors 2 and 3) join in Fusion 2.1 protocol 12.
    p.handle(1, &join21(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
    p.handle(2, &join21(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);
    p.handle(3, &join21(PEER_CLIENT, CLIENT_SERVER), || [3; 8], &mut log);

    // Host uploads a snapshot -> confirmed with kind=2.
    let payload = vec![0xAB; 64];
    let out = p.handle(
        1,
        &snapshot_msg(
            V21,
            120,
            42,
            snapshot_kind::DATA,
            0,
            0xDEAD_BEEF,
            Some(payload.clone()),
        ),
        || [1; 8],
        &mut log,
    );
    assert!(matches!(
        bodies(&out, 1)[..],
        [Body::Snapshot {
            tick: 120,
            network_id: 42,
            kind: snapshot_kind::CONFIRMATION,
            ..
        }]
    ));

    // Host drops -> actor 2 (lowest remaining) gets HostMigration(Server) + Snapshot(Data);
    // actor 3 gets HostMigration(Client) only.
    let mig = p.left(1, &mut log);
    let to_host: Vec<Message> = mig
        .iter()
        .filter(|(a, _)| *a == 2)
        .flat_map(|(_, d)| decode(d))
        .collect();
    assert_eq!(to_host.len(), 2);
    assert_eq!(to_host[0].version.protocol, 12);
    assert_eq!(
        to_host[0].body,
        Body::HostMigration {
            peer_mode: PEER_SERVER
        }
    );
    assert_eq!(
        to_host[1].body,
        Body::Snapshot {
            tick: 120,
            network_id: 42,
            kind: snapshot_kind::DATA,
            size: 0,
            crc: 0xDEAD_BEEF,
            data: Some(payload),
        }
    );
    assert_eq!(
        bodies(&mig, 3),
        vec![Body::HostMigration {
            peer_mode: PEER_CLIENT
        }]
    );

    // Non-elected actor 3 cannot hijack host role during migration.
    let out = p.handle(3, &join21(PEER_SERVER, CLIENT_SERVER), || [3; 8], &mut log);
    assert!(matches!(
        bodies(&out, 3)[..],
        [Body::Disconnect {
            reason: SERVER_ALREADY_IN_ROOM
        }]
    ));

    // Elected new host (actor 2) joins as Server -> promoted, gets Join + Start;
    // actor 3 has not sent its post-migration Join yet, so it must NOT get Start prematurely.
    let out = p.handle(2, &join21(PEER_SERVER, CLIENT_SERVER), || [22; 8], &mut log);
    let h_bodies = bodies(&out, 2);
    assert!(matches!(
        h_bodies[0],
        Body::Join {
            kind: 2,
            peer_mode: PEER_SERVER,
            requests,
            ..
        } if requests & join_requests::NETWORK_CONFIG != 0
    ));
    assert!(h_bodies.iter().any(|b| matches!(
        b,
        Body::Start {
            remote_server: 2,
            requests: 0
        }
    )));
    assert!(
        bodies(&out, 3).is_empty(),
        "client awaiting post-migration Join must not receive premature Start"
    );

    // Actor 3 sends its post-migration Join(Client) -> gets Join + Start pointing at actor 2,
    // and new host actor 2 gets PlayerRefMapping for actor 3.
    let out = p.handle(3, &join21(PEER_CLIENT, CLIENT_SERVER), || [33; 8], &mut log);
    assert!(matches!(
        bodies(&out, 3)[..],
        [
            Body::Join {
                kind: 2,
                peer_mode: PEER_CLIENT,
                ..
            },
            Body::Start {
                remote_server: 2,
                requests: start_requests::WAIT_FOR_REFLEXIVE_INFO
            }
        ]
    ));
    assert!(matches!(
        bodies(&out, 2)[..],
        [Body::PlayerRefMapping { actor: 3, .. }]
    ));

    // Post-migration ReflexiveInfo exchange connects actor 3 to new host actor 2.
    let out = p.handle(3, &reflexive(3, 0x3333), || [33; 8], &mut log);
    assert!(matches!(
        bodies(&out, 2)[..],
        [Body::ReflexiveInfo {
            actor: 3,
            private: [0x3333, 0, 0],
            ..
        }]
    ));
    let out = p.handle(2, &reflexive(2, 0x2222), || [22; 8], &mut log);
    assert!(matches!(
        bodies(&out, 3)[..],
        [Body::ReflexiveInfo {
            actor: 2,
            private: [0x2222, 0, 0],
            ..
        }]
    ));
}

#[test]
fn host_migration_client_rejoins_before_new_host() {
    let mut p = Plugin::default();
    let mut log = Vec::new();
    p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
    p.handle(2, &join(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);
    p.handle(3, &join(PEER_CLIENT, CLIENT_SERVER), || [3; 8], &mut log);
    p.handle(
        1,
        &snapshot_msg(V, 10, 1, snapshot_kind::DATA, 16, 99, Some(vec![7; 16])),
        || [1; 8],
        &mut log,
    );
    let mig = p.left(1, &mut log);
    assert_eq!(bodies(&mig, 2).len(), 2);
    assert_eq!(bodies(&mig, 3).len(), 1);

    // Client 3 re-joins BEFORE elected host 2: gets Join confirmation only (waits for Start).
    let out = p.handle(3, &join(PEER_CLIENT, CLIENT_SERVER), || [33; 8], &mut log);
    assert!(matches!(bodies(&out, 3)[..], [Body::Join { kind: 2, .. }]));

    // Elected host 2 joins as Server: both host 2 and waiting client 3 now receive Start.
    let out = p.handle(2, &join(PEER_SERVER, CLIENT_SERVER), || [22; 8], &mut log);
    assert!(bodies(&out, 2).iter().any(|b| matches!(
        b,
        Body::Start {
            remote_server: 2,
            requests: 0
        }
    )));
    assert!(matches!(
        bodies(&out, 3)[..],
        [Body::Start {
            remote_server: 2,
            requests: start_requests::WAIT_FOR_REFLEXIVE_INFO
        }]
    ));
}

#[test]
fn host_migration_edge_cases_and_snapshot_bounds() {
    let mut p = Plugin::default();
    let mut log = Vec::new();
    p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
    p.handle(2, &join(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);

    // Non-host snapshot upload and clear are ignored (no confirmation, nothing stored).
    let out = p.handle(
        2,
        &snapshot_msg(V, 50, 5, snapshot_kind::DATA, 4, 1, Some(vec![9; 4])),
        || [2; 8],
        &mut log,
    );
    assert!(out.is_empty());
    assert!(p.snapshot.is_none());

    // Newer tick replaces older tick; stale older tick does NOT overwrite newer tick.
    p.handle(
        1,
        &snapshot_msg(V, 100, 10, snapshot_kind::DATA, 4, 111, Some(vec![1; 4])),
        || [1; 8],
        &mut log,
    );
    p.handle(
        1,
        &snapshot_msg(V, 80, 8, snapshot_kind::DATA, 4, 222, Some(vec![2; 4])),
        || [1; 8],
        &mut log,
    );
    assert_eq!(p.snapshot.as_ref().map(|s| s.tick), Some(100));
    p.handle(
        1,
        &snapshot_msg(V, 150, 15, snapshot_kind::DATA, 4, 333, Some(vec![3; 4])),
        || [1; 8],
        &mut log,
    );
    assert_eq!(
        p.snapshot.as_ref().map(|s| (s.tick, s.crc)),
        Some((150, 333))
    );

    // Non-host cannot clear host's snapshot.
    let out = p.handle(
        2,
        &snapshot_msg(V, 0, 0, snapshot_kind::CLEAR, 0, 0, None),
        || [2; 8],
        &mut log,
    );
    assert!(out.is_empty());
    assert!(p.snapshot.is_some());

    // Host Clear removes stored snapshot -> host leaving produces no migration.
    let out = p.handle(
        1,
        &snapshot_msg(V, 0, 0, snapshot_kind::CLEAR, 0, 0, None),
        || [1; 8],
        &mut log,
    );
    assert!(out.is_empty());
    assert!(p.snapshot.is_none());
    let mig = p.left(1, &mut log);
    assert!(mig.is_empty());

    // Oversized snapshot (> MAX_SNAPSHOT_BYTES) is not stored.
    let mut p2 = Plugin::default();
    p2.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
    p2.handle(2, &join(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);
    let mut out = Out::new();
    p2.message(
        1,
        Message::new(
            V,
            Body::Snapshot {
                tick: 200,
                network_id: 20,
                kind: snapshot_kind::DATA,
                size: 0,
                crc: 0,
                data: Some(vec![0u8; MAX_SNAPSHOT_BYTES + 1]),
            },
        ),
        &|| [1; 8],
        &mut out,
        &mut log,
    );
    assert!(p2.snapshot.is_none());
    assert!(matches!(
        bodies(&out, 1)[..],
        [Body::Snapshot {
            tick: 200,
            kind: snapshot_kind::CONFIRMATION,
            ..
        }]
    ));

    // Elected new host leaving before re-joining falls back cleanly to HostLeft.
    p2.handle(
        1,
        &snapshot_msg(V, 210, 21, snapshot_kind::DATA, 4, 444, Some(vec![4; 4])),
        || [1; 8],
        &mut log,
    );
    let mig = p2.left(1, &mut log);
    assert_eq!(bodies(&mig, 2).len(), 2);
    assert!(p2.left(2, &mut log).is_empty());
    let out = p2.handle(3, &join(PEER_SERVER, CLIENT_SERVER), || [3; 8], &mut log);
    assert!(matches!(
        bodies(&out, 3)[..],
        [Body::Disconnect {
            reason: SERVER_ALREADY_IN_ROOM
        }]
    ));
}

#[test]
fn host_migration_ignores_stale_reflexive_info_before_rejoin() {
    let mut p = Plugin::with_name("FusionPlugin21".into());
    let mut log = Vec::new();
    p.handle(1, &join21(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
    p.handle(2, &join21(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);
    p.handle(3, &join21(PEER_CLIENT, CLIENT_SERVER), || [3; 8], &mut log);
    p.handle(
        1,
        &snapshot_msg(V21, 50, 5, snapshot_kind::DATA, 8, 123, Some(vec![5; 8])),
        || [1; 8],
        &mut log,
    );
    let mig = p.left(1, &mut log);
    assert_eq!(bodies(&mig, 2).len(), 2);
    assert_eq!(bodies(&mig, 3).len(), 1);

    // Stale pre-migration ReflexiveInfo from un-rejoined client 3 while migrating is ignored.
    let out = p.handle(3, &reflexive(3, 0x1111), || [3; 8], &mut log);
    assert!(out.is_empty());

    // New host 2 promotes and reports its ReflexiveInfo; un-rejoined client 3 must NOT receive it.
    let _ = p.handle(2, &join21(PEER_SERVER, CLIENT_SERVER), || [22; 8], &mut log);
    let out = p.handle(2, &reflexive(2, 0x2222), || [22; 8], &mut log);
    assert!(
        bodies(&out, 3).is_empty(),
        "un-rejoined client must not receive new host's ReflexiveInfo"
    );

    // Stale pre-migration ReflexiveInfo from un-rejoined client 3 AFTER host 2 promoted is also ignored.
    let out = p.handle(3, &reflexive(3, 0x1112), || [3; 8], &mut log);
    assert!(
        out.is_empty(),
        "stale ReflexiveInfo from awaiting_rejoin peer must not be forwarded or answered"
    );

    // Once client 3 sends its post-migration Join and fresh ReflexiveInfo, both sides exchange addresses
    // using client 3's new unique_id.
    let _ = p.handle(3, &join21(PEER_CLIENT, CLIENT_SERVER), || [33; 8], &mut log);
    let out = p.handle(3, &reflexive(3, 0x3333), || [33; 8], &mut log);
    assert!(matches!(
        bodies(&out, 2).as_slice(),
        [Body::ReflexiveInfo {
            actor: 3,
            private: [0x3333, 0, 0],
            unique_id: Some(uid),
            ..
        }] if uid.as_slice() == [33; 8]
    ));
    assert!(matches!(
        bodies(&out, 3).as_slice(),
        [Body::ReflexiveInfo {
            actor: 2,
            private: [0x2222, 0, 0],
            ..
        }]
    ));
}
