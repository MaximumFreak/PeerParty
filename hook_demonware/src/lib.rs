//! Demonware auth, lobby, matchmaking, STUN, storage, and SChannel layer for PeerParty.

pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

mod host;
pub(crate) use host::{https, hub, net};

mod demonware;

#[cfg(feature = "test-util")]
pub use demonware::set_active;
pub use demonware::{
    DemonwareState, active, auth, crypto, is_host, lobby, mm, redirect, schannel, state, storage,
    stun, wanted,
};
pub use host::{DemonwareHost, Request, set_host};
