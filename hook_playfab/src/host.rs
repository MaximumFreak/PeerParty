//! Host-crate callbacks wired by `peerparty_hook` via `peerparty_hook_rt::host`.

pub use peerparty_hook_rt::host::{HostServices as PlayFabHost, https, set_host};
pub(crate) use peerparty_hook_rt::host::{hub, ipc, modes, net, saves, swap, xboxlive};
