pub(crate) use peerparty_hook_accelbyte::{
    GAME_SESSION_NS, PARTY_NS, handle, redirect, sdk_config as config, wanted,
};

crate::sdk_shim::https_dns_service! {
    name: "accelbyte",
    cert_names: peerparty_hook_accelbyte::cert_names,
    is_host: peerparty_hook_accelbyte::sdk_config::is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws_poll!(
        peerparty_hook_accelbyte::lobby_ws::POLL,
        peerparty_hook_accelbyte::lobby_ws::serve_stream
    ),
}
