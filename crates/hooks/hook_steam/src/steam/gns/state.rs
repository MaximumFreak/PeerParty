//! Shared state, constants, and helper routines for Steamworks GNS (`ISteamNetworkingSockets`
//! and `ISteamNetworkingMessages`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Instant;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lan, PeerId};

use crate::log;
use crate::net;
use crate::steam::lan::{bytes, cached_my_steam_id, steam_id_cached};

use super::types::{ConfigValue, ConnInfo, IpAddr, StatusChanged, steam_identity};

pub(in crate::steam) const PREFIX: &str = "steam:gns:";
pub(in crate::steam) const MSG_SOCKET: &str = "steam:msg";
/// Data messages map GNS lane `0..=254` onto LAN channel `0..=254`; channel 255 carries
/// close reasons (`CONTROL`).
pub(in crate::steam) const CONTROL: u8 = 255;
pub(in crate::steam) const MAX_LANES: u16 = CONTROL as u16;
pub(in crate::steam) const KEY_IP_PORTS: &str = "peerparty:gns:ip";
/// The ones of those a game server listens on (also in KEY_IP_PORTS, for older peers):
/// a connection to one is to the game server's SteamID, not the player's.
pub(in crate::steam) const KEY_GS_IP_PORTS: &str = "peerparty:gns:gsip";

pub(in crate::steam) const STATUS_CHANGED: i32 = 1221;
pub(in crate::steam) const AUTH_STATUS: i32 = 1222;
pub(in crate::steam) const SESSION_REQUEST: i32 = 1251;
pub(in crate::steam) const SESSION_FAILED: i32 = 1252;
pub(in crate::steam) const RELAY_STATUS: i32 = 1281;

// ESteamNetworkingConfigValue
pub(in crate::steam) const CONFIG_USER_DATA: i32 = 40;
pub(in crate::steam) const CB_STATUS: i32 = 201;
pub(in crate::steam) const CB_AUTH: i32 = 202;
pub(in crate::steam) const CB_RELAY: i32 = 203;
pub(in crate::steam) const CB_SESSION_REQUEST: i32 = 204;
pub(in crate::steam) const CB_SESSION_FAILED: i32 = 205;
pub(in crate::steam) const CONFIG_INT32: i32 = 1;
pub(in crate::steam) const CONFIG_INT64: i32 = 2;
pub(in crate::steam) const CONFIG_PTR: i32 = 5;
pub(in crate::steam) const SCOPE_GLOBAL: i32 = 1;
pub(in crate::steam) const SCOPE_LISTEN: i32 = 3;
pub(in crate::steam) const SCOPE_CONNECTION: i32 = 4;

// ESteamNetworkingConnectionState
pub(in crate::steam) const NONE: i32 = 0;
pub(in crate::steam) const CONNECTING: i32 = 1;
pub(in crate::steam) const CONNECTED: i32 = 3;
pub(in crate::steam) const CLOSED_BY_PEER: i32 = 4;
pub(in crate::steam) const PROBLEM: i32 = 5;

// EResult
pub(in crate::steam) const OK: i32 = 1;
pub(in crate::steam) const NO_CONNECTION: i32 = 3;
pub(in crate::steam) const INVALID_PARAM: i32 = 8;
pub(in crate::steam) const INVALID_STATE: i32 = 11;
pub(in crate::steam) const LIMIT_EXCEEDED: i32 = 25;

pub(in crate::steam) const AVAILABLE: i32 = 100;
pub(in crate::steam) const SEND_RELIABLE: i32 = 8;
pub(in crate::steam) const MAX_MESSAGE: u32 = 512 * 1024;
pub(in crate::steam) const END_APP_GENERIC: i32 = 1000;
pub(in crate::steam) const END_REMOTE_TIMEOUT: i32 = 4001;
pub(in crate::steam) const END_NO_CONNECTION: i32 = 5010;

pub(super) struct Conn {
    pub(super) peer: Option<PeerId>,
    pub(super) socket: Arc<str>,
    pub(super) listen: u32,
    pub(super) state: i32,
    pub(super) end_reason: i32,
    pub(super) end_debug: String,
    pub(super) user_data: i64,
    pub(super) name: String,
    pub(super) group: u32,
    pub(super) status_cb: usize,
    pub(super) sent: i64,
    pub(super) received: i64,
    pub(super) addr: IpAddr,
    /// The other end of a socket pair, and what it sent us: `(payload, lane, send_flags)`.
    pub(super) pair: Option<u32>,
    pub(super) local: VecDeque<(Vec<u8>, u16, i32)>,
    /// Number of configured lanes (`ConfigureConnectionLanes`; default 1, max `MAX_LANES`).
    pub(super) lanes: u16,
    /// Made through a game server's interface: its status changes go to the game
    /// server's dispatch, and it is the game server's SteamID at our end.
    pub(super) server: bool,
    /// The SteamID at the other end when that is not the LAN player's own (a game
    /// server they host), else 0.
    pub(super) remote_id: u64,
    /// A connection made before anyone was found there, and when it gives up.
    pub(super) waiting: Option<(Wait, Instant)>,
}

/// Who a connection made too early waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::steam) enum Wait {
    /// ConnectByIPAddress: someone listening on the port (at the IP, if one was given).
    Ip(Option<std::net::Ipv4Addr>, u16),
    /// ConnectP2P: a SteamID whose player (or game server) isn't known yet.
    Steam(u64),
}

pub(in crate::steam) struct Listen {
    pub(super) p2p_port: Option<i32>,
    pub(super) ip_port: Option<u16>,
    pub(super) status_cb: usize,
    pub(super) user_data: Option<i64>,
    /// A game server's: what connects to it is the game server's too.
    pub(super) server: bool,
}

#[derive(Default)]
pub(in crate::steam) struct State {
    pub(super) conns: HashMap<u32, Conn>,
    pub(super) listens: HashMap<u32, Listen>,
    pub(super) groups: HashSet<u32>,
    pub(super) next: u32,
    /// Callback functions set globally (ESteamNetworkingConfigValue -> function).
    pub(super) global: HashMap<i32, usize>,
    /// Global default `ConnectionUserData` (overrides `-1` for new connections).
    pub(super) default_user_data: Option<i64>,
    /// Status changes waiting for the game's dispatch.
    /// (callback, change, for the game server's dispatch)
    pub(super) pending: VecDeque<(usize, StatusChanged, bool)>,
    /// Messages sessions the game has heard about, by peer.
    pub(super) sessions: HashSet<PeerId>,
    /// FIFO insertion order for `sessions`.
    pub(super) session_order: VecDeque<PeerId>,
}

pub(super) const MAX_SESSIONS: usize = 256;

impl State {
    pub(super) fn track_session(&mut self, peer: PeerId) {
        if self.sessions.contains(&peer) {
            return;
        }
        while self.sessions.len() >= MAX_SESSIONS {
            let Some(oldest) = self.session_order.pop_front() else {
                break;
            };
            self.sessions.remove(&oldest);
        }
        self.sessions.insert(peer);
        self.session_order.push_back(peer);
    }

    pub(super) fn remove_session(&mut self, peer: &PeerId) {
        if self.sessions.remove(peer) {
            self.session_order.retain(|p| p != peer);
        }
    }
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
    pub(super) inner: LazyLock<Mutex<State>>,
    pub(super) announced: AtomicBool,
    /// A game server's sockets interface is in use; `server_announced` once it has been told
    /// the relay network and authentication are ready.
    pub(super) server_used: AtomicBool,
    pub(super) server_announced: AtomicBool,
    /// Explicit `InitAuthentication` / `InitRelayNetworkAccess` (`GetRelayNetworkStatus(null)`)
    /// requests queued for the next `tick()`, avoiding synchronous reentrancy into game callbacks.
    pub(super) pending_ready: AtomicU8,
    pub(super) start: OnceLock<Instant>,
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
    for _ in 0..65_536 {
        s.next = s.next.wrapping_add(1);
        let h = 0x5050_0000 | (s.next & 0xffff);
        if !s.conns.contains_key(&h) && !s.listens.contains_key(&h) && !s.groups.contains(&h) {
            return h;
        }
    }
    0
}

pub(super) fn now_us() -> i64 {
    STATE.start.get_or_init(Instant::now).elapsed().as_micros() as i64 + 1_000_000
}

pub(super) fn text_into(dst: &mut [u8], s: &str) {
    crate::sys::ffi::copy_cstr_slice(dst, s);
}

#[derive(Clone, Copy, Default)]
pub(in crate::steam) struct CreateOpts {
    pub(super) status_cb: usize,
    pub(super) user_data: Option<i64>,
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
    if c.name.is_empty() {
        text_into(&mut info.description, &format!("LAN {}", c.socket));
    } else {
        text_into(&mut info.description, &c.name);
    }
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
    const MAX_PENDING_EVENTS: usize = 4096;
    if s.pending.len() >= MAX_PENDING_EVENTS {
        s.pending.pop_front();
    }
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
    socket: impl Into<Arc<str>>,
    listen: u32,
    status_cb: usize,
    addr: IpAddr,
) -> Conn {
    Conn {
        peer,
        socket: socket.into(),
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
