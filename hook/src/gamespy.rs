pub use peerparty_hook_gamespy::{NS, handle, is_host, redirect, wanted};

#[cfg(test)]
pub use peerparty_hook_gamespy::{crypto, gp, ms, natneg, qr};

/// GameSpy MOTD / Sake HTTP & HTTPS endpoints on PeerParty's local server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "gamespy",
    cert_names: peerparty_hook_gamespy::cert_names,
    is_host,
    handle: |req| handle(req).into(),
    upgrade: None,
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// DNS redirection for GameSpy multiplayer hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "gamespy",
    is_host,
    redirect,
};
