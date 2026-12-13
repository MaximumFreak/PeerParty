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

use peerparty_core::sync::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_char;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};

use peerparty_core::{Attr, Event, Lan, Lobby, PeerId, Permission, Query, Value};
use retour::GenericDetour;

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
#[allow(unused_imports)]
pub use advert::{
    SERVER_INVITE, is_server_invite, join_server, note_join_socket, server_invite, tick,
};
pub use browser::{browser, finish_empty, on_event};
use server::RUN_CALLBACKS;
pub use server::{attach, server};

pub const NS: &str = "steam.server";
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

/// Host's LAN IPv4 address via a non-sending UDP route probe, or loopback when offline
/// or in loopback-only test mode.
pub(crate) fn local_ipv4() -> std::net::Ipv4Addr {
    static IP: OnceLock<std::net::Ipv4Addr> = OnceLock::new();
    *IP.get_or_init(|| {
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
                std::net::IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
                _ => None,
            })
            .unwrap_or(std::net::Ipv4Addr::LOCALHOST)
    })
}

/// Host-order IPv4 reported by ISteamGameServer::GetPublicIP (0 before logon).
pub fn public_ip_v4() -> u32 {
    let st = crate::sys::lock(&S);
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
    /// Server SteamID -> host, from adverts seen.
    hosts: HashMap<u64, PeerId>,
}

struct List {
    kind: ListKind,
    filters: Vec<(String, String)>,
    response: usize,
    search: Option<u64>,
    #[allow(clippy::vec_box)]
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

static S: LazyLock<Mutex<State>> = LazyLock::new(|| {
    Mutex::new(State {
        server: None,
        advert: None,
        dirty: false,
        last_advert: None,
        lists: HashMap::new(),
        queries: HashMap::new(),
        hosts: HashMap::new(),
    })
});

static NEXT_HANDLE: AtomicUsize = AtomicUsize::new(0x5050_0001);
static NEXT_QUERY: AtomicU64 = AtomicU64::new(1);
/// steam_api's SteamGameServer_GetHSteamPipe, for telling the server's dispatch apart.
static GET_PIPE: AtomicUsize = AtomicUsize::new(0);
/// steam_api's SteamAPI_GetHSteamPipe (or the legacy GetHSteamPipe): the game's own pipe.
static GET_CLIENT_PIPE: AtomicUsize = AtomicUsize::new(0);
/// The game is starting or running a game server (SteamGameServer_Init, until Shutdown).
/// Without one there is no server pipe, whatever SteamGameServer_GetHSteamPipe says: some
/// steam_api builds hand back the game's own pipe there, and every
/// client callback PeerParty injected then waited for a server dispatch that never came.
static SERVER_STARTED: AtomicBool = AtomicBool::new(false);
/// Which pipe states have been logged (bit 0 without a game server, bit 1 with one).
static PIPES_LOGGED: AtomicU8 = AtomicU8::new(0);
/// The game ran its game server's dispatch on its own pipe at least once (`server_dispatch`).
static SHARED_SERVER_DISPATCH: AtomicBool = AtomicBool::new(false);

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

thread_local! {
    static ASKED: std::cell::Cell<Asked> = const { std::cell::Cell::new(Asked::None) };
    /// Set while PeerParty itself calls a getter (`call_pipe`): that isn't the game asking.
    static OWN_ASK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The game asked for a pipe (the getters' hooks).
fn asked(which: Asked) {
    if !OWN_ASK.with(|o| o.get()) {
        ASKED.with(|a| a.set(which));
    }
}

fn lan() -> Option<&'static Lan> {
    net::lan()
}

fn s(p: *const c_char) -> String {
    crate::sys::read::cstr(p as usize).unwrap_or_default()
}

/// Changes our server, if there is one, and marks the advert for an update.
fn with_server(f: impl FnOnce(&mut Server)) {
    let mut st = crate::sys::lock(&S);
    let st = &mut *st;
    let server = st.server.get_or_insert_with(Server::default);
    f(server);
    st.dirty = true;
}

/// The game server SteamID we're using, 0 before logging on.
pub fn my_server_id() -> u64 {
    crate::sys::lock(&S)
        .server
        .as_ref()
        .filter(|s| s.logged_on)
        .map_or(0, |s| s.id)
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
    if let Some(p) = crate::sys::lock(&S).hosts.get(&id).copied() {
        return Some(p);
    }
    let found = lan
        .peers()
        .into_iter()
        .map(|(p, _)| p)
        .find(|p| server_id_of(*p) == Some(id));
    if let Some(p) = found {
        crate::sys::lock(&S).hosts.insert(id, p);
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
    lan.presence(peer)
        .iter()
        .find(|(k, _)| k == KEY_GS)
        .and_then(|(_, v)| v.parse().ok())
        .filter(|id| hosted_by(*id, peer))
}

/// Whether a SteamID is a game server on the LAN.
pub fn is_server(id: u64) -> bool {
    // Account type 3 (game server) or 4 (anonymous game server).
    matches!((id >> 52) & 0xf, 3 | 4) && host_of(id).is_some()
}

/// Whether the game is starting or running a game server (SteamGameServer_Init).
pub fn server_started() -> bool {
    SERVER_STARTED.load(Ordering::Relaxed)
}

/// Whether game server callbacks should also be delivered from `SteamAPI_RunCallbacks`:
/// true whenever `SteamGameServer_RunCallbacks` isn't hooked at its own address (e.g.
/// it shares `SteamAPI_RunCallbacks`'s code, was folded into a stub, or isn't exported).
pub fn piggyback_run_callbacks() -> bool {
    RUN_CALLBACKS.get().is_none()
}

/// Whether SteamGameServer_RunCallbacks's own code carries PeerParty's hook.
pub fn run_callbacks_hooked() -> bool {
    RUN_CALLBACKS.get().is_some()
}

/// The game server's dispatch pipe, once the game has started a game server.
pub fn server_pipe() -> Option<i32> {
    let started = SERVER_STARTED.load(Ordering::Relaxed);
    let bit = if started { 2 } else { 1 };
    let log_now = PIPES_LOGGED.fetch_or(bit, Ordering::Relaxed) & bit == 0;
    if !started && !log_now {
        return None;
    }
    let server = call_pipe(&GET_PIPE);
    let pick = pick_server_pipe(started, server, call_pipe(&GET_CLIENT_PIPE));
    if log_now {
        let client = call_pipe(&GET_CLIENT_PIPE);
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
    let shared = SERVER_STARTED.load(Ordering::Relaxed) && call_pipe(&GET_PIPE) == pipe;
    (
        shared_server_dispatch(shared, ASKED.with(|a| a.get())),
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
    if !SHARED_SERVER_DISPATCH.swap(true, Ordering::Relaxed) {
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
    ASKED.with(|a| a.set(Asked::None));
}

/// Whether the game has run its game server's dispatch on its own pipe, so a callback
/// for the server can wait for it there.
pub fn shared_server_dispatch_seen() -> bool {
    SHARED_SERVER_DISPATCH.load(Ordering::Relaxed)
}

type PipeFn = unsafe extern "C" fn() -> i32;

static SERVER_PIPE_HOOK: OnceLock<GenericDetour<PipeFn>> = OnceLock::new();
static CLIENT_PIPE_HOOK: OnceLock<GenericDetour<PipeFn>> = OnceLock::new();
static CLIENT_PIPE_HOOK_OLD: OnceLock<GenericDetour<PipeFn>> = OnceLock::new();

unsafe extern "C" fn detour_server_pipe() -> i32 {
    asked(Asked::Server);
    SERVER_PIPE_HOOK.get().map_or(0, |h| unsafe { h.call() })
}

unsafe extern "C" fn detour_client_pipe() -> i32 {
    asked(Asked::Client);
    CLIENT_PIPE_HOOK.get().map_or(0, |h| unsafe { h.call() })
}

unsafe extern "C" fn detour_client_pipe_old() -> i32 {
    asked(Asked::Client);
    CLIENT_PIPE_HOOK_OLD
        .get()
        .map_or(0, |h| unsafe { h.call() })
}

/// Calls a pipe getter; PeerParty's own asking doesn't count as the game's (`asked`).
fn call_pipe(slot: &AtomicUsize) -> i32 {
    let f = slot.load(Ordering::Relaxed);
    if f == 0 {
        return 0;
    }
    let f: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(f) };
    let was = OWN_ASK.with(|o| o.replace(true));
    let pipe = unsafe { f() };
    OWN_ASK.with(|o| o.set(was));
    pipe
}
