//! EA Blaze / DirtySDK local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]

pub(crate) use peerparty_hook_rt::host::net;
pub(crate) use peerparty_hook_rt::{log, log_throttled};

pub(crate) mod config {
    pub use peerparty_hook_rt::config::*;
    pub use peerparty_hook_rt::host::modes;
}

pub(crate) mod https {
    pub use peerparty_hook_rt::host::https::server::{HttpResponse, Request};
    pub use peerparty_hook_rt::host::https::*;
}

mod blaze;
pub use blaze::{MSG_SOCK, NS, cert_names, frame, handle, is_host, qos, redirect, tdf, wanted};

#[cfg(test)]
mod conformance_tests {
    #[test]
    fn baas_http_conformance() {
        peerparty_hook_rt::conformance::assert_baas_http_conformance(
            "conformance.example.test",
            crate::handle,
        );
    }
}
