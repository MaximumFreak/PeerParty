//! Host-crate callbacks wired by `peerparty_hook` via `peerparty_hook_rt::host`.

pub use peerparty_hook_rt::host::{HostServices as PhotonHost, set_host};
pub(crate) use peerparty_hook_rt::host::modes::official as config_modes_official;
pub(crate) use peerparty_hook_rt::host::{https, net};
