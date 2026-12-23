use super::*;
use std::net::TcpListener;

#[test]
fn wss_hosts_are_photons() {
    for h in [
        "ns.photonengine.io",
        "ns.photonengine.io:443",
        "ns.photonengine.com",
        "ns.photonengine.com:443",
        "NS.EXITGAMES.COM:19093",
        "ns.exitgames.net:19093",
        "gc.eu.photonengine.io:19091",
        "ns.photonengine.cn",
    ] {
        assert!(is_wss_host(h), "{h}");
    }
    assert!(!is_wss_host("lobby.services.api.unity.com"));
    // IPv4 literals on dedicated Photon WSS ports (19090..=19093) route to Photon.
    for h in [
        "127.0.0.1:19090",
        "10.240.1.2:19091",
        "10.240.1.2:19092",
        "127.0.0.1:19093",
    ] {
        assert!(is_wss_host(h), "{h}");
    }
    for h in ["127.0.0.1:443", "127.0.0.1:8080", "127.0.0.1"] {
        assert!(!is_wss_host(h), "{h}");
    }
    let names = cert_names();
    for required in [
        "photonengine.io",
        "photonengine.com",
        "exitgames.com",
        "exitgamescloud.com",
        "photonengine.cn",
        "exitgames.net",
        "*.photonengine.io",
        "*.photonengine.com",
        "*.exitgames.com",
        "*.exitgamescloud.com",
        "*.photonengine.cn",
        "*.exitgames.net",
        "*.eu.photonengine.io",
        "*.us.photonengine.io",
    ] {
        assert!(names.contains(&required), "missing SAN {required}");
    }
}

#[test]
fn detects_photon_unity_assemblies_for_early_root_hook() {
    let base = std::env::temp_dir().join(format!("pp-photon-wss-detect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    // Mono Managed folder detection across v4, Realtime, and v5 assemblies.
    for dll in PHOTON_UNITY_DLLS {
        let data = base.join(format!("mono_{dll}_Data"));
        let managed = data.join("Managed");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(managed.join(dll), b"").unwrap();
        assert_eq!(detect_photon_assembly(&data), Some(dll));
    }

    // IL2CPP ScriptingAssemblies.json detection.
    for dll in PHOTON_UNITY_DLLS {
        let data = base.join(format!("il2cpp_{dll}_Data"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(
            data.join("ScriptingAssemblies.json"),
            format!("{{\"names\":[\"Assembly-CSharp.dll\",\"{dll}\"]}}"),
        )
        .unwrap();
        assert_eq!(detect_photon_assembly(&data), Some(dll));
    }

    // Unrelated Unity project returns None.
    let empty = base.join("other_Data");
    std::fs::create_dir_all(empty.join("Managed")).unwrap();
    std::fs::write(
        empty.join("ScriptingAssemblies.json"),
        "{\"names\":[\"Assembly-CSharp.dll\"]}",
    )
    .unwrap();
    assert_eq!(detect_photon_assembly(&empty), None);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn wss_ports_map_to_the_same_servers_plain_websocket_ports() {
    assert_eq!(ws_port(None), WS_PORTS[0]);
    assert_eq!(ws_port(Some("ns.photonengine.io")), WS_PORTS[0]);
    assert_eq!(ws_port(Some("ns.photonengine.io:443")), WS_PORTS[0]);
    assert_eq!(ws_port(Some("ns.exitgames.com:19093")), WS_PORTS[0]);
    assert_eq!(ws_port(Some("10.0.0.1:19090")), WS_PORTS[1]);
    assert_eq!(ws_port(Some("10.0.0.1:19091")), WS_PORTS[2]);
    assert_eq!(ws_port(Some("10.0.0.1:19092")), CHAT_WS_PORT);
    assert_eq!(ws_port(Some("chat.photonengine.io:19092")), CHAT_WS_PORT);
}

#[test]
fn only_photon_wss_ports_at_photon_addresses_are_taken() {
    let ip = std::net::Ipv4Addr::new(10, 1, 2, 3);
    // An address no Photon lookup was given: nothing is taken.
    assert_eq!(tcp_target(SocketAddrV4::new(ip, 443)), None);
    super::super::note_given(ip);
    // Photon's plain ports aren't taken either.
    assert_eq!(tcp_target(SocketAddrV4::new(ip, 9093)), None);
    assert_eq!(tcp_target(SocketAddrV4::new(ip, 5055)), None);
    assert!(super::super::gave(ip));
    assert!(!super::super::gave(std::net::Ipv4Addr::new(10, 1, 2, 4)));
}

#[test]
fn the_upgrade_request_goes_on_unchanged() {
    let headers = vec![
        ("Host".into(), "ns.photonengine.io".into()),
        ("Upgrade".into(), "websocket".into()),
        ("Sec-WebSocket-Protocol".into(), "GpBinaryV18".into()),
    ];
    let text = String::from_utf8(request_bytes(
        "GET",
        "/?libversion=5.1.16.0&sid=30&peerId=1_0&app=12345678",
        &headers,
        &[],
    ))
    .unwrap();
    assert_eq!(
        text,
        "GET /?libversion=5.1.16.0&sid=30&peerId=1_0&app=12345678 HTTP/1.1\r\nHost: ns.photonengine.io\r\nUpgrade: websocket\r\nSec-WebSocket-Protocol: GpBinaryV18\r\n\r\n"
    );
}

#[test]
fn a_bridged_websocket_reaches_the_photon_websocket_server_and_back() {
    use super::super::ws;
    // The plain side: Photon's own WebSocket accept (ws.rs), then an echo.
    let host = TcpListener::bind("127.0.0.1:0").unwrap();
    let host_addr = host.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = host.accept().unwrap();
        let hs = ws::accept(&mut s).unwrap();
        assert!(
            hs.init.is_some(),
            "a v5 URL without xInit gets its Init made"
        );
        let (_, op, data) = ws::read_frame(&mut s).unwrap();
        assert_eq!(op, ws::OP_BINARY);
        s.write_all(&ws::frame(ws::OP_BINARY, &data)).unwrap();
    });
    // The TLS side is a plain socket here.
    let front = TcpListener::bind("127.0.0.1:0").unwrap();
    let front_addr = front.local_addr().unwrap();
    let bridge = std::thread::spawn(move || {
        let (mut c, _) = front.accept().unwrap();
        let up = TcpStream::connect(host_addr).unwrap();
        let headers = vec![
            ("Host".into(), "ns.photonengine.io".into()),
            ("Upgrade".into(), "websocket".into()),
            ("Connection".into(), "Upgrade".into()),
            (
                "Sec-WebSocket-Key".into(),
                "dGhlIHNhbXBsZSBub25jZQ==".into(),
            ),
            ("Sec-WebSocket-Version".into(), "13".into()),
            ("Sec-WebSocket-Protocol".into(), "GpBinaryV18".into()),
        ];
        (&up)
            .write_all(&request_bytes(
                "GET",
                "/?libversion=5.1.16.0&sid=30&peerId=1_0&app=12345678",
                &headers,
                &[],
            ))
            .unwrap();
        splice(&mut c, up);
    });
    let mut client = TcpStream::connect(front_addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        client.read_exact(&mut b).unwrap();
        head.push(b[0]);
    }
    let head = String::from_utf8(head).unwrap();
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    assert!(head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{head}");
    assert!(
        head.contains("Sec-WebSocket-Protocol: GpBinaryV18"),
        "{head}"
    );
    // A masked client frame.
    let payload = [0xF3u8, 2, 1, 0, 0];
    let mask = [1u8, 2, 3, 4];
    let mut f = vec![0x82, 0x80 | payload.len() as u8];
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    client.write_all(&f).unwrap();
    let (_, op, data) = crate::util::ws::read_frame(&mut client, 1 << 16).unwrap();
    assert_eq!((op, data.as_slice()), (ws::OP_BINARY, &payload[..]));
    server.join().unwrap();
    drop(client);
    bridge.join().unwrap();
}

#[test]
fn splice_handles_bidirectional_traffic_and_clean_shutdown() {
    let host = TcpListener::bind("127.0.0.1:0").unwrap();
    let host_addr = host.local_addr().unwrap();
    let front = TcpListener::bind("127.0.0.1:0").unwrap();
    let front_addr = front.local_addr().unwrap();

    let bridge = std::thread::spawn(move || {
        let (mut c, _) = front.accept().unwrap();
        let up = TcpStream::connect(host_addr).unwrap();
        splice(&mut c, up);
    });

    let server = std::thread::spawn(move || {
        let (mut s, _) = host.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        for i in 0u8..16 {
            let mut req = [0u8; 64];
            s.read_exact(&mut req).unwrap();
            assert!(req.iter().all(|&b| b == i));
            let reply = [i.wrapping_add(100); 64];
            s.write_all(&reply).unwrap();
        }
        // Send a trailing burst right before clean EOF to ensure splice flushes u2c.
        s.write_all(&[0xAB; 4096]).unwrap();
        s.shutdown(Shutdown::Write).unwrap();
    });

    let mut client = TcpStream::connect(front_addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    for i in 0u8..16 {
        client.write_all(&[i; 64]).unwrap();
        let mut reply = [0u8; 64];
        client.read_exact(&mut reply).unwrap();
        assert!(reply.iter().all(|&b| b == i.wrapping_add(100)));
    }
    let mut tail = vec![0u8; 4096];
    client.read_exact(&mut tail).unwrap();
    assert!(tail.iter().all(|&b| b == 0xAB));
    let mut eof = [0u8; 1];
    assert_eq!(client.read(&mut eof).unwrap(), 0);

    server.join().unwrap();
    bridge.join().unwrap();
}

/// Test wrapper simulating a TLS stream with partial writes, queued outgoing bytes
/// (`wants_write` / `flush_write`), and pre-buffered reads (`has_buffered_read`).
struct PartialSpliceStream {
    sock: TcpStream,
    read_buf: Vec<u8>,
    read_pos: usize,
    out_buf: Vec<u8>,
    out_pos: usize,
    max_chunk: usize,
    flush_calls: usize,
}

impl PartialSpliceStream {
    fn new(sock: TcpStream, max_chunk: usize) -> Self {
        Self {
            sock,
            read_buf: Vec::new(),
            read_pos: 0,
            out_buf: Vec::new(),
            out_pos: 0,
            max_chunk,
            flush_calls: 0,
        }
    }
}

impl Read for PartialSpliceStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.read_pos < self.read_buf.len() {
            let avail = self.read_buf.len() - self.read_pos;
            let n = out.len().min(avail).min(self.max_chunk);
            out[..n].copy_from_slice(&self.read_buf[self.read_pos..self.read_pos + n]);
            self.read_pos += n;
            if self.read_pos == self.read_buf.len() {
                self.read_buf.clear();
                self.read_pos = 0;
            }
            return Ok(n);
        }
        let mut tmp = [0u8; 4096];
        let n = self.sock.read(&mut tmp)?;
        if n == 0 {
            return Ok(0);
        }
        let take = out.len().min(n).min(self.max_chunk);
        out[..take].copy_from_slice(&tmp[..take]);
        if take < n {
            self.read_buf.extend_from_slice(&tmp[take..n]);
            self.read_pos = 0;
        }
        Ok(take)
    }
}

impl Write for PartialSpliceStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.wants_write() {
            self.flush_write()?;
        }
        if data.is_empty() {
            return Ok(0);
        }
        let take = data.len().min(self.max_chunk * 3);
        self.out_buf.extend_from_slice(&data[..take]);
        // Flush only one small slice immediately to force wants_write() / flush_write().
        let _ = self.flush_write();
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_write()
    }
}

impl SpliceStream for PartialSpliceStream {
    fn socket(&self) -> &TcpStream {
        &self.sock
    }

    fn has_buffered_read(&self) -> bool {
        self.read_pos < self.read_buf.len()
    }

    fn wants_write(&self) -> bool {
        self.out_pos < self.out_buf.len()
    }

    fn flush_write(&mut self) -> io::Result<()> {
        self.flush_calls += 1;
        while self.out_pos < self.out_buf.len() {
            let end = (self.out_pos + self.max_chunk).min(self.out_buf.len());
            let n = self.sock.write(&self.out_buf[self.out_pos..end])?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            self.out_pos += n;
            // Yield once per chunk to exercise poll writability and partial flushes.
            if self.out_pos < self.out_buf.len() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
        }
        self.out_buf.clear();
        self.out_pos = 0;
        Ok(())
    }
}

#[test]
fn splice_handles_partial_writes_and_backpressure() {
    const TOTAL: usize = 256 << 10;
    let payload_c2u: Vec<u8> = (0..TOTAL)
        .map(|i| (i.wrapping_mul(31) & 0xFF) as u8)
        .collect();
    let payload_u2c: Vec<u8> = (0..TOTAL)
        .map(|i| (i.wrapping_mul(17) & 0xFF) as u8)
        .collect();

    let host = TcpListener::bind("127.0.0.1:0").unwrap();
    let host_addr = host.local_addr().unwrap();
    let front = TcpListener::bind("127.0.0.1:0").unwrap();
    let front_addr = front.local_addr().unwrap();

    let bridge = std::thread::spawn(move || {
        let (c, _) = front.accept().unwrap();
        let up = TcpStream::connect(host_addr).unwrap();
        let mut wrapped = PartialSpliceStream::new(c, 509);
        splice(&mut wrapped, up);
        assert!(wrapped.flush_calls > 10, "expected partial write flushes");
    });

    let expected_c2u = payload_c2u.clone();
    let send_u2c = payload_u2c.clone();
    let server = std::thread::spawn(move || {
        let (mut s_read, _) = host.accept().unwrap();
        s_read
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut s_write = s_read.try_clone().unwrap();
        let writer = std::thread::spawn(move || {
            s_write.write_all(&send_u2c).unwrap();
            s_write
        });
        let mut got = vec![0u8; TOTAL];
        s_read.read_exact(&mut got).unwrap();
        assert_eq!(got, expected_c2u);
        let s_write = writer.join().unwrap();
        let _ = s_write.shutdown(Shutdown::Write);
    });

    let mut client_read = TcpStream::connect(front_addr).unwrap();
    client_read
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut client_write = client_read.try_clone().unwrap();
    let c_writer = std::thread::spawn(move || {
        client_write.write_all(&payload_c2u).unwrap();
    });
    let mut got_u2c = vec![0u8; TOTAL];
    client_read.read_exact(&mut got_u2c).unwrap();
    assert_eq!(got_u2c, payload_u2c);

    c_writer.join().unwrap();
    server.join().unwrap();
    drop(client_read);
    bridge.join().unwrap();
}

#[test]
fn plain_ws_port_80_routing_strips_wss_header_and_maps_to_name_server() {
    for h in [
        "ns.photonengine.io:80",
        "ns.exitgames.com:80",
        "ns.photonengine.com:80",
    ] {
        assert!(is_wss_host(h), "{h}");
        assert_eq!(ws_port(Some(h)), WS_PORTS[0], "{h}");
    }
    assert!(!is_wss_host("127.0.0.1:80"));

    let ip = std::net::Ipv4Addr::new(10, 9, 8, 7);
    assert!(!is_plain_ws_target(SocketAddrV4::new(ip, 80)));
    super::super::note_given(ip);
    assert!(is_plain_ws_target(SocketAddrV4::new(ip, 80)));
    assert!(!is_plain_ws_target(SocketAddrV4::new(ip, 443)));
    assert!(!is_plain_ws_target(SocketAddrV4::new(ip, 9093)));

    let headers = vec![
        ("Host".into(), "ns.photonengine.io:80".into()),
        ("Upgrade".into(), "websocket".into()),
        ("X-PeerParty-Wss".into(), "1".into()),
    ];
    let plain = String::from_utf8(forward_request_bytes(
        "GET",
        "/?libversion=4.1.6.10&sid=10&app=myapp",
        &headers,
        &[],
        b"tail",
        false,
    ))
    .unwrap();
    assert!(!plain.contains(INTERNAL_WSS_HEADER), "{plain}");
    assert!(plain.ends_with("\r\n\r\ntail"), "{plain}");

    let tls = String::from_utf8(forward_request_bytes(
        "GET",
        "/?libversion=5.1.16.0&sid=30&app=myapp",
        &headers,
        &[],
        &[],
        true,
    ))
    .unwrap();
    assert_eq!(tls.matches("X-PeerParty-Wss: 1\r\n").count(), 1, "{tls}");
}
