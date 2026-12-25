//! Steam API/Client export detours, callback registration, and manual/classic dispatch.

mod callbacks;

use std::collections::HashSet;
use std::mem;
use std::sync::atomic::Ordering;

use callbacks::{
    deliver_registered, detour_api_result, detour_bget, detour_init, detour_init_flat,
    detour_init_safe, detour_internal_init, detour_manual_result, detour_next,
    detour_register_result, detour_unregister_result,
};
pub(super) use callbacks::{detour_register, detour_unregister};

use super::{
    ApiResultFn, BGetFn, CallResultFn, DETOURS, INIT_ALIASES, InitFlatFn, InitFn, InternalInitFn,
    NextCbFn, PipeFn, RUN_CALLBACKS_ALIASES, RegisterFn, RunCallbacksFn, STATE, SteamSdk, Typed,
    UnregisterFn, lock_sdk,
};
use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;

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

pub(super) fn in_run_callbacks() -> bool {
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
