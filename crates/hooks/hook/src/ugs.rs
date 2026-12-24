pub(crate) use peerparty_hook_ugs::{lobby, wanted};

#[cfg(test)]
pub(crate) use peerparty_hook_ugs::{dtls, relay};

crate::sdk_shim::https_dns_service! {
    name: "ugs",
    cert_names: || {
        vec![
            "*.services.api.unity.com",
            "wire.unity3d.com",
            "config.unity3d.com",
        ]
    },
    is_host: peerparty_hook_ugs::is_host,
    handle: |req| peerparty_hook_ugs::handle(req).into(),
    // UnityTls reads the ROOT store itself, maybe long before the first lookup.
    reads_root_early: peerparty_hook_ugs::wanted,
    redirect: peerparty_hook_ugs::redirect,
    upgrade: crate::sdk_shim::tls_ws_poll!(
        peerparty_hook_ugs::wire::POLL,
        peerparty_hook_ugs::wire::serve
    ),
}

pub(crate) fn register_host() {
    crate::register_host_services();
}
