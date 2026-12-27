//! The process's one LAN engine, shared by every front end (EOS, Steam).
//!
//! The game key is the exe's name, not an SDK id: Steam and EOS front ends start the
//! engine in whatever order the game happens to call them, and copies on two PCs must
//! still agree on the key.
//!
//! Each front end drains its own event queue from its own tick, so SDK callbacks only
//! run where that SDK runs its own. Whoever ticks first moves new events from the core
//! into every front end's queue.

pub(crate) mod dns;
pub(crate) mod ipfwd;
pub(crate) mod vlan;

use peerparty_core::sync::{Condvar, traced::Mutex};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use peerparty_core::{Event, Lan};
use peerparty_protocol::catalog;

use crate::log;

pub use peerparty_hook_rt::host::net::Front;

/// A front end's queue keeps at most this many events; the oldest go first.
const QUEUE_LIMIT: usize = 4096;

/// Consolidated runtime state for the process's LAN engine, per-front event queues,
/// presence table, and layer-off/version-logging caches.
///
/// Lock discipline: `queues`, `presence`, `off_needed`, and `seen_versions` are
/// independent leaf mutexes; never hold any of them across LAN I/O or callback dispatch.
fn init_queues() -> Mutex<HashMap<Front, VecDeque<Event>>> {
    Mutex::new("net.queues", HashMap::new())
}

struct NetState {
    lan: OnceLock<Option<Lan>>,
    /// Non-blocking guard serializing `poll_events` + queue insertion so concurrent
    /// callers never drain/deliver LAN events out of order or block on SDK locks.
    polling: AtomicBool,
    queues: LazyLock<Mutex<HashMap<Front, VecDeque<Event>>>>,
    wake: Condvar,
    /// Each front end's part of our LAN presence ("steam", "eos").
    presence: Mutex<BTreeMap<&'static str, Vec<(String, String)>>>,
    dedicated: OnceLock<bool>,
    skip_logged: std::sync::Once,
    /// Turned-off layers this game turned out to need, in the order noticed (`needed_but_off`).
    off_needed: Mutex<Vec<&'static str>>,
    seen_versions: Mutex<Vec<Said>>,
}

impl NetState {
    const fn new() -> Self {
        Self {
            lan: OnceLock::new(),
            polling: AtomicBool::new(false),
            queues: LazyLock::new(init_queues),
            wake: Condvar::new(),
            presence: Mutex::new("net.presence", BTreeMap::new()),
            dedicated: OnceLock::new(),
            skip_logged: std::sync::Once::new(),
            off_needed: Mutex::new("net.off_needed", Vec::new()),
            seen_versions: Mutex::new("net.seen_versions", Vec::new()),
        }
    }
}

static STATE: NetState = NetState::new();

pub fn enabled() -> bool {
    crate::config::HookConfig::global().process.active
}

/// The game was started with Official Servers (`PEERPARTY_NETWORK=official`): every
/// networking layer is off (`skip`), every service on its own servers, and the LAN engine
/// never starts. Input, windows, split screen, saves and the overlay still run.
pub fn official_servers() -> bool {
    let c = crate::config::HookConfig::global();
    c.process.active && c.net.official
}

fn core_log(line: &str) {
    log!("{line}");
}

/// Peers meet peers of the same game: `PEERPARTY_GAME`, or else its exe's name, less a
/// dedicated server's "_server"-style ending (mygame_server.exe meets mygame.exe,
/// MyGameServer-Win64-Shipping.exe meets MyGame-Win64-Shipping.exe).
pub(crate) fn game_key() -> String {
    let stem = exe_stem();
    let env = crate::config::HookConfig::global().process.game.as_deref();
    let key = key_for(&stem, env);
    if env.is_none_or(|e| e.trim().is_empty())
        && key != format!("exe:{}", stem.to_ascii_lowercase())
    {
        log!(
            "lan game key {key} (a dedicated server's exe, {stem}, under its client's name; PEERPARTY_GAME overrides)"
        );
    }
    key
}

fn exe_stem() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "game".into())
}

/// The game key for exe stem `stem` and `PEERPARTY_GAME` value `env`.
fn key_for(stem: &str, env: Option<&str>) -> String {
    if let Some(name) = env {
        let name = name.trim().trim_end_matches(".exe").to_ascii_lowercase();
        if !name.is_empty() {
            return format!("exe:{name}");
        }
    }
    let stem = stem.to_ascii_lowercase();
    match server_exe(&stem) {
        ServerExe::Of(client) => format!("exe:{client}"),
        _ => format!("exe:{stem}"),
    }
}

/// What an exe's name says about it being a dedicated server.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ServerExe {
    /// Not a server's name.
    No,
    /// A server's, with its client's name: the server word taken out, the build tail
    /// kept (mygame_server -> mygame, MyGameServer-Win64-Shipping ->
    /// mygame-win64-shipping, MyGameServer_x64 -> mygame_x64).
    Of(String),
    /// A server's, with no client name in it (srcds, hlds, DedicatedServer).
    Only,
}

/// Build words after a name (Unreal's `-Win64-Shipping`, `-Cmd`, `_x64`,
/// `_nullrenderer`), looked past to find the server word before them.
const BUILD_TAIL: &[&str] = &[
    "win64",
    "win32",
    "x64",
    "x86",
    "shipping",
    "cmd",
    "test",
    "development",
    "debuggame",
    "debug",
    "nullrenderer",
];

/// Endings that make a name a server's, longest first.
const SERVER_WORD: &[&str] = &[
    "dedicatedserver",
    "dedicated_server",
    "dedicated-server",
    "dedicated server",
    "dedicated",
    "server",
];

/// Names that are a dedicated server's whole: Valve's Source and GoldSrc servers, and
/// servers named only for what they are.
const SERVER_ONLY: &[&str] = &[
    "srcds",
    "hlds",
    "server",
    "dedicated",
    "dedicatedserver",
    "dedicated_server",
    "dedicated server",
];

const SEPARATORS: [char; 4] = ['_', '-', ' ', '.'];

/// Reads a lowercase exe stem: the build tail is looked past, then a server word (or a
/// whole server name) decides. Too little left before the word (xserver, observer)
/// isn't a client's name, so not a server's either.
pub(crate) fn server_exe(stem: &str) -> ServerExe {
    // Peel build words off the end ("mygameserver-win64-shipping-cmd").
    let mut base = stem;
    while let Some(cut) = base.rfind(SEPARATORS) {
        if !BUILD_TAIL.contains(&&base[cut + 1..]) {
            break;
        }
        base = &base[..cut];
    }
    if SERVER_ONLY.contains(&base) {
        return ServerExe::Only;
    }
    // The tail goes back on the client's name, less a console build's "-cmd".
    let mut tail = String::new();
    let mut rest = &stem[base.len()..];
    while let Some(sep) = rest.chars().next() {
        let word_end = rest[1..].find(SEPARATORS).map_or(rest.len(), |i| i + 1);
        if &rest[1..word_end] != "cmd" {
            tail.push(sep);
            tail.push_str(&rest[1..word_end]);
        }
        rest = &rest[word_end..];
    }
    for word in SERVER_WORD {
        if let Some(before) = base.strip_suffix(word) {
            let client = before.trim_end_matches(SEPARATORS);
            return if client.len() >= 3 {
                ServerExe::Of(format!("{client}{tail}"))
            } else {
                ServerExe::No
            };
        }
    }
    ServerExe::No
}

/// The presence key a dedicated server says so in ("1"): the overlay shows it as a
/// server, not a player, and doesn't compare its build with a client's.
pub const SERVER_KEY: &str = "peerparty:server";

/// The presence key a game server's host names it in (its advertised name), which the
/// overlay shows in place of the host's player name for a dedicated server.
pub const SERVER_NAME_KEY: &str = "peerparty:server_name";

/// The presence key a companion server child publishes its parent player's PeerId (hex) in,
/// so the parent can bridge invites to lobbies or game servers the companion hosts.
pub const HOST_KEY: &str = "peerparty:host";

/// Whether this process is a dedicated server, decided when the LAN starts:
/// `PEERPARTY_DEDICATED` (1 or 0) says so; else it started a Steam game server without
/// starting Steam's client API (what a Steam dedicated server is, whatever its exe is
/// called: some games run their own exe as one, with a switch); else its exe's name does
/// (`server_exe`). A server takes a server identity slot, never a player's (core's
/// `Identity::claim_server`).
pub fn dedicated() -> bool {
    *STATE.dedicated.get_or_init(|| {
        let stem = exe_stem();
        let env = crate::config::HookConfig::global()
            .process
            .dedicated
            .clone();
        let steam_alone = crate::steam::gs::server_started() && !crate::steam::client_started();
        let (on, why) = dedicated_for(&stem, env.as_deref(), steam_alone);
        log!(
            "lan: {} ({why})",
            if on {
                "a dedicated server"
            } else {
                "a player's copy"
            }
        );
        on
    })
}

/// Non-latching early dedicated-server check used before game SDKs initialize (e.g., at
/// `ws2_32.dll` attach time in `vlan::init()`). Checks `STATE.dedicated` if already set,
/// otherwise evaluates `PEERPARTY_DEDICATED` and the executable name without latching
/// `STATE.dedicated`, so a client executable running as a Steam dedicated server (via
/// `SteamGameServer_Init` without `SteamAPI_Init`) can still be detected later when the
/// LAN starts.
pub fn dedicated_by_process() -> bool {
    let stem = exe_stem();
    let env = crate::config::HookConfig::global()
        .process
        .dedicated
        .clone();
    dedicated_early_from(&STATE.dedicated, &stem, env.as_deref())
}

fn dedicated_early_from(cell: &OnceLock<bool>, stem: &str, env: Option<&str>) -> bool {
    if let Some(d) = cell.get().copied() {
        return d;
    }
    dedicated_for(stem, env, false).0
}

fn dedicated_for(stem: &str, env: Option<&str>, steam_alone: bool) -> (bool, &'static str) {
    match env.map(str::trim) {
        Some("1") => return (true, "PEERPARTY_DEDICATED=1"),
        Some("0") => return (false, "PEERPARTY_DEDICATED=0"),
        _ => {}
    }
    if steam_alone {
        return (true, "it started a Steam game server and no Steam client");
    }
    match server_exe(&stem.to_ascii_lowercase()) {
        ServerExe::No => (
            false,
            "neither its exe's name nor a Steam game server says server",
        ),
        _ => (true, "its exe's name is a dedicated server's"),
    }
}

/// Whether a LAN peer is a dedicated server (its presence says so).
pub fn is_server_peer(peer: peerparty_core::PeerId) -> bool {
    lan_if_started().is_some_and(|l| {
        l.presence(peer)
            .iter()
            .any(|(k, v)| k == SERVER_KEY && v == "1")
    })
}

/// The host peer id (hex) a companion server advertises in `peerparty:host`, if any.
pub fn companion_host(peer: peerparty_core::PeerId) -> Option<String> {
    lan_if_started()?
        .presence(peer)
        .into_iter()
        .find(|(k, v)| k == HOST_KEY && !v.trim().is_empty())
        .map(|(_, v)| v.trim().to_ascii_lowercase())
}

/// Companion server peers spawned by `host` that are currently on the LAN.
pub fn companions_of(host: peerparty_core::PeerId) -> Vec<peerparty_core::PeerId> {
    let Some(lan) = lan_if_started() else {
        return Vec::new();
    };
    let wanted = host.hex();
    lan.peers()
        .into_iter()
        .map(|(p, _)| p)
        .filter(|&p| {
            lan.presence(p)
                .iter()
                .any(|(k, v)| k == HOST_KEY && v.eq_ignore_ascii_case(&wanted))
        })
        .collect()
}

/// Companion server peers spawned by this process that are currently on the LAN.
pub fn my_companions() -> Vec<peerparty_core::PeerId> {
    let Some(lan) = lan_if_started() else {
        return Vec::new();
    };
    companions_of(lan.me())
}

fn parse_host_id(host: &str) -> Option<peerparty_core::PeerId> {
    if host.len() != 32 {
        return None;
    }
    peerparty_core::PeerId::from_hex(host)
}

/// Whether `peer` is a companion server whose host player (`peerparty:host`) is this
/// process or another live peer on the LAN.
pub fn has_live_host(peer: peerparty_core::PeerId) -> bool {
    let Some(lan) = lan_if_started() else {
        return false;
    };
    let Some(host) = companion_host(peer).and_then(|h| parse_host_id(&h)) else {
        return false;
    };
    lan.me() == host || lan.peers().iter().any(|(p, _)| *p == host)
}

/// Whether `PEERPARTY_SKIP` (a list of `catalog::LAYERS` ids: swap, invite, eos, steam,
/// party, pfmp, playfab, photon, ugs, galaxy, dns, ipfwd, calls, ...) turns off one of
/// PeerParty's layers, for a game that objects to it.
pub fn skip(layer: &str) -> bool {
    let c = crate::config::HookConfig::global();
    STATE.skip_logged.call_once(|| {
        if c.net.official {
            let off: Vec<&str> = catalog::network_layers().map(|l| l.id).collect();
            log!("network: Official Servers: peerparty's networking is off for this game (layers off: {}); every service uses its own servers", off.join(", "));
        }
        if !c.net.skip.is_empty() {
            log!("skipping peerparty layers: {}", c.net.skip.join(", "));
        }
    });
    c.skips(layer)
}

/// The game uses what `layer` covers (it loaded that service's SDK, or looked up its
/// servers): if the player turned the layer off, it's noted for the overlay, which says
/// what that costs and where to turn it back on. Nothing when the layer is on.
pub fn needed_but_off(layer: &'static str) {
    // With Official Servers every networking layer is off by the player's choice: the
    // overlay says that once (`invite::why_not`), not what each layer costs.
    if !skip(layer) || official_servers() {
        return;
    }
    let mut v = crate::sys::lock(&STATE.off_needed);
    if !v.contains(&layer) {
        v.push(layer);
        log!(
            "{layer}: the game uses it, but it's turned off for this game (PEERPARTY_SKIP), so peerparty leaves it alone"
        );
    }
}

/// The turned-off layers that matter in this run, for the overlay: the general ones
/// whenever they're off, a service's only once the game used that service.
pub fn off_layers() -> Vec<&'static str> {
    if official_servers() {
        return Vec::new();
    }
    // The layers that touch every game: whenever one is off, the overlay says so.
    let mut v: Vec<&'static str> = catalog::always_reported_layers()
        .map(|l| l.id)
        .filter(|l| skip(l))
        .collect();
    v.extend(crate::sys::lock(&STATE.off_needed).iter().copied());
    v
}

/// The service layers among `off_layers` (what invites and lobbies travel through).
pub fn services_off() -> Vec<&'static str> {
    crate::sys::lock(&STATE.off_needed).clone()
}

/// The engine, started on first use (only in a game started through PeerParty).
/// The game is exiting: deletes the router port mappings internet play made (their
/// leases would end them anyway). Starts nothing that isn't running.
pub fn on_exit() {
    vlan::on_exit();
    if let Some(Some(l)) = STATE.lan.get() {
        l.release_port_maps();
        // A run started while this one finishes exiting gets this player's slot.
        l.release_slot();
    }
}

pub fn lan() -> Option<&'static Lan> {
    // Official Servers: no LAN engine at all (no beacons, peer connections, internet
    // play or voice), whatever asks for it.
    if !enabled() || official_servers() {
        return None;
    }
    STATE
        .lan
        .get_or_init(|| match Lan::global(&game_key(), dedicated(), core_log) {
            Ok(l) => {
                if l.server() {
                    log!("lan: this copy takes a server slot of its own, not a player's");
                    crate::sys::lock(&STATE.presence)
                        .insert("server", vec![(SERVER_KEY.into(), "1".into())]);
                }
                if let Some(host) = crate::config::HookConfig::global()
                    .process
                    .companion_of
                    .as_deref()
                {
                    log!("lan: companion server of {host}");
                    crate::sys::lock(&STATE.presence)
                        .insert("host", vec![(HOST_KEY.into(), host.into())]);
                }
                crate::saves::learn_lan(&l);
                crate::saves::learn_slot(&l);
                crate::saves::adopt_earlier_ids(&l);
                let build = build_id();
                log!("lan: this copy's game build is {build}");
                crate::sys::lock(&STATE.presence).insert("build", vec![(BUILD_KEY.into(), build)]);
                let version = version();
                log!("lan: this copy is peerparty {version}");
                crate::sys::lock(&STATE.presence)
                    .insert("version", vec![(VERSION_KEY.into(), version)]);
                l.set_presence(
                    crate::sys::lock(&STATE.presence)
                        .values()
                        .flatten()
                        .cloned()
                        .collect(),
                );
                if let Err(err) = std::thread::Builder::new()
                    .name("peerparty-ws2-check".into())
                    .spawn(|| {
                        let mut gap_logged = false;
                        for wait in [0, 1, 3, 10] {
                            std::thread::sleep(std::time::Duration::from_secs(wait));
                            let rewrapped = crate::sys::detour::batch(|| {
                                ipfwd::rewrap_patched()
                                    + dns::rewrap_patched()
                                    + winhttp_guard::rewrap_patched()
                            });
                            if rewrapped > 0 {
                                log!(
                                    "net: cooperatively re-wrapped {rewrapped} patched network hook(s)"
                                );
                            }
                            if !gap_logged
                                && !ipfwd::connect_rewrapped()
                                && connect_patched_by().is_some()
                            {
                                gap_logged = true;
                            }
                        }
                    })
                {
                    log!("net: failed to spawn peerparty-ws2-check thread: {err}");
                }
                Some(l)
            }
            Err(e) => {
                log!("lan could not start: {e}");
                None
            }
        })
        .as_ref()
}

pub(crate) mod winhttp_guard;
mod ws2_check;
use ws2_check::connect_patched_by;

/// The engine if something already started it (never starts it).
pub fn lan_if_started() -> Option<&'static Lan> {
    STATE.lan.get().and_then(|l| l.as_ref())
}

/// The front ends that have subscribed: the SDKs the game uses through PeerParty.
pub fn fronts() -> Vec<Front> {
    let mut f: Vec<Front> = crate::sys::lock(&STATE.queues).keys().copied().collect();
    f.sort_by_key(|f| f.name());
    f
}

/// The presence key carrying each copy's game build (`build_id`).
pub const BUILD_KEY: &str = "peerparty:build";

/// The presence key carrying each copy's PeerParty version (`version`). Only logged:
/// the wire protocol's own version (the handshake) decides who can talk.
pub const VERSION_KEY: &str = "peerparty:version";

/// Which PeerParty this is: the launcher's version and commit (`PEERPARTY_VERSION`,
/// which it sets for the game), else the hook's package version.
pub fn version() -> String {
    crate::config::HookConfig::global()
        .process
        .version
        .clone()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

/// Logs whether a peer runs the same PeerParty as us, so a log shows mismatched copies:
/// when it first says, and the few times it says something else (a version doesn't
/// change while a copy runs; a peer that keeps changing it gets no more lines).
/// Whether `peer` runs this PeerParty version or newer (what it says in its presence;
/// one that says none is older): messages older copies would take for something else go
/// only to newer ones.
pub fn peer_at_least(lan: &Lan, peer: peerparty_core::PeerId, at_least: (u32, u32, u32)) -> bool {
    let theirs = lan
        .presence(peer)
        .into_iter()
        .find(|(k, _)| k == VERSION_KEY)
        .map(|(_, v)| v);
    theirs
        .as_deref()
        .and_then(version_numbers)
        .is_some_and(|v| v >= at_least)
}

/// The numbers a version string starts with ("0.4.7 (abc1234)" is 0, 4, 7).
fn version_numbers(v: &str) -> Option<(u32, u32, u32)> {
    let head = v
        .trim()
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .next()?;
    let mut n = head.split('.').map(|p| p.parse::<u32>().ok());
    Some((n.next()??, n.next()??, n.next().flatten().unwrap_or(0)))
}

fn check_version(lan: &Lan, peer: peerparty_core::PeerId) {
    let theirs = lan
        .presence(peer)
        .into_iter()
        .find(|(k, _)| k == VERSION_KEY)
        .map(|(_, v)| v);
    let here = lan.peers().iter().any(|(p, _)| *p == peer);
    if !says_version(here, theirs.as_deref()) {
        return;
    }
    if !note_version(&mut crate::sys::lock(&STATE.seen_versions), peer, &theirs) {
        return;
    }
    let mine = version();
    match theirs {
        Some(t) if t == mine => log!("lan: {peer} runs the same peerparty ({t})"),
        Some(t) => log!("lan: {peer} runs a different peerparty: {t} (this copy: {mine})"),
        None => {
            log!("lan: {peer} doesn't say its peerparty version (older than this copy: {mine})")
        }
    }
}

/// What a peer last said its version was, and how many different things it has said.
struct Said {
    peer: peerparty_core::PeerId,
    version: Option<String>,
    times: u32,
}

/// Versions logged per peer, and peers remembered (the oldest are forgotten).
const VERSION_LINES: u32 = 4;
const VERSION_PEERS: usize = 1024;

/// Records what `peer` says its version is. Whether to log it: it's new for that peer,
/// and the peer hasn't used up its lines.
fn note_version(
    seen: &mut Vec<Said>,
    peer: peerparty_core::PeerId,
    theirs: &Option<String>,
) -> bool {
    if let Some(s) = seen.iter_mut().find(|s| s.peer == peer) {
        if s.version == *theirs {
            return false;
        }
        s.version = theirs.clone();
        s.times = s.times.saturating_add(1);
        return s.times <= VERSION_LINES;
    }
    if seen.len() >= VERSION_PEERS {
        seen.remove(0);
    }
    seen.push(Said {
        peer,
        version: theirs.clone(),
        times: 1,
    });
    true
}

/// Whether a presence change tells us anything about a peer's version. A peer that left
/// has its presence cleared (a `PresenceChanged` comes just before `PeerLeft`), which
/// isn't the peer saying no version: only one still connected can be "older".
fn says_version(connected: bool, theirs: Option<&str>) -> bool {
    connected || theirs.is_some()
}

/// A fingerprint of the game's version: the sizes of the files that change between
/// versions (the exe, and for Unity games GameAssembly.dll / Assembly-CSharp.dll, whose
/// player exe never changes). Sizes, not dates, so copies of one install agree.
pub fn build_id() -> String {
    let Ok(exe) = std::env::current_exe() else {
        return String::new();
    };
    let dir = exe
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let files = [
        exe.clone(),
        dir.join("GameAssembly.dll"),
        dir.join(format!("{stem}_Data"))
            .join("Managed")
            .join("Assembly-CSharp.dll"),
    ];
    let mut h = peerparty_core::hash::Fnv1a64::new();
    for f in files {
        let len = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
        h.write_bytes(&len.to_le_bytes());
    }
    format!("{:016x}", h.finish_u64())
}

/// Whether a peer runs the same game build (unknown counts as the same: an older
/// PeerParty doesn't say). A dedicated server and its clients are different programs,
/// so their builds are never compared.
pub fn same_build(peer: peerparty_core::PeerId) -> bool {
    let Some(lan) = lan_if_started() else {
        return true;
    };
    if lan.server() || is_server_peer(peer) {
        return true;
    }
    let theirs = lan
        .presence(peer)
        .into_iter()
        .find(|(k, _)| k == BUILD_KEY)
        .map(|(_, v)| v);
    let mine = crate::sys::lock(&STATE.presence)
        .get("build")
        .and_then(|v| v.first().map(|(_, b)| b.clone()));
    match (theirs, mine) {
        (Some(t), Some(m)) => t == m,
        _ => true,
    }
}

/// Replaces one front end's part of our LAN presence; the LAN gets all of them.
pub fn set_presence(source: &'static str, kv: Vec<(String, String)>) {
    {
        let mut p = crate::sys::lock(&STATE.presence);
        p.insert(source, kv);
    }
    if let Some(lan) = lan() {
        // Snapshot after `lan()` so keys inserted during first-time LAN init
        // (`build`, `version`, `server`, `host`) are never overwritten by a stale copy.
        let all: Vec<(String, String)> = crate::sys::lock(&STATE.presence)
            .values()
            .flatten()
            .cloned()
            .collect();
        lan.set_presence(all);
    }
}

/// Front ends that want events. Events reach only the queues that exist.
pub fn subscribe(front: Front) {
    crate::sys::lock(&STATE.queues).entry(front).or_default();
}

/// Ticks the engine and hands `front` its events, oldest first.
pub fn take(front: Front) -> Vec<Event> {
    let Some(lan) = STATE.lan.get().and_then(|l| l.as_ref()) else {
        return Vec::new();
    };
    poll_and_distribute(lan);
    let mut q = crate::sys::lock(&STATE.queues);
    q.get_mut(&front)
        .map(|q| q.drain(..).collect())
        .unwrap_or_default()
}

/// Waits up to `timeout` for at least one event to be queued for `front`, returning
/// immediately if its queue is already non-empty.
pub fn wait_events(front: Front, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut q = crate::sys::lock(&STATE.queues);
    loop {
        if q.get(&front).is_some_and(|v| !v.is_empty()) {
            return;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        q = q.wait_timeout(&STATE.wake, left);
    }
}

/// Ticks the engine and takes from `front`'s queue the first event `want` picks,
/// leaving the rest in place for whoever waits on them. For a queue several waiters
/// share, each on its own thread (PlayFab's web API serves each request on one), where
/// `take` would hand one waiter, and so lose, the others' answers. Events neither
/// `want` nor `others` cares for are dropped; of those `others` keeps, the newest
/// `SHARED_KEEP` stay (an answer nobody waits for any more goes in time).
pub fn take_one(
    front: Front,
    want: impl Fn(&Event) -> bool,
    others: impl Fn(&Event) -> bool,
) -> Option<Event> {
    let lan = STATE.lan.get().and_then(|l| l.as_ref())?;
    poll_and_distribute(lan);
    let mut q = crate::sys::lock(&STATE.queues);
    pick(q.get_mut(&front)?, want, others)
}

const SHARED_KEEP: usize = 64;

fn pick(
    q: &mut VecDeque<Event>,
    want: impl Fn(&Event) -> bool,
    others: impl Fn(&Event) -> bool,
) -> Option<Event> {
    let found = q.iter().position(&want).and_then(|i| q.remove(i));
    q.retain(|e| others(e));
    while q.len() > SHARED_KEEP {
        q.pop_front();
    }
    found
}

/// Ticks the engine and hands its events to the front ends, without being one (the
/// typed-IP forwarder, ipfwd.rs, runs a game with no SDK this way).
pub fn pump() {
    let Some(lan) = STATE.lan.get().and_then(|l| l.as_ref()) else {
        return;
    };
    poll_and_distribute(lan);
}

struct PollGuard<'a>(&'a AtomicBool);

impl<'a> PollGuard<'a> {
    fn try_acquire(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Self(flag))
    }
}

impl Drop for PollGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

enum Target {
    All,
    One(Front),
}

/// Drains newly arrived LAN events and enqueues them onto front-end queues in FIFO order.
///
/// Serialized via a non-blocking guard (`STATE.polling`) so concurrent `take`/`take_one`/`pump`
/// callers never process disjoint `lan.poll()` batches out of order across `ipfwd::event`,
/// `check_version`, `invite::arrived`, and queue insertion, while avoiding any blocking wait
/// that could deadlock with callers holding SDK locks.
fn poll_and_distribute(lan: &Lan) {
    let Some(_guard) = PollGuard::try_acquire(&STATE.polling) else {
        return;
    };
    let events = poll_events(lan);
    if events.is_empty() {
        return;
    }
    let fronts_snap = events
        .iter()
        .any(|ev| matches!(ev, Event::Invite { .. }))
        .then(fronts);
    let routed: Vec<(Target, Event)> = events
        .into_iter()
        .filter_map(|ev| {
            let target = match fronts_snap.as_deref() {
                Some(f) => resolve_target(&ev, f)?,
                None => Target::All,
            };
            Some((target, ev))
        })
        .collect();
    if routed.is_empty() {
        return;
    }
    {
        let mut q = crate::sys::lock(&STATE.queues);
        for (target, ev) in routed {
            enqueue(&mut q, target, ev);
        }
    }
    STATE.wake.notify_all();
}

/// Ticks the LAN engine and processes side-effecting events (`ipfwd`, version logging,
/// invite filtering/routing) without holding `STATE.queues`, returning only the events
/// to enqueue onto front-end queues.
fn poll_events(lan: &Lan) -> Vec<Event> {
    lan.tick();
    let fresh = lan.poll();
    let mut out = Vec::with_capacity(fresh.len());
    for ev in fresh {
        crate::net::ipfwd::event(&ev);
        if let Event::PresenceChanged(peer) = &ev {
            check_version(lan, *peer);
        }
        if let Event::Invite {
            from,
            connect,
            lobby,
        } = &ev
        {
            if connect == crate::invite::JOIN_REQUEST {
                crate::invite::join_requested(*from);
                continue;
            }
            if connect == crate::invite::JOIN_TOGETHER || connect == crate::invite::JOIN_NOWHERE {
                crate::invite::join_answered(*from, connect);
                continue;
            }
            if let Some(code) = connect.strip_prefix(crate::invite::CODE_PREFIX) {
                if lobby.is_none() {
                    crate::invite::code_arrived(*from, code);
                    continue;
                }
                // An older copy sent a Photon room code alongside a real lobby: strip
                // the code so the real lobby invite reaches the game.
                let ev = Event::Invite {
                    from: *from,
                    connect: String::new(),
                    lobby: lobby.clone(),
                };
                if already_there("", lobby.as_ref()) {
                    continue;
                }
                crate::invite::arrived(&ev);
                out.push(ev);
                continue;
            }
            if already_there(connect, lobby.as_ref()) {
                continue;
            }
            crate::invite::arrived(&ev);
        }
        out.push(ev);
    }
    out
}

fn enqueue(q: &mut HashMap<Front, VecDeque<Event>>, target: Target, ev: Event) {
    match target {
        Target::All => {
            for queue in q.values_mut() {
                if queue.len() >= QUEUE_LIMIT {
                    queue.pop_front();
                }
                queue.push_back(ev.clone());
            }
        }
        Target::One(front) => {
            if let Some(queue) = q.get_mut(&front) {
                if queue.len() >= QUEUE_LIMIT {
                    queue.pop_front();
                }
                queue.push_back(ev);
            }
        }
    }
}

/// Hands an event to the front ends again: an invite the player accepted in the
/// overlay (invite.rs). They pick it up on their next tick.
pub fn redeliver(ev: Event) {
    if let Event::Invite { connect, lobby, .. } = &ev
        && already_there(connect, lobby.as_ref())
    {
        return;
    }
    let target = if matches!(ev, Event::Invite { .. }) {
        let fronts = fronts();
        let Some(t) = resolve_target(&ev, &fronts) else {
            return;
        };
        t
    } else {
        Target::All
    };
    {
        let mut q = crate::sys::lock(&STATE.queues);
        enqueue(&mut q, target, ev);
    }
    STATE.wake.notify_all();
}

/// An invite to a lobby we're already in, or to the place our own rich presence
/// already points at, is dropped: games tend to leave and rejoin on it.
fn already_there(connect: &str, lobby: Option<&peerparty_core::Lobby>) -> bool {
    let Some(lan) = STATE.lan.get().and_then(|l| l.as_ref()) else {
        return false;
    };
    let mine = crate::invite::my_carrier_lobbies(lan);
    let in_lobby = lobby.is_some_and(|l| mine.iter().any(|m| m.id == l.id));
    let in_connect = !connect.is_empty()
        && (crate::invite::is_my_connect(connect) || mine.iter().any(|m| m.id == connect));
    if in_lobby || in_connect {
        log!("invite ignored: already there ({connect})");
    }
    in_lobby || in_connect
}

/// An invite is accepted through one SDK only, or the game would join twice.
/// Resolved outside `STATE.queues` because `invite::taker` queries SDK front-end locks.
fn resolve_target(ev: &Event, fronts: &[Front]) -> Option<Target> {
    let Event::Invite { connect, lobby, .. } = ev else {
        return Some(Target::All);
    };
    // One front end takes it (invite/mod.rs `taker`): an EOS custom invite or request
    // to join is EOS's alone, a PlayFab lobby's connection string the PlayFab
    // Multiplayer library's; else Steam for a Steam lobby or a connect string the game
    // listens for, then Galaxy's join requests, then EOS's lobbies, sessions and presence.
    let ns = lobby.as_ref().map(|l| l.namespace.as_str());
    crate::invite::taker(connect, ns, fronts).map(Target::One)
}

#[cfg(test)]
mod tests;
