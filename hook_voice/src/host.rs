//! Host-crate callbacks wired by `peerparty_hook` at initialization time.
//!
//! Keeps `peerparty_hook_voice` decoupled from `hook`'s IPC, networking, UGS, and window
//! modules while preserving exact runtime behavior.

use std::sync::OnceLock;

use peerparty_core::{Event, Lan, PeerId};

/// Callbacks provided by the host `hook` crate.
#[derive(Clone, Copy)]
pub struct VoiceHost {
    pub ipc_on_this_pc: fn(PeerId) -> bool,
    pub net_enabled: fn() -> bool,
    pub net_skip: fn(&str) -> bool,
    pub net_lan: fn() -> Option<&'static Lan>,
    pub net_subscribe_vivox: fn(),
    pub net_take_vivox: fn() -> Vec<Event>,
    pub ugs_wanted: fn() -> bool,
    pub window_session_slot: fn() -> Option<u32>,
}

static HOST: OnceLock<VoiceHost> = OnceLock::new();

/// Registers the host `hook` crate's callbacks. Safe to call more than once.
pub fn set_host(host: VoiceHost) {
    let _ = HOST.set(host);
}

#[inline]
fn host() -> Option<&'static VoiceHost> {
    HOST.get()
}

pub(crate) mod ipc {
    use peerparty_core::PeerId;

    pub(crate) fn on_this_pc(peer: PeerId) -> bool {
        super::host().is_some_and(|h| (h.ipc_on_this_pc)(peer))
    }
}

#[allow(dead_code)]
pub(crate) mod net {
    use peerparty_core::{Event, Lan};

    #[derive(Clone, Copy)]
    pub(crate) enum Front {
        Vivox,
    }

    pub(crate) fn enabled() -> bool {
        super::host().is_some_and(|h| (h.net_enabled)())
    }

    pub(crate) fn skip(name: &str) -> bool {
        super::host().is_some_and(|h| (h.net_skip)(name))
    }

    pub(crate) fn lan() -> Option<&'static Lan> {
        super::host().and_then(|h| (h.net_lan)())
    }

    pub(crate) fn subscribe(_front: Front) {
        if let Some(h) = super::host() {
            (h.net_subscribe_vivox)();
        }
    }

    pub(crate) fn take(_front: Front) -> Vec<Event> {
        super::host().map_or_else(Vec::new, |h| (h.net_take_vivox)())
    }
}

#[allow(dead_code)]
pub(crate) mod ugs {
    pub(crate) fn wanted() -> bool {
        super::host().is_some_and(|h| (h.ugs_wanted)())
    }
}

pub(crate) mod window {
    pub(crate) fn session_slot() -> Option<u32> {
        super::host().and_then(|h| (h.window_session_slot)())
    }
}
