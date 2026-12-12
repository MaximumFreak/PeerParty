//! Host-crate callbacks wired by `peerparty_hook` via `peerparty_hook_rt::host`.

pub use peerparty_hook_rt::host::{HostServices as RallyHereHost, https, set_host};
pub(crate) use peerparty_hook_rt::host::modes::{
    is_official_mode as config_modes_is_official_mode, official as config_modes_official,
};
pub(crate) use peerparty_hook_rt::host::{eos, hub, net};
