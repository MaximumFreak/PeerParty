//! Demonware auth, lobby, matchmaking, STUN, storage, and SChannel layer for PeerParty.

#[allow(unused_imports)]
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

mod host;
pub(crate) use host::{https, hub, net};

mod demonware;

#[cfg(feature = "test-util")]
pub use demonware::set_active;
pub use demonware::{
    active, auth, crypto, is_host, lobby, mm, redirect, schannel, storage, stun, wanted,
};
pub use host::{DemonwareHost, Request, set_host};
