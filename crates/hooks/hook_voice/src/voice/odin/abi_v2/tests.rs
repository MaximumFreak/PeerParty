use std::collections::BTreeMap;
use std::ffi::c_void;

use super::*;

#[test]
fn v2_abi_sizes_discriminants_and_datagram_round_trip() {
    assert_eq!(OdinError::Success as i32, 0);
    assert_eq!(OdinError::NoData as i32, 1);
    assert_eq!(OdinError::ArgumentNull as i32, -11);
    assert_eq!(OdinError::AudioVoiceIsolationFailed as i32, -46);
    assert_eq!(OdinAudioEvents::IsSilentChanged as i32, 1);
    assert_eq!(OdinAudioEvents::PositionsChanged as i32, 2);
    assert_eq!(OdinAudioEvents::All as i32, -1);
    assert_eq!(std::mem::size_of::<OdinDatagramProperties>(), 40);
    assert_eq!(std::mem::size_of::<OdinConnectionStats>(), 40);
    assert_eq!(std::mem::size_of::<OdinDecoderStats>(), 32);
    assert_eq!(std::mem::size_of::<OdinPosition>(), 12);
    assert_eq!(std::mem::size_of::<OdinSocketInfo>(), 32);

    let mut positions = BTreeMap::new();
    positions.insert(
        0b01,
        OdinPosition {
            x: 1.0,
            y: 2.0,
            z: 3.0,
        },
    );
    positions.insert(
        0b10,
        OdinPosition {
            x: -4.0,
            y: 5.5,
            z: 0.0,
        },
    );
    let packed = pack_v2_audio_datagram(7, 0b11, 1, &positions, true, b"fake-opus");
    let unpacked = unpack_v2_audio_datagram(&packed).expect("valid datagram");
    assert_eq!(unpacked.channel_mask, 0b11);
    assert_eq!(unpacked.channels, 1);
    assert!(unpacked.is_opus);
    assert_eq!(unpacked.positions.len(), 2);
    assert_eq!(unpacked.payload, b"fake-opus");
    assert!(unpack_v2_audio_datagram(b"BAD!").is_none());

    assert!(resolve("odin_initialize").is_some());
    assert!(resolve("odin_room_create").is_some());
    assert!(resolve("odin_encoder_create_ex").is_some());
    assert!(resolve("odin_pipeline_insert_vi_effect").is_some());
    assert!(resolve("odin_socket_create").is_some());
    assert!(resolve("odin_debug_dump_state").is_some());
    assert!(resolve("odin_startup").is_none());
}

extern "C" fn noop_on_socket(
    _sock: *mut OdinSocket,
    _data: *const u8,
    _len: u32,
    _ud: *mut c_void,
) {
}

#[test]
fn inbound_sockets_are_capped_per_peer_and_per_room() {
    let mut s = V2State::default();
    let rid = s.alloc_id();
    s.rooms.insert(
        rid,
        RoomV2 {
            ptr: 0x1000,
            closed: false,
            room_name: "cap-room".to_string(),
            voice_room: "odin:cap-room".to_string(),
            connection_id: 1,
            own_peer_id: 1,
            own_user_id: "me".to_string(),
            own_user_data: Vec::new(),
            room_user_data: Vec::new(),
            own_pos: [0.0; 3],
            callbacks: RoomCallbacks {
                on_datagram: None,
                on_rpc: None,
                on_socket: Some(noop_on_socket),
                user_data: 0,
            },
            cipher_ptr: 0,
            peers: std::collections::HashMap::new(),
            stats: OdinConnectionStats::default(),
            ssrc_id: 1,
        },
    );

    let peer0 = PeerId([1; 16]);
    let mut calls = Vec::new();
    for label in 0..(MAX_INBOUND_SOCKETS_PER_PEER as i32 + 10) {
        let pkt = super::super::state::encode_v2_socket_data(1, label, 0, b"hi");
        handle_socket_data(&mut s, rid, peer0, &pkt, &mut calls);
    }
    assert_eq!(s.inbound_sockets.len(), MAX_INBOUND_SOCKETS_PER_PEER);
    assert_eq!(s.sockets.len(), MAX_INBOUND_SOCKETS_PER_PEER);
    assert_eq!(calls.len(), MAX_INBOUND_SOCKETS_PER_PEER);

    // Existing socket label still dispatches after reaching the per-peer cap.
    let reuse = super::super::state::encode_v2_socket_data(1, 0, 0, b"again");
    handle_socket_data(&mut s, rid, peer0, &reuse, &mut calls);
    assert_eq!(calls.len(), MAX_INBOUND_SOCKETS_PER_PEER + 1);
    assert_eq!(s.inbound_sockets.len(), MAX_INBOUND_SOCKETS_PER_PEER);

    // Distinct peers fill up to MAX_INBOUND_SOCKETS_PER_ROOM, then stop.
    let extra_peers = (MAX_INBOUND_SOCKETS_PER_ROOM / MAX_INBOUND_SOCKETS_PER_PEER) + 1;
    for p in 2u8..=(extra_peers as u8 + 1) {
        let peer = PeerId([p; 16]);
        for label in 0..(MAX_INBOUND_SOCKETS_PER_PEER as i32) {
            let pkt = super::super::state::encode_v2_socket_data(1, label, 0, b"hi");
            handle_socket_data(&mut s, rid, peer, &pkt, &mut calls);
        }
    }
    assert_eq!(s.inbound_sockets.len(), MAX_INBOUND_SOCKETS_PER_ROOM);
    assert_eq!(s.sockets.len(), MAX_INBOUND_SOCKETS_PER_ROOM);

    let ptrs: Vec<usize> = s.sockets.drain().map(|(_, sk)| sk.ptr).collect();
    s.inbound_sockets.clear();
    free_v2_resources(0, ptrs, 0);
}

#[test]
fn v2_handle_caps_reject_excess_rooms_codecs_and_outbound_sockets() {
    let mut s = V2State::default();
    assert!(s.can_add_room());
    assert!(s.can_add_decoder());
    assert!(s.can_add_encoder());
    assert!(s.can_add_outbound_socket());

    for _ in 0..MAX_ROOMS {
        assert!(s.can_add_room());
        let id = s.alloc_id();
        s.rooms.insert(
            id,
            RoomV2 {
                ptr: 0x1000 + id,
                closed: false,
                room_name: "cap-room".to_string(),
                voice_room: "odin:cap-room".to_string(),
                connection_id: 1,
                own_peer_id: 1,
                own_user_id: "me".to_string(),
                own_user_data: Vec::new(),
                room_user_data: Vec::new(),
                own_pos: [0.0; 3],
                callbacks: RoomCallbacks {
                    on_datagram: None,
                    on_rpc: None,
                    on_socket: None,
                    user_data: 0,
                },
                cipher_ptr: 0,
                peers: std::collections::HashMap::new(),
                stats: OdinConnectionStats::default(),
                ssrc_id: 1,
            },
        );
    }
    assert!(!s.can_add_room());

    for _ in 0..MAX_CODECS {
        assert!(s.can_add_decoder());
        let id = s.alloc_id();
        s.decoders.insert(
            id,
            DecoderState {
                ptr: 0x2000 + id,
                pipeline_ptr: 0,
                sample_rate: 48_000,
                channels: 1,
                pcm_out: std::collections::VecDeque::new(),
                active_channels: 0,
                positions: std::collections::BTreeMap::new(),
                is_silent: true,
                stats: OdinDecoderStats::default(),
                event_filter: 0,
                event_cb: None,
                opus: None,
            },
        );

        assert!(s.can_add_encoder());
        let eid = s.alloc_id();
        s.encoders.insert(
            eid,
            EncoderState {
                ptr: 0x3000 + eid,
                pipeline_ptr: 0,
                peer_id: 1,
                sample_rate: 48_000,
                channels: 1,
                pcm_acc: std::collections::VecDeque::new(),
                out_queue: std::collections::VecDeque::new(),
                positions: std::collections::BTreeMap::new(),
                is_silent: true,
                event_filter: 0,
                event_cb: None,
                opus: None,
            },
        );
    }
    assert!(!s.can_add_decoder());
    assert!(!s.can_add_encoder());

    // Inbound sockets do not count against MAX_OUTBOUND_SOCKETS.
    for i in 0..16 {
        let id = s.alloc_id();
        s.sockets.insert(
            id,
            SocketState {
                ptr: 0x4000 + id,
                room_id: 1,
                room_ptr: 0x1001,
                kind: OdinSocketKind::Reliable,
                is_inbound: true,
                remote_peer_id: 1,
                label: i,
                priority: 0,
                send_closed: false,
            },
        );
    }
    assert!(s.can_add_outbound_socket());

    for i in 0..MAX_OUTBOUND_SOCKETS {
        assert!(s.can_add_outbound_socket());
        let id = s.alloc_id();
        s.sockets.insert(
            id,
            SocketState {
                ptr: 0x5000 + id,
                room_id: 1,
                room_ptr: 0x1001,
                kind: OdinSocketKind::Reliable,
                is_inbound: false,
                remote_peer_id: 1,
                label: i as i32,
                priority: 0,
                send_closed: false,
            },
        );
    }
    assert!(!s.can_add_outbound_socket());
}
