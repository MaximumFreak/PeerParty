//! Imperative wiring of static hub tables, infrastructure hooks, and cross-SDK bridge hooks.

use super::{DNS, HTTPS, INVITES, OTHER_LOBBIES, OVERLAY, SCHANNEL};

/// The Steam multiplayer methods whose flat function, called on an object that isn't
/// one of PeerParty's stand-ins, means the game plays on steam_api's own objects:
/// a lobby made or an invite sent that way never reaches PeerParty.
const MULTIPLAYER: &[&str] = &[
    "SteamAPI_ISteamMatchmaking_CreateLobby",
    "SteamAPI_ISteamMatchmaking_JoinLobby",
    "SteamAPI_ISteamMatchmaking_RequestLobbyList",
    "SteamAPI_ISteamMatchmaking_InviteUserToLobby",
    "SteamAPI_ISteamFriends_ActivateGameOverlayInviteDialog",
    "SteamAPI_ISteamNetworking_SendP2PPacket",
    "SteamAPI_ISteamNetworkingSockets_ConnectP2P",
    "SteamAPI_ISteamNetworkingMessages_SendMessageToUser",
];

fn steam_bypassed(name: &str, this: usize) -> Option<String> {
    if !MULTIPLAYER.contains(&name)
        || this == 0
        || !crate::net::enabled()
        || crate::net::skip("steam")
        || crate::config::modes::official_now("steam")
    {
        return None;
    }
    if crate::steam::obj::is_stand_in(this) {
        return None;
    }
    let (iface, method) = name.strip_prefix("SteamAPI_")?.split_once('_')?;
    Some(format!("{iface} {method}"))
}

static BAAS_LEARN_SPECS: &[crate::https::learn::BaasLearnSpec] = &[
    crate::nakama::LEARN_SPEC,
    crate::braincloud::LEARN_SPEC,
    crate::colyseus::LEARN_SPEC,
    crate::accelbyte::LEARN_SPEC,
    crate::lootlocker::LEARN_SPEC,
    crate::beamable::LEARN_SPEC,
    crate::pragma::LEARN_SPEC,
];

/// Registers loader, DNS, HTTPS, IPC, overlay, curl, and swap hooks.
pub(super) fn init_infra_hooks() {
    peerparty_hook_rt::sys::set_loader_hooks(crate::watch::starting, crate::watch::in_loader);
    peerparty_hook_rt::sys::hook::set_call_observer(peerparty_hook_rt::sys::hook::CallObserver {
        on_call: crate::steam::note_call,
        check_bypass: steam_bypassed,
    });
    crate::net::dns::register_services(DNS);
    crate::net::dns::register_https_hooks(crate::net::dns::DnsHttpsHooks {
        server: crate::https::server,
        offline_probe: crate::https::learn::try_offline_probe,
    });
    crate::net::ipfwd::register_host_hooks(crate::net::ipfwd::IpfwdHostHooks {
        install_overlapped: crate::overlapped::install,
        ipc_handed_over: crate::ipc::handed_over_exclusively,
    });
    crate::net::register_ipfwd_hooks(crate::net::IpfwdNetHooks {
        rewrap_patched: crate::net::ipfwd::rewrap_patched,
        connect_rewrapped: crate::net::ipfwd::connect_rewrapped,
        event: crate::net::ipfwd::event,
    });
    crate::net::register_invite_hooks(crate::net::InviteNetHooks {
        join_requested: crate::invite::join_requested,
        join_answered: crate::invite::join_answered,
        code_arrived: crate::invite::code_arrived,
        arrived: crate::invite::arrived,
        my_carrier_lobbies: crate::invite::my_carrier_lobbies,
        is_my_connect: crate::invite::is_my_connect,
        taker: crate::invite::taker,
    });
    crate::https::register_services(HTTPS);
    crate::https::register_schannel_services(SCHANNEL);
    crate::https::client::register_dns_bypass(crate::net::dns::bypass_this_thread);
    crate::https::learn::register_baas_hooks(crate::https::learn::BaasLearnHooks {
        official: crate::config::modes::official,
        is_service_host: crate::net::dns::is_service_host,
        specs: BAAS_LEARN_SPECS,
    });
    crate::config::modes::register_dns_bypass(crate::net::dns::bypass_this_thread);
    crate::config::modes::register_in_loader(crate::watch::in_loader);
    crate::net::vlan::register_in_loader(crate::watch::in_loader);
    crate::invite::register_carriers(INVITES, OTHER_LOBBIES);
    crate::invite::register_host_hooks(crate::invite::InviteHostHooks {
        dialog_target: crate::overlay::dialog_target,
        overlay_visible: crate::overlay::visible,
        ipc_enabled: crate::ipc::enabled,
        note_notice: crate::ipc::note_notice,
        official_in_use: crate::config::modes::official_in_use,
    });
    crate::overlay::register_listeners(OVERLAY);
    crate::overlay::register_ipc_hooks(crate::overlay::OverlayIpcHooks {
        send: crate::ipc::send,
        open: crate::ipc::open,
        connected: crate::ipc::connected,
    });
    crate::curl::register_host_hooks(crate::curl::CurlHostHooks {
        is_service_host: crate::net::dns::is_service_host,
        answered_here: crate::net::dns::answered_here,
        inspect_url: |u| {
            let _ = crate::https::learn::inspect_url(u);
        },
        curl_pin: crate::https::tls::curl_pin,
        session_ca_pem_path: crate::https::tls::session_ca_pem_path,
        harvest_active: crate::rallyhere::harvest::active,
        harvest_watches: crate::rallyhere::harvest::watches,
        harvest_observed: crate::rallyhere::harvest::observed,
        harvest_max_body: crate::rallyhere::harvest::MAX_BODY,
        xbox_own_xuid_in: crate::xboxlive::own_xuid_in,
        xbox_learn: crate::xboxlive::learn,
        xbox_shape: crate::xboxlive::shape,
        in_loader: crate::watch::in_loader,
    });
    crate::sys::swap::register_host_hooks(crate::sys::swap::SwapHostHooks {
        modules: crate::watch::modules,
        modules_full: crate::watch::modules_full,
        looked_up: crate::watch::looked_up,
        vr_refused: crate::vr::refused,
        screen_swap_lookup: crate::screen_prefs::swap_lookup,
    });
}

/// Registers cross-SDK bridge adapter tables.
pub(super) fn init_sdk_bridge_hooks() {
    crate::steam::set_session_matcher(|peer| {
        crate::demonware::active()
            && crate::demonware::mm::together(
                crate::steam::lan::my_steam_id(),
                crate::steam::lan::steam_id(peer),
            )
    });
    peerparty_hook_steam::set_peer_hooks(peerparty_hook_steam::PeerHooks {
        playfab_lobby_address: crate::playfab::lobby_address,
        demonware_active: crate::demonware::active,
        demonware_app_ticket: crate::demonware::auth::app_ticket,
    });
    peerparty_hook_xboxlive::set_curl_hooks(peerparty_hook_xboxlive::CurlHooks {
        trace: crate::curl::trace,
        xcurl_traced: crate::curl::xcurl_traced,
    });
    peerparty_hook_voice::set_voice_backend_hooks(peerparty_hook_voice::VoiceBackendHooks {
        wanted: crate::ugs::wanted,
    });
    peerparty_hook_saves::set_peer_hooks(peerparty_hook_saves::PeerHooks {
        storage_harvest_wanted: crate::demonware::storage::harvest_wanted,
        storage_note_write: crate::demonware::storage::note_lpc_write,
        legacy_live_active: crate::gfwl::active,
        legacy_live_peer_id: crate::gfwl::state::peer_xuid,
        entity_id_of: crate::playfab::entity_of,
        lan_account_id: crate::steam::ids::lan_steam_id,
        input_refuse_open_w: crate::input::refuse_open_w,
        input_opened_w: crate::input::opened_w,
        input_refuse_open_a: crate::input::refuse_open_a,
        input_opened_a: crate::input::opened_a,
    });
    peerparty_hook_playfab::set_xboxlive_hooks(peerparty_hook_playfab::XboxLiveHooks {
        learn: crate::xboxlive::learn,
        my_xuid: crate::xboxlive::my_xuid,
        peer_of: crate::xboxlive::peer_of,
    });
    peerparty_hook_rallyhere::set_eos_hooks(peerparty_hook_rallyhere::EosHooks {
        product_user_id: crate::eos::product_user_id,
    });
}
