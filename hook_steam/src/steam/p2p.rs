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
use crate::steam::obj::{call_real, vtable_group};
use crate::sys::vtable::vmethod;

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

struct P2pState {
    /// Game server hosts this client has sent to: their replies need no accepting, as on
    /// Steam, where the session the client opened carries both ways.
    contacted: std::sync::LazyLock<
        peerparty_core::sync::traced::Mutex<std::collections::HashSet<peerparty_core::PeerId>>,
    >,
    /// The channels each side has used with each remote SteamID (client side false, game
    /// server side true): Steam ends a session when the last of them is closed.
    used: std::sync::LazyLock<
        peerparty_core::sync::traced::Mutex<
            std::collections::HashMap<(bool, u64), std::collections::HashSet<i32>>,
        >,
    >,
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
}

impl P2pState {
    const fn new() -> Self {
        Self {
            contacted: std::sync::LazyLock::new(init_contacted),
            used: std::sync::LazyLock::new(init_used),
            game_conns: std::sync::LazyLock::new(init_game_conns),
            last_failure: std::sync::LazyLock::new(init_last_failure),
            ext_inbox: std::sync::LazyLock::new(init_ext_inbox),
        }
    }

    #[cfg(test)]
    #[allow(dead_code, reason = "test-only reset helper")]
    fn reset(&self) {
        crate::steam::lock_sdk(&self.contacted, "steam.p2p.contacted").clear();
        crate::steam::lock_sdk(&self.used, "steam.p2p.used").clear();
        crate::steam::lock_sdk(&self.game_conns, "steam.p2p.game_conns").clear();
        crate::steam::lock_sdk(&self.last_failure, "steam.p2p.last_failure").clear();
        *crate::steam::lock_sdk(&self.ext_inbox, "steam.p2p.ext_inbox") = ExtInbox::default();
    }
}

static STATE: P2pState = P2pState::new();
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
    let claimed_id = u64::from_le_bytes(std::array::from_fn(|i| blob[4 + i]));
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
    if v4.is_loopback()
        || peerparty_core::fwd::is_vlan_ip(v4)
        || peerparty_core::fwd::is_stand_in(v4)
    {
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
    crate::steam::lock_sdk(&STATE.used, "steam.p2p.used")
        .entry((server, remote))
        .or_default()
        .insert(chan);
}

/// Closes one channel; true when it was the last one with that remote.
fn close_used(server: bool, remote: u64, chan: i32) -> bool {
    let mut m = crate::steam::lock_sdk(&STATE.used, "steam.p2p.used");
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

/// Steam's P2PSessionState_t for a session, or None when there is none (not asked
/// for, or only asked for by the peer and not yet accepted).
fn session_state(lan: &Lan, server: bool, remote: u64) -> Option<SessionState> {
    let (peer, sockets) = session_sockets(server, remote)?;
    let infos: Vec<peerparty_core::ChanInfo> = sockets
        .iter()
        .filter_map(|s| lan.channel_info(peer, s))
        .collect();
    let open = infos
        .iter()
        .any(|i| i.state == peerparty_core::ChanState::Open);
    let connecting = !open
        && infos.iter().any(|i| {
            i.state == peerparty_core::ChanState::Pending
                || (peer == lan.me() && i.state == peerparty_core::ChanState::Requested)
        });
    if !open && !connecting {
        return None;
    }
    let ip = match lan.peer_ip(peer) {
        Some(std::net::IpAddr::V4(v4)) if open => u32::from(v4),
        _ if open && peer == lan.me() => u32::from(std::net::Ipv4Addr::LOCALHOST),
        _ => 0,
    };
    Some(SessionState {
        active: open as u8,
        connecting: connecting as u8,
        error: 0,
        relay: 0,
        bytes_queued: infos
            .iter()
            .map(|i| i.held_bytes)
            .sum::<usize>()
            .min(i32::MAX as usize) as i32,
        packets_queued: infos
            .iter()
            .map(|i| i.held_packets)
            .sum::<usize>()
            .min(i32::MAX as usize) as i32,
        ip,
        port: 0,
    })
}

/// Whether a lost session is news: not reported for the same side and SteamID in the
/// last two seconds.
fn first_failure(server: bool, remote: u64) -> bool {
    let mut m = crate::steam::lock_sdk(&STATE.last_failure, "steam.p2p.last_failure");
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
    let chan = i32::from_le_bytes([p.data[0], p.data[1], p.data[2], p.data[3]]);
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
    queues:
        std::collections::HashMap<(bool, i32), std::collections::VecDeque<peerparty_core::Packet>>,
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
        self.queues
            .get(&(server, chan))?
            .front()
            .map(|p| p.data.len())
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
                if p.peer == peer && socket.is_none_or(|s| p.socket.as_ref() == s) {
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

    fn drop_channel(
        &mut self,
        server: bool,
        peer: peerparty_core::PeerId,
        socket: Option<&str>,
        chan: i32,
    ) {
        let key = (server, chan);
        let mut removed = Vec::new();
        if let Some(q) = self.queues.get_mut(&key) {
            q.retain(|p| {
                if p.peer == peer && socket.is_none_or(|s| p.socket.as_ref() == s) {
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

fn next_packet_size(lan: &Lan, server: bool, chan: i32) -> Option<usize> {
    if is_direct_channel(chan) {
        let want: fn(&str) -> bool = if server { is_to_server } else { is_steam_p2p };
        return lan.next_packet_size_where(Some(chan as u8), want);
    }
    let mut ext = crate::steam::lock_sdk(&STATE.ext_inbox, "steam.p2p.ext_inbox");
    ext.drain(lan, server);
    ext.peek_len(server, chan)
}

fn take_packet(lan: &Lan, server: bool, chan: i32) -> Option<peerparty_core::Packet> {
    if is_direct_channel(chan) {
        let want: fn(&str) -> bool = if server { is_to_server } else { is_steam_p2p };
        return lan.receive_where(Some(chan as u8), want);
    }
    let mut ext = crate::steam::lock_sdk(&STATE.ext_inbox, "steam.p2p.ext_inbox");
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
                log!("steam-lan SendP2PPacket to {remote}, who isn't on the LAN")
            });
        }
        return false;
    };
    let Some(body) = (unsafe { crate::sys::ffi::bounded_bytes(data, len as usize, MAX_EXT_BYTES) })
    else {
        return false;
    };
    // EP2PSend: 0 unreliable, 1 unreliable no delay, 2 reliable, 3 reliable buffered.
    let reliable = kind >= 2;
    if !SERVER && socket == TO_SERVER {
        crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted").insert(peer);
    }
    used(SERVER, remote, chan);
    let body = crate::steam::lan::ids_out(peer, body);
    let (wire_chan, wire_body) = encode_channel_packet(chan, &body);
    let r = lan.send(peer, socket, wire_chan, &wire_body, reliable, true, true);
    crate::log_throttled!(4, |n| {
        if SERVER {
            log!(
                "steam-lan game server SendP2PPacket n={n} to {remote} {len} bytes ch={chan} -> {r:?}"
            )
        } else {
            log!("steam-lan SendP2PPacket n={n} to {remote} {len} bytes ch={chan} -> {r:?}")
        }
    });
    !matches!(r, SendResult::Dropped | SendResult::NoChannel)
}

fn p2p_available<const SERVER: bool>(size: *mut u32, chan: i32) -> bool {
    let Some(n) = lan().and_then(|l| next_packet_size(l, SERVER, chan)) else {
        return false;
    };
    if !size.is_null() {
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
    let Some(mut p) = lan().and_then(|l| take_packet(l, SERVER, chan)) else {
        return false;
    };
    crate::steam::lan::ids_in(p.peer, &mut p.data);
    let from = if SERVER { steam_id(p.peer) } else { sender(&p) };
    used(SERVER, from, chan);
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

// ---- ISteamUser ----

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
        /// PeerParty's own ticket for a game whose Demonware it answers (steamlan.rs).
        "RequestEncryptedAppTicket" fn request_encrypted_app_ticket(this: usize, data: *const u8, len: i32) -> u64 {
            match unsafe { crate::steam::lan::encrypted_ticket_requested(data, len) } {
                Some(call) => call,
                None => call_real!(this, "RequestEncryptedAppTicket", fn(*const u8, i32) -> u64, 0, data, len),
            }
        }
        "GetEncryptedAppTicket" fn get_encrypted_app_ticket(this: usize, ticket: *mut u8, max: i32, len: *mut u32) -> bool {
            match unsafe { crate::steam::lan::encrypted_ticket(ticket, max, len) } {
                Some(ok) => ok,
                None => call_real!(this, "GetEncryptedAppTicket", fn(*mut u8, i32, *mut u32) -> bool, false, ticket, max, len),
            }
        }
        /// Returns a CSteamID: through the hidden pointer MSVC passes after `this`.
        "GetSteamID" fn get_steam_id(this: usize, ret: *mut u64) -> *mut u64 {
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
            unsafe { crate::steam::lan::ensure_ticket_bytes(h, ticket, max, len) };
            crate::steam::lan::auth_ticket_issued(h)
        }
        /// The shape before SteamUser022 (SDK 1.57), with no identity for the ticket: its
        /// tickets need PeerParty's proof just the same, or the host refuses them.
        "GetAuthSessionTicket~3" fn get_auth_session_ticket_3(this: usize, ticket: *mut u8, max: i32, len: *mut u32) -> u32 {
            let h = call_real!(this, "GetAuthSessionTicket~3", fn(*mut u8, i32, *mut u32) -> u32, 0, ticket, max, len);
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

// ---- LAN events -> Steam callbacks ----

pub fn on_event(ev: &Event) {
    match ev {
        Event::ChanRequest { peer, socket }
            if socket == TO_CLIENT
                && crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted")
                    .contains(peer) =>
        {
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
            let client_side = !server_link
                || crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted").contains(peer);
            let remote = if server_link && client_side {
                crate::steam::gs::server_id_of(*peer).unwrap_or_else(|| steam_id(*peer))
            } else {
                steam_id(*peer)
            };
            // Both of a game server link's sockets close together: one callback.
            if !first_failure(!client_side, remote) {
                return;
            }
            crate::steam::lock_sdk(&STATE.used, "steam.p2p.used").remove(&(!client_side, remote));
            let recv_socket = if !client_side {
                TO_SERVER
            } else if server_link {
                TO_CLIENT
            } else {
                SOCKET
            };
            crate::steam::lock_sdk(&STATE.ext_inbox, "steam.p2p.ext_inbox").drop_peer(
                !client_side,
                *peer,
                Some(recv_socket),
            );
            let fail = bytes(&ConnectFail {
                remote,
                error: P2P_TIMEOUT,
            });
            if client_side {
                crate::steam::inject(P2P_SESSION_CONNECT_FAIL, fail);
            } else {
                crate::steam::inject_server(P2P_SESSION_CONNECT_FAIL, fail);
            }
        }
        Event::PeerLeft(peer) => {
            crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted").remove(peer);
            let mut ids = crate::steam::lan::known_steam_ids(*peer);
            ids.extend(crate::steam::gs::server_ids_of(*peer));
            {
                let mut used = crate::steam::lock_sdk(&STATE.used, "steam.p2p.used");
                for id in &ids {
                    used.remove(&(false, *id));
                    used.remove(&(true, *id));
                }
            }
            {
                let mut fail =
                    crate::steam::lock_sdk(&STATE.last_failure, "steam.p2p.last_failure");
                for id in &ids {
                    fail.remove(&(false, *id));
                    fail.remove(&(true, *id));
                }
            }
            let mut ext = crate::steam::lock_sdk(&STATE.ext_inbox, "steam.p2p.ext_inbox");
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
        assert_eq!(size_of::<ConnectFail>(), 9);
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
        assert_eq!(
            verify_game_conn_blob(&buf[..n as usize]),
            GameConnBlob::Valid(peer)
        );
        // Trailing padding (fixed-size buffer) still verifies cleanly.
        assert_eq!(verify_game_conn_blob(&buf), GameConnBlob::Valid(peer));

        // Tampered signature is rejected as Invalid (never NotOurs).
        let mut bad_sig = buf;
        bad_sig[GAME_CONN_LEN - 1] ^= 0xFF;
        assert_eq!(
            verify_game_conn_blob(&bad_sig[..n as usize]),
            GameConnBlob::Invalid
        );

        // Truncated PPGC blob is rejected as Invalid.
        assert_eq!(verify_game_conn_blob(&buf[..20]), GameConnBlob::Invalid);

        // Zero SteamID is rejected.
        assert_eq!(
            write_game_conn_blob(buf.as_mut_ptr(), buf.len() as i32, 0, &proof),
            0
        );
        // Buffer smaller than GAME_CONN_LEN writes nothing.
        assert_eq!(
            write_game_conn_blob(buf.as_mut_ptr(), (GAME_CONN_LEN - 1) as i32, id, &proof),
            0
        );
        // Non-PeerParty blob falls through cleanly as NotOurs.
        assert_eq!(
            verify_game_conn_blob(b"real-steam-blob"),
            GameConnBlob::NotOurs
        );
        assert_eq!(verify_game_conn_blob(&[]), GameConnBlob::NotOurs);
    }

    #[test]
    fn p2p_channel_encoding_preserves_32bit_channels_without_colliding() {
        assert_eq!(
            encode_channel_packet(0, b"hi"),
            (0, std::borrow::Cow::Borrowed(&b"hi"[..]))
        );
        assert_eq!(
            encode_channel_packet(254, b"ok"),
            (254, std::borrow::Cow::Borrowed(&b"ok"[..]))
        );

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
                socket: SOCKET.into(),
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
                socket: SOCKET.into(),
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
                socket: SOCKET.into(),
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
                socket: TO_CLIENT.into(),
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
        assert_eq!(
            inbox.peers.get(&p1).unwrap().channels.len(),
            MAX_EXT_PEER_CHANNELS
        );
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
    fn peer_left_clears_contacted_and_used_state() {
        let key = peerparty_core::identity_key::IdentityKey::generate();
        let peer = peerparty_core::PeerId::of_key(&key.public());
        let remote = steam_id(peer);
        let remembered_real = 0x0110_0001_0000_1234u64;
        crate::steam::lan::note_steam_id(remembered_real, peer);
        let [server_id, anon_server_id] = crate::steam::gs::server_ids_of(peer);
        let all_ids = [remote, remembered_real, server_id, anon_server_id];

        crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted").insert(peer);
        {
            let mut used = crate::steam::lock_sdk(&STATE.used, "steam.p2p.used");
            for id in all_ids {
                used.insert((false, id), std::collections::HashSet::from([0]));
                used.insert((true, id), std::collections::HashSet::from([1]));
            }
        }
        {
            let mut fail = crate::steam::lock_sdk(&STATE.last_failure, "steam.p2p.last_failure");
            for id in all_ids {
                fail.insert((false, id), std::time::Instant::now());
                fail.insert((true, id), std::time::Instant::now());
            }
        }

        on_event(&Event::PeerLeft(peer));

        assert!(!crate::steam::lock_sdk(&STATE.contacted, "steam.p2p.contacted").contains(&peer));
        for id in all_ids {
            assert!(
                !crate::steam::lock_sdk(&STATE.used, "steam.p2p.used").contains_key(&(false, id))
            );
            assert!(
                !crate::steam::lock_sdk(&STATE.used, "steam.p2p.used").contains_key(&(true, id))
            );
            assert!(
                !crate::steam::lock_sdk(&STATE.last_failure, "steam.p2p.last_failure")
                    .contains_key(&(false, id))
            );
            assert!(
                !crate::steam::lock_sdk(&STATE.last_failure, "steam.p2p.last_failure")
                    .contains_key(&(true, id))
            );
        }
    }

    #[test]
    fn get_steam_id_tolerates_null_out_pointer() {
        assert!(unsafe { get_steam_id(0, std::ptr::null_mut()) }.is_null());
    }

    #[test]
    fn connect_fail_matches_steamworks_abi() {
        assert_eq!(size_of::<ConnectFail>(), 9);
        assert_eq!(align_of::<ConnectFail>(), 1);
        assert_eq!(std::mem::offset_of!(ConnectFail, remote), 0);
        assert_eq!(std::mem::offset_of!(ConnectFail, error), 8);
        let msg = ConnectFail {
            remote: 0x0110_0001_1234_5678,
            error: P2P_TIMEOUT,
        };
        let raw = bytes(&msg);
        assert_eq!(raw.len(), 9);
        assert_eq!(&raw[..8], &0x0110_0001_1234_5678u64.to_le_bytes());
        assert_eq!(raw[8], P2P_TIMEOUT);
    }

    #[test]
    fn get_steam_id_handles_unaligned_csteamid_sret_pointer() {
        let mut buf = [0xAAu8; 16];
        let unaligned = unsafe { buf.as_mut_ptr().add(1) }.cast::<u64>();
        let ret = unsafe { get_steam_id(0, unaligned) };
        assert_eq!(ret, unaligned);
        assert_eq!(buf[0], 0xAA);
        assert_eq!(buf[9], 0xAA);
    }
}
