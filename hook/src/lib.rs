//! Injected into the game before its entry point: watches SDK modules load and gives
//! each one's multiplayer calls PeerParty's backend (watch.rs). A loaded EasyAntiCheat or
//! BattlEye module stops the process, as does an EOS Anti-Cheat session (eos/mod.rs).

// Shared infrastructure (re-exported from `peerparty_hook_rt` where extracted).
pub use peerparty_hook_rt::{log, log_gap, log_throttled, util};
mod config;
mod curl;
mod https;
mod hub;
mod sys;

// The process: module watching, the launcher's pipe, the overlay, the LAN engine.
mod child;
mod cpu;
mod instance;
mod invite;
mod ipc;
mod msghook;
mod net;
mod overlay;
mod pointer;
pub(crate) use peerparty_hook_saves::saves;
mod screen_prefs;
mod voice;
mod vr;
mod watch;

// Input, video, overlapped I/O dispatch, and per-instance window/viewport spoofing.
mod input;
mod overlapped;
mod video;
mod window;

// The SDK layers.
mod demonware;
mod eos;
mod galaxy;
mod gfwl;
mod photon;
mod playfab;
mod rallyhere;
mod shift;
mod steam;
mod ugs;
mod xboxlive;

#[cfg(test)]
mod untrusted_tests;

/// A test that needs something this PC may not have (an SDK DLL from an installed game,
/// named by a PPTEST_* variable) and returns without it says so on stderr; with
/// `PPTEST_REQUIRE=1` (a run that should have everything) it fails instead, so a missing
/// file can't pass for a test that ran.
#[cfg(test)]
pub(crate) fn skip(why: &str) {
    if std::env::var("PPTEST_REQUIRE").is_ok_and(|v| v == "1") {
        panic!("required but skipped: {why}");
    }
    eprintln!("skipped: {why}");
}

use std::panic::AssertUnwindSafe;

use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

fn to_hook_front(front: peerparty_hook_rt::host::net::Front) -> net::Front {
    use peerparty_hook_rt::host::net::Front as Rt;
    match front {
        Rt::Eos => net::Front::Eos,
        Rt::Steam => net::Front::Steam,
        Rt::Party => net::Front::Party,
        Rt::PlayFab => net::Front::PlayFab,
        Rt::PfLobby => net::Front::PfLobby,
        Rt::Galaxy => net::Front::Galaxy,
        Rt::Ugs => net::Front::Ugs,
        Rt::RallyHere => net::Front::RallyHere,
        Rt::Vivox => net::Front::Vivox,
        Rt::Gfwl => net::Front::Gfwl,
    }
}

fn from_hook_front(front: net::Front) -> peerparty_hook_rt::host::net::Front {
    use peerparty_hook_rt::host::net::Front as Rt;
    match front {
        net::Front::Eos => Rt::Eos,
        net::Front::Steam => Rt::Steam,
        net::Front::Party => Rt::Party,
        net::Front::PlayFab => Rt::PlayFab,
        net::Front::PfLobby => Rt::PfLobby,
        net::Front::Galaxy => Rt::Galaxy,
        net::Front::Ugs => Rt::Ugs,
        net::Front::RallyHere => Rt::RallyHere,
        net::Front::Vivox => Rt::Vivox,
        net::Front::Gfwl => Rt::Gfwl,
    }
}

/// Registers the unified host service callbacks into `peerparty_hook_rt` (idempotent).
pub(crate) fn register_host_services() {
    use peerparty_hook_rt::host::{
        BridgeServices, ConfigServices, HostServices, HttpsServices, HubServices, InviteDecision,
        InviteServices, IpcServices, NetIpfwdServices, NetServices, NetVlanServices,
        OverlayServices, ProcessServices, SavesServices,
    };

    peerparty_hook_rt::host::set_host(HostServices {
        config: ConfigServices {
            modes_official: config::modes::official,
            modes_official_now: config::modes::official_now,
            modes_is_official_mode: |l| config::modes::mode(l) == config::modes::Mode::Official,
        },
        https: HttpsServices {
            server: https::server,
            serving: https::serving,
            add_header: https::server::add_header,
            pass_on: |host, req, waits| {
                let w = https::client::Waits {
                    connect: waits.connect,
                    answer: waits.answer,
                };
                https::client::pass_on(host, req, w)
            },
            tls_is_peerparty: https::tls::is_peerparty,
            schannel_active: || demonware::active() || shift::active(),
            schannel_host: |host| {
                (demonware::active() && demonware::is_host(host))
                    || (shift::active() && shift::is_host(host))
            },
        },
        hub: HubServices {
            my_steam_id: hub::accounts::my_steam_id,
            steam_id: hub::accounts::steam_id,
            peer_of_steam_id: hub::accounts::peer_of_steam_id,
            xuid: hub::accounts::xuid,
            peer_of_xuid: hub::accounts::peer_of_xuid,
            xbox_chat_permission: hub::accounts::xbox_chat_permission,
            xbox_privacy_generation: hub::accounts::xbox_privacy_generation,
        },
        invite: InviteServices {
            connect_of: |front| invite::connect_of(to_hook_front(front)),
            decision: |from, connect, lobby| match invite::decision(from, connect, lobby) {
                invite::Decision::Auto => InviteDecision::Auto,
                invite::Decision::Ask => InviteDecision::Ask,
                invite::Decision::Forced => InviteDecision::Forced,
            },
            send: invite::send,
            send_lobby: invite::send_lobby,
        },
        ipc: IpcServices {
            connected: ipc::connected,
            enabled: ipc::enabled,
            local_store: ipc::local_store,
            note_notice: ipc::note_notice,
            on_this_pc: ipc::on_this_pc,
        },
        net: NetServices {
            enabled: net::enabled,
            skip: net::skip,
            is_service_host: net::dns::is_service_host,
            lan: net::lan,
            lan_if_started: net::lan_if_started,
            fronts: || net::fronts().into_iter().map(from_hook_front).collect(),
            companions_of: net::companions_of,
            my_companions: net::my_companions,
            has_live_host: net::has_live_host,
            set_presence: net::set_presence,
            subscribe: |front| net::subscribe(to_hook_front(front)),
            take: |front| net::take(to_hook_front(front)),
            take_one: |front, want, others| net::take_one(to_hook_front(front), want, others),
            ipfwd: NetIpfwdServices {
                active: net::ipfwd::active,
                hooks_connect: net::ipfwd::hooks_connect,
                forwarded_peer: net::ipfwd::forwarded_peer,
            },
            vlan: NetVlanServices {
                active: net::vlan::active,
                ip_for_peer: net::vlan::vlan_ip_for_peer,
                peer_for_ip: net::vlan::peer_for_vlan_ip,
                own_virtual_ip: net::vlan::own_virtual_ip,
                enter_game_caller: net::vlan::enter_game_caller,
                leave_game_caller: net::vlan::leave_game_caller,
                note_own_socket: net::vlan::note_own_socket,
                other_slot_peer_for_backing: net::vlan::other_slot_peer_for_backing,
            },
        },
        overlay: OverlayServices {
            visible: overlay::visible,
            close: overlay::close,
            page: overlay::page,
            invite_dialog: overlay::invite_dialog,
            steam_dialog: overlay::steam_dialog,
        },
        saves: SavesServices {
            adopt_on: saves::adopt_on,
            adopt_steam: saves::adopt_steam,
            arm_now: saves::arm_now,
            earlier_own_steam_ids: saves::earlier_own_steam_ids,
            first_slot: saves::first_slot,
            learn: saves::learn,
            own_saves: saves::own_saves,
            set_aside_unreadable: saves::set_aside_unreadable,
            watching: saves::watching,
            write_whole: saves::write_whole,
            vfs_slot_player_dir: || saves::vfs::state().map(|s| (s.slot, s.player.clone())),
            vfs_note_steam_remote: || {
                if let Some(st) = saves::vfs::state().filter(|s| s.slot == 0) {
                    saves::vfs::note(&st, peerparty_protocol::saves::Discovered::SteamRemote);
                }
            },
        },
        process: ProcessServices {
            child_sdk_loaded: child::sdk_loaded,
            screen_prefs_get_value_hooked: screen_prefs::get_value_hooked,
            screen_prefs_is_default: |name| {
                screen_prefs::screen_value(name).map(|s| s == screen_prefs::Screen::Default)
            },
            swap_register: sys::swap::register,
            swap_patch_imports: sys::swap::patch_imports,
            swap_importers_patched: sys::swap::importers_patched,
            watch_stop: watch::stop,
            window_session_slot: window::session_slot,
            window_virtual_size: window::virtual_size,
        },
        bridges: BridgeServices {
            curl_trace: curl::trace,
            curl_xcurl_traced: curl::xcurl_traced,
            demonware_active: demonware::active,
            demonware_app_ticket: demonware::auth::app_ticket,
            demonware_harvest_wanted: demonware::storage::harvest_wanted,
            demonware_note_lpc_write: demonware::storage::note_lpc_write,
            eos_product_user_id: eos::product_user_id,
            gfwl_active: gfwl::active,
            gfwl_peer_xuid: gfwl::state::peer_xuid,
            input_refuse_open_w: input::refuse_open_w,
            input_opened_w: input::opened_w,
            input_refuse_open_a: input::refuse_open_a,
            input_opened_a: input::opened_a,
            playfab_entity_of: playfab::entity_of,
            steam_lan_steam_id: steam::ids::lan_steam_id,
            ugs_wanted: ugs::wanted,
            xboxlive_learn: xboxlive::learn,
            xboxlive_my_xuid: xboxlive::my_xuid,
            xboxlive_peer_of: xboxlive::peer_of,
        },
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(
    module: *mut core::ffi::c_void,
    reason: u32,
    _: *mut core::ffi::c_void,
) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        // LoadLibrary of the hook runs on the game's main thread, under the
        // loader lock, before the entry point. Keep going even if init panics
        // so a bug here doesn't fail the load with an empty error.
        // Before any lock of core's traced mutexes is taken: what a wait on one finds goes to the log
        // (`deadlock: ...` for a cycle or a lock held twice, `lock: ...` for a gone holder or a long wait).
        peerparty_core::sync::set_reporter(|text| log!("{text}"));
        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| watch::init(module)));
        loaded();
    }
    1
}

/// Tells the launcher the hook is in (its event, made before the game ran:
/// launcher/src/main.rs `watch_hook_load`). Nothing when it didn't make one.
fn loaded() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        EVENT_MODIFY_STATE, GetCurrentProcessId, OpenEventW, SetEvent,
    };
    let name: Vec<u16> = format!("Local\\peerparty-loaded-{}", unsafe {
        GetCurrentProcessId()
    })
    .encode_utf16()
    .chain(Some(0))
    .collect();
    let e = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if !e.is_null() {
        unsafe {
            SetEvent(e);
            CloseHandle(e);
        }
    }
}
