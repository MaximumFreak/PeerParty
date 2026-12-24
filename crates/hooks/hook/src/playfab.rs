pub(crate) use peerparty_hook_playfab::{core_loaded, entity_of, is_host, party, redirect};

pub(crate) mod mp {
    pub(crate) use peerparty_hook_playfab::mp::{CONNECT_PREFIX, NS, attach, current_connect};

    /// PlayFab lobbies carry invites; a lobby's connection string is this library's alone
    /// when the game uses it.
    pub(crate) static INVITES: crate::invite::InviteCarrier = crate::invite::InviteCarrier {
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

// PlayFab's web API is the last service in hub::HTTPS, answering any unclaimed request.
crate::sdk_shim::https_dns_service! {
    name: "playfab",
    cert_names: || vec!["*.playfabapi.com", "playfabapi.com"],
    is_host: is_host,
    handle: |req| peerparty_hook_playfab::api::handle(req).into(),
    // PlayFab's Unity SDK calls through UnityWebRequest: UnityTls reads the ROOT store
    // itself, maybe long before the first lookup.
    reads_root_early: || peerparty_hook_playfab::game_wants() == Some(true),
    redirect: redirect,
}

/// Wires the host `hook` crate's callbacks into `peerparty_hook_rt::host`.
pub(crate) fn register_host() {
    crate::register_host_services();
}
