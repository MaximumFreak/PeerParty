//! Host-crate callbacks wired by `peerparty_hook` via `peerparty_hook_rt::host`.

pub use peerparty_hook_rt::host::{HostServices as EosHost, InviteDecision, set_host};
pub(crate) use peerparty_hook_rt::host::{hub, invite, ipc, net, overlay, saves, swap, watch};
