pub(crate) use peerparty_hook_nakama::{
    MATCH_NS, PARTY_NS, ensure_port_7350, handle, redirect, sdk_config as config, wanted,
};

crate::sdk_shim::https_dns_service! {
    name: "nakama",
    cert_names: peerparty_hook_nakama::cert_names,
    is_host: peerparty_hook_nakama::sdk_config::is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws_poll!(
        peerparty_hook_nakama::rt::POLL,
        peerparty_hook_nakama::rt::serve_stream
    ),
    plain_upgrade: peerparty_hook_nakama::rt::serve_plain,
}
