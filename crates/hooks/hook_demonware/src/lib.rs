//! Demonware auth, lobby, matchmaking, STUN, storage, and SChannel layer for PeerParty.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

pub(crate) use peerparty_hook_rt::host::{https, hub, modes, net};

mod demonware;

#[cfg(feature = "test-util")]
pub use demonware::set_active;
pub use demonware::{
    DemonwareState, active, auth, crypto, is_host, lobby, mm, redirect, schannel, state, storage,
    stun, wanted,
};
pub use peerparty_hook_rt::host::{HostServices as DemonwareHost, Request, set_host};
