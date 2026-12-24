pub(crate) use peerparty_hook_voice::*;

/// Wires the host `hook` crate's callbacks into `peerparty_hook_rt::host`.
pub(crate) fn register_host() {
    crate::register_host_services();
}
