//! WinRT activation-factory hooking, synchronous controller vtable installation,
//! background polling fallback, and hook status reporting.

use std::sync::atomic::Ordering;

use crate::sys::detour::DetourSlot;

use super::super::{arm_detour as arm, module, proc_addr, release, slot};
use super::abi::{
    AddEventHandler, CreateString, DeleteString, Factory, GamepadReading, GetVectorView,
    IID_ARCADE_STATICS, IID_EVENT_HANDLER_GAMEPAD, IID_EVENT_HANDLER_NAV, IID_EVENT_HANDLER_RAW,
    IID_FLIGHT_STATICS, IID_GAMEPAD_STATICS, IID_NAV_STATICS, IID_RAW_STATICS, IID_WHEEL_STATICS,
    PutVibration, RawReading, RoGetFactory, first_in_view, first_of, wrap_event_handler,
};
use super::gamepad::{
    arcade_reading, flight_reading, gamepad_reading, nav_reading, put_vibration, wheel_reading,
};
use super::raw_controller::raw_reading;
use super::state::{ARCADE_BIT, FLIGHT_BIT, GAMEPAD_BIT, NAV_BIT, RAW_BIT, STATE, WHEEL_BIT, both};
use crate::log;

/// Maximum background polling iterations (~20 s) while WGI statics are not yet armed.
pub(super) const MAX_RETRY_ATTEMPTS: usize = 40;
/// Probes performed once both `IGamepadStatics` and `IRawGameControllerStatics` are armed
/// (~1.3 s total: 0 ms, +300 ms, +500 ms, +500 ms) so already-connected controllers whose
/// WGI enumeration finishes slightly after DLL load are still hooked without polling for 20 s.
pub(super) const STATICS_SETTLE_ATTEMPTS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RetryAction {
    /// Sleep for this many milliseconds and probe again.
    RetryAfterMs(u64),
    /// Both controller instance hooks are active (`both() == true`); stop permanently.
    DoneBothHooked,
    /// Statics hooks are armed and the startup settle window completed with no pads yet;
    /// stop polling until `devices_changed()` signals a hot-plug.
    DoneStaticsSettled,
    /// Retry budget exhausted before statics/controllers appeared; stop this pass
    /// (a later `install()` / 30 s summary can try again).
    DoneExhausted,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct RetryMachine {
    attempts: usize,
    statics_seen_attempts: usize,
}

impl RetryMachine {
    pub(super) const fn new() -> Self {
        Self {
            attempts: 0,
            statics_seen_attempts: 0,
        }
    }

    /// Resets the settle counter after a concurrent `devices_changed()` so a newly arrived
    /// controller gets a fresh settle window while keeping total attempts bounded.
    pub(super) fn reset_settle(&mut self) {
        self.statics_seen_attempts = 0;
    }

    /// Whether this pass still has remaining attempts below `MAX_RETRY_ATTEMPTS`.
    pub(super) fn can_continue(&self) -> bool {
        self.attempts < MAX_RETRY_ATTEMPTS
    }

    /// Records the outcome of one probe iteration and returns whether to sleep and retry
    /// or stop the background thread.
    pub(super) fn step(&mut self, both_hooked: bool, statics_hooked: bool) -> RetryAction {
        self.attempts += 1;
        if both_hooked {
            return RetryAction::DoneBothHooked;
        }
        if statics_hooked {
            self.statics_seen_attempts += 1;
            if self.statics_seen_attempts >= STATICS_SETTLE_ATTEMPTS {
                return RetryAction::DoneStaticsSettled;
            }
        }
        if self.attempts >= MAX_RETRY_ATTEMPTS {
            return RetryAction::DoneExhausted;
        }
        let delay_ms = if self.attempts == 1 { 300 } else { 500 };
        RetryAction::RetryAfterMs(delay_ms)
    }
}

pub(super) fn should_spawn_install(
    module_loaded: bool,
    both_hooked: bool,
    statics_hooked: bool,
    settled: bool,
) -> bool {
    module_loaded && !both_hooked && !(statics_hooked && settled)
}

fn arm_if_unarmed<T>(
    detour_slot: &DetourSlot<T>,
    addr: impl FnOnce() -> usize,
    detour: T,
    label: &str,
) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if detour_slot.is_armed() {
        return 0;
    }
    arm(detour_slot, addr(), detour, label)
}

fn hook_statics(bit: u32, statics_obj: usize) {
    match bit {
        GAMEPAD_BIT => {
            arm_if_unarmed(
                &STATE.detours.get_gamepads,
                || slot(statics_obj, 10),
                get_gamepads as GetVectorView,
                "IGamepadStatics::get_Gamepads",
            );
            arm_if_unarmed(
                &STATE.detours.add_gamepad_added,
                || slot(statics_obj, 6),
                add_gamepad_added as AddEventHandler,
                "IGamepadStatics::add_GamepadAdded",
            );
        }
        RAW_BIT => {
            arm_if_unarmed(
                &STATE.detours.get_raws,
                || slot(statics_obj, 10),
                get_raws as GetVectorView,
                "IRawGameControllerStatics::get_RawGameControllers",
            );
            arm_if_unarmed(
                &STATE.detours.add_raw_added,
                || slot(statics_obj, 6),
                add_raw_added as AddEventHandler,
                "IRawGameControllerStatics::add_RawGameControllerAdded",
            );
        }
        NAV_BIT => {
            arm_if_unarmed(
                &STATE.detours.get_navs,
                || slot(statics_obj, 10),
                get_navs as GetVectorView,
                "IUINavigationControllerStatics::get_UINavigationControllers",
            );
            arm_if_unarmed(
                &STATE.detours.add_nav_added,
                || slot(statics_obj, 6),
                add_nav_added as AddEventHandler,
                "IUINavigationControllerStatics::add_UINavigationControllerAdded",
            );
        }
        _ => {}
    }
}

fn statics_hooked() -> bool {
    STATE.detours.get_gamepads.is_armed()
        && STATE.detours.add_gamepad_added.is_armed()
        && STATE.detours.get_raws.is_armed()
        && STATE.detours.add_raw_added.is_armed()
}

/// Hooks `combase.dll`'s `RoGetActivationFactory` export so `Windows.Gaming.Input`
/// statics are intercepted synchronously when the game first requests them (no polling
/// race). Safe under the loader lock: detours an already-loaded export and calls nothing.
pub fn hook_factory() {
    if STATE.detours.ro_factory.is_armed() {
        return;
    }
    let Some(combase) = module("combase.dll") else {
        return;
    };
    if let Some(a) = proc_addr(combase, c"RoGetActivationFactory".as_ptr().cast()) {
        arm(
            &STATE.detours.ro_factory,
            a,
            ro_get_activation_factory as RoGetFactory,
            "RoGetActivationFactory",
        );
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn ro_get_activation_factory(
        class_id: usize,
        iid: *const [u8; 16],
        out: *mut usize,
    ) -> i32 {
        let Some(h) = STATE.detours.ro_factory.get() else { return -1 };
        // SAFETY: Forwards the caller's original `RoGetActivationFactory` arguments to the real export.
        let hr = unsafe { h.call(class_id, iid, out) };
        if hr < 0 || out.is_null() || iid.is_null() {
            return hr;
        }
        // SAFETY: `out` is non-null and the real `RoGetActivationFactory` succeeded.
        let obj = unsafe { *out };
        if obj == 0 {
            return hr;
        }
        // SAFETY: `iid` is non-null and valid for a 16-byte GUID read per the WinRT ABI.
        let got = unsafe { *iid };
        if got == IID_GAMEPAD_STATICS {
            hook_statics(GAMEPAD_BIT, obj);
            if STATE.counters.enabled.load(Ordering::Relaxed) & GAMEPAD_BIT == 0 {
                // SAFETY: `obj` is a live `IGamepadStatics` interface pointer; slot 10 returns its vector view.
                if let Some(c) = unsafe { first_of(obj, 10) } {
                    hook_gamepad_item(c);
                    release(c);
                }
            }
        } else if got == IID_RAW_STATICS {
            hook_statics(RAW_BIT, obj);
            if STATE.counters.enabled.load(Ordering::Relaxed) & RAW_BIT == 0 {
                // SAFETY: `obj` is a live `IRawGameControllerStatics` interface pointer; slot 10 returns its vector view.
                if let Some(c) = unsafe { first_of(obj, 10) } {
                    hook_raw_item(c);
                    release(c);
                }
            }
        } else if got == IID_NAV_STATICS {
            hook_statics(NAV_BIT, obj);
            if STATE.counters.enabled.load(Ordering::Relaxed) & NAV_BIT == 0 {
                // SAFETY: `obj` is a live `IUINavigationControllerStatics` interface pointer; slot 10 returns its vector view.
                if let Some(c) = unsafe { first_of(obj, 10) } {
                    hook_nav_item(c);
                    release(c);
                }
            }
        } else if got == IID_ARCADE_STATICS
            && STATE.counters.enabled.load(Ordering::Relaxed) & ARCADE_BIT == 0
        {
            // SAFETY: `obj` is a live `IArcadeStickStatics` interface pointer; slot 10 returns its vector view.
            if let Some(c) = unsafe { first_of(obj, 10) } {
                if arm_if_unarmed(
                    &STATE.detours.arcade,
                    || slot(c, 7),
                    arcade_reading as GamepadReading,
                    "ArcadeStick.GetCurrentReading",
                ) > 0
                {
                    STATE.counters.enabled.fetch_or(ARCADE_BIT, Ordering::Relaxed);
                }
                release(c);
            }
        } else if got == IID_FLIGHT_STATICS
            && STATE.counters.enabled.load(Ordering::Relaxed) & FLIGHT_BIT == 0
        {
            // SAFETY: `obj` is a live `IFlightStickStatics` interface pointer; slot 10 returns its vector view.
            if let Some(c) = unsafe { first_of(obj, 10) } {
                if arm_if_unarmed(
                    &STATE.detours.flight,
                    || slot(c, 8),
                    flight_reading as GamepadReading,
                    "FlightStick.GetCurrentReading",
                ) > 0
                {
                    STATE.counters.enabled.fetch_or(FLIGHT_BIT, Ordering::Relaxed);
                }
                release(c);
            }
        } else if got == IID_WHEEL_STATICS
            && STATE.counters.enabled.load(Ordering::Relaxed) & WHEEL_BIT == 0
            // SAFETY: `obj` is a live `IRacingWheelStatics` interface pointer; slot 10 returns its vector view.
            && let Some(c) = unsafe { first_of(obj, 10) }
        {
            if arm_if_unarmed(
                &STATE.detours.wheel,
                || slot(c, 13),
                wheel_reading as GamepadReading,
                "RacingWheel.GetCurrentReading",
            ) > 0
            {
                STATE.counters.enabled.fetch_or(WHEEL_BIT, Ordering::Relaxed);
            }
            release(c);
        }
        hr
    }
}

fn hook_gamepad_item(pad: usize) -> usize {
    let k = arm_if_unarmed(
        &STATE.detours.gamepad,
        || slot(pad, 8),
        gamepad_reading as GamepadReading,
        "Gamepad.GetCurrentReading",
    ) + arm_if_unarmed(
        &STATE.detours.vibration,
        || slot(pad, 7),
        put_vibration as PutVibration,
        "Gamepad.Vibration (put)",
    );
    if k > 0 {
        STATE
            .counters
            .enabled
            .fetch_or(GAMEPAD_BIT, Ordering::Relaxed);
        log!("input: Windows.Gaming.Input Gamepad hooked synchronously ({k} methods)");
    }
    k
}

fn hook_raw_item(c: usize) -> usize {
    let k = arm_if_unarmed(
        &STATE.detours.raw,
        || slot(c, 13),
        raw_reading as RawReading,
        "RawGameController.GetCurrentReading",
    );
    if k > 0 {
        STATE.counters.enabled.fetch_or(RAW_BIT, Ordering::Relaxed);
        log!("input: Windows.Gaming.Input RawGameController hooked synchronously ({k} methods)");
    }
    k
}

fn hook_nav_item(c: usize) -> usize {
    let k = arm_if_unarmed(
        &STATE.detours.nav,
        || slot(c, 6),
        nav_reading as GamepadReading,
        "UINavigationController.GetCurrentReading",
    );
    if k > 0 {
        STATE.counters.enabled.fetch_or(NAV_BIT, Ordering::Relaxed);
        log!(
            "input: Windows.Gaming.Input UINavigationController hooked synchronously ({k} methods)"
        );
    }
    k
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_gamepads(this: usize, out: *mut usize) -> i32 {
        let Some(h) = STATE.detours.get_gamepads.get() else { return -1 };
        // SAFETY: Forwards the caller's `get_Gamepads` arguments to the real method.
        let hr = unsafe { h.call(this, out) };
        if hr >= 0
            && !out.is_null()
            && STATE.counters.enabled.load(Ordering::Relaxed) & GAMEPAD_BIT == 0
        {
            // SAFETY: `out` is non-null and the real `get_Gamepads` call succeeded.
            let view = unsafe { *out };
            // SAFETY: `view` is either null or a live `IVectorView<Gamepad>` returned by `get_Gamepads`.
            if let Some(c) = unsafe { first_in_view(view) } {
                hook_gamepad_item(c);
                release(c);
            }
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_raws(this: usize, out: *mut usize) -> i32 {
        let Some(h) = STATE.detours.get_raws.get() else { return -1 };
        // SAFETY: Forwards the caller's `get_RawGameControllers` arguments to the real method.
        let hr = unsafe { h.call(this, out) };
        if hr >= 0
            && !out.is_null()
            && STATE.counters.enabled.load(Ordering::Relaxed) & RAW_BIT == 0
        {
            // SAFETY: `out` is non-null and the real `get_RawGameControllers` call succeeded.
            let view = unsafe { *out };
            // SAFETY: `view` is either null or a live `IVectorView<RawGameController>` returned by the real call.
            if let Some(c) = unsafe { first_in_view(view) } {
                hook_raw_item(c);
                release(c);
            }
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_navs(this: usize, out: *mut usize) -> i32 {
        let Some(h) = STATE.detours.get_navs.get() else { return -1 };
        // SAFETY: Forwards the caller's `get_UINavigationControllers` arguments to the real method.
        let hr = unsafe { h.call(this, out) };
        if hr >= 0
            && !out.is_null()
            && STATE.counters.enabled.load(Ordering::Relaxed) & NAV_BIT == 0
        {
            // SAFETY: `out` is non-null and the real `get_UINavigationControllers` call succeeded.
            let view = unsafe { *out };
            // SAFETY: `view` is either null or a live `IVectorView<UINavigationController>` returned by the real call.
            if let Some(c) = unsafe { first_in_view(view) } {
                hook_nav_item(c);
                release(c);
            }
        }
        hr
    }
}

/// Hooks an `add_*Added` WinRT event handler registration, opportunistically hooking
/// the first existing controller and wrapping `handler` with a proxy that hooks on arrival.
///
/// # Safety
/// `this` must be a live WinRT statics object whose slot 10 returns a controller vector
/// view, `handler` must be null or a valid COM event handler pointer, and `token` must be
/// valid for writing an `EventRegistrationToken`.
unsafe fn add_added_event(
    detour: &DetourSlot<AddEventHandler>,
    bit: u32,
    iid: [u8; 16],
    hook_item: fn(usize) -> usize,
    this: usize,
    handler: usize,
    token: *mut i64,
) -> i32 {
    let Some(h) = detour.get() else { return -1 };
    if STATE.counters.enabled.load(Ordering::Relaxed) & bit == 0 {
        // SAFETY: Caller guarantees `this` is a live WGI statics object with vector-view getter at slot 10.
        if let Some(c) = unsafe { first_of(this, 10) } {
            hook_item(c);
            release(c);
        }
    }
    let proxy = wrap_event_handler(handler, iid, hook_item);
    if proxy == 0 {
        // SAFETY: Proxy creation failed; forwards the original `handler` and `token` to the real method.
        return unsafe { h.call(this, handler, token) };
    }
    // SAFETY: `proxy` is a newly created live COM event handler wrapping `handler`.
    let hr = unsafe { h.call(this, proxy, token) };
    release(proxy);
    hr
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn add_gamepad_added(this: usize, handler: usize, token: *mut i64) -> i32 {
        // SAFETY: WinRT ABI guarantees `this`, `handler`, and `token` match `add_added_event`'s contract.
        unsafe {
            add_added_event(
                &STATE.detours.add_gamepad_added,
                GAMEPAD_BIT,
                IID_EVENT_HANDLER_GAMEPAD,
                hook_gamepad_item,
                this,
                handler,
                token,
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn add_raw_added(this: usize, handler: usize, token: *mut i64) -> i32 {
        // SAFETY: WinRT ABI guarantees `this`, `handler`, and `token` match `add_added_event`'s contract.
        unsafe {
            add_added_event(
                &STATE.detours.add_raw_added,
                RAW_BIT,
                IID_EVENT_HANDLER_RAW,
                hook_raw_item,
                this,
                handler,
                token,
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn add_nav_added(this: usize, handler: usize, token: *mut i64) -> i32 {
        // SAFETY: WinRT ABI guarantees `this`, `handler`, and `token` match `add_added_event`'s contract.
        unsafe {
            add_added_event(
                &STATE.detours.add_nav_added,
                NAV_BIT,
                IID_EVENT_HANDLER_NAV,
                hook_nav_item,
                this,
                handler,
                token,
            )
        }
    }
}

pub fn install() -> usize {
    hook_factory();
    let module_loaded = module("windows.gaming.input.dll").is_some();
    let both_hooked = both();
    let statics = statics_hooked();
    let Some(mut epoch) = STATE.counters.poll.try_begin_install(|settled| {
        should_spawn_install(module_loaded, both_hooked, statics, settled)
    }) else {
        return 0;
    };
    let spawned = std::thread::Builder::new()
        .name("peerparty-wgi".into())
        .spawn(move || {
            struct BusyGuard {
                held: bool,
            }
            impl Drop for BusyGuard {
                fn drop(&mut self) {
                    if self.held {
                        STATE.counters.poll.clear_busy();
                    }
                }
            }
            let mut busy = BusyGuard { held: true };
            // Its controller lists fill in a moment after it starts (and stay empty until a
            // controller is plugged in): retry up to 20 s while statics aren't armed yet,
            // or stop after a short startup settle window once statics hooks are in place.
            let mut n = 0;
            let mut retry = RetryMachine::new();
            loop {
                // SAFETY: Called on a dedicated worker thread outside the loader lock.
                n += unsafe { install_on_own_thread() };
                let cur_epoch = STATE.counters.poll.epoch();
                if cur_epoch != epoch {
                    epoch = cur_epoch;
                    retry.reset_settle();
                }
                match retry.step(both(), statics_hooked()) {
                    RetryAction::RetryAfterMs(ms) => {
                        std::thread::sleep(std::time::Duration::from_millis(ms));
                    }
                    RetryAction::DoneStaticsSettled => {
                        match STATE.counters.poll.try_finish_settled(epoch) {
                            Ok(()) => {
                                busy.held = false;
                                break;
                            }
                            Err(new_epoch) => {
                                if !retry.can_continue() {
                                    break;
                                }
                                epoch = new_epoch;
                                retry.reset_settle();
                            }
                        }
                    }
                    RetryAction::DoneBothHooked | RetryAction::DoneExhausted => break,
                }
            }
            if n > 0 {
                log!("input: Windows.Gaming.Input: {n} hooked");
            }
        });
    if spawned.is_err() {
        STATE.counters.poll.clear_busy();
    }
    0
}

/// Initializes WinRT on the calling worker thread and hooks WGI activation factories
/// and currently connected controller classes.
///
/// # Safety
/// Must be called off the Windows loader lock on a thread where initializing/uninitializing
/// the multithreaded WinRT apartment is permitted.
unsafe fn install_on_own_thread() -> usize {
    let Some(combase) = module("combase.dll") else {
        return 0;
    };
    let (Some(init), Some(uninit), Some(create_string), Some(delete_string), Some(factory)) = (
        proc_addr(combase, c"RoInitialize".as_ptr().cast()),
        proc_addr(combase, c"RoUninitialize".as_ptr().cast()),
        proc_addr(combase, c"WindowsCreateString".as_ptr().cast()),
        proc_addr(combase, c"WindowsDeleteString".as_ptr().cast()),
        proc_addr(combase, c"RoGetActivationFactory".as_ptr().cast()),
    ) else {
        return 0;
    };
    // SAFETY: Each symbol address comes from `combase.dll` with the standard WinRT C ABI signature.
    let init: unsafe extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(init) };
    // SAFETY: Matches `RoUninitialize` export signature in `combase.dll`.
    let uninit: unsafe extern "system" fn() = unsafe { std::mem::transmute(uninit) };
    // SAFETY: Matches `WindowsCreateString` export signature in `combase.dll`.
    let create_string: CreateString = unsafe { std::mem::transmute(create_string) };
    // SAFETY: Matches `WindowsDeleteString` export signature in `combase.dll`.
    let delete_string: DeleteString = unsafe { std::mem::transmute(delete_string) };
    // SAFETY: Matches `RoGetActivationFactory` export signature in `combase.dll`.
    let factory: Factory = unsafe { std::mem::transmute(factory) };
    // RO_INIT_MULTITHREADED; undone at the end when it was this call's to undo.
    // SAFETY: Caller ensures we are off the loader lock on a dedicated thread.
    let inited = unsafe { init(1) } >= 0;
    // SAFETY: All three function pointers are valid `combase.dll` WinRT exports.
    let n = unsafe { hook_classes(create_string, delete_string, factory) };
    if inited {
        // SAFETY: Matches the successful `RoInitialize(1)` call above on this thread.
        unsafe { uninit() };
    }
    n
}

/// Queries each `Windows.Gaming.Input` class factory and hooks its statics and first
/// connected controller instance.
///
/// # Safety
/// `create_string`, `delete_string`, and `factory` must be valid WinRT export pointers
/// from `combase.dll`, and WinRT must be initialized on the calling thread.
unsafe fn hook_classes(
    create_string: CreateString,
    delete_string: DeleteString,
    factory: Factory,
) -> usize {
    let statics = |class: &str, iid: &[u8; 16]| -> usize {
        let wide: Vec<u16> = class.encode_utf16().collect();
        let mut hs = 0usize;
        // SAFETY: `wide` is a valid UTF-16 buffer of length `wide.len()`; `hs` receives the HSTRING.
        if unsafe { create_string(wide.as_ptr(), wide.len() as u32, &mut hs) } < 0 {
            return 0;
        }
        let mut out = 0usize;
        // SAFETY: `hs` is a valid HSTRING from `create_string`, `iid` is a 16-byte GUID, and `out` is writable.
        let hr = unsafe { factory(hs, iid, &mut out) };
        // SAFETY: `hs` was created by `create_string` above and is not used after this call.
        unsafe { delete_string(hs) };
        if hr < 0 { 0 } else { out }
    };
    // Each class's statics list its controllers (slot 10); a controller's vtable gives the
    // methods: IGamepad get_Vibration 6, put_Vibration 7, GetCurrentReading 8;
    // IRawGameController GetCurrentReading 13; IUINavigationController 6; IArcadeStick 7;
    // IFlightStick 8; IRacingWheel 13.
    let mut n = 0;
    let mut each = |class: &str, iid: &[u8; 16], bit: u32, hook: &mut dyn FnMut(usize) -> usize| {
        if STATE.counters.enabled.load(Ordering::Relaxed) & bit != 0 {
            return;
        }
        let s = statics(class, iid);
        if s != 0 {
            hook_statics(bit, s);
        }
        // SAFETY: `s` is either 0 (handled inside `first_of`) or a live WGI statics pointer.
        if let Some(c) = unsafe { first_of(s, 10) } {
            let k = hook(c);
            if k > 0 {
                STATE.counters.enabled.fetch_or(bit, Ordering::Relaxed);
            }
            n += k;
            release(c);
        } else if STATE.counters.tried.fetch_or(bit, Ordering::Relaxed) & bit == 0
            && bit & (GAMEPAD_BIT | RAW_BIT) != 0
        {
            log!("input: Windows.Gaming.Input has no {class} connected yet; retried next time");
        }
        release(s);
    };
    each(
        "Windows.Gaming.Input.Gamepad",
        &IID_GAMEPAD_STATICS,
        GAMEPAD_BIT,
        &mut |pad| {
            let k = arm_if_unarmed(
                &STATE.detours.gamepad,
                || slot(pad, 8),
                gamepad_reading as GamepadReading,
                "Gamepad.GetCurrentReading",
            );
            k + arm_if_unarmed(
                &STATE.detours.vibration,
                || slot(pad, 7),
                put_vibration as PutVibration,
                "Gamepad.Vibration (put)",
            )
        },
    );
    each(
        "Windows.Gaming.Input.RawGameController",
        &IID_RAW_STATICS,
        RAW_BIT,
        &mut |c| {
            arm_if_unarmed(
                &STATE.detours.raw,
                || slot(c, 13),
                raw_reading as RawReading,
                "RawGameController.GetCurrentReading",
            )
        },
    );
    each(
        "Windows.Gaming.Input.UINavigationController",
        &IID_NAV_STATICS,
        NAV_BIT,
        &mut |c| {
            arm_if_unarmed(
                &STATE.detours.nav,
                || slot(c, 6),
                nav_reading as GamepadReading,
                "UINavigationController.GetCurrentReading",
            )
        },
    );
    each(
        "Windows.Gaming.Input.ArcadeStick",
        &IID_ARCADE_STATICS,
        ARCADE_BIT,
        &mut |c| {
            arm_if_unarmed(
                &STATE.detours.arcade,
                || slot(c, 7),
                arcade_reading as GamepadReading,
                "ArcadeStick.GetCurrentReading",
            )
        },
    );
    each(
        "Windows.Gaming.Input.FlightStick",
        &IID_FLIGHT_STATICS,
        FLIGHT_BIT,
        &mut |c| {
            arm_if_unarmed(
                &STATE.detours.flight,
                || slot(c, 8),
                flight_reading as GamepadReading,
                "FlightStick.GetCurrentReading",
            )
        },
    );
    each(
        "Windows.Gaming.Input.RacingWheel",
        &IID_WHEEL_STATICS,
        WHEEL_BIT,
        &mut |c| {
            arm_if_unarmed(
                &STATE.detours.wheel,
                || slot(c, 13),
                wheel_reading as GamepadReading,
                "RacingWheel.GetCurrentReading",
            )
        },
    );
    n
}

pub fn hooked() -> usize {
    (STATE.counters.enabled.load(Ordering::Relaxed) & (GAMEPAD_BIT | RAW_BIT)).count_ones() as usize
}

/// For the 30-second summary: whether its reads are watched.
pub fn status() -> &'static str {
    match (module("windows.gaming.input.dll").is_some(), hooked()) {
        (false, _) => "not loaded",
        (true, 0) => "loaded, NOT hooked (its reads reach every controller)",
        (true, 1) => "loaded, partly hooked",
        _ => "hooked",
    }
}
