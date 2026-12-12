//! Host-crate callbacks wired by `peerparty_hook` via `peerparty_hook_rt::host`.

pub use peerparty_hook_rt::host::{HostServices as VoiceHost, set_host};
pub(crate) use peerparty_hook_rt::host::{ipc, net, ugs, window};
#[cfg(target_arch = "x86_64")]
pub(crate) use peerparty_hook_rt::host::swap;
