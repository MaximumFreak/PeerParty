//! Host callbacks wired by `peerparty_hook` so `peerparty_hook_window` has no upward
//! dependency on `saves` or `screen_prefs`.

use std::sync::OnceLock;

use peerparty_hook_rt::sys::pe::Export;

/// Callbacks supplied by the host `hook` crate during `watch::init`.
pub struct WindowHost {
    pub saves_own_slot_from_launcher: fn(u32, &str),
    pub screen_prefs_attach_kernelbase: fn(&[Export]) -> usize,
}

static HOST: OnceLock<WindowHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks.
pub fn set_host(host: WindowHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static WindowHost> {
    HOST.get()
}

pub(crate) mod saves {
    use super::host;

    pub(crate) fn own_slot_from_launcher(slot: u32, why: &str) {
        if let Some(h) = host() {
            (h.saves_own_slot_from_launcher)(slot, why);
        }
    }
}

pub(crate) mod screen_prefs {
    use peerparty_hook_rt::sys::pe::Export;

    use super::host;

    pub(crate) fn attach_kernelbase(exports: &[Export]) -> usize {
        host().map_or(0, |h| (h.screen_prefs_attach_kernelbase)(exports))
    }
}
