//! Unity Gaming Services (UGS) auth, lobby, relay, Wire, and cloud-save layer for PeerParty.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

pub(crate) use peerparty_hook_rt::host::{https, ipc, modes, net, saves};

mod ugs;

pub use peerparty_hook_rt::host::{HostServices as UgsHost, Request, set_host};
pub use ugs::{UgsState, handle, is_host, redirect, state, wanted};

/// UGS lobby namespace constants.
pub mod lobby {
    pub use crate::ugs::lobby::NS;
}

/// UGS Wire WebSocket server helpers.
pub mod wire {
    pub use crate::ugs::wire::{POLL, serve};
}

/// DTLS framing inspection helpers for UGS Relay.
pub mod dtls {
    pub use crate::ugs::dtls::{check_hello, handshake_msgs, is_dtls, records};
}

/// UGS Relay connection data parser.
pub mod relay {
    pub use crate::ugs::relay::parse_connection_data;
}

peerparty_hook_rt::baas_conformance_test!(crate::handle);
