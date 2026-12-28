use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};

use super::frame::{FireFrame, MsgType};
use super::is_host;
use super::qos;
use super::session::{self, COMP_AUTH, COMP_GAMEMANAGER, COMP_REDIRECTOR, COMP_UTIL};
use super::tdf::{
    TdfObjectId, TdfObjectType, TdfTag, TdfType, TdfValue, TdfWriter, decode_fields, decode_varint,
    encode_varint, find_field,
};
use crate::https::Request;

#[test]
fn tdf_tag_roundtrip() {
    for s in ["ADDR", "GID", "CONF", "QOSS", "VALU", "A", "EXIP"] {
        let tag = TdfTag::from_str_lossy(s);
        let packed = tag.encode();
        let unpacked = TdfTag::decode(packed);
        assert_eq!(unpacked.as_str(), s);
    }
}

#[test]
fn tdf_signed_varint_roundtrip() {
    for v in [
        0i64,
        1,
        -1,
        63,
        -63,
        64,
        -64,
        127,
        -127,
        128,
        -128,
        16384,
        -16384,
        i32::MAX as i64,
        i32::MIN as i64,
        0x001F_FFFF_FFFF_FFFF,
        -0x001F_FFFF_FFFF_FFFF,
        i64::MAX,
        i64::MIN,
    ] {
        let mut buf = Vec::new();
        encode_varint(&mut buf, v);
        let mut pos = 0;
        let got = decode_varint(&buf, &mut pos).expect("decode varint");
        assert_eq!(got, v, "value {v}");
        assert_eq!(pos, buf.len());
    }
}

#[test]
fn tdf_varint_rejects_10th_byte_overflow_and_continuation() {
    // Bytes 1..=9 with continuation bits set leave shift == 62 on the 10th byte.
    for tenth in [0x04u8, 0x7C, 0x80, 0x81, 0xFF] {
        let mut buf = vec![0x80u8; 9];
        buf.push(tenth);
        let mut pos = 0;
        assert_eq!(
            decode_varint(&buf, &mut pos),
            None,
            "expected None for 10th byte {tenth:#04x}"
        );
    }
    // 10th byte with only bit 0 set fits in positive i64 (2^62).
    let mut valid_pos = vec![0x80u8; 9];
    valid_pos.push(0x01);
    let mut pos = 0;
    assert_eq!(decode_varint(&valid_pos, &mut pos), Some(1i64 << 62));
    assert_eq!(pos, 10);
}

#[test]
fn tdf_all_wire_types_roundtrip() {
    let mut map = BTreeMap::new();
    map.insert("a".into(), "1".into());
    map.insert("b".into(), "2".into());

    let mut w = TdfWriter::new();
    w.int("NUM", -42);
    w.string("STR", "hello blaze");
    w.field("BLOB", &TdfValue::Blob(vec![1, 2, 3, 4]));
    w.field(
        "GRP",
        &TdfValue::Group(vec![(TdfTag::from_str_lossy("SUB"), TdfValue::VarInt(7))]),
    );
    w.field(
        "LST",
        &TdfValue::List {
            elem_type: TdfType::String,
            items: vec![TdfValue::String("x".into()), TdfValue::String("y".into())],
        },
    );
    w.field("MAP", &TdfValue::string_map(&map));
    w.field("UNI1", &TdfValue::union_valu(2, TdfValue::VarInt(99)));
    w.field("UNI2", &TdfValue::unset_union());
    w.field("VLST", &TdfValue::VarIntList(vec![10, -20, 30]));
    w.field(
        "OTYP",
        &TdfValue::ObjectType(TdfObjectType {
            component: 4,
            entity_type: 1,
        }),
    );
    w.field(
        "OID",
        &TdfValue::ObjectId(TdfObjectId {
            component: 0x7802,
            entity_type: 1,
            entity_id: 123456,
        }),
    );
    w.field("FLT", &TdfValue::Float(1.5));

    let bytes = w.into_bytes();
    let decoded = decode_fields(&bytes).expect("decode fields");
    assert_eq!(
        find_field(&decoded, "NUM").and_then(TdfValue::as_i64),
        Some(-42)
    );
    assert_eq!(
        find_field(&decoded, "STR").and_then(TdfValue::as_str),
        Some("hello blaze")
    );
    assert_eq!(
        find_field(&decoded, "MAP").map(TdfValue::as_string_map),
        Some(map)
    );
    assert_eq!(decoded.len(), 12);
}

#[test]
fn fire_frame_standard_and_jumbo_roundtrip() {
    let small = FireFrame {
        component: COMP_REDIRECTOR,
        command: 1,
        error: 0,
        msg_type: MsgType::Request,
        seq: 7,
        payload: vec![0xAA; 16],
    };
    let enc = small.encode();
    assert_eq!(enc.len(), 12 + 16);
    let (dec, consumed) = FireFrame::parse(&enc).expect("parse small");
    assert_eq!(consumed, enc.len());
    assert_eq!(dec, small);

    let big = FireFrame {
        component: COMP_GAMEMANAGER,
        command: 0x0014,
        error: 0,
        msg_type: MsgType::Notify,
        seq: 0,
        payload: vec![0x55; 70_000],
    };
    let enc_big = big.encode();
    assert_eq!(enc_big.len(), 14 + 70_000);
    let (dec_big, consumed_big) = FireFrame::parse(&enc_big).expect("parse jumbo");
    assert_eq!(consumed_big, enc_big.len());
    assert_eq!(dec_big, big);
}

#[test]
fn host_matching_allows_blaze_and_excludes_accounts() {
    for allowed in [
        "gosredirector.ea.com",
        "gosredirector.online.ea.com:42127",
        "gosca.ea.com",
        "title.gos.ea.com",
        "eu.blaze.ea.com",
        "us.blazefire.ea.com",
        "gsprodblapp-01.ea.com",
        "demangler.ea.com",
        "qos.gos.ea.com",
        "easo.qos.ea.com",
    ] {
        assert!(is_host(allowed), "expected Blaze host: {allowed}");
    }

    for excluded in [
        "accounts.ea.com",
        "signin.ea.com",
        "gateway.ea.com",
        "www.ea.com",
        "origin.com",
        "api.origin.com",
        "reports.tools.gos.ea.com",
        "example.com",
        "",
    ] {
        assert!(!is_host(excluded), "must NOT intercept: {excluded}");
    }
}

#[test]
fn dirty_sdk_qos_udp_latency_and_bandwidth_probes() {
    let peer = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 42), 54321));

    // Latency probe (probe_count = 1 < 2) -> 30-byte reply with echoed 20B + IP + port + 0
    let mut latency = vec![0u8; 20];
    latency[0..4].copy_from_slice(&0x1234_5678u32.to_be_bytes());
    latency[4..8].copy_from_slice(&1u32.to_be_bytes());
    let reply = qos::handle_udp_probe(&latency, peer).expect("latency reply");
    assert_eq!(reply.len(), 30);
    assert_eq!(&reply[..20], &latency[..]);
    assert_eq!(&reply[20..24], &[192, 168, 1, 42]);
    assert_eq!(&reply[24..26], &54321u16.to_be_bytes());
    assert_eq!(&reply[26..30], &[0, 0, 0, 0]);

    // Bandwidth probe (probe_count = 2 >= 2) -> plain echo
    let mut bw = vec![0x77u8; 64];
    bw[4..8].copy_from_slice(&2u32.to_be_bytes());
    let bw_reply = qos::handle_udp_probe(&bw, peer).expect("bw reply");
    assert_eq!(bw_reply, bw);

    // Undersized probe -> ignored
    assert!(qos::handle_udp_probe(&[0u8; 12], peer).is_none());
}

#[test]
fn dirty_sdk_http_endpoints() {
    let make_req = |path: &str| Request {
        method: "GET".into(),
        path: path.into(),
        headers: Vec::new(),
        body: Vec::new(),
    };
    let ip = Ipv4Addr::new(127, 80, 0, 1);

    assert_eq!(
        qos::handle_http(&make_req("/qos/qos?vers=1"), ip, 42128, 17502).status,
        200
    );
    assert_eq!(
        qos::handle_http(&make_req("/qos/firewall?vers=1"), ip, 42128, 17502).status,
        200
    );
    assert_eq!(
        qos::handle_http(&make_req("/qos/firetype?vers=1"), ip, 42128, 17502).status,
        200
    );
    assert_eq!(
        qos::handle_http(
            &make_req("/getPeerAddress?myIP=10.0.0.5&myPort=3659"),
            ip,
            42128,
            17502,
        )
        .status,
        200
    );
    let resp = qos::handle_http(&make_req("/bytevault/unlocks"), ip, 42128, 17502);
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body_str(), "{}");
}

#[test]
fn loopback_redirector_and_main_rpc_flow() {
    let redir_listener = TcpListener::bind("127.0.0.1:0").expect("bind redir");
    let redir_addr = redir_listener.local_addr().expect("redir addr");
    let main_listener = TcpListener::bind("127.0.0.1:0").expect("bind main");
    let main_addr = main_listener.local_addr().expect("main addr");

    let main_port = main_addr.port();
    let redir_handle = std::thread::spawn(move || {
        let (stream, _) = redir_listener.accept().expect("accept redir");
        session::serve_stream(stream, true, Ipv4Addr::LOCALHOST, main_port);
    });
    let main_handle = std::thread::spawn(move || {
        let (stream, _) = main_listener.accept().expect("accept main");
        session::serve_stream(stream, false, Ipv4Addr::LOCALHOST, main_port);
    });

    // 1. Redirector: getServerInstance
    {
        let mut s = TcpStream::connect(redir_addr).expect("connect redir");
        let req = FireFrame {
            component: COMP_REDIRECTOR,
            command: 0x0001,
            error: 0,
            msg_type: MsgType::Request,
            seq: 1,
            payload: Vec::new(),
        };
        req.write_to(&mut s).expect("write redir req");
        let resp = FireFrame::read_from(&mut s)
            .expect("read redir resp")
            .expect("frame");
        assert_eq!(resp.msg_type, MsgType::Response);
        assert_eq!(resp.seq, 1);
        let fields = decode_fields(&resp.payload).expect("decode redir");
        assert_eq!(
            find_field(&fields, "SECU").and_then(TdfValue::as_i64),
            Some(0)
        );
    }

    // 2. Main server: preAuth -> listUserEntitlements2 (empty!) -> createGame -> destroyGame
    {
        let mut s = TcpStream::connect(main_addr).expect("connect main");

        // preAuth
        FireFrame {
            component: COMP_UTIL,
            command: 0x0007,
            error: 0,
            msg_type: MsgType::Request,
            seq: 1,
            payload: Vec::new(),
        }
        .write_to(&mut s)
        .expect("write preAuth");
        let pre = FireFrame::read_from(&mut s)
            .expect("read preAuth")
            .expect("frame");
        let pre_fields = decode_fields(&pre.payload).expect("decode preAuth");
        assert!(find_field(&pre_fields, "QOSS").is_some());
        assert!(find_field(&pre_fields, "CONF").is_some());

        // listUserEntitlements2 MUST return empty NLST
        FireFrame {
            component: COMP_AUTH,
            command: 0x001D,
            error: 0,
            msg_type: MsgType::Request,
            seq: 2,
            payload: Vec::new(),
        }
        .write_to(&mut s)
        .expect("write entitlements");
        let ent = FireFrame::read_from(&mut s)
            .expect("read entitlements")
            .expect("frame");
        let ent_fields = decode_fields(&ent.payload).expect("decode entitlements");
        match find_field(&ent_fields, "NLST") {
            Some(TdfValue::List { items, .. }) => assert!(items.is_empty()),
            other => panic!("expected empty NLST list, got {other:?}"),
        }

        // createGame
        let mut cg = TdfWriter::new();
        cg.string("GNAM", "Test Match");
        FireFrame {
            component: COMP_GAMEMANAGER,
            command: 0x0001,
            error: 0,
            msg_type: MsgType::Request,
            seq: 3,
            payload: cg.into_bytes(),
        }
        .write_to(&mut s)
        .expect("write createGame");
        let cg_resp = FireFrame::read_from(&mut s)
            .expect("read createGame")
            .expect("frame");
        let cg_fields = decode_fields(&cg_resp.payload).expect("decode createGame");
        let gid = find_field(&cg_fields, "GID")
            .and_then(TdfValue::as_i64)
            .expect("GID");
        assert!(gid > 0);
        // Drain NotifyGameSetup + NotifyPlatformHostInitialized
        let n1 = FireFrame::read_from(&mut s).expect("n1").expect("frame");
        assert_eq!(n1.msg_type, MsgType::Notify);
        assert_eq!(n1.command, 0x0014);
        let n2 = FireFrame::read_from(&mut s).expect("n2").expect("frame");
        assert_eq!(n2.msg_type, MsgType::Notify);
        assert_eq!(n2.command, 0x0047);

        // destroyGame
        let mut dg = TdfWriter::new();
        dg.int("GID", gid);
        FireFrame {
            component: COMP_GAMEMANAGER,
            command: 0x0002,
            error: 0,
            msg_type: MsgType::Request,
            seq: 4,
            payload: dg.into_bytes(),
        }
        .write_to(&mut s)
        .expect("write destroyGame");
        let dg_resp = FireFrame::read_from(&mut s)
            .expect("read destroyGame")
            .expect("frame");
        assert_eq!(dg_resp.msg_type, MsgType::Response);
    }

    redir_handle.join().expect("redir join");
    main_handle.join().expect("main join");
}

#[test]
fn fire_frame_read_from_survives_mid_frame_timeouts() {
    use std::io::{self, Read};

    struct ChunkedReader {
        data: Vec<u8>,
        pos: usize,
        yield_timeout_next: bool,
    }

    impl Read for ChunkedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            if self.yield_timeout_next {
                self.yield_timeout_next = false;
                return Err(io::Error::new(io::ErrorKind::TimedOut, "poll timeout"));
            }
            self.yield_timeout_next = true;
            let n = buf.len().min(3).min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    // Idle boundary timeout (0 bytes read) must still surface TimedOut so serve_stream can poll.
    let mut idle_first = ChunkedReader {
        data: vec![0; 12],
        pos: 0,
        yield_timeout_next: true,
    };
    let err = FireFrame::read_from(&mut idle_first).expect_err("expected idle timeout");
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);

    // Mid-header and mid-payload timeouts must NOT drop bytes or corrupt framing.
    let frame = FireFrame {
        component: COMP_GAMEMANAGER,
        command: 0x0014,
        error: 0,
        msg_type: MsgType::Notify,
        seq: 42,
        payload: vec![0xAB; 64],
    };
    let mut r = ChunkedReader {
        data: frame.encode(),
        pos: 0,
        yield_timeout_next: false,
    };
    let decoded = FireFrame::read_from(&mut r)
        .expect("read frame across timeouts")
        .expect("some frame");
    assert_eq!(decoded, frame);
    assert!(FireFrame::read_from(&mut r).expect("clean eof").is_none());
}

#[test]
fn create_game_unique_ids_and_kick_other_preserves_game() {
    let make_req = |cmd: u16, seq: u16, payload: Vec<u8>| FireFrame {
        component: COMP_GAMEMANAGER,
        command: cmd,
        error: 0,
        msg_type: MsgType::Request,
        seq,
        payload,
    };

    // Two back-to-back createGame calls must produce distinct positive GIDs.
    let mut cg1 = TdfWriter::new();
    cg1.string("GNAM", "Match 1");
    let req1 = make_req(0x0001, 1, cg1.into_bytes());
    let f1 = decode_fields(&req1.payload).expect("f1");
    let (resp1, _) = session::dispatch_rpc(&req1, &f1, false, Ipv4Addr::LOCALHOST, 42128);
    let gid1 = find_field(&decode_fields(&resp1.payload).expect("r1"), "GID")
        .and_then(TdfValue::as_i64)
        .expect("gid1");

    let mut cg2 = TdfWriter::new();
    cg2.string("GNAM", "Match 2");
    let req2 = make_req(0x0001, 2, cg2.into_bytes());
    let f2 = decode_fields(&req2.payload).expect("f2");
    let (resp2, _) = session::dispatch_rpc(&req2, &f2, false, Ipv4Addr::LOCALHOST, 42128);
    let gid2 = find_field(&decode_fields(&resp2.payload).expect("r2"), "GID")
        .and_then(TdfValue::as_i64)
        .expect("gid2");
    assert_ne!(gid1, gid2, "consecutive createGame calls collided on GID");

    // Removing another player (PID != local_uid) must NOT remove the host's game.
    let mut kick = TdfWriter::new();
    kick.int("GID", gid1);
    kick.int("PID", 999_999_999);
    let kick_req = make_req(0x000B, 3, kick.into_bytes());
    let kick_fields = decode_fields(&kick_req.payload).expect("kick");
    let (_, kick_notifs) =
        session::dispatch_rpc(&kick_req, &kick_fields, false, Ipv4Addr::LOCALHOST, 42128);
    assert_eq!(kick_notifs.len(), 1);
    assert_eq!(kick_notifs[0].command, 0x0028);

    // Game 1 should still be present in snapshot.
    let snap_req = make_req(0x0064, 4, Vec::new());
    let (snap_resp, _) = session::dispatch_rpc(&snap_req, &[], false, Ipv4Addr::LOCALHOST, 42128);
    let snap_fields = decode_fields(&snap_resp.payload).expect("snap");
    let Some(TdfValue::List { items, .. }) = find_field(&snap_fields, "GDAT") else {
        panic!("expected GDAT list");
    };
    let gids: Vec<i64> = items
        .iter()
        .filter_map(|g| {
            g.as_group()
                .and_then(|fs| find_field(fs, "GID"))
                .and_then(TdfValue::as_i64)
        })
        .collect();
    assert!(
        gids.contains(&gid1),
        "kicking another player dropped host game"
    );

    // Clean up both games.
    for (seq, gid) in [(5, gid1), (6, gid2)] {
        let mut dg = TdfWriter::new();
        dg.int("GID", gid);
        let req = make_req(0x0002, seq, dg.into_bytes());
        let fields = decode_fields(&req.payload).expect("dg");
        let _ = session::dispatch_rpc(&req, &fields, false, Ipv4Addr::LOCALHOST, 42128);
    }
}

#[test]
fn demangler_rejects_malformed_query_params() {
    let req = Request {
        method: "GET".into(),
        path: "/getPeerAddress?myIP=1.2.3.4</address><evil/>&myPort=notaport".into(),
        headers: Vec::new(),
        body: Vec::new(),
    };
    let resp = qos::handle_http(&req, Ipv4Addr::new(127, 80, 0, 1), 42128, 17502);
    assert_eq!(resp.status, 200);
    let body = String::from_utf8_lossy(&resp.body);
    assert!(!body.contains("<evil/>"), "raw XML injected: {body}");
    assert!(!body.contains("notaport"), "malformed port echoed: {body}");
    assert!(qos::udp_port_or_default() > 0);
}

#[test]
fn blaze_hub_broadcast_shares_frame_across_large_session() {
    use std::sync::{Arc, mpsc};

    const CLIENTS: usize = 36;
    for payload_len in [4 * 1024usize, 64 * 1024usize] {
        let hub = session::BlazeHub::new();
        let mut rxs = Vec::with_capacity(CLIENTS);
        for id in 1..=(CLIENTS as u64) {
            let (tx, rx) = mpsc::sync_channel(128);
            hub.clients.lock().insert(id, tx);
            rxs.push(rx);
        }

        let payload: Vec<u8> = (0..payload_len)
            .map(|i| ((i * 31 + 7) & 0xFF) as u8)
            .collect();
        hub.broadcast(FireFrame::notify(COMP_GAMEMANAGER, 0x0014, payload.clone()));

        let first = rxs[0].try_recv().expect("client 0 frame");
        assert_eq!(first.component, COMP_GAMEMANAGER);
        assert_eq!(first.command, 0x0014);
        assert_eq!(first.msg_type, MsgType::Notify);
        assert_eq!(first.payload, payload);

        for (idx, rx) in rxs.iter().enumerate().skip(1) {
            let got = rx
                .try_recv()
                .unwrap_or_else(|e| panic!("client {idx} missing frame: {e}"));
            assert!(
                Arc::ptr_eq(&first, &got),
                "client {idx} received a cloned allocation instead of shared Arc"
            );
            assert_eq!(got.payload, payload);
        }
        assert_eq!(hub.clients.lock().len(), CLIENTS);
    }
}

#[test]
fn blaze_hub_broadcast_prunes_dropped_receivers() {
    use std::sync::{Arc, mpsc};

    let hub = session::BlazeHub::new();
    let mut alive = Vec::new();
    for id in 1..=8u64 {
        let (tx, rx) = mpsc::sync_channel(128);
        hub.clients.lock().insert(id, tx);
        if id.is_multiple_of(2) {
            alive.push((id, rx));
        } else {
            drop(rx);
        }
    }

    let payload = vec![0x5Au8; 4096];
    hub.broadcast(FireFrame::notify(COMP_GAMEMANAGER, 0x0015, payload.clone()));

    let remaining = hub.clients.lock();
    assert_eq!(remaining.len(), alive.len());
    for (id, _) in &alive {
        assert!(remaining.contains_key(id), "surviving client {id} pruned");
    }
    drop(remaining);

    let first = alive[0].1.try_recv().expect("first surviving client");
    assert_eq!(first.payload, payload);
    for (id, rx) in alive.iter().skip(1) {
        let got = rx
            .try_recv()
            .unwrap_or_else(|e| panic!("surviving client {id} missing frame: {e}"));
        assert!(Arc::ptr_eq(&first, &got));
        assert_eq!(got.payload, payload);
    }
}
