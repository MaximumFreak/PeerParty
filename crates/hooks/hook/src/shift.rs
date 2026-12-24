pub(crate) use peerparty_hook_shift::{active, is_host, session};

#[cfg(test)]
pub(crate) use peerparty_hook_shift::{discovery, handle, subdomain_of, trace, whisper, xmpp};

crate::sdk_shim::https_dns_service! {
    name: "shift",
    cert_names: || {
        vec![
            "*.services.gearboxsoftware.com",
            "services.gearboxsoftware.com",
            "chat.services.gearboxsoftware.com",
            "*.shift.services.gearbox.com",
            "*.data.shift.services.gearbox.com",
            "*.services.gearbox.com",
            "services.gearbox.com",
        ]
    },
    is_host: peerparty_hook_shift::is_host,
    handle: peerparty_hook_shift::handle,
    // Unreal Engine's FSslCertificateManager and Gearbox's Bifrost SDK (`win_pinner.cpp`)
    // read Windows' ROOT store at startup before the first SHiFT DNS lookup.
    reads_root_early: peerparty_hook_shift::wanted,
    redirect: peerparty_hook_shift::redirect,
    upgrade: crate::sdk_shim::tls_ws_poll!(
        peerparty_hook_shift::whisper::WS_READ_TIMEOUT,
        peerparty_hook_shift::whisper::serve_stream
    ),
    schannel: {
        active_or_wanted: || active() || peerparty_hook_shift::wanted(),
        is_active_host: |h| active() && is_host(h),
    },
}
