//! Callback registration, classic `CCallbackBase` / `CCallResult` delivery, Steam init
//! detours, and ManualDispatch / `GetAPICallResult` detours.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;

use crate::log;
use crate::steam::active;
use crate::steam::state::{
    CallCompleted, CallbackMsg, DETOURS, Pending, STATE, STEAM_API_CALL_COMPLETED,
    in_run_callbacks, lock_sdk, ours, store_completed,
};
use crate::steam::utils::{log_api_result, take_result};
use crate::sys::read;

const MAX_RESULT_OBJS: usize = 4096;
const MAX_REGISTERED_PER_ID: usize = 256;

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn detour_register_result(obj: usize, call: u64) {
        if ours(call) {
            if obj != 0 {
                let mut objs = lock_sdk(&STATE.result_objs, "steam.result_objs");
                if objs.len() >= MAX_RESULT_OBJS
                    && !objs.contains_key(&call)
                    && let Some(&oldest) = objs.keys().min()
                {
                    objs.remove(&oldest);
                }
                objs.insert(call, obj);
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
    pub(super) unsafe extern "C" fn detour_unregister_result(obj: usize, call: u64) {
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
    pub(in crate::steam) unsafe extern "C" fn detour_register(obj: usize, id: i32) {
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
            } else if list.len() < MAX_REGISTERED_PER_ID {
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
            );
        });
        if let Some(hook) = DETOURS.register.get() {
            // SAFETY: forwarding original arguments to the detoured Steam export.
            unsafe { hook.call(obj, id) };
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::steam) unsafe extern "C" fn detour_unregister(obj: usize) {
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
pub(super) fn deliver_registered(server: bool) {
    if STATE.atomics.inject_n.load(Ordering::Acquire) == 0 {
        return;
    }
    let batch: Vec<Pending> = {
        let mut q = crate::sys::lock(&STATE.inject);
        // Run every frame; usually nothing waits.
        if !q.iter().any(|p| p.server == server) {
            return;
        }
        let batch = take_matching_pending(&mut q, server);
        STATE.atomics.inject_n.store(q.len(), Ordering::Release);
        batch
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
        for (i, obj) in objs.iter().enumerate() {
            // One listener's callback can unregister (and delete) another: only one
            // still registered is called. The first entry was just observed under lock.
            let still = i == 0
                || lock_sdk(&STATE.registered, "steam.registered")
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
            );
        });
    }
    if !later.is_empty() {
        let mut q = crate::sys::lock(&STATE.inject);
        for p in later.into_iter().rev() {
            q.push_front(p);
        }
        STATE.atomics.inject_n.store(q.len(), Ordering::Release);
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
    pub(super) unsafe extern "C" fn detour_init() -> bool {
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
    pub(super) unsafe extern "C" fn detour_init_safe() -> bool {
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
    pub(super) unsafe extern "C" fn detour_init_flat(err: *mut i8) -> i32 {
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
    pub(super) unsafe extern "C" fn detour_internal_init(versions: *const i8, err: *mut i8) -> i32 {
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
    pub(super) unsafe extern "C" fn detour_bget(pipe: i32, msg: *mut CallbackMsg, call: *mut i32) -> bool {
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
    pub(super) unsafe extern "C" fn detour_next(pipe: i32, msg: *mut CallbackMsg) -> bool {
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
            if STATE.atomics.inject_n.load(Ordering::Acquire) != 0
                || STATE.atomics.outstanding_n.load(Ordering::Acquire) != 0
            {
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
                    let item = q
                        .iter()
                        .position(|p| p.server == server)
                        .and_then(|i| q.remove(i));
                    if item.is_some() {
                        STATE.atomics.inject_n.store(q.len(), Ordering::Release);
                    }
                    item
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
                        );
                    });
                    e.insert(data);
                    STATE.atomics.outstanding_n.fetch_add(1, Ordering::AcqRel);
                    return true;
                }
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
    pub(super) unsafe extern "C" fn detour_api_result(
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
    pub(super) unsafe extern "C" fn detour_manual_result(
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

/// Extracts all items matching `server` into a single `Vec`, preserving FIFO order for
/// both the returned batch and the remaining queue.
fn take_matching_pending(q: &mut VecDeque<Pending>, server: bool) -> Vec<Pending> {
    let mut batch = Vec::new();
    for _ in 0..q.len() {
        let Some(p) = q.pop_front() else {
            break;
        };
        if p.server == server {
            batch.push(p);
        } else {
            q.push_back(p);
        }
    }
    batch
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(id: i32, server: bool) -> Pending {
        Pending {
            call: 0,
            id,
            data: Vec::new(),
            server,
            waited: 0,
            at: std::time::Instant::now(),
        }
    }

    fn ids(items: impl IntoIterator<Item = Pending>) -> Vec<i32> {
        items.into_iter().map(|p| p.id).collect()
    }

    #[test]
    fn take_matching_pending_preserves_fifo_order() {
        // Empty queue.
        let mut empty = VecDeque::new();
        assert!(take_matching_pending(&mut empty, false).is_empty());
        assert!(empty.is_empty());

        // None matching.
        let mut none = VecDeque::from([pending(1, true), pending(2, true)]);
        assert!(take_matching_pending(&mut none, false).is_empty());
        assert_eq!(ids(none), [1, 2]);

        // Mixed matching preserves FIFO order for both batch and remaining queue.
        let mut mixed = VecDeque::from([
            pending(1, false),
            pending(2, true),
            pending(3, false),
            pending(4, true),
            pending(5, false),
        ]);
        let batch = take_matching_pending(&mut mixed, false);
        assert_eq!(ids(batch), [1, 3, 5]);
        assert_eq!(ids(mixed), [2, 4]);

        // All matching.
        let mut all = VecDeque::from([pending(10, true), pending(20, true), pending(30, true)]);
        let batch = take_matching_pending(&mut all, true);
        assert_eq!(ids(batch), [10, 20, 30]);
        assert!(all.is_empty());
    }
}
