//! Unit and loopback tests for the Ubisoft Connect + Quazal / Storm LAN stand-in.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::Duration;

use peerparty_protocol::json::Json;

use crate::https::Request;

use super::prudp::{
    self, DEFAULT_RC4_KEY, FLAG_HAS_SIZE, FLAG_MULTI_ACK, FLAG_NEED_ACK, FLAG_RELIABLE,
    PrudpPacket, PrudpVersion, Rc4, STREAM_GAME, STREAM_RV, STREAM_RV_SEC, TYPE_CONNECT, TYPE_DATA,
    TYPE_SYN, VPort,
};
use super::quazal::{
    PROTO_FRIENDS, PROTO_GAME_SESSION, PROTO_MATCHMAKING_EXT, PROTO_NOTIFICATION, PROTO_PRESENCE,
    PROTO_PRIVILEGES, PROTO_SECURE_CONNECTION, PROTO_STORAGE, PROTO_TICKET_GRANTING,
    PROTO_TRACKING, QuazalEndpoint,
};
use super::rmc::{self, DdlReader, DdlWriter, RESULT_OK, RmcResponse};
use super::storm;

#[test]
fn host_matching_includes_multiplayer_and_excludes_account_store_telemetry() {
    for allowed in [
        "public-ubiservices.ubi.com",
        "PUBLIC-UBISERVICES.UBI.COM:443",
        "api.ubiservices.ubi.com",
        "prod.aws-ubiservices.ubi.com",
        "onlineconfigservice.ubi.com",
        "orbitservice.ubi.com",
        "gconnect.ubi.com",
        "gsconnect.ubisoft.com",
        "auth.quazal.net",
        "lobby.quazal.ubi.com",
        "game.rdv.ubi.com",
        "nat.storm.ubi.com",
        "relay.storm.ubisoft.com",
        "echo.nat.ubi.com",
        "mm.matchmaking.ubi.com",
    ] {
        assert!(super::is_host(allowed), "expected intercepted: {allowed}");
    }

    for excluded in [
        "",
        "connect.ubisoft.com",
        "account.ubisoft.com",
        "accounts.ubisoft.com",
        "store.ubisoft.com",
        "store.ubi.com",
        "www.ubisoft.com",
        "www.ubi.com",
        "ubisoft.com",
        "ubi.com",
        "uplay.ubi.com",
        "dmx.upc.ubisoft.com",
        "ubisoftconnect.com",
        "api.ubisoftconnect.com",
        "telemetry.ubi.com",
        "metrics.telemetry.ubi.com",
        "store.ubiservices.ubi.com",
        "commerce.ubiservices.ubi.com",
        "billing.ubiservices.ubi.com",
        "payment.ubiservices.ubi.com",
        "wallet.ubiservices.ubi.com",
        "subscriptions.ubiservices.ubi.com",
        "shop.ubiservices.ubi.com",
        "buy.ubiservices.ubi.com",
        "checkout.ubiservices.ubi.com",
        "telemetry.ubiservices.ubi.com",
        "account.ubiservices.ubi.com",
        "login.ubiservices.ubi.com",
        "drm.ubiservices.ubi.com",
        "www.example.com",
    ] {
        assert!(!super::is_host(excluded), "must NOT intercept: {excluded}");
    }
}

#[test]
fn sanitize_host_url_replaces_process_loopback() {
    let lan = Ipv4Addr::new(10, 240, 1, 7);
    assert!(super::is_process_loopback(Ipv4Addr::new(127, 80, 1, 5)));
    assert!(super::is_process_loopback(Ipv4Addr::new(127, 95, 2, 9)));
    assert!(!super::is_process_loopback(lan));
    assert!(!super::is_process_loopback(Ipv4Addr::LOCALHOST));

    assert_eq!(
        super::sanitize_host_url("prudp:/address=127.80.12.34;port=21036;CID=1", lan),
        "prudp:/address=10.240.1.7;port=21036;CID=1"
    );
    assert_eq!(
        super::sanitize_host_url("udp:/address=192.168.1.20;port=21037", lan),
        "udp:/address=192.168.1.20;port=21037"
    );
}

#[test]
fn prudp_v0_classic_v0_nex_v1_and_lite_round_trip() {
    let classic = PrudpPacket {
        version: PrudpVersion::V0Classic,
        src: VPort {
            stream_type: STREAM_RV,
            port: 1,
        },
        dst: VPort {
            stream_type: STREAM_RV_SEC,
            port: 2,
        },
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK | FLAG_HAS_SIZE,
        session_id: 7,
        signature: vec![1, 2, 3, 4],
        seq_id: 42,
        payload: b"hello-classic".to_vec(),
        ..PrudpPacket::default()
    };
    let wire = classic.encode(0);
    let decoded = PrudpPacket::parse(&wire).expect("classic decode");
    assert_eq!(decoded.version, PrudpVersion::V0Classic);
    assert_eq!(decoded.src, classic.src);
    assert_eq!(decoded.dst, classic.dst);
    assert_eq!(decoded.seq_id, 42);
    assert_eq!(decoded.payload, b"hello-classic");
    assert!(decoded.verify_v0_checksum(&wire, 0));

    // V0 Classic with 4-byte checksum.
    let classic4_wire = classic.encode_with_csum_len(0x11, true);
    let decoded4 = PrudpPacket::parse(&classic4_wire).expect("classic4 decode");
    assert_eq!(decoded4.checksum_len, 4);
    assert!(decoded4.verify_v0_checksum(&classic4_wire, 0x11));
    assert!(!decoded4.verify_v0_checksum(&classic4_wire, 0x12));

    let nex = PrudpPacket {
        version: PrudpVersion::V0Nex,
        src: VPort {
            stream_type: STREAM_GAME,
            port: 1,
        },
        dst: VPort {
            stream_type: STREAM_GAME,
            port: 1,
        },
        pkt_type: TYPE_SYN,
        flags: FLAG_NEED_ACK | FLAG_MULTI_ACK,
        session_id: 0,
        signature: vec![0; 4],
        seq_id: 0,
        conn_sig: vec![9, 8, 7, 6],
        ..PrudpPacket::default()
    };
    let nex_wire = nex.encode(0);
    let nex_decoded = PrudpPacket::parse_nex(&nex_wire).expect("nex decode");
    assert_eq!(nex_decoded.version, PrudpVersion::V0Nex);
    assert_eq!(nex_decoded.pkt_type, TYPE_SYN);
    assert_eq!(nex_decoded.conn_sig, vec![9, 8, 7, 6]);

    // V1 with multi_ack_ver, TLV options 0/1/2/3/4, and HMAC-MD5 signature.
    let access_key = b"test_access_key";
    let v1 = PrudpPacket {
        version: PrudpVersion::V1,
        src: VPort {
            stream_type: STREAM_RV_SEC,
            port: 15,
        },
        dst: VPort {
            stream_type: STREAM_RV_SEC,
            port: 1,
        },
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK,
        session_id: 99,
        multi_ack_ver: 2,
        seq_id: 7,
        conn_sig: vec![0xBB; 16],
        fragment_id: 1,
        supported_functions: Some(0x1234_5678),
        initial_seq_id: Some(100),
        max_substream_id: Some(4),
        payload: b"hello-v1".to_vec(),
        ..PrudpPacket::default()
    };
    let v1_wire = v1.encode_v1(Some(access_key), None);
    let v1_decoded = PrudpPacket::parse(&v1_wire).expect("v1 decode");
    assert_eq!(v1_decoded.version, PrudpVersion::V1);
    assert_eq!(v1_decoded.session_id, 99);
    assert_eq!(v1_decoded.multi_ack_ver, 2);
    assert_eq!(v1_decoded.conn_sig, vec![0xBB; 16]);
    assert_eq!(v1_decoded.fragment_id, 1);
    assert_eq!(v1_decoded.supported_functions, Some(0x1234_5678));
    assert_eq!(v1_decoded.initial_seq_id, Some(100));
    assert_eq!(v1_decoded.max_substream_id, Some(4));
    assert_eq!(v1_decoded.payload, b"hello-v1");
    assert!(v1_decoded.verify_v1_signature(&v1_wire, access_key, None));
    assert!(!v1_decoded.verify_v1_signature(&v1_wire, b"wrong_key", None));

    // PRUDP Lite round-trip.
    let lite = PrudpPacket {
        version: PrudpVersion::Lite,
        src: VPort {
            stream_type: 1,
            port: 2,
        },
        dst: VPort {
            stream_type: 1,
            port: 3,
        },
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE,
        session_id: 5,
        seq_id: 19,
        substream_id: 2,
        fragment_id: 0,
        payload: b"lite-msg".to_vec(),
        ..PrudpPacket::default()
    };
    let lite_wire = lite.encode(0);
    let lite_decoded = PrudpPacket::parse(&lite_wire).expect("lite decode");
    assert_eq!(lite_decoded.version, PrudpVersion::Lite);
    assert_eq!(lite_decoded.substream_id, 2);
    assert_eq!(lite_decoded.seq_id, 19);
    assert_eq!(lite_decoded.payload, b"lite-msg");

    // Verify RC4 symmetry.
    let mut data = b"quazal-payload-test".to_vec();
    Rc4::new(DEFAULT_RC4_KEY).apply(&mut data);
    assert_ne!(&data, b"quazal-payload-test");
    Rc4::new(DEFAULT_RC4_KEY).apply(&mut data);
    assert_eq!(&data, b"quazal-payload-test");
}

#[test]
fn md5_and_hmac_md5_match_rfc_vectors() {
    assert_eq!(
        prudp::md5(b"abc"),
        [
            0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1,
            0x7f, 0x72
        ]
    );
    assert_eq!(
        prudp::hmac_md5(b"Jefe", b"what do ya want for nothing?"),
        [
            0x75, 0x0c, 0x78, 0x3e, 0x6a, 0xb0, 0xb5, 0x03, 0xea, 0xa8, 0x6e, 0x31, 0x0a, 0x5d,
            0xb7, 0x38
        ]
    );
}

#[test]
fn rmc_and_ddl_round_trip_including_concatenated_and_utf8() {
    let mut w = DdlWriter::new();
    w.write_u32(12345);
    w.write_u64(0x1122_3344_5566_7788);
    w.write_bool(true);
    w.write_string("prudp:/address=127.0.0.1;port=21036");
    w.write_buffer(&[1, 2, 3, 4, 5]);
    let params = w.into_bytes();

    // Extended protocol ID >= 0x7F uses 0xFF + u16 LE.
    let req_bytes = rmc::encode_rmc_request(0x0123, 77, 9, &params);
    let req = rmc::parse_rmc_request(&req_bytes).expect("parse extended rmc");
    assert_eq!(req.protocol_id, 0x0123);
    assert_eq!(req.call_id, 77);
    assert_eq!(req.method_id, 9);

    let mut r = DdlReader::new(&req.params);
    assert_eq!(r.read_u32(), Some(12345));
    assert_eq!(r.read_u64(), Some(0x1122_3344_5566_7788));
    assert_eq!(r.read_bool(), Some(true));
    assert_eq!(
        r.read_string().as_deref(),
        Some("prudp:/address=127.0.0.1;port=21036")
    );
    assert_eq!(r.read_buffer(), Some(vec![1, 2, 3, 4, 5]));

    // Concatenated RMC messages are all parsed.
    let mut combined = rmc::encode_rmc_request(PROTO_NOTIFICATION, 1, 1, &[]);
    combined.extend_from_slice(&rmc::encode_rmc_request(PROTO_TRACKING, 2, 1, &[]));
    let batch = rmc::parse_rmc_requests(&combined);
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0].protocol_id, PROTO_NOTIFICATION);
    assert_eq!(batch[1].protocol_id, PROTO_TRACKING);

    // UTF-8 truncation respects char boundaries (never splits a multi-byte char).
    let long_utf8 = "é".repeat(3000);
    let mut uw = DdlWriter::new();
    uw.write_string(&long_utf8);
    let uw_bytes = uw.into_bytes();
    let mut ur = DdlReader::new(&uw_bytes);
    let decoded = ur.read_string().expect("utf8 truncated string");
    assert!(decoded.len() < rmc::MAX_DDL_STRING);
    assert!(decoded.chars().all(|c| c == 'é'));

    let ok_bytes = rmc::encode_rmc_success(0x0123, 77, 9, &[0x42]);
    assert_eq!(
        rmc::parse_rmc_response(&ok_bytes),
        Some(RmcResponse::Ok {
            protocol_id: 0x0123,
            call_id: 77,
            method_id: 9,
            result: vec![0x42],
        })
    );
}

#[test]
fn quazal_udp_handshake_login_ticket_rotation_and_protocols() {
    let peer: SocketAddr = "127.0.0.1:45555".parse().unwrap();
    let peer2: SocketAddr = "127.0.0.1:45556".parse().unwrap();
    let mut ep = QuazalEndpoint::new(true, Ipv4Addr::LOCALHOST, 21036);

    // 1. SYN -> ACK
    let syn = PrudpPacket {
        version: PrudpVersion::V1,
        src: VPort {
            stream_type: STREAM_RV,
            port: 1,
        },
        dst: VPort {
            stream_type: STREAM_RV,
            port: 1,
        },
        pkt_type: TYPE_SYN,
        flags: FLAG_NEED_ACK,
        session_id: 1,
        signature: vec![0; 16],
        seq_id: 0,
        ..PrudpPacket::default()
    };
    let syn_replies = ep.handle_datagram(&syn.encode(0), peer);
    assert_eq!(syn_replies.len(), 1);
    let syn_ack = PrudpPacket::parse(&syn_replies[0]).expect("syn ack");
    assert_eq!(syn_ack.pkt_type, TYPE_SYN);
    assert_ne!(syn_ack.flags & prudp::FLAG_ACK, 0);
    assert_eq!(syn_ack.conn_sig.len(), 16);

    // Distinct per-peer PIDs (#10).
    let _ = ep.handle_datagram(&syn.encode(0), peer2);
    assert_ne!(ep.peer_pid(&peer), ep.peer_pid(&peer2));

    // 2. CONNECT -> ACK
    let conn = PrudpPacket {
        pkt_type: TYPE_CONNECT,
        seq_id: 1,
        ..syn.clone()
    };
    let conn_replies = ep.handle_datagram(&conn.encode(0), peer);
    assert_eq!(conn_replies.len(), 1);
    let conn_ack = PrudpPacket::parse(&conn_replies[0]).expect("conn ack");
    assert_eq!(conn_ack.conn_sig.len(), 16);

    // 3. TicketGranting::Login returns a structured ticket with a per-session RC4 key (#4).
    let mut login_rmc = rmc::encode_rmc_request(PROTO_TICKET_GRANTING, 1, 1, &[]);
    let mut c_out = Rc4::new(DEFAULT_RC4_KEY);
    let mut c_in = Rc4::new(DEFAULT_RC4_KEY);
    c_out.apply(&mut login_rmc);
    let login_pkt = PrudpPacket {
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK,
        seq_id: 2,
        payload: login_rmc,
        ..syn.clone()
    };
    let login_replies = ep.handle_datagram(&login_pkt.encode(0), peer);
    assert_eq!(login_replies.len(), 2);
    let mut resp_pkt = PrudpPacket::parse(&login_replies[1]).expect("login data");
    c_in.apply(&mut resp_pkt.payload);
    let RmcResponse::Ok {
        protocol_id,
        call_id,
        method_id,
        result,
    } = rmc::parse_rmc_response(&resp_pkt.payload).expect("login rmc ok")
    else {
        panic!("expected Ok login response");
    };
    assert_eq!(
        (protocol_id, call_id, method_id),
        (PROTO_TICKET_GRANTING, 1, 1)
    );
    let mut r = DdlReader::new(&result);
    assert_eq!(r.read_u32(), Some(RESULT_OK));
    let assigned_pid = r.read_u32().expect("assigned pid");
    let ticket = r.read_buffer().expect("ticket blob");
    let (ticket_pid, session_key) =
        super::quazal::decode_session_ticket(&ticket).expect("structured session ticket");
    assert_eq!(ticket_pid, assigned_pid);
    let station_url = r.read_string().expect("station url");
    assert!(station_url.contains("21036"));

    // 4. SecureConnection::Register with ticket rotates peer RC4 keys (#4).
    let mut reg_params = DdlWriter::new();
    reg_params.write_u32(1);
    reg_params.write_string("prudp:/address=127.0.0.1;port=45555");
    reg_params.write_buffer(&ticket);
    let reg_req = rmc::parse_rmc_request(&rmc::encode_rmc_request(
        PROTO_SECURE_CONNECTION,
        2,
        1,
        &reg_params.into_bytes(),
    ))
    .unwrap();
    let reg_resp = rmc::parse_rmc_response(&ep.dispatch_rmc(&reg_req, peer)).unwrap();
    assert!(matches!(reg_resp, RmcResponse::Ok { .. }));
    assert!(ep.peer_has_session_key(&peer));

    // Verify encrypted RMC with the new session key works on that peer.
    let mut friends_rmc = rmc::encode_rmc_request(PROTO_FRIENDS, 10, 1, &[]);
    let mut s_out = Rc4::new(&session_key);
    let mut s_in = Rc4::new(&session_key);
    s_out.apply(&mut friends_rmc);
    let friends_pkt = PrudpPacket {
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK,
        seq_id: 3,
        payload: friends_rmc,
        ..syn.clone()
    };
    let freplies = ep.handle_datagram(&friends_pkt.encode(0), peer);
    assert_eq!(freplies.len(), 2);
    let mut fresp = PrudpPacket::parse(&freplies[1]).expect("friends reply");
    s_in.apply(&mut fresp.payload);
    assert!(matches!(
        rmc::parse_rmc_response(&fresp.payload),
        Some(RmcResponse::Ok {
            protocol_id: PROTO_FRIENDS,
            call_id: 10,
            ..
        })
    ));

    // 5. GameSession::CreateSession with attributes + SearchSessions (#10).
    let mut create_params = DdlWriter::new();
    create_params.write_u32(7);
    create_params.write_u32(4);
    create_params.write_string("Coop Lobby");
    create_params.write_u32(1);
    create_params.write_string("map");
    create_params.write_string("arena01");
    let create_req = rmc::parse_rmc_request(&rmc::encode_rmc_request(
        PROTO_GAME_SESSION,
        3,
        1,
        &create_params.into_bytes(),
    ))
    .unwrap();
    let RmcResponse::Ok { result, .. } =
        rmc::parse_rmc_response(&ep.dispatch_rmc(&create_req, peer)).unwrap()
    else {
        panic!("expected CreateSession Ok");
    };
    let mut cr = DdlReader::new(&result);
    assert_eq!(cr.read_u32(), Some(7));
    let created_sid = cr.read_u32().expect("session id");
    let saved = super::quazal::find_session(created_sid).expect("created session");
    assert_eq!(saved.attrs.get("map").map(String::as_str), Some("arena01"));

    // Additional RMC protocols (#6).
    for proto in [
        PROTO_MATCHMAKING_EXT,
        PROTO_PRESENCE,
        PROTO_NOTIFICATION,
        PROTO_TRACKING,
        PROTO_STORAGE,
    ] {
        let req = rmc::parse_rmc_request(&rmc::encode_rmc_request(proto, 20, 1, &[])).unwrap();
        let resp = rmc::parse_rmc_response(&ep.dispatch_rmc(&req, peer)).unwrap();
        assert!(
            matches!(resp, RmcResponse::Ok { .. }),
            "proto 0x{proto:02x} should return Ok"
        );
    }

    // Clean up created session.
    let mut del_params = DdlWriter::new();
    del_params.write_u32(7);
    del_params.write_u32(created_sid);
    let del_req = rmc::parse_rmc_request(&rmc::encode_rmc_request(
        PROTO_GAME_SESSION,
        5,
        4,
        &del_params.into_bytes(),
    ))
    .unwrap();
    assert!(matches!(
        rmc::parse_rmc_response(&ep.dispatch_rmc(&del_req, peer)),
        Some(RmcResponse::Ok { .. })
    ));

    // 6. Privileges returns basic OnlinePlay only (no store/DLC grants).
    let priv_req =
        rmc::parse_rmc_request(&rmc::encode_rmc_request(PROTO_PRIVILEGES, 6, 1, &[])).unwrap();
    let RmcResponse::Ok { result, .. } =
        rmc::parse_rmc_response(&ep.dispatch_rmc(&priv_req, peer)).unwrap()
    else {
        panic!("expected Privileges Ok");
    };
    let mut pr = DdlReader::new(&result);
    assert_eq!(pr.read_u32(), Some(1));
    assert_eq!(pr.read_u32(), Some(1));
    assert_eq!(pr.read_string().as_deref(), Some("OnlinePlay"));
}

#[test]
fn quazal_fragmentation_reassembly_and_duplicate_seq_suppression() {
    let peer: SocketAddr = "127.0.0.1:47777".parse().unwrap();
    let mut ep = QuazalEndpoint::new(false, Ipv4Addr::LOCALHOST, 21036);

    let full = rmc::encode_rmc_request(PROTO_PRIVILEGES, 42, 1, &[]);
    let mid = full.len() / 2;
    let p1 = PrudpPacket {
        version: PrudpVersion::V1,
        src: VPort {
            stream_type: STREAM_RV_SEC,
            port: 1,
        },
        dst: VPort {
            stream_type: STREAM_RV_SEC,
            port: 1,
        },
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK,
        session_id: 1,
        signature: vec![0; 16],
        seq_id: 10,
        fragment_id: 1,
        payload: full[..mid].to_vec(),
        ..PrudpPacket::default()
    };
    let p2 = PrudpPacket {
        seq_id: 11,
        fragment_id: 0,
        payload: full[mid..].to_vec(),
        ..p1.clone()
    };
    let r1 = ep.handle_datagram(&p1.encode(0), peer);
    assert_eq!(r1.len(), 1, "first fragment only ACKs");
    let r2 = ep.handle_datagram(&p2.encode(0), peer);
    assert_eq!(r2.len(), 2, "final fragment triggers RMC reply");

    // Duplicate seq_id returns cached reply without re-dispatching.
    let r2_dup = ep.handle_datagram(&p2.encode(0), peer);
    assert_eq!(r2_dup, r2);

    // Outbound fragmentation helper.
    let chunks = prudp::fragment_payload(&vec![0xAA; 2500], 1200);
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].0, 1);
    assert_eq!(chunks[1].0, 2);
    assert_eq!(chunks[2].0, 0);
}

#[test]
fn quazal_v0_invalid_checksum_does_not_reset_or_overwrite() {
    let peer: SocketAddr = "127.0.0.1:46666".parse().unwrap();
    let mut ep = QuazalEndpoint::new(true, Ipv4Addr::LOCALHOST, 21036);
    let csum_key = 0x7Bu8;

    let syn = PrudpPacket {
        version: PrudpVersion::V0Nex,
        src: VPort {
            stream_type: STREAM_GAME,
            port: 1,
        },
        dst: VPort {
            stream_type: STREAM_GAME,
            port: 1,
        },
        pkt_type: TYPE_SYN,
        flags: FLAG_RELIABLE,
        session_id: 0,
        signature: vec![0; 4],
        seq_id: 0,
        conn_sig: vec![1, 2, 3, 4],
        ..PrudpPacket::default()
    };
    let syn_wire = syn.encode(csum_key);
    assert_eq!(ep.handle_datagram(&syn_wire, peer).len(), 1);
    let orig_pid = ep.peer_pid(&peer);

    // Stray SYN with wrong checksum key must be ignored (no PeerState reset).
    let bad_syn = ep.handle_datagram(&syn.encode(0x22), peer);
    assert!(bad_syn.is_empty());
    assert_eq!(ep.peer_pid(&peer), orig_pid);

    // Stray DATA with wrong checksum key must be ignored.
    let bad_data = PrudpPacket {
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK | FLAG_HAS_SIZE,
        seq_id: 2,
        conn_sig: Vec::new(),
        payload: rmc::encode_rmc_request(PROTO_PRIVILEGES, 9, 1, &[]),
        ..syn.clone()
    };
    assert!(ep.handle_datagram(&bad_data.encode(0x33), peer).is_empty());

    // Valid DATA with established key still succeeds.
    let good_replies = ep.handle_datagram(&bad_data.encode(csum_key), peer);
    assert_eq!(good_replies.len(), 2);
}

#[test]
fn ubisoft_services_rest_and_storm_udp_enforce_legal_boundaries() {
    let ip = Ipv4Addr::LOCALHOST;

    // OnlineConfigService returns SandboxUrl pointing to local Quazal Auth port.
    let (code, body) = storm::handle_http(
        &Request {
            method: "GET".into(),
            path: "/OnlineConfigService.svc/GetOnlineConfig?onlineConfigID=abc".into(),
            headers: vec![("Host".into(), "onlineconfigservice.ubi.com".into())],
            body: Vec::new(),
        },
        ip,
        21035,
        21037,
    );
    assert_eq!(code, 200);
    assert!(body.contains("prudp:/address=127.0.0.1;port=21035"));

    // /v1/applications/*/parameters and /configuration return richer JSON.
    let (code, params_body) = storm::handle_http(
        &Request {
            method: "GET".into(),
            path: "/v1/applications/abc/parameters".into(),
            headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
            body: Vec::new(),
        },
        ip,
        21035,
        21037,
    );
    assert_eq!(code, 200);
    assert!(params_body.contains("SandboxUrl"));
    let (code, cfg_body) = storm::handle_http(
        &Request {
            method: "GET".into(),
            path: "/v1/spaces/abc/configuration".into(),
            headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
            body: Vec::new(),
        },
        ip,
        21035,
        21037,
    );
    assert_eq!(code, 200);
    assert!(cfg_body.contains("websocketUrl"));

    // Store / commerce routes strictly return 403 Forbidden (#7).
    for store_path in [
        "/v1/store/catalog",
        "/v1/commerce/offers",
        "/v1/pricing/items",
        "/v1/credits/balance",
        "/v1/units/balance",
        "/v1/purchase/checkout",
        "/v2/wallet/balance",
        "/v1/subscriptions/active",
    ] {
        let (code, _) = storm::handle_http(
            &Request {
                method: "GET".into(),
                path: store_path.into(),
                headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
                body: Vec::new(),
            },
            ip,
            21035,
            21037,
        );
        assert_eq!(code, 403, "store path {store_path} must return 403");
    }

    // Entitlement / reward / unlock routes strictly return empty lists.
    for ent_path in [
        "/v1/profiles/me/entitlements",
        "/v1/profiles/me/inventory",
        "/v1/spaces/1/rewards",
        "/v1/profiles/me/unlocks",
        "/v1/profiles/me/club",
        "/v1/profiles/me/license",
        "/v1/profiles/me/actions",
    ] {
        let (code, body) = storm::handle_http(
            &Request {
                method: "GET".into(),
                path: ent_path.into(),
                headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
                body: Vec::new(),
            },
            ip,
            21035,
            21037,
        );
        assert_eq!(code, 200);
        let j = Json::parse(&body).expect("entitlement json");
        assert!(j.get("entitlements").as_arr().is_empty());
        assert!(j.get("items").as_arr().is_empty());
        assert!(j.get("rewards").as_arr().is_empty());
        assert!(j.get("unlocks").as_arr().is_empty());
    }

    // Tightened segment matching: `/v1/game/actions-status` or `/v1/leaderboard/rewarded` is not treated as entitlement.
    let (code, non_ent_body) = storm::handle_http(
        &Request {
            method: "GET".into(),
            path: "/v1/game/actions-status".into(),
            headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
            body: Vec::new(),
        },
        ip,
        21035,
        21037,
    );
    assert_eq!(code, 200);
    assert_eq!(non_ent_body, "{}");

    // Storm session CRUD with UUID lookup and targeted DELETE /players/<pid> (#9).
    let test_uuid = "11111111-2222-4333-8444-555555555555";
    let (code, created_body) = storm::handle_http(
        &Request {
            method: "POST".into(),
            path: "/v1/spaces/test-space/sessions".into(),
            headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
            body: format!(r#"{{"name":"Storm Test","maxPlayers":4,"sessionUuid":"{test_uuid}"}}"#)
                .into_bytes(),
        },
        ip,
        21035,
        21037,
    );
    assert_eq!(code, 201);
    let created = Json::parse(&created_body).expect("created session");
    let sid = created.get("sessionId").as_u64().expect("sessionId") as u32;
    assert_eq!(created.get("sessionUuid").as_str(), Some(test_uuid));

    // Fetch session by UUID.
    let (code, by_uuid_body) = storm::handle_http(
        &Request {
            method: "GET".into(),
            path: format!("/v1/spaces/test-space/sessions/{test_uuid}"),
            headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
            body: Vec::new(),
        },
        ip,
        21035,
        21037,
    );
    assert_eq!(code, 200);
    assert_eq!(
        Json::parse(&by_uuid_body)
            .unwrap()
            .get("sessionId")
            .as_u64(),
        Some(u64::from(sid))
    );

    // Add a second player, then DELETE only that player — session stays alive.
    let _ = super::quazal::join_session(sid, 9999);
    let (code, _) = storm::handle_http(
        &Request {
            method: "DELETE".into(),
            path: format!("/v1/spaces/test-space/sessions/{sid}/players/9999"),
            headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
            body: Vec::new(),
        },
        ip,
        21035,
        21037,
    );
    assert_eq!(code, 200);
    let still_alive = super::quazal::find_session(sid).expect("session must stay alive");
    assert!(!still_alive.participants.contains(&9999));

    // Delete full session.
    let (code, del_body) = storm::handle_http(
        &Request {
            method: "DELETE".into(),
            path: format!("/v1/spaces/test-space/sessions/{sid}/"),
            headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
            body: Vec::new(),
        },
        ip,
        21035,
        21037,
    );
    assert_eq!(code, 200);
    assert_eq!(del_body, "{}");

    // Storm UDP relay forwards P2P payload between two registered peers (#12).
    let a: SocketAddr = "127.0.0.1:48001".parse().unwrap();
    let b: SocketAddr = "127.0.0.1:48002".parse().unwrap();
    let _ = storm::handle_storm_udp_relay(b"NAT_PROBE", a);
    let _ = storm::handle_storm_udp_relay(b"NAT_PROBE", b);
    let p2p_payload = vec![0x42u8; 32];
    let sends = storm::handle_storm_udp_relay(&p2p_payload, a);
    assert!(
        sends
            .iter()
            .any(|(dst, data)| *dst == b && data == &p2p_payload),
        "expected P2P packet relayed from a to b"
    );

    // Storm UDP NAT/Echo loopback check.
    let port = storm::ensure_storm_udp(Ipv4Addr::LOCALHOST);
    assert_ne!(port, 0);
    let client = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client
        .send_to(b"NAT_PROBE", SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
        .unwrap();
    let mut buf = [0u8; 128];
    let (n, _) = client.recv_from(&mut buf).unwrap();
    let text = String::from_utf8_lossy(&buf[..n]);
    assert!(text.starts_with("udp:/address=127.0.0.1;port="), "{text}");
    assert!(super::quazal::secure_port() > 0);
}

#[test]
fn quazal_leave_session_and_member_status_honor_max_players() {
    let local = super::quazal::local_pid();
    let remote = local.wrapping_add(500);

    super::quazal::upsert_session_for_test(super::quazal::SessionRecord {
        session_id: 910_001,
        session_uuid: None,
        type_id: 1,
        host_pid: remote,
        host_url: "prudp:/address=127.0.0.1;port=21036".to_string(),
        name: "remote-hosted".to_string(),
        max_players: 4,
        participants: vec![remote, local],
        lobby_id: Some("ubisoft-test-lobby-1".to_string()),
        attrs: std::collections::HashMap::new(),
    });
    assert!(super::quazal::leave_session(910_001, local, false));
    assert!(super::quazal::find_session(910_001).is_none());

    super::quazal::upsert_session_for_test(super::quazal::SessionRecord {
        session_id: 910_002,
        session_uuid: None,
        type_id: 1,
        host_pid: local,
        host_url: "prudp:/address=127.0.0.1;port=21036".to_string(),
        name: "local-hosted".to_string(),
        max_players: 4,
        participants: vec![local, remote],
        lobby_id: Some("ubisoft-test-lobby-2".to_string()),
        attrs: std::collections::HashMap::new(),
    });
    assert!(super::quazal::leave_session(910_002, remote, false));
    let remaining = super::quazal::find_session(910_002).expect("host session should remain");
    assert_eq!(remaining.participants, vec![local]);
    assert!(super::quazal::leave_session(910_002, local, true));

    // max_players enforced on MemberStatus::Joined (#12).
    super::quazal::upsert_session_for_test(super::quazal::SessionRecord {
        session_id: 910_005,
        session_uuid: None,
        type_id: 1,
        host_pid: 3001,
        host_url: "prudp:/address=127.0.0.1;port=21036".to_string(),
        name: "capped-session".to_string(),
        max_players: 2,
        participants: vec![3001],
        lobby_id: Some("ubisoft-test-lobby-5".to_string()),
        attrs: std::collections::HashMap::new(),
    });
    super::quazal::apply_member_status_for_test(
        "ubisoft-test-lobby-5",
        3002,
        3001,
        peerparty_core::MemberStatus::Joined,
    );
    super::quazal::apply_member_status_for_test(
        "ubisoft-test-lobby-5",
        3003,
        3001,
        peerparty_core::MemberStatus::Joined,
    );
    let capped = super::quazal::find_session(910_005).expect("capped session exists");
    assert_eq!(capped.participants, vec![3001, 3002]);
    assert!(super::quazal::leave_session(910_005, 3001, true));
}
