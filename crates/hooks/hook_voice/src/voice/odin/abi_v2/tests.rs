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

#[test]
fn dispatch_lock_nests_with_state_without_same_rank_panic() {
    let _dispatch = crate::sys::lock(&DISPATCH_LOCK);
    let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
    let _ = s.initialized;
}

#[test]
fn dispatch_calls_skips_stale_room_datagram_and_socket_entries() {
    use std::ffi::{CString, c_char};
    use std::sync::atomic::{AtomicBool, Ordering};

    static CALLED: AtomicBool = AtomicBool::new(false);
    CALLED.store(false, Ordering::SeqCst);

    unsafe extern "C" fn rpc_should_not_run(
        _room: *mut OdinRoom,
        _json: *const c_char,
        _ud: *mut c_void,
    ) {
        CALLED.store(true, Ordering::SeqCst);
    }

    unsafe extern "C" fn dgram_should_not_run(
        _room: *mut OdinRoom,
        _props: *const OdinDatagramProperties,
        _bytes: *const u8,
        _len: u32,
        _ud: *mut c_void,
    ) {
        CALLED.store(true, Ordering::SeqCst);
    }

    unsafe extern "C" fn sock_should_not_run(
        _sock: *mut OdinSocket,
        _bytes: *const u8,
        _len: u32,
        _ud: *mut c_void,
    ) {
        CALLED.store(true, Ordering::SeqCst);
    }

    dispatch_calls(vec![
        PendingV2Call::Rpc {
            room_ptr: 0xdead_0001,
            cb: rpc_should_not_run,
            user_data: 0,
            json: CString::new("{}").expect("valid cstr"),
        },
        PendingV2Call::Datagram {
            room_ptr: 0xdead_0002,
            cb: dgram_should_not_run,
            user_data: 0,
            props: OdinDatagramProperties::default(),
            bytes: vec![1, 2, 3],
            cipher_ptr: 0xdead_0003,
        },
        PendingV2Call::Socket {
            socket_ptr: 0xdead_0004,
            cb: sock_should_not_run,
            user_data: 0,
            bytes: vec![4, 5, 6],
        },
    ]);
    assert!(!CALLED.load(Ordering::SeqCst));
    assert!(!IN_DISPATCH.get());
}

#[test]
fn reentrant_shutdown_defers_frees_and_skips_pump_join() {
    use std::ffi::{CString, c_char};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    static TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    static SHUTDOWN_RETURNED: AtomicBool = AtomicBool::new(false);
    static DEFERRED_BEFORE_EXIT: AtomicBool = AtomicBool::new(false);
    SHUTDOWN_RETURNED.store(false, Ordering::SeqCst);
    DEFERRED_BEFORE_EXIT.store(false, Ordering::SeqCst);

    unsafe extern "C" fn reentrant_rpc_cb(
        _room: *mut OdinRoom,
        _json: *const c_char,
        _ud: *mut c_void,
    ) {
        let (pump_started_tx, pump_started_rx) = mpsc::channel();
        let pump_handle = std::thread::spawn(move || {
            let _ = pump_started_tx.send(());
            // Blocks on DISPATCH_LOCK held by the outer `dispatch_calls` frame.
            let _g = crate::sys::lock(&DISPATCH_LOCK);
        });
        pump_started_rx.recv().expect("pump thread started");
        std::thread::sleep(std::time::Duration::from_millis(20));
        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            s.pump_thread = Some(pump_handle);
        }
        room::shutdown_inner();
        let has_deferred = {
            let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            !s.deferred_frees.is_empty() && !s.initialized
        };
        DEFERRED_BEFORE_EXIT.store(has_deferred, Ordering::SeqCst);
        SHUTDOWN_RETURNED.store(true, Ordering::SeqCst);
    }

    let raw_room = Box::into_raw(Box::new(OdinRoom { id: 9001 }));
    let raw_sock = Box::into_raw(Box::new(OdinSocket { id: 9002 }));

    {
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.initialized = true;
        s.rooms.insert(
            9001,
            RoomV2 {
                ptr: raw_room as usize,
                closed: false,
                room_name: "shutdown-test".to_string(),
                voice_room: "odin:shutdown-test".to_string(),
                connection_id: 1,
                own_peer_id: 1,
                own_user_id: "me".to_string(),
                own_user_data: Vec::new(),
                room_user_data: Vec::new(),
                own_pos: [0.0; 3],
                callbacks: RoomCallbacks {
                    on_datagram: None,
                    on_rpc: Some(reentrant_rpc_cb),
                    on_socket: None,
                    user_data: 0,
                },
                cipher_ptr: 0,
                peers: std::collections::HashMap::new(),
                stats: OdinConnectionStats::default(),
                ssrc_id: 1,
            },
        );
        s.sockets.insert(
            9002,
            SocketState {
                ptr: raw_sock as usize,
                room_id: 9001,
                room_ptr: raw_room as usize,
                kind: OdinSocketKind::Reliable,
                is_inbound: false,
                remote_peer_id: 1,
                label: 0,
                priority: 0,
                send_closed: false,
            },
        );
    }

    dispatch_calls(vec![PendingV2Call::Rpc {
        room_ptr: raw_room as usize,
        cb: reentrant_rpc_cb,
        user_data: 0,
        json: CString::new("{}").expect("valid cstr"),
    }]);

    assert!(SHUTDOWN_RETURNED.load(Ordering::SeqCst));
    assert!(
        DEFERRED_BEFORE_EXIT.load(Ordering::SeqCst),
        "shutdown inside dispatch must defer frees instead of freeing mid-dispatch"
    );
    assert!(!IN_DISPATCH.get());
    let deferred_left = {
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.deferred_frees.len()
    };
    assert_eq!(
        deferred_left, 0,
        "deferred frees must drain on dispatch exit"
    );
}

#[test]
fn in_dispatch_guard_restores_flag_and_drains_on_unwind() {
    static TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    let raw_room = Box::into_raw(Box::new(OdinRoom { id: 9003 }));
    let res = std::panic::catch_unwind(|| {
        let _in_dispatch = InDispatchGuard::enter();
        assert!(IN_DISPATCH.get());
        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            s.deferred_frees.push(DeferredFree {
                cipher_ptr: 0,
                sockets: Vec::new(),
                room_ptr: raw_room as usize,
            });
        }
        panic!("simulated callback unwind");
    });

    assert!(res.is_err());
    assert!(!IN_DISPATCH.get());
    let deferred_left = {
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.deferred_frees.len()
    };
    assert_eq!(deferred_left, 0);
}

#[test]
fn in_dispatch_guard_releases_dispatch_lock_before_cipher_free() {
    use std::sync::atomic::{AtomicBool, Ordering};

    static TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    static FREE_RAN: AtomicBool = AtomicBool::new(false);
    FREE_RAN.store(false, Ordering::SeqCst);

    unsafe extern "C" fn reentrant_cipher_free(_cipher: *mut OdinCipher) {
        assert!(!IN_DISPATCH.get());
        // Would self-deadlock if InDispatchGuard still held DISPATCH_LOCK during drain.
        let _g = crate::sys::lock(&DISPATCH_LOCK);
        FREE_RAN.store(true, Ordering::SeqCst);
    }

    let mut cipher = Box::new(OdinCipher {
        init: None,
        free: Some(reentrant_cipher_free),
        on_event: None,
        encrypt_datagram: None,
        decrypt_datagram: None,
        encrypt_message: None,
        decrypt_message: None,
        encrypt_user_data: None,
        decrypt_user_data: None,
        additional_capacity_datagram: 0,
        additional_capacity_message: 0,
        additional_capacity_user_data: 0,
    });
    let cipher_ptr = (&mut *cipher as *mut OdinCipher) as usize;
    {
        let _in_dispatch = InDispatchGuard::enter();
        assert!(IN_DISPATCH.get());
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.deferred_frees.push(DeferredFree {
            cipher_ptr,
            sockets: Vec::new(),
            room_ptr: 0,
        });
    }

    assert!(FREE_RAN.load(Ordering::SeqCst));
    assert!(!IN_DISPATCH.get());
    drop(cipher);
}

#[test]
fn silent_notify_still_valid_rejects_cleared_or_replaced_callback() {
    extern "C" fn cb_a(_dec: *mut OdinDecoder, _ev: i32, _ud: *mut c_void) {}
    extern "C" fn cb_b(_dec: *mut OdinDecoder, _ev: i32, _ud: *mut c_void) {}

    let mask = OdinAudioEvents::IsSilentChanged as i32;
    let ptr = 0x1000usize;
    let ud = 0x2000usize;
    let mut dec = DecoderState {
        ptr,
        pipeline_ptr: 0,
        sample_rate: 48_000,
        channels: 1,
        pcm_out: std::collections::VecDeque::new(),
        active_channels: 0,
        positions: std::collections::BTreeMap::new(),
        is_silent: true,
        stats: OdinDecoderStats::default(),
        event_filter: mask,
        event_cb: Some((cb_a, ud)),
        opus: None,
    };

    assert!(super::codec::silent_notify_still_valid(
        &dec, ptr, cb_a, ud, mask
    ));

    // Different decoder pointer (reused handle id).
    assert!(!super::codec::silent_notify_still_valid(
        &dec,
        ptr + 8,
        cb_a,
        ud,
        mask
    ));

    // Callback cleared inside `notify`.
    dec.event_cb = None;
    assert!(!super::codec::silent_notify_still_valid(
        &dec, ptr, cb_a, ud, mask
    ));

    // Callback replaced with a different function.
    dec.event_cb = Some((cb_b, ud));
    assert!(!super::codec::silent_notify_still_valid(
        &dec, ptr, cb_a, ud, mask
    ));

    // Callback kept, user_data replaced.
    dec.event_cb = Some((cb_a, ud + 1));
    assert!(!super::codec::silent_notify_still_valid(
        &dec, ptr, cb_a, ud, mask
    ));

    // Callback and user_data kept, filter bit cleared.
    dec.event_cb = Some((cb_a, ud));
    dec.event_filter = 0;
    assert!(!super::codec::silent_notify_still_valid(
        &dec, ptr, cb_a, ud, mask
    ));
}

#[test]
fn write_matching_positions_counts_writes_and_reports_overflow() {
    let p1 = OdinPosition {
        x: 1.0,
        y: 2.0,
        z: 3.0,
    };
    let p2 = OdinPosition {
        x: 4.0,
        y: 5.0,
        z: 6.0,
    };
    let mut positions = BTreeMap::new();
    positions.insert(0b0001, p1);
    positions.insert(0b0010, OdinPosition::default());
    positions.insert(0b0100, p2);

    // Null buffer reports exact count with fits = false (even on 0 matches).
    assert_eq!(
        super::codec::write_matching_positions(&positions, 0b0101, std::ptr::null_mut(), 4),
        (2, false)
    );
    assert_eq!(
        super::codec::write_matching_positions(&positions, 0b1000, std::ptr::null_mut(), 0),
        (0, false)
    );

    // Overflow writes up to cap and reports total count with fits = false.
    let mut small = [OdinPosition::default(); 1];
    assert_eq!(
        super::codec::write_matching_positions(&positions, 0b0101, small.as_mut_ptr(), small.len()),
        (2, false)
    );
    assert_eq!(small[0], p1);

    // Exact fit writes all matching entries with fits = true.
    let mut exact = [OdinPosition::default(); 2];
    assert_eq!(
        super::codec::write_matching_positions(&positions, 0b0101, exact.as_mut_ptr(), exact.len()),
        (2, true)
    );
    assert_eq!(exact, [p1, p2]);
}
