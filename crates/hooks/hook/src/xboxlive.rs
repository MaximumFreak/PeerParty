pub use peerparty_hook_xboxlive::{
    learn, my_xuid, own_xuid_in, peer_of, real, shape, ui, winhttp, xuid_of,
};

/// The Xbox Live hosts on the local HTTPS server (named one by one: the rest of
/// xboxlive.com never comes here). RTA's WebSocket upgrade takes the connection over.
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
    upgrade: Some(serve),
    plain_upgrade: None,
    reads_root_early: || false,
};

/// Lookups of the Xbox Live hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "xboxlive",
    is_host: peerparty_hook_xboxlive::is_host,
    redirect: peerparty_hook_xboxlive::redirect,
};

pub(crate) fn handle(req: &crate::https::Request) -> crate::https::HttpResponse {
    peerparty_hook_xboxlive::handle(req)
}

fn serve(tls: crate::https::tls::TlsStream, req: &crate::https::Request, pending: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(peerparty_hook_xboxlive::rta::POLL));
    peerparty_hook_xboxlive::rta::serve(tls, req, pending);
}

pub fn register_host() {
    crate::register_host_services();
}
