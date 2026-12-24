pub(crate) use peerparty_hook_colyseus::{ROOM_NS, handle, redirect, sdk_config as config, wanted};

#[cfg(test)]
pub(crate) use peerparty_hook_colyseus::protocol;

crate::sdk_shim::https_dns_service! {
    name: "colyseus",
    cert_names: peerparty_hook_colyseus::cert_names,
    is_host: peerparty_hook_colyseus::sdk_config::is_host,
    handle: handle,
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws_poll!(
        peerparty_hook_colyseus::ws::POLL,
        peerparty_hook_colyseus::ws::serve_stream
    ),
    plain_upgrade: peerparty_hook_colyseus::ws::serve_plain,
}
