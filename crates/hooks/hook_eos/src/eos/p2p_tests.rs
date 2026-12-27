use super::*;
use peerparty_core::PeerId;
use std::sync::atomic::AtomicUsize;

#[test]
fn resolve_covers_p2p_exports_and_rejects_unknown() {
    for name in [
        "EOS_P2P_SendPacket",
        "EOS_P2P_ReceivePacket",
        "EOS_P2P_GetNextReceivedPacketSize",
        "EOS_P2P_AcceptConnection",
        "EOS_P2P_CloseConnection",
        "EOS_P2P_CloseConnections",
        "EOS_P2P_AddNotifyPeerConnectionRequest",
        "EOS_P2P_AddNotifyPeerConnectionEstablished",
        "EOS_P2P_AddNotifyPeerConnectionClosed",
        "EOS_P2P_AddNotifyPeerConnectionInterrupted",
        "EOS_P2P_AddNotifyIncomingPacketQueueFull",
        "EOS_P2P_RemoveNotifyPeerConnectionClosed",
        "EOS_P2P_QueryNATType",
        "EOS_P2P_GetNATType",
        "EOS_P2P_SetRelayControl",
        "EOS_P2P_GetRelayControl",
        "EOS_P2P_SetPortRange",
        "EOS_P2P_GetPortRange",
        "EOS_P2P_SetPacketQueueSize",
        "EOS_P2P_GetPacketQueueInfo",
        "EOS_P2P_ClearPacketQueue",
    ] {
        assert!(resolve(name).is_some(), "missing {name}");
    }
    assert!(resolve("EOS_P2P_Unknown").is_none());
}

#[test]
fn socket_name_and_socket_id_enforce_nul_and_max_length() {
    // SAFETY: `socket_name` handles null pointers and returns `None`.
    assert_eq!(unsafe { socket_name(std::ptr::null()) }, None);

    let empty = abi::SocketId {
        ApiVersion: 1,
        SocketName: [0; abi::SOCKET_NAME_SIZE],
    };
    // SAFETY: `empty` is a valid stack-allocated `SocketId`.
    assert_eq!(unsafe { socket_name(&empty) }, None);

    // Unterminated 33-byte array must be rejected safely.
    let unterminated = abi::SocketId {
        ApiVersion: 1,
        SocketName: [b'A'; abi::SOCKET_NAME_SIZE],
    };
    // SAFETY: `unterminated` is a valid stack-allocated `SocketId`.
    assert_eq!(unsafe { socket_name(&unterminated) }, None);

    // 32-char name fits with trailing NUL.
    let max_name = "a".repeat(32);
    let sid = socket_id(&max_name);
    assert_eq!(sid.ApiVersion, abi::P2P_SOCKETID_API);
    assert_eq!(sid.SocketName[32], 0);
    assert_eq!(
        // SAFETY: `sid` is a valid stack-allocated `SocketId`.
        unsafe { socket_name(&sid) }.as_deref(),
        Some(max_name.as_str())
    );

    // Overlong name truncates cleanly to 32 bytes + NUL.
    let long_sid = socket_id(&"z".repeat(60));
    assert_eq!(long_sid.SocketName[32], 0);
    assert_eq!(
        // SAFETY: `long_sid` is a valid stack-allocated `SocketId`.
        unsafe { socket_name(&long_sid) }.as_deref(),
        Some("z".repeat(32).as_str())
    );
}

#[test]
fn optional_socket_and_is_eos_socket_and_requested_channel() {
    // SAFETY: `optional_socket` accepts null and returns `Ok(None)`.
    assert_eq!(unsafe { optional_socket(std::ptr::null()) }, Ok(None));
    let valid = socket_id("GameSock");
    assert_eq!(
        // SAFETY: `valid` is a valid stack-allocated `SocketId`.
        unsafe { optional_socket(&valid) },
        Ok(Some("GameSock".into()))
    );
    let empty = abi::SocketId {
        ApiVersion: 1,
        SocketName: [0; abi::SOCKET_NAME_SIZE],
    };
    // SAFETY: `empty` is a valid stack-allocated `SocketId`.
    assert_eq!(unsafe { optional_socket(&empty) }, Err(INVALID_PARAMETERS));

    assert!(is_eos_socket("GameSock"));
    assert!(!is_eos_socket("steam:123"));
    assert!(!is_eos_socket("voice:room"));

    // Version below cutoff ignores pointer entirely (even a sentinel non-null address).
    let bogus_ptr: *const u8 = 0x10 as *const u8;
    // SAFETY: `version < cutoff`, so `requested_channel` returns `None` without reading `field`.
    assert_eq!(unsafe { requested_channel(1, 2, &bogus_ptr) }, None);
    let null_ptr: *const u8 = std::ptr::null();
    // SAFETY: `null_ptr` is a valid stack pointer holding null.
    assert_eq!(unsafe { requested_channel(2, 2, &null_ptr) }, None);
    let ch: u8 = 7;
    let ch_ptr: *const u8 = &ch;
    // SAFETY: `ch_ptr` points to valid stack byte `ch`.
    assert_eq!(unsafe { requested_channel(2, 2, &ch_ptr) }, Some(7));
}

#[test]
fn nat_relay_ports_and_queue_settings_round_trip_and_guard_nulls() {
    let _guard = super::super::test_lock();
    // Relay control.
    assert_eq!(
        // SAFETY: Null options are rejected before dereferencing.
        unsafe { set_relay(0, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null output pointer is rejected before writing.
        unsafe { get_relay(0, 0, std::ptr::null_mut()) },
        INVALID_PARAMETERS
    );
    let relay_in = abi::I32Options {
        ApiVersion: 1,
        Value: 2,
    };
    let mut relay_out = 0;
    // SAFETY: `relay_in` and `relay_out` are valid stack locals.
    assert_eq!(unsafe { set_relay(0, &relay_in) }, SUCCESS);
    // SAFETY: `relay_out` is a valid mutable stack local.
    assert_eq!(unsafe { get_relay(0, 0, &mut relay_out) }, SUCCESS);
    assert_eq!(relay_out, 2);

    // Port range.
    assert_eq!(
        // SAFETY: Null options are rejected before dereferencing.
        unsafe { set_ports(0, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    let mut port = 0u16;
    let mut extra = 0u16;
    assert_eq!(
        // SAFETY: Null `port` output is rejected before writing.
        unsafe { get_ports(0, 0, std::ptr::null_mut(), &mut extra) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null `extra` output is rejected before writing.
        unsafe { get_ports(0, 0, &mut port, std::ptr::null_mut()) },
        INVALID_PARAMETERS
    );
    let ports_in = abi::PortRangeOptions {
        ApiVersion: 1,
        Port: 8888,
        MaxAdditionalPortsToTry: 12,
    };
    // SAFETY: `ports_in` is a valid stack local.
    assert_eq!(unsafe { set_ports(0, &ports_in) }, SUCCESS);
    // SAFETY: `port` and `extra` are valid mutable stack locals.
    assert_eq!(unsafe { get_ports(0, 0, &mut port, &mut extra) }, SUCCESS);
    assert_eq!((port, extra), (8888, 12));

    // Queue limits and info.
    assert_eq!(
        // SAFETY: Null options are rejected before dereferencing.
        unsafe { set_queue_size(0, std::ptr::null()) },
        INVALID_PARAMETERS
    );
    assert_eq!(
        // SAFETY: Null output pointer is rejected before writing.
        unsafe { queue_info(0, 0, std::ptr::null_mut()) },
        INVALID_PARAMETERS
    );
    let q_in = abi::PacketQueueSizeOptions {
        ApiVersion: 1,
        IncomingPacketQueueMaxSizeBytes: 65_536,
        OutgoingPacketQueueMaxSizeBytes: 32_768,
    };
    // SAFETY: `q_in` is a valid stack local.
    assert_eq!(unsafe { set_queue_size(0, &q_in) }, SUCCESS);
    let mut info = abi::PacketQueueInfo {
        IncomingPacketQueueMaxSizeBytes: 0,
        IncomingPacketQueueCurrentSizeBytes: 99,
        IncomingPacketQueueCurrentPacketCount: 99,
        OutgoingPacketQueueMaxSizeBytes: 0,
        OutgoingPacketQueueCurrentSizeBytes: 99,
        OutgoingPacketQueueCurrentPacketCount: 99,
    };
    // SAFETY: `info` is a valid mutable stack local.
    assert_eq!(unsafe { queue_info(0, 0, &mut info) }, SUCCESS);
    assert_eq!(info.IncomingPacketQueueMaxSizeBytes, 65_536);
    assert_eq!(info.OutgoingPacketQueueMaxSizeBytes, 32_768);

    // NAT query and get.
    assert_eq!(
        // SAFETY: Null output pointer is rejected before writing.
        unsafe { get_nat(0, 0, std::ptr::null_mut()) },
        INVALID_PARAMETERS
    );
    static NAT_RES: AtomicI32 = AtomicI32::new(-1);
    static NAT_TYPE: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "system" fn on_nat(info: *const abi::NatTypeInfo) {
        // SAFETY: `query_nat` always passes a valid stack `NatTypeInfo` pointer.
        let info = unsafe { &*info };
        NAT_RES.store(info.ResultCode, Ordering::SeqCst);
        NAT_TYPE.store(info.NATType, Ordering::SeqCst);
    }
    // SAFETY: `on_nat` matches the expected callback signature.
    unsafe { query_nat(0, 0, 0x55, on_nat as *const () as usize) };
    super::super::run_later();
    assert_eq!(NAT_RES.load(Ordering::SeqCst), SUCCESS);
    assert_eq!(NAT_TYPE.load(Ordering::SeqCst), 1);
    let mut nat = 0;
    // SAFETY: `nat` is a valid mutable stack local.
    assert_eq!(unsafe { get_nat(0, 0, &mut nat) }, SUCCESS);
    assert_eq!(nat, 1);
}

#[test]
fn ffi_entry_points_return_no_connection_without_lan() {
    // SAFETY: Without an active LAN handle, each entry point returns `NO_CONNECTION` before reading pointers.
    assert_eq!(unsafe { send_packet(0, std::ptr::null()) }, NO_CONNECTION);
    assert_eq!(
        // SAFETY: Returns `NO_CONNECTION` before dereferencing any pointer.
        unsafe {
            receive_packet(
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        NO_CONNECTION
    );
    assert_eq!(
        // SAFETY: Returns `NO_CONNECTION` before dereferencing any pointer.
        unsafe { next_packet_size(0, std::ptr::null(), std::ptr::null_mut()) },
        NO_CONNECTION
    );
    assert_eq!(
        // SAFETY: Returns `NO_CONNECTION` before dereferencing any pointer.
        unsafe { accept_connection(0, std::ptr::null()) },
        NO_CONNECTION
    );
    assert_eq!(
        // SAFETY: Returns `NO_CONNECTION` before dereferencing any pointer.
        unsafe { close_connection(0, std::ptr::null()) },
        NO_CONNECTION
    );
    assert_eq!(
        // SAFETY: Returns `NO_CONNECTION` before dereferencing any pointer.
        unsafe { close_connections(0, std::ptr::null()) },
        NO_CONNECTION
    );
    // SAFETY: Returns `NO_CONNECTION` before dereferencing any pointer.
    assert_eq!(unsafe { clear_queue(0, std::ptr::null()) }, NO_CONNECTION);
}

#[test]
fn on_event_dispatches_p2p_notifications_with_socket_filtering() {
    let _guard = super::super::test_lock();
    let lan = Lan::start(peerparty_core::Options {
        game: format!("test:eos_p2p:{}", std::process::id()),
        identity: peerparty_core::Identity::ephemeral("eos-p2p"),
        discovery_port: peerparty_core::test_ports::claim(1),
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: false,
        public_voice: None,
    })
    .expect("start lan");

    static REQ_COUNT: AtomicUsize = AtomicUsize::new(0);
    static EST_COUNT: AtomicUsize = AtomicUsize::new(0);
    static INT_COUNT: AtomicUsize = AtomicUsize::new(0);
    static CLOSED_REASON: AtomicI32 = AtomicI32::new(0);
    static CLOSED_COUNT: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn on_req(_: *const abi::ConnectionInfo) {
        REQ_COUNT.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "system" fn on_est(_: *const abi::ConnectionEstablishedInfo) {
        EST_COUNT.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "system" fn on_int(_: *const abi::ConnectionInfo) {
        INT_COUNT.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "system" fn on_closed(info: *const abi::ConnectionClosedInfo) {
        CLOSED_COUNT.fetch_add(1, Ordering::SeqCst);
        // SAFETY: `on_event` always invokes `P2PClosed` listeners with a valid `ConnectionClosedInfo`.
        CLOSED_REASON.store(unsafe { (*info).Reason }, Ordering::SeqCst);
    }

    let target_sid = socket_id("GameOnly");
    let filter_opts = abi::LocalSocketOptions {
        ApiVersion: 1,
        LocalUserId: 0,
        SocketId: &target_sid,
    };
    // SAFETY: `filter_opts` points to valid stack state and `on_req` has the expected signature.
    let id_req = unsafe { notify_request(0, &filter_opts, 1, on_req as *const () as usize) };
    // SAFETY: Null options register a wildcard listener; `on_est` has the expected signature.
    let id_est =
        unsafe { notify_established(0, std::ptr::null(), 2, on_est as *const () as usize) };
    // SAFETY: Null options register a wildcard listener; `on_int` has the expected signature.
    let id_int =
        unsafe { notify_interrupted(0, std::ptr::null(), 3, on_int as *const () as usize) };
    // SAFETY: Null options register a wildcard listener; `on_closed` has the expected signature.
    let id_cls = unsafe { notify_closed(0, std::ptr::null(), 4, on_closed as *const () as usize) };

    let peer = PeerId([0x33; 16]);
    // Non-EOS socket (contains ':') is ignored completely.
    on_event(
        &lan,
        &Event::ChanRequest {
            peer,
            socket: "steam:99".into(),
        },
    );
    on_event(
        &lan,
        &Event::ChanOpen {
            peer,
            socket: "steam:99".into(),
        },
    );
    assert_eq!(
        (
            REQ_COUNT.load(Ordering::SeqCst),
            EST_COUNT.load(Ordering::SeqCst)
        ),
        (0, 0)
    );

    // Socket filter on request listener rejects mismatched socket, accepts matching socket.
    on_event(
        &lan,
        &Event::ChanRequest {
            peer,
            socket: "OtherSock".into(),
        },
    );
    assert_eq!(REQ_COUNT.load(Ordering::SeqCst), 0);
    on_event(
        &lan,
        &Event::ChanRequest {
            peer,
            socket: "GameOnly".into(),
        },
    );
    assert_eq!(REQ_COUNT.load(Ordering::SeqCst), 1);

    on_event(
        &lan,
        &Event::ChanOpen {
            peer,
            socket: "GameOnly".into(),
        },
    );
    assert_eq!(EST_COUNT.load(Ordering::SeqCst), 1);

    // CloseReason::ByLocal -> Reason 1, no interrupted event.
    on_event(
        &lan,
        &Event::ChanClosed {
            peer,
            socket: "GameOnly".into(),
            reason: CloseReason::ByLocal,
        },
    );
    assert_eq!(
        (
            CLOSED_COUNT.load(Ordering::SeqCst),
            CLOSED_REASON.load(Ordering::SeqCst),
            INT_COUNT.load(Ordering::SeqCst)
        ),
        (1, 1, 0)
    );

    // CloseReason::ByPeer -> Reason 2, no interrupted event.
    on_event(
        &lan,
        &Event::ChanClosed {
            peer,
            socket: "GameOnly".into(),
            reason: CloseReason::ByPeer,
        },
    );
    assert_eq!(
        (
            CLOSED_COUNT.load(Ordering::SeqCst),
            CLOSED_REASON.load(Ordering::SeqCst),
            INT_COUNT.load(Ordering::SeqCst)
        ),
        (2, 2, 0)
    );

    // CloseReason::Lost -> fires interrupted AND closed with Reason 3.
    on_event(
        &lan,
        &Event::ChanClosed {
            peer,
            socket: "GameOnly".into(),
            reason: CloseReason::Lost,
        },
    );
    assert_eq!(
        (
            CLOSED_COUNT.load(Ordering::SeqCst),
            CLOSED_REASON.load(Ordering::SeqCst),
            INT_COUNT.load(Ordering::SeqCst)
        ),
        (3, 3, 1)
    );

    for id in [id_req, id_est, id_int, id_cls] {
        // SAFETY: `id` was returned by a `notify_*` call above.
        unsafe { remove_notify(0, id) };
    }
}

#[test]
fn socket_id_truncates_at_utf8_boundary() {
    // 12 * 3 = 36 bytes > 32 max payload -> 10 CJK chars (30 bytes) + NUL.
    let s = socket_id(&"日".repeat(12));
    let end = s.SocketName.iter().position(|&b| b == 0).unwrap();
    assert_eq!(end, 30);
    assert_eq!(
        std::str::from_utf8(&s.SocketName[..end]),
        Ok("日".repeat(10).as_str())
    );
}

#[test]
fn notify_rejects_invalid_non_null_socket_id_instead_of_wildcard() {
    let _guard = super::super::test_lock();
    unsafe extern "system" fn dummy(_info: *const abi::ConnectionInfo) {}
    let cb = dummy as *const () as usize;

    // Empty SocketName must return 0 (EOS_INVALID_NOTIFICATIONID).
    let empty = abi::SocketId {
        ApiVersion: abi::P2P_SOCKETID_API,
        SocketName: [0; abi::SOCKET_NAME_SIZE],
    };
    let opts_empty = abi::LocalSocketOptions {
        ApiVersion: 1,
        LocalUserId: 0,
        SocketId: &empty,
    };
    // SAFETY: `opts_empty` points to valid stack state.
    assert_eq!(unsafe { notify_request(0, &opts_empty, 0, cb) }, 0);

    // Unterminated SocketName must return 0.
    let unterminated = abi::SocketId {
        ApiVersion: abi::P2P_SOCKETID_API,
        SocketName: [b'A'; abi::SOCKET_NAME_SIZE],
    };
    let opts_unterm = abi::LocalSocketOptions {
        ApiVersion: 1,
        LocalUserId: 0,
        SocketId: &unterminated,
    };
    // SAFETY: `opts_unterm` points to valid stack state.
    assert_eq!(unsafe { notify_request(0, &opts_unterm, 0, cb) }, 0);

    // Null SocketId registers a valid wildcard listener.
    let opts_wild = abi::LocalSocketOptions {
        ApiVersion: 1,
        LocalUserId: 0,
        SocketId: std::ptr::null(),
    };
    // SAFETY: `opts_wild` points to valid stack state.
    let wild_id = unsafe { notify_request(0, &opts_wild, 0, cb) };
    assert_ne!(wild_id, 0);
    // SAFETY: `wild_id` was returned by `notify_request` above.
    unsafe { remove_notify(0, wild_id) };
}

#[test]
fn socket_name_borrows_valid_utf8_and_owns_lossy() {
    let valid = socket_id("AlphaSock");
    // SAFETY: `valid` is a valid stack-allocated `SocketId`.
    let res = unsafe { socket_name(&valid) };
    assert!(matches!(res, Some(Cow::Borrowed("AlphaSock"))));

    let mut bad = abi::SocketId {
        ApiVersion: abi::P2P_SOCKETID_API,
        SocketName: [0; abi::SOCKET_NAME_SIZE],
    };
    bad.SocketName[0] = b'a';
    bad.SocketName[1] = 0xFF;
    bad.SocketName[2] = b'z';
    // SAFETY: `bad` is a valid stack-allocated `SocketId`.
    let res_bad = unsafe { socket_name(&bad) };
    assert!(matches!(res_bad, Some(Cow::Owned(_))));
    assert_eq!(res_bad.as_deref(), Some("a\u{FFFD}z"));
}
