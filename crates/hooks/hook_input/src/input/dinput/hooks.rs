//! DirectInput export hooks, COM vtable installation, device enumeration, and device creation.

use std::sync::atomic::Ordering;

use super::abi::{
    CLSID_DIRECTINPUT8, Create, CreateDevice, CreateInstance, CreateLegacy, DIERR_DEVICENOTREG,
    DataFormat, DevCreateEffect, DevGetData, DevGetState, DevRelease, DevSendCommand,
    DevSetCooperativeLevel, DevSetDataFormat, DevSetProperty, E_FAIL, EnumDevices,
    GUID_SYS_KEYBOARD, GetClassObject, IID_A, IID_ICLASSFACTORY, IID_W,
};
use super::binding::xinput_isolated;
use super::device_hooks::{
    create_effect, dev_data, dev_release, dev_state, send_command, set_cooperative_level,
    set_data_format, set_property,
};
use super::state::{DETOURS, Dev, Kind, STATE, allow_standby_guid, dev, probe_dev};
use crate::input::{
    GLOBALS, Policy, arm, arm_detour, device, module, proc_addr, release, slot, topology,
};
use crate::log;
use crate::sys::com::{resolve_hook_slot as hook_slot, resolve_hook_target as hook_target};
use crate::sys::detour::DetourSlot;
use peerparty_protocol::input_shm::InputSnapshot;

/// dinput8.dll or dinput.dll is there (loaded, or at the hooks' install): its creation
/// exports are hooked without calling into it (safe under the loader lock). Off the
/// loader lock, objects made before (or via `CoCreateInstance`) are found too
/// (`hook_existing`); under the loader lock, `hook_existing` is deferred to a worker thread.
pub(in crate::input) fn module_loaded() -> usize {
    let mut n = 0;
    if let Some(m) = module("dinput8.dll") {
        if let Some(a) = proc_addr(m, c"DirectInput8Create".as_ptr().cast()) {
            n += arm_detour(&DETOURS.create, a, create as Create, "DirectInput8Create");
        }
        if let Some(a) = proc_addr(m, c"DllGetClassObject".as_ptr().cast()) {
            n += arm_detour(
                &DETOURS.class_object,
                a,
                class_object as GetClassObject,
                "dinput8 DllGetClassObject",
            );
        }
        if !crate::watch::in_loader() {
            n += hook_existing();
        } else if !DETOURS.deferred_hook_existing.swap(true, Ordering::AcqRel) {
            let spawned = std::thread::Builder::new()
                .name("peerparty-dinput".into())
                .spawn(|| {
                    let k = hook_existing();
                    if k > 0 {
                        log!("input: DirectInput8 deferred hook_existing: {k} methods hooked");
                    }
                });
            if spawned.is_err() {
                DETOURS
                    .deferred_hook_existing
                    .store(false, Ordering::Release);
            }
        }
    }
    if let Some(m) = module("dinput.dll") {
        if let Some(a) = proc_addr(m, c"DirectInputCreateEx".as_ptr().cast()) {
            n += arm_detour(
                &DETOURS.create_ex,
                a,
                create_ex as Create,
                "DirectInputCreateEx",
            );
        }
        if let Some(a) = proc_addr(m, c"DirectInputCreateA".as_ptr().cast()) {
            n += arm_detour(
                &DETOURS.create_a,
                a,
                create_a as CreateLegacy,
                "DirectInputCreateA",
            );
        }
        if let Some(a) = proc_addr(m, c"DirectInputCreateW".as_ptr().cast()) {
            n += arm_detour(
                &DETOURS.create_w,
                a,
                create_w as CreateLegacy,
                "DirectInputCreateW",
            );
        }
    }
    n
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *const std::ffi::c_void, flags: u32) -> i32;
    fn CoUninitialize();
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balances the successful `CoInitializeEx` call on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Hooks the methods through objects of the hook's own: one per interface (A and W),
/// and a keyboard of each (its methods are every device's).
fn hook_existing() -> usize {
    let Some(m) = module("dinput8.dll") else {
        return 0;
    };
    // Through the real one: the hooked export would hook its object too, which is fine,
    // but the log says the game made it.
    let Some(export) = proc_addr(m, c"DirectInput8Create".as_ptr().cast()) else {
        return 0;
    };
    // Initialize COM on fresh worker threads (S_OK or S_FALSE: this call's to undo).
    // SAFETY: Standard ole32 COM initialization with null reserved pointer off the loader lock.
    let _com = ComGuard(unsafe { CoInitializeEx(std::ptr::null(), 0) } >= 0);
    let create = |instance: isize, version: u32, iid: &[u8; 16], out: &mut usize| -> i32 {
        match DETOURS.create.get() {
            // SAFETY: Calls the real `DirectInput8Create` trampoline with valid stack out-pointer.
            Some(h) => unsafe { h.call(instance, version, iid, out, 0) },
            // SAFETY: `export` is the `DirectInput8Create` address from `dinput8.dll` matching `Create`.
            None => unsafe {
                std::mem::transmute::<usize, Create>(export)(instance, version, iid, out, 0)
            },
        }
    };
    // SAFETY: `GetModuleHandleW(null)` returns the current executable module handle with no ownership transfer.
    let instance =
        unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) }
            as isize;
    let mut input_vtables = Vec::with_capacity(2);
    let mut device_vtables = Vec::with_capacity(2);
    for iid in [IID_W, IID_A] {
        let mut di = 0usize;
        if create(instance, 0x0800, &iid, &mut di) < 0 || di == 0 {
            continue;
        }
        input_vtables.push(input_vtable_slots(di));
        // IDirectInput8::CreateDevice (slot 3), the real one when hooked.
        let mut dev_ptr = 0usize;
        let made = match real_create_device(di) {
            // SAFETY: `target_di` matches `h`'s unwrapped `CreateDevice` implementation (either
            // `di` itself or its inner COM object) and outlives this synchronous call.
            Some((target_di, h)) => h.call_or(E_FAIL, |d| unsafe {
                d.call(target_di, &GUID_SYS_KEYBOARD, &mut dev_ptr, 0)
            }),
            // SAFETY: Slot 3 of `IDirectInput8` matches `CreateDevice`.
            None => unsafe {
                std::mem::transmute::<usize, CreateDevice>(slot(di, 3))(
                    di,
                    &GUID_SYS_KEYBOARD,
                    &mut dev_ptr,
                    0,
                )
            },
        };
        if made >= 0 && dev_ptr != 0 {
            device_vtables.push(device_vtable_slots(dev_ptr));
            // SAFETY: `dev_ptr` is a live `IDirectInputDevice` returned by `CreateDevice`.
            unsafe { release(dev_ptr) };
        }
        // SAFETY: `di` is a live `IDirectInput` COM interface pointer.
        unsafe { release(di) };
    }
    drop(_com);
    // Keep external COM calls outside `detour::batch` so `addrs` slots are not published
    // while still disabled across slow COM/HID round-trips and reentrant DLL loads cannot
    // attach to this thread's open batch.
    let mut n = 0;
    crate::sys::detour::batch(|| {
        for v in input_vtables {
            n += hook_input_slots(v);
        }
        for v in device_vtables {
            n += hook_device_slots(v);
        }
    });
    n
}

/// The `(effective_this, hook)` of `di`'s interface's `CreateDevice` (its `call` is the
/// real one), once hooked.
fn real_create_device(di: usize) -> Option<(usize, &'static DetourSlot<CreateDevice>)> {
    // SAFETY: `di` is a live `IDirectInput` COM object with vtable slot 3 (`CreateDevice`).
    let (target_di, at) = unsafe { hook_target(di, 3) };
    let i = DETOURS
        .create_device
        .addrs
        .lock()
        .iter()
        .position(|a| *a == at)?;
    let slot = DETOURS.create_device.hooks.get(i)?;
    slot.is_armed().then_some((target_di, slot))
}

fn input_vtable_slots(di: usize) -> [usize; 2] {
    // SAFETY: `di` is a live `IDirectInput` COM object with vtable slots 3 and 4.
    unsafe { [hook_slot(di, 3), hook_slot(di, 4)] }
}

fn device_vtable_slots(dev_ptr: usize) -> [usize; 8] {
    // SAFETY: `dev_ptr` is a live `IDirectInputDevice` COM object with at least 23 vtable slots.
    unsafe {
        [
            hook_slot(dev_ptr, 2),
            hook_slot(dev_ptr, 6),
            hook_slot(dev_ptr, 9),
            hook_slot(dev_ptr, 10),
            hook_slot(dev_ptr, 11),
            hook_slot(dev_ptr, 13),
            hook_slot(dev_ptr, 18),
            hook_slot(dev_ptr, 22),
        ]
    }
}

/// `IDirectInput8A/W` (and `IDirectInputA/W` / `IDirectInput7A/W`): CreateDevice is slot 3,
/// EnumDevices slot 4.
fn hook_input_slots(v: [usize; 2]) -> usize {
    arm(
        &DETOURS.create_device,
        v[0],
        per_slot!(CreateDevice, [0, 1, 2, 3], create_device, (this: usize, guid: *const [u8; 16], out: *mut usize, outer: usize) -> i32),
        "IDirectInput::CreateDevice",
    ) + arm(
        &DETOURS.enum_devices,
        v[1],
        per_slot!(EnumDevices, [0, 1, 2, 3], enum_devices, (this: usize, kind: u32, cb: usize, rf: usize, flags: u32) -> i32),
        "IDirectInput::EnumDevices",
    )
}

/// `IDirectInputDevice8A/W` (and legacy `IDirectInputDevice`): Release 2, SetProperty 6,
/// GetDeviceState 9, GetDeviceData 10, SetDataFormat 11, SetCooperativeLevel 13,
/// CreateEffect 18, SendForceFeedbackCommand 22.
fn hook_device_slots(v: [usize; 8]) -> usize {
    arm(
        &DETOURS.dev_release,
        v[0],
        per_slot!(DevRelease, [0, 1, 2, 3], dev_release, (this: usize) -> u32),
        "IDirectInputDevice::Release",
    ) + arm(
        &DETOURS.dev_property,
        v[1],
        per_slot!(DevSetProperty, [0, 1, 2, 3], set_property, (this: usize, prop: usize, value: *const u8) -> i32),
        "IDirectInputDevice::SetProperty",
    ) + arm(
        &DETOURS.dev_state,
        v[2],
        per_slot!(DevGetState, [0, 1, 2, 3], dev_state, (this: usize, size: u32, out: *mut u8) -> i32),
        "IDirectInputDevice::GetDeviceState",
    ) + arm(
        &DETOURS.dev_data,
        v[3],
        per_slot!(DevGetData, [0, 1, 2, 3], dev_data, (this: usize, size: u32, data: *mut u8, count: *mut u32, flags: u32) -> i32),
        "IDirectInputDevice::GetDeviceData",
    ) + arm(
        &DETOURS.dev_format,
        v[4],
        per_slot!(DevSetDataFormat, [0, 1, 2, 3], set_data_format, (this: usize, format: *const DataFormat) -> i32),
        "IDirectInputDevice::SetDataFormat",
    ) + arm(
        &DETOURS.dev_coop,
        v[5],
        per_slot!(DevSetCooperativeLevel, [0, 1, 2, 3], set_cooperative_level, (this: usize, hwnd: isize, flags: u32) -> i32),
        "IDirectInputDevice::SetCooperativeLevel",
    ) + arm(
        &DETOURS.dev_effect,
        v[6],
        per_slot!(DevCreateEffect, [0, 1, 2, 3], create_effect, (this: usize, guid: *const [u8; 16], params: *const u8, out: *mut usize, outer: usize) -> i32),
        "IDirectInputDevice::CreateEffect",
    ) + arm(
        &DETOURS.dev_command,
        v[7],
        per_slot!(DevSendCommand, [0, 1, 2, 3], send_command, (this: usize, flags: u32) -> i32),
        "IDirectInputDevice::SendForceFeedbackCommand",
    )
}

fn finish_create_di(hr: i32, out: *mut usize, label: &str, suffix: &str) -> i32 {
    if hr >= 0 && !out.is_null() {
        // SAFETY: `out` is non-null and the real DirectInput creation call succeeded.
        let di = unsafe { *out };
        if di != 0 {
            let n = hook_input_slots(input_vtable_slots(di));
            if n > 0 {
                log!("input: {label}: {n} {suffix}");
            }
        }
    }
    hr
}

crate::sys::ffi::ffi_fn! {
    /// `dinput8.dll`'s `DllGetClassObject`, called by COM when a caller instantiates
    /// `CLSID_DirectInput8` via `CoCreateInstance`. Hooks the factory's
    /// `IClassFactory::CreateInstance` (slot 3) outside the loader lock.
    unsafe extern "system" fn class_object(
        clsid: *const [u8; 16],
        iid: *const [u8; 16],
        out: *mut usize,
    ) -> i32 {
        // SAFETY: Forwards the caller's `DllGetClassObject` arguments to the real export.
        let hr = DETOURS
            .class_object
            .call_or(E_FAIL, |h| unsafe { h.call(clsid, iid, out) });
        if hr >= 0
            && !clsid.is_null()
            && !iid.is_null()
            && !out.is_null()
            // SAFETY: `out`, `clsid`, and `iid` are non-null and `DllGetClassObject` succeeded.
            && unsafe { *out } != 0
            // SAFETY: `clsid` is non-null and points to a 16-byte GUID per COM ABI.
            && unsafe { *clsid } == CLSID_DIRECTINPUT8
            // SAFETY: `iid` is non-null and points to a 16-byte GUID per COM ABI.
            && unsafe { *iid } == IID_ICLASSFACTORY
            && !DETOURS.class_create.is_armed()
        {
            // SAFETY: `out` is non-null and holds a live `IClassFactory` pointer.
            let factory = unsafe { *out };
            // SAFETY: `factory` is a live `IClassFactory` pointer with slot 3 (`CreateInstance`).
            let create_slot = unsafe { hook_slot(factory, 3) };
            arm_detour(
                &DETOURS.class_create,
                create_slot,
                create_instance as CreateInstance,
                "dinput8 IClassFactory::CreateInstance",
            );
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    /// `dinput8.dll`'s `IClassFactory::CreateInstance`, invoked by `CoCreateInstance`
    /// for `CLSID_DirectInput8`. Hooks the returned `IDirectInput8A/W` vtable
    /// synchronously before `CoCreateInstance` returns, closing the loader-lock race
    /// where `hook_existing`'s deferred thread has not yet run.
    unsafe extern "system" fn create_instance(
        this: usize,
        outer: usize,
        iid: *const [u8; 16],
        out: *mut usize,
    ) -> i32 {
        // SAFETY: Forwards the caller's `IClassFactory::CreateInstance` arguments to the real method.
        let hr = DETOURS
            .class_create
            .call_or(E_FAIL, |h| unsafe { h.call(this, outer, iid, out) });
        // SAFETY: `iid` is non-null and points to a 16-byte GUID per COM ABI.
        if hr >= 0 && !iid.is_null() && matches!(unsafe { *iid }, IID_W | IID_A) {
            return finish_create_di(
                hr,
                out,
                "dinput8 IClassFactory::CreateInstance",
                "IDirectInput8 methods hooked",
            );
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create(instance: isize, version: u32, iid: *const [u8; 16], out: *mut usize, outer: usize) -> i32 {
        // SAFETY: Forwards the caller's `DirectInput8Create` arguments to the real export.
        let hr = DETOURS.create.call_or(E_FAIL, |h| unsafe { h.call(instance, version, iid, out, outer) });
        // SAFETY: `iid` is non-null and points to a 16-byte GUID per DirectInput ABI.
        if !iid.is_null() && matches!(unsafe { *iid }, IID_W | IID_A) {
            return finish_create_di(hr, out, "DirectInput8Create", "IDirectInput8 methods hooked (its devices' once the first is made)");
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_ex(instance: isize, version: u32, iid: *const [u8; 16], out: *mut usize, outer: usize) -> i32 {
        // SAFETY: Forwards the caller's `DirectInputCreateEx` arguments to the real export.
        let hr = DETOURS.create_ex.call_or(E_FAIL, |h| unsafe { h.call(instance, version, iid, out, outer) });
        finish_create_di(hr, out, "DirectInputCreateEx", "IDirectInput methods hooked")
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_a(instance: isize, version: u32, out: *mut usize, outer: usize) -> i32 {
        // SAFETY: Forwards the caller's `DirectInputCreateA` arguments to the real export.
        let hr = DETOURS.create_a.call_or(E_FAIL, |h| unsafe { h.call(instance, version, out, outer) });
        finish_create_di(hr, out, "DirectInputCreateA", "IDirectInput methods hooked")
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_w(instance: isize, version: u32, out: *mut usize, outer: usize) -> i32 {
        // SAFETY: Forwards the caller's `DirectInputCreateW` arguments to the real export.
        let hr = DETOURS.create_w.call_or(E_FAIL, |h| unsafe { h.call(instance, version, out, outer) });
        finish_create_di(hr, out, "DirectInputCreateW", "IDirectInput methods hooked")
    }
}

/// Whether `DIDEVICEINSTANCE.dwDevType` (low byte) can represent a game controller
/// that `EnumDevices` should probe for split-screen filtering: DirectInput 8 controller
/// types (`0x14..=0x19 | 0x1B..=0x1C`), legacy `DIDEVTYPE_JOYSTICK` (`0x04`), and
/// generic `DI8DEVTYPE_DEVICE` (`0x11`) / `DIDEVTYPE_DEVICE` (`0x01`) whose HID
/// collection `probe_dev` classifies as `Kind::Joystick` only when `h.controller` is true.
pub(super) fn is_enum_joystick_candidate(dev_type: u32) -> bool {
    matches!(dev_type & 0xFF, 0x14..=0x19 | 0x1B..=0x1C | 0x04 | 0x11 | 0x01)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn enum_one(inst: *const u8, rf: usize) -> i32 {
        // SAFETY: `enum_devices` passes `&mut ctx` as `rf` for the duration of the synchronous `EnumDevices` call.
        let ctx = unsafe { &mut *(rf as *mut EnumCtx) };
        // DIDEVICEINSTANCE: dwSize, guidInstance (4), guidProduct (20), dwDevType (36).
        if !inst.is_null() && crate::sys::win::readable(inst as usize, 40) {
            // SAFETY: `inst` is non-null and verified readable for 40 bytes (`dwDevType` at offset 36..40).
            let ty = unsafe { (inst.add(36) as *const u32).read_unaligned() };
            // SAFETY: `guidInstance` sits at offset 4..20 inside the verified 40-byte readable buffer.
            let guid = unsafe { inst.add(4) } as *const [u8; 16];
            if is_enum_joystick_candidate(ty) && hidden_from_copy(ctx, guid) {
                ctx.dropped += 1;
                // DIENUM_CONTINUE.
                return 1;
            }
        }
        // SAFETY: `ctx.callback` is the original non-null `LPDIENUMDEVICESCALLBACK` supplied to `EnumDevices`.
        let f: unsafe extern "system" fn(*const u8, usize) -> i32 = unsafe { std::mem::transmute(ctx.callback) };
        // SAFETY: Invokes the caller's original enumeration callback with its `ctx.context`.
        unsafe { f(inst, ctx.context) }
    }
}

struct EnumCtx {
    callback: usize,
    context: usize,
    di: usize,
    dropped: u32,
}

/// Pure helper: whether DirectInput should expose the cloaked standby/virtual carrier
/// anchor for a joystick device.
///
/// On Windows, only `&IG_` (XInput-side) devices serve as the carrier so dual-API
/// libraries (which deduplicate DirectInput against XInput via `IG_`) never register a
/// duplicate joystick. On Wine/Proton, HID paths often lack `&IG_`, so non-`&IG_`
/// carriers are allowed for DirectInput-only games—except when XInput standby is already
/// active for the unseated copy, where exposing a non-`&IG_` DirectInput carrier would
/// register a duplicate joystick alongside XInput slot 0.
pub(super) fn allow_dinput_carrier_anchor(
    carrier_needed: bool,
    xinput_side: bool,
    is_wine: bool,
    xinput_standby_active: bool,
) -> bool {
    if !carrier_needed {
        return false;
    }
    if xinput_side {
        return true;
    }
    is_wine && !xinput_standby_active
}

/// Whether the game has actively polled XInput while this copy is unseated in Standby.
fn xinput_standby_active(snap: &InputSnapshot) -> bool {
    !snap.any_pad_connected()
        && snap.is_pad_standby()
        && GLOBALS.xinput.standby.load(Ordering::Relaxed) > 0
}

/// Whether DirectInput device `info` matches the single shared cloaked `&IG_` carrier
/// anchor (agreeing with `device::standby_anchor()` used by Raw Input and `CreateFileW`,
/// falling back to the first DirectInput GUID when HID placement isn't available).
fn is_dinput_carrier_anchor(info: &Dev, guid: *const [u8; 16]) -> bool {
    if let Some(h) = info.hid
        && h.placed()
    {
        let anchor = device::latch_standby_anchor(h);
        return (anchor.inst != 0 && h.inst == anchor.inst)
            || (anchor.key != 0 && h.key == anchor.key);
    }
    // SAFETY: Checked `!guid.is_null()`, and `guid` points to a valid 16-byte GUID.
    !guid.is_null() && allow_standby_guid(unsafe { &*guid })
}

/// Whether the game controller `guid` is another player's HID one (made with the real
/// `CreateDevice` to ask its path, then let go).
fn hidden_from_copy(ctx: &EnumCtx, guid: *const [u8; 16]) -> bool {
    let Policy::Virtual(snap) = topology() else {
        return false;
    };
    let Some((target_di, real)) = real_create_device(ctx.di) else {
        return false;
    };
    let mut d = 0usize;
    // SAFETY: `target_di` matches `real`'s unwrapped `CreateDevice` implementation (either `ctx.di`
    // itself or its inner COM object) and `guid` is valid for the duration of `enum_one`.
    if real.call_or(E_FAIL, |h| unsafe { h.call(target_di, guid, &mut d, 0) }) < 0 || d == 0 {
        return false;
    }
    let info = probe_dev(d);
    // SAFETY: `d` is a live `IDirectInputDevice` returned by `CreateDevice`.
    unsafe { release(d) };
    if info.kind != Kind::Joystick {
        return false;
    }
    let carrier_needed = device::needs_carrier_anchor(&snap);
    if allow_dinput_carrier_anchor(
        carrier_needed,
        info.xinput_side,
        crate::sys::wine::is_wine(),
        xinput_standby_active(&snap),
    ) && is_dinput_carrier_anchor(&info, guid)
    {
        return false;
    }
    info.hid
        .is_some_and(|h| device::is_others(&h, &snap) && h.placed())
        && (!info.xinput_side || xinput_isolated(&snap) || carrier_needed)
}

fn enum_devices(i: usize, this: usize, kind: u32, cb: usize, rf: usize, flags: u32) -> i32 {
    let Some(h) = DETOURS.enum_devices.hooks.get(i).and_then(|s| s.get()) else {
        return E_FAIL;
    };
    if cb == 0 || !matches!(topology(), Policy::Virtual(_)) {
        // SAFETY: Forwards the caller's `EnumDevices` arguments to the real method.
        return unsafe { h.call(this, kind, cb, rf, flags) };
    }
    let mut ctx = EnumCtx {
        callback: cb,
        context: rf,
        di: this,
        dropped: 0,
    };
    // SAFETY: `enum_one` matches `LPDIENUMDEVICESCALLBACK`, and `ctx` outlives the synchronous `EnumDevices` call.
    let hr = unsafe {
        h.call(
            this,
            kind,
            enum_one as *const () as usize,
            &mut ctx as *mut EnumCtx as usize,
            flags,
        )
    };
    if STATE
        .log_once
        .enum_dropped
        .swap(ctx.dropped, Ordering::Relaxed)
        != ctx.dropped
        && ctx.dropped > 0
    {
        log!(
            "input: DirectInput's device list leaves out {} other players' controllers",
            ctx.dropped
        );
    }
    hr
}

fn create_device(
    i: usize,
    this: usize,
    guid: *const [u8; 16],
    out: *mut usize,
    outer: usize,
) -> i32 {
    let Some(h) = DETOURS.create_device.hooks.get(i).and_then(|s| s.get()) else {
        return E_FAIL;
    };
    // SAFETY: Forwards the caller's `CreateDevice` arguments to the real method.
    let hr = unsafe { h.call(this, guid, out, outer) };
    // SAFETY: `out` is non-null and the real `CreateDevice` call succeeded.
    if hr < 0 || out.is_null() || unsafe { *out } == 0 {
        return hr;
    }
    // SAFETY: Checked `out` is non-null and holds a non-zero live device pointer.
    let made = unsafe { *out };
    let n = hook_device_slots(device_vtable_slots(made));
    if n > 0 {
        log!("input: DirectInput device made: {n} of its methods hooked");
    }
    if let Policy::Virtual(snap) = topology() {
        let d = dev(made);
        let carrier_needed = device::needs_carrier_anchor(&snap);
        if d.kind == Kind::Joystick
            && allow_dinput_carrier_anchor(
                carrier_needed,
                d.xinput_side,
                crate::sys::wine::is_wine(),
                xinput_standby_active(&snap),
            )
            && is_dinput_carrier_anchor(&d, guid)
        {
            let _ =
                STATE
                    .standby_dev
                    .compare_exchange(0, made, Ordering::Relaxed, Ordering::Relaxed);
            if !STATE.log_once.standby_anchor.swap(true, Ordering::Relaxed) {
                log!(
                    "input: DirectInput joystick {made:#x} serving cloaked standby anchor until a controller claims this seat"
                );
            }
            return hr;
        }
        if d.kind == Kind::Joystick
            && snap.any_pad_connected()
            && d.hid.is_some_and(|h| device::is_own(&h, &snap))
        {
            let cur = STATE.standby_dev.load(Ordering::Relaxed);
            if cur != 0 && cur != made {
                let _ = STATE.standby_dev.compare_exchange(
                    cur,
                    0,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                );
            }
        }
        if d.kind == Kind::Joystick
            && (!d.xinput_side || xinput_isolated(&snap) || carrier_needed)
            && let Some(hid) = d.hid.filter(|h| device::is_others(h, &snap) && h.placed())
        {
            log!(
                "input: the game makes DirectInput device HID {:04x}:{:04x}: another player's controller, not there for this copy",
                hid.vid,
                hid.pid
            );
            // SAFETY: `made` is a live `IDirectInputDevice` returned by `CreateDevice`.
            unsafe { release(made) };
            // SAFETY: `out` is non-null and writable; clearing it after releasing `made`.
            unsafe { *out = 0 };
            return DIERR_DEVICENOTREG;
        }
    }
    hr
}
