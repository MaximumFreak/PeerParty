use super::*;
use std::net::{Ipv4Addr, Ipv6Addr};

#[test]
fn wss_header_detection_is_case_insensitive_and_strict() {
    assert!(has_wss_header(
        b"GET / HTTP/1.1\r\nHost: ns.photonengine.io\r\nX-PeerParty-Wss: 1\r\n\r\n"
    ));
    assert!(has_wss_header(
        b"GET / HTTP/1.1\r\nx-peerparty-wss:   1 \r\n\r\n"
    ));
    assert!(!has_wss_header(
        b"GET / HTTP/1.1\r\nHost: ns.photonengine.io\r\nX-PeerParty-Wss: 0\r\n\r\n"
    ));
    assert!(!has_wss_header(
        b"GET / HTTP/1.1\r\nHost: ns.photonengine.io\r\n\r\n"
    ));
}

#[test]
fn stun_binding_request_returns_xor_mapped_address_response() {
    let mut req = [0u8; 20];
    req[0..2].copy_from_slice(&0x0001u16.to_be_bytes());
    req[2..4].copy_from_slice(&0u16.to_be_bytes());
    req[4..8].copy_from_slice(&0x2112_A442u32.to_be_bytes());
    let tx_id = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    req[8..20].copy_from_slice(&tx_id);

    let peer = SocketAddr::from((Ipv4Addr::new(10, 240, 5, 9), 54321));
    let resp = stun_binding_response(&req, peer).unwrap();
    assert_eq!(&resp[0..2], &0x0101u16.to_be_bytes());
    assert_eq!(&resp[2..4], &12u16.to_be_bytes());
    assert_eq!(&resp[4..8], &0x2112_A442u32.to_be_bytes());
    assert_eq!(&resp[8..20], &tx_id);
    assert_eq!(&resp[20..22], &0x0020u16.to_be_bytes());
    assert_eq!(&resp[22..24], &8u16.to_be_bytes());
    assert_eq!(resp[24], 0x00);
    assert_eq!(resp[25], 0x01);
    let decoded_port = u16::from_be_bytes([resp[26], resp[27]]) ^ 0x2112;
    let decoded_ip =
        Ipv4Addr::from(u32::from_be_bytes([resp[28], resp[29], resp[30], resp[31]]) ^ 0x2112_A442);
    assert_eq!(decoded_port, 54321);
    assert_eq!(decoded_ip, Ipv4Addr::new(10, 240, 5, 9));

    // Request with an attribute payload is accepted too.
    let mut with_attr = req.to_vec();
    with_attr[2..4].copy_from_slice(&4u16.to_be_bytes());
    with_attr.extend_from_slice(&[0x80, 0x22, 0x00, 0x00]);
    assert!(stun_binding_response(&with_attr, peer).is_some());

    // Reject short packets, wrong message type, wrong magic cookie, and IPv6.
    assert!(stun_binding_response(&req[..19], peer).is_none());
    let mut bad_type = req;
    bad_type[1] = 0x02;
    assert!(stun_binding_response(&bad_type, peer).is_none());
    let mut bad_cookie = req;
    bad_cookie[4] = 0x00;
    assert!(stun_binding_response(&bad_cookie, peer).is_none());
    let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, 54321));
    assert!(stun_binding_response(&req, v6).is_none());
}

#[test]
fn udp_senders_prune_chat_peers_keeps_only_active_connections() {
    let active = SocketAddr::from((Ipv4Addr::LOCALHOST, 51001));
    let stale = SocketAddr::from((Ipv4Addr::LOCALHOST, 51002));
    let mut senders = UdpSenders {
        sockets: Vec::new(),
        chat: None,
        chat_peers: HashSet::from([active, stale]),
    };
    senders.prune_chat_peers(|addr| addr == active);
    assert!(senders.chat_peers.contains(&active));
    assert!(!senders.chat_peers.contains(&stale));
}
