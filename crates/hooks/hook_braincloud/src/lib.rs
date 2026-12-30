//! brainCloud local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log, sys, util);

mod braincloud;
pub use braincloud::{
    LOBBY_NS, auth, cert_names, config as sdk_config, handle, lobbies, redirect, social, wanted, ws,
};

peerparty_hook_rt::baas_conformance_test!(crate::handle);
