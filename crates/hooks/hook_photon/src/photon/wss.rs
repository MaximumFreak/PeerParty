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
    let assemblies = crate::util::local_store::read_to_string_bounded(
        &data.join("ScriptingAssemblies.json"),
        4 * 1024 * 1024,
    )
    .ok()?;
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

fn build_request_bytes(
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    pending: &[u8],
    strip_wss: bool,
    add_wss: bool,
) -> Vec<u8> {
    let mut cap =
        method.len() + 1 + path.len() + " HTTP/1.1\r\n".len() + 2 + body.len() + pending.len();
    for (k, v) in headers {
        if strip_wss && k.eq_ignore_ascii_case(INTERNAL_WSS_HEADER) {
            continue;
        }
        cap += k.len() + 2 + v.len() + 2;
    }
    if add_wss {
        cap += INTERNAL_WSS_HEADER.len() + ": 1\r\n".len();
    }
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(method.as_bytes());
    out.push(b' ');
    out.extend_from_slice(path.as_bytes());
    out.extend_from_slice(b" HTTP/1.1\r\n");
    for (k, v) in headers {
        if strip_wss && k.eq_ignore_ascii_case(INTERNAL_WSS_HEADER) {
            continue;
        }
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(v.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    if add_wss {
        out.extend_from_slice(INTERNAL_WSS_HEADER.as_bytes());
        out.extend_from_slice(b": 1\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out.extend_from_slice(pending);
    out
}

/// The upgrade request again, as the client sent it.
pub fn request_bytes(
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Vec<u8> {
    build_request_bytes(method, path, headers, body, &[], false, false)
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
    build_request_bytes(method, path, headers, body, pending, true, wss)
}

/// Connects to the Photon host's plain WebSocket port and forwards the upgrade request +
/// any already-buffered bytes, returning the upstream socket ready for `splice`.
/// Set `wss` to `false` for cleartext `ws://` upgrades (e.g. legacy port 80).
pub fn connect_upstream(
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
    if peerparty_core::redact::is_local(ip) {
        ip.to_string()
    } else {
        "an internet address".to_string()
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
        self.data.get(self.head..self.tail).unwrap_or(&[])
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
        self.data.get_mut(self.tail..).unwrap_or(&mut [])
    }

    fn produce(&mut self, n: usize) {
        self.tail += n;
    }
}

/// Drains available bytes from `src` into `buf`. Returns `false` on fatal error.
fn drain_read(
    src: &mut impl Read,
    buf: &mut SpliceBuf,
    eof: &mut bool,
    made_progress: &mut bool,
) -> bool {
    while !*eof && buf.has_space() {
        match src.read(buf.writable()) {
            Ok(0) => {
                *eof = true;
                *made_progress = true;
                break;
            }
            Ok(n) => {
                buf.produce(n);
                *made_progress = true;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(_) => return false,
        }
    }
    true
}

enum Drain {
    Done,
    Blocked,
    Closed,
}

/// Flushes buffered bytes from `buf` into `dst`.
fn drain_write(dst: &mut impl Write, buf: &mut SpliceBuf, made_progress: &mut bool) -> Drain {
    while !buf.is_empty() {
        match dst.write(buf.readable()) {
            Ok(0) => return Drain::Closed,
            Ok(n) => {
                buf.consume(n);
                *made_progress = true;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Drain::Blocked,
            Err(_) => return Drain::Closed,
        }
    }
    Drain::Done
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

        if !drain_read(client, &mut c2u, &mut client_eof, &mut made_progress)
            || matches!(
                drain_write(&mut up, &mut c2u, &mut made_progress),
                Drain::Closed
            )
            || !drain_read(&mut up, &mut u2c, &mut up_eof, &mut made_progress)
        {
            break 'run;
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
            match drain_write(client, &mut u2c, &mut made_progress) {
                Drain::Done => {
                    if !client.wants_write() {
                        break;
                    }
                }
                Drain::Blocked => break,
                Drain::Closed => break 'run,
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
mod tests;
