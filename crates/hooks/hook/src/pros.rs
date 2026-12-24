pub(crate) use peerparty_hook_pros::{PARTY_NS, SESSION_NS, active, handle, redirect, wanted};

crate::sdk_shim::https_dns_service! {
    name: "pros",
    cert_names: peerparty_hook_pros::cert_names,
    is_host: peerparty_hook_pros::sdk_config::is_host,
    handle: handle,
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws_opt_timeout!(peerparty_hook_pros::push_ws::serve_stream),
    schannel: {
        active_or_wanted: || active() || wanted(),
        is_active_host: |h| active() && peerparty_hook_pros::sdk_config::is_host(h),
    },
}
