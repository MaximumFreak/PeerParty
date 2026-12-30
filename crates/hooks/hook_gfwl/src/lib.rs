//! In-memory Games for Windows Live (`xlive.dll`) stand-in and ordinal dispatch layer for PeerParty.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_rt::{log, sys};

pub(crate) use peerparty_hook_rt::host::{child, net, saves};

mod gfwl;

pub use gfwl::{active, init, on_module_loaded, wanted};
pub use peerparty_hook_rt::host::{HostServices as GfwlHost, set_host};

/// GFWL peer state helpers.
pub mod state {
    pub use crate::gfwl::state::peer_xuid;
}
