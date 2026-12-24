//! Steam API/Client export detours, callback registration, and manual/classic dispatch.

use std::mem;
use std::sync::atomic::Ordering;

use super::utils::{log_api_result, take_result};
use super::{
    ApiResultFn, BGetFn, CallCompleted, CallResultFn, CallbackMsg, DETOURS, INIT_ALIASES,
    InitFlatFn, InitFn, InternalInitFn, NextCbFn, Pending, PipeFn, RUN_CALLBACKS_ALIASES,
    RegisterFn, RunCallbacksFn, STATE, STEAM_API_CALL_COMPLETED, SteamSdk, Typed, UnregisterFn,
    active, lock_sdk, ours, store_completed,
};
use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;
use crate::sys::read;
use std::collections::{HashSet, VecDeque};

/// Installs typed Steam API/client callback dispatch detours for `sdk`.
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

pub(super) fn find<'a>(out: &Typed, exports: &'a [Export], name: &str) -> Option<&'a Export> {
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
    // SAFETY: `export.addr` is the resolved entry point for a Steam `InitFn` export.
    let target: InitFn = unsafe { mem::transmute(export.addr) };
    remember(out, export.addr, arm(slot, target, detour, name));
}

fn try_flat(out: &mut Typed, exports: &[Export]) {
    let Some(export) = find(out, exports, "SteamAPI_InitFlat") else {
        return;
    };
    // SAFETY: `export.addr` is the resolved entry point for `SteamAPI_InitFlat`.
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
    // SAFETY: `export.addr` is the resolved entry point for `SteamInternal_SteamAPI_Init`.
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
    // SAFETY: `export.addr` is the resolved entry point for `Steam_BGetCallback`.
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
    // SAFETY: `export.addr` is the resolved entry point for `SteamAPI_ManualDispatch_GetNextCallback`.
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
    // SAFETY: `export.addr` is the resolved entry point for a Steam `ApiResultFn` export.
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
    // SAFETY: `export.addr` is a resolved function pointer with ABI matching `T`.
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
            // SAFETY: forwarding `pipe` to the detoured Steam `FreeLastCallback`.
            unsafe { hook.call(pipe) };
        }
    }
}

thread_local! {
    /// This thread is inside the game's SteamAPI_RunCallbacks: a steam_api that builds
    /// it on its own ManualDispatch exports calls them from there, and that's steam_api's
    /// dispatch, not the game's.
    pub(super) static IN_RUN_CALLBACKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn in_run_callbacks() -> bool {
    IN_RUN_CALLBACKS.with(|c| c.get())
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_run_frame(pipe: i32) {
        if in_run_callbacks() {
            // Once: log::throttled would go on at every power of two.
            STATE.logged_nested_manual.call_once(|| {
                log!("steam: steam_api's SteamAPI_RunCallbacks runs its own ManualDispatch; the game's dispatch stays the classic one, and PeerParty's callbacks go out after SteamAPI_RunCallbacks")
            });
            if let Some(hook) = DETOURS.run_frame.get() {
                // SAFETY: forwarding `pipe` to the detoured Steam `RunFrame`.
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
            // SAFETY: forwarding `pipe` to the detoured Steam `RunFrame`.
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
            // SAFETY: forwarding to the detoured Steam `SteamAPI_RunCallbacks`.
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
    pub(super) unsafe extern "C" fn run_callbacks_by_name() {
        let real = STATE.atomics.run_callbacks_export.load(Ordering::Relaxed);
        if real == 0 {
            return after_run_callbacks();
        }
        // SAFETY: `real` was recorded from `SteamAPI_RunCallbacks` in `note_dispatch`.
        let real: RunCallbacksFn = unsafe { mem::transmute(real) };
        if run_callbacks_hooked() {
            // The code's hook does PeerParty's part.
            // SAFETY: invoking the resolved `SteamAPI_RunCallbacks` export.
            return unsafe { real() };
        }
        // SAFETY: invoking the resolved `SteamAPI_RunCallbacks` export.
        run_steam_dispatch(|| unsafe { real() });
        after_run_callbacks();
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn server_run_callbacks_by_name() {
        let real = STATE
            .atomics
            .server_run_callbacks_export
            .load(Ordering::Relaxed);
        if real != 0 {
            // SAFETY: `real` was recorded from `SteamGameServer_RunCallbacks` in `note_dispatch`.
            let real: RunCallbacksFn = unsafe { mem::transmute(real) };
            // SAFETY: invoking the resolved `SteamGameServer_RunCallbacks` export.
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
            // SAFETY: `obj` is a non-null `CCallbackBase` passed to `RegisterCallResult`.
            unsafe { crate::steam::own::wrap(obj) };
        }
        if let Some(hook) = DETOURS.register_result.get() {
            // SAFETY: forwarding original arguments to the detoured Steam export.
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
            // SAFETY: forwarding original arguments to the detoured Steam export.
            unsafe { hook.call(obj, call) };
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_register(obj: usize, id: i32) {
        let mut gs = false;
        if obj != 0 && crate::sys::win::readable(obj.wrapping_add(size_of::<usize>()), 1) {
            // CCallbackBase: vtable, then m_nCallbackFlags (k_ECallbackFlagsGameServer = 2),
            // set before the object registers.
            // SAFETY: `readable` confirmed 1 byte is mapped at `obj + size_of::<usize>()`.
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
            // SAFETY: `obj` is a non-null `CCallbackBase` passed to `RegisterCallback`.
            unsafe { crate::steam::own::wrap(obj) };
        }
        log::throttled_key(("SteamAPI_RegisterCallback", id), 4, |n| {
            log!(
                "call SteamAPI_RegisterCallback n={n} id={id} obj={obj:#x}{}",
                if gs { " (game server)" } else { "" }
            )
        });
        if let Some(hook) = DETOURS.register.get() {
            // SAFETY: forwarding original arguments to the detoured Steam export.
            unsafe { hook.call(obj, id) };
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_unregister(obj: usize) {
        for objs in lock_sdk(&STATE.registered, "steam.registered").values_mut() {
            objs.retain(|(o, _)| *o != obj);
        }
        if let Some(hook) = DETOURS.unregister.get() {
            // SAFETY: forwarding `obj` to the detoured Steam export.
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
                // SAFETY: `obj` was registered via `RegisterCallResult` for this call handle.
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
                // SAFETY: `obj` is still registered via `RegisterCallback` for callback `p.id`.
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

/// Invokes `CCallbackBase::Run(void*)` (vtable slot 1) on `obj`.
///
/// # Safety
/// `obj` must be a live `CCallbackBase` whose original vtable is valid.
unsafe fn run_callback(obj: usize, data: &mut [u8]) {
    // SAFETY: `obj` has a valid original vtable with at least 2 slots (slot 1 is `Run(void*)`).
    let run = unsafe { *(crate::steam::own::original_vtable(obj) as *const usize).add(1) };
    crate::steam::obj::call_vmethod!(run, obj, fn(*mut u8), data.as_mut_ptr());
}

/// Invokes `CCallbackBase::Run(void*, bool, SteamAPICall_t)` (vtable slot 0) on `obj`.
///
/// # Safety
/// `obj` must be a live `CCallbackBase` / `CCallResult` whose original vtable is valid.
unsafe fn run_result(obj: usize, data: &mut [u8], call: u64) {
    // SAFETY: `obj` has a valid original vtable with slot 0 (`Run(void*, bool, SteamAPICall_t)`).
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
        // SAFETY: forwarding to the detoured Steam `SteamAPI_Init`.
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
        // SAFETY: forwarding to the detoured Steam `SteamAPI_InitSafe`.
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
        // SAFETY: forwarding `err` to the detoured Steam `SteamAPI_InitFlat`.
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
        // SAFETY: forwarding original arguments to the detoured `SteamInternal_SteamAPI_Init`.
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
        // SAFETY: forwarding original arguments to the detoured `Steam_BGetCallback`.
        let ok = unsafe { hook.call(pipe, msg, call) };
        if ok && !msg.is_null() {
            // SAFETY: `msg` is non-null and populated by the successful `Steam_BGetCallback` call.
            unsafe { crate::steam::own::rewrite_raw((*msg).param, (*msg).param_size.max(0) as usize) };
            // SAFETY: `msg` is non-null and initialized.
            let id = unsafe { (*msg).callback };
            log::throttled_key(("callback Steam_BGetCallback", id), 4, |n| {
                log!("callback Steam_BGetCallback n={n} id={id}");
            });
        }
        ok
    }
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
                    // SAFETY: `CallCompleted` is `#[repr(C)]` plain data alive for the duration of `to_vec`.
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            &done as *const CallCompleted as *const u8,
                            size_of::<CallCompleted>(),
                        )
                    };
                    (STEAM_API_CALL_COMPLETED, bytes.to_vec())
                };
                // SAFETY: `msg` was checked non-null and Steamworks provides a writable `CallbackMsg`.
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
        // SAFETY: forwarding original arguments to the detoured `GetNextCallback`.
        let ok = unsafe { hook.call(pipe, msg) };
        if !ok {
            crate::steam::gs::dispatch_done();
        }
        if ok && !msg.is_null() {
            // SAFETY: `msg` is non-null and populated by the successful `GetNextCallback` call.
            unsafe { crate::steam::own::rewrite_raw((*msg).param, (*msg).param_size.max(0) as usize) };
            // SAFETY: `msg` is non-null and initialized.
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
        // SAFETY: forwarding caller-provided `buf` (`cub` bytes) and `failed` to `log_api_result`.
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
            // SAFETY: caller provides writable `buf` (`cub` bytes) and `failed` per Steamworks contract.
            return unsafe { take_result(call, buf, cub, expected, failed) };
        }
        // SAFETY: forwarding caller-provided `buf` (`cub` bytes) and `failed` to `log_api_result`.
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
