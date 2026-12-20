pub use peerparty_hook_normcore::{ROOM_NS, attach_native, handle, redirect, wanted};

/// Normcore HTTP + WebSocket Matcher service on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "normcore",
    cert_names: peerparty_hook_normcore::cert_names,
    is_host: peerparty_hook_normcore::sdk_config::is_host,
    handle: |req| handle(req).into(),
    upgrade: Some(serve_tls),
    plain_upgrade: Some(peerparty_hook_normcore::ws::serve_plain),
    reads_root_early: wanted,
};

/// DNS redirection for Normcore Cloud and configured custom hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "normcore",
    is_host: peerparty_hook_normcore::sdk_config::is_host,
    redirect,
};

fn serve_tls(tls: crate::https::tls::TlsStream, req: &crate::https::Request, initial: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(peerparty_hook_normcore::ws::POLL));
    peerparty_hook_normcore::ws::serve_stream(tls, req, initial);
}
