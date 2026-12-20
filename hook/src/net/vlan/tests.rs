use super::board::*;
use super::hooks::*;
use super::routing::*;
use super::*;
use windows_sys::Win32::Networking::WinSock::WSAGetLastError;

#[test]
fn slot_loopback_namespaces_are_bijective_and_disjoint() {
    let mut seen = HashSet::new();
    for slot in 0..MAX_SLOTS as u32 {
        let (base, span) = slot_loopback_range(slot);
        assert!(span >= 4);
        for a in 0..span {
            let second = base + a;
            assert!(
                seen.insert(second),
                "collision at 127.{second}.x.y for slot {slot}"
            );
            assert!(
                !(80..=95).contains(&second),
                "must not overlap PeerParty HTTPS range"
            );
            assert_ne!(second, 100, "must not overlap virtual LAN backing range");
            let orig = Ipv4Addr::new(127, a, 1, 5);
            let shifted = to_slot_loopback(orig, base, span).unwrap();
            assert_eq!(shifted, Ipv4Addr::new(127, second, 1, 5));
            if slot == 0 {
                assert_eq!(shifted, orig);
                assert_eq!(from_slot_loopback(shifted, base, span), None);
            } else {
                assert_eq!(from_slot_loopback(shifted, base, span), Some(orig));
            }
        }
        // PeerParty's own HTTPS address is never shifted.
        assert_eq!(
            to_slot_loopback(Ipv4Addr::new(127, 80, 1, 2), base, span),
            None
        );
    }
}

#[test]
fn backing_addresses_round_trip_to_slots() {
    for slot in 0..MAX_SLOTS as u32 {
        let ip = backing_for_slot(slot);
        assert!(fwd::is_vlan_backing(ip));
        assert_eq!(slot_of_backing(ip), Some(slot as usize));
    }
    assert_eq!(slot_of_backing(Ipv4Addr::new(127, 100, 0, 0)), None);
    assert_eq!(slot_of_backing(Ipv4Addr::new(127, 100, 0, 17)), None);
    assert_eq!(slot_of_backing(Ipv4Addr::LOCALHOST), None);
}

#[test]
fn four_slots_bind_same_port_and_exchange_packets_with_distinct_ips() {
    // Real Windows kernel loopback proof: four sockets bind the exact same port on
    // 127.100.0.1..4 simultaneously without SO_REUSEADDR, and a host on slot 0 sees
    // three distinct peer IPs (127.100.0.2, .3, .4) instead of colliding on one IP.
    let probe = UdpSocket::bind(SocketAddrV4::new(backing_for_slot(0), 0)).unwrap();
    let port = probe.local_addr().unwrap().port();
    let mut socks = vec![probe];
    for slot in 1..4u32 {
        let s = UdpSocket::bind(SocketAddrV4::new(backing_for_slot(slot), port))
            .expect("each slot binds the exact same port on its own backing IP");
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        socks.push(s);
    }
    socks[0]
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();

    // Players 2, 3, 4 each send to Player 1 on the same port.
    let host_addr = SocketAddrV4::new(backing_for_slot(0), port);
    for (i, sock) in socks[1..4].iter().enumerate() {
        sock.send_to(format!("p{}", i + 2).as_bytes(), host_addr)
            .unwrap();
    }
    let mut senders = HashSet::new();
    let mut buf = [0u8; 32];
    for _ in 0..3 {
        let (n, SocketAddr::V4(from)) = socks[0].recv_from(&mut buf).unwrap() else {
            panic!()
        };
        let slot = slot_of_backing(*from.ip()).expect("distinct backing IP per player");
        assert_eq!(&buf[..n], format!("p{}", slot + 1).as_bytes());
        senders.insert(*from.ip());
    }
    assert_eq!(
        senders.len(),
        3,
        "all three joining players have distinct source IPs"
    );
}

#[test]
fn slot_loopback_bridges_isolate_identical_hardcoded_ports() {
    // Four copies each bind a hardcoded 127.3.1.2:P internal bridge on their slot's
    // shifted loopback address simultaneously with zero port collisions.
    let hardcoded = Ipv4Addr::new(127, 3, 1, 2);
    let (b0, s0) = slot_loopback_range(0);
    let first = UdpSocket::bind(SocketAddrV4::new(
        to_slot_loopback(hardcoded, b0, s0).unwrap(),
        0,
    ))
    .unwrap();
    let port = first.local_addr().unwrap().port();
    let mut socks = vec![first];
    for slot in 1..4u32 {
        let (base, span) = slot_loopback_range(slot);
        let shifted = to_slot_loopback(hardcoded, base, span).unwrap();
        let sock = UdpSocket::bind(SocketAddrV4::new(shifted, port))
            .expect("shifted loopback bridge binds identical port cleanly");
        socks.push(sock);
    }
    assert_eq!(socks.len(), 4);
}

#[test]
fn shared_memory_vlan_board_tracks_multiple_slots_and_ports() {
    let key = format!("test-vlan-board-{}", std::process::id());
    let b = open_board(&key).expect("shared memory board");
    let p0 = PeerId([1; 16]);
    let p1 = PeerId([2; 16]);
    register_in_board(&b, 0, p0, redact::vlan_ip(&p0.0), backing_for_slot(0));
    register_in_board(&b, 1, p1, redact::vlan_ip(&p1.0), backing_for_slot(1));
    with_board(&b, |shm| {
        shm.slots[0].udp_ports[0] = 11774;
        shm.slots[1].udp_ports[0] = 11774;
        shm.slots[1].mcast[0] = McastEntry {
            group: [224, 0, 2, 60],
            port: 4445,
            _pad: 0,
        };
    });
    let found = with_board(&b, |shm| {
        (
            shm.slots[0].virtual_ip,
            shm.slots[1].virtual_ip,
            shm.slots[0].udp_ports[0],
            shm.slots[1].mcast[0].port,
        )
    })
    .unwrap();
    assert_eq!(Ipv4Addr::from(found.0), redact::vlan_ip(&p0.0));
    assert_eq!(Ipv4Addr::from(found.1), redact::vlan_ip(&p1.0));
    assert_eq!(found.2, 11774);
    assert_eq!(found.3, 4445);
    unregister_from_board(&b, 0);
    unregister_from_board(&b, 1);
}

#[test]
fn aliased_peer_does_not_overwrite_vlan_bound_socket() {
    let fake_sock = 0x7FFF_0001usize;
    let host_a = SocketAddrV4::new(backing_for_slot(0), 11774);
    let host_b = SocketAddrV4::new(backing_for_slot(0), 11775);
    RUNTIME.sockets.write().insert(
        fake_sock,
        SockKind::VlanBound {
            is_udp: true,
            port: 61818,
            v6: false,
            mcast_loop: false,
        },
    );
    note_aliased_peer(fake_sock, host_a, Ipv4Addr::LOCALHOST);
    assert!(RUNTIME.aliased_any.load(Ordering::Acquire));

    // Socket must still be tracked as VlanBound so subsequent external server queries
    // on the same socket still route via ExtUdp.
    assert_eq!(
        RUNTIME.sockets.read().get(&fake_sock).copied(),
        Some(SockKind::VlanBound {
            is_udp: true,
            port: 61818,
            v6: false,
            mcast_loop: false
        })
    );
    assert_eq!(
        aliased_peer_ip(fake_sock, host_a),
        Some(Ipv4Addr::LOCALHOST)
    );
    assert_eq!(aliased_peer_ip(fake_sock, host_b), None);

    RUNTIME.sockets.write().remove(&fake_sock);
    clear_aliased_peers(fake_sock);
    assert_eq!(aliased_peer_ip(fake_sock, host_a), None);
}

#[test]
fn ext_udp_aliases_scale_past_32_and_reuse_idle_entries() {
    let aliases: traced::Mutex<HashMap<SocketAddrV4, ExtAlias>> =
        traced::Mutex::new("vlan.test.aliases", HashMap::new());
    let by_local: traced::Mutex<HashMap<SocketAddrV4, SocketAddrV4>> =
        traced::Mutex::new("vlan.test.by_local", HashMap::new());
    let mut locals = Vec::new();
    // Verify a server browser querying >32 distinct external servers gets distinct aliases.
    for i in 0..80u16 {
        let remote = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, (i % 200) as u8 + 1), 27015 + i);
        let (_, local, connected) =
            get_or_alloc_ext_alias(&aliases, &by_local, remote, 1, false).expect("alias allocated");
        assert!(!connected);
        assert_eq!(
            crate::sys::lock(&RUNTIME.ext_by_local).get(&local).copied(),
            Some(remote)
        );
        locals.push(local);
    }
    assert_eq!(crate::sys::lock(&aliases).len(), 80);

    // Clean up global EXT_BY_LOCAL entries created by this test.
    let mut global = crate::sys::lock(&RUNTIME.ext_by_local);
    for l in locals {
        global.remove(&l);
    }
}

#[test]
fn overlapped_sink_is_bound_and_registered_as_own() {
    let addr = overlapped_sink_addr().expect("sink bound");
    assert_eq!(*addr.ip(), Ipv4Addr::LOCALHOST);
    assert!(peerparty_core::own::is_held(false, addr.port()));
}

#[test]
fn deferred_tcp_getsockname_materializes_without_deadlocking() {
    use windows_sys::Win32::Networking::WinSock::{
        INVALID_SOCKET, IPPROTO_TCP, SOCK_STREAM, closesocket, socket,
    };

    // Ensure WinSock is initialized via std::net.
    let _wsa = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let s = unsafe { socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP) };
    assert_ne!(s, INVALID_SOCKET);
    struct Guard(usize);
    impl Drop for Guard {
        fn drop(&mut self) {
            RUNTIME.sockets.write().remove(&self.0);
            unsafe { closesocket(self.0) };
        }
    }
    let _guard = Guard(s);

    // Simulate deferred TCP `bind(0.0.0.0:0)` followed by `getsockname()`.
    let backing = backing_for_slot(0);
    RUNTIME
        .sockets
        .write()
        .insert(s, SockKind::DeferredTcp { v6: false });

    let port = unsafe { materialize_deferred_tcp(s, backing) }
        .expect("deferred TCP socket should materialize")
        .expect("backing bind should succeed");
    assert_ne!(port, 0);
    assert_eq!(
        RUNTIME.sockets.read().get(&s).copied(),
        Some(SockKind::VlanBound {
            is_udp: false,
            port,
            v6: false,
            mcast_loop: false
        })
    );
    assert_eq!(
        unsafe { real_sockname(s) },
        Some((SocketAddrV4::new(backing, port), false))
    );
    // Subsequent call sees `VlanBound`, not `DeferredTcp`.
    assert_eq!(unsafe { materialize_deferred_tcp(s, backing) }, None);
}

#[test]
fn deferred_tcp_listen_materializes_and_accepts_connections() {
    use std::net::TcpStream;
    use windows_sys::Win32::Networking::WinSock::{
        INVALID_SOCKET, IPPROTO_TCP, SOCK_STREAM, closesocket, listen, socket,
    };

    let _wsa = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let s = unsafe { socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP) };
    assert_ne!(s, INVALID_SOCKET);
    struct Guard(usize);
    impl Drop for Guard {
        fn drop(&mut self) {
            RUNTIME.sockets.write().remove(&self.0);
            unsafe { closesocket(self.0) };
        }
    }
    let _guard = Guard(s);

    // Simulate deferred TCP `bind(0.0.0.0:0)` followed by `listen()`.
    let backing = backing_for_slot(1);
    RUNTIME
        .sockets
        .write()
        .insert(s, SockKind::DeferredTcp { v6: false });

    let port = unsafe { materialize_deferred_tcp(s, backing) }
        .expect("deferred TCP socket should materialize")
        .expect("backing bind should succeed");
    assert_ne!(port, 0);
    assert_eq!(
        RUNTIME.sockets.read().get(&s).copied(),
        Some(SockKind::VlanBound {
            is_udp: false,
            port,
            v6: false,
            mcast_loop: false
        })
    );
    assert_eq!(
        unsafe { listen(s, 1) },
        0,
        "listen succeeds on materialized socket"
    );

    let client = TcpStream::connect_timeout(
        &SocketAddr::V4(SocketAddrV4::new(backing, port)),
        Duration::from_secs(5),
    );
    assert!(
        client.is_ok(),
        "TCP client connects to materialized listener on {backing}:{port}"
    );
}

#[test]
fn peer_and_vlan_ip_helpers_resolve_self_and_board_slots() {
    let key = format!("test-vlan-lookup-{}", std::process::id());
    let b = open_board(&key).expect("shared memory board");
    let p0 = PeerId([0x11; 16]);
    let p1 = PeerId([0x22; 16]);
    let p2 = PeerId([0x33; 16]);
    let vip0 = redact::vlan_ip(&p0.0);
    let vip1 = redact::vlan_ip(&p1.0);
    let vip2 = redact::vlan_ip(&p2.0);
    register_in_board(&b, 0, p0, vip0, backing_for_slot(0));
    register_in_board(&b, 1, p1, vip1, backing_for_slot(1));

    let st = State {
        slot: 0,
        peer_id: p0,
        virtual_ip: vip0,
        virtual_mac: redact::vlan_mac(&p0.0),
        backing_ip: backing_for_slot(0),
        loopback_base: 0,
        loopback_span: 16,
        hostname_lower: String::new(),
        synthetic_hostname: None,
        real_ifaces: OnceLock::new(),
        board: Some(b),
        snap: traced::Mutex::new("vlan.test.snap", (None, Vec::new())),
    };

    // Self lookup works directly from State.
    assert_eq!(peer_for_vlan_ip_in(&st, vip0), Some(p0));
    assert_eq!(vlan_ip_for_peer_in(&st, p0), Some(vip0));
    // Peer slot lookup resolves via shared-memory board.
    assert_eq!(peer_for_vlan_ip_in(&st, vip1), Some(p1));
    assert_eq!(vlan_ip_for_peer_in(&st, p1), Some(vip1));
    // Newly joined slot after cached snapshot is still found via `force = true` fallback.
    register_in_board(st.board.as_ref().unwrap(), 2, p2, vip2, backing_for_slot(2));
    assert_eq!(peer_for_vlan_ip_in(&st, vip2), Some(p2));
    assert_eq!(vlan_ip_for_peer_in(&st, p2), Some(vip2));
    // Non-VLAN or unknown addresses return None.
    assert_eq!(peer_for_vlan_ip_in(&st, Ipv4Addr::LOCALHOST), None);
    assert_eq!(
        peer_for_vlan_ip_in(&st, Ipv4Addr::new(10, 240, 250, 250)),
        None
    );
    assert_eq!(vlan_ip_for_peer_in(&st, PeerId([0x99; 16])), None);

    let b = st.board.as_ref().unwrap();
    unregister_from_board(b, 0);
    unregister_from_board(b, 1);
    unregister_from_board(b, 2);
}

#[test]
fn own_socket_skips_vlan_udp_rewrite_for_local_slot_vlan_ip() {
    use std::os::windows::io::AsRawSocket;

    let key = format!("test-vlan-own-udp-{}", std::process::id());
    let b = open_board(&key).expect("shared memory board");
    let p0 = PeerId([0x41; 16]);
    let p1 = PeerId([0x42; 16]);
    let vip0 = redact::vlan_ip(&p0.0);
    let vip1 = redact::vlan_ip(&p1.0);
    let backing1 = backing_for_slot(1);
    register_in_board(&b, 0, p0, vip0, backing_for_slot(0));
    register_in_board(&b, 1, p1, vip1, backing1);

    let st = State {
        slot: 0,
        peer_id: p0,
        virtual_ip: vip0,
        virtual_mac: redact::vlan_mac(&p0.0),
        backing_ip: backing_for_slot(0),
        loopback_base: 0,
        loopback_span: 16,
        hostname_lower: String::new(),
        synthetic_hostname: None,
        real_ifaces: OnceLock::new(),
        board: Some(b),
        snap: traced::Mutex::new("vlan.test.snap", (None, Vec::new())),
    };

    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let raw = sock.as_raw_socket() as usize;
    let mut to = [0u8; 16];
    to[0..2].copy_from_slice(&AF_INET.to_le_bytes());
    to[2..4].copy_from_slice(&51234u16.to_be_bytes());
    to[4..8].copy_from_slice(&vip1.octets());

    // Unmarked or negatively cached sockets sending to a local split-screen peer's
    // 10.240/12 IP get rewritten to that slot's backing IP (game-to-game shortcut).
    assert_eq!(own_socket_cached(raw), None);
    note_socket_owner(raw, false);
    assert_eq!(own_socket_cached(raw), Some(false));
    assert!(!is_own_socket(raw));
    match unsafe { plan_udp_send_in(&st, raw, to.as_ptr(), to.len() as i32) } {
        UdpSendAction::Rewrite(buf) => {
            assert_eq!(
                unsafe { parse_sa(buf.as_ptr(), 16) },
                Some((SocketAddrV4::new(backing1, 51234), false))
            );
        }
        _ => panic!("expected unmarked socket to rewrite to local slot backing IP"),
    }

    // Once marked as PeerParty's own socket (e.g. a cloned Photon host sender),
    // vlan must pass so ipfwd can route the reply back through the forwarder.
    note_own_socket(raw);
    assert_eq!(own_socket_cached(raw), Some(true));
    assert!(is_own_socket(raw));
    assert!(matches!(
        unsafe { plan_udp_send_in(&st, raw, to.as_ptr(), to.len() as i32) },
        UdpSendAction::Pass
    ));

    clear_own_socket(raw);
    let b = st.board.as_ref().unwrap();
    unregister_from_board(b, 0);
    unregister_from_board(b, 1);
}

#[test]
fn game_caller_guard_marks_hook_wrappers_as_game_while_bypass_wins() {
    assert!(!game_caller());
    {
        let _g = GameCallerGuard::enter();
        assert!(game_caller());
        assert!(!caller_is_peerparty());
        {
            let _b = BypassGuard::enter();
            assert!(
                caller_is_peerparty(),
                "internal BypassGuard must override GameCallerGuard"
            );
        }
        assert!(!caller_is_peerparty());
    }
    assert!(!game_caller());
}

#[test]
fn synthetic_hostname_never_falls_through_on_small_or_null_buffers() {
    use super::hooks::{write_synthetic_hostname_a, write_synthetic_hostname_w};

    let mut small_a = [0xAAu8; 6];
    assert_eq!(
        unsafe {
            write_synthetic_hostname_a("player-123456", small_a.as_mut_ptr(), small_a.len() as i32)
        },
        -1
    );
    assert_eq!(unsafe { WSAGetLastError() }, 10014);
    assert_eq!(small_a, [0xAAu8; 6]);
    assert_eq!(
        unsafe { write_synthetic_hostname_a("player-123456", std::ptr::null_mut(), 32) },
        -1
    );
    assert_eq!(
        unsafe { write_synthetic_hostname_a("player-123456", small_a.as_mut_ptr(), 0) },
        -1
    );

    let mut exact_a = [0u8; 14];
    assert_eq!(
        unsafe {
            write_synthetic_hostname_a("player-123456", exact_a.as_mut_ptr(), exact_a.len() as i32)
        },
        0
    );
    assert_eq!(&exact_a[..13], b"player-123456");
    assert_eq!(exact_a[13], 0);

    let mut small_w = [0xAAAAu16; 6];
    assert_eq!(
        unsafe {
            write_synthetic_hostname_w("player-123456", small_w.as_mut_ptr(), small_w.len() as i32)
        },
        -1
    );
    assert_eq!(unsafe { WSAGetLastError() }, 10014);
    assert_eq!(small_w, [0xAAAAu16; 6]);

    let mut exact_w = [0u16; 14];
    assert_eq!(
        unsafe {
            write_synthetic_hostname_w("player-123456", exact_w.as_mut_ptr(), exact_w.len() as i32)
        },
        0
    );
    let decoded = String::from_utf16_lossy(&exact_w[..13]);
    assert_eq!(decoded, "player-123456");
    assert_eq!(exact_w[13], 0);
}

#[test]
fn udp_route_log_cap_stops_locking_after_limit() {
    // Fill up to MAX_UDP_ROUTE_LOGS using a dedicated test kind (250) so this test
    // works even if other tests already recorded a few entries.
    let mut logged = 0usize;
    for port in 1..=(MAX_UDP_ROUTE_LOGS as u16 + 16) {
        if should_log_udp_route(250, 0, port) {
            logged += 1;
        }
    }
    assert!(logged <= MAX_UDP_ROUTE_LOGS);
    assert!(RUNTIME.udp_route_logged_count.load(Ordering::Relaxed) >= MAX_UDP_ROUTE_LOGS);
    // Once at the cap, even while holding the mutex, the fast path returns false without deadlocking.
    let _hold = crate::sys::lock(&RUNTIME.udp_route_logged);
    assert!(!should_log_udp_route(250, 1, 65000));
}

#[test]
fn adapters_info_truncates_secondary_adapters_and_extra_ip_lists() {
    use windows_sys::Win32::NetworkManagement::IpHelper::IP_ADDR_STRING;

    let vip = Ipv4Addr::new(10, 240, 2, 3);
    let vmac = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE];

    let mut extra_ip: IP_ADDR_STRING = unsafe { std::mem::zeroed() };
    write_ip_str(
        &mut extra_ip.IpAddress.String,
        Ipv4Addr::new(192, 168, 1, 99),
    );
    let mut extra_gw: IP_ADDR_STRING = unsafe { std::mem::zeroed() };
    write_ip_str(
        &mut extra_gw.IpAddress.String,
        Ipv4Addr::new(192, 168, 1, 254),
    );

    let mut wifi: IP_ADAPTER_INFO = unsafe { std::mem::zeroed() };
    wifi.Type = 71;
    write_ip_str(
        &mut wifi.IpAddressList.IpAddress.String,
        Ipv4Addr::new(10, 8, 0, 5),
    );

    let mut trailing_lo: IP_ADAPTER_INFO = unsafe { std::mem::zeroed() };
    trailing_lo.Type = IF_TYPE_SOFTWARE_LOOPBACK;
    write_ip_str(
        &mut trailing_lo.IpAddressList.IpAddress.String,
        Ipv4Addr::LOCALHOST,
    );
    wifi.Next = &mut trailing_lo;

    let mut eth: IP_ADAPTER_INFO = unsafe { std::mem::zeroed() };
    eth.Type = 6;
    write_ip_str(
        &mut eth.IpAddressList.IpAddress.String,
        Ipv4Addr::new(192, 168, 1, 50),
    );
    eth.IpAddressList.Next = &mut extra_ip;
    write_ip_str(
        &mut eth.GatewayList.IpAddress.String,
        Ipv4Addr::new(192, 168, 1, 1),
    );
    eth.GatewayList.Next = &mut extra_gw;
    eth.Next = &mut wifi;

    let mut lo: IP_ADAPTER_INFO = unsafe { std::mem::zeroed() };
    lo.Type = IF_TYPE_SOFTWARE_LOOPBACK;
    write_ip_str(&mut lo.IpAddressList.IpAddress.String, Ipv4Addr::LOCALHOST);
    lo.Next = &mut eth;

    unsafe { rewrite_adapters_info(&mut lo, vip, vmac) };

    let cstr_of = |buf: &[i8; 16]| -> String {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let bytes: Vec<u8> = buf[..len].iter().map(|&b| b as u8).collect();
        String::from_utf8(bytes).unwrap()
    };
    assert_eq!(cstr_of(&lo.IpAddressList.IpAddress.String), "127.0.0.1");
    assert_eq!(lo.Next, &mut eth as *mut IP_ADAPTER_INFO);
    assert_eq!(cstr_of(&eth.IpAddressList.IpAddress.String), "10.240.2.3");
    assert_eq!(cstr_of(&eth.IpAddressList.IpMask.String), "255.240.0.0");
    assert!(eth.IpAddressList.Next.is_null());
    assert_eq!(cstr_of(&eth.GatewayList.IpAddress.String), "10.240.0.1");
    assert!(eth.GatewayList.Next.is_null());
    assert_eq!(&eth.Address[..6], &vmac);
    assert_eq!(eth.AddressLength, 6);
    assert_eq!(eth.Next, &mut trailing_lo as *mut IP_ADAPTER_INFO);
    assert_eq!(
        cstr_of(&trailing_lo.IpAddressList.IpAddress.String),
        "127.0.0.1"
    );
    assert!(trailing_lo.Next.is_null());
}

#[test]
fn ip_addr_table_compacts_secondary_ipv4_rows() {
    let vip = Ipv4Addr::new(10, 240, 4, 5);
    let zero: MIB_IPADDRTABLE = unsafe { std::mem::zeroed() };
    let make_row = |ip: Ipv4Addr| {
        let mut r = zero.table[0];
        r.dwAddr = u32::from_ne_bytes(ip.octets());
        r.dwMask = u32::from_ne_bytes([255, 255, 255, 0]);
        r
    };

    #[repr(C)]
    struct FakeTable<R> {
        num: u32,
        rows: [R; 5],
    }
    let mut tbl = FakeTable {
        num: 5,
        rows: [
            make_row(Ipv4Addr::new(192, 168, 1, 50)),
            make_row(Ipv4Addr::LOCALHOST),
            make_row(Ipv4Addr::new(10, 8, 0, 2)),
            make_row(Ipv4Addr::UNSPECIFIED),
            make_row(Ipv4Addr::new(172, 24, 0, 1)),
        ],
    };

    unsafe {
        rewrite_ip_addr_table(
            (&mut tbl as *mut FakeTable<_>).cast::<MIB_IPADDRTABLE>(),
            size_of_val(&tbl),
            vip,
        );
    }

    assert_eq!(tbl.num, 3);
    assert_eq!(Ipv4Addr::from(tbl.rows[0].dwAddr.to_ne_bytes()), vip);
    assert_eq!(Ipv4Addr::from(tbl.rows[0].dwMask.to_ne_bytes()), VLAN_MASK);
    assert_eq!(
        Ipv4Addr::from(tbl.rows[1].dwAddr.to_ne_bytes()),
        Ipv4Addr::LOCALHOST
    );
    assert_eq!(
        Ipv4Addr::from(tbl.rows[2].dwAddr.to_ne_bytes()),
        Ipv4Addr::UNSPECIFIED
    );
}

#[test]
fn adapters_addresses_overwrites_secondary_and_down_unicast_ipv4() {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        IP_ADAPTER_GATEWAY_ADDRESS_LH, IP_ADAPTER_UNICAST_ADDRESS_LH,
    };

    let vip = Ipv4Addr::new(10, 240, 6, 7);
    let vmac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    let make_sin = |ip: Ipv4Addr| -> SOCKADDR_IN {
        let mut sin: SOCKADDR_IN = unsafe { std::mem::zeroed() };
        sin.sin_family = AF_INET;
        sin.sin_addr = IN_ADDR {
            S_un: windows_sys::Win32::Networking::WinSock::IN_ADDR_0 {
                S_addr: u32::from_ne_bytes(ip.octets()),
            },
        };
        sin
    };

    let mut sin_lo = make_sin(Ipv4Addr::LOCALHOST);
    let mut sin_down = make_sin(Ipv4Addr::new(169, 254, 1, 2));
    let mut sin_pri = make_sin(Ipv4Addr::new(192, 168, 1, 50));
    let mut sin_gw = make_sin(Ipv4Addr::new(192, 168, 1, 1));
    let mut sin_sec = make_sin(Ipv4Addr::new(10, 8, 0, 5));

    let make_ua = |sin: &mut SOCKADDR_IN| -> IP_ADAPTER_UNICAST_ADDRESS_LH {
        let mut ua: IP_ADAPTER_UNICAST_ADDRESS_LH = unsafe { std::mem::zeroed() };
        ua.Address.lpSockaddr = (sin as *mut SOCKADDR_IN).cast::<SOCKADDR>();
        ua.Address.iSockaddrLength = size_of::<SOCKADDR_IN>() as i32;
        ua.OnLinkPrefixLength = 24;
        ua
    };
    let mut ua_lo = make_ua(&mut sin_lo);
    let mut ua_down = make_ua(&mut sin_down);
    let mut ua_pri = make_ua(&mut sin_pri);
    let mut ua_sec = make_ua(&mut sin_sec);

    let mut gw_pri: IP_ADAPTER_GATEWAY_ADDRESS_LH = unsafe { std::mem::zeroed() };
    gw_pri.Address.lpSockaddr = (&mut sin_gw as *mut SOCKADDR_IN).cast::<SOCKADDR>();
    gw_pri.Address.iSockaddrLength = size_of::<SOCKADDR_IN>() as i32;

    let mut sec: IP_ADAPTER_ADDRESSES_LH = unsafe { std::mem::zeroed() };
    sec.IfType = 71;
    sec.OperStatus = IF_OPER_STATUS_UP;
    sec.FirstUnicastAddress = &mut ua_sec;

    let mut pri: IP_ADAPTER_ADDRESSES_LH = unsafe { std::mem::zeroed() };
    pri.IfType = 6;
    pri.OperStatus = IF_OPER_STATUS_UP;
    pri.FirstUnicastAddress = &mut ua_pri;
    pri.FirstGatewayAddress = &mut gw_pri;
    pri.Next = &mut sec;

    let mut down_before: IP_ADAPTER_ADDRESSES_LH = unsafe { std::mem::zeroed() };
    down_before.IfType = 6;
    down_before.OperStatus = IF_OPER_STATUS_DOWN;
    down_before.FirstUnicastAddress = &mut ua_down;
    down_before.Next = &mut pri;

    let mut lo: IP_ADAPTER_ADDRESSES_LH = unsafe { std::mem::zeroed() };
    lo.IfType = IF_TYPE_SOFTWARE_LOOPBACK;
    lo.OperStatus = IF_OPER_STATUS_UP;
    lo.FirstUnicastAddress = &mut ua_lo;
    lo.Next = &mut down_before;

    unsafe { rewrite_adapters_addresses(&mut lo, vip, vmac) };

    let sin_ip = |sin: &SOCKADDR_IN| -> Ipv4Addr {
        Ipv4Addr::from(unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes())
    };
    assert_eq!(sin_ip(&sin_lo), Ipv4Addr::LOCALHOST);
    assert_eq!(sin_ip(&sin_down), vip);
    assert_eq!(ua_down.OnLinkPrefixLength, 12);
    assert_eq!(down_before.OperStatus, IF_OPER_STATUS_DOWN);

    assert_eq!(sin_ip(&sin_pri), vip);
    assert_eq!(ua_pri.OnLinkPrefixLength, 12);
    assert_eq!(pri.OperStatus, IF_OPER_STATUS_UP);
    assert_eq!(&pri.PhysicalAddress[..6], &vmac);
    assert_eq!(pri.PhysicalAddressLength, 6);
    assert_eq!(sin_ip(&sin_gw), VLAN_GATEWAY);

    assert_eq!(sin_ip(&sin_sec), vip);
    assert_eq!(ua_sec.OnLinkPrefixLength, 12);
    assert_eq!(sec.OperStatus, IF_OPER_STATUS_DOWN);
}

#[test]
fn local_dns_ip_matches_empty_real_and_synthetic_hostnames() {
    let p0 = PeerId([0x55; 16]);
    let vip = Ipv4Addr::new(10, 240, 8, 9);
    let st = State {
        slot: 0,
        peer_id: p0,
        virtual_ip: vip,
        virtual_mac: redact::vlan_mac(&p0.0),
        backing_ip: backing_for_slot(0),
        loopback_base: 0,
        loopback_span: 16,
        hostname_lower: "workstation".into(),
        synthetic_hostname: Some("player-000001".into()),
        real_ifaces: OnceLock::new(),
        board: None,
        snap: traced::Mutex::new("vlan.test.dns_snap", (None, Vec::new())),
    };

    assert_eq!(local_dns_ip_in(&st, ""), Some(vip.to_string()));
    assert_eq!(local_dns_ip_in(&st, "workstation"), Some(vip.to_string()));
    assert_eq!(
        local_dns_ip_in(&st, "WORKSTATION.local."),
        Some(vip.to_string())
    );
    assert_eq!(local_dns_ip_in(&st, "player-000001"), Some(vip.to_string()));
    assert_eq!(
        local_dns_ip_in(&st, "PLAYER-000001."),
        Some(vip.to_string())
    );
    // NULL sentinel ("-"), DNS root ("."), and unrelated domains must never match.
    assert_eq!(local_dns_ip_in(&st, "-"), None);
    assert_eq!(local_dns_ip_in(&st, "."), None);
    assert_eq!(local_dns_ip_in(&st, "example.com"), None);
}

#[test]
fn rewrite_interface_list_handles_unaligned_buffer() {
    use super::routing::{INTERFACE_INFO_SIZE, rewrite_interface_list_bytes};

    // Shift by +1 byte so the slice is intentionally unaligned for u32.
    let mut backing = [0u8; 1 + INTERFACE_INFO_SIZE * 2];
    let buf = &mut backing[1..];
    // Entry 0: active non-loopback IPv4 interface.
    buf[0..4].copy_from_slice(&IFF_UP.to_ne_bytes());
    buf[4..6].copy_from_slice(&AF_INET.to_le_bytes());
    buf[8..12].copy_from_slice(&[192, 168, 1, 10]);
    // Entry 1: second active non-loopback IPv4 interface (should be marked down).
    let e1 = INTERFACE_INFO_SIZE;
    buf[e1..e1 + 4].copy_from_slice(&IFF_UP.to_ne_bytes());
    buf[e1 + 4..e1 + 6].copy_from_slice(&AF_INET.to_le_bytes());
    buf[e1 + 8..e1 + 12].copy_from_slice(&[192, 168, 1, 11]);

    let vip = Ipv4Addr::new(10, 240, 12, 34);
    rewrite_interface_list_bytes(buf, vip);

    assert_eq!(&buf[8..12], &vip.octets());
    assert_eq!(&buf[32..36], &VLAN_BROADCAST.octets());
    assert_eq!(&buf[56..60], &VLAN_MASK.octets());
    let flags1 = u32::from_ne_bytes([buf[e1], buf[e1 + 1], buf[e1 + 2], buf[e1 + 3]]);
    assert_eq!(flags1 & IFF_UP, 0);
}

#[test]
fn claim_slot_reserves_pid_atomically_and_skips_unregistered_in_snapshot() {
    let key = format!("test-claim-slot-{}", std::process::id());
    let board = open_board(&key).expect("open test board");
    let first = claim_slot(Some(&board), None, false);
    assert_eq!(first, 0);
    // Second concurrent claim before `register_in_board` must not collide on slot 0.
    let second = claim_slot(Some(&board), None, false);
    assert_eq!(second, 1);

    let p0 = PeerId([0x61; 16]);
    let vip0 = Ipv4Addr::new(10, 240, 2, 1);
    let back0 = backing_for_slot(0);
    register_in_board(&board, 0, p0, vip0, back0);
    let st = State {
        slot: 0,
        peer_id: p0,
        virtual_ip: vip0,
        virtual_mac: redact::vlan_mac(&p0.0),
        backing_ip: back0,
        loopback_base: 0,
        loopback_span: 16,
        hostname_lower: String::new(),
        synthetic_hostname: None,
        real_ifaces: OnceLock::new(),
        board: Some(board),
        snap: traced::Mutex::new("vlan.test.claim_snap", (None, Vec::new())),
    };
    // Slot 1 has a reserved PID but no backing_ip yet, so snapshots must omit it.
    let slots: Vec<usize> = with_snapshot(&st, true, |snap| snap.iter().map(|s| s.slot).collect());
    assert_eq!(slots, vec![0]);
}

#[test]
fn claim_slot_preferred_reserves_pid_before_register_in_board() {
    let key = format!("test-claim-pref-{}", std::process::id());
    let board = open_board(&key).expect("open test board");
    let preferred = claim_slot(Some(&board), Some(0), false);
    assert_eq!(preferred, 0);
    // An un-slotted claim racing before `register_in_board` must not steal slot 0.
    let next = claim_slot(Some(&board), None, false);
    assert_eq!(next, 1);
    unregister_from_board(&board, 0);
    unregister_from_board(&board, 1);
}

#[test]
fn with_snapshot_preserves_cached_entries_on_board_mutex_timeout() {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{ReleaseMutex, WaitForSingleObject};

    let key = format!("test-snap-timeout-{}", std::process::id());
    let board = open_board(&key).expect("open test board");
    let p0 = PeerId([0x63; 16]);
    let vip0 = Ipv4Addr::new(10, 240, 2, 9);
    let back0 = backing_for_slot(0);
    register_in_board(&board, 0, p0, vip0, back0);
    let mtx = board.mutex as usize;
    let st = State {
        slot: 0,
        peer_id: p0,
        virtual_ip: vip0,
        virtual_mac: redact::vlan_mac(&p0.0),
        backing_ip: back0,
        loopback_base: 0,
        loopback_span: 16,
        hostname_lower: String::new(),
        synthetic_hostname: None,
        real_ifaces: OnceLock::new(),
        board: Some(board),
        snap: traced::Mutex::new("vlan.test.timeout_snap", (None, Vec::new())),
    };

    let initial: Vec<usize> =
        with_snapshot(&st, true, |snap| snap.iter().map(|s| s.slot).collect());
    assert_eq!(initial, vec![0]);

    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let w = unsafe { WaitForSingleObject(mtx as HANDLE, 1000) };
        assert_eq!(w, WAIT_OBJECT_0);
        let _ = locked_tx.send(());
        let _ = done_rx.recv();
        unsafe { ReleaseMutex(mtx as HANDLE) };
    });
    locked_rx.recv().unwrap();

    // Board mutex is held by another thread, so `with_board` times out; `with_snapshot`
    // must keep returning the cached slot instead of wiping it to empty.
    let cached: Vec<usize> = with_snapshot(&st, true, |snap| snap.iter().map(|s| s.slot).collect());
    assert_eq!(cached, vec![0]);

    let _ = done_tx.send(());
    holder.join().unwrap();
    unregister_from_board(st.board.as_ref().unwrap(), 0);
}

#[test]
fn board_port_op_clears_mcast_entries_when_udp_port_closes() {
    use super::board::{board_mcast_op, board_port_op};

    let key = format!("test-mcast-close-{}", std::process::id());
    let board = open_board(&key).expect("open test board");
    let p0 = PeerId([0x62; 16]);
    let vip0 = Ipv4Addr::new(10, 240, 2, 2);
    let back0 = backing_for_slot(0);
    register_in_board(&board, 0, p0, vip0, back0);
    let st = State {
        slot: 0,
        peer_id: p0,
        virtual_ip: vip0,
        virtual_mac: redact::vlan_mac(&p0.0),
        backing_ip: back0,
        loopback_base: 0,
        loopback_span: 16,
        hostname_lower: String::new(),
        synthetic_hostname: None,
        real_ifaces: OnceLock::new(),
        board: Some(board),
        snap: traced::Mutex::new("vlan.test.mcast_snap", (None, Vec::new())),
    };

    let g1 = Ipv4Addr::new(239, 1, 2, 3);
    let g2 = Ipv4Addr::new(239, 1, 2, 4);
    board_port_op(&st, true, false, 7777, true);
    board_port_op(&st, true, false, 8888, true);
    board_mcast_op(&st, g1, 7777, true);
    board_mcast_op(&st, g2, 8888, true);

    board_port_op(&st, true, false, 7777, false);

    let (udp_ports, mcast) = with_snapshot(&st, true, |snap| {
        let e = &snap[0];
        (e.udp_ports.clone(), e.mcast.clone())
    });
    assert_eq!(udp_ports, vec![8888]);
    assert_eq!(mcast, vec![(g2, 8888)]);
}

#[test]
fn dedicated_server_claims_high_vlan_slot_and_server_peer_id() {
    let key = format!("test-dedicated-slot-{}", std::process::id());
    let board = open_board(&key).expect("open test board");
    let player_slot = claim_slot(Some(&board), Some(0), false);
    assert_eq!(player_slot, 0);
    let dir = std::env::temp_dir().join(format!("peerparty-vlan-ded-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let player_peer = peer_id_for_slot(&dir, player_slot, false);
    register_in_board(
        &board,
        player_slot as usize,
        player_peer,
        redact::vlan_ip(&player_peer.0),
        backing_for_slot(player_slot),
    );

    // A companion dedicated server inherits player_slot=0 for save isolation, but must
    // still take a distinct high VLAN slot and derive server-0's PeerId.
    let server_slot = claim_slot(Some(&board), Some(0), true);
    assert_eq!(server_slot, (MAX_SLOTS - 1) as u32);
    assert_ne!(server_slot, player_slot);
    let server_peer = peer_id_for_slot(&dir, server_slot, true);
    assert_eq!(server_peer, Identity::server_peer_id(&dir, 0));
    assert_ne!(server_peer, player_peer);

    // A second dedicated server claims the next slot down (MAX_SLOTS - 2) -> server-1.
    let server2_slot = claim_slot(Some(&board), None, true);
    assert_eq!(server2_slot, (MAX_SLOTS - 2) as u32);
    assert_eq!(
        peer_id_for_slot(&dir, server2_slot, true),
        Identity::server_peer_id(&dir, 1)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn build_sa_and_write_sa_preserve_ipv6_unspecified_wildcard() {
    let (buf, len) = build_sa(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), true);
    assert_eq!(len, 28);
    assert_eq!(u16::from_le_bytes([buf[0], buf[1]]), AF_INET6);
    assert_eq!(&buf[8..24], &[0u8; 16]);

    let (mapped, _) = build_sa(SocketAddrV4::new(Ipv4Addr::new(127, 100, 0, 1), 7777), true);
    assert_eq!(
        &mapped[8..24],
        &Ipv4Addr::new(127, 100, 0, 1).to_ipv6_mapped().octets()
    );

    let mut overwritten = mapped;
    unsafe {
        write_sa(
            overwritten.as_mut_ptr(),
            SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0),
            true,
            28,
        )
    };
    assert_eq!(&overwritten[8..24], &[0u8; 16]);
    assert_eq!(&overwritten[2..4], &[0, 0]);
}

#[test]
fn ipv6_only_socket_detection_matches_winsock_bind_behavior() {
    use windows_sys::Win32::Networking::WinSock::{
        INVALID_SOCKET, IPPROTO_UDP, closesocket, socket,
    };

    let _wsa = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let s1 = unsafe { socket(AF_INET6 as i32, SOCK_DGRAM, IPPROTO_UDP) };
    assert_ne!(s1, INVALID_SOCKET);
    struct Guard(usize);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { closesocket(self.0) };
        }
    }
    let _g1 = Guard(s1);

    // Windows defaults new AF_INET6 sockets to IPV6_V6ONLY = 1, which rejects
    // binding an IPv4-mapped virtual LAN backing address but allows `[::]:0`.
    assert!(unsafe { is_ipv6_only(s1) });
    assert_ne!(
        unsafe { real_bind_addr(s1, SocketAddrV4::new(backing_for_slot(0), 0), true) },
        0
    );
    assert_eq!(
        unsafe { real_bind_addr(s1, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), true) },
        0
    );

    // Dual-stack AF_INET6 sockets (IPV6_V6ONLY = 0) report false and accept
    // IPv4-mapped backing binds cleanly.
    let s2 = unsafe { socket(AF_INET6 as i32, SOCK_DGRAM, IPPROTO_UDP) };
    assert_ne!(s2, INVALID_SOCKET);
    let _g2 = Guard(s2);
    let off = 0i32;
    assert_eq!(
        unsafe {
            setsockopt(
                s2,
                IPPROTO_IPV6,
                IPV6_V6ONLY,
                (&off as *const i32).cast(),
                size_of::<i32>() as i32,
            )
        },
        0
    );
    assert!(!unsafe { is_ipv6_only(s2) });
    assert_eq!(
        unsafe { real_bind_addr(s2, SocketAddrV4::new(backing_for_slot(0), 0), true) },
        0
    );
}
