pub use peerparty_hook_blaze::{NS, handle, is_host, redirect, wanted};

#[cfg(test)]
pub use peerparty_hook_blaze::{frame, qos, tdf};

/// EA Blaze / DirtySDK HTTP & HTTPS endpoints on PeerParty's local server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "blaze",
    cert_names: peerparty_hook_blaze::cert_names,
    is_host,
    handle,
    upgrade: None,
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// DNS redirection for EA Blaze & DirtySDK multiplayer hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "blaze",
    is_host,
    redirect,
};
