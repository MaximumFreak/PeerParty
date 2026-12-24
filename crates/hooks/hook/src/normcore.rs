pub(crate) use peerparty_hook_normcore::{ROOM_NS, attach_native, handle, redirect, wanted};

crate::sdk_shim::https_dns_service! {
    name: "normcore",
    cert_names: peerparty_hook_normcore::cert_names,
    is_host: peerparty_hook_normcore::sdk_config::is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws_poll!(
        peerparty_hook_normcore::ws::POLL,
        peerparty_hook_normcore::ws::serve_stream
    ),
    plain_upgrade: peerparty_hook_normcore::ws::serve_plain,
}
