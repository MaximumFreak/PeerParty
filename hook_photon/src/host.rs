//! Host-crate callbacks wired by `peerparty_hook` at initialization time.
//!
//! Keeps `peerparty_hook_photon` decoupled from `hook`'s networking, HTTPS server, and
//! virtual LAN modules while preserving the exact runtime behavior.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::OnceLock;

use peerparty_core::{Lan, PeerId};

/// Callbacks provided by the host `hook` crate.
#[derive(Clone, Copy)]
pub struct PhotonHost {
    pub config_modes_official: fn(&'static str) -> bool,
    pub https_server: fn() -> Option<Ipv4Addr>,
    pub net_enabled: fn() -> bool,
    pub net_skip: fn(&str) -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_lan_if_started: fn() -> Option<&'static Lan>,
    pub net_set_presence: fn(&'static str, Vec<(String, String)>),
    pub ipfwd_active: fn() -> bool,
    pub ipfwd_forwarded_peer: fn(SocketAddr) -> Option<PeerId>,
    pub vlan_active: fn() -> bool,
    pub vlan_note_own_socket: fn(usize),
    pub vlan_other_slot_peer_for_backing: fn(IpAddr) -> Option<PeerId>,
}

static HOST: OnceLock<PhotonHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: PhotonHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static PhotonHost> {
    HOST.get()
}

pub(crate) fn config_modes_official(name: &'static str) -> bool {
    host().is_some_and(|h| (h.config_modes_official)(name))
}

pub(crate) mod https {
    use std::net::Ipv4Addr;

    pub(crate) fn server() -> Option<Ipv4Addr> {
        super::host().and_then(|h| (h.https_server)())
    }
}

pub(crate) mod net {
    use peerparty_core::Lan;

    pub(crate) fn enabled() -> bool {
        super::host().is_some_and(|h| (h.net_enabled)())
    }

    pub(crate) fn skip(name: &str) -> bool {
        super::host().is_some_and(|h| (h.net_skip)(name))
    }

    pub(crate) fn lan() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net_lan)())
    }

    pub(crate) fn lan_if_started() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net_lan_if_started)())
    }

    pub(crate) fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
        if let Some(h) = super::host() {
            (h.net_set_presence)(source, kv);
        }
    }

    pub(crate) mod ipfwd {
        use std::net::SocketAddr;
        use peerparty_core::PeerId;

        pub(crate) fn active() -> bool {
            super::super::host().is_some_and(|h| (h.ipfwd_active)())
        }

        pub(crate) fn forwarded_peer(addr: SocketAddr) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.ipfwd_forwarded_peer)(addr))
        }
    }

    pub(crate) mod vlan {
        use std::net::IpAddr;
        use peerparty_core::PeerId;

        pub(crate) fn active() -> bool {
            super::super::host().is_some_and(|h| (h.vlan_active)())
        }

        pub(crate) fn note_own_socket(s: usize) {
            if let Some(h) = super::super::host() {
                (h.vlan_note_own_socket)(s);
            }
        }

        pub(crate) fn other_slot_peer_for_backing(ip: IpAddr) -> Option<PeerId> {
            super::super::host().and_then(|h| (h.vlan_other_slot_peer_for_backing)(ip))
        }
    }
}
