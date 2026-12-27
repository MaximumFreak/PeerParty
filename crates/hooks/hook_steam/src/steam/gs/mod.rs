//! Steam game servers and the server browser on the LAN, following Valve's Steamworks
//! documentation and headers for ISteamGameServer and ISteamMatchmakingServers.
//!
//! A game server (`SteamGameServer_Init` plus ISteamGameServer, in a listen server's own
//! process or a dedicated server's) is a LAN lobby in namespace "steam.server" that it
//! owns: its name, map, ports, tags, rules and players are the lobby's attributes,
//! updated as the game sets them. Logging on succeeds at once (`SteamServersConnected_t`,
//! an insecure `GSPolicyResponse_t`) with a LAN game server SteamID, and players on the
//! LAN pass its auth checks. The server's SteamID is in its host's presence
//! ("PeerParty:gs"), so P2P packets and networking-sockets connections to it reach that
//! host.
//!
//! ISteamMatchmakingServers lists those lobbies: the Internet, LAN and Friends lists
//! all give the LAN's servers (Favorites, History and Spectator lists come back empty),
//! with the request's filters applied here. Ping, player and rules queries are
//! answered from the same adverts. A server's address is its host's LAN address and
//! its game port, so the game's own connection goes straight to it.
//!
//! A dedicated server with its own exe meets clients only under the same game key: its
//! exe's name less a "_server" ending does that (mygame_server -> mygame), or start it
//! with `PEERPARTY_GAME=<the client exe's name>`.
//!
//! Its networking-sockets connections (ISteamGameServerNetworkingSockets) are the game
//! server's: their status changes go to the game server's dispatch, they are the game
//! server's SteamID at its end, and a client's connection to it (by its SteamID, or by
//! IP to a port it listens on) sees that SteamID too.
//!
//! A server is listed once the game asks for it (`SetAdvertiseServerActive(true)`, or
//! the old `EnableHeartbeats`), or, for a game that never says, once it has a name: a
//! game server that only exists for Steam's sign-in (a crossplay server reached through
//! another service) isn't listed, so it doesn't show as a second, nameless entry.
//!
//! The host's presence carries the server's game port and name too, and whether it is
//! listed, so the overlay lists a dedicated server by its name, and its Join hands the
//! game Steam's own "join this server" request (`GameServerChangeRequested_t`) with the
//! server's address: its LAN address when it is listed on Steam, else the address its
//! PlayFab lobby advertises for that port (a crossplay server's, which a game looks up
//! through PlayFab).

use peerparty_core::sync::traced::Mutex;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::c_char;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};

use crate::sys::detour::DetourSlot;
use peerparty_core::{Attr, Event, Lan, Lobby, PeerId, Permission, Query, Value};

use crate::log;
use crate::net;
use crate::steam::lan::{bytes, peer_of, steam_id};
use crate::steam::obj::call_real;
use crate::sys::pe::Export;
use crate::sys::vtable::vmethod;

mod advert;
mod browser;
mod server;
#[cfg(test)]
mod tests;

use advert::hosted_by;
pub(crate) use advert::note_join_activity;
pub use advert::{is_server_invite, join_server, note_join_socket, server_invite, tick};
pub use browser::{browser, finish_empty, on_event};
pub use server::{attach, server};

pub const NS: &str = "steam.server";
pub(super) const MAX_SERVER_LISTS: usize = 64;
pub(super) const MAX_BROWSER_QUERIES: usize = 256;
pub(super) const MAX_HOSTS: usize = 256;
const KEY_GS: &str = "peerparty:gs";
/// The game port of the server in `KEY_GS`.
const KEY_GS_PORT: &str = "peerparty:gsport";
/// "1" while the server in `KEY_GS` is listed on the (LAN) Steam server browser.
const KEY_GS_LISTED: &str = "peerparty:gslisted";

const GAME_SERVER_CHANGE_REQUESTED: i32 = 332;

const STEAM_SERVERS_CONNECTED: i32 = 101;
const STEAM_SERVERS_DISCONNECTED: i32 = 103;
const GS_POLICY_RESPONSE: i32 = 115;
const VALIDATE_AUTH_TICKET_RESPONSE: i32 = 143;
const GS_CLIENT_APPROVE: i32 = 201;

/// How often a changed advert goes out, at most.
const ADVERT_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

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

#[repr(C, packed)]
struct ClientApprove {
    steam_id: u64,
    owner: u64,
}

/// Steam's GameServerChangeRequested_t.
#[repr(C)]
struct ChangeServer {
    server: [u8; 64],
    password: [u8; 64],
}

#[repr(C)]
struct PolicyResponse {
    secure: u8,
}

#[repr(C)]
struct Disconnected {
    result: i32,
}

/// Steam's SteamIPAddress_t (#pragma pack(push, 1)): 16-byte address union (host-order
/// IPv4 in the first 4 bytes, or 16-byte network-order IPv6) followed by ESteamIPType
/// (0 = IPv4, 1 = IPv6).
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct SteamIpAddress {
    addr: [u8; 16],
    kind: i32,
}

const _: () =
    assert!(std::mem::offset_of!(SteamIpAddress, kind) == 16 && size_of::<SteamIpAddress>() == 20);

impl SteamIpAddress {
    pub fn ipv4(ip: u32) -> Self {
        let mut addr = [0u8; 16];
        addr[..4].copy_from_slice(&ip.to_ne_bytes());
        Self { addr, kind: 0 }
    }
}

fn local_ipv4_with(
    own_virtual_ip: Option<std::net::Ipv4Addr>,
    fallback: impl FnOnce() -> std::net::Ipv4Addr,
) -> std::net::Ipv4Addr {
    own_virtual_ip.unwrap_or_else(fallback)
}

/// Host's virtual LAN IPv4 when split-screen virtual LAN is active, otherwise its LAN IPv4
/// address via a non-sending UDP route probe, or loopback when offline or in loopback-only
/// test mode.
pub(crate) fn local_ipv4() -> std::net::Ipv4Addr {
    local_ipv4_with(crate::net::vlan::own_virtual_ip(), || {
        *STATE.local_ipv4.get_or_init(|| {
            if peerparty_core::loopback_only() {
                return std::net::Ipv4Addr::LOCALHOST;
            }
            std::net::UdpSocket::bind("0.0.0.0:0")
                .and_then(|s| {
                    s.connect("192.0.2.1:9")?;
                    s.local_addr()
                })
                .ok()
                .and_then(|a| match a.ip() {
                    std::net::IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => {
                        Some(ip)
                    }
                    _ => None,
                })
                .unwrap_or(std::net::Ipv4Addr::LOCALHOST)
        })
    })
}

/// Host-order IPv4 reported by ISteamGameServer::GetPublicIP (0 before logon).
pub fn public_ip_v4() -> u32 {
    let st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
    let Some(s) = st.server.as_ref().filter(|s| s.logged_on) else {
        return 0;
    };
    if s.ip != 0 {
        return s.ip;
    }
    u32::from(local_ipv4())
}

/// Steam's gameserveritem_t. CSteamID is byte-packed in Steam's headers, so it follows
/// the tags directly.
#[repr(C)]
#[derive(Clone)]
pub struct ServerItem {
    connection_port: u16,
    query_port: u16,
    ip: u32,
    ping: i32,
    had_response: bool,
    do_not_refresh: bool,
    game_dir: [u8; 32],
    map: [u8; 32],
    description: [u8; 64],
    app_id: u32,
    players: i32,
    max_players: i32,
    bots: i32,
    password: bool,
    secure: bool,
    last_played: u32,
    version: i32,
    name: [u8; 64],
    tags: [u8; 128],
    steam_id: [u8; 8],
    friends_now: i32,
    friends_total: i32,
}

const _: () = assert!(std::mem::offset_of!(ServerItem, app_id) == 144);
const _: () = assert!(std::mem::offset_of!(ServerItem, name) == 172);
const _: () = assert!(std::mem::offset_of!(ServerItem, steam_id) == 364);
const _: () = assert!(size_of::<ServerItem>() == 380);

#[repr(C)]
struct KeyValue {
    key: [u8; 256],
    value: [u8; 256],
}

/// Our game server, from Init and the ISteamGameServer setters.
#[derive(Default, Clone)]
struct Server {
    id: u64,
    ip: u32,
    game_port: u16,
    query_port: u16,
    spectator_port: u16,
    version: String,
    product: String,
    description: String,
    mod_dir: String,
    dedicated: bool,
    max_players: i32,
    bots: i32,
    name: String,
    map: String,
    password: bool,
    spectator_name: String,
    region: String,
    tags: String,
    game_data: String,
    rules: BTreeMap<String, String>,
    /// Steam id -> (name, score).
    players: BTreeMap<u64, (String, u32)>,
    logged_on: bool,
    /// What the game asked for; unset means listed once it has a name (`listed`).
    advertise: Option<bool>,
}

struct State {
    server: Option<Server>,
    /// The advert's core lobby id while it's up.
    advert: Option<String>,
    dirty: bool,
    last_advert: Option<std::time::Instant>,
    /// Browser requests and server queries by handle.
    lists: HashMap<usize, List>,
    queries: HashMap<i32, ServerQuery>,
    queries_order: VecDeque<i32>,
    /// Server SteamID -> host, from adverts seen.
    hosts: HashMap<u64, PeerId>,
    hosts_order: VecDeque<u64>,
}

impl State {
    fn record_query(&mut self, id: i32, query: ServerQuery) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.queries,
            &mut self.queries_order,
            id,
            query,
            MAX_BROWSER_QUERIES,
            false,
        );
    }

    fn remove_query(&mut self, id: i32) -> Option<ServerQuery> {
        let q = self.queries.remove(&id);
        if q.is_some() {
            self.queries_order.retain(|k| *k != id);
        }
        q
    }

    fn record_host(&mut self, sid: u64, owner: PeerId) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.hosts,
            &mut self.hosts_order,
            sid,
            owner,
            MAX_HOSTS,
            false,
        );
    }
}

struct List {
    kind: ListKind,
    filters: Vec<(String, String)>,
    response: usize,
    search: Option<u64>,
    #[expect(
        clippy::vec_box,
        reason = "Box keeps ServerItem pointers stable for Steamworks query callers"
    )]
    items: Vec<Box<ServerItem>>,
    refreshing: bool,
    generation: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ListKind {
    Internet,
    Lan,
    Friends,
    Favorites,
    History,
    Spectator,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueryKind {
    Ping,
    Players,
    Rules,
}

struct ServerQuery {
    kind: QueryKind,
    ip: u32,
    port: u16,
    response: usize,
    search: u64,
}

fn init_state() -> Mutex<State> {
    Mutex::new(
        "steam.gs.state",
        State {
            server: None,
            advert: None,
            dirty: false,
            last_advert: None,
            lists: HashMap::new(),
            queries: HashMap::new(),
            queries_order: VecDeque::new(),
            hosts: HashMap::new(),
            hosts_order: VecDeque::new(),
        },
    )
}

/// Detours armed on `steam_api`'s game server and pipe-getter exports.
struct GsDetours {
    server_pipe: DetourSlot<PipeFn>,
    client_pipe: DetourSlot<PipeFn>,
    client_pipe_old: DetourSlot<PipeFn>,
    init_v2: DetourSlot<server::InitV2Fn>,
    init: DetourSlot<server::InitFn>,
    init_legacy: DetourSlot<server::InitFn>,
    init_safe: DetourSlot<server::InitFn>,
    shutdown: DetourSlot<server::VoidFn>,
    run_callbacks: DetourSlot<server::VoidFn>,
    get_id: DetourSlot<server::IdFn>,
    bsecure: DetourSlot<server::BoolFn>,
}

impl GsDetours {
    const fn new() -> Self {
        Self {
            server_pipe: DetourSlot::new(),
            client_pipe: DetourSlot::new(),
            client_pipe_old: DetourSlot::new(),
            init_v2: DetourSlot::new(),
            init: DetourSlot::new(),
            init_legacy: DetourSlot::new(),
            init_safe: DetourSlot::new(),
            shutdown: DetourSlot::new(),
            run_callbacks: DetourSlot::new(),
            get_id: DetourSlot::new(),
            bsecure: DetourSlot::new(),
        }
    }
}

static DETOURS: GsDetours = GsDetours::new();

/// Lock-free hot-path counters, pipe export pointers, and status flags for game servers.
struct GsAtomics {
    next_handle: AtomicUsize,
    next_query: AtomicU64,
    /// `steam_api`'s `SteamGameServer_GetHSteamPipe`, for telling the server's dispatch apart.
    get_pipe: AtomicUsize,
    /// `steam_api`'s `SteamAPI_GetHSteamPipe` (or legacy `GetHSteamPipe`): the game's own pipe.
    get_client_pipe: AtomicUsize,
    /// The game is starting or running a game server (`SteamGameServer_Init`, until `Shutdown`).
    server_started: AtomicBool,
    /// Which pipe states have been logged (bit 0 without a game server, bit 1 with one).
    pipes_logged: AtomicU8,
    /// The game ran its game server's dispatch on its own pipe at least once (`server_dispatch`).
    shared_server_dispatch: AtomicBool,
    /// Fast-path mirror of `pending_join.is_some()` (`Acquire`/`Release`) to avoid locking on
    /// every Winsock/Steam call when no synthesized `+connect` watch is active.
    has_pending_join: AtomicBool,
    /// Lock-free mirror of the logged-on game server's SteamID (`0` when not logged on),
    /// updated under `STATE.inner` so callers such as `gns` never nest `gs` under another `SdkState` lock.
    logged_on_server_id: AtomicU64,
}

impl GsAtomics {
    const fn new() -> Self {
        Self {
            next_handle: AtomicUsize::new(0x5050_0001),
            next_query: AtomicU64::new(1),
            get_pipe: AtomicUsize::new(0),
            get_client_pipe: AtomicUsize::new(0),
            server_started: AtomicBool::new(false),
            pipes_logged: AtomicU8::new(0),
            shared_server_dispatch: AtomicBool::new(false),
            has_pending_join: AtomicBool::new(false),
            logged_on_server_id: AtomicU64::new(0),
        }
    }
}

/// Process-global Steam game server, server browser, and advert/join state.
///
/// # Lock ordering
/// Never hold any lock in `GsState` across calls into game response vtables (`browser::run`),
/// `steam_api` detours, or `Lan` network operations:
/// 1. `inner` — game server metadata, active advert ID, browser list requests, active server
///    queries, and known `server_id -> PeerId` hosts. `browser::refresh_list` may acquire
///    `pending_empty` (2) and `browser::on_event` may acquire `delivering` (3) briefly while
///    holding `inner`; never acquire `inner` while holding `pending_empty`, `delivering`,
///    `published`, or `pending_join`.
/// 2. `pending_empty` — empty browser list handles queued for completion on the next dispatch
///    (`finish_empty` drains `pending_empty` and drops it before locking `inner`).
/// 3. `delivering` — server query IDs currently delivering answers (`cancel_server_query`
///    drops `inner` before updating `delivering`).
/// 4. `published` — last presence tuple `(id, port, name, listed)` published for our server
///    (leaf lock).
/// 5. `pending_join` — active synthesized `+connect` watch; `atomics.has_pending_join`
///    mirrors `pending_join.is_some()` under this lock (leaf lock).
struct GsState {
    atomics: GsAtomics,
    local_ipv4: OnceLock<std::net::Ipv4Addr>,
    inner: LazyLock<Mutex<State>>,
    pending_empty: Mutex<Vec<(usize, u64)>>,
    delivering: Mutex<Vec<i32>>,
    published: Mutex<Option<(u64, u16, String, bool)>>,
    pending_join: Mutex<Option<advert::PendingJoin>>,
}

impl GsState {
    const fn new() -> Self {
        Self {
            atomics: GsAtomics::new(),
            local_ipv4: OnceLock::new(),
            inner: LazyLock::new(init_state),
            pending_empty: Mutex::new("steam.gs.pending_empty", Vec::new()),
            delivering: Mutex::new("steam.gs.delivering", Vec::new()),
            published: Mutex::new("steam.gs.published", None),
            pending_join: Mutex::new("steam.gs.pending_join", None),
        }
    }

    /// Resets all mutable game server, browser, and advert/join state for clean test isolation.
    #[cfg(test)]
    fn reset(&self) {
        {
            let mut st = crate::steam::lock_sdk(&self.inner, "steam.gs.inner");
            st.server = None;
            self.atomics.logged_on_server_id.store(0, Ordering::Release);
            st.advert = None;
            st.dirty = false;
            st.last_advert = None;
            st.lists.clear();
            st.queries.clear();
            st.queries_order.clear();
            st.hosts.clear();
            st.hosts_order.clear();
        }
        crate::sys::lock(&self.pending_empty).clear();
        crate::sys::lock(&self.delivering).clear();
        *crate::steam::lock_sdk(&self.published, "steam.gs.published") = None;
        {
            let mut pj = crate::steam::lock_sdk(&self.pending_join, "steam.gs.pending_join");
            *pj = None;
            self.atomics
                .has_pending_join
                .store(false, Ordering::Release);
        }
        self.atomics
            .next_handle
            .store(0x5050_0001, Ordering::Relaxed);
        self.atomics.next_query.store(1, Ordering::Relaxed);
        self.atomics.get_pipe.store(0, Ordering::Relaxed);
        self.atomics.get_client_pipe.store(0, Ordering::Relaxed);
        self.atomics.server_started.store(false, Ordering::Relaxed);
        self.atomics.pipes_logged.store(0, Ordering::Relaxed);
        self.atomics
            .shared_server_dispatch
            .store(false, Ordering::Relaxed);
    }
}

static STATE: GsState = GsState::new();

/// Which pipe getter this thread called last, until its dispatch loop ends: a game whose
/// game server shares its own pipe (manual dispatch: Steamworks.NET's
/// `RunFrame(isGameServer)`) asks for the server's pipe, then fetches the server's
/// callbacks, so that getter tells the two dispatches apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Asked {
    None,
    Client,
    Server,
}

struct PipeThread {
    asked: std::cell::Cell<Asked>,
    /// Set while PeerParty itself calls a getter (`call_pipe`): that isn't the game asking.
    own_ask: std::cell::Cell<bool>,
}

thread_local! {
    static PIPE_THREAD: PipeThread = const {
        PipeThread {
            asked: std::cell::Cell::new(Asked::None),
            own_ask: std::cell::Cell::new(false),
        }
    };
}

/// The game asked for a pipe (the getters' hooks).
fn asked(which: Asked) {
    PIPE_THREAD.with(|t| {
        if !t.own_ask.get() {
            t.asked.set(which);
        }
    });
}

fn lan() -> Option<&'static Lan> {
    net::lan()
}

fn s(p: *const c_char) -> String {
    crate::sys::read::cstr(p as usize).unwrap_or_default()
}

/// Changes our server, if there is one, and marks the advert for an update.
fn with_server(f: impl FnOnce(&mut Server)) {
    let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
    let st = &mut *st;
    let server = st.server.get_or_insert_with(Server::default);
    f(server);
    st.dirty = true;
}

/// The game server SteamID we're using, 0 before logging on.
pub fn my_server_id() -> u64 {
    STATE.atomics.logged_on_server_id.load(Ordering::Acquire)
}

/// The LAN host of game server `id` (us included).
pub fn host_of(id: u64) -> Option<PeerId> {
    if id == 0 {
        return None;
    }
    let lan = lan()?;
    if id == my_server_id() {
        return Some(lan.me());
    }
    if let Some(p) = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner")
        .hosts
        .get(&id)
        .copied()
    {
        return Some(p);
    }
    let found = lan
        .peers()
        .into_iter()
        .map(|(p, _)| p)
        .find(|p| server_id_of(*p) == Some(id));
    if let Some(p) = found {
        crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner")
            .hosts
            .insert(id, p);
    }
    found
}

/// The game server a LAN player hosts, from its presence. Only the id that player's
/// own servers get counts (`new_server_id`), so no one can pass as another's server.
pub fn server_id_of(peer: PeerId) -> Option<u64> {
    let lan = lan()?;
    if peer == lan.me() {
        return Some(my_server_id()).filter(|id| *id != 0);
    }
    lan.presence_value(peer, KEY_GS)
        .and_then(|v| v.parse().ok())
        .filter(|id| hosted_by(*id, peer))
}

/// Both deterministic game-server SteamIDs a peer can host (non-anonymous and anonymous).
/// Works even after `Event::PeerLeft` has already removed the peer's presence.
pub fn server_ids_of(peer: PeerId) -> [u64; 2] {
    [
        advert::new_server_id(peer, false),
        advert::new_server_id(peer, true),
    ]
}

/// Whether a SteamID is a game server on the LAN.
pub fn is_server(id: u64) -> bool {
    // Account type 3 (game server) or 4 (anonymous game server).
    matches!((id >> 52) & 0xf, 3 | 4) && host_of(id).is_some()
}

/// Whether the game is starting or running a game server (SteamGameServer_Init).
pub fn server_started() -> bool {
    STATE.atomics.server_started.load(Ordering::Relaxed)
}

/// Whether game server callbacks should also be delivered from `SteamAPI_RunCallbacks`:
/// true whenever `SteamGameServer_RunCallbacks` isn't hooked at its own address (e.g.
/// it shares `SteamAPI_RunCallbacks`'s code, was folded into a stub, or isn't exported).
pub fn piggyback_run_callbacks() -> bool {
    !DETOURS.run_callbacks.is_armed()
}

/// Whether SteamGameServer_RunCallbacks's own code carries PeerParty's hook.
pub fn run_callbacks_hooked() -> bool {
    DETOURS.run_callbacks.is_armed()
}

/// The game server's dispatch pipe, once the game has started a game server.
pub fn server_pipe() -> Option<i32> {
    let started = STATE.atomics.server_started.load(Ordering::Relaxed);
    let bit = if started { 2 } else { 1 };
    let log_now = STATE.atomics.pipes_logged.fetch_or(bit, Ordering::Relaxed) & bit == 0;
    if !started && !log_now {
        return None;
    }
    let server = call_pipe(&STATE.atomics.get_pipe);
    let pick = pick_server_pipe(started, server, call_pipe(&STATE.atomics.get_client_pipe));
    if log_now {
        let client = call_pipe(&STATE.atomics.get_client_pipe);
        let verdict = match (started, pick) {
            (_, Some(_)) => "the game server's dispatch",
            (false, None) => "no game server started, so all callbacks go to the game",
            (true, None) => {
                "not a separate pipe: the game server's callbacks go to a dispatch that asked for the server's pipe first, the rest to the game"
            }
        };
        log!("steam-lan pipes: game {client}, game server {server} ({verdict})");
    }
    pick
}

/// Which pipe is the game server's: none until the game starts a game server, and never
/// the game's own pipe (0 = unknown) or 0.
fn pick_server_pipe(started: bool, server: i32, client: i32) -> Option<i32> {
    if !started || server == 0 || server == client {
        return None;
    }
    Some(server)
}

/// Whether `pipe` is the game server's here: its own pipe, or the game's when the two
/// are one and this thread asked for the server's last.
fn server_side(pipe: i32) -> (bool, bool) {
    if server_pipe() == Some(pipe) {
        return (true, false);
    }
    let shared = STATE.atomics.server_started.load(Ordering::Relaxed)
        && call_pipe(&STATE.atomics.get_pipe) == pipe;
    (
        shared_server_dispatch(shared, PIPE_THREAD.with(|t| t.asked.get())),
        true,
    )
}

/// Whether an interface the game fetches on `pipe` (ISteamClient's `getter`) is its game
/// server's: Steamworks.NET asks for the server's pipe, then fetches the server's
/// interfaces, and on a shared pipe that's the only sign of it.
pub fn for_server(pipe: i32, getter: &str) -> bool {
    let (server, shared) = server_side(pipe);
    if server && shared {
        crate::log::throttled_key(("steam-lan shared-pipe getter", getter), 1, |_| {
            log!(
                "steam-lan {getter} on the game's own pipe ({pipe}) right after it asked for the game server's: the game server's interface"
            )
        });
    }
    server
}

/// Whether a manual dispatch fetching from `pipe` is the game server's (`server_side`).
pub fn server_dispatch(pipe: i32) -> bool {
    let (server, shared) = server_side(pipe);
    if !server || !shared {
        return server;
    }
    if !STATE
        .atomics
        .shared_server_dispatch
        .swap(true, Ordering::Relaxed)
    {
        log!(
            "steam-lan the game dispatches its game server's callbacks on its own pipe ({pipe}): they go to the dispatch that asks for the server's pipe first"
        );
    }
    true
}

/// `server_dispatch` on the game's own pipe: a started server sharing it, and the last
/// pipe this thread asked for was the server's.
fn shared_server_dispatch(shared: bool, asked: Asked) -> bool {
    shared && asked == Asked::Server
}

/// A manual dispatch loop ran dry: the next one says again whose it is (a game that
/// asked for the server's pipe once, at start, doesn't make every later one the server's).
pub fn dispatch_done() {
    PIPE_THREAD.with(|t| t.asked.set(Asked::None));
}

/// Whether the game has run its game server's dispatch on its own pipe, so a callback
/// for the server can wait for it there.
pub fn shared_server_dispatch_seen() -> bool {
    STATE.atomics.shared_server_dispatch.load(Ordering::Relaxed)
}

type PipeFn = unsafe extern "C" fn() -> i32;

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_server_pipe() -> i32 {
        asked(Asked::Server);
        // SAFETY: Forwards to the original `SteamGameServer_GetHSteamPipe`.
        DETOURS.server_pipe.call_or(0, |h| unsafe { h.call() })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_pipe() -> i32 {
        asked(Asked::Client);
        // SAFETY: Forwards to the original `SteamAPI_GetHSteamPipe`.
        DETOURS.client_pipe.call_or(0, |h| unsafe { h.call() })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_client_pipe_old() -> i32 {
        asked(Asked::Client);
        // SAFETY: Forwards to the original `GetHSteamPipe`.
        DETOURS.client_pipe_old.call_or(0, |h| unsafe { h.call() })
    }
}

/// Calls a pipe getter; PeerParty's own asking doesn't count as the game's (`asked`).
fn call_pipe(slot: &AtomicUsize) -> i32 {
    let f = slot.load(Ordering::Relaxed);
    if f == 0 {
        return 0;
    }
    // SAFETY: `slot` stores a validated `GetHSteamPipe`-family export address.
    let f: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(f) };
    let was = PIPE_THREAD.with(|t| t.own_ask.replace(true));
    // SAFETY: Calling the resolved `steam_api` pipe getter takes no arguments.
    let pipe = unsafe { f() };
    PIPE_THREAD.with(|t| t.own_ask.set(was));
    pipe
}
