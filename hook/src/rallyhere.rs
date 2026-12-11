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
    reads_root_early: || false,
};

/// Lookups of the title's RallyHere hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "rallyhere",
    is_host: peerparty_hook_rallyhere::is_host,
    redirect: peerparty_hook_rallyhere::redirect,
};

fn handle(req: &crate::https::Request) -> (u16, String) {
    let r = peerparty_hook_rallyhere::Request {
        method: req.method.clone(),
        path: req.path.clone(),
        headers: req.headers.clone(),
        body: req.body.clone(),
    };
    peerparty_hook_rallyhere::handle(&r)
}

/// Wires the host `hook` crate's callbacks into `peerparty_hook_rallyhere`.
pub(crate) fn register_host() {
    peerparty_hook_rallyhere::set_host(peerparty_hook_rallyhere::RallyHereHost {
        config_modes_official: crate::config::modes::official,
        config_modes_is_official_mode: |l| {
            crate::config::modes::mode(l) == crate::config::modes::Mode::Official
        },
        eos_product_user_id: crate::eos::product_user_id,
        hub_steam_id: crate::hub::accounts::steam_id,
        https_server: crate::https::server,
        https_add_header: crate::https::server::add_header,
        net_enabled: crate::net::enabled,
        net_skip: crate::net::skip,
        net_lan: crate::net::lan,
        net_lan_if_started: crate::net::lan_if_started,
        net_set_presence: crate::net::set_presence,
        net_subscribe_rallyhere: || crate::net::subscribe(crate::net::Front::RallyHere),
        net_take_rallyhere: || crate::net::take(crate::net::Front::RallyHere),
    });
}
