//! How this copy's matches are shared: through PeerParty's presence, one entry each, without the
//! host's addresses. Who reads one puts the address it reaches that player at.

use std::net::{IpAddr, Ipv4Addr};

use peerparty_core::fwd::Forwarder;
use peerparty_core::{Lan, PeerId};

/// Shares this copy's matches, each as its key and its text, in place of the last ones shared
/// under `source`. They are asked for only once there is a LAN to share them on.
pub(super) fn publish(source: &'static str, matches: impl FnOnce() -> Vec<(String, String)>) {
    if crate::net::lan_if_started().is_some() {
        crate::net::set_presence(source, matches());
    }
}

/// The other players' matches whose key starts with `prefix`. `read` gets the player, the
/// address it is reached at, the rest of the key and the text, and drops what is not a match.
pub(super) fn others<T>(
    prefix: &str,
    read: impl Fn(PeerId, Ipv4Addr, &str, &str) -> Option<T>,
) -> Vec<T> {
    let Some(lan) = crate::net::lan_if_started() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (peer, _) in lan.peers() {
        let Some(ip) = host_ip(lan, peer) else {
            continue;
        };
        for (key, text) in lan.presence(peer) {
            out.extend(
                key.strip_prefix(prefix)
                    .and_then(|id| read(peer, ip, id, &text)),
            );
        }
    }
    out
}

/// The address the game reaches `peer` at. On the virtual LAN every player has an address of
/// their own there, the one their game knows itself by, on this PC and on others: a game that
/// writes its address in its packets is only listened to at that one.
pub(super) fn host_ip(lan: &Lan, peer: PeerId) -> Option<Ipv4Addr> {
    let IpAddr::V4(ip) = lan.game_address(peer)? else {
        return None;
    };
    let on_vlan = crate::net::vlan::own_virtual_ip().is_some();
    Some(shown_ip(peer, ip, on_vlan))
}

fn shown_ip(peer: PeerId, ip: Ipv4Addr, on_vlan: bool) -> Ipv4Addr {
    if on_vlan {
        Forwarder::vlan_address_of(peer)
    } else {
        ip
    }
}

#[cfg(test)]
mod tests;
