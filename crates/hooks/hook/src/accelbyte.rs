pub(crate) use peerparty_hook_accelbyte::{
    GAME_SESSION_NS, PARTY_NS, handle, redirect, sdk_config as config, wanted,
};

pub(crate) const LEARN_SPEC: crate::https::learn::BaasLearnSpec =
    crate::https::learn::BaasLearnSpec {
        name: "accelbyte",
        enabled: || {
            crate::config::HookConfig::global().sdk.accelbyte != Some(false)
                && config::sdk_detected()
        },
        is_known_host: config::is_host,
        config_path: || config::store_dir().map(|d| d.join("config.json")),
        on_offline_probe: None,
    };

crate::sdk_shim::https_dns_service! {
    name: "accelbyte",
    cert_names: peerparty_hook_accelbyte::cert_names,
    is_host: peerparty_hook_accelbyte::sdk_config::is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws!(
        peerparty_hook_accelbyte::lobby_ws::POLL,
        peerparty_hook_accelbyte::lobby_ws::serve_stream
    ),
}
