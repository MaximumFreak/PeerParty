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
    pub harvest_max_body: usize,
    pub xbox_own_xuid_in: fn(&str, &str) -> Option<u64>,
    pub xbox_learn: fn(u64),
    pub xbox_shape: fn(&str) -> String,
    pub in_loader: fn() -> bool,
}

pub(super) static HOST_HOOKS: OnceLock<CurlHostHooks> = OnceLock::new();

pub(crate) fn register_host_hooks(hooks: CurlHostHooks) {
    if HOST_HOOKS.set(hooks).is_err() {
        crate::log!("warning: curl::register_host_hooks called more than once; ignoring duplicate");
    }
}

pub(super) fn is_service_host(host: &str) -> bool {
    HOST_HOOKS.get().is_some_and(|h| (h.is_service_host)(host))
}
pub(super) fn answered_here(host: &str) -> bool {
    HOST_HOOKS.get().is_some_and(|h| (h.answered_here)(host))
}
pub(super) fn inspect_url(url: &str) {
    if let Some(h) = HOST_HOOKS.get() {
        (h.inspect_url)(url);
    }
}
pub(super) fn curl_pin() -> Option<&'static CStr> {
    HOST_HOOKS.get().and_then(|h| (h.curl_pin)())
}
pub(super) fn curl_pin_fn() -> fn() -> Option<&'static CStr> {
    HOST_HOOKS.get().map_or(|| None, |h| h.curl_pin)
}
pub(super) fn session_ca_pem_path() -> Option<&'static CStr> {
    HOST_HOOKS.get().and_then(|h| (h.session_ca_pem_path)())
}
pub(super) fn harvest_active() -> bool {
    HOST_HOOKS.get().is_some_and(|h| (h.harvest_active)())
}
pub(super) fn harvest_watches(host: &str, path: &str) -> bool {
    HOST_HOOKS
        .get()
        .is_some_and(|h| (h.harvest_watches)(host, path))
}
pub(super) fn harvest_observed(method: &str, path: &str, body: &[u8]) {
    if let Some(h) = HOST_HOOKS.get() {
        (h.harvest_observed)(method, path, body);
    }
}
pub(super) fn harvest_max_body() -> usize {
    // One byte over the harvest bound so an oversized body is seen as too long rather than cut.
    HOST_HOOKS
        .get()
        .map_or(0, |h| h.harvest_max_body.saturating_add(1))
}
pub(super) fn xbox_learn_from(host: &str, path: &str) {
    if let Some(h) = HOST_HOOKS.get()
        && let Some(x) = (h.xbox_own_xuid_in)(host, path)
    {
        (h.xbox_learn)(x);
    }
}
pub(super) fn xbox_shape(path: &str) -> String {
    HOST_HOOKS
        .get()
        .map_or_else(|| path.to_string(), |h| (h.xbox_shape)(path))
}
pub(super) fn in_loader() -> bool {
    HOST_HOOKS.get().is_some_and(|h| (h.in_loader)())
}
