//! Host-crate callbacks wired by `peerparty_hook` via `peerparty_hook_rt::host`.

pub use peerparty_hook_rt::host::{HostServices as XboxLiveHost, Request, Waits, set_host};
pub(crate) use peerparty_hook_rt::host::{curl, https, invite, ipc, net, overlay};
