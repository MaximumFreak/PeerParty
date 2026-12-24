pub(crate) use peerparty_hook_braincloud::{
    LOBBY_NS, handle, redirect, sdk_config as config, wanted,
};

#[cfg(test)]
pub(crate) use peerparty_hook_braincloud::{auth, lobbies, social, ws};

crate::sdk_shim::https_dns_service! {
    name: "braincloud",
    cert_names: peerparty_hook_braincloud::cert_names,
    is_host: peerparty_hook_braincloud::sdk_config::is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws_opt_timeout!(peerparty_hook_braincloud::ws::serve_stream),
    plain_upgrade: peerparty_hook_braincloud::ws::serve_plain,
}
