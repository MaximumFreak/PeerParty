//! Nakama local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log, log_gap, sys, util);

mod nakama;
pub use nakama::{
    MATCH_NS, PARTY_NS, cert_names, config as sdk_config, ensure_port_7350, handle, redirect, rt,
    wanted,
};

#[cfg(test)]
mod adversarial_tests;

peerparty_hook_rt::baas_conformance_test!(crate::handle);
