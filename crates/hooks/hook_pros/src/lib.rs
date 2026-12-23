//! PROS / Hydra local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]

peerparty_hook_rt::baas_hook_prelude!(log, sys, util);

mod pros;
pub use pros::{
    CHAT_SOCK, INVITE_SOCK, PARTY_NS, SESSION_NS, SIG_SOCK, active, cert_names,
    config as sdk_config, handle, push_ws, redirect, wanted,
};

#[cfg(test)]
mod adversarial_tests;

peerparty_hook_rt::baas_conformance_test!(crate::handle);
