//! Save-file isolation, VFS, registry, and screen-preference redirection layer for PeerParty.

pub(crate) use peerparty_hook_input as input;
pub(crate) use peerparty_hook_rt::host::{demonware, gfwl, playfab, screen_prefs, steam};
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};
pub(crate) use peerparty_hook_window as window;

pub mod saves;

pub use peerparty_hook_rt::host::{HostServices as SavesHost, set_host};
