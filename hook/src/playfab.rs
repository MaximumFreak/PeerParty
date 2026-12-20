pub use peerparty_hook_playfab::{core_loaded, entity_of, is_host, party, redirect};

pub mod mp {
    pub use peerparty_hook_playfab::mp::{CONNECT_PREFIX, NS, attach, current_connect};

    /// PlayFab lobbies carry invites; a lobby's connection string is this library's alone
    /// when the game uses it.
    pub static INVITES: crate::invite::InviteCarrier = crate::invite::InviteCarrier {
        front: crate::net::Front::PfLobby,
        namespaces: &[NS],
        current_lobby: || None,
        my_connect: current_connect,
        in_our_session: |_| false,
        accept_invite: |connect, _| {
            if connect.starts_with(CONNECT_PREFIX) {
                crate::invite::Claim::SoleWhenUsed
            } else {
                crate::invite::Claim::No
            }
        },
        join_requests: None,
        diagnosis: || None,
    };
}

/// PlayFab's web API on the local HTTPS server: the last service, so it answers any
/// request no other one claims (as PlayFab's SDKs always name its host, that's theirs).
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "playfab",
    cert_names: || vec!["*.playfabapi.com", "playfabapi.com"],
    is_host,
    handle: |req| handle(req).into(),
    upgrade: None,
    plain_upgrade: None,
    // PlayFab's Unity SDK calls through UnityWebRequest: UnityTls reads the ROOT store
    // itself, maybe long before the first lookup.
    reads_root_early: || peerparty_hook_playfab::game_wants() == Some(true),
};

/// Lookups of PlayFab's hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "playfab",
    is_host,
    redirect,
};

fn handle(req: &crate::https::Request) -> (u16, String) {
    peerparty_hook_playfab::api::handle(req)
}

/// Wires the host `hook` crate's callbacks into `peerparty_hook_rt::host`.
pub(crate) fn register_host() {
    crate::register_host_services();
}
