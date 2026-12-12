//! Host-crate callbacks wired by `peerparty_hook` via `peerparty_hook_rt::host`.

pub use peerparty_hook_rt::host::{HostServices as DemonwareHost, Request, set_host};
pub(crate) use peerparty_hook_rt::host::{https, hub, modes, net};
