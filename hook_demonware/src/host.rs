//! Host-crate callbacks wired by `peerparty_hook` at initialization time.

use std::net::Ipv4Addr;
use std::sync::OnceLock;

use peerparty_core::Lan;

/// Minimal HTTP request representation passed from `hook::https`.
#[derive(Clone, Debug)]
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

/// Callbacks provided by the host `hook` crate.
#[derive(Clone, Copy)]
pub struct DemonwareHost {
    pub config_modes_official: fn(&'static str) -> bool,
    pub hub_my_steam_id: fn() -> u64,
    pub https_server: fn() -> Option<Ipv4Addr>,
    pub net_enabled: fn() -> bool,
    pub net_skip: fn(&str) -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_lan_if_started: fn() -> Option<&'static Lan>,
    pub net_set_presence: fn(&'static str, Vec<(String, String)>),
}

static HOST: OnceLock<DemonwareHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: DemonwareHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static DemonwareHost> {
    HOST.get()
}

pub(crate) mod modes {
    pub(crate) fn official(layer: &'static str) -> bool {
        super::host().is_some_and(|h| (h.config_modes_official)(layer))
    }
}

pub(crate) mod hub {
    pub(crate) mod accounts {
        pub(crate) fn my_steam_id() -> u64 {
            super::super::host().map_or(0, |h| (h.hub_my_steam_id)())
        }
    }
}

pub(crate) mod https {
    use std::net::Ipv4Addr;

    pub(crate) mod server {
        pub use super::super::Request;
    }

    pub(crate) fn server() -> Option<Ipv4Addr> {
        super::host().and_then(|h| (h.https_server)())
    }
}

pub(crate) mod net {
    use peerparty_core::Lan;

    pub(crate) fn enabled() -> bool {
        super::host()
            .map_or_else(|| crate::config::HookConfig::global().active, |h| (h.net_enabled)())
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
}
