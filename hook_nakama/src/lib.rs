//! Nakama local LAN stand-in extracted from `peerparty_hook`.

#![forbid(unsafe_code)]

pub(crate) use peerparty_hook_rt::host::net;
pub(crate) use peerparty_hook_rt::{log, log_gap, sys, util};

pub(crate) mod config {
    pub use peerparty_hook_rt::config::*;
    pub use peerparty_hook_rt::host::modes;
}

pub(crate) mod https {
    pub use peerparty_hook_rt::host::https::server::Request;
    pub use peerparty_hook_rt::host::https::*;
}

mod nakama;
pub use nakama::{
    MATCH_NS, PARTY_NS, cert_names, config as sdk_config, ensure_port_7350, handle, redirect, rt,
    wanted,
};
