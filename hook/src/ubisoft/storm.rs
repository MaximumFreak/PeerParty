//! Ubisoft Services REST, OnlineConfigService, and Storm NAT/Echo + session stand-in.
//!
//! Strictly enforces `LEGAL.md`:
//! - Store, purchase, checkout, payment, wallet, and subscription routes return `403 Forbidden`.
//! - Entitlement, inventory, ownership, reward, and unlock routes return `200 OK` with empty lists.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering};

use peerparty_protocol::json::Json;

use crate::https::Request;

use super::quazal;

/// Default Storm UDP NAT/Echo port (falls back to ephemeral if occupied).
pub const STORM_PORT_DEFAULT: u16 = 21037;

static STORM_UDP_PORT: AtomicU16 = AtomicU16::new(STORM_PORT_DEFAULT);

/// Returns the bound Storm UDP NAT/Echo port (or default before start).
pub fn storm_udp_port() -> u16 {
    STORM_UDP_PORT.load(Ordering::Relaxed)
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
        if let Some(reply) = handle_storm_udp(&buf[..n], peer) {
            let _ = sock.send_to(&reply, peer);
        }
    }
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
        return (200, build_session_json(req, server_ip));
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
        return handle_storm_sessions(&method, path_only, req, server_ip, storm_port);
    }

    // 8. Storm NAT / Relay discovery endpoints.
    if lower.contains("/nat") || lower.contains("/relay") || lower.contains("/storm") {
        let nat_url = format!("udp:/address={server_ip};port={storm_port}");
        let body = format!(
            r#"{{"natType":"Open","address":{},"port":{},"relayUrl":{},"echoUrl":{}}}"#,
            json_str(&server_ip.to_string()),
            storm_port,
            json_str(&nat_url),
            json_str(&nat_url)
        );
        return (200, body);
    }

    // 9. Application / space parameters & configuration.
    if lower.contains("/parameters") {
        return (200, r#"{"parameters":{}}"#.to_string());
    }
    if lower.contains("/configuration") {
        return (200, r#"{"configuration":{}}"#.to_string());
    }

    // Generic OK for ancillary health / entity / sandbox checks on Ubisoft multiplayer hosts.
    (200, "{}".to_string())
}

fn is_store_path(lower: &str) -> bool {
    [
        "/store",
        "/purchase",
        "/checkout",
        "/payment",
        "/wallet",
        "/billing",
        "/subscription",
        "/orders",
        "/cart",
    ]
    .iter()
    .any(|seg| lower.contains(seg))
}

fn is_entitlement_path(lower: &str) -> bool {
    [
        "/entitlement",
        "/inventory",
        "/ownership",
        "/reward",
        "/unlock",
        "/dlc",
        "/license",
        "/actions",
        "/club/",
    ]
    .iter()
    .any(|seg| lower.contains(seg))
        || lower.ends_with("/club")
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

fn extract_session_id(path: &str) -> Option<u32> {
    let mut segs = path.trim_end_matches('/').split('/');
    while let Some(seg) = segs.next() {
        if seg.eq_ignore_ascii_case("sessions") {
            return segs.next().and_then(|id| id.parse::<u32>().ok());
        }
    }
    None
}

fn handle_storm_sessions(
    method: &str,
    path: &str,
    req: &Request,
    server_ip: Ipv4Addr,
    storm_port: u16,
) -> (u16, String) {
    let default_url = format!("udp:/address={server_ip};port={storm_port}");

    // Extract session ID from `/sessions/<id>`, `/sessions/<id>/`, or `/sessions/<id>/<subroute>`.
    let trailing_id = extract_session_id(path);

    match method {
        "POST" => {
            if let Some(sid) = trailing_id {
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
                .unwrap_or(default_url);
            let mut attrs = HashMap::new();
            if let Some(obj) = parsed.as_ref().map(|j| j.get("attributes").as_obj()) {
                for (k, v) in obj.iter().take(16) {
                    if let Some(sv) = v.as_str() {
                        attrs.insert(k.clone(), sv.to_string());
                    }
                }
            }
            let rec = quazal::create_session(type_id, name, max_players, host_url, attrs);
            (201, render_session_json(&rec))
        }
        "PUT" | "PATCH" => {
            let Some(sid) = trailing_id else {
                return (
                    400,
                    r#"{"errorCode":400,"message":"Missing session ID"}"#.to_string(),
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
            let Some(sid) = trailing_id else {
                return (
                    400,
                    r#"{"errorCode":400,"message":"Missing session ID"}"#.to_string(),
                );
            };
            let _ = quazal::leave_session(sid, quazal::local_pid(), true);
            (200, "{}".to_string())
        }
        _ => {
            if let Some(sid) = trailing_id {
                return match quazal::find_session(sid) {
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
    let players: Vec<String> = rec.participants.iter().map(|p| p.to_string()).collect();
    let mut attr_pairs: Vec<String> = rec
        .attrs
        .iter()
        .map(|(k, v)| format!("{}:{}", json_str(k), json_str(v)))
        .collect();
    attr_pairs.sort();
    format!(
        r#"{{"sessionId":{},"typeId":{},"name":{},"hostPid":{},"hostPeerUrl":{},"maxPlayers":{},"players":[{}],"attributes":{{{}}}}}"#,
        rec.session_id,
        rec.type_id,
        json_str(&rec.name),
        rec.host_pid,
        json_str(&rec.host_url),
        rec.max_players,
        players.join(","),
        attr_pairs.join(","),
    )
}

fn json_str(s: &str) -> String {
    Json::Str(s.to_string()).to_string()
}
