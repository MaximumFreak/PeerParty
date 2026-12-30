//! GOG Galaxy SDK interception, matchmaking, friends, P2P networking, and storage layer for PeerParty.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_rt::{config, log, log_gap, log_throttled, sys, util};

pub(crate) use peerparty_hook_rt::host::{invite, ipc, net, overlay, saves};

#[cfg(all(test, windows))]
pub(crate) use peerparty_hook_rt::skip_test as skip;

mod galaxy;

pub use galaxy::{NS, attach, my_connect, overlay_changed, takes_joins};
pub use peerparty_hook_rt::host::{HostServices as GalaxyHost, InviteDecision, set_host};
