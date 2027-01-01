use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;

use peerparty_core::fwd::{self, Forwarder};

use super::state::STATE;
use crate::log;

pub(super) const AF_INET: u16 = 2;
pub(super) const AF_INET6: u16 = 23;

/// The size of what `rewritten` hands back (a sockaddr_in6, the larger). The length
/// Winsock is told with it is cut to this: a game's own may be a SOCKADDR_STORAGE's,
/// and Winsock would read that far past the end of ours.
pub(super) const ADDR_MAX: i32 = 28;

/// A socket address the game passed: IPv4, or IPv4-mapped IPv6 (`true`).
///
/// # Safety
/// If `sa` is non-null and `len >= 16`, `sa` must be readable for `len.min(28)` bytes.
pub(super) unsafe fn parse(sa: *const u8, len: i32) -> Option<(SocketAddrV4, bool)> {
    if sa.is_null() || len < 16 {
        return None;
    }
    // SAFETY: Caller guarantees `sa` is readable for `len.min(28)` bytes when non-null and `len >= 16`.
    let b = unsafe { std::slice::from_raw_parts(sa, (len as usize).min(28)) };
    let &[b0, b1, b2, b3, b4, b5, b6, b7, ..] = b else {
        return None;
    };
    let port = u16::from_be_bytes([b2, b3]);
    match u16::from_le_bytes([b0, b1]) {
        AF_INET => Some((
            SocketAddrV4::new(Ipv4Addr::new(b4, b5, b6, b7), port),
            false,
        )),
        AF_INET6 => {
            let a: [u8; 16] = b.get(8..24)?.try_into().ok()?;
            std::net::Ipv6Addr::from(a)
                .to_ipv4_mapped()
                .map(|v4| (SocketAddrV4::new(v4, port), true))
        }
        _ => None,
    }
}

/// Writes `to` over the address part of `sa` (its family kept, clearing `sin6_scope_id`
/// on IPv6 buffers of full size so IPv4-mapped stand-ins carry no stale link scope).
/// When `preserve_unspec` is `true`, `0.0.0.0` is written as `::` on IPv6 buffers.
///
/// # Safety
/// `sa` must be valid for writes of `28` bytes (if `v6 && len >= 28`), `24` bytes (if `v6`), or `8` bytes (IPv4).
pub(in crate::net) unsafe fn put_with(
    sa: *mut u8,
    to: SocketAddrV4,
    v6: bool,
    len: i32,
    preserve_unspec: bool,
) {
    let n = if v6 {
        if len >= 28 { 28 } else { 24 }
    } else {
        8
    };
    // SAFETY: Caller guarantees `sa` is valid for writes of `n` bytes.
    let b = unsafe { std::slice::from_raw_parts_mut(sa, n) };
    if let Some(dst) = b.get_mut(2..4) {
        dst.copy_from_slice(&to.port().to_be_bytes());
    }
    if v6 {
        let octets = if preserve_unspec && to.ip().is_unspecified() {
            std::net::Ipv6Addr::UNSPECIFIED.octets()
        } else {
            to.ip().to_ipv6_mapped().octets()
        };
        if let Some(dst) = b.get_mut(8..24) {
            dst.copy_from_slice(&octets);
        }
        if let Some(dst) = b.get_mut(24..28) {
            dst.copy_from_slice(&0u32.to_ne_bytes());
        }
    } else if let Some(dst) = b.get_mut(4..8) {
        dst.copy_from_slice(&to.ip().octets());
    }
}

/// Writes `to` over the address part of `sa` (its family kept, clearing `sin6_scope_id`
/// on IPv6 buffers of full size so IPv4-mapped stand-ins carry no stale link scope).
///
/// # Safety
/// `sa` must be valid for writes of `28` bytes (if `v6 && len >= 28`), `24` bytes (if `v6`), or `8` bytes (IPv4).
pub(super) unsafe fn put(sa: *mut u8, to: SocketAddrV4, v6: bool, len: i32) {
    // SAFETY: Forwarding identical buffer preconditions to `put_with`.
    unsafe { put_with(sa, to, v6, len, false) };
}

/// A socket address from recvfrom/accept/getpeername: IPv4, IPv4-mapped IPv6 (`true`,
/// normalized to `SocketAddr::V4`), or native IPv6 (`true`, e.g. `[::1]`).
///
/// # Safety
/// If `sa` is non-null and `len >= 16`, `sa` must be readable for `len.min(28)` bytes.
pub(super) unsafe fn parse_addr(sa: *const u8, len: i32) -> Option<(std::net::SocketAddr, bool)> {
    if sa.is_null() || len < 16 {
        return None;
    }
    // SAFETY: Caller guarantees `sa` is readable for `len.min(28)` bytes when non-null and `len >= 16`.
    let b = unsafe { std::slice::from_raw_parts(sa, (len as usize).min(28)) };
    let &[b0, b1, b2, b3, b4, b5, b6, b7, ..] = b else {
        return None;
    };
    let port = u16::from_be_bytes([b2, b3]);
    match u16::from_le_bytes([b0, b1]) {
        AF_INET => Some((
            std::net::SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(b4, b5, b6, b7), port)),
            false,
        )),
        AF_INET6 => {
            let a: [u8; 16] = b.get(8..24)?.try_into().ok()?;
            let ip6 = std::net::Ipv6Addr::from(a);
            match ip6.to_ipv4_mapped() {
                Some(v4) => Some((std::net::SocketAddr::V4(SocketAddrV4::new(v4, port)), true)),
                None => Some((
                    std::net::SocketAddr::V6(std::net::SocketAddrV6::new(ip6, port, 0, 0)),
                    true,
                )),
            }
        }
        _ => None,
    }
}

/// A copy of the game's address with `to` in it.
///
/// # Safety
/// `sa` must be readable for `len.min(28)` bytes and hold a valid IPv4 or IPv6 sockaddr matching `v6`.
pub(in crate::net) unsafe fn rewritten_with(
    sa: *const u8,
    len: i32,
    to: SocketAddrV4,
    v6: bool,
    preserve_unspec: bool,
) -> [u8; 28] {
    let mut buf = [0u8; 28];
    let n = (len as usize).min(28);
    // SAFETY: Caller guarantees `sa` is readable for `n` bytes and `buf` is a 28-byte local array.
    unsafe {
        std::ptr::copy_nonoverlapping(sa, buf.as_mut_ptr(), n);
        put_with(buf.as_mut_ptr(), to, v6, n as i32, preserve_unspec);
    }
    buf
}

/// A copy of the game's address with `to` in it.
///
/// # Safety
/// `sa` must be readable for `len.min(28)` bytes and hold a valid IPv4 or IPv6 sockaddr matching `v6`.
pub(super) unsafe fn rewritten(sa: *const u8, len: i32, to: SocketAddrV4, v6: bool) -> [u8; 28] {
    // SAFETY: Forwarding identical buffer preconditions to `rewritten_with`.
    unsafe { rewritten_with(sa, len, to, v6, false) }
}

/// A copy of the game's address with `to` (IPv4 or IPv6) written into it, or `None` if incompatible.
///
/// # Safety
/// `sa` must be readable for `len.min(28)` bytes and match `v6`.
pub(super) unsafe fn rewritten_addr(
    sa: *const u8,
    len: i32,
    to: std::net::SocketAddr,
    v6: bool,
) -> Option<[u8; 28]> {
    match (to, v6) {
        // SAFETY: Caller guarantees `sa` is readable for `len.min(28)` bytes and matches `v6`.
        (std::net::SocketAddr::V4(a), _) => Some(unsafe { rewritten(sa, len, a, v6) }),
        (std::net::SocketAddr::V6(a), true) if len >= 28 => {
            let mut buf = [0u8; 28];
            // SAFETY: Caller guarantees `sa` is readable for at least 28 bytes and `buf` is 28 bytes.
            unsafe { std::ptr::copy_nonoverlapping(sa, buf.as_mut_ptr(), 28) };
            buf[2..4].copy_from_slice(&a.port().to_be_bytes());
            buf[8..24].copy_from_slice(&a.ip().octets());
            buf[24..28].copy_from_slice(&0u32.to_ne_bytes());
            Some(buf)
        }
        _ => None,
    }
}

/// The socket's own port, binding it (as sending would) if it isn't bound yet.
///
/// # Safety
/// `s` must be a valid Winsock socket handle.
pub(super) unsafe fn local_port(s: usize, v6: bool) -> Option<u16> {
    if let Some(port) = STATE.cached_local_port(s) {
        return Some(port);
    }
    use windows_sys::Win32::Networking::WinSock::{SOCKADDR, bind, getsockname};
    let mut buf = [0u8; 28];
    let mut len = 28i32;
    // SAFETY: `buf` is 28 bytes (`>= sizeof(SOCKADDR_IN6)`) and `len` matches its capacity.
    if unsafe { getsockname(s, buf.as_mut_ptr().cast::<SOCKADDR>(), &mut len) } != 0 {
        let mut any = [0u8; 28];
        any[0..2].copy_from_slice(&(if v6 { AF_INET6 } else { AF_INET }).to_le_bytes());
        let n = if v6 { 28 } else { 16 };
        // SAFETY: `any` is 28 bytes and `n` is 28 (IPv6) or 16 (IPv4).
        if unsafe { bind(s, any.as_ptr().cast::<SOCKADDR>(), n) } != 0 {
            return None;
        }
        len = 28;
        // SAFETY: `buf` is 28 bytes and `len` matches its capacity.
        if unsafe { getsockname(s, buf.as_mut_ptr().cast::<SOCKADDR>(), &mut len) } != 0 {
            return None;
        }
    }
    let port = u16::from_be_bytes([buf[2], buf[3]]);
    STATE.note_local_port(s, port);
    Some(port)
}

/// Whether `s` is a datagram (UDP) socket.
///
/// # Safety
/// `s` must be a valid Winsock socket handle.
pub(in crate::net) unsafe fn is_datagram(s: usize) -> bool {
    if let Some(udp) = STATE.cached_is_datagram(s) {
        return udp;
    }
    use windows_sys::Win32::Networking::WinSock::{SO_TYPE, SOCK_DGRAM, SOL_SOCKET, getsockopt};
    let mut t = 0i32;
    let mut n = size_of::<i32>() as i32;
    // SAFETY: `t` and `n` are valid stack locals sized for `SO_TYPE`.
    let udp = unsafe {
        getsockopt(s, SOL_SOCKET, SO_TYPE, (&mut t as *mut i32).cast(), &mut n) == 0
            && t == SOCK_DGRAM
    };
    STATE.note_is_datagram(s, udp);
    udp
}

/// Checks if an outbound UDP send is a game LAN broadcast/multicast to relay to remote peers.
///
/// # Safety
/// `s` must be a valid socket handle and `to` (when non-null with `len >= 16`) must be readable for `len.min(28)` bytes.
pub(super) unsafe fn broadcast_target(
    s: usize,
    to: *const u8,
    len: i32,
) -> Option<(&'static Arc<Forwarder>, u16, SocketAddrV4)> {
    let f = STATE.fwd()?;
    if !f.has_relay_peers() {
        return None;
    }
    // SAFETY: Caller guarantees `to` is readable for `len.min(28)` bytes when non-null and `len >= 16`.
    let (dest, v6) = unsafe { parse(to, len) }?;
    if f.is_routable_ip(*dest.ip())
        || fwd::is_excluded_broadcast(dest)
        || !f.is_broadcast_dest(*dest.ip())
        // SAFETY: Caller guarantees `s` is a valid socket handle.
        || !unsafe { is_datagram(s) }
    {
        return None;
    }
    // SAFETY: Caller guarantees `s` is a valid socket handle.
    let local = unsafe { local_port(s, v6) }?;
    Some((f, local, dest))
}

/// Where a datagram to `to` really goes (`None`: unchanged).
///
/// # Safety
/// `s` must be a valid socket handle and `to` (when non-null with `len >= 16`) must be readable for `len.min(28)` bytes.
pub(super) unsafe fn udp_target(s: usize, to: *const u8, len: i32) -> Option<[u8; 28]> {
    // SAFETY: Caller guarantees `to` is readable for `len.min(28)` bytes when non-null and `len >= 16`.
    let (dest, v6) = unsafe { parse(to, len) }?;
    crate::steam::gs::note_join_socket(*dest.ip(), dest.port());
    if !fwd::is_routable(*dest.ip()) {
        return None;
    }
    let f = STATE.forwarder_soon()?;
    if !f.is_routable_ip(*dest.ip()) {
        return None;
    }
    // SAFETY: Caller guarantees `s` is a valid socket handle.
    let local = unsafe { local_port(s, v6) }?;
    let via = f.udp_dest(dest, local)?;
    // SAFETY: `parse` succeeded so `to` is readable for `len.min(28)` bytes and matches `v6`.
    unsafe { rewritten_addr(to, len, via, v6) }
}

/// Where a connection to `to` really goes (`None`: unchanged).
///
/// # Safety
/// `to` (when non-null with `len >= 16`) must be readable for `len.min(28)` bytes.
pub(super) unsafe fn tcp_target(to: *const u8, len: i32) -> Option<[u8; 28]> {
    // SAFETY: Caller guarantees `to` is readable for `len.min(28)` bytes when non-null and `len >= 16`.
    let (dest, v6) = unsafe { parse(to, len) }?;
    crate::steam::gs::note_join_socket(*dest.ip(), dest.port());
    // Photon's wss:// servers end their TLS in this process (photon/wss.rs).
    if let Some(via) = crate::photon::wss::tcp_target(dest) {
        // SAFETY: `parse` succeeded so `to` is readable for `len.min(28)` bytes and matches `v6`.
        return Some(unsafe { rewritten(to, len, via, v6) });
    }
    if !fwd::is_routable(*dest.ip()) {
        return None;
    }
    let f = STATE.forwarder_soon()?;
    if !f.is_routable_ip(*dest.ip()) {
        return None;
    }
    let via = f.tcp_dest(dest)?;
    log!("ipfwd: a connection to {dest} goes over peerparty");
    // SAFETY: `parse` succeeded so `to` is readable for `len.min(28)` bytes and matches `v6`.
    Some(unsafe { rewritten(to, len, via, v6) })
}

/// Where a `connect` to `to` really goes when `is_udp` is already known: a UDP socket
/// to the forwarder's local socket for that peer and port, a TCP one to its stream listener
/// (`None`: unchanged).
///
/// # Safety
/// `s` must be a valid socket handle and `to` (when non-null with `len >= 16`) must be readable for `len.min(28)` bytes.
pub(super) unsafe fn connect_target_known(
    s: usize,
    to: *const u8,
    len: i32,
    is_udp: bool,
) -> Option<[u8; 28]> {
    if is_udp {
        // SAFETY: Caller guarantees `s` and `to`/`len` are valid.
        let via = unsafe { udp_target(s, to, len) };
        if via.is_some() {
            crate::log_throttled!(4, |n| log!(
                "ipfwd: a UDP socket connected to a stand-in goes over peerparty (n={n})"
            ));
        }
        return via;
    }
    // SAFETY: Caller guarantees `to`/`len` are valid.
    unsafe { tcp_target(to, len) }
}

/// Where a `connect` to `to` really goes: a UDP socket to the forwarder's local socket
/// for that peer and port, a TCP one to its stream listener (`None`: unchanged).
///
/// # Safety
/// `s` must be a valid socket handle and `to` (when non-null with `len >= 16`) must be readable for `len.min(28)` bytes.
#[cfg(test)]
pub(super) unsafe fn connect_target(s: usize, to: *const u8, len: i32) -> Option<[u8; 28]> {
    // SAFETY: Caller guarantees `s` and `to`/`len` are valid.
    unsafe { connect_target_known(s, to, len, is_datagram(s)) }
}

/// Shows a datagram from one of the forwarder's local sockets as from the peer, or
/// translates a local virtual LAN / slot-loopback sender back to what the game expects.
///
/// # Safety
/// When non-null, `fromlen` must be readable and `from` must be writable for `*fromlen` bytes.
pub(super) unsafe fn fix_from(s: usize, from: *mut u8, fromlen: *mut i32) {
    if from.is_null() || fromlen.is_null() {
        return;
    }
    if let Some(f) = STATE.fwd() {
        // SAFETY: `fromlen` is non-null and caller guarantees it is readable.
        let len = unsafe { *fromlen };
        // A game socket bound to a LAN address gets its peers' datagrams from aliases on
        // that address, not loopback; an IPv6-only socket gets them from `[::1]`.
        // SAFETY: Caller guarantees `from` is readable/writable for `len` bytes.
        if let Some((src, v6)) = unsafe { parse_addr(from, len) }
            && f.may_be_alias(src.ip())
            && let Some(peer) = f.udp_from(src)
        {
            // SAFETY: `parse_addr` succeeded with `len >= 16` and matching `v6`.
            unsafe { put(from, peer, v6, len) };
            return;
        }
    }
    if crate::net::vlan::active() {
        // SAFETY: Caller guarantees `from` and `fromlen` are valid output buffers.
        unsafe { crate::net::vlan::rewrite_inbound_addr(s, from, fromlen) };
    }
}

/// Shows a TCP connection accepted from the forwarder as coming from the peer's
/// synthetic address (keeping the ephemeral port so concurrent streams stay distinct),
/// or translates a local virtual LAN / slot-loopback peer.
///
/// # Safety
/// When non-null, `salen` must be readable and `sa` must be writable for `*salen` bytes.
pub(super) unsafe fn fix_accepted_peer(s: usize, sa: *mut u8, salen: *mut i32) {
    if sa.is_null() || salen.is_null() {
        return;
    }
    if let Some(f) = STATE.fwd()
        && f.has_incoming_tcp()
    {
        // SAFETY: `salen` is non-null and caller guarantees it is readable.
        let len = unsafe { *salen };
        // SAFETY: Caller guarantees `sa` is readable/writable for `len` bytes.
        if let Some((src, v6)) = unsafe { parse_addr(sa, len) }
            && let Some(peer) = f.forwarded_tcp_peer(src)
        {
            // SAFETY: `parse_addr` succeeded with `len >= 16` and matching `v6`.
            unsafe {
                put(
                    sa,
                    SocketAddrV4::new(f.display_address_of(peer), src.port()),
                    v6,
                    len,
                );
            };
            return;
        }
    }
    if crate::net::vlan::active() {
        // SAFETY: Caller guarantees `sa` and `salen` are valid output buffers.
        unsafe { crate::net::vlan::rewrite_inbound_addr(s, sa, salen) };
    }
}

/// Shows `getpeername` as the peer's synthetic address: client-side redirected TCP/UDP
/// sockets report their original stand-in/virtual IP, server-side accepted TCP sockets
/// report the peer's display address, and local virtual LAN / slot-loopback sockets
/// reverse-translate their kernel loopback address.
///
/// # Safety
/// `s` must be a valid socket handle; when non-null, `namelen` must be readable and `name` must be writable for `*namelen` bytes.
pub(super) unsafe fn fix_peer_name(s: usize, name: *mut u8, namelen: *mut i32) {
    if name.is_null() || namelen.is_null() {
        return;
    }
    if let Some(f) = STATE.fwd() {
        // SAFETY: `namelen` is non-null and caller guarantees it is readable.
        let len = unsafe { *namelen };
        // SAFETY: Caller guarantees `name` is readable/writable for `len` bytes.
        if let Some((src, v6)) = unsafe { parse_addr(name, len) } {
            // SAFETY: Caller guarantees `s` is a valid socket handle.
            if unsafe { is_datagram(s) } {
                if f.may_be_alias(src.ip())
                    && let Some(dest) = f.udp_from(src)
                {
                    // SAFETY: `parse_addr` succeeded with `len >= 16` and matching `v6`.
                    unsafe { put(name, dest, v6, len) };
                    return;
                }
            } else {
                if let std::net::SocketAddr::V4(v4) = src
                    && v4.ip().is_loopback()
                    && let Some(dest) = f.tcp_peer_dest_of(v4)
                {
                    // SAFETY: `parse_addr` succeeded with `len >= 16` and matching `v6`.
                    unsafe { put(name, dest, v6, len) };
                    return;
                }
                if f.has_incoming_tcp()
                    && let Some(peer) = f.forwarded_tcp_peer(src)
                {
                    // SAFETY: `parse_addr` succeeded with `len >= 16` and matching `v6`.
                    unsafe {
                        put(
                            name,
                            SocketAddrV4::new(f.display_address_of(peer), src.port()),
                            v6,
                            len,
                        );
                    };
                    return;
                }
            }
        }
    }
    if crate::net::vlan::active() {
        // SAFETY: Caller guarantees `name` and `namelen` are valid output buffers.
        unsafe { crate::net::vlan::rewrite_inbound_addr(s, name, namelen) };
    }
}
