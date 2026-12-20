pub use peerparty_hook_window::*;

/// Wires the host `hook` crate's callbacks into `peerparty_hook_window`.
pub(crate) fn register_host() {
    peerparty_hook_window::set_host(peerparty_hook_window::WindowHost {
        saves_own_slot_from_host: crate::saves::own_slot_from_host,
        screen_prefs_attach_kernelbase: crate::screen_prefs::attach_kernelbase,
    });
}
