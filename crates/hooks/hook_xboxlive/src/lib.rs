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

pub(crate) mod curl {
    pub fn trace() -> bool {
        peerparty_hook_rt::host::sdk::curl_trace()
    }

    pub fn xcurl_traced() -> bool {
        peerparty_hook_rt::host::sdk::curl_xcurl_traced()
    }
}

mod xboxlive;

pub use peerparty_hook_rt::host::{HostServices as XboxLiveHost, Request, Waits, set_host};
pub use xboxlive::{
    HOSTS, Title, XboxLiveState, handle, is_host, learn, mpa, mpsd, my_xuid, own_xuid_in, peer_of,
    real, redirect, rta, service_of, shape, state, title, ui, wanted, winhttp, xuid_of,
};
