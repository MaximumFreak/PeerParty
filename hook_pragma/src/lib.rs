//! Pragma Engine local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]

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

mod pragma;
pub use pragma::{
    GAME_NS, INVITE_SOCK, PARTY_NS, active, cert_names, config as sdk_config, handle, redirect,
    wanted, ws,
};
