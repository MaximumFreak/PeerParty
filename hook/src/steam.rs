pub use peerparty_hook_steam::{Typed, client_started, gs, ids, lan, note_call, obj};

use crate::sys::pe::Export;
use crate::watch::sdk::Sdk;

pub fn attach(sdk: Sdk, exports: &[Export]) -> Typed {
    match sdk {
        Sdk::SteamApi => peerparty_hook_steam::attach(peerparty_hook_steam::SteamSdk::SteamApi, exports),
        Sdk::SteamClient => peerparty_hook_steam::attach(peerparty_hook_steam::SteamSdk::SteamClient, exports),
        _ => Typed { skip: Default::default(), hooked: 0 },
    }
}

/// Steam lobbies and rich presence carry invites; a game in a Demonware session (over
/// Steam's ids) plays with players its lobbies don't list.
pub static INVITES: crate::invite::InviteCarrier = crate::invite::InviteCarrier {
    front: crate::net::Front::Steam,
    namespaces: &[peerparty_hook_steam::mm::NS],
    current_lobby: peerparty_hook_steam::mm::current_lobby,
    // A game that gives no `connect` but hosts a game server invites to that.
    my_connect: || {
        Some(lan::my_connect()).filter(|c| !c.is_empty()).or_else(gs::server_invite)
    },
    in_our_session: |peer| {
        crate::demonware::active()
            && crate::demonware::mm::together(lan::my_steam_id(), lan::steam_id(peer))
    },
    accept_invite: |connect, ns| {
        let server = gs::is_server_invite(connect);
        if ns == Some(peerparty_hook_steam::mm::NS)
            || (server && ns.is_none() && lan::on())
            || (!server && !connect.is_empty() && lan::takes_joins())
        {
            crate::invite::Claim::Takes
        } else {
            crate::invite::Claim::No
        }
    },
    join_requests: None,
    diagnosis: || Some(obj::invite_diagnosis()),
};

/// The game hears PeerParty's overlay as Steam's (`GameOverlayActivated_t`).
pub static OVERLAY: crate::overlay::OverlayListener =
    crate::overlay::OverlayListener { on_overlay_visible: lan::overlay_activated };

pub mod web {
    use peerparty_hook_steam::web::{HOST, decided_early, is_host, redirect};

    /// The Web API on the local HTTPS server.
    pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
        name: "steam",
        cert_names: || vec![HOST],
        is_host,
        handle,
        upgrade: None,
        // UnityWebRequest's TLS reads the ROOT store itself, before the first lookup.
        reads_root_early: || decided_early() == Some(true),
    };

    /// Lookups of the Web API's host.
    pub static DNS: crate::net::dns::DnsService =
        crate::net::dns::DnsService { layer: "steam", is_host, redirect };

    fn handle(req: &crate::https::Request) -> (u16, String) {
        let r = peerparty_hook_steam::Request {
            method: req.method.clone(),
            path: req.path.clone(),
            headers: req.headers.clone(),
            body: req.body.clone(),
        };
        peerparty_hook_steam::web::handle(&r)
    }
}

/// Wires the host `hook` crate's callbacks into `peerparty_hook_steam`.
pub(crate) fn register_host() {
    peerparty_hook_steam::set_host(peerparty_hook_steam::SteamHost {
        config_modes_official_now: crate::config::modes::official_now,
        demonware_active: crate::demonware::active,
        demonware_app_ticket: crate::demonware::auth::app_ticket,
        https_server: crate::https::server,
        https_pass_on: |host, req, waits| {
            let r = crate::https::Request {
                method: req.method.clone(),
                path: req.path.clone(),
                headers: req.headers.clone(),
                body: req.body.clone(),
            };
            let w = crate::https::client::Waits { connect: waits.connect, answer: waits.answer };
            crate::https::client::pass_on(host, &r, w)
        },
        invite_decision: |from, connect, lobby| match crate::invite::decision(from, connect, lobby)
        {
            crate::invite::Decision::Auto => peerparty_hook_steam::InviteDecision::Auto,
            crate::invite::Decision::Ask => peerparty_hook_steam::InviteDecision::Ask,
            crate::invite::Decision::Forced => peerparty_hook_steam::InviteDecision::Forced,
        },
        invite_send: crate::invite::send,
        invite_send_lobby: crate::invite::send_lobby,
        ipc_connected: crate::ipc::connected,
        ipc_note_notice: crate::ipc::note_notice,
        net_enabled: crate::net::enabled,
        net_skip: crate::net::skip,
        net_lan: crate::net::lan,
        net_lan_if_started: crate::net::lan_if_started,
        net_has_steam_front: || crate::net::fronts().contains(&crate::net::Front::Steam),
        net_companions_of: crate::net::companions_of,
        net_my_companions: crate::net::my_companions,
        net_has_live_host: crate::net::has_live_host,
        net_set_presence: crate::net::set_presence,
        net_subscribe_steam: || crate::net::subscribe(crate::net::Front::Steam),
        net_take_steam: || crate::net::take(crate::net::Front::Steam),
        net_ipfwd_hooks_connect: crate::net::ipfwd::hooks_connect,
        net_ipfwd_forwarded_peer: crate::net::ipfwd::forwarded_peer,
        net_vlan_active: crate::net::vlan::active,
        net_vlan_ip_for_peer: crate::net::vlan::vlan_ip_for_peer,
        net_vlan_peer_for_ip: crate::net::vlan::peer_for_vlan_ip,
        overlay_invite_dialog: crate::overlay::invite_dialog,
        overlay_steam_dialog: crate::overlay::steam_dialog,
        saves_adopt_steam: crate::saves::adopt_steam,
        saves_earlier_own_steam_ids: crate::saves::earlier_own_steam_ids,
        saves_first_slot: crate::saves::first_slot,
        saves_learn: crate::saves::learn,
        saves_own_saves: crate::saves::own_saves,
        saves_watching: crate::saves::watching,
        saves_write_whole: crate::saves::write_whole,
        saves_vfs_slot_player_dir: || {
            crate::saves::vfs::state().map(|s| (s.slot, s.player.clone()))
        },
        saves_vfs_note_steam_remote: || {
            if let Some(st) = crate::saves::vfs::state().filter(|s| s.slot == 0) {
                crate::saves::vfs::note(&st, peerparty_protocol::saves::Discovered::SteamRemote);
            }
        },
        swap_register: crate::sys::swap::register,
        window_session_slot: crate::window::session_slot,
    });
}

#[cfg(test)]
mod tests {
    use std::ffi::c_char;

    use crate::sys::vtable::vmethod;

    /// Steam Input reads pass through, and come back at rest while the overlay shows.
    #[test]
    fn steam_input_reads_rest_while_the_overlay_shows() {
        super::register_host();
        let _turn = crate::overlay::test_turn();
        unsafe extern "C" fn fake_digital(_: usize, _: u64, _: u64) -> u16 {
            0x0101 // pressed, active
        }
        unsafe extern "C" fn fake_analog(out: *mut u8, _: usize, _: u64, _: u64) -> *mut u8 {
            let v: [u8; 16] = [3, 0, 0, 0, 0, 0, 0x80, 0x3F, 0, 0, 0x80, 0xBF, 1, 0, 0, 0];
            unsafe { std::ptr::copy_nonoverlapping(v.as_ptr(), out, 16) };
            out
        }
        {
            let mut r = peerparty_hook_steam::test_util::REAL.write();
            r.insert(
                "SteamAPI_ISteamInput_GetDigitalActionData".into(),
                fake_digital as *const () as usize,
            );
            r.insert(
                "SteamAPI_ISteamInput_GetAnalogActionData".into(),
                fake_analog as *const () as usize,
            );
        }
        let read = || {
            let mut a = [0u8; 16];
            let d = unsafe { peerparty_hook_steam::test_util::input_digital(1, 2, 3) };
            unsafe { peerparty_hook_steam::test_util::input_analog(a.as_mut_ptr(), 1, 2, 3) };
            (d, a)
        };
        let (d, a) = read();
        assert_eq!(d, 0x0101);
        assert_eq!(&a[4..12], &[0, 0, 0x80, 0x3F, 0, 0, 0x80, 0xBF]);
        crate::overlay::set_visible_for_test(true);
        let (d, a) = read();
        crate::overlay::set_visible_for_test(false);
        assert_eq!(d, 0x0100, "released, still active");
        assert_eq!(
            (a[0], &a[4..12], a[12]),
            (3, &[0u8; 8][..], 1),
            "stick centred, mode and active kept"
        );
    }

    /// Once the game uses Demonware, Steam's encrypted app ticket is PeerParty's: the
    /// request completes with k_EResultOK and the ticket carries the game's data.
    #[test]
    fn steams_encrypted_ticket_is_peerpartys_once_demonware_is_in_use() {
        super::register_host();
        crate::demonware::set_active();
        let mut included = vec![0x31u8; 24];
        included.extend_from_slice(b"Player\0");
        let call = peerparty_hook_steam::test_util::encrypted_ticket_requested(
            included.as_ptr(),
            included.len() as i32,
        )
        .unwrap();
        assert_ne!(call, 0);
        assert!(
            peerparty_hook_steam::test_util::injected()
                .iter()
                .any(|(id, _, data)| *id == 154 && data[..] == 1u32.to_le_bytes())
        );
        let mut buf = [0u8; 0x200];
        let mut len = 0u32;
        assert_eq!(
            unsafe {
                peerparty_hook_steam::test_util::encrypted_ticket(
                    buf.as_mut_ptr(),
                    buf.len() as i32,
                    &mut len,
                )
            },
            Some(true)
        );
        let p = crate::demonware::auth::read_app_ticket(&buf[..len as usize]);
        assert_eq!(p.key, vec![0x31u8; 24]);
        assert_eq!(p.name, "Player");
        // Too small a buffer is refused, not overrun.
        assert_eq!(
            unsafe {
                peerparty_hook_steam::test_util::encrypted_ticket(buf.as_mut_ptr(), 8, &mut len)
            },
            Some(false)
        );
    }

    vmethod! { fn fake_digital_v(_this: usize, out: *mut u8, _i: u64, _a: u64) -> *mut u8 { unsafe { *out = 1; *out.add(1) = 1 }; out } }
    vmethod! { fn fake_stat_0(_this: usize, _id: u64, _n: *const c_char, out: *mut u8) -> bool { unsafe { *out = 10 }; true } }
    vmethod! { fn fake_stat_1(_this: usize, _id: u64, _n: *const c_char, out: *mut u8) -> bool { unsafe { *out = 11 }; true } }

    #[test]
    fn cpp_steam_input_reads_rest_and_overloads_keep_their_slots() {
        super::register_host();
        let _turn = crate::overlay::test_turn();
        unsafe { std::env::set_var("PEERPARTY_ACTIVE", "1") };
        crate::config::reload();
        #[cfg(target_arch = "x86")]
        type Digital = unsafe extern "thiscall" fn(usize, *mut u8, u64, u64) -> *mut u8;
        #[cfg(not(target_arch = "x86"))]
        type Digital = unsafe extern "C" fn(usize, *mut u8, u64, u64) -> *mut u8;
        #[cfg(target_arch = "x86")]
        type Stat = unsafe extern "thiscall" fn(usize, u64, *const c_char, *mut u8) -> bool;
        #[cfg(not(target_arch = "x86"))]
        type Stat = unsafe extern "C" fn(usize, u64, *const c_char, *mut u8) -> bool;

        let v = "SteamInput006";
        let mut vt = vec![0usize; peerparty_hook_steam::test_util::layout_len(v).unwrap()];
        let at = peerparty_hook_steam::test_util::slot(v, "GetDigitalActionData").unwrap();
        vt[at] = fake_digital_v as *const () as usize;
        let real = Box::leak(Box::new(vt.as_ptr() as usize)) as *const usize as usize;
        let proxy = peerparty_hook_steam::test_util::wrap(real, v);
        assert_ne!(proxy, real, "ISteamInput is a stand-in");
        let pvt = unsafe { *(proxy as *const *const usize) };
        let f: Digital = unsafe { std::mem::transmute(*pvt.add(at)) };
        let mut d = [0u8; 2];
        unsafe { f(proxy, d.as_mut_ptr(), 1, 2) };
        assert_eq!(d, [1, 1]);
        crate::overlay::set_visible_for_test(true);
        unsafe { f(proxy, d.as_mut_ptr(), 1, 2) };
        crate::overlay::set_visible_for_test(false);
        assert_eq!(d, [0, 1], "released while the overlay shows, still active");

        let v = "STEAMUSERSTATS_INTERFACE_VERSION012";
        let mut vt = vec![0usize; peerparty_hook_steam::test_util::layout_len(v).unwrap()];
        let (a, b) = (
            peerparty_hook_steam::test_util::slot(v, "GetUserStat~3@0").unwrap(),
            peerparty_hook_steam::test_util::slot(v, "GetUserStat~3@1").unwrap(),
        );
        vt[a] = fake_stat_0 as *const () as usize;
        vt[b] = fake_stat_1 as *const () as usize;
        let real = Box::leak(Box::new(vt.as_ptr() as usize)) as *const usize as usize;
        let proxy = peerparty_hook_steam::test_util::wrap(real, v);
        assert_ne!(proxy, real, "ISteamUserStats is a stand-in");
        let pvt = unsafe { *(proxy as *const *const usize) };
        for (i, want) in [(a, 10u8), (b, 11)] {
            let f: Stat = unsafe { std::mem::transmute(*pvt.add(i)) };
            assert_ne!(
                unsafe { *pvt.add(i) },
                crate::sys::vtable::forward_stub(i).unwrap(),
                "PeerParty's method in slot {i}"
            );
            let mut out = 0u8;
            assert!(unsafe { f(proxy, 5, c"x".as_ptr(), &mut out) });
            assert_eq!(out, want, "slot {i} reached its own real overload");
        }
        std::mem::forget(vt);
    }
}
