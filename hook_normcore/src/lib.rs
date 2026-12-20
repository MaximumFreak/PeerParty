//! Normcore local LAN stand-in extracted from `peerparty_hook`.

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
