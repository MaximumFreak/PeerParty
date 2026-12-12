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
static CONTACTED: std::sync::LazyLock<peerparty_core::sync::Mutex<std::collections::HashSet<peerparty_core::PeerId>>> =
    std::sync::LazyLock::new(Default::default);

/// The channels each side has used with each remote SteamID (client side false, game
/// server side true): Steam ends a session when the last of them is closed.
static USED: std::sync::LazyLock<peerparty_core::sync::Mutex<std::collections::HashMap<(bool, u64), std::collections::HashSet<i32>>>> =
    std::sync::LazyLock::new(Default::default);

/// `(server_ip, server_port)` connections handled locally by `InitiateGameConnection` so
/// `TerminateGameConnection` can finish as a clean no-op without hitting `steam_api`.
static GAME_CONNS: std::sync::LazyLock<peerparty_core::sync::Mutex<std::collections::HashSet<(u32, u16)>>> =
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
    let open = infos.iter().any(|i| i.state == peerparty_core::ChanState::Open);
    let connecting = !open && infos.iter().any(|i| i.state == peerparty_core::ChanState::Pending);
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
    static LAST: std::sync::LazyLock<peerparty_core::sync::Mutex<std::collections::HashMap<(bool, u64), std::time::Instant>>> =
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

/// Wire channel reserved for Steam `i32` P2P channels outside `0..=254`. Packets on this
/// channel carry a 4-byte little-endian `i32` channel prefix before the game payload so
/// arbitrary 32-bit channel numbers never truncate onto `0..=254` or collide with each other.
const EXT_CHANNEL: u8 = 255;
const MAX_EXT_PACKETS: usize = 512;
const MAX_EXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_EXT_CHANNELS: usize = 64;
const MAX_EXT_PEER_PACKETS: usize = 128;
const MAX_EXT_PEER_BYTES: usize = 1024 * 1024;
const MAX_EXT_PEER_CHANNELS: usize = 16;

fn is_direct_channel(c: i32) -> bool {
    (0..EXT_CHANNEL as i32).contains(&c)
}

fn encode_channel_packet(chan: i32, body: &[u8]) -> (u8, std::borrow::Cow<'_, [u8]>) {
    if is_direct_channel(chan) {
        return (chan as u8, std::borrow::Cow::Borrowed(body));
    }
    let mut framed = Vec::with_capacity(4 + body.len());
    framed.extend_from_slice(&chan.to_le_bytes());
    framed.extend_from_slice(body);
    (EXT_CHANNEL, std::borrow::Cow::Owned(framed))
}

fn decode_ext_packet(mut p: peerparty_core::Packet) -> Option<(i32, peerparty_core::Packet)> {
    if p.data.len() < 4 {
        return None;
    }
    let chan = i32::from_le_bytes(p.data[..4].try_into().unwrap());
    // Direct channels ride their own wire channel and are never read from EXT_INBOX.
    if is_direct_channel(chan) {
        return None;
    }
    p.data.drain(..4);
    Some((chan, p))
}

#[derive(Default)]
struct PeerExtUsage {
    packets: usize,
    bytes: usize,
    channels: std::collections::HashMap<(bool, i32), usize>,
}

#[derive(Default)]
struct ExtInbox {
    queues: std::collections::HashMap<(bool, i32), std::collections::VecDeque<peerparty_core::Packet>>,
    peers: std::collections::HashMap<peerparty_core::PeerId, PeerExtUsage>,
    total_packets: usize,
    total_bytes: usize,
}

impl ExtInbox {
    fn account_removed(&mut self, key: (bool, i32), peer: peerparty_core::PeerId, len: usize) {
        self.total_packets = self.total_packets.saturating_sub(1);
        self.total_bytes = self.total_bytes.saturating_sub(len);
        if let Some(usage) = self.peers.get_mut(&peer) {
            usage.packets = usage.packets.saturating_sub(1);
            usage.bytes = usage.bytes.saturating_sub(len);
            if let Some(c) = usage.channels.get_mut(&key) {
                *c = c.saturating_sub(1);
                if *c == 0 {
                    usage.channels.remove(&key);
                }
            }
            if usage.packets == 0 {
                self.peers.remove(&peer);
            }
        }
    }

    fn push(&mut self, server: bool, packet: peerparty_core::Packet) {
        let Some((chan, p)) = decode_ext_packet(packet) else {
            return;
        };
        if self.total_packets >= MAX_EXT_PACKETS
            || self.total_bytes.saturating_add(p.data.len()) > MAX_EXT_BYTES
        {
            return;
        }
        let key = (server, chan);
        if !self.queues.contains_key(&key) && self.queues.len() >= MAX_EXT_CHANNELS {
            return;
        }
        let usage = self.peers.entry(p.peer).or_default();
        if usage.packets >= MAX_EXT_PEER_PACKETS
            || usage.bytes.saturating_add(p.data.len()) > MAX_EXT_PEER_BYTES
            || (!usage.channels.contains_key(&key) && usage.channels.len() >= MAX_EXT_PEER_CHANNELS)
        {
            if usage.packets == 0 {
                self.peers.remove(&p.peer);
            }
            return;
        }
        usage.packets += 1;
        usage.bytes += p.data.len();
        *usage.channels.entry(key).or_default() += 1;
        self.total_packets += 1;
        self.total_bytes += p.data.len();
        self.queues.entry(key).or_default().push_back(p);
    }

    fn drain(&mut self, lan: &Lan, server: bool) {
        let want: fn(&str) -> bool = if server { is_to_server } else { is_steam_p2p };
        while let Some(p) = lan.receive_where(Some(EXT_CHANNEL), want) {
            self.push(server, p);
        }
    }

    fn peek_len(&self, server: bool, chan: i32) -> Option<usize> {
        self.queues.get(&(server, chan))?.front().map(|p| p.data.len())
    }

    fn take(&mut self, server: bool, chan: i32) -> Option<peerparty_core::Packet> {
        let key = (server, chan);
        let p = self.queues.get_mut(&key)?.pop_front()?;
        if self.queues.get(&key).is_some_and(|q| q.is_empty()) {
            self.queues.remove(&key);
        }
        self.account_removed(key, p.peer, p.data.len());
        Some(p)
    }

    fn drop_peer(&mut self, server: bool, peer: peerparty_core::PeerId, socket: Option<&str>) {
        let mut removed = Vec::new();
        self.queues.retain(|&key, q| {
            if key.0 != server {
                return true;
            }
            q.retain(|p| {
                if p.peer == peer && socket.is_none_or(|s| p.socket == s) {
                    removed.push((key, p.peer, p.data.len()));
                    false
                } else {
                    true
                }
            });
            !q.is_empty()
        });
        for (key, peer, len) in removed {
            self.account_removed(key, peer, len);
        }
    }

    fn drop_channel(&mut self, server: bool, peer: peerparty_core::PeerId, socket: Option<&str>, chan: i32) {
        let key = (server, chan);
        let mut removed = Vec::new();
        if let Some(q) = self.queues.get_mut(&key) {
            q.retain(|p| {
                if p.peer == peer && socket.is_none_or(|s| p.socket == s) {
                    removed.push((key, p.peer, p.data.len()));
                    false
                } else {
                    true
                }
            });
            if q.is_empty() {
                self.queues.remove(&key);
            }
        }
        for (key, peer, len) in removed {
            self.account_removed(key, peer, len);
        }
    }
}

static EXT_INBOX: std::sync::LazyLock<peerparty_core::sync::Mutex<ExtInbox>> =
    std::sync::LazyLock::new(Default::default);

fn next_packet_size(lan: &Lan, server: bool, chan: i32) -> Option<usize> {
    if is_direct_channel(chan) {
        let want: fn(&str) -> bool = if server { is_to_server } else { is_steam_p2p };
        return lan.next_packet_size_where(Some(chan as u8), want);
    }
    let mut ext = crate::sys::lock(&EXT_INBOX);
    ext.drain(lan, server);
    ext.peek_len(server, chan)
}

fn take_packet(lan: &Lan, server: bool, chan: i32) -> Option<peerparty_core::Packet> {
    if is_direct_channel(chan) {
        let want: fn(&str) -> bool = if server { is_to_server } else { is_steam_p2p };
        return lan.receive_where(Some(chan as u8), want);
    }
    let mut ext = crate::sys::lock(&EXT_INBOX);
    ext.drain(lan, server);
    ext.take(server, chan)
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
            crate::log::throttled_key(("steam-lan p2p unknown", &remote), 2, |_| {
                log!("steam-lan SendP2PPacket to {remote}, who isn't on the LAN")
            });
            return false;
        };
        if (data.is_null() && len > 0) || len as usize > isize::MAX as usize {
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
        let (wire_chan, wire_body) = encode_channel_packet(chan, &body);
        let r = lan.send(peer, socket, wire_chan, &wire_body, reliable, true, true);
        crate::log_throttled!(4, |n| {
            log!("steam-lan SendP2PPacket n={n} to {remote} {len} bytes ch={chan} -> {r:?}")
        });
        !matches!(r, SendResult::Dropped | SendResult::NoChannel)
    }
}

vmethod! {
    fn is_p2p_packet_available(_this: usize, size: *mut u32, chan: i32) -> bool {
        let Some(n) = lan().and_then(|l| next_packet_size(l, false, chan)) else {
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
        let Some(mut p) = lan().and_then(|l| take_packet(l, false, chan)) else {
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
                let recv_socket = if socket == TO_SERVER { TO_CLIENT } else { SOCKET };
                crate::sys::lock(&EXT_INBOX).drop_peer(false, p, Some(recv_socket));
                lan.close(p, Some(socket));
                if socket == TO_SERVER {
                    crate::sys::lock(&CONTACTED).remove(&p);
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
        let Some((peer, socket)) = route(remote) else {
            return false;
        };
        if !is_direct_channel(chan) {
            let recv_socket = if socket == TO_SERVER { TO_CLIENT } else { SOCKET };
            let mut ext = crate::sys::lock(&EXT_INBOX);
            if let Some(lan) = lan() {
                ext.drain(lan, false);
            }
            ext.drop_channel(false, peer, Some(recv_socket), chan);
        }
        if close_used(false, remote, chan) {
            unsafe { close_session(this, remote) };
        }
        true
    }
}

vmethod! {
    fn gs_close_channel(this: usize, remote: u64, chan: i32) -> bool {
        let Some(peer) = peer_of(remote) else {
            return false;
        };
        if !is_direct_channel(chan) {
            let mut ext = crate::sys::lock(&EXT_INBOX);
            if let Some(lan) = lan() {
                ext.drain(lan, true);
            }
            ext.drop_channel(true, peer, Some(TO_SERVER), chan);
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
        if (data.is_null() && len > 0) || len as usize > isize::MAX as usize {
            return false;
        }
        let body = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(data, len as usize) } };
        used(true, remote, chan);
        let body = crate::steam::lan::ids_out(peer, body);
        let (wire_chan, wire_body) = encode_channel_packet(chan, &body);
        let r = lan.send(peer, TO_CLIENT, wire_chan, &wire_body, kind >= 2, true, true);
        crate::log_throttled!(4, |n| {
            log!("steam-lan game server SendP2PPacket n={n} to {remote} {len} bytes ch={chan} -> {r:?}")
        });
        !matches!(r, SendResult::Dropped | SendResult::NoChannel)
    }
}

vmethod! {
    fn gs_available(_this: usize, size: *mut u32, chan: i32) -> bool {
        let Some(n) = lan().and_then(|l| next_packet_size(l, true, chan)) else {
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
        let Some(mut p) = lan().and_then(|l| take_packet(l, true, chan)) else {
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
                crate::sys::lock(&EXT_INBOX).drop_peer(true, p, Some(TO_SERVER));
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
        ("CancelAuthTicket", cancel_auth_ticket as *const () as usize),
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
        crate::log_throttled!(3, |_| log!("steam-user GetSteamID answers {id}"));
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
    /// Synthetic handles issued when no Steam client answered `GetAuthSessionTicket` /
    /// `GetAuthTicketForWebApi` end locally; real handles go on to `steam_api`.
    fn cancel_auth_ticket(this: usize, ticket: u32) {
        if crate::steam::lan::is_synthetic_auth_ticket(ticket) {
            return;
        }
        call_real!(this, "CancelAuthTicket", fn(u32) -> (), (), ticket);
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
            let recv_socket = if !client_side {
                TO_SERVER
            } else if server_link {
                TO_CLIENT
            } else {
                SOCKET
            };
            crate::sys::lock(&EXT_INBOX).drop_peer(!client_side, *peer, Some(recv_socket));
            let fail = bytes(&ConnectFail { remote, error: P2P_TIMEOUT });
            if client_side {
                crate::steam::inject(P2P_SESSION_CONNECT_FAIL, fail);
            } else {
                crate::steam::inject_server(P2P_SESSION_CONNECT_FAIL, fail);
            }
        }
        Event::PeerLeft(peer) => {
            crate::sys::lock(&CONTACTED).remove(peer);
            let mut ext = crate::sys::lock(&EXT_INBOX);
            ext.drop_peer(false, *peer, None);
            ext.drop_peer(true, *peer, None);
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

    #[test]
    fn p2p_channel_encoding_preserves_32bit_channels_without_colliding() {
        assert_eq!(encode_channel_packet(0, b"hi"), (0, std::borrow::Cow::Borrowed(&b"hi"[..])));
        assert_eq!(encode_channel_packet(254, b"ok"), (254, std::borrow::Cow::Borrowed(&b"ok"[..])));

        for &ch in &[255, 256, -1, 11_525_103, 11_525_359] {
            let (wire_chan, wire_body) = encode_channel_packet(ch, b"payload");
            assert_eq!(wire_chan, EXT_CHANNEL);
            assert_eq!(&wire_body[..4], &ch.to_le_bytes());
            assert_eq!(&wire_body[4..], b"payload");
        }
    }

    #[test]
    fn ext_inbox_demuxes_bounds_and_drops_cleanly() {
        let p1 = peerparty_core::PeerId([1u8; 16]);
        let p2 = peerparty_core::PeerId([2u8; 16]);
        let mk = |peer, chan: i32, data: &[u8]| {
            let (_, framed) = encode_channel_packet(chan, data);
            peerparty_core::Packet {
                peer,
                socket: SOCKET.to_string(),
                channel: EXT_CHANNEL,
                ordered: true,
                data: framed.into_owned(),
            }
        };

        let mut inbox = ExtInbox::default();
        // Two channels sharing low byte 0xEF stay separate, and channel 256 stays off channel 0.
        inbox.push(false, mk(p1, 11_525_103, b"aaa"));
        inbox.push(false, mk(p2, 11_525_359, b"bbbb"));
        inbox.push(false, mk(p1, 256, b"cc"));
        // Malformed (< 4 bytes) is dropped silently.
        inbox.push(
            false,
            peerparty_core::Packet {
                peer: p1,
                socket: SOCKET.to_string(),
                channel: EXT_CHANNEL,
                ordered: true,
                data: vec![1, 2, 3],
            },
        );

        assert_eq!(inbox.peek_len(false, 11_525_103), Some(3));
        assert_eq!(inbox.peek_len(false, 11_525_359), Some(4));
        assert_eq!(inbox.peek_len(false, 256), Some(2));
        assert_eq!(inbox.peek_len(true, 11_525_103), None);

        let got = inbox.take(false, 11_525_359).unwrap();
        assert_eq!(got.peer, p2);
        assert_eq!(got.data, b"bbbb");
        assert_eq!(inbox.peek_len(false, 11_525_359), None);

        // Direct channel numbers smuggled onto EXT_CHANNEL are rejected.
        let mut smuggled = Vec::from(0i32.to_le_bytes());
        smuggled.extend_from_slice(b"bad");
        inbox.push(
            false,
            peerparty_core::Packet {
                peer: p1,
                socket: SOCKET.to_string(),
                channel: EXT_CHANNEL,
                ordered: true,
                data: smuggled,
            },
        );
        assert_eq!(inbox.peek_len(false, 0), None);

        // Socket-scoped drop_peer / drop_channel keep SOCKET and TO_CLIENT isolated for the same peer.
        let (_, framed_gc) = encode_channel_packet(256, b"gs-reply");
        inbox.push(
            false,
            peerparty_core::Packet {
                peer: p1,
                socket: TO_CLIENT.to_string(),
                channel: EXT_CHANNEL,
                ordered: true,
                data: framed_gc.into_owned(),
            },
        );
        inbox.drop_channel(false, p1, Some(SOCKET), 256);
        assert_eq!(inbox.peek_len(false, 256), Some(8));
        inbox.drop_peer(false, p1, Some(SOCKET));
        assert_eq!(inbox.peek_len(false, 11_525_103), None);
        assert_eq!(inbox.peek_len(false, 256), Some(8));
        inbox.drop_peer(false, p1, Some(TO_CLIENT));
        assert_eq!(inbox.peek_len(false, 256), None);
        assert_eq!(inbox.total_packets, 0);
        assert_eq!(inbox.total_bytes, 0);
        assert!(inbox.peers.is_empty());

        // Per-peer channel and packet caps prevent one peer from starving another.
        for ch in 1000..(1000 + MAX_EXT_PEER_CHANNELS as i32 + 10) {
            inbox.push(false, mk(p1, ch, b"x"));
        }
        assert_eq!(inbox.peers.get(&p1).unwrap().channels.len(), MAX_EXT_PEER_CHANNELS);
        assert_eq!(inbox.total_packets, MAX_EXT_PEER_CHANNELS);
        inbox.push(false, mk(p2, 9999, b"friend"));
        assert_eq!(inbox.peek_len(false, 9999), Some(6));

        for _ in 0..(MAX_EXT_PEER_PACKETS + 20) {
            inbox.push(false, mk(p1, 1000, b"y"));
        }
        assert_eq!(inbox.peers.get(&p1).unwrap().packets, MAX_EXT_PEER_PACKETS);
        inbox.push(false, mk(p2, 9998, b"still-fits"));
        assert_eq!(inbox.peek_len(false, 9998), Some(10));
    }

    #[test]
    fn cancel_auth_ticket_slot_resolves() {
        for v in 15..=23 {
            let iface = format!("SteamUser{v:03}");
            assert!(
                crate::steam::obj::slot(&iface, "CancelAuthTicket").is_some(),
                "{iface} CancelAuthTicket slot"
            );
        }
        assert!(crate::steam::lan::is_synthetic_auth_ticket(0x5050_0001));
        assert!(crate::steam::lan::is_synthetic_auth_ticket(0x5050_0002));
        assert!(!crate::steam::lan::is_synthetic_auth_ticket(0xfa0));
    }

    #[test]
    fn peer_left_clears_contacted_state() {
        let key = peerparty_core::identity_key::IdentityKey::generate();
        let peer = peerparty_core::PeerId::of_key(&key.public());
        crate::sys::lock(&CONTACTED).insert(peer);
        on_event(&Event::PeerLeft(peer));
        assert!(!crate::sys::lock(&CONTACTED).contains(&peer));
    }
}
