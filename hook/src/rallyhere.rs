pub use peerparty_hook_rallyhere::{harvest, session, wanted};

#[cfg(test)]
pub use peerparty_hook_rallyhere::{rh_config as config, tests_support};

/// The title's RallyHere API on the local HTTPS server. Its certificate needs no names.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "rallyhere",
    cert_names: Vec::new,
    is_host: peerparty_hook_rallyhere::is_host,
    handle,
    upgrade: None,
    plain_upgrade: None,
    reads_root_early: || false,
};

/// Lookups of the title's RallyHere hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "rallyhere",
    is_host: peerparty_hook_rallyhere::is_host,
    redirect: peerparty_hook_rallyhere::redirect,
};

fn handle(req: &crate::https::Request) -> crate::https::HttpResponse {
    peerparty_hook_rallyhere::handle(req)
}

/// Wires the host `hook` crate's callbacks into `peerparty_hook_rt::host`.
pub(crate) fn register_host() {
    crate::register_host_services();
}
