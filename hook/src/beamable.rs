pub use peerparty_hook_beamable::{
    LOBBY_NS, MATCH_NS, PARTY_NS, handle, redirect, sdk_config as config, wanted,
};

/// Beamable HTTP + WebSocket service on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "beamable",
    cert_names: peerparty_hook_beamable::cert_names,
    is_host: peerparty_hook_beamable::sdk_config::is_host,
    handle,
    upgrade: Some(serve_tls),
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// DNS redirection for Beamable Cloud and configured custom hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "beamable",
    is_host: peerparty_hook_beamable::sdk_config::is_host,
    redirect,
};

fn serve_tls(tls: crate::https::tls::TlsStream, req: &crate::https::Request, initial: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(peerparty_hook_beamable::ws::POLL));
    peerparty_hook_beamable::ws::serve_stream(tls, req, initial);
}
