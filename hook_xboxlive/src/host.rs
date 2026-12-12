//! Host-crate callbacks wired by `peerparty_hook` at initialization time.

use std::net::Ipv4Addr;
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::{Lan, PeerId};
use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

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

/// How long a request passed on may take: to connect, and in all.
#[derive(Clone, Copy, Debug)]
pub struct Waits {
    pub connect: Duration,
    pub answer: Duration,
}

/// Callbacks provided by the host `hook` crate.
#[derive(Clone, Copy)]
pub struct XboxLiveHost {
    pub curl_trace: fn() -> bool,
    pub curl_xcurl_traced: fn() -> bool,
    pub https_server: fn() -> Option<Ipv4Addr>,
    pub https_tls_is_peerparty: fn(*const CERT_CONTEXT) -> bool,
    pub https_client_pass_on: fn(&'static str, &Request, Waits) -> Result<(u16, String), String>,
    pub ipc_connected: fn() -> bool,
    pub net_enabled: fn() -> bool,
    pub net_skip: fn(&str) -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_set_presence: fn(&'static str, Vec<(String, String)>),
    pub overlay_page: fn(&str, Option<PeerId>) -> bool,
}

static HOST: OnceLock<XboxLiveHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: XboxLiveHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static XboxLiveHost> {
    HOST.get()
}

pub(crate) mod curl {
    pub(crate) fn trace() -> bool {
        super::host().is_some_and(|h| (h.curl_trace)())
    }

    pub(crate) fn xcurl_traced() -> bool {
        super::host().is_some_and(|h| (h.curl_xcurl_traced)())
    }
}

pub(crate) mod https {
    use std::net::Ipv4Addr;

    pub(crate) mod client {
        pub use super::super::Waits;
        use super::super::Request;

        pub(crate) fn pass_on(
            host: &'static str,
            req: &Request,
            waits: Waits,
        ) -> Result<(u16, String), String> {
            super::super::host().map_or_else(
                || Err("xboxlive host not registered".to_string()),
                |h| (h.https_client_pass_on)(host, req, waits),
            )
        }
    }

    pub(crate) mod server {
        pub use super::super::Request;
    }

    pub(crate) mod tls {
        use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

        pub(crate) fn is_peerparty(context: *const CERT_CONTEXT) -> bool {
            super::super::host().is_some_and(|h| (h.https_tls_is_peerparty)(context))
        }
    }

    pub(crate) fn server() -> Option<Ipv4Addr> {
        super::host().and_then(|h| (h.https_server)())
    }
}

pub(crate) mod ipc {
    pub(crate) fn connected() -> bool {
        super::host().is_some_and(|h| (h.ipc_connected)())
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

    pub(crate) fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
        if let Some(h) = super::host() {
            (h.net_set_presence)(source, kv);
        }
    }
}

pub(crate) mod overlay {
    use peerparty_core::PeerId;

    pub(crate) fn page(page: &str, peer: Option<PeerId>) -> bool {
        super::host().is_some_and(|h| (h.overlay_page)(page, peer))
    }
}
