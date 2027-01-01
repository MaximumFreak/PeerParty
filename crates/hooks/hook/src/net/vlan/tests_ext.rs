use super::*;

#[test]
fn adapters_info_truncates_secondary_adapters_and_extra_ip_lists() {
    use windows_sys::Win32::NetworkManagement::IpHelper::IP_ADDR_STRING;

    let vip = Ipv4Addr::new(10, 240, 2, 3);
    let vmac = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE];

    // SAFETY: `IP_ADDR_STRING` is a plain-old-data C struct valid when zero-initialized.
    let mut extra_ip: IP_ADDR_STRING = unsafe { std::mem::zeroed() };
    write_ip_str(
        &mut extra_ip.IpAddress.String,
        Ipv4Addr::new(192, 168, 1, 99),
    );
    // SAFETY: `IP_ADDR_STRING` is a plain-old-data C struct valid when zero-initialized.
    let mut extra_gw: IP_ADDR_STRING = unsafe { std::mem::zeroed() };
    write_ip_str(
        &mut extra_gw.IpAddress.String,
        Ipv4Addr::new(192, 168, 1, 254),
    );

    // SAFETY: `IP_ADAPTER_INFO` is a plain-old-data C struct valid when zero-initialized.
    let mut wifi: IP_ADAPTER_INFO = unsafe { std::mem::zeroed() };
    wifi.Type = 71;
    write_ip_str(
        &mut wifi.IpAddressList.IpAddress.String,
        Ipv4Addr::new(10, 8, 0, 5),
    );

    // SAFETY: `IP_ADAPTER_INFO` is a plain-old-data C struct valid when zero-initialized.
    let mut trailing_lo: IP_ADAPTER_INFO = unsafe { std::mem::zeroed() };
    trailing_lo.Type = IF_TYPE_SOFTWARE_LOOPBACK;
    write_ip_str(
        &mut trailing_lo.IpAddressList.IpAddress.String,
        Ipv4Addr::LOCALHOST,
    );
    wifi.Next = &mut trailing_lo;

    // SAFETY: `IP_ADAPTER_INFO` is a plain-old-data C struct valid when zero-initialized.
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

    // SAFETY: `IP_ADAPTER_INFO` is a plain-old-data C struct valid when zero-initialized.
    let mut lo: IP_ADAPTER_INFO = unsafe { std::mem::zeroed() };
    lo.Type = IF_TYPE_SOFTWARE_LOOPBACK;
    write_ip_str(&mut lo.IpAddressList.IpAddress.String, Ipv4Addr::LOCALHOST);
    lo.Next = &mut eth;

    // SAFETY: `lo` heads a valid stack-allocated linked list of `IP_ADAPTER_INFO` nodes.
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
    // SAFETY: `MIB_IPADDRTABLE` is a plain-old-data C struct valid when zero-initialized.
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

    // SAFETY: `tbl` is layout-compatible with `MIB_IPADDRTABLE` and `size_of_val(&tbl)` covers all 5 rows.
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
        // SAFETY: `SOCKADDR_IN` is a plain-old-data C struct valid when zero-initialized.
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
        // SAFETY: `IP_ADAPTER_UNICAST_ADDRESS_LH` is valid when zero-initialized.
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

    // SAFETY: `IP_ADAPTER_GATEWAY_ADDRESS_LH` is valid when zero-initialized.
    let mut gw_pri: IP_ADAPTER_GATEWAY_ADDRESS_LH = unsafe { std::mem::zeroed() };
    gw_pri.Address.lpSockaddr = (&mut sin_gw as *mut SOCKADDR_IN).cast::<SOCKADDR>();
    gw_pri.Address.iSockaddrLength = size_of::<SOCKADDR_IN>() as i32;

    // SAFETY: `IP_ADAPTER_ADDRESSES_LH` is valid when zero-initialized.
    let mut sec: IP_ADAPTER_ADDRESSES_LH = unsafe { std::mem::zeroed() };
    sec.IfType = 71;
    sec.OperStatus = IF_OPER_STATUS_UP;
    sec.FirstUnicastAddress = &mut ua_sec;

    // SAFETY: `IP_ADAPTER_ADDRESSES_LH` is valid when zero-initialized.
    let mut pri: IP_ADAPTER_ADDRESSES_LH = unsafe { std::mem::zeroed() };
    pri.IfType = 6;
    pri.OperStatus = IF_OPER_STATUS_UP;
    pri.FirstUnicastAddress = &mut ua_pri;
    pri.FirstGatewayAddress = &mut gw_pri;
    pri.Next = &mut sec;

    // SAFETY: `IP_ADAPTER_ADDRESSES_LH` is valid when zero-initialized.
    let mut down_before: IP_ADAPTER_ADDRESSES_LH = unsafe { std::mem::zeroed() };
    down_before.IfType = 6;
    down_before.OperStatus = IF_OPER_STATUS_DOWN;
    down_before.FirstUnicastAddress = &mut ua_down;
    down_before.Next = &mut pri;

    // SAFETY: `IP_ADAPTER_ADDRESSES_LH` is valid when zero-initialized.
    let mut lo: IP_ADAPTER_ADDRESSES_LH = unsafe { std::mem::zeroed() };
    lo.IfType = IF_TYPE_SOFTWARE_LOOPBACK;
    lo.OperStatus = IF_OPER_STATUS_UP;
    lo.FirstUnicastAddress = &mut ua_lo;
    lo.Next = &mut down_before;

    // SAFETY: `lo` heads a valid stack-allocated `IP_ADAPTER_ADDRESSES_LH` list with valid sockaddr pointers.
    unsafe { rewrite_adapters_addresses(&mut lo, vip, vmac) };

    let sin_ip = |sin: &SOCKADDR_IN| -> Ipv4Addr {
        // SAFETY: `sin` was initialized as an IPv4 `S_addr` field.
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
        snap: traced::RwLock::new("vlan.test.dns_snap", SnapCache::new()),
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
        snap: traced::RwLock::new("vlan.test.claim_snap", SnapCache::new()),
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
        snap: traced::RwLock::new("vlan.test.timeout_snap", SnapCache::new()),
    };

    let initial: Vec<usize> =
        with_snapshot(&st, true, |snap| snap.iter().map(|s| s.slot).collect());
    assert_eq!(initial, vec![0]);

    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        // SAFETY: `mtx` is a valid mutex handle kept alive by `st.board` until `holder.join()`.
        let w = unsafe { WaitForSingleObject(mtx as HANDLE, 1000) };
        assert_eq!(w, WAIT_OBJECT_0);
        let _ = locked_tx.send(());
        let _ = done_rx.recv();
        // SAFETY: Releases the mutex acquired by this thread above.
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
        snap: traced::RwLock::new("vlan.test.mcast_snap", SnapCache::new()),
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
    // SAFETY: `overwritten` is a 28-byte buffer large enough for a `SOCKADDR_IN6`.
    unsafe {
        write_sa(
            overwritten.as_mut_ptr(),
            SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0),
            true,
            28,
        );
    };
    assert_eq!(&overwritten[8..24], &[0u8; 16]);
    assert_eq!(&overwritten[2..4], &[0, 0]);
}

#[test]
fn ipv6_only_socket_detection_matches_winsock_bind_behavior() {
    use windows_sys::Win32::Networking::WinSock::{
        INVALID_SOCKET, IPPROTO_UDP, SOCK_DGRAM, closesocket, socket,
    };

    let _wsa = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    // SAFETY: WinSock is initialized by `_wsa` and arguments are valid constants.
    let s1 = unsafe { socket(AF_INET6 as i32, SOCK_DGRAM, IPPROTO_UDP) };
    assert_ne!(s1, INVALID_SOCKET);
    struct Guard(usize);
    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid socket owned by this `Guard`.
            unsafe { closesocket(self.0) };
        }
    }
    let _g1 = Guard(s1);

    // Windows defaults new AF_INET6 sockets to IPV6_V6ONLY = 1, which rejects
    // binding an IPv4-mapped virtual LAN backing address but allows `[::]:0`.
    // SAFETY: `s1` is a valid open `AF_INET6` socket owned by `_g1`.
    assert!(unsafe { is_ipv6_only(s1) });
    assert_ne!(
        // SAFETY: `s1` is a valid open `AF_INET6` socket owned by `_g1`.
        unsafe { real_bind_addr(s1, SocketAddrV4::new(backing_for_slot(0), 0), true) },
        0
    );
    assert_eq!(
        // SAFETY: `s1` is a valid open `AF_INET6` socket owned by `_g1`.
        unsafe { real_bind_addr(s1, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), true) },
        0
    );

    // Dual-stack AF_INET6 sockets (IPV6_V6ONLY = 0) report false and accept
    // IPv4-mapped backing binds cleanly.
    // SAFETY: WinSock is initialized by `_wsa` and arguments are valid constants.
    let s2 = unsafe { socket(AF_INET6 as i32, SOCK_DGRAM, IPPROTO_UDP) };
    assert_ne!(s2, INVALID_SOCKET);
    let _g2 = Guard(s2);
    let off = 0i32;
    assert_eq!(
        // SAFETY: `s2` is a valid socket and `&off` points to an `i32` of size `size_of::<i32>()`.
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
    // SAFETY: `s2` is a valid open `AF_INET6` socket owned by `_g2`.
    assert!(!unsafe { is_ipv6_only(s2) });
    assert_eq!(
        // SAFETY: `s2` is a valid open `AF_INET6` socket owned by `_g2`.
        unsafe { real_bind_addr(s2, SocketAddrV4::new(backing_for_slot(0), 0), true) },
        0
    );
}

#[test]
fn ephemeral_localhost_binds_stay_native_while_fixed_and_bridge_loopback_isolate() {
    assert!(!should_isolate_loopback_bind(Ipv4Addr::LOCALHOST, 0));
    assert!(should_isolate_loopback_bind(Ipv4Addr::LOCALHOST, 8080));
    assert!(should_isolate_loopback_bind(Ipv4Addr::new(127, 0, 1, 1), 0));
    assert!(should_isolate_loopback_bind(Ipv4Addr::new(127, 3, 1, 2), 0));
    assert!(should_isolate_loopback_bind(
        Ipv4Addr::new(127, 3, 1, 2),
        12345
    ));
}

#[test]
fn has_native_loopback_tracks_protocol_and_port() {
    const SOCK_A: usize = 0xDEAD_BEEF;
    const SOCK_B: usize = 0xDEAD_BEF0;
    const PORT: u16 = 54321;
    assert!(!has_native_loopback(false, PORT));
    insert_socket(
        SOCK_A,
        SockKind::NativeLoopback {
            is_udp: false,
            port: PORT,
        },
    );
    assert!(has_native_loopback(false, PORT));
    assert!(!has_native_loopback(true, PORT));
    assert!(!has_native_loopback(false, PORT + 1));
    assert!(!has_native_loopback(false, 0));

    // Second socket sharing the same (is_udp, port) keeps the entry live until both close.
    insert_socket(
        SOCK_B,
        SockKind::NativeLoopback {
            is_udp: false,
            port: PORT,
        },
    );
    assert!(has_native_loopback(false, PORT));
    remove_socket(SOCK_A);
    assert!(has_native_loopback(false, PORT));

    // Replacing a NativeLoopback socket with another SockKind decrements the live count.
    insert_socket(
        SOCK_B,
        SockKind::VlanBound {
            is_udp: false,
            port: PORT,
            v6: false,
            mcast_loop: false,
        },
    );
    assert!(!has_native_loopback(false, PORT));
    remove_socket(SOCK_B);
    assert!(!has_native_loopback(false, PORT));
}
