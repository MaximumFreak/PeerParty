//! ISteamNetworking's P2P packets on LAN channels (socket "steam:p2p", the game's
//! channel number as the channel), and the ISteamUser methods two LAN players need from
//! each other: the local SteamID, and auth checks that pass between LAN players (a real
//! Steam ticket from a LAN SteamID would fail).
//!
//! Sessions follow Steam: sending to a player opens the session from our side, and a
//! player sending to us first is a `P2PSessionRequest_t` until the game accepts it.
//! Unreliable sends ride the same connection; on a LAN they arrive anyway.
//!
//! A game server has its own ISteamNetworking (`SteamGameServerNetworking()`). Packets
//! a client sends to a game server's SteamID go to its host on socket "steam:p2p:gs",
//! where only the server's interface reads them; the server's replies come back on
//! "steam:p2p:gc", and the client sees them from the server's SteamID. So a listen
//! server's own client and its server never read each other's packets.

use peerparty_core::{CloseReason, Event, Lan, SendResult};

use crate::log;
use crate::net;
use crate::steam::lan::{bytes, my_steam_id, peer_of, steam_id};
use crate::steam::obj::call_real;
use crate::sys::vtable::vmethod;

const SOCKET: &str = "steam:p2p";
/// Client to game server, and game server to client.
const TO_SERVER: &str = "steam:p2p:gs";
const TO_CLIENT: &str = "steam:p2p:gc";

/// Game server hosts this client has sent to: their replies need no accepting, as on
/// Steam, where the session the client opened carries both ways.
static CONTACTED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<peerparty_core::PeerId>>> =
    std::sync::LazyLock::new(Default::default);

/// The channels each side has used with each remote SteamID (client side false, game
/// server side true): Steam ends a session when the last of them is closed.
static USED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<(bool, u64), std::collections::HashSet<i32>>>> =
    std::sync::LazyLock::new(Default::default);

/// `(server_ip, server_port)` connections handled locally by `InitiateGameConnection` so
/// `TerminateGameConnection` can finish as a clean no-op without hitting `steam_api`.
static GAME_CONNS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<(u32, u16)>>> =
    std::sync::LazyLock::new(Default::default);
const MAX_GAME_CONNS: usize = 64;

const GAME_CONN_MAGIC: &[u8; 4] = b"PPGC";
const PPAT_MAGIC: &[u8; 4] = b"PPAT";
const PPAT_LEN: usize = 4 + 32 + 16 + 64;
pub(crate) const GAME_CONN_LEN: usize = 4 + 8 + PPAT_LEN;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GameConnBlob {
    NotOurs,
    Valid(peerparty_core::PeerId),
    Invalid,
}

/// Writes a PeerParty `InitiateGameConnection` auth blob (`PPGC` + `steam_id` + `PPAT`
/// proof) into `dst`, bounded by `max`. Returns bytes written, or `0` on failure.
pub(crate) fn write_game_conn_blob(dst: *mut u8, max: i32, steam_id: u64, proof: &[u8]) -> i32 {
    if dst.is_null() || max <= 0 || steam_id == 0 || proof.len() != PPAT_LEN {
        return 0;
    }
    if (max as usize) < GAME_CONN_LEN || &proof[..4] != PPAT_MAGIC {
        return 0;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(GAME_CONN_MAGIC.as_ptr(), dst, 4);
        std::ptr::copy_nonoverlapping(steam_id.to_le_bytes().as_ptr(), dst.add(4), 8);
        std::ptr::copy_nonoverlapping(proof.as_ptr(), dst.add(12), PPAT_LEN);
    }
    GAME_CONN_LEN as i32
}

/// Verifies a `SendUserConnectAndAuthenticate` auth blob. Non-PeerParty blobs return
/// `NotOurs`; PeerParty (`PPGC`) blobs must carry a valid Ed25519 `PPAT` proof.
pub(crate) fn verify_game_conn_blob(blob: &[u8]) -> GameConnBlob {
    if blob.len() < 4 || &blob[..4] != GAME_CONN_MAGIC {
        return GameConnBlob::NotOurs;
    }
    if blob.len() < GAME_CONN_LEN {
        return GameConnBlob::Invalid;
    }
    let claimed_id = u64::from_le_bytes(blob[4..12].try_into().unwrap());
    if claimed_id == 0 {
        return GameConnBlob::Invalid;
    }
    let proof = &blob[12..GAME_CONN_LEN];
    if &proof[..4] != PPAT_MAGIC {
        return GameConnBlob::Invalid;
    }
    let Ok(key): Result<[u8; 32], _> = proof[4..36].try_into() else {
        return GameConnBlob::Invalid;
    };
    let Ok(nonce): Result<[u8; 16], _> = proof[36..52].try_into() else {
        return GameConnBlob::Invalid;
    };
    let Ok(sig): Result<[u8; 64], _> = proof[52..116].try_into() else {
        return GameConnBlob::Invalid;
    };
    if !peerparty_core::identity_key::ticket_proves(&key, &sig, "", &nonce) {
        return GameConnBlob::Invalid;
    }
    GameConnBlob::Valid(peerparty_core::PeerId::of_key(&key))
}

fn is_peerparty_game_server(server_id: u64, server_ip: u32) -> bool {
    if !crate::steam::lan::real_steam_client() {
        return true;
    }
    if crate::steam::gs::host_of(server_id).is_some() || peer_of(server_id).is_some() {
        return true;
    }
    if server_ip == 0 {
        return crate::steam::gs::my_server_id() != 0 || crate::net::vlan::active();
    }
    let v4 = std::net::Ipv4Addr::from(server_ip);
    if v4.is_loopback() || peerparty_core::fwd::is_vlan_ip(v4) || peerparty_core::fwd::is_stand_in(v4) {
        return true;
    }
    if let Some(lan) = lan() {
        let addr = std::net::IpAddr::V4(v4);
        if lan.peers().iter().any(|(p, _)| lan.peer_has_ip(*p, addr)) {
            return true;
        }
    }
    false
}

fn used(server: bool, remote: u64, chan: i32) {
    crate::sys::lock(&USED).entry((server, remote)).or_default().insert(chan);
}

/// Closes one channel; true when it was the last one with that remote.
fn close_used(server: bool, remote: u64, chan: i32) -> bool {
    let mut m = crate::sys::lock(&USED);
    let Some(set) = m.get_mut(&(server, remote)) else {
        return false;
    };
    set.remove(&chan);
    if set.is_empty() {
        m.remove(&(server, remote));
        return true;
    }
    false
}

/// The sockets a session with `remote` rides, as this side sees it.
fn session_sockets(server: bool, remote: u64) -> Option<(peerparty_core::PeerId, &'static [&'static str])> {
    if server {
        return Some((peer_of(remote)?, &[TO_SERVER, TO_CLIENT]));
    }
    let (peer, socket) = route(remote)?;
    Some((peer, if socket == TO_SERVER { &[TO_SERVER, TO_CLIENT] } else { &[SOCKET] }))
}

/// Steam's P2PSessionState_t for a session, or None when there is none (not asked
/// for, or only asked for by the peer and not yet accepted).
fn session_state(lan: &Lan, server: bool, remote: u64) -> Option<SessionState> {
    let (peer, sockets) = session_sockets(server, remote)?;
    let infos: Vec<peerparty_core::ChanInfo> = sockets.iter().filter_map(|s| lan.channel_info(peer, s)).collect();
    let open = infos.iter().any(|i| i.open);
    let connecting = !open && infos.iter().any(|i| i.connecting);
    if !open && !connecting {
        return None;
    }
    let ip = match lan.peer_ip(peer) {
        Some(std::net::IpAddr::V4(v4)) if open => u32::from(v4),
        _ => 0,
    };
    Some(SessionState {
        active: open as u8,
        connecting: connecting as u8,
        error: 0,
        relay: 0,
        bytes_queued: infos.iter().map(|i| i.held_bytes).sum::<usize>().min(i32::MAX as usize) as i32,
        packets_queued: infos.iter().map(|i| i.held_packets).sum::<usize>().min(i32::MAX as usize) as i32,
        ip,
        port: 0,
    })
}

/// Whether a lost session is news: not reported for the same side and SteamID in the
/// last two seconds.
fn first_failure(server: bool, remote: u64) -> bool {
    static LAST: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<(bool, u64), std::time::Instant>>> =
        std::sync::LazyLock::new(Default::default);
    let mut m = crate::sys::lock(&LAST);
    let now = std::time::Instant::now();
    m.retain(|_, t| now.duration_since(*t) < std::time::Duration::from_secs(2));
    m.insert((server, remote), now).is_none()
}

const P2P_SESSION_REQUEST: i32 = 1202;
const P2P_SESSION_CONNECT_FAIL: i32 = 1203;
const VALIDATE_AUTH_TICKET_RESPONSE: i32 = 143;
// EP2PSessionError
const P2P_TIMEOUT: u8 = 4;

#[repr(C)]
struct SessionRequest {
    remote: u64,
}

#[repr(C)]
struct ConnectFail {
    remote: u64,
    error: u8,
}

#[repr(C)]
struct SessionState {
    active: u8,
    connecting: u8,
    error: u8,
    relay: u8,
    bytes_queued: i32,
    packets_queued: i32,
    ip: u32,
    port: u16,
}

/// Steam's ValidateAuthTicketResponse_t: CSteamID is byte-packed in Steam's headers, so
/// the owner follows the response at 12, and the whole is 20 bytes.
#[repr(C, packed(4))]
struct AuthResponse {
    steam_id: u64,
    response: i32,
    owner: u64,
}

const _: () = assert!(std::mem::offset_of!(AuthResponse, owner) == 12 && size_of::<AuthResponse>() == 20);

fn lan() -> Option<&'static Lan> {
    net::lan()
}

fn channel(c: i32) -> u8 {
    c as u8
}

/// What a client's ISteamNetworking reads: other players, and game servers' replies.
fn is_steam_p2p(s: &str) -> bool {
    s == SOCKET || s == TO_CLIENT
}

fn is_to_server(s: &str) -> bool {
    s == TO_SERVER
}

/// Where a client's packet for `remote` goes: (host, socket).
fn route(remote: u64) -> Option<(peerparty_core::PeerId, &'static str)> {
    if crate::steam::gs::is_server(remote) {
        return Some((crate::steam::gs::host_of(remote)?, TO_SERVER));
    }
    Some((peer_of(remote)?, SOCKET))
}

/// Who sent a packet a client read: a game server for its replies, else the player.
fn sender(p: &peerparty_core::Packet) -> u64 {
    if p.socket == TO_CLIENT {
        if let Some(id) = crate::steam::gs::server_id_of(p.peer) {
            return id;
        }
    }
    steam_id(p.peer)
}

// ---- ISteamNetworking ----

pub fn networking() -> Vec<(&'static str, usize)> {
    vec![
        ("SendP2PPacket", send_p2p_packet as *const () as usize),
        ("IsP2PPacketAvailable", is_p2p_packet_available as *const () as usize),
        ("ReadP2PPacket", read_p2p_packet as *const () as usize),
        ("AcceptP2PSessionWithUser", accept_session as *const () as usize),
        ("CloseP2PSessionWithUser", close_session as *const () as usize),
        ("CloseP2PChannelWithUser", close_channel as *const () as usize),
        ("GetP2PSessionState", get_session_state as *const () as usize),
        ("AllowP2PPacketRelay", allow_relay as *const () as usize),
    ]
}

vmethod! {
    fn send_p2p_packet(_this: usize, remote: u64, data: *const u8, len: u32, kind: i32, chan: i32) -> bool {
        crate::steam::gs::note_join_activity();
        let (Some(lan), Some((peer, socket))) = (lan(), route(remote)) else {
            crate::log::throttled(&format!("steam-lan p2p to unknown {remote}"), 2, |_| {
                log!("steam-lan SendP2PPacket to {remote}, who isn't on the LAN")
            });
            return false;
        };
        if data.is_null() && len > 0 {
            return false;
        }
        let body = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(data, len as usize) } };
        // EP2PSend: 0 unreliable, 1 unreliable no delay, 2 reliable, 3 reliable buffered.
        let reliable = kind >= 2;
        if socket == TO_SERVER {
            crate::sys::lock(&CONTACTED).insert(peer);
        }
        used(false, remote, chan);
        let body = crate::steam::lan::ids_out(peer, body);
        let r = lan.send(peer, socket, channel(chan), &body, reliable, true, true);
        crate::log::throttled("steam-lan SendP2PPacket", 4, |n| {
            log!("steam-lan SendP2PPacket n={n} to {remote} {len} bytes ch={chan} -> {r:?}")
        });
        !matches!(r, SendResult::Dropped | SendResult::NoChannel)
    }
}

vmethod! {
    fn is_p2p_packet_available(_this: usize, size: *mut u32, chan: i32) -> bool {
        let Some(n) = lan().and_then(|l| l.next_packet_size_where(Some(channel(chan)), is_steam_p2p)) else {
            return false;
        };
        if !size.is_null() {
            unsafe { *size = n as u32 };
        }
        true
    }
}

vmethod! {
    fn read_p2p_packet(_this: usize, dest: *mut u8, cap: u32, size: *mut u32, remote: *mut u64, chan: i32) -> bool {
        let Some(mut p) = lan().and_then(|l| l.receive_where(Some(channel(chan)), is_steam_p2p)) else {
            return false;
        };
        crate::steam::lan::ids_in(p.peer, &mut p.data);
        used(false, sender(&p), chan);
        // A short buffer truncates; the packet is consumed either way.
        let n = p.data.len().min(cap as usize);
        unsafe {
            if n > 0 && !dest.is_null() {
                std::ptr::copy_nonoverlapping(p.data.as_ptr(), dest, n);
            }
            if !size.is_null() {
                *size = n as u32;
            }
            if !remote.is_null() {
                *remote = sender(&p);
            }
        }
        true
    }
}

vmethod! {
    fn accept_session(_this: usize, remote: u64) -> bool {
        let socket = if crate::steam::gs::is_server(remote) { TO_CLIENT } else { SOCKET };
        match (lan(), route(remote)) {
            (Some(lan), Some((p, _))) => {
                lan.accept(p, socket);
                log!("steam-lan P2P session with {remote} accepted");
                true
            }
            _ => false,
        }
    }
}

vmethod! {
    fn close_session(_this: usize, remote: u64) -> bool {
        crate::sys::lock(&USED).remove(&(false, remote));
        match (lan(), route(remote)) {
            (Some(lan), Some((p, socket))) => {
                lan.close(p, Some(socket));
                if socket == TO_SERVER {
                    lan.close(p, Some(TO_CLIENT));
                }
                true
            }
            _ => false,
        }
    }
}

vmethod! {
    /// Closing the last channel used with a player ends the session, as on Steam.
    fn close_channel(this: usize, remote: u64, chan: i32) -> bool {
        if route(remote).is_none() {
            return false;
        }
        if close_used(false, remote, chan) {
            unsafe { close_session(this, remote) };
        }
        true
    }
}

vmethod! {
    fn gs_close_channel(this: usize, remote: u64, chan: i32) -> bool {
        if peer_of(remote).is_none() {
            return false;
        }
        if close_used(true, remote, chan) {
            unsafe { gs_close(this, remote) };
        }
        true
    }
}

fn write_state(server: bool, remote: u64, out: *mut SessionState) -> bool {
    let Some(state) = lan().and_then(|l| session_state(l, server, remote)) else {
        return false;
    };
    if !out.is_null() {
        unsafe { out.write(state) };
    }
    true
}

vmethod! { fn get_session_state(_this: usize, remote: u64, out: *mut SessionState) -> bool { write_state(false, remote, out) } }
vmethod! { fn gs_session_state(_this: usize, remote: u64, out: *mut SessionState) -> bool { write_state(true, remote, out) } }

vmethod! { fn allow_relay(_this: usize, _allow: bool) -> bool { true } }

// ---- the game server's ISteamNetworking ----

pub fn server_networking() -> Vec<(&'static str, usize)> {
    vec![
        ("SendP2PPacket", gs_send as *const () as usize),
        ("IsP2PPacketAvailable", gs_available as *const () as usize),
        ("ReadP2PPacket", gs_read as *const () as usize),
        ("AcceptP2PSessionWithUser", gs_accept as *const () as usize),
        ("CloseP2PSessionWithUser", gs_close as *const () as usize),
        ("CloseP2PChannelWithUser", gs_close_channel as *const () as usize),
        ("GetP2PSessionState", gs_session_state as *const () as usize),
        ("AllowP2PPacketRelay", allow_relay as *const () as usize),
    ]
}

vmethod! {
    fn gs_send(_this: usize, remote: u64, data: *const u8, len: u32, kind: i32, chan: i32) -> bool {
        let (Some(lan), Some(peer)) = (lan(), peer_of(remote)) else {
            return false;
        };
        if data.is_null() && len > 0 {
            return false;
        }
        let body = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(data, len as usize) } };
        used(true, remote, chan);
        let body = crate::steam::lan::ids_out(peer, body);
        let r = lan.send(peer, TO_CLIENT, channel(chan), &body, kind >= 2, true, true);
        crate::log::throttled("steam-lan server SendP2PPacket", 4, |n| {
            log!("steam-lan game server SendP2PPacket n={n} to {remote} {len} bytes ch={chan} -> {r:?}")
        });
        !matches!(r, SendResult::Dropped | SendResult::NoChannel)
    }
}

vmethod! {
    fn gs_available(_this: usize, size: *mut u32, chan: i32) -> bool {
        let Some(n) = lan().and_then(|l| l.next_packet_size_where(Some(channel(chan)), is_to_server)) else {
            return false;
        };
        if !size.is_null() {
            unsafe { *size = n as u32 };
        }
        true
    }
}

vmethod! {
    fn gs_read(_this: usize, dest: *mut u8, cap: u32, size: *mut u32, remote: *mut u64, chan: i32) -> bool {
        let Some(mut p) = lan().and_then(|l| l.receive_where(Some(channel(chan)), is_to_server)) else {
            return false;
        };
        crate::steam::lan::ids_in(p.peer, &mut p.data);
        used(true, steam_id(p.peer), chan);
        let n = p.data.len().min(cap as usize);
        unsafe {
            if n > 0 && !dest.is_null() {
                std::ptr::copy_nonoverlapping(p.data.as_ptr(), dest, n);
            }
            if !size.is_null() {
                *size = n as u32;
            }
            if !remote.is_null() {
                *remote = steam_id(p.peer);
            }
        }
        true
    }
}

vmethod! {
    fn gs_accept(_this: usize, remote: u64) -> bool {
        match (lan(), peer_of(remote)) {
            (Some(lan), Some(p)) => {
                lan.accept(p, TO_SERVER);
                log!("steam-lan game server P2P session with {remote} accepted");
                true
            }
            _ => false,
        }
    }
}

vmethod! {
    fn gs_close(_this: usize, remote: u64) -> bool {
        crate::sys::lock(&USED).remove(&(true, remote));
        match (lan(), peer_of(remote)) {
            (Some(lan), Some(p)) => {
                lan.close(p, Some(TO_SERVER));
                lan.close(p, Some(TO_CLIENT));
                true
            }
            _ => false,
        }
    }
}

// ---- ISteamUser ----

pub fn user() -> Vec<(&'static str, usize)> {
    vec![
        ("GetSteamID", get_steam_id as *const () as usize),
        ("InitiateGameConnection", initiate_game_connection as *const () as usize),
        ("TerminateGameConnection", terminate_game_connection as *const () as usize),
        ("GetAuthSessionTicket", get_auth_session_ticket as *const () as usize),
        ("GetAuthSessionTicket~3", get_auth_session_ticket_3 as *const () as usize),
        ("GetAuthTicketForWebApi", get_auth_ticket_for_web_api as *const () as usize),
        ("BLoggedOn", logged_on as *const () as usize),
        ("BeginAuthSession", begin_auth_session as *const () as usize),
        ("EndAuthSession", end_auth_session as *const () as usize),
        ("UserHasLicenseForApp", user_has_license as *const () as usize),
        ("RequestEncryptedAppTicket", request_encrypted_app_ticket as *const () as usize),
        ("GetEncryptedAppTicket", get_encrypted_app_ticket as *const () as usize),
    ]
}

vmethod! {
    /// Legacy game-server auth (`SteamUser010`..`SteamUser023`): writes a signed
    /// PeerParty blob when connecting to a PeerParty LAN/VLAN/loopback server so client
    /// and server agree on the exact PeerParty `CSteamID`.
    fn initiate_game_connection(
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
                let mut conns = crate::sys::lock(&GAME_CONNS);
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
}

vmethod! {
    fn terminate_game_connection(this: usize, server_ip: u32, server_port: u16) {
        let ours = crate::sys::lock(&GAME_CONNS).remove(&(server_ip, server_port));
        if ours || (lan().is_some() && is_peerparty_game_server(0, server_ip)) {
            return;
        }
        call_real!(this, "TerminateGameConnection", fn(u32, u16) -> (), (), server_ip, server_port);
    }
}

vmethod! {
    /// PeerParty's own ticket for a game whose Demonware it answers (steamlan.rs).
    fn request_encrypted_app_ticket(this: usize, data: *const u8, len: i32) -> u64 {
        match crate::steam::lan::encrypted_ticket_requested(data, len) {
            Some(call) => call,
            None => call_real!(this, "RequestEncryptedAppTicket", fn(*const u8, i32) -> u64, 0, data, len),
        }
    }
}

vmethod! {
    fn get_encrypted_app_ticket(this: usize, ticket: *mut u8, max: i32, len: *mut u32) -> bool {
        match unsafe { crate::steam::lan::encrypted_ticket(ticket, max, len) } {
            Some(ok) => ok,
            None => call_real!(this, "GetEncryptedAppTicket", fn(*mut u8, i32, *mut u32) -> bool, false, ticket, max, len),
        }
    }
}

vmethod! {
    /// Returns a CSteamID: through the hidden pointer MSVC passes after `this`.
    fn get_steam_id(this: usize, ret: *mut u64) -> *mut u64 {
        let id = my_steam_id();
        let id = if id != 0 {
            id
        } else {
            let mut real = 0u64;
            let _ = call_real!(this, "GetSteamID", fn(*mut u64) -> *mut u64, std::ptr::null_mut(), &mut real);
            real
        };
        crate::log::throttled("steam-user GetSteamID", 3, |_| log!("steam-user GetSteamID answers {id}"));
        unsafe { *ret = id };
        ret
    }
}

vmethod! {
    fn get_auth_session_ticket(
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
        if h != 0 {
            unsafe { crate::steam::lan::add_ticket_proof(ticket, max, len) };
        }
        crate::steam::lan::auth_ticket_issued(h)
    }
}

vmethod! {
    /// The shape before SteamUser022 (SDK 1.57), with no identity for the ticket: its
    /// tickets need PeerParty's proof just the same, or the host refuses them.
    fn get_auth_session_ticket_3(this: usize, ticket: *mut u8, max: i32, len: *mut u32) -> u32 {
        let h = call_real!(this, "GetAuthSessionTicket~3", fn(*mut u8, i32, *mut u32) -> u32, 0, ticket, max, len);
        if h != 0 {
            unsafe { crate::steam::lan::add_ticket_proof(ticket, max, len) };
        }
        crate::steam::lan::auth_ticket_issued(h)
    }
}

vmethod! {
    fn get_auth_ticket_for_web_api(this: usize, identity: *const core::ffi::c_char) -> u32 {
        let h = call_real!(
            this,
            "GetAuthTicketForWebApi",
            fn(*const core::ffi::c_char) -> u32,
            0,
            identity
        );
        crate::steam::lan::web_ticket_issued(h)
    }
}

vmethod! {
    /// Reports signed in (see steamlan's `logged_on`).
    fn logged_on(_this: usize) -> bool {
        true
    }
}

vmethod! {
    fn begin_auth_session(this: usize, ticket: *const u8, len: i32, user: u64) -> i32 {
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
}

vmethod! {
    fn end_auth_session(this: usize, user: u64) {
        if peer_of(user).is_none() {
            call_real!(this, "EndAuthSession", fn(u64) -> (), (), user);
        }
    }
}

vmethod! {
    /// steam_api answers; PeerParty never says "has a licence" itself.
    /// With nothing to ask, or an answer that isn't one of EUserHasLicenseForAppResult's
    /// three, it's k_EUserHasLicenseResultNoAuth (2): can't verify.
    fn user_has_license(this: usize, user: u64, app: u32) -> i32 {
        let r = call_real!(this, "UserHasLicenseForApp", fn(u64, u32) -> i32, 2, user, app);
        if (0..=2).contains(&r) { r } else { 2 }
    }
}

// ---- LAN events -> Steam callbacks ----

pub fn on_event(ev: &Event) {
    match ev {
        Event::ChanRequest { peer, socket } if socket == TO_CLIENT && crate::sys::lock(&CONTACTED).contains(peer) => {
            if let Some(lan) = lan() {
                lan.accept(*peer, TO_CLIENT);
            }
        }
        Event::ChanRequest { peer, socket } if is_steam_p2p(socket) => {
            let remote = if socket == TO_CLIENT {
                crate::steam::gs::server_id_of(*peer).unwrap_or_else(|| steam_id(*peer))
            } else {
                steam_id(*peer)
            };
            log!("steam-lan P2P session request from {remote}");
            crate::steam::inject(P2P_SESSION_REQUEST, bytes(&SessionRequest { remote }));
        }
        Event::ChanRequest { peer, socket } if is_to_server(socket) => {
            let remote = steam_id(*peer);
            log!("steam-lan game server P2P session request from {remote}");
            crate::steam::inject_server(P2P_SESSION_REQUEST, bytes(&SessionRequest { remote }));
        }
        Event::ChanClosed {
            peer,
            socket,
            reason: CloseReason::Lost,
        } if is_steam_p2p(socket) || is_to_server(socket) => {
            // The game-server sockets carry both directions: a client that sent to
            // this host's game server hears that the game server is gone; the host's
            // game server hears that the player is.
            let server_link = socket == TO_SERVER || socket == TO_CLIENT;
            let client_side = !server_link || crate::sys::lock(&CONTACTED).contains(peer);
            let remote = if server_link && client_side {
                crate::steam::gs::server_id_of(*peer).unwrap_or_else(|| steam_id(*peer))
            } else {
                steam_id(*peer)
            };
            // Both of a game server link's sockets close together: one callback.
            if !first_failure(!client_side, remote) {
                return;
            }
            crate::sys::lock(&USED).remove(&(!client_side, remote));
            let fail = bytes(&ConnectFail { remote, error: P2P_TIMEOUT });
            if client_side {
                crate::steam::inject(P2P_SESSION_CONNECT_FAIL, fail);
            } else {
                crate::steam::inject_server(P2P_SESSION_CONNECT_FAIL, fail);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structs_have_steams_layout() {
        assert_eq!(size_of::<SessionRequest>(), 8);
        assert_eq!(size_of::<ConnectFail>(), 16);
        assert_eq!(size_of::<SessionState>(), 20);
        assert_eq!(size_of::<AuthResponse>(), 20);
    }

    #[test]
    fn game_connection_slots_resolve_across_steam_user_versions() {
        for v in 12..=23 {
            let iface = format!("SteamUser{v:03}");
            assert_eq!(
                crate::steam::obj::slot(&iface, "InitiateGameConnection"),
                Some(3),
                "{iface} InitiateGameConnection slot"
            );
            assert_eq!(
                crate::steam::obj::slot(&iface, "TerminateGameConnection"),
                Some(4),
                "{iface} TerminateGameConnection slot"
            );
        }
    }

    #[test]
    fn game_conn_blob_round_trip_and_tamper_rejection() {
        let key = peerparty_core::identity_key::IdentityKey::generate();
        let peer = peerparty_core::PeerId::of_key(&key.public());
        let id = crate::steam::ids::lan_steam_id(peer);
        let nonce = [0x5Au8; 16];
        let sig = key.sign_ticket("", &nonce);
        let mut proof = Vec::with_capacity(PPAT_LEN);
        proof.extend_from_slice(PPAT_MAGIC);
        proof.extend_from_slice(&key.public());
        proof.extend_from_slice(&nonce);
        proof.extend_from_slice(&sig);

        let mut buf = [0u8; 256];
        let n = write_game_conn_blob(buf.as_mut_ptr(), buf.len() as i32, id, &proof);
        assert_eq!(n as usize, GAME_CONN_LEN);
        assert_eq!(verify_game_conn_blob(&buf[..n as usize]), GameConnBlob::Valid(peer));
        // Trailing padding (fixed-size buffer) still verifies cleanly.
        assert_eq!(verify_game_conn_blob(&buf), GameConnBlob::Valid(peer));

        // Tampered signature is rejected as Invalid (never NotOurs).
        let mut bad_sig = buf;
        bad_sig[GAME_CONN_LEN - 1] ^= 0xFF;
        assert_eq!(verify_game_conn_blob(&bad_sig[..n as usize]), GameConnBlob::Invalid);

        // Truncated PPGC blob is rejected as Invalid.
        assert_eq!(verify_game_conn_blob(&buf[..20]), GameConnBlob::Invalid);

        // Zero SteamID is rejected.
        assert_eq!(write_game_conn_blob(buf.as_mut_ptr(), buf.len() as i32, 0, &proof), 0);
        // Buffer smaller than GAME_CONN_LEN writes nothing.
        assert_eq!(write_game_conn_blob(buf.as_mut_ptr(), (GAME_CONN_LEN - 1) as i32, id, &proof), 0);
        // Non-PeerParty blob falls through cleanly as NotOurs.
        assert_eq!(verify_game_conn_blob(b"real-steam-blob"), GameConnBlob::NotOurs);
        assert_eq!(verify_game_conn_blob(&[]), GameConnBlob::NotOurs);
    }
}
