//! Host-crate callbacks wired by `peerparty_hook` at initialization time.
//!
//! Keeps `peerparty_hook_rallyhere` decoupled from `hook`'s networking, HTTPS server,
//! EOS, and Steam account modules while preserving exact runtime behavior.

use std::net::Ipv4Addr;
use std::sync::OnceLock;

use peerparty_core::{Event, Lan, PeerId};

/// Callbacks provided by the host `hook` crate.
#[derive(Clone, Copy)]
pub struct RallyHereHost {
    pub config_modes_official: fn(&'static str) -> bool,
    pub config_modes_is_official_mode: fn(&'static str) -> bool,
    pub eos_product_user_id: fn(PeerId) -> String,
    pub hub_steam_id: fn(PeerId) -> u64,
    pub https_server: fn() -> Option<Ipv4Addr>,
    pub https_add_header: fn(&str, &str),
    pub net_enabled: fn() -> bool,
    pub net_skip: fn(&str) -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_lan_if_started: fn() -> Option<&'static Lan>,
    pub net_set_presence: fn(&'static str, Vec<(String, String)>),
    pub net_subscribe_rallyhere: fn(),
    pub net_take_rallyhere: fn() -> Vec<Event>,
}

static HOST: OnceLock<RallyHereHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: RallyHereHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static RallyHereHost> {
    HOST.get()
}

pub(crate) fn config_modes_official(name: &'static str) -> bool {
    host().is_some_and(|h| (h.config_modes_official)(name))
}

pub(crate) fn config_modes_is_official_mode(name: &'static str) -> bool {
    host().is_some_and(|h| (h.config_modes_is_official_mode)(name))
}

pub(crate) mod eos {
    use peerparty_core::PeerId;

    pub(crate) fn product_user_id(peer: PeerId) -> String {
        super::host().map_or_else(|| peer.hex(), |h| (h.eos_product_user_id)(peer))
    }
}

pub(crate) mod hub {
    pub(crate) mod accounts {
        use peerparty_core::PeerId;

        pub(crate) fn steam_id(peer: PeerId) -> u64 {
            super::super::host().map_or_else(
                || {
                    let b = [peer.0[0], peer.0[1], peer.0[2], peer.0[3]];
                    let account = u32::from_le_bytes(b) | 0x8000_0000;
                    (1u64 << 56) | (1u64 << 52) | (1u64 << 32) | u64::from(account)
                },
                |h| (h.hub_steam_id)(peer),
            )
        }
    }
}

pub(crate) mod https {
    use std::net::Ipv4Addr;

    pub(crate) fn server() -> Option<Ipv4Addr> {
        super::host().and_then(|h| (h.https_server)())
    }

    pub mod server {
        /// Minimal HTTP request view used by RallyHere routes (mirrors `hook::https::Request`).
        pub struct Request {
            pub method: String,
            pub path: String,
            pub headers: Vec<(String, String)>,
            pub body: Vec<u8>,
        }

        impl Request {
            pub fn header(&self, name: &str) -> Option<&str> {
                self.headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.as_str())
            }
        }

        pub(crate) fn add_header(name: &str, value: &str) {
            if let Some(h) = super::super::host() {
                (h.https_add_header)(name, value);
            }
        }
    }
}

pub(crate) mod net {
    use peerparty_core::{Event, Lan};

    #[derive(Clone, Copy)]
    pub(crate) enum Front {
        RallyHere,
    }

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

    pub(crate) fn subscribe(_front: Front) {
        if let Some(h) = super::host() {
            (h.net_subscribe_rallyhere)();
        }
    }

    pub(crate) fn take(_front: Front) -> Vec<Event> {
        super::host().map_or_else(Vec::new, |h| (h.net_take_rallyhere)())
    }
}
