//! Broadcast relay subnet classification helpers.

use std::net::{IpAddr, Ipv4Addr};

/// Detects this PC's primary default-route IPv4 address and its subnet mask (falling back
/// to `/24` if the interface table does not list a non-zero mask for it).
pub(super) fn detect_primary_net() -> Option<(Ipv4Addr, Ipv4Addr)> {
    let primary = crate::inet::lan_ipv4()?;
    let mask = crate::sys::ipv4_networks()
        .into_iter()
        .find_map(|(a, m)| {
            let m_bits = u32::from_be_bytes(m);
            (Ipv4Addr::from(a) == primary && m_bits != 0).then(|| Ipv4Addr::from(m))
        })
        .unwrap_or(Ipv4Addr::new(255, 255, 255, 0));
    Some((primary, mask))
}

/// Whether `peer_ip` is a non-loopback, non-unspecified IPv4 address outside the primary
/// default-route subnet (so OS `255.255.255.255` won't reach it on a secondary NIC / VPN /
/// virtual LAN adapter).
fn is_off_primary_subnet(
    peer_ip: Option<IpAddr>,
    primary_net: Option<(Ipv4Addr, Ipv4Addr)>,
) -> bool {
    let ip = match peer_ip {
        Some(IpAddr::V4(v4)) => v4,
        Some(IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => v4,
            None => return false,
        },
        None => return false,
    };
    if ip.is_loopback() || ip.is_unspecified() {
        return false;
    }
    let Some((primary_ip, mask)) = primary_net else {
        return false;
    };
    let mask_bits = u32::from(mask);
    (u32::from(ip) & mask_bits) != (u32::from(primary_ip) & mask_bits)
}

/// Whether a peer should receive relayed broadcasts given its trust class, direct/shown
/// IP, local-slot membership, virtual LAN mode, and our primary default-route subnet.
pub(super) fn should_relay_peer(
    is_internet: bool,
    peer_ip: Option<IpAddr>,
    is_local_slot: bool,
    vlan: bool,
    primary_net: Option<(Ipv4Addr, Ipv4Addr)>,
) -> bool {
    if is_internet {
        return true;
    }
    if is_local_slot {
        return false;
    }
    if vlan {
        // Without a local peer list (or before a same-PC copy registers), loopback LAN
        // peers on non-test runs are already on this PC.
        return crate::loopback_only() || peer_ip.is_none_or(|ip| !ip.is_loopback());
    }
    is_off_primary_subnet(peer_ip, primary_net)
}
