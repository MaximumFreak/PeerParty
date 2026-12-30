use std::ffi::c_char;

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use super::{
    GET_AUTH_SESSION_TICKET_RESPONSE, GET_TICKET_FOR_WEB_API_RESPONSE, RESULT_OK, TicketResponse,
    WebTicketResponse, bytes, method_of, my_steam_id, real,
};
use crate::log;
use crate::net;
use crate::steam::abi::{call_real, unwrap};

// ---- ISteamUser ----

/// Whether the Steam client is in the process. Without it nothing answers an auth
/// ticket request.
pub(crate) fn real_steam_client() -> bool {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    const CLIENT64: [u16; 18] = [
        b's' as u16,
        b't' as u16,
        b'e' as u16,
        b'a' as u16,
        b'm' as u16,
        b'c' as u16,
        b'l' as u16,
        b'i' as u16,
        b'e' as u16,
        b'n' as u16,
        b't' as u16,
        b'6' as u16,
        b'4' as u16,
        b'.' as u16,
        b'd' as u16,
        b'l' as u16,
        b'l' as u16,
        0,
    ];
    const CLIENT: [u16; 16] = [
        b's' as u16,
        b't' as u16,
        b'e' as u16,
        b'a' as u16,
        b'm' as u16,
        b'c' as u16,
        b'l' as u16,
        b'i' as u16,
        b'e' as u16,
        b'n' as u16,
        b't' as u16,
        b'.' as u16,
        b'd' as u16,
        b'l' as u16,
        b'l' as u16,
        0,
    ];
    [CLIENT64.as_slice(), CLIENT.as_slice()].iter().any(|w| {
        // SAFETY: `w` is a NUL-terminated UTF-16 module name.
        !unsafe { GetModuleHandleW(w.as_ptr()) }.is_null()
    })
}

pub(super) const SYNTH_AUTH_TICKET: u32 = 0x5050_0001;
pub(super) const SYNTH_WEB_TICKET: u32 = 0x5050_0002;

pub fn is_synthetic_auth_ticket(ticket: u32) -> bool {
    ticket == SYNTH_AUTH_TICKET || ticket == SYNTH_WEB_TICKET
}

/// A game asked for an auth ticket. Steam answers with
/// `GetAuthSessionTicketResponse_t`; when no steamclient module is in the process,
/// PeerParty does, since some games wait for it before signing in to their services.
///
/// A real Steam client's failure (handle 0) is passed on as it is; with no client, 0 is
/// what an unanswered call gives, and PeerParty hands out a handle of its own.
pub fn auth_ticket_issued(ticket: u32) -> u32 {
    if real_steam_client() {
        return ticket;
    }
    let ticket = if ticket == 0 {
        SYNTH_AUTH_TICKET
    } else {
        ticket
    };
    log!(
        "steam-lan auth ticket {ticket:#x}: nothing else answers it, answering GetAuthSessionTicketResponse_t"
    );
    crate::steam::inject(
        GET_AUTH_SESSION_TICKET_RESPONSE,
        bytes(&TicketResponse {
            ticket,
            result: RESULT_OK,
        }),
    );
    ticket
}

/// Presence that says this copy's auth tickets carry PeerParty's proof (no real Steam
/// client signs them): a ticket for this player without one isn't this player's.
pub const KEY_TICKETS: &str = "peerparty:tickets";

/// A ticket steam_api just wrote (`ticket`, `*len` bytes, room for `max`): with no real
/// Steam client to sign it, PeerParty's proof goes on the end (`Lan::auth_ticket`), so
/// the PC it goes to can tell whose it is.
///
/// # Safety
/// `ticket` holds `max` bytes and `len` points at the length written.
pub unsafe fn add_ticket_proof(ticket: *mut u8, max: i32, len: *mut u32) {
    if real_steam_client() || ticket.is_null() || len.is_null() {
        return;
    }
    let Some(proof) = net::lan().and_then(|l| l.auth_ticket()) else {
        return;
    };
    // SAFETY: Caller guarantees non-null `len` is readable.
    let n = unsafe { *len } as usize;
    let Some(end) = n.checked_add(proof.len()) else {
        log!("steam-lan auth: ticket buffer length overflow (len={n}, max={max})");
        return;
    };
    if end > max.max(0) as usize {
        log!(
            "steam-lan auth: ticket buffer too small for PeerParty proof (len={n}, max={max}, need={end})"
        );
        return;
    }
    // SAFETY: `end <= max`, so `ticket.add(n)` has room for `proof.len()` bytes and `len` is writable.
    unsafe {
        std::ptr::copy_nonoverlapping(proof.as_ptr(), ticket.add(n), proof.len());
        *len = (n + proof.len()) as u32;
    }
}

/// Ensures `ticket` / `*len` holds non-empty bytes carrying PeerParty's proof: when
/// `steam_api` returned a ticket (`h != 0`), appends PeerParty's proof; when no real Steam
/// client answered (`h == 0`), seeds a synthetic ticket matching `web_ticket_issued` first
/// so callers that reject empty auth tickets still proceed.
///
/// # Safety
/// `ticket` holds `max` bytes and `len` points at the length out-parameter.
pub unsafe fn ensure_ticket_bytes(h: u32, ticket: *mut u8, max: i32, len: *mut u32) {
    if h != 0 {
        // SAFETY: Caller guarantees `ticket`/`max`/`len` satisfy `add_ticket_proof`.
        unsafe { add_ticket_proof(ticket, max, len) };
        return;
    }
    if real_steam_client() || ticket.is_null() || len.is_null() {
        return;
    }
    let cap = max.max(0) as usize;
    if cap >= 16 {
        let mut seed = [0u8; 16];
        seed[..8].copy_from_slice(&my_steam_id().to_le_bytes());
        seed[8..16].copy_from_slice(b"peerpart");
        // SAFETY: `cap >= 16`, so `ticket` is writable for 16 bytes and `len` is writable.
        unsafe {
            std::ptr::copy_nonoverlapping(seed.as_ptr(), ticket, seed.len());
            *len = seed.len() as u32;
        }
    } else {
        // SAFETY: Caller guarantees non-null `len` is writable.
        unsafe { *len = 0 };
    }
    // SAFETY: Caller guarantees `ticket`/`max`/`len` satisfy `add_ticket_proof`.
    unsafe { add_ticket_proof(ticket, max, len) };
}

/// BeginAuthSession for a LAN player's SteamID `user` (`peer`): 0 (OK) or 1
/// (k_EBeginAuthSessionResultInvalidTicket). A ticket with PeerParty's proof must be
/// that player's; one without is that player's only if their copy doesn't put proofs
/// on its tickets (it has a real Steam client, whose tickets can't be checked here).
pub fn auth_verdict(ticket: *const u8, len: i32, user: u64, peer: PeerId) -> i32 {
    let Some(lan) = net::lan() else { return 0 };
    let bytes = usize::try_from(len)
        .ok()
        // SAFETY: `bounded_bytes` rejects null pointers and caps length at 65536 bytes.
        .and_then(|n| unsafe { crate::sys::ffi::bounded_bytes(ticket, n, 65536) })
        .unwrap_or(&[]);
    let proves = lan.check_auth_ticket(bytes, peer);
    let wants_proof = lan
        .presence(peer)
        .iter()
        .any(|(k, v)| k == KEY_TICKETS && v == "1");
    match proves {
        Some(true) => 0,
        Some(false) => {
            log!(
                "steam-lan auth: a ticket for {user} isn't that player's (signed by someone else): refused"
            );
            1
        }
        None if wants_proof => {
            log!(
                "steam-lan auth: a ticket for {user} (len={len}) without that player's proof: refused"
            );
            1
        }
        None => 0,
    }
}

/// The web API flavour (`GetTicketForWebApiResponse_t`), which newer games and EOS
/// sign-in through Steam wait for.
pub fn web_ticket_issued(ticket: u32) -> u32 {
    if real_steam_client() {
        return ticket;
    }
    let ticket = if ticket == 0 {
        SYNTH_WEB_TICKET
    } else {
        ticket
    };
    log!(
        "steam-lan web API ticket {ticket:#x}: nothing else answers it, answering GetTicketForWebApiResponse_t"
    );
    let mut r = Box::new(WebTicketResponse {
        ticket,
        result: RESULT_OK,
        len: 16,
        data: [0; 2560],
    });
    r.data[..8].copy_from_slice(&my_steam_id().to_le_bytes());
    r.data[8..16].copy_from_slice(b"peerpart");
    crate::steam::inject(GET_TICKET_FOR_WEB_API_RESPONSE, bytes(&*r));
    ticket
}

crate::sys::ffi::ffi_fn! {
    /// Reports signed in to Steam: on a LAN, Steam's servers being out of reach (Steam's
    /// offline mode) mustn't hide multiplayer.
    pub(super) unsafe extern "C" fn logged_on(_this: usize) -> bool {
        true
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn get_auth_ticket_for_web_api(this: usize, identity: *const c_char) -> u32 {
        let h = real_call!(
            "SteamAPI_ISteamUser_GetAuthTicketForWebApi",
            fn(usize, *const c_char) -> u32,
            0,
            this,
            identity
        );
        web_ticket_issued(h)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn get_auth_session_ticket(
        this: usize,
        ticket: *mut u8,
        max: i32,
        len: *mut u32,
        identity: *const core::ffi::c_void,
    ) -> u32 {
        let h = real_call!(
            "SteamAPI_ISteamUser_GetAuthSessionTicket",
            fn(usize, *mut u8, i32, *mut u32, *const core::ffi::c_void) -> u32,
            0,
            this,
            ticket,
            max,
            len,
            identity
        );
        // SAFETY: Caller guarantees `ticket` holds `max` writable bytes and `len` points at the length out-parameter.
        unsafe { ensure_ticket_bytes(h, ticket, max, len) };
        auth_ticket_issued(h)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn cancel_auth_ticket(this: usize, ticket: u32) {
        if is_synthetic_auth_ticket(ticket) {
            return;
        }
        real_call!(
            "SteamAPI_ISteamUser_CancelAuthTicket",
            fn(usize, u32) -> (),
            (),
            this,
            ticket
        );
    }
}

/// `EncryptedAppTicketResponse_t` (k_iSteamUserCallbacks + 54): its EResult.
pub(super) const ENCRYPTED_APP_TICKET_RESPONSE: i32 = 154;

/// The data the game asked to put in its encrypted app ticket (demonware/auth.rs).
static TICKET_DATA: Mutex<Vec<u8>> = Mutex::new("steam.lan.user.ticket_data", Vec::new());

/// A game whose Demonware PeerParty answers (demonware/) asks for an encrypted app
/// ticket to sign in with. Only the publisher can read a real one, so PeerParty makes
/// its own, which carries the data the game put in it for PeerParty's sign-in to read:
/// Some(the call's handle). None for any other game, whose request goes to Steam. Both
/// the flat function and the C++ stand-in (steamp2p.rs) come here.
/// # Safety
/// If non-null and `len > 0`, `data` must point to at least `len.min(1024)` readable bytes.
pub unsafe fn encrypted_ticket_requested(data: *const u8, len: i32) -> Option<u64> {
    if !crate::demonware::active() {
        return None;
    }
    let included = usize::try_from(len)
        .ok()
        // SAFETY: caller guarantees `data` points to at least `len.min(1024)` readable bytes when non-null.
        .and_then(|n| unsafe { crate::sys::ffi::bounded_bytes(data, n.min(1024), 1024) })
        .unwrap_or(&[])
        .to_vec();
    log!(
        "steam-lan encrypted app ticket requested ({} bytes of the game's inside): PeerParty's, for its Demonware service",
        included.len()
    );
    *crate::steam::lock_sdk(&TICKET_DATA, "steam.lan.user.ticket_data") = included;
    let call = crate::steam::new_call();
    crate::steam::complete(
        call,
        ENCRYPTED_APP_TICKET_RESPONSE,
        RESULT_OK.to_le_bytes().to_vec(),
    );
    Some(call)
}

/// The ticket `encrypted_ticket_requested` made, written to `ticket`: Some(whether it
/// fit), or None when the request went to Steam.
///
/// # Safety
/// `ticket` holds `max` bytes; `len` is null or writable.
pub unsafe fn encrypted_ticket(ticket: *mut u8, max: i32, len: *mut u32) -> Option<bool> {
    if !crate::demonware::active() {
        return None;
    }
    let t = crate::demonware::auth::app_ticket(
        my_steam_id(),
        &crate::steam::lock_sdk(&TICKET_DATA, "steam.lan.user.ticket_data"),
    );
    if ticket.is_null() || max < 0 || t.len() > max as usize {
        log!(
            "steam-lan encrypted app ticket: {} bytes don't fit the game's {max}",
            t.len()
        );
        return Some(false);
    }
    // SAFETY: caller guarantees `ticket` holds `max` writable bytes and `len` is null or writable.
    unsafe {
        std::ptr::copy_nonoverlapping(t.as_ptr(), ticket, t.len());
        if !len.is_null() {
            *len = t.len() as u32;
        }
    }
    crate::log_throttled!(2, |n| {
        log!(
            "steam-lan encrypted app ticket handed to the game ({} bytes) n={n}",
            t.len()
        );
    });
    Some(true)
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn request_encrypted_app_ticket(this: usize, data: *const u8, len: i32) -> u64 {
        // SAFETY: caller guarantees `data` points to `len` readable bytes when non-null.
        if let Some(call) = unsafe { encrypted_ticket_requested(data, len) } {
            return call;
        }
        real_call!(
            "SteamAPI_ISteamUser_RequestEncryptedAppTicket",
            fn(usize, *const u8, i32) -> u64,
            0,
            this,
            data,
            len
        )
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn get_encrypted_app_ticket(this: usize, ticket: *mut u8, max: i32, len: *mut u32) -> bool {
        // SAFETY: caller guarantees `ticket` holds `max` writable bytes and `len` is null or writable.
        if let Some(ok) = unsafe { encrypted_ticket(ticket, max, len) } {
            return ok;
        }
        real_call!(
            "SteamAPI_ISteamUser_GetEncryptedAppTicket",
            fn(usize, *mut u8, i32, *mut u32) -> bool,
            false,
            this,
            ticket,
            max,
            len
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_ticket_bytes_seeds_synthetic_ticket_when_handle_zero() {
        let mut buf = [0u8; 64];
        let mut len = 99u32;
        // SAFETY: `buf` is 64 writable bytes and `len` is a valid local `&mut u32`.
        unsafe { ensure_ticket_bytes(0, buf.as_mut_ptr(), buf.len() as i32, &mut len) };
        assert_eq!(len, 16);
        assert_eq!(&buf[8..16], b"peerpart");

        let mut tiny = [0u8; 8];
        let mut tiny_len = 5u32;
        // SAFETY: `tiny` is 8 writable bytes and `tiny_len` is a valid local `&mut u32`.
        unsafe { ensure_ticket_bytes(0, tiny.as_mut_ptr(), tiny.len() as i32, &mut tiny_len) };
        assert_eq!(tiny_len, 0);

        // SAFETY: `ensure_ticket_bytes` explicitly tolerates null `ticket` and `len`.
        unsafe { ensure_ticket_bytes(0, std::ptr::null_mut(), 64, std::ptr::null_mut()) };
    }
}
