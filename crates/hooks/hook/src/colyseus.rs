pub use peerparty_hook_colyseus::{ROOM_NS, handle, redirect, sdk_config as config, wanted};

#[cfg(test)]
pub use peerparty_hook_colyseus::protocol;

/// Colyseus HTTP matchmaking + WebSocket relay service on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "colyseus",
    cert_names: peerparty_hook_colyseus::cert_names,
    is_host: peerparty_hook_colyseus::sdk_config::is_host,
    handle,
    upgrade: Some(serve_tls),
    plain_upgrade: Some(peerparty_hook_colyseus::ws::serve_plain),
    reads_root_early: wanted,
};

/// DNS redirection for Colyseus Cloud/Tunnel and configured custom hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "colyseus",
    is_host: peerparty_hook_colyseus::sdk_config::is_host,
    redirect,
};

fn serve_tls(tls: crate::https::tls::TlsStream, req: &crate::https::Request, leftover: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(peerparty_hook_colyseus::ws::POLL));
    peerparty_hook_colyseus::ws::serve_stream(tls, req, leftover);
}
