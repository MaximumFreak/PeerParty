//! Where the SDK layers plug into the shared ones: static tables of what each layer
//! offers, so the shared code (DNS, the HTTPS server, invites, the overlay) loops over a
//! table instead of naming every SDK. Adding a layer means adding its entry here; the
//! entries themselves live with their layer.
//!
//! - `DNS` (net/dns.rs): whose hosts' lookups PeerParty answers, in the order tried.
//! - `HTTPS` (https/): the services on the local HTTPS server, in the order a request's
//!   Host is matched; the last takes what no other claims.
//! - `INVITES` (invite/): the SDKs whose lobbies and presence carry invites, in the
//!   order their presence is offered.
//! - `OTHER_LOBBIES` (invite/): lobbies that carry no invites but show where we are.
//! - `OVERLAY` (overlay.rs): who hears the overlay open and close.
//!
//! accounts.rs answers the one thing layers ask of each other: a player's ids on
//! another platform.

pub(crate) mod accounts;

use crate::https::{HttpsService, SchannelService};
use crate::invite::InviteCarrier;
use crate::net::dns::DnsService;
use crate::overlay::OverlayListener;

pub static DNS: &[&DnsService] = &[
    &crate::playfab::DNS,
    &crate::ugs::DNS,
    &crate::rallyhere::DNS,
    &crate::nakama::DNS,
    &crate::accelbyte::DNS,
    &crate::pros::DNS,
    &crate::coherence::DNS,
    &crate::lootlocker::DNS,
    &crate::beamable::DNS,
    &crate::normcore::DNS,
    &crate::colyseus::DNS,
    &crate::pragma::DNS,
    &crate::braincloud::DNS,
    &crate::hydra::DNS,
    &crate::bethesda::DNS,
    &crate::xboxlive::DNS,
    &crate::photon::DNS,
    &crate::demonware::DNS,
    &crate::shift::DNS,
    &crate::blaze::DNS,
    &crate::ubisoft::DNS,
    &crate::gamespy::DNS,
    &crate::steam::web::DNS,
];

pub static HTTPS: &[&HttpsService] = &[
    &crate::ugs::HTTPS,
    &crate::demonware::HTTPS,
    &crate::shift::HTTPS,
    &crate::blaze::HTTPS,
    &crate::ubisoft::HTTPS,
    &crate::gamespy::HTTPS,
    &crate::xboxlive::HTTPS,
    &crate::steam::web::HTTPS,
    &crate::photon::wss::HTTPS,
    &crate::rallyhere::HTTPS,
    &crate::nakama::HTTPS,
    &crate::accelbyte::HTTPS,
    &crate::pros::HTTPS,
    &crate::coherence::HTTPS,
    &crate::lootlocker::HTTPS,
    &crate::beamable::HTTPS,
    &crate::normcore::HTTPS,
    &crate::colyseus::HTTPS,
    &crate::pragma::HTTPS,
    &crate::braincloud::HTTPS,
    &crate::hydra::HTTPS,
    &crate::bethesda::HTTPS,
    &crate::playfab::HTTPS,
];

pub(crate) static SCHANNEL: &[&SchannelService] = &[
    &crate::demonware::SCHANNEL,
    &crate::shift::SCHANNEL,
    &crate::pros::SCHANNEL,
    &crate::pragma::SCHANNEL,
    &crate::ubisoft::SCHANNEL,
];

pub static INVITES: &[&InviteCarrier] = &[
    &crate::steam::INVITES,
    &crate::eos::INVITES,
    &crate::playfab::mp::INVITES,
    &crate::galaxy::INVITES,
    &crate::discord::INVITES,
    &crate::ubisoft::INVITES,
];

pub(crate) static OTHER_LOBBIES: &[&str] = &[
    crate::playfab::party::NS,
    crate::ugs::lobby::NS,
    crate::rallyhere::session::NS,
    crate::nakama::MATCH_NS,
    crate::nakama::PARTY_NS,
    crate::accelbyte::GAME_SESSION_NS,
    crate::accelbyte::PARTY_NS,
    crate::pros::SESSION_NS,
    crate::pros::PARTY_NS,
    crate::coherence::ROOM_NS,
    crate::coherence::WORLD_NS,
    crate::coherence::LOBBY_NS,
    crate::beamable::LOBBY_NS,
    crate::beamable::MATCH_NS,
    crate::beamable::PARTY_NS,
    crate::normcore::ROOM_NS,
    crate::colyseus::ROOM_NS,
    crate::pragma::PARTY_NS,
    crate::pragma::GAME_NS,
    crate::hydra::PARTY_NS,
    crate::hydra::MATCH_NS,
    crate::braincloud::LOBBY_NS,
    crate::shift::session::NS,
    crate::blaze::NS,
    crate::ubisoft::NS,
    crate::gamespy::NS,
];

pub(crate) static OVERLAY: &[&OverlayListener] = &[
    &crate::steam::OVERLAY,
    &crate::eos::OVERLAY,
    &crate::galaxy::OVERLAY,
    &crate::discord::OVERLAY,
];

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
    crate::https::learn::BaasLearnSpec {
        name: "nakama",
        enabled: || {
            crate::config::HookConfig::global().sdk.nakama != Some(false)
                && crate::nakama::config::sdk_detected()
        },
        is_known_host: crate::nakama::config::is_host,
        config_path: || crate::nakama::config::store_dir().map(|d| d.join("config.json")),
        on_offline_probe: Some(crate::nakama::ensure_port_7350),
    },
    crate::https::learn::BaasLearnSpec {
        name: "braincloud",
        enabled: || {
            crate::config::HookConfig::global().sdk.braincloud != Some(false)
                && crate::braincloud::config::sdk_detected()
        },
        is_known_host: crate::braincloud::config::is_host,
        config_path: || Some(crate::braincloud::config::storage_dir().join("config.json")),
        on_offline_probe: None,
    },
    crate::https::learn::BaasLearnSpec {
        name: "colyseus",
        enabled: || {
            crate::config::HookConfig::global().sdk.colyseus != Some(false)
                && crate::colyseus::config::sdk_detected()
        },
        is_known_host: crate::colyseus::config::is_host,
        config_path: || crate::colyseus::config::store_dir().map(|d| d.join("config.json")),
        on_offline_probe: None,
    },
    crate::https::learn::BaasLearnSpec {
        name: "accelbyte",
        enabled: || {
            crate::config::HookConfig::global().sdk.accelbyte != Some(false)
                && crate::accelbyte::config::sdk_detected()
        },
        is_known_host: crate::accelbyte::config::is_host,
        config_path: || crate::accelbyte::config::store_dir().map(|d| d.join("config.json")),
        on_offline_probe: None,
    },
    crate::https::learn::BaasLearnSpec {
        name: "lootlocker",
        enabled: || {
            crate::config::HookConfig::global().sdk.lootlocker != Some(false)
                && crate::lootlocker::config::sdk_detected()
        },
        is_known_host: crate::lootlocker::config::is_host,
        config_path: || crate::lootlocker::config::store_dir().map(|d| d.join("config.json")),
        on_offline_probe: None,
    },
    crate::https::learn::BaasLearnSpec {
        name: "beamable",
        enabled: || {
            crate::config::HookConfig::global().sdk.beamable != Some(false)
                && crate::beamable::config::sdk_detected()
        },
        is_known_host: crate::beamable::config::is_host,
        config_path: || Some(crate::beamable::config::storage_dir().join("config.json")),
        on_offline_probe: None,
    },
    crate::https::learn::BaasLearnSpec {
        name: "pragma",
        enabled: || {
            crate::config::HookConfig::global().sdk.pragma != Some(false)
                && crate::pragma::config::sdk_detected()
        },
        is_known_host: crate::pragma::config::is_host,
        config_path: || Some(crate::pragma::config::storage_dir().join("config.json")),
        on_offline_probe: None,
    },
];

/// Registers the static hub tables and cross-module callbacks with the runtime subsystems (idempotent).
pub(crate) fn init_tables() {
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
        ipc_handed_over: crate::ipc::handed_over,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Front;
    use peerparty_protocol::catalog;

    #[test]
    fn the_tables_match_the_catalog() {
        // Every service on the HTTPS server is one the catalog says uses it, and back.
        let mut https: Vec<&str> = HTTPS.iter().map(|s| s.name).collect();
        let mut listed: Vec<&str> = catalog::https_layers().collect();
        https.sort_unstable();
        listed.sort_unstable();
        assert_eq!(https, listed);
        // Every SChannel service is registered on the HTTPS server and in the catalog.
        for s in SCHANNEL {
            assert!(HTTPS.iter().any(|h| h.name == s.name), "{}", s.name);
            assert!(catalog::LAYERS.iter().any(|l| l.id == s.name), "{}", s.name);
        }
        // Every DNS layer is a catalog layer.
        for d in DNS {
            assert!(
                catalog::LAYERS.iter().any(|l| l.id == d.layer),
                "{}",
                d.layer
            );
        }
        // The invite carriers are the fronts that carry invites, each once.
        let mut fronts: Vec<Front> = INVITES.iter().map(|c| c.front).collect();
        let mut carry: Vec<Front> = Front::ALL
            .into_iter()
            .filter(|f| f.carries_invites())
            .collect();
        fronts.sort_by_key(|f| f.label());
        carry.sort_by_key(|f| f.label());
        assert_eq!(fronts, carry);
        assert_eq!(OVERLAY.len(), 4);
    }

    #[test]
    fn hosts_belong_to_one_dns_service() {
        for (host, layer) in [
            ("abc.playfabapi.com", "playfab"),
            ("lobby.services.api.unity.com", "ugs"),
            ("game.heroiclabs.com", "nakama"),
            ("studio-game.prod.gamingservices.accelbyte.io", "accelbyte"),
            ("global-eds.prismray.io", "pros"),
            ("api.prod.coherence.io", "coherence"),
            ("api.lootlocker.io", "lootlocker"),
            ("11aaa11.api.lootlocker.io", "lootlocker"),
            ("api.lootlocker.com", "lootlocker"),
            ("11aaa11.api.lootlocker.com", "lootlocker"),
            ("api.beamable.com", "beamable"),
            ("normcore-matcher.normcore.io", "normcore"),
            ("us-nyc-12345.colyseus.cloud", "colyseus"),
            ("demo.colyseus.dev", "colyseus"),
            ("api.pragma.gg", "pragma"),
            ("social.pragmaplatform.com", "pragma"),
            ("wb-hydra.wbgames.com", "hydra"),
            ("api.bethesda.net", "bethesda"),
            ("prod-notification-websocket.bethesda.net", "bethesda"),
            ("api.braincloudservers.com", "braincloud"),
            ("sharedprod.braincloudservers.com", "braincloud"),
            ("social.xboxlive.com", "xboxlive"),
            ("ns.exitgames.com", "photon"),
            ("title-pc-auth3.prod.demonware.net", "demonware"),
            ("discovery.services.gearboxsoftware.com", "shift"),
            ("gosredirector.ea.com", "blaze"),
            ("public-ubiservices.ubi.com", "ubisoft"),
            ("gpcm.gamespy.com", "gamespy"),
            ("api.steampowered.com", "steam"),
        ] {
            let owners: Vec<&str> = DNS
                .iter()
                .filter(|d| (d.is_host)(host))
                .map(|d| d.layer)
                .collect();
            assert_eq!(owners, [layer], "{host}");
        }
        assert!(DNS.iter().all(|d| !(d.is_host)("www.example.com")));
    }
}
