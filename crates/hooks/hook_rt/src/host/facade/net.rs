//! Core networking, event bus, IP-forwarding, and VLAN facade.

use peerparty_core::{Event, Lan, PeerId};

use crate::host::traits::NetHost;
pub use crate::host::types::Front;

/// Presence metadata key holding the display name of the hosted server.
pub const SERVER_NAME_KEY: &str = "peerparty:server_name";

/// Returns whether PeerParty networking is enabled for this process.
pub fn enabled() -> bool {
    crate::host::host().map_or_else(
        || crate::config::HookConfig::global().process.active,
        NetHost::enabled,
    )
}

/// Returns whether layer `name` is skipped.
pub fn skip(name: &str) -> bool {
    crate::host::host().is_some_and(|h| NetHost::skip(h, name))
}

/// Returns whether `host` belongs to an intercepted online service.
pub fn is_service_host(host: &str) -> bool {
    crate::host::host().is_some_and(|h| NetHost::is_service_host(h, host))
}

/// Returns the shared LAN engine, starting it if needed.
pub fn lan() -> Option<&'static Lan> {
    crate::host::host().and_then(NetHost::lan)
}

/// Returns the shared LAN engine only if it has already been started.
pub fn lan_if_started() -> Option<&'static Lan> {
    crate::host::host().and_then(NetHost::lan_if_started)
}

/// Returns all registered front ends.
pub fn fronts() -> Vec<Front> {
    crate::host::host().map_or_else(Vec::new, NetHost::fronts)
}

/// Returns companion server peers owned by `host`.
pub fn companions_of(host: PeerId) -> Vec<PeerId> {
    crate::host::host().map_or_else(Vec::new, |h| NetHost::companions_of(h, host))
}

/// Returns this process's own companion server peers.
pub fn my_companions() -> Vec<PeerId> {
    crate::host::host().map_or_else(Vec::new, NetHost::my_companions)
}

/// Returns whether `peer` currently has a live host session.
pub fn has_live_host(peer: PeerId) -> bool {
    crate::host::host().is_some_and(|h| NetHost::has_live_host(h, peer))
}

/// Publishes key/value presence metadata from `source`.
pub fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
    if let Some(h) = crate::host::host() {
        NetHost::set_presence(h, source, kv);
    }
}

/// Subscribes `front` to the shared LAN event bus.
pub fn subscribe(front: Front) {
    if let Some(h) = crate::host::host() {
        NetHost::subscribe(h, front);
    }
}

/// Drains all pending events queued for `front`.
pub fn take(front: Front) -> Vec<Event> {
    crate::host::host().map_or_else(Vec::new, |h| NetHost::take(h, front))
}

/// Takes the first event matching `want`, leaving others classified by `others`.
pub fn take_one(
    front: Front,
    want: impl Fn(&Event) -> bool,
    others: impl Fn(&Event) -> bool,
) -> Option<Event> {
    crate::host::host().and_then(|h| NetHost::take_one(h, front, &want, &others))
}

/// Waits up to `timeout` for at least one event to be queued for `front`,
/// returning immediately if its queue is already non-empty.
pub fn wait_events(front: Front, timeout: std::time::Duration) {
    if let Some(h) = crate::host::host() {
        NetHost::wait_events(h, front, timeout);
    } else {
        std::thread::sleep(timeout);
    }
}

/// IP-forwarding subsystem queries.
pub mod ipfwd {
    use std::net::SocketAddr;

    use peerparty_core::PeerId;

    use crate::host::traits::NetIpfwdHost;

    /// Returns whether IP forwarding is active.
    pub fn active() -> bool {
        crate::host::host().is_some_and(NetIpfwdHost::active)
    }

    /// Returns whether socket `connect` calls are hooked for IP forwarding.
    pub fn hooks_connect() -> bool {
        crate::host::host().is_some_and(NetIpfwdHost::hooks_connect)
    }

    /// Resolves a forwarded socket address back to its owning `PeerId`.
    pub fn forwarded_peer(addr: SocketAddr) -> Option<PeerId> {
        crate::host::host().and_then(|h| NetIpfwdHost::forwarded_peer(h, addr))
    }
}

/// Virtual LAN addressing and socket-ownership facade.
pub mod vlan {
    use std::net::{IpAddr, Ipv4Addr};

    use peerparty_core::PeerId;

    use crate::host::traits::NetVlanHost;

    /// RAII guard marking the current thread as re-entering from game code into VLAN hooks.
    pub struct GameCallerGuard {
        host: Option<&'static dyn crate::host::Host>,
    }

    impl GameCallerGuard {
        /// Enters a game-caller scope until the returned guard is dropped.
        pub fn enter() -> Self {
            let host = crate::host::host();
            if let Some(h) = host {
                NetVlanHost::enter_game_caller(h);
            }
            GameCallerGuard { host }
        }
    }

    impl Drop for GameCallerGuard {
        fn drop(&mut self) {
            if let Some(h) = self.host {
                NetVlanHost::leave_game_caller(h);
            }
        }
    }

    /// Returns whether virtual LAN addressing is active.
    pub fn active() -> bool {
        crate::host::host().is_some_and(NetVlanHost::active)
    }

    /// Returns the virtual IPv4 address assigned to `peer`, if any.
    pub fn vlan_ip_for_peer(peer: PeerId) -> Option<Ipv4Addr> {
        crate::host::host().and_then(|h| NetVlanHost::ip_for_peer(h, peer))
    }

    /// Resolves a virtual IPv4 address back to its owning `PeerId`.
    pub fn peer_for_vlan_ip(ip: Ipv4Addr) -> Option<PeerId> {
        crate::host::host().and_then(|h| NetVlanHost::peer_for_ip(h, ip))
    }

    /// Returns this process's own virtual IPv4 address, if assigned.
    pub fn own_virtual_ip() -> Option<Ipv4Addr> {
        crate::host::host().and_then(NetVlanHost::own_virtual_ip)
    }

    /// Registers a socket handle `s` as belonging to PeerParty itself.
    pub fn note_own_socket(s: usize) {
        if let Some(h) = crate::host::host() {
            NetVlanHost::note_own_socket(h, s);
        }
    }

    /// Resolves another local slot's `PeerId` from its backing IP address.
    pub fn other_slot_peer_for_backing(ip: IpAddr) -> Option<PeerId> {
        crate::host::host().and_then(|h| NetVlanHost::other_slot_peer_for_backing(h, ip))
    }
}
