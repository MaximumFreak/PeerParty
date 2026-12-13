//! Save-file isolation, VFS, registry, and screen-preference redirection layer for PeerParty.

pub(crate) use peerparty_hook_rt::host::{
    demonware, gfwl, input, playfab, screen_prefs, steam, window,
};
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

pub mod saves;

pub use peerparty_hook_rt::host::{HostServices as SavesHost, set_host};
