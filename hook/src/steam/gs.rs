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

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_char;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use peerparty_core::{Attr, Event, Lan, Lobby, Permission, PeerId, Query, Value};
use retour::GenericDetour;

use crate::log;
use crate::net;
use crate::sys::pe::Export;
use crate::steam::lan::{bytes, peer_of, steam_id};
use crate::steam::obj::call_real;
use crate::sys::vtable::vmethod;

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

const _: () = assert!(std::mem::offset_of!(AuthResponse, owner) == 12 && size_of::<AuthResponse>() == 20);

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

const _: () = assert!(
    std::mem::offset_of!(SteamIpAddress, kind) == 16 && size_of::<SteamIpAddress>() == 20
);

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
    items: Vec<Box<ServerItem>>,
    refreshing: bool,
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
    crate::sys::lock(&S).server.as_ref().filter(|s| s.logged_on).map_or(0, |s| s.id)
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
    let found = lan.peers().into_iter().map(|(p, _)| p).find(|p| server_id_of(*p) == Some(id));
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
            (true, None) => "not a separate pipe: the game server's callbacks go to a dispatch that asked for the server's pipe first, the rest to the game",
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
    (shared_server_dispatch(shared, ASKED.with(|a| a.get())), true)
}

/// Whether an interface the game fetches on `pipe` (ISteamClient's `getter`) is its game
/// server's: Steamworks.NET asks for the server's pipe, then fetches the server's
/// interfaces, and on a shared pipe that's the only sign of it.
pub fn for_server(pipe: i32, getter: &str) -> bool {
    let (server, shared) = server_side(pipe);
    if server && shared {
        crate::log::throttled(&format!("steam-lan shared-pipe getter {getter}"), 1, |_| {
            log!("steam-lan {getter} on the game's own pipe ({pipe}) right after it asked for the game server's: the game server's interface")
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
        log!("steam-lan the game dispatches its game server's callbacks on its own pipe ({pipe}): they go to the dispatch that asks for the server's pipe first");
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
    CLIENT_PIPE_HOOK_OLD.get().map_or(0, |h| unsafe { h.call() })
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

/// The game server SteamID `host`'s servers go by: worked out from its player id, so
/// it stays the same across restarts and every player can check who hosts it
/// (`hosted_by`). Its account id comes from other bytes than the player's LAN SteamID
/// (`steamids::lan_steam_id`); the account type tells the two apart anyway.
fn new_server_id(host: PeerId, anonymous: bool) -> u64 {
    let account = u32::from_le_bytes(host.0[4..8].try_into().unwrap()) | 1;
    let kind = if anonymous { 4u64 } else { 3 };
    (1u64 << 56) | (kind << 52) | (1u64 << 32) | account as u64
}

/// Whether `id` is the game server SteamID `host` would have, anonymous or not.
fn hosted_by(id: u64, host: PeerId) -> bool {
    id == new_server_id(host, false) || id == new_server_id(host, true)
}

fn log_on(anonymous: bool) {
    SERVER_STARTED.store(true, Ordering::Relaxed);
    let id = {
        let mut st = crate::sys::lock(&S);
        let st = &mut *st;
        let server = st.server.get_or_insert_with(Server::default);
        let me = lan().map_or_else(PeerId::random, |l| l.me());
        server.id = new_server_id(me, anonymous);
        server.logged_on = true;
        st.dirty = true;
        server.id
    };
    let server = crate::sys::lock(&S).server.clone().unwrap_or_default();
    publish(&server, listed(&server));
    log!("steam-lan game server logged on as {id} (LAN)");
    crate::steam::inject_server(STEAM_SERVERS_CONNECTED, vec![0]);
    crate::steam::inject_server(GS_POLICY_RESPONSE, bytes(&PolicyResponse { secure: 0 }));
}

fn log_off() {
    let advert = {
        let mut st = crate::sys::lock(&S);
        let was = st.server.as_ref().is_some_and(|s| s.logged_on);
        if let Some(server) = st.server.as_mut() {
            server.logged_on = false;
        }
        if !was {
            return;
        }
        st.advert.take()
    };
    if let (Some(id), Some(lan)) = (advert, lan()) {
        let _ = lan.destroy(&id);
    }
    *crate::sys::lock(&PUBLISHED) = None;
    net::set_presence("steamgs", Vec::new());
    log!("steam-lan game server logged off");
    // k_EResultOK: the game asked for it.
    crate::steam::inject_server(STEAM_SERVERS_DISCONNECTED, bytes(&Disconnected { result: 1 }));
}

/// Whether our server is listed: logged on, and the game asked for it, or never said
/// either way and has named it (module docs).
fn listed(s: &Server) -> bool {
    s.logged_on && s.advertise.unwrap_or(!s.name.trim().is_empty())
}

/// What our presence last said about our server (id, port, name, listed).
static PUBLISHED: Mutex<Option<(u64, u16, String, bool)>> = Mutex::new(None);

/// Our server in our presence: its SteamID, game port, name and whether it's listed,
/// when they change.
fn publish(s: &Server, listed: bool) {
    if !s.logged_on || s.id == 0 {
        return;
    }
    let now = (s.id, s.game_port, s.name.clone(), listed);
    {
        let mut last = crate::sys::lock(&PUBLISHED);
        if last.as_ref() == Some(&now) {
            return;
        }
        *last = Some(now);
    }
    let mut kv = vec![(KEY_GS.into(), s.id.to_string())];
    if s.game_port != 0 {
        kv.push((KEY_GS_PORT.into(), s.game_port.to_string()));
    }
    if !s.name.is_empty() {
        kv.push((net::SERVER_NAME_KEY.into(), s.name.clone()));
    }
    if listed {
        kv.push((KEY_GS_LISTED.into(), "1".into()));
    }
    net::set_presence("steamgs", kv);
}

/// The overlay's Join on a player who hosts a game server (and accepting their invite
/// to it): the game is asked to join the server's address the way it listens for that
/// (`hand_server`). False when the game doesn't use Steam, the peer hosts no server, or
/// it is joined through its lobby or rich presence (the invite path takes it then).
pub fn join_server(peer: PeerId) -> bool {
    let Some(address) = server_address(peer) else { return false };
    hand_server(peer, &address);
    true
}

/// Where `peer`'s game server is, for a game that joins it through Steam. Also checks
/// any companion server child spawned by `peer`.
fn server_address(peer: PeerId) -> Option<String> {
    if !net::fronts().contains(&net::Front::Steam) {
        return None;
    }
    let lan = lan()?;
    server_address_of(lan, peer).or_else(|| {
        net::companions_of(peer)
            .into_iter()
            .find_map(|c| server_address_of(lan, c))
    })
}

fn server_address_of(lan: &Lan, peer: PeerId) -> Option<String> {
    let presence = lan.presence(peer);
    let get = |key: &str| presence.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let (Some(_), Some(port)) = (get(KEY_GS), get(KEY_GS_PORT).and_then(|p| p.parse::<u16>().ok())) else {
        return None;
    };
    // A listen server's game lets friends in through its lobby (or rich presence): a
    // "join this server" request to it may take the dedicated-server path instead.
    if crate::steam::lan::joined_by_lobby_or_connect(&presence) {
        log!("steam-lan join: {peer} hosts a game server but is in a Steam lobby or gives a connect: asking them to invite us there instead");
        return None;
    }
    if get(KEY_GS_LISTED).as_deref() == Some("1") {
        match lan.game_address(peer) {
            Some(std::net::IpAddr::V4(v4)) => Some(format!("{v4}:{port}")),
            _ => None,
        }
    } else {
        // Not listed on Steam: reached through another service, at the address its
        // lobby there advertises.
        let a = crate::playfab::api::lobby_address(peer, port);
        if a.is_none() {
            log!("steam-lan join: {peer}'s game server isn't listed on Steam and advertises no address elsewhere");
        }
        a
    }
}

/// How a game is asked to join a server, by the callbacks it listens for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServerJoin {
    /// Steam's "join this server" (`GameServerChangeRequested_t`), as its friends list
    /// sends for a friend on a server.
    ChangeServer,
    /// A rich presence join (`GameRichPresenceJoinRequested_t`) with `+connect address`,
    /// what Steam passes a game it starts to join a server.
    Connect,
    /// Neither: the game joins a server only from its own server list (or at launch,
    /// from its command line). The player is told to find it there.
    OwnList,
}

fn server_join(change_server: bool, connect: bool) -> ServerJoin {
    if change_server {
        ServerJoin::ChangeServer
    } else if connect {
        ServerJoin::Connect
    } else {
        ServerJoin::OwnList
    }
}

/// How long we wait after delivering a synthesized `+connect` rich presence join before
/// concluding the game's callback ignored it and telling the player to use the server list.
const CONNECT_JOIN_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// A synthesized `+connect` server join awaiting confirmation that the game acted on it.
struct PendingJoin {
    name: String,
    ip: Option<std::net::Ipv4Addr>,
    port: u16,
    /// Set on the first game-thread tick after arming so a paused/loading game that hasn't
    /// pumped callbacks yet doesn't time out before receiving the callback.
    started: Option<std::time::Instant>,
}

impl PendingJoin {
    fn new(name: String, address: &str) -> Self {
        let (ip, port) = parse_ipv4_port(address);
        Self { name, ip, port, started: None }
    }

    /// Whether an outbound Winsock destination matches this pending server join.
    /// When the server port is known, requires a port match so PeerParty's own mesh traffic
    /// to the same host IP (on its mesh/discovery ports) never falsely clears the watch.
    fn matches_socket(&self, ip: std::net::Ipv4Addr, port: u16) -> bool {
        if self.port != 0 {
            port == self.port
        } else {
            self.ip == Some(ip)
        }
    }

    fn expired_at(&mut self, now: std::time::Instant) -> bool {
        let started = *self.started.get_or_insert(now);
        now.saturating_duration_since(started) >= CONNECT_JOIN_WAIT
    }
}

static PENDING_JOIN: Mutex<Option<PendingJoin>> = Mutex::new(None);
static HAS_PENDING_JOIN: AtomicBool = AtomicBool::new(false);

fn parse_ipv4_port(address: &str) -> (Option<std::net::Ipv4Addr>, u16) {
    if let Ok(a) = address.parse::<std::net::SocketAddrV4>() {
        return (Some(*a.ip()), a.port());
    }
    let port = address.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok()).unwrap_or(0);
    (None, port)
}

fn arm_pending_join(peer: PeerId, address: &str) {
    // Only arm when Winsock hooks are active; otherwise raw-socket games that act on
    // `+connect` can't be observed and would falsely trigger the browser notice.
    if !crate::net::ipfwd::hooks_connect() {
        return;
    }
    let name = lan().and_then(|l| l.peer_name(peer)).unwrap_or_else(|| peer.to_string());
    let mut g = crate::sys::lock(&PENDING_JOIN);
    *g = Some(PendingJoin::new(name, address));
    HAS_PENDING_JOIN.store(true, Ordering::Release);
}

/// Notes Steam-layer join or server-query activity (GNS, P2P, lobby join, or server browser)
/// so a pending synthesized `+connect` watch is cleared as handled.
pub(crate) fn note_join_activity() {
    if !HAS_PENDING_JOIN.load(Ordering::Acquire) {
        return;
    }
    let mut g = crate::sys::lock(&PENDING_JOIN);
    if g.take().is_some() {
        HAS_PENDING_JOIN.store(false, Ordering::Release);
    }
}

/// Notes an outbound Winsock connect/send; clears a pending synthesized `+connect` watch
/// when the destination matches the target server.
pub(crate) fn note_join_socket(ip: std::net::Ipv4Addr, port: u16) {
    if !HAS_PENDING_JOIN.load(Ordering::Acquire) {
        return;
    }
    let mut g = crate::sys::lock(&PENDING_JOIN);
    if g.as_ref().is_some_and(|p| p.matches_socket(ip, port)) {
        g.take();
        HAS_PENDING_JOIN.store(false, Ordering::Release);
    }
}

/// Checks whether a pending synthesized `+connect` join has timed out with no activity,
/// and if so tells the player to join from the game's server list.
fn check_pending_join() {
    if !HAS_PENDING_JOIN.load(Ordering::Acquire) {
        return;
    }
    let expired = {
        let mut g = crate::sys::lock(&PENDING_JOIN);
        let Some(p) = g.as_mut() else {
            HAS_PENDING_JOIN.store(false, Ordering::Release);
            return;
        };
        if p.expired_at(std::time::Instant::now()) {
            HAS_PENDING_JOIN.store(false, Ordering::Release);
            g.take()
        } else {
            None
        }
    };
    if let Some(p) = expired {
        let target = p
            .ip
            .map(|ip| peerparty_core::inet::redact::lan(std::net::SocketAddr::from((ip, p.port))))
            .unwrap_or_else(|| format!("port {}", p.port));
        log!(
            "steam-lan join: the game ignored the rich presence join (+connect to {target}) for {}s: telling the player to join from the game's server list",
            CONNECT_JOIN_WAIT.as_secs()
        );
        crate::ipc::note_notice(peerparty_protocol::ipc::Notice::join_in_browser(&p.name));
    }
}

/// Asks the game to join `peer`'s server at `address`.
fn hand_server(peer: PeerId, address: &str) {
    match server_join(crate::steam::delivers(GAME_SERVER_CHANGE_REQUESTED), crate::steam::lan::takes_joins()) {
        ServerJoin::ChangeServer => {
            log!("steam-lan join: the game is asked to join {peer}'s game server at {address}");
            crate::steam::inject(GAME_SERVER_CHANGE_REQUESTED, change_server(address));
        }
        ServerJoin::Connect => {
            let connect = format!("+connect {address}");
            log!("steam-lan join: the game doesn't listen for \"join this server\": it is handed {peer}'s game server as a rich presence join ({connect})");
            arm_pending_join(peer, address);
            crate::steam::lan::rich_presence_join(peer, &connect);
        }
        ServerJoin::OwnList => {
            log!(
                "steam-lan join: the game listens for neither \"join this server\" nor a rich presence join: it joins {peer}'s game server at {address} only from its own server list (or when started with +connect)"
            );
            let name = lan().and_then(|l| l.peer_name(peer)).unwrap_or_else(|| peer.to_string());
            crate::ipc::note_notice(peerparty_protocol::ipc::Notice::join_in_browser(&name));
        }
    }
}

/// What an invite to our game server carries, before its SteamID: the player it reaches
/// joins the server as the overlay's Join would (`join_server`). A game whose friends
/// join a server, with no lobby or `connect` of its own, has this to invite to.
pub const SERVER_INVITE: &str = "peerparty:server:";

/// The invite to the game server we host (or that our companion server child hosts),
/// for the Steam carrier's `my_connect` when the game gives no `connect`; None when none.
pub fn server_invite() -> Option<String> {
    if let Some(published) = crate::sys::lock(&PUBLISHED).clone()
        && published.1 != 0
    {
        return Some(format!("{SERVER_INVITE}{}", published.0));
    }
    let lan = net::lan_if_started()?;
    for c in net::my_companions() {
        let presence = lan.presence(c);
        if crate::steam::lan::joined_by_lobby_or_connect(&presence) {
            continue;
        }
        let gs = presence.iter().find(|(k, _)| k == KEY_GS).map(|(_, v)| v.as_str());
        let port = presence
            .iter()
            .find(|(k, _)| k == KEY_GS_PORT)
            .and_then(|(_, v)| v.parse::<u16>().ok())
            .unwrap_or(0);
        if let Some(gs) = gs
            && !gs.is_empty()
            && port != 0
        {
            return Some(format!("{SERVER_INVITE}{gs}"));
        }
    }
    None
}

/// Whether `connect` is an invite to the sender's game server (`server_invite`).
pub fn is_server_invite(connect: &str) -> bool {
    connect.strip_prefix(SERVER_INVITE).is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

fn change_server(address: &str) -> Vec<u8> {
    let mut c = ChangeServer { server: [0; 64], password: [0; 64] };
    copy(&mut c.server, address);
    bytes(&c)
}

fn add_player(user: u64) {
    let name = peer_of(user)
        .and_then(|p| lan().and_then(|l| l.peer_name(p)))
        .unwrap_or_default();
    with_server(|s| {
        s.players.entry(user).or_insert((name, 0));
    });
}

// ---- the advert ----

fn attr(key: &str, value: impl ToString) -> Attr {
    Attr {
        key: key.into(),
        value: Value::Str(value.to_string()),
        public: true,
    }
}

fn advert_attrs(s: &Server) -> Vec<Attr> {
    let mut a = vec![
        attr("sid", s.id),
        attr("ip", s.ip),
        attr("port", s.game_port),
        attr("qport", s.query_port),
        attr("sport", s.spectator_port),
        attr("version", &s.version),
        attr("product", &s.product),
        attr("desc", &s.description),
        attr("gamedir", &s.mod_dir),
        attr("dedicated", s.dedicated as u8),
        attr("max", s.max_players),
        attr("bots", s.bots),
        attr("name", &s.name),
        attr("map", &s.map),
        attr("password", s.password as u8),
        attr("sname", &s.spectator_name),
        attr("region", &s.region),
        attr("tags", &s.tags),
        attr("gamedata", &s.game_data),
        attr("appid", crate::steam::lan::app_id()),
    ];
    let players: Vec<String> = s
        .players
        .iter()
        .map(|(id, (name, score))| format!("{id}\t{score}\t{}", name.replace(['\t', '\n'], " ")))
        .collect();
    a.push(attr("players", players.join("\n")));
    for (k, v) in &s.rules {
        a.push(attr(&format!("r:{k}"), v));
    }
    a
}

/// Puts up, updates or takes down the advert. Runs from the game's dispatch.
pub fn tick() {
    check_pending_join();
    let Some(lan) = lan() else { return };
    let (want, server, advert) = {
        let mut st = crate::sys::lock(&S);
        let Some(server) = st.server.as_ref() else { return };
        let want = listed(server);
        let due = st.last_advert.is_none_or(|t| t.elapsed() >= ADVERT_EVERY);
        if want && st.advert.is_some() && !(st.dirty && due) {
            return;
        }
        if !want && st.advert.is_none() && !st.dirty {
            return;
        }
        // Copied only when the advert changes (this runs on every dispatch).
        let server = server.clone();
        st.dirty = false;
        if want || st.advert.is_some() {
            st.last_advert = Some(std::time::Instant::now());
        }
        (want, server, st.advert.clone())
    };
    publish(&server, want);
    match (want, advert) {
        (true, None) => {
            let mut l = Lobby::new(NS);
            l.id = format!("steamgs:{}", server.id);
            l.max_members = 1;
            l.permission = Permission::Public;
            l.attrs = advert_attrs(&server);
            match lan.create_lobby(l) {
                Ok(l) => {
                    log!(
                        "steam-lan game server advertised: \"{}\" gamedir={} map={} port={} players={}/{} password={} tags=\"{}\"",
                        server.name,
                        server.mod_dir,
                        server.map,
                        server.game_port,
                        server.players.len(),
                        server.max_players,
                        server.password,
                        server.tags
                    );
                    crate::sys::lock(&S).advert = Some(l.id);
                }
                Err(e) => log!("steam-lan game server advert failed: {e:?}"),
            }
        }
        (true, Some(id)) => {
            if let Some(mut l) = lan.lobby(&id) {
                l.attrs = advert_attrs(&server);
                let _ = lan.update(&id, Some(&l), &[], &[]);
                crate::log::throttled("steam-lan game server advert updated", 6, |n| {
                    log!(
                        "steam-lan game server advert updated: \"{}\" gamedir={} map={} port={} players={}/{} password={} tags=\"{}\" (n={n})",
                        server.name,
                        server.mod_dir,
                        server.map,
                        server.game_port,
                        server.players.len(),
                        server.max_players,
                        server.password,
                        server.tags
                    );
                });
            }
        }
        (false, Some(id)) => {
            let _ = lan.destroy(&id);
            crate::sys::lock(&S).advert = None;
            log!("steam-lan game server no longer advertised");
        }
        (false, None) => {}
    }
}

fn text(l: &Lobby, key: &str) -> String {
    l.attrs
        .iter()
        .find(|a| a.key == key)
        .map(|a| a.value.text())
        .unwrap_or_default()
}

fn num<T: std::str::FromStr + Default>(l: &Lobby, key: &str) -> T {
    text(l, key).trim().parse().unwrap_or_default()
}

fn copy(dst: &mut [u8], src: &str) {
    let n = src.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&src.as_bytes()[..n]);
    dst[n] = 0;
}

fn players_of(l: &Lobby) -> Vec<(u64, u32, String)> {
    text(l, "players")
        .lines()
        .filter_map(|line| {
            let mut it = line.splitn(3, '\t');
            Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next().unwrap_or("").to_string()))
        })
        .collect()
}

/// The address a client reaches an advertised server at: its host's LAN address.
fn address_of(l: &Lobby) -> u32 {
    if crate::net::vlan::active()
        && let Some(vip) = crate::net::vlan::vlan_ip_for_peer(l.owner)
    {
        return u32::from(vip);
    }
    let advertised: u32 = num(l, "ip");
    let host = lan().and_then(|lan| {
        if l.owner == lan.me() {
            return None;
        }
        lan.game_address(l.owner)
    });
    match host {
        Some(std::net::IpAddr::V4(v4)) => u32::from(v4),
        _ if advertised != 0 => advertised,
        _ => u32::from(std::net::Ipv4Addr::LOCALHOST),
    }
}

fn item_of(l: &Lobby) -> ServerItem {
    let players = players_of(l);
    let bots: i32 = num(l, "bots");
    // A listing can only name its owner's server (`hosted_by`).
    let sid = Some(num::<u64>(l, "sid")).filter(|sid| hosted_by(*sid, l.owner)).unwrap_or_else(|| new_server_id(l.owner, false));
    let mut item = ServerItem {
        connection_port: num(l, "port"),
        query_port: num(l, "qport"),
        ip: address_of(l),
        ping: 1,
        had_response: true,
        do_not_refresh: false,
        game_dir: [0; 32],
        map: [0; 32],
        description: [0; 64],
        app_id: num(l, "appid"),
        players: players.len() as i32 + bots,
        max_players: num(l, "max"),
        bots,
        password: text(l, "password") == "1",
        secure: false,
        last_played: 0,
        version: version_number(&text(l, "version")),
        name: [0; 64],
        tags: [0; 128],
        steam_id: sid.to_le_bytes(),
        friends_now: 0,
        friends_total: 0,
    };
    copy(&mut item.game_dir, &text(l, "gamedir"));
    copy(&mut item.map, &text(l, "map"));
    copy(&mut item.description, &text(l, "desc"));
    let name = text(l, "name");
    copy(&mut item.name, if name.is_empty() { &l.id } else { &name });
    copy(&mut item.tags, &text(l, "tags"));
    if item.query_port == 0 {
        item.query_port = item.connection_port;
    }
    item
}

/// Steam reports a version string "1.2.3.4" as the number 1234.
fn version_number(v: &str) -> i32 {
    v.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)
}

/// Steam's `*` wildcards, case-insensitive.
fn wildcard(pattern: &str, text: &str) -> bool {
    let p = pattern.to_ascii_lowercase();
    let t = text.to_ascii_lowercase();
    let parts: Vec<&str> = p.split('*').collect();
    if parts.len() == 1 {
        return p == t;
    }
    let mut rest = t.as_str();
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else { return false };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            let Some(at) = rest.find(part) else { return false };
            rest = &rest[at + part.len()..];
        }
    }
    true
}

fn tag_list(v: &str) -> Vec<String> {
    v.split(',').map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty()).collect()
}

/// Whether a server passes a request's filters: each in turn, all of them; "and",
/// "or", "nand" and "nor" take the next N filters (groups within groups too), as Steam's
/// master server reads them.
fn passes(l: &Lobby, filters: &[(String, String)]) -> bool {
    rejecting_filter(l, filters).is_none()
}

/// The first filter (as `"key=value"`) that rejects `l`, or `None` if all pass.
fn rejecting_filter(l: &Lobby, filters: &[(String, String)]) -> Option<String> {
    let item = item_of(l);
    let mut at = 0;
    while at < filters.len() {
        let start = at;
        if !one_filter(l, &item, filters, &mut at, 0) {
            let (k, v) = &filters[start];
            return Some(format!("{k}={v:?}"));
        }
    }
    None
}

/// The filter at `*at` (with a group's members), moving `*at` past what it took.
fn one_filter(l: &Lobby, item: &ServerItem, filters: &[(String, String)], at: &mut usize, depth: u32) -> bool {
    let Some((k, v)) = filters.get(*at) else { return true };
    *at += 1;
    let key = k.to_ascii_lowercase();
    if let "and" | "or" | "nand" | "nor" = key.as_str() {
        let n: usize = v.trim().parse().unwrap_or(0);
        // A group past its depth or the list's end can't be evaluated: it hides nothing.
        if depth > 16 {
            *at = filters.len();
            return true;
        }
        let mut results = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            if *at >= filters.len() {
                break;
            }
            results.push(one_filter(l, item, filters, at, depth + 1));
        }
        return match key.as_str() {
            "and" => results.iter().all(|r| *r),
            "or" => results.is_empty() || results.iter().any(|r| *r),
            "nand" => !results.iter().all(|r| *r),
            _ => !results.iter().any(|r| *r),
        };
    }
    {
        let ok = match key.as_str() {
            "gamedir" => text(l, "gamedir").eq_ignore_ascii_case(v),
            "map" => text(l, "map").eq_ignore_ascii_case(v),
            "dedicated" => text(l, "dedicated") == "1",
            // Steam's "full" and "empty": servers that aren't.
            "notfull" | "full" => item.max_players == 0 || item.players < item.max_players,
            "hasplayers" | "empty" => item.players > 0,
            "noplayers" => item.players == 0,
            "gameaddr" => {
                let ip = std::net::Ipv4Addr::from(item.ip).to_string();
                v.split_once(':').map_or(v.trim() == ip, |(a, p)| a == ip && p.parse() == Ok(item.connection_port))
            }
            "password" => (text(l, "password") == "1") == (v.trim() == "1"),
            "name_match" => wildcard(v, &text(l, "name")),
            "version_match" => wildcard(v, &text(l, "version")),
            "gametagsand" => {
                let have = tag_list(&text(l, "tags"));
                tag_list(v).iter().all(|t| have.contains(t))
            }
            "gametagsnor" => {
                let have = tag_list(&text(l, "tags"));
                !tag_list(v).iter().any(|t| have.contains(t))
            }
            "gamedataand" => {
                let have = tag_list(&text(l, "gamedata"));
                tag_list(v).iter().all(|t| have.contains(t))
            }
            "gamedataor" => {
                let have = tag_list(&text(l, "gamedata"));
                tag_list(v).iter().any(|t| have.contains(t))
            }
            // Secure (VAC), region, app id, white/black lists and the rest don't apply
            // to LAN servers.
            _ => true,
        };
        ok
    }
}

// ---- ISteamGameServer ----

pub fn server() -> Vec<(&'static str, usize)> {
    vec![
        ("InitGameServer", init_game_server as *const () as usize),
        ("SetProduct", set_product as *const () as usize),
        ("SetGameDescription", set_game_description as *const () as usize),
        ("SetModDir", set_mod_dir as *const () as usize),
        ("SetDedicatedServer", set_dedicated as *const () as usize),
        ("LogOn", log_on_token as *const () as usize),
        ("LogOn~0", log_on_old as *const () as usize),
        ("LogOn~2", log_on_account as *const () as usize),
        ("LogOnAnonymous", log_on_anonymous as *const () as usize),
        ("LogOff", log_off_method as *const () as usize),
        ("BLoggedOn", logged_on as *const () as usize),
        ("BSecure", secure as *const () as usize),
        ("GetSteamID", get_steam_id as *const () as usize),
        ("GetPublicIP", get_public_ip as *const () as usize),
        ("GetPublicIP_old~0", get_public_ip_old as *const () as usize),
        ("SetMaxPlayerCount", set_max_players as *const () as usize),
        ("SetBotPlayerCount", set_bots as *const () as usize),
        ("SetServerName", set_server_name as *const () as usize),
        ("SetMapName", set_map_name as *const () as usize),
        ("SetPasswordProtected", set_password as *const () as usize),
        ("SetSpectatorPort", set_spectator_port as *const () as usize),
        ("UpdateSpectatorPort~1", set_spectator_port as *const () as usize),
        ("SetSpectatorServerName", set_spectator_name as *const () as usize),
        ("ClearAllKeyValues", clear_key_values as *const () as usize),
        ("SetKeyValue", set_key_value as *const () as usize),
        ("SetGameTags", set_game_tags as *const () as usize),
        ("SetGameType~1", set_game_tags as *const () as usize),
        ("SetGameData", set_game_data as *const () as usize),
        ("SetRegion", set_region as *const () as usize),
        ("SetAdvertiseServerActive", set_advertise as *const () as usize),
        ("EnableHeartbeats~1", set_advertise as *const () as usize),
        ("BeginAuthSession", begin_auth_session as *const () as usize),
        ("EndAuthSession", end_auth_session as *const () as usize),
        ("UserHasLicenseForApp", user_has_license as *const () as usize),
        ("SendUserConnectAndAuthenticate", send_user_connect as *const () as usize),
        ("CreateUnauthenticatedUserConnection", create_unauthenticated as *const () as usize),
        ("SendUserDisconnect", send_user_disconnect as *const () as usize),
        ("BUpdateUserData", update_user_data as *const () as usize),
        ("BSetServerType~8", set_server_type_old as *const () as usize),
        ("UpdateServerStatus~6", update_server_status_old as *const () as usize),
    ]
}

vmethod! {
    fn init_game_server(this: usize, ip: u32, game_port: u16, query_port: u16, flags: u32, app_id: u32, version: *const c_char) -> bool {
        SERVER_STARTED.store(true, Ordering::Relaxed);
        let ok = call_real!(this, "InitGameServer", fn(u32, u16, u16, u32, u32, *const c_char) -> bool, true, ip, game_port, query_port, flags, app_id, version);
        SERVER_STARTED.store(ok, Ordering::Relaxed);
        if ok {
            started(ip, game_port, query_port, &s(version));
        } else {
            log!("steam-lan InitGameServer failed: ip={ip:#x} port={game_port} query={query_port}");
        }
        ok
    }
}

/// A setter: records the value, then lets the real server have it too.
macro_rules! setter_str {
    ($fn:ident, $name:literal, $field:ident) => {
        vmethod! {
            fn $fn(this: usize, v: *const c_char) {
                let text = s(v);
                with_server(|s| s.$field = text);
                call_real!(this, $name, fn(*const c_char) -> (), (), v);
            }
        }
    };
}

setter_str!(set_product, "SetProduct", product);
setter_str!(set_game_description, "SetGameDescription", description);
setter_str!(set_mod_dir, "SetModDir", mod_dir);
setter_str!(set_server_name, "SetServerName", name);
setter_str!(set_map_name, "SetMapName", map);
setter_str!(set_spectator_name, "SetSpectatorServerName", spectator_name);
setter_str!(set_game_data, "SetGameData", game_data);
setter_str!(set_region, "SetRegion", region);

vmethod! {
    fn set_game_tags(this: usize, v: *const c_char) {
        let text = s(v);
        with_server(|s| s.tags = text);
        // SetGameType~1 on old interfaces has no "SetGameTags" slot, so this skips it.
        call_real!(this, "SetGameTags", fn(*const c_char) -> (), (), v);
    }
}

vmethod! {
    fn set_dedicated(this: usize, v: bool) {
        with_server(|s| s.dedicated = v);
        call_real!(this, "SetDedicatedServer", fn(bool) -> (), (), v);
    }
}

vmethod! {
    fn set_max_players(this: usize, v: i32) {
        with_server(|s| s.max_players = v);
        call_real!(this, "SetMaxPlayerCount", fn(i32) -> (), (), v);
    }
}

vmethod! {
    fn set_bots(this: usize, v: i32) {
        with_server(|s| s.bots = v);
        call_real!(this, "SetBotPlayerCount", fn(i32) -> (), (), v);
    }
}

vmethod! {
    fn set_password(this: usize, v: bool) {
        with_server(|s| s.password = v);
        call_real!(this, "SetPasswordProtected", fn(bool) -> (), (), v);
    }
}

vmethod! {
    fn set_spectator_port(_this: usize, v: u16) {
        with_server(|s| s.spectator_port = v);
    }
}

vmethod! {
    fn clear_key_values(this: usize) {
        with_server(|s| s.rules.clear());
        call_real!(this, "ClearAllKeyValues", fn() -> (), ());
    }
}

vmethod! {
    fn set_key_value(this: usize, k: *const c_char, v: *const c_char) {
        let (key, value) = (s(k), s(v));
        if !key.is_empty() {
            with_server(|s| {
                s.rules.insert(key, value);
            });
        }
        call_real!(this, "SetKeyValue", fn(*const c_char, *const c_char) -> (), (), k, v);
    }
}

vmethod! {
    fn set_advertise(_this: usize, v: bool) {
        with_server(|s| s.advertise = Some(v));
        log!("steam-lan game server advertising {}", if v { "on" } else { "off" });
    }
}

vmethod! { fn log_on_token(_this: usize, _token: *const c_char) { log_on(false) } }
vmethod! { fn log_on_old(_this: usize) { log_on(false) } }
// SteamGameServer011: an account name and a password.
vmethod! { fn log_on_account(_this: usize, _account: *const c_char, _password: *const c_char) { log_on(false) } }
vmethod! { fn log_on_anonymous(_this: usize) { log_on(true) } }
vmethod! { fn log_off_method(_this: usize) { log_off() } }

vmethod! {
    fn logged_on(_this: usize) -> bool {
        my_server_id() != 0
    }
}

vmethod! { fn secure(_this: usize) -> bool { false } }

vmethod! {
    /// Returns a CSteamID through MSVC's hidden pointer.
    fn get_steam_id(this: usize, ret: *mut u64) -> *mut u64 {
        let mut id = my_server_id();
        if id == 0 {
            let _ = call_real!(this, "GetSteamID", fn(*mut u64) -> *mut u64, std::ptr::null_mut(), &mut id);
        }
        unsafe { *ret = id };
        ret
    }
}

vmethod! {
    /// SteamGameServer013+: returns a 20-byte SteamIPAddress_t through MSVC's hidden
    /// pointer after `this` on both x64 and x86 (thiscall).
    fn get_public_ip(_this: usize, ret: *mut SteamIpAddress) -> *mut SteamIpAddress {
        let ip = SteamIpAddress::ipv4(public_ip_v4());
        if !ret.is_null() {
            unsafe { ret.write_unaligned(ip) };
        }
        ret
    }
}

vmethod! {
    /// SteamGameServer008-012: returns host-order IPv4 u32 in a register.
    fn get_public_ip_old(_this: usize) -> u32 {
        public_ip_v4()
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
        add_player(user);
        log!("steam-lan game server: LAN player {user} authenticated");
        // k_EBeginAuthSessionResultOK, then k_EAuthSessionResponseOK.
        // Sign-in between PeerParty players (LEGAL.md, "Sign-in is answered locally"): OK
        // for the player at that address, named as their own owner. Steam isn't asked.
        crate::steam::inject_server(
            VALIDATE_AUTH_TICKET_RESPONSE,
            bytes(&AuthResponse { steam_id: user, response: 0, owner: user }),
        );
        0
    }
}

vmethod! {
    fn end_auth_session(this: usize, user: u64) {
        with_server(|s| {
            s.players.remove(&user);
        });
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

/// Resolves the connecting PeerParty SteamID from a `SendUserConnectAndAuthenticate` auth
/// blob (preferring a signed PeerParty `InitiateGameConnection` ticket from a known peer)
/// or by IP. Returns `Err(())` when a PeerParty-marked blob fails verification or names an
/// unknown/untrusted peer.
fn resolve_connect_user(
    blob: &[u8],
    is_known_peer: impl FnOnce(PeerId) -> bool,
    by_ip: impl FnOnce() -> Option<u64>,
) -> Result<Option<u64>, ()> {
    match crate::steam::p2p::verify_game_conn_blob(blob) {
        crate::steam::p2p::GameConnBlob::Valid(peer) => {
            if is_known_peer(peer) { Ok(Some(steam_id(peer))) } else { Err(()) }
        }
        crate::steam::p2p::GameConnBlob::Invalid => Err(()),
        crate::steam::p2p::GameConnBlob::NotOurs => Ok(by_ip()),
    }
}

vmethod! {
    /// The old auth: prefers a signed PeerParty InitiateGameConnection ticket when
    /// present, else falls back to the LAN player at that address.
    fn send_user_connect(this: usize, ip: u32, data: *const u8, len: u32, out: *mut u64) -> bool {
        let blob = if data.is_null() || len == 0 {
            &[][..]
        } else {
            let n = (len as usize).min(4096);
            unsafe { std::slice::from_raw_parts(data, n) }
        };
        let is_known = |peer: PeerId| {
            lan().is_some_and(|l| peer == l.me() || l.peers().iter().any(|(p, _)| *p == peer))
                || crate::net::vlan::vlan_ip_for_peer(peer).is_some()
        };
        let user = match resolve_connect_user(blob, is_known, || player_at(ip)) {
            Ok(user) => user,
            Err(()) => {
                crate::log::throttled("gs bad connect blob", 2, |n| {
                    log!("steam-lan game server: rejected invalid or unknown PeerParty game-connection auth blob (len={len}, n={n})");
                });
                return false;
            }
        };
        let Some(user) = user else {
            let r = call_real!(this, "SendUserConnectAndAuthenticate", fn(u32, *const u8, u32, *mut u64) -> bool, false, ip, data, len, out);
            crate::steam::obj::passed_on(this, "SendUserConnectAndAuthenticate", || format!("no LAN player at the client's address ({}); steam_api says {r}", peerparty_core::inet::redact::lan(std::net::SocketAddr::from((std::net::Ipv4Addr::from(ip), 0)))));
            return r;
        };
        if !out.is_null() {
            unsafe { *out = user };
        }
        add_player(user);
        log!("steam-lan game server: LAN player {user} connected");
        // Sign-in between PeerParty players again (see the auth reply above).
        crate::steam::inject_server(GS_CLIENT_APPROVE, bytes(&ClientApprove { steam_id: user, owner: user }));
        true
    }
}

vmethod! {
    fn create_unauthenticated(_this: usize, ret: *mut u64) -> *mut u64 {
        // An anonymous user (a bot): account type 10, a fresh account id.
        let account = u32::from_le_bytes(PeerId::random().0[..4].try_into().unwrap()) | 1;
        let id = (1u64 << 56) | (10u64 << 52) | account as u64;
        with_server(|s| {
            s.players.insert(id, (String::new(), 0));
        });
        unsafe { *ret = id };
        ret
    }
}

vmethod! {
    fn send_user_disconnect(this: usize, user: u64) {
        with_server(|s| {
            s.players.remove(&user);
        });
        if peer_of(user).is_none() {
            call_real!(this, "SendUserDisconnect", fn(u64) -> (), (), user);
        }
    }
}

vmethod! {
    fn update_user_data(_this: usize, user: u64, name: *const c_char, score: u32) -> bool {
        let name = s(name);
        with_server(|s| {
            s.players.insert(user, (name, score));
        });
        true
    }
}

vmethod! {
    /// Old interfaces (004 to 010): flags, address, ports, game dir, version, LAN mode.
    fn set_server_type_old(
        _this: usize,
        _flags: u32,
        ip: u32,
        game_port: u16,
        spectator_port: u16,
        query_port: u16,
        game_dir: *const c_char,
        version: *const c_char,
        _lan: bool,
    ) -> bool {
        let (dir, ver) = (s(game_dir), s(version));
        with_server(|s| {
            s.ip = ip;
            s.game_port = game_port;
            s.spectator_port = spectator_port;
            s.query_port = query_port;
            s.mod_dir = dir;
            s.version = ver;
        });
        true
    }
}

vmethod! {
    fn update_server_status_old(
        _this: usize,
        _players: i32,
        max: i32,
        bots: i32,
        name: *const c_char,
        spectator_name: *const c_char,
        map: *const c_char,
    ) {
        let (n, sn, m) = (s(name), s(spectator_name), s(map));
        with_server(|s| {
            s.max_players = max;
            s.bots = bots;
            s.name = n;
            s.spectator_name = sn;
            s.map = m;
        });
    }
}

/// Core IP-to-SteamID resolution for `player_at`, factored for unit testing.
fn player_at_with(
    ip: u32,
    vlan_peer: impl FnOnce(std::net::Ipv4Addr) -> Option<PeerId>,
    fwd_peer: impl Fn(std::net::Ipv4Addr) -> Option<PeerId>,
    lan_match: impl FnOnce(std::net::Ipv4Addr) -> Option<u64>,
    self_steam_id: impl FnOnce() -> u64,
) -> Option<u64> {
    let v4 = std::net::Ipv4Addr::from(ip);
    // Virtual LAN address (`10.240.0.0/12`): check local split-screen board first, then
    // remote VLAN peers in the forwarder.
    if peerparty_core::fwd::is_vlan_ip(v4) {
        if let Some(p) = vlan_peer(v4).or_else(|| fwd_peer(v4)) {
            return Some(steam_id(p));
        }
    }
    // A stand-in address (one per player: what the server sees of a player that comes
    // through the forwarder) names its player alone.
    if peerparty_core::fwd::is_stand_in(v4)
        && let Some(p) = fwd_peer(v4)
    {
        return Some(steam_id(p));
    }
    if let Some(id) = lan_match(v4) {
        return Some(id);
    }
    // Listen server's own local client connecting over loopback.
    if v4.is_loopback() {
        let me = self_steam_id();
        if me != 0 {
            return Some(me);
        }
    }
    None
}

/// The LAN player at a client address the game gives (host byte order).
fn player_at(ip: u32) -> Option<u64> {
    player_at_with(
        ip,
        crate::net::vlan::peer_for_vlan_ip,
        |v4| crate::net::ipfwd::forwarded_peer(std::net::SocketAddr::new(std::net::IpAddr::V4(v4), 0)),
        |v4| {
            let lan = lan()?;
            let addr = std::net::IpAddr::V4(v4);
            let known: Vec<u64> = crate::sys::lock(&S).server.as_ref().map(|s| s.players.keys().copied().collect()).unwrap_or_default();
            let mut at: Vec<u64> = lan
                .peers()
                .into_iter()
                .filter(|(p, _)| lan.peer_has_ip(*p, addr) || (addr.is_loopback() && lan.peer_ip(*p).is_some_and(|a| a.is_loopback())))
                .map(|(p, _)| steam_id(p))
                .collect();
            // Two players behind one real address (one PC, or one NAT): the one not on the
            // server yet. The old auth gives nothing else to tell them apart.
            at.sort_by_key(|id| known.contains(id));
            at.into_iter().next()
        },
        crate::steam::lan::my_steam_id,
    )
}

// ---- server init and dispatch exports ----

type InitV2Fn = unsafe extern "C" fn(u32, u16, u16, u32, *const c_char, *const c_char, *mut c_char) -> i32;
type InitFn = unsafe extern "C" fn(u32, u16, u16, u16, u32, *const c_char) -> bool;
type VoidFn = unsafe extern "C" fn();
type IdFn = unsafe extern "C" fn() -> u64;
type BoolFn = unsafe extern "C" fn() -> bool;

static INIT_V2: OnceLock<GenericDetour<InitV2Fn>> = OnceLock::new();
static INIT: OnceLock<GenericDetour<InitFn>> = OnceLock::new();
static INIT_LEGACY: OnceLock<GenericDetour<InitFn>> = OnceLock::new();
static INIT_SAFE: OnceLock<GenericDetour<InitFn>> = OnceLock::new();
static SHUTDOWN: OnceLock<GenericDetour<VoidFn>> = OnceLock::new();
static RUN_CALLBACKS: OnceLock<GenericDetour<VoidFn>> = OnceLock::new();
static GET_ID: OnceLock<GenericDetour<IdFn>> = OnceLock::new();
static BSECURE: OnceLock<GenericDetour<BoolFn>> = OnceLock::new();

fn started(ip: u32, game_port: u16, query_port: u16, version: &str) {
    // Discard any undelivered callbacks left over from a previous server instance so a
    // restarted server doesn't receive stale disconnect/connect events.
    crate::steam::clear_server_callbacks();
    let version = version.to_string();
    let mut changed = false;
    with_server(|s| {
        if s.ip != ip || s.game_port != game_port || s.query_port != query_port || s.version != version {
            s.ip = ip;
            s.game_port = game_port;
            s.query_port = query_port;
            s.version = version.clone();
            changed = true;
        }
    });
    if changed {
        log!("steam-lan game server started: ip={ip:#x} port={game_port} query={query_port} version={version}");
    }
}

unsafe extern "C" fn detour_init_v2(
    ip: u32,
    game_port: u16,
    query_port: u16,
    mode: u32,
    version: *const c_char,
    interfaces: *const c_char,
    err: *mut c_char,
) -> i32 {
    let Some(h) = INIT_V2.get() else { return 1 };
    // Set first: steam_api fetches the server's interfaces on its new pipe during Init.
    SERVER_STARTED.store(true, Ordering::Relaxed);
    let rc = unsafe { h.call(ip, game_port, query_port, mode, version, interfaces, err) };
    SERVER_STARTED.store(rc == 0, Ordering::Relaxed);
    if rc == 0 {
        started(ip, game_port, query_port, &s(version));
    } else {
        log!("steam-lan game server init failed ({rc}): {}", crate::sys::read::cstr(err as usize).unwrap_or_default());
    }
    rc
}

unsafe fn run_init(slot: &OnceLock<GenericDetour<InitFn>>, ip: u32, steam_port: u16, game_port: u16, query_port: u16, mode: u32, version: *const c_char) -> bool {
    let Some(h) = slot.get() else { return false };
    SERVER_STARTED.store(true, Ordering::Relaxed);
    let ok = unsafe { h.call(ip, steam_port, game_port, query_port, mode, version) };
    SERVER_STARTED.store(ok, Ordering::Relaxed);
    if ok {
        started(ip, game_port, query_port, &s(version));
    } else {
        log!("steam-lan game server init failed");
    }
    ok
}

unsafe extern "C" fn detour_init(ip: u32, steam_port: u16, game_port: u16, query_port: u16, mode: u32, version: *const c_char) -> bool {
    unsafe { run_init(&INIT, ip, steam_port, game_port, query_port, mode, version) }
}

unsafe extern "C" fn detour_init_legacy(ip: u32, steam_port: u16, game_port: u16, query_port: u16, mode: u32, version: *const c_char) -> bool {
    unsafe { run_init(&INIT_LEGACY, ip, steam_port, game_port, query_port, mode, version) }
}

unsafe extern "C" fn detour_init_safe(ip: u32, steam_port: u16, game_port: u16, query_port: u16, mode: u32, version: *const c_char) -> bool {
    unsafe { run_init(&INIT_SAFE, ip, steam_port, game_port, query_port, mode, version) }
}

unsafe extern "C" fn detour_shutdown() {
    log_off();
    crate::steam::gns::on_server_shutdown();
    crate::sys::lock(&S).server = None;
    crate::steam::clear_server_callbacks();
    if let Some(h) = SHUTDOWN.get() {
        unsafe { h.call() };
    }
    SERVER_STARTED.store(false, Ordering::Relaxed);
}

unsafe extern "C" fn detour_run_callbacks() {
    if let Some(h) = RUN_CALLBACKS.get() {
        unsafe { h.call() };
    }
    let _ = std::panic::catch_unwind(crate::steam::lan::pump);
    crate::steam::deliver_server();
}

unsafe extern "C" fn detour_get_id() -> u64 {
    let id = my_server_id();
    if id != 0 {
        return id;
    }
    GET_ID.get().map_or(0, |h| unsafe { h.call() })
}

unsafe extern "C" fn detour_bsecure() -> bool {
    if my_server_id() != 0 {
        return false;
    }
    BSECURE.get().is_some_and(|h| unsafe { h.call() })
}

fn arm<T>(slot: &OnceLock<GenericDetour<T>>, addr: usize, detour: T) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    crate::sys::detour::arm_at(slot, addr, detour, "steam-gs", "detour")
}

/// The game server exports `attach` hooks.
const HOOKED: [&str; 11] = [
    "SteamGameServer_GetHSteamPipe",
    "SteamAPI_GetHSteamPipe",
    "GetHSteamPipe",
    "SteamInternal_GameServer_Init_V2",
    "SteamInternal_GameServer_Init",
    "SteamGameServer_Init",
    "SteamGameServer_InitSafe",
    "SteamGameServer_Shutdown",
    "SteamGameServer_RunCallbacks",
    "SteamGameServer_GetSteamID",
    "SteamGameServer_BSecure",
];

/// Exports that are identical aliases of each other (same signature and semantics):
/// a DLL folding them into one body is normal and safe to hook once.
const GS_INIT_ALIASES: [&str; 3] = [
    "SteamInternal_GameServer_Init",
    "SteamGameServer_Init",
    "SteamGameServer_InitSafe",
];
const RUN_CALLBACKS_ALIASES: [&str; 4] = [
    "SteamAPI_RunCallbacks",
    "SteamGameServer_RunCallbacks",
    "SteamContentServer_RunCallbacks",
    "Steam_RunCallbacks",
];

fn same_alias_group(a: &str, b: &str) -> bool {
    fn base(n: &str) -> &str {
        n.strip_prefix("SteamAPI_").unwrap_or(n)
    }
    base(a) == base(b)
        || (GS_INIT_ALIASES.contains(&a) && GS_INIT_ALIASES.contains(&b))
        || (RUN_CALLBACKS_ALIASES.contains(&a) && RUN_CALLBACKS_ALIASES.contains(&b))
}

/// The other exports whose code is at `addr` too, leaving out `name`'s known aliases
/// (`GetHSteamPipe` / `SteamAPI_GetHSteamPipe`, the 6-arg `GameServer_Init` aliases,
/// and the `RunCallbacks` family). A DLL whose unrelated small functions were folded
/// into one body runs it for all of them, so a hook on it would take their calls for
/// this one's.
fn sharing<'a>(exports: &'a [Export], name: &str, addr: usize) -> Vec<&'a str> {
    exports
        .iter()
        .filter(|e| e.addr as usize == addr && e.name != name && !same_alias_group(&e.name, name))
        .map(|e| e.name.as_str())
        .collect()
}

/// Hooks steam_api's game server exports. Returns the addresses it patched.
pub fn attach(exports: &[Export]) -> Vec<usize> {
    let mut warned = Vec::new();
    for name in HOOKED {
        let Some(e) = exports.iter().find(|e| e.name == name) else { continue };
        let addr = e.addr as usize;
        let others = sharing(exports, name, addr);
        if !others.is_empty() && !warned.contains(&addr) {
            warned.push(addr);
            let more = if others.len() > 4 { format!(", and {} more", others.len() - 4) } else { String::new() };
            log!(
                "steam-gs: {name}'s code is other exports' too ({}{more}): not hooked, since its hook would take their calls for its own; a game server it starts goes unseen by PeerParty",
                others[..others.len().min(4)].join(", ")
            );
        }
    }
    let find = |n: &str| exports.iter().find(|e| e.name == n).map(|e| e.addr as usize).filter(|&a| sharing(exports, n, a).is_empty());
    let mut patched = Vec::new();
    // The getters are hooked to see which pipe a dispatch asked for (`server_dispatch`).
    if let Some(a) = find("SteamGameServer_GetHSteamPipe") {
        let hooked = arm(&SERVER_PIPE_HOOK, a, detour_server_pipe as PipeFn);
        GET_PIPE.store(a, Ordering::Relaxed);
        if hooked {
            patched.push(a);
        }
    }
    let client = find("SteamAPI_GetHSteamPipe");
    let old = find("GetHSteamPipe").filter(|a| Some(*a) != client);
    if let Some(a) = client {
        let hooked = arm(&CLIENT_PIPE_HOOK, a, detour_client_pipe as PipeFn);
        GET_CLIENT_PIPE.store(a, Ordering::Relaxed);
        if hooked {
            patched.push(a);
        }
    }
    if let Some(a) = old {
        let hooked = arm(&CLIENT_PIPE_HOOK_OLD, a, detour_client_pipe_old as PipeFn);
        if client.is_none() {
            GET_CLIENT_PIPE.store(a, Ordering::Relaxed);
        }
        if hooked {
            patched.push(a);
        }
    }
    let mut try_arm = |name: &str, ok: &dyn Fn(usize) -> bool| {
        if let Some(a) = find(name) {
            if !patched.contains(&a) && ok(a) {
                patched.push(a);
            }
        }
    };
    try_arm("SteamInternal_GameServer_Init_V2", &|a| arm(&INIT_V2, a, detour_init_v2 as InitV2Fn));
    try_arm("SteamInternal_GameServer_Init", &|a| arm(&INIT, a, detour_init as InitFn));
    try_arm("SteamGameServer_Init", &|a| arm(&INIT_LEGACY, a, detour_init_legacy as InitFn));
    try_arm("SteamGameServer_InitSafe", &|a| arm(&INIT_SAFE, a, detour_init_safe as InitFn));
    try_arm("SteamGameServer_Shutdown", &|a| arm(&SHUTDOWN, a, detour_shutdown as VoidFn));
    let client_run_cb = exports.iter().find(|e| e.name == "SteamAPI_RunCallbacks").map(|e| e.addr as usize);
    if find("SteamGameServer_RunCallbacks").is_some_and(|a| Some(a) == client_run_cb) {
        // steam/mod.rs hooks SteamAPI_RunCallbacks at this address (the RunCallbacks
        // family is one dispatch there), and delivers game server callbacks there too
        // (`piggyback_run_callbacks`); without that hook both are taken by name.
        if crate::steam::run_callbacks_hooked() {
            log!("steam-gs: SteamGameServer_RunCallbacks shares SteamAPI_RunCallbacks: server callbacks go out there too");
        } else {
            log!("steam-gs: SteamGameServer_RunCallbacks shares SteamAPI_RunCallbacks, whose code has no hook: both are taken by name, server callbacks go out after either");
        }
    } else {
        try_arm("SteamGameServer_RunCallbacks", &|a| arm(&RUN_CALLBACKS, a, detour_run_callbacks as VoidFn));
    }
    try_arm("SteamGameServer_GetSteamID", &|a| arm(&GET_ID, a, detour_get_id as IdFn));
    try_arm("SteamGameServer_BSecure", &|a| arm(&BSECURE, a, detour_bsecure as BoolFn));
    if !patched.is_empty() {
        log!("steam-lan game server exports hooked: {}", patched.len());
    }
    patched
}

// ---- ISteamMatchmakingServers ----

pub fn browser() -> Vec<(&'static str, usize)> {
    vec![
        ("RequestInternetServerList", request_internet as *const () as usize),
        ("RequestLANServerList", request_lan as *const () as usize),
        ("RequestFriendsServerList", request_friends as *const () as usize),
        ("RequestFavoritesServerList", request_favorites as *const () as usize),
        ("RequestHistoryServerList", request_history as *const () as usize),
        ("RequestSpectatorServerList", request_spectator as *const () as usize),
        ("ReleaseRequest", release_request as *const () as usize),
        ("GetServerDetails", get_server_details as *const () as usize),
        ("CancelQuery", cancel_query as *const () as usize),
        ("RefreshQuery", refresh_query as *const () as usize),
        ("IsRefreshing", is_refreshing as *const () as usize),
        ("GetServerCount", get_server_count as *const () as usize),
        ("RefreshServer", refresh_server as *const () as usize),
        ("PingServer", ping_server as *const () as usize),
        ("PlayerDetails", player_details as *const () as usize),
        ("ServerRules", server_rules as *const () as usize),
        ("CancelServerQuery", cancel_server_query as *const () as usize),
    ]
}

unsafe fn read_filters(filters: *const *const KeyValue, n: u32) -> Vec<(String, String)> {
    if filters.is_null() {
        return Vec::new();
    }
    let cut = |b: &[u8]| String::from_utf8_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]).into_owned();
    (0..n.min(64) as usize)
        .filter_map(|i| {
            // Steam's own headers pass a pointer to one array of pairs.
            let base = unsafe { *filters };
            if base.is_null() {
                return None;
            }
            let kv = unsafe { &*base.add(i) };
            Some((cut(&kv.key), cut(&kv.value)))
        })
        .collect()
}

fn start_list(kind: ListKind, filters: Vec<(String, String)>, response: usize) -> usize {
    note_join_activity();
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    let search = searches(kind).then(|| lan().map(|l| l.search(Query::new(NS)))).flatten();
    log!("steam-lan server list {kind:?} request={handle:#x} filters={filters:?}");
    crate::sys::lock(&S).lists.insert(
        handle,
        List {
            kind,
            filters,
            response,
            search,
            items: Vec::new(),
            refreshing: true,
        },
    );
    if search.is_none() {
        // Nothing to look for: complete on the next dispatch.
        crate::sys::lock(&PENDING_EMPTY).push(handle);
    }
    handle
}

/// Which lists hold LAN servers.
fn searches(kind: ListKind) -> bool {
    matches!(kind, ListKind::Internet | ListKind::Lan | ListKind::Friends)
}

static PENDING_EMPTY: Mutex<Vec<usize>> = Mutex::new(Vec::new());

vmethod! {
    fn request_internet(_this: usize, _app: u32, filters: *const *const KeyValue, n: u32, response: usize) -> usize {
        start_list(ListKind::Internet, unsafe { read_filters(filters, n) }, response)
    }
}
vmethod! {
    fn request_lan(_this: usize, _app: u32, response: usize) -> usize {
        start_list(ListKind::Lan, Vec::new(), response)
    }
}
vmethod! {
    fn request_friends(_this: usize, _app: u32, filters: *const *const KeyValue, n: u32, response: usize) -> usize {
        start_list(ListKind::Friends, unsafe { read_filters(filters, n) }, response)
    }
}
vmethod! {
    fn request_favorites(_this: usize, _app: u32, filters: *const *const KeyValue, n: u32, response: usize) -> usize {
        start_list(ListKind::Favorites, unsafe { read_filters(filters, n) }, response)
    }
}
vmethod! {
    fn request_history(_this: usize, _app: u32, filters: *const *const KeyValue, n: u32, response: usize) -> usize {
        start_list(ListKind::History, unsafe { read_filters(filters, n) }, response)
    }
}
vmethod! {
    fn request_spectator(_this: usize, _app: u32, filters: *const *const KeyValue, n: u32, response: usize) -> usize {
        start_list(ListKind::Spectator, unsafe { read_filters(filters, n) }, response)
    }
}

vmethod! {
    fn release_request(_this: usize, handle: usize) {
        crate::sys::lock(&S).lists.remove(&handle);
    }
}

vmethod! {
    fn get_server_details(_this: usize, handle: usize, index: i32) -> *mut ServerItem {
        let mut st = crate::sys::lock(&S);
        st.lists
            .get_mut(&handle)
            .and_then(|l| l.items.get_mut(index.max(0) as usize))
            .map_or(std::ptr::null_mut(), |b| &mut **b as *mut ServerItem)
    }
}

vmethod! {
    fn cancel_query(_this: usize, handle: usize) {
        if let Some(l) = crate::sys::lock(&S).lists.get_mut(&handle) {
            l.search = None;
            l.refreshing = false;
            l.response = 0;
        }
    }
}

vmethod! {
    fn refresh_query(_this: usize, handle: usize) {
        let mut st = crate::sys::lock(&S);
        let Some(l) = st.lists.get_mut(&handle) else { return };
        l.items.clear();
        l.refreshing = true;
        l.search = searches(l.kind).then(|| lan().map(|lan| lan.search(Query::new(NS)))).flatten();
        if l.search.is_none() {
            crate::sys::lock(&PENDING_EMPTY).push(handle);
        }
    }
}

vmethod! {
    fn is_refreshing(_this: usize, handle: usize) -> bool {
        crate::sys::lock(&S).lists.get(&handle).is_some_and(|l| l.refreshing)
    }
}

vmethod! {
    fn get_server_count(_this: usize, handle: usize) -> i32 {
        crate::sys::lock(&S).lists.get(&handle).map_or(0, |l| l.items.len() as i32)
    }
}

vmethod! { fn refresh_server(_this: usize, _handle: usize, _index: i32) {} }

fn start_query(kind: QueryKind, ip: u32, port: u16, response: usize) -> i32 {
    // No object to answer: nothing to start (HSERVERQUERY_INVALID).
    if response == 0 {
        return -1;
    }
    let Some(lan) = lan() else { return 0 };
    let id = NEXT_QUERY.fetch_add(1, Ordering::Relaxed) as i32;
    let search = lan.search(Query::new(NS));
    crate::sys::lock(&S).queries.insert(id, ServerQuery { kind, ip, port, response, search });
    id
}

vmethod! {
    fn ping_server(_this: usize, ip: u32, port: u16, response: usize) -> i32 {
        note_join_activity();
        start_query(QueryKind::Ping, ip, port, response)
    }
}
vmethod! {
    fn player_details(_this: usize, ip: u32, port: u16, response: usize) -> i32 {
        note_join_activity();
        start_query(QueryKind::Players, ip, port, response)
    }
}
vmethod! {
    fn server_rules(_this: usize, ip: u32, port: u16, response: usize) -> i32 {
        note_join_activity();
        start_query(QueryKind::Rules, ip, port, response)
    }
}
vmethod! {
    fn cancel_server_query(_this: usize, query: i32) {
        crate::sys::lock(&S).queries.remove(&query);
        // Cancelled from inside one of its own answers: the rest of them don't go.
        crate::sys::lock(&DELIVERING).retain(|q| *q != query);
    }
}

// ---- calling the game's response objects ----

/// Calls virtual method `slot` of a game object (thiscall on x86).
macro_rules! virt {
    ($obj:expr, $slot:expr, fn($($t:ty),*) $(, $arg:expr)*) => {{
        let obj: usize = $obj;
        unsafe {
            let f = *(*(obj as *const *const usize)).add($slot);
            #[cfg(target_arch = "x86")]
            let f: unsafe extern "thiscall" fn(usize $(, $t)*) = std::mem::transmute(f);
            #[cfg(not(target_arch = "x86"))]
            let f: unsafe extern "C" fn(usize $(, $t)*) = std::mem::transmute(f);
            f(obj $(, $arg)*)
        }
    }};
}

enum Call {
    Responded(usize, usize, i32),
    Complete(usize, usize, i32),
    Ping(usize, Option<Box<ServerItem>>),
    Player(usize, String, i32),
    PlayersDone(usize, bool),
    Rule(usize, String, String),
    RulesDone(usize, bool),
}

/// Server queries whose answers are being called right now (`run`), by id: one the game
/// cancels from inside an answer is taken out, and gets no more.
static DELIVERING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// What must still hold for a call to go: the list request still there with that
/// response object (not released or cancelled meanwhile), or the query not cancelled.
enum Guard {
    List(usize, usize),
    Query(i32),
}

impl Guard {
    fn holds(&self) -> bool {
        match *self {
            Guard::List(h, resp) => crate::sys::lock(&S).lists.get(&h).is_some_and(|l| l.response == resp),
            Guard::Query(id) => crate::sys::lock(&DELIVERING).contains(&id),
        }
    }
}

/// Calls the game's response objects in turn. Each answer can release or cancel what
/// the next ones are for (and free their object): each is checked just before it goes.
fn run(calls: Vec<(Guard, Call)>) {
    for (guard, c) in calls {
        if !guard.holds() {
            continue;
        }
        let query = match guard {
            Guard::Query(id) => Some(id),
            Guard::List(..) => None,
        };
        let last = matches!(c, Call::Ping(..) | Call::PlayersDone(..) | Call::RulesDone(..));
        match c {
            Call::Responded(resp, h, i) => virt!(resp, 0, fn(usize, i32), h, i),
            Call::Complete(resp, h, r) => virt!(resp, 2, fn(usize, i32), h, r),
            Call::Ping(resp, Some(mut item)) => virt!(resp, 0, fn(*mut ServerItem), &mut *item as *mut ServerItem),
            Call::Ping(resp, None) => virt!(resp, 1, fn()),
            Call::Player(resp, name, score) => {
                let name = std::ffi::CString::new(name).unwrap_or_default();
                virt!(resp, 0, fn(*const c_char, i32, f32), name.as_ptr(), score, 0.0f32)
            }
            Call::PlayersDone(resp, true) => virt!(resp, 2, fn()),
            Call::PlayersDone(resp, false) => virt!(resp, 1, fn()),
            Call::Rule(resp, k, v) => {
                let k = std::ffi::CString::new(k).unwrap_or_default();
                let v = std::ffi::CString::new(v).unwrap_or_default();
                virt!(resp, 0, fn(*const c_char, *const c_char), k.as_ptr(), v.as_ptr())
            }
            Call::RulesDone(resp, true) => virt!(resp, 2, fn()),
            Call::RulesDone(resp, false) => virt!(resp, 1, fn()),
        }
        // A query's last answer: it's done.
        if let Some(id) = query.filter(|_| last) {
            crate::sys::lock(&DELIVERING).retain(|q| *q != id);
        }
    }
}

fn matches_address(l: &Lobby, ip: u32, port: u16) -> bool {
    let item = item_of(l);
    let port_ok = port == item.connection_port || port == item.query_port;
    let ip_ok = ip == item.ip || ip == num::<u32>(l, "ip") || std::net::Ipv4Addr::from(ip).is_loopback();
    port_ok && ip_ok
}

/// Answers browser requests whose LAN search finished, and empty lists.
pub fn on_event(ev: &Event) {
    let Event::SearchDone { search, results } = ev else { return };
    {
        let mut st = crate::sys::lock(&S);
        for l in results {
            // Only the id the lobby's owner would have: a listing can't take over
            // another player's server.
            let sid: u64 = num(l, "sid");
            if sid != 0 && hosted_by(sid, l.owner) {
                st.hosts.insert(sid, l.owner);
            }
        }
    }
    let mut calls = Vec::new();
    {
        let mut st = crate::sys::lock(&S);
        for (h, list) in st.lists.iter_mut().filter(|(_, l)| l.search == Some(*search)) {
            list.search = None;
            list.refreshing = false;
            list.items = results
                .iter()
                .filter(|l| {
                    if l.namespace != NS {
                        return false;
                    }
                    if let Some(why) = rejecting_filter(l, &list.filters) {
                        crate::log::throttled(&format!("steam-lan server filter {why}"), 4, |n| {
                            log!(
                                "steam-lan server list {:?} filtered out \"{}\" (gamedir={} map={} tags=\"{}\" players={}/{}): failed {why} (n={n})",
                                list.kind,
                                text(l, "name"),
                                text(l, "gamedir"),
                                text(l, "map"),
                                text(l, "tags"),
                                players_of(l).len(),
                                text(l, "max"),
                            );
                        });
                        return false;
                    }
                    true
                })
                .map(|l| Box::new(item_of(l)))
                .collect();
            log!("steam-lan server list {:?} request={h:#x}: {} servers", list.kind, list.items.len());
            if list.response == 0 {
                continue;
            }
            for i in 0..list.items.len() {
                calls.push((Guard::List(*h, list.response), Call::Responded(list.response, *h, i as i32)));
            }
            // eServerResponded, or eNoServersListedOnMasterServer.
            let r = if list.items.is_empty() { 2 } else { 0 };
            calls.push((Guard::List(*h, list.response), Call::Complete(list.response, *h, r)));
        }
        let done: Vec<i32> = st.queries.iter().filter(|(_, q)| q.search == *search).map(|(id, _)| *id).collect();
        for id in done {
            let q = st.queries.remove(&id).unwrap();
            crate::sys::lock(&DELIVERING).push(id);
            let found = results.iter().find(|l| l.namespace == NS && matches_address(l, q.ip, q.port));
            let g = || Guard::Query(id);
            match q.kind {
                QueryKind::Ping => calls.push((g(), Call::Ping(q.response, found.map(|l| Box::new(item_of(l)))))),
                QueryKind::Players => {
                    if let Some(l) = found {
                        for (_, score, name) in players_of(l) {
                            calls.push((g(), Call::Player(q.response, name, score as i32)));
                        }
                    }
                    calls.push((g(), Call::PlayersDone(q.response, found.is_some())));
                }
                QueryKind::Rules => {
                    if let Some(l) = found {
                        for a in l.attrs.iter().filter(|a| a.key.starts_with("r:")) {
                            calls.push((g(), Call::Rule(q.response, a.key[2..].to_string(), a.value.text())));
                        }
                    }
                    calls.push((g(), Call::RulesDone(q.response, found.is_some())));
                }
            }
        }
    }
    run(calls);
}

/// Completes lists that have nothing to search. Runs from the game's dispatch.
pub fn finish_empty() {
    let handles: Vec<usize> = std::mem::take(&mut *crate::sys::lock(&PENDING_EMPTY));
    let mut calls = Vec::new();
    {
        let mut st = crate::sys::lock(&S);
        for h in handles {
            if let Some(l) = st.lists.get_mut(&h) {
                l.refreshing = false;
                if l.response != 0 {
                    calls.push((Guard::List(h, l.response), Call::Complete(l.response, h, 2)));
                }
            }
        }
    }
    run(calls);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An export whose code other exports share isn't hooked; one name's other name
    /// (`SteamAPI_` in front) doesn't count as sharing.
    #[test]
    fn folded_exports_are_told_apart_from_other_names() {
        let ex = |name: &str, addr: usize| Export { name: name.into(), addr: addr as *const () };
        let exports = [
            ex("SteamInternal_GameServer_Init_V2", 0x100),
            ex("SteamAPI_InitFlat", 0x100),
            ex("Steam_GetHSteamUserCurrent", 0x100),
            ex("SteamAPI_GetHSteamPipe", 0x200),
            ex("GetHSteamPipe", 0x200),
            ex("SteamGameServer_Shutdown", 0x300),
            ex("SteamInternal_GameServer_Init", 0x400),
            ex("SteamGameServer_Init", 0x400),
            ex("SteamGameServer_InitSafe", 0x400),
            ex("SteamAPI_RunCallbacks", 0x500),
            ex("SteamGameServer_RunCallbacks", 0x500),
            ex("SteamContentServer_RunCallbacks", 0x500),
            ex("Steam_RunCallbacks", 0x500),
        ];
        assert_eq!(sharing(&exports, "SteamInternal_GameServer_Init_V2", 0x100), vec!["SteamAPI_InitFlat", "Steam_GetHSteamUserCurrent"]);
        assert!(sharing(&exports, "GetHSteamPipe", 0x200).is_empty());
        assert!(sharing(&exports, "SteamGameServer_Shutdown", 0x300).is_empty());
        assert!(sharing(&exports, "SteamInternal_GameServer_Init", 0x400).is_empty());
        assert!(sharing(&exports, "SteamGameServer_Init", 0x400).is_empty());
        assert!(sharing(&exports, "SteamGameServer_RunCallbacks", 0x500).is_empty());
    }

    fn advert(kv: &[(&str, &str)]) -> Lobby {
        let mut l = Lobby::new(NS);
        l.id = "steamgs:1".into();
        l.attrs = kv.iter().map(|(k, v)| attr(k, v)).collect();
        l
    }

    #[test]
    fn a_server_is_listed_when_asked_or_once_named() {
        let mut s = Server { logged_on: true, ..Server::default() };
        assert!(!listed(&s), "a nameless server the game never listed (a crossplay server's Steam side)");
        s.name = "My World".into();
        assert!(listed(&s), "a game that never says, once its server has a name");
        s.advertise = Some(false);
        assert!(!listed(&s));
        s.name.clear();
        s.advertise = Some(true);
        assert!(listed(&s), "asked for, name or not");
        s.logged_on = false;
        assert!(!listed(&s));
    }

    /// Join hands a server's address over the way the game listens for it, and tells
    /// the player to use the game's own server list when it listens for neither.
    #[test]
    fn a_server_join_takes_what_the_game_listens_for() {
        assert_eq!(server_join(true, true), ServerJoin::ChangeServer);
        assert_eq!(server_join(true, false), ServerJoin::ChangeServer);
        assert_eq!(server_join(false, true), ServerJoin::Connect);
        assert_eq!(server_join(false, false), ServerJoin::OwnList);
    }

    #[test]
    fn pending_connect_join_matches_server_port_and_expires_after_wait() {
        let mut p = PendingJoin::new("Host".into(), "192.168.1.69:33540");
        assert_eq!(p.ip, Some(std::net::Ipv4Addr::new(192, 168, 1, 69)));
        assert_eq!(p.port, 33540);
        // Mesh or unrelated traffic to the same host IP on another port doesn't match.
        assert!(!p.matches_socket(std::net::Ipv4Addr::new(192, 168, 1, 69), 64987));
        assert!(!p.matches_socket(std::net::Ipv4Addr::new(10, 0, 0, 1), 443));
        // Outbound traffic to the server port matches.
        assert!(p.matches_socket(std::net::Ipv4Addr::new(192, 168, 1, 69), 33540));

        let t0 = std::time::Instant::now();
        assert!(!p.expired_at(t0));
        assert!(!p.expired_at(t0 + std::time::Duration::from_secs(2)));
        assert!(p.expired_at(t0 + CONNECT_JOIN_WAIT));
    }

    #[test]
    fn server_invites_name_a_server() {
        assert!(is_server_invite("peerparty:server:90071992547409920"));
        assert!(!is_server_invite("peerparty:server:"));
        assert!(!is_server_invite("peerparty:server:12x"));
        assert!(!is_server_invite("+connect 192.168.1.20:2456"));
        assert!(!is_server_invite(""));
    }

    #[test]
    fn a_join_request_carries_the_servers_address() {
        let b = change_server("192.168.1.20:2456");
        assert_eq!(b.len(), 128);
        assert_eq!(&b[..17], b"192.168.1.20:2456");
        assert_eq!(b[17], 0);
        assert!(b[64..].iter().all(|c| *c == 0), "no password: the game asks for one");
    }

    #[test]
    fn no_server_pipe_without_a_game_server() {
        // A game with no SteamGameServer_Init, whose steam_api's
        // SteamGameServer_GetHSteamPipe gives the game's own pipe. Its callbacks (the
        // auth ticket's, 163) must go to the game's dispatch.
        assert_eq!(pick_server_pipe(false, 1, 1), None);
        assert_eq!(pick_server_pipe(false, 2, 1), None);
        assert_eq!(pick_server_pipe(false, 0, 1), None);
        // A server pipe equal to the game's is never the server's own.
        assert_eq!(pick_server_pipe(true, 1, 1), None);
        assert_eq!(pick_server_pipe(true, 0, 1), None);
        // A started game server with a pipe of its own gets its dispatch.
        assert_eq!(pick_server_pipe(true, 2, 1), Some(2));
        // The game's pipe unknown (no getter export): the server pipe still counts.
        assert_eq!(pick_server_pipe(true, 2, 0), Some(2));
    }

    #[test]
    fn a_shared_pipe_is_the_servers_after_its_getter() {
        // A game server on the game's own pipe (Steamworks.NET's RunFrame(true) asks
        // SteamGameServer_GetHSteamPipe, then fetches): that dispatch is the server's.
        assert!(shared_server_dispatch(true, Asked::Server));
        // The game's own dispatch, or one that asked for no pipe since the last ran dry.
        assert!(!shared_server_dispatch(true, Asked::Client));
        assert!(!shared_server_dispatch(true, Asked::None));
        // No server started, or a pipe that isn't the shared one: never.
        assert!(!shared_server_dispatch(false, Asked::Server));
    }

    #[test]
    fn a_dispatch_loop_running_dry_forgets_whose_it_was() {
        ASKED.with(|a| a.set(Asked::Server));
        dispatch_done();
        assert_eq!(ASKED.with(|a| a.get()), Asked::None);
    }

    #[test]
    fn server_pipe_is_none_before_a_game_server_starts() {
        // No steam_api hooked and no game server: nothing is the server's.
        assert!(!SERVER_STARTED.load(Ordering::Relaxed));
        assert_eq!(server_pipe(), None);
        assert_eq!(server_pipe(), None);
    }

    #[test]
    fn items_carry_steams_layout_and_values() {
        let owner = PeerId([7; 16]);
        let sid = new_server_id(owner, false).to_string();
        let mut l = advert(&[
            ("sid", &sid),
            ("ip", "3232235777"),
            ("port", "27015"),
            ("qport", "27016"),
            ("name", "LAN game"),
            ("map", "de_lan"),
            ("gamedir", "mygame"),
            ("max", "8"),
            ("bots", "1"),
            ("players", "76561197960287930\t5\tAlice\n76561197960287931\t2\tBob"),
            ("version", "1.0.2.3"),
            ("tags", "coop,hard"),
        ]);
        l.owner = owner;
        let item = item_of(&l);
        assert_eq!(item.connection_port, 27015);
        assert_eq!(item.query_port, 27016);
        assert_eq!(item.players, 3, "players include bots");
        assert_eq!(item.max_players, 8);
        assert_eq!(item.version, 1023);
        assert_eq!(&item.map[..7], b"de_lan\0");
        assert_eq!(u64::from_le_bytes(item.steam_id), new_server_id(owner, false));
        // A listing naming someone else's server gets its owner's id instead.
        let mut other = l.clone();
        other.attrs.retain(|a| a.key != "sid");
        other.attrs.push(attr("sid", new_server_id(PeerId([8; 16]), false)));
        assert_eq!(u64::from_le_bytes(item_of(&other).steam_id), new_server_id(owner, false));
        let bytes = unsafe { std::slice::from_raw_parts(&item as *const ServerItem as *const u8, 380) };
        assert_eq!(&bytes[172..181], b"LAN game\0", "name at Steam's offset");
        assert_eq!(&bytes[0..2], &27015u16.to_le_bytes(), "connection port first");
    }

    #[test]
    fn filters_work_like_the_master_server() {
        let l = advert(&[
            ("gamedir", "mygame"),
            ("map", "Forest"),
            ("tags", "coop, hard"),
            ("max", "4"),
            ("players", "1\t0\tA"),
            ("name", "Kim's server"),
            ("dedicated", "0"),
        ]);
        let f = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        assert!(passes(&l, &f(&[("gamedir", "MyGame"), ("map", "forest")])));
        assert!(!passes(&l, &f(&[("gamedir", "other")])));
        assert!(passes(&l, &f(&[("gametagsand", "coop,hard"), ("notfull", "")])));
        assert!(!passes(&l, &f(&[("gametagsand", "coop,pvp")])));
        assert!(!passes(&l, &f(&[("gametagsnor", "hard")])));
        assert!(passes(&l, &f(&[("hasplayers", ""), ("name_match", "*server")])));
        assert!(!passes(&l, &f(&[("noplayers", "")])));
        assert!(!passes(&l, &f(&[("dedicated", "1")])));
        // Groups take the next N filters, as the master server reads them.
        assert!(!passes(&l, &f(&[("or", "2"), ("map", "Desert"), ("map", "Snow"), ("gamedir", "mygame")])));
        assert!(passes(&l, &f(&[("or", "2"), ("map", "Desert"), ("map", "forest"), ("gamedir", "mygame")])));
        assert!(passes(&l, &f(&[("nor", "1"), ("map", "Desert")])));
        assert!(!passes(&l, &f(&[("nand", "2"), ("map", "forest"), ("gamedir", "mygame")])));
        assert!(passes(&l, &f(&[("and", "2"), ("or", "2"), ("map", "x"), ("map", "forest"), ("gamedir", "mygame")])), "a group in a group");
        assert!(passes(&l, &f(&[("full", "1"), ("empty", "1")])), "Steam's own keys");
        assert_eq!(rejecting_filter(&l, &f(&[("gamedir", "mygame"), ("gametagsand", "coop,pvp")])).as_deref(), Some("gametagsand=\"coop,pvp\""));
        assert_eq!(rejecting_filter(&l, &f(&[("gamedir", "mygame"), ("gametagsand", "coop"), ("gametagsand", "hard")])), None);
    }

    #[test]
    fn server_ids_are_game_servers() {
        let host = PeerId([7; 16]);
        let anon = new_server_id(host, true);
        assert_eq!(anon >> 56, 1, "public universe");
        assert_eq!((anon >> 52) & 0xf, 4, "anonymous game server");
        assert_ne!(anon as u32, 0, "account id");
        assert_eq!((new_server_id(host, false) >> 52) & 0xf, 3, "game server");
        assert_eq!(new_server_id(host, false), new_server_id(PeerId([7; 16]), false), "the same every run");
        assert!(hosted_by(anon, host) && hosted_by(new_server_id(host, false), host));
        assert!(!hosted_by(anon, PeerId([8; 16])), "another player's");
        assert_ne!(new_server_id(host, false), crate::steam::ids::lan_steam_id(host));
        assert_eq!(size_of::<ClientApprove>(), 16);
        assert_eq!(size_of::<KeyValue>(), 512);
    }

    #[test]
    fn wildcards_match_like_steam() {
        assert!(wildcard("*lan*", "My LAN party"));
        assert!(wildcard("my*", "My server"));
        assert!(!wildcard("my*", "Your server"));
        assert!(wildcard("exact", "EXACT"));
    }

    #[test]
    fn public_ip_reports_zero_before_logon_and_ipv4_after() {
        let ip = SteamIpAddress::ipv4(0x7f00_0001);
        let kind = ip.kind;
        assert_eq!(kind, 0);
        assert_eq!(&ip.addr[..4], &0x7f00_0001u32.to_ne_bytes());
        assert_eq!(&ip.addr[4..], &[0u8; 12]);

        let saved = crate::sys::lock(&S).server.clone();
        {
            let mut st = crate::sys::lock(&S);
            st.server = Some(Server { logged_on: false, ip: 0x0a00_0002, ..Server::default() });
        }
        assert_eq!(public_ip_v4(), 0);
        {
            let mut st = crate::sys::lock(&S);
            st.server = Some(Server { logged_on: true, ip: 0x0a00_0002, ..Server::default() });
        }
        assert_eq!(public_ip_v4(), 0x0a00_0002);
        {
            let mut st = crate::sys::lock(&S);
            st.server = Some(Server { logged_on: true, ip: 0, ..Server::default() });
        }
        assert_ne!(public_ip_v4(), 0);
        crate::sys::lock(&S).server = saved;
    }

    #[test]
    fn public_ip_slots_resolve_across_game_server_versions() {
        assert_eq!(crate::steam::obj::slot("SteamGameServer014", "GetPublicIP"), Some(33));
        assert_eq!(crate::steam::obj::slot("SteamGameServer012", "GetPublicIP_old~0"), Some(36));
    }

    #[test]
    fn player_at_resolves_vlan_and_loopback_self_connect() {
        let local_peer = PeerId([0x41; 16]);
        let remote_vlan_peer = PeerId([0x42; 16]);
        let local_vip = peerparty_core::redact::vlan_ip(&local_peer.0);
        let remote_vip = peerparty_core::redact::vlan_ip(&remote_vlan_peer.0);
        let self_id = 76561197960287999u64;
        let remote_lo_id = 76561197960287988u64;

        // Local VLAN IP resolves via vlan::peer_for_vlan_ip.
        assert_eq!(
            player_at_with(
                u32::from(local_vip),
                |ip| (ip == local_vip).then_some(local_peer),
                |_| None,
                |_| None,
                || self_id,
            ),
            Some(steam_id(local_peer))
        );
        // Remote VLAN IP falls back to ipfwd::forwarded_peer.
        assert_eq!(
            player_at_with(
                u32::from(remote_vip),
                |_| None,
                |ip| (ip == remote_vip).then_some(remote_vlan_peer),
                |_| None,
                || self_id,
            ),
            Some(steam_id(remote_vlan_peer))
        );
        // Loopback with no remote loopback peer resolves to local listen-server client.
        let lo = u32::from(std::net::Ipv4Addr::LOCALHOST);
        assert_eq!(
            player_at_with(lo, |_| None, |_| None, |_| None, || self_id),
            Some(self_id)
        );
        // Loopback with my_steam_id == 0 returns None.
        assert_eq!(
            player_at_with(lo, |_| None, |_| None, |_| None, || 0),
            None
        );
        // Loopback with a matching remote loopback peer prefers that peer over self.
        assert_eq!(
            player_at_with(lo, |_| None, |_| None, |_| Some(remote_lo_id), || self_id),
            Some(remote_lo_id)
        );
    }

    #[test]
    fn send_user_connect_auth_blob_round_trip() {
        let key = peerparty_core::identity_key::IdentityKey::generate();
        let peer = PeerId::of_key(&key.public());
        let expected_id = steam_id(peer);
        let nonce = [0x3Cu8; 16];
        let sig = key.sign_ticket("", &nonce);
        let mut proof = Vec::with_capacity(4 + 32 + 16 + 64);
        proof.extend_from_slice(b"PPAT");
        proof.extend_from_slice(&key.public());
        proof.extend_from_slice(&nonce);
        proof.extend_from_slice(&sig);

        let mut blob = [0u8; 256];
        let n = crate::steam::p2p::write_game_conn_blob(blob.as_mut_ptr(), blob.len() as i32, expected_id, &proof);
        assert_eq!(n as usize, crate::steam::p2p::GAME_CONN_LEN);

        // Valid PeerParty ticket from a known peer resolves exact SteamID without needing IP lookup.
        assert_eq!(
            resolve_connect_user(&blob[..n as usize], |p| p == peer, || None),
            Ok(Some(expected_id))
        );

        // Self-signed PeerParty ticket from an unknown/blocked peer is rejected.
        assert_eq!(
            resolve_connect_user(&blob[..n as usize], |_| false, || Some(12345)),
            Err(())
        );

        // Tampered PeerParty ticket is rejected (never falls back to IP).
        let mut bad = blob;
        bad[n as usize - 1] ^= 0x01;
        assert_eq!(resolve_connect_user(&bad[..n as usize], |_| true, || Some(12345)), Err(()));

        // Non-PeerParty ticket falls back cleanly to IP lookup.
        assert_eq!(resolve_connect_user(b"other-ticket", |_| true, || Some(98765)), Ok(Some(98765)));
        assert_eq!(resolve_connect_user(&[], |_| true, || None), Ok(None));
    }
}
