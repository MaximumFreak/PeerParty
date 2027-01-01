//! PeerParty's own EOS layer (on in every game started by peerparty, which sets PEERPARTY_ACTIVE).
//!
//! The game keeps its own EOS SDK loaded and running; PeerParty takes over the
//! multiplayer surface by name (see swap.rs):
//!
//! - Connect, Auth, UserInfo, Friends, ids, Lobby (+ Search / Details / Modification,
//!   invites), Sessions (the same, plus active sessions and registered players),
//!   Presence, CustomInvites, P2P and voice (RTC, RTCAudio, RTCData, the lobby's RTC
//!   room; rtc.rs over voice.rs) run on the shared LAN core; Title and Player Data
//!   Storage are answered from disk (storage.rs). Everything else that could see a
//!   PeerParty id fails fast with the SDK's own "no connection" result (see fail.rs,
//!   table.rs).
//! - Platform, logging and string helpers stay with the real SDK. Its
//!   `EOS_Platform_Create` starts the LAN engine and its `EOS_Platform_Tick` runs
//!   PeerParty's callbacks, on the game's thread, after the SDK's own.

mod abi;
mod custominvites;
mod fail;
mod ids;
mod lobby;
mod p2p;
mod presence;
mod rtc;
mod sessions;
mod shared_handles;
pub(crate) mod storage;
mod table;
mod ui;
mod users;

use peerparty_core::sync::traced::Mutex;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;
use peerparty_core::{Event, Lan, Lobby, PeerId};

use crate::log;
use crate::net::{self, Front};
use crate::sys::pe::Export;

pub(crate) use crate::sys::lock_order::lock_sdk;

/// Returns whether the EOS LAN shim is enabled.
pub fn enabled() -> bool {
    net::enabled()
}

pub(crate) fn lan() -> Option<&'static Lan> {
    net::lan()
}

// ---- callbacks, always run from EOS_Platform_Tick ----

type Later = Box<dyn FnOnce() + Send>;

/// Process-global EOS LAN runtime state (callback queues, listeners, owned handles, and
/// export-resolution caches).
///
/// # Lock ordering
/// Never hold any lock while invoking queued `Later` closures or registered `Listener`
/// callbacks:
/// 1. `due` -> `later` (only in `run_later`, which drains expired `due` entries into `later`).
/// 2. `listeners`, `owned`, `ours`, `noted` — leaf locks, never nested with each other or
///    with `due`/`later`.
///
/// `ticks` is a lock-free atomic counter; `product` is initialized once via `OnceLock`.
struct EosState {
    later: Mutex<Vec<Later>>,
    due: Mutex<Vec<(Instant, Later)>>,
    listeners: LazyLock<Mutex<BTreeMap<u64, Listener>>>,
    /// Handed-out values by start address, with FIFO insertion order for eviction.
    owned: LazyLock<Mutex<OwnedRegistry>>,
    ticks: AtomicU32,
    product: OnceLock<String>,
    ours: LazyLock<Mutex<std::collections::HashMap<String, bool>>>,
    noted: LazyLock<Mutex<HashSet<String>>>,
}

#[derive(Default)]
struct OwnedRegistry {
    map: BTreeMap<usize, Owned>,
}

impl EosState {
    const fn new() -> Self {
        Self {
            later: Mutex::new("eos.later", Vec::new()),
            due: Mutex::new("eos.due", Vec::new()),
            listeners: LazyLock::new(|| Mutex::new("eos.listeners", BTreeMap::new())),
            owned: LazyLock::new(|| {
                Mutex::new(
                    "eos.owned",
                    OwnedRegistry {
                        map: BTreeMap::new(),
                    },
                )
            }),
            ticks: AtomicU32::new(0),
            product: OnceLock::new(),
            ours: LazyLock::new(|| Mutex::new("eos.ours", std::collections::HashMap::new())),
            noted: LazyLock::new(|| Mutex::new("eos.noted", HashSet::new())),
        }
    }
}

static STATE: EosState = EosState::new();

/// The ProductUserId string `peer` has in this process, as `EOS_ProductUserId_ToString` writes
/// it: what a game gets for its player and hands back to `EOS_RTC_JoinRoom` and the like.
pub fn product_user_id(peer: PeerId) -> String {
    ids::id_text(peer)
}

/// Maximum queued callbacks allowed in `STATE.later` and `STATE.due`.
const MAX_QUEUED_CALLBACKS: usize = 4096;

/// Runs `f` on the next tick, the way EOS completes every async call.
pub(crate) fn later(f: impl FnOnce() + Send + 'static) {
    let mut q = crate::sys::lock(&STATE.later);
    if q.len() >= MAX_QUEUED_CALLBACKS {
        crate::log::throttled("eos.later_full", 1, |n| {
            log!("eos-lan callback queue full ({MAX_QUEUED_CALLBACKS}), dropping callback n={n}");
        });
        return;
    }
    q.push(Box::new(f));
}

/// Runs `f` on the first tick after `wait`. Returns `false` if the delayed callback
/// queue is full and `f` was dropped. For calls a LAN finishes so much faster than
/// Epic's servers that games racing their own UI against them break.
pub(crate) fn later_after(wait: Duration, f: impl FnOnce() + Send + 'static) -> bool {
    let mut q = crate::sys::lock(&STATE.due);
    if q.len() >= MAX_QUEUED_CALLBACKS {
        crate::log::throttled("eos.due_full", 1, |n| {
            log!(
                "eos-lan delayed callback queue full ({MAX_QUEUED_CALLBACKS}), dropping callback n={n}"
            );
        });
        return false;
    }
    q.push((Instant::now() + wait, Box::new(f)));
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Registered but never fired (overlay, expiry, friend requests...).
    Never,
    ConnectLoginStatus,
    AuthLoginStatus,
    LobbyUpdate,
    LobbyMemberUpdate,
    LobbyMemberStatus,
    LobbyInviteReceived,
    LobbyInviteAccepted,
    JoinLobbyAccepted,
    SessionInviteReceived,
    SessionInviteAccepted,
    JoinSessionAccepted,
    PresenceChanged,
    JoinGameAccepted,
    P2PRequest,
    P2PEstablished,
    P2PClosed,
    P2PInterrupted,
    CustomInviteReceived,
    CustomInviteAccepted,
    CustomInviteRejected,
    RequestToJoinReceived,
    RequestToJoinAccepted,
    RequestToJoinRejected,
    RequestToJoinResponse,
    RtcParticipantStatus,
    RtcAudioParticipant,
    RtcBeforeRender,
    RtcData,
    RtcDataParticipant,
    LobbyRtcConnection,
    /// EOS_RTCAudio's AudioDevicesChanged: Windows' sound devices changed.
    RtcAudioDevices,
    /// EOS_UI's display settings: PeerParty's overlay opening and closing.
    DisplaySettings,
}

struct Listener {
    kind: Kind,
    func: usize,
    client_data: usize,
    socket: Option<String>,
}

const MAX_LISTENERS: usize = 1024;
const MAX_OWNED: usize = 4096;

pub(crate) fn add_listener(
    kind: Kind,
    func: usize,
    client_data: usize,
    socket: Option<String>,
) -> u64 {
    if func == 0 {
        return 0;
    }
    let id = fail::next_notify();
    let mut listeners = crate::sys::lock(&STATE.listeners);
    if listeners.len() >= MAX_LISTENERS && !listeners.contains_key(&id) {
        listeners.pop_first();
    }
    listeners.insert(
        id,
        Listener {
            kind,
            func,
            client_data,
            socket,
        },
    );
    id
}

pub(crate) fn remove_listener(id: u64) {
    crate::sys::lock(&STATE.listeners).remove(&id);
}

/// Whether listener `id` is still registered (not removed since it was added).
pub(crate) fn listener_registered(id: u64) -> bool {
    crate::sys::lock(&STATE.listeners).contains_key(&id)
}

/// Snapshots matching listeners and invokes `notify(func, client_data)` for each one
/// that is still registered at the moment of invocation (re-checking after each callback
/// so a listener removed by an earlier callback in the same dispatch is never called with
/// freed `ClientData`). Returns `true` if at least one listener was invoked.
pub(crate) fn for_each_listener(
    kind: Kind,
    socket: Option<&str>,
    mut notify: impl FnMut(usize, usize),
) -> bool {
    let mut first: Option<(u64, usize, usize)> = None;
    let mut rest: Vec<(u64, usize, usize)> = Vec::new();
    {
        let listeners = crate::sys::lock(&STATE.listeners);
        for (id, l) in listeners.iter() {
            if l.kind != kind {
                continue;
            }
            let socket_ok = match (&l.socket, socket) {
                (Some(want), Some(have)) => want == have,
                _ => true,
            };
            if !socket_ok {
                continue;
            }
            let item = (*id, l.func, l.client_data);
            if first.is_none() {
                first = Some(item);
            } else {
                rest.push(item);
            }
        }
    }
    let Some((id0, func0, cd0)) = first else {
        return false;
    };
    let mut called = false;
    if listener_registered(id0) {
        called = true;
        notify(func0, cd0);
    }
    for (id, func, cd) in rest {
        if listener_registered(id) {
            called = true;
            notify(func, cd);
        }
    }
    called
}

/// Whether at least one listener of `kind` (matching `socket`, if any) is registered.
pub(crate) fn has_listeners(kind: Kind, socket: Option<&str>) -> bool {
    crate::sys::lock(&STATE.listeners)
        .values()
        .filter(|l| l.kind == kind)
        .any(|l| match (&l.socket, socket) {
            (Some(want), Some(have)) => want == have,
            _ => true,
        })
}

/// Calls an SDK-style callback with one info struct.
///
/// # Safety
/// If `func` is non-zero, it must be a valid `extern "system" fn(*const T)` function pointer
/// whose ABI matches `T`.
pub(crate) unsafe fn call<T>(func: usize, info: &T) {
    if func != 0 {
        // SAFETY: Caller guarantees non-zero `func` matches `extern "system" fn(*const T)`.
        let f: unsafe extern "system" fn(*const T) = unsafe { std::mem::transmute(func) };
        // SAFETY: `info` is a valid shared reference to `T` for the duration of the call.
        unsafe { f(info) };
    }
}

// ---- structs handed out by Copy* functions, owned until their Release ----

struct Owned {
    /// Bytes from the start the value covers.
    len: usize,
    _value: Box<dyn std::any::Any>,
    _strings: Vec<std::ffi::CString>,
}

// SAFETY: `hand_out` only stores plain C ABI structs whose pointers target co-owned
// `_strings`, the struct itself, static/interned handles, or null. `Owned` lives behind
// `STATE.owned`'s mutex and its erased value is never dereferenced until `release` drops it.
unsafe impl Send for Owned {}

/// Keeps `value` (and the strings it points into) alive until `release`. The game may
/// be given a field inside it (an attribute with its data beside it), so `release`
/// takes any address within the value.
pub(crate) fn hand_out<T: 'static>(value: T, strings: Vec<std::ffi::CString>) -> usize {
    let mut owned = crate::sys::lock(&STATE.owned);
    if owned.map.len() >= MAX_OWNED {
        crate::log::throttled("eos.owned_full", 1, |n| {
            log!(
                "eos-lan owned handle table full ({MAX_OWNED}), refusing eviction to avoid UAF n={n}"
            );
        });
        return 0;
    }
    let b = Box::new(value);
    let p = &*b as *const T as usize;
    owned.map.insert(
        p,
        Owned {
            len: std::mem::size_of::<T>().max(1),
            _value: b,
            _strings: strings,
        },
    );
    p
}

/// Frees the handed-out value `p` points into (the game's `*_Release`).
pub(crate) fn release(p: usize) {
    let mut owned = crate::sys::lock(&STATE.owned);
    let start = owned
        .map
        .range(..=p)
        .next_back()
        .filter(|(s, o)| p < **s + o.len)
        .map(|(s, _)| *s);
    if let Some(s) = start {
        owned.map.remove(&s);
    }
}

/// `s` cut to at most `max` bytes at a character boundary: what another player sent,
/// held to the SDK's documented limit before a game, which sized its buffers by that
/// limit, gets it.
pub(crate) fn clamp(s: &str, max: usize) -> &str {
    crate::sys::ffi::truncate_utf8(s, max)
}

/// A C string for a struct we hand out, kept in `keep` until the struct is released.
pub(crate) fn owned_str(keep: &mut Vec<std::ffi::CString>, s: &str) -> *const std::ffi::c_char {
    let c = std::ffi::CString::new(s)
        .or_else(|_| std::ffi::CString::new(s.replace('\0', "")))
        .unwrap_or_default();
    let p = c.as_ptr();
    keep.push(c);
    p
}

/// Throttled per-name call logging for PeerParty's own EOS functions.
pub(crate) fn trace(name: &str, detail: impl FnOnce() -> String) {
    crate::log::throttled(name, 4, |n| log!("eos-lan call {name} n={n} {}", detail()));
}

fn pump() {
    if STATE
        .ticks
        .fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(256)
    {
        crate::swap::patch_imports();
    }
    run_later();
    if let Some(lan) = lan() {
        for ev in net::take(Front::Eos) {
            dispatch(lan, ev);
        }
        rtc::pump(lan);
    }
    run_later();
}

pub(super) fn run_later() {
    {
        let mut due = crate::sys::lock(&STATE.due);
        if !due.is_empty() {
            let now = Instant::now();
            if due.iter().any(|(at, _)| *at <= now) {
                let mut ready = crate::sys::lock(&STATE.later);
                let items = std::mem::take(&mut *due);
                for (at, cb) in items {
                    if at <= now {
                        if ready.len() < MAX_QUEUED_CALLBACKS {
                            ready.push(cb);
                        } else {
                            crate::log::throttled("eos.later_full", 1, |n| {
                                log!(
                                    "eos-lan callback queue full ({MAX_QUEUED_CALLBACKS}), dropping due callback n={n}"
                                );
                            });
                        }
                    } else {
                        due.push((at, cb));
                    }
                }
            }
        }
    }
    // A callback may queue more; bound the rounds so a loop can't stall the frame.
    for _ in 0..8 {
        let batch = std::mem::take(&mut *crate::sys::lock(&STATE.later));
        if batch.is_empty() {
            return;
        }
        for f in batch {
            f();
        }
    }
}

#[cfg(test)]
pub(super) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn dispatch(lan: &Lan, ev: Event) {
    match &ev {
        Event::PeerJoined(p) => log!("eos-lan peer joined {p}"),
        Event::PeerLeft(p) => log!("eos-lan peer left {p}"),
        _ => {}
    }
    lobby::on_event(lan, &ev);
    sessions::on_event(lan, &ev);
    presence::on_event(lan, &ev);
    custominvites::on_event(lan, &ev);
    rtc::on_event(lan, &ev);
    p2p::on_event(lan, &ev);
}

/// The EOS lobby or session we're in, for "invite everyone to where I am".
pub fn current_lobby() -> Option<Lobby> {
    lan()?
        .my_lobbies(lobby::NS)
        .into_iter()
        .next()
        .or_else(sessions::current)
}

/// Our EOS presence join info, for invites from games that join through presence.
pub fn join_info() -> String {
    presence::my_join_info()
}

/// Whether a LAN invite is an EOS custom invite or request to join (custominvites.rs).
pub fn is_custom_invite(connect: &str) -> bool {
    custominvites::is_ours(connect)
}

/// Whether a LAN invite is an EOS request to join us.
pub fn is_request_to_join(connect: &str) -> bool {
    custominvites::is_request(connect)
}

/// The player declined a request to join in the overlay.
pub fn reject_request_to_join(from: PeerId) {
    custominvites::decline_request(from);
}

/// Lobby invite namespace carried by EOS.
pub const LOBBY_NS: &str = lobby::NS;
/// Session invite namespace carried by EOS.
pub const SESSIONS_NS: &str = sessions::NS;

/// Whether a LAN invite is a reply to an EOS request to join.
pub fn is_request_response(connect: &str) -> bool {
    custominvites::is_response(connect)
}

/// PeerParty's overlay opened or closed: games listening for EOS's display settings
/// hear it as Epic's overlay.
pub fn on_overlay_visible(on: bool) {
    if enabled() {
        ui::overlay_visible(on);
    }
}

/// Whether the game takes a "join game" through EOS presence.
pub fn takes_presence_joins() -> bool {
    presence::takes_joins()
}

/// The EOS product id the game created its platform with.
pub(crate) fn product_id() -> String {
    STATE.product.get().cloned().unwrap_or_default()
}

// ---- which function answers a name ----

crate::sys::ffi::ffi_fn! {
    /// `EOS_AntiCheatClient_BeginSession` / `EOS_AntiCheatServer_BeginSession` (handle,
    /// options): never returns.
    unsafe extern "system" fn anticheat_begin_session(_h: usize, _o: usize) -> i32 {
        crate::watch::stop("the game started an EOS Anti-Cheat session")
    }
}

/// PeerParty's function for an EOS export, or `None` to let the real one answer.
pub(crate) fn resolve(name: &str) -> Option<usize> {
    // Unity also probes native plugins for its own entry points; those aren't ours.
    if !name.starts_with("EOS_") {
        return None;
    }
    // A game that starts an EOS Anti-Cheat session uses anti-cheat: it is stopped, as when
    // an EasyAntiCheat module loads. The SDK exports these functions in every game, so
    // only the session start counts, not the export or the interface.
    if matches!(
        name,
        "EOS_AntiCheatClient_BeginSession" | "EOS_AntiCheatServer_BeginSession"
    ) {
        note(name, "stops the game (anti-cheat)");
        return Some(anticheat_begin_session as *const () as usize);
    }
    if let Some(f) = lan_answer(name) {
        note(name, "lan");
        return Some(f);
    }
    let entry = table::TABLE
        .binary_search_by(|(n, _, _)| (*n).cmp(name))
        .ok()
        .and_then(|i| table::TABLE.get(i).copied());
    let (class, slots) = match entry {
        Some((_, class, slots)) => (class, slots),
        // Newer than the table: guess from the name, else let the SDK answer.
        None if name.contains("_AddNotify") => (fail::Class::AddNotify, 4),
        None if name.contains("_RemoveNotify") => (fail::Class::Void, 3),
        None if name.ends_with("_Release") => (fail::Class::Void, 1),
        // An interface the LAN layer answers hands the game PeerParty's handles: the real
        // SDK must never get them. A function newer than the table there fails fast as its
        // name suggests (x64 only: on x86 the argument count is part of the handler).
        None if cfg!(target_pointer_width = "64") && lan_interface(name) => {
            let (class, slots) = guess(name);
            note(
                name,
                &format!(
                    "unknown, on an interface the LAN layer answers: fails fast ({class:?}, guessed from its name)"
                ),
            );
            return fail::handler(class, slots).map(|h| fail::noted(name, h));
        }
        None => {
            note(name, "unknown, passed to the SDK");
            return None;
        }
    };
    let f = fail::handler(class, slots).map(|h| fail::noted(name, h));
    if f.is_some() {
        note(name, &format!("fails fast ({class:?})"));
    }
    f
}

/// The LAN layer's own answer for `name`, if it has one. rtc.rs answers the lobby's RTC
/// room functions, so it comes before lobby.rs.
fn lan_answer(name: &str) -> Option<usize> {
    users::resolve(name)
        .or_else(|| rtc::resolve(name))
        .or_else(|| lobby::resolve(name))
        .or_else(|| sessions::resolve(name))
        .or_else(|| presence::resolve(name))
        .or_else(|| custominvites::resolve(name))
        .or_else(|| ui::resolve(name))
        .or_else(|| p2p::resolve(name))
        .or_else(|| storage::resolve(name))
}

/// `EOS_Lobby_Foo` -> `EOS_Lobby_`.
fn interface_of(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("EOS_")?;
    let end = rest.find('_')?;
    name.get(..4 + end + 1)
}

/// Whether the LAN layer answers functions of `name`'s interface (so its handles there
/// are PeerParty's): some function of the table with that prefix is answered.
fn lan_interface(name: &str) -> bool {
    let Some(prefix) = interface_of(name) else {
        return false;
    };
    if let Some(v) = crate::sys::lock(&STATE.ours).get(prefix) {
        return *v;
    }
    let v = table::TABLE
        .iter()
        .filter(|(n, _, _)| n.starts_with(prefix))
        .any(|(n, _, _)| lan_answer(n).is_some());
    crate::sys::lock(&STATE.ours).insert(prefix.to_string(), v);
    v
}

/// A fail-fast shape for a function newer than the table, from its name: a copy hands
/// back nothing (its out handle, the last of three arguments, nulled), a count or a
/// getter answers 0, the rest EOS_NoConnection.
fn guess(name: &str) -> (fail::Class, u8) {
    let verb = name.rsplit('_').next().unwrap_or(name);
    if verb.starts_with("Copy") {
        (fail::Class::Copy(2), 3)
    } else if verb.starts_with("Get") || verb.ends_with("Count") || verb.starts_with("Is") {
        (fail::Class::Zero, 4)
    } else {
        (fail::Class::Result, 4)
    }
}

fn note(name: &str, what: &str) {
    let mut noted = crate::sys::lock(&STATE.noted);
    if !noted.contains(name) {
        noted.insert(name.to_string());
        drop(noted);
        log!("eos-lan {name}: {what}");
    }
}

// ---- hooks on the real SDK ----

type PlatformCreateFn = unsafe extern "system" fn(*const abi::PlatformOptions) -> usize;
type PlatformTickFn = unsafe extern "system" fn(usize);
type RestartCheckFn = unsafe extern "system" fn(usize) -> i32;

/// Detours armed on the real EOS SDK's platform lifecycle exports.
struct EosDetours {
    create: DetourSlot<PlatformCreateFn>,
    tick: DetourSlot<PlatformTickFn>,
    restart_check: DetourSlot<RestartCheckFn>,
    logged_restart_check: std::sync::Once,
}

impl EosDetours {
    const fn new() -> Self {
        Self {
            create: DetourSlot::new(),
            tick: DetourSlot::new(),
            restart_check: DetourSlot::new(),
            logged_restart_check: std::sync::Once::new(),
        }
    }
}

static DETOURS: EosDetours = EosDetours::new();

/// EOS_Platform_CheckForLauncherAndRestart: a game asks whether Epic's launcher started
/// it, and if not, the SDK starts it again through the launcher and the game quits. One
/// that PeerParty started would leave PeerParty that way (and run once, not twice), so
/// the answer there is "carry on" (EOS_NoChange), in every mode. Returns the hooked
/// function, for the call logging to leave alone.
pub fn answer_restart_check(exports: &[Export]) -> Option<usize> {
    #[cfg(not(windows))]
    {
        let _ = exports;
        None
    }
    #[cfg(windows)]
    {
        let e = exports
            .iter()
            .find(|e| e.name == "EOS_Platform_CheckForLauncherAndRestart")?;
        // SAFETY: Export address resolves to `EOS_Platform_CheckForLauncherAndRestart` in the EOS DLL.
        let target: RestartCheckFn = unsafe { std::mem::transmute(e.addr) };
        DETOURS
            .restart_check
            .arm(
                target,
                detour_restart_check,
                "eos-lan",
                "EOS_Platform_CheckForLauncherAndRestart",
            )
            .then_some(e.addr as usize)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_restart_check(_platform: usize) -> i32 {
        DETOURS.logged_restart_check.call_once(|| log!("eos: the game asked to restart through Epic's launcher; told to carry on (PeerParty started it)"));
        abi::result::NO_CHANGE
    }
}

/// The game's EOS SDK just loaded. Returns the exports hooked here, which the generic
/// logging pass must leave alone.
pub fn attach(base: usize, module_name: &str, exports: &[Export]) -> HashSet<usize> {
    crate::swap::register(base, module_name, resolve);
    net::subscribe(Front::Eos);
    #[cfg(not(windows))]
    let skip = HashSet::new();
    #[cfg(windows)]
    let mut skip = HashSet::new();
    #[cfg(windows)]
    if let Some(e) = exports.iter().find(|e| e.name == "EOS_Platform_Create") {
        // SAFETY: Export address resolves to `EOS_Platform_Create` in the EOS DLL.
        let target: PlatformCreateFn = unsafe { std::mem::transmute(e.addr) };
        if DETOURS
            .create
            .arm(target, detour_create, "eos-lan", "EOS_Platform_Create")
        {
            skip.insert(e.addr as usize);
        }
    }
    #[cfg(windows)]
    if let Some(e) = exports.iter().find(|e| e.name == "EOS_Platform_Tick") {
        // SAFETY: Export address resolves to `EOS_Platform_Tick` in the EOS DLL.
        let target: PlatformTickFn = unsafe { std::mem::transmute(e.addr) };
        if DETOURS
            .tick
            .arm(target, detour_tick, "eos-lan", "EOS_Platform_Tick")
        {
            skip.insert(e.addr as usize);
        }
    }
    log!(
        "eos-lan on for {module_name}: {} functions are PeerParty's, the rest of the multiplayer surface fails fast",
        exports
            .iter()
            .filter(|e| lan_answer(&e.name).is_some())
            .count()
    );
    skip
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create(options: *const abi::PlatformOptions) -> usize {
        let product = if options.is_null() {
            None
        } else {
            // SAFETY: `options` is non-null and points to a caller-provided `PlatformOptions`.
            unsafe { ids::text((*options).ProductId) }
        };
        if let Some(p) = &product {
            let _ = STATE.product.set(p.clone());
        }
        lan();
        crate::swap::patch_imports();
        // SAFETY: Forwarding `options` to the original `EOS_Platform_Create` detour target.
        let platform = DETOURS.create.call_or(0, |hook| unsafe { hook.call(options) });
        {
            let _err = LastErrorGuard::new();
            log!(
                "eos-lan EOS_Platform_Create product={} -> {platform:#x}",
                product.unwrap_or_default()
            );
        }
        platform
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_tick(platform: usize) {
        // SAFETY: Forwarding `platform` to the original `EOS_Platform_Tick` detour target.
        DETOURS.tick.call_or((), |hook| unsafe { hook.call(platform) });
        let _err = LastErrorGuard::new();
        if let Err(panic) = std::panic::catch_unwind(pump) {
            let msg = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("non-string panic");
            log!("eos-lan pump panicked: {msg}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A function newer than the table on an interface the LAN layer answers never
    /// reaches the real SDK; on one it doesn't (real handles), it does.
    #[test]
    fn unknown_functions_on_lan_interfaces_fail_fast() {
        assert_eq!(interface_of("EOS_Lobby_Foo_Bar"), Some("EOS_Lobby_"));
        assert_eq!(interface_of("EOS_Initialize"), None);
        assert!(lan_interface("EOS_Lobby_SomethingNew"));
        assert!(!lan_interface("EOS_Achievements_SomethingNew"));
        assert_eq!(
            guess("EOS_Lobby_CopyThingByIndex"),
            (fail::Class::Copy(2), 3)
        );
        assert_eq!(guess("EOS_Lobby_GetThingCount"), (fail::Class::Zero, 4));
        assert_eq!(guess("EOS_Lobby_DoThing"), (fail::Class::Result, 4));
        if cfg!(target_pointer_width = "64") {
            assert!(resolve("EOS_Lobby_SomethingNew").is_some());
        }
        assert!(resolve("EOS_Achievements_SomethingNew").is_none());
    }

    #[test]
    fn the_restart_check_says_carry_on() {
        // SAFETY: `detour_restart_check` ignores its platform handle argument.
        assert_eq!(unsafe { detour_restart_check(0) }, abi::result::NO_CHANGE);
    }

    #[test]
    fn clamping_keeps_whole_characters() {
        assert_eq!(clamp("abc", 5), "abc");
        assert_eq!(clamp("abcdef", 3), "abc");
        assert_eq!(clamp("aé", 2), "a", "é is two bytes");
        assert_eq!(clamp("€€", 4), "€");
        assert_eq!(clamp("€", 0), "");
    }

    /// A value handed out is freed by its release, whichever field the game was given;
    /// an address outside every value frees nothing.
    #[test]
    fn release_takes_a_field_inside_the_value() {
        #[repr(C)]
        struct Pair {
            data: [u64; 4],
            info: u32,
        }
        let held = |p: usize| crate::sys::lock(&STATE.owned).map.contains_key(&p);
        let p = hand_out(
            Pair {
                data: [0; 4],
                info: 1,
            },
            Vec::new(),
        );
        // SAFETY: `p` is the live heap address of the `Pair` just registered by `hand_out`.
        let info = unsafe { &(*(p as *const Pair)).info } as *const u32 as usize;
        assert_ne!(info, p);
        let q = hand_out(7u64, Vec::new());
        release(usize::MAX);
        release(0);
        assert!(held(p) && held(q));
        release(info);
        assert!(!held(p), "released through its inner field");
        assert!(held(q));
        release(q);
        assert!(!held(q));
    }

    #[test]
    fn only_an_anti_cheat_session_start_stops_the_game() {
        let stop = anticheat_begin_session as *const () as usize;
        assert_eq!(resolve("EOS_AntiCheatClient_BeginSession"), Some(stop));
        assert_eq!(resolve("EOS_AntiCheatServer_BeginSession"), Some(stop));
        // The rest of the anti-cheat API is exported by every SDK build: not a reason.
        for name in [
            "EOS_AntiCheatClient_AddNotifyMessageToServer",
            "EOS_AntiCheatClient_EndSession",
            "EOS_Platform_GetAntiCheatClientInterface",
        ] {
            assert_ne!(resolve(name), Some(stop), "{name}");
        }
    }

    #[test]
    fn for_each_listener_skips_listener_removed_mid_dispatch() {
        let _guard = test_lock();
        let room = "mid-dispatch-remove-room";
        let id_a = add_listener(Kind::RtcData, 1, 10, Some(room.into()));
        let id_b = add_listener(Kind::RtcData, 2, 20, Some(room.into()));
        let mut called = Vec::new();
        let any = for_each_listener(Kind::RtcData, Some(room), |f, cd| {
            called.push((f, cd));
            if f == 1 {
                remove_listener(id_b);
            }
        });
        remove_listener(id_a);
        assert!(any);
        assert_eq!(called, vec![(1, 10)]);
    }

    #[test]
    fn hand_out_refuses_eviction_when_full_until_released() {
        let _guard = test_lock();
        let mut held = Vec::new();
        while crate::sys::lock(&STATE.owned).map.len() < MAX_OWNED {
            let p = hand_out(42u64, Vec::new());
            assert_ne!(p, 0);
            held.push(p);
        }
        let first = held[0];
        assert_eq!(hand_out(99u64, Vec::new()), 0, "must not evict live handle");
        assert!(
            crate::sys::lock(&STATE.owned).map.contains_key(&first),
            "oldest live handle must remain alive"
        );
        release(first);
        let replacement = hand_out(100u64, Vec::new());
        assert_ne!(replacement, 0, "freed slot must allow new handle");
        release(replacement);
        for p in held.into_iter().skip(1) {
            release(p);
        }
    }
}
