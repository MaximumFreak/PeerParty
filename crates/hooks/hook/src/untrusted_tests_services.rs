//! Service parser robustness tests split out from `untrusted_tests.rs`.

use super::*;

#[test]
fn shift_parsers_reject_hostile_bytes() {
    use peerparty_core::Lobby;

    let hosts = [
        "discovery.services.gearboxsoftware.com",
        "discovery-prod.services.gearboxsoftware.com",
        "account.services.gearboxsoftware.com",
        "archway.shift.services.gearbox.com",
        "fellowship.shift.services.gearbox.com",
        "shindig.shift.services.gearbox.com",
        "odyssey.services.gearboxsoftware.com",
        "whisper.services.gearboxsoftware.com",
        "maw.services.gearboxsoftware.com",
        "other.services.gearboxsoftware.com",
    ];
    let paths = [
        "/v2/client/pc/steam/testtitle/authentication",
        "/v2/client/pc/steam/testtitle/verification",
        "/v1/auth/login",
        "/v1/auth/testtitle/pc/steam/en?player_region=us&license_type=full",
        "/v1/verify/testtitle/pc/steam/en/req-1?country=US",
        "/v1/fellowship/friends/fetch",
        "/v1/users/search",
        "/v1/users/nat",
        "/v1/client/testtitle/user/hermesid",
        "/v1/client/testtitle/crossplay",
        "/v2_0/qos_servers",
        "/sparktms/testtitle/pc/steam/TestTMS-prod.cfg",
        "/v2/client/testtitle/lobbies",
        "/v2/sessions",
        "/v1/users/entitlements",
        "/v1/client/testtitle/shift_codes/redeem",
        "/v9/unknown",
    ];
    let stun_from: std::net::SocketAddr = "127.80.0.1:40000".parse().unwrap();
    survives("shift", |b| {
        let text = String::from_utf8_lossy(b);
        let _ = crate::shift::is_host(&text);
        let _ = crate::shift::subdomain_of(&text);
        let _ = crate::shift::discovery::parse_client_route(&text);
        let _ = crate::shift::trace::redact_path(&text);
        let _ = crate::shift::trace::path_shape(&text);
        let _ = crate::shift::trace::redact_body(b, 512);
        let _ = crate::shift::whisper::maybe_json_reply(b);
        let _ = crate::shift::xmpp::stun_binding_response(b, stun_from);
        let mut xbuf = b.to_vec();
        let _ = crate::shift::xmpp::next_xml_event(&mut xbuf);
        let _ = crate::shift::xmpp::extract_attr(&text, "to");
        let _ = crate::shift::xmpp::xml_escape(&text);
        let mut lobby = Lobby::new(crate::shift::session::NS);
        crate::shift::session::apply_body_attrs(&mut lobby, b);
        let host = hosts[b.len() % hosts.len()];
        let path = paths[b.first().copied().unwrap_or(0) as usize % paths.len()];
        let _ = crate::shift::handle(&Request {
            method: if b.len().is_multiple_of(2) {
                "POST".into()
            } else {
                "GET".into()
            },
            path: path.into(),
            headers: vec![
                ("Host".into(), host.into()),
                ("Authorization".into(), text.into_owned()),
            ],
            body: b.to_vec(),
        });
    });
    // Recursive JSON redaction, request handling, and XML stanza framing stay within a small stack.
    let deep = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || {
            for n in [MAX_DEPTH - 2, MAX_DEPTH, 20_000] {
                let body = nest("{\"a\":", "}", n);
                let _ = crate::shift::trace::redact_body(body.as_bytes(), 512);
                let _ = crate::shift::handle(&Request {
                    method: "POST".into(),
                    path: "/v2/sessions".into(),
                    headers: vec![("Host".into(), "odyssey.services.gearboxsoftware.com".into())],
                    body: body.into_bytes(),
                });
                let mut xml = nest("<a>", "</a>", n).into_bytes();
                let _ = crate::shift::xmpp::next_xml_event(&mut xml);
            }
        })
        .unwrap()
        .join();
    assert!(deep.is_ok(), "shift deep nesting overflowed the stack");
}

#[test]
fn blaze_parsers_reject_hostile_bytes() {
    let peer: SocketAddr = "127.0.0.1:42127".parse().unwrap();
    survives("blaze::tdf::decode_fields", |b| {
        let _ = crate::blaze::tdf::decode_fields(b);
    });
    survives("blaze::frame::FireFrame::parse", |b| {
        let _ = crate::blaze::frame::FireFrame::parse(b);
    });
    survives("blaze::qos::handle_udp_probe", |b| {
        let _ = crate::blaze::qos::handle_udp_probe(b, peer);
    });
    // Deeply nested TDF groups must be rejected by MAX_DEPTH without overflowing the stack.
    let deep = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut nested = Vec::new();
            for _ in 0..512 {
                nested.extend_from_slice(&[0x00, 0x00, 0x00, 0x03]); // tag + Group
            }
            let _ = crate::blaze::tdf::decode_fields(&nested);
        })
        .unwrap()
        .join();
    assert!(deep.is_ok(), "blaze TDF deep nesting overflowed the stack");
}

#[test]
fn ubisoft_parsers_reject_hostile_bytes() {
    let peer: SocketAddr = "127.0.0.1:21035".parse().unwrap();
    let mut ep =
        crate::ubisoft::quazal::QuazalEndpoint::new(true, std::net::Ipv4Addr::LOCALHOST, 21036);
    survives("ubisoft::prudp::PrudpPacket::parse", |b| {
        let _ = crate::ubisoft::prudp::PrudpPacket::parse(b);
        let _ = ep.handle_datagram(b, peer);
    });
    survives("ubisoft::rmc::parse_rmc_request", |b| {
        let _ = crate::ubisoft::rmc::parse_rmc_request(b);
        let mut r = crate::ubisoft::rmc::DdlReader::new(b);
        let _ = r.read_u32();
        let _ = r.read_string();
        let _ = r.read_list_len();
    });
    survives(
        "ubisoft shared matches",
        crate::ubisoft::fuzz_shared_matches,
    );
    survives("ubisoft::storm", |b| {
        let _ = crate::ubisoft::storm::handle_storm_udp(b, peer);
        let text = String::from_utf8_lossy(b);
        let _ = crate::ubisoft::is_host(&text);
        let _ = crate::ubisoft::storm::handle_http(
            &Request {
                method: if b.len().is_multiple_of(2) {
                    "POST".into()
                } else {
                    "GET".into()
                },
                path: "/v1/spaces/fuzz/sessions".into(),
                headers: vec![("Host".into(), "public-ubiservices.ubi.com".into())],
                body: b.to_vec(),
            },
            std::net::Ipv4Addr::LOCALHOST,
            21035,
            21037,
        );
    });
}

#[test]
fn gamespy_parsers_reject_hostile_bytes() {
    let peer: SocketAddr = "127.0.0.1:27900".parse().unwrap();
    let natneg = crate::gamespy::natneg::NatNegServer::new();
    let mut gpcm = crate::gamespy::gp::GpcmSession::new();
    survives("gamespy::qr", |b| {
        let _ = crate::gamespy::qr::parse_qr2_kv(b);
        let _ = crate::gamespy::qr::registry().handle_datagram(b, peer);
    });
    survives("gamespy::ms_v2", |b| {
        let _ = crate::gamespy::ms::parse_v2_request(b);
    });
    survives("gamespy::natneg", |b| {
        let _ = natneg.handle_datagram(b, peer);
    });
    survives("gamespy::gp_and_http", |b| {
        let (msgs, _) = crate::gamespy::crypto::extract_kv_messages(b);
        for m in &msgs {
            let _ = gpcm.handle_message(m);
            let _ = crate::gamespy::gp::handle_gpsp_message(m);
            let _ = crate::gamespy::gp::handle_gstats_message(m, 1);
        }
        let text = String::from_utf8_lossy(b);
        let _ = crate::gamespy::is_host(&text);
        let _ = crate::gamespy::crypto::decode_gs_password(&text);
        let _ = crate::gamespy::handle(&Request {
            method: "POST".into(),
            path: "/SakeStorageServer/StorageServer.asmx".into(),
            headers: vec![("Host".into(), "test.sake.gamespy.com".into())],
            body: b.to_vec(),
        });
    });
}

#[test]
fn lootlocker_parsers_reject_hostile_bytes() {
    survives("lootlocker::config_and_http", |b| {
        let text = String::from_utf8_lossy(b);
        let _ = crate::lootlocker::config::parse_config_hosts(&text);
        let _ = crate::lootlocker::config::is_host(&text);
        let _ = crate::lootlocker::auth::percent_decode(&text);
        for (method, path) in [
            ("POST", "/game/v2/session/guest"),
            ("POST", "/white-label-login/login"),
            ("POST", "/game/v1/player/storage"),
            ("POST", "/game/player/files"),
            ("POST", "/game/leaderboards/fuzz/submit"),
            ("POST", "/game/player/progressions/xp/points"),
            ("POST", "/game/v1/player/friends"),
        ] {
            let _ = crate::lootlocker::handle(&Request {
                method: method.into(),
                path: path.into(),
                headers: vec![("Host".into(), "api.lootlocker.io".into())],
                body: b.to_vec(),
            });
        }
    });
}

#[test]
fn colyseus_parsers_reject_hostile_bytes() {
    survives("colyseus::config_and_protocol", |b| {
        let text = String::from_utf8_lossy(b);
        let _ = crate::colyseus::config::parse_config_hosts(&text);
        let _ = crate::colyseus::config::is_host(&text);
        let _ = crate::colyseus::protocol::percent_decode(&text);
        let _ = crate::colyseus::protocol::is_refused_path(&text);
        let _ = crate::colyseus::protocol::decode_join_room(b);
        let _ = crate::colyseus::protocol::parse_client_frame(b);
        let _ = crate::colyseus::protocol::decode_lan_relay(b);
        for (method, path) in [
            ("POST", "/matchmake/joinOrCreate/room"),
            ("POST", "/matchmake/create/room"),
            ("POST", "/matchmake/join/room"),
            ("POST", "/matchmake/joinById/room_id"),
            ("POST", "/matchmake/reconnect/room_id"),
            ("GET", "/matchmake/room"),
            ("GET", "/matchmake/health"),
        ] {
            let _ = crate::colyseus::handle(&Request {
                method: method.into(),
                path: path.into(),
                headers: vec![("Host".into(), "demo.colyseus.cloud".into())],
                body: b.to_vec(),
            });
        }
    });
}

#[test]
fn braincloud_parsers_reject_hostile_bytes() {
    survives("braincloud::config_and_http", |b| {
        let text = String::from_utf8_lossy(b);
        let _ = crate::braincloud::config::parse_config_hosts(&text);
        let _ = crate::braincloud::config::is_host(&text);
        let _ = crate::braincloud::auth::percent_decode(&text);
        let _ = crate::braincloud::auth::is_refused_http_path(&text);
        let _ = crate::braincloud::ws::handle_rtt_text_frame(&text);
        crate::braincloud::lobbies::on_lan_signal(peerparty_core::PeerId([1; 16]), b);
        crate::braincloud::social::on_lan_chat_packet(peerparty_core::PeerId([1; 16]), b);
        for (method, path) in [
            ("POST", "/dispatcherv2"),
            ("POST", "/s2sdispatcher"),
            ("GET", "/health"),
        ] {
            let _ = crate::braincloud::handle(&Request {
                method: method.into(),
                path: path.into(),
                headers: vec![("Host".into(), "api.braincloudservers.com".into())],
                body: b.to_vec(),
            });
        }
    });
}
