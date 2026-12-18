//! Steam's newer networking on the LAN: ISteamNetworkingSockets (connections to a
//! player's virtual port or to an IP:port, listen sockets, poll groups, socket pairs),
//! ISteamNetworkingMessages (connectionless messages by SteamID and channel) and the
//! relay / ping parts of ISteamNetworkingUtils, following Valve's Steamworks
//! documentation and headers for what each call returns and which callbacks follow.
//!
//! A connection is one LAN channel: socket "steam:gns:p2p:<virtual port>:<nonce>" or
//! "steam:gns:ip:<port>:<nonce>", data on channels 0..=254 by GNS lane (reliable or not,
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

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_char;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::Instant;

use peerparty_core::{CloseReason, Event, Lan, PeerId};

use crate::log;
use crate::net;
use crate::steam::lan::{
    bytes, cached_my_steam_id, my_steam_id, peer_of, steam_id, steam_id_cached,
};
use crate::steam::obj::{call_real, vtable_group};

const PREFIX: &str = "steam:gns:";
const MSG_SOCKET: &str = "steam:msg";
/// Data messages map GNS lane `0..=254` onto LAN channel `0..=254`; channel 255 carries
/// close reasons (`CONTROL`).
const CONTROL: u8 = 255;
const MAX_LANES: u16 = CONTROL as u16;
const KEY_IP_PORTS: &str = "peerparty:gns:ip";
/// The ones of those a game server listens on (also in KEY_IP_PORTS, for older peers):
/// a connection to one is to the game server's SteamID, not the player's.
const KEY_GS_IP_PORTS: &str = "peerparty:gns:gsip";

const STATUS_CHANGED: i32 = 1221;
const AUTH_STATUS: i32 = 1222;
const SESSION_REQUEST: i32 = 1251;
const SESSION_FAILED: i32 = 1252;
const RELAY_STATUS: i32 = 1281;

// ESteamNetworkingConfigValue
const CONFIG_USER_DATA: i32 = 40;
const CB_STATUS: i32 = 201;
const CB_AUTH: i32 = 202;
const CB_RELAY: i32 = 203;
const CB_SESSION_REQUEST: i32 = 204;
const CB_SESSION_FAILED: i32 = 205;
const CONFIG_INT32: i32 = 1;
const CONFIG_INT64: i32 = 2;
const CONFIG_PTR: i32 = 5;
const SCOPE_GLOBAL: i32 = 1;
const SCOPE_LISTEN: i32 = 3;
const SCOPE_CONNECTION: i32 = 4;

// ESteamNetworkingConnectionState
const NONE: i32 = 0;
const CONNECTING: i32 = 1;
const CONNECTED: i32 = 3;
const CLOSED_BY_PEER: i32 = 4;
const PROBLEM: i32 = 5;

// EResult
const OK: i32 = 1;
const NO_CONNECTION: i32 = 3;
const INVALID_PARAM: i32 = 8;
const INVALID_STATE: i32 = 11;
const LIMIT_EXCEEDED: i32 = 25;

const AVAILABLE: i32 = 100;
const SEND_RELIABLE: i32 = 8;
const MAX_MESSAGE: u32 = 512 * 1024;
const END_APP_GENERIC: i32 = 1000;
const END_REMOTE_TIMEOUT: i32 = 4001;
const END_NO_CONNECTION: i32 = 5010;
const IDENTITY_STEAMID: i32 = 16;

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
struct StatusChanged {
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
struct ConfigValue {
    value: i32,
    kind: i32,
    data: u64,
}

struct Conn {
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
enum Wait {
    /// ConnectByIPAddress: someone listening on the port (at the IP, if one was given).
    Ip(Option<std::net::Ipv4Addr>, u16),
    /// ConnectP2P: a SteamID whose player (or game server) isn't known yet.
    Steam(u64),
}

struct Listen {
    p2p_port: Option<i32>,
    ip_port: Option<u16>,
    status_cb: usize,
    user_data: Option<i64>,
    /// A game server's: what connects to it is the game server's too.
    server: bool,
}

#[derive(Default)]
struct State {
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

fn init_gns_state() -> Mutex<State> {
    Mutex::new("steam.gns.s", State::default())
}

const PENDING_AUTH_CLIENT: u8 = 1 << 0;
const PENDING_AUTH_SERVER: u8 = 1 << 1;
const PENDING_RELAY_CLIENT: u8 = 1 << 2;
const PENDING_RELAY_SERVER: u8 = 1 << 3;

/// Consolidated runtime state for `ISteamNetworkingSockets` / `ISteamNetworkingMessages`.
///
/// # Lock ordering
/// `inner` (`steam.gns.s`) is the sole mutex in this module; never hold it across Steam
/// callback dispatch (`crate::steam::inject`) or LAN receive loops. `announced`,
/// `server_used`, `server_announced`, `pending_ready`, and `start` are lock-free.
struct GnsState {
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

static STATE: GnsState = GnsState::new();

/// Our own SteamID on a connection: the game server's for a game server's (once it
/// has logged on), else the player's.
fn local_id(server: bool) -> u64 {
    let id = if server {
        crate::steam::gs::my_server_id()
    } else {
        0
    };
    if id != 0 { id } else { cached_my_steam_id() }
}

/// The SteamID at the other end of a connection.
fn remote_of(c: &Conn) -> u64 {
    match c.peer {
        _ if c.remote_id != 0 => c.remote_id,
        Some(p) => steam_id_cached(p),
        None => local_id(c.server),
    }
}

/// Whether `this` is a game server's interface (and if so, note one is in use).
fn server_side(this: usize) -> bool {
    let server = crate::steam::obj::is_server(this);
    if server {
        STATE.server_used.store(true, Ordering::Relaxed);
    }
    server
}

fn lan() -> Option<&'static Lan> {
    net::lan()
}

/// A connection, listen socket or poll group handle: 0x5050xxxx, skipping any still in
/// use when the 16-bit counter wraps.
fn new_handle(s: &mut State) -> u32 {
    loop {
        s.next = s.next.wrapping_add(1);
        let h = 0x5050_0000 | (s.next & 0xffff);
        if !s.conns.contains_key(&h) && !s.listens.contains_key(&h) && !s.groups.contains(&h) {
            return h;
        }
    }
}

fn now_us() -> i64 {
    STATE.start.get_or_init(Instant::now).elapsed().as_micros() as i64 + 1_000_000
}

fn steam_identity(id: u64) -> Identity {
    let mut data = [0u8; 128];
    data[..8].copy_from_slice(&id.to_le_bytes());
    Identity {
        kind: IDENTITY_STEAMID,
        size: 8,
        data,
    }
}

unsafe fn identity_steam_id(p: *const Identity) -> Option<u64> {
    if p.is_null() {
        return None;
    }
    let i = unsafe { std::ptr::read_unaligned(p) };
    (i.kind == IDENTITY_STEAMID).then(|| u64::from_le_bytes(i.data[..8].try_into().unwrap()))
}

unsafe fn peer_of_identity(p: *const Identity) -> Option<PeerId> {
    peer_of(unsafe { identity_steam_id(p) }?)
}

fn ip_addr(ip: Option<std::net::IpAddr>, port: u16) -> IpAddr {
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

fn ipv4_of(a: &IpAddr) -> Option<std::net::Ipv4Addr> {
    let b = a.ipv6;
    (b[..10].iter().all(|x| *x == 0) && b[10] == 0xff && b[11] == 0xff)
        .then(|| std::net::Ipv4Addr::new(b[12], b[13], b[14], b[15]))
}

fn text_into(dst: &mut [u8], s: &str) {
    crate::sys::ffi::copy_cstr_slice(dst, s);
}

#[derive(Clone, Copy, Default)]
struct CreateOpts {
    status_cb: usize,
    user_data: Option<i64>,
}

/// Extracts connection/listen creation options from a `pOptions` array.
unsafe fn read_create_opts(n: i32, opts: *const ConfigValue) -> CreateOpts {
    let Ok(count) = usize::try_from(n) else {
        return CreateOpts::default();
    };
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

fn info_of(c: &Conn) -> ConnInfo {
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
fn set_state(s: &mut State, h: u32, state: i32) {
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

const MAX_FLUSH_ROUNDS: usize = 8;

/// Delivers queued status changes. Runs on the game's thread, with no lock held while
/// the game's code runs (it may call straight back in).
fn flush() {
    flush_state(&STATE.inner);
}

fn flush_state(state: &Mutex<State>) {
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
                let f: unsafe extern "C" fn(*mut StatusChanged) =
                    unsafe { std::mem::transmute(cb) };
                unsafe { f(&mut ev) };
            } else {
                crate::steam::inject_to(server, STATUS_CHANGED, bytes(&ev));
            }
        }
    }
}

fn new_conn(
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

fn nonce() -> String {
    PeerId::random().hex()[..8].to_string()
}

/// Finds a local listen socket for `kind` ("p2p" or "ip") and `port`, preferring an exact
/// port match over a port-0 wildcard (when `allow_wildcard` is true) and preferring
/// `prefer_server` (game server vs. client) when set.
fn find_local_listen(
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

fn is_local_ip_with(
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
fn is_local_ip(ip: std::net::Ipv4Addr) -> bool {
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
#[allow(clippy::too_many_arguments)]
fn connect_loopback(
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
fn resolve_online_peer(peer: Option<PeerId>, lan: Option<&Lan>) -> Option<PeerId> {
    let lan = lan?;
    peer.filter(|&p| p == lan.me() || lan.peer_ip(p).is_some())
}

/// Starts an outgoing connection on `socket` to `peer` (or a failed one without).
/// `server`: made through a game server's interface; `remote_id`: the SteamID there
/// when not the player's (0).
/// `wait_for`: an IP connection with nobody listening there yet waits for them (see
/// IP_WAIT) instead of failing at once.
fn connect(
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
const IP_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

/// IP connections waiting for a listener: connect the ones whose listener has shown up,
/// fail the ones whose time is up.
fn retry_waiting() {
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
fn ports_presence<'a>(listens: impl Iterator<Item = &'a Listen>) -> Vec<(String, String)> {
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
fn find_ip_listener(ip: Option<std::net::Ipv4Addr>, port: u16) -> Option<PeerId> {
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
struct Listener {
    peer: PeerId,
    exact: bool,
    at_ip: bool,
}

/// Who an IP connection goes to: the one at the address (on that very port first),
/// else the only one on that port, else the only one on a port of the system's
/// choosing. Several and nothing to tell them apart: nobody, rather than a guess that
/// joins the wrong game (the connection waits, and fails if it stays that way).
fn choose_listener(c: &[Listener]) -> Option<PeerId> {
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

fn lists_port(ports: &str, port: u16) -> bool {
    ports.split(',').any(|x| x == port.to_string() || x == "0")
}

/// The game server SteamID behind `peer`'s IP listen port `port`, if a game server of
/// theirs listens there, else 0 (the player's own).
fn ip_listener_server(peer: PeerId, port: u16) -> u64 {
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

// ---- messages handed to the game ----

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn release_message(m: *mut Message) {
        if !m.is_null() {
            drop(unsafe { Box::from_raw(m as *mut Owned) });
        }
    }
}

#[repr(C)]
struct Owned {
    msg: Message,
    data: Vec<u8>,
}

#[allow(clippy::too_many_arguments)]
fn hand_out(
    data: Vec<u8>,
    conn: u32,
    peer: u64,
    channel: i32,
    number: i64,
    user: i64,
    lane: u16,
    flags: i32,
) -> *mut Message {
    let mut o = Box::new(Owned {
        msg: Message {
            data: std::ptr::null_mut(),
            size: data.len() as i32,
            conn,
            identity: steam_identity(peer),
            conn_user_data: user,
            time: now_us(),
            number,
            free_data: None,
            release: Some(release_message),
            channel,
            flags: flags & SEND_RELIABLE,
            user_data: 0,
            lane,
            pad: 0,
        },
        data,
    });
    o.msg.data = o.data.as_mut_ptr();
    Box::into_raw(o) as *mut Message
}

/// Single-connection fast path for `ReceiveMessagesOnConnection`: avoids `Vec`, `HashMap`,
/// and scanning `s.conns`, and drains LAN packets in one lock via `receive_batch_where_channel`.
fn receive_conn(h: u32, out: *mut *mut Message, max: i32) -> i32 {
    let mut n = 0;
    let socket = {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        let Some(c) = s.conns.get_mut(&h) else {
            return -1;
        };
        if out.is_null() || max <= 0 {
            return 0;
        }
        while n < max {
            let Some((data, lane, flags)) = c.local.pop_front() else {
                break;
            };
            c.received += 1;
            let (num, user, from) = (c.received, c.user_data, remote_of(c));
            unsafe { *out.add(n as usize) = hand_out(data, h, from, 0, num, user, lane, flags) };
            n += 1;
        }
        if n >= max || c.peer.is_none() {
            return n;
        }
        c.socket.clone()
    };
    let Some(lan) = lan() else { return n };
    let limit = (max - n) as usize;
    let mut pkts = Vec::new();
    lan.receive_batch_where_channel(limit, |ch, sock| ch != CONTROL && sock == socket, &mut pkts);
    if pkts.is_empty() {
        return n;
    }
    for p in &mut pkts {
        crate::steam::lan::ids_in(p.peer, &mut p.data);
    }
    let (mut num, user, remote) = {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        let Some(c) = s.conns.get_mut(&h) else {
            return n;
        };
        let base = c.received;
        c.received += pkts.len() as i64;
        (base, c.user_data, c.remote_id)
    };
    for p in pkts {
        num += 1;
        let from = if remote != 0 {
            remote
        } else {
            steam_id(p.peer)
        };
        let lane = u16::from(p.channel);
        let flags = if p.ordered { SEND_RELIABLE } else { 0 };
        unsafe { *out.add(n as usize) = hand_out(p.data, h, from, 0, num, user, lane, flags) };
        n += 1;
    }
    n
}

/// Takes up to `max` data messages for the connections `pick` selects.
fn receive(out: *mut *mut Message, max: i32, pick: impl Fn(&State, u32) -> bool) -> i32 {
    if out.is_null() || max <= 0 {
        return 0;
    }
    let mut n = 0;
    // Socket pairs and in-process loopback first: their messages never touch the LAN.
    {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        if s.conns
            .iter()
            .any(|(h, c)| !c.local.is_empty() && pick(&s, *h))
        {
            let handles: Vec<u32> = s
                .conns
                .iter()
                .filter(|(h, c)| !c.local.is_empty() && pick(&s, **h))
                .map(|(h, _)| *h)
                .collect();
            for h in handles {
                while n < max {
                    let Some(c) = s.conns.get_mut(&h) else { break };
                    let Some((data, lane, flags)) = c.local.pop_front() else {
                        break;
                    };
                    c.received += 1;
                    let (num, user, from) = (c.received, c.user_data, remote_of(c));
                    unsafe {
                        *out.add(n as usize) = hand_out(data, h, from, 0, num, user, lane, flags);
                    }
                    n += 1;
                }
            }
        }
    }
    if n >= max {
        return n;
    }
    let Some(lan) = lan() else { return n };
    // The connections' sockets, once a call (not once a message): one closed meanwhile
    // is passed over below, one opened meanwhile is read by the next call.
    let sockets: HashMap<String, u32> = {
        let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        s.conns
            .iter()
            .filter(|(h, c)| c.peer.is_some() && pick(&s, **h))
            .map(|(h, c)| (c.socket.clone(), *h))
            .collect()
    };
    if sockets.is_empty() {
        return n;
    }
    let limit = (max - n) as usize;
    let mut pkts = Vec::new();
    lan.receive_batch_where_channel(
        limit,
        |ch, sock| ch != CONTROL && sockets.contains_key(sock),
        &mut pkts,
    );
    if pkts.is_empty() {
        return n;
    }
    for p in &mut pkts {
        crate::steam::lan::ids_in(p.peer, &mut p.data);
    }
    let mut meta: Vec<Option<(u32, i64, i64, u64)>> = Vec::with_capacity(pkts.len());
    {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        for p in &pkts {
            let Some(&h) = sockets.get(p.socket.as_ref()) else {
                meta.push(None);
                continue;
            };
            let Some(c) = s.conns.get_mut(&h) else {
                meta.push(None);
                continue;
            };
            c.received += 1;
            meta.push(Some((h, c.received, c.user_data, c.remote_id)));
        }
    }
    for (p, m) in pkts.into_iter().zip(meta) {
        let Some((h, num, user, remote)) = m else {
            continue;
        };
        let from = if remote != 0 {
            remote
        } else {
            steam_id(p.peer)
        };
        let lane = u16::from(p.channel);
        let flags = if p.ordered { SEND_RELIABLE } else { 0 };
        unsafe { *out.add(n as usize) = hand_out(p.data, h, from, 0, num, user, lane, flags) };
        n += 1;
    }
    n
}

/// Caps per-connection loopback messages queued by `CreateSocketPair` so an unread pair
/// cannot grow without bound.
const MAX_LOCAL_QUEUE: usize = 4096;

/// Sends one message on a connection: (result, message number).
fn send(h: u32, data: &[u8], flags: i32, lane: u16) -> (i32, i64) {
    if data.len() as u32 > MAX_MESSAGE || lane >= MAX_LANES {
        return (INVALID_PARAM, 0);
    }
    let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
    let Some(c) = s.conns.get(&h) else {
        return (INVALID_PARAM, 0);
    };
    if lane >= c.lanes {
        return (INVALID_PARAM, 0);
    }
    if c.state != CONNECTED && c.state != CONNECTING {
        return (NO_CONNECTION, 0);
    }
    let pair = c.pair;
    if let Some(other) = pair {
        if let Some(o) = s.conns.get(&other)
            && o.local.len() >= MAX_LOCAL_QUEUE
        {
            return (LIMIT_EXCEEDED, 0);
        }
        let number = if let Some(c) = s.conns.get_mut(&h) {
            c.sent += 1;
            c.sent
        } else {
            return (INVALID_PARAM, 0);
        };
        if let Some(o) = s.conns.get_mut(&other) {
            o.local
                .push_back((data.to_vec(), lane, flags & SEND_RELIABLE));
        }
        return (OK, number);
    }
    let Some(c) = s.conns.get_mut(&h) else {
        return (INVALID_PARAM, 0);
    };
    c.sent += 1;
    let number = c.sent;
    let (peer, socket) = (c.peer, c.socket.clone());
    drop(s);
    match (peer, lan()) {
        (Some(p), Some(lan)) => {
            let data = crate::steam::lan::ids_out(p, data);
            lan.send(
                p,
                &socket,
                lane as u8,
                &data,
                flags & SEND_RELIABLE != 0,
                true,
                false,
            );
            (OK, number)
        }
        _ => (NO_CONNECTION, 0),
    }
}

// ---- ISteamNetworkingSockets ----

pub fn sockets(version: &str) -> Vec<(&'static str, usize)> {
    // 001 predates identities and virtual ports; its slots stay Steam's.
    if version == "SteamNetworkingSockets001" {
        return Vec::new();
    }
    sockets_table()
}

fn listen(p2p_port: Option<i32>, ip_port: Option<u16>, opts: CreateOpts, server: bool) -> u32 {
    let (h, kv) = {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        let h = new_handle(&mut s);
        s.listens.insert(
            h,
            Listen {
                p2p_port,
                ip_port,
                status_cb: opts.status_cb,
                user_data: opts.user_data,
                server,
            },
        );
        let kv = ip_port.map(|_| ports_presence(s.listens.values()));
        (h, kv)
    };
    if let Some(kv) = kv {
        net::set_presence("gns", kv);
    }
    log!(
        "steam-lan gns listen {h:#x} p2p={p2p_port:?} ip={ip_port:?}{}",
        if server { " (game server)" } else { "" }
    );
    h
}

/// Ends a connection from our side: the peer hears why, the handle is gone.
fn close_conn(s: &mut State, h: u32, reason: i32, debug: &str) -> bool {
    let reason = if reason == 0 { END_APP_GENERIC } else { reason };
    let Some(c) = s.conns.remove(&h) else {
        return false;
    };
    if let Some(other) = c.pair {
        if s.conns.contains_key(&other) {
            if let Some(o) = s.conns.get_mut(&other) {
                o.pair = None;
                o.end_reason = reason;
                o.end_debug = debug.into();
            }
            set_state(s, other, CLOSED_BY_PEER);
        }
        return true;
    }
    if let (Some(p), Some(lan)) = (c.peer, lan()) {
        if c.state == CONNECTED || c.state == CONNECTING {
            let mut why = reason.to_le_bytes().to_vec();
            why.extend_from_slice(debug.as_bytes());
            lan.send(p, &c.socket, CONTROL, &why, true, false, false);
        }
        lan.close(p, Some(&c.socket));
        lan.clear(Some(p), Some(&c.socket));
    }
    true
}

/// SendMessages takes ownership of the messages: each is released once sent, and a
/// failed one too unless the game asked to keep failures.
fn send_many(n: i32, msgs: *const *mut Message, out: *mut i64, release_failed: bool) {
    if msgs.is_null() || n <= 0 {
        return;
    }
    for i in 0..n as usize {
        let m = unsafe { *msgs.add(i) };
        if m.is_null() {
            continue;
        }
        let (conn, data, size, flags, lane) =
            unsafe { ((*m).conn, (*m).data, (*m).size, (*m).flags, (*m).lane) };
        let (r, number) = match usize::try_from(size)
            .ok()
            .and_then(|n| unsafe { crate::sys::ffi::bounded_bytes(data, n, MAX_MESSAGE as usize) })
        {
            Some(body) => send(conn, body, flags, lane),
            None => (INVALID_PARAM, 0),
        };
        if !out.is_null() {
            unsafe { *out.add(i) = if r == OK { number } else { -(r as i64) } };
        }
        if (r == OK || release_failed)
            && let Some(release) = unsafe { (*m).release }
        {
            unsafe { release(m) };
        }
    }
}

fn status_of(state: i32) -> RealTimeStatus {
    RealTimeStatus {
        state,
        ping: 1,
        quality_local: 1.0,
        quality_remote: 1.0,
        out_packets: 0.0,
        out_bytes: 0.0,
        in_packets: 0.0,
        in_bytes: 0.0,
        send_rate: 100_000_000,
        pending_unreliable: 0,
        pending_reliable: 0,
        sent_unacked: 0,
        queue_time: 0,
        max_jitter: 0,
        reserved: [0; 15],
    }
}

fn make_socket_pair(
    this: usize,
    a: *mut u32,
    b: *mut u32,
    ia: *const Identity,
    ib: *const Identity,
) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    let server = server_side(this);
    let id_a = unsafe { identity_steam_id(ia) }.unwrap_or(0);
    let id_b = unsafe { identity_steam_id(ib) }.unwrap_or(0);
    let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
    let (ha, hb) = (new_handle(&mut s), new_handle(&mut s));
    // Valve's CreateSocketPair: pPeerIdentity1 is the remote identity observed by
    // connection 1, and pPeerIdentity2 is the remote identity observed by connection 2.
    let user_data = s.default_user_data.unwrap_or(-1);
    for (h, other, remote_id) in [(ha, hb, id_a), (hb, ha, id_b)] {
        let mut c = new_conn(None, format!("{PREFIX}pair:{h:x}"), 0, 0, IpAddr::default());
        c.user_data = user_data;
        c.pair = Some(other);
        c.state = CONNECTED;
        c.server = server;
        c.remote_id = remote_id;
        s.conns.insert(h, c);
    }
    unsafe {
        *a = ha;
        *b = hb;
    }
    true
}

vtable_group! {
    fn sockets_table() {
        "CreateListenSocketIP" fn create_listen_ip(this: usize, addr: *const IpAddr, n: i32, opts: *const ConfigValue) -> u32 {
            let port = if addr.is_null() { 0 } else { unsafe { std::ptr::read_unaligned(addr) }.port };
            listen(None, Some(port), unsafe { read_create_opts(n, opts) }, server_side(this))
        }
        "CreateListenSocketIP~1" fn create_listen_ip_1(this: usize, addr: *const IpAddr) -> u32 {
            unsafe { create_listen_ip(this, addr, 0, std::ptr::null()) }
        }
        "ConnectByIPAddress" fn connect_ip(this: usize, addr: *const IpAddr, n: i32, opts: *const ConfigValue) -> u32 {
            let a = if addr.is_null() { IpAddr::default() } else { unsafe { std::ptr::read_unaligned(addr) } };
            let ip = ipv4_of(&a);
            let port = a.port;
            let copts = unsafe { read_create_opts(n, opts) };
            let client_server = server_side(this);
            let socket = format!("{PREFIX}ip:{port}:{}", nonce());
            let explicit_loopback = ip.is_none() || ip.is_some_and(|v| v.is_loopback() || v.is_unspecified());
            if explicit_loopback || ip.is_some_and(is_local_ip) {
                let _ = my_steam_id();
                let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                if let Some((lh, lcb, lud, lserver)) = find_local_listen(&s, "ip", port as i64, None, explicit_loopback) {
                    let h = connect_loopback(&mut s, socket, copts, a, client_server, 0, lh, lcb, lud, lserver);
                    drop(s);
                    crate::steam::gs::note_join_activity();
                    return h;
                }
            }
            let remote_ip = ip.filter(|ip| !ip.is_loopback() && !ip.is_unspecified());
            let peer = find_ip_listener(remote_ip, port);
            let remote = peer.map_or(0, |p| ip_listener_server(p, port));
            let wait = Some(Wait::Ip(remote_ip, port));
            connect(peer, socket, copts, a, client_server, remote, wait)
        }
        "ConnectByIPAddress~1" fn connect_ip_1(this: usize, addr: *const IpAddr) -> u32 {
            unsafe { connect_ip(this, addr, 0, std::ptr::null()) }
        }
        "CreateListenSocketP2P" fn create_listen_p2p(this: usize, port: i32, n: i32, opts: *const ConfigValue) -> u32 {
            listen(Some(port), None, unsafe { read_create_opts(n, opts) }, server_side(this))
        }
        "CreateListenSocketP2P~1" fn create_listen_p2p_1(this: usize, port: i32) -> u32 {
            unsafe { create_listen_p2p(this, port, 0, std::ptr::null()) }
        }
        "ConnectP2P" fn connect_p2p(this: usize, who: *const Identity, port: i32, n: i32, opts: *const ConfigValue) -> u32 {
            let peer = unsafe { peer_of_identity(who) };
            let addr = ip_addr(peer.and_then(|p| lan()?.peer_ip(p)), 0);
            // A game server's SteamID: it, not its host player, is who answers.
            let remote = unsafe { identity_steam_id(who) }.filter(|id| crate::steam::gs::is_server(*id)).unwrap_or(0);
            let copts = unsafe { read_create_opts(n, opts) };
            let client_server = server_side(this);
            let socket = if remote != 0 {
                format!("{PREFIX}p2p:{port}:gs:{}", nonce())
            } else {
                format!("{PREFIX}p2p:{port}:{}", nonce())
            };
            if peer.is_some() && peer == lan().map(|l| l.me()) {
                let _ = my_steam_id();
                let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                if let Some((lh, lcb, lud, lserver)) = find_local_listen(&s, "p2p", port as i64, Some(remote != 0), false) {
                    let h = connect_loopback(&mut s, socket, copts, addr, client_server, remote, lh, lcb, lud, lserver);
                    drop(s);
                    crate::steam::gs::note_join_activity();
                    return h;
                }
                drop(s);
                return connect(None, socket, copts, addr, client_server, remote, None);
            }
            // A SteamID not known yet (an invite read before its sender's presence came
            // in) waits for them a few seconds, as Steam would while it found the route.
            let wait = unsafe { identity_steam_id(who) }.filter(|&id| id != 0).map(Wait::Steam);
            connect(peer, socket, copts, addr, client_server, remote, wait)
        }
        "ConnectP2P~2" fn connect_p2p_2(this: usize, who: *const Identity, port: i32) -> u32 {
            unsafe { connect_p2p(this, who, port, 0, std::ptr::null()) }
        }
        "AcceptConnection" fn accept_connection(_this: usize, h: u32) -> i32 {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let Some(c) = s.conns.get(&h) else { return INVALID_PARAM };
            if c.listen == 0 || c.state != CONNECTING {
                return INVALID_STATE;
            }
            if let Some(other) = c.pair {
                set_state(&mut s, h, CONNECTED);
                set_state(&mut s, other, CONNECTED);
                log!("steam-lan gns accepted loopback {h:#x} <-> {other:#x}");
                return OK;
            }
            let (peer, socket) = (c.peer, c.socket.clone());
            drop(s);
            match (peer, lan()) {
                (Some(p), Some(lan)) => {
                    lan.accept(p, &socket);
                    log!("steam-lan gns accepted {h:#x}");
                    OK
                }
                _ => NO_CONNECTION,
            }
        }
        "CloseConnection" fn close_connection(_this: usize, h: u32, reason: i32, debug: *const c_char, _linger: bool) -> bool {
            let debug = crate::sys::read::cstr(debug as usize).unwrap_or_default();
            let closed = close_conn(&mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"), h, reason, &debug);
            log!("steam-lan gns close {h:#x} reason={reason} {debug:?} -> {closed}");
            closed
        }
        "CloseListenSocket" fn close_listen(_this: usize, h: u32) -> bool {
            let kv = {
                let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                if s.listens.remove(&h).is_none() {
                    return false;
                }
                // Its accepted connections close with it.
                let mine: Vec<u32> = s.conns.iter().filter(|(_, c)| c.listen == h).map(|(k, _)| *k).collect();
                for c in mine {
                    close_conn(&mut s, c, END_APP_GENERIC, "Listen socket closed");
                }
                ports_presence(s.listens.values())
            };
            net::set_presence("gns", kv);
            true
        }
        "SetConnectionUserData" fn set_user_data(_this: usize, h: u32, data: i64) -> bool {
            match crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get_mut(&h) {
                Some(c) => {
                    c.user_data = data;
                    true
                }
                None => false,
            }
        }
        "GetConnectionUserData" fn get_user_data(_this: usize, h: u32) -> i64 {
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map_or(-1, |c| c.user_data)
        }
        "SetConnectionName" fn set_name(_this: usize, h: u32, name: *const c_char) {
            if let Some(c) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get_mut(&h) {
                c.name = crate::sys::read::cstr(name as usize).unwrap_or_default();
            }
        }
        "GetConnectionName" fn get_name(_this: usize, h: u32, buf: *mut c_char, len: i32) -> bool {
            let Some(name) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map(|c| c.name.clone()) else { return false };
            if let Ok(n) = usize::try_from(len)
                && n > 0
                && let Some(dst) = (unsafe {
                    crate::sys::ffi::bounded_bytes_mut(buf as *mut u8, n.min(65536), 65536)
                })
            {
                text_into(dst, &name);
            }
            true
        }
        "SendMessageToConnection" fn send_message(_this: usize, h: u32, data: *const u8, len: u32, flags: i32, out: *mut i64) -> i32 {
            let Some(body) = (unsafe {
                crate::sys::ffi::bounded_bytes(data, len as usize, MAX_MESSAGE as usize)
            }) else {
                if !out.is_null() {
                    unsafe { *out = 0 };
                }
                return INVALID_PARAM;
            };
            let (r, number) = send(h, body, flags, 0);
            if !out.is_null() {
                unsafe { *out = number };
            }
            r
        }
        "SendMessageToConnection~4" fn send_message_4(this: usize, h: u32, data: *const u8, len: u32, flags: i32) -> i32 {
            unsafe { send_message(this, h, data, len, flags, std::ptr::null_mut()) }
        }
        "SendMessages" fn send_messages(_this: usize, n: i32, msgs: *const *mut Message, out: *mut i64, delete_failed: bool) {
            send_many(n, msgs, out, delete_failed);
        }
        "SendMessages~3" fn send_messages_3(_this: usize, n: i32, msgs: *const *mut Message, out: *mut i64) {
            send_many(n, msgs, out, true);
        }
        "FlushMessagesOnConnection" fn flush_messages(_this: usize, h: u32) -> i32 {
            if crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.contains_key(&h) { OK } else { INVALID_PARAM }
        }
        "ReceiveMessagesOnConnection" fn receive_on_connection(_this: usize, h: u32, out: *mut *mut Message, max: i32) -> i32 {
            receive_conn(h, out, max)
        }
        "ReceiveMessagesOnListenSocket~3" fn receive_on_listen(_this: usize, l: u32, out: *mut *mut Message, max: i32) -> i32 {
            if !crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").listens.contains_key(&l) {
                return -1;
            }
            receive(out, max, |s, c| s.conns.get(&c).is_some_and(|c| c.listen == l))
        }
        "ReceiveMessagesOnPollGroup" fn receive_on_poll_group(_this: usize, g: u32, out: *mut *mut Message, max: i32) -> i32 {
            if !crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").groups.contains(&g) {
                return -1;
            }
            receive(out, max, |s, c| s.conns.get(&c).is_some_and(|c| c.group == g))
        }
        "GetConnectionInfo" fn get_connection_info(_this: usize, h: u32, out: *mut ConnInfo) -> bool {
            let _ = my_steam_id();
            let Some(info) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map(info_of) else { return false };
            if !out.is_null() {
                unsafe { out.write(info) };
            }
            true
        }
        "GetConnectionRealTimeStatus" fn get_realtime_status(_this: usize, h: u32, out: *mut RealTimeStatus, lanes: i32, lane_out: *mut u8) -> i32 {
            let Some(state) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map(|c| c.state) else { return INVALID_PARAM };
            let lane_bytes = if !lane_out.is_null() && lanes > 0 {
                let Some(bytes) = (lanes as usize).checked_mul(64).filter(|&b| b <= isize::MAX as usize) else {
                    return INVALID_PARAM;
                };
                bytes
            } else {
                0
            };
            if !out.is_null() {
                unsafe { out.write(status_of(state)) };
            }
            // SteamNetConnectionRealTimeLaneStatus_t: 64 bytes each, all quiet.
            if lane_bytes > 0 {
                unsafe { std::ptr::write_bytes(lane_out, 0, lane_bytes) };
            }
            OK
        }
        /// The older SteamNetworkingQuickConnectionStatus shares the real-time status's
        /// fields up to the queue time; only that much is written.
        "GetQuickConnectionStatus~2" fn get_quick_status(_this: usize, h: u32, out: *mut u8) -> bool {
            let Some(state) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map(|c| c.state) else { return false };
            if !out.is_null() {
                let st = status_of(state);
                unsafe { std::ptr::copy_nonoverlapping(&st as *const RealTimeStatus as *const u8, out, 56) };
            }
            true
        }
        "GetDetailedConnectionStatus" fn get_detailed_status(_this: usize, h: u32, buf: *mut c_char, len: i32) -> i32 {
            let Some(c) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns.get(&h).map(|c| format!("PeerParty LAN connection on {} (state {})", c.socket, c.state)) else {
                return -1;
            };
            if buf.is_null() || len <= c.len() as i32 {
                return c.len() as i32 + 1;
            }
            let Some(dst) = (unsafe {
                crate::sys::ffi::bounded_bytes_mut(buf as *mut u8, (len as usize).min(65536), 65536)
            }) else {
                return c.len() as i32 + 1;
            };
            text_into(dst, &c);
            0
        }
        "GetListenSocketAddress" fn get_listen_address(_this: usize, h: u32, out: *mut IpAddr) -> bool {
            let Some(port) = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").listens.get(&h).and_then(|l| l.ip_port) else { return false };
            if !out.is_null() {
                let ip = std::net::IpAddr::V4(crate::steam::gs::local_ipv4());
                unsafe { std::ptr::write_unaligned(out, ip_addr(Some(ip), port)) };
            }
            true
        }
        "CreateSocketPair" | "CreateSocketPair~5" fn create_socket_pair(this: usize, a: *mut u32, b: *mut u32, _loopback: bool, ia: *const Identity, ib: *const Identity) -> bool {
            make_socket_pair(this, a, b, ia, ib)
        }
        "CreateSocketPair~3" fn create_socket_pair_3(this: usize, a: *mut u32, b: *mut u32, _loopback: bool) -> bool {
            make_socket_pair(this, a, b, std::ptr::null(), std::ptr::null())
        }
        "ConfigureConnectionLanes" fn configure_lanes(_this: usize, h: u32, n: i32, _p: *const i32, _w: *const u16) -> i32 {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let Some(c) = s.conns.get_mut(&h) else {
                return NO_CONNECTION;
            };
            if c.state != CONNECTED && c.state != CONNECTING {
                return INVALID_STATE;
            }
            if n <= 0 || n > MAX_LANES as i32 || (n as u16) < c.lanes {
                return INVALID_PARAM;
            }
            c.lanes = n as u16;
            OK
        }
        "GetIdentity" fn get_identity(this: usize, out: *mut Identity) -> bool {
            let id = local_id(crate::steam::obj::is_server(this));
            if !out.is_null() {
                unsafe { std::ptr::write_unaligned(out, steam_identity(id)) };
            }
            id != 0
        }
        "InitAuthentication" fn init_authentication(this: usize) -> i32 {
            let bit = if server_side(this) {
                PENDING_AUTH_SERVER
            } else {
                PENDING_AUTH_CLIENT
            };
            STATE.pending_ready.fetch_or(bit, Ordering::Release);
            AVAILABLE
        }
        "GetAuthenticationStatus" fn get_auth_status(_this: usize, out: *mut u8) -> i32 {
            // SteamNetAuthenticationStatus_t: availability, then a 256-byte message.
            if !out.is_null() {
                unsafe {
                    std::ptr::write_bytes(out, 0, 260);
                    *(out as *mut i32) = AVAILABLE;
                }
            }
            AVAILABLE
        }
        "CreatePollGroup" fn create_poll_group(_this: usize) -> u32 {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let g = new_handle(&mut s);
            s.groups.insert(g);
            g
        }
        "DestroyPollGroup" fn destroy_poll_group(_this: usize, g: u32) -> bool {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            if !s.groups.remove(&g) {
                return false;
            }
            for c in s.conns.values_mut().filter(|c| c.group == g) {
                c.group = 0;
            }
            true
        }
        "SetConnectionPollGroup" fn set_poll_group(_this: usize, h: u32, g: u32) -> bool {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            if g != 0 && !s.groups.contains(&g) {
                return false;
            }
            match s.conns.get_mut(&h) {
                Some(c) => {
                    c.group = g;
                    true
                }
                None => false,
            }
        }
        "RunCallbacks" fn run_callbacks(_this: usize) { let _ = std::panic::catch_unwind(crate::steam::lan::pump); }
    }
}

// ---- ISteamNetworkingMessages ----

fn session_conn_info(p: PeerId, state: i32) -> ConnInfo {
    let mut c = new_conn(
        Some(p),
        MSG_SOCKET.into(),
        0,
        0,
        ip_addr(lan().and_then(|l| l.peer_ip(p)), 0),
    );
    c.state = state;
    info_of(&c)
}

vtable_group! {
    pub fn messages() {
        "SendMessageToUser" fn send_to_user(_this: usize, who: *const Identity, data: *const u8, len: u32, flags: i32, channel: i32) -> i32 {
            crate::steam::gs::note_join_activity();
            let (Some(peer), Some(lan)) = (unsafe { peer_of_identity(who) }, lan()) else { return NO_CONNECTION };
            if len > MAX_MESSAGE {
                return LIMIT_EXCEEDED;
            }
            let Some(body) = (unsafe {
                crate::sys::ffi::bounded_bytes(data, len as usize, MAX_MESSAGE as usize)
            }) else {
                return INVALID_PARAM;
            };
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").sessions.insert(peer);
            let body = crate::steam::lan::ids_out(peer, body);
            lan.send(peer, MSG_SOCKET, channel as u8, &body, flags & SEND_RELIABLE != 0, true, true);
            OK
        }
        "ReceiveMessagesOnChannel" fn receive_on_channel(_this: usize, channel: i32, out: *mut *mut Message, max: i32) -> i32 {
            let Some(lan) = lan() else { return 0 };
            if out.is_null() || max <= 0 {
                return 0;
            }
            let mut n = 0;
            while n < max {
                let Some(mut p) = lan.receive_where(Some(channel as u8), |s| s == MSG_SOCKET) else { break };
                crate::steam::lan::ids_in(p.peer, &mut p.data);
                let flags = if p.ordered { SEND_RELIABLE } else { 0 };
                unsafe {
                    *out.add(n as usize) =
                        hand_out(p.data, 0, steam_id(p.peer), channel, 0, 0, 0, flags);
                }
                n += 1;
            }
            n
        }
        "AcceptSessionWithUser" fn accept_session(_this: usize, who: *const Identity) -> bool {
            match (unsafe { peer_of_identity(who) }, lan()) {
                (Some(p), Some(lan)) => {
                    crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").sessions.insert(p);
                    lan.accept(p, MSG_SOCKET);
                    true
                }
                _ => false,
            }
        }
        "CloseSessionWithUser" fn close_session(_this: usize, who: *const Identity) -> bool {
            match (unsafe { peer_of_identity(who) }, lan()) {
                (Some(p), Some(lan)) => {
                    let had = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").sessions.remove(&p);
                    if had {
                        log!("steam-lan CloseSessionWithUser {}: the game ends its messages session; the link as it did: {}", steam_id(p), lan.describe_link(p));
                    }
                    lan.close(p, Some(MSG_SOCKET));
                    true
                }
                _ => false,
            }
        }
        "CloseChannelWithUser" fn close_channel(_this: usize, who: *const Identity, _channel: i32) -> bool { unsafe { peer_of_identity(who) }.is_some() }
        "GetSessionConnectionInfo" fn session_info(_this: usize, who: *const Identity, info: *mut ConnInfo, status: *mut RealTimeStatus) -> i32 {
            let Some(p) = (unsafe { peer_of_identity(who) }) else { return NONE };
            let state = if crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").sessions.contains(&p) { CONNECTED } else { NONE };
            unsafe {
                if !info.is_null() {
                    info.write(session_conn_info(p, state));
                }
                if !status.is_null() {
                    status.write(status_of(state));
                }
            }
            state
        }
    }
}

// ---- ISteamNetworkingUtils ----

/// SteamRelayNetworkStatus_t, all available.
fn relay_bytes() -> Vec<u8> {
    let mut b = vec![0u8; 16 + 256];
    b[0..4].copy_from_slice(&AVAILABLE.to_le_bytes());
    b[8..12].copy_from_slice(&AVAILABLE.to_le_bytes());
    b[12..16].copy_from_slice(&AVAILABLE.to_le_bytes());
    b
}

fn pending_relay_bits(server: bool, server_used: bool) -> u8 {
    let mut bits = if server {
        PENDING_RELAY_SERVER
    } else {
        PENDING_RELAY_CLIENT
    };
    // `ISteamNetworkingUtils` is a process-global singleton (`server == false`), so when a
    // game server is active also queue its relay callback.
    if server_used {
        bits |= PENDING_RELAY_SERVER;
    }
    bits
}

vtable_group! {
    pub fn utils() {
        "GetRelayNetworkStatus" fn relay_status(this: usize, out: *mut u8) -> i32 {
            if !out.is_null() {
                let b = relay_bytes();
                unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), out, b.len()) };
            } else {
                // `InitRelayNetworkAccess()` is an inline helper that calls
                // `GetRelayNetworkStatus(nullptr)`: queue a status callback on the next tick.
                let bits = pending_relay_bits(
                    server_side(this),
                    STATE.server_used.load(Ordering::Relaxed),
                );
                STATE.pending_ready.fetch_or(bits, Ordering::Release);
            }
            AVAILABLE
        }
        "GetLocalPingLocation" fn local_ping_location(_this: usize, out: *mut u8) -> f32 {
            if !out.is_null() {
                unsafe { std::ptr::write_bytes(out, 0, 512) };
            }
            1.0
        }
        "EstimatePingTimeBetweenTwoLocations" fn ping_between(_this: usize, _a: *const u8, _b: *const u8) -> i32 { 1 }
        "EstimatePingTimeFromLocalHost" fn ping_from_here(_this: usize, _a: *const u8) -> i32 { 1 }
        "ConvertPingLocationToString" fn ping_location_string(_this: usize, _loc: *const u8, buf: *mut c_char, len: i32) {
            if let Ok(n) = usize::try_from(len)
                && n > 0
                && let Some(dst) = (unsafe {
                    crate::sys::ffi::bounded_bytes_mut(buf as *mut u8, n.min(65536), 65536)
                })
            {
                text_into(dst, "lan");
            }
        }
        "ParsePingLocationString" fn parse_ping_location(_this: usize, _s: *const c_char, out: *mut u8) -> bool {
            if !out.is_null() {
                unsafe { std::ptr::write_bytes(out, 0, 512) };
            }
            true
        }
        "CheckPingDataUpToDate" fn ping_up_to_date(this: usize, age: f32) -> bool {
            // `ISteamNetworkingUtils::InitRelayNetworkAccess()` inlines to
            // `CheckPingDataUpToDate(1e10f)` in Valve's headers.
            if age >= 1e9 {
                let bits = pending_relay_bits(
                    server_side(this),
                    STATE.server_used.load(Ordering::Relaxed),
                );
                STATE.pending_ready.fetch_or(bits, Ordering::Release);
            }
            true
        }
        "GetPingToDataCenter" fn ping_to_data_center(_this: usize, _pop: u32, via: *mut u32) -> i32 {
            if !via.is_null() {
                unsafe { *via = 0 };
            }
            1
        }
        "GetDirectPingToPOP" fn ping_to_pop(_this: usize, _pop: u32) -> i32 { 1 }
        "GetLocalTimestamp" fn local_timestamp(_this: usize) -> i64 { now_us() }
        /// Callback functions for our objects (or global ones) are kept here; everything
        /// else, and the global ones too, still goes to Steam.
        "SetConfigValue" fn set_config_value(this: usize, value: i32, scope: i32, obj: isize, kind: i32, arg: *const u8) -> bool {
            if (CB_STATUS..=CB_SESSION_FAILED).contains(&value) && kind == CONFIG_PTR {
                let f = if arg.is_null() {
                    0
                } else {
                    unsafe { std::ptr::read_unaligned(arg as *const usize) }
                };
                let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                let h = obj as u32;
                match scope {
                    SCOPE_GLOBAL => {
                        s.global.insert(value, f);
                    }
                    SCOPE_LISTEN => {
                        if let Some(l) = s.listens.get_mut(&h) {
                            if value == CB_STATUS {
                                l.status_cb = f;
                            }
                            return true;
                        }
                    }
                    SCOPE_CONNECTION => {
                        if let Some(c) = s.conns.get_mut(&h) {
                            if value == CB_STATUS {
                                c.status_cb = f;
                            }
                            return true;
                        }
                    }
                    _ => {}
                }
            } else if value == CONFIG_USER_DATA
                && (kind == CONFIG_INT64 || kind == CONFIG_INT32 || arg.is_null())
            {
                let v = (!arg.is_null()).then(|| unsafe {
                    if kind == CONFIG_INT32 {
                        i64::from(std::ptr::read_unaligned(arg as *const i32))
                    } else {
                        std::ptr::read_unaligned(arg as *const i64)
                    }
                });
                let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
                let h = obj as u32;
                match scope {
                    SCOPE_GLOBAL => {
                        s.default_user_data = v;
                    }
                    SCOPE_LISTEN => {
                        if let Some(l) = s.listens.get_mut(&h) {
                            l.user_data = v;
                            return true;
                        }
                    }
                    SCOPE_CONNECTION => {
                        if let Some(c) = s.conns.get_mut(&h) {
                            let Some(v) = v else {
                                return false;
                            };
                            c.user_data = v;
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            call_real!(this, "SetConfigValue", fn(i32, i32, isize, i32, *const u8) -> bool, true, value, scope, obj, kind, arg)
        }
    }
}

// ---- LAN events ----

/// The game-side callback for `which`, set globally, or 0 for Steam's callback.
fn global_cb(which: i32) -> usize {
    crate::steam::lock_sdk(&STATE.inner, "steam.gns.s")
        .global
        .get(&which)
        .copied()
        .unwrap_or(0)
}

fn post(which: i32, id: i32, data: Vec<u8>) {
    post_to(false, which, id, data);
}

/// `post`, for the game server's dispatch when `server`.
fn post_to(server: bool, which: i32, id: i32, mut data: Vec<u8>) {
    let f = global_cb(which);
    if f != 0 {
        let f: unsafe extern "C" fn(*mut u8) = unsafe { std::mem::transmute(f) };
        unsafe { f(data.as_mut_ptr()) };
    } else {
        crate::steam::inject_to(server, id, data);
    }
}

fn auth_bytes() -> Vec<u8> {
    let mut auth = vec![0u8; 260];
    auth[..4].copy_from_slice(&AVAILABLE.to_le_bytes());
    auth
}

fn announce_ready(server: bool) {
    post_to(server, CB_RELAY, RELAY_STATUS, relay_bytes());
    post_to(server, CB_AUTH, AUTH_STATUS, auth_bytes());
}

/// Resets game-server GNS state when the local game server logs off or shuts down so a
/// restarted listen server in the same process receives ready callbacks again and stale
/// server listen sockets don't linger.
fn cleanup_server(s: &mut State) -> bool {
    let conns: Vec<u32> = s
        .conns
        .iter()
        .filter(|(_, c)| c.server)
        .map(|(h, _)| *h)
        .collect();
    for h in conns {
        close_conn(s, h, END_APP_GENERIC, "server shut down");
    }
    let had_ip = s.listens.values().any(|l| l.server && l.ip_port.is_some());
    s.listens.retain(|_, l| !l.server);
    had_ip
}

pub fn on_server_shutdown() {
    STATE.server_used.store(false, Ordering::Relaxed);
    STATE.server_announced.store(false, Ordering::Relaxed);
    STATE.pending_ready.fetch_and(
        !(PENDING_AUTH_SERVER | PENDING_RELAY_SERVER),
        Ordering::AcqRel,
    );
    let kv = {
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        cleanup_server(&mut s).then(|| ports_presence(s.listens.values()))
    };
    if let Some(kv) = kv {
        net::set_presence("gns", kv);
    }
}

/// Runs from the game's Steam dispatch: close reasons that arrived, then status
/// changes waiting for the game.
pub fn tick() {
    let mut announced_client = false;
    if !STATE.announced.load(Ordering::Relaxed)
        && (crate::steam::obj::seen("SteamNetworkingSockets").is_some()
            || crate::steam::obj::seen("SteamNetworkingUtils").is_some())
    {
        STATE.announced.store(true, Ordering::Relaxed);
        announce_ready(false);
        announced_client = true;
    }
    // A dedicated server never fetches the game's interfaces: tell its own dispatch.
    let mut announced_server = false;
    if STATE.server_used.load(Ordering::Relaxed)
        && !STATE.server_announced.swap(true, Ordering::Relaxed)
    {
        announce_ready(true);
        announced_server = true;
    }
    let mut pending = STATE.pending_ready.swap(0, Ordering::AcqRel);
    if announced_client {
        pending &= !(PENDING_AUTH_CLIENT | PENDING_RELAY_CLIENT);
    }
    if announced_server {
        pending &= !(PENDING_AUTH_SERVER | PENDING_RELAY_SERVER);
    }
    let relay_client = pending & PENDING_RELAY_CLIENT != 0;
    let relay_server = pending & PENDING_RELAY_SERVER != 0;
    if relay_client && relay_server && global_cb(CB_RELAY) != 0 {
        post_to(false, CB_RELAY, RELAY_STATUS, relay_bytes());
    } else {
        if relay_client {
            post_to(false, CB_RELAY, RELAY_STATUS, relay_bytes());
        }
        if relay_server {
            post_to(true, CB_RELAY, RELAY_STATUS, relay_bytes());
        }
    }
    if pending & PENDING_AUTH_CLIENT != 0 {
        post_to(false, CB_AUTH, AUTH_STATUS, auth_bytes());
    }
    if pending & PENDING_AUTH_SERVER != 0 {
        post_to(true, CB_AUTH, AUTH_STATUS, auth_bytes());
    }
    if let Some(lan) = lan() {
        while let Some(p) = lan.receive_where(Some(CONTROL), |s| s.starts_with(PREFIX)) {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let h = s
                .conns
                .iter()
                .find(|(_, c)| c.peer == Some(p.peer) && c.socket.as_str() == p.socket.as_ref())
                .map(|(h, _)| *h);
            if let Some(h) = h
                && p.data.len() >= 4
                && let Some(c) = s.conns.get_mut(&h)
            {
                c.end_reason = i32::from_le_bytes(p.data[..4].try_into().unwrap());
                c.end_debug = String::from_utf8_lossy(&p.data[4..]).into_owned();
            }
        }
    }
    retry_waiting();
    flush();
}

pub fn on_event(ev: &Event) {
    match ev {
        Event::ChanRequest { peer, socket } if socket.starts_with(PREFIX) => {
            incoming(*peer, socket)
        }
        Event::ChanOpen { peer, socket } if socket.starts_with(PREFIX) => {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            if let Some(h) = find(&s, *peer, socket) {
                set_state(&mut s, h, CONNECTED);
            }
        }
        Event::ChanClosed {
            peer,
            socket,
            reason,
        } if socket.starts_with(PREFIX) => {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let Some(h) = find(&s, *peer, socket) else {
                return;
            };
            let Some(c) = s.conns.get_mut(&h) else { return };
            let (state, end) = match reason {
                CloseReason::Lost => (PROBLEM, END_REMOTE_TIMEOUT),
                _ if c.state == CONNECTING && c.listen == 0 => (CLOSED_BY_PEER, END_NO_CONNECTION),
                _ => (CLOSED_BY_PEER, END_APP_GENERIC),
            };
            if c.end_reason == 0 {
                c.end_reason = end;
            }
            set_state(&mut s, h, state);
        }
        Event::ChanRequest { peer, socket } if socket == MSG_SOCKET => {
            log!("steam-lan messages session request from {peer}");
            post(
                CB_SESSION_REQUEST,
                SESSION_REQUEST,
                bytes(&steam_identity(steam_id(*peer))),
            );
        }
        Event::ChanClosed {
            peer,
            socket,
            reason,
        } if socket == MSG_SOCKET => {
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s")
                .sessions
                .remove(peer);
            if matches!(reason, CloseReason::Lost) {
                log!(
                    "steam-lan messages session with {} failed: PeerParty lost the player (SteamNetworkingMessagesSessionFailed_t to the game)",
                    steam_id(*peer)
                );
                let mut info = session_conn_info(*peer, PROBLEM);
                info.end_reason = END_REMOTE_TIMEOUT;
                post(CB_SESSION_FAILED, SESSION_FAILED, bytes(&info));
            }
        }
        Event::PeerLeft(peer) => {
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s")
                .sessions
                .remove(peer);
        }
        _ => {}
    }
}

fn find(s: &State, peer: PeerId, socket: &str) -> Option<u32> {
    s.conns
        .iter()
        .find(|(_, c)| c.peer == Some(peer) && c.socket == socket)
        .map(|(h, _)| *h)
}

/// A LAN player connecting to one of our listen sockets: a Connecting connection
/// until the game accepts it, or turned away if nothing listens there.
fn incoming(peer: PeerId, socket: &str) {
    let Some(lan) = lan() else { return };
    let mut parts = socket[PREFIX.len()..].split(':');
    let (kind, port) = (
        parts.next().unwrap_or(""),
        parts.next().and_then(|p| p.parse::<i64>().ok()),
    );
    let prefer_server = if kind == "p2p" && parts.next() == Some("gs") {
        Some(true)
    } else {
        None
    };
    let _ = my_steam_id();
    let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
    let listen = port.and_then(|p| find_local_listen(&s, kind, p, prefer_server, true));
    let Some((listen, cb, listen_user_data, server)) = listen else {
        drop(s);
        log!("steam-lan gns {peer} asked for {socket}; nothing listens there");
        lan.close(peer, Some(socket));
        return;
    };
    let cb = if cb != 0 {
        cb
    } else {
        s.global.get(&CB_STATUS).copied().unwrap_or(0)
    };
    let addr = ip_addr(
        lan.peer_ip(peer),
        if kind == "ip" {
            port.unwrap_or(0) as u16
        } else {
            0
        },
    );
    let h = new_handle(&mut s);
    let mut c = new_conn(Some(peer), socket.into(), listen, cb, addr);
    c.user_data = listen_user_data.or(s.default_user_data).unwrap_or(-1);
    c.server = server;
    s.conns.insert(h, c);
    set_state(&mut s, h, CONNECTING);
    log!(
        "steam-lan gns incoming {h:#x} from {peer} on {socket}{}",
        if server { " (game server)" } else { "" }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ip_connection_goes_to_the_listener_it_names_or_to_nobody() {
        let (a, b, c) = (PeerId([1; 16]), PeerId([2; 16]), PeerId([3; 16]));
        let l = |peer, exact, at_ip| Listener { peer, exact, at_ip };
        assert_eq!(choose_listener(&[]), None);
        assert_eq!(
            choose_listener(&[l(a, true, false)]),
            Some(a),
            "the only one"
        );
        assert_eq!(
            choose_listener(&[l(a, true, false), l(b, true, true)]),
            Some(b),
            "the one at the address"
        );
        assert_eq!(
            choose_listener(&[l(a, false, true), l(b, true, true)]),
            Some(b),
            "on that very port first"
        );
        assert_eq!(
            choose_listener(&[l(a, true, false), l(b, true, false)]),
            None,
            "two, nothing to tell them apart"
        );
        assert_eq!(
            choose_listener(&[l(a, false, false), l(b, true, false)]),
            Some(b),
            "an announced port beats a chosen one"
        );
        assert_eq!(
            choose_listener(&[l(a, false, false)]),
            Some(a),
            "a port of the system's choosing, alone"
        );
        assert_eq!(
            choose_listener(&[l(a, false, false), l(c, false, false)]),
            None
        );
    }

    #[test]
    fn structs_have_steams_layout() {
        assert_eq!(size_of::<Identity>(), 136);
        assert_eq!(size_of::<IpAddr>(), 18);
        assert_eq!(size_of::<ConnInfo>(), 696);
        assert_eq!(std::mem::offset_of!(ConnInfo, listen), 144);
        assert_eq!(std::mem::offset_of!(ConnInfo, state), 176);
        assert_eq!(std::mem::offset_of!(ConnInfo, end_debug), 184);
        assert_eq!(std::mem::offset_of!(StatusChanged, info), 8);
        assert_eq!(size_of::<StatusChanged>(), 712);
        assert_eq!(size_of::<RealTimeStatus>(), 120);
        assert_eq!(std::mem::offset_of!(RealTimeStatus, queue_time), 48);
        assert_eq!(size_of::<ConfigValue>(), 16);
        let p = size_of::<usize>();
        assert_eq!(std::mem::offset_of!(Message, identity), p + 8);
        assert_eq!(std::mem::offset_of!(Message, conn_user_data), 152);
        assert_eq!(std::mem::offset_of!(Message, free_data), 176);
        assert_eq!(std::mem::offset_of!(Message, channel), 176 + 2 * p);
    }

    #[test]
    fn ipv4_round_trips_through_steams_mapped_form() {
        let a = ip_addr(Some("192.168.1.69".parse().unwrap()), 27015);
        assert_eq!(ipv4_of(&a), Some("192.168.1.69".parse().unwrap()));
        assert_eq!({ a.port }, 27015);
    }

    #[test]
    fn socket_pairs_carry_messages_between_their_ends() {
        let (mut a, mut b) = (0u32, 0u32);
        assert!(
            unsafe {
                create_socket_pair(0, &mut a, &mut b, true, std::ptr::null(), std::ptr::null())
            } != 0
        );
        assert_eq!(send(a, b"ping", SEND_RELIABLE, 0).0, OK);
        let mut out = [std::ptr::null_mut::<Message>(); 4];
        // Without a LAN, only the pair's own queue is read.
        let n = {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let c = s.conns.get_mut(&b).unwrap();
            let (data, lane, flags) = c.local.pop_front().unwrap();
            out[0] = hand_out(data, b, 0, 0, 1, 0, lane, flags);
            1
        };
        assert_eq!(n, 1);
        let m = unsafe { &*out[0] };
        assert_eq!(
            unsafe { std::slice::from_raw_parts(m.data, m.size as usize) },
            b"ping"
        );
        unsafe { (m.release.unwrap())(out[0]) };
    }

    /// A connection in the table, as `connect` or `incoming` would make it.
    fn add_conn(server: bool, remote_id: u64) -> u32 {
        add_conn_to(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            server,
            remote_id,
        )
    }

    /// `add_conn` under a lock the caller holds.
    fn add_conn_to(s: &mut State, server: bool, remote_id: u64) -> u32 {
        let h = new_handle(s);
        let mut c = new_conn(None, format!("{PREFIX}test:{h:x}"), 0, 0, IpAddr::default());
        c.server = server;
        c.remote_id = remote_id;
        s.conns.insert(h, c);
        set_state(s, h, CONNECTING);
        h
    }

    fn injected_for(h: u32) -> Vec<bool> {
        crate::steam::injected()
            .into_iter()
            .filter(|(id, _, data)| *id == STATUS_CHANGED && data[..4] == h.to_le_bytes())
            .map(|(_, server, _)| server)
            .collect()
    }

    #[test]
    fn a_game_servers_status_changes_go_to_its_own_dispatch() {
        // A Steamworks.NET dedicated server reads them on the game server's
        // pipe only: queued for the game's, it never accepted anyone.
        // Looked at under the lock they were queued under: tests run at once, and any
        // other's `flush` delivers these too (the outcome below is the same either way).
        let (srv, game) = {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            let (srv, game) = (add_conn_to(&mut s, true, 0), add_conn_to(&mut s, false, 0));
            assert!(
                s.pending
                    .iter()
                    .any(|(_, ev, server)| ev.conn == srv && *server)
            );
            assert!(
                s.pending
                    .iter()
                    .any(|(_, ev, server)| ev.conn == game && !*server)
            );
            (srv, game)
        };
        flush();
        // Classic dispatch in tests: the game server's registered callbacks get it.
        assert_eq!(injected_for(srv), vec![true]);
        assert_eq!(injected_for(game), vec![false]);
    }

    #[test]
    fn a_connection_to_a_game_server_shows_the_servers_steamid() {
        let gs = 0x0140_0000_0000_1234u64;
        let h = add_conn(false, gs);
        let info = info_of(&crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&h]);
        assert_eq!(unsafe { identity_steam_id(&info.identity) }, Some(gs));
        flush();
    }

    #[test]
    fn a_game_servers_ip_ports_are_announced_apart() {
        let l = |ip_port: Option<u16>, server| Listen {
            p2p_port: None,
            ip_port,
            status_cb: 0,
            user_data: None,
            server,
        };
        let ls = [l(Some(2456), true), l(Some(7777), false), l(None, true)];
        assert_eq!(
            ports_presence(ls.iter()),
            vec![
                (KEY_IP_PORTS.to_string(), "2456,7777".to_string()),
                (KEY_GS_IP_PORTS.to_string(), "2456".to_string()),
            ]
        );
        // No game server: exactly what older copies announce.
        assert_eq!(
            ports_presence(ls[1..2].iter()),
            vec![(KEY_IP_PORTS.to_string(), "7777".to_string())]
        );
        assert!(ports_presence([].iter()).is_empty());
        assert!(
            lists_port("2456,7777", 7777) && lists_port("0", 2456) && !lists_port("24560", 2456)
        );
    }

    #[test]
    fn unknown_objects_arent_game_server_interfaces() {
        assert!(!crate::steam::obj::is_server(0));
        assert!(!crate::steam::obj::is_server(0x1234));
    }

    #[test]
    fn in_process_loopback_ip_connect_accept_send_receive_and_close() {
        let port = 43540u16;
        let lh = listen(None, Some(port), CreateOpts::default(), false);
        let addr = ip_addr(
            Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
            port,
        );
        let hc = unsafe { connect_ip(0, &addr, 0, std::ptr::null()) };
        let hs = {
            let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            s.conns[&hc].pair.expect("loopback server handle")
        };
        assert_eq!(
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hc].state,
            CONNECTING
        );
        assert_eq!(
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs].state,
            CONNECTING
        );
        assert_eq!(
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs].listen,
            lh
        );
        assert_eq!(unsafe { accept_connection(0, hs) }, OK);
        assert_eq!(
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hc].state,
            CONNECTED
        );
        assert_eq!(
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs].state,
            CONNECTED
        );

        assert_eq!(send(hc, b"hello", SEND_RELIABLE, 0).0, OK);
        let mut out = [std::ptr::null_mut::<Message>(); 4];
        assert_eq!(receive(out.as_mut_ptr(), 4, |_, h| h == hs), 1);
        let m = unsafe { &*out[0] };
        assert_eq!(
            unsafe { std::slice::from_raw_parts(m.data, m.size as usize) },
            b"hello"
        );
        unsafe { (m.release.unwrap())(out[0]) };

        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hc,
            0,
            "done"
        ));
        assert_eq!(
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs].state,
            CLOSED_BY_PEER
        );
        assert!(
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs]
                .pair
                .is_none()
        );
        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hs,
            0,
            "done"
        ));
        crate::steam::lock_sdk(&STATE.inner, "steam.gns.s")
            .listens
            .remove(&lh);
        flush();
    }

    #[test]
    fn create_socket_pair_variants_are_registered() {
        let methods = sockets("SteamNetworkingSockets012");
        assert!(methods.iter().any(|(n, _)| *n == "CreateSocketPair~5"));
        assert!(methods.iter().any(|(n, _)| *n == "CreateSocketPair~3"));
    }

    #[test]
    fn server_shutdown_cleans_up_server_listens_and_connections() {
        let mut s = State::default();
        let ls = new_handle(&mut s);
        let lc = new_handle(&mut s);
        s.listens.insert(
            ls,
            Listen {
                p2p_port: Some(27099),
                ip_port: Some(33540),
                status_cb: 0,
                user_data: None,
                server: true,
            },
        );
        s.listens.insert(
            lc,
            Listen {
                p2p_port: None,
                ip_port: Some(33541),
                status_cb: 0,
                user_data: None,
                server: false,
            },
        );
        let hc = connect_loopback(
            &mut s,
            format!("{PREFIX}ip:33540:test"),
            CreateOpts::default(),
            IpAddr::default(),
            false,
            0,
            ls,
            0,
            None,
            true,
        );
        let hs = s.conns[&hc].pair.unwrap();
        assert!(cleanup_server(&mut s));
        assert!(!s.listens.contains_key(&ls));
        assert!(s.listens.contains_key(&lc));
        assert!(!s.conns.contains_key(&hs));
        assert_eq!(s.conns[&hc].state, CLOSED_BY_PEER);
    }

    #[test]
    fn send_message_and_send_many_reject_invalid_buffers_without_reading() {
        let mut msg_num = 99i64;
        assert_eq!(
            unsafe { send_message(0, 1, std::ptr::null(), 4, SEND_RELIABLE, &mut msg_num) },
            INVALID_PARAM
        );
        assert_eq!(msg_num, 0);

        msg_num = 99;
        assert_eq!(
            unsafe {
                send_message(
                    0,
                    1,
                    std::ptr::null(),
                    MAX_MESSAGE + 1,
                    SEND_RELIABLE,
                    &mut msg_num,
                )
            },
            INVALID_PARAM
        );
        assert_eq!(msg_num, 0);

        let mk = |size: i32| Message {
            data: std::ptr::null_mut(),
            size,
            conn: 1,
            identity: steam_identity(0),
            conn_user_data: 0,
            time: 0,
            number: 0,
            free_data: None,
            release: None,
            channel: 0,
            flags: SEND_RELIABLE,
            user_data: 0,
            lane: 0,
            pad: 0,
        };
        let mut null_msg = mk(4);
        let mut neg_msg = mk(-1);
        let mut oversized_msg = mk((MAX_MESSAGE + 1) as i32);
        let msgs: [*mut Message; 3] = [&mut null_msg, &mut neg_msg, &mut oversized_msg];
        let mut out = [0i64; 3];
        send_many(3, msgs.as_ptr(), out.as_mut_ptr(), false);
        assert_eq!(out, [-(INVALID_PARAM as i64); 3]);
    }

    #[test]
    fn receive_conn_fast_path_and_multi_conn_receive_behave_consistently() {
        let mut out = [std::ptr::null_mut::<Message>(); 4];
        assert_eq!(receive_conn(999_999, out.as_mut_ptr(), 4), -1);

        let port = 43542u16;
        let lh = listen(None, Some(port), CreateOpts::default(), false);
        let addr = ip_addr(
            Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
            port,
        );
        let hc = unsafe { connect_ip(0, &addr, 0, std::ptr::null()) };
        let hs = {
            let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            s.conns[&hc].pair.expect("loopback server handle")
        };
        assert_eq!(unsafe { accept_connection(0, hs) }, OK);

        // Empty local queue returns 0 without error on both paths.
        assert_eq!(receive_conn(hs, out.as_mut_ptr(), 4), 0);
        assert_eq!(receive_conn(hs, std::ptr::null_mut(), 4), 0);
        assert_eq!(receive_conn(hs, out.as_mut_ptr(), 0), 0);
        assert_eq!(
            receive(out.as_mut_ptr(), 4, |s, c| s
                .conns
                .get(&c)
                .is_some_and(|c| c.listen == lh)),
            0
        );

        // Multi-message burst on receive_conn drains in order and increments received.
        assert_eq!(send(hc, b"m1", SEND_RELIABLE, 0).0, OK);
        assert_eq!(send(hc, b"m2", SEND_RELIABLE, 0).0, OK);
        assert_eq!(receive_conn(hs, out.as_mut_ptr(), 4), 2);
        for (i, want) in [b"m1".as_slice(), b"m2".as_slice()].iter().enumerate() {
            let m = unsafe { &*out[i] };
            assert_eq!(
                unsafe { std::slice::from_raw_parts(m.data, m.size as usize) },
                *want
            );
            assert_eq!(m.number, (i + 1) as i64);
            unsafe { (m.release.unwrap())(out[i]) };
        }
        assert_eq!(
            crate::steam::lock_sdk(&STATE.inner, "steam.gns.s").conns[&hs].received,
            2
        );

        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hc,
            0,
            "done"
        ));
        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hs,
            0,
            "done"
        ));
        crate::steam::lock_sdk(&STATE.inner, "steam.gns.s")
            .listens
            .remove(&lh);
        flush();
    }

    #[test]
    fn explicit_init_auth_and_relay_queue_pending_callbacks() {
        STATE.pending_ready.store(0, Ordering::Release);
        let mut buf = [0u8; 16 + 256];
        assert_eq!(unsafe { relay_status(0, buf.as_mut_ptr()) }, AVAILABLE);
        assert_eq!(
            STATE.pending_ready.load(Ordering::Acquire) & PENDING_RELAY_CLIENT,
            0,
            "non-null GetRelayNetworkStatus poll should not queue a callback"
        );
        assert_eq!(unsafe { relay_status(0, std::ptr::null_mut()) }, AVAILABLE);
        assert_ne!(
            STATE.pending_ready.load(Ordering::Acquire) & PENDING_RELAY_CLIENT,
            0,
            "null GetRelayNetworkStatus (InitRelayNetworkAccess) queues a callback"
        );
        assert_eq!(unsafe { init_authentication(0) }, AVAILABLE);
        assert_ne!(
            STATE.pending_ready.load(Ordering::Acquire) & PENDING_AUTH_CLIENT,
            0,
            "InitAuthentication queues a callback"
        );
        STATE.pending_ready.store(0, Ordering::Release);
        assert_eq!(unsafe { ping_up_to_date(0, 60.0) }, 1);
        assert_eq!(
            STATE.pending_ready.load(Ordering::Acquire) & PENDING_RELAY_CLIENT,
            0,
            "regular ping-age poll should not queue a relay callback"
        );
        assert_eq!(unsafe { ping_up_to_date(0, 1e10) }, 1);
        assert_ne!(
            STATE.pending_ready.load(Ordering::Acquire) & PENDING_RELAY_CLIENT,
            0,
            "InitRelayNetworkAccess (1e10f sentinel) queues a relay callback"
        );
        STATE.pending_ready.store(0, Ordering::Release);
        assert_eq!(pending_relay_bits(false, false), PENDING_RELAY_CLIENT);
        assert_eq!(
            pending_relay_bits(false, true),
            PENDING_RELAY_CLIENT | PENDING_RELAY_SERVER
        );
        assert_eq!(pending_relay_bits(true, false), PENDING_RELAY_SERVER);
    }

    #[test]
    fn configure_lanes_and_send_messages_propagate_lane() {
        let mut a = 0u32;
        let mut b = 0u32;
        assert!(
            unsafe {
                create_socket_pair(0, &mut a, &mut b, true, std::ptr::null(), std::ptr::null())
            } != 0
        );

        // Default is 1 lane (lane 0 only); invalid lane counts and unknown handles are rejected.
        assert_eq!(send(a, b"bad", SEND_RELIABLE, 1).0, INVALID_PARAM);
        assert_eq!(
            unsafe { configure_lanes(0, 999_999, 2, std::ptr::null(), std::ptr::null()) },
            NO_CONNECTION
        );
        assert_eq!(
            unsafe { configure_lanes(0, a, 0, std::ptr::null(), std::ptr::null()) },
            INVALID_PARAM
        );
        assert_eq!(
            unsafe { configure_lanes(0, a, -1, std::ptr::null(), std::ptr::null()) },
            INVALID_PARAM
        );
        assert_eq!(
            unsafe {
                configure_lanes(
                    0,
                    a,
                    (MAX_LANES as i32) + 1,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            INVALID_PARAM
        );
        assert_eq!(
            unsafe { configure_lanes(0, a, 4, std::ptr::null(), std::ptr::null()) },
            OK
        );

        let mut p0 = *b"lane0";
        let mut p2 = *b"lane2";
        let mut p4 = *b"lane4";
        let mk = |buf: &mut [u8], lane: u16| Message {
            data: buf.as_mut_ptr(),
            size: buf.len() as i32,
            conn: a,
            identity: steam_identity(0),
            conn_user_data: 0,
            time: 0,
            number: 0,
            free_data: None,
            release: None,
            channel: 0,
            flags: SEND_RELIABLE,
            user_data: 0,
            lane,
            pad: 0,
        };
        let mut m0 = mk(&mut p0, 0);
        let mut m2 = mk(&mut p2, 2);
        let mut m4 = mk(&mut p4, 4);
        let msgs: [*mut Message; 3] = [&mut m0, &mut m2, &mut m4];
        let mut results = [0i64; 3];
        send_many(3, msgs.as_ptr(), results.as_mut_ptr(), false);
        assert!(results[0] > 0);
        assert!(results[1] > results[0]);
        assert_eq!(results[2], -(INVALID_PARAM as i64));

        // Receive via receive_conn and verify lane propagation.
        let mut out = [std::ptr::null_mut::<Message>(); 4];
        assert_eq!(receive_conn(b, out.as_mut_ptr(), 4), 2);
        let r0 = unsafe { &*out[0] };
        let r1 = unsafe { &*out[1] };
        assert_eq!(r0.lane, 0);
        assert_eq!(
            unsafe { std::slice::from_raw_parts(r0.data, r0.size as usize) },
            b"lane0"
        );
        assert_eq!(r1.lane, 2);
        assert_eq!(
            unsafe { std::slice::from_raw_parts(r1.data, r1.size as usize) },
            b"lane2"
        );
        unsafe {
            (r0.release.unwrap())(out[0]);
            (r1.release.unwrap())(out[1]);
        }

        // Also verify multi-conn receive() preserves lane.
        assert_eq!(send(a, b"lane3", SEND_RELIABLE, 3).0, OK);
        assert_eq!(receive(out.as_mut_ptr(), 4, |_, h| h == b), 1);
        let r2 = unsafe { &*out[0] };
        assert_eq!(r2.lane, 3);
        assert_eq!(
            unsafe { std::slice::from_raw_parts(r2.data, r2.size as usize) },
            b"lane3"
        );
        unsafe { (r2.release.unwrap())(out[0]) };

        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            a,
            0,
            "done"
        ));
        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            b,
            0,
            "done"
        ));
        flush();
    }

    #[test]
    fn socket_pair_assigns_peer_identities_and_propagates_reliable_flag() {
        let id1 = 0x0110_0001_0000_0001u64;
        let id2 = 0x0110_0001_0000_0002u64;
        let p1 = steam_identity(id1);
        let p2 = steam_identity(id2);
        let (mut a, mut b) = (0u32, 0u32);
        assert!(unsafe { create_socket_pair(0, &mut a, &mut b, false, &p1, &p2) } != 0);

        {
            let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            assert_eq!(
                unsafe { identity_steam_id(&info_of(&s.conns[&a]).identity) },
                Some(id1),
                "pPeerIdentity1 is the remote identity observed by connection 1"
            );
            assert_eq!(
                unsafe { identity_steam_id(&info_of(&s.conns[&b]).identity) },
                Some(id2),
                "pPeerIdentity2 is the remote identity observed by connection 2"
            );
        }

        // Reliable vs unreliable flag propagation on received messages.
        assert_eq!(send(a, b"rel", SEND_RELIABLE, 0).0, OK);
        assert_eq!(send(a, b"unrel", 0, 0).0, OK);
        let mut out = [std::ptr::null_mut::<Message>(); 4];
        assert_eq!(receive_conn(b, out.as_mut_ptr(), 4), 2);
        let m0 = unsafe { &*out[0] };
        let m1 = unsafe { &*out[1] };
        assert_eq!(m0.flags, SEND_RELIABLE);
        assert_eq!(m1.flags, 0);
        unsafe {
            (m0.release.unwrap())(out[0]);
            (m1.release.unwrap())(out[1]);
        }

        // Closing with reason 0 normalizes to END_APP_GENERIC on the peer.
        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            a,
            0,
            ""
        ));
        {
            let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            assert_eq!(s.conns[&b].state, CLOSED_BY_PEER);
            assert_eq!(s.conns[&b].end_reason, END_APP_GENERIC);
        }
        // ConfigureConnectionLanes rejects closed connections with INVALID_STATE.
        assert_eq!(
            unsafe { configure_lanes(0, b, 2, std::ptr::null(), std::ptr::null()) },
            INVALID_STATE
        );
        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            b,
            0,
            ""
        ));
        flush();
    }

    #[test]
    fn configure_lanes_rejects_reducing_lane_count() {
        let (mut a, mut b) = (0u32, 0u32);
        assert!(
            unsafe {
                create_socket_pair(0, &mut a, &mut b, false, std::ptr::null(), std::ptr::null())
            } != 0
        );
        assert_eq!(
            unsafe { configure_lanes(0, a, 4, std::ptr::null(), std::ptr::null()) },
            OK
        );
        assert_eq!(
            unsafe { configure_lanes(0, a, 2, std::ptr::null(), std::ptr::null()) },
            INVALID_PARAM
        );
        assert_eq!(
            unsafe { configure_lanes(0, a, 4, std::ptr::null(), std::ptr::null()) },
            OK
        );
        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            a,
            0,
            ""
        ));
        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            b,
            0,
            ""
        ));
        flush();
    }

    #[test]
    fn connection_user_data_option_applies_at_creation_and_set_config_value() {
        let port = 43544u16;
        let listen_opt = ConfigValue {
            value: CONFIG_USER_DATA,
            kind: CONFIG_INT64,
            data: 777i64 as u64,
        };
        let addr = ip_addr(
            Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
            port,
        );
        let lh = unsafe { create_listen_ip(0, &addr, 1, &listen_opt) };
        let client_opt = ConfigValue {
            value: CONFIG_USER_DATA,
            kind: CONFIG_INT64,
            data: 4242i64 as u64,
        };
        let hc = unsafe { connect_ip(0, &addr, 1, &client_opt) };
        let hs = {
            let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            assert_eq!(s.conns[&hc].user_data, 4242);
            let hs = s.conns[&hc].pair.expect("loopback server handle");
            assert_eq!(s.conns[&hs].user_data, 777);
            assert!(
                s.pending
                    .iter()
                    .any(|(_, ev, _)| ev.conn == hc && ev.info.user_data == 4242),
                "initial Connecting callback carries pOptions user_data"
            );
            assert!(
                s.pending
                    .iter()
                    .any(|(_, ev, _)| ev.conn == hs && ev.info.user_data == 777),
                "incoming Connecting callback inherits listen user_data"
            );
            hs
        };

        // SetConfigValue updates connection user_data and rejects clearing (null) at conn scope.
        let updated = 9001i64;
        assert_eq!(
            unsafe {
                set_config_value(
                    0,
                    CONFIG_USER_DATA,
                    SCOPE_CONNECTION,
                    hc as isize,
                    CONFIG_INT64,
                    &updated as *const i64 as *const u8,
                )
            },
            1
        );
        assert_eq!(unsafe { get_user_data(0, hc) }, 9001);
        // Int32 coercion matches Valve's AssignConfigValueTyped(int64*) (used by
        // SetConnectionConfigValueInt32 / SetGlobalConfigValueInt32).
        let updated_i32 = -42i32;
        assert_eq!(
            unsafe {
                set_config_value(
                    0,
                    CONFIG_USER_DATA,
                    SCOPE_CONNECTION,
                    hc as isize,
                    CONFIG_INT32,
                    &updated_i32 as *const i32 as *const u8,
                )
            },
            1
        );
        assert_eq!(unsafe { get_user_data(0, hc) }, -42);
        let opt_i32 = ConfigValue {
            value: CONFIG_USER_DATA,
            kind: CONFIG_INT32,
            data: (-7i32 as u32) as u64,
        };
        assert_eq!(unsafe { read_create_opts(1, &opt_i32) }.user_data, Some(-7));
        assert_eq!(
            unsafe {
                set_config_value(
                    0,
                    CONFIG_USER_DATA,
                    SCOPE_CONNECTION,
                    hc as isize,
                    CONFIG_INT64,
                    std::ptr::null(),
                )
            },
            0
        );

        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hc,
            0,
            ""
        ));
        assert!(close_conn(
            &mut crate::steam::lock_sdk(&STATE.inner, "steam.gns.s"),
            hs,
            0,
            ""
        ));
        crate::steam::lock_sdk(&STATE.inner, "steam.gns.s")
            .listens
            .remove(&lh);
        flush();
    }

    #[test]
    fn is_local_ip_recognizes_own_virtual_ip() {
        let own_vip = std::net::Ipv4Addr::new(10, 240, 0, 1);
        let other_vip = std::net::Ipv4Addr::new(10, 240, 0, 2);
        let physical = std::net::Ipv4Addr::new(192, 168, 1, 50);
        let pub_ip = u32::from(std::net::Ipv4Addr::new(192, 168, 1, 99));

        assert!(is_local_ip_with(
            std::net::Ipv4Addr::LOCALHOST,
            Some(own_vip),
            physical,
            0
        ));
        assert!(is_local_ip_with(
            std::net::Ipv4Addr::UNSPECIFIED,
            Some(own_vip),
            physical,
            0
        ));
        assert!(is_local_ip_with(own_vip, Some(own_vip), physical, 0));
        assert!(!is_local_ip_with(other_vip, Some(own_vip), own_vip, 0));
        assert!(is_local_ip_with(physical, None, physical, 0));
        assert!(is_local_ip_with(
            std::net::Ipv4Addr::new(192, 168, 1, 99),
            Some(own_vip),
            own_vip,
            pub_ip
        ));
    }

    #[test]
    fn loopback_socket_pair_enforces_local_queue_cap() {
        let (mut a, mut b) = (0u32, 0u32);
        assert!(
            unsafe {
                create_socket_pair(0, &mut a, &mut b, true, std::ptr::null(), std::ptr::null())
            } != 0
        );
        for _ in 0..MAX_LOCAL_QUEUE {
            assert_eq!(send(a, b"x", SEND_RELIABLE, 0).0, OK);
        }
        assert_eq!(send(a, b"overflow", SEND_RELIABLE, 0), (LIMIT_EXCEEDED, 0));
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        close_conn(&mut s, a, END_APP_GENERIC, "test");
        close_conn(&mut s, b, END_APP_GENERIC, "test");
    }

    #[test]
    fn peer_left_and_clean_msg_close_clear_message_sessions() {
        let p1 = PeerId([0x41; 16]);
        let p2 = PeerId([0x42; 16]);
        {
            let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
            s.sessions.insert(p1);
            s.sessions.insert(p2);
        }
        on_event(&Event::PeerLeft(p1));
        on_event(&Event::ChanClosed {
            peer: p2,
            socket: MSG_SOCKET.to_string(),
            reason: CloseReason::ByPeer,
        });
        let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        assert!(!s.sessions.contains(&p1));
        assert!(!s.sessions.contains(&p2));
    }

    #[test]
    fn resolve_online_peer_rejects_disconnected_cached_peer() {
        let lan = Lan::start(peerparty_core::Options {
            game: "test-gns-online".into(),
            identity: peerparty_core::Identity::ephemeral("self"),
            discovery_port: 0,
            extra_targets: Vec::new(),
            log: |_| {},
            internet: None,
            public: None,
            lan_discovery: false,
            public_voice: None,
        })
        .expect("start");
        let me = lan.me();
        let departed = PeerId([0x77; 16]);
        assert_eq!(resolve_online_peer(Some(me), Some(&lan)), Some(me));
        assert_eq!(resolve_online_peer(Some(departed), Some(&lan)), None);
        assert_eq!(resolve_online_peer(None, Some(&lan)), None);
        assert_eq!(resolve_online_peer(Some(me), None), None);
    }

    #[test]
    fn text_into_handles_empty_and_multibyte_truncation() {
        let mut empty = [0u8; 0];
        text_into(&mut empty, "hello");

        let mut one = [0xAAu8; 1];
        text_into(&mut one, "hello");
        assert_eq!(one, [0]);

        // "a😀b" is 1 + 4 + 1 = 6 UTF-8 bytes; a 5-byte buffer fits at most 4 payload bytes,
        // so the 4-byte emoji must not be split and only "a\0" is written.
        let mut buf = [0xAAu8; 5];
        text_into(&mut buf, "a😀b");
        let nul = buf.iter().position(|b| *b == 0).expect("nul");
        assert_eq!(std::str::from_utf8(&buf[..nul]).expect("valid utf8"), "a");

        // A 6-byte buffer fits "a😀" (5 bytes) + NUL.
        let mut buf6 = [0xAAu8; 6];
        text_into(&mut buf6, "a😀b");
        let nul6 = buf6.iter().position(|b| *b == 0).expect("nul");
        assert_eq!(
            std::str::from_utf8(&buf6[..nul6]).expect("valid utf8"),
            "a😀"
        );
    }

    #[test]
    fn flush_bounds_reentrant_callbacks_and_skips_closed_handles() {
        use std::sync::atomic::AtomicUsize;

        static TEST_STATE: LazyLock<Mutex<State>> = LazyLock::new(init_gns_state);
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        static CLOSED_HITS: AtomicUsize = AtomicUsize::new(0);
        static LIVE_HITS: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn requeue_cb(ev: *mut StatusChanged) {
            RUNS.fetch_add(1, Ordering::Relaxed);
            let h = unsafe { (*ev).conn };
            let mut s = crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s");
            let next = s.conns.get(&h).map(|c| {
                if c.state == CONNECTING {
                    CONNECTED
                } else {
                    CONNECTING
                }
            });
            if let Some(next) = next {
                set_state(&mut s, h, next);
            }
        }

        unsafe extern "C" fn close_self_cb(ev: *mut StatusChanged) {
            CLOSED_HITS.fetch_add(1, Ordering::Relaxed);
            let h = unsafe { (*ev).conn };
            crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s")
                .conns
                .remove(&h);
        }

        unsafe extern "C" fn live_cb(_ev: *mut StatusChanged) {
            LIVE_HITS.fetch_add(1, Ordering::Relaxed);
        }

        // 1. Re-entrant callback loop is bounded to MAX_FLUSH_ROUNDS per tick.
        let h_loop = {
            let mut s = crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s");
            let h = new_handle(&mut s);
            let c = new_conn(
                None,
                format!("{PREFIX}test:{h:x}"),
                0,
                requeue_cb as *const () as usize,
                IpAddr::default(),
            );
            s.conns.insert(h, c);
            set_state(&mut s, h, CONNECTING);
            h
        };
        flush_state(&TEST_STATE);
        assert_eq!(RUNS.load(Ordering::Relaxed), MAX_FLUSH_ROUNDS);
        {
            let mut s = crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s");
            assert_eq!(s.pending.len(), 1);
            s.conns.remove(&h_loop);
            s.pending.clear();
        }

        // 2. Closing a handle inside a callback skips subsequent queued events for that handle
        //    while still delivering events for other live handles in the same round.
        {
            let mut s = crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s");
            let h_close = new_handle(&mut s);
            let c_close = new_conn(
                None,
                format!("{PREFIX}test:{h_close:x}"),
                0,
                close_self_cb as *const () as usize,
                IpAddr::default(),
            );
            s.conns.insert(h_close, c_close);
            set_state(&mut s, h_close, CONNECTING);
            set_state(&mut s, h_close, CONNECTED);

            let h_live = new_handle(&mut s);
            let c_live = new_conn(
                None,
                format!("{PREFIX}test:{h_live:x}"),
                0,
                live_cb as *const () as usize,
                IpAddr::default(),
            );
            s.conns.insert(h_live, c_live);
            set_state(&mut s, h_live, CONNECTING);
        }
        flush_state(&TEST_STATE);
        assert_eq!(CLOSED_HITS.load(Ordering::Relaxed), 1);
        assert_eq!(LIVE_HITS.load(Ordering::Relaxed), 1);
        assert!(
            crate::steam::lock_sdk(&TEST_STATE, "steam.gns.s")
                .pending
                .is_empty()
        );
    }
}
