pub use peerparty_hook_xboxlive::{
    learn, my_xuid, own_xuid_in, peer_of, real, shape, title, ui, winhttp, xuid_of,
};

/// The Xbox Live friends hosts on the local HTTPS server (named one by one: the rest of
/// xboxlive.com never comes here).
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "xboxlive",
    cert_names: || peerparty_hook_xboxlive::HOSTS.iter().map(|(h, _)| *h).collect(),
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
    let r = peerparty_hook_xboxlive::Request {
        method: req.method.clone(),
        path: req.path.clone(),
        headers: req.headers.clone(),
        body: req.body.clone(),
    };
    peerparty_hook_xboxlive::handle(&r)
}

fn pass_on(
    host: &'static str,
    req: &peerparty_hook_xboxlive::Request,
    waits: peerparty_hook_xboxlive::Waits,
) -> Result<(u16, String), String> {
    let r = crate::https::Request {
        method: req.method.clone(),
        path: req.path.clone(),
        headers: req.headers.clone(),
        body: req.body.clone(),
    };
    let w = crate::https::client::Waits { connect: waits.connect, answer: waits.answer };
    crate::https::client::pass_on(host, &r, w)
}

pub fn register_host() {
    peerparty_hook_xboxlive::set_host(peerparty_hook_xboxlive::XboxLiveHost {
        curl_trace: crate::curl::trace,
        curl_xcurl_traced: crate::curl::xcurl_traced,
        https_server: crate::https::server,
        https_tls_is_peerparty: crate::https::tls::is_peerparty,
        https_client_pass_on: pass_on,
        ipc_connected: crate::ipc::connected,
        net_enabled: crate::net::enabled,
        net_skip: crate::net::skip,
        net_lan: crate::net::lan,
        net_set_presence: crate::net::set_presence,
        overlay_page: crate::overlay::page,
    });
}
