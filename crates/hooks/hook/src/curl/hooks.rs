//! Host callbacks registered into `curl` from `hub::init_tables`.

use std::ffi::CStr;
use std::sync::OnceLock;

pub(crate) struct CurlHostHooks {
    pub is_service_host: fn(&str) -> bool,
    pub answered_here: fn(&str) -> bool,
    pub inspect_url: fn(&str),
    pub curl_pin: fn() -> Option<&'static CStr>,
    pub session_ca_pem_path: fn() -> Option<&'static CStr>,
    pub harvest_active: fn() -> bool,
    pub harvest_watches: fn(&str, &str) -> bool,
    pub harvest_observed: fn(&str, &str, &[u8]),
    pub xbox_own_xuid_in: fn(&str, &str) -> Option<u64>,
    pub xbox_learn: fn(u64),
    pub xbox_shape: fn(&str) -> String,
    pub in_loader: fn() -> bool,
}

pub(super) static HOST_HOOKS: OnceLock<CurlHostHooks> = OnceLock::new();

pub(crate) fn register_host_hooks(hooks: CurlHostHooks) {
    let _ = HOST_HOOKS.set(hooks);
}
