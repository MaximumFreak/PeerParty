//! Unity Gaming Services (UGS) auth, lobby, relay, Wire, and cloud-save layer for PeerParty.

#![forbid(unsafe_code)]

pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

mod host;
pub(crate) use host::{https, ipc, net, saves};

mod ugs;

pub use host::{Request, UgsHost, set_host};
pub use ugs::{UgsState, handle, is_host, redirect, state, wanted};

pub mod lobby {
    pub use crate::ugs::lobby::NS;
}

pub mod wire {
    pub use crate::ugs::wire::{POLL, serve};
}

pub mod dtls {
    pub use crate::ugs::dtls::{handshake_msgs, is_dtls, records};
}

pub mod relay {
    pub use crate::ugs::relay::parse_connection_data;
}
