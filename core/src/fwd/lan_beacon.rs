//! Rewrites embedded host IPv4 addresses in forwarded UDP LAN discovery beacon replies.
//!
//! Some engines' LAN browsers (for example, Unreal Engine's `FLANSession` /
//! `OnlineSubsystemNull`) serialize the host's own local IPv4 address and game port
//! inside the UDP LAN beacon response payload, and clients connect to that embedded
//! address rather than `recvfrom`'s source address. When the reply arrives over
//! PeerParty's forwarder, rewriting the 4-byte IPv4 field in place to the peer's
//! stand-in (or virtual LAN) address keeps the packet length unchanged and routes the
//! follow-up game connection through PeerParty without exposing or transmitting any
//! local interface addresses.

use std::net::Ipv4Addr;

/// Maximum UDP LAN beacon response size inspected for embedded host IPv4 rewriting.
pub const MAX_LAN_BEACON_BYTES: usize = 2048;

const HEADER_LEN: usize = 16;
const MIN_BEACON_LEN: usize = HEADER_LEN + 8;
const MAX_VERSION: u8 = 32;
const MAX_PLATFORM: u8 = 32;
const MAX_NBO_STR_LEN: usize = 256;
const MAX_SESSION_ID_LEN: usize = 128;
const MAX_OPEN_CONNECTIONS: i32 = 1024;
const MIN_GAME_PORT: u16 = 1024;

/// Fast O(1) header check for ordinary gameplay UDP packets before initializing a
/// rewrite buffer.
#[inline]
pub fn may_be_lan_beacon_reply(payload: &[u8]) -> bool {
    // `LAN_BEACON_PACKET_HEADER`: [version, platform, game_id(4), 'S', 'R', nonce(8)].
    payload.len() >= MIN_BEACON_LEN
        && payload.len() <= MAX_LAN_BEACON_BYTES
        && payload[6] == b'S'
        && payload[7] == b'R'
        && payload[0] != 0
        && payload[0] <= MAX_VERSION
        && payload[1] <= MAX_PLATFORM
}

/// Rewrites the embedded host IPv4 address inside an Unreal-style LAN beacon response
/// (`'S'`, `'R'`) to `shown`, writing the modified packet into `out` and returning
/// `(written_len, host_port)` when a rewrite occurred.
///
/// Returns `None` on the O(1) fast path for ordinary gameplay UDP packets, malformed
/// inputs, or replies whose embedded IPv4 already matches `shown`.
pub fn rewrite_lan_beacon_host_ip(
    payload: &[u8],
    shown: Ipv4Addr,
    out: &mut [u8; MAX_LAN_BEACON_BYTES],
) -> Option<(usize, u16)> {
    let (ip_offset, port) = find_host_ip_offset(payload, shown)?;
    let n = payload.len();
    out[..n].copy_from_slice(payload);
    out[ip_offset..ip_offset + 4].copy_from_slice(&shown.octets());
    Some((n, port))
}

enum StandardReply {
    Rewrite(usize, u16),
    /// Valid standard layout whose embedded IP is already `shown` or non-rewritable;
    /// stop rather than falling through to Pass 2 and risking trailing settings.
    MatchedNoOp,
    NotStandard,
}

fn find_host_ip_offset(payload: &[u8], shown: Ipv4Addr) -> Option<(usize, u16)> {
    if !may_be_lan_beacon_reply(payload) {
        return None;
    }
    match parse_standard_session_reply(payload, shown) {
        StandardReply::Rewrite(offset, port) => Some((offset, port)),
        StandardReply::MatchedNoOp => None,
        StandardReply::NotStandard => scan_session_info_fallback(payload, shown),
    }
}

/// Pass 1: strict parse of standard `OnlineSubsystemNull` LAN beacon response layout:
/// `OwningUserId (NBO string)`, `OwningUserName (NBO string)`,
/// `NumOpenPrivateConnections (i32 BE)`, `NumOpenPublicConnections (i32 BE)`,
/// `HostAddr (u32 BE IPv4 + i32 BE port)`, `SessionId (NBO string)`.
fn parse_standard_session_reply(payload: &[u8], shown: Ipv4Addr) -> StandardReply {
    let Some((ip_offset, ip, port)) = parse_standard_session_fields(payload) else {
        return StandardReply::NotStandard;
    };
    if is_rewritable_ipv4(ip, shown) {
        StandardReply::Rewrite(ip_offset, port)
    } else {
        StandardReply::MatchedNoOp
    }
}

fn parse_standard_session_fields(payload: &[u8]) -> Option<(usize, Ipv4Addr, u16)> {
    let mut cur = HEADER_LEN;
    let _owner_id = read_nbo_str(payload, &mut cur, MAX_NBO_STR_LEN)?;
    let _owner_name = read_nbo_str(payload, &mut cur, MAX_NBO_STR_LEN)?;
    let open_priv = read_be_i32(payload, &mut cur)?;
    let open_pub = read_be_i32(payload, &mut cur)?;
    if !(0..=MAX_OPEN_CONNECTIONS).contains(&open_priv)
        || !(0..=MAX_OPEN_CONNECTIONS).contains(&open_pub)
    {
        return None;
    }
    let ip_offset = cur;
    let ip = read_be_ipv4(payload, &mut cur)?;
    let port = read_be_game_port(payload, &mut cur)?;
    let sid = read_nbo_str(payload, &mut cur, MAX_SESSION_ID_LEN)?;
    if !is_printable_session_id(sid) {
        return None;
    }
    Some((ip_offset, ip, port))
}

/// Pass 2: structured scan for `[ipv4: 4B BE][port: 4B BE (1024..=65535)][sid_len: 4B BE (16..=65)][hex/UUID sid]`
/// for engine forks that prepend extra fields before `FOnlineSessionInfo`.
fn scan_session_info_fallback(payload: &[u8], shown: Ipv4Addr) -> Option<(usize, u16)> {
    let min_tail = 4 + 4 + 4 + 16;
    if payload.len() < HEADER_LEN + min_tail {
        return None;
    }
    let end = payload.len() - min_tail;
    for i in HEADER_LEN..=end {
        if payload[i + 4] != 0 || payload[i + 5] != 0 {
            continue;
        }
        let port = u16::from_be_bytes([payload[i + 6], payload[i + 7]]);
        if port < MIN_GAME_PORT {
            continue;
        }
        if payload[i + 8] != 0 || payload[i + 9] != 0 || payload[i + 10] != 0 {
            continue;
        }
        let sid_len = usize::from(payload[i + 11]);
        if !(16..=65).contains(&sid_len) {
            continue;
        }
        let sid_start = i + 12;
        let Some(sid_end) = sid_start.checked_add(sid_len) else {
            continue;
        };
        if sid_end > payload.len() {
            continue;
        }
        if !is_hex_or_uuid_session_id(&payload[sid_start..sid_end]) {
            continue;
        }
        let ip = Ipv4Addr::new(payload[i], payload[i + 1], payload[i + 2], payload[i + 3]);
        if ip == shown {
            return None;
        }
        if is_rewritable_ipv4(ip, shown) {
            return Some((i, port));
        }
    }
    None
}

fn is_rewritable_ipv4(ip: Ipv4Addr, shown: Ipv4Addr) -> bool {
    let first = ip.octets()[0];
    ip != shown && first != 0 && first < 240 && !ip.is_loopback() && !ip.is_multicast()
}

fn read_be_i32(buf: &[u8], cur: &mut usize) -> Option<i32> {
    let end = cur.checked_add(4)?;
    let bytes: [u8; 4] = buf.get(*cur..end)?.try_into().ok()?;
    *cur = end;
    Some(i32::from_be_bytes(bytes))
}

fn read_be_ipv4(buf: &[u8], cur: &mut usize) -> Option<Ipv4Addr> {
    let end = cur.checked_add(4)?;
    let b = buf.get(*cur..end)?;
    *cur = end;
    Some(Ipv4Addr::new(b[0], b[1], b[2], b[3]))
}

fn read_be_game_port(buf: &[u8], cur: &mut usize) -> Option<u16> {
    let raw = read_be_i32(buf, cur)?;
    let port = u16::try_from(raw).ok()?;
    (port >= MIN_GAME_PORT).then_some(port)
}

fn read_nbo_str<'a>(buf: &'a [u8], cur: &mut usize, max_len: usize) -> Option<&'a [u8]> {
    let raw_len = read_be_i32(buf, cur)?;
    let len = usize::try_from(raw_len).ok()?;
    if len > max_len {
        return None;
    }
    let end = cur.checked_add(len)?;
    let s = buf.get(*cur..end)?;
    *cur = end;
    Some(s)
}

fn is_printable_session_id(sid: &[u8]) -> bool {
    let trimmed = sid.strip_suffix(&[0]).unwrap_or(sid);
    trimmed.len() >= 8 && trimmed.iter().all(|b| b.is_ascii_graphic())
}

fn is_hex_or_uuid_session_id(sid: &[u8]) -> bool {
    let trimmed = sid.strip_suffix(&[0]).unwrap_or(sid);
    let mut hex_count = 0usize;
    for &b in trimmed {
        if b.is_ascii_hexdigit() {
            hex_count += 1;
        } else if b != b'-' {
            return false;
        }
    }
    hex_count >= 16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_nbo_str(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(&(s.len() as i32).to_be_bytes());
        out.extend_from_slice(s.as_bytes());
    }

    fn build_standard_beacon(ip: Ipv4Addr, port: u16, session_id: &str) -> Vec<u8> {
        let mut pkt = Vec::new();
        pkt.push(10); // version
        pkt.push(1); // platform
        pkt.extend_from_slice(&0x1234_5678i32.to_be_bytes()); // game id
        pkt.extend_from_slice(b"SR");
        pkt.extend_from_slice(&0xDEAD_BEEF_CAFE_BABEu64.to_be_bytes()); // nonce
        push_nbo_str(&mut pkt, "player-host-1");
        push_nbo_str(&mut pkt, "HostPlayer");
        pkt.extend_from_slice(&0i32.to_be_bytes()); // open private
        pkt.extend_from_slice(&3i32.to_be_bytes()); // open public
        pkt.extend_from_slice(&ip.octets());
        pkt.extend_from_slice(&i32::from(port).to_be_bytes());
        push_nbo_str(&mut pkt, session_id);
        pkt.extend_from_slice(b"trailing-session-settings");
        pkt
    }

    #[test]
    fn rewrites_standard_lan_beacon_host_ip_in_place() {
        let orig_ip = Ipv4Addr::new(192, 168, 1, 50);
        let shown = Ipv4Addr::new(198, 19, 197, 147);
        let pkt = build_standard_beacon(orig_ip, 7777, "A1B2C3D4E5F60718293A4B5C6D7E8F90");
        let mut out = [0u8; MAX_LAN_BEACON_BYTES];

        let (len, port) =
            rewrite_lan_beacon_host_ip(&pkt, shown, &mut out).expect("should rewrite");
        assert_eq!(len, pkt.len());
        assert_eq!(port, 7777);
        assert_eq!(
            &out[..len],
            &build_standard_beacon(shown, 7777, "A1B2C3D4E5F60718293A4B5C6D7E8F90")[..]
        );
    }

    #[test]
    fn rewrites_fork_beacon_with_extra_prefix_fields() {
        let orig_ip = Ipv4Addr::new(26, 207, 231, 249);
        let shown = Ipv4Addr::new(198, 18, 42, 9);
        let mut pkt = Vec::new();
        pkt.push(10);
        pkt.push(1);
        pkt.extend_from_slice(&0x2222_3333i32.to_be_bytes());
        pkt.extend_from_slice(b"SR");
        pkt.extend_from_slice(&99u64.to_be_bytes());
        // Extra engine-fork fields before FOnlineSessionInfo (non-standard layout).
        pkt.extend_from_slice(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07]);
        let ip_pos = pkt.len();
        pkt.extend_from_slice(&orig_ip.octets());
        pkt.extend_from_slice(&7777i32.to_be_bytes());
        let sid = "01234567-89ab-cdef-0123-456789abcdef\0";
        pkt.extend_from_slice(&(sid.len() as i32).to_be_bytes());
        pkt.extend_from_slice(sid.as_bytes());
        pkt.extend_from_slice(&[0xAA; 64]);

        let mut out = [0u8; MAX_LAN_BEACON_BYTES];
        let (len, port) =
            rewrite_lan_beacon_host_ip(&pkt, shown, &mut out).expect("should rewrite fork packet");
        assert_eq!(len, pkt.len());
        assert_eq!(port, 7777);
        assert_eq!(&out[ip_pos..ip_pos + 4], &shown.octets());
        assert_eq!(&out[..ip_pos], &pkt[..ip_pos]);
        assert_eq!(&out[ip_pos + 4..len], &pkt[ip_pos + 4..]);
    }

    #[test]
    fn skips_non_beacon_packets_and_already_matching_ip() {
        let shown = Ipv4Addr::new(198, 18, 1, 2);
        let mut out = [0u8; MAX_LAN_BEACON_BYTES];

        // Query ('S', 'Q') is never rewritten.
        let mut query =
            build_standard_beacon(Ipv4Addr::new(192, 168, 1, 10), 7777, "A1B2C3D4E5F60718");
        query[7] = b'Q';
        assert_eq!(rewrite_lan_beacon_host_ip(&query, shown, &mut out), None);

        // Already rewritten IP is a no-op.
        let already = build_standard_beacon(shown, 7777, "A1B2C3D4E5F60718");
        assert_eq!(rewrite_lan_beacon_host_ip(&already, shown, &mut out), None);

        // Loopback / unspecified / this-network / reserved / broadcast are not rewritten.
        for bad in [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::new(0, 0, 0, 1),
            Ipv4Addr::new(240, 0, 0, 1),
            Ipv4Addr::BROADCAST,
        ] {
            let p = build_standard_beacon(bad, 7777, "A1B2C3D4E5F60718");
            assert_eq!(rewrite_lan_beacon_host_ip(&p, shown, &mut out), None);
        }

        // Ordinary gameplay datagram.
        assert_eq!(
            rewrite_lan_beacon_host_ip(b"hello world gameplay udp packet", shown, &mut out),
            None
        );
    }

    #[test]
    fn standard_noop_does_not_fall_through_to_trailing_settings() {
        let shown = Ipv4Addr::new(198, 18, 1, 2);
        let mut out = [0u8; MAX_LAN_BEACON_BYTES];

        // Standard reply whose embedded IP already matches `shown` (or is loopback),
        // followed by trailing data that looks like a Pass 2 FOnlineSessionInfo tuple.
        for embedded in [shown, Ipv4Addr::LOCALHOST] {
            let mut pkt = build_standard_beacon(embedded, 7777, "A1B2C3D4E5F60718");
            pkt.extend_from_slice(&Ipv4Addr::new(192, 168, 1, 99).octets());
            pkt.extend_from_slice(&8888i32.to_be_bytes());
            push_nbo_str(&mut pkt, "0123456789abcdef0123456789abcdef");
            assert_eq!(rewrite_lan_beacon_host_ip(&pkt, shown, &mut out), None);
        }
    }

    #[test]
    fn fallback_skips_zero_network_and_stops_when_already_shown() {
        let shown = Ipv4Addr::new(198, 18, 42, 9);
        let mut out = [0u8; MAX_LAN_BEACON_BYTES];

        // Pass 2 must reject 0.0.0.1 (common big-endian integer `1`) and 240.0.0.1.
        for bad in [Ipv4Addr::new(0, 0, 0, 1), Ipv4Addr::new(240, 0, 0, 1)] {
            let mut pkt = Vec::new();
            pkt.push(10);
            pkt.push(1);
            pkt.extend_from_slice(&0x2222_3333i32.to_be_bytes());
            pkt.extend_from_slice(b"SR");
            pkt.extend_from_slice(&99u64.to_be_bytes());
            pkt.extend_from_slice(&[0x01, 0x02, 0x03]);
            pkt.extend_from_slice(&bad.octets());
            pkt.extend_from_slice(&7777i32.to_be_bytes());
            push_nbo_str(&mut pkt, "0123456789abcdef0123456789abcdef");
            assert_eq!(rewrite_lan_beacon_host_ip(&pkt, shown, &mut out), None);
        }

        // Pass 2 stops if the first matching session info already has `shown`.
        let mut pkt = Vec::new();
        pkt.push(10);
        pkt.push(1);
        pkt.extend_from_slice(&0x2222_3333i32.to_be_bytes());
        pkt.extend_from_slice(b"SR");
        pkt.extend_from_slice(&99u64.to_be_bytes());
        pkt.extend_from_slice(&[0x01, 0x02, 0x03]);
        pkt.extend_from_slice(&shown.octets());
        pkt.extend_from_slice(&7777i32.to_be_bytes());
        push_nbo_str(&mut pkt, "0123456789abcdef0123456789abcdef");
        pkt.extend_from_slice(&Ipv4Addr::new(192, 168, 1, 99).octets());
        pkt.extend_from_slice(&8888i32.to_be_bytes());
        push_nbo_str(&mut pkt, "fedcba9876543210fedcba9876543210");
        assert_eq!(rewrite_lan_beacon_host_ip(&pkt, shown, &mut out), None);
    }
}
