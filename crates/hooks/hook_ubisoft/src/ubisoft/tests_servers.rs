//! Where the game is sent: to this copy's own servers, at the address they listen on.

use super::*;
use crate::https::Request;

thread_local! {
    /// This PC's address on the network as `reachable_lan_ip` finds it, for a test: the
    /// tests' own networking is loopback only, where it would be the servers' address.
    pub(super) static LAN_IP: std::cell::Cell<Option<Ipv4Addr>> = const { std::cell::Cell::new(None) };
}

/// The servers this copy starts listen on its loopback address only, so that is where its
/// own game is sent, not to this PC's address on the network, where nothing answers.
#[test]
fn the_game_is_sent_to_its_own_servers_where_they_listen() {
    let ours = Ipv4Addr::new(127, 80, 89, 172);
    LAN_IP.set(Some(Ipv4Addr::new(192, 168, 1, 20)));
    assert_eq!(reachable_lan_ip(ours), Ipv4Addr::new(192, 168, 1, 20));
    let get = |path: &str| {
        let req = Request {
            method: "GET".into(),
            path: path.into(),
            headers: vec![("Host".into(), "onlineconfigservice.ubi.com".into())],
            body: Vec::new(),
        };
        storm::handle_http(&req, ours, 21035, 21037).1
    };
    for path in [
        "/OnlineConfigService.svc/GetOnlineConfig?onlineConfigID=abc",
        "/v1/applications/abc/parameters",
        "/v1/spaces/abc/configuration",
    ] {
        let said = get(path);
        assert!(
            said.contains("prudp:/address=127.80.89.172;port=21035"),
            "{path}: {said}"
        );
        assert!(!said.contains("192.168.1.20"), "{path}: {said}");
    }
    let nat = get("/v1/nat");
    assert!(
        nat.contains("udp:/address=127.80.89.172;port=21037"),
        "{nat}"
    );

    // TicketGranting::Login: the Secure server's URL.
    let mut auth = quazal::QuazalEndpoint::new(true, ours, 21036);
    let login = rmc::encode_rmc_request(quazal::PROTO_TICKET_GRANTING, 1, 1, &[]);
    let login = rmc::parse_rmc_request(&login).unwrap();
    let said = auth.dispatch_rmc(&login, "127.0.0.1:50000".parse().unwrap());
    let said = String::from_utf8_lossy(&said).into_owned();
    assert!(
        said.contains("prudp:/address=127.80.89.172;port=21036"),
        "{said}"
    );
    LAN_IP.set(None);
}

/// Asked before the LAN and online menus; the game is given this copy's servers only.
#[test]
fn gameconnect_gives_this_copys_servers() {
    let ip = Ipv4Addr::new(127, 80, 89, 172);
    let asked = "GET /MatchMakingConfig.aspx?action=g_mmc&gid=1&locale=en-US&format=xml HTTP/1.1";
    let (status, body) = gameconnect::answer(asked, ip, 21035);
    assert_eq!(status, "200 OK");
    assert!(body.starts_with("<RESPONSE") && body.ends_with("</RESPONSE>"));
    let url = "<SandboxUrl><VALUE>prudp:/address=127.80.89.172;port=21035</VALUE></SandboxUrl>";
    assert!(body.contains(url), "{body}");
    // The other two by a name, which the game needs, sent to this copy too.
    for server in ["AuthenticationServer", "LobbyServer"] {
        let host = format!("<{server}><VALUE>gconnect.ubi.com:");
        assert!(body.contains(&host), "{body}");
    }
    assert!(is_host("gconnect.ubi.com"));
    let rest = body.replace("gconnect.ubi.com", "");
    assert!(!rest.contains("ubi"), "nothing at Ubisoft: {body}");
    assert_eq!(
        gameconnect::answer("GET / HTTP/1.1", ip, 1).0,
        "404 Not Found"
    );
}

/// Over a real connection, as the game makes it.
#[test]
fn gameconnect_answers_on_its_port() {
    use std::io::{Read, Write};
    let ip = Ipv4Addr::new(127, 80, 1, 74);
    gameconnect::ensure(ip, 21035);
    let mut conn = std::net::TcpStream::connect((ip, 3074)).unwrap();
    conn.write_all(b"GET /MatchMakingConfig.aspx?gid=1 HTTP/1.1\r\nHost: gconnect.ubi.com\r\n\r\n")
        .unwrap();
    let mut said = String::new();
    conn.read_to_string(&mut said).unwrap();
    let (head, body) = said.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK"));
    assert!(head.contains(&format!("Content-Length: {}\r\n", body.len())));
}
