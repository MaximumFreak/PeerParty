//! DirtySDK QoS (HTTP XML + UDP probe), Demangler, HTTP Redirector, and ByteVault
//! local LAN stand-in endpoints.
//!
//! Store/DLC/unlock endpoints (ByteVault unlocks) strictly return empty collections
//! and never grant paid content or entitlements (`LEGAL.md`).

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering};

use crate::https::{HttpResponse, Request};

static QOS_UDP_PORT: AtomicU16 = AtomicU16::new(0);

/// Default fallback UDP QoS port when the local probe responder is not bound.
const DEFAULT_QOS_PORT: u16 = 17502;

/// Returns the bound local UDP QoS probe port, or `DEFAULT_QOS_PORT` if not yet bound.
pub fn udp_port_or_default() -> u16 {
    let port = QOS_UDP_PORT.load(Ordering::Relaxed);
    if port == 0 { DEFAULT_QOS_PORT } else { port }
}

/// Ensures the DirtySDK UDP QoS probe responder is bound once on `ip` and registered
/// with `peerparty_core::own::udp`.
pub fn ensure_udp_server(ip: Ipv4Addr) -> u16 {
    static STARTED: OnceLock<u16> = OnceLock::new();
    *STARTED.get_or_init(|| {
        let sock = match UdpSocket::bind(SocketAddrV4::new(ip, 0)) {
            Ok(s) => s,
            Err(e) => {
                crate::log!("blaze qos udp bind failed on {ip}:0: {e}");
                return 0;
            }
        };
        let port = match sock.local_addr() {
            Ok(addr) => addr.port(),
            Err(_) => return 0,
        };
        let builder = std::thread::Builder::new().name("peerparty-blaze-qos-udp".into());
        if let Err(e) = builder.spawn(move || serve_udp_loop(sock)) {
            crate::log!("blaze qos udp thread spawn failed: {e}");
            return 0;
        }
        peerparty_core::own::udp(port).forever();
        QOS_UDP_PORT.store(port, Ordering::Relaxed);
        crate::log!("blaze qos udp probe on {ip}:{port}");
        port
    })
}

fn is_transient_recv_err(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::ConnectionReset
    ) || err.raw_os_error() == Some(10054)
}

fn serve_udp_loop(sock: UdpSocket) {
    let mut buf = [0u8; 2048];
    loop {
        let (n, peer) = match sock.recv_from(&mut buf) {
            Ok(v) => v,
            Err(e) if is_transient_recv_err(&e) => {
                if !matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                continue;
            }
            Err(e) => {
                crate::log!("blaze qos udp: fatal recv error, stopping loop: {e}");
                break;
            }
        };
        let Some(pkt) = buf.get(..n) else {
            continue;
        };
        if let Some(reply) = handle_udp_probe(pkt, peer) {
            let _ = sock.send_to(&reply, peer);
        }
    }
}

/// Handles a single DirtySDK QoS UDP probe packet.
///
/// - Latency probes (`len >= 20`, `u32::from_be_bytes([4..8]) < 2`): returns a 30-byte
///   reply consisting of the first 20 probe bytes + 4-byte big-endian client IPv4 +
///   2-byte big-endian client port + 4 zero bytes.
/// - Bandwidth probes (`len >= 20`, `u32::from_be_bytes([4..8]) >= 2`): echoes the packet.
/// - Malformed or undersized packets: ignored (`None`).
pub fn handle_udp_probe(packet: &[u8], peer: SocketAddr) -> Option<Vec<u8>> {
    if packet.len() > 2048 {
        return None;
    }
    let head = packet.first_chunk::<20>()?;
    let probe_count = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
    if probe_count < 2 {
        let ipv4 = match peer.ip() {
            std::net::IpAddr::V4(v4) => v4,
            std::net::IpAddr::V6(_) => Ipv4Addr::LOCALHOST,
        };
        let mut reply = Vec::with_capacity(30);
        reply.extend_from_slice(head);
        reply.extend_from_slice(&ipv4.octets());
        reply.extend_from_slice(&peer.port().to_be_bytes());
        reply.extend_from_slice(&0u32.to_be_bytes());
        Some(reply)
    } else {
        Some(packet.to_vec())
    }
}

/// Handles HTTP / HTTPS requests for EA Blaze Redirector, DirtySDK QoS, Demangler,
/// and ByteVault stubs.
pub fn handle_http(
    req: &Request,
    server_ip: Ipv4Addr,
    main_port: u16,
    qos_port: u16,
) -> HttpResponse {
    let (path_only, pairs) = peerparty_hook_rt::util::http::split_path_query(&req.path);
    let lower = path_only.to_ascii_lowercase();
    let ip_u32 = u32::from(server_ip);

    // DirtySDK QoS XML endpoints
    if lower.starts_with("/qos/qos") {
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <qos><numprobes>10</numprobes><probesize>64</probesize>\
             <qosport>{qos_port}</qosport><requestid>1</requestid><reqsecret>1</reqsecret></qos>"
        );
        return xml_ok(xml);
    }
    if lower.starts_with("/qos/firewall") {
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <firewall><numinterfaces>1</numinterfaces>\
             <ips><ips>{ip_u32}</ips></ips>\
             <ports><ports>{qos_port}</ports></ports>\
             <requestid>1</requestid><reqsecret>1</reqsecret></firewall>"
        );
        return xml_ok(xml);
    }
    if lower.starts_with("/qos/firetype") {
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
                   <firetype><firetype>1</firetype></firetype>"
            .to_string();
        return xml_ok(xml);
    }

    // DirtySDK Demangler NAT helper
    if lower.contains("getpeeraddress") {
        let peer_ip = peerparty_hook_rt::util::http::query_one_ignore_case(&pairs, "myIP")
            .filter(|v| !v.is_empty())
            .or_else(|| {
                peerparty_hook_rt::util::http::query_one_ignore_case(&pairs, "ip")
                    .filter(|v| !v.is_empty())
            })
            .and_then(|v| v.parse::<Ipv4Addr>().ok())
            .unwrap_or(server_ip);
        let peer_port = peerparty_hook_rt::util::http::query_one_ignore_case(&pairs, "myPort")
            .filter(|v| !v.is_empty())
            .or_else(|| {
                peerparty_hook_rt::util::http::query_one_ignore_case(&pairs, "port")
                    .filter(|v| !v.is_empty())
            })
            .and_then(|v| v.parse::<u16>().ok())
            .filter(|&p| p > 0)
            .unwrap_or(qos_port);
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <demangler><address>{peer_ip}</address><port>{peer_port}</port></demangler>"
        );
        return xml_ok(xml);
    }

    // Blaze HTTP/HTTPS Redirector endpoint
    if lower.contains("getserverinstance") || lower.starts_with("/redirector") {
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <serverinstanceinfo>\
             <address member=\"0\"><ipaddress>\
             <hostname>{server_ip}</hostname><ip>{ip_u32}</ip><port>{main_port}</port>\
             </ipaddress></address>\
             <addressremotes/>\
             <defaultdnsaddress>0</defaultdnsaddress>\
             <messages/>\
             <name>peerparty-blaze</name>\
             <secure>0</secure>\
             </serverinstanceinfo>"
        );
        return xml_ok(xml);
    }

    // ByteVault / Unlocks endpoints strictly return empty (never grant store/DLC items),
    // matching the generic empty OK for ancillary health / config checks on Blaze hosts.
    HttpResponse::json(200, "{}")
}

fn xml_ok(xml: String) -> HttpResponse {
    HttpResponse::binary(200, "application/xml; charset=utf-8", xml.into_bytes())
}
