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
use std::net::{IpAddr, Shutdown, SocketAddr, SocketAddrV4, TcpStream};
use std::time::Duration;

use peerparty_core::{PollInterest, poll_tcp_pair};

use crate::log;

use super::server::{CHAT_WS_PORT, CHAT_WSS_PORT, WS_PORTS};

/// Internal header injected by [`connect_upstream`] so the local WebSocket listener
/// knows the client arrived over `wss://` and must receive `wss://` redirects.
pub const INTERNAL_WSS_HEADER: &str = "X-PeerParty-Wss";

/// The ports Photon's `wss://` servers listen on: 443 (Realtime v5's name server), then
/// 19093, 19090, 19091 (name, master and game server before v5), and 19092 (Chat front end).
pub const PORTS: [u16; 5] = [443, 19093, 19090, 19091, CHAT_WSS_PORT];

/// Certificate SANs for Photon's hosts on the local HTTPS server.
pub fn cert_names() -> Vec<&'static str> {
    vec![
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
        "*.usw.photonengine.io",
        "*.ussc.photonengine.io",
        "*.cae.photonengine.io",
        "*.sa.photonengine.io",
        "*.asia.photonengine.io",
        "*.jp.photonengine.io",
        "*.au.photonengine.io",
        "*.in.photonengine.io",
        "*.kr.photonengine.io",
        "*.ru.photonengine.io",
        "*.rue.photonengine.io",
        "*.za.photonengine.io",
        "*.tr.photonengine.io",
        "*.hk.photonengine.io",
        "*.cn.photonengine.io",
        "*.cn.photonengine.cn",
    ]
}

/// Whether a `Host` header (with optional port) belongs to Photon.
pub fn is_wss_host(h: &str) -> bool {
    if super::is_photon_host(host_name(h)) {
        return true;
    }
    if let Some((ip, port)) = h.rsplit_once(':')
        && ip.parse::<std::net::Ipv4Addr>().is_ok()
        && let Ok(p) = port.parse::<u16>()
        && p != 443
        && PORTS.contains(&p)
    {
        return true;
    }
    false
}

/// UnityTls may read the ROOT store before the first connection comes here.
pub fn reads_root_early() -> bool {
    super::wanted() && ships_photon_unity()
}

/// A `Host` header without its port.
fn host_name(h: &str) -> &str {
    h.rsplit_once(':')
        .filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()))
        .map_or(h, |(n, _)| n)
}

const PHOTON_UNITY_DLLS: [&str; 3] = [
    "PhotonClient.dll",
    "Photon3Unity3D.dll",
    "PhotonRealtime.dll",
];

fn detect_photon_assembly(data: &std::path::Path) -> Option<&'static str> {
    let managed = data.join("Managed");
    if let Some(dll) = PHOTON_UNITY_DLLS
        .iter()
        .copied()
        .find(|dll| managed.join(dll).is_file())
    {
        return Some(dll);
    }
    let assemblies = std::fs::read_to_string(data.join("ScriptingAssemblies.json")).ok()?;
    PHOTON_UNITY_DLLS
        .iter()
        .copied()
        .find(|dll| assemblies.contains(&format!("\"{dll}\"")))
}

/// Whether the game ships a Unity Photon client assembly that may use `wss://`
/// (a Mono build's Managed folder, or an IL2CPP build's ScriptingAssemblies.json).
fn ships_photon_unity() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let (Some(dir), Some(stem)) = (exe.parent(), exe.file_stem()) else {
            return false;
        };
        let data = dir.join(format!("{}_Data", stem.to_string_lossy()));
        let found = detect_photon_assembly(&data);
        if let Some(dll) = found {
            log!("photon: the game ships {dll}: its wss:// connections are served too");
        }
        found.is_some()
    })
}

/// Whether `dest` is a Photon `wss://` port at an address a Photon lookup was given.
pub fn is_wss_target(dest: SocketAddrV4) -> bool {
    PORTS.contains(&dest.port()) && super::gave(*dest.ip())
}

/// Whether `dest` is a legacy cleartext Photon `ws://` port 80 at an address a Photon
/// lookup was given.
pub fn is_plain_ws_target(dest: SocketAddrV4) -> bool {
    dest.port() == super::server::WS_NAME_PORT_OLD && super::gave(*dest.ip())
}

/// Where a TCP connection to `dest` goes instead: the local HTTPS/HTTP server, when
/// `dest` is a Photon `wss://` port (routed to port 443) or legacy cleartext `ws://`
/// port 80 (routed to port 80) at an address a Photon lookup was given.
pub fn tcp_target(dest: SocketAddrV4) -> Option<SocketAddrV4> {
    if is_wss_target(dest) {
        let ip = crate::https::server()?;
        crate::log_throttled!(4, |n| log!(
            "photon: a wss:// connection to port {} is served by peerparty (n={n})",
            dest.port()
        ));
        return Some(SocketAddrV4::new(ip, 443));
    }
    if is_plain_ws_target(dest) {
        let ip = crate::https::server()?;
        crate::log_throttled!(4, |n| log!(
            "photon: a ws:// connection to port {} is served by peerparty (n={n})",
            dest.port()
        ));
        return Some(SocketAddrV4::new(ip, super::server::WS_NAME_PORT_OLD));
    }
    None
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
        CHAT_WSS_PORT => CHAT_WS_PORT,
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

/// Builds the forwarded WebSocket upgrade request + trailing bytes for the upstream
/// Photon WebSocket listener, stripping any client-supplied [`INTERNAL_WSS_HEADER`] and
/// injecting it only when `wss` is true.
pub fn forward_request_bytes(
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    pending: &[u8],
    wss: bool,
) -> Vec<u8> {
    let mut fwd_headers: Vec<(String, String)> = headers
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case(INTERNAL_WSS_HEADER))
        .cloned()
        .collect();
    if wss {
        fwd_headers.push((INTERNAL_WSS_HEADER.to_string(), "1".to_string()));
    }
    let mut first = request_bytes(method, path, &fwd_headers, body);
    first.extend_from_slice(pending);
    first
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
    connect_upstream_mode(host, method, path, headers, body, pending, true)
}

/// Connects to the Photon host's plain WebSocket port for a cleartext `ws://` upgrade
/// (e.g. legacy port 80), forwarding the upgrade request without marking it as `wss://`.
pub fn connect_upstream_plain(
    host: Option<&str>,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    pending: &[u8],
) -> Option<TcpStream> {
    connect_upstream_mode(host, method, path, headers, body, pending, false)
}

fn connect_upstream_mode(
    host: Option<&str>,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    pending: &[u8],
    wss: bool,
) -> Option<TcpStream> {
    let scheme = if wss { "wss://" } else { "ws://" };
    let Some((ip, _)) = super::target() else {
        log!("photon: no Photon server for a {scheme} connection");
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
                "photon: a {scheme} connection couldn't reach {} port {}: {e}",
                redact(ip),
                to.port()
            );
            return None;
        }
    };
    let _ = up.set_nodelay(true);
    let _ = up.set_write_timeout(Some(Duration::from_secs(5)));
    let first = forward_request_bytes(method, path, headers, body, pending, wss);
    if (&up).write_all(&first).is_err() {
        return None;
    }
    let _ = up.set_write_timeout(None);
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

/// Per-direction buffer size for [`splice`] (allocated once per connection).
const SPLICE_BUF: usize = 16 << 10;

/// Client-side stream driven by [`splice`] alongside the upstream `TcpStream` in a
/// single non-blocking `poll` / `WSAPoll` loop.
pub trait SpliceStream: Read + Write {
    /// Underlying TCP socket for OS readiness polling.
    fn socket(&self) -> &TcpStream;

    /// Switches the underlying socket between blocking and non-blocking mode.
    fn set_nonblocking(&mut self, nonblocking: bool) -> io::Result<()> {
        self.socket().set_nonblocking(nonblocking)
    }

    /// True if decrypted or buffered bytes can be read without waiting on the socket.
    fn has_buffered_read(&self) -> bool {
        false
    }

    /// True if encrypted bytes are queued in the stream's write buffer awaiting writability.
    fn wants_write(&self) -> bool {
        false
    }

    /// Flushes any queued encrypted bytes to the underlying socket without blocking.
    fn flush_write(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl SpliceStream for TcpStream {
    fn socket(&self) -> &TcpStream {
        self
    }
}

/// Fixed-capacity reusable byte buffer for one splice direction (zero per-packet allocs).
struct SpliceBuf {
    data: Vec<u8>,
    head: usize,
    tail: usize,
}

impl SpliceBuf {
    fn new(cap: usize) -> Self {
        Self {
            data: vec![0u8; cap],
            head: 0,
            tail: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    fn has_space(&self) -> bool {
        self.tail - self.head < self.data.len()
    }

    fn readable(&self) -> &[u8] {
        &self.data[self.head..self.tail]
    }

    fn consume(&mut self, n: usize) {
        self.head += n;
        if self.head == self.tail {
            self.head = 0;
            self.tail = 0;
        }
    }

    fn writable(&mut self) -> &mut [u8] {
        if self.tail == self.data.len() && self.head > 0 {
            let len = self.tail - self.head;
            self.data.copy_within(self.head..self.tail, 0);
            self.head = 0;
            self.tail = len;
        }
        &mut self.data[self.tail..]
    }

    fn produce(&mut self, n: usize) {
        self.tail += n;
    }
}

/// Copies both ways in a single non-blocking `poll` / `WSAPoll` loop until either side
/// closes and its buffered bytes flush.
pub fn splice(client: &mut impl SpliceStream, mut up: TcpStream) {
    let _ = client.socket().set_read_timeout(None);
    let _ = client.socket().set_write_timeout(None);
    let _ = up.set_read_timeout(None);
    let _ = up.set_write_timeout(None);
    if client.set_nonblocking(true).is_err() || up.set_nonblocking(true).is_err() {
        let _ = up.shutdown(Shutdown::Both);
        return;
    }

    let mut c2u = SpliceBuf::new(SPLICE_BUF);
    let mut u2c = SpliceBuf::new(SPLICE_BUF);
    let mut client_eof = false;
    let mut up_eof = false;
    let mut polled = false;
    let mut empty_polls = 0u32;

    'run: loop {
        let mut made_progress = false;

        while !client_eof && c2u.has_space() {
            match client.read(c2u.writable()) {
                Ok(0) => {
                    client_eof = true;
                    made_progress = true;
                    break;
                }
                Ok(n) => {
                    c2u.produce(n);
                    made_progress = true;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break 'run,
            }
        }

        while !c2u.is_empty() {
            match up.write(c2u.readable()) {
                Ok(0) => break 'run,
                Ok(n) => {
                    c2u.consume(n);
                    made_progress = true;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break 'run,
            }
        }

        while !up_eof && u2c.has_space() {
            match up.read(u2c.writable()) {
                Ok(0) => {
                    up_eof = true;
                    made_progress = true;
                    break;
                }
                Ok(n) => {
                    u2c.produce(n);
                    made_progress = true;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break 'run,
            }
        }

        loop {
            if client.wants_write() {
                match client.flush_write() {
                    Ok(()) => made_progress = true,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => break 'run,
                }
            }
            if u2c.is_empty() {
                break;
            }
            match client.write(u2c.readable()) {
                Ok(0) => break 'run,
                Ok(n) => {
                    u2c.consume(n);
                    made_progress = true;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break 'run,
            }
        }

        if (client_eof && c2u.is_empty()) || (up_eof && u2c.is_empty() && !client.wants_write()) {
            break;
        }

        if !client_eof && c2u.has_space() && client.has_buffered_read() {
            polled = false;
            empty_polls = 0;
            continue;
        }

        if made_progress {
            empty_polls = 0;
        } else if polled {
            // Guard against busy-spinning when WSAPoll reports persistent POLLHUP on a
            // half-closed socket while the opposite direction is backpressured (WouldBlock).
            empty_polls = empty_polls.saturating_add(1);
            if empty_polls >= 4 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        let want_client = PollInterest {
            read: !client_eof && c2u.has_space(),
            write: !u2c.is_empty() || client.wants_write(),
        };
        let want_up = PollInterest {
            read: !up_eof && u2c.has_space(),
            write: !c2u.is_empty(),
        };
        if !want_client.read && !want_client.write && !want_up.read && !want_up.write {
            break;
        }
        if poll_tcp_pair(client.socket(), want_client, &up, want_up, None).is_err() {
            break;
        }
        polled = true;
    }
    let _ = up.shutdown(Shutdown::Both);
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
        let base =
            std::env::temp_dir().join(format!("pp-photon-wss-detect-{}", std::process::id()));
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
}
