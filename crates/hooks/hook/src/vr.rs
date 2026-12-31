//! VR kept out of split screen. A game with VR support asks the VR runtime at start-up
//! whether a headset is there, and with one plugged in (or a streaming app that looks
//! like one) it starts in VR and starts the VR runtime too. Split-screen copies share
//! one screen and can't share one headset, so they're told there's none: the game
//! starts on the flat screen as it does on a PC without a headset, and no VR runtime
//! is started.
//!
//! Two runtime interfaces are answered, found by their export names whatever the DLL
//! is called:
//! - OpenVR (`openvr_api.dll`): `VR_IsHmdPresent` and `VR_IsRuntimeInstalled` say no,
//!   and `VR_InitInternal` / `VR_InitInternal2` / `VR_GetGenericInterface` fail with
//!   "no headset found", without loading the runtime's client DLL.
//! - OpenXR (the Khronos loader, `openxr_loader.dll`): `xrCreateInstance` and
//!   `xrEnumerateInstanceExtensionProperties` fail with "runtime unavailable", without
//!   loading the runtime, and so does `xrGetInstanceProcAddr` handing them out.
//! - LibOVR (Oculus's client library): `ovr_Detect` says neither the service nor a
//!   headset is there.
//!
//! A library exporting more than one of them (a plugin carrying both an OpenVR and an
//! OpenXR path) has each hooked. The `GetProcAddress` check below works whether or not
//! PeerParty's network layer is on (sys/swap.rs is installed for it either way).
//!
//! - Every runtime, whichever library or plugin looks for it (Oculus's OVRPlugin, which
//!   carries its own OpenXR loader and LibOVR client; an OpenXR loader built into the
//!   game; an `openvr_api` whose exports weren't hooked): a runtime DLL is reached by
//!   looking up its entry point by name once it's loaded, and in split screen that
//!   lookup finds nothing (`refused`, from PeerParty's `GetProcAddress`, sys/swap.rs).
//!   The library then reports no runtime, as it does when the runtime is missing or
//!   broken. The names: `xrNegotiateLoaderRuntimeInterface` (every OpenXR runtime),
//!   `VRClientCoreFactory` (OpenVR's runtime client) and `ovr_Initialize` (the Oculus
//!   runtime; LibOVR's client gives up when any of its functions is missing).
//!
//! A copy that is alone on the screen (no split screen, or the other players left) gets
//! the runtime's real answers.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;

/// `EVRInitError::VRInitError_Init_HmdNotFound`.
const VR_INIT_HMD_NOT_FOUND: i32 = 108;
/// `XR_ERROR_RUNTIME_UNAVAILABLE`.
const XR_ERROR_RUNTIME_UNAVAILABLE: i32 = -51;
const XR_SUCCESS: i32 = 0;

// OpenVR's calls are cdecl, OpenXR's stdcall (the same thing on x64).
type VrBool = unsafe extern "C" fn() -> bool;
type VrInit = unsafe extern "C" fn(*mut i32, i32) -> u32;
type VrInit2 = unsafe extern "C" fn(*mut i32, i32, *const u8) -> u32;
type VrGetInterface = unsafe extern "C" fn(*const u8, *mut i32) -> usize;
type XrCreateInstance = unsafe extern "system" fn(usize, *mut u64) -> i32;
type XrEnumExtensions = unsafe extern "system" fn(*const u8, u32, *mut u32, usize) -> i32;
type XrGetProc = unsafe extern "system" fn(u64, *const u8, *mut usize) -> i32;
/// `ovr_Detect(timeoutMs)`: an `ovrDetectResult` (two `ovrBool`s, padded to 8 bytes),
/// returned in registers as a u64 is.
type OvrDetect = unsafe extern "C" fn(i32) -> u64;

/// Armed VR runtime detours (`DetourSlot`, write-once during module attach, lock-free on read).
struct VrHooks {
    hmd_present: DetourSlot<VrBool>,
    runtime_installed: DetourSlot<VrBool>,
    init: DetourSlot<VrInit>,
    init2: DetourSlot<VrInit2>,
    get_interface: DetourSlot<VrGetInterface>,
    xr_create: DetourSlot<XrCreateInstance>,
    xr_extensions: DetourSlot<XrEnumExtensions>,
    xr_get_proc: DetourSlot<XrGetProc>,
    ovr_detect: DetourSlot<OvrDetect>,
}

impl VrHooks {
    const fn new() -> Self {
        Self {
            hmd_present: DetourSlot::new(),
            runtime_installed: DetourSlot::new(),
            init: DetourSlot::new(),
            init2: DetourSlot::new(),
            get_interface: DetourSlot::new(),
            xr_create: DetourSlot::new(),
            xr_extensions: DetourSlot::new(),
            xr_get_proc: DetourSlot::new(),
            ovr_detect: DetourSlot::new(),
        }
    }
}

/// Consolidated one-shot diagnostic state for VR suppression.
///
/// Lock discipline:
/// - All fields are lock-free `AtomicBool`s (`Relaxed`), safe from any hook or loader path.
struct VrState {
    told_ovr: AtomicBool,
    told_openvr: AtomicBool,
    told_openxr: AtomicBool,
    told_lookup: AtomicBool,
}

impl VrState {
    const fn new() -> Self {
        Self {
            told_ovr: AtomicBool::new(false),
            told_openvr: AtomicBool::new(false),
            told_openxr: AtomicBool::new(false),
            told_lookup: AtomicBool::new(false),
        }
    }
}

static HOOKS: VrHooks = VrHooks::new();
static STATE: VrState = VrState::new();

/// The entry points by which a VR library reaches a runtime it has loaded.
const RUNTIME_ENTRIES: [&str; 3] = [
    "xrNegotiateLoaderRuntimeInterface",
    "VRClientCoreFactory",
    "ovr_Initialize",
];

/// Whether a `GetProcAddress` lookup of `name` is answered "not found": a VR runtime's
/// entry point, in a split-screen copy (the caller sets `ERROR_PROC_NOT_FOUND`).
pub fn refused(name: *const u8) -> bool {
    if (name as usize) <= 0xffff || !blocked() {
        return false;
    }
    let Some(name) = crate::sys::read::cstr(name as usize) else {
        return false;
    };
    if !is_runtime_entry(&name) {
        return false;
    }
    if !STATE.told_lookup.swap(true, Ordering::Relaxed) {
        log!(
            "vr: the game looks for a VR runtime ({name}): not found, as this copy shares the screen (it starts on the flat screen)"
        );
    }
    true
}

fn is_runtime_entry(name: &str) -> bool {
    RUNTIME_ENTRIES.contains(&name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runtime {
    OpenVr,
    OpenXr,
    LibOvr,
}

/// Which VR runtime interfaces a module's exports are (none, one, or several).
pub fn identify<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<Runtime> {
    let (mut openvr, mut openxr, mut ovr) = (false, false, false);
    for name in names {
        match name {
            "VR_InitInternal" | "VR_InitInternal2" | "VR_IsHmdPresent" => openvr = true,
            "xrCreateInstance" | "xrGetInstanceProcAddr" => openxr = true,
            "ovr_Detect" => ovr = true,
            _ => {}
        }
    }
    [
        (openvr, Runtime::OpenVr),
        (openxr, Runtime::OpenXr),
        (ovr, Runtime::LibOvr),
    ]
    .into_iter()
    .filter(|(has, _)| *has)
    .map(|(_, r)| r)
    .collect()
}

/// Whether this copy is told there's no headset: it shares the screen with others.
fn blocked() -> bool {
    crate::window::focus_spoofed()
}

/// Whether `GetProcAddress` has to be hooked for `refused` even with the network layer
/// off (a split-screen copy).
pub fn needs_lookups() -> bool {
    blocked()
}

/// A module exporting a VR runtime interface loaded (watch.rs). It's hooked only in a
/// split-screen copy; the hooks pass through again if the copy ends up alone.
pub fn attach(full: &str, kind: Runtime, exports: &[Export]) {
    if !blocked() {
        return;
    }
    let find = |name: &str| {
        exports
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.addr as usize)
            .unwrap_or(0)
    };
    let arm = |hooked: bool| usize::from(hooked);
    // SAFETY: Every `find(...)` address comes from the runtime DLL's export table and
    // matches the paired detour signature (or is `0`, which `arm_at` treats as a no-op).
    let n = unsafe {
        match kind {
            Runtime::OpenVr => {
                arm(HOOKS.hmd_present.arm_at(
                    find("VR_IsHmdPresent"),
                    hmd_present as VrBool,
                    "vr",
                    "VR_IsHmdPresent",
                )) + arm(HOOKS.runtime_installed.arm_at(
                    find("VR_IsRuntimeInstalled"),
                    runtime_installed as VrBool,
                    "vr",
                    "VR_IsRuntimeInstalled",
                )) + arm(HOOKS.init.arm_at(
                    find("VR_InitInternal"),
                    init as VrInit,
                    "vr",
                    "VR_InitInternal",
                )) + arm(HOOKS.init2.arm_at(
                    find("VR_InitInternal2"),
                    init2 as VrInit2,
                    "vr",
                    "VR_InitInternal2",
                )) + arm(HOOKS.get_interface.arm_at(
                    find("VR_GetGenericInterface"),
                    get_interface as VrGetInterface,
                    "vr",
                    "VR_GetGenericInterface",
                ))
            }
            Runtime::OpenXr => {
                arm(HOOKS.xr_create.arm_at(
                    find("xrCreateInstance"),
                    xr_create as XrCreateInstance,
                    "vr",
                    "xrCreateInstance",
                )) + arm(HOOKS.xr_extensions.arm_at(
                    find("xrEnumerateInstanceExtensionProperties"),
                    xr_extensions as XrEnumExtensions,
                    "vr",
                    "xrEnumerateInstanceExtensionProperties",
                )) + arm(HOOKS.xr_get_proc.arm_at(
                    find("xrGetInstanceProcAddr"),
                    xr_get_proc as XrGetProc,
                    "vr",
                    "xrGetInstanceProcAddr",
                ))
            }
            Runtime::LibOvr => arm(HOOKS.ovr_detect.arm_at(
                find("ovr_Detect"),
                ovr_detect as OvrDetect,
                "vr",
                "ovr_Detect",
            )),
        }
    };
    let what = match kind {
        Runtime::OpenVr => "OpenVR",
        Runtime::OpenXr => "OpenXR",
        Runtime::LibOvr => "LibOVR",
    };
    log!("vr: {full} is {what}: hooked {n}, so this split-screen copy is told there's no headset");
}

fn told(flag: &AtomicBool, call: &str) {
    if !flag.swap(true, Ordering::Relaxed) {
        log!(
            "vr: the game asks for VR ({call}): no headset, as this copy shares the screen (it starts on the flat screen)"
        );
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn hmd_present() -> bool {
        if !blocked() {
            // SAFETY: Forwarding to the original `VR_IsHmdPresent` detour target.
            return HOOKS.hmd_present.get().is_some_and(|h| unsafe { h.call() });
        }
        told(&STATE.told_openvr, "VR_IsHmdPresent");
        false
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn runtime_installed() -> bool {
        if !blocked() {
            return HOOKS
                .runtime_installed
                .get()
                // SAFETY: Forwarding to the original `VR_IsRuntimeInstalled` detour target.
                .is_some_and(|h| unsafe { h.call() });
        }
        told(&STATE.told_openvr, "VR_IsRuntimeInstalled");
        false
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn ovr_detect(timeout_ms: i32) -> u64 {
        if !blocked() {
            return HOOKS
                .ovr_detect
                .get()
                // SAFETY: Forwarding `timeout_ms` to the original `ovr_Detect` detour target.
                .map_or(0, |h| unsafe { h.call(timeout_ms) });
        }
        told(&STATE.told_ovr, "ovr_Detect");
        // Neither the service running nor a headset connected.
        0
    }
}

/// Writes `VR_INIT_HMD_NOT_FOUND` to `error` when non-null.
///
/// # Safety
///
/// If `error` is non-null, it must be valid for writes of a single `i32`.
unsafe fn no_headset(error: *mut i32) {
    if !error.is_null() {
        // SAFETY: Caller guarantees non-null `error` is valid for an `i32` write.
        unsafe { error.write(VR_INIT_HMD_NOT_FOUND) };
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn init(error: *mut i32, app: i32) -> u32 {
        if !blocked() {
            return HOOKS
                .init
                .get()
                // SAFETY: Forwarding caller arguments to the original `VR_InitInternal`.
                .map_or(0, |h| unsafe { h.call(error, app) });
        }
        told(&STATE.told_openvr, "VR_InitInternal");
        // SAFETY: `error` comes from the OpenVR caller contract.
        unsafe { no_headset(error) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn init2(error: *mut i32, app: i32, info: *const u8) -> u32 {
        if !blocked() {
            return HOOKS
                .init2
                .get()
                // SAFETY: Forwarding caller arguments to the original `VR_InitInternal2`.
                .map_or(0, |h| unsafe { h.call(error, app, info) });
        }
        told(&STATE.told_openvr, "VR_InitInternal2");
        // SAFETY: `error` comes from the OpenVR caller contract.
        unsafe { no_headset(error) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn get_interface(version: *const u8, error: *mut i32) -> usize {
        if !blocked() {
            return HOOKS
                .get_interface
                .get()
                // SAFETY: Forwarding caller arguments to the original `VR_GetGenericInterface`.
                .map_or(0, |h| unsafe { h.call(version, error) });
        }
        told(&STATE.told_openvr, "VR_GetGenericInterface");
        // SAFETY: `error` comes from the OpenVR caller contract.
        unsafe { no_headset(error) };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xr_create(info: usize, instance: *mut u64) -> i32 {
        if !blocked() {
            return HOOKS
                .xr_create
                .get()
                // SAFETY: Forwarding caller arguments to the original `xrCreateInstance`.
                .map_or(XR_ERROR_RUNTIME_UNAVAILABLE, |h| unsafe {
                    h.call(info, instance)
                });
        }
        told(&STATE.told_openxr, "xrCreateInstance");
        XR_ERROR_RUNTIME_UNAVAILABLE
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn xr_extensions(layer: *const u8, capacity: u32, count: *mut u32, props: usize) -> i32 {
        if !blocked() {
            return HOOKS
                .xr_extensions
                .get()
                // SAFETY: Forwarding caller arguments to `xrEnumerateInstanceExtensionProperties`.
                .map_or(XR_ERROR_RUNTIME_UNAVAILABLE, |h| unsafe {
                    h.call(layer, capacity, count, props)
                });
        }
        told(&STATE.told_openxr, "xrEnumerateInstanceExtensionProperties");
        if !count.is_null() {
            // SAFETY: Non-null `count` is an output pointer supplied by the OpenXR caller.
            unsafe { count.write(0) };
        }
        XR_ERROR_RUNTIME_UNAVAILABLE
    }
}

crate::sys::ffi::ffi_fn! {
    /// The loader hands out its pre-instance functions here too (Unity's OpenXR plugin
    /// finds them this way): those come to the stand-ins above.
    unsafe extern "system" fn xr_get_proc(instance: u64, name: *const u8, out: *mut usize) -> i32 {
        if blocked() && instance == 0 && !out.is_null() {
            let ours = match crate::sys::read::cstr(name as usize).as_deref() {
                Some("xrCreateInstance") => Some(xr_create as XrCreateInstance as usize),
                Some("xrEnumerateInstanceExtensionProperties") => Some(xr_extensions as XrEnumExtensions as usize),
                _ => None,
            };
            if let Some(f) = ours {
                // SAFETY: Non-null `out` is an output pointer supplied by the OpenXR caller.
                unsafe { out.write(f) };
                return XR_SUCCESS;
            }
        }
        HOOKS
            .xr_get_proc
            .get()
            // SAFETY: Forwarding caller arguments to the original `xrGetInstanceProcAddr`.
            .map_or(XR_ERROR_RUNTIME_UNAVAILABLE, |h| unsafe {
                h.call(instance, name, out)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vr_runtimes_are_known_by_their_exports() {
        assert_eq!(
            identify([
                "VR_GetGenericInterface",
                "VR_InitInternal2",
                "VR_IsHmdPresent"
            ]),
            [Runtime::OpenVr]
        );
        assert_eq!(
            identify([
                "xrCreateInstance",
                "xrGetInstanceProcAddr",
                "xrEnumerateApiLayerProperties"
            ]),
            [Runtime::OpenXr]
        );
        assert_eq!(
            identify(["ovr_Detect", "ovr_Initialize"]),
            [Runtime::LibOvr]
        );
        assert_eq!(
            identify(["VR_IsHmdPresent", "xrCreateInstance"]),
            [Runtime::OpenVr, Runtime::OpenXr],
            "a library with both paths has both hooked"
        );
        assert!(identify(["SteamAPI_Init", "XInputGetState"]).is_empty());
    }

    #[test]
    fn only_runtime_entry_points_are_refused() {
        for name in RUNTIME_ENTRIES {
            assert!(is_runtime_entry(name));
        }
        // An OpenXR API layer's entry, and LibOVR functions other than the first, still resolve.
        for name in [
            "xrNegotiateLoaderApiLayerInterface",
            "ovr_InitializeRenderingShim",
            "ovr_Shutdown",
            "GetProcAddress",
            "",
        ] {
            assert!(!is_runtime_entry(name), "{name}");
        }
    }
}
