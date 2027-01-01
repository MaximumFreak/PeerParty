//! Shared types, constants, and callback/dispatch state for Steam API hooks.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};

use peerparty_core::sync::traced::Mutex;

use crate::log;
use crate::sys::detour::DetourSlot;
pub(crate) use crate::sys::lock_order::lock_sdk;

#[repr(C)]
pub(super) struct CallbackMsg {
    pub(super) steam_user: i32,
    pub(super) callback: i32,
    pub(super) param: *mut u8,
    pub(super) param_size: i32,
}

const _: () = assert!(std::mem::offset_of!(CallbackMsg, callback) == 4);

// Steam's S_API is __cdecl. That only differs from "system" (stdcall) on x86.
pub(super) type InitFn = unsafe extern "C" fn() -> bool;
pub(super) type InitFlatFn = unsafe extern "C" fn(*mut i8) -> i32;
pub(super) type InternalInitFn = unsafe extern "C" fn(*const i8, *mut i8) -> i32;
pub(super) type BGetFn = unsafe extern "C" fn(i32, *mut CallbackMsg, *mut i32) -> bool;
pub(super) type NextCbFn = unsafe extern "C" fn(i32, *mut CallbackMsg) -> bool;
pub(super) type ApiResultFn =
    unsafe extern "C" fn(i32, u64, *mut core::ffi::c_void, i32, i32, *mut bool) -> bool;

pub(super) type PipeFn = unsafe extern "C" fn(i32);
pub(super) type RunCallbacksFn = unsafe extern "C" fn();
pub(super) type RegisterFn = unsafe extern "C" fn(usize, i32);
pub(super) type UnregisterFn = unsafe extern "C" fn(usize);
pub(super) type CallResultFn = unsafe extern "C" fn(usize, u64);

/// Detours armed on `steam_api` / `steamclient` init, callback, and call-result exports.
pub(super) struct SteamDetours {
    pub(super) init: DetourSlot<InitFn>,
    pub(super) init_safe: DetourSlot<InitFn>,
    pub(super) init_flat: DetourSlot<InitFlatFn>,
    pub(super) internal_init: DetourSlot<InternalInitFn>,
    pub(super) bget: DetourSlot<BGetFn>,
    pub(super) next_cb: DetourSlot<NextCbFn>,
    pub(super) api_result: DetourSlot<ApiResultFn>,
    pub(super) manual_result: DetourSlot<ApiResultFn>,
    pub(super) free_last: DetourSlot<PipeFn>,
    pub(super) run_frame: DetourSlot<PipeFn>,
    pub(super) run_callbacks: DetourSlot<RunCallbacksFn>,
    pub(super) register: DetourSlot<RegisterFn>,
    pub(super) unregister: DetourSlot<UnregisterFn>,
    pub(super) register_result: DetourSlot<CallResultFn>,
    pub(super) unregister_result: DetourSlot<CallResultFn>,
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

pub(super) static DETOURS: SteamDetours = SteamDetours::new();

/// Lock-free hot-path flags, counters, and dispatch-export addresses for Steam callbacks.
pub(super) struct SteamAtomics {
    /// The game started Steam's client API (any SteamAPI_Init form), set before it runs:
    /// a dedicated server starts only a game server (net.rs `dedicated`).
    pub(super) client_started: AtomicBool,
    /// PeerParty's call handles: well away from Steam's own.
    pub(super) next_call: AtomicU64,
    /// `outstanding`'s length: avoids locking `outstanding` on `FreeLastCallback` when
    /// none of PeerParty's injected callbacks is currently out.
    pub(super) outstanding_n: AtomicUsize,
    /// `inject`'s length: avoids locking `inject` (and calling `server_dispatch`) when
    /// no injected callback or call result is waiting.
    pub(super) inject_n: AtomicUsize,
    /// The game dispatches manually (it called `SteamAPI_ManualDispatch_RunFrame`).
    pub(super) manual: AtomicBool,
    /// When the game last dispatched, in milliseconds from `dispatch_epoch` plus one
    /// (0: never). Updated every frame without locking.
    pub(super) dispatch_seen: AtomicU64,
    /// `steam_api`'s own `SteamAPI_RunCallbacks`, for by-name `dispatch_swap`.
    pub(super) run_callbacks_export: AtomicUsize,
    /// `steam_api`'s own `SteamGameServer_RunCallbacks`, for by-name `dispatch_swap`.
    pub(super) server_run_callbacks_export: AtomicUsize,
}

impl SteamAtomics {
    const fn new() -> Self {
        Self {
            client_started: AtomicBool::new(false),
            next_call: AtomicU64::new(0x5050_0000_0000_0001),
            outstanding_n: AtomicUsize::new(0),
            inject_n: AtomicUsize::new(0),
            manual: AtomicBool::new(false),
            dispatch_seen: AtomicU64::new(0),
            run_callbacks_export: AtomicUsize::new(0),
            server_run_callbacks_export: AtomicUsize::new(0),
        }
    }
}

type CompletedCalls = Mutex<HashMap<u64, (i32, Vec<u8>)>>;
type RegisteredCallbacks = Mutex<HashMap<i32, Vec<(usize, bool)>>>;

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
pub(super) struct SteamCallbackState {
    pub(super) atomics: SteamAtomics,
    dispatch_epoch: OnceLock<std::time::Instant>,
    watch_started: std::sync::Once,
    pub(super) logged_nested_manual: std::sync::Once,
    pub(super) logged_run_callbacks: std::sync::Once,
    /// Callbacks and call results PeerParty wants the game to see, oldest first.
    pub(super) inject: Mutex<VecDeque<Pending>>,
    /// Completed calls announced through ManualDispatch, until the game reads them.
    pub(super) completed: LazyLock<CompletedCalls>,
    /// Our call -> the CCallResult object the game registered for it.
    pub(super) result_objs: LazyLock<Mutex<HashMap<u64, usize>>>,
    /// The injected callback the game is holding on each pipe, until that pipe's
    /// FreeLastCallback (a game dispatching the client's and the server's pipes in turn can
    /// hold one of the SDK's on one while ours is out on the other).
    pub(super) outstanding: LazyLock<Mutex<HashMap<i32, Vec<u8>>>>,
    /// Callback id -> CCallbackBase objects the game registered (classic dispatch), each
    /// with whether it's a game server's.
    pub(super) registered: LazyLock<RegisteredCallbacks>,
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
    pub(super) const fn new() -> Self {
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

    pub(super) fn dispatched(&self) {
        let ms = self
            .dispatch_epoch
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis() as u64
            + 1;
        self.atomics.dispatch_seen.store(ms, Ordering::Relaxed);
    }

    pub(super) fn dispatch_seen(&self) -> Option<std::time::Instant> {
        let epoch = *self.dispatch_epoch.get()?;
        match self.atomics.dispatch_seen.load(Ordering::Relaxed) {
            0 => None,
            ms => Some(epoch + std::time::Duration::from_millis(ms - 1)),
        }
    }

    /// Resets all mutable callback/dispatch state for clean test isolation.
    #[cfg(test)]
    pub(super) fn reset(&self) {
        lock_sdk(&self.outstanding, "steam.outstanding").clear();
        self.atomics.outstanding_n.store(0, Ordering::Release);
        crate::sys::lock(&self.inject).clear();
        self.atomics.inject_n.store(0, Ordering::Release);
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

pub(super) static STATE: SteamCallbackState = SteamCallbackState::new();

thread_local! {
    /// This thread is inside the game's SteamAPI_RunCallbacks: a steam_api that builds
    /// it on its own ManualDispatch exports calls them from there, and that's steam_api's
    /// dispatch, not the game's.
    pub(super) static IN_RUN_CALLBACKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn in_run_callbacks() -> bool {
    IN_RUN_CALLBACKS.with(|c| c.get())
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
pub(super) struct Pending {
    pub(super) call: u64,
    pub(super) id: i32,
    pub(super) data: Vec<u8>,
    /// For the game server's dispatch only (its pipe, or callbacks it registered).
    pub(super) server: bool,
    /// Dispatches it has waited through for its CCallResult to be registered.
    pub(super) waited: u32,
    /// When it was queued, for `watch_undelivered`.
    pub(super) at: std::time::Instant,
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
                    log!("steam-lan: {n} callback(s) wait undelivered, the oldest {what} for {}s: {how} (n={k})", age.as_secs());
                });
            }
        }) {
            log!("steam-lan: failed to spawn peerparty steam watch thread: {err}");
        }
    });
}

pub(super) const STEAM_API_CALL_COMPLETED: i32 = 703;

#[repr(C)]
pub(super) struct CallCompleted {
    pub(super) call: u64,
    pub(super) id: i32,
    pub(super) size: u32,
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
    STATE.atomics.inject_n.store(q.len(), Ordering::Release);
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

pub(super) fn ours(call: u64) -> bool {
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
        let (mut other_plain, mut first_plain, mut first_other) = (None, None, None);
        for (i, p) in q.iter().enumerate() {
            let other = p.server != server;
            let plain = p.call == 0;
            if other && plain {
                other_plain = Some(i);
                break;
            }
            if plain && first_plain.is_none() {
                first_plain = Some(i);
            }
            if other && first_other.is_none() {
                first_other = Some(i);
            }
        }
        let at = other_plain.or(first_plain).or(first_other).unwrap_or(0);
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
                );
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
    STATE.atomics.inject_n.store(q.len(), Ordering::Release);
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
pub(super) const INIT_ALIASES: &[&str] = &["SteamAPI_Init", "SteamAPI_InitSafe"];
/// steam_api's dispatch entry points. A steam_api built with identical-code folding can
/// give them all one body: that body is the dispatch whichever name the game calls, so a
/// hook on it is PeerParty's dispatch too, and gs.rs delivers the game server's callbacks
/// there (`piggyback_run_callbacks`). Left unhooked, nothing of PeerParty's ever reached
/// such a game: no server list, lobby, invite or join, and a hosted game server never
/// listed on the LAN.
pub(crate) const RUN_CALLBACKS_ALIASES: &[&str] = &[
    "SteamAPI_RunCallbacks",
    "SteamGameServer_RunCallbacks",
    "SteamContentServer_RunCallbacks",
    "Steam_RunCallbacks",
];

/// Caps `STATE.completed` so uncollected manual/polled call results never leak memory.
pub(super) const MAX_COMPLETED: usize = 256;

pub(super) fn store_completed(call: u64, id: i32, data: Vec<u8>) {
    let mut completed = crate::sys::lock(&STATE.completed);
    if completed.len() >= MAX_COMPLETED
        && !completed.contains_key(&call)
        && let Some(oldest) = completed.keys().min().copied()
    {
        completed.remove(&oldest);
    }
    completed.insert(call, (id, data));
}
