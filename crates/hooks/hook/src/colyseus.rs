pub(crate) use peerparty_hook_colyseus::{ROOM_NS, handle, redirect, sdk_config as config, wanted};

pub(crate) const LEARN_SPEC: crate::https::learn::BaasLearnSpec =
    crate::https::learn::BaasLearnSpec {
        name: "colyseus",
        enabled: || {
            crate::config::HookConfig::global().sdk.colyseus != Some(false)
                && config::sdk_detected()
        },
        is_known_host: config::is_host,
        config_path: || config::store_dir().map(|d| d.join("config.json")),
        on_offline_probe: None,
    };

#[cfg(test)]
pub(crate) use peerparty_hook_colyseus::protocol;

crate::sdk_shim::https_dns_service! {
    name: "colyseus",
    cert_names: peerparty_hook_colyseus::cert_names,
    is_host: peerparty_hook_colyseus::sdk_config::is_host,
    handle: handle,
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws!(
        peerparty_hook_colyseus::ws::POLL,
        peerparty_hook_colyseus::ws::serve_stream
    ),
    plain_upgrade: peerparty_hook_colyseus::ws::serve_plain,
}
