//! Normcore local LAN stand-in extracted from `peerparty_hook`.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) use peerparty_hook_rt::host::net;
pub(crate) use peerparty_hook_rt::{log, sys, util};

pub(crate) mod config {
    pub use peerparty_hook_rt::config::*;
    pub use peerparty_hook_rt::host::modes;
}

pub(crate) mod https {
    pub use peerparty_hook_rt::host::https::server::Request;
    pub use peerparty_hook_rt::host::https::*;
}

mod normcore;
pub use normcore::{
    AUDIO_SOCK, DATA_SOCK, ROOM_NS, SIG_SOCK, attach_native, cert_names, config as sdk_config,
    handle, redirect, wanted, ws,
};

#[cfg(test)]
mod adversarial_tests;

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
