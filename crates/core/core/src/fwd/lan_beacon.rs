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
const EXTENDED_HEADER_BASE_LEN: usize = 20;
const MIN_BEACON_LEN: usize = HEADER_LEN + 8;
const MAX_VERSION: u8 = 32;
const MAX_PLATFORM: u8 = 32;
const MAX_SUBSYS_LEN: usize = 64;
const MAX_NBO_STR_LEN: usize = 256;
const MAX_SESSION_ID_LEN: usize = 128;
const MAX_OPEN_CONNECTIONS: i32 = 1024;
const MIN_GAME_PORT: u16 = 1024;

/// Fast O(1) header check for ordinary gameplay UDP packets before initializing a
/// rewrite buffer.
#[inline]
pub fn may_be_lan_beacon_reply(payload: &[u8]) -> bool {
    parse_beacon_body_offset(payload).is_some()
}

/// Parses either the standard 16-byte `LAN_BEACON_PACKET_HEADER`
/// (`[version, platform, game_id(4), 'S', 'R', nonce(8)]`) or the extended
/// subsystem-tagged header (`[version, platform, subsys_len(4), subsys_name(L),
/// game_id(4), 'S', 'R', nonce(8)]`), returning the byte offset where the session
/// body begins.
#[inline]
fn parse_beacon_body_offset(payload: &[u8]) -> Option<usize> {
    if payload.len() < MIN_BEACON_LEN || payload.len() > MAX_LAN_BEACON_BYTES {
        return None;
    }
    let [ver, plat, b2, b3, b4, b5, b6, b7, ..] = payload else {
        return None;
    };
    if *ver == 0 || *ver > MAX_VERSION || *plat > MAX_PLATFORM {
        return None;
    }
    if *b6 == b'S' && *b7 == b'R' {
        return Some(HEADER_LEN);
    }
    if *b2 != 0 || *b3 != 0 || *b4 != 0 {
        return None;
    }
    let subsys_len = usize::from(*b5);
    if subsys_len > MAX_SUBSYS_LEN {
        return None;
    }
    let header_len = EXTENDED_HEADER_BASE_LEN + subsys_len;
    if payload.len() < header_len + 8 {
        return None;
    }
    if payload.get(10 + subsys_len..12 + subsys_len) != Some(b"SR".as_slice()) {
        return None;
    }
    let subsys = payload.get(6..6 + subsys_len)?;
    if !subsys.is_empty() {
        let trimmed = subsys.strip_suffix(&[0]).unwrap_or(subsys);
        if trimmed.is_empty() || !trimmed.iter().all(|b| b.is_ascii_graphic()) {
            return None;
        }
    }
    Some(header_len)
}

/// Rewrites the embedded host IPv4 address inside an Unreal-style LAN beacon response
/// (`'S'`, `'R'`) to `shown`, writing the modified packet into `out` and returning
/// `(written_len, host_port)` when a rewrite occurred. `host_port` is `None` when the
/// beacon carries a string-encoded bare IPv4 address without an embedded port.
///
/// Returns `None` on the O(1) fast path for ordinary gameplay UDP packets, malformed
/// inputs, or replies whose embedded IPv4 already matches `shown`.
pub fn rewrite_lan_beacon_host_ip(
    payload: &[u8],
    shown: Ipv4Addr,
    out: &mut [u8; MAX_LAN_BEACON_BYTES],
) -> Option<(usize, Option<u16>)> {
    let body_start = parse_beacon_body_offset(payload)?;
    let StandardReply::Rewrite(matched) = classify_beacon_reply(payload, body_start, shown) else {
        return None;
    };
    match matched {
        BeaconMatch::BinaryIp {
            ip_offset, port, ..
        } => {
            let n = payload.len();
            out.get_mut(..n)?.copy_from_slice(payload);
            out.get_mut(ip_offset..ip_offset.checked_add(4)?)?
                .copy_from_slice(&shown.octets());
            Some((n, Some(port)))
        }
        BeaconMatch::NboStrIp {
            len_offset,
            old_str_len,
            port,
            has_nul,
            ..
        } => {
            let mut tmp = [0u8; 32];
            let mut cur = std::io::Cursor::new(&mut tmp[..]);
            let _ = std::io::Write::write_fmt(&mut cur, format_args!("{shown}"));
            if let Some(p) = port {
                let _ = std::io::Write::write_fmt(&mut cur, format_args!(":{p}"));
            }
            if has_nul {
                let _ = std::io::Write::write_all(&mut cur, b"\0");
            }
            let new_len = cur.position() as usize;
            let new_str = tmp.get(..new_len)?;
            let old_str_end = len_offset.checked_add(4)?.checked_add(old_str_len)?;
            let tail = payload.get(old_str_end..)?;
            let len_end = len_offset.checked_add(4)?;
            let new_str_end = len_end.checked_add(new_str.len())?;
            let new_total = new_str_end.checked_add(tail.len())?;
            if new_total > MAX_LAN_BEACON_BYTES {
                return None;
            }
            let new_len_i32 = i32::try_from(new_str.len()).ok()?;
            out.get_mut(..len_offset)?
                .copy_from_slice(payload.get(..len_offset)?);
            out.get_mut(len_offset..len_end)?
                .copy_from_slice(&new_len_i32.to_be_bytes());
            out.get_mut(len_end..new_str_end)?.copy_from_slice(new_str);
            out.get_mut(new_str_end..new_total)?.copy_from_slice(tail);
            Some((new_total, port))
        }
    }
}

enum BeaconMatch {
    BinaryIp {
        ip_offset: usize,
        ip: Ipv4Addr,
        port: u16,
    },
    NboStrIp {
        len_offset: usize,
        old_str_len: usize,
        ip: Ipv4Addr,
        port: Option<u16>,
        has_nul: bool,
    },
}

impl BeaconMatch {
    fn ip(&self) -> Ipv4Addr {
        match *self {
            Self::BinaryIp { ip, .. } | Self::NboStrIp { ip, .. } => ip,
        }
    }
}

enum StandardReply {
    Rewrite(BeaconMatch),
    /// Valid standard layout whose embedded IP already matches `shown`.
    AlreadyShown,
    /// Valid standard layout whose embedded IP is non-rewritable (e.g. loopback/unspecified).
    NonRewritableIp,
    NotStandard,
}

fn classify_beacon_reply(payload: &[u8], body_start: usize, shown: Ipv4Addr) -> StandardReply {
    match parse_standard_session_reply(payload, body_start, shown) {
        StandardReply::NotStandard => scan_session_info_fallback(payload, body_start, shown),
        other => other,
    }
}

/// Fast zero-allocation check for whether a LAN beacon reply already carries `shown`
/// (either in the standard layout or the Pass 2 fallback layout).
pub(super) fn is_lan_beacon_already_shown(payload: &[u8], shown: Ipv4Addr) -> bool {
    let Some(body_start) = parse_beacon_body_offset(payload) else {
        return false;
    };
    matches!(
        classify_beacon_reply(payload, body_start, shown),
        StandardReply::AlreadyShown
    )
}

/// Produces a redacted, PII-free structural summary for an inbound UDP LAN beacon or
/// broadcast reply that `rewrite_lan_beacon_host_ip` did not rewrite.
///
/// Returns `None` when the reply already carries `shown` (no rewrite needed). Never
/// includes raw IPv4 addresses, hostnames, player names, or raw payload bytes.
pub fn describe_unrewritten_lan_beacon(payload: &[u8], shown: Ipv4Addr) -> Option<String> {
    let ver = payload.first().copied().unwrap_or(0);
    let plat = payload.get(1).copied().unwrap_or(0);
    let Some(body_start) = parse_beacon_body_offset(payload) else {
        let sr_at = payload
            .get(..payload.len().min(64))
            .and_then(|head| head.windows(2).position(|w| w == b"SR"));
        return Some(format!(
            "len={} header=none ver={ver} plat={plat} sr_at={sr_at:?}",
            payload.len()
        ));
    };

    let subsys_tag = if body_start > HEADER_LEN {
        let subsys_len = usize::from(payload.get(5).copied().unwrap_or(0));
        let raw = payload.get(6..6 + subsys_len).unwrap_or(&[]);
        let trimmed = raw.strip_suffix(&[0]).unwrap_or(raw);
        if trimmed.is_empty() {
            "-"
        } else {
            std::str::from_utf8(trimmed).unwrap_or("?")
        }
    } else {
        "-"
    };

    match classify_beacon_reply(payload, body_start, shown) {
        StandardReply::AlreadyShown => return None,
        StandardReply::NonRewritableIp => {
            return Some(format!(
                "len={} header={body_start} ver={ver} plat={plat} subsys={subsys_tag} reason=non_rewritable_ip",
                payload.len()
            ));
        }
        StandardReply::Rewrite(_) => {
            return Some(format!(
                "len={} header={body_start} ver={ver} plat={plat} subsys={subsys_tag} reason=rewrite_too_large",
                payload.len()
            ));
        }
        StandardReply::NotStandard => {}
    }

    let mut cur = body_start;
    let stage = match read_nbo_str(payload, &mut cur, MAX_NBO_STR_LEN) {
        None => "owner_id".to_string(),
        Some(owner_id) => match read_nbo_str(payload, &mut cur, MAX_NBO_STR_LEN) {
            None => format!("owner_name owner_id_len={}", owner_id.len()),
            Some(owner_name) => {
                let open_priv = read_be_i32(payload, &mut cur);
                let open_pub = read_be_i32(payload, &mut cur);
                match (open_priv, open_pub) {
                    (Some(priv_c), Some(pub_c))
                        if (0..=MAX_OPEN_CONNECTIONS).contains(&priv_c)
                            && (0..=MAX_OPEN_CONNECTIONS).contains(&pub_c) =>
                    {
                        let next_str_len = payload
                            .get(cur..cur + 4)
                            .and_then(|b| <[u8; 4]>::try_from(b).ok())
                            .map(i32::from_be_bytes)
                            .filter(|&n| (0..=MAX_NBO_STR_LEN as i32).contains(&n));
                        format!(
                            "addr_or_sid owner_id_len={} owner_name_len={} open=({priv_c},{pub_c}) next_str_len={next_str_len:?}",
                            owner_id.len(),
                            owner_name.len()
                        )
                    }
                    _ => format!(
                        "open_conns owner_id_len={} owner_name_len={}",
                        owner_id.len(),
                        owner_name.len()
                    ),
                }
            }
        },
    };
    Some(format!(
        "len={} header={body_start} ver={ver} plat={plat} subsys={subsys_tag} stage={stage}",
        payload.len()
    ))
}

/// Pass 1: strict parse of `OnlineSubsystemNull`-style LAN beacon response layouts:
/// `OwningUserId (NBO string)`, `OwningUserName (NBO string)`,
/// `NumOpenPrivateConnections (i32 BE)`, `NumOpenPublicConnections (i32 BE)`,
/// followed by:
/// - `HostAddr (u32 BE IPv4 + i32 BE port), SessionId (NBO string)`,
/// - `SessionId (NBO string), HostAddr (u32 BE IPv4 + i32 BE port)`, or
/// - `SessionId (NBO string), HostAddr (zeroed 8B), HostAddrString (NBO ASCII IPv4[:port])`.
fn parse_standard_session_reply(
    payload: &[u8],
    body_start: usize,
    shown: Ipv4Addr,
) -> StandardReply {
    let Some(matched) = parse_standard_session_fields(payload, body_start) else {
        return StandardReply::NotStandard;
    };
    let ip = matched.ip();
    if ip == shown {
        StandardReply::AlreadyShown
    } else if is_rewritable_ipv4(ip, shown) {
        StandardReply::Rewrite(matched)
    } else {
        StandardReply::NonRewritableIp
    }
}

fn parse_standard_session_fields(payload: &[u8], body_start: usize) -> Option<BeaconMatch> {
    let mut cur = body_start;
    let _owner_id = read_nbo_str(payload, &mut cur, MAX_NBO_STR_LEN)?;
    let _owner_name = read_nbo_str(payload, &mut cur, MAX_NBO_STR_LEN)?;
    let open_priv = read_be_i32(payload, &mut cur)?;
    let open_pub = read_be_i32(payload, &mut cur)?;
    if !(0..=MAX_OPEN_CONNECTIONS).contains(&open_priv)
        || !(0..=MAX_OPEN_CONNECTIONS).contains(&open_pub)
    {
        return None;
    }

    let mut addr_first = cur;
    if let Some((ip_offset, ip, port)) = read_host_addr(payload, &mut addr_first)
        && let Some(sid) = read_nbo_str(payload, &mut addr_first, MAX_SESSION_ID_LEN)
        && is_printable_session_id(sid)
    {
        return Some(BeaconMatch::BinaryIp {
            ip_offset,
            ip,
            port,
        });
    }

    let mut sid_first = cur;
    let sid = read_nbo_str(payload, &mut sid_first, MAX_SESSION_ID_LEN)?;
    if !is_printable_session_id(sid) {
        return None;
    }
    let mut binary_addr = sid_first;
    if let Some((ip_offset, ip, port)) = read_host_addr(payload, &mut binary_addr) {
        return Some(BeaconMatch::BinaryIp {
            ip_offset,
            ip,
            port,
        });
    }

    // Some subsystems serialize a zeroed binary HostAddr (ip=0, port=0) followed by
    // an NBO string containing the host's ASCII IPv4 address (with optional :port).
    let zero_end = sid_first.checked_add(8)?;
    if payload.get(sid_first..zero_end) == Some(&[0u8; 8]) {
        let len_offset = zero_end;
        let mut str_cur = len_offset;
        let host_str = read_nbo_str(payload, &mut str_cur, 64)?;
        if let Some((ip, port, has_nul)) = parse_ipv4_host_str(host_str) {
            return Some(BeaconMatch::NboStrIp {
                len_offset,
                old_str_len: host_str.len(),
                ip,
                port,
                has_nul,
            });
        }
    }

    None
}

fn parse_ipv4_host_str(raw: &[u8]) -> Option<(Ipv4Addr, Option<u16>, bool)> {
    let (trimmed, has_nul) = match raw.strip_suffix(&[0]) {
        Some(t) => (t, true),
        None => (raw, false),
    };
    let s = std::str::from_utf8(trimmed).ok()?;
    if let Some((ip_part, port_part)) = s.split_once(':') {
        if port_part.is_empty()
            || port_part.starts_with('0')
            || !port_part.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let ip: Ipv4Addr = ip_part.parse().ok()?;
        let port: u16 = port_part.parse().ok()?;
        (port >= MIN_GAME_PORT).then_some((ip, Some(port), has_nul))
    } else {
        let ip: Ipv4Addr = s.parse().ok()?;
        Some((ip, None, has_nul))
    }
}

fn read_host_addr(payload: &[u8], cur: &mut usize) -> Option<(usize, Ipv4Addr, u16)> {
    let ip_offset = *cur;
    let ip = read_be_ipv4(payload, cur)?;
    let port = read_be_game_port(payload, cur)?;
    Some((ip_offset, ip, port))
}

/// Pass 2: structured scan for either `[ipv4: 4B BE][port: 4B BE][sid_len: 4B BE][hex/UUID sid]`
/// or `[sid_len: 4B BE][hex/UUID sid][ipv4: 4B BE][port: 4B BE]` for engine forks that prepend
/// extra fields before `FOnlineSessionInfo`.
fn scan_session_info_fallback(payload: &[u8], body_start: usize, shown: Ipv4Addr) -> StandardReply {
    let min_tail = 4 + 4 + 4 + 16;
    if payload.len() < body_start + min_tail {
        return StandardReply::NotStandard;
    }
    let end = payload.len() - min_tail;
    for i in body_start..=end {
        let Some(tail) = payload.get(i..) else { break };
        if let Some((ip_offset, ip, port)) =
            match_addr_then_sid(tail, i).or_else(|| match_sid_then_addr(tail, i))
        {
            if ip == shown {
                return StandardReply::AlreadyShown;
            }
            if is_rewritable_ipv4(ip, shown) {
                return StandardReply::Rewrite(BeaconMatch::BinaryIp {
                    ip_offset,
                    ip,
                    port,
                });
            }
        }
    }
    StandardReply::NotStandard
}

fn match_addr_then_sid(slice: &[u8], base_offset: usize) -> Option<(usize, Ipv4Addr, u16)> {
    let [
        ip0,
        ip1,
        ip2,
        ip3,
        0,
        0,
        p0,
        p1,
        0,
        0,
        0,
        sid_len_b,
        rest @ ..,
    ] = slice
    else {
        return None;
    };
    let port = u16::from_be_bytes([*p0, *p1]);
    if port < MIN_GAME_PORT {
        return None;
    }
    let sid_len = usize::from(*sid_len_b);
    if !(16..=65).contains(&sid_len) {
        return None;
    }
    let sid = rest.get(..sid_len)?;
    if !is_hex_or_uuid_session_id(sid) {
        return None;
    }
    let ip = Ipv4Addr::new(*ip0, *ip1, *ip2, *ip3);
    Some((base_offset, ip, port))
}

fn match_sid_then_addr(slice: &[u8], base_offset: usize) -> Option<(usize, Ipv4Addr, u16)> {
    let [0, 0, 0, sid_len_b, rest @ ..] = slice else {
        return None;
    };
    let sid_len = usize::from(*sid_len_b);
    if !(16..=65).contains(&sid_len) {
        return None;
    }
    let sid_end = 4usize.checked_add(sid_len)?;
    let (sid, after_sid) = rest.split_at_checked(sid_len)?;
    if !is_hex_or_uuid_session_id(sid) {
        return None;
    }
    let [ip0, ip1, ip2, ip3, 0, 0, p0, p1, ..] = after_sid else {
        return None;
    };
    let port = u16::from_be_bytes([*p0, *p1]);
    if port < MIN_GAME_PORT {
        return None;
    }
    let ip = Ipv4Addr::new(*ip0, *ip1, *ip2, *ip3);
    Some((base_offset + sid_end, ip, port))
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
    let [b0, b1, b2, b3] = *buf.get(*cur..end)? else {
        return None;
    };
    *cur = end;
    Some(Ipv4Addr::new(b0, b1, b2, b3))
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
        assert_eq!(port, Some(7777));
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
        assert_eq!(port, Some(7777));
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

    fn build_extended_beacon(
        subsys: &str,
        ip: Ipv4Addr,
        port: u16,
        session_id: &str,
        sid_first: bool,
    ) -> Vec<u8> {
        let mut pkt = Vec::new();
        pkt.push(11); // extended version
        pkt.push(1); // platform
        push_nbo_str(&mut pkt, subsys);
        pkt.extend_from_slice(&0x1234_5678i32.to_be_bytes()); // game id
        pkt.extend_from_slice(b"SR");
        pkt.extend_from_slice(&0xDEAD_BEEF_CAFE_BABEu64.to_be_bytes()); // nonce
        push_nbo_str(&mut pkt, "player-host-1");
        push_nbo_str(&mut pkt, "HostPlayer");
        pkt.extend_from_slice(&0i32.to_be_bytes()); // open private
        pkt.extend_from_slice(&3i32.to_be_bytes()); // open public
        if sid_first {
            push_nbo_str(&mut pkt, session_id);
            pkt.extend_from_slice(&ip.octets());
            pkt.extend_from_slice(&i32::from(port).to_be_bytes());
        } else {
            pkt.extend_from_slice(&ip.octets());
            pkt.extend_from_slice(&i32::from(port).to_be_bytes());
            push_nbo_str(&mut pkt, session_id);
        }
        pkt.extend_from_slice(b"trailing-session-settings");
        pkt
    }

    #[test]
    fn rewrites_extended_header_with_sid_first_and_addr_first() {
        let orig_ip = Ipv4Addr::new(26, 207, 231, 249);
        let shown = Ipv4Addr::new(198, 19, 109, 66);
        let sid = "A1B2C3D4E5F60718293A4B5C6D7E8F90";
        let mut out = [0u8; MAX_LAN_BEACON_BYTES];

        for sid_first in [true, false] {
            let pkt = build_extended_beacon("RELAY", orig_ip, 7777, sid, sid_first);
            let (len, port) =
                rewrite_lan_beacon_host_ip(&pkt, shown, &mut out).expect("should rewrite");
            assert_eq!(len, pkt.len());
            assert_eq!(port, Some(7777));
            assert_eq!(
                &out[..len],
                &build_extended_beacon("RELAY", shown, 7777, sid, sid_first)[..]
            );
        }

        // Extended header query ('S', 'Q') is never rewritten.
        let mut query = build_extended_beacon("RELAY", orig_ip, 7777, sid, true);
        query[6 + 5 + 4 + 1] = b'Q';
        assert_eq!(rewrite_lan_beacon_host_ip(&query, shown, &mut out), None);

        // Already rewritten IP in sid-first layout stops without falling through to Pass 2.
        let mut already = build_extended_beacon("RELAY", shown, 7777, sid, true);
        already.extend_from_slice(&Ipv4Addr::new(192, 168, 1, 99).octets());
        already.extend_from_slice(&8888i32.to_be_bytes());
        push_nbo_str(&mut already, "0123456789abcdef0123456789abcdef");
        assert_eq!(rewrite_lan_beacon_host_ip(&already, shown, &mut out), None);
    }

    #[test]
    fn fallback_rewrites_extended_header_with_prefix_and_sid_first() {
        let orig_ip = Ipv4Addr::new(192, 168, 1, 151);
        let shown = Ipv4Addr::new(198, 19, 109, 66);
        let mut pkt = Vec::new();
        pkt.push(11);
        pkt.push(1);
        push_nbo_str(&mut pkt, "RELAY");
        pkt.extend_from_slice(&0x2222_3333i32.to_be_bytes());
        pkt.extend_from_slice(b"SR");
        pkt.extend_from_slice(&99u64.to_be_bytes());
        pkt.extend_from_slice(&[0x01, 0x02, 0x03, 0x04, 0x05]);
        push_nbo_str(&mut pkt, "01234567-89ab-cdef-0123-456789abcdef");
        let ip_pos = pkt.len();
        pkt.extend_from_slice(&orig_ip.octets());
        pkt.extend_from_slice(&7777i32.to_be_bytes());
        pkt.extend_from_slice(&[0xBB; 32]);

        let mut out = [0u8; MAX_LAN_BEACON_BYTES];
        let (len, port) =
            rewrite_lan_beacon_host_ip(&pkt, shown, &mut out).expect("should rewrite");
        assert_eq!(len, pkt.len());
        assert_eq!(port, Some(7777));
        assert_eq!(&out[ip_pos..ip_pos + 4], &shown.octets());
        assert_eq!(&out[..ip_pos], &pkt[..ip_pos]);
        assert_eq!(&out[ip_pos + 4..len], &pkt[ip_pos + 4..]);
    }

    #[test]
    fn describes_unrewritten_beacons_without_leaking_pii() {
        let shown = Ipv4Addr::new(198, 19, 197, 147);

        // Already rewritten -> None (no diagnostic noise).
        let already = build_standard_beacon(shown, 7777, "A1B2C3D4E5F60718293A4B5C6D7E8F90");
        assert!(is_lan_beacon_already_shown(&already, shown));
        assert_eq!(describe_unrewritten_lan_beacon(&already, shown), None);

        // Pass 2 fallback beacon already carrying `shown` -> also treated as already shown.
        let mut fallback_already = Vec::new();
        fallback_already.push(11);
        fallback_already.push(1);
        fallback_already.extend_from_slice(&0x1234_5678i32.to_be_bytes());
        fallback_already.extend_from_slice(b"SR");
        fallback_already.extend_from_slice(&0xDEAD_BEEF_CAFE_BABEu64.to_be_bytes());
        fallback_already.extend_from_slice(&0xFFFF_FFFFu32.to_be_bytes()); // breaks Pass 1
        fallback_already.extend_from_slice(&shown.octets());
        fallback_already.extend_from_slice(&7777i32.to_be_bytes());
        push_nbo_str(&mut fallback_already, "A1B2C3D4E5F60718293A4B5C6D7E8F90");
        assert!(is_lan_beacon_already_shown(&fallback_already, shown));
        assert_eq!(
            describe_unrewritten_lan_beacon(&fallback_already, shown),
            None
        );

        // Non-rewritable loopback IP -> not already shown, reports reason=non_rewritable_ip.
        let loopback = build_standard_beacon(
            Ipv4Addr::LOCALHOST,
            7777,
            "A1B2C3D4E5F60718293A4B5C6D7E8F90",
        );
        assert!(!is_lan_beacon_already_shown(&loopback, shown));
        let diag = describe_unrewritten_lan_beacon(&loopback, shown).expect("diagnostic");
        assert!(diag.contains("reason=non_rewritable_ip"));
        assert!(!diag.contains("127"));

        // Extended header with non-standard body -> reports stage and subsystem, never player name.
        let mut pkt = Vec::new();
        pkt.push(11);
        pkt.push(1);
        push_nbo_str(&mut pkt, "RELAY");
        pkt.extend_from_slice(&0x1234_5678i32.to_be_bytes());
        pkt.extend_from_slice(b"SR");
        pkt.extend_from_slice(&0xDEAD_BEEF_CAFE_BABEu64.to_be_bytes());
        push_nbo_str(&mut pkt, "secret-owner-id");
        push_nbo_str(&mut pkt, "SecretPlayerName");
        pkt.extend_from_slice(&0i32.to_be_bytes());
        pkt.extend_from_slice(&3i32.to_be_bytes());
        pkt.extend_from_slice(&[192, 168, 1, 50, 0, 0, 0, 0]);
        let diag = describe_unrewritten_lan_beacon(&pkt, shown).expect("diagnostic");
        assert!(diag.contains("header=25"));
        assert!(diag.contains("subsys=RELAY"));
        assert!(diag.contains("stage=addr_or_sid"));
        assert!(diag.contains("next_str_len=None"));
        assert!(!diag.contains("SecretPlayerName"));
        assert!(!diag.contains("secret-owner-id"));
        assert!(!diag.contains("192"));

        // Non-matching header with SR at offset 18 -> reports header=none and sr_at=Some(18).
        let mut odd = vec![0u8; 32];
        odd[0] = 11;
        odd[1] = 1;
        odd[18] = b'S';
        odd[19] = b'R';
        let diag = describe_unrewritten_lan_beacon(&odd, shown).expect("diagnostic");
        assert!(diag.contains("header=none"));
        assert!(diag.contains("sr_at=Some(18)"));
    }

    fn build_zero_addr_string_ip_beacon(
        subsys: &str,
        session_id: &str,
        host_str: &str,
        trailing: &[u8],
    ) -> Vec<u8> {
        let mut pkt = Vec::new();
        pkt.push(11);
        pkt.push(1);
        push_nbo_str(&mut pkt, subsys);
        pkt.extend_from_slice(&0x1234_5678i32.to_be_bytes());
        pkt.extend_from_slice(b"SR");
        pkt.extend_from_slice(&0xDEAD_BEEF_CAFE_BABEu64.to_be_bytes());
        push_nbo_str(&mut pkt, "0123456789abcdef0123456789abcdef01234");
        push_nbo_str(&mut pkt, "HostP1");
        pkt.extend_from_slice(&0i32.to_be_bytes());
        pkt.extend_from_slice(&3i32.to_be_bytes());
        push_nbo_str(&mut pkt, session_id);
        pkt.extend_from_slice(&[0u8; 8]); // zeroed binary HostAddr (ip=0, port=0)
        push_nbo_str(&mut pkt, host_str);
        push_nbo_str(&mut pkt, "0123456789ABCDEF0123456789ABCDEF");
        pkt.extend_from_slice(trailing);
        pkt
    }

    #[test]
    fn rewrites_zeroed_binary_addr_followed_by_nbo_ipv4_string() {
        let sid = "ABCDEFGHIJ0123456789";
        let trailing = b"trailing-session-settings-payload";
        let mut out = [0u8; MAX_LAN_BEACON_BYTES];

        // Growing IPv4 string ("10.0.0.5" -> "198.19.197.147").
        let shown_long = Ipv4Addr::new(198, 19, 197, 147);
        let pkt_grow = build_zero_addr_string_ip_beacon("RELAY", sid, "10.0.0.5", trailing);
        let expected_grow =
            build_zero_addr_string_ip_beacon("RELAY", sid, "198.19.197.147", trailing);
        let (len, port) =
            rewrite_lan_beacon_host_ip(&pkt_grow, shown_long, &mut out).expect("should rewrite");
        assert_eq!(port, None);
        assert_eq!(len, expected_grow.len());
        assert_eq!(&out[..len], &expected_grow[..]);

        // Shrinking IPv4 string ("192.168.100.200" -> "198.18.1.2").
        let shown_short = Ipv4Addr::new(198, 18, 1, 2);
        let pkt_shrink =
            build_zero_addr_string_ip_beacon("RELAY", sid, "192.168.100.200", trailing);
        let expected_shrink =
            build_zero_addr_string_ip_beacon("RELAY", sid, "198.18.1.2", trailing);
        let (len, port) =
            rewrite_lan_beacon_host_ip(&pkt_shrink, shown_short, &mut out).expect("should rewrite");
        assert_eq!(port, None);
        assert_eq!(len, expected_shrink.len());
        assert_eq!(&out[..len], &expected_shrink[..]);

        // IPv4:port string and NUL-terminated string preserve port and NUL suffix.
        let pkt_port = build_zero_addr_string_ip_beacon("RELAY", sid, "10.0.0.5:7777\0", trailing);
        let expected_port =
            build_zero_addr_string_ip_beacon("RELAY", sid, "198.19.197.147:7777\0", trailing);
        let (len, port) =
            rewrite_lan_beacon_host_ip(&pkt_port, shown_long, &mut out).expect("should rewrite");
        assert_eq!(port, Some(7777));
        assert_eq!(len, expected_port.len());
        assert_eq!(&out[..len], &expected_port[..]);

        // Already-shown string IP is a no-op and produces no unrewritten diagnostic.
        assert!(is_lan_beacon_already_shown(&expected_grow, shown_long));
        assert_eq!(
            rewrite_lan_beacon_host_ip(&expected_grow, shown_long, &mut out),
            None
        );
        assert_eq!(
            describe_unrewritten_lan_beacon(&expected_grow, shown_long),
            None
        );

        // Non-rewritable loopback string IP is rejected without leaking the IP.
        let pkt_loopback = build_zero_addr_string_ip_beacon("RELAY", sid, "127.0.0.1", trailing);
        assert_eq!(
            rewrite_lan_beacon_host_ip(&pkt_loopback, shown_long, &mut out),
            None
        );
        let diag = describe_unrewritten_lan_beacon(&pkt_loopback, shown_long).expect("diagnostic");
        assert!(diag.contains("reason=non_rewritable_ip"));
        assert!(!diag.contains("127"));

        // Growing past MAX_LAN_BEACON_BYTES fails safely without panicking and reports overflow.
        let base_len = build_zero_addr_string_ip_beacon("RELAY", sid, "10.0.0.5", &[]).len();
        let pad = vec![0x55u8; MAX_LAN_BEACON_BYTES - base_len];
        let pkt_full = build_zero_addr_string_ip_beacon("RELAY", sid, "10.0.0.5", &pad);
        assert_eq!(pkt_full.len(), MAX_LAN_BEACON_BYTES);
        assert_eq!(
            rewrite_lan_beacon_host_ip(&pkt_full, shown_long, &mut out),
            None
        );
        let overflow_diag =
            describe_unrewritten_lan_beacon(&pkt_full, shown_long).expect("overflow diagnostic");
        assert!(overflow_diag.contains("reason=rewrite_too_large"));
        assert!(!overflow_diag.contains("10.0.0.5"));

        // Non-canonical ports (leading '+' or '0', port < 1024) and whitespace are rejected.
        for bad in [
            "10.0.0.5:+7777",
            "10.0.0.5:0000000000007777",
            "10.0.0.5:80",
            " 10.0.0.5",
            "10.0.0.5 ",
        ] {
            let pkt_bad = build_zero_addr_string_ip_beacon("RELAY", sid, bad, trailing);
            assert_eq!(
                rewrite_lan_beacon_host_ip(&pkt_bad, shown_long, &mut out),
                None,
                "unexpectedly rewrote {bad:?}"
            );
        }
    }
}
