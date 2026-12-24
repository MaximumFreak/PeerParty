//! Xbox Live friends, profile, presence, privacy, MPSD sessions, RTA WebSocket, Multiplayer
//! Activity, GDK UI, and WinHTTP trace layer for PeerParty.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]

pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

pub(crate) use peerparty_hook_rt::host::{https, invite, ipc, net, overlay};

/// Cross-SDK bridge wired by `peerparty_hook` for HTTP trace state.
#[derive(Clone, Copy)]
pub struct CurlBridge {
    /// Returns whether general HTTP request tracing is enabled.
    pub trace: fn() -> bool,
    /// Returns whether XCurl HTTP request tracing is enabled.
    pub xcurl_traced: fn() -> bool,
}

pub(crate) mod curl {
    pub fn trace() -> bool {
        peerparty_hook_rt::host::bridge::<super::CurlBridge>().is_some_and(|b| (b.trace)())
    }

    pub fn xcurl_traced() -> bool {
        peerparty_hook_rt::host::bridge::<super::CurlBridge>().is_some_and(|b| (b.xcurl_traced)())
    }
}

mod xboxlive;

pub use peerparty_hook_rt::host::{HostServices as XboxLiveHost, Request, Waits, set_host};
pub use xboxlive::{
    HOSTS, Title, XboxLiveState, handle, is_host, learn, mpa, mpsd, my_xuid, own_xuid_in, peer_of,
    real, redirect, rta, service_of, shape, state, title, ui, wanted, winhttp, xuid_of,
};
