pub(crate) use peerparty_hook_nakama::{
    MATCH_NS, PARTY_NS, ensure_port_7350, handle, redirect, sdk_config as config, wanted,
};

pub(crate) const LEARN_SPEC: crate::https::learn::BaasLearnSpec =
    crate::https::learn::BaasLearnSpec {
        name: "nakama",
        enabled: || {
            crate::config::HookConfig::global().sdk.nakama != Some(false) && config::sdk_detected()
        },
        is_known_host: config::is_host,
        config_path: || config::store_dir().map(|d| d.join("config.json")),
        on_offline_probe: Some(ensure_port_7350),
    };

crate::sdk_shim::https_dns_service! {
    name: "nakama",
    cert_names: peerparty_hook_nakama::cert_names,
    is_host: peerparty_hook_nakama::sdk_config::is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws!(
        peerparty_hook_nakama::rt::POLL,
        peerparty_hook_nakama::rt::serve_stream
    ),
    plain_upgrade: peerparty_hook_nakama::rt::serve_plain,
}
