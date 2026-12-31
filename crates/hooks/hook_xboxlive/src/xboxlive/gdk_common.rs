//! Shared GDK `xgameruntime.dll` COM/detour primitives used by `ui`, `gdk_net`, and `gdk_user`.

use std::sync::OnceLock;

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::win::module_of;

pub(super) type QueryApi =
    unsafe extern "system" fn(*const [u8; 16], *const [u8; 16], *mut usize) -> i32;
pub(super) type AsyncWork = unsafe extern "system" fn(usize) -> i32;

pub(super) const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> [u8; 16] {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6],
        d[7],
    ]
}

/// XThreadingImpl's class and interface share one GUID.
const THREADING: [u8; 16] = guid(
    0x073b7dcb,
    0x1fcf,
    0x4030,
    [0x94, 0xbe, 0xe3, 0xc9, 0xeb, 0x62, 0x34, 0x28],
);

pub(super) const SLOT_RUN: usize = 6;
pub(super) const E_FAIL: i32 = 0x8000_4005_u32 as i32;

pub(super) static QUERY: DetourSlot<QueryApi> = DetourSlot::new();
static MODULE_BASE: OnceLock<usize> = OnceLock::new();

pub(super) fn set_module(base: usize) {
    let _ = MODULE_BASE.set(base);
}

pub(super) fn arm<T>(slot: &DetourSlot<T>, target: T, detour: T, label: &str) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    slot.try_arm(target, detour, "xgameui", label, true) == crate::sys::detour::Armed::Hooked
}

/// # Safety
///
/// `obj` must be a valid pointer to a COM-style interface pointer whose vtable has at
/// least `i + 1` entries.
unsafe fn slot(obj: usize, i: usize) -> usize {
    // SAFETY: Per this function's contract, `obj` is a non-null, aligned pointer to a live
    // COM-style object whose first word is a readable vtable pointer (or null).
    let vtbl = unsafe { *(obj as *const *const usize) };
    if vtbl.is_null() {
        return 0;
    }
    // SAFETY: `vtbl` was checked non-null above, and per contract it points to an aligned,
    // readable function-pointer table containing at least `i + 1` initialized entries.
    unsafe { *vtbl.add(i) }
}

/// The method at `i`, if it's xgameruntime's (a sanity check on the slot numbers).
///
/// # Safety
///
/// `obj` must be a valid pointer to a COM-style interface pointer whose vtable has at
/// least `i + 1` entries.
pub(super) unsafe fn method(obj: usize, i: usize) -> Option<usize> {
    // SAFETY: Forwarded precondition: `obj` is a valid aligned pointer to a COM-style
    // interface object whose readable vtable contains at least `i + 1` entries.
    let f = unsafe { slot(obj, i) };
    (f != 0
        && MODULE_BASE
            .get()
            .copied()
            .is_some_and(|m| m != 0 && module_of(f) == m))
    .then_some(f)
}

/// Calls method `i` of the runtime's threading object.
///
/// # Safety
///
/// Must be called after `QUERY` is armed; `f` receives a valid `IXThreadingImpl` pointer
/// that is released before returning.
pub(super) unsafe fn threading<R>(f: impl FnOnce(usize) -> R) -> Option<R> {
    let mut obj = 0usize;
    // SAFETY: `THREADING` GUID pointers and `&mut obj` are valid for `QueryApiImpl`.
    let hr = unsafe { QUERY.get()?.call(&THREADING, &THREADING, &mut obj) };
    if hr < 0 || obj == 0 {
        log!("xgameui: no XThreadingImpl ({hr:#x})");
        return None;
    }
    struct ReleaseGuard(usize);
    impl Drop for ReleaseGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid COM interface returned by `QueryApiImpl` with `Release` at slot 2.
            if let Some(rel) = unsafe { method(self.0, 2) } {
                // SAFETY: `method` verified slot 2 lies in `xgameruntime.dll` and matches `IUnknown::Release`.
                let release: unsafe extern "system" fn(usize) -> u32 =
                    unsafe { std::mem::transmute(rel) };
                // SAFETY: Releases the reference acquired from `QueryApiImpl` above.
                unsafe { release(self.0) };
            }
        }
    }
    let _guard = ReleaseGuard(obj);
    Some(f(obj))
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn done(_async: usize) -> i32 {
        0
    }
}
