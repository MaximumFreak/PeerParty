use std::io::Cursor;
use std::time::Duration;

use peerparty_core::PeerId;

use crate::https::Request;
use crate::util::json::Json;
use crate::util::ws::{OP_CLOSE, OP_PING, OP_PONG, frame, parse_frame};

use super::sdk_config::{
    account_id_of, cert_names, is_host, is_notification_ws_host, peer_from_account_id,
    read_access_token, read_client_api_key,
};
use super::{handle, ws};

fn make_req(method: &str, host: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Request {
    let mut hdrs = vec![("Host".to_string(), host.to_string())];
    for &(k, v) in headers {
        hdrs.push((k.to_string(), v.to_string()));
    }
    Request {
        method: method.to_string(),
        path: path.to_string(),
        headers: hdrs,
        body: body.as_bytes().to_vec(),
    }
}

#[test]
fn matches_bethesda_hosts_and_san_coverage() {
    for h in [
        "bethesda.net",
        "api.bethesda.net",
        "cert-api.bethesda.net:443",
        "titlestorage.bethesda.net",
        "prod-notification-websocket.bethesda.net",
        "cert-notification-websocket.bethesda.net:443",
        "API.BETHESDA.NET.",
    ] {
        assert!(is_host(h), "expected match for {h}");
    }
    assert!(!is_host("notbethesda.net"));
    assert!(!is_host("example.com"));

    assert!(is_notification_ws_host(
        "prod-notification-websocket.bethesda.net"
    ));
    assert!(is_notification_ws_host(
        "cert-notification-websocket.bethesda.net:443"
    ));
    assert!(!is_notification_ws_host("api.bethesda.net"));

    let sans = cert_names();
    assert!(sans.contains(&"*.bethesda.net"));
    assert!(sans.contains(&"api.bethesda.net"));
    assert!(sans.contains(&"cert-api.bethesda.net"));
    assert!(sans.contains(&"titlestorage.bethesda.net"));
    assert!(sans.contains(&"prod-notification-websocket.bethesda.net"));
    assert!(sans.contains(&"cert-notification-websocket.bethesda.net"));
}

#[test]
fn roundtrips_deterministic_local_account_id() {
    let peer = PeerId([
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        0x00,
    ]);
    let id = account_id_of(peer);
    assert_eq!(id.len(), 32);
    assert_eq!(peer_from_account_id(&id), Some(peer));
    assert_eq!(peer_from_account_id("bad"), None);
}

#[test]
fn handles_auth_account_and_header_detection() {
    for path in [
        "/login/anonymous",
        "/login/token-login",
        "/cdp-user/auth",
        "/accounts/me",
        "/accounts/login",
        "/accounts/external_login",
        "/accounts/link",
        "/accounts/retrieve_external_account",
        "/game-account/login",
        "/game-account/external-login",
        "/game-account/game-code-login",
        "/game-account/link",
        "/game-account/link/resolve",
        "/game-account/external-link",
        "/game-account/external-link/resolve",
    ] {
        let req = make_req(
            "POST",
            "api.bethesda.net",
            path,
            &[
                ("X-Access-Token", "secret-token"),
                ("X-Client-API-key", "secret-key"),
            ],
            "{}",
        );
        assert_eq!(read_access_token(&req), Some("secret-token"));
        assert_eq!(read_client_api_key(&req), Some("secret-key"));
        let resp = handle(&req);
        assert_eq!(resp.status, 200, "path={path}");
        let parsed = Json::parse(resp.body_str()).expect("json body");
        assert!(parsed.get_str("account_id").is_some() || parsed.get_str("id").is_some());
    }
}

#[test]
fn handles_legal_documents_presence_friends_and_auxiliary() {
    let req_docs = handle(&make_req(
        "GET",
        "api.bethesda.net",
        "/legal_documents/required",
        &[],
        "",
    ));
    assert_eq!(req_docs.status, 200);
    let docs_json = Json::parse(req_docs.body_str()).expect("json");
    assert!(docs_json.get("documents").as_arr().is_empty());

    let accept_docs = handle(&make_req(
        "POST",
        "api.bethesda.net",
        "/legal_documents/accept",
        &[],
        "{}",
    ));
    assert_eq!(accept_docs.status, 200);

    for path in [
        "/presence/v1/presence",
        "/presence/v1/presence/appear-offline",
        "/presence/v1/presence/do-not-disturb",
        "/social/v3/friends",
        "/social/v3/friends/profiles/list",
        "/social/v3/friends/refresh",
        "/social/v3/friends/requests",
        "/social/v3/friends/requests/sent",
        "/social/v3/friends/search",
        "/social/v3/friends/unfriend",
        "/gsp/v1/profiles",
        "/gsp/v1/profiles/data_attachments/types",
        "/gsp/v1/leaderboards",
        "/gsp/v1/clans/types",
        "/nat-traversal/v1/credential",
        "/titlestorage/v1/products/my-product/platforms",
        "/cms/v2/message",
        "/starcore/status",
        "/log/v3/collect_logdata",
    ] {
        let resp = handle(&make_req("POST", "api.bethesda.net", path, &[], "{}"));
        assert_eq!(resp.status, 200, "path={path}");
        assert!(Json::parse(resp.body_str()).is_some(), "path={path}");
    }

    let platforms = handle(&make_req(
        "GET",
        "titlestorage.bethesda.net",
        "/titlestorage/v1/products/my-product/platforms",
        &[],
        "",
    ));
    assert_eq!(platforms.status, 200);
    let platforms_json = Json::parse(platforms.body_str()).expect("platforms json");
    assert!(platforms_json.get("platforms").as_arr().is_empty());

    let slots = handle(&make_req(
        "GET",
        "titlestorage.bethesda.net",
        "/titlestorage/v1/products/my-product/platforms/STEAM/slots/1",
        &[],
        "",
    ));
    assert_eq!(slots.status, 200);
    let slots_json = Json::parse(slots.body_str()).expect("slots json");
    assert!(slots_json.get("slots").as_arr().is_empty());
}

#[test]
fn strictly_refuses_commerce_entitlement_and_wallet_endpoints() {
    for path in [
        "/entitlements/v1/user",
        "/entitlements",
        "/ENTITLEMENTS/",
        "/%65ntitlements",
        "/%2565ntitlements",
        "/entitlements%2fv1/user",
        "/./entitlements",
        "/login/../entitlements",
        "/fulfillment/orders",
        "/fulfillment%2forders",
        "/ugc-content/refresh-entitlement",
        "/ugc-content//refresh-entitlement",
        "/wallet/user_wallets",
        "/wallet/user_wallets?currency=all",
        "/wallet/user_wallets#frag",
        "/wallet\\user_wallets",
        "/wallet/user_wallets%3ffoo=bar",
    ] {
        let resp = handle(&make_req("GET", "api.bethesda.net", path, &[], ""));
        assert_eq!(resp.status, 503, "expected 503 for {path}");
    }
}

#[test]
fn refuses_commerce_paths_on_ws_upgrade_and_oversized_ping() {
    struct MemIo {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }
    impl std::io::Read for MemIo {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.input.read(buf)
        }
    }
    impl std::io::Write for MemIo {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let refused_ws = make_req(
        "GET",
        "prod-notification-websocket.bethesda.net",
        "/%65ntitlements/v1/user",
        &[
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ("Sec-WebSocket-Version", "13"),
        ],
        "",
    );
    let mut io = MemIo {
        input: Cursor::new(Vec::new()),
        output: Vec::new(),
    };
    ws::serve_stream(
        &mut io,
        &refused_ws,
        Vec::new(),
        |_, _: Option<Duration>| {},
    );
    let out = String::from_utf8_lossy(&io.output);
    assert!(
        out.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
        "expected 503 on refused WS upgrade, got: {out}"
    );

    let ok_ws = make_req(
        "GET",
        "prod-notification-websocket.bethesda.net",
        "/notification/v1/system",
        &[
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ("Sec-WebSocket-Version", "13"),
        ],
        "",
    );
    let mut io2 = MemIo {
        input: Cursor::new(Vec::new()),
        output: Vec::new(),
    };
    let big_ping = frame(OP_PING, &[b'x'; 126]);
    ws::serve_stream(&mut io2, &ok_ws, big_ping, |_, _: Option<Duration>| {});
    let hs_end = io2
        .output
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("handshake end")
        + 4;
    let (_, op, _, _) = parse_frame(&io2.output[hs_end..]).expect("close frame");
    assert_eq!(op, OP_CLOSE);
}

#[test]
fn detects_ws_upgrade_and_responds_with_rfc6455_pong_and_close() {
    let ws_req = make_req(
        "GET",
        "prod-notification-websocket.bethesda.net",
        "/notification/v1/system",
        &[
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ("Sec-WebSocket-Version", "13"),
        ],
        "",
    );
    assert!(ws::is_ws_request(&ws_req));
    let hs = ws::handshake_response(&ws_req).expect("101 response");
    let hs_text = String::from_utf8_lossy(&hs);
    assert!(hs_text.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
    assert!(hs_text.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"));

    let mut inbound = frame(OP_PING, b"hi");
    inbound.extend_from_slice(&frame(OP_CLOSE, &[]));
    struct MemIo {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }
    impl std::io::Read for MemIo {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.input.read(buf)
        }
    }
    impl std::io::Write for MemIo {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut io = MemIo {
        input: Cursor::new(Vec::new()),
        output: Vec::new(),
    };
    ws::serve_stream(&mut io, &ws_req, inbound, |_, _: Option<Duration>| {});
    let hs_end = io
        .output
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("handshake end")
        + 4;
    let rest = &io.output[hs_end..];
    let (_, op1, p1, used1) = parse_frame(rest).expect("pong frame");
    assert_eq!((op1, p1.as_slice()), (OP_PONG, b"hi".as_slice()));
    let (_, op2, _, _) = parse_frame(&rest[used1..]).expect("close frame");
    assert_eq!(op2, OP_CLOSE);
}

#[test]
fn strips_beam_prefix_and_refuses_vccs_commerce_endpoints() {
    assert_eq!(super::auth::strip_beam_prefix("/beam"), "/");
    assert_eq!(
        super::auth::strip_beam_prefix("/beam/legal_documents/required"),
        "/legal_documents/required"
    );
    assert_eq!(super::auth::strip_beam_prefix("/beamable"), "/beamable");
    assert_eq!(
        super::auth::strip_beam_prefix("/beamable/accounts/me"),
        "/beamable/accounts/me"
    );

    let beam_docs = handle(&make_req(
        "GET",
        "api.bethesda.net",
        "/beam/legal_documents/required",
        &[],
        "",
    ));
    assert_eq!(beam_docs.status, 200);
    let docs_json = Json::parse(beam_docs.body_str()).expect("json");
    assert!(docs_json.get("documents").as_arr().is_empty());
    assert!(docs_json.get("required").as_arr().is_empty());

    let beam_me = handle(&make_req(
        "GET",
        "api.bethesda.net",
        "/beam/accounts/me",
        &[],
        "",
    ));
    assert_eq!(beam_me.status, 200);
    let me_json = Json::parse(beam_me.body_str()).expect("json");
    assert!(me_json.get_str("account_id").is_some());

    for path in [
        "/beam/entitlements/products",
        "/vccs/catalog/v6/catalog-item/list",
        "/beam/vccs/catalog/v6/catalog-item/list",
    ] {
        let resp = handle(&make_req("GET", "api.bethesda.net", path, &[], ""));
        assert_eq!(resp.status, 503, "expected 503 for {path}");
    }
}
