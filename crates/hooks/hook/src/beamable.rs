pub(crate) use peerparty_hook_beamable::{
    LOBBY_NS, MATCH_NS, PARTY_NS, handle, redirect, sdk_config as config, wanted,
};

crate::sdk_shim::https_dns_service! {
    name: "beamable",
    cert_names: peerparty_hook_beamable::cert_names,
    is_host: peerparty_hook_beamable::sdk_config::is_host,
    handle: handle,
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws_poll!(
        peerparty_hook_beamable::ws::POLL,
        peerparty_hook_beamable::ws::serve_stream
    ),
}
