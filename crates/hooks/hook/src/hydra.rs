pub(crate) use peerparty_hook_hydra::{MATCH_NS, PARTY_NS, handle, redirect, wanted};

crate::sdk_shim::https_dns_service! {
    name: "hydra",
    cert_names: peerparty_hook_hydra::cert_names,
    is_host: peerparty_hook_hydra::sdk_config::is_host,
    handle: handle,
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws_timeout!(peerparty_hook_hydra::ws::serve_stream),
    plain_upgrade: peerparty_hook_hydra::ws::serve_plain,
}
