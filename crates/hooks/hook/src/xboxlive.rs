pub(crate) use peerparty_hook_xboxlive::{
    learn, my_xuid, own_xuid_in, peer_of, real, shape, ui, winhttp, xuid_of,
};

crate::sdk_shim::https_dns_service! {
    name: "xboxlive",
    cert_names: || {
        peerparty_hook_xboxlive::HOSTS
            .iter()
            .map(|(h, _)| *h)
            .collect()
    },
    is_host: peerparty_hook_xboxlive::is_host,
    handle: peerparty_hook_xboxlive::handle,
    reads_root_early: || false,
    redirect: peerparty_hook_xboxlive::redirect,
    upgrade: crate::sdk_shim::tls_ws_poll!(
        peerparty_hook_xboxlive::rta::POLL,
        peerparty_hook_xboxlive::rta::serve
    ),
}

pub(crate) fn register_host() {
    crate::register_host_services();
}
