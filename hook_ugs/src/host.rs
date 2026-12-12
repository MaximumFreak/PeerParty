//! Host-crate callbacks wired by `peerparty_hook` via `peerparty_hook_rt::host`.

pub use peerparty_hook_rt::host::{HostServices as UgsHost, Request, set_host};
pub(crate) use peerparty_hook_rt::host::{https, ipc, modes, net, saves};
