pub(crate) use peerparty_hook_coherence::{LOBBY_NS, ROOM_NS, WORLD_NS, handle, redirect, wanted};

crate::sdk_shim::https_dns_service! {
    name: "coherence",
    cert_names: peerparty_hook_coherence::cert_names,
    is_host: peerparty_hook_coherence::sdk_config::is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws_poll!(
        peerparty_hook_coherence::ws::POLL,
        peerparty_hook_coherence::ws::serve_stream
    ),
}
