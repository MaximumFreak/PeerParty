pub use peerparty_hook_pros::{PARTY_NS, SESSION_NS, active, handle, redirect, wanted};

/// PROS / Hydra gRPC and Push WebSocket service on PeerParty's local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "pros",
    cert_names: peerparty_hook_pros::cert_names,
    is_host: peerparty_hook_pros::sdk_config::is_host,
    handle,
    upgrade: Some(serve_tls),
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// PROS / Hydra clients may validate TLS through Windows SChannel.
pub static SCHANNEL: crate::https::SchannelService = crate::https::SchannelService {
    name: "pros",
    active_or_wanted: || active() || wanted(),
    is_active_host: |h| active() && peerparty_hook_pros::sdk_config::is_host(h),
};

/// DNS redirection for PROS / Hydra cloud and configured custom hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "pros",
    is_host: peerparty_hook_pros::sdk_config::is_host,
    redirect,
};

fn serve_tls(tls: crate::https::tls::TlsStream, req: &crate::https::Request, initial: Vec<u8>) {
    peerparty_hook_pros::push_ws::serve_stream(tls, req, initial, |s, d| {
        let _ = s.set_read_timeout(d);
    });
}
