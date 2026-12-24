pub(crate) use peerparty_hook_lootlocker::{handle, redirect, sdk_config as config, wanted};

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
