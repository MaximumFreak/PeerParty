pub use peerparty_hook_accelbyte::{
    GAME_SESSION_NS, PARTY_NS, handle, redirect, sdk_config as config, wanted,
};

/// AccelByte REST & Lobby WebSocket service on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "accelbyte",
    cert_names: peerparty_hook_accelbyte::cert_names,
    is_host: peerparty_hook_accelbyte::sdk_config::is_host,
    handle: |req| handle(req).into(),
    upgrade: Some(serve_tls),
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// DNS redirection for AccelByte cloud and configured private-cloud hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "accelbyte",
    is_host: peerparty_hook_accelbyte::sdk_config::is_host,
    redirect,
};

fn serve_tls(tls: crate::https::tls::TlsStream, req: &crate::https::Request, initial: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(peerparty_hook_accelbyte::lobby_ws::POLL));
    peerparty_hook_accelbyte::lobby_ws::serve_stream(tls, req, initial);
}
