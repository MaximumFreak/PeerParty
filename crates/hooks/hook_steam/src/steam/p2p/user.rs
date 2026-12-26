//! `ISteamUser` vtable hooks for local SteamID, auth tickets, and game-server auth blobs.

use super::auth::{is_peerparty_game_server, write_game_conn_blob};
use super::{
    AuthResponse, MAX_GAME_CONNS, STATE, VALIDATE_AUTH_TICKET_RESPONSE, bytes, call_real, lan, log,
    my_steam_id, peer_of, vtable_group,
};

vtable_group! {
    pub fn user() {
        /// Legacy game-server auth (`SteamUser010`..`SteamUser023`): writes a signed
        /// PeerParty blob when connecting to a PeerParty LAN/VLAN/loopback server so client
        /// and server agree on the exact PeerParty `CSteamID`.
        "InitiateGameConnection" fn initiate_game_connection(
            this: usize,
            auth_blob: *mut u8,
            max_auth_blob: i32,
            server_id: u64,
            server_ip: u32,
            server_port: u16,
            secure: bool,
        ) -> i32 {
            if is_peerparty_game_server(server_id, server_ip)
                && let Some(proof) = lan().and_then(|l| l.auth_ticket())
            {
                let id = my_steam_id();
                let n = write_game_conn_blob(auth_blob, max_auth_blob, id, &proof);
                if n > 0 {
                    let mut conns = crate::steam::lock_sdk(&STATE.game_conns, "steam.p2p.game_conns");
                    if conns.len() < MAX_GAME_CONNS {
                        conns.insert((server_ip, server_port));
                    }
                    drop(conns);
                    log!("steam-lan InitiateGameConnection: issued {n}-byte PeerParty ticket for {id}");
                    return n;
                }
            }
            call_real!(
                this,
                "InitiateGameConnection",
                fn(*mut u8, i32, u64, u32, u16, bool) -> i32,
                0,
                auth_blob,
                max_auth_blob,
                server_id,
                server_ip,
                server_port,
                secure
            )
        }
        "TerminateGameConnection" fn terminate_game_connection(this: usize, server_ip: u32, server_port: u16) {
            let ours = crate::steam::lock_sdk(&STATE.game_conns, "steam.p2p.game_conns").remove(&(server_ip, server_port));
            if ours || (lan().is_some() && is_peerparty_game_server(0, server_ip)) {
                return;
            }
            call_real!(this, "TerminateGameConnection", fn(u32, u16) -> (), (), server_ip, server_port);
        }
        /// PeerParty's own ticket for a game whose Demonware it answers (`steam/lan`).
        "RequestEncryptedAppTicket" fn request_encrypted_app_ticket(this: usize, data: *const u8, len: i32) -> u64 {
            // SAFETY: caller guarantees `data` points to `len` readable bytes when non-null.
            match unsafe { crate::steam::lan::encrypted_ticket_requested(data, len) } {
                Some(call) => call,
                None => call_real!(this, "RequestEncryptedAppTicket", fn(*const u8, i32) -> u64, 0, data, len),
            }
        }
        "GetEncryptedAppTicket" fn get_encrypted_app_ticket(this: usize, ticket: *mut u8, max: i32, len: *mut u32) -> bool {
            // SAFETY: caller guarantees `ticket` holds `max` writable bytes and `len` is null or writable.
            match unsafe { crate::steam::lan::encrypted_ticket(ticket, max, len) } {
                Some(ok) => ok,
                None => call_real!(this, "GetEncryptedAppTicket", fn(*mut u8, i32, *mut u32) -> bool, false, ticket, max, len),
            }
        }
        /// Returns a CSteamID: through the hidden pointer MSVC passes after `this`.
        "GetSteamID" pub(super) fn get_steam_id(this: usize, ret: *mut u64) -> *mut u64 {
            let id = my_steam_id();
            let id = if id != 0 {
                id
            } else {
                let mut real = 0u64;
                let _ = call_real!(this, "GetSteamID", fn(*mut u64) -> *mut u64, std::ptr::null_mut(), &mut real);
                real
            };
            crate::log_throttled!(3, |_| log!("steam-user GetSteamID answers {id}"));
            if !ret.is_null() {
                // SAFETY: caller provides a writable MSVC hidden sret pointer for CSteamID when non-null.
                unsafe { ret.write_unaligned(id) };
            }
            ret
        }
        "GetAuthSessionTicket" fn get_auth_session_ticket(
            this: usize,
            ticket: *mut u8,
            max: i32,
            len: *mut u32,
            identity: *const core::ffi::c_void,
        ) -> u32 {
            let h = call_real!(
                this,
                "GetAuthSessionTicket",
                fn(*mut u8, i32, *mut u32, *const core::ffi::c_void) -> u32,
                0,
                ticket,
                max,
                len,
                identity
            );
            // SAFETY: caller guarantees `ticket` holds `max` writable bytes and `len` is null or writable.
            unsafe { crate::steam::lan::ensure_ticket_bytes(h, ticket, max, len) };
            crate::steam::lan::auth_ticket_issued(h)
        }
        /// The shape before SteamUser022 (SDK 1.57), with no identity for the ticket: its
        /// tickets need PeerParty's proof just the same, or the host refuses them.
        "GetAuthSessionTicket~3" fn get_auth_session_ticket_3(this: usize, ticket: *mut u8, max: i32, len: *mut u32) -> u32 {
            let h = call_real!(this, "GetAuthSessionTicket~3", fn(*mut u8, i32, *mut u32) -> u32, 0, ticket, max, len);
            // SAFETY: caller guarantees `ticket` holds `max` writable bytes and `len` is null or writable.
            unsafe { crate::steam::lan::ensure_ticket_bytes(h, ticket, max, len) };
            crate::steam::lan::auth_ticket_issued(h)
        }
        "GetAuthTicketForWebApi" fn get_auth_ticket_for_web_api(this: usize, identity: *const core::ffi::c_char) -> u32 {
            let h = call_real!(
                this,
                "GetAuthTicketForWebApi",
                fn(*const core::ffi::c_char) -> u32,
                0,
                identity
            );
            crate::steam::lan::web_ticket_issued(h)
        }
        /// Reports signed in (see steamlan's `logged_on`).
        "BLoggedOn" fn logged_on(_this: usize) -> bool {
            true
        }
        "BeginAuthSession" fn begin_auth_session(this: usize, ticket: *const u8, len: i32, user: u64) -> i32 {
            let Some(peer) = peer_of(user) else {
                let r = call_real!(this, "BeginAuthSession", fn(*const u8, i32, u64) -> i32, 1, ticket, len, user);
                crate::steam::obj::passed_on(this, "BeginAuthSession", || format!("{user} isn't a LAN player; steam_api says {r}, and any ValidateAuthTicketResponse_t is its to send"));
                return r;
            };
            let verdict = crate::steam::lan::auth_verdict(ticket, len, user, peer);
            if verdict != 0 {
                return verdict;
            }
            // k_EBeginAuthSessionResultOK, then k_EAuthSessionResponseOK.
            // Sign-in between PeerParty players (LEGAL.md, "Sign-in is answered locally"): OK
            // for the player at that address, named as their own owner. Steam isn't asked.
            crate::steam::inject(
                VALIDATE_AUTH_TICKET_RESPONSE,
                bytes(&AuthResponse { steam_id: user, response: 0, owner: user }),
            );
            0
        }
        "EndAuthSession" fn end_auth_session(this: usize, user: u64) {
            if peer_of(user).is_none() {
                call_real!(this, "EndAuthSession", fn(u64) -> (), (), user);
            }
        }
        /// Synthetic handles issued when no Steam client answered `GetAuthSessionTicket` /
        /// `GetAuthTicketForWebApi` end locally; real handles go on to `steam_api`.
        "CancelAuthTicket" fn cancel_auth_ticket(this: usize, ticket: u32) {
            if crate::steam::lan::is_synthetic_auth_ticket(ticket) {
                return;
            }
            call_real!(this, "CancelAuthTicket", fn(u32) -> (), (), ticket);
        }
        /// steam_api answers; PeerParty never says "has a licence" itself.
        /// With nothing to ask, or an answer that isn't one of EUserHasLicenseForAppResult's
        /// three, it's k_EUserHasLicenseResultNoAuth (2): can't verify.
        "UserHasLicenseForApp" fn user_has_license(this: usize, user: u64, app: u32) -> i32 {
            let r = call_real!(this, "UserHasLicenseForApp", fn(u64, u32) -> i32, 2, user, app);
            if (0..=2).contains(&r) { r } else { 2 }
        }
    }
}
