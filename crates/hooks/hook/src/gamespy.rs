pub(crate) use peerparty_hook_gamespy::{NS, handle, is_host, redirect, wanted};

#[cfg(test)]
pub(crate) use peerparty_hook_gamespy::{crypto, gp, ms, natneg, qr};

crate::sdk_shim::https_dns_service! {
    name: "gamespy",
    cert_names: peerparty_hook_gamespy::cert_names,
    is_host: is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
}
