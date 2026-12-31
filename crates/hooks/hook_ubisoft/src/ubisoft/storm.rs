//! Ubisoft Services REST, OnlineConfigService, WebSocket notifications, and Storm
//! NAT/Echo + P2P relay + session stand-in.
//!
//! Strictly enforces `LEGAL.md`:
//! - Store, commerce, purchase, checkout, payment, wallet, catalog, pricing, credits,
//!   units, and subscription routes return `403 Forbidden`.
//! - Entitlement, inventory, ownership, reward, and unlock routes return `200 OK` with
//!   empty lists.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_protocol::json::Json;

use crate::https::Request;
use crate::util::ws::{
    OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT, frame, handshake_response, parse_frame,
};

use super::quazal;

/// Default Storm UDP NAT/Echo port (falls back to ephemeral if occupied).
pub const STORM_PORT_DEFAULT: u16 = 21037;

const MAX_RELAY_PEERS: usize = 64;
const RELAY_PEER_TTL: Duration = Duration::from_secs(60);

static STORM_UDP_PORT: AtomicU16 = AtomicU16::new(STORM_PORT_DEFAULT);

/// Returns the bound Storm UDP NAT/Echo port (or default before start).
pub fn storm_udp_port() -> u16 {
    STORM_UDP_PORT.load(Ordering::Relaxed)
}

struct RelayPeers {
    peers: HashMap<SocketAddr, Instant>,
    order: VecDeque<SocketAddr>,
}

impl RelayPeers {
    fn new() -> Self {
        Self {
            peers: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn record(&mut self, sender: SocketAddr) {
        self.record_at(sender, Instant::now());
    }

    fn record_at(&mut self, sender: SocketAddr, now: Instant) {
        if let Some(ts) = self.peers.get_mut(&sender)
            && now.saturating_duration_since(*ts) < RELAY_PEER_TTL
        {
            *ts = now;
        } else {
            let before = self.peers.len();
            self.peers
                .retain(|_, ts| now.saturating_duration_since(*ts) < RELAY_PEER_TTL);
            if self.peers.len() != before {
                self.order.retain(|addr| self.peers.contains_key(addr));
            }
            while self.peers.len() >= MAX_RELAY_PEERS {
                if let Some(old) = self.order.pop_front() {
                    self.peers.remove(&old);
                } else {
                    break;
                }
            }
            self.order.push_back(sender);
            self.peers.insert(sender, now);
        }
    }

    fn record_and_targets(&mut self, sender: SocketAddr) -> Vec<SocketAddr> {
        self.record_and_targets_at(sender, Instant::now())
    }

    fn record_and_targets_at(&mut self, sender: SocketAddr, now: Instant) -> Vec<SocketAddr> {
        self.record_at(sender, now);
        let mut targets = Vec::with_capacity(self.peers.len().saturating_sub(1));
        for (&addr, &ts) in &self.peers {
            if addr != sender && now.saturating_duration_since(ts) < RELAY_PEER_TTL {
                targets.push(addr);
            }
        }
        targets
    }
}

fn relay_peers() -> &'static Mutex<RelayPeers> {
    static RELAY: OnceLock<Mutex<RelayPeers>> = OnceLock::new();
    RELAY.get_or_init(|| Mutex::new("ubisoft.storm_relay", RelayPeers::new()))
}

/// Ensures the Storm UDP NAT/Echo responder is bound once on `ip` and registered
/// with `peerparty_core::own::udp`.
pub fn ensure_storm_udp(ip: Ipv4Addr) -> u16 {
    static STARTED: OnceLock<u16> = OnceLock::new();
    *STARTED.get_or_init(|| {
        let sock = UdpSocket::bind(SocketAddrV4::new(ip, STORM_PORT_DEFAULT))
            .or_else(|_| UdpSocket::bind(SocketAddrV4::new(ip, 0)));
        let sock = match sock {
            Ok(s) => s,
            Err(e) => {
                crate::log!("ubisoft storm udp bind failed on {ip}:{STORM_PORT_DEFAULT}: {e}");
                return 0;
            }
        };
        let port = match sock.local_addr() {
            Ok(addr) => addr.port(),
            Err(_) => return 0,
        };
        let builder = std::thread::Builder::new().name("peerparty-ubisoft-storm-udp".into());
        if let Err(e) = builder.spawn(move || serve_storm_udp(sock)) {
            crate::log!("ubisoft storm udp thread spawn failed: {e}");
            return 0;
        }
        peerparty_core::own::udp(port).forever();
        STORM_UDP_PORT.store(port, Ordering::Relaxed);
        crate::log!("ubisoft storm udp nat/echo on {ip}:{port}");
        port
    })
}

fn serve_storm_udp(sock: UdpSocket) {
    let mut buf = [0u8; 2048];
    loop {
        let (n, peer) = match sock.recv_from(&mut buf) {
            Ok(r) => r,
            Err(e) => {
                if !matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                continue;
            }
        };
        let Some(packet) = buf.get(..n) else {
            continue;
        };
        for (target, payload) in handle_storm_udp_relay(packet, peer) {
            let _ = sock.send_to(&payload, target);
        }
    }
}

/// Handles a single Storm UDP datagram, returning `(target, payload)` sends.
///
/// - NAT/Echo probes (`udp:/...`, `NAT...`, or short probes `<= 16` bytes) reply directly
///   to the sender with `udp:/address=<ip>;port=<port>\0`.
/// - Larger P2P packets are relayed to other active Storm peers (if any are registered)
///   in addition to echoing to the sender with observed `ip:port` appended when no peers
///   are registered yet. Relay targets are bounded by `MAX_RELAY_PEERS` and
///   `RELAY_PEER_TTL` on the local loopback/LAN listener; raw UDP carries no session auth
///   context to further partition peers.
pub fn handle_storm_udp_relay(packet: &[u8], peer: SocketAddr) -> Vec<(SocketAddr, Vec<u8>)> {
    if packet.is_empty() || packet.len() > 2048 {
        return Vec::new();
    }
    if packet.starts_with(b"udp:/") || packet.starts_with(b"NAT") || packet.len() <= 16 {
        relay_peers().lock().record(peer);
        return handle_storm_udp(packet, peer).map_or_else(Vec::new, |p| vec![(peer, p)]);
    }
    let targets = relay_peers().lock().record_and_targets(peer);
    if !targets.is_empty() {
        return targets.into_iter().map(|t| (t, packet.to_vec())).collect();
    }
    handle_storm_udp(packet, peer).map_or_else(Vec::new, |p| vec![(peer, p)])
}

/// Handles a single Storm / Quazal NAT-Echo UDP datagram.
///
/// - Rejects empty or oversized (`> 2048` bytes) datagrams.
/// - For text NAT echo probes (`udp:/...`, `NAT...`, or short probes `<= 16` bytes),
///   replies with the standard NUL-terminated `udp:/address=<ip>;port=<port>\0` string.
/// - For larger binary Storm probes, echoes the payload with the client's 4-byte IPv4
///   and 2-byte big-endian port appended.
pub fn handle_storm_udp(packet: &[u8], peer: SocketAddr) -> Option<Vec<u8>> {
    if packet.is_empty() || packet.len() > 2048 {
        return None;
    }
    let ipv4 = match peer.ip() {
        std::net::IpAddr::V4(v4) => v4,
        std::net::IpAddr::V6(_) => Ipv4Addr::LOCALHOST,
    };
    if packet.starts_with(b"udp:/") || packet.starts_with(b"NAT") || packet.len() <= 16 {
        let mut out = String::with_capacity(40);
        let _ = write!(out, "udp:/address={ipv4};port={}\0", peer.port());
        return Some(out.into_bytes());
    }
    let mut out = Vec::with_capacity(packet.len() + 6);
    out.extend_from_slice(packet);
    out.extend_from_slice(&ipv4.octets());
    out.extend_from_slice(&peer.port().to_be_bytes());
    Some(out)
}

fn send_ws_close<S: Write>(stream: &mut S, code: Option<u16>) {
    let payload = code.map(u16::to_be_bytes);
    let bytes: &[u8] = payload.as_ref().map_or(&[], <[u8; 2]>::as_slice);
    let _ = stream.write_all(&frame(OP_CLOSE, bytes));
    let _ = stream.flush();
}

/// Lightweight WebSocket upgrade handler for Ubisoft Services notification streams.
pub fn serve_ws<S: Read + Write>(
    mut stream: S,
    req: &Request,
    leftover: Vec<u8>,
    set_timeout: impl Fn(&S, Option<Duration>),
) {
    let Some(resp) = handshake_response(req, true) else {
        return;
    };
    if stream.write_all(resp.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }

    set_timeout(&stream, Some(Duration::from_millis(250)));
    let mut buf = leftover;
    let mut frag_op: u8 = 0;
    let mut frag_buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut last_activity = Instant::now();
    const MAX_BUF: usize = 64 * 1024;
    const IDLE_LIMIT: Duration = Duration::from_secs(120);

    loop {
        let mut cursor = 0;
        while let Some((fin, opcode, payload, consumed)) = buf.get(cursor..).and_then(parse_frame) {
            cursor += consumed;
            last_activity = Instant::now();
            match opcode {
                OP_PING => {
                    if payload.len() > 125 {
                        send_ws_close(&mut stream, Some(1002));
                        return;
                    }
                    let pong = frame(OP_PONG, &payload);
                    if stream.write_all(&pong).is_err() || stream.flush().is_err() {
                        return;
                    }
                }
                OP_PONG => {}
                OP_CLOSE => {
                    send_ws_close(&mut stream, None);
                    return;
                }
                0 | OP_TEXT | OP_BINARY => {
                    if (opcode == 0 && frag_op == 0) || (opcode != 0 && frag_op != 0) {
                        send_ws_close(&mut stream, Some(1002));
                        return;
                    }
                    if opcode != 0 {
                        frag_op = opcode;
                        frag_buf.clear();
                    }
                    if frag_buf.len().saturating_add(payload.len()) > MAX_BUF {
                        send_ws_close(&mut stream, Some(1009));
                        return;
                    }
                    frag_buf.extend_from_slice(&payload);
                    if fin {
                        frag_buf.clear();
                        frag_op = 0;
                    }
                }
                _ => {
                    send_ws_close(&mut stream, Some(1002));
                    return;
                }
            }
        }
        if cursor == buf.len() {
            buf.clear();
        } else if cursor > 0 {
            buf.drain(..cursor);
        }
        if buf.len() > MAX_BUF {
            send_ws_close(&mut stream, Some(1009));
            return;
        }
        if last_activity.elapsed() > IDLE_LIMIT {
            return;
        }
        match stream.read(&mut tmp) {
            Ok(0) => return,
            Ok(n) => {
                if buf.len().saturating_add(n) > MAX_BUF {
                    send_ws_close(&mut stream, Some(1009));
                    return;
                }
                if let Some(chunk) = tmp.get(..n) {
                    buf.extend_from_slice(chunk);
                }
                last_activity = Instant::now();
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return,
        }
    }
}

/// Dispatches Ubisoft Services REST, OnlineConfigService, and Storm HTTP/HTTPS requests.
pub fn handle_http(
    req: &Request,
    server_ip: Ipv4Addr,
    auth_port: u16,
    storm_port: u16,
) -> (u16, String) {
    let path_only = req.path.split('?').next().unwrap_or(req.path.as_str());
    let lower = path_only.to_ascii_lowercase();
    let (norm, has_nul) = peerparty_hook_rt::util::http::normalize_refusal_path(&req.path);
    let method = req.method.to_ascii_uppercase();
    // Where other players reach this PC. PeerParty's own servers listen on `server_ip` only
    // (this copy's loopback address): the URLs of those give the game that one.
    let lan_ip = super::reachable_lan_ip(server_ip);

    if crate::config::HookConfig::global().log.ubisoft_trace {
        crate::log!("ubisoft http {method} {path_only}");
    }

    // 1. Store / commerce / subscription / wallet endpoints: strictly forbidden (LEGAL.md).
    if has_nul || is_store_path(&norm) || (norm != lower && is_store_path(&lower)) {
        return (
            403,
            r#"{"errorCode":403,"message":"Store and commerce endpoints are disabled on LAN"}"#
                .to_string(),
        );
    }

    // 2. Entitlement / ownership / inventory / reward / unlock endpoints: strictly empty (LEGAL.md).
    if is_entitlement_path(&norm) || (norm != lower && is_entitlement_path(&lower)) {
        return (
            200,
            r#"{"entitlements":[],"items":[],"rewards":[],"unlocks":[],"actions":[]}"#.to_string(),
        );
    }

    // 3. OnlineConfigService (Quazal bootstrap config).
    if lower.contains("onlineconfigservice") || lower.contains("getonlineconfig") {
        let sandbox_url = format!("prudp:/address={server_ip};port={auth_port}");
        let ws_url = format!("https://{server_ip}/");
        let mut body = String::with_capacity(192 + sandbox_url.len() + ws_url.len());
        body.push_str(r#"[{"Name":"SandboxUrl","Values":["#);
        crate::util::json::push_json_str(&mut body, &sandbox_url);
        body.push_str(r#"]},{"Name":"SandboxUrlWS","Values":["#);
        crate::util::json::push_json_str(&mut body, &ws_url);
        body.push_str(r#"]},{"Name":"uplay_DownloadIndexUrl","Values":[]},{"Name":"ConnectionTimeout","Values":["30000"]}]"#);
        return (200, body);
    }

    // 4. Ubisoft Services v2/v3 session creation & teardown.
    if lower.ends_with("/profiles/sessions") {
        if method == "DELETE" {
            return (200, "{}".to_string());
        }
        return (200, build_session_json(req, lan_ip));
    }

    // 5. Friends list (returns PeerParty LAN peers).
    if lower.contains("/friends") {
        return (200, build_friends_json());
    }

    // 6. Profiles (`/v3/profiles/me`, `/v3/profiles`, `/v2/profiles`).
    if lower.ends_with("/profiles/me") {
        let uuid = quazal::local_profile_uuid();
        let name = quazal::local_player_name();
        return (200, build_profile_obj(&uuid, &name));
    }
    if lower.ends_with("/profiles") || lower.contains("/profiles/") && !lower.contains("/sessions")
    {
        return (200, build_profiles_list_json());
    }

    // 7. Storm / Ubisoft matchmaking sessions CRUD.
    if lower.contains("/sessions") {
        return handle_storm_sessions(&method, path_only, req, lan_ip, storm_port);
    }

    // 8. Storm NAT / Relay discovery endpoints.
    if lower.contains("/nat") || lower.contains("/relay") || lower.contains("/storm") {
        let nat_url = format!("udp:/address={server_ip};port={storm_port}");
        let mut body = String::with_capacity(96 + nat_url.len() * 2);
        let _ = write!(
            body,
            r#"{{"natType":"Open","address":"{lan_ip}","port":{storm_port},"relayUrl":"#
        );
        crate::util::json::push_json_str(&mut body, &nat_url);
        body.push_str(r#","echoUrl":"#);
        crate::util::json::push_json_str(&mut body, &nat_url);
        body.push('}');
        return (200, body);
    }

    // 9. Application / space parameters & richer configuration.
    if lower.starts_with("/v1/applications/") && lower.ends_with("/parameters")
        || lower.starts_with("/v1/spaces/") && lower.ends_with("/parameters")
        || lower.contains("/parameters")
    {
        let sandbox_url = format!("prudp:/address={server_ip};port={auth_port}");
        let ws_url = format!("wss://{server_ip}/v1/notifications");
        let mut body = String::with_capacity(192 + sandbox_url.len() + ws_url.len());
        body.push_str(r#"{"parameters":{"SandboxUrl":"#);
        crate::util::json::push_json_str(&mut body, &sandbox_url);
        body.push_str(r#","WebSocketUrl":"#);
        crate::util::json::push_json_str(&mut body, &ws_url);
        let _ = write!(
            body,
            r#","StormPort":{storm_port},"ConnectionTimeout":30000,"Features":["matchmaking","sessions","presence"]}}}}"#
        );
        return (200, body);
    }
    if lower.contains("/configuration") {
        let sandbox_url = format!("prudp:/address={server_ip};port={auth_port}");
        let ws_url = format!("wss://{server_ip}/v1/notifications");
        let nat_url = format!("udp:/address={server_ip};port={storm_port}");
        let mut body =
            String::with_capacity(240 + sandbox_url.len() + ws_url.len() + nat_url.len());
        body.push_str(r#"{"configuration":{"sandboxUrl":"#);
        crate::util::json::push_json_str(&mut body, &sandbox_url);
        body.push_str(r#","websocketUrl":"#);
        crate::util::json::push_json_str(&mut body, &ws_url);
        body.push_str(r#","natRelayUrl":"#);
        crate::util::json::push_json_str(&mut body, &nat_url);
        body.push_str(r#","features":{"multiplayer":true,"matchmaking":true,"presence":true,"store":false},"events":{"enabled":false},"gatewayResources":{}}}"#);
        return (200, body);
    }

    // Generic OK for ancillary health / entity / sandbox checks on Ubisoft multiplayer hosts.
    (200, "{}".to_string())
}

fn is_store_path(lower: &str) -> bool {
    lower.split('/').filter(|s| !s.is_empty()).any(|seg| {
        matches!(
            seg,
            "store"
                | "commerce"
                | "offers"
                | "catalog"
                | "pricing"
                | "credits"
                | "units"
                | "purchase"
                | "checkout"
                | "payment"
                | "wallet"
                | "billing"
                | "subscription"
                | "subscriptions"
                | "orders"
                | "cart"
        )
    })
}

fn is_entitlement_path(lower: &str) -> bool {
    lower.split('/').filter(|s| !s.is_empty()).any(|seg| {
        matches!(
            seg,
            "entitlement"
                | "entitlements"
                | "inventory"
                | "ownership"
                | "reward"
                | "rewards"
                | "unlock"
                | "unlocks"
                | "dlc"
                | "license"
                | "licenses"
                | "actions"
                | "club"
        )
    })
}

fn build_session_json(req: &Request, server_ip: Ipv4Addr) -> String {
    let uuid = quazal::local_profile_uuid();
    let name = quazal::local_player_name();
    let app_id = req
        .header("Ubi-AppId")
        .filter(|v| !v.trim().is_empty())
        .unwrap_or("00000000-0000-0000-0000-000000000000");
    let ticket = format!("PP_UBI_TICKET_{uuid}");
    let session_id = format!("pp-ubi-sess-{uuid}");
    let session_key = "UFBfVUJJX1NFU1NJT05fS0VZ";
    let mut out = String::with_capacity(
        384 + ticket.len() + uuid.len() * 2 + name.len() + app_id.len() + session_id.len(),
    );
    out.push_str(r#"{"platformType":"uplay","ticket":"#);
    crate::util::json::push_json_str(&mut out, &ticket);
    out.push_str(r#","twoFactorAuthenticationTicket":null,"profileId":"#);
    crate::util::json::push_json_str(&mut out, &uuid);
    out.push_str(r#","userId":"#);
    crate::util::json::push_json_str(&mut out, &uuid);
    out.push_str(r#","nameOnPlatform":"#);
    crate::util::json::push_json_str(&mut out, &name);
    out.push_str(r#","environment":"Prod","expiration":"2099-01-01T00:00:00.0000000Z","spaceId":"#);
    crate::util::json::push_json_str(&mut out, app_id);
    let _ = write!(
        out,
        r#","clientIp":"{server_ip}","clientIpCountry":"US","serverTime":"2026-01-01T00:00:00.0000000Z","sessionId":"#
    );
    crate::util::json::push_json_str(&mut out, &session_id);
    out.push_str(r#","sessionKey":"#);
    crate::util::json::push_json_str(&mut out, session_key);
    out.push_str(r#","rememberMeTicket":null}"#);
    out
}

fn build_profile_obj(uuid: &str, name: &str) -> String {
    format!(
        r#"{{"profileId":{},"userId":{},"platformType":"uplay","idOnPlatform":{},"nameOnPlatform":{}}}"#,
        crate::util::json::Json::str(uuid),
        crate::util::json::Json::str(uuid),
        crate::util::json::Json::str(uuid),
        crate::util::json::Json::str(name),
    )
}

fn build_profiles_list_json() -> String {
    let mut entries = vec![build_profile_obj(
        &quazal::local_profile_uuid(),
        &quazal::local_player_name(),
    )];
    if let Some(lan) = crate::net::lan_if_started() {
        for (peer, name) in lan.peers() {
            let uuid = quazal::uuid_from_peer(peer);
            entries.push(build_profile_obj(&uuid, &name));
        }
    }
    format!(r#"{{"profiles":[{}]}}"#, entries.join(","))
}

fn build_friends_json() -> String {
    let mut entries = Vec::new();
    if let Some(lan) = crate::net::lan_if_started() {
        for (peer, name) in lan.peers() {
            let uuid = quazal::uuid_from_peer(peer);
            let pid = quazal::pid_from_peer(peer);
            entries.push(format!(
                r#"{{"pid":{pid},"profileId":{},"nameOnPlatform":{},"state":"Friends"}}"#,
                crate::util::json::Json::str(&uuid),
                crate::util::json::Json::str(&name),
            ));
        }
    }
    format!(r#"{{"friends":[{}]}}"#, entries.join(","))
}

enum SessionRef {
    Numeric(u32),
    Uuid(String),
}

fn is_uuid_like(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn extract_session_ref(path: &str) -> Option<(SessionRef, Option<u32>)> {
    let mut segs = path.split('/').filter(|s| !s.is_empty());
    let _ = segs.find(|s| s.eq_ignore_ascii_case("sessions"))?;
    let id_seg = segs.next()?;
    let session_ref = if let Ok(n) = id_seg.parse::<u32>() {
        SessionRef::Numeric(n)
    } else if is_uuid_like(id_seg) {
        SessionRef::Uuid(id_seg.to_ascii_lowercase())
    } else {
        return None;
    };
    let target_player = if segs
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("players"))
    {
        segs.next().and_then(|p| p.parse::<u32>().ok())
    } else {
        None
    };
    Some((session_ref, target_player))
}

fn resolve_session_ref(sref: &SessionRef) -> Option<u32> {
    match sref {
        SessionRef::Numeric(n) => Some(*n),
        SessionRef::Uuid(u) => quazal::resolve_session_uuid(u),
    }
}

fn handle_storm_sessions(
    method: &str,
    path: &str,
    req: &Request,
    lan_ip: Ipv4Addr,
    storm_port: u16,
) -> (u16, String) {
    let default_url = format!("udp:/address={lan_ip};port={storm_port}");
    let parsed_ref = extract_session_ref(path);
    let trailing_id = parsed_ref
        .as_ref()
        .and_then(|(r, _)| resolve_session_ref(r));
    let target_player = parsed_ref.as_ref().and_then(|(_, p)| *p);

    match method {
        "POST" => {
            if parsed_ref.is_some() {
                let Some(sid) = trailing_id else {
                    return (
                        404,
                        r#"{"errorCode":404,"message":"Session not found"}"#.to_string(),
                    );
                };
                let pid = quazal::local_pid();
                return match quazal::join_session(sid, pid) {
                    Some(rec) => (200, render_session_json(&rec)),
                    None => (
                        404,
                        r#"{"errorCode":404,"message":"Session not found"}"#.to_string(),
                    ),
                };
            }
            let body_text = String::from_utf8_lossy(&req.body);
            let parsed = Json::parse(&body_text);
            let name = parsed
                .as_ref()
                .and_then(|j| j.get("name").as_str().map(str::to_string))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "LAN Session".to_string());
            let type_id = parsed
                .as_ref()
                .and_then(|j| j.get("typeId").as_u64())
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(1);
            let max_players = parsed
                .as_ref()
                .and_then(|j| j.get("maxPlayers").as_u64())
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(8);
            let host_url = parsed
                .as_ref()
                .and_then(|j| j.get("hostPeerUrl").as_str().map(str::to_string))
                .filter(|s| !s.is_empty())
                .map(|u| super::sanitize_host_url(&u, lan_ip))
                .unwrap_or(default_url);
            let session_uuid = parsed
                .as_ref()
                .and_then(|j| j.get("sessionUuid").as_str().map(str::to_string))
                .filter(|s| is_uuid_like(s))
                .map(|s| s.to_ascii_lowercase());
            let mut attrs = HashMap::new();
            if let Some(obj) = parsed.as_ref().map(|j| j.get("attributes").as_obj()) {
                for (k, v) in obj.iter().take(16) {
                    if let Some(sv) = v.as_str() {
                        attrs.insert(k.clone(), sv.to_string());
                    }
                }
            }
            let rec = quazal::create_session_with_host(
                type_id,
                name,
                max_players,
                quazal::local_pid(),
                host_url,
                attrs,
                session_uuid,
            );
            (201, render_session_json(&rec))
        }
        "PUT" | "PATCH" => {
            if parsed_ref.is_none() {
                return (
                    400,
                    r#"{"errorCode":400,"message":"Missing session ID"}"#.to_string(),
                );
            }
            let Some(sid) = trailing_id else {
                return (
                    404,
                    r#"{"errorCode":404,"message":"Session not found"}"#.to_string(),
                );
            };
            let body_text = String::from_utf8_lossy(&req.body);
            let parsed = Json::parse(&body_text);
            let name = parsed
                .as_ref()
                .and_then(|j| j.get("name").as_str().map(str::to_string));
            let mut attrs = HashMap::new();
            if let Some(obj) = parsed.as_ref().map(|j| j.get("attributes").as_obj()) {
                for (k, v) in obj.iter().take(16) {
                    if let Some(sv) = v.as_str() {
                        attrs.insert(k.clone(), sv.to_string());
                    }
                }
            }
            match quazal::update_session(sid, quazal::local_pid(), name, attrs) {
                Some(rec) => (200, render_session_json(&rec)),
                None => (
                    404,
                    r#"{"errorCode":404,"message":"Session not found"}"#.to_string(),
                ),
            }
        }
        "DELETE" => {
            if parsed_ref.is_none() {
                return (
                    400,
                    r#"{"errorCode":400,"message":"Missing session ID"}"#.to_string(),
                );
            }
            let Some(sid) = trailing_id else {
                return (
                    404,
                    r#"{"errorCode":404,"message":"Session not found"}"#.to_string(),
                );
            };
            if let Some(pid) = target_player {
                if quazal::remove_player_from_session(sid, quazal::local_pid(), pid).is_err() {
                    return (
                        403,
                        r#"{"errorCode":403,"message":"Forbidden"}"#.to_string(),
                    );
                }
            } else {
                let _ = quazal::leave_session(sid, quazal::local_pid(), true);
            }
            (200, "{}".to_string())
        }
        _ => {
            if let Some((ref sref, _)) = parsed_ref {
                return match resolve_session_ref(sref).and_then(quazal::find_session) {
                    Some(rec) => (200, render_session_json(&rec)),
                    None => (
                        404,
                        r#"{"errorCode":404,"message":"Session not found"}"#.to_string(),
                    ),
                };
            }
            let list: Vec<String> = quazal::search_sessions(None)
                .iter()
                .map(render_session_json)
                .collect();
            (200, format!(r#"{{"sessions":[{}]}}"#, list.join(",")))
        }
    }
}

fn render_session_json(rec: &quazal::SessionRecord) -> String {
    let mut attr_pairs: Vec<(&str, &str)> = rec
        .attrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    attr_pairs.sort_unstable_by_key(|(k, _)| *k);

    let est_attrs: usize = attr_pairs.iter().map(|(k, v)| k.len() + v.len() + 6).sum();
    let est_uuid = rec.session_uuid.as_ref().map_or(0, |u| u.len() + 18);
    let cap = 128
        + rec.name.len()
        + rec.host_url.len()
        + rec.participants.len() * 11
        + est_attrs
        + est_uuid;
    let mut out = String::with_capacity(cap);

    let _ = write!(
        out,
        r#"{{"sessionId":{},"typeId":{},"name":"#,
        rec.session_id, rec.type_id
    );
    crate::util::json::push_json_str(&mut out, &rec.name);
    let _ = write!(out, r#","hostPid":{},"hostPeerUrl":"#, rec.host_pid);
    crate::util::json::push_json_str(&mut out, &rec.host_url);
    let _ = write!(out, r#","maxPlayers":{},"players":["#, rec.max_players);
    for (i, pid) in rec.participants.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{pid}");
    }
    out.push_str(r#"],"attributes":{"#);
    for (i, (k, v)) in attr_pairs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        crate::util::json::push_json_str(&mut out, k);
        out.push(':');
        crate::util::json::push_json_str(&mut out, v);
    }
    out.push('}');
    if let Some(ref u) = rec.session_uuid {
        out.push_str(r#","sessionUuid":"#);
        crate::util::json::push_json_str(&mut out, u);
    }
    out.push('}');
    out
}

#[cfg(test)]
#[path = "storm_tests.rs"]
mod ws_tests;
