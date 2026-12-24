pub(crate) use peerparty_hook_blaze::{NS, handle, is_host, redirect, wanted};

#[cfg(test)]
pub(crate) use peerparty_hook_blaze::{frame, qos, tdf};

crate::sdk_shim::https_dns_service! {
    name: "blaze",
    cert_names: peerparty_hook_blaze::cert_names,
    is_host: is_host,
    handle: handle,
    reads_root_early: wanted,
    redirect: redirect,
}
