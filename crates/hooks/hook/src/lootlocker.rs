pub(crate) use peerparty_hook_lootlocker::{handle, redirect, sdk_config as config, wanted};

pub(crate) const LEARN_SPEC: crate::https::learn::BaasLearnSpec =
    crate::https::learn::BaasLearnSpec {
        name: "lootlocker",
        enabled: || {
            crate::config::HookConfig::global().sdk.lootlocker != Some(false)
                && config::sdk_detected()
        },
        is_known_host: config::is_host,
        config_path: || config::store_dir().map(|d| d.join("config.json")),
        on_offline_probe: None,
    };

#[cfg(test)]
pub(crate) use peerparty_hook_lootlocker::auth;

crate::sdk_shim::https_dns_service! {
    name: "lootlocker",
    cert_names: peerparty_hook_lootlocker::cert_names,
    is_host: peerparty_hook_lootlocker::sdk_config::is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
}
