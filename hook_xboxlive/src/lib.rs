//! Xbox Live friends, profile, presence, privacy, MPSD sessions, RTA WebSocket, Multiplayer
//! Activity, GDK UI, and WinHTTP trace layer for PeerParty.

pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

pub(crate) use peerparty_hook_rt::host::{curl, https, invite, ipc, net, overlay};

mod xboxlive;

pub use peerparty_hook_rt::host::{HostServices as XboxLiveHost, Request, Waits, set_host};
pub use xboxlive::{
    HOSTS, Title, XboxLiveState, handle, is_host, learn, mpa, mpsd, my_xuid, own_xuid_in, peer_of,
    real, redirect, rta, service_of, shape, state, title, ui, wanted, winhttp, xuid_of,
};
