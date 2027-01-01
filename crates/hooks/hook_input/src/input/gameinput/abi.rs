//! GameInput COM ABI definitions, interface GUIDs, and low-level `IUnknown` helpers.

use super::super::{guid, release, slot};

pub(super) type Current = unsafe extern "system" fn(usize, u32, usize, *mut usize) -> i32;
pub(super) type Next = unsafe extern "system" fn(usize, usize, u32, usize, *mut usize) -> i32;
/// v0: (this, device, kind, analogThreshold, context, callback, token).
pub(super) type RegisterV0 =
    unsafe extern "system" fn(usize, usize, u32, f32, usize, usize, *mut u64) -> i32;
/// v1 and later: (this, device, kind, context, callback, token).
pub(super) type Register =
    unsafe extern "system" fn(usize, usize, u32, usize, usize, *mut u64) -> i32;
/// v0..v3: (this, device, kind, statusFilter, enumerationKind, context, callback, token).
pub(super) type RegisterDevice =
    unsafe extern "system" fn(usize, usize, u32, u32, u32, usize, usize, *mut u64) -> i32;
/// v4+: (this, device, kind, context, callback, token).
pub(super) type RegisterDeviceV4 =
    unsafe extern "system" fn(usize, usize, u32, usize, usize, *mut u64) -> i32;
/// v0..v3: (this, token).
pub(super) type StopCallback = unsafe extern "system" fn(usize, u64);
/// v0: (this, token, timeout in microseconds): whether it's gone.
pub(super) type UnregisterV0 = unsafe extern "system" fn(usize, u64, u64) -> bool;
/// v1 and later: (this, token).
pub(super) type Unregister = unsafe extern "system" fn(usize, u64) -> bool;
/// v0's reading callback: (token, context, reading, hasOverrunOccurred).
pub(super) type CallbackV0 = unsafe extern "system" fn(u64, usize, usize, bool);
/// v1 and later: (token, context, reading).
pub(super) type Callback = unsafe extern "system" fn(u64, usize, usize);
/// v0..v3's device callback: (token, context, device, timestamp, currentStatus, previousStatus).
pub(super) type DeviceCallback = unsafe extern "system" fn(u64, usize, usize, u64, u32, u32);
/// v4+'s device callback: (token, context, deviceEvent, device).
pub(super) type DeviceCallbackV4 = unsafe extern "system" fn(u64, usize, u32, usize);
/// `IGameInputDevice::SetRumbleState(const GameInputRumbleParams*)`.
pub(super) type Rumble = unsafe extern "system" fn(usize, *const u8);

pub(super) type Create = unsafe extern "system" fn(*mut usize) -> i32;
pub(super) type Initialize = unsafe extern "system" fn(*const [u8; 16], *mut usize) -> i32;

/// GameInputKind flags and GameInputDeviceStatus / GameInputDeviceEvent constants.
pub(super) const CONTROLLER: u32 = 0x0E;
pub(super) const KEYBOARD: u32 = 0x10;
pub(super) const MOUSE: u32 = 0x20;
pub(super) const ARCADE_STICK: u32 = 0x0001_0000;
pub(super) const FLIGHT_STICK: u32 = 0x0002_0000;
pub(super) const GAMEPAD: u32 = 0x0004_0000;
pub(super) const RACING_WHEEL: u32 = 0x0008_0000;
/// All controller input kinds used when probing held devices (gamepads + generic/wheel/stick).
pub(super) const CONTROLLER_PROBE_KINDS: u32 =
    CONTROLLER | ARCADE_STICK | FLIGHT_STICK | GAMEPAD | RACING_WHEEL;
pub(super) const DEVICE_CONNECTED: u32 = 0x0010_0000;
/// `GameInputDeviceEventConnected` / `GameInputDeviceEventDisconnected` (v4+).
pub(super) const DEVICE_EVENT_CONNECTED: u32 = 0;
pub(super) const DEVICE_EVENT_DISCONNECTED: u32 = 1;

/// GAMEINPUT_E_READING_NOT_FOUND.
pub(super) const NOT_FOUND: i32 = 0x838A_0003_u32 as i32;

pub(super) const DLLS: [&str; 2] = ["gameinput.dll", "gameinputredist.dll"];

pub(super) const IID_V0: [u8; 16] = guid(
    0x11BE2A7E,
    0x4254,
    0x445A,
    [0x9C, 0x09, 0xFF, 0xC4, 0x0F, 0x00, 0x69, 0x18],
);
pub(super) const IID_LATER: [[u8; 16]; 3] = [
    guid(
        0x40FFB7E4,
        0x6150,
        0x407A,
        [0xB4, 0x39, 0x13, 0x2B, 0xAD, 0xC0, 0x8D, 0x2D],
    ),
    guid(
        0xBBAA66D2,
        0x837A,
        0x40F7,
        [0xA3, 0x03, 0x91, 0x7D, 0x50, 0x09, 0x55, 0xF4],
    ),
    guid(
        0x20EFC1C7,
        0x5D9A,
        0x43BA,
        [0xB2, 0x6F, 0xB8, 0x07, 0xFA, 0x48, 0x60, 0x9C],
    ),
];
/// `IGameInput` v4 (`include/v4/GameInput.h`).
pub(super) const IID_V4: [u8; 16] = guid(
    0xF2DAAE4C,
    0x4D21,
    0x4250,
    [0x89, 0x53, 0x4F, 0x79, 0x1E, 0x62, 0x79, 0xAB],
);
/// IGameInputReading and IGameInputDevice as GameInput.h (v0) describes them.
pub(super) const IID_READING_V0: [u8; 16] = guid(
    0x2156947A,
    0xE1FA,
    0x4DE0,
    [0xA3, 0x0B, 0xD8, 0x12, 0x93, 0x1D, 0xBD, 0x8D],
);
/// `IGameInputReading` v4 (`include/v4/GameInput.h`).
pub(super) const IID_READING_V4: [u8; 16] = guid(
    0x0DFAA2A2,
    0x688B,
    0x4A9C,
    [0xA3, 0xA9, 0x0F, 0xEB, 0x4F, 0x90, 0xEE, 0x12],
);
pub(super) const IID_DEVICE_V0: [u8; 16] = guid(
    0x31DD86FB,
    0x4C1B,
    0x408A,
    [0x86, 0x8F, 0x43, 0x9B, 0x3C, 0xD4, 0x71, 0x25],
);
/// `IGameInputDevice` v1 (`include/v1/GameInput.h`, exposes `GameInputDeviceInfo::pnpPath`).
pub(super) const IID_DEVICE_V1: [u8; 16] = guid(
    0xB169652A,
    0x4A32,
    0x40D7,
    [0x9F, 0xA9, 0x90, 0x59, 0x97, 0x95, 0x25, 0x16],
);
/// `IGameInputDevice` v4 (`include/v4/GameInput.h`, exposes `GetSupportedInput`/`GetPnpPath`/`SetRumbleState`).
pub(super) const IID_DEVICE_V4: [u8; 16] = guid(
    0x4420F01D,
    0x8918,
    0x49D4,
    [0xB3, 0x02, 0xDB, 0xEA, 0xD9, 0x86, 0x10, 0x5F],
);
pub(super) const IID_UNKNOWN: [u8; 16] = peerparty_base::com::IID_UNKNOWN.to_bytes();

/// Prefix of `GameInput::v1::GameInputDeviceInfo` through `pnpPath` (exact on x86 and x64).
#[repr(C)]
pub(super) struct DeviceInfoV1Prefix {
    pub(super) vendor_id: u16,
    pub(super) product_id: u16,
    pub(super) usage: [u16; 2],
    pub(super) device_id: [u8; 32],
    pub(super) device_root_id: [u8; 32],
    pub(super) device_family: i32,
    pub(super) supported_input: u32,
    pub(super) supported_rumble_motors: u32,
    pub(super) supported_system_buttons: u32,
    pub(super) display_name: *const std::ffi::c_char,
    pub(super) pnp_path: *const std::ffi::c_char,
}

/// `GameInputGamepadState` (28 bytes, identical across v0..v4).
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct GamepadState {
    pub(super) buttons: u32,
    pub(super) lt: f32,
    pub(super) rt: f32,
    pub(super) lx: f32,
    pub(super) ly: f32,
    pub(super) rx: f32,
    pub(super) ry: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Api {
    V0,
    V1To3,
    V4,
    Unknown,
}

pub(super) struct Found {
    pub(super) api: Api,
    pub(super) vt: *const usize,
}

/// Calls `IUnknown::QueryInterface` on `obj` for `iid`, returning the new interface pointer on success.
///
/// # Safety
/// `obj` must be a valid, live COM interface pointer whose vtable slot 0 is `IUnknown::QueryInterface`.
pub(super) unsafe fn query(obj: usize, iid: &[u8; 16]) -> Option<usize> {
    // SAFETY: Caller guarantees `obj` is a valid COM interface pointer with a readable vtable pointer.
    let vt = unsafe { *(obj as *const *const usize) };
    // SAFETY: `vt[0]` is `IUnknown::QueryInterface` on all COM interfaces.
    let qi: unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32 =
        unsafe { std::mem::transmute(*vt) };
    let mut out = 0usize;
    // SAFETY: `obj`, `iid`, and `&mut out` match the `QueryInterface` ABI contract.
    (unsafe { qi(obj, iid, &mut out) } >= 0 && out != 0).then_some(out)
}

/// Calls `IUnknown::AddRef` on `obj`.
///
/// # Safety
/// `obj` must be a valid, live COM interface pointer whose vtable slot 1 is `IUnknown::AddRef`.
pub(super) unsafe fn add_ref(obj: usize) {
    // SAFETY: Caller guarantees `obj` is a valid COM interface pointer; vtable slot 1 is `AddRef`.
    let f: unsafe extern "system" fn(usize) -> u32 = unsafe { std::mem::transmute(slot(obj, 1)) };
    // SAFETY: `obj` is a valid live COM interface pointer.
    unsafe { f(obj) };
}

/// An object's identity: its IUnknown (the same whichever interface it's asked through).
pub(super) fn identity(obj: usize) -> Option<usize> {
    // SAFETY: Caller passes a live GameInput COM object pointer.
    let u = unsafe { query(obj, &IID_UNKNOWN) }?;
    // SAFETY: `u` is a live `IUnknown` returned by `query`.
    unsafe { release(u) };
    Some(u)
}
