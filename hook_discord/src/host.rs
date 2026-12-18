//! Host-crate callbacks wired by `peerparty_hook` via `peerparty_hook_rt::host`.

pub use peerparty_hook_rt::host::{HostServices as DiscordHost, InviteDecision, set_host};
pub(crate) use peerparty_hook_rt::host::{invite, ipc, net, overlay, swap};
