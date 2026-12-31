//! Xbox Live friends, profile, presence, privacy, MPSD sessions, RTA WebSocket, Multiplayer
//! Activity, GDK UI, and WinHTTP trace layer for PeerParty.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

pub(crate) use peerparty_hook_rt::host::{https, invite, ipc, net, overlay};

/// Narrow HTTP trace callbacks wired by the Tier 3 composition root.
pub struct CurlHooks {
    /// Returns whether general HTTP request tracing is enabled.
    pub trace: fn() -> bool,
    /// Returns whether XCurl HTTP request tracing is enabled.
    pub xcurl_traced: fn() -> bool,
}

static CURL_HOOKS: std::sync::OnceLock<CurlHooks> = std::sync::OnceLock::new();

/// Registers HTTP trace callbacks from the Tier 3 composition root.
///
/// Only the first registration takes effect; subsequent calls are ignored with a warning log.
pub fn set_curl_hooks(hooks: CurlHooks) {
    if CURL_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: hook_xboxlive::set_curl_hooks called more than once; ignoring duplicate"
        );
    }
}

pub(crate) mod curl {
    pub fn trace() -> bool {
        super::CURL_HOOKS.get().is_some_and(|h| (h.trace)())
    }

    pub fn xcurl_traced() -> bool {
        super::CURL_HOOKS.get().is_some_and(|h| (h.xcurl_traced)())
    }
}

mod xboxlive;

pub use peerparty_hook_rt::host::{Request, Waits, set_host};
pub use xboxlive::{
    HOSTS, Title, XboxLiveState, handle, is_host, learn, mpa, mpsd, my_xuid, own_xuid_in, peer_of,
    real, redirect, rta, service_of, shape, state, title, ui, wanted, winhttp, xuid_of,
};
