//! Regression tests from the post-merge review of PR #1080.

use std::net::{Ipv4Addr, SocketAddr};

use crate::https::Request;

use super::prudp::{
    DEFAULT_RC4_KEY, FLAG_NEED_ACK, FLAG_RELIABLE, PrudpPacket, PrudpVersion, Rc4, STREAM_RV_SEC,
    TYPE_DATA, TYPE_SYN, VPort,
};
use super::quazal::{PROTO_PRIVILEGES, PROTO_SECURE_CONNECTION, QuazalEndpoint};
use super::rmc::{self, DdlWriter, RmcResponse};
use super::storm;

#[test]
fn quazal_register_ticket_rotation_preserves_register_reply_cipher() {
    let peer: SocketAddr = "127.0.0.1:45601".parse().unwrap();
    let mut ep = QuazalEndpoint::new(false, Ipv4Addr::LOCALHOST, 21036);
    let session_key = [0x5Au8; 16];
    let ticket = super::quazal::encode_session_ticket(77_001, &session_key);

    let syn = PrudpPacket {
        version: PrudpVersion::V1,
        src: VPort {
            stream_type: STREAM_RV_SEC,
            port: 1,
        },
        dst: VPort {
            stream_type: STREAM_RV_SEC,
            port: 1,
        },
        pkt_type: TYPE_SYN,
        flags: FLAG_NEED_ACK,
        session_id: 1,
        signature: vec![0; 16],
        seq_id: 0,
        ..PrudpPacket::default()
    };
    assert_eq!(ep.handle_datagram(&syn.encode(0), peer).len(), 1);

    // Send Register with ticket over a DEFAULT_RC4_KEY-encrypted TYPE_DATA packet.
    let mut reg_params = DdlWriter::new();
    reg_params.write_u32(1);
    reg_params.write_string("prudp:/address=127.0.0.1;port=45601");
    reg_params.write_buffer(&ticket);
    let mut reg_rmc =
        rmc::encode_rmc_request(PROTO_SECURE_CONNECTION, 1, 1, &reg_params.into_bytes());
    let mut old_out = Rc4::new(DEFAULT_RC4_KEY);
    let mut old_in = Rc4::new(DEFAULT_RC4_KEY);
    old_out.apply(&mut reg_rmc);
    let reg_pkt = PrudpPacket {
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK,
        seq_id: 1,
        payload: reg_rmc,
        ..syn.clone()
    };
    let reg_replies = ep.handle_datagram(&reg_pkt.encode(0), peer);
    assert_eq!(reg_replies.len(), 2);
    let mut reg_reply = PrudpPacket::parse(&reg_replies[1]).expect("register reply");
    old_in.apply(&mut reg_reply.payload);
    assert!(matches!(
        rmc::parse_rmc_response(&reg_reply.payload),
        Some(RmcResponse::Ok {
            protocol_id: PROTO_SECURE_CONNECTION,
            call_id: 1,
            method_id: 1,
            ..
        })
    ));

    // Subsequent datagrams must use the rotated session key.
    let mut priv_rmc = rmc::encode_rmc_request(PROTO_PRIVILEGES, 2, 1, &[]);
    let mut new_out = Rc4::new(&session_key);
    let mut new_in = Rc4::new(&session_key);
    new_out.apply(&mut priv_rmc);
    let priv_pkt = PrudpPacket {
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK,
        seq_id: 2,
        payload: priv_rmc,
        ..syn
    };
    let priv_replies = ep.handle_datagram(&priv_pkt.encode(0), peer);
    assert_eq!(priv_replies.len(), 2);
    let mut priv_reply = PrudpPacket::parse(&priv_replies[1]).expect("priv reply");
    new_in.apply(&mut priv_reply.payload);
    assert!(matches!(
        rmc::parse_rmc_response(&priv_reply.payload),
        Some(RmcResponse::Ok {
            protocol_id: PROTO_PRIVILEGES,
            call_id: 2,
            ..
        })
    ));
}

#[test]
fn storm_unknown_session_uuid_returns_404_and_upsert_cleans_stale_uuid() {
    let ip = Ipv4Addr::LOCALHOST;
    let missing_uuid = "99999999-8888-4777-8666-555555555555";
    for method in ["POST", "PUT", "DELETE", "GET"] {
        let (code, _) = storm::handle_http(
            &Request {
                method: method.into(),
                path: format!("/v1/spaces/test-space/sessions/{missing_uuid}/players"),
                headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
                body: Vec::new(),
            },
            ip,
            21035,
            21037,
        );
        assert_eq!(code, 404, "{method} on unknown UUID must return 404");
    }

    // Overwriting a session with a new UUID removes the previous UUID index entry.
    let old_uuid = "AAAAAAAA-BBBB-4CCC-8DDD-111111111111";
    let new_uuid = "aaaaaaaa-bbbb-4ccc-8ddd-222222222222";
    super::quazal::upsert_session_for_test(super::quazal::SessionRecord {
        session_id: 910_010,
        session_uuid: Some(old_uuid.to_string()),
        type_id: 1,
        host_pid: 4001,
        host_url: "prudp:/address=127.0.0.1;port=21036".to_string(),
        name: "uuid-swap".to_string(),
        max_players: 4,
        participants: vec![4001],
        lobby_id: None,
        attrs: std::collections::HashMap::new(),
    });
    assert_eq!(super::quazal::resolve_session_uuid(old_uuid), Some(910_010));

    super::quazal::upsert_session_for_test(super::quazal::SessionRecord {
        session_id: 910_010,
        session_uuid: Some(new_uuid.to_string()),
        type_id: 1,
        host_pid: 4001,
        host_url: "prudp:/address=127.0.0.1;port=21036".to_string(),
        name: "uuid-swap".to_string(),
        max_players: 4,
        participants: vec![4001],
        lobby_id: None,
        attrs: std::collections::HashMap::new(),
    });
    assert_eq!(super::quazal::resolve_session_uuid(old_uuid), None);
    assert_eq!(super::quazal::resolve_session_uuid(new_uuid), Some(910_010));
    assert!(super::quazal::leave_session(910_010, 4001, true));
}

#[test]
fn quazal_frag_overflow_discards_trailing_final_fragment() {
    let peer: SocketAddr = "127.0.0.1:47799".parse().unwrap();
    let mut ep = QuazalEndpoint::new(false, Ipv4Addr::LOCALHOST, 21036);

    // Push intermediate chunks past MAX_RMC_SIZE.
    let big = vec![0x11u8; 15_000];
    let mut seq = 1u16;
    for _ in 0..5 {
        let p = PrudpPacket {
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
            seq_id: seq,
            fragment_id: 1,
            payload: big.clone(),
            ..PrudpPacket::default()
        };
        let r = ep.handle_datagram(&p.encode(0), peer);
        assert_eq!(r.len(), 1);
        seq += 1;
    }

    // Final fragment carrying a valid RMC request must still be dropped as part of the
    // overflowed message; only ACK is returned.
    let trailing = PrudpPacket {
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
        seq_id: seq,
        fragment_id: 0,
        payload: rmc::encode_rmc_request(PROTO_PRIVILEGES, 55, 1, &[]),
        ..PrudpPacket::default()
    };
    let trailing_r = ep.handle_datagram(&trailing.encode(0), peer);
    assert_eq!(
        trailing_r.len(),
        1,
        "overflowed final fragment must only ACK"
    );

    // Next normal message after the dropped overflow succeeds normally.
    let ok_pkt = PrudpPacket {
        seq_id: seq + 1,
        ..trailing
    };
    let ok_r = ep.handle_datagram(&ok_pkt.encode(0), peer);
    assert_eq!(ok_r.len(), 2, "subsequent message after overflow succeeds");
}

#[test]
fn schannel_service_is_registered_and_matches_wanted_hosts() {
    let entry = crate::hub::SCHANNEL
        .iter()
        .find(|s| s.name == "ubisoft")
        .expect("ubisoft SCHANNEL registered in hub::SCHANNEL");
    assert_eq!(entry.name, super::SCHANNEL.name);
    let wanted = super::wanted();
    assert_eq!((entry.active_or_wanted)(), wanted);
    assert_eq!((entry.is_active_host)("public-ubiservices.ubi.com"), wanted);
    assert!(!(entry.is_active_host)("www.example.com"));
    assert!(!(entry.is_active_host)("connect.ubisoft.com"));
    assert!(!(entry.is_active_host)("store.ubisoft.com"));
}
