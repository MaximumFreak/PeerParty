pub use peerparty_hook_nakama::{
    MATCH_NS, PARTY_NS, ensure_port_7350, handle, redirect, sdk_config as config, wanted,
};

/// Nakama REST & WebSocket service on PeerParty's local HTTPS/HTTP server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "nakama",
    cert_names: peerparty_hook_nakama::cert_names,
    is_host: peerparty_hook_nakama::sdk_config::is_host,
    handle: |req| handle(req).into(),
    upgrade: Some(serve_tls),
    plain_upgrade: Some(peerparty_hook_nakama::rt::serve_plain),
    reads_root_early: wanted,
};

/// DNS redirection for Nakama cloud and configured self-hosted hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "nakama",
    is_host: peerparty_hook_nakama::sdk_config::is_host,
    redirect,
};

fn serve_tls(tls: crate::https::tls::TlsStream, req: &crate::https::Request, pending: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(peerparty_hook_nakama::rt::POLL));
    peerparty_hook_nakama::rt::serve_stream(tls, req, pending);
}
