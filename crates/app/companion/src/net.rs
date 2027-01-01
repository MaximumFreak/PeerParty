//! Local LAN and USB-C IPv4 address discovery for Companion Screen URLs and TLS SANs.
//!
//! Filters out loopback (`127.0.0.0/8`), link-local APIPA (`169.254.0.0/16`), and
//! PeerParty's own synthetic per-copy virtual LAN (`10.240.0.0/12`), preferring the
//! primary default-route LAN interface first.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

use peerparty_base::own;

/// Returns `true` if `ip` belongs to PeerParty's synthetic virtual LAN (`10.240.0.0/12`).
pub fn is_peerparty_vlan(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10 && (o[1] & 0xF0) == 0xF0
}

/// Returns `true` if `ip` is a usable LAN / USB-C address for companion devices.
pub fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_multicast()
        && !ip.is_broadcast()
        && !is_peerparty_vlan(ip)
}

fn prefer_private_after_first(out: &mut [Ipv4Addr]) {
    if let Some(rest) = out.get_mut(1..) {
        rest.sort_by_key(|ip| !ip.is_private());
    }
}

/// Discovers candidate local IPv4 addresses ordered by preference (default-route LAN IP first,
/// followed by other RFC1918 / USB-C tether adapters, falling back to `127.0.0.1` if offline).
pub fn discover_lan_ipv4s() -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = Vec::new();
    if let Some(primary) = probe_primary_route_ipv4()
        && is_usable_lan_ipv4(primary)
    {
        out.push(primary);
    }
    for ip in enumerate_interface_ipv4s() {
        if is_usable_lan_ipv4(ip) && !out.contains(&ip) {
            out.push(ip);
        }
    }
    // Prefer RFC1918 private LAN addresses ahead of public/CGNAT ones when no default route won.
    prefer_private_after_first(&mut out);
    if out.is_empty() {
        out.push(Ipv4Addr::LOCALHOST);
    }
    out
}

/// Picks the single best local IPv4 address for the QR code URL.
pub fn primary_lan_ipv4() -> Ipv4Addr {
    if let Some(primary) = probe_primary_route_ipv4()
        && is_usable_lan_ipv4(primary)
    {
        return primary;
    }
    discover_lan_ipv4s()
        .into_iter()
        .next()
        .unwrap_or(Ipv4Addr::LOCALHOST)
}

/// Probes the OS routing table without sending any packets by connecting an unbound UDP socket
/// to a non-local address and reading `local_addr()`.
fn probe_primary_route_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    let _own_guard = sock.local_addr().ok().map(|a| own::udp(a.port()));
    // Connecting a UDP socket performs only a kernel routing lookup; no packet is sent.
    for target in [
        SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 80),
        SocketAddrV4::new(Ipv4Addr::new(10, 255, 255, 1), 80),
    ] {
        if sock.connect(target).is_ok()
            && let Ok(std::net::SocketAddr::V4(local)) = sock.local_addr()
            && is_usable_lan_ipv4(*local.ip())
        {
            return Some(*local.ip());
        }
    }
    None
}

#[cfg(windows)]
fn enumerate_interface_ipv4s() -> Vec<Ipv4Addr> {
    use windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    // Back with `Vec<u64>` so the buffer is 8-byte aligned for `IP_ADAPTER_ADDRESSES_LH` on x64.
    let mut buf: Vec<u64> = vec![0u64; (size as usize).div_ceil(8)];
    let mut ok = false;
    for _ in 0..3 {
        // SAFETY: `buf` is 8-byte aligned and holds at least `size` bytes.
        let rc = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET),
                flags,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut size,
            )
        };
        if rc == 0 {
            ok = true;
            break;
        }
        if rc == ERROR_BUFFER_OVERFLOW && size > 0 && size <= 4 * 1024 * 1024 {
            buf.resize((size as usize).div_ceil(8), 0);
            continue;
        }
        return Vec::new();
    }
    if !ok {
        return Vec::new();
    }

    let mut addrs = Vec::new();
    let mut cur = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !cur.is_null() {
        // SAFETY: `cur` points inside `buf` populated by a successful `GetAdaptersAddresses` call.
        let adapter = unsafe { &*cur };
        // IfOperStatusUp == 1
        if adapter.OperStatus == 1 {
            let mut ua = adapter.FirstUnicastAddress;
            while !ua.is_null() {
                // SAFETY: `ua` is a valid element of the adapter's unicast linked list.
                let unicast = unsafe { &*ua };
                let sa = unicast.Address.lpSockaddr;
                if !sa.is_null() {
                    // SAFETY: `sa` points to a valid `SOCKADDR` with `sa_family` populated.
                    let family = unsafe { (*sa).sa_family };
                    if family == AF_INET {
                        // SAFETY: `family == AF_INET` guarantees `sa` is a `SOCKADDR_IN`.
                        let sin = unsafe { &*(sa.cast::<SOCKADDR_IN>()) };
                        // SAFETY: `S_un.S_addr` is a `u32` in network byte order.
                        let ip = Ipv4Addr::from(u32::from_be(unsafe { sin.sin_addr.S_un.S_addr }));
                        addrs.push(ip);
                    }
                }
                ua = unicast.Next;
            }
        }
        cur = adapter.Next;
    }
    addrs
}

#[cfg(unix)]
fn enumerate_interface_ipv4s() -> Vec<Ipv4Addr> {
    let mut addrs = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `head` is an initialized out-pointer; freed via `freeifaddrs` before return.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return addrs;
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` walks the valid linked list returned by `getifaddrs`.
        let ifa = unsafe { &*cur };
        let is_up = (ifa.ifa_flags & (libc::IFF_UP as u32)) != 0;
        let is_loop = (ifa.ifa_flags & (libc::IFF_LOOPBACK as u32)) != 0;
        if is_up && !is_loop && !ifa.ifa_addr.is_null() {
            // SAFETY: `ifa_addr` is non-null and holds a valid socket address header.
            let family = unsafe { (*ifa.ifa_addr).sa_family as i32 };
            if family == libc::AF_INET {
                // SAFETY: `family == AF_INET` guarantees `ifa_addr` is a `sockaddr_in`.
                let sin = unsafe { &*(ifa.ifa_addr.cast::<libc::sockaddr_in>()) };
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                addrs.push(ip);
            }
        }
        cur = ifa.ifa_next;
    }
    if !head.is_null() {
        // SAFETY: `head` was allocated by `getifaddrs` above and is freed once here.
        unsafe { libc::freeifaddrs(head) };
    }
    addrs
}

#[cfg(not(any(windows, unix)))]
fn enumerate_interface_ipv4s() -> Vec<Ipv4Addr> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_loopback_apipa_and_peerparty_vlan() {
        assert!(!is_usable_lan_ipv4(Ipv4Addr::LOCALHOST));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(169, 254, 10, 5)));
        assert!(is_peerparty_vlan(Ipv4Addr::new(10, 240, 0, 1)));
        assert!(is_peerparty_vlan(Ipv4Addr::new(10, 255, 255, 254)));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(10, 240, 12, 3)));
        assert!(is_usable_lan_ipv4(Ipv4Addr::new(192, 168, 1, 42)));
        assert!(is_usable_lan_ipv4(Ipv4Addr::new(10, 0, 0, 15)));
    }

    #[test]
    fn discover_always_returns_at_least_one_ip() {
        let ips = discover_lan_ipv4s();
        assert!(!ips.is_empty());
    }

    #[test]
    fn prefers_private_ips_after_primary() {
        let mut empty = Vec::new();
        prefer_private_after_first(&mut empty);
        assert!(empty.is_empty());

        let primary = Ipv4Addr::new(100, 64, 0, 1);
        let pub_a = Ipv4Addr::new(198, 51, 100, 1);
        let priv_a = Ipv4Addr::new(192, 168, 1, 10);
        let pub_b = Ipv4Addr::new(203, 0, 113, 2);
        let priv_b = Ipv4Addr::new(10, 0, 0, 5);
        let mut ips = vec![primary, pub_a, priv_a, pub_b, priv_b];
        prefer_private_after_first(&mut ips);
        assert_eq!(ips, vec![primary, priv_a, priv_b, pub_a, pub_b]);
    }
}
