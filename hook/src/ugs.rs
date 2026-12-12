pub use peerparty_hook_ugs::{lobby, wanted};

#[cfg(test)]
pub use peerparty_hook_ugs::{dtls, relay};

/// Unity's services on the local HTTPS server; Wire's WebSocket upgrade takes the
/// connection over.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "ugs",
    cert_names: || vec!["*.services.api.unity.com", "wire.unity3d.com", "config.unity3d.com"],
    is_host: peerparty_hook_ugs::is_host,
    handle,
    upgrade: Some(serve),
    // UnityTls reads the ROOT store itself, maybe long before the first lookup.
    reads_root_early: peerparty_hook_ugs::wanted,
};

/// Lookups of Unity's hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "ugs",
    is_host: peerparty_hook_ugs::is_host,
    redirect: peerparty_hook_ugs::redirect,
};

fn to_request(req: &crate::https::Request) -> peerparty_hook_ugs::Request {
    peerparty_hook_ugs::Request {
        method: req.method.clone(),
        path: req.path.clone(),
        headers: req.headers.clone(),
        body: req.body.clone(),
    }
}

fn handle(req: &crate::https::Request) -> (u16, String) {
    peerparty_hook_ugs::handle(&to_request(req))
}

fn serve(mut tls: crate::https::tls::TlsStream, req: &crate::https::Request, pending: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(peerparty_hook_ugs::wire::POLL));
    peerparty_hook_ugs::wire::serve(tls, &to_request(req), pending);
}

pub fn register_host() {
    peerparty_hook_ugs::set_host(peerparty_hook_ugs::UgsHost {
        config_modes_official: crate::config::modes::official,
        https_server: crate::https::server,
        ipc_local_store: crate::ipc::local_store,
        net_enabled: crate::net::enabled,
        net_skip: crate::net::skip,
        net_lan: crate::net::lan,
        net_subscribe_ugs: || crate::net::subscribe(crate::net::Front::Ugs),
        net_take_ugs: || crate::net::take(crate::net::Front::Ugs),
        saves_write_whole: crate::saves::write_whole,
        saves_set_aside_unreadable: crate::saves::set_aside_unreadable,
    });
}
