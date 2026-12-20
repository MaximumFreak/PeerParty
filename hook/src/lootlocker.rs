pub use peerparty_hook_lootlocker::{handle, redirect, sdk_config as config, wanted};

#[cfg(test)]
pub use peerparty_hook_lootlocker::auth;

/// LootLocker Game API service on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "lootlocker",
    cert_names: peerparty_hook_lootlocker::cert_names,
    is_host: peerparty_hook_lootlocker::sdk_config::is_host,
    handle: |req| handle(req).into(),
    upgrade: None,
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// DNS redirection for LootLocker hosts and configured custom hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "lootlocker",
    is_host: peerparty_hook_lootlocker::sdk_config::is_host,
    redirect,
};
