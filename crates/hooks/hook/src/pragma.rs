pub(crate) use peerparty_hook_pragma::{
    GAME_NS, PARTY_NS, active, handle, redirect, sdk_config as config, wanted,
};

crate::sdk_shim::https_dns_service! {
    name: "pragma",
    cert_names: peerparty_hook_pragma::cert_names,
    is_host: peerparty_hook_pragma::sdk_config::is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws_opt_timeout!(peerparty_hook_pragma::ws::serve_stream),
    plain_upgrade: peerparty_hook_pragma::ws::serve_plain,
    schannel: {
        active_or_wanted: || active() || wanted(),
        is_active_host: |h| active() && peerparty_hook_pragma::sdk_config::is_host(h),
    },
}
