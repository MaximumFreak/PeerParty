//! Beamable Cloud local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]

pub(crate) use peerparty_hook_rt::host::net;
pub(crate) use peerparty_hook_rt::{sys, util};

pub(crate) mod config {
    pub use peerparty_hook_rt::config::*;
    pub use peerparty_hook_rt::host::modes;
}

pub(crate) mod https {
    pub use peerparty_hook_rt::host::https::server::{HttpResponse, Request};
    pub use peerparty_hook_rt::host::https::*;
}

mod beamable;
pub use beamable::{
    LOBBY_NS, MATCH_NS, PARTY_NS, cert_names, config as sdk_config, handle, redirect, wanted, ws,
};
