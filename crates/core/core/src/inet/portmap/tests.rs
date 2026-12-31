use super::types::Control;
use super::upnp::{is_chunked, next_element};
use super::*;
use crate::sync::Mutex;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

const LO: Ipv4Addr = Ipv4Addr::LOCALHOST;
const PUB: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 5);

fn fake_udp(
    answer: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + 'static,
) -> (SocketAddr, Arc<Mutex<Vec<Vec<u8>>>>) {
    let s = UdpSocket::bind((LO, 0)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let addr = s.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 1100];
        while let Ok((n, from)) = s.recv_from(&mut buf) {
            log.lock().push(buf[..n].to_vec());
            if let Some(r) = answer(&buf[..n]) {
                let _ = s.send_to(&r, from);
            }
        }
    });
    (addr, seen)
}

fn pcp_answer(req: &[u8], port: u16, ip: Ipv4Addr) -> Vec<u8> {
    let mut r = vec![0u8; 60];
    r[0] = 2;
    r[1] = 0x81;
    r[4..8].copy_from_slice(&req[4..8]);
    r[24..42].copy_from_slice(&req[24..42]);
    r[42..44].copy_from_slice(&port.to_be_bytes());
    r[44..60].copy_from_slice(&ip.to_ipv6_mapped().octets());
    r
}

#[test]
fn pcp_maps_renews_and_deletes() {
    let (gw, seen) =
        fake_udp(|req| (req.len() == 60 && req[0] == 2).then(|| pcp_answer(req, 40000, PUB)));
    let mut m = map_pmp(gw, LO, 1234).unwrap();
    assert_eq!(
        (m.method, m.internal_port, m.external_port),
        (Method::Pcp, 1234, 40000)
    );
    assert_eq!(m.external(), Some(SocketAddr::new(PUB.into(), 40000)));
    assert_eq!(m.lease, Duration::from_secs(LEASE.into()));
    assert!(m.renew_at() > Instant::now() + Duration::from_secs(3000));
    {
        let s = seen.lock();
        let r = &s[0];
        assert_eq!(&r[8..24], &LO.to_ipv6_mapped().octets());
        assert_eq!(r[36], 17);
        assert_eq!(be16(&r[40..]), Some(1234));
        assert_eq!(be16(&r[42..]), Some(1234), "asks for the same port outside");
    }
    m.renew().unwrap();
    assert_eq!(m.external_port, 40000);
    let nonce = seen.lock()[0][24..36].to_vec();
    assert_eq!(
        seen.lock().last().unwrap()[24..36],
        nonce[..],
        "a renewal keeps the nonce"
    );
    m.remove();
    std::thread::sleep(Duration::from_millis(200));
    let s = seen.lock();
    assert_eq!(
        be32(&s.last().unwrap()[4..]),
        Some(0),
        "deleting asks for no lifetime"
    );
}

#[test]
fn pcp_ignores_answers_that_dont_match() {
    let (gw, _) = fake_udp(|req| {
        let mut r = pcp_answer(req, 40000, PUB);
        r[24] ^= 1; // another nonce
        Some(r)
    });
    let t = Instant::now();
    assert!(map_pmp(gw, LO, 1234).is_err());
    assert!(t.elapsed() < Duration::from_secs(4));
}

#[test]
fn falls_back_to_nat_pmp() {
    let (gw, _) = fake_udp(|req| match (req.len(), req[0], req.get(1)) {
        (_, 2, _) => Some(vec![0, 0x81, 0, 1, 0, 0, 0, 0]),
        (12, 0, Some(1)) => {
            let mut r = vec![0u8; 16];
            r[1] = 129;
            r[8..10].copy_from_slice(&req[4..6]);
            r[10..12].copy_from_slice(&41000u16.to_be_bytes());
            r[12..16].copy_from_slice(&3600u32.to_be_bytes());
            Some(r)
        }
        (2, 0, Some(0)) => Some(vec![0, 128, 0, 0, 0, 0, 0, 1, 203, 0, 113, 5]),
        _ => None,
    });
    let m = map_pmp(gw, LO, 1234).unwrap();
    assert_eq!((m.method, m.external_port), (Method::NatPmp, 41000));
    assert_eq!(m.external(), Some(SocketAddr::new(PUB.into(), 41000)));
    assert_eq!(m.lease, Duration::from_secs(3600));
}

#[test]
fn a_private_external_address_isnt_used() {
    let (gw, _) = fake_udp(|req| Some(pcp_answer(req, 40000, Ipv4Addr::new(100, 64, 3, 4))));
    let m = map_pmp(gw, LO, 1234).unwrap();
    assert_eq!(m.external(), None, "carrier-grade NAT beyond the router");
}

#[test]
fn nobody_listening_fails_fast() {
    let s = UdpSocket::bind((LO, 0)).unwrap();
    let gw = s.local_addr().unwrap();
    drop(s);
    let t = Instant::now();
    assert!(map_pmp(gw, LO, 1234).is_err());
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
}

#[test]
fn urls_and_xml() {
    assert_eq!(
        parse_url("http://192.168.1.1:1900/igd.xml"),
        Some(("192.168.1.1:1900".parse().unwrap(), "/igd.xml".into()))
    );
    assert_eq!(
        parse_url("HTTP://10.0.0.1"),
        Some(("10.0.0.1:80".parse().unwrap(), "/".into()))
    );
    assert_eq!(parse_url("http://router.local/x"), None);
    assert_eq!(parse_url("https://10.0.0.1/x"), None);
    assert_eq!(parse_url("http://10.0.0.1/a b"), None);
    assert_eq!(parse_url("http://10.0.0.1/a\r\nX: y"), None);
    assert_eq!(parse_url("http://10.0.0.1:0/igd.xml"), None);
    let x = "<root><s:service><serviceType>A</serviceType></s:service><service/><service><serviceType> B </serviceType></service></root>";
    assert_eq!(elements(x, "service").len(), 2);
    assert_eq!(element(x, "serviceType"), Some("A"));
    assert_eq!(elements(x, "serviceType")[1].trim(), "B");
    assert_eq!(element("<a>", "a"), None);
    assert_eq!(
        dechunk(b"4\r\nWiki\r\n5;x\r\npedia\r\n0\r\n\r\n"),
        b"Wikipedia"
    );
    let (code, body) = parse_http(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhiXX").unwrap();
    assert_eq!((code, body.as_str()), (200, "hi"));
    assert!(parse_http(b"garbage").is_err());
}

/// A UPnP router on loopback: description (chunked), and SOAP that refuses the
/// first port as another PC's.
fn fake_router(foreign_control: bool) -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind((LO, 0)).unwrap();
    let addr = l.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { break };
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            while !complete(&raw) {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => raw.extend_from_slice(&buf[..n]),
                }
                if chunked::find(&raw, b"\r\n\r\n").is_some() && raw.starts_with(b"GET") {
                    break;
                }
            }
            let req = String::from_utf8_lossy(&raw).into_owned();
            log.lock().push(req.clone());
            let (code, body) = if req.starts_with("GET /desc.xml") {
                let ctl = if foreign_control {
                    "http://192.0.2.9/ctl"
                } else {
                    "ctl"
                };
                (
                    200,
                    format!(
                        "<?xml version=\"1.0\"?><root><device><serviceList><service><serviceType>urn:schemas-upnp-org:service:Layer3Forwarding:1</serviceType><controlURL>/l3f</controlURL></service></serviceList><deviceList><device><serviceList><service><serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType><controlURL>{ctl}</controlURL></service></serviceList></device></deviceList></device></root>"
                    ),
                )
            } else if req.contains("#AddPortMapping") && req.contains("<NewExternalPort>1234<") {
                (500, "<s:Envelope><s:Body><s:Fault><detail><UPnPError><errorCode>718</errorCode></UPnPError></detail></s:Fault></s:Body></s:Envelope>".to_string())
            } else if req.contains("#GetSpecificPortMappingEntry") {
                (200, "<u:R><NewInternalPort>9</NewInternalPort><NewInternalClient>192.168.1.50</NewInternalClient></u:R>".to_string())
            } else if req.contains("#AddPortMapping") || req.contains("#DeletePortMapping") {
                (200, "<ok/>".to_string())
            } else if req.contains("#GetExternalIPAddress") {
                (
                    200,
                    "<u:R><NewExternalIPAddress>203.0.113.5</NewExternalIPAddress></u:R>"
                        .to_string(),
                )
            } else {
                (404, String::new())
            };
            let chunked = req.starts_with("GET");
            let resp = if chunked {
                let (a, b) = body.split_at(body.len() / 2);
                format!(
                    "HTTP/1.1 {code} X\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{a}\r\n{:x}\r\n{b}\r\n0\r\n\r\n",
                    a.len(),
                    b.len()
                )
            } else {
                format!(
                    "HTTP/1.1 {code} X\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
            };
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (format!("http://{addr}/desc.xml"), seen)
}

#[test]
fn upnp_maps_another_port_when_ours_is_taken() {
    let (loc, seen) = fake_router(false);
    let cs = describe(&loc).unwrap();
    assert_eq!(cs.len(), 1);
    assert_eq!(cs[0].path, "/ctl");
    let m = upnp_map(&cs, LO, 1234).unwrap();
    assert_eq!(m.method, Method::Upnp);
    assert_ne!(m.external_port, 1234, "another PC has 1234");
    assert_eq!(
        m.external(),
        Some(SocketAddr::new(PUB.into(), m.external_port))
    );
    assert_eq!(m.lease, Duration::from_secs(UPNP_LEASE.into()));
    m.remove();
    let s = seen.lock();
    let add = s
        .iter()
        .rev()
        .find(|r| r.contains("#AddPortMapping"))
        .unwrap();
    assert!(
        add.contains("<NewInternalClient>127.0.0.1<")
            && add.contains("<NewInternalPort>1234<")
            && add.contains("<NewProtocol>UDP<")
    );
    assert!(
        s.last().unwrap().contains("#DeletePortMapping")
            && s.last()
                .unwrap()
                .contains(&format!("<NewExternalPort>{}<", m.external_port))
    );
}

#[test]
fn upnp_listens_only_to_the_gateway_when_there_is_one() {
    let answers = vec![
        (
            Ipv4Addr::new(192, 168, 1, 50),
            "http://192.168.1.50:5000/d.xml".to_string(),
        ),
        (
            Ipv4Addr::new(192, 168, 1, 1),
            "http://192.168.1.1:1900/d.xml".to_string(),
        ),
    ];
    let kept = from_gateway(answers.clone(), Some(Ipv4Addr::new(192, 168, 1, 1)));
    assert_eq!(kept, vec![answers[1].clone()]);
    assert_eq!(from_gateway(answers.clone(), None), answers);
}

#[test]
fn ssdp_filters_non_gateway_replies_before_the_cap() {
    let gw = Ipv4Addr::new(192, 168, 1, 1);
    let reply =
        |ip: Ipv4Addr| format!("HTTP/1.1 200 OK\r\nLOCATION: http://{ip}:1900/igd.xml\r\n\r\n");
    let mut out = Vec::new();
    for host in 10..16u8 {
        let other = Ipv4Addr::new(192, 168, 1, host);
        assert!(!take_ssdp_reply(&mut out, other, &reply(other), Some(gw)));
    }
    assert!(out.is_empty(), "non-gateway replies must not fill the cap");
    assert!(take_ssdp_reply(&mut out, gw, &reply(gw), Some(gw)));
    assert_eq!(
        out,
        vec![(gw, "http://192.168.1.1:1900/igd.xml".to_string())]
    );

    // Without a known gateway, up to 4 distinct LAN replies are kept.
    let mut any = Vec::new();
    for host in 10..16u8 {
        let ip = Ipv4Addr::new(192, 168, 1, host);
        let added = take_ssdp_reply(&mut any, ip, &reply(ip), None);
        assert_eq!(added, host < 14);
    }
    assert_eq!(any.len(), 4);
}

#[test]
fn upnp_stays_on_the_router_that_answered() {
    let (loc, _) = fake_router(true);
    assert!(describe(&loc).is_err());
}

#[test]
fn sort_controls_prioritizes_wanip_descending_and_is_stable() {
    let host = SocketAddr::from(([192, 168, 1, 1], 1900));
    let mk = |path: &str, service: &str| Control {
        host,
        path: path.to_string(),
        service: service.to_string(),
    };
    let mut controls = vec![
        mk("/ppp1-a", "urn:schemas-upnp-org:service:WANPPPConnection:1"),
        mk("/ip1-a", "urn:schemas-upnp-org:service:WANIPConnection:1"),
        mk("/ip2-a", "urn:schemas-upnp-org:service:WANIPConnection:2"),
        mk("/ip1-b", "urn:schemas-upnp-org:service:WANIPConnection:1"),
        mk("/ppp2-a", "urn:schemas-upnp-org:service:WANPPPConnection:2"),
        mk("/ppp1-b", "urn:schemas-upnp-org:service:WANPPPConnection:1"),
    ];
    sort_controls(&mut controls);
    let paths: Vec<&str> = controls.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "/ip2-a", "/ip1-a", "/ip1-b", "/ppp2-a", "/ppp1-a", "/ppp1-b"
        ]
    );
}

#[test]
fn complete_handles_chunked_extensions_and_trailers() {
    let hdr = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";

    // Basic chunked body complete vs truncated.
    let mut full = hdr.to_vec();
    full.extend_from_slice(b"5\r\nhello\r\n0\r\n\r\n");
    assert!(complete(&full));
    assert!(!complete(&full[..full.len() - 1]));

    // Empty chunked body (no preceding CRLF before 0).
    let mut empty = hdr.to_vec();
    empty.extend_from_slice(b"0\r\n\r\n");
    assert!(complete(&empty));

    // Chunk extensions on both data chunk and terminator.
    let mut ext = hdr.to_vec();
    ext.extend_from_slice(b"5;ext=1\r\nhello\r\n0;done=true\r\n\r\n");
    assert!(complete(&ext));

    // Trailer headers after zero-length chunk.
    let mut trailers = hdr.to_vec();
    trailers.extend_from_slice(b"5\r\nhello\r\n0\r\nX-Trailer: ok\r\n\r\n");
    assert!(complete(&trailers));
    let mut partial_trailers = hdr.to_vec();
    partial_trailers.extend_from_slice(b"5\r\nhello\r\n0\r\nX-Trailer: ok\r\n");
    assert!(!complete(&partial_trailers));

    // Terminator bytes embedded inside a declared chunk payload must not end early.
    let mut embedded = hdr.to_vec();
    embedded.extend_from_slice(b"10\r\nabc\r\n0\r\n\r\n");
    assert!(!complete(&embedded));
    embedded.extend_from_slice(b"xyz123\r\n0\r\n\r\n");
    assert!(complete(&embedded));

    // Content-Length near usize::MAX must never wrap to complete.
    let huge = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\nabc",
        usize::MAX
    );
    assert!(!complete(huge.as_bytes()));

    // Missing both Transfer-Encoding: chunked and valid Content-Length must wait for EOF.
    let unframed = b"HTTP/1.1 200 OK\r\n\r\nbody\r\n0\r\n\r\n";
    assert!(!complete(unframed));
}

/// The real router: `cargo test -p peerparty_core portmap -- --ignored --nocapture`.
/// Maps a UDP port, renews and deletes it; prints which way worked, no addresses.
#[test]
#[ignore]
fn live_router() {
    let s = UdpSocket::bind("0.0.0.0:0").unwrap();
    s.connect("192.0.2.1:9").unwrap();
    let IpAddr::V4(lan) = s.local_addr().unwrap().ip() else {
        panic!("no IPv4")
    };
    let port = UdpSocket::bind("0.0.0.0:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let gw = default_gateway();
    println!("gateway found: {}", gw.is_some());
    let t = Instant::now();
    let mut m = map(lan, gw, port).unwrap_or_else(|e| panic!("no mapping: {e}"));
    println!(
        "{} mapped UDP {port} -> external port {} (same: {}), lease {:?}, public address known: {}, in {:?}",
        m.method.name(),
        m.external_port,
        m.external_port == port,
        m.lease,
        m.external().is_some(),
        t.elapsed()
    );
    m.renew().unwrap();
    println!("renewed: external port {}", m.external_port);
    m.remove();
    println!("deleted");
}

#[test]
fn chunked_transfer_encoding_handles_mixed_case_short_and_utf8() {
    let chunked_mixed =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: ChUnKeD\r\n\r\n2\r\nok\r\n0\r\n\r\n";
    assert!(complete(chunked_mixed));
    assert_eq!(
        parse_http(chunked_mixed).ok(),
        Some((200, "ok".to_string()))
    );

    let chunked_utf8 =
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: café, cHuNkEd\r\n\r\n2\r\nok\r\n0\r\n\r\n"
            .as_bytes();
    assert!(complete(chunked_utf8));
    assert_eq!(parse_http(chunked_utf8).ok(), Some((200, "ok".to_string())));

    let short_te = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gz\r\nContent-Length: 2\r\n\r\nok";
    assert!(complete(short_te));
    assert_eq!(parse_http(short_te).ok(), Some((200, "ok".to_string())));

    assert!(is_chunked("Transfer-Encoding: gzip ,  ChUnKeD "));
    assert!(!is_chunked("Transfer-Encoding: unchunked"));
    assert!(!is_chunked("Transfer-Encoding: xchunked, gzip"));
    assert!(!is_chunked("Transfer-Encoding: chunked2"));
}

#[test]
fn next_element_skips_ascii_whitespace_in_closing_tag() {
    let xml = "<r><a>1</a ><s:b>2</s:b\t\r\n><a>3</a><c>4</c extra></r>";
    assert_eq!(elements(xml, "a"), vec!["1", "3"]);
    assert_eq!(element(xml, "b"), Some("2"));
    assert_eq!(element(xml, "c"), None);
    let (body, next) = next_element("<a>1</a   ><d>ok</d>", "a").unwrap();
    assert_eq!(body, "1");
    assert_eq!(element(&"<a>1</a   ><d>ok</d>"[next..], "d"), Some("ok"));
}

#[test]
fn next_element_terminates_linearly_on_many_unclosed_tags() {
    let xml = "<service></other>".repeat(20_000);
    let start = Instant::now();
    assert_eq!(next_element(&xml, "service"), None);
    assert!(elements(&xml, "service").is_empty());
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "unclosed tag scan took too long: {:?}",
        start.elapsed()
    );
}

#[test]
fn complete_caps_header_scan_at_16kib() {
    let mut raw = vec![b'A'; 20 << 10];
    raw.extend_from_slice(b"\r\n\r\nok");
    assert!(!complete(&raw));
}

#[test]
fn http_errors_on_mid_body_timeout_instead_of_truncating() {
    let l = TcpListener::bind((LO, 0)).unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            let mut buf = [0u8; 256];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npart");
            std::thread::sleep(Duration::from_millis(400));
        }
    });
    let req = format!("GET /desc.xml HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    let res = upnp::http(addr, &req, Duration::from_millis(150));
    assert!(res.is_err(), "expected timeout error, got {res:?}");
}
