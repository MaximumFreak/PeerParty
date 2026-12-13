pub use peerparty_hook_xboxlive::{
    learn, my_xuid, own_xuid_in, peer_of, real, shape, title, ui, winhttp, xuid_of,
};

/// The Xbox Live friends hosts on the local HTTPS server (named one by one: the rest of
/// xboxlive.com never comes here).
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "xboxlive",
    cert_names: || {
        peerparty_hook_xboxlive::HOSTS
            .iter()
            .map(|(h, _)| *h)
            .collect()
    },
    is_host: peerparty_hook_xboxlive::is_host,
    handle,
    upgrade: None,
    reads_root_early: || false,
};

/// Lookups of the Xbox Live friends hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "xboxlive",
    is_host: peerparty_hook_xboxlive::is_host,
    redirect: peerparty_hook_xboxlive::redirect,
};

pub(crate) fn handle(req: &crate::https::Request) -> (u16, String) {
    peerparty_hook_xboxlive::handle(req)
}

pub fn register_host() {
    crate::register_host_services();
}
