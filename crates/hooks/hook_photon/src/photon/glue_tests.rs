use super::*;

#[test]
fn photon_hosts_are_recognised() {
    for h in [
        "ns.photonengine.io",
        "ns.photonengine.com",
        "photonengine.com",
        "NS.EXITGAMES.COM",
        "ns.exitgames.com.",
        "ns.exitgames.net",
        "exitgames.net",
        "app-eu.exitgamescloud.com",
        "ns.photonengine.cn",
    ] {
        assert!(is_photon_host(h), "{h}");
    }
    for h in [
        "photonengine.io.evil.com",
        "photonengine.com.evil.com",
        "exitgames.net.evil.com",
        "example.com",
        "notexitgames.com",
        "steamcommunity.com",
    ] {
        assert!(!is_photon_host(h), "{h}");
    }
}

#[test]
fn loopback_clients_get_loopback() {
    assert_eq!(advertise((Ipv4Addr::LOCALHOST, 5055).into()), "127.0.0.1");
}

#[test]
fn internet_clients_get_our_vlan_address() {
    let me = PeerId::random();
    let shown = advertise_for((Ipv4Addr::LOCALHOST, 50000).into(), Some(me));
    assert_eq!(
        shown,
        peerparty_core::fwd::Forwarder::vlan_address_of(me).to_string()
    );
    assert!(peerparty_core::fwd::is_vlan_ip(shown.parse().unwrap()));
    assert_eq!(
        advertise_for((Ipv4Addr::LOCALHOST, 50000).into(), None),
        "127.0.0.1"
    );
}

#[test]
fn hosts_on_the_lan_win_then_internet_ones_at_their_vlan_address() {
    let mut ids = [PeerId::random(), PeerId::random(), PeerId::random()];
    ids.sort();
    let at_stand_in = |id| IpAddr::V4(peerparty_core::fwd::Forwarder::address_of(id));
    let at_vlan = |id| IpAddr::V4(peerparty_core::fwd::Forwarder::vlan_address_of(id));
    let lan_host = Candidate {
        id: ids[2],
        name: "lan".into(),
        direct: Some("192.168.1.9".parse().unwrap()),
        shown: Some("192.168.1.9".parse().unwrap()),
        public: false,
    };
    let far = |id, name: &str| Candidate {
        id,
        name: name.into(),
        direct: None,
        shown: Some(at_stand_in(id)),
        public: false,
    };
    let hosts = vec![far(ids[0], "far0"), far(ids[1], "far1"), lan_host.clone()];
    assert_eq!(
        pick_host(hosts.clone(), true).map(|h| h.name),
        Some("lan".into())
    );
    // Reached at its RFC 1918 virtual LAN address while the forwarder runs, else directly.
    assert_eq!(
        pick_host(hosts.clone(), true).map(|h| h.ip),
        Some(at_vlan(ids[2]))
    );
    assert_eq!(
        pick_host(hosts.clone(), false).map(|h| h.ip),
        Some("192.168.1.9".parse().unwrap())
    );
    let only_far = vec![far(ids[1], "far1"), far(ids[0], "far0")];
    assert_eq!(
        pick_host(only_far.clone(), true),
        Some(ChosenHost {
            id: ids[0],
            ip: at_vlan(ids[0]),
            name: "far0".into(),
            public: false,
        })
    );
    assert_eq!(pick_host(only_far, false), None);
    // A peer whose address isn't routable (nothing forwards to it) is never picked.
    let odd = Candidate {
        id: ids[0],
        name: "odd".into(),
        direct: None,
        shown: Some("203.0.113.5".parse().unwrap()),
        public: false,
    };
    assert_eq!(pick_host(vec![odd], true), None);
    // A public player with the lowest id doesn't beat a room player who hosts; alone,
    // it's the host (and said to be public, so ours isn't given up for it).
    let stranger = Candidate {
        public: true,
        ..far(ids[0], "stranger")
    };
    assert_eq!(
        pick_host(vec![stranger.clone(), far(ids[1], "friend")], true).map(|h| h.name),
        Some("friend".into())
    );
    assert_eq!(
        pick_host(vec![stranger], true),
        Some(ChosenHost {
            id: ids[0],
            ip: at_vlan(ids[0]),
            name: "stranger".into(),
            public: true,
        })
    );
}

#[test]
fn host_election_yields_to_lower_non_public_peer_only() {
    let mut ids = [PeerId::random(), PeerId::random(), PeerId::random()];
    ids.sort();
    let me = ids[1];
    let lower_friend = ChosenHost {
        id: ids[0],
        ip: IpAddr::V4(peerparty_core::fwd::Forwarder::vlan_address_of(ids[0])),
        name: "friend0".into(),
        public: false,
    };
    let higher_friend = ChosenHost {
        id: ids[2],
        ip: IpAddr::V4(peerparty_core::fwd::Forwarder::vlan_address_of(ids[2])),
        name: "friend2".into(),
        public: false,
    };
    let lower_public = ChosenHost {
        id: ids[0],
        ip: IpAddr::V4(peerparty_core::fwd::Forwarder::vlan_address_of(ids[0])),
        name: "pub0".into(),
        public: true,
    };
    assert!(should_yield_to(me, &lower_friend));
    assert!(!should_yield_to(me, &higher_friend));
    assert!(!should_yield_to(me, &lower_public));
}

#[test]
fn local_port_free_detects_bound_and_released_ports() {
    let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = sock.local_addr().unwrap().port();
    assert!(!local_port_free(Ipv4Addr::LOCALHOST, port));
    drop(sock);
    assert!(local_port_free(Ipv4Addr::LOCALHOST, port));
}

#[test]
fn voice_room_does_not_clobber_local_or_hosted_room() {
    assert!(is_voice_room("ABCD_voice_"));
    assert!(is_voice_room("ABCD_VOICE"));
    assert!(!is_voice_room("ABCD"));
    assert!(!is_voice_room("voice_lobby"));

    let mut local = vec![("app-game".to_string(), "ABCD".to_string(), 1)];
    assert_eq!(pick_local_room(&local), Some("ABCD".to_string()));
    local.push(("app-voice".to_string(), "ABCD_voice_".to_string(), 1));
    assert_eq!(pick_local_room(&local), Some("ABCD".to_string()));
    local.retain(|(app, r, a)| !(app == "app-voice" && r == "ABCD_voice_" && *a == 1));
    assert_eq!(pick_local_room(&local), Some("ABCD".to_string()));
    // Same room code under a different AppId (e.g. Realtime + Voice sharing room name)
    // must not overwrite or wipe the primary room on leave.
    local.push(("app-voice".to_string(), "ABCD".to_string(), 1));
    local.retain(|(app, r, a)| !(app == "app-voice" && r == "ABCD" && *a == 1));
    assert_eq!(pick_local_room(&local), Some("ABCD".to_string()));
    local.clear();
    local.push(("app-voice".to_string(), "ONLY_voice".to_string(), 2));
    assert_eq!(pick_local_room(&local), Some("ONLY_voice".to_string()));

    let me = PeerId::random();
    let other = PeerId::random();
    let voice = RoomSnap {
        app_id: "app-voice".into(),
        code: "ABCD_voice_".into(),
        addrs: vec![],
        max: 4,
    };
    let game = RoomSnap {
        app_id: "app-game".into(),
        code: "ABCD".into(),
        addrs: vec![],
        max: 4,
    };
    // Even when the voice room appears first, the gameplay room wins.
    let picked = select_hosted_room(
        &[(voice.clone(), vec![me]), (game.clone(), vec![me, other])],
        me,
    );
    assert_eq!(picked.map(|(r, _)| r.code), Some("ABCD".to_string()));
    // A non-voice room with another player still beats a voice-only room.
    let picked = select_hosted_room(&[(voice.clone(), vec![me]), (game, vec![other])], me);
    assert_eq!(picked.map(|(r, _)| r.code), Some("ABCD".to_string()));
    // When only a voice room exists, it is still returned.
    let picked = select_hosted_room(&[(voice, vec![me])], me);
    assert_eq!(picked.map(|(r, _)| r.code), Some("ABCD_voice_".to_string()));
}

#[test]
fn server_target_matches_given_photon_ports_only() {
    let ip = Ipv4Addr::new(10, 240, 12, 34);
    assert!(!is_server_target(
        std::net::SocketAddrV4::new(ip, 27000),
        true
    ));
    note_given(ip);
    for p in [5058, 5055, 5056, 5057, 27000, 27001, 27002, 3478] {
        assert!(
            is_server_target(std::net::SocketAddrV4::new(ip, p), true),
            "udp {p}"
        );
        assert!(
            !is_server_target(std::net::SocketAddrV4::new(ip, p), false),
            "tcp {p}"
        );
    }
    for p in [
        4533, 4530, 4531, 4532, 9093, 9090, 9091, 9092, 80, 443, 19093, 19090, 19091, 19092,
    ] {
        assert!(
            is_server_target(std::net::SocketAddrV4::new(ip, p), false),
            "tcp {p}"
        );
        assert!(
            !is_server_target(std::net::SocketAddrV4::new(ip, p), true),
            "udp {p}"
        );
    }
    assert!(!is_server_target(
        std::net::SocketAddrV4::new(ip, 7777),
        true
    ));
    assert!(!is_server_target(
        std::net::SocketAddrV4::new(ip, 7777),
        false
    ));
}

#[test]
fn existing_local_server_keeps_resolving_after_addr_in_use() {
    let ip = Ipv4Addr::LOCALHOST;
    assert_eq!(
        local_target(&HostState::ExistingLocal, ip),
        Some((IpAddr::V4(ip), "Photon servers already on this PC".into()))
    );
    assert_eq!(local_target(&HostState::Failed, ip), None);
    assert_eq!(local_target(&HostState::Idle, ip), None);
}
