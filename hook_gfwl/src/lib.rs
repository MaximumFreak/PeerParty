//! In-memory Games for Windows Live (`xlive.dll`) stand-in and ordinal dispatch layer for PeerParty.

#[allow(unused_imports)]
pub(crate) use peerparty_hook_rt::{config, log, sys};

mod host;
pub(crate) use host::{child, net, saves};

mod gfwl;

pub use gfwl::{active, init, on_module_loaded, wanted};
pub use host::{GfwlHost, set_host};

pub mod state {
    pub use crate::gfwl::state::peer_xuid;
}
