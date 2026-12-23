//! Ubisoft Connect, Quazal, and Storm local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]

pub(crate) use peerparty_hook_rt::host::net;
pub(crate) use peerparty_hook_rt::{log, util};

pub(crate) mod config {
    pub use peerparty_hook_rt::config::*;
    pub use peerparty_hook_rt::host::modes;
}

pub(crate) mod https {
    pub use peerparty_hook_rt::host::https::server::Request;
    pub use peerparty_hook_rt::host::https::*;
}

mod ubisoft;
pub use ubisoft::agora::is_our_certificate;
pub use ubisoft::{NS, cert_names, handle, is_host, prudp, quazal, redirect, rmc, storm, wanted};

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
