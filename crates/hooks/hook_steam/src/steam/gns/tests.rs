use super::connect::{LoopbackConnectParams, connect_loopback};
use super::messages::*;
use super::sockets::*;
use super::state::{CreateOpts, INVALID_PARAM, Listen, MAX_MESSAGE, OK, SEND_RELIABLE, info_of};
use super::types::{
    ConfigValue, ConnInfo, Identity, IpAddr, RealTimeStatus, identity_steam_id, ipv4_of,
};
use super::utils_lan::*;
use super::*;

/// Serializes unit tests that mutate or flush the process-global `STATE` singleton so
/// concurrent `flush()` calls cannot drain another test's pending callbacks mid-assertion.
pub(super) fn serial_gns() -> std::sync::MutexGuard<'static, ()> {
    static GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    GUARD.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn an_ip_connection_goes_to_the_listener_it_names_or_to_nobody() {
    let (a, b, c) = (PeerId([1; 16]), PeerId([2; 16]), PeerId([3; 16]));
    let l = |peer, exact, at_ip| Listener { peer, exact, at_ip };
    assert_eq!(choose_listener(&[]), None);
    assert_eq!(
        choose_listener(&[l(a, true, false)]),
        Some(a),
        "the only one"
    );
    assert_eq!(
        choose_listener(&[l(a, true, false), l(b, true, true)]),
        Some(b),
        "the one at the address"
    );
    assert_eq!(
        choose_listener(&[l(a, false, true), l(b, true, true)]),
        Some(b),
        "on that very port first"
    );
    assert_eq!(
        choose_listener(&[l(a, true, false), l(b, true, false)]),
        None,
        "two, nothing to tell them apart"
    );
    assert_eq!(
        choose_listener(&[l(a, false, false), l(b, true, false)]),
        Some(b),
        "an announced port beats a chosen one"
    );
    assert_eq!(
        choose_listener(&[l(a, false, false)]),
        Some(a),
        "a port of the system's choosing, alone"
    );
    assert_eq!(
        choose_listener(&[l(a, false, false), l(c, false, false)]),
        None
    );
}

#[test]
fn structs_have_steams_layout() {
    assert_eq!(size_of::<Identity>(), 136);
    assert_eq!(size_of::<IpAddr>(), 18);
    assert_eq!(size_of::<ConnInfo>(), 696);
    assert_eq!(std::mem::offset_of!(ConnInfo, listen), 144);
    assert_eq!(std::mem::offset_of!(ConnInfo, state), 176);
    assert_eq!(std::mem::offset_of!(ConnInfo, end_debug), 184);
    assert_eq!(std::mem::offset_of!(StatusChanged, info), 8);
    assert_eq!(size_of::<StatusChanged>(), 712);
    assert_eq!(size_of::<RealTimeStatus>(), 120);
    assert_eq!(std::mem::offset_of!(RealTimeStatus, queue_time), 48);
    assert_eq!(size_of::<ConfigValue>(), 16);
    let p = size_of::<usize>();
    assert_eq!(std::mem::offset_of!(Message, identity), p + 8);
    assert_eq!(std::mem::offset_of!(Message, conn_user_data), 152);
    assert_eq!(std::mem::offset_of!(Message, free_data), 176);
    assert_eq!(std::mem::offset_of!(Message, channel), 176 + 2 * p);
}

#[test]
fn ipv4_round_trips_through_steams_mapped_form() {
    let a = ip_addr(Some("192.168.1.69".parse().unwrap()), 27015);
    assert_eq!(ipv4_of(&a), Some("192.168.1.69".parse().unwrap()));
    assert_eq!({ a.port }, 27015);
}

#[test]
fn socket_pairs_carry_messages_between_their_ends() {
    let _g = serial_gns();
    let (mut a, mut b) = (0u32, 0u32);
    assert!(
        // SAFETY: Test passes valid local out-parameters and null identities.
        unsafe { create_socket_pair(0, &mut a, &mut b, true, std::ptr::null(), std::ptr::null()) }
            != 0
    );
    assert_eq!(send(a, b"ping", SEND_RELIABLE, 0).0, OK);
    let mut out = [std::ptr::null_mut::<Message>(); 4];
    // Without a LAN, only the pair's own queue is read.
    let n = {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        let c = s.conns.get_mut(&b).unwrap();
        let (data, lane, flags) = c.local.pop_front().unwrap();
        out[0] = hand_out(OutgoingMessage {
            data,
            conn: b,
            peer: 0,
            channel: 0,
            number: 1,
            user: 0,
            lane,
            flags,
        });
        1
    };
    assert_eq!(n, 1);
    // SAFETY: `hand_out` returned a valid owned `Message` pointer.
    let m = unsafe { &*out[0] };
    // SAFETY: `m.data` points to `m.size` valid bytes inside the `Owned` buffer.
    let body = unsafe { std::slice::from_raw_parts(m.data, m.size as usize) };
    assert_eq!(body, b"ping");
    // SAFETY: Releases the `Owned` message returned by `hand_out`.
    unsafe { (m.release.unwrap())(out[0]) };
}

/// A connection in the table, as `connect` or `incoming` would make it.
pub(super) fn add_conn(server: bool, remote_id: u64) -> u32 {
    add_conn_to(
        &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
        server,
        remote_id,
    )
}

/// `add_conn` under a lock the caller holds.
pub(super) fn add_conn_to(s: &mut State, server: bool, remote_id: u64) -> u32 {
    let h = new_handle(s);
    let mut c = new_conn(None, format!("{PREFIX}test:{h:x}"), 0, 0, IpAddr::default());
    c.server = server;
    c.remote_id = remote_id;
    s.conns.insert(h, c);
    set_state(s, h, CONNECTING);
    h
}

pub(super) fn injected_for(h: u32) -> Vec<bool> {
    crate::steam::injected()
        .into_iter()
        .filter(|(id, _, data)| *id == STATUS_CHANGED && data[..4] == h.to_le_bytes())
        .map(|(_, server, _)| server)
        .collect()
}

#[test]
fn a_game_servers_status_changes_go_to_its_own_dispatch() {
    let _g = serial_gns();
    // A Steamworks.NET dedicated server reads them on the game server's
    // pipe only: queued for the game's, it never accepted anyone.
    // Looked at under the lock they were queued under: tests run at once, and any
    // other's `flush` delivers these too (the outcome below is the same either way).
    let (srv, game) = {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        let (srv, game) = (add_conn_to(&mut s, true, 0), add_conn_to(&mut s, false, 0));
        assert!(
            s.pending
                .iter()
                .any(|(_, ev, server)| ev.conn == srv && *server)
        );
        assert!(
            s.pending
                .iter()
                .any(|(_, ev, server)| ev.conn == game && !*server)
        );
        (srv, game)
    };
    flush();
    // Classic dispatch in tests: the game server's registered callbacks get it.
    assert_eq!(injected_for(srv), vec![true]);
    assert_eq!(injected_for(game), vec![false]);
}

#[test]
fn a_connection_to_a_game_server_shows_the_servers_steamid() {
    let _g = serial_gns();
    let gs = 0x0140_0000_0000_1234u64;
    let h = add_conn(false, gs);
    let info = info_of(&crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&h]);
    // SAFETY: Reading from stack-local `info.identity`.
    let got = unsafe { identity_steam_id(&info.identity) };
    assert_eq!(got, Some(gs));
    flush();
}

#[test]
fn a_game_servers_ip_ports_are_announced_apart() {
    let l = |ip_port: Option<u16>, server| Listen {
        p2p_port: None,
        ip_port,
        status_cb: 0,
        user_data: None,
        server,
    };
    let ls = [l(Some(2456), true), l(Some(7777), false), l(None, true)];
    assert_eq!(
        ports_presence(ls.iter()),
        vec![
            (KEY_IP_PORTS.to_string(), "2456,7777".to_string()),
            (KEY_GS_IP_PORTS.to_string(), "2456".to_string()),
        ]
    );
    // No game server: exactly what older copies announce.
    assert_eq!(
        ports_presence(ls[1..2].iter()),
        vec![(KEY_IP_PORTS.to_string(), "7777".to_string())]
    );
    assert!(ports_presence([].iter()).is_empty());
    assert!(lists_port("2456,7777", 7777) && lists_port("0", 2456) && !lists_port("24560", 2456));
}

#[test]
fn unknown_objects_arent_game_server_interfaces() {
    assert!(!crate::steam::obj::is_server(0));
    assert!(!crate::steam::obj::is_server(0x1234));
}

#[test]
fn in_process_loopback_ip_connect_accept_send_receive_and_close() {
    let _g = serial_gns();
    let port = 43540u16;
    let lh = listen(None, Some(port), CreateOpts::default(), false);
    let addr = ip_addr(
        Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        port,
    );
    // SAFETY: Test passes a valid stack-local `IpAddr` and zero options.
    let hc = unsafe { connect_ip(0, &addr, 0, std::ptr::null()) };
    let hs = {
        let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        s.conns[&hc].pair.expect("loopback server handle")
    };
    assert_eq!(
        crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hc].state,
        CONNECTING
    );
    assert_eq!(
        crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs].state,
        CONNECTING
    );
    assert_eq!(
        crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs].listen,
        lh
    );
    // SAFETY: Calling vmethod wrapper directly in unit test.
    assert_eq!(unsafe { accept_connection(0, hs) }, OK);
    assert_eq!(
        crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hc].state,
        CONNECTED
    );
    assert_eq!(
        crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs].state,
        CONNECTED
    );

    assert_eq!(send(hc, b"hello", SEND_RELIABLE, 0).0, OK);
    let mut out = [std::ptr::null_mut::<Message>(); 4];
    assert_eq!(receive(out.as_mut_ptr(), 4, |_| true, |_, h| h == hs), 1);
    // SAFETY: `receive` populated `out[0]` with a valid owned `Message` pointer.
    let m = unsafe { &*out[0] };
    // SAFETY: `m.data` points to `m.size` valid bytes.
    let body = unsafe { std::slice::from_raw_parts(m.data, m.size as usize) };
    assert_eq!(body, b"hello");
    // SAFETY: Releases the message returned by `receive`.
    unsafe { (m.release.unwrap())(out[0]) };

    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hc,
            0,
            "done"
        )
        .0
    );
    assert_eq!(
        crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs].state,
        CLOSED_BY_PEER
    );
    assert!(
        crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs]
            .pair
            .is_none()
    );
    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hs,
            0,
            "done"
        )
        .0
    );
    crate::steam::lock_sdk(&STATE.inner, "steam.gns.s")
        .listens
        .remove(&lh);
    flush();
}

#[test]
fn create_socket_pair_variants_are_registered() {
    let methods = sockets("SteamNetworkingSockets012");
    assert!(methods.iter().any(|(n, _)| *n == "CreateSocketPair~5"));
    assert!(methods.iter().any(|(n, _)| *n == "CreateSocketPair~3"));
}

#[test]
fn server_shutdown_cleans_up_server_listens_and_connections() {
    let mut s = State::default();
    let ls = new_handle(&mut s);
    let lc = new_handle(&mut s);
    s.listens.insert(
        ls,
        Listen {
            p2p_port: Some(27099),
            ip_port: Some(33540),
            status_cb: 0,
            user_data: None,
            server: true,
        },
    );
    s.listens.insert(
        lc,
        Listen {
            p2p_port: None,
            ip_port: Some(33541),
            status_cb: 0,
            user_data: None,
            server: false,
        },
    );
    let hc = connect_loopback(
        &mut s,
        LoopbackConnectParams {
            socket: format!("{PREFIX}ip:33540:test"),
            client_opts: CreateOpts::default(),
            addr: IpAddr::default(),
            client_server: false,
            remote_id: 0,
            listen_h: ls,
            listen_cb: 0,
            listen_user_data: None,
            listen_server: true,
        },
    );
    let hs = s.conns[&hc].pair.unwrap();
    assert!(cleanup_server(&mut s).0);
    assert!(!s.listens.contains_key(&ls));
    assert!(s.listens.contains_key(&lc));
    assert!(!s.conns.contains_key(&hs));
    assert_eq!(s.conns[&hc].state, CLOSED_BY_PEER);
}

#[test]
fn send_message_and_send_many_reject_invalid_buffers_without_reading() {
    let mut msg_num = 99i64;
    assert_eq!(
        // SAFETY: Test passes null data pointer which `send_message` rejects without reading.
        unsafe { send_message(0, 1, std::ptr::null(), 4, SEND_RELIABLE, &mut msg_num) },
        INVALID_PARAM
    );
    assert_eq!(msg_num, 0);

    msg_num = 99;
    assert_eq!(
        // SAFETY: Test passes null data pointer and oversized length which `send_message` rejects without reading.
        unsafe {
            send_message(
                0,
                1,
                std::ptr::null(),
                MAX_MESSAGE + 1,
                SEND_RELIABLE,
                &mut msg_num,
            )
        },
        INVALID_PARAM
    );
    assert_eq!(msg_num, 0);

    let mk = |size: i32| Message {
        data: std::ptr::null_mut(),
        size,
        conn: 1,
        identity: steam_identity(0),
        conn_user_data: 0,
        time: 0,
        number: 0,
        free_data: None,
        release: None,
        channel: 0,
        flags: SEND_RELIABLE,
        user_data: 0,
        lane: 0,
        pad: 0,
    };
    let mut null_msg = mk(4);
    let mut neg_msg = mk(-1);
    let mut oversized_msg = mk((MAX_MESSAGE + 1) as i32);
    let msgs: [*mut Message; 3] = [&mut null_msg, &mut neg_msg, &mut oversized_msg];
    let mut out = [0i64; 3];
    send_many(3, msgs.as_ptr(), out.as_mut_ptr(), false);
    assert_eq!(out, [-(INVALID_PARAM as i64); 3]);
}

#[test]
fn receive_conn_fast_path_and_multi_conn_receive_behave_consistently() {
    let _g = serial_gns();
    let mut out = [std::ptr::null_mut::<Message>(); 4];
    assert_eq!(receive_conn(999_999, out.as_mut_ptr(), 4), -1);

    let port = 43542u16;
    let lh = listen(None, Some(port), CreateOpts::default(), false);
    let addr = ip_addr(
        Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        port,
    );
    // SAFETY: Test passes a valid stack-local `IpAddr` and zero options.
    let hc = unsafe { connect_ip(0, &addr, 0, std::ptr::null()) };
    let hs = {
        let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        s.conns[&hc].pair.expect("loopback server handle")
    };
    // SAFETY: Calling vmethod wrapper directly in unit test.
    assert_eq!(unsafe { accept_connection(0, hs) }, OK);

    // Empty local queue returns 0 without error on both paths.
    assert_eq!(receive_conn(hs, out.as_mut_ptr(), 4), 0);
    assert_eq!(receive_conn(hs, std::ptr::null_mut(), 4), 0);
    assert_eq!(receive_conn(hs, out.as_mut_ptr(), 0), 0);
    assert_eq!(
        receive(
            out.as_mut_ptr(),
            4,
            |_| true,
            |s, c| s.conns.get(&c).is_some_and(|c| c.listen == lh)
        ),
        0
    );

    // Multi-message burst on receive_conn drains in order and increments received.
    assert_eq!(send(hc, b"m1", SEND_RELIABLE, 0).0, OK);
    assert_eq!(send(hc, b"m2", SEND_RELIABLE, 0).0, OK);
    assert_eq!(receive_conn(hs, out.as_mut_ptr(), 4), 2);
    for (i, want) in [b"m1".as_slice(), b"m2".as_slice()].iter().enumerate() {
        // SAFETY: `receive_conn` populated `out[0..2]` with valid owned `Message` pointers.
        let m = unsafe { &*out[i] };
        // SAFETY: `m.data` points to `m.size` valid bytes.
        let body = unsafe { std::slice::from_raw_parts(m.data, m.size as usize) };
        assert_eq!(body, *want);
        assert_eq!(m.number, (i + 1) as i64);
        // SAFETY: Releases the message returned by `receive_conn`.
        unsafe { (m.release.unwrap())(out[i]) };
    }
    assert_eq!(
        crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs].received,
        2
    );

    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hc,
            0,
            "done"
        )
        .0
    );
    assert!(
        close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hs,
            0,
            "done"
        )
        .0
    );
    crate::steam::lock_sdk(&STATE.inner, "steam.gns.s")
        .listens
        .remove(&lh);
    flush();
}

#[test]
fn explicit_init_auth_and_relay_queue_pending_callbacks() {
    let _g = serial_gns();
    STATE.pending_ready.store(0, Ordering::Release);
    let mut buf = [0u8; 16 + 256];
    // SAFETY: `buf` is sized for `SteamRelayNetworkStatus_t` (16 + 256 bytes).
    assert_eq!(unsafe { relay_status(0, buf.as_mut_ptr()) }, AVAILABLE);
    assert_eq!(
        STATE.pending_ready.load(Ordering::Acquire) & PENDING_RELAY_CLIENT,
        0,
        "non-null GetRelayNetworkStatus poll should not queue a callback"
    );
    // SAFETY: Null pointer triggers `InitRelayNetworkAccess` queueing without dereferencing.
    assert_eq!(unsafe { relay_status(0, std::ptr::null_mut()) }, AVAILABLE);
    assert_ne!(
        STATE.pending_ready.load(Ordering::Acquire) & PENDING_RELAY_CLIENT,
        0,
        "null GetRelayNetworkStatus (InitRelayNetworkAccess) queues a callback"
    );
    // SAFETY: Calling vmethod wrapper directly in unit test.
    assert_eq!(unsafe { init_authentication(0) }, AVAILABLE);
    assert_ne!(
        STATE.pending_ready.load(Ordering::Acquire) & PENDING_AUTH_CLIENT,
        0,
        "InitAuthentication queues a callback"
    );
    STATE.pending_ready.store(0, Ordering::Release);
    // SAFETY: Calling vmethod wrapper directly in unit test.
    assert_eq!(unsafe { ping_up_to_date(0, 60.0) }, 1);
    assert_eq!(
        STATE.pending_ready.load(Ordering::Acquire) & PENDING_RELAY_CLIENT,
        0,
        "regular ping-age poll should not queue a relay callback"
    );
    // SAFETY: Calling vmethod wrapper directly in unit test.
    assert_eq!(unsafe { ping_up_to_date(0, 1e10) }, 1);
    assert_ne!(
        STATE.pending_ready.load(Ordering::Acquire) & PENDING_RELAY_CLIENT,
        0,
        "InitRelayNetworkAccess (1e10f sentinel) queues a relay callback"
    );
    STATE.pending_ready.store(0, Ordering::Release);
    assert_eq!(pending_relay_bits(false, false), PENDING_RELAY_CLIENT);
    assert_eq!(
        pending_relay_bits(false, true),
        PENDING_RELAY_CLIENT | PENDING_RELAY_SERVER
    );
    assert_eq!(pending_relay_bits(true, false), PENDING_RELAY_SERVER);
}

#[test]
fn choose_listener_single_pass_preserves_precedence_and_ties() {
    use super::connect::{Listener, choose_listener};
    let mk = |b: u8, exact: bool, at_ip: bool| Listener {
        peer: PeerId::of_key(&[b; 32]),
        exact,
        at_ip,
    };
    let p1 = PeerId::of_key(&[1u8; 32]);
    let p2 = PeerId::of_key(&[2u8; 32]);
    let p3 = PeerId::of_key(&[3u8; 32]);

    assert_eq!(choose_listener(&[]), None);
    assert_eq!(choose_listener(&[mk(1, false, false)]), Some(p1));
    assert_eq!(
        choose_listener(&[mk(1, false, false), mk(2, false, false)]),
        None
    );
    assert_eq!(
        choose_listener(&[mk(1, false, false), mk(2, true, false)]),
        Some(p2)
    );
    assert_eq!(
        choose_listener(&[mk(1, true, false), mk(2, true, false)]),
        None
    );
    assert_eq!(
        choose_listener(&[mk(1, true, false), mk(2, false, true), mk(3, true, true),]),
        Some(p3)
    );
    // Equal-key at_ip tie picks the last entry, matching Iterator::max_by_key.
    assert_eq!(
        choose_listener(&[mk(1, true, true), mk(2, true, true)]),
        Some(p2)
    );
}
