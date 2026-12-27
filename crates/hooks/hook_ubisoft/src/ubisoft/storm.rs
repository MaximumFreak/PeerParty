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

    fn record_and_targets(&mut self, sender: SocketAddr) -> Vec<SocketAddr> {
        let now = Instant::now();
        self.peers
            .retain(|_, ts| now.saturating_duration_since(*ts) < RELAY_PEER_TTL);
        self.order.retain(|addr| self.peers.contains_key(addr));

        if !self.peers.contains_key(&sender) {
            while self.peers.len() >= MAX_RELAY_PEERS {
                if let Some(old) = self.order.pop_front() {
                    self.peers.remove(&old);
                } else {
                    break;
                }
            }
            self.order.push_back(sender);
        }
        self.peers.insert(sender, now);
        self.peers
            .keys()
            .copied()
            .filter(|&addr| addr != sender)
            .collect()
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
        let Ok((n, peer)) = sock.recv_from(&mut buf) else {
            continue;
        };
        for (target, payload) in handle_storm_udp_relay(&buf[..n], peer) {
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
        let _ = relay_peers().lock().record_and_targets(peer);
        return handle_storm_udp(packet, peer)
            .into_iter()
            .map(|p| (peer, p))
            .collect();
    }
    let targets = relay_peers().lock().record_and_targets(peer);
    if !targets.is_empty() {
        return targets.into_iter().map(|t| (t, packet.to_vec())).collect();
    }
    handle_storm_udp(packet, peer)
        .into_iter()
        .map(|p| (peer, p))
        .collect()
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
        let mut out = format!("udp:/address={ipv4};port={}", peer.port()).into_bytes();
        out.push(0u8);
        return Some(out);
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
        while let Some((fin, opcode, payload, consumed)) = parse_frame(&buf) {
            buf.drain(..consumed);
            last_activity = Instant::now();
            match opcode {
                OP_PING => {
                    if payload.len() > 125 {
                        send_ws_close(&mut stream, None);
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
                _ => {}
            }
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
                buf.extend_from_slice(&tmp[..n]);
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
    let method = req.method.to_ascii_uppercase();
    // Where other players reach this PC. PeerParty's own servers listen on `server_ip` only
    // (this copy's loopback address): the URLs of those give the game that one.
    let lan_ip = super::reachable_lan_ip(server_ip);

    if crate::config::HookConfig::global().log.ubisoft_trace {
        crate::log!("ubisoft http {method} {path_only}");
    }

    // 1. Store / commerce / subscription / wallet endpoints: strictly forbidden (LEGAL.md).
    if is_store_path(&lower) {
        return (
            403,
            r#"{"errorCode":403,"message":"Store and commerce endpoints are disabled on LAN"}"#
                .to_string(),
        );
    }

    // 2. Entitlement / ownership / inventory / reward / unlock endpoints: strictly empty (LEGAL.md).
    if is_entitlement_path(&lower) {
        return (
            200,
            r#"{"entitlements":[],"items":[],"rewards":[],"unlocks":[],"actions":[]}"#.to_string(),
        );
    }

    // 3. OnlineConfigService (Quazal bootstrap config).
    if lower.contains("onlineconfigservice") || lower.contains("getonlineconfig") {
        let sandbox_url = format!("prudp:/address={server_ip};port={auth_port}");
        let ws_url = format!("https://{server_ip}/");
        let body = format!(
            r#"[{{"Name":"SandboxUrl","Values":[{}]}},{{"Name":"SandboxUrlWS","Values":[{}]}},{{"Name":"uplay_DownloadIndexUrl","Values":[]}},{{"Name":"ConnectionTimeout","Values":["30000"]}}]"#,
            json_str(&sandbox_url),
            json_str(&ws_url)
        );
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
        let body = format!(
            r#"{{"natType":"Open","address":{},"port":{},"relayUrl":{},"echoUrl":{}}}"#,
            json_str(&lan_ip.to_string()),
            storm_port,
            json_str(&nat_url),
            json_str(&nat_url)
        );
        return (200, body);
    }

    // 9. Application / space parameters & richer configuration.
    if lower.starts_with("/v1/applications/") && lower.ends_with("/parameters")
        || lower.starts_with("/v1/spaces/") && lower.ends_with("/parameters")
        || lower.contains("/parameters")
    {
        let sandbox_url = format!("prudp:/address={server_ip};port={auth_port}");
        let ws_url = format!("wss://{server_ip}/v1/notifications");
        let body = format!(
            r#"{{"parameters":{{"SandboxUrl":{},"WebSocketUrl":{},"StormPort":{},"ConnectionTimeout":30000,"Features":["matchmaking","sessions","presence"]}}}}"#,
            json_str(&sandbox_url),
            json_str(&ws_url),
            storm_port
        );
        return (200, body);
    }
    if lower.contains("/configuration") {
        let sandbox_url = format!("prudp:/address={server_ip};port={auth_port}");
        let ws_url = format!("wss://{server_ip}/v1/notifications");
        let nat_url = format!("udp:/address={server_ip};port={storm_port}");
        let body = format!(
            r#"{{"configuration":{{"sandboxUrl":{},"websocketUrl":{},"natRelayUrl":{},"features":{{"multiplayer":true,"matchmaking":true,"presence":true,"store":false}},"events":{{"enabled":false}},"gatewayResources":{{}}}}}}"#,
            json_str(&sandbox_url),
            json_str(&ws_url),
            json_str(&nat_url),
        );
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
    format!(
        r#"{{"platformType":"uplay","ticket":{},"twoFactorAuthenticationTicket":null,"profileId":{},"userId":{},"nameOnPlatform":{},"environment":"Prod","expiration":"2099-01-01T00:00:00.0000000Z","spaceId":{},"clientIp":{},"clientIpCountry":"US","serverTime":"2026-01-01T00:00:00.0000000Z","sessionId":{},"sessionKey":{},"rememberMeTicket":null}}"#,
        json_str(&ticket),
        json_str(&uuid),
        json_str(&uuid),
        json_str(&name),
        json_str(app_id),
        json_str(&server_ip.to_string()),
        json_str(&session_id),
        json_str(session_key),
    )
}

fn build_profile_obj(uuid: &str, name: &str) -> String {
    format!(
        r#"{{"profileId":{},"userId":{},"platformType":"uplay","idOnPlatform":{},"nameOnPlatform":{}}}"#,
        json_str(uuid),
        json_str(uuid),
        json_str(uuid),
        json_str(name),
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
                json_str(&uuid),
                json_str(&name),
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
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let idx = segs
        .iter()
        .position(|s| s.eq_ignore_ascii_case("sessions"))?;
    let id_seg = *segs.get(idx + 1)?;
    let session_ref = if let Ok(n) = id_seg.parse::<u32>() {
        SessionRef::Numeric(n)
    } else if is_uuid_like(id_seg) {
        SessionRef::Uuid(id_seg.to_ascii_lowercase())
    } else {
        return None;
    };
    let target_player = if segs
        .get(idx + 2)
        .is_some_and(|s| s.eq_ignore_ascii_case("players"))
    {
        segs.get(idx + 3).and_then(|p| p.parse::<u32>().ok())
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
            match quazal::update_session(sid, name, attrs) {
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
                let _ = quazal::remove_player_from_session(sid, pid);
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
    escape_json_into(&mut out, &rec.name);
    let _ = write!(out, r#","hostPid":{},"hostPeerUrl":"#, rec.host_pid);
    escape_json_into(&mut out, &rec.host_url);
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
        escape_json_into(&mut out, k);
        out.push(':');
        escape_json_into(&mut out, v);
    }
    out.push('}');
    if let Some(ref u) = rec.session_uuid {
        out.push_str(r#","sessionUuid":"#);
        escape_json_into(&mut out, u);
    }
    out.push('}');
    out
}

fn escape_json_into(out: &mut String, s: &str) {
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0;
    // Scan raw bytes for `"`, `\`, or ASCII control bytes (< 0x20). All three are ASCII (< 0x80),
    // so they cannot appear inside a multi-byte UTF-8 sequence and every slice boundary stays valid.
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0..0x20 => {
                if start < i {
                    out.push_str(&s[start..i]);
                }
                let _ = write!(out, "\\u{b:04x}");
                start = i + 1;
                continue;
            }
            _ => continue,
        };
        if start < i {
            out.push_str(&s[start..i]);
        }
        out.push_str(esc);
        start = i + 1;
    }
    if start < bytes.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

fn json_str(s: &str) -> String {
    Json::Str(s.to_string()).to_string()
}

#[cfg(test)]
mod ws_tests {
    use super::*;

    struct Duplex {
        rx: io::Cursor<Vec<u8>>,
        tx: Vec<u8>,
        flushes: usize,
    }

    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.rx.read(buf)
        }
    }

    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.tx.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    fn ws_req() -> Request {
        Request {
            method: "GET".into(),
            path: "/v1/notifications".into(),
            headers: vec![(
                "Sec-WebSocket-Key".into(),
                "dGhlIHNhbXBsZSBub25jZQ==".into(),
            )],
            body: Vec::new(),
        }
    }

    #[test]
    fn orphan_continuation_closes_with_1002_and_flushes() {
        let mut sock = Duplex {
            rx: io::Cursor::new(Vec::new()),
            tx: Vec::new(),
            flushes: 0,
        };
        serve_ws(&mut sock, &ws_req(), frame(0, b"stray"), |_, _| {});
        assert!(sock.flushes >= 2);
        let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
        let (fin, op, payload, _) = parse_frame(&sock.tx[head_end..]).expect("close");
        assert!(fin);
        assert_eq!(op, OP_CLOSE);
        assert_eq!(payload, 1002u16.to_be_bytes());
    }

    #[test]
    fn oversized_ping_closes_with_flush() {
        let mut sock = Duplex {
            rx: io::Cursor::new(Vec::new()),
            tx: Vec::new(),
            flushes: 0,
        };
        serve_ws(&mut sock, &ws_req(), frame(OP_PING, &[1u8; 126]), |_, _| {});
        assert!(sock.flushes >= 2);
        let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
        let (fin, op, _, _) = parse_frame(&sock.tx[head_end..]).expect("close");
        assert!(fin);
        assert_eq!(op, OP_CLOSE);
    }

    #[test]
    fn fragmented_message_reassembles_then_answers_ping() {
        let mut pending = vec![0x01, 3]; // FIN=0, OP_TEXT
        pending.extend_from_slice(b"abc");
        pending.extend_from_slice(&[0x80, 3]); // FIN=1, OP_CONT
        pending.extend_from_slice(b"def");
        pending.extend_from_slice(&frame(OP_PING, b"ok"));
        pending.extend_from_slice(&frame(OP_CLOSE, &[]));
        let mut sock = Duplex {
            rx: io::Cursor::new(Vec::new()),
            tx: Vec::new(),
            flushes: 0,
        };
        serve_ws(&mut sock, &ws_req(), pending, |_, _| {});
        assert!(sock.flushes >= 3);
        let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
        let (fin1, op1, p1, n1) = parse_frame(&sock.tx[head_end..]).expect("pong");
        assert!(fin1);
        assert_eq!((op1, p1.as_slice()), (OP_PONG, b"ok".as_slice()));
        let (fin2, op2, _, _) = parse_frame(&sock.tx[head_end + n1..]).expect("close");
        assert!(fin2);
        assert_eq!(op2, OP_CLOSE);
    }

    #[test]
    fn interleaved_data_frame_closes_with_1002_and_flushes() {
        let mut pending = vec![0x01, 3]; // FIN=0, OP_TEXT
        pending.extend_from_slice(b"abc");
        pending.extend_from_slice(&frame(OP_BINARY, b"interleaved"));
        let mut sock = Duplex {
            rx: io::Cursor::new(Vec::new()),
            tx: Vec::new(),
            flushes: 0,
        };
        serve_ws(&mut sock, &ws_req(), pending, |_, _| {});
        assert!(sock.flushes >= 2);
        let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
        let (fin, op, payload, _) = parse_frame(&sock.tx[head_end..]).expect("close");
        assert!(fin);
        assert_eq!(op, OP_CLOSE);
        assert_eq!(payload, 1002u16.to_be_bytes());
    }

    #[test]
    fn is_store_path_matches_whole_segments_only() {
        assert!(is_store_path("/v1/store/items"));
        assert!(is_store_path("/v2/commerce"));
        assert!(is_store_path("/v1/users/me/wallet/balance"));
        assert!(is_store_path("/checkout"));
        assert!(is_store_path("/v1/subscriptions/active"));
        assert!(!is_store_path("/v1/storefront_meta"));
        assert!(!is_store_path("/v1/catalogs_info"));
        assert!(!is_store_path("/v1/orders_history"));
        assert!(!is_store_path("/v1/profiles/sessions"));
    }

    #[test]
    fn render_session_json_parity_and_escaping() {
        let mut cases: Vec<String> = [
            "",
            "plain ascii 123",
            "quote\"slash\\nl\ncr\rtab\t",
            "café 日本語 🎮",
            "mix\x00\x08\x0c\x1f\"\\✓",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        cases.extend((0u8..0x20).map(|b| (b as char).to_string()));
        let mut buf = String::new();
        for s in &cases {
            buf.clear();
            escape_json_into(&mut buf, s);
            assert_eq!(buf, json_str(s), "mismatch for {s:?}");
        }
        let rec = quazal::SessionRecord {
            session_id: 42,
            session_uuid: Some("123e4567-e89b-12d3-a456-426614174000".into()),
            type_id: 7,
            host_pid: 1001,
            host_url: "udp:/address=127.0.0.1;port=21037\\path".into(),
            name: "Room \"A\"\n日本語".into(),
            max_players: 8,
            participants: vec![1001, 2002],
            lobby_id: None,
            attrs: HashMap::from([("k\"\\1".into(), "v\n\r\t\x00\x1f café".into())]),
        };
        let got = render_session_json(&rec);
        let expected = concat!(
            r#"{"sessionId":42,"typeId":7,"name":"Room \"A\"\n日本語","#,
            r#""hostPid":1001,"hostPeerUrl":"udp:/address=127.0.0.1;port=21037\\path","#,
            r#""maxPlayers":8,"players":[1001,2002],"#,
            r#""attributes":{"k\"\\1":"v\n\r\t\u0000\u001f café"},"#,
            r#""sessionUuid":"123e4567-e89b-12d3-a456-426614174000"}"#,
        );
        assert_eq!(got, expected);
        assert!(Json::parse(&got).is_some());
    }

    #[test]
    fn render_session_json_empty_players_and_sorted_attrs() {
        let empty = quazal::SessionRecord {
            session_id: 1,
            session_uuid: None,
            type_id: 2,
            host_pid: 3,
            host_url: "udp:/address=10.0.0.1;port=21037".into(),
            name: "empty".into(),
            max_players: 4,
            participants: Vec::new(),
            lobby_id: None,
            attrs: HashMap::new(),
        };
        assert_eq!(
            render_session_json(&empty),
            r#"{"sessionId":1,"typeId":2,"name":"empty","hostPid":3,"hostPeerUrl":"udp:/address=10.0.0.1;port=21037","maxPlayers":4,"players":[],"attributes":{}}"#
        );
        let sorted = quazal::SessionRecord {
            participants: vec![10, 20, 30],
            attrs: HashMap::from([
                ("z".into(), "4".into()),
                ("a".into(), "1".into()),
                ("m".into(), "3".into()),
                ("b".into(), "2".into()),
            ]),
            ..empty
        };
        assert_eq!(
            render_session_json(&sorted),
            r#"{"sessionId":1,"typeId":2,"name":"empty","hostPid":3,"hostPeerUrl":"udp:/address=10.0.0.1;port=21037","maxPlayers":4,"players":[10,20,30],"attributes":{"a":"1","b":"2","m":"3","z":"4"}}"#
        );
    }
}
