pub use peerparty_hook_playfab::{
    HOST_SUFFIX, api, core_loaded, entity_id, entity_of, is_host, party, redirect, wanted,
};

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
    handle,
    upgrade: None,
    // PlayFab's Unity SDK calls through UnityWebRequest: UnityTls reads the ROOT store
    // itself, maybe long before the first lookup.
    reads_root_early: || peerparty_hook_playfab::game_wants() == Some(true),
};

/// Lookups of PlayFab's hosts.
pub static DNS: crate::net::dns::DnsService =
    crate::net::dns::DnsService { layer: "playfab", is_host, redirect };

fn handle(req: &crate::https::Request) -> (u16, String) {
    let r = peerparty_hook_playfab::Request {
        method: req.method.clone(),
        path: req.path.clone(),
        headers: req.headers.clone(),
        body: req.body.clone(),
    };
    peerparty_hook_playfab::api::handle(&r)
}

/// Wires the host `hook` crate's callbacks into `peerparty_hook_playfab`.
pub(crate) fn register_host() {
    peerparty_hook_playfab::set_host(peerparty_hook_playfab::PlayFabHost {
        config_modes_official: crate::config::modes::official,
        https_server: crate::https::server,
        https_serving: crate::https::serving,
        hub_xbox_chat_permission: crate::hub::accounts::xbox_chat_permission,
        hub_xbox_privacy_generation: crate::hub::accounts::xbox_privacy_generation,
        ipc_local_store: crate::ipc::local_store,
        net_enabled: crate::net::enabled,
        net_skip: crate::net::skip,
        net_lan: crate::net::lan,
        net_set_presence: crate::net::set_presence,
        net_subscribe_playfab: || crate::net::subscribe(crate::net::Front::PlayFab),
        net_subscribe_pf_lobby: || crate::net::subscribe(crate::net::Front::PfLobby),
        net_subscribe_party: || crate::net::subscribe(crate::net::Front::Party),
        net_take_pf_lobby: || crate::net::take(crate::net::Front::PfLobby),
        net_take_party: || crate::net::take(crate::net::Front::Party),
        net_take_one_playfab: |want, others| {
            crate::net::take_one(crate::net::Front::PlayFab, want, others)
        },
        saves_set_aside_unreadable: crate::saves::set_aside_unreadable,
        saves_write_whole: crate::saves::write_whole,
        swap_register: crate::sys::swap::register,
        swap_patch_imports: crate::sys::swap::patch_imports,
        xboxlive_learn: crate::xboxlive::learn,
        xboxlive_my_xuid: crate::xboxlive::my_xuid,
        xboxlive_peer_of: crate::xboxlive::peer_of,
    });
}
