pub(crate) use peerparty_hook_voice::*;

/// Wires the host `hook` crate's callbacks into `peerparty_hook_rt::host`.
pub(crate) use crate::register_host_services as register_host;
