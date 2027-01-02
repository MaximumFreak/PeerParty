use super::messages::*;
use super::sockets::*;
use super::state::{
    INVALID_PARAM, INVALID_STATE, LIMIT_EXCEEDED, MAX_LANES, NO_CONNECTION, OK, SEND_RELIABLE,
    info_of, read_create_opts,
};
use super::tests::serial_gns;
use super::types::{ConfigValue, IpAddr, identity_steam_id};
use super::utils_lan::*;
use super::*;

#[test]
fn configure_lanes_and_send_messages_propagate_lane() {
    let _g = serial_gns();
    let mut a = 0u32;
    let mut b = 0u32;
    assert!(
        // SAFETY: Test passes valid local out-parameters and null identities.
        unsafe { create_socket_pair(0, &mut a, &mut b, true, std::ptr::null(), std::ptr::null()) }
            != 0
    );

    // Default is 1 lane (lane 0 only); invalid lane counts and unknown handles are rejected.
    assert_eq!(send(a, b"bad", SEND_RELIABLE, 1).0, INVALID_PARAM);
    assert_eq!(
        // SAFETY: Test passes null optional arrays to `configure_lanes`.
        unsafe { configure_lanes(0, 999_999, 2, std::ptr::null(), std::ptr::null()) },
        NO_CONNECTION
    );
    assert_eq!(
        // SAFETY: Test passes null optional arrays to `configure_lanes`.
        unsafe { configure_lanes(0, a, 0, std::ptr::null(), std::ptr::null()) },
        INVALID_PARAM
    );
    assert_eq!(
        // SAFETY: Test passes null optional arrays to `configure_lanes`.
        unsafe { configure_lanes(0, a, -1, std::ptr::null(), std::ptr::null()) },
        INVALID_PARAM
    );
    assert_eq!(
        // SAFETY: Test passes null optional arrays to `configure_lanes`.
        unsafe {
            configure_lanes(
                0,
                a,
                (MAX_LANES as i32) + 1,
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        INVALID_PARAM
    );
    assert_eq!(
        // SAFETY: Test passes null optional arrays to `configure_lanes`.
        unsafe { configure_lanes(0, a, 4, std::ptr::null(), std::ptr::null()) },
        OK
    );

    let mut p0 = *b"lane0";
    let mut p2 = *b"lane2";
    let mut p4 = *b"lane4";
    let mk = |buf: &mut [u8], lane: u16| Message {
        data: buf.as_mut_ptr(),
        size: buf.len() as i32,
        conn: a,
        identity: steam_identity(0),
        conn_user_data: 0,
        time: 0,
        number: 0,
        free_data: None,
        release: None,
        channel: 0,
        flags: SEND_RELIABLE,
        user_data: 0,
        lane,
        pad: 0,
    };
    let mut m0 = mk(&mut p0, 0);
    let mut m2 = mk(&mut p2, 2);
    let mut m4 = mk(&mut p4, 4);
    let msgs: [*mut Message; 3] = [&mut m0, &mut m2, &mut m4];
    let mut results = [0i64; 3];
    send_many(3, msgs.as_ptr(), results.as_mut_ptr(), false);
    assert!(results[0] > 0);
    assert!(results[1] > results[0]);
    assert_eq!(results[2], -(INVALID_PARAM as i64));

    // Receive via receive_conn and verify lane propagation.
    let mut out = [std::ptr::null_mut::<Message>(); 4];
    assert_eq!(receive_conn(b, out.as_mut_ptr(), 4), 2);
    // SAFETY: `receive_conn` populated `out[0..2]` with valid owned `Message` pointers.
    let r0 = unsafe { &*out[0] };
    // SAFETY: `receive_conn` populated `out[0..2]` with valid owned `Message` pointers.
    let r1 = unsafe { &*out[1] };
    assert_eq!(r0.lane, 0);
    // SAFETY: `r0.data` points to `r0.size` valid bytes.
    let b0 = unsafe { std::slice::from_raw_parts(r0.data, r0.size as usize) };
    assert_eq!(b0, b"lane0");
    assert_eq!(r1.lane, 2);
    // SAFETY: `r1.data` points to `r1.size` valid bytes.
    let b1 = unsafe { std::slice::from_raw_parts(r1.data, r1.size as usize) };
    assert_eq!(b1, b"lane2");
    // SAFETY: Releases both messages returned by `receive_conn`.
    unsafe {
        (r0.release.unwrap())(out[0]);
        (r1.release.unwrap())(out[1]);
    }

    // Also verify multi-conn receive() preserves lane.
    assert_eq!(send(a, b"lane3", SEND_RELIABLE, 3).0, OK);
    assert_eq!(receive(out.as_mut_ptr(), 4, |_| true, |_, h| h == b), 1);
    // SAFETY: `receive` populated `out[0]` with a valid owned `Message` pointer.
    let r2 = unsafe { &*out[0] };
    assert_eq!(r2.lane, 3);
    // SAFETY: `r2.data` points to `r2.size` valid bytes.
    let b2 = unsafe { std::slice::from_raw_parts(r2.data, r2.size as usize) };
    assert_eq!(b2, b"lane3");
    // SAFETY: Releases the message returned by `receive`.
    unsafe { (r2.release.unwrap())(out[0]) };

    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            a,
            0,
            "done"
        )
        .0
    );
    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            b,
            0,
            "done"
        )
        .0
    );
    flush();
}

#[test]
fn socket_pair_assigns_peer_identities_and_propagates_reliable_flag() {
    let _g = serial_gns();
    let id1 = 0x0110_0001_0000_0001u64;
    let id2 = 0x0110_0001_0000_0002u64;
    let p1 = steam_identity(id1);
    let p2 = steam_identity(id2);
    let (mut a, mut b) = (0u32, 0u32);
    // SAFETY: Test passes valid local out-parameters and `Identity` references.
    assert!(unsafe { create_socket_pair(0, &mut a, &mut b, false, &p1, &p2) } != 0);

    {
        let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        // SAFETY: Reading from stack-local `info_of(...).identity`.
        let got_a = unsafe { identity_steam_id(&info_of(&s.conns[&a]).identity) };
        assert_eq!(
            got_a,
            Some(id1),
            "pPeerIdentity1 is the remote identity observed by connection 1"
        );
        // SAFETY: Reading from stack-local `info_of(...).identity`.
        let got_b = unsafe { identity_steam_id(&info_of(&s.conns[&b]).identity) };
        assert_eq!(
            got_b,
            Some(id2),
            "pPeerIdentity2 is the remote identity observed by connection 2"
        );
    }

    // Reliable vs unreliable flag propagation on received messages.
    assert_eq!(send(a, b"rel", SEND_RELIABLE, 0).0, OK);
    assert_eq!(send(a, b"unrel", 0, 0).0, OK);
    let mut out = [std::ptr::null_mut::<Message>(); 4];
    assert_eq!(receive_conn(b, out.as_mut_ptr(), 4), 2);
    // SAFETY: `receive_conn` populated `out[0..2]` with valid owned `Message` pointers.
    let m0 = unsafe { &*out[0] };
    // SAFETY: `receive_conn` populated `out[0..2]` with valid owned `Message` pointers.
    let m1 = unsafe { &*out[1] };
    assert_eq!(m0.flags, SEND_RELIABLE);
    assert_eq!(m1.flags, 0);
    // SAFETY: Releases both messages returned by `receive_conn`.
    unsafe {
        (m0.release.unwrap())(out[0]);
        (m1.release.unwrap())(out[1]);
    }

    // Closing with reason 0 normalizes to END_APP_GENERIC on the peer.
    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            a,
            0,
            ""
        )
        .0
    );
    {
        let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        assert_eq!(s.conns[&b].state, CLOSED_BY_PEER);
        assert_eq!(s.conns[&b].end_reason, END_APP_GENERIC);
    }
    // ConfigureConnectionLanes rejects closed connections with INVALID_STATE.
    assert_eq!(
        // SAFETY: Test passes null optional arrays to `configure_lanes`.
        unsafe { configure_lanes(0, b, 2, std::ptr::null(), std::ptr::null()) },
        INVALID_STATE
    );
    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            b,
            0,
            ""
        )
        .0
    );
    flush();
}

#[test]
fn configure_lanes_rejects_reducing_lane_count() {
    let _g = serial_gns();
    let (mut a, mut b) = (0u32, 0u32);
    assert!(
        // SAFETY: Test passes valid local out-parameters and null identities.
        unsafe { create_socket_pair(0, &mut a, &mut b, false, std::ptr::null(), std::ptr::null()) }
            != 0
    );
    assert_eq!(
        // SAFETY: Test passes null optional arrays to `configure_lanes`.
        unsafe { configure_lanes(0, a, 4, std::ptr::null(), std::ptr::null()) },
        OK
    );
    assert_eq!(
        // SAFETY: Test passes null optional arrays to `configure_lanes`.
        unsafe { configure_lanes(0, a, 2, std::ptr::null(), std::ptr::null()) },
        INVALID_PARAM
    );
    assert_eq!(
        // SAFETY: Test passes null optional arrays to `configure_lanes`.
        unsafe { configure_lanes(0, a, 4, std::ptr::null(), std::ptr::null()) },
        OK
    );
    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            a,
            0,
            ""
        )
        .0
    );
    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            b,
            0,
            ""
        )
        .0
    );
    flush();
}

#[test]
fn connection_user_data_option_applies_at_creation_and_set_config_value() {
    let _g = serial_gns();
    let port = 43544u16;
    let listen_opt = ConfigValue {
        value: CONFIG_USER_DATA,
        kind: CONFIG_INT64,
        data: 777i64 as u64,
    };
    let addr = ip_addr(
        Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        port,
    );
    // SAFETY: Test passes a valid stack-local `IpAddr` and one `ConfigValue`.
    let lh = unsafe { create_listen_ip(0, &addr, 1, &listen_opt) };
    let client_opt = ConfigValue {
        value: CONFIG_USER_DATA,
        kind: CONFIG_INT64,
        data: 4242i64 as u64,
    };
    // SAFETY: Test passes a valid stack-local `IpAddr` and one `ConfigValue`.
    let hc = unsafe { connect_ip(0, &addr, 1, &client_opt) };
    let hs = {
        let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        assert_eq!(s.conns[&hc].user_data, 4242);
        let hs = s.conns[&hc].pair.expect("loopback server handle");
        assert_eq!(s.conns[&hs].user_data, 777);
        assert!(
            s.pending
                .iter()
                .any(|(_, ev, _)| ev.conn == hc && ev.info.user_data == 4242),
            "initial Connecting callback carries pOptions user_data"
        );
        assert!(
            s.pending
                .iter()
                .any(|(_, ev, _)| ev.conn == hs && ev.info.user_data == 777),
            "incoming Connecting callback inherits listen user_data"
        );
        hs
    };

    // SetConfigValue updates connection user_data and rejects clearing (null) at conn scope.
    let updated = 9001i64;
    assert_eq!(
        // SAFETY: Test passes a valid pointer to stack-local `i64`.
        unsafe {
            set_config_value(
                0,
                CONFIG_USER_DATA,
                SCOPE_CONNECTION,
                hc as isize,
                CONFIG_INT64,
                &updated as *const i64 as *const u8,
            )
        },
        1
    );
    // SAFETY: Calling vmethod wrapper directly in unit test.
    assert_eq!(unsafe { get_user_data(0, hc) }, 9001);
    // Int32 coercion matches Valve's AssignConfigValueTyped(int64*) (used by
    // SetConnectionConfigValueInt32 / SetGlobalConfigValueInt32).
    let updated_i32 = -42i32;
    assert_eq!(
        // SAFETY: Test passes a valid pointer to stack-local `i32`.
        unsafe {
            set_config_value(
                0,
                CONFIG_USER_DATA,
                SCOPE_CONNECTION,
                hc as isize,
                CONFIG_INT32,
                &updated_i32 as *const i32 as *const u8,
            )
        },
        1
    );
    // SAFETY: Calling vmethod wrapper directly in unit test.
    assert_eq!(unsafe { get_user_data(0, hc) }, -42);
    let opt_i32 = ConfigValue {
        value: CONFIG_USER_DATA,
        kind: CONFIG_INT32,
        data: (-7i32 as u32) as u64,
    };
    // SAFETY: Test passes a single valid stack-local `ConfigValue`.
    assert_eq!(unsafe { read_create_opts(1, &opt_i32) }.user_data, Some(-7));
    assert_eq!(
        // SAFETY: Test passes null value pointer to verify rejection at connection scope.
        unsafe {
            set_config_value(
                0,
                CONFIG_USER_DATA,
                SCOPE_CONNECTION,
                hc as isize,
                CONFIG_INT64,
                std::ptr::null(),
            )
        },
        0
    );

    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hc,
            0,
            ""
        )
        .0
    );
    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hs,
            0,
            ""
        )
        .0
    );
    crate::steam::lock_sdk(&STATE.inner, "steam.gns.s")
        .listens
        .remove(&lh);
    flush();
}

#[test]
fn is_local_ip_recognizes_own_virtual_ip() {
    let own_vip = std::net::Ipv4Addr::new(10, 240, 0, 1);
    let other_vip = std::net::Ipv4Addr::new(10, 240, 0, 2);
    let physical = std::net::Ipv4Addr::new(192, 168, 1, 50);
    let pub_ip = u32::from(std::net::Ipv4Addr::new(192, 168, 1, 99));

    assert!(is_local_ip_with(
        std::net::Ipv4Addr::LOCALHOST,
        Some(own_vip),
        physical,
        0
    ));
    assert!(is_local_ip_with(
        std::net::Ipv4Addr::UNSPECIFIED,
        Some(own_vip),
        physical,
        0
    ));
    assert!(is_local_ip_with(own_vip, Some(own_vip), physical, 0));
    assert!(!is_local_ip_with(other_vip, Some(own_vip), own_vip, 0));
    assert!(is_local_ip_with(physical, None, physical, 0));
    assert!(is_local_ip_with(
        std::net::Ipv4Addr::new(192, 168, 1, 99),
        Some(own_vip),
        own_vip,
        pub_ip
    ));
}

#[test]
fn loopback_socket_pair_enforces_local_queue_cap() {
    let _g = serial_gns();
    let (mut a, mut b) = (0u32, 0u32);
    assert!(
        // SAFETY: Test passes valid local out-parameters and null identities.
        unsafe { create_socket_pair(0, &mut a, &mut b, true, std::ptr::null(), std::ptr::null()) }
            != 0
    );
    for _ in 0..MAX_LOCAL_QUEUE {
        assert_eq!(send(a, b"x", SEND_RELIABLE, 0).0, OK);
    }
    assert_eq!(send(a, b"overflow", SEND_RELIABLE, 0), (LIMIT_EXCEEDED, 0));
    let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
    close_conn(&mut s, a, END_APP_GENERIC, "test");
    close_conn(&mut s, b, END_APP_GENERIC, "test");
}

#[test]
fn peer_left_and_clean_msg_close_clear_message_sessions() {
    let _g = serial_gns();
    let p1 = PeerId([0x41; 16]);
    let p2 = PeerId([0x42; 16]);
    {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        s.sessions.insert(p1);
        s.sessions.insert(p2);
    }
    on_event(&Event::PeerLeft(p1));
    on_event(&Event::ChanClosed {
        peer: p2,
        socket: MSG_SOCKET.to_string(),
        reason: CloseReason::ByPeer,
    });
    let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
    assert!(!s.sessions.contains(&p1));
    assert!(!s.sessions.contains(&p2));
}

#[test]
fn resolve_online_peer_rejects_disconnected_cached_peer() {
    let lan = Lan::start(peerparty_core::Options {
        game: "test-gns-online".into(),
        identity: peerparty_core::Identity::ephemeral("self"),
        discovery_port: 0,
        extra_targets: Vec::new(),
        log: |_| {},
        internet: None,
        public: None,
        lan_discovery: false,
        public_voice: None,
    })
    .expect("start");
    let me = lan.me();
    let departed = PeerId([0x77; 16]);
    assert_eq!(resolve_online_peer(Some(me), Some(&lan)), Some(me));
    assert_eq!(resolve_online_peer(Some(departed), Some(&lan)), None);
    assert_eq!(resolve_online_peer(None, Some(&lan)), None);
    assert_eq!(resolve_online_peer(Some(me), None), None);
}

#[test]
fn text_into_handles_empty_and_multibyte_truncation() {
    let mut empty = [0u8; 0];
    text_into(&mut empty, "hello");

    let mut one = [0xAAu8; 1];
    text_into(&mut one, "hello");
    assert_eq!(one, [0]);

    // "a😀b" is 1 + 4 + 1 = 6 UTF-8 bytes; a 5-byte buffer fits at most 4 payload bytes,
    // so the 4-byte emoji must not be split and only "a\0" is written.
    let mut buf = [0xAAu8; 5];
    text_into(&mut buf, "a😀b");
    let nul = buf.iter().position(|b| *b == 0).expect("nul");
    assert_eq!(std::str::from_utf8(&buf[..nul]).expect("valid utf8"), "a");

    // A 6-byte buffer fits "a😀" (5 bytes) + NUL.
    let mut buf6 = [0xAAu8; 6];
    text_into(&mut buf6, "a😀b");
    let nul6 = buf6.iter().position(|b| *b == 0).expect("nul");
    assert_eq!(
        std::str::from_utf8(&buf6[..nul6]).expect("valid utf8"),
        "a😀"
    );
}

#[test]
fn flush_bounds_reentrant_callbacks_and_skips_closed_handles() {
    use std::sync::atomic::AtomicUsize;

    static TEST_STATE: LazyLock<Mutex<State>> = LazyLock::new(init_gns_state);
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    static CLOSED_HITS: AtomicUsize = AtomicUsize::new(0);
    static LIVE_HITS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn requeue_cb(ev: *mut StatusChanged) {
        RUNS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `flush_state` passes a valid pointer to a `StatusChanged` struct.
        let h = unsafe { (*ev).conn };
        let mut s = crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s");
        let next = s.conns.get(&h).map(|c| {
            if c.state == CONNECTING {
                CONNECTED
            } else {
                CONNECTING
            }
        });
        if let Some(next) = next {
            set_state(&mut s, h, next);
        }
    }

    unsafe extern "C" fn close_self_cb(ev: *mut StatusChanged) {
        CLOSED_HITS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `flush_state` passes a valid pointer to a `StatusChanged` struct.
        let h = unsafe { (*ev).conn };
        crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s")
            .conns
            .remove(&h);
    }

    unsafe extern "C" fn live_cb(_ev: *mut StatusChanged) {
        LIVE_HITS.fetch_add(1, Ordering::Relaxed);
    }

    // 1. Re-entrant callback loop is bounded to MAX_FLUSH_ROUNDS per tick.
    let h_loop = {
        let mut s = crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s");
        let h = new_handle(&mut s);
        let c = new_conn(
            None,
            format!("{PREFIX}test:{h:x}"),
            0,
            requeue_cb as *const () as usize,
            IpAddr::default(),
        );
        s.conns.insert(h, c);
        set_state(&mut s, h, CONNECTING);
        h
    };
    flush_state(&TEST_STATE);
    assert_eq!(RUNS.load(Ordering::Relaxed), MAX_FLUSH_ROUNDS);
    {
        let mut s = crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s");
        assert_eq!(s.pending.len(), 1);
        s.conns.remove(&h_loop);
        s.pending.clear();
    }

    // 2. Closing a handle inside a callback skips subsequent queued events for that handle
    //    while still delivering events for other live handles in the same round.
    {
        let mut s = crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s");
        let h_close = new_handle(&mut s);
        let c_close = new_conn(
            None,
            format!("{PREFIX}test:{h_close:x}"),
            0,
            close_self_cb as *const () as usize,
            IpAddr::default(),
        );
        s.conns.insert(h_close, c_close);
        set_state(&mut s, h_close, CONNECTING);
        set_state(&mut s, h_close, CONNECTED);

        let h_live = new_handle(&mut s);
        let c_live = new_conn(
            None,
            format!("{PREFIX}test:{h_live:x}"),
            0,
            live_cb as *const () as usize,
            IpAddr::default(),
        );
        s.conns.insert(h_live, c_live);
        set_state(&mut s, h_live, CONNECTING);
    }
    flush_state(&TEST_STATE);
    assert_eq!(CLOSED_HITS.load(Ordering::Relaxed), 1);
    assert_eq!(LIVE_HITS.load(Ordering::Relaxed), 1);
    assert!(
        crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s")
            .pending
            .is_empty()
    );
}

#[test]
fn allocate_message_supports_zero_and_sized_buffers_and_runs_free_data() {
    use std::sync::atomic::AtomicUsize;

    let _g = serial_gns();
    assert!(allocate_message(-1).is_null());
    assert!(allocate_message(MAX_ALLOCATE_MESSAGE + 1).is_null());

    let (mut a, mut b) = (0u32, 0u32);
    assert!(
        // SAFETY: Test passes valid local out-parameters and null identities.
        unsafe { create_socket_pair(0, &mut a, &mut b, true, std::ptr::null(), std::ptr::null()) }
            != 0
    );

    // 1. cb == 0: caller supplies its own buffer and m_pfnFreeData callback.
    static FREE_COUNT: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn custom_free(m: *mut Message) {
        if !m.is_null() {
            FREE_COUNT.fetch_add(1, Ordering::Relaxed);
        }
    }
    FREE_COUNT.store(0, Ordering::Relaxed);

    let m0 = allocate_message(0);
    assert!(!m0.is_null());
    let mut payload0 = *b"hello-zero";
    // SAFETY: `m0` was returned by `allocate_message(0)` and is exclusively owned here.
    unsafe {
        assert!((*m0).data.is_null());
        assert_eq!((*m0).size, 0);
        assert_eq!((*m0).lane, 0);
        assert!((*m0).free_data.is_none());
        assert!((*m0).release.is_some());
        (*m0).conn = a;
        (*m0).data = payload0.as_mut_ptr();
        (*m0).size = payload0.len() as i32;
        (*m0).flags = SEND_RELIABLE;
        (*m0).free_data = Some(custom_free);
    }

    // 2. cb > 0: allocator provides zeroed buffer and non-null m_pfnFreeData.
    let m1 = allocate_message(5);
    assert!(!m1.is_null());
    // SAFETY: `m1` was returned by `allocate_message(5)` with a 5-byte zeroed buffer.
    unsafe {
        assert!(!(*m1).data.is_null());
        assert_eq!((*m1).size, 5);
        assert_eq!((*m1).lane, 0);
        assert!((*m1).free_data.is_some());
        assert!((*m1).release.is_some());
        let buf = std::slice::from_raw_parts_mut((*m1).data, 5);
        assert_eq!(buf, &[0u8; 5]);
        buf.copy_from_slice(b"sized");
        (*m1).conn = a;
        (*m1).flags = SEND_RELIABLE;
    }

    // 3. Null entry in SendMessages writes -INVALID_PARAM to out.
    let msgs: [*mut Message; 3] = [m0, std::ptr::null_mut(), m1];
    let mut results = [0i64; 3];
    send_many(3, msgs.as_ptr(), results.as_mut_ptr(), true);
    assert!(results[0] > 0);
    assert_eq!(results[1], -(INVALID_PARAM as i64));
    assert!(results[2] > results[0]);
    assert_eq!(FREE_COUNT.load(Ordering::Relaxed), 1);

    let mut out = [std::ptr::null_mut::<Message>(); 4];
    assert_eq!(receive_conn(b, out.as_mut_ptr(), 4), 2);
    // SAFETY: `receive_conn` populated `out[0..2]` with valid owned `Message` pointers.
    unsafe {
        let r0 = &*out[0];
        let r1 = &*out[1];
        assert_eq!(
            std::slice::from_raw_parts(r0.data, r0.size as usize),
            b"hello-zero"
        );
        assert_eq!(
            std::slice::from_raw_parts(r1.data, r1.size as usize),
            b"sized"
        );
        (r0.release.unwrap())(out[0]);
        (r1.release.unwrap())(out[1]);
    }

    let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
    close_conn(&mut s, a, 0, "done");
    close_conn(&mut s, b, 0, "done");
    drop(s);
    flush();
}
