//! Typed hooks for the few Steam exports whose useful data is a return value
//! or an output struct. Everything else is a generic entry log.
//!
//! These hooks also let PeerParty hand the game Steam callbacks of its own (a LAN
//! friend's join request, a presence change), through whichever dispatch the game
//! uses: ManualDispatch (Steamworks.NET, Facepunch) gets them from
//! `GetNextCallback`, classic games through the `CCallbackBase` objects they
//! registered, after `SteamAPI_RunCallbacks`. PeerParty's own async calls (a LAN
//! lobby's `CreateLobby`) complete the same two ways: a `SteamAPICallCompleted_t` and
//! `GetAPICallResult`, or the `CCallResult` registered for the call.

pub(crate) mod active;
mod dispatch;
pub(crate) mod gns;
pub(crate) mod gs;
pub(crate) mod ids;
pub(crate) mod lan;
pub(crate) mod mm;
pub(crate) mod obj;
pub(crate) mod own;
pub(crate) mod p2p;
pub(crate) mod remote;
#[cfg(test)]
mod tests;
mod utils;
pub(crate) mod vt;
pub(crate) mod web;

pub use dispatch::{attach, deliver_server, dispatch_swap, note_dispatch, run_callbacks_hooked};
pub use utils::utils;

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};

use crate::log;
use crate::sys::detour::DetourSlot;

/// Which Steam module is being attached.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SteamSdk {
    /// `steam_api` / `steam_api64` client wrapper DLL.
    SteamApi,
    /// `steamclient` / `steamclient64` core DLL.
    SteamClient,
}

/// Summary of typed Steam hooks installed during attach.
pub struct Typed {
    /// Export addresses patched with typed detours and skipped by the generic pass.
    pub skip: HashSet<usize>,
    /// Number of typed hooks installed.
    pub hooked: usize,
}

#[repr(C)]
struct CallbackMsg {
    steam_user: i32,
    callback: i32,
    param: *mut u8,
    param_size: i32,
}

const _: () = assert!(std::mem::offset_of!(CallbackMsg, callback) == 4);

// Steam's S_API is __cdecl. That only differs from "system" (stdcall) on x86.
type InitFn = unsafe extern "C" fn() -> bool;
type InitFlatFn = unsafe extern "C" fn(*mut i8) -> i32;
type InternalInitFn = unsafe extern "C" fn(*const i8, *mut i8) -> i32;
type BGetFn = unsafe extern "C" fn(i32, *mut CallbackMsg, *mut i32) -> bool;
type NextCbFn = unsafe extern "C" fn(i32, *mut CallbackMsg) -> bool;
type ApiResultFn =
    unsafe extern "C" fn(i32, u64, *mut core::ffi::c_void, i32, i32, *mut bool) -> bool;

type PipeFn = unsafe extern "C" fn(i32);
type RunCallbacksFn = unsafe extern "C" fn();
type RegisterFn = unsafe extern "C" fn(usize, i32);
type UnregisterFn = unsafe extern "C" fn(usize);
type CallResultFn = unsafe extern "C" fn(usize, u64);

/// Detours armed on `steam_api` / `steamclient` init, callback, and call-result exports.
struct SteamDetours {
    init: DetourSlot<InitFn>,
    init_safe: DetourSlot<InitFn>,
    init_flat: DetourSlot<InitFlatFn>,
    internal_init: DetourSlot<InternalInitFn>,
    bget: DetourSlot<BGetFn>,
    next_cb: DetourSlot<NextCbFn>,
    api_result: DetourSlot<ApiResultFn>,
    manual_result: DetourSlot<ApiResultFn>,
    free_last: DetourSlot<PipeFn>,
    run_frame: DetourSlot<PipeFn>,
    run_callbacks: DetourSlot<RunCallbacksFn>,
    register: DetourSlot<RegisterFn>,
    unregister: DetourSlot<UnregisterFn>,
    register_result: DetourSlot<CallResultFn>,
    unregister_result: DetourSlot<CallResultFn>,
}

impl SteamDetours {
    const fn new() -> Self {
        Self {
            init: DetourSlot::new(),
            init_safe: DetourSlot::new(),
            init_flat: DetourSlot::new(),
            internal_init: DetourSlot::new(),
            bget: DetourSlot::new(),
            next_cb: DetourSlot::new(),
            api_result: DetourSlot::new(),
            manual_result: DetourSlot::new(),
            free_last: DetourSlot::new(),
            run_frame: DetourSlot::new(),
            run_callbacks: DetourSlot::new(),
            register: DetourSlot::new(),
            unregister: DetourSlot::new(),
            register_result: DetourSlot::new(),
            unregister_result: DetourSlot::new(),
        }
    }
}

static DETOURS: SteamDetours = SteamDetours::new();

/// Lock-free hot-path flags, counters, and dispatch-export addresses for Steam callbacks.
struct SteamAtomics {
    /// The game started Steam's client API (any SteamAPI_Init form), set before it runs:
    /// a dedicated server starts only a game server (net.rs `dedicated`).
    client_started: AtomicBool,
    /// PeerParty's call handles: well away from Steam's own.
    next_call: AtomicU64,
    /// `outstanding`'s length: avoids locking `outstanding` on `FreeLastCallback` when
    /// none of PeerParty's injected callbacks is currently out.
    outstanding_n: AtomicUsize,
    /// The game dispatches manually (it called `SteamAPI_ManualDispatch_RunFrame`).
    manual: AtomicBool,
    /// When the game last dispatched, in milliseconds from `dispatch_epoch` plus one
    /// (0: never). Updated every frame without locking.
    dispatch_seen: AtomicU64,
    /// `steam_api`'s own `SteamAPI_RunCallbacks`, for by-name `dispatch_swap`.
    run_callbacks_export: AtomicUsize,
    /// `steam_api`'s own `SteamGameServer_RunCallbacks`, for by-name `dispatch_swap`.
    server_run_callbacks_export: AtomicUsize,
}

impl SteamAtomics {
    const fn new() -> Self {
        Self {
            client_started: AtomicBool::new(false),
            next_call: AtomicU64::new(0x5050_0000_0000_0001),
            outstanding_n: AtomicUsize::new(0),
            manual: AtomicBool::new(false),
            dispatch_seen: AtomicU64::new(0),
            run_callbacks_export: AtomicUsize::new(0),
            server_run_callbacks_export: AtomicUsize::new(0),
        }
    }
}

/// Process-global Steam callback injection, dispatch, and lifecycle state.
///
/// # Lock ordering
/// Never acquire `outstanding` while holding any other lock in `SteamCallbackState`, and
/// never hold any lock while invoking game `CCallbackBase` / `CCallResult` vtables:
/// 1. `outstanding` — injected callback currently held by the game on each pipe until
///    `FreeLastCallback`. `detour_next` may acquire `inject` (2) and then `completed` (3)
///    sequentially while holding `outstanding`. `atomics.outstanding_n` is updated with
///    `AcqRel` under `outstanding` for the lock-free `Acquire` fast path in `detour_free_last`.
/// 2. `inject` — queued callbacks and call results waiting for delivery.
/// 3. `completed`, `result_objs`, `registered` — leaf locks, never nested with each other.
type CompletedCalls = Mutex<HashMap<u64, (i32, Vec<u8>)>>;
type RegisteredCallbacks = Mutex<HashMap<i32, Vec<(usize, bool)>>>;

struct SteamCallbackState {
    atomics: SteamAtomics,
    dispatch_epoch: OnceLock<std::time::Instant>,
    watch_started: std::sync::Once,
    logged_nested_manual: std::sync::Once,
    logged_run_callbacks: std::sync::Once,
    /// Callbacks and call results PeerParty wants the game to see, oldest first.
    inject: Mutex<VecDeque<Pending>>,
    /// Completed calls announced through ManualDispatch, until the game reads them.
    completed: LazyLock<CompletedCalls>,
    /// Our call -> the CCallResult object the game registered for it.
    result_objs: LazyLock<Mutex<HashMap<u64, usize>>>,
    /// The injected callback the game is holding on each pipe, until that pipe's
    /// FreeLastCallback (a game dispatching the client's and the server's pipes in turn can
    /// hold one of the SDK's on one while ours is out on the other).
    outstanding: LazyLock<Mutex<HashMap<i32, Vec<u8>>>>,
    /// Callback id -> CCallbackBase objects the game registered (classic dispatch), each
    /// with whether it's a game server's.
    registered: LazyLock<RegisteredCallbacks>,
}

fn init_completed() -> Mutex<HashMap<u64, (i32, Vec<u8>)>> {
    Mutex::new("steam.completed", HashMap::new())
}

fn init_result_objs() -> Mutex<HashMap<u64, usize>> {
    Mutex::new("steam.result_objs", HashMap::new())
}

fn init_outstanding() -> Mutex<HashMap<i32, Vec<u8>>> {
    Mutex::new("steam.outstanding", HashMap::new())
}

fn init_registered() -> Mutex<HashMap<i32, Vec<(usize, bool)>>> {
    Mutex::new("steam.registered", HashMap::new())
}

impl SteamCallbackState {
    const fn new() -> Self {
        Self {
            atomics: SteamAtomics::new(),
            dispatch_epoch: OnceLock::new(),
            watch_started: std::sync::Once::new(),
            logged_nested_manual: std::sync::Once::new(),
            logged_run_callbacks: std::sync::Once::new(),
            inject: Mutex::new("steam.inject", VecDeque::new()),
            completed: LazyLock::new(init_completed),
            result_objs: LazyLock::new(init_result_objs),
            outstanding: LazyLock::new(init_outstanding),
            registered: LazyLock::new(init_registered),
        }
    }

    fn dispatched(&self) {
        let ms = self
            .dispatch_epoch
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis() as u64
            + 1;
        self.atomics.dispatch_seen.store(ms, Ordering::Relaxed);
    }

    fn dispatch_seen(&self) -> Option<std::time::Instant> {
        let epoch = *self.dispatch_epoch.get()?;
        match self.atomics.dispatch_seen.load(Ordering::Relaxed) {
            0 => None,
            ms => Some(epoch + std::time::Duration::from_millis(ms - 1)),
        }
    }

    /// Resets all mutable callback/dispatch state for clean test isolation.
    #[cfg(test)]
    fn reset(&self) {
        lock_sdk(&self.outstanding, "steam.outstanding").clear();
        self.atomics.outstanding_n.store(0, Ordering::Release);
        crate::sys::lock(&self.inject).clear();
        crate::sys::lock(&self.completed).clear();
        lock_sdk(&self.result_objs, "steam.result_objs").clear();
        lock_sdk(&self.registered, "steam.registered").clear();
        self.atomics.client_started.store(false, Ordering::Relaxed);
        self.atomics
            .next_call
            .store(0x5050_0000_0000_0001, Ordering::Relaxed);
        self.atomics.manual.store(false, Ordering::Relaxed);
        self.atomics.dispatch_seen.store(0, Ordering::Relaxed);
        self.atomics
            .run_callbacks_export
            .store(0, Ordering::Relaxed);
        self.atomics
            .server_run_callbacks_export
            .store(0, Ordering::Relaxed);
    }
}

static STATE: SteamCallbackState = SteamCallbackState::new();

/// Acquires a top-level non-nested `hook_steam` state mutex tracked at `LockLevel::SdkState`.
#[track_caller]
#[inline]
pub(crate) fn lock_sdk<'a, L: crate::sys::Lockable + ?Sized>(
    m: &'a L,
    name: &'static str,
) -> crate::sys::lock_order::OrderedGuard<L::Guard<'a>> {
    crate::sys::lock_order::lock_ordered(m, crate::sys::lock_order::LockLevel::SdkState, name)
}

/// Whether the game has started Steam's client API.
pub fn client_started() -> bool {
    STATE.atomics.client_started.load(Ordering::Relaxed)
}

/// The exports that start Steam's client API, in any of its forms.
const CLIENT_INITS: &[&str] = &[
    "SteamAPI_Init",
    "SteamAPI_InitSafe",
    "SteamAPI_InitFlat",
    "SteamInternal_SteamAPI_Init",
    "SteamAPI_InitAnonymousUser",
];

/// A call the by-name call log saw (sys/hook.rs `on_enter`), before it runs: one of
/// `CLIENT_INITS` starts Steam's client. Their typed hooks aren't put in when a DLL
/// shares one stub between several of them (identical-code folding: `find`), so
/// without this a game that starts both the client and a game server (a player hosting
/// a listen server) would read as a dedicated server, and take a server's name.
pub fn note_call(name: &str) {
    if CLIENT_INITS.contains(&name) && !STATE.atomics.client_started.swap(true, Ordering::Relaxed) {
        log!(
            "steam: the game starts Steam's client ({name}, seen by name): a player's copy, even if it starts a game server too"
        );
    }
}

/// Whether `name` is one of the exports that start Steam's client API.
#[cfg(test)]
pub(crate) fn is_client_init(name: &str) -> bool {
    CLIENT_INITS.contains(&name)
}

/// One thing for the game: a callback (`call` 0) or the result of PeerParty's call.
struct Pending {
    call: u64,
    id: i32,
    data: Vec<u8>,
    /// For the game server's dispatch only (its pipe, or callbacks it registered).
    server: bool,
    /// Dispatches it has waited through for its CCallResult to be registered.
    waited: u32,
    /// When it was queued, for `watch_undelivered`.
    at: std::time::Instant,
}

/// How long a callback may wait before the log says nothing is taking it.
const UNDELIVERED_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

/// Watches the queue from the first callback on: one that has waited past
/// `UNDELIVERED_AFTER` is logged with how the game dispatches (or doesn't), since a game
/// waiting on PeerParty's answer otherwise just sits there ("Creating session...").
fn watch_undelivered() {
    STATE.watch_started.call_once(|| {
        if let Err(err) = std::thread::Builder::new().name("peerparty steam watch".into()).spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(5));
                // The game's own (a game server's has its own dispatch, which may never run).
                let oldest = {
                    let q = crate::sys::lock(&STATE.inject);
                    q.iter().find(|p| !p.server).map(|p| (p.id, p.call, p.at.elapsed(), q.len()))
                };
                let Some((id, call, age, n)) = oldest else { continue };
                if age < UNDELIVERED_AFTER {
                    continue;
                }
                let manual = STATE.atomics.manual.load(Ordering::Relaxed);
                let how = match (STATE.dispatch_seen(), manual) {
                    (None, _) => "the game hasn't run SteamAPI_RunCallbacks or asked for a callback since PeerParty hooked steam_api".to_string(),
                    (Some(t), true) => format!("the game dispatches manually; it last asked {}s ago", t.elapsed().as_secs()),
                    (Some(t), false) => format!("the game's SteamAPI_RunCallbacks last ran {}s ago", t.elapsed().as_secs()),
                };
                let what = match call {
                    0 => format!("callback {id}"),
                    _ if manual => format!("call result {id} ({call:#x})"),
                    _ if lock_sdk(&STATE.result_objs, "steam.result_objs").contains_key(&call) => format!("call result {id} ({call:#x}, its CCallResult registered)"),
                    _ => format!("call result {id} ({call:#x}, no CCallResult registered for it with SteamAPI_RegisterCallResult)"),
                };
                crate::log_throttled!(1, |k| {
                    log!("steam-lan: {n} callback(s) wait undelivered, the oldest {what} for {}s: {how} (n={k})", age.as_secs())
                });
            }
        }) {
            log!("steam-lan: failed to spawn peerparty steam watch thread: {err}");
        }
    });
}

const STEAM_API_CALL_COMPLETED: i32 = 703;

#[repr(C)]
struct CallCompleted {
    call: u64,
    id: i32,
    size: u32,
}

/// Queues a callback for the game, delivered on its next dispatch.
pub fn inject(id: i32, data: Vec<u8>) {
    push(0, id, data, false);
}

/// Queues a callback for the game's server: its own dispatch pipe, or the callbacks it
/// registered as a game server's.
pub fn inject_server(id: i32, data: Vec<u8>) {
    push(0, id, data, true);
}

/// Drops queued game server callbacks (on server shutdown or fresh init, so callbacks
/// from a previous server instance never reach a newly started one).
pub fn clear_server_callbacks() -> usize {
    let mut q = crate::sys::lock(&STATE.inject);
    let before = q.len();
    q.retain(|p| !p.server);
    let dropped = before - q.len();
    drop(q);
    if dropped > 0 {
        log!("steam-lan dropped {dropped} stale game server callback(s)");
    }
    dropped
}

/// `inject_server` for a callback meant for the game server, else `inject`. A game
/// server with no dispatch of its own to deliver it (manual dispatch on the game's one
/// pipe, never run as the server's: `gs::server_dispatch`) gets it through the game's.
pub fn inject_to(server: bool, id: i32, data: Vec<u8>) {
    let server = server
        && (!STATE.atomics.manual.load(Ordering::Relaxed)
            || crate::steam::gs::server_pipe().is_some()
            || crate::steam::gs::shared_server_dispatch_seen());
    push(0, id, data, server);
}

/// The injected callbacks waiting, oldest first: (id, for the game server, data).
#[cfg(any(test, feature = "test-util"))]
pub fn injected() -> Vec<(i32, bool, Vec<u8>)> {
    crate::sys::lock(&STATE.inject)
        .iter()
        .map(|p| (p.id, p.server, p.data.clone()))
        .collect()
}

/// A new handle for an async call PeerParty answers itself.
pub fn new_call() -> u64 {
    STATE.atomics.next_call.fetch_add(1, Ordering::Relaxed)
}

fn ours(call: u64) -> bool {
    call >> 48 == 0x5050
}

/// Completes PeerParty's call `call` with result struct `id`.
pub fn complete(call: u64, id: i32, data: Vec<u8>) {
    push(call, id, data, false);
}

fn push(call: u64, id: i32, data: Vec<u8>, server: bool) {
    let mut q = crate::sys::lock(&STATE.inject);
    // A game that never dispatches (or a dedicated server that never runs the client's
    // dispatch) mustn't make this grow forever: the oldest of the other kind goes first,
    // a plain callback before a call result (a game waits on a call result's answer,
    // and a later callback of the same kind usually says what a dropped one did).
    if q.len() >= 256 {
        let plain = |p: &Pending| p.call == 0;
        let at = q
            .iter()
            .position(|p| p.server != server && plain(p))
            .or_else(|| q.iter().position(plain))
            .or_else(|| q.iter().position(|p| p.server != server))
            .unwrap_or(0);
        if let Some(gone) = q.remove(at) {
            let kind = if gone.call == 0 {
                "callback"
            } else {
                "call result"
            };
            crate::log_throttled!(4, |n| {
                log!(
                    "steam-lan: 256 callbacks wait undelivered: the oldest {kind} {} was dropped (n={n})",
                    gone.id
                )
            });
        }
    }
    q.push_back(Pending {
        call,
        id,
        data,
        server,
        waited: 0,
        at: std::time::Instant::now(),
    });
    drop(q);
    if !cfg!(test) {
        watch_undelivered();
    }
}

/// Whether the game will receive callback `id` from us.
pub fn delivers(id: i32) -> bool {
    STATE.atomics.manual.load(Ordering::Relaxed)
        || lock_sdk(&STATE.registered, "steam.registered")
            .get(&id)
            .is_some_and(|v| v.iter().any(|(_, server)| !server))
}

/// Exports that legitimately share one entry point (same signature and behaviour).
const INIT_ALIASES: &[&str] = &["SteamAPI_Init", "SteamAPI_InitSafe"];
/// steam_api's dispatch entry points (gs.rs `RUN_CALLBACKS_ALIASES` has the same list). A
/// steam_api built with identical-code folding can give them all one body: that body is
/// the dispatch whichever name the game calls, so a hook on it is PeerParty's dispatch
/// too, and gs.rs delivers the game server's callbacks there (`piggyback_run_callbacks`).
/// Left unhooked, nothing of PeerParty's ever reached such a game: no server list, lobby,
/// invite or join, and a hosted game server never listed on the LAN.
const RUN_CALLBACKS_ALIASES: &[&str] = &[
    "SteamAPI_RunCallbacks",
    "SteamGameServer_RunCallbacks",
    "SteamContentServer_RunCallbacks",
    "Steam_RunCallbacks",
];

/// Caps `STATE.completed` so uncollected manual/polled call results never leak memory.
const MAX_COMPLETED: usize = 256;

fn store_completed(call: u64, id: i32, data: Vec<u8>) {
    let mut completed = crate::sys::lock(&STATE.completed);
    if completed.len() >= MAX_COMPLETED
        && !completed.contains_key(&call)
        && let Some(oldest) = completed.keys().min().copied()
    {
        completed.remove(&oldest);
    }
    completed.insert(call, (id, data));
}
