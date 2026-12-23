pub use peerparty_hook_pragma::{
    GAME_NS, PARTY_NS, active, handle, redirect, sdk_config as config, wanted,
};

/// Pragma Engine HTTP + WebSocket service on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "pragma",
    cert_names: peerparty_hook_pragma::cert_names,
    is_host: peerparty_hook_pragma::sdk_config::is_host,
    handle: |req| handle(req).into(),
    upgrade: Some(serve_tls),
    plain_upgrade: Some(peerparty_hook_pragma::ws::serve_plain),
    reads_root_early: wanted,
};

/// Pragma Engine clients may validate TLS through Windows SChannel.
pub static SCHANNEL: crate::https::SchannelService = crate::https::SchannelService {
    name: "pragma",
    active_or_wanted: || active() || wanted(),
    is_active_host: |h| active() && peerparty_hook_pragma::sdk_config::is_host(h),
};

/// DNS redirection for Pragma Engine cloud and configured custom hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "pragma",
    is_host: peerparty_hook_pragma::sdk_config::is_host,
    redirect,
};

fn serve_tls(tls: crate::https::tls::TlsStream, req: &crate::https::Request, initial: Vec<u8>) {
    peerparty_hook_pragma::ws::serve_stream(tls, req, initial, |s, d| {
        let _ = s.set_read_timeout(d);
    });
}
