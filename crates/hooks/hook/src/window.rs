pub(crate) use peerparty_hook_window::*;

/// Wires the host `hook` crate's callbacks into `peerparty_hook_rt::host`.
pub(crate) use crate::register_host_services as register_host;
