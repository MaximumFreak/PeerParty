//! Normcore local LAN stand-in extracted from `peerparty_hook`.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log, sys, util);

mod normcore;
pub use normcore::{
    AUDIO_SOCK, DATA_SOCK, ROOM_NS, SIG_SOCK, attach_native, cert_names, config as sdk_config,
    handle, redirect, wanted, ws,
};

#[cfg(test)]
mod adversarial_tests;

peerparty_hook_rt::baas_conformance_test!(crate::handle);
