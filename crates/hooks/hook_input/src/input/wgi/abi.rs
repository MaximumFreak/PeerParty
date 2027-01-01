//! WinRT/COM ABI function types, structs, interface IIDs, raw vtable helpers,
//! and the `ITypedEventHandler` COM proxy for `Windows.Gaming.Input`.

use std::sync::atomic::{AtomicU32, Ordering};

use super::super::{guid, release, slot};

pub(super) type GamepadReading = unsafe extern "system" fn(usize, *mut u8) -> i32;
pub(super) type RawReading =
    unsafe extern "system" fn(usize, u32, *mut u8, u32, *mut i32, u32, *mut f64, *mut u64) -> i32;
pub(super) type PutVibration = unsafe extern "system" fn(usize, Vibration) -> i32;
pub(super) type RoGetFactory = unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32;
pub(super) type GetVectorView = unsafe extern "system" fn(usize, *mut usize) -> i32;
pub(super) type AddEventHandler = unsafe extern "system" fn(usize, usize, *mut i64) -> i32;
pub(super) type CreateString = unsafe extern "system" fn(*const u16, u32, *mut usize) -> i32;
pub(super) type DeleteString = unsafe extern "system" fn(usize) -> i32;
pub(super) type Factory = unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32;

/// `Windows.Gaming.Input.GamepadVibration`: left and right motors, the triggers'.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Vibration {
    pub(super) left: f64,
    pub(super) right: f64,
    pub(super) left_trigger: f64,
    pub(super) right_trigger: f64,
}

pub(super) const IID_GAMEPAD_STATICS: [u8; 16] = guid(
    0x8BBCE529,
    0xD49C,
    0x39E9,
    [0x95, 0x60, 0xE4, 0x7D, 0xDE, 0x96, 0xB7, 0xC8],
);
pub(super) const IID_RAW_STATICS: [u8; 16] = guid(
    0xEB8D0792,
    0xE95A,
    0x4B19,
    [0xAF, 0xC7, 0x0A, 0x59, 0xF8, 0xBF, 0x75, 0x9E],
);
pub(super) const IID_NAV_STATICS: [u8; 16] = guid(
    0x2F14930A,
    0xF6F8,
    0x4A48,
    [0x8D, 0x89, 0x94, 0x78, 0x6C, 0xCA, 0x0C, 0x2E],
);
pub(super) const IID_ARCADE_STATICS: [u8; 16] = guid(
    0x5C37B8C8,
    0x37B1,
    0x4AD8,
    [0x94, 0x58, 0x20, 0x0F, 0x1A, 0x30, 0x01, 0x8E],
);
pub(super) const IID_FLIGHT_STATICS: [u8; 16] = guid(
    0x5514924A,
    0xFECC,
    0x435E,
    [0x83, 0xDC, 0x5C, 0xEC, 0x8A, 0x18, 0xA5, 0x20],
);
pub(super) const IID_WHEEL_STATICS: [u8; 16] = guid(
    0x3AC12CD5,
    0x581B,
    0x4936,
    [0x9F, 0x94, 0x69, 0xF1, 0xE6, 0x51, 0x4C, 0x7D],
);
pub(super) const IID_IRAW_GAME_CONTROLLER2: [u8; 16] = guid(
    0x43C0C035,
    0xBB73,
    0x4756,
    [0xA7, 0x87, 0x3E, 0xD6, 0xBE, 0xA6, 0x17, 0xBD],
);
const IID_IUNKNOWN: [u8; 16] = guid(
    0x00000000,
    0x0000,
    0x0000,
    [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
);
const IID_IINSPECTABLE: [u8; 16] = guid(
    0xAF86E2E0,
    0xB12D,
    0x4C6A,
    [0x9C, 0x5A, 0xD7, 0xAA, 0x65, 0x10, 0x1E, 0x90],
);
const IID_IWEAK_REFERENCE_SOURCE: [u8; 16] = guid(
    0x00000038,
    0x0000,
    0x0000,
    [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
);
const IID_IAGILEOBJECT: [u8; 16] = guid(
    0x94EA2B94,
    0xE9CC,
    0x49E0,
    [0xC0, 0xFF, 0xEE, 0x64, 0xCA, 0x8F, 0x5B, 0x90],
);
pub(super) const IID_EVENT_HANDLER_GAMEPAD: [u8; 16] = guid(
    0x8A7639EE,
    0x624A,
    0x501A,
    [0xBB, 0x53, 0x56, 0x2D, 0x1E, 0xC1, 0x1B, 0x52],
);
pub(super) const IID_EVENT_HANDLER_RAW: [u8; 16] = guid(
    0x00621C22,
    0x42E8,
    0x529F,
    [0x92, 0x70, 0x83, 0x6B, 0x32, 0x93, 0x1D, 0x72],
);
pub(super) const IID_EVENT_HANDLER_NAV: [u8; 16] = guid(
    0x9EAEC424,
    0x75C1,
    0x5871,
    [0x8D, 0xA9, 0xCE, 0x59, 0x0C, 0x65, 0x30, 0x45],
);

/// Tiny COM proxy wrapping a WinRT `ITypedEventHandler<IInspectable*, T*>` passed to
/// `add_*Added`: hooks the controller class's vtable synchronously when WinRT fires
/// `Invoke(sender, item)`, BEFORE the game's own handler ever receives `item`.
#[repr(C)]
struct EventProxyVtbl {
    query_interface: unsafe extern "system" fn(*mut EventProxy, *const [u8; 16], *mut usize) -> i32,
    add_ref: unsafe extern "system" fn(*mut EventProxy) -> u32,
    release: unsafe extern "system" fn(*mut EventProxy) -> u32,
    invoke: unsafe extern "system" fn(*mut EventProxy, usize, usize) -> i32,
}

#[repr(C)]
struct EventProxy {
    vtbl: *const EventProxyVtbl,
    refs: AtomicU32,
    inner: usize,
    expected_iid: [u8; 16],
    on_item: fn(usize) -> usize,
}

static EVENT_PROXY_VTBL: EventProxyVtbl = EventProxyVtbl {
    query_interface: proxy_qi,
    add_ref: proxy_add_ref,
    release: proxy_release,
    invoke: proxy_invoke,
};

/// Calls `IUnknown::AddRef` on `obj` if non-zero.
///
/// # Safety
/// If non-zero, `obj` must be a valid, live COM interface pointer.
pub(super) unsafe fn add_ref_raw(obj: usize) {
    if obj != 0 {
        // SAFETY: Caller guarantees `obj` is a valid COM interface pointer; slot 1 is `AddRef`.
        let f: unsafe extern "system" fn(usize) -> u32 =
            unsafe { std::mem::transmute(slot(obj, 1)) };
        // SAFETY: `obj` is a valid live COM interface pointer.
        unsafe { f(obj) };
    }
}

/// Calls `IUnknown::QueryInterface` on `obj` for `iid`, returning `0` on failure or null `obj`.
///
/// # Safety
/// If non-zero, `obj` must be a valid, live COM interface pointer.
pub(super) unsafe fn query_interface_raw(obj: usize, iid: &[u8; 16]) -> usize {
    if obj == 0 {
        return 0;
    }
    // SAFETY: Caller guarantees `obj` is a valid COM interface pointer; slot 0 is `QueryInterface`.
    let qi: unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32 =
        unsafe { std::mem::transmute(slot(obj, 0)) };
    let mut out = 0usize;
    // SAFETY: `obj`, `iid`, and `&mut out` satisfy the `QueryInterface` ABI contract.
    if unsafe { qi(obj, iid, &mut out) } >= 0 {
        out
    } else {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn proxy_qi(this: *mut EventProxy, iid: *const [u8; 16], out: *mut usize) -> i32 {
        if out.is_null() {
            return -2147467261i32; // E_POINTER
        }
        // SAFETY: `out` is non-null and writable per `QueryInterface`.
        unsafe { *out = 0 };
        if this.is_null() || iid.is_null() {
            return -2147467262i32; // E_NOINTERFACE
        }
        // SAFETY: `iid` is non-null and points to a 16-byte GUID.
        let want = unsafe { *iid };
        // SAFETY: `this` is a live `EventProxy` COM pointer allocated by `wrap_event_handler`.
        let p = unsafe { &*this };
        // Only answer IIDs backed by our 4-slot vtable, and only claim `IAgileObject` when
        // the wrapped delegate is itself agile (so STA delegates keep apartment marshaling).
        let accept = want == IID_IUNKNOWN
            || want == p.expected_iid
            || (want == IID_IAGILEOBJECT && {
                // SAFETY: `p.inner` is a live AddRef'd COM delegate pointer.
                let probe = unsafe { query_interface_raw(p.inner, &IID_IAGILEOBJECT) };
                if probe != 0 {
                    // SAFETY: `probe` is a live COM pointer returned by `query_interface_raw`.
                    unsafe { release(probe) };
                    true
                } else {
                    false
                }
            });
        if accept {
            // SAFETY: `this` is a live `EventProxy` pointer.
            unsafe { proxy_add_ref(this) };
            // SAFETY: `out` is non-null and writable.
            unsafe { *out = this as usize };
            0
        } else {
            -2147467262i32 // E_NOINTERFACE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn proxy_add_ref(this: *mut EventProxy) -> u32 {
        if this.is_null() {
            return 0;
        }
        // SAFETY: `this` is a live `EventProxy` allocated by `wrap_event_handler`.
        unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn proxy_release(this: *mut EventProxy) -> u32 {
        if this.is_null() {
            return 0;
        }
        // SAFETY: `this` is a live `EventProxy` allocated by `wrap_event_handler`.
        let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) };
        if prev == 1 {
            // SAFETY: Reference count hit zero; `this` was allocated via `Box::into_raw`.
            let boxed = unsafe { Box::from_raw(this) };
            // SAFETY: `boxed.inner` is a live AddRef'd COM delegate owned by `EventProxy`.
            unsafe { release(boxed.inner) };
            0
        } else {
            prev - 1
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn proxy_invoke(this: *mut EventProxy, sender: usize, item: usize) -> i32 {
        if this.is_null() {
            return -2147467259i32; // E_FAIL
        }
        // SAFETY: `this` is a live `EventProxy` pointer held by the caller during `Invoke`.
        let p = unsafe { &*this };
        if item != 0 {
            (p.on_item)(item);
        }
        if p.inner == 0 {
            return 0;
        }
        // SAFETY: `p.inner` is a live `ITypedEventHandler` delegate; slot 3 is `Invoke`.
        let f: unsafe extern "system" fn(usize, usize, usize) -> i32 =
            unsafe { std::mem::transmute(slot(p.inner, 3)) };
        // SAFETY: Forwards `Invoke(sender, item)` to the wrapped delegate.
        unsafe { f(p.inner, sender, item) }
    }
}

pub(super) fn wrap_event_handler(
    inner: usize,
    expected_iid: [u8; 16],
    on_item: fn(usize) -> usize,
) -> usize {
    if inner == 0 {
        return 0;
    }
    // SAFETY: `inner` is a live WinRT event handler delegate being retained by `EventProxy`.
    unsafe { add_ref_raw(inner) };
    Box::into_raw(Box::new(EventProxy {
        vtbl: &EVENT_PROXY_VTBL,
        refs: AtomicU32::new(1),
        inner,
        expected_iid,
        on_item,
    })) as usize
}

/// Queries `IWeakReferenceSource::GetWeakReference` on a WinRT COM object (`0` if unsupported).
///
/// # Safety
/// If non-zero, `obj` must be a valid, live WinRT COM object pointer.
pub(super) unsafe fn get_weak_ref(obj: usize) -> usize {
    // SAFETY: Caller guarantees `obj` is a valid WinRT COM object pointer.
    let src = unsafe { query_interface_raw(obj, &IID_IWEAK_REFERENCE_SOURCE) };
    if src == 0 {
        return 0;
    }
    // SAFETY: `src` is a live `IWeakReferenceSource`; slot 3 is `GetWeakReference`.
    let get_weak: unsafe extern "system" fn(usize, *mut usize) -> i32 =
        unsafe { std::mem::transmute(slot(src, 3)) };
    let mut weak = 0usize;
    // SAFETY: `src` is live and `&mut weak` is a valid writable out-pointer.
    let ok = unsafe { get_weak(src, &mut weak) } >= 0;
    // SAFETY: `src` is a live `IWeakReferenceSource` returned by `query_interface_raw`.
    unsafe { release(src) };
    if ok { weak } else { 0 }
}

/// Returns `true` iff the WinRT object referenced by `IWeakReference` `weak` is still alive.
///
/// # Safety
/// If non-zero, `weak` must be a valid, live `IWeakReference` COM pointer.
pub(super) unsafe fn weak_ref_alive(weak: usize) -> bool {
    if weak == 0 {
        return false;
    }
    // SAFETY: Caller guarantees `weak` is a live `IWeakReference`; slot 3 is `Resolve`.
    let resolve: unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32 =
        unsafe { std::mem::transmute(slot(weak, 3)) };
    let mut resolved = 0usize;
    // SAFETY: `weak` is live and `&IID_IINSPECTABLE` / `&mut resolved` satisfy `Resolve`.
    let hr = unsafe { resolve(weak, &IID_IINSPECTABLE, &mut resolved) };
    if hr >= 0 && resolved != 0 {
        // SAFETY: `resolved` is a live COM pointer returned by `IWeakReference::Resolve`.
        unsafe { release(resolved) };
        true
    } else {
        false
    }
}

/// Returns the first item of an `IVectorView<T>` (`view`), or `None` if empty or invalid.
///
/// # Safety
/// If non-zero, `view` must be a valid, live `IVectorView<T>` COM pointer.
pub(super) unsafe fn first_in_view(view: usize) -> Option<usize> {
    if view == 0 {
        return None;
    }
    // SAFETY: Caller guarantees `view` is a live `IVectorView`; slot 7 is `get_Size`.
    let size: unsafe extern "system" fn(usize, *mut u32) -> i32 =
        unsafe { std::mem::transmute(slot(view, 7)) };
    // SAFETY: Caller guarantees `view` is a live `IVectorView`; slot 6 is `GetAt`.
    let at: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
        unsafe { std::mem::transmute(slot(view, 6)) };
    let mut n = 0u32;
    let mut item = 0usize;
    // SAFETY: `view` is live, `&mut n` / `&mut item` are valid out-pointers, and `n > 0` guards `GetAt(0)`.
    let found = unsafe { size(view, &mut n) } >= 0
        && n > 0
        && unsafe { at(view, 0, &mut item) } >= 0
        && item != 0;
    found.then_some(item)
}

/// Calls vector-view getter slot `getter` on `statics` and returns the first element, if any.
///
/// # Safety
/// If non-zero, `statics` must be a valid, live WinRT statics COM pointer whose vtable slot
/// `getter` returns an `IVectorView<T>*`.
pub(super) unsafe fn first_of(statics: usize, getter: usize) -> Option<usize> {
    if statics == 0 {
        return None;
    }
    // SAFETY: Caller guarantees `statics` is live and `getter` is a valid `IVectorView` getter slot.
    let get: unsafe extern "system" fn(usize, *mut usize) -> i32 =
        unsafe { std::mem::transmute(slot(statics, getter)) };
    let mut view = 0usize;
    // SAFETY: `statics` is live and `&mut view` is a valid writable out-pointer.
    if unsafe { get(statics, &mut view) } < 0 || view == 0 {
        return None;
    }
    // SAFETY: `view` was returned by the getter with a live reference.
    let item = unsafe { first_in_view(view) };
    // SAFETY: `view` is a live `IVectorView` returned by the getter.
    unsafe { release(view) };
    item
}
