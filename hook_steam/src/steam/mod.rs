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
pub(crate) mod gns;
pub(crate) mod gs;
pub(crate) mod ids;
pub(crate) mod lan;
pub(crate) mod mm;
pub(crate) mod obj;
pub(crate) mod own;
pub(crate) mod p2p;
pub(crate) mod remote;
pub(crate) mod vt;
pub(crate) mod web;

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};

use crate::sys::detour::DetourSlot;

use crate::log;
use crate::sys::pe::Export;
use crate::sys::read;

/// Which Steam module is being attached.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SteamSdk {
    SteamApi,
    SteamClient,
}

pub struct Typed {
    pub skip: HashSet<usize>,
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
struct SteamCallbackState {
    atomics: SteamAtomics,
    dispatch_epoch: OnceLock<std::time::Instant>,
    watch_started: std::sync::Once,
    logged_nested_manual: std::sync::Once,
    logged_run_callbacks: std::sync::Once,
    /// Callbacks and call results PeerParty wants the game to see, oldest first.
    inject: Mutex<VecDeque<Pending>>,
    /// Completed calls announced through ManualDispatch, until the game reads them.
    completed: LazyLock<Mutex<HashMap<u64, (i32, Vec<u8>)>>>,
    /// Our call -> the CCallResult object the game registered for it.
    result_objs: LazyLock<Mutex<HashMap<u64, usize>>>,
    /// The injected callback the game is holding on each pipe, until that pipe's
    /// FreeLastCallback (a game dispatching the client's and the server's pipes in turn can
    /// hold one of the SDK's on one while ours is out on the other).
    outstanding: LazyLock<Mutex<HashMap<i32, Vec<u8>>>>,
    /// Callback id -> CCallbackBase objects the game registered (classic dispatch), each
    /// with whether it's a game server's.
    registered: LazyLock<Mutex<HashMap<i32, Vec<(usize, bool)>>>>,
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
        let _ = std::thread::Builder::new().name("peerparty steam watch".into()).spawn(|| {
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
        });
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

pub fn attach(sdk: SteamSdk, exports: &[Export]) -> Typed {
    let mut out = Typed {
        skip: HashSet::new(),
        hooked: 0,
    };
    match sdk {
        SteamSdk::SteamApi => {
            // A patched prologue stays out of the generic pass. If the detour was
            // never written, the generic pass logs the call instead.
            try_init(
                &mut out,
                exports,
                "SteamAPI_Init",
                &DETOURS.init,
                detour_init,
            );
            try_init(
                &mut out,
                exports,
                "SteamAPI_InitSafe",
                &DETOURS.init_safe,
                detour_init_safe,
            );
            try_flat(&mut out, exports);
            try_internal(&mut out, exports);
            try_next(&mut out, exports);
            try_result(
                &mut out,
                exports,
                "SteamAPI_ManualDispatch_GetAPICallResult",
                &DETOURS.manual_result,
                detour_manual_result,
            );
            try_typed(
                &mut out,
                exports,
                "SteamAPI_ManualDispatch_FreeLastCallback",
                &DETOURS.free_last,
                detour_free_last as PipeFn,
            );
            try_typed(
                &mut out,
                exports,
                "SteamAPI_ManualDispatch_RunFrame",
                &DETOURS.run_frame,
                detour_run_frame as PipeFn,
            );
            try_typed(
                &mut out,
                exports,
                "SteamAPI_RunCallbacks",
                &DETOURS.run_callbacks,
                detour_run_callbacks as RunCallbacksFn,
            );
            try_typed(
                &mut out,
                exports,
                "SteamAPI_RegisterCallback",
                &DETOURS.register,
                detour_register as RegisterFn,
            );
            try_typed(
                &mut out,
                exports,
                "SteamAPI_UnregisterCallback",
                &DETOURS.unregister,
                detour_unregister as UnregisterFn,
            );
            try_typed(
                &mut out,
                exports,
                "SteamAPI_RegisterCallResult",
                &DETOURS.register_result,
                detour_register_result as CallResultFn,
            );
            try_typed(
                &mut out,
                exports,
                "SteamAPI_UnregisterCallResult",
                &DETOURS.unregister_result,
                detour_unregister_result as CallResultFn,
            );
        }
        SteamSdk::SteamClient => {
            try_bget(&mut out, exports);
            try_result(
                &mut out,
                exports,
                "Steam_GetAPICallResult",
                &DETOURS.api_result,
                detour_api_result,
            );
        }
    }
    out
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

fn same_alias_group(a: &str, b: &str) -> bool {
    (INIT_ALIASES.contains(&a) && INIT_ALIASES.contains(&b))
        || (RUN_CALLBACKS_ALIASES.contains(&a) && RUN_CALLBACKS_ALIASES.contains(&b))
}

/// Other exports whose code is at `addr` too, excluding known aliases of `name`.
/// A DLL built with identical-COMDAT folding can share one stub across unrelated exports;
/// detouring it with a typed signature would run that detour on their calls and read
/// arguments they never passed.
fn sharing<'a>(exports: &'a [Export], name: &str, addr: usize) -> Vec<&'a str> {
    exports
        .iter()
        .filter(|e| e.addr as usize == addr && e.name != name && !same_alias_group(&e.name, name))
        .map(|e| e.name.as_str())
        .collect()
}

fn find<'a>(out: &Typed, exports: &'a [Export], name: &str) -> Option<&'a Export> {
    let export = exports.iter().find(|e| e.name == name)?;
    let addr = export.addr as usize;
    if out.skip.contains(&addr) {
        return None;
    }
    let others = sharing(exports, name, addr);
    if !others.is_empty() {
        let more = if others.len() > 4 {
            format!(", and {} more", others.len() - 4)
        } else {
            String::new()
        };
        log!(
            "steam: {name}'s code is other exports' too ({}{more}): not hooked, since its hook would take their calls for its own",
            others[..others.len().min(4)].join(", ")
        );
        return None;
    }
    Some(export)
}

fn remember(out: &mut Typed, addr: *const (), armed: Armed) {
    if armed.skip {
        out.skip.insert(addr as usize);
    }
    if armed.hooked {
        out.hooked += 1;
    }
}

struct Armed {
    skip: bool,
    hooked: bool,
}

fn arm<T>(slot: &DetourSlot<T>, target: T, detour: T, label: &str) -> Armed
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    use crate::sys::detour::Armed as A;
    match slot.try_arm(target, detour, "typed", label, false) {
        A::Hooked => Armed {
            skip: true,
            hooked: true,
        },
        // enable may have written the prologue. Don't patch it again.
        A::Failed => Armed {
            skip: true,
            hooked: false,
        },
        // Nothing was patched. The generic pass can still log the call.
        A::Untouched => Armed {
            skip: false,
            hooked: false,
        },
    }
}

fn try_init(
    out: &mut Typed,
    exports: &[Export],
    name: &'static str,
    slot: &DetourSlot<InitFn>,
    detour: InitFn,
) {
    let Some(export) = find(out, exports, name) else {
        return;
    };
    let target: InitFn = unsafe { mem::transmute(export.addr) };
    remember(out, export.addr, arm(slot, target, detour, name));
}

fn try_flat(out: &mut Typed, exports: &[Export]) {
    let Some(export) = find(out, exports, "SteamAPI_InitFlat") else {
        return;
    };
    let target: InitFlatFn = unsafe { mem::transmute(export.addr) };
    remember(
        out,
        export.addr,
        arm(
            &DETOURS.init_flat,
            target,
            detour_init_flat,
            "SteamAPI_InitFlat",
        ),
    );
}

fn try_internal(out: &mut Typed, exports: &[Export]) {
    let Some(export) = find(out, exports, "SteamInternal_SteamAPI_Init") else {
        return;
    };
    let target: InternalInitFn = unsafe { mem::transmute(export.addr) };
    remember(
        out,
        export.addr,
        arm(
            &DETOURS.internal_init,
            target,
            detour_internal_init,
            "SteamInternal_SteamAPI_Init",
        ),
    );
}

fn try_bget(out: &mut Typed, exports: &[Export]) {
    let Some(export) = find(out, exports, "Steam_BGetCallback") else {
        return;
    };
    let target: BGetFn = unsafe { mem::transmute(export.addr) };
    remember(
        out,
        export.addr,
        arm(&DETOURS.bget, target, detour_bget, "Steam_BGetCallback"),
    );
}

fn try_next(out: &mut Typed, exports: &[Export]) {
    let Some(export) = find(out, exports, "SteamAPI_ManualDispatch_GetNextCallback") else {
        return;
    };
    let target: NextCbFn = unsafe { mem::transmute(export.addr) };
    remember(
        out,
        export.addr,
        arm(
            &DETOURS.next_cb,
            target,
            detour_next,
            "SteamAPI_ManualDispatch_GetNextCallback",
        ),
    );
}

fn try_result(
    out: &mut Typed,
    exports: &[Export],
    name: &'static str,
    slot: &'static DetourSlot<ApiResultFn>,
    detour: ApiResultFn,
) {
    let Some(export) = find(out, exports, name) else {
        return;
    };
    let target: ApiResultFn = unsafe { mem::transmute(export.addr) };
    remember(out, export.addr, arm(slot, target, detour, name));
}

fn try_typed<T>(
    out: &mut Typed,
    exports: &[Export],
    name: &'static str,
    slot: &'static DetourSlot<T>,
    detour: T,
) where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    let Some(export) = find(out, exports, name) else {
        return;
    };
    let target: T = unsafe { mem::transmute_copy(&export.addr) };
    remember(out, export.addr, arm(slot, target, detour, name));
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_free_last(pipe: i32) {
        // Our injected callback isn't the SDK's to free. (A game frees every callback it
        // takes: the lock only when one of ours is out.)
        if STATE.atomics.outstanding_n.load(Ordering::Acquire) > 0
            && lock_sdk(&STATE.outstanding, "steam.outstanding")
                .remove(&pipe)
                .is_some()
        {
            STATE.atomics.outstanding_n.fetch_sub(1, Ordering::AcqRel);
            return;
        }
        if let Some(hook) = DETOURS.free_last.get() {
            unsafe { hook.call(pipe) };
        }
    }
}

thread_local! {
    /// This thread is inside the game's SteamAPI_RunCallbacks: a steam_api that builds
    /// it on its own ManualDispatch exports calls them from there, and that's steam_api's
    /// dispatch, not the game's.
    static IN_RUN_CALLBACKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn in_run_callbacks() -> bool {
    IN_RUN_CALLBACKS.with(|c| c.get())
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_run_frame(pipe: i32) {
        if in_run_callbacks() {
            // Once: log::throttled would go on at every power of two.
            STATE.logged_nested_manual.call_once(|| {
                log!("steam: steam_api's SteamAPI_RunCallbacks runs its own ManualDispatch; the game's dispatch stays the classic one, and PeerParty's callbacks go out after SteamAPI_RunCallbacks")
            });
            if let Some(hook) = DETOURS.run_frame.get() {
                unsafe { hook.call(pipe) };
            }
            return;
        }
        if !STATE.atomics.manual.swap(true, Ordering::Relaxed) {
            log!(
                "steam: the game dispatches Steam callbacks itself (SteamAPI_ManualDispatch_RunFrame): PeerParty's go out through GetNextCallback"
            );
        }
        STATE.dispatched();
        if let Some(hook) = DETOURS.run_frame.get() {
            unsafe { hook.call(pipe) };
        }
        let _ = std::panic::catch_unwind(crate::steam::lan::pump);
    }
}

struct InRunGuard(bool);
impl Drop for InRunGuard {
    fn drop(&mut self) {
        IN_RUN_CALLBACKS.with(|c| c.set(self.0));
    }
}

/// Runs steam_api's own dispatch with `IN_RUN_CALLBACKS` set on this thread.
fn run_steam_dispatch(run: impl FnOnce()) {
    let prev = IN_RUN_CALLBACKS.with(|c| c.replace(true));
    let _guard = InRunGuard(prev);
    run();
}

/// PeerParty's part of a classic dispatch, after steam_api's own: the LAN's events, then
/// the callbacks and call results waiting for the game (and its game server's, when
/// SteamGameServer_RunCallbacks has no hook of its own).
fn after_run_callbacks() {
    let _ = std::panic::catch_unwind(crate::steam::lan::pump);
    if !STATE.atomics.manual.load(Ordering::Relaxed) {
        STATE.dispatched();
        deliver_registered(false);
        if crate::steam::gs::piggyback_run_callbacks() {
            deliver_registered(true);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_run_callbacks() {
        STATE.logged_run_callbacks.call_once(|| {
            log!("steam: the game dispatches Steam callbacks with SteamAPI_RunCallbacks")
        });
        if let Some(hook) = DETOURS.run_callbacks.get() {
            run_steam_dispatch(|| unsafe { hook.call() });
        }
        after_run_callbacks();
    }
}

/// Notes steam_api's dispatch exports (steam/lan.rs `attach`), for `dispatch_swap`.
pub fn note_dispatch(exports: &[Export]) {
    let addr = |n: &str| {
        exports
            .iter()
            .find(|e| e.name == n)
            .map_or(0, |e| e.addr as usize)
    };
    STATE
        .atomics
        .run_callbacks_export
        .store(addr("SteamAPI_RunCallbacks"), Ordering::Relaxed);
    STATE
        .atomics
        .server_run_callbacks_export
        .store(addr("SteamGameServer_RunCallbacks"), Ordering::Relaxed);
}

/// Whether SteamAPI_RunCallbacks's code carries PeerParty's dispatch hook.
pub fn run_callbacks_hooked() -> bool {
    DETOURS.run_callbacks.is_armed()
}

/// The by-name swap's answer for a dispatch export whose code has no hook of PeerParty's
/// (it couldn't be patched, or the call log is off): a function that runs steam_api's
/// own, then PeerParty's part, so callbacks still reach the game. None while the code's
/// hook does that already, so nothing is delivered twice.
pub fn dispatch_swap(name: &str) -> Option<usize> {
    let client = STATE.atomics.run_callbacks_export.load(Ordering::Relaxed);
    let server = STATE
        .atomics
        .server_run_callbacks_export
        .load(Ordering::Relaxed);
    let f = match name {
        "SteamAPI_RunCallbacks" if client != 0 && !run_callbacks_hooked() => {
            run_callbacks_by_name as *const () as usize
        }
        // A game server's dispatch sharing the game's hooked code goes through that hook.
        "SteamGameServer_RunCallbacks"
            if server != 0
                && !crate::steam::gs::run_callbacks_hooked()
                && !(server == client && run_callbacks_hooked()) =>
        {
            server_run_callbacks_by_name as *const () as usize
        }
        _ => return None,
    };
    log::throttled_key(("steam dispatch swap", name), 1, |_| {
        log!(
            "steam: {name} is taken by name (its code has no hook of PeerParty's): PeerParty's callbacks go out after steam_api's own"
        )
    });
    Some(f)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn run_callbacks_by_name() {
        let real = STATE.atomics.run_callbacks_export.load(Ordering::Relaxed);
        if real == 0 {
            return after_run_callbacks();
        }
        let real: RunCallbacksFn = unsafe { mem::transmute(real) };
        if run_callbacks_hooked() {
            // The code's hook does PeerParty's part.
            return unsafe { real() };
        }
        run_steam_dispatch(|| unsafe { real() });
        after_run_callbacks();
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn server_run_callbacks_by_name() {
        let real = STATE
            .atomics
            .server_run_callbacks_export
            .load(Ordering::Relaxed);
        if real != 0 {
            let real: RunCallbacksFn = unsafe { mem::transmute(real) };
            unsafe { real() };
        }
        let _ = std::panic::catch_unwind(crate::steam::lan::pump);
        deliver_server();
    }
}

/// The game server's classic dispatch (`SteamGameServer_RunCallbacks`).
pub fn deliver_server() {
    if !STATE.atomics.manual.load(Ordering::Relaxed) {
        deliver_registered(true);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_register_result(obj: usize, call: u64) {
        if ours(call) {
            if obj != 0 {
                lock_sdk(&STATE.result_objs, "steam.result_objs").insert(call, obj);
            }
            return;
        }
        if obj != 0 {
            unsafe { crate::steam::own::wrap(obj) };
        }
        if let Some(hook) = DETOURS.register_result.get() {
            unsafe { hook.call(obj, call) };
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_unregister_result(obj: usize, call: u64) {
        if ours(call) {
            lock_sdk(&STATE.result_objs, "steam.result_objs").remove(&call);
            return;
        }
        if let Some(hook) = DETOURS.unregister_result.get() {
            unsafe { hook.call(obj, call) };
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_register(obj: usize, id: i32) {
        let mut gs = false;
        if obj != 0 && crate::sys::win::readable(obj.wrapping_add(size_of::<usize>()), 1) {
            // CCallbackBase: vtable, then m_nCallbackFlags (k_ECallbackFlagsGameServer = 2),
            // set before the object registers.
            let flags = unsafe { *(obj.wrapping_add(size_of::<usize>()) as *const u8) };
            gs = flags & 2 != 0;
            let mut reg = lock_sdk(&STATE.registered, "steam.registered");
            let list = reg.entry(id).or_default();
            if let Some(existing) = list.iter_mut().find(|(o, _)| *o == obj) {
                existing.1 = gs;
            } else {
                list.push((obj, gs));
            }
            drop(reg);
            // steam_api's own callbacks name the player as the game knows it (steamown.rs).
            unsafe { crate::steam::own::wrap(obj) };
        }
        log::throttled_key(("SteamAPI_RegisterCallback", id), 4, |n| {
            log!(
                "call SteamAPI_RegisterCallback n={n} id={id} obj={obj:#x}{}",
                if gs { " (game server)" } else { "" }
            )
        });
        if let Some(hook) = DETOURS.register.get() {
            unsafe { hook.call(obj, id) };
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_unregister(obj: usize) {
        for objs in lock_sdk(&STATE.registered, "steam.registered").values_mut() {
            objs.retain(|(o, _)| *o != obj);
        }
        if let Some(hook) = DETOURS.unregister.get() {
            unsafe { hook.call(obj) };
        }
    }
}

/// Classic dispatch: `CCallbackBase::Run(void*)` on each registered object, and
/// `Run(void*, bool, SteamAPICall_t)` on a call's CCallResult. MSVC puts the two `Run`
/// overloads in reverse declaration order, so the one-argument `Run` is vtable slot 1
/// on Windows and the call-result one slot 0.
fn deliver_registered(server: bool) {
    let batch: Vec<Pending> = {
        let mut q = crate::sys::lock(&STATE.inject);
        // Run every frame; usually nothing waits.
        if !q.iter().any(|p| p.server == server) {
            return;
        }
        let (mine, rest): (VecDeque<Pending>, VecDeque<Pending>) =
            q.drain(..).partition(|p| p.server == server);
        *q = rest;
        mine.into_iter().collect()
    };
    let mut later = Vec::new();
    for mut p in batch {
        if p.call != 0 {
            let obj = lock_sdk(&STATE.result_objs, "steam.result_objs").remove(&p.call);
            match obj {
                Some(obj) => unsafe { run_result(obj, &mut p.data, p.call) },
                // Registered right after the call, normally; give a game a moment.
                None if p.waited < 600 => {
                    p.waited += 1;
                    later.push(p);
                }
                None => log!("steam-lan call {:#x} ({}) had no listener", p.call, p.id),
            }
            continue;
        }
        // As steam_api has it: a client callback reaches the client's listeners, a
        // server one the game server's.
        let objs: Vec<usize> = lock_sdk(&STATE.registered, "steam.registered")
            .get(&p.id)
            .map(|v| {
                v.iter()
                    .filter(|(_, gs)| *gs == server)
                    .map(|(o, _)| *o)
                    .collect()
            })
            .unwrap_or_default();
        for obj in &objs {
            // One listener's callback can unregister (and delete) another: only one
            // still registered is called.
            let still = lock_sdk(&STATE.registered, "steam.registered")
                .get(&p.id)
                .is_some_and(|v| v.iter().any(|(o, gs)| o == obj && *gs == server));
            if still {
                unsafe { run_callback(*obj, &mut p.data) };
            }
        }
        log::throttled_key(("steam-lan delivered", server, p.id), 8, |n| {
            log!(
                "steam-lan delivered {}callback {} to {} registered objects (n={n})",
                if server { "server " } else { "" },
                p.id,
                objs.len()
            )
        });
    }
    let mut q = crate::sys::lock(&STATE.inject);
    for p in later.into_iter().rev() {
        q.push_front(p);
    }
}

unsafe fn run_callback(obj: usize, data: &mut [u8]) {
    let run = unsafe { *(crate::steam::own::original_vtable(obj) as *const usize).add(1) };
    crate::steam::obj::call_vmethod!(run, obj, fn(*mut u8), data.as_mut_ptr());
}

unsafe fn run_result(obj: usize, data: &mut [u8], call: u64) {
    let run = unsafe { *(crate::steam::own::original_vtable(obj) as *const usize) };
    crate::steam::obj::call_vmethod!(
        run,
        obj,
        fn(*mut u8, bool, u64),
        data.as_mut_ptr(),
        false,
        call
    );
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_init() -> bool {
        let Some(hook) = DETOURS.init.get() else {
            return false;
        };
        active::ensure();
        STATE.atomics.client_started.store(true, Ordering::Relaxed);
        let ok = unsafe { hook.call() };
        crate::log_throttled!(4, |n| { log!("call SteamAPI_Init n={n} -> {ok}") });
        ok
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_init_safe() -> bool {
        let Some(hook) = DETOURS.init_safe.get() else {
            return false;
        };
        active::ensure();
        STATE.atomics.client_started.store(true, Ordering::Relaxed);
        let ok = unsafe { hook.call() };
        crate::log_throttled!(4, |n| { log!("call SteamAPI_InitSafe n={n} -> {ok}") });
        ok
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_init_flat(err: *mut i8) -> i32 {
        let Some(hook) = DETOURS.init_flat.get() else {
            return 1;
        };
        active::ensure();
        STATE.atomics.client_started.store(true, Ordering::Relaxed);
        let rc = unsafe { hook.call(err) };
        let msg = if err.is_null() {
            None
        } else {
            read::cstr(err as usize)
        };
        log::throttled_key(("SteamAPI_InitFlat", rc), 4, |n| {
            log!(
                "call SteamAPI_InitFlat n={n} -> {rc} err={}",
                msg.as_deref().unwrap_or("-")
            );
        });
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_internal_init(versions: *const i8, err: *mut i8) -> i32 {
        let Some(hook) = DETOURS.internal_init.get() else {
            return 1;
        };
        active::ensure();
        STATE.atomics.client_started.store(true, Ordering::Relaxed);
        let interfaces = read::steam_version_blob(versions as usize);
        let rc = unsafe { hook.call(versions, err) };
        let msg = if err.is_null() {
            None
        } else {
            read::cstr(err as usize)
        };
        let listed = interfaces.unwrap_or_else(|| "-".into());
        log::throttled_key(("SteamInternal_SteamAPI_Init", rc, &listed), 4, |n| {
            log!(
                "call SteamInternal_SteamAPI_Init n={n} -> {rc} interfaces={listed} err={}",
                msg.as_deref().unwrap_or("-")
            );
        });
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_bget(pipe: i32, msg: *mut CallbackMsg, call: *mut i32) -> bool {
        let _ = (pipe, call);
        let Some(hook) = DETOURS.bget.get() else {
            return false;
        };
        let ok = unsafe { hook.call(pipe, msg, call) };
        if ok && !msg.is_null() {
            unsafe { crate::steam::own::rewrite_raw((*msg).param, (*msg).param_size.max(0) as usize) };
            let id = unsafe { (*msg).callback };
            log::throttled_key(("callback Steam_BGetCallback", id), 4, |n| {
                log!("callback Steam_BGetCallback n={n} id={id}");
            });
        }
        ok
    }
}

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

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_next(pipe: i32, msg: *mut CallbackMsg) -> bool {
        let Some(hook) = DETOURS.next_cb.get() else {
            return false;
        };
        // Ours go first, one at a time: each is freed by the game's next FreeLastCallback.
        // A call result goes out as SteamAPICallCompleted_t; the game then fetches it with
        // GetAPICallResult. Not to steam_api's own dispatch inside SteamAPI_RunCallbacks: it
        // has no listener for PeerParty's calls (they're registered with PeerParty), and
        // classic delivery follows it.
        if !msg.is_null() && !in_run_callbacks() {
            STATE.dispatched();
            // Resolve before locking `STATE.outstanding` so `server_dispatch`'s pipe query
            // never calls into `steam_api` while holding a `LockLevel::SdkState` lock.
            let server = crate::steam::gs::server_dispatch(pipe);
            let mut out = lock_sdk(&STATE.outstanding, "steam.outstanding");
            let e = match out.entry(pipe) {
                std::collections::hash_map::Entry::Vacant(e) => e,
                std::collections::hash_map::Entry::Occupied(_) => {
                    // Real Steam returns false when the caller did not free the previous
                    // callback with FreeLastCallback before fetching the next one.
                    return false;
                }
            };
            let next = {
                let mut q = crate::sys::lock(&STATE.inject);
                q.iter()
                    .position(|p| p.server == server)
                    .and_then(|i| q.remove(i))
            };
            if let Some(p) = next {
                let (id, mut data) = if p.call == 0 {
                    (p.id, p.data)
                } else {
                    let done = CallCompleted {
                        call: p.call,
                        id: p.id,
                        size: p.data.len() as u32,
                    };
                    store_completed(p.call, p.id, p.data);
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            &done as *const CallCompleted as *const u8,
                            size_of::<CallCompleted>(),
                        )
                    };
                    (STEAM_API_CALL_COMPLETED, bytes.to_vec())
                };
                unsafe {
                    (*msg).steam_user = 1;
                    (*msg).callback = id;
                    (*msg).param = data.as_mut_ptr();
                    (*msg).param_size = data.len() as i32;
                }
                log::throttled_key(("steam-lan manual", id), 8, |n| {
                    log!(
                        "steam-lan delivered callback {id} ({} bytes, n={n})",
                        data.len()
                    )
                });
                e.insert(data);
                STATE.atomics.outstanding_n.fetch_add(1, Ordering::AcqRel);
                return true;
            }
        }
        let ok = unsafe { hook.call(pipe, msg) };
        if !ok {
            crate::steam::gs::dispatch_done();
        }
        if ok && !msg.is_null() {
            unsafe { crate::steam::own::rewrite_raw((*msg).param, (*msg).param_size.max(0) as usize) };
            let id = unsafe { (*msg).callback };
            log::throttled_key(("callback ManualDispatch", id), 4, |n| {
                log!("callback SteamAPI_ManualDispatch_GetNextCallback n={n} id={id}");
            });
        }
        ok
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_api_result(
        pipe: i32,
        call: u64,
        buf: *mut core::ffi::c_void,
        cub: i32,
        expected: i32,
        failed: *mut bool,
    ) -> bool {
        unsafe {
            log_api_result(
                &DETOURS.api_result,
                "Steam_GetAPICallResult",
                pipe,
                call,
                buf,
                cub,
                expected,
                failed,
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_manual_result(
        pipe: i32,
        call: u64,
        buf: *mut core::ffi::c_void,
        cub: i32,
        expected: i32,
        failed: *mut bool,
    ) -> bool {
        if ours(call) {
            return unsafe { take_result(call, buf, cub, expected, failed) };
        }
        unsafe {
            log_api_result(
                &DETOURS.manual_result,
                "SteamAPI_ManualDispatch_GetAPICallResult",
                pipe,
                call,
                buf,
                cub,
                expected,
                failed,
            )
        }
    }
}

/// Hands the game PeerParty's completed call `call` (`GetAPICallResult`). Kept when asked
/// for the wrong callback, as Steam does: the game can still ask again with the right one.
unsafe fn take_result(
    call: u64,
    buf: *mut core::ffi::c_void,
    cub: i32,
    expected: i32,
    failed: *mut bool,
) -> bool {
    let mut completed = crate::sys::lock(&STATE.completed);
    let Some((id, _)) = completed.get(&call) else {
        return false;
    };
    if *id != expected {
        if !failed.is_null() {
            unsafe { *failed = true };
        }
        return false;
    }
    let Some((id, data)) = completed.remove(&call) else {
        return false;
    };
    drop(completed);
    let n = data.len().min(cub.max(0) as usize);
    unsafe {
        if !buf.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), buf as *mut u8, n);
        }
        if !failed.is_null() {
            *failed = false;
        }
    }
    id == expected
}

/// Whether PeerParty's call `call` has completed, for a game that polls ISteamUtils
/// instead of waiting for a callback. A result still queued for the game's dispatch is
/// moved to the completed calls: the game fetches it with `GetAPICallResult`, and its
/// dispatch no longer looks for a CCallResult to hand it to.
fn polled(call: u64) -> bool {
    if crate::sys::lock(&STATE.completed).contains_key(&call) {
        return true;
    }
    let found = {
        let mut q = crate::sys::lock(&STATE.inject);
        q.iter()
            .position(|p| p.call == call)
            .and_then(|i| q.remove(i))
    };
    match found {
        Some(p) => {
            lock_sdk(&STATE.result_objs, "steam.result_objs").remove(&call);
            store_completed(call, p.id, p.data);
            true
        }
        None => false,
    }
}

// ---- ISteamUtils: PeerParty's calls for a game that polls them ----

/// `ESteamAPICallFailure`: none.
const CALL_FAILURE_NONE: i32 = -1;

/// ISteamUtils's methods PeerParty answers for its own calls (steamobj.rs stand-ins),
/// and whether there's an overlay; everything else, and every call of Steam's, stays
/// with Steam.
pub fn utils() -> Vec<(&'static str, usize)> {
    vec![
        ("IsAPICallCompleted", utils_completed as *const () as usize),
        (
            "GetAPICallFailureReason",
            utils_failure as *const () as usize,
        ),
        ("GetAPICallResult", utils_result as *const () as usize),
        (
            "IsOverlayEnabled",
            utils_overlay_enabled as *const () as usize,
        ),
    ]
}

crate::sys::vtable::vmethod! {
    /// A game that checks for Steam's overlay before its invite button or friends list
    /// sees PeerParty's, which answers those (lan.rs `invite_dialog`, `activate_overlay`).
    fn utils_overlay_enabled(this: usize) -> bool {
        let ours = crate::steam::lan::on() && crate::ipc::connected();
        let steams = !ours && crate::steam::obj::call_real!(this, "IsOverlayEnabled", fn() -> bool, false);
        log::throttled_key(("steam-lan IsOverlayEnabled", ours, steams), 1, |_| {
            if ours {
                log!("steam-lan IsOverlayEnabled: yes (PeerParty's overlay answers the game's overlay calls)");
            } else {
                log!("steam-lan IsOverlayEnabled: {steams} (Steam's answer: PeerParty's overlay isn't connected)");
            }
        });
        ours || steams
    }
}

crate::sys::vtable::vmethod! {
    fn utils_completed(this: usize, call: u64, failed: *mut bool) -> bool {
        if !ours(call) {
            return crate::steam::obj::call_real!(this, "IsAPICallCompleted", fn(u64, *mut bool) -> bool, false, call, failed);
        }
        if !failed.is_null() {
            unsafe { *failed = false };
        }
        polled(call)
    }
}

crate::sys::vtable::vmethod! {
    fn utils_failure(this: usize, call: u64) -> i32 {
        if !ours(call) {
            return crate::steam::obj::call_real!(this, "GetAPICallFailureReason", fn(u64) -> i32, CALL_FAILURE_NONE, call);
        }
        CALL_FAILURE_NONE
    }
}

crate::sys::vtable::vmethod! {
    fn utils_result(this: usize, call: u64, buf: *mut core::ffi::c_void, cub: i32, expected: i32, failed: *mut bool) -> bool {
        if !ours(call) {
            let ok = crate::steam::obj::call_real!(
                this,
                "GetAPICallResult",
                fn(u64, *mut core::ffi::c_void, i32, i32, *mut bool) -> bool,
                false,
                call,
                buf,
                cub,
                expected,
                failed
            );
            if ok && (failed.is_null() || !unsafe { *failed }) {
                unsafe { crate::steam::own::rewrite_raw(buf as *mut u8, cub.max(0) as usize) };
            }
            return ok;
        }
        if !polled(call) {
            return false;
        }
        unsafe { take_result(call, buf, cub, expected, failed) }
    }
}

unsafe fn log_api_result(
    slot: &DetourSlot<ApiResultFn>,
    label: &'static str,
    pipe: i32,
    call: u64,
    buf: *mut core::ffi::c_void,
    cub: i32,
    expected: i32,
    failed: *mut bool,
) -> bool {
    let Some(hook) = slot.get() else { return false };
    let ok = unsafe { hook.call(pipe, call, buf, cub, expected, failed) };
    if ok && (failed.is_null() || !unsafe { *failed }) {
        unsafe { crate::steam::own::rewrite_raw(buf as *mut u8, cub.max(0) as usize) };
    }
    let fail = (!failed.is_null()).then(|| unsafe { *failed });
    log::throttled_key(("callback", label, expected, ok), 4, |n| {
        let fail = match fail {
            Some(true) => "true",
            Some(false) => "false",
            None => "-",
        };
        log!("callback {label} n={n} id={expected} call={call:#x} ok={ok} failed={fail}");
    });
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_polled_call_is_handed_over_once() {
        let call = new_call();
        complete(call, 1234, vec![1, 2, 3, 4]);
        assert!(polled(call));
        // Moved out of the dispatch queue: no CCallResult gets it as well.
        assert!(
            !crate::sys::lock(&STATE.inject)
                .iter()
                .any(|p| p.call == call)
        );
        let mut buf = [0u8; 8];
        let mut failed = true;
        // Asked for the wrong callback: failed, and still there.
        assert!(!unsafe { take_result(call, buf.as_mut_ptr().cast(), 8, 999, &mut failed) });
        assert!(failed);
        assert!(unsafe { take_result(call, buf.as_mut_ptr().cast(), 8, 1234, &mut failed) });
        assert!(!failed);
        assert_eq!(&buf[..4], &[1, 2, 3, 4]);
        // Taken: no longer complete.
        assert!(!polled(call));
    }

    /// Every form of starting Steam's client counts when the by-name log sees it (a DLL
    /// sharing one stub between them gets no typed hooks); a game server's start doesn't.
    #[test]
    fn a_client_start_seen_by_name_counts() {
        for name in [
            "SteamAPI_Init",
            "SteamAPI_InitSafe",
            "SteamAPI_InitFlat",
            "SteamInternal_SteamAPI_Init",
            "SteamAPI_InitAnonymousUser",
        ] {
            assert!(is_client_init(name), "{name}");
        }
        for name in [
            "SteamGameServer_Init",
            "SteamInternal_GameServer_Init",
            "SteamInternal_GameServer_Init_V2",
            "SteamAPI_RunCallbacks",
            "SteamAPI_Init2",
        ] {
            assert!(!is_client_init(name), "{name}");
        }
    }

    #[test]
    fn steam_apis_own_manual_dispatch_inside_run_callbacks_keeps_the_game_classic() {
        // A steam_api whose SteamAPI_RunCallbacks calls its own ManualDispatch_RunFrame:
        // the game still dispatches classically, so PeerParty's callbacks must still go
        // out after SteamAPI_RunCallbacks (no test sets MANUAL; it's the hook's global).
        IN_RUN_CALLBACKS.with(|c| c.set(true));
        unsafe { detour_run_frame(1) };
        IN_RUN_CALLBACKS.with(|c| c.set(false));
        assert!(!STATE.atomics.manual.load(Ordering::Relaxed));
    }

    #[test]
    fn shared_folded_exports_are_not_typed_hooked() {
        let exp = |name: &str, addr: usize| Export {
            name: name.into(),
            addr: addr as *const (),
        };
        let exports = vec![
            exp("SteamAPI_Init", 0x1000),
            exp("SteamAPI_InitSafe", 0x1000),
            exp("SteamAPI_ManualDispatch_GetAPICallResult", 0x2000),
            exp("SteamAPI_ISteamApps_BIsAppInstalled", 0x2000),
            exp("SteamAPI_RunCallbacks", 0x3000),
        ];
        let mut out = Typed {
            skip: HashSet::new(),
            hooked: 0,
        };
        // SteamAPI_Init / SteamAPI_InitSafe share an entry point as aliases: hooked once.
        assert_eq!(
            find(&out, &exports, "SteamAPI_Init").map(|e| e.addr as usize),
            Some(0x1000)
        );
        out.skip.insert(0x1000);
        assert!(find(&out, &exports, "SteamAPI_InitSafe").is_none());
        // Unrelated folded exports are skipped so their calls aren't taken for manual dispatch.
        assert!(find(&out, &exports, "SteamAPI_ManualDispatch_GetAPICallResult").is_none());
        // Unique exports are still found.
        assert_eq!(
            find(&out, &exports, "SteamAPI_RunCallbacks").map(|e| e.addr as usize),
            Some(0x3000)
        );
    }

    /// A steam_api that folded every RunCallbacks export into one body still gets its
    /// dispatch hooked there (the body is the dispatch whichever name is called), but not
    /// when an unrelated export shares it too.
    #[test]
    fn folded_run_callbacks_exports_are_one_dispatch() {
        let exp = |name: &str, addr: usize| Export {
            name: name.into(),
            addr: addr as *const (),
        };
        let out = Typed {
            skip: HashSet::new(),
            hooked: 0,
        };
        let folded = vec![
            exp("SteamAPI_RunCallbacks", 0x3000),
            exp("SteamGameServer_RunCallbacks", 0x3000),
            exp("SteamContentServer_RunCallbacks", 0x3000),
            exp("Steam_RunCallbacks", 0x3000),
        ];
        assert_eq!(
            find(&out, &folded, "SteamAPI_RunCallbacks").map(|e| e.addr as usize),
            Some(0x3000)
        );
        let mut shared = folded.clone();
        shared.push(exp("SteamAPI_ISteamApps_BIsAppInstalled", 0x3000));
        assert!(find(&out, &shared, "SteamAPI_RunCallbacks").is_none());
    }

    /// The by-name answer for the dispatch is only given while the code has no hook, and
    /// only for steam_api's dispatch exports.
    #[test]
    fn dispatch_is_taken_by_name_only_without_a_hook() {
        let exp = |name: &str, addr: usize| Export {
            name: name.into(),
            addr: addr as *const (),
        };
        note_dispatch(&[
            exp("SteamAPI_RunCallbacks", 0x3000),
            exp("SteamGameServer_RunCallbacks", 0x3000),
        ]);
        assert!(!run_callbacks_hooked(), "no test arms the real hook");
        assert_eq!(
            dispatch_swap("SteamAPI_RunCallbacks"),
            Some(run_callbacks_by_name as *const () as usize)
        );
        assert_eq!(
            dispatch_swap("SteamGameServer_RunCallbacks"),
            Some(server_run_callbacks_by_name as *const () as usize)
        );
        assert!(dispatch_swap("SteamAPI_Init").is_none());
        assert!(dispatch_swap("SteamAPI_ISteamFriends_ActivateGameOverlay").is_none());
        note_dispatch(&[]);
        assert!(dispatch_swap("SteamAPI_RunCallbacks").is_none());
        assert!(dispatch_swap("SteamGameServer_RunCallbacks").is_none());
    }

    #[test]
    fn clearing_server_callbacks_leaves_client_ones() {
        const TEST_CLIENT: i32 = 999_001;
        const TEST_SERVER: i32 = 999_002;
        inject(TEST_CLIENT, vec![1]);
        inject_server(TEST_SERVER, vec![2]);
        assert!(clear_server_callbacks() >= 1);
        let q = crate::sys::lock(&STATE.inject);
        assert!(!q.iter().any(|p| p.server && p.id == TEST_SERVER));
        assert!(q.iter().any(|p| !p.server && p.id == TEST_CLIENT));
        drop(q);
        crate::sys::lock(&STATE.inject).retain(|p| p.id != TEST_CLIENT);
    }

    #[test]
    fn callback_state_reset_clears_queues_maps_and_atomics() {
        let state = SteamCallbackState::new();
        state.atomics.client_started.store(true, Ordering::Relaxed);
        state.atomics.manual.store(true, Ordering::Relaxed);
        state.atomics.outstanding_n.store(1, Ordering::Release);
        state
            .atomics
            .run_callbacks_export
            .store(0x1234, Ordering::Relaxed);
        state
            .atomics
            .server_run_callbacks_export
            .store(0x5678, Ordering::Relaxed);
        state.dispatched();
        assert!(state.dispatch_seen().is_some());
        crate::sys::lock(&state.inject).push_back(Pending {
            call: 1,
            id: 42,
            data: vec![7],
            server: false,
            waited: 0,
            at: std::time::Instant::now(),
        });
        crate::sys::lock(&state.completed).insert(1, (42, vec![7]));
        crate::sys::lock(&state.result_objs).insert(1, 0xbeef);
        crate::sys::lock(&state.outstanding).insert(1, vec![9]);
        crate::sys::lock(&state.registered).insert(42, vec![(0xdead, false)]);

        state.reset();

        assert!(!state.atomics.client_started.load(Ordering::Relaxed));
        assert!(!state.atomics.manual.load(Ordering::Relaxed));
        assert_eq!(state.atomics.outstanding_n.load(Ordering::Acquire), 0);
        assert_eq!(
            state.atomics.run_callbacks_export.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            state
                .atomics
                .server_run_callbacks_export
                .load(Ordering::Relaxed),
            0
        );
        assert!(state.dispatch_seen().is_none());
        assert!(crate::sys::lock(&state.inject).is_empty());
        assert!(crate::sys::lock(&state.completed).is_empty());
        assert!(crate::sys::lock(&state.result_objs).is_empty());
        assert!(crate::sys::lock(&state.outstanding).is_empty());
        assert!(crate::sys::lock(&state.registered).is_empty());
    }

    #[test]
    fn sdk_state_lock_order_tracks_and_releases_cleanly() {
        use crate::sys::lock_order::{LockLevel, assert_no_locks_held, held_depth, is_held};
        assert_eq!(held_depth(), 0);
        {
            let _g = lock_sdk(&STATE.registered, "steam.registered");
            assert_eq!(held_depth(), 1);
            assert!(is_held(LockLevel::SdkState));
        }
        assert_eq!(held_depth(), 0);
        assert_no_locks_held("after_sdk_state_drop");
    }

    #[test]
    #[should_panic(expected = "lock reentrancy")]
    fn sdk_state_rejects_same_level_reentrancy() {
        let _g1 = lock_sdk(&STATE.registered, "steam.registered");
        let _g2 = lock_sdk(&STATE.result_objs, "steam.result_objs");
    }

    #[test]
    #[should_panic(expected = "lock-order inversion")]
    fn sdk_state_rejects_lower_level_acquisition() {
        use crate::sys::lock_order::{LockLevel, enter};
        let _g = lock_sdk(&STATE.registered, "steam.registered");
        let _lower = enter(LockLevel::Window, "test.window");
    }

    #[test]
    #[should_panic(expected = "callout under lock")]
    fn sdk_state_rejects_callout_under_lock() {
        let _g = lock_sdk(&STATE.registered, "steam.registered");
        crate::sys::lock_order::assert_no_locks_held("test.detour_arm");
    }

    #[test]
    fn completed_call_results_evict_oldest_at_cap() {
        let base = 0x5050_FFFF_0000_0000u64;
        for i in 0..(MAX_COMPLETED as u64 + 8) {
            store_completed(base + i, 500, vec![i as u8]);
        }
        let mut completed = crate::sys::lock(&STATE.completed);
        assert!(completed.len() <= MAX_COMPLETED);
        assert!(completed.contains_key(&(base + MAX_COMPLETED as u64 + 7)));
        for i in 0..(MAX_COMPLETED as u64 + 8) {
            completed.remove(&(base + i));
        }
    }

    #[test]
    fn duplicate_register_callback_deduplicates_per_id() {
        #[repr(C)]
        struct FakeCallback {
            vtable: usize,
            flags: u8,
        }
        let mut cb = FakeCallback {
            vtable: 0,
            flags: 0,
        };
        let ptr = &raw mut cb;
        let obj = ptr as usize;
        let id = 990_001;
        unsafe {
            detour_register(obj, id);
            detour_register(obj, id);
        }
        {
            let reg = lock_sdk(&STATE.registered, "steam.registered");
            assert_eq!(reg.get(&id).map(Vec::as_slice), Some(&[(obj, false)][..]));
        }
        unsafe {
            (*ptr).flags = 2;
            detour_register(obj, id);
        }
        {
            let reg = lock_sdk(&STATE.registered, "steam.registered");
            assert_eq!(reg.get(&id).map(Vec::as_slice), Some(&[(obj, true)][..]));
        }
        unsafe { detour_unregister(obj) };
        assert!(
            lock_sdk(&STATE.registered, "steam.registered")
                .get(&id)
                .is_none_or(Vec::is_empty)
        );
    }
}
