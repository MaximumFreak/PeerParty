pub use peerparty_hook_hydra::{MATCH_NS, PARTY_NS, handle, redirect, wanted};

/// WB Games Hydra HTTP + WebSocket service on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "hydra",
    cert_names: peerparty_hook_hydra::cert_names,
    is_host: peerparty_hook_hydra::sdk_config::is_host,
    handle,
    upgrade: Some(serve_tls),
    plain_upgrade: Some(peerparty_hook_hydra::ws::serve_plain),
    reads_root_early: wanted,
};

/// DNS redirection for WB Games Hydra and configured custom hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "hydra",
    is_host: peerparty_hook_hydra::sdk_config::is_host,
    redirect,
};

fn serve_tls(tls: crate::https::tls::TlsStream, req: &crate::https::Request, pending: Vec<u8>) {
    peerparty_hook_hydra::ws::serve_stream(tls, req, pending, |s, d| {
        let _ = s.set_read_timeout(Some(d));
    });
}
