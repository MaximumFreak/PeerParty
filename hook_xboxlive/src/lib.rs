//! Xbox Live friends, profile, presence, privacy, GDK UI, and WinHTTP trace layer for PeerParty.

#[allow(unused_imports)]
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

mod host;
pub(crate) use host::{curl, https, ipc, net, overlay};

mod xboxlive;

pub use host::{Request, Waits, XboxLiveHost, set_host};
pub use xboxlive::{
    HOSTS, Title, handle, is_host, learn, my_xuid, own_xuid_in, peer_of, real, redirect,
    service_of, shape, title, ui, wanted, winhttp, xuid_of,
};
