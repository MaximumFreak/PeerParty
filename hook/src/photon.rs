pub use peerparty_hook_photon::{
    RoomView, gave, in_use, is_photon_host, is_server_target, local_room, redirect, room_view,
    wanted,
};

#[cfg(test)]
pub use peerparty_hook_photon::{enet, fusion, gp16, gp18, message, value, ws};

/// Lookups of Photon Cloud's hosts go to the LAN's Photon servers.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "photon",
    is_host: peerparty_hook_photon::is_photon_host,
    redirect: peerparty_hook_photon::redirect,
};

pub mod wss {
    pub use peerparty_hook_photon::wss::*;

    /// Photon's hosts on the local HTTPS server.
    pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
        name: "photon",
        cert_names: peerparty_hook_photon::wss::cert_names,
        is_host: peerparty_hook_photon::wss::is_wss_host,
        // Only WebSockets are served; Photon's servers answer no plain requests.
        handle: |_| (404, "{}".to_string()),
        upgrade: Some(serve),
        // UnityTls may read the ROOT store before the first connection comes here.
        reads_root_early: peerparty_hook_photon::wss::reads_root_early,
    };

    fn serve(
        mut tls: crate::https::tls::TlsStream,
        req: &crate::https::Request,
        pending: Vec<u8>,
    ) {
        if let Some(up) = peerparty_hook_photon::wss::connect_upstream(
            req.header("Host"),
            &req.method,
            &req.path,
            &req.headers,
            &req.body,
            &pending,
        ) {
            let _ = tls.set_read_timeout(Some(peerparty_hook_photon::wss::POLL));
            peerparty_hook_photon::wss::splice(&mut tls, up);
        }
    }
}

/// Wires the host `hook` crate's callbacks into `peerparty_hook_photon`.
pub(crate) fn register_host() {
    peerparty_hook_photon::set_host(peerparty_hook_photon::PhotonHost {
        config_modes_official: crate::config::modes::official,
        https_server: crate::https::server,
        net_enabled: crate::net::enabled,
        net_skip: crate::net::skip,
        net_lan: crate::net::lan,
        net_lan_if_started: crate::net::lan_if_started,
        net_set_presence: crate::net::set_presence,
        ipfwd_active: crate::net::ipfwd::active,
        ipfwd_forwarded_peer: crate::net::ipfwd::forwarded_peer,
        vlan_active: crate::net::vlan::active,
        vlan_note_own_socket: crate::net::vlan::note_own_socket,
        vlan_other_slot_peer_for_backing: crate::net::vlan::other_slot_peer_for_backing,
    });
}
