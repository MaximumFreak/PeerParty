//! Pragma Engine local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log, sys, util);

mod pragma;
pub use pragma::{
    GAME_NS, INVITE_SOCK, PARTY_NS, active, cert_names, config as sdk_config, handle, redirect,
    wanted, ws,
};

#[cfg(test)]
mod adversarial_tests;

peerparty_hook_rt::baas_conformance_test!(crate::handle);
