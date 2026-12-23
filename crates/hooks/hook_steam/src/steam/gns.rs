//! Steam's newer networking on the LAN: ISteamNetworkingSockets (connections to a
//! player's virtual port or to an IP:port, listen sockets, poll groups, socket pairs),
//! ISteamNetworkingMessages (connectionless messages by SteamID and channel) and the
//! relay / ping parts of ISteamNetworkingUtils, following Valve's Steamworks
//! documentation and headers for what each call returns and which callbacks follow.
//!
//! A connection is one LAN channel: socket `"steam:gns:p2p:<virtual port>:<nonce>"` or
//! `"steam:gns:ip:<port>:<nonce>"`, data on channels 0..=254 by GNS lane (reliable or not,
//! as sent) and a close reason on channel 255. Connecting asks for the channel; the other side sees a
//! Connecting connection on its listen socket until the game accepts it. IP listen
//! sockets are announced in our LAN presence, so `ConnectByIPAddress` finds the LAN
//! player listening on that port (preferring the one at that IP). Messages use socket
//! "steam:msg" with the game's channel number.
//!
//! Status changes reach the game the way it asked: a function set through
//! `k_ESteamNetworkingConfig_Callback_ConnectionStatusChanged` (globally, on the listen
//! socket or on the connection), called from the game's Steam dispatch or
//! `RunCallbacks`, else Steam's `SteamNetConnectionStatusChangedCallback_t`. The relay
//! network and authentication always report available.

pub(super) use peerparty_core::sync::traced::Mutex;
pub(super) use std::collections::{HashMap, HashSet, VecDeque};
pub(super) use std::ffi::c_char;
pub(super) use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
pub(super) use std::sync::{LazyLock, OnceLock};
pub(super) use std::time::Instant;

pub(super) use peerparty_core::{CloseReason, Event, Lan, PeerId};

pub(super) use crate::log;
pub(super) use crate::net;
pub(super) use crate::steam::lan::{
    bytes, cached_my_steam_id, my_steam_id, peer_of, steam_id, steam_id_cached,
};
pub(super) use crate::steam::obj::{call_real, vtable_group};

pub(super) const PREFIX: &str = "steam:gns:";
pub(super) const MSG_SOCKET: &str = "steam:msg";
/// Data messages map GNS lane `0..=254` onto LAN channel `0..=254`; channel 255 carries
/// close reasons (`CONTROL`).
pub(super) const CONTROL: u8 = 255;
pub(super) const MAX_LANES: u16 = CONTROL as u16;
pub(super) const KEY_IP_PORTS: &str = "peerparty:gns:ip";
/// The ones of those a game server listens on (also in KEY_IP_PORTS, for older peers):
/// a connection to one is to the game server's SteamID, not the player's.
pub(super) const KEY_GS_IP_PORTS: &str = "peerparty:gns:gsip";

pub(super) const STATUS_CHANGED: i32 = 1221;
pub(super) const AUTH_STATUS: i32 = 1222;
pub(super) const SESSION_REQUEST: i32 = 1251;
pub(super) const SESSION_FAILED: i32 = 1252;
pub(super) const RELAY_STATUS: i32 = 1281;

// ESteamNetworkingConfigValue
pub(super) const CONFIG_USER_DATA: i32 = 40;
pub(super) const CB_STATUS: i32 = 201;
pub(super) const CB_AUTH: i32 = 202;
pub(super) const CB_RELAY: i32 = 203;
pub(super) const CB_SESSION_REQUEST: i32 = 204;
pub(super) const CB_SESSION_FAILED: i32 = 205;
pub(super) const CONFIG_INT32: i32 = 1;
pub(super) const CONFIG_INT64: i32 = 2;
pub(super) const CONFIG_PTR: i32 = 5;
pub(super) const SCOPE_GLOBAL: i32 = 1;
pub(super) const SCOPE_LISTEN: i32 = 3;
pub(super) const SCOPE_CONNECTION: i32 = 4;

// ESteamNetworkingConnectionState
pub(super) const NONE: i32 = 0;
pub(super) const CONNECTING: i32 = 1;
pub(super) const CONNECTED: i32 = 3;
pub(super) const CLOSED_BY_PEER: i32 = 4;
pub(super) const PROBLEM: i32 = 5;

// EResult
pub(super) const OK: i32 = 1;
pub(super) const NO_CONNECTION: i32 = 3;
pub(super) const INVALID_PARAM: i32 = 8;
pub(super) const INVALID_STATE: i32 = 11;
pub(super) const LIMIT_EXCEEDED: i32 = 25;

pub(super) const AVAILABLE: i32 = 100;
pub(super) const SEND_RELIABLE: i32 = 8;
pub(super) const MAX_MESSAGE: u32 = 512 * 1024;
pub(super) const END_APP_GENERIC: i32 = 1000;
pub(super) const END_REMOTE_TIMEOUT: i32 = 4001;
pub(super) const END_NO_CONNECTION: i32 = 5010;
pub(super) const IDENTITY_STEAMID: i32 = 16;

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct Identity {
    kind: i32,
    size: i32,
    data: [u8; 128],
}

#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct IpAddr {
    ipv6: [u8; 16],
    port: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ConnInfo {
    identity: Identity,
    user_data: i64,
    listen: u32,
    addr: IpAddr,
    pad: u16,
    pop_remote: u32,
    pop_relay: u32,
    state: i32,
    end_reason: i32,
    end_debug: [u8; 128],
    description: [u8; 128],
    flags: i32,
    reserved: [u32; 63],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct StatusChanged {
    conn: u32,
    info: ConnInfo,
    old: i32,
}

#[repr(C)]
pub struct RealTimeStatus {
    state: i32,
    ping: i32,
    quality_local: f32,
    quality_remote: f32,
    out_packets: f32,
    out_bytes: f32,
    in_packets: f32,
    in_bytes: f32,
    send_rate: i32,
    pending_unreliable: i32,
    pending_reliable: i32,
    sent_unacked: i32,
    queue_time: i64,
    max_jitter: i32,
    reserved: [u32; 15],
}

/// Steam's SteamNetworkingMessage_t.
#[repr(C)]
pub struct Message {
    data: *mut u8,
    size: i32,
    conn: u32,
    identity: Identity,
    conn_user_data: i64,
    time: i64,
    number: i64,
    free_data: Option<unsafe extern "C" fn(*mut Message)>,
    release: Option<unsafe extern "C" fn(*mut Message)>,
    channel: i32,
    flags: i32,
    user_data: i64,
    lane: u16,
    pad: u16,
}

/// SteamNetworkingConfigValue_t. The value is a union with an int64 in it, so it's 8
/// bytes on x86 too; a pointer sits in its low half.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct ConfigValue {
    value: i32,
    kind: i32,
    data: u64,
}

pub(super) struct Conn {
    peer: Option<PeerId>,
    socket: String,
    listen: u32,
    state: i32,
    end_reason: i32,
    end_debug: String,
    user_data: i64,
    name: String,
    group: u32,
    status_cb: usize,
    sent: i64,
    received: i64,
    addr: IpAddr,
    /// The other end of a socket pair, and what it sent us: `(payload, lane, send_flags)`.
    pair: Option<u32>,
    local: VecDeque<(Vec<u8>, u16, i32)>,
    /// Number of configured lanes (`ConfigureConnectionLanes`; default 1, max `MAX_LANES`).
    lanes: u16,
    /// Made through a game server's interface: its status changes go to the game
    /// server's dispatch, and it is the game server's SteamID at our end.
    server: bool,
    /// The SteamID at the other end when that is not the LAN player's own (a game
    /// server they host), else 0.
    remote_id: u64,
    /// A connection made before anyone was found there, and when it gives up.
    waiting: Option<(Wait, Instant)>,
}

/// Who a connection made too early waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wait {
    /// ConnectByIPAddress: someone listening on the port (at the IP, if one was given).
    Ip(Option<std::net::Ipv4Addr>, u16),
    /// ConnectP2P: a SteamID whose player (or game server) isn't known yet.
    Steam(u64),
}

pub(super) struct Listen {
    p2p_port: Option<i32>,
    ip_port: Option<u16>,
    status_cb: usize,
    user_data: Option<i64>,
    /// A game server's: what connects to it is the game server's too.
    server: bool,
}

#[derive(Default)]
pub(super) struct State {
    conns: HashMap<u32, Conn>,
    listens: HashMap<u32, Listen>,
    groups: HashSet<u32>,
    next: u32,
    /// Callback functions set globally (ESteamNetworkingConfigValue -> function).
    global: HashMap<i32, usize>,
    /// Global default `ConnectionUserData` (overrides `-1` for new connections).
    default_user_data: Option<i64>,
    /// Status changes waiting for the game's dispatch.
    /// (callback, change, for the game server's dispatch)
    pending: VecDeque<(usize, StatusChanged, bool)>,
    /// Messages sessions the game has heard about, by peer.
    sessions: HashSet<PeerId>,
}

pub(super) fn init_gns_state() -> Mutex<State> {
    Mutex::new("steam.gns.s", State::default())
}

pub(super) const PENDING_AUTH_CLIENT: u8 = 1 << 0;
pub(super) const PENDING_AUTH_SERVER: u8 = 1 << 1;
pub(super) const PENDING_RELAY_CLIENT: u8 = 1 << 2;
pub(super) const PENDING_RELAY_SERVER: u8 = 1 << 3;

/// Consolidated runtime state for `ISteamNetworkingSockets` / `ISteamNetworkingMessages`.
///
/// # Lock ordering
/// `inner` (`steam.gns.s`) is the sole mutex in this module; never hold it across Steam
/// callback dispatch (`crate::steam::inject`) or LAN receive loops. `announced`,
/// `server_used`, `server_announced`, `pending_ready`, and `start` are lock-free.
pub(super) struct GnsState {
    inner: LazyLock<Mutex<State>>,
    announced: AtomicBool,
    /// A game server's sockets interface is in use; `server_announced` once it has been told
    /// the relay network and authentication are ready.
    server_used: AtomicBool,
    server_announced: AtomicBool,
    /// Explicit `InitAuthentication` / `InitRelayNetworkAccess` (`GetRelayNetworkStatus(null)`)
    /// requests queued for the next `tick()`, avoiding synchronous reentrancy into game callbacks.
    pending_ready: AtomicU8,
    start: OnceLock<Instant>,
}

impl GnsState {
    const fn new() -> Self {
        Self {
            inner: LazyLock::new(init_gns_state),
            announced: AtomicBool::new(false),
            server_used: AtomicBool::new(false),
            server_announced: AtomicBool::new(false),
            pending_ready: AtomicU8::new(0),
            start: OnceLock::new(),
        }
    }
}

pub(super) static STATE: GnsState = GnsState::new();

/// Our own SteamID on a connection: the game server's for a game server's (once it
/// has logged on), else the player's.
pub(super) fn local_id(server: bool) -> u64 {
    let id = if server {
        crate::steam::gs::my_server_id()
    } else {
        0
    };
    if id != 0 { id } else { cached_my_steam_id() }
}

/// The SteamID at the other end of a connection.
pub(super) fn remote_of(c: &Conn) -> u64 {
    match c.peer {
        _ if c.remote_id != 0 => c.remote_id,
        Some(p) => steam_id_cached(p),
        None => local_id(c.server),
    }
}

/// Whether `this` is a game server's interface (and if so, note one is in use).
pub(super) fn server_side(this: usize) -> bool {
    let server = crate::steam::obj::is_server(this);
    if server {
        STATE.server_used.store(true, Ordering::Relaxed);
    }
    server
}

pub(super) fn lan() -> Option<&'static Lan> {
    net::lan()
}

/// A connection, listen socket or poll group handle: 0x5050xxxx, skipping any still in
/// use when the 16-bit counter wraps.
pub(super) fn new_handle(s: &mut State) -> u32 {
    loop {
        s.next = s.next.wrapping_add(1);
        let h = 0x5050_0000 | (s.next & 0xffff);
        if !s.conns.contains_key(&h) && !s.listens.contains_key(&h) && !s.groups.contains(&h) {
            return h;
        }
    }
}

pub(super) fn now_us() -> i64 {
    STATE.start.get_or_init(Instant::now).elapsed().as_micros() as i64 + 1_000_000
}

pub(super) fn steam_identity(id: u64) -> Identity {
    let mut data = [0u8; 128];
    data[..8].copy_from_slice(&id.to_le_bytes());
    Identity {
        kind: IDENTITY_STEAMID,
        size: 8,
        data,
    }
}

/// # Safety
/// If `p` is non-null, it must point to a valid, readable `Identity` for the duration of the call.
pub(super) unsafe fn identity_steam_id(p: *const Identity) -> Option<u64> {
    if p.is_null() {
        return None;
    }
    // SAFETY: `p` is non-null and the caller guarantees it points to a readable `Identity`.
    let i = unsafe { std::ptr::read_unaligned(p) };
    (i.kind == IDENTITY_STEAMID).then(|| u64::from_le_bytes(std::array::from_fn(|k| i.data[k])))
}

/// # Safety
/// If `p` is non-null, it must point to a valid, readable `Identity` for the duration of the call.
pub(super) unsafe fn peer_of_identity(p: *const Identity) -> Option<PeerId> {
    // SAFETY: Caller guarantees `p`, if non-null, points to a valid `Identity`.
    peer_of(unsafe { identity_steam_id(p) }?)
}

pub(super) fn ip_addr(ip: Option<std::net::IpAddr>, port: u16) -> IpAddr {
    let mut a = IpAddr {
        port,
        ..Default::default()
    };
    match ip {
        Some(std::net::IpAddr::V4(v4)) => {
            a.ipv6[10] = 0xff;
            a.ipv6[11] = 0xff;
            a.ipv6[12..].copy_from_slice(&v4.octets());
        }
        Some(std::net::IpAddr::V6(v6)) => a.ipv6 = v6.octets(),
        None => {}
    }
    a
}

pub(super) fn ipv4_of(a: &IpAddr) -> Option<std::net::Ipv4Addr> {
    let b = a.ipv6;
    (b[..10].iter().all(|x| *x == 0) && b[10] == 0xff && b[11] == 0xff)
        .then(|| std::net::Ipv4Addr::new(b[12], b[13], b[14], b[15]))
}

pub(super) fn text_into(dst: &mut [u8], s: &str) {
    crate::sys::ffi::copy_cstr_slice(dst, s);
}

#[derive(Clone, Copy, Default)]
pub(super) struct CreateOpts {
    status_cb: usize,
    user_data: Option<i64>,
}

/// Extracts connection/listen creation options from a `pOptions` array.
///
/// # Safety
/// If `n > 0` and `opts` is non-null, `opts` must point to at least `n` readable `ConfigValue` entries.
pub(super) unsafe fn read_create_opts(n: i32, opts: *const ConfigValue) -> CreateOpts {
    let Ok(count) = usize::try_from(n) else {
        return CreateOpts::default();
    };
    // SAFETY: Caller guarantees `opts`, if non-null, has `count` readable entries; `read_unaligned_vec` bounds the length.
    let Some(opts) = (unsafe { crate::sys::ffi::read_unaligned_vec(opts, count, 1024) }) else {
        return CreateOpts::default();
    };
    let mut out = CreateOpts::default();
    for o in &opts {
        if o.value == CB_STATUS && o.kind == CONFIG_PTR {
            out.status_cb = o.data as usize;
        } else if o.value == CONFIG_USER_DATA {
            if o.kind == CONFIG_INT64 {
                out.user_data = Some(o.data as i64);
            } else if o.kind == CONFIG_INT32 {
                out.user_data = Some(i64::from(o.data as i32));
            }
        }
    }
    out
}

pub(super) fn info_of(c: &Conn) -> ConnInfo {
    let remote = remote_of(c);
    let mut info = ConnInfo {
        identity: steam_identity(remote),
        user_data: c.user_data,
        listen: c.listen,
        addr: c.addr,
        pad: 0,
        pop_remote: 0,
        pop_relay: 0,
        state: c.state,
        end_reason: c.end_reason,
        end_debug: [0; 128],
        description: [0; 128],
        flags: 0,
        reserved: [0; 63],
    };
    text_into(&mut info.end_debug, &c.end_debug);
    let desc = if c.name.is_empty() {
        format!("LAN {}", c.socket)
    } else {
        c.name.clone()
    };
    text_into(&mut info.description, &desc);
    info
}

/// Moves a connection to `state` and queues the status change for the game.
pub(super) fn set_state(s: &mut State, h: u32, state: i32) {
    let global = s.global.get(&CB_STATUS).copied().unwrap_or(0);
    let Some(c) = s.conns.get_mut(&h) else { return };
    let old = c.state;
    if old == state {
        return;
    }
    c.state = state;
    let cb = if c.status_cb != 0 {
        c.status_cb
    } else {
        global
    };
    let ev = StatusChanged {
        conn: h,
        info: info_of(c),
        old,
    };
    let server = c.server;
    s.pending.push_back((cb, ev, server));
}

pub(super) const MAX_FLUSH_ROUNDS: usize = 8;

/// Delivers queued status changes. Runs on the game's thread, with no lock held while
/// the game's code runs (it may call straight back in).
pub(super) fn flush() {
    flush_state(&STATE.inner);
}

pub(super) fn flush_state(state: &Mutex<State>) {
    // A status callback may call back into GNS (e.g. closing and reconnecting) and queue
    // more transitions; bound the rounds per tick so a re-entrant loop cannot hang the frame.
    for _ in 0..MAX_FLUSH_ROUNDS {
        let mut remaining = crate::steam::lock_sdk(state, "steam.gns.s").pending.len();
        if remaining == 0 {
            return;
        }
        while remaining > 0 {
            let next = {
                let mut s = crate::steam::lock_sdk(state, "steam.gns.s");
                // Nothing comes for a handle once the game has closed it (Steam promises
                // that, and the game may have freed what its user data points at).
                let mut popped = None;
                while remaining > 0 {
                    remaining -= 1;
                    let Some(item) = s.pending.pop_front() else {
                        break;
                    };
                    if s.conns.contains_key(&item.1.conn) {
                        popped = Some(item);
                        break;
                    }
                }
                popped
            };
            let Some((cb, mut ev, server)) = next else {
                break;
            };
            log!(
                "steam-lan gns connection {:#x} state {} -> {}",
                ev.conn,
                ev.old,
                ev.info.state
            );
            if cb != 0 {
                // SAFETY: `cb` is a non-zero callback function pointer registered by the game for status changes.
                let f: unsafe extern "C" fn(*mut StatusChanged) =
                    unsafe { std::mem::transmute(cb) };
                // SAFETY: `ev` is a valid stack-allocated `StatusChanged` struct passed for the duration of the call.
                unsafe { f(&mut ev) };
            } else {
                crate::steam::inject_to(server, STATUS_CHANGED, bytes(&ev));
            }
        }
    }
}

pub(super) fn new_conn(
    peer: Option<PeerId>,
    socket: String,
    listen: u32,
    status_cb: usize,
    addr: IpAddr,
) -> Conn {
    Conn {
        peer,
        socket,
        listen,
        state: NONE,
        end_reason: 0,
        end_debug: String::new(),
        user_data: -1,
        name: String::new(),
        group: 0,
        status_cb,
        sent: 0,
        received: 0,
        addr,
        pair: None,
        local: VecDeque::new(),
        lanes: 1,
        server: false,
        remote_id: 0,
        waiting: None,
    }
}

pub(super) fn nonce() -> String {
    PeerId::random().hex()[..8].to_string()
}

/// Finds a local listen socket for `kind` ("p2p" or "ip") and `port`, preferring an exact
/// port match over a port-0 wildcard (when `allow_wildcard` is true) and preferring
/// `prefer_server` (game server vs. client) when set.
pub(super) fn find_local_listen(
    s: &State,
    kind: &str,
    port: i64,
    prefer_server: Option<bool>,
    allow_wildcard: bool,
) -> Option<(u32, usize, Option<i64>, bool)> {
    let exact = |l: &Listen| match kind {
        // Out of range doesn't wrap onto another port (65536 isn't port 0).
        "p2p" => i32::try_from(port).is_ok_and(|p| l.p2p_port == Some(p)),
        "ip" => u16::try_from(port).is_ok_and(|p| l.ip_port == Some(p)),
        _ => false,
    };
    let wildcard = |l: &Listen| {
        allow_wildcard && kind == "ip" && u16::try_from(port).is_ok() && l.ip_port == Some(0)
    };
    let pick = |pred: &dyn Fn(&Listen) -> bool| -> Option<(u32, usize, Option<i64>, bool)> {
        if let Some(want) = prefer_server
            && let Some((h, l)) = s.listens.iter().find(|(_, l)| l.server == want && pred(l))
        {
            return Some((*h, l.status_cb, l.user_data, l.server));
        }
        s.listens
            .iter()
            .find(|(_, l)| pred(l))
            .map(|(h, l)| (*h, l.status_cb, l.user_data, l.server))
    };
    pick(&exact).or_else(|| pick(&wildcard))
}

pub(super) fn is_local_ip_with(
    ip: std::net::Ipv4Addr,
    own_virtual_ip: Option<std::net::Ipv4Addr>,
    local_ip: std::net::Ipv4Addr,
    public_ip: u32,
) -> bool {
    ip.is_loopback()
        || ip.is_unspecified()
        || own_virtual_ip == Some(ip)
        || ip == local_ip
        || (public_ip != 0 && u32::from(ip) == public_ip)
}

/// Whether `ip` refers to this host (loopback, unspecified, our virtual LAN IPv4, our LAN
/// IPv4, or the IP reported by ISteamGameServer::GetPublicIP).
pub(super) fn is_local_ip(ip: std::net::Ipv4Addr) -> bool {
    is_local_ip_with(
        ip,
        crate::net::vlan::own_virtual_ip(),
        crate::steam::gs::local_ipv4(),
        crate::steam::gs::public_ip_v4(),
    )
}

/// Connects a client and a listen socket in the same process (listen-server host joining
/// itself) using paired local queues, following the normal Connecting -> AcceptConnection
/// -> Connected -> CloseConnection lifecycle.
pub(super) fn connect_loopback(
    s: &mut State,
    socket: String,
    client_opts: CreateOpts,
    addr: IpAddr,
    client_server: bool,
    remote_id: u64,
    listen_h: u32,
    listen_cb: usize,
    listen_user_data: Option<i64>,
    listen_server: bool,
) -> u32 {
    let global = s.global.get(&CB_STATUS).copied().unwrap_or(0);
    let hc = new_handle(s);
    let hs = new_handle(s);
    let mut cc = new_conn(None, socket.clone(), 0, client_opts.status_cb, addr);
    cc.user_data = client_opts.user_data.or(s.default_user_data).unwrap_or(-1);
    cc.pair = Some(hs);
    cc.server = client_server;
    cc.remote_id = if remote_id != 0 {
        remote_id
    } else {
        local_id(listen_server)
    };
    let scb = if listen_cb != 0 { listen_cb } else { global };
    let mut cs = new_conn(None, socket.clone(), listen_h, scb, addr);
    cs.user_data = listen_user_data.or(s.default_user_data).unwrap_or(-1);
    cs.pair = Some(hc);
    cs.server = listen_server;
    cs.remote_id = local_id(client_server);
    s.conns.insert(hc, cc);
    s.conns.insert(hs, cs);
    set_state(s, hc, CONNECTING);
    set_state(s, hs, CONNECTING);
    log!(
        "steam-lan gns loopback {hc:#x} <-> {hs:#x} on {socket}{}",
        if listen_server { " (game server)" } else { "" }
    );
    hc
}

/// Only peers currently connected to the LAN (or ourselves, for local loopback) can open
/// a channel immediately; a cached `PeerId` for a departed peer would otherwise leave the
/// connection stuck in `CONNECTING` forever after `lan.accept` drops the request.
pub(super) fn resolve_online_peer(peer: Option<PeerId>, lan: Option<&Lan>) -> Option<PeerId> {
    let lan = lan?;
    peer.filter(|&p| p == lan.me() || lan.peer_ip(p).is_some())
}

/// Starts an outgoing connection on `socket` to `peer` (or a failed one without).
/// `server`: made through a game server's interface; `remote_id`: the SteamID there
/// when not the player's (0).
/// `wait_for`: an IP connection with nobody listening there yet waits for them (see
/// IP_WAIT) instead of failing at once.
pub(super) fn connect(
    peer: Option<PeerId>,
    socket: String,
    opts: CreateOpts,
    addr: IpAddr,
    server: bool,
    remote_id: u64,
    wait_for: Option<Wait>,
) -> u32 {
    crate::steam::gs::note_join_activity();
    let _ = my_steam_id();
    let lan = lan();
    let peer = resolve_online_peer(peer, lan);
    let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
    let h = new_handle(&mut s);
    let mut c = new_conn(peer, socket.clone(), 0, opts.status_cb, addr);
    c.user_data = opts.user_data.or(s.default_user_data).unwrap_or(-1);
    c.server = server;
    c.remote_id = remote_id;
    s.conns.insert(h, c);
    set_state(&mut s, h, CONNECTING);
    match (peer, lan, wait_for) {
        (Some(p), Some(lan), _) => {
            drop(s);
            lan.accept(p, &socket);
            log!("steam-lan gns connecting {h:#x} to {p} on {socket}");
        }
        (None, Some(_), Some(wait)) => {
            // A join right as the game starts (a "join IP", or an invite's SteamID,
            // before the host's presence arrived): tick() looks again until IP_WAIT
            // is up.
            if let Some(c) = s.conns.get_mut(&h) {
                c.waiting = Some((wait, Instant::now() + IP_WAIT));
            }
            log!(
                "steam-lan gns connect {h:#x} on {socket}: nobody there yet ({wait:?}), waiting up to {}s",
                IP_WAIT.as_secs()
            );
        }
        _ => {
            if let Some(c) = s.conns.get_mut(&h) {
                c.end_reason = END_NO_CONNECTION;
                c.end_debug = "No LAN player there".into();
            }
            set_state(&mut s, h, PROBLEM);
            log!("steam-lan gns connect {h:#x} on {socket}: nobody on the LAN there");
        }
    }
    h
}

/// How long a ConnectByIPAddress waits for someone listening at that port to show up.
pub(super) const IP_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

/// IP connections waiting for a listener: connect the ones whose listener has shown up,
/// fail the ones whose time is up.
pub(super) fn retry_waiting() {
    let Some(lan) = lan() else { return };
    let waiting: Vec<(u32, Wait, Instant)> = {
        let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        s.conns
            .iter()
            .filter_map(|(h, c)| c.waiting.map(|(w, until)| (*h, w, until)))
            .collect()
    };
    if waiting.is_empty() {
        return;
    }
    let now = Instant::now();
    for (h, wait, until) in waiting {
        let (peer, remote) = match wait {
            Wait::Ip(ip, port) => {
                let peer = find_ip_listener(ip, port);
                (peer, peer.map_or(0, |p| ip_listener_server(p, port)))
            }
            Wait::Steam(id) => (
                resolve_online_peer(peer_of(id), Some(lan)),
                if crate::steam::gs::is_server(id) {
                    id
                } else {
                    0
                },
            ),
        };
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        let Some(c) = s.conns.get_mut(&h) else {
            continue;
        };
        if c.waiting.is_none() || c.state != CONNECTING {
            c.waiting = None;
            continue;
        }
        match peer {
            Some(p) => {
                if matches!(wait, Wait::Steam(_)) {
                    c.addr = ip_addr(lan.peer_ip(p), 0);
                }
                c.waiting = None;
                c.peer = Some(p);
                c.remote_id = remote;
                let socket = c.socket.clone();
                drop(s);
                lan.accept(p, &socket);
                log!("steam-lan gns connecting {h:#x} to {p} on {socket} (found after waiting)");
            }
            None if now >= until => {
                c.waiting = None;
                c.end_reason = END_NO_CONNECTION;
                c.end_debug = "No LAN player there".into();
                let socket = c.socket.clone();
                set_state(&mut s, h, PROBLEM);
                log!(
                    "steam-lan gns connect {h:#x} on {socket}: nobody on the LAN there after {}s",
                    IP_WAIT.as_secs()
                );
            }
            None => {}
        }
    }
}

/// Our IP listen ports, in our LAN presence for ConnectByIPAddress.
pub(super) fn ports_presence<'a>(
    listens: impl Iterator<Item = &'a Listen>,
) -> Vec<(String, String)> {
    let (mut all, mut gs) = (Vec::new(), Vec::new());
    for l in listens {
        if let Some(p) = l.ip_port {
            all.push(p.to_string());
            if l.server {
                gs.push(p.to_string());
            }
        }
    }
    let mut kv = Vec::new();
    if !all.is_empty() {
        kv.push((KEY_IP_PORTS.to_string(), all.join(",")));
    }
    if !gs.is_empty() {
        kv.push((KEY_GS_IP_PORTS.to_string(), gs.join(",")));
    }
    kv
}

/// The LAN player listening on IP port `port` (see `choose_listener`).
pub(super) fn find_ip_listener(ip: Option<std::net::Ipv4Addr>, port: u16) -> Option<PeerId> {
    let lan = lan()?;
    let listening: Vec<Listener> = lan
        .peers()
        .into_iter()
        .filter_map(|(p, _)| {
            let presence = lan.presence(p);
            let ports = presence
                .iter()
                .find(|(k, _)| k == KEY_IP_PORTS)
                .map(|(_, v)| v.as_str())?;
            let exact = ports.split(',').any(|x| x == port.to_string());
            (exact || lists_port(ports, port)).then(|| Listener {
                peer: p,
                exact,
                at_ip: ip.is_some_and(|ip| lan.peer_has_ip(p, std::net::IpAddr::V4(ip))),
            })
        })
        .collect();
    choose_listener(&listening)
}

/// A player listening on the port asked for: `exact` when they announced that port
/// (else they announced "0", a socket on a port of the system's choosing); `at_ip`
/// when the address asked for is theirs.
#[derive(Clone, Copy, Debug)]
pub(super) struct Listener {
    peer: PeerId,
    exact: bool,
    at_ip: bool,
}

/// Who an IP connection goes to: the one at the address (on that very port first),
/// else the only one on that port, else the only one on a port of the system's
/// choosing. Several and nothing to tell them apart: nobody, rather than a guess that
/// joins the wrong game (the connection waits, and fails if it stays that way).
pub(super) fn choose_listener(c: &[Listener]) -> Option<PeerId> {
    if let Some(l) = c.iter().filter(|l| l.at_ip).max_by_key(|l| l.exact) {
        return Some(l.peer);
    }
    let exact: Vec<&Listener> = c.iter().filter(|l| l.exact).collect();
    let set: Vec<&Listener> = if exact.is_empty() {
        c.iter().collect()
    } else {
        exact
    };
    match set.as_slice() {
        [one] => Some(one.peer),
        _ => None,
    }
}

pub(super) fn lists_port(ports: &str, port: u16) -> bool {
    ports.split(',').any(|x| x == port.to_string() || x == "0")
}

/// The game server SteamID behind `peer`'s IP listen port `port`, if a game server of
/// theirs listens there, else 0 (the player's own).
pub(super) fn ip_listener_server(peer: PeerId, port: u16) -> u64 {
    let Some(lan) = lan() else { return 0 };
    let gs = lan
        .presence(peer)
        .iter()
        .any(|(k, v)| k == KEY_GS_IP_PORTS && lists_port(v, port));
    if gs {
        crate::steam::gs::server_id_of(peer).unwrap_or(0)
    } else {
        0
    }
}

mod messages;
mod sockets;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_sockets;
mod utils_lan;

pub use messages::messages;
pub use sockets::sockets;
pub use utils_lan::{on_event, on_server_shutdown, tick, utils};
