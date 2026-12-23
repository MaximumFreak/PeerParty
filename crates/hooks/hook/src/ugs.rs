pub use peerparty_hook_ugs::{lobby, wanted};

#[cfg(test)]
pub use peerparty_hook_ugs::{dtls, relay};

/// Unity's services on the local HTTPS server; Wire's WebSocket upgrade takes the
/// connection over.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "ugs",
    cert_names: || {
        vec![
            "*.services.api.unity.com",
            "wire.unity3d.com",
            "config.unity3d.com",
        ]
    },
    is_host: peerparty_hook_ugs::is_host,
    handle: |req| handle(req).into(),
    upgrade: Some(serve),
    plain_upgrade: None,
    // UnityTls reads the ROOT store itself, maybe long before the first lookup.
    reads_root_early: peerparty_hook_ugs::wanted,
};

/// Lookups of Unity's hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "ugs",
    is_host: peerparty_hook_ugs::is_host,
    redirect: peerparty_hook_ugs::redirect,
};

fn handle(req: &crate::https::Request) -> (u16, String) {
    peerparty_hook_ugs::handle(req)
}

fn serve(tls: crate::https::tls::TlsStream, req: &crate::https::Request, pending: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(peerparty_hook_ugs::wire::POLL));
    peerparty_hook_ugs::wire::serve(tls, req, pending);
}

pub fn register_host() {
    crate::register_host_services();
}
