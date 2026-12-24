pub(crate) use peerparty_hook_rallyhere::{harvest, session, wanted};

#[cfg(test)]
pub(crate) use peerparty_hook_rallyhere::{rh_config as config, tests_support};

crate::sdk_shim::https_dns_service! {
    name: "rallyhere",
    cert_names: Vec::new,
    is_host: peerparty_hook_rallyhere::is_host,
    handle: peerparty_hook_rallyhere::handle,
    reads_root_early: || false,
    redirect: peerparty_hook_rallyhere::redirect,
}

/// Wires the host `hook` crate's callbacks into `peerparty_hook_rt::host`.
pub(crate) fn register_host() {
    crate::register_host_services();
}
