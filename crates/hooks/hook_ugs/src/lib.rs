//! Unity Gaming Services (UGS) auth, lobby, relay, Wire, and cloud-save layer for PeerParty.

#![forbid(unsafe_code)]

pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

pub(crate) use peerparty_hook_rt::host::{https, ipc, modes, net, saves};

mod ugs;

pub use peerparty_hook_rt::host::{HostServices as UgsHost, Request, set_host};
pub use ugs::{UgsState, handle, is_host, redirect, state, wanted};

pub mod lobby {
    pub use crate::ugs::lobby::NS;
}

pub mod wire {
    pub use crate::ugs::wire::{POLL, serve};
}

pub mod dtls {
    pub use crate::ugs::dtls::{check_hello, handshake_msgs, is_dtls, records};
}

pub mod relay {
    pub use crate::ugs::relay::parse_connection_data;
}

peerparty_hook_rt::baas_conformance_test!(crate::handle);
