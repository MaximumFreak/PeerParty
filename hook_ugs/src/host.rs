//! Host-crate callbacks wired by `peerparty_hook` at initialization time.

use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::OnceLock;

use peerparty_core::{Event, Lan};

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
pub struct UgsHost {
    pub config_modes_official: fn(&'static str) -> bool,
    pub https_server: fn() -> Option<Ipv4Addr>,
    pub ipc_local_store: fn(&'static str, &Path),
    pub net_enabled: fn() -> bool,
    pub net_skip: fn(&str) -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_subscribe_ugs: fn(),
    pub net_take_ugs: fn() -> Vec<Event>,
    pub saves_write_whole: fn(&Path, &[u8]) -> std::io::Result<()>,
    pub saves_set_aside_unreadable: fn(&Path, &str),
}

static HOST: OnceLock<UgsHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: UgsHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static UgsHost> {
    HOST.get()
}

pub(crate) mod modes {
    pub(crate) fn official(layer: &'static str) -> bool {
        super::host().is_some_and(|h| (h.config_modes_official)(layer))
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

pub(crate) mod ipc {
    use std::path::Path;

    pub(crate) fn local_store(sdk: &'static str, path: &Path) {
        if let Some(h) = super::host() {
            (h.ipc_local_store)(sdk, path);
        }
    }
}

pub(crate) mod net {
    use peerparty_core::{Event, Lan};

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Front {
        Ugs,
    }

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

    pub(crate) fn subscribe(_front: Front) {
        if let Some(h) = super::host() {
            (h.net_subscribe_ugs)();
        }
    }

    pub(crate) fn take(_front: Front) -> Vec<Event> {
        super::host().map_or_else(Vec::new, |h| (h.net_take_ugs)())
    }
}

pub(crate) mod saves {
    use std::path::Path;

    pub(crate) fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
        super::host().map_or_else(
            || std::fs::write(path, data),
            |h| (h.saves_write_whole)(path, data),
        )
    }

    pub(crate) fn set_aside_unreadable(path: &Path, label: &str) {
        if let Some(h) = super::host() {
            (h.saves_set_aside_unreadable)(path, label);
        }
    }
}
