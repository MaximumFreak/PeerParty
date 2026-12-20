pub use peerparty_hook_braincloud::{LOBBY_NS, handle, redirect, sdk_config as config, wanted};

#[cfg(test)]
pub use peerparty_hook_braincloud::{auth, lobbies, social, ws};

/// brainCloud HTTP + RTT WebSocket service on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "braincloud",
    cert_names: peerparty_hook_braincloud::cert_names,
    is_host: peerparty_hook_braincloud::sdk_config::is_host,
    handle: |req| handle(req).into(),
    upgrade: Some(serve_tls),
    plain_upgrade: Some(peerparty_hook_braincloud::ws::serve_plain),
    reads_root_early: wanted,
};

/// DNS redirection for brainCloud cloud and configured custom hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "braincloud",
    is_host: peerparty_hook_braincloud::sdk_config::is_host,
    redirect,
};

fn serve_tls(tls: crate::https::tls::TlsStream, req: &crate::https::Request, initial: Vec<u8>) {
    peerparty_hook_braincloud::ws::serve_stream(tls, req, initial, |s, d| {
        let _ = s.set_read_timeout(d);
    });
}
