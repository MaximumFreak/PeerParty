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
    PROTO_GAME_SESSION, PROTO_PRIVILEGES, PROTO_SECURE_CONNECTION, PROTO_TICKET_GRANTING,
    QuazalEndpoint,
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
fn prudp_v0_classic_v0_nex_and_v1_round_trip() {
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
        conn_sig: Vec::new(),
        fragment_id: 0,
        payload: b"hello-classic".to_vec(),
    };
    let wire = classic.encode(0);
    let decoded = PrudpPacket::parse(&wire).expect("classic decode");
    assert_eq!(decoded.version, PrudpVersion::V0Classic);
    assert_eq!(decoded.src, classic.src);
    assert_eq!(decoded.dst, classic.dst);
    assert_eq!(decoded.seq_id, 42);
    assert_eq!(decoded.payload, b"hello-classic");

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
        fragment_id: 0,
        payload: Vec::new(),
    };
    let nex_wire = nex.encode(0);
    let nex_decoded = PrudpPacket::parse_nex(&nex_wire).expect("nex decode");
    assert_eq!(nex_decoded.version, PrudpVersion::V0Nex);
    assert_eq!(nex_decoded.pkt_type, TYPE_SYN);
    assert_eq!(nex_decoded.conn_sig, vec![9, 8, 7, 6]);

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
        signature: vec![0xAA; 16],
        seq_id: 7,
        conn_sig: vec![0xBB; 16],
        fragment_id: 0,
        payload: b"hello-v1".to_vec(),
    };
    let v1_wire = v1.encode(0);
    let v1_decoded = PrudpPacket::parse(&v1_wire).expect("v1 decode");
    assert_eq!(v1_decoded.version, PrudpVersion::V1);
    assert_eq!(v1_decoded.session_id, 99);
    assert_eq!(v1_decoded.conn_sig, vec![0xBB; 16]);
    assert_eq!(v1_decoded.payload, b"hello-v1");

    // Verify RC4 symmetry.
    let mut data = b"quazal-payload-test".to_vec();
    Rc4::new(DEFAULT_RC4_KEY).apply(&mut data);
    assert_ne!(&data, b"quazal-payload-test");
    Rc4::new(DEFAULT_RC4_KEY).apply(&mut data);
    assert_eq!(&data, b"quazal-payload-test");
}

#[test]
fn rmc_and_ddl_round_trip_including_extended_protocol() {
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
fn quazal_udp_handshake_login_session_and_privileges_flow() {
    let peer: SocketAddr = "127.0.0.1:45555".parse().unwrap();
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
        conn_sig: Vec::new(),
        fragment_id: 0,
        payload: Vec::new(),
    };
    let syn_replies = ep.handle_datagram(&syn.encode(0), peer);
    assert_eq!(syn_replies.len(), 1);
    let syn_ack = PrudpPacket::parse(&syn_replies[0]).expect("syn ack");
    assert_eq!(syn_ack.pkt_type, TYPE_SYN);
    assert_ne!(syn_ack.flags & prudp::FLAG_ACK, 0);
    assert_eq!(syn_ack.conn_sig.len(), 16);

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

    // 3. TicketGranting::Login (encrypted with default RC4 key)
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
    assert!(r.read_u32().unwrap_or(0) >= 1000);
    assert_eq!(
        r.read_buffer().as_deref(),
        Some(b"PP_QUAZAL_TICKET_V1".as_slice())
    );
    let station_url = r.read_string().expect("station url");
    assert!(station_url.contains("127.0.0.1") && station_url.contains("21036"));

    // 4. SecureConnection::Register
    let mut reg_params = DdlWriter::new();
    reg_params.write_u32(1);
    reg_params.write_string("prudp:/address=127.0.0.1;port=45555");
    let reg_req = rmc::parse_rmc_request(&rmc::encode_rmc_request(
        PROTO_SECURE_CONNECTION,
        2,
        1,
        &reg_params.into_bytes(),
    ))
    .unwrap();
    let reg_resp = rmc::parse_rmc_response(&ep.dispatch_rmc(&reg_req, peer)).unwrap();
    assert!(matches!(reg_resp, RmcResponse::Ok { .. }));

    // 5. GameSession::CreateSession + SearchSessions
    let mut create_params = DdlWriter::new();
    create_params.write_u32(7);
    create_params.write_u32(4);
    create_params.write_string("Coop Lobby");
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

    let mut search_params = DdlWriter::new();
    search_params.write_u32(7);
    let search_req = rmc::parse_rmc_request(&rmc::encode_rmc_request(
        PROTO_GAME_SESSION,
        4,
        7,
        &search_params.into_bytes(),
    ))
    .unwrap();
    let RmcResponse::Ok { result, .. } =
        rmc::parse_rmc_response(&ep.dispatch_rmc(&search_req, peer)).unwrap()
    else {
        panic!("expected SearchSessions Ok");
    };
    let mut sr = DdlReader::new(&result);
    let count = sr.read_u32().unwrap_or(0);
    assert!(count >= 1);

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

    // POST /v3/profiles/sessions returns local session JSON.
    let (code, body) = storm::handle_http(
        &Request {
            method: "POST".into(),
            path: "/v3/profiles/sessions".into(),
            headers: vec![
                ("Host".into(), "public-ubiservices.ubi.com".into()),
                ("Ubi-AppId".into(), "app-123".into()),
            ],
            body: Vec::new(),
        },
        ip,
        21035,
        21037,
    );
    assert_eq!(code, 200);
    let sess = Json::parse(&body).expect("session json");
    assert_eq!(sess.get("platformType").as_str(), Some("uplay"));
    assert_eq!(sess.get("spaceId").as_str(), Some("app-123"));
    assert!(sess.get("ticket").as_str().is_some_and(|t| !t.is_empty()));

    // Store / purchase routes strictly return 403 Forbidden.
    for store_path in [
        "/v1/store/catalog",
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

    // Storm session CRUD round-trip.
    let (code, created_body) = storm::handle_http(
        &Request {
            method: "POST".into(),
            path: "/v1/spaces/test-space/sessions".into(),
            headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
            body: br#"{"name":"Storm Test","maxPlayers":4}"#.to_vec(),
        },
        ip,
        21035,
        21037,
    );
    assert_eq!(code, 201);
    let created = Json::parse(&created_body).expect("created session");
    let sid = created.get("sessionId").as_u64().expect("sessionId");
    assert_eq!(created.get("name").as_str(), Some("Storm Test"));

    let (code, join_body) = storm::handle_http(
        &Request {
            method: "POST".into(),
            path: format!("/v1/spaces/test-space/sessions/{sid}/players"),
            headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
            body: Vec::new(),
        },
        ip,
        21035,
        21037,
    );
    assert_eq!(code, 200);
    let joined = Json::parse(&join_body).expect("joined session");
    assert_eq!(joined.get("sessionId").as_u64(), Some(sid));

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
fn quazal_v0_nex_nonzero_checksum_and_rc4_resilience() {
    let peer: SocketAddr = "127.0.0.1:46666".parse().unwrap();
    let mut ep = QuazalEndpoint::new(true, Ipv4Addr::LOCALHOST, 21036);
    let csum_key = 0x7Bu8;

    // V0 NEX SYN with non-zero checksum base is auto-detected by PrudpPacket::parse
    // and answered in V0 NEX framing with the same checksum base.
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
        fragment_id: 0,
        payload: Vec::new(),
    };
    let syn_wire = syn.encode(csum_key);
    let parsed_syn = PrudpPacket::parse(&syn_wire).expect("auto-detect v0 nex syn");
    assert_eq!(parsed_syn.version, PrudpVersion::V0Nex);
    assert_eq!(parsed_syn.infer_v0_checksum_key(&syn_wire), Some(csum_key));

    let syn_replies = ep.handle_datagram(&syn_wire, peer);
    assert_eq!(syn_replies.len(), 1);
    let syn_ack = PrudpPacket::parse_nex(&syn_replies[0]).expect("v0 nex syn ack");
    assert_eq!(syn_ack.version, PrudpVersion::V0Nex);
    assert_eq!(
        syn_ack.infer_v0_checksum_key(&syn_replies[0]),
        Some(csum_key)
    );

    // CONNECT without FLAG_HAS_SIZE stays V0 NEX via peer version hint.
    let conn = PrudpPacket {
        pkt_type: TYPE_CONNECT,
        flags: FLAG_RELIABLE,
        seq_id: 1,
        ..syn.clone()
    };
    let conn_replies = ep.handle_datagram(&conn.encode(csum_key), peer);
    assert_eq!(conn_replies.len(), 1);
    let conn_ack = PrudpPacket::parse_nex(&conn_replies[0]).expect("v0 nex conn ack");
    assert_eq!(
        conn_ack.infer_v0_checksum_key(&conn_replies[0]),
        Some(csum_key)
    );

    // A malformed / non-RMC DATA packet must NOT desynchronize rc4_in.
    let bad_data = PrudpPacket {
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK | FLAG_HAS_SIZE,
        seq_id: 2,
        conn_sig: Vec::new(),
        payload: vec![0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02],
        ..syn.clone()
    };
    let bad_replies = ep.handle_datagram(&bad_data.encode(csum_key), peer);
    assert_eq!(bad_replies.len(), 1);

    // Subsequent encrypted RMC request still decrypts cleanly and replies with csum_key.
    let mut priv_rmc = rmc::encode_rmc_request(PROTO_PRIVILEGES, 9, 1, &[]);
    let mut c_out = Rc4::new(DEFAULT_RC4_KEY);
    let mut c_in = Rc4::new(DEFAULT_RC4_KEY);
    c_out.apply(&mut priv_rmc);
    let good_data = PrudpPacket {
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK | FLAG_HAS_SIZE,
        seq_id: 3,
        conn_sig: Vec::new(),
        payload: priv_rmc,
        ..syn
    };
    let good_replies = ep.handle_datagram(&good_data.encode(csum_key), peer);
    assert_eq!(good_replies.len(), 2);
    let mut resp_pkt = PrudpPacket::parse_nex(&good_replies[1]).expect("v0 nex data reply");
    assert_eq!(
        resp_pkt.infer_v0_checksum_key(&good_replies[1]),
        Some(csum_key)
    );
    c_in.apply(&mut resp_pkt.payload);
    assert!(matches!(
        rmc::parse_rmc_response(&resp_pkt.payload),
        Some(RmcResponse::Ok {
            protocol_id: PROTO_PRIVILEGES,
            call_id: 9,
            method_id: 1,
            ..
        })
    ));
}

#[test]
fn quazal_leave_session_removes_local_non_host_and_keeps_host_on_remote_leave() {
    let local = super::quazal::local_pid();
    let remote = local.wrapping_add(500);

    super::quazal::upsert_session_for_test(super::quazal::SessionRecord {
        session_id: 910_001,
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
}

#[test]
fn quazal_member_status_removes_session_on_local_departure_or_empty() {
    super::quazal::upsert_session_for_test(super::quazal::SessionRecord {
        session_id: 910_003,
        type_id: 1,
        host_pid: 2001,
        host_url: "prudp:/address=127.0.0.1;port=21036".to_string(),
        name: "kicked-local".to_string(),
        max_players: 4,
        participants: vec![2001, 2002],
        lobby_id: Some("ubisoft-test-lobby-3".to_string()),
        attrs: std::collections::HashMap::new(),
    });
    super::quazal::apply_member_status_for_test(
        "ubisoft-test-lobby-3",
        2002,
        2002,
        peerparty_core::MemberStatus::Kicked,
    );
    assert!(super::quazal::find_session(910_003).is_none());

    super::quazal::upsert_session_for_test(super::quazal::SessionRecord {
        session_id: 910_004,
        type_id: 1,
        host_pid: 2001,
        host_url: "prudp:/address=127.0.0.1;port=21036".to_string(),
        name: "emptied-session".to_string(),
        max_players: 4,
        participants: vec![2001],
        lobby_id: Some("ubisoft-test-lobby-4".to_string()),
        attrs: std::collections::HashMap::new(),
    });
    super::quazal::apply_member_status_for_test(
        "ubisoft-test-lobby-4",
        2001,
        2002,
        peerparty_core::MemberStatus::Disconnected,
    );
    assert!(super::quazal::find_session(910_004).is_none());
}
