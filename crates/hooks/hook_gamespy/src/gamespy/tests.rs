//! Unit and loopback tests for the GameSpy local LAN stand-in.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use crate::https::Request;

use super::crypto::{self, EnctypeX, KvBuilder};
use super::gp::{self, GpcmSession};
use super::ms;
use super::natneg::{
    NN_ADDRESS_CHECK, NN_ADDRESS_REPLY, NN_CONNECT, NN_INIT, NN_INITACK, NN_MAGIC, NN_PREINIT,
    NN_PREINIT_ACK, NN_REPORT, NN_REPORT_ACK, NatNegServer,
};
use super::qr::{
    self, QR2_AVAILABLE, QR2_CHALLENGE, QR2_CLIENT_MESSAGE, QR2_CLIENT_MESSAGE_ACK,
    QR2_CLIENT_REGISTERED, QR2_ECHO, QR2_ECHO_RESPONSE, QR2_HEARTBEAT, QR2_KEEPALIVE, QR2_MAGIC,
};
use super::{handle, is_host};

#[test]
fn host_matching_includes_gamespy_multiplayer_and_excludes_store_and_keys() {
    for h in [
        "gpcm.gamespy.com",
        "gpsp.gamespy.com",
        "gamestats.gamespy.com",
        "natneg1.gamespy.com",
        "natneg2.gamespy.com:27901",
        "testgame.available.gamespy.com",
        "testgame.master.gamespy.com",
        "testgame.ms3.gamespy.com",
        "testgame.sake.gamespy.com",
        "motd.gamespy.com",
        "master.gamespy.net",
    ] {
        assert!(is_host(h), "expected GameSpy host: {h}");
    }

    for h in [
        "",
        "gamespy.com",
        "www.gamespy.com",
        "gamespy.net",
        "www.gamespy.net",
        "gamespyid.com",
        "login.gamespyid.com",
        "fileplanet.com",
        "www.fileplanet.com",
        "key.gamespy.com",
        "test.key.gamespy.com",
        "cdkey.gamespy.com",
        "test.cdkey.gamespy.com",
        "store.gamespy.com",
        "test.store.gamespy.com",
        "shop.gamespy.com",
        "billing.gamespy.com",
        "account.gamespy.com",
        "accounts.gamespy.com",
        "login.gamespy.com",
        "telemetry.gamespy.com",
        "drm.gamespy.com",
        "test.drm.gamespy.com",
        "example.com",
    ] {
        assert!(!is_host(h), "expected excluded host: {h}");
    }
}

#[test]
fn md5_matches_rfc1321_vectors() {
    assert_eq!(crypto::md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
    assert_eq!(crypto::md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    assert_eq!(
        crypto::md5_hex(b"message digest"),
        "f96b697d7cb7938d525a2f31aaf161d0"
    );
}

#[test]
fn gs_password_and_enctypex_roundtrip() {
    let enc = crypto::encode_gs_password("secret123");
    assert_eq!(
        crypto::decode_gs_password(&enc).as_deref(),
        Some("secret123")
    );

    let key = b"TestKy";
    let validate = *b"12345678";
    let salt = *b"ABCDEFGH";
    let plain = b"hello gamespy master server list payload!";
    let mut buf = plain.to_vec();
    let mut enc_state = EnctypeX::init(key, &validate, &salt);
    enc_state.encrypt(&mut buf);
    assert_ne!(&buf[..], &plain[..]);

    let mut dec_state = EnctypeX::init(key, &validate, &salt);
    dec_state.decrypt(&mut buf);
    assert_eq!(&buf[..], &plain[..]);
}

#[test]
fn kv_extract_handles_multiple_frames_and_trailing_partial() {
    let mut b1 = KvBuilder::new();
    b1.pair("lc", "1").pair("challenge", "ABCDEFGHIJ");
    let mut b2 = KvBuilder::new();
    b2.flag("ka");
    let mut wire = b1.finish();
    wire.extend_from_slice(&b2.finish());
    wire.extend_from_slice(b"\\partial\\val");

    let (msgs, consumed) = crypto::extract_kv_messages(&wire);
    assert_eq!(msgs.len(), 2);
    assert_eq!(crypto::kv_get(&msgs[0], "challenge"), Some("ABCDEFGHIJ"));
    assert_eq!(msgs[1][0].0, "ka");
    assert_eq!(&wire[consumed..], b"\\partial\\val");
}

#[test]
fn qr2_available_heartbeat_keepalive_echo_and_shutdown() {
    let reg = qr::registry();
    let peer = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 27999));

    // AVAILABLE
    let avail_req = [QR2_AVAILABLE, 0, 0, 0, 0, b't', b'e', b's', b't', 0];
    let avail_res = reg.handle_datagram(&avail_req, peer);
    assert_eq!(avail_res.len(), 1);
    assert_eq!(
        &avail_res[0][..3],
        &[QR2_MAGIC[0], QR2_MAGIC[1], QR2_AVAILABLE]
    );
    assert_eq!(&avail_res[0][3..7], &[0, 0, 0, 0]);

    // HEARTBEAT
    let inst = [0x11, 0x22, 0x33, 0x44];
    let mut hb = vec![QR2_HEARTBEAT];
    hb.extend_from_slice(&inst);
    hb.extend_from_slice(b"gamename\0testgame_qr2\0hostname\0LAN Arena\0hostport\x007777\0mapname\0dm1\0numplayers\x002\0maxplayers\x008\0\0");
    let hb_res = reg.handle_datagram(&hb, peer);
    assert!(!hb_res.is_empty());
    assert!(hb_res.iter().any(|r| r.len() >= 7 && r[2] == QR2_CHALLENGE));
    assert!(
        hb_res
            .iter()
            .any(|r| r.len() == 7 && r[2] == QR2_CLIENT_REGISTERED && r[3..7] == inst)
    );

    let listed = reg.list_for_game("testgame_qr2");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].query_port, 7777);
    assert_eq!(listed[0].field_value("hostname"), Some("LAN Arena"));

    // KEEPALIVE
    let mut ka = vec![QR2_KEEPALIVE];
    ka.extend_from_slice(&inst);
    let ka_res = reg.handle_datagram(&ka, peer);
    assert_eq!(ka_res.len(), 1);
    assert_eq!(ka_res[0][2], QR2_KEEPALIVE);

    // ECHO
    let mut echo = vec![QR2_ECHO];
    echo.extend_from_slice(&inst);
    echo.extend_from_slice(b"ping");
    let echo_res = reg.handle_datagram(&echo, peer);
    assert_eq!(echo_res.len(), 1);
    assert_eq!(echo_res[0][2], QR2_ECHO_RESPONSE);
    assert_eq!(&echo_res[0][7..], b"ping");

    // CLIENT_MESSAGE
    let mut cm = vec![QR2_CLIENT_MESSAGE];
    cm.extend_from_slice(&inst);
    cm.extend_from_slice(&[1, 2, 3, 4]);
    cm.extend_from_slice(b"hello");
    let cm_res = reg.handle_datagram(&cm, peer);
    assert_eq!(cm_res.len(), 1);
    assert_eq!(cm_res[0][2], QR2_CLIENT_MESSAGE_ACK);

    // SHUTDOWN (statechanged=2)
    let mut bye = vec![QR2_HEARTBEAT];
    bye.extend_from_slice(&inst);
    bye.extend_from_slice(b"gamename\0testgame_qr2\0statechanged\x002\0\0");
    let _ = reg.handle_datagram(&bye, peer);
    assert!(reg.list_for_game("testgame_qr2").is_empty());
}

#[test]
fn qr1_heartbeat_registers_and_removes_server() {
    let reg = qr::registry();
    let peer = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 51), 28001));
    let res = reg.handle_datagram(
        b"\\heartbeat\\28001\\gamename\\testgame_qr1\\hostname\\Classic\\final\\",
        peer,
    );
    assert_eq!(res.len(), 1);
    assert!(String::from_utf8_lossy(&res[0]).contains("\\heartbeatresult\\0\\final\\"));
    assert_eq!(reg.list_for_game("testgame_qr1").len(), 1);

    let _ = reg.handle_datagram(
        b"\\heartbeat\\28001\\gamename\\testgame_qr1\\statechanged\\2\\final\\",
        peer,
    );
    assert!(reg.list_for_game("testgame_qr1").is_empty());
}

#[test]
fn master_server_v2_request_parse_and_list_encode() {
    let mut body = Vec::new();
    body.push(1); // list_version
    body.push(0); // encoding_version = plaintext
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(b"testgame_ms\0");
    body.extend_from_slice(b"testgame_ms\0");
    body.extend_from_slice(b"12345678");
    body.extend_from_slice(b"\0"); // filter
    body.extend_from_slice(b"\\hostname\\mapname\0");
    body.extend_from_slice(&0u32.to_be_bytes());

    let req = ms::parse_v2_request(&body).expect("parse v2 request");
    assert_eq!(req.gamename, "testgame_ms");
    assert_eq!(req.fields, vec!["hostname", "mapname"]);

    let mut keys = HashMap::new();
    keys.insert("hostname".into(), "Coop Server".into());
    keys.insert("mapname".into(), "arena01".into());
    let srv = qr::GameServer {
        gamename: "testgame_ms".into(),
        public_ip: Ipv4Addr::new(10, 0, 0, 5),
        query_port: 7778,
        local_ip: None,
        local_port: None,
        keys,
        updated: std::time::Instant::now(),
        lobby_id: None,
    };

    let list =
        ms::encode_v2_server_list(Ipv4Addr::LOCALHOST, &req.fields, std::slice::from_ref(&srv));
    assert_eq!(&list[0..4], &[127, 0, 0, 1]);
    // Header: ip(4) + default_port(2) + field_count(1) + 2 fields ("\0hostname\0" 10 + "\0mapname\0" 9) + popular_count(1) = 27.
    let entry_off = 4 + 2 + 1 + (1 + "hostname".len() + 1) + (1 + "mapname".len() + 1) + 1;
    // Expect NONSTANDARD_PORT (0x10) | HAS_KEYS (0x40) = 0x50.
    assert_eq!(list[entry_off], 0x50);
    assert_eq!(&list[list.len() - 5..], &[0x00, 0xFF, 0xFF, 0xFF, 0xFF]);
    assert!(list.windows(11).any(|w| w == b"Coop Server"));

    // Verify private IP flag (0x02) + nonstandard private port flag (0x20) + enctypex header.
    let mut priv_srv = srv.clone();
    priv_srv.local_ip = Some(Ipv4Addr::new(192, 168, 1, 5));
    priv_srv.local_port = Some(7779);
    let priv_list = ms::encode_v2_server_list(Ipv4Addr::LOCALHOST, &req.fields, &[priv_srv]);
    assert_eq!(priv_list[entry_off], 0x72); // 0x10 | 0x02 | 0x20 | 0x40
    assert_eq!(&priv_list[entry_off + 7..entry_off + 11], &[192, 168, 1, 5]);
    assert_eq!(
        u16::from_be_bytes([priv_list[entry_off + 11], priv_list[entry_off + 12]]),
        7779
    );

    let mut enc_req = req.clone();
    enc_req.encoding_version = 3;
    let wrapped = ms::wrap_v2_response(&enc_req, &list, b"TestKy");
    let pad_len = usize::from(wrapped[0] ^ 0xEC);
    assert_eq!(pad_len, 0);
    let salt_len = usize::from(wrapped[1 + pad_len] ^ 0xEA);
    assert_eq!(salt_len, 8);
    let salt = &wrapped[2 + pad_len..2 + pad_len + salt_len];
    let mut dec = wrapped[2 + pad_len + salt_len..].to_vec();
    let mut dec_state = EnctypeX::init(b"TestKy", &enc_req.validate, salt);
    dec_state.decrypt(&mut dec);
    assert_eq!(dec, list);

    let v1_cmp = ms::encode_v1_server_list(true, &[srv]);
    assert_eq!(&v1_cmp[..4], &[10, 0, 0, 5]);
    assert_eq!(u16::from_be_bytes([v1_cmp[4], v1_cmp[5]]), 7778);
    assert_eq!(&v1_cmp[6..], b"\\final\\");
}

#[test]
fn gpcm_gpsp_and_gstats_flows_succeed() {
    let mut sess = GpcmSession::new();
    let greet = sess.greeting();
    let (greet_msgs, _) = crypto::extract_kv_messages(&greet);
    assert_eq!(crypto::kv_get(&greet_msgs[0], "lc"), Some("1"));
    let server_chal = crypto::kv_get(&greet_msgs[0], "challenge")
        .expect("server challenge")
        .to_string();

    // Register via \newuser\ with passwordenc so \login\ produces an exact matching proof.
    let enc_pw = crypto::encode_gs_password("hunter2");
    let newuser_raw = format!(
        "\\newuser\\\\uniquenick\\LanHero\\email\\hero@lan\\passwordenc\\{enc_pw}\\id\\1\\final\\"
    );
    let (nu_msgs, _) = crypto::extract_kv_messages(newuser_raw.as_bytes());
    let (nu_replies, close) = sess.handle_message(&nu_msgs[0]);
    assert!(!close);
    let (nu_res, _) = crypto::extract_kv_messages(&nu_replies[0]);
    assert_eq!(nu_res[0][0].0, "nur");

    let login_raw =
        b"\\login\\\\uniquenick\\LanHero\\challenge\\CLIENTCHAL123456\\response\\00\\id\\2\\final\\";
    let (login_msgs, _) = crypto::extract_kv_messages(login_raw);
    let (login_replies, close) = sess.handle_message(&login_msgs[0]);
    assert!(!close);
    let lc2_bytes = login_replies
        .iter()
        .find(|r| String::from_utf8_lossy(r).contains("\\lc\\2\\"))
        .expect("lc=2 reply");
    let (lc2_msgs, _) = crypto::extract_kv_messages(lc2_bytes);
    let expected_proof = crypto::gpcm_proof("hunter2", "LanHero", &server_chal, "CLIENTCHAL123456");
    assert_eq!(
        crypto::kv_get(&lc2_msgs[0], "proof"),
        Some(expected_proof.as_str())
    );
    assert_eq!(crypto::kv_get(&lc2_msgs[0], "uniquenick"), Some("LanHero"));

    // GPSP search finds the registered profile without duplicate \more\ keys.
    let (s_msgs, _) = crypto::extract_kv_messages(b"\\search\\\\uniquenick\\LanHero\\final\\");
    let s_reply = gp::handle_gpsp_message(&s_msgs[0]);
    let s_text = String::from_utf8_lossy(&s_reply);
    assert!(s_text.contains("LanHero"));
    assert!(s_text.contains("\\bsrdone\\\\more\\0\\final\\"));
    assert!(!s_text.contains("\\more\\\\more\\"));

    // GStats setpd / getpd roundtrip.
    let (set_msgs, _) =
        crypto::extract_kv_messages(b"\\setpd\\\\pid\\10001\\lid\\0\\data\\score=42\\final\\");
    let set_res = gp::handle_gstats_message(&set_msgs[0], 999);
    assert!(String::from_utf8_lossy(&set_res).contains("\\setpdr\\1\\"));

    let (get_msgs, _) = crypto::extract_kv_messages(b"\\getpd\\\\pid\\10001\\lid\\0\\final\\");
    let get_res = gp::handle_gstats_message(&get_msgs[0], 999);
    assert!(String::from_utf8_lossy(&get_res).contains("score=42"));
}

#[test]
fn natneg_pairs_two_peers_and_answers_probes() {
    let srv = NatNegServer::new();
    let peer_a = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 10), 40001));
    let peer_b = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 40002));
    let cookie: u32 = 0xCAFE_BABE;

    // PREINIT
    let mut pre = Vec::new();
    pre.extend_from_slice(&NN_MAGIC);
    pre.push(4);
    pre.push(NN_PREINIT);
    pre.extend_from_slice(&cookie.to_be_bytes());
    pre.push(0);
    let pre_res = srv.handle_datagram(&pre, peer_a);
    assert_eq!(pre_res.len(), 1);
    assert_eq!(pre_res[0].1[7], NN_PREINIT_ACK);

    // INIT from peer A (index 0)
    let mut init_a = Vec::new();
    init_a.extend_from_slice(&NN_MAGIC);
    init_a.push(3);
    init_a.push(NN_INIT);
    init_a.extend_from_slice(&cookie.to_be_bytes());
    init_a.push(0); // port_type
    init_a.push(0); // client_index 0
    init_a.push(0); // use_gameport
    init_a.extend_from_slice(&[192, 168, 1, 10]);
    init_a.extend_from_slice(&40001u16.to_be_bytes());
    let res_a = srv.handle_datagram(&init_a, peer_a);
    assert_eq!(res_a.len(), 1);
    assert_eq!(res_a[0].1[7], NN_INITACK);

    // INIT from peer B (index 1) -> INITACK + CONNECT to both A and B
    let mut init_b = Vec::new();
    init_b.extend_from_slice(&NN_MAGIC);
    init_b.push(3);
    init_b.push(NN_INIT);
    init_b.extend_from_slice(&cookie.to_be_bytes());
    init_b.push(0);
    init_b.push(1); // client_index 1
    init_b.push(0);
    init_b.extend_from_slice(&[192, 168, 1, 20]);
    init_b.extend_from_slice(&40002u16.to_be_bytes());
    let res_b = srv.handle_datagram(&init_b, peer_b);
    assert_eq!(res_b.len(), 3);
    assert_eq!(res_b[0].1[7], NN_INITACK);
    assert_eq!(res_b[1].0, peer_a);
    assert_eq!(res_b[1].1[7], NN_CONNECT);
    assert_eq!(&res_b[1].1[12..16], &[192, 168, 1, 20]);
    assert_eq!(res_b[2].0, peer_b);
    assert_eq!(res_b[2].1[7], NN_CONNECT);
    assert_eq!(&res_b[2].1[12..16], &[192, 168, 1, 10]);

    // ADDRESS_CHECK & REPORT
    let mut addr_chk = Vec::new();
    addr_chk.extend_from_slice(&NN_MAGIC);
    addr_chk.push(3);
    addr_chk.push(NN_ADDRESS_CHECK);
    addr_chk.extend_from_slice(&cookie.to_be_bytes());
    addr_chk.push(2); // port_type
    addr_chk.push(1); // client_index
    let addr_res = srv.handle_datagram(&addr_chk, peer_a);
    assert_eq!(addr_res.len(), 1);
    assert_eq!(addr_res[0].1.len(), 21);
    assert_eq!(addr_res[0].1[7], NN_ADDRESS_REPLY);
    assert_eq!(addr_res[0].1[12], 2);
    assert_eq!(addr_res[0].1[13], 1);
    assert_eq!(addr_res[0].1[14], 0);
    assert_eq!(&addr_res[0].1[15..19], &[192, 168, 1, 10]);
    assert_eq!(
        u16::from_be_bytes([addr_res[0].1[19], addr_res[0].1[20]]),
        40001
    );

    let mut rep = Vec::new();
    rep.extend_from_slice(&NN_MAGIC);
    rep.push(3);
    rep.push(NN_REPORT);
    rep.extend_from_slice(&cookie.to_be_bytes());
    rep.push(0);
    rep.push(0);
    let rep_res = srv.handle_datagram(&rep, peer_a);
    assert_eq!(rep_res.len(), 1);
    assert_eq!(rep_res[0].1[7], NN_REPORT_ACK);
}

#[test]
fn http_guards_store_and_entitlements_and_answers_sake() {
    let mk = |path: &str, body: &[u8]| Request {
        method: "POST".into(),
        path: path.into(),
        headers: vec![("Host".into(), "testgame.sake.gamespy.com".into())],
        body: body.to_vec(),
    };

    assert_eq!(handle(&mk("/store/buy", b"")).0, 403);
    assert_eq!(handle(&mk("/cdkey/verify", b"")).0, 403);
    assert_eq!(
        handle(&mk("/entitlements", b"")),
        (200, r#"{"items":[]}"#.into())
    );
    assert_eq!(
        handle(&mk("/dlc/list", b"")),
        (200, r#"{"items":[]}"#.into())
    );

    // Percent-encoding, double-encoding, dot-segment, backslash, and slash-collapse bypasses.
    for store_bypass in [
        "/%73tore/buy",
        "/%2573tore/buy",
        "/motd/../store/buy",
        "/motd/%2e%2e/store/buy",
        "/motd/%252e%252e/store/buy",
        r"\store\buy",
        r"/motd\..\cdkey\verify",
        "//store///buy",
        "/./store/buy",
        "/store;v=1/buy",
        "/store/../motd",
        "/store%00/buy",
    ] {
        assert_eq!(
            handle(&mk(store_bypass, b"")).0,
            403,
            "expected 403 for store bypass: {store_bypass}"
        );
    }

    for ent_bypass in [
        "/%65ntitlements",
        "/%2565ntitlements",
        "/motd/../entitlements",
        "/motd/%2e%2e/%65ntitlements",
        r"\entitlements",
        "//entitlements///list",
        "/./entitlements",
        "/entitlements;v=1",
        "/%64lc/list",
    ] {
        assert_eq!(
            handle(&mk(ent_bypass, b"")),
            (200, r#"{"items":[]}"#.into()),
            "expected empty entitlement list for bypass: {ent_bypass}"
        );
    }

    let (code, body) = handle(&mk(
        "/SakeStorageServer/StorageServer.asmx",
        b"<GetMyRecords/>",
    ));
    assert_eq!(code, 200);
    assert!(body.contains("GetMyRecordsResponse"));
    assert!(body.contains("<responseCode>Success</responseCode>"));
}

#[test]
fn gp_format_buddy_list_handles_empty_single_and_multiple() {
    assert_eq!(gp::format_buddy_list(&[]), "");
    assert_eq!(gp::format_buddy_list(&[42]), "42");
    assert_eq!(
        gp::format_buddy_list(&[1, 1000, u32::MAX]),
        "1,1000,4294967295"
    );
}

#[test]
fn master_server_v2_truncates_embedded_nul_in_field_values() {
    let mut keys = HashMap::new();
    keys.insert("hostname".into(), "Good\0Evil".into());
    keys.insert("mapname".into(), "arena01".into());
    let srv = qr::GameServer {
        gamename: "testgame_nul".into(),
        public_ip: Ipv4Addr::new(10, 0, 0, 9),
        query_port: 7780,
        local_ip: None,
        local_port: None,
        keys,
        updated: std::time::Instant::now(),
        lobby_id: None,
    };
    let fields = vec!["hostname".to_string(), "mapname".to_string()];
    let list = ms::encode_v2_server_list(Ipv4Addr::LOCALHOST, &fields, &[srv]);
    // Header: ip(4) + default_port(2) + field_count(1) + "\0hostname\0"(10) + "\0mapname\0"(9) + popular_count(1) = 27.
    // Entry: flags(1) + ip(4) + port(2) = 7. Inline fields start at offset 34.
    let expected = b"\xFFGood\0\xFFarena01\0\x00\xFF\xFF\xFF\xFF";
    assert_eq!(&list[34..], expected);
}
