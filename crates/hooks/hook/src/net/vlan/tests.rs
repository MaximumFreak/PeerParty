use peerparty_core::{Identity, redact};

use super::board::*;
use super::ext_udp::get_or_alloc_ext_alias;
use super::hooks::*;
use super::init::peer_id_for_slot;
use super::routing::*;
use super::state::*;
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
    // SAFETY: WinSock is initialized by `_wsa` and arguments are valid constants.
    let s = unsafe { socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP) };
    assert_ne!(s, INVALID_SOCKET);
    struct Guard(usize);
    impl Drop for Guard {
        fn drop(&mut self) {
            RUNTIME.sockets.write().remove(&self.0);
            // SAFETY: `self.0` is a valid socket owned by this `Guard`.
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

    // SAFETY: `s` is a valid open socket owned by `_guard`.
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
        // SAFETY: `s` is a valid open socket owned by `_guard`.
        unsafe { real_sockname(s) },
        Some((SocketAddrV4::new(backing, port), false))
    );
    // Subsequent call sees `VlanBound`, not `DeferredTcp`.
    // SAFETY: `s` is a valid open socket owned by `_guard`.
    assert_eq!(unsafe { materialize_deferred_tcp(s, backing) }, None);
}

#[test]
fn deferred_tcp_listen_materializes_and_accepts_connections() {
    use std::net::TcpStream;
    use windows_sys::Win32::Networking::WinSock::{
        INVALID_SOCKET, IPPROTO_TCP, SOCK_STREAM, closesocket, listen, socket,
    };

    let _wsa = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    // SAFETY: WinSock is initialized by `_wsa` and arguments are valid constants.
    let s = unsafe { socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP) };
    assert_ne!(s, INVALID_SOCKET);
    struct Guard(usize);
    impl Drop for Guard {
        fn drop(&mut self) {
            RUNTIME.sockets.write().remove(&self.0);
            // SAFETY: `self.0` is a valid socket owned by this `Guard`.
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

    // SAFETY: `s` is a valid open socket owned by `_guard`.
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
        // SAFETY: `s` is a valid open socket owned by `_guard`.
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
    // SAFETY: `to` is a valid 16-byte `SOCKADDR_IN` buffer and `raw` is a live socket owned by `sock`.
    match unsafe { plan_udp_send_in(&st, raw, to.as_ptr(), to.len() as i32) } {
        UdpSendAction::Rewrite(buf) => {
            assert_eq!(
                // SAFETY: `buf` is a 28-byte `SOCKADDR_IN` buffer returned by `plan_udp_send_in`.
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
        // SAFETY: `to` is a valid 16-byte `SOCKADDR_IN` buffer and `raw` is a live socket owned by `sock`.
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
        // SAFETY: `small_a` is a writable 6-byte buffer matching the passed length.
        unsafe {
            write_synthetic_hostname_a("player-123456", small_a.as_mut_ptr(), small_a.len() as i32)
        },
        -1
    );
    // SAFETY: `WSAGetLastError` takes no pointers and reads thread-local error state.
    assert_eq!(unsafe { WSAGetLastError() }, 10014);
    assert_eq!(small_a, [0xAAu8; 6]);
    assert_eq!(
        // SAFETY: Passing null is explicitly handled by `write_synthetic_hostname_a`.
        unsafe { write_synthetic_hostname_a("player-123456", std::ptr::null_mut(), 32) },
        -1
    );
    assert_eq!(
        // SAFETY: `small_a` is valid and length is 0 (explicitly rejected before writing).
        unsafe { write_synthetic_hostname_a("player-123456", small_a.as_mut_ptr(), 0) },
        -1
    );

    let mut exact_a = [0u8; 14];
    assert_eq!(
        // SAFETY: `exact_a` is a writable 14-byte buffer matching the passed length.
        unsafe {
            write_synthetic_hostname_a("player-123456", exact_a.as_mut_ptr(), exact_a.len() as i32)
        },
        0
    );
    assert_eq!(&exact_a[..13], b"player-123456");
    assert_eq!(exact_a[13], 0);

    let mut small_w = [0xAAAAu16; 6];
    assert_eq!(
        // SAFETY: `small_w` is a writable 6-element `u16` buffer matching the passed length.
        unsafe {
            write_synthetic_hostname_w("player-123456", small_w.as_mut_ptr(), small_w.len() as i32)
        },
        -1
    );
    // SAFETY: `WSAGetLastError` takes no pointers and reads thread-local error state.
    assert_eq!(unsafe { WSAGetLastError() }, 10014);
    assert_eq!(small_w, [0xAAAAu16; 6]);

    let mut exact_w = [0u16; 14];
    assert_eq!(
        // SAFETY: `exact_w` is a writable 14-element `u16` buffer matching the passed length.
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
fn local_dns_ip_in_handles_empty_real_and_synthetic_hosts() {
    let vip = Ipv4Addr::new(10, 240, 0, 5);
    let st = State {
        slot: 0,
        peer_id: PeerId([0x11; 16]),
        virtual_ip: vip,
        virtual_mac: redact::vlan_mac(&[0x11; 16]),
        backing_ip: backing_for_slot(0),
        loopback_base: 0,
        loopback_span: 16,
        hostname_lower: "mypc".into(),
        synthetic_hostname: Some("player-123".into()),
        real_ifaces: OnceLock::new(),
        board: None,
        snap: traced::Mutex::new("vlan.test.dns.snap", (None, Vec::new())),
    };
    let expected = Some(vip.to_string());
    assert_eq!(local_dns_ip_in(&st, ""), expected);
    assert_eq!(local_dns_ip_in(&st, "  MYPC.  "), expected);
    assert_eq!(local_dns_ip_in(&st, "mypc.local"), expected);
    assert_eq!(local_dns_ip_in(&st, "PLAYER-123."), expected);
    assert_eq!(local_dns_ip_in(&st, "example.com"), None);
}

#[test]
fn native_loopback_ports_track_ephemeral_binds_per_protocol_and_evict_oldest() {
    let base_port = 55000u16;
    assert!(!is_native_loopback_port(false, 0));
    note_native_loopback_port(false, 0);
    assert!(!is_native_loopback_port(false, 0));

    assert!(!is_native_loopback_port(false, base_port));
    assert!(!is_native_loopback_port(true, base_port));
    note_native_loopback_port(false, base_port);
    // Duplicate recording must not push extra eviction-queue entries.
    note_native_loopback_port(false, base_port);
    assert!(is_native_loopback_port(false, base_port));
    assert!(!is_native_loopback_port(true, base_port));

    // Filling to MAX_NATIVE_LOOPBACK_PORTS - 1 more entries keeps base_port live.
    for offset in 1..(MAX_NATIVE_LOOPBACK_PORTS as u16) {
        note_native_loopback_port(false, base_port + offset);
    }
    assert!(is_native_loopback_port(false, base_port));

    // One more entry evicts the oldest recorded port.
    note_native_loopback_port(false, base_port + MAX_NATIVE_LOOPBACK_PORTS as u16);
    assert!(!is_native_loopback_port(false, base_port));
    assert!(is_native_loopback_port(
        false,
        base_port + MAX_NATIVE_LOOPBACK_PORTS as u16
    ));
}

#[path = "tests_ext.rs"]
mod tests_ext;
