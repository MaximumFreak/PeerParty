pub use peerparty_hook_coherence::{LOBBY_NS, ROOM_NS, WORLD_NS, handle, redirect, wanted};

/// coherence Cloud HTTP + WebSocket service on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "coherence",
    cert_names: peerparty_hook_coherence::cert_names,
    is_host: peerparty_hook_coherence::sdk_config::is_host,
    handle: |req| handle(req).into(),
    upgrade: Some(serve_tls),
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// DNS redirection for coherence Cloud and configured custom hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "coherence",
    is_host: peerparty_hook_coherence::sdk_config::is_host,
    redirect,
};

fn serve_tls(tls: crate::https::tls::TlsStream, req: &crate::https::Request, initial: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(peerparty_hook_coherence::ws::POLL));
    peerparty_hook_coherence::ws::serve_stream(tls, req, initial);
}
