//! GameInput export/vtable hook installation and rumble gating.

use std::sync::atomic::Ordering;

#[cfg(test)]
use peerparty_base::sync::traced::Mutex;

use super::super::{arm, module, proc_addr, release};
use super::abi::{
    Api, Create, DLLS, Found, IID_LATER, IID_V0, IID_V4, Initialize, NOT_FOUND, add_ref, query,
};
use super::callbacks::{
    register_detours, register_device_detours, register_device_v4_detours, register_v0_detours,
    stop_callback_detours, unregister_detours, unregister_v0_detours,
};
use super::reading::{current_detours, next_detours};
use super::state::DETOURS;
use crate::log;

pub fn module_loaded(name: &str) {
    let Some(m) = module(name) else { return };
    let mut n = 0;
    if let Some(a) = proc_addr(m, c"GameInputCreate".as_ptr().cast()) {
        n += arm(&DETOURS.create, a, create_detours(), "GameInputCreate");
    }
    if let Some(a) = proc_addr(m, c"GameInputInitialize".as_ptr().cast()) {
        n += arm(
            &DETOURS.initialize,
            a,
            initialize_detours(),
            "GameInputInitialize",
        );
    }
    if n > 0 {
        log!(
            "input: {name}: {n} GameInput entry points hooked (its objects' methods once the game makes one)"
        );
    }
}

fn create_detours() -> [Create; 2] {
    per_slot!(Create, [0, 1], create, (out: *mut usize) -> i32)
}

fn create(i: usize, out: *mut usize) -> i32 {
    let Some(h) = DETOURS.create.hooks.get(i).and_then(|s| s.get()) else {
        return NOT_FOUND;
    };
    // SAFETY: Forwards the caller's `GameInputCreate` out-pointer to the real export.
    let hr = unsafe { h.call(out) };
    if hr >= 0 && !out.is_null() {
        // SAFETY: `out` is non-null and `GameInputCreate` succeeded.
        created(unsafe { *out }, true);
    }
    hr
}

fn initialize_detours() -> [Initialize; 2] {
    per_slot!(Initialize, [0, 1], initialize, (iid: *const [u8; 16], out: *mut usize) -> i32)
}

fn initialize(i: usize, iid: *const [u8; 16], out: *mut usize) -> i32 {
    let Some(h) = DETOURS.initialize.hooks.get(i).and_then(|s| s.get()) else {
        return NOT_FOUND;
    };
    // SAFETY: Forwards the caller's `GameInputInitialize` arguments to the real export.
    let hr = unsafe { h.call(iid, out) };
    if hr >= 0 && !out.is_null() {
        // SAFETY: `out` is non-null and `GameInputInitialize` succeeded.
        created(unsafe { *out }, false);
    }
    hr
}

struct BusyGuard;

impl Drop for BusyGuard {
    fn drop(&mut self) {
        DETOURS.busy.store(false, Ordering::Release);
    }
}

/// The game made GameInput object `obj` (`legacy`: through `GameInputCreate`, which
/// answers the v0 interface and maybe later ones): its methods are hooked through it,
/// on the game's own thread (never the loader lock).
fn created(obj: usize, legacy: bool) {
    if obj == 0 || crate::watch::in_loader() || DETOURS.busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let _busy = BusyGuard;
    let mut found = Vec::new();
    collect(obj, legacy, &mut found);
    let n = hook_found(&found);
    drop(_busy);
    if n > 0 {
        log!(
            "input: GameInput created: {n} of its methods hooked ({} interface versions)",
            found.len()
        );
    }
}

/// The interface versions object `obj` answers (each QueryInterface'd and let go).
fn collect(obj: usize, legacy: bool, found: &mut Vec<Found>) {
    let mut objects = Vec::new();
    // SAFETY: Queries `obj` for `IGameInput` v0.
    if let Some(o) = unsafe { query(obj, &IID_V0) } {
        objects.push((Api::V0, o));
    }
    for iid in &IID_LATER {
        // SAFETY: Queries `obj` for `IGameInput` v1..v3.
        if let Some(o) = unsafe { query(obj, iid) } {
            objects.push((Api::V1To3, o));
        }
    }
    // SAFETY: Queries `obj` for `IGameInput` v4.
    if let Some(o) = unsafe { query(obj, &IID_V4) } {
        objects.push((Api::V4, o));
    }
    if objects.is_empty() && !legacy {
        // An object of a version not known here: hooked conservatively.
        objects.push((Api::Unknown, obj));
        // SAFETY: Retains a reference to `obj` to balance the `release(o)` in the loop below.
        unsafe { add_ref(obj) };
    }
    for (api, o) in objects {
        // SAFETY: `o` is a live COM interface pointer whose first word is its vtable pointer.
        let vt = unsafe { *(o as *const *const usize) };
        if !found.iter().any(|f: &Found| f.vt == vt) {
            found.push(Found { api, vt });
        }
        // SAFETY: `o` is a live COM interface pointer in `objects`.
        unsafe { release(o) };
    }
}

pub(super) fn versions() -> Vec<Found> {
    let mut found = Vec::new();
    for dll in DLLS {
        let Some(m) = module(dll) else { continue };
        if let Some(create) = proc_addr(m, c"GameInputCreate".as_ptr().cast()) {
            let mut legacy = 0usize;
            if call_create(create, &mut legacy) >= 0 && legacy != 0 {
                collect(legacy, true, &mut found);
                // SAFETY: `legacy` is a live `IGameInput` returned by `GameInputCreate`.
                unsafe { release(legacy) };
            }
        }
        if let Some(init) = proc_addr(m, c"GameInputInitialize".as_ptr().cast()) {
            for iid in IID_LATER.iter().chain(std::iter::once(&IID_V4)) {
                let mut o = 0usize;
                if call_initialize(init, iid, &mut o) >= 0 && o != 0 {
                    collect(o, false, &mut found);
                    // SAFETY: `o` is a live `IGameInput` returned by `GameInputInitialize`.
                    unsafe { release(o) };
                }
            }
        }
    }
    found
}

/// Calls the real `GameInputCreate` at `addr` (through its hook's original once hooked:
/// the hook would hook the object it makes, which `versions` does itself).
pub(super) fn call_create(addr: usize, out: &mut usize) -> i32 {
    let i = DETOURS.create.addrs.lock().iter().position(|a| *a == addr);
    match i.and_then(|i| DETOURS.create.hooks.get(i).and_then(|s| s.get())) {
        // SAFETY: Calls the real `GameInputCreate` trampoline with valid stack out-pointer.
        Some(h) => unsafe { h.call(out) },
        // SAFETY: `addr` is the `GameInputCreate` export address matching `Create`.
        None => unsafe { std::mem::transmute::<usize, Create>(addr)(out) },
    }
}

fn call_initialize(addr: usize, iid: &[u8; 16], out: &mut usize) -> i32 {
    let i = DETOURS
        .initialize
        .addrs
        .lock()
        .iter()
        .position(|a| *a == addr);
    match i.and_then(|i| DETOURS.initialize.hooks.get(i).and_then(|s| s.get())) {
        // SAFETY: Calls the real `GameInputInitialize` trampoline with valid GUID and out-pointer.
        Some(h) => unsafe { h.call(iid, out) },
        // SAFETY: `addr` is the `GameInputInitialize` export address matching `Initialize`.
        None => unsafe { std::mem::transmute::<usize, Initialize>(addr)(iid, out) },
    }
}

/// Hooks the methods of every interface version GameInput's DLLs answer (by objects of
/// the hook's own). Never under the loader lock (`input::install` sees to it).
pub fn install() -> usize {
    if crate::watch::in_loader() || DETOURS.busy.swap(true, Ordering::AcqRel) {
        return 0;
    }
    let _busy = BusyGuard;
    let found = versions();
    hook_found(&found)
}

/// v0: GetCurrentReading 4, GetNextReading 5, GetPreviousReading 6,
/// RegisterReadingCallback 8, RegisterDeviceCallback 9, StopCallback 12,
/// UnregisterCallback 13.
/// v1..v3 drop GetTemporalReading (7), so GetPreviousReading stays at 6,
/// RegisterReadingCallback is 7, RegisterDeviceCallback is 8, StopCallback is 11, and
/// UnregisterCallback is 12 (taking no timeout).
/// v4 drops RegisterKeyboardLayoutCallback, RegisterSystemButtonCallback, and StopCallback,
/// changes RegisterDeviceCallback (8) to a 6-arg signature, and moves UnregisterCallback to 9.
pub(super) fn hook_found(found: &[Found]) -> usize {
    for f in found {
        if matches!(f.api, Api::V0 | Api::V1To3 | Api::V4) {
            let mut prev = DETOURS.prev_vtables.lock();
            let vt = f.vt as usize;
            if !prev.contains(&vt) {
                let idx = prev.len();
                prev.push(vt);
                if let Some(slot) = DETOURS.prev_vtables_fast.get(idx) {
                    slot.store(vt, Ordering::Release);
                } else {
                    DETOURS.prev_vtables_overflow.store(true, Ordering::Release);
                }
            }
        }
    }
    let mut n = 0;
    crate::sys::detour::batch(|| {
        for f in found {
            n += arm(
                &DETOURS.current,
                // SAFETY: Slot 4 is `GetCurrentReading` on all `IGameInput` versions.
                unsafe { *f.vt.add(4) },
                current_detours(),
                "IGameInput::GetCurrentReading",
            );
            n += arm(
                &DETOURS.next,
                // SAFETY: Slot 5 is `GetNextReading` on all `IGameInput` versions.
                unsafe { *f.vt.add(5) },
                next_detours(),
                "IGameInput::GetNextReading",
            );
            n += if f.api == Api::V0 {
                arm(
                    &DETOURS.register_v0,
                    // SAFETY: Slot 8 is `RegisterReadingCallback` on v0.
                    unsafe { *f.vt.add(8) },
                    register_v0_detours(),
                    "IGameInput::RegisterReadingCallback (v0)",
                )
            } else {
                arm(
                    &DETOURS.register,
                    // SAFETY: Slot 7 is `RegisterReadingCallback` on v1..v4.
                    unsafe { *f.vt.add(7) },
                    register_detours(),
                    "IGameInput::RegisterReadingCallback",
                )
            };
            match f.api {
                Api::V0 => {
                    n += arm(
                        &DETOURS.register_device,
                        // SAFETY: Slot 9 is `RegisterDeviceCallback` on v0.
                        unsafe { *f.vt.add(9) },
                        register_device_detours(),
                        "IGameInput::RegisterDeviceCallback (v0)",
                    );
                    n += arm(
                        &DETOURS.stop_callback,
                        // SAFETY: Slot 12 is `StopCallback` on v0.
                        unsafe { *f.vt.add(12) },
                        stop_callback_detours(),
                        "IGameInput::StopCallback (v0)",
                    );
                    n += arm(
                        &DETOURS.unregister_v0,
                        // SAFETY: Slot 13 is `UnregisterCallback` on v0.
                        unsafe { *f.vt.add(13) },
                        unregister_v0_detours(),
                        "IGameInput::UnregisterCallback (v0)",
                    );
                }
                Api::V1To3 => {
                    n += arm(
                        &DETOURS.register_device,
                        // SAFETY: Slot 8 is `RegisterDeviceCallback` on v1..v3.
                        unsafe { *f.vt.add(8) },
                        register_device_detours(),
                        "IGameInput::RegisterDeviceCallback",
                    );
                    n += arm(
                        &DETOURS.stop_callback,
                        // SAFETY: Slot 11 is `StopCallback` on v1..v3.
                        unsafe { *f.vt.add(11) },
                        stop_callback_detours(),
                        "IGameInput::StopCallback",
                    );
                    n += arm(
                        &DETOURS.unregister,
                        // SAFETY: Slot 12 is `UnregisterCallback` on v1..v3.
                        unsafe { *f.vt.add(12) },
                        unregister_detours(),
                        "IGameInput::UnregisterCallback",
                    );
                }
                Api::V4 => {
                    n += arm(
                        &DETOURS.register_device_v4,
                        // SAFETY: Slot 8 is `RegisterDeviceCallback` on v4.
                        unsafe { *f.vt.add(8) },
                        register_device_v4_detours(),
                        "IGameInput::RegisterDeviceCallback (v4)",
                    );
                    n += arm(
                        &DETOURS.unregister,
                        // SAFETY: Slot 9 is `UnregisterCallback` on v4.
                        unsafe { *f.vt.add(9) },
                        unregister_detours(),
                        "IGameInput::UnregisterCallback (v4)",
                    );
                }
                Api::Unknown => {
                    // Unknown future interface version: do not guess vtable slots past
                    // RegisterReadingCallback (7), as v4 demonstrated slot shifts (e.g.
                    // UnregisterCallback moved from 12 to 9 while slot 12 became
                    // FindDeviceFromPlatformString).
                }
            }
        }
    });
    n
}

/// How many `GetCurrentReading` and `GetNextReading` methods are hooked.
#[cfg(test)]
pub fn reads_hooked() -> usize {
    let n = |a: &Mutex<[usize; 8]>| {
        a.lock()
            .iter()
            .filter(|a| **a != 0 && **a != usize::MAX)
            .count()
    };
    n(&DETOURS.current.addrs) + n(&DETOURS.next.addrs)
}
