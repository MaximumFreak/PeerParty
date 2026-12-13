//! Photon's secure WebSocket (`wss://`) servers. Realtime v5 clients (PhotonClient 5.x,
//! as Fusion 2.1 ships) reach the name server that way by default (AuthOnceWss:
//! `wss://ns.photonengine.io:443`), and older clients on `wss://` use ports 19093,
//! 19090 and 19091 (name, master, game server).
//!
//! A TCP connection to an address a Photon lookup was given, on one of those ports, is
//! sent to the local HTTPS server (`tcp_target`, from net/ipfwd.rs), whose TLS ends in
//! this process. The WebSocket upgrade and everything after it go on as they are to the
//! Photon host's plain WebSocket port for the same server (ws.rs), and back. The name
//! server then gives the address for the protocol the client said it uses next
//! (AuthOnce's expected protocol, server.rs): UDP, TCP or plain `ws://`.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, SocketAddrV4, TcpStream};
use std::time::Duration;

use crate::log;

use super::server::WS_PORTS;

/// The ports Photon's `wss://` servers listen on: 443 (Realtime v5's name server), then
/// 19093, 19090 and 19091 (name, master and game server before v5).
pub const PORTS: [u16; 4] = [443, 19093, 19090, 19091];

/// Certificate SANs for Photon's hosts on the local HTTPS server.
pub fn cert_names() -> Vec<&'static str> {
    vec![
        "*.photonengine.io",
        "*.exitgames.com",
        "*.exitgamescloud.com",
        "*.photonengine.cn",
    ]
}

/// Whether a `Host` header (with optional port) belongs to Photon.
pub fn is_wss_host(h: &str) -> bool {
    super::is_photon_host(host_name(h))
}

/// UnityTls may read the ROOT store before the first connection comes here.
pub fn reads_root_early() -> bool {
    super::wanted() && ships_realtime_v5()
}

/// A `Host` header without its port.
fn host_name(h: &str) -> &str {
    h.rsplit_once(':')
        .filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()))
        .map_or(h, |(n, _)| n)
}

/// Whether the game ships Photon's v5 client, whose name server is `wss://` (a Mono
/// build's Managed folder, or an IL2CPP build's ScriptingAssemblies.json).
fn ships_realtime_v5() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else { return false };
        let (Some(dir), Some(stem)) = (exe.parent(), exe.file_stem()) else { return false };
        let data = dir.join(format!("{}_Data", stem.to_string_lossy()));
        let mono = data.join("Managed").join("PhotonClient.dll").is_file();
        let il2cpp = !mono
            && std::fs::read_to_string(data.join("ScriptingAssemblies.json"))
                .is_ok_and(|s| s.contains("\"PhotonClient.dll\""));
        let found = mono || il2cpp;
        if found {
            log!("photon: the game ships PhotonClient.dll (Realtime v5): its wss:// name server is served too");
        }
        found
    })
}

/// Whether `dest` is a Photon `wss://` port at an address a Photon lookup was given.
pub fn is_wss_target(dest: SocketAddrV4) -> bool {
    PORTS.contains(&dest.port()) && super::gave(*dest.ip())
}

/// Where a TCP connection to `dest` goes instead: the local HTTPS server, when `dest`
/// is a Photon `wss://` port at an address a Photon lookup was given.
pub fn tcp_target(dest: SocketAddrV4) -> Option<SocketAddrV4> {
    if !is_wss_target(dest) {
        return None;
    }
    let ip = crate::https::server()?;
    crate::log_throttled!(4, |n| log!(
        "photon: a wss:// connection to port {} is served by peerparty (n={n})",
        dest.port()
    ));
    Some(SocketAddrV4::new(ip, 443))
}

/// The plain WebSocket port of the server a `wss://` request was for, from its `Host`
/// header's port (none: 443, the name server).
pub fn ws_port(host: Option<&str>) -> u16 {
    let port = host
        .and_then(|h| h.rsplit_once(':'))
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(443);
    match port {
        19090 => WS_PORTS[1],
        19091 => WS_PORTS[2],
        _ => WS_PORTS[0],
    }
}

/// The upgrade request again, as the client sent it.
pub fn request_bytes(
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Vec<u8> {
    let mut s = format!("{method} {path} HTTP/1.1\r\n");
    for (k, v) in headers {
        s += &format!("{k}: {v}\r\n");
    }
    s += "\r\n";
    let mut out = s.into_bytes();
    out.extend_from_slice(body);
    out
}

/// Connects to the Photon host's plain WebSocket port and forwards the upgrade request +
/// any already-buffered bytes, returning the upstream socket ready for `splice`.
pub fn connect_upstream(
    host: Option<&str>,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    pending: &[u8],
) -> Option<TcpStream> {
    let Some((ip, _)) = super::target() else {
        log!("photon: no Photon server for a wss:// connection");
        return None;
    };
    if let IpAddr::V4(v4) = ip {
        super::note_given(v4);
    }
    let to = SocketAddr::new(ip, ws_port(host));
    // A stand-in's port goes over PeerParty (ipfwd's connect hook).
    let up = match TcpStream::connect_timeout(&to, Duration::from_secs(5)) {
        Ok(s) => s,
        Err(e) => {
            log!(
                "photon: a wss:// connection couldn't reach {} port {}: {e}",
                redact(ip),
                to.port()
            );
            return None;
        }
    };
    let _ = up.set_nodelay(true);
    let mut first = request_bytes(method, path, headers, body);
    first.extend_from_slice(pending);
    if (&up).write_all(&first).is_err() {
        return None;
    }
    Some(up)
}

/// A LAN, loopback or stand-in address as it is; a public one isn't logged.
fn redact(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v)
            if v.is_loopback()
                || v.is_private()
                || v.octets()[0] == 198 && (v.octets()[1] & 0xFE) == 18 =>
        {
            v.to_string()
        }
        _ => "an internet address".to_string(),
    }
}

/// How long a read of the client's side waits before the host's side is looked at.
pub const POLL: Duration = Duration::from_millis(4);

/// Copies both ways until either side closes. `client` has a read timeout (POLL); the
/// host's side is read on a thread of its own.
pub fn splice(client: &mut (impl Read + Write), up: TcpStream) {
    let Ok(mut reader) = up.try_clone() else {
        return;
    };
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(64);
    let pump = std::thread::Builder::new()
        .name("peerparty-photon-wss".into())
        .spawn(move || {
            let mut buf = vec![0u8; 16 << 10];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => return,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            return;
                        }
                    }
                }
            }
        });
    if pump.is_err() {
        return;
    }
    let mut up = up;
    let mut buf = vec![0u8; 16 << 10];
    'run: loop {
        loop {
            match rx.try_recv() {
                Ok(data) => {
                    if client.write_all(&data).is_err() {
                        break 'run;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break 'run,
            }
        }
        match client.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if up.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
    let _ = up.shutdown(std::net::Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn wss_hosts_are_photons() {
        for h in [
            "ns.photonengine.io",
            "ns.photonengine.io:443",
            "NS.EXITGAMES.COM:19093",
            "ns.photonengine.cn",
        ] {
            assert!(is_wss_host(h), "{h}");
        }
        assert!(!is_wss_host("lobby.services.api.unity.com"));
        let names = cert_names();
        assert!(names.contains(&"*.photonengine.io") && names.contains(&"*.exitgames.com"));
    }

    #[test]
    fn wss_ports_map_to_the_same_servers_plain_websocket_ports() {
        assert_eq!(ws_port(None), WS_PORTS[0]);
        assert_eq!(ws_port(Some("ns.photonengine.io")), WS_PORTS[0]);
        assert_eq!(ws_port(Some("ns.photonengine.io:443")), WS_PORTS[0]);
        assert_eq!(ws_port(Some("ns.exitgames.com:19093")), WS_PORTS[0]);
        assert_eq!(ws_port(Some("10.0.0.1:19090")), WS_PORTS[1]);
        assert_eq!(ws_port(Some("10.0.0.1:19091")), WS_PORTS[2]);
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
            c.set_read_timeout(Some(POLL)).unwrap();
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
}
