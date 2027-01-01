pub(crate) use peerparty_hook_pragma::{
    GAME_NS, PARTY_NS, active, handle, redirect, sdk_config as config, wanted,
};

pub(crate) const LEARN_SPEC: crate::https::learn::BaasLearnSpec =
    crate::https::learn::BaasLearnSpec {
        name: "pragma",
        enabled: || {
            crate::config::HookConfig::global().sdk.pragma != Some(false) && config::sdk_detected()
        },
        is_known_host: config::is_host,
        config_path: || config::storage_dir().map(|d| d.join("config.json")),
        on_offline_probe: None,
    };

crate::sdk_shim::https_dns_service! {
    name: "pragma",
    cert_names: peerparty_hook_pragma::cert_names,
    is_host: peerparty_hook_pragma::sdk_config::is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws!(peerparty_hook_pragma::ws::serve_stream),
    plain_upgrade: peerparty_hook_pragma::ws::serve_plain,
    schannel: {
        active_or_wanted: || active() || wanted(),
        is_active_host: |h| active() && peerparty_hook_pragma::sdk_config::is_host(h),
    },
}
