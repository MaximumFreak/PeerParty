pub use peerparty_hook_shift::{active, is_host, session};

#[cfg(test)]
pub use peerparty_hook_shift::{discovery, handle, subdomain_of, trace, whisper, xmpp};

/// Gearbox SHiFT on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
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
    handle: https_handle,
    upgrade: Some(upgrade),
    plain_upgrade: None,
    // Unreal Engine's FSslCertificateManager and Gearbox's Bifrost SDK (`win_pinner.cpp`)
    // read Windows' ROOT store at startup before the first SHiFT DNS lookup.
    reads_root_early: peerparty_hook_shift::wanted,
};

/// Gearbox SHiFT uses Windows SChannel (via `sspicli`) for TLS.
pub static SCHANNEL: crate::https::SchannelService = crate::https::SchannelService {
    name: "shift",
    active_or_wanted: || active() || peerparty_hook_shift::wanted(),
    is_active_host: |h| active() && is_host(h),
};

/// Lookups of Gearbox SHiFT service hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "shift",
    is_host: peerparty_hook_shift::is_host,
    redirect: peerparty_hook_shift::redirect,
};

fn https_handle(req: &crate::https::Request) -> crate::https::HttpResponse {
    peerparty_hook_shift::handle(req)
}

fn upgrade(tls: crate::https::tls::TlsStream, req: &crate::https::Request, pending: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(peerparty_hook_shift::whisper::WS_READ_TIMEOUT));
    peerparty_hook_shift::whisper::serve_stream(tls, req, pending);
}
