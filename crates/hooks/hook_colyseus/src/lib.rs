//! Colyseus local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

peerparty_hook_rt::baas_hook_prelude!(log, sys, util);

mod colyseus;
pub use colyseus::{
    ROOM_NS, cert_names, config as sdk_config, handle, protocol, redirect, wanted, ws,
};

peerparty_hook_rt::baas_conformance_test!(crate::handle);
