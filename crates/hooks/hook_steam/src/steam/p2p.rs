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
use crate::steam::abi::{bytes, call_real, vtable_group};
use crate::steam::lan::{my_steam_id, peer_of, steam_id};
use crate::sys::vtable::vmethod;

mod auth;
mod events;
mod ext;
mod user;

#[cfg(test)]
pub(crate) use auth::{GAME_CONN_LEN, write_game_conn_blob};
pub(crate) use auth::{GameConnBlob, verify_game_conn_blob};
#[cfg(test)]
use auth::{PPAT_LEN, PPAT_MAGIC};
pub use events::on_event;
#[cfg(test)]
use ext::MAX_EXT_PEER_CHANNELS;
#[cfg(test)]
use ext::MAX_EXT_PEER_PACKETS;
use ext::{
    ExtInbox, MAX_EXT_BYTES, encode_channel_packet, is_direct_channel, is_steam_p2p, is_to_server,
    next_packet_size, take_packet,
};
#[cfg(test)]
use user::get_steam_id;
pub use user::user;

const SOCKET: &str = "steam:p2p";
/// Client to game server, and game server to client.
const TO_SERVER: &str = "steam:p2p:gs";
const TO_CLIENT: &str = "steam:p2p:gc";

/// Consolidated runtime state for Steam P2P (`ISteamNetworking`) sessions.
///
/// # Lock ordering
/// `contacted`, `used`, `game_conns`, `last_failure`, and `ext_inbox` are independent
/// leaf mutexes; never hold more than one at a time, and never hold any of them across
/// Steam callback injection.
fn init_contacted()
-> peerparty_core::sync::traced::Mutex<std::collections::HashSet<peerparty_core::PeerId>> {
    peerparty_core::sync::traced::Mutex::new(
        "steam.p2p.contacted",
        std::collections::HashSet::new(),
    )
}

fn init_used() -> peerparty_core::sync::traced::Mutex<
    std::collections::HashMap<(bool, u64), std::collections::HashSet<i32>>,
> {
    peerparty_core::sync::traced::Mutex::new("steam.p2p.used", std::collections::HashMap::new())
}

fn init_game_conns() -> peerparty_core::sync::traced::Mutex<std::collections::HashSet<(u32, u16)>> {
    peerparty_core::sync::traced::Mutex::new(
        "steam.p2p.game_conns",
        std::collections::HashSet::new(),
    )
}

fn init_last_failure()
-> peerparty_core::sync::traced::Mutex<std::collections::HashMap<(bool, u64), std::time::Instant>> {
    peerparty_core::sync::traced::Mutex::new(
        "steam.p2p.last_failure",
        std::collections::HashMap::new(),
    )
}

fn init_ext_inbox() -> peerparty_core::sync::traced::Mutex<ExtInbox> {
    peerparty_core::sync::traced::Mutex::new("steam.p2p.ext_inbox", ExtInbox::default())
}

type UsedChannels = peerparty_core::sync::traced::Mutex<
    std::collections::HashMap<(bool, u64), std::collections::HashSet<i32>>,
>;

struct P2pState {
    /// Game server hosts this client has sent to: their replies need no accepting, as on
    /// Steam, where the session the client opened carries both ways.
    contacted: std::sync::LazyLock<
        peerparty_core::sync::traced::Mutex<std::collections::HashSet<peerparty_core::PeerId>>,
    >,
    /// The channels each side has used with each remote SteamID (client side false, game
    /// server side true): Steam ends a session when the last of them is closed.
    used: std::sync::LazyLock<UsedChannels>,
    /// `(server_ip, server_port)` connections handled locally by `InitiateGameConnection` so
    /// `TerminateGameConnection` can finish as a clean no-op without hitting `steam_api`.
    game_conns: std::sync::LazyLock<
        peerparty_core::sync::traced::Mutex<std::collections::HashSet<(u32, u16)>>,
    >,
    /// Recent lost-session timestamps `(server, remote) -> Instant` for 2s deduplication.
    last_failure: std::sync::LazyLock<
        peerparty_core::sync::traced::Mutex<
            std::collections::HashMap<(bool, u64), std::time::Instant>,
        >,
    >,
    /// Buffered inbox for extended (non-direct) P2P channels.
    ext_inbox: std::sync::LazyLock<peerparty_core::sync::traced::Mutex<ExtInbox>>,
    /// Generation counters bumped whenever `used` or `contacted` entries are removed so
    /// thread-local fast paths never skip recording a closed/reopened channel or peer.
    used_epoch: std::sync::atomic::AtomicU64,
    contacted_epoch: std::sync::atomic::AtomicU64,
}

impl P2pState {
    const fn new() -> Self {
        Self {
            contacted: std::sync::LazyLock::new(init_contacted),
            used: std::sync::LazyLock::new(init_used),
            game_conns: std::sync::LazyLock::new(init_game_conns),
            last_failure: std::sync::LazyLock::new(init_last_failure),
            ext_inbox: std::sync::LazyLock::new(init_ext_inbox),
            used_epoch: std::sync::atomic::AtomicU64::new(1),
            contacted_epoch: std::sync::atomic::AtomicU64::new(1),
        }
    }
}

static STATE: P2pState = P2pState::new();
const MAX_GAME_CONNS: usize = 64;

std::thread_local! {
    static LAST_USED: std::cell::Cell<(u64, bool, u64, i32)> =
        const { std::cell::Cell::new((0, false, 0, 0)) };
    static LAST_CONTACTED: std::cell::Cell<(u64, peerparty_core::PeerId)> =
        const { std::cell::Cell::new((0, peerparty_core::PeerId([0; 16]))) };
}

fn bump_used_epoch() {
    STATE
        .used_epoch
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

fn bump_contacted_epoch() {
    STATE
        .contacted_epoch
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

fn mark_contacted(peer: peerparty_core::PeerId) {
    let epoch = STATE
        .contacted_epoch
        .load(std::sync::atomic::Ordering::Acquire);
    if LAST_CONTACTED.with(|c| c.get() == (epoch, peer)) {
        return;
    }
    crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted").insert(peer);
    LAST_CONTACTED.with(|c| c.set((epoch, peer)));
}

fn record_used(
    m: &mut std::collections::HashMap<(bool, u64), std::collections::HashSet<i32>>,
    server: bool,
    remote: u64,
    chan: i32,
) {
    const MAX_USED_REMOTES: usize = 256;
    const MAX_USED_CHANNELS_PER_REMOTE: usize = 256;
    let key = (server, remote);
    if let Some(set) = m.get_mut(&key) {
        if set.len() < MAX_USED_CHANNELS_PER_REMOTE {
            set.insert(chan);
        }
        return;
    }
    if m.len() >= MAX_USED_REMOTES {
        return;
    }
    let mut set = std::collections::HashSet::new();
    set.insert(chan);
    m.insert(key, set);
}

fn used(server: bool, remote: u64, chan: i32) {
    let epoch = STATE.used_epoch.load(std::sync::atomic::Ordering::Acquire);
    if LAST_USED.with(|c| c.get() == (epoch, server, remote, chan)) {
        return;
    }
    let mut m = crate::steam::lock_sdk(&STATE.used, "steam.p2p.used");
    record_used(&mut m, server, remote, chan);
    let recorded = m.get(&(server, remote)).is_some_and(|s| s.contains(&chan));
    drop(m);
    if recorded {
        LAST_USED.with(|c| c.set((epoch, server, remote, chan)));
    }
}

/// Closes one channel; true when it was the last one with that remote.
fn close_used(server: bool, remote: u64, chan: i32) -> bool {
    let mut m = crate::steam::lock_sdk(&STATE.used, "steam.p2p.used");
    let Some(set) = m.get_mut(&(server, remote)) else {
        return false;
    };
    let removed = set.remove(&chan);
    let empty = set.is_empty();
    if empty {
        m.remove(&(server, remote));
    }
    drop(m);
    if removed {
        bump_used_epoch();
    }
    empty
}

/// The sockets a session with `remote` rides, as this side sees it.
fn session_sockets(
    server: bool,
    remote: u64,
) -> Option<(peerparty_core::PeerId, &'static [&'static str])> {
    if server {
        return Some((peer_of(remote)?, &[TO_SERVER, TO_CLIENT]));
    }
    let (peer, socket) = route(remote)?;
    Some((
        peer,
        if socket == TO_SERVER {
            &[TO_SERVER, TO_CLIENT]
        } else {
            &[SOCKET]
        },
    ))
}

fn aggregate_session_state(
    infos: impl IntoIterator<Item = peerparty_core::ChanInfo>,
    is_self: bool,
    peer_ip: impl FnOnce() -> Option<std::net::IpAddr>,
) -> Option<SessionState> {
    let mut open = false;
    let mut any_connecting = false;
    let mut bytes_queued = 0usize;
    let mut packets_queued = 0usize;
    for i in infos {
        match i.state {
            peerparty_core::ChanState::Open => open = true,
            peerparty_core::ChanState::Pending => any_connecting = true,
            peerparty_core::ChanState::Requested if is_self => any_connecting = true,
            _ => {}
        }
        bytes_queued = bytes_queued.saturating_add(i.held_bytes);
        packets_queued = packets_queued.saturating_add(i.held_packets);
    }
    let connecting = !open && any_connecting;
    if !open && !connecting {
        return None;
    }
    let ip = if open {
        match peer_ip() {
            Some(std::net::IpAddr::V4(v4)) => u32::from(v4),
            _ if is_self => u32::from(std::net::Ipv4Addr::LOCALHOST),
            _ => 0,
        }
    } else {
        0
    };
    Some(SessionState {
        active: open as u8,
        connecting: connecting as u8,
        error: 0,
        relay: 0,
        bytes_queued: bytes_queued.min(i32::MAX as usize) as i32,
        packets_queued: packets_queued.min(i32::MAX as usize) as i32,
        ip,
        port: 0,
    })
}

/// Steam's P2PSessionState_t for a session, or None when there is none (not asked
/// for, or only asked for by the peer and not yet accepted).
fn session_state(lan: &Lan, server: bool, remote: u64) -> Option<SessionState> {
    let (peer, sockets) = session_sockets(server, remote)?;
    let is_self = peer == lan.me();
    let infos = sockets.iter().filter_map(|s| lan.channel_info(peer, s));
    aggregate_session_state(infos, is_self, || lan.peer_ip(peer))
}

const FAILURE_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);
const FAILURE_RETAIN_THRESHOLD: usize = 512;

fn record_failure_at(
    m: &mut std::collections::HashMap<(bool, u64), std::time::Instant>,
    key: (bool, u64),
    now: std::time::Instant,
) -> bool {
    if let Some(prev) = m.get_mut(&key) {
        let expired = now.duration_since(*prev) >= FAILURE_WINDOW;
        *prev = now;
        return expired;
    }
    if m.len() >= FAILURE_RETAIN_THRESHOLD {
        m.retain(|_, t| now.duration_since(*t) < FAILURE_WINDOW);
    }
    m.insert(key, now);
    true
}

/// Whether a lost session is news: not reported for the same side and SteamID in the
/// last two seconds.
fn first_failure(server: bool, remote: u64) -> bool {
    let mut m = crate::steam::lock_sdk(&STATE.last_failure, "steam.p2p.last_failure");
    record_failure_at(&mut m, (server, remote), std::time::Instant::now())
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

/// Steam's `P2PSessionConnectFail_t`: `CSteamID` is byte-packed (align 1), so there is
/// no tail padding after `m_eP2PSessionError` (9 bytes total).
#[repr(C, packed)]
struct ConnectFail {
    remote: u64,
    error: u8,
}

const _: () =
    assert!(std::mem::offset_of!(ConnectFail, error) == 8 && size_of::<ConnectFail>() == 9);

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

const _: () =
    assert!(std::mem::offset_of!(AuthResponse, owner) == 12 && size_of::<AuthResponse>() == 20);

fn lan() -> Option<&'static Lan> {
    net::lan()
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
    if p.socket.as_ref() == TO_CLIENT
        && let Some(id) = crate::steam::gs::server_id_of(p.peer)
    {
        return id;
    }
    steam_id(p.peer)
}

// ---- ISteamNetworking (client and game server) ----

fn p2p_send<const SERVER: bool>(
    remote: u64,
    data: *const u8,
    len: u32,
    kind: i32,
    chan: i32,
) -> bool {
    if !SERVER {
        crate::steam::gs::note_join_activity();
    }
    let routed = if SERVER {
        peer_of(remote).map(|p| (p, TO_CLIENT))
    } else {
        route(remote)
    };
    let (Some(lan), Some((peer, socket))) = (lan(), routed) else {
        if !SERVER {
            crate::log::throttled_key(("steam-lan p2p unknown", &remote), 2, |_| {
                log!("steam-lan SendP2PPacket to {remote}, who isn't on the LAN");
            });
        }
        return false;
    };
    // SAFETY: `bounded_bytes` rejects null pointers and lengths above `MAX_EXT_BYTES`.
    let Some(body) = (unsafe { crate::sys::ffi::bounded_bytes(data, len as usize, MAX_EXT_BYTES) })
    else {
        return false;
    };
    // EP2PSend: 0 unreliable, 1 unreliable no delay, 2 reliable, 3 reliable buffered.
    let reliable = kind >= 2;
    if !SERVER && socket == TO_SERVER {
        mark_contacted(peer);
    }
    used(SERVER, remote, chan);
    let body = crate::steam::lan::ids_out(peer, body);
    let (wire_chan, wire_body) = encode_channel_packet(chan, &body);
    let r = lan.send(
        peer,
        socket,
        wire_chan,
        &wire_body,
        peerparty_core::SendOpts::reliable(reliable),
    );
    crate::log_throttled!(4, |n| {
        if SERVER {
            log!(
                "steam-lan game server SendP2PPacket n={n} to {remote} {len} bytes ch={chan} -> {r:?}"
            );
        } else {
            log!("steam-lan SendP2PPacket n={n} to {remote} {len} bytes ch={chan} -> {r:?}");
        }
    });
    !matches!(r, SendResult::Dropped | SendResult::NoChannel)
}

fn p2p_available<const SERVER: bool>(size: *mut u32, chan: i32) -> bool {
    let Some(n) = lan().and_then(|l| next_packet_size(l, SERVER, chan)) else {
        return false;
    };
    if !size.is_null() {
        // SAFETY: caller provides a writable `u32` out-pointer when non-null.
        unsafe { *size = n as u32 };
    }
    true
}

fn p2p_read<const SERVER: bool>(
    dest: *mut u8,
    cap: u32,
    size: *mut u32,
    remote: *mut u64,
    chan: i32,
) -> bool {
    let Some((mut p, header_len)) = lan().and_then(|l| take_packet(l, SERVER, chan)) else {
        return false;
    };
    if let Some(payload) = p.data.get_mut(header_len..) {
        crate::steam::lan::ids_in(p.peer, payload);
    }
    let from = if SERVER { steam_id(p.peer) } else { sender(&p) };
    used(SERVER, from, chan);
    // A short buffer truncates; the packet is consumed either way.
    let payload = p.data.get(header_len..).unwrap_or_default();
    let n = payload.len().min(cap as usize);
    // SAFETY: caller supplies `dest` with `cap >= n` writable bytes, and nullable writable `size`/`remote`.
    unsafe {
        if n > 0 && !dest.is_null() {
            std::ptr::copy_nonoverlapping(payload.as_ptr(), dest, n);
        }
        if !size.is_null() {
            *size = n as u32;
        }
        if !remote.is_null() {
            remote.write_unaligned(from);
        }
    }
    true
}

fn p2p_accept<const SERVER: bool>(remote: u64) -> bool {
    let (peer, socket) = if SERVER {
        (peer_of(remote), TO_SERVER)
    } else {
        let sock = if crate::steam::gs::is_server(remote) {
            TO_CLIENT
        } else {
            SOCKET
        };
        (route(remote).map(|(p, _)| p), sock)
    };
    match (lan(), peer) {
        (Some(lan), Some(p)) => {
            lan.accept(p, socket);
            if SERVER {
                log!("steam-lan game server P2P session with {remote} accepted");
            } else {
                log!("steam-lan P2P session with {remote} accepted");
            }
            true
        }
        _ => false,
    }
}

fn p2p_close_session<const SERVER: bool>(remote: u64) -> bool {
    crate::steam::lock_sdk(&STATE.used, "steam.p2p.used").remove(&(SERVER, remote));
    bump_used_epoch();
    if SERVER {
        match (lan(), peer_of(remote)) {
            (Some(lan), Some(p)) => {
                crate::steam::lock_sdk(&STATE.ext_inbox, "steam.p2p.ext_inbox").drop_peer(
                    true,
                    p,
                    Some(TO_SERVER),
                );
                lan.close(p, Some(TO_SERVER));
                lan.close(p, Some(TO_CLIENT));
                true
            }
            _ => false,
        }
    } else {
        match (lan(), route(remote)) {
            (Some(lan), Some((p, socket))) => {
                let recv_socket = if socket == TO_SERVER {
                    TO_CLIENT
                } else {
                    SOCKET
                };
                crate::steam::lock_sdk(&STATE.ext_inbox, "steam.p2p.ext_inbox").drop_peer(
                    false,
                    p,
                    Some(recv_socket),
                );
                lan.close(p, Some(socket));
                if socket == TO_SERVER {
                    crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted").remove(&p);
                    bump_contacted_epoch();
                    lan.close(p, Some(TO_CLIENT));
                }
                true
            }
            _ => false,
        }
    }
}

/// Closing the last channel used with a player ends the session, as on Steam.
fn p2p_close_channel<const SERVER: bool>(remote: u64, chan: i32) -> bool {
    let (peer, recv_socket) = if SERVER {
        let Some(p) = peer_of(remote) else {
            return false;
        };
        (p, TO_SERVER)
    } else {
        let Some((p, socket)) = route(remote) else {
            return false;
        };
        (
            p,
            if socket == TO_SERVER {
                TO_CLIENT
            } else {
                SOCKET
            },
        )
    };
    if !is_direct_channel(chan) {
        let mut ext = crate::steam::lock_sdk(&STATE.ext_inbox, "steam.p2p.ext_inbox");
        if let Some(lan) = lan() {
            ext.drain(lan, SERVER);
        }
        ext.drop_channel(SERVER, peer, Some(recv_socket), chan);
    }
    if close_used(SERVER, remote, chan) {
        p2p_close_session::<SERVER>(remote);
    }
    true
}

fn write_state(server: bool, remote: u64, out: *mut SessionState) -> bool {
    let Some(state) = lan().and_then(|l| session_state(l, server, remote)) else {
        return false;
    };
    if !out.is_null() {
        // SAFETY: caller provides a writable `SessionState` out-pointer when non-null.
        unsafe { out.write(state) };
    }
    true
}

vmethod! { fn allow_relay(_this: usize, _allow: bool) -> bool { true } }

macro_rules! p2p_vtable {
    ($fn_name:ident, $server:expr, $send:ident, $avail:ident, $read:ident, $accept:ident, $close:ident, $close_ch:ident, $state:ident) => {
        vtable_group! {
            pub fn $fn_name() {
                "SendP2PPacket" fn $send(_this: usize, remote: u64, data: *const u8, len: u32, kind: i32, chan: i32) -> bool {
                    p2p_send::<$server>(remote, data, len, kind, chan)
                }
                "IsP2PPacketAvailable" fn $avail(_this: usize, size: *mut u32, chan: i32) -> bool {
                    p2p_available::<$server>(size, chan)
                }
                "ReadP2PPacket" fn $read(_this: usize, dest: *mut u8, cap: u32, size: *mut u32, remote: *mut u64, chan: i32) -> bool {
                    p2p_read::<$server>(dest, cap, size, remote, chan)
                }
                "AcceptP2PSessionWithUser" fn $accept(_this: usize, remote: u64) -> bool {
                    p2p_accept::<$server>(remote)
                }
                "CloseP2PSessionWithUser" fn $close(_this: usize, remote: u64) -> bool {
                    p2p_close_session::<$server>(remote)
                }
                "CloseP2PChannelWithUser" fn $close_ch(_this: usize, remote: u64, chan: i32) -> bool {
                    p2p_close_channel::<$server>(remote, chan)
                }
                "GetP2PSessionState" fn $state(_this: usize, remote: u64, out: *mut SessionState) -> bool {
                    write_state($server, remote, out)
                }
                "AllowP2PPacketRelay" => allow_relay;
            }
        }
    };
}

p2p_vtable!(
    networking,
    false,
    send_p2p_packet,
    is_p2p_packet_available,
    read_p2p_packet,
    accept_session,
    close_session,
    close_channel,
    get_session_state
);
p2p_vtable!(
    server_networking,
    true,
    gs_send,
    gs_available,
    gs_read,
    gs_accept,
    gs_close,
    gs_close_channel,
    gs_session_state
);

#[cfg(test)]
mod tests;
