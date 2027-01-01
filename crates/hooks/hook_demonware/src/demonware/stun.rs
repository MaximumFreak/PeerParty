//! Demonware's own STUN (not RFC 5389): three header bytes (type, version, 0), then for
//! an address request (30) the answer 31 with the sender's address, and for a NAT
//! request (20) the answer 21 with the sender's address and the server's. Addresses are
//! 4 bytes in network order and a little-endian port. The sender's address reported is
//! this PC's LAN address with the port it sent from, so other players reach it directly.

use std::net::{SocketAddr, UdpSocket};

use crate::log;

use super::hex;

/// STUN packet kind requesting the client's observed IP address.
pub const IP_REQUEST: u8 = 30;
/// STUN reply carrying the client's observed IP address.
pub const IP_REPLY: u8 = 31;
/// STUN packet kind requesting NAT classification.
pub const NAT_REQUEST: u8 = 20;
/// STUN reply carrying NAT classification data.
pub const NAT_REPLY: u8 = 21;

/// The answer to one packet from `from`, or None for one this doesn't know.
pub fn answer(packet: &[u8], from: SocketAddr, server: SocketAddr) -> Option<Vec<u8>> {
    let kind = *packet.first()?;
    let port = from.port();
    let me = super::lan_address().octets();
    let mut out = Vec::with_capacity(15);
    match kind {
        IP_REQUEST => {
            out.extend_from_slice(&[IP_REPLY, 2, 0]);
            out.extend_from_slice(&me);
            out.extend_from_slice(&port.to_le_bytes());
        }
        NAT_REQUEST => {
            out.extend_from_slice(&[NAT_REPLY, 2, 0]);
            out.extend_from_slice(&me);
            out.extend_from_slice(&port.to_le_bytes());
            let s = match server.ip() {
                std::net::IpAddr::V4(v4) => v4.octets(),
                _ => [127, 0, 0, 1],
            };
            out.extend_from_slice(&s);
            out.extend_from_slice(&server.port().to_le_bytes());
        }
        _ => return None,
    }
    Some(out)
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

/// Runs the local Demonware STUN UDP responder loop on `sock`.
pub fn serve(sock: UdpSocket) {
    let server = sock.local_addr().ok();
    let mut buf = [0u8; 2048];
    loop {
        let (n, from) = match sock.recv_from(&mut buf) {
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
                log!("demonware stun: fatal recv error, stopping loop: {e}");
                break;
            }
        };
        let Some(packet) = buf.get(..n) else {
            continue;
        };
        let kind = packet.first().copied().unwrap_or(0);
        let Some(server) = server else { continue };
        match answer(packet, from, server) {
            Some(reply) => {
                crate::log::throttled_key(("demonware stun", &kind), 3, |c| {
                    log!(
                        "demonware stun: request {kind} from {from}: answered {} ({}:{}) n={c}",
                        hex(&reply),
                        super::lan_address(),
                        from.port()
                    );
                });
                let _ = sock.send_to(&reply, from);
            }
            None => crate::log::throttled_key(("demonware stun unknown", &kind), 5, |c| {
                log!(
                    "demonware stun: unknown packet from {from}: {} n={c}",
                    hex(packet)
                );
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_answers_address_and_nat_requests() {
        let from: SocketAddr = "127.0.0.1:47590".parse().unwrap();
        let server: SocketAddr = "127.80.1.2:3074".parse().unwrap();
        let me = crate::demonware::lan_address().octets();
        let ip = answer(&[IP_REQUEST, 2, 0], from, server).unwrap();
        assert_eq!(ip[..3], [IP_REPLY, 2, 0]);
        assert_eq!(ip[3..7], me);
        assert_eq!(u16::from_le_bytes([ip[7], ip[8]]), 47590);
        let nat = answer(&[NAT_REQUEST, 2, 0], from, server).unwrap();
        assert_eq!(nat[..3], [NAT_REPLY, 2, 0]);
        assert_eq!(nat[9..13], [127, 80, 1, 2]);
        assert_eq!(u16::from_le_bytes([nat[13], nat[14]]), 3074);
        assert!(answer(&[99, 2, 0], from, server).is_none());
        assert!(answer(&[], from, server).is_none());
    }
}
