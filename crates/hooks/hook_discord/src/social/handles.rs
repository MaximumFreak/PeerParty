//! Opaque handle FFI implementations (`Init`, `Drop`, `Clone`, getters, setters)
//! for all Discord Social SDK value/handle structs in `cdiscord.h`.

use std::any::TypeId;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::LazyLock;

use peerparty_core::sync::traced::Mutex;

// ---- Generic boxing helpers ----

static LIVE_OPAQUES: LazyLock<Mutex<HashMap<usize, TypeId>>> =
    LazyLock::new(|| Mutex::new("discord.social.opaques", HashMap::new()));

#[inline]
pub fn box_opaque<T: 'static>(val: T) -> *mut c_void {
    let ptr: *mut c_void = Box::into_raw(Box::new(val)).cast();
    LIVE_OPAQUES.lock().insert(ptr as usize, TypeId::of::<T>());
    ptr
}

#[cfg(test)]
pub(crate) fn is_opaque_live(ptr: *mut c_void) -> bool {
    LIVE_OPAQUES.lock().contains_key(&(ptr as usize))
}

/// Drops the boxed value stored in `slot` if it was allocated by [`box_opaque`]
/// with type `T`, then clears `slot` to null.
///
/// # Safety
///
/// If `slot` is non-null, it must be valid for reads and writes and properly
/// aligned for `*mut c_void`. The pointer stored in `*slot`, if previously
/// registered in `LIVE_OPAQUES` as `T`, must still be uniquely owned and not
/// aliased elsewhere when dropped.
#[inline]
pub unsafe fn drop_opaque<T: 'static>(slot: *mut *mut c_void) {
    if slot.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `slot` is valid for reads and aligned when non-null.
    let ptr = unsafe { *slot };
    if ptr.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `slot` is valid for writes when non-null.
    unsafe { *slot = std::ptr::null_mut() };
    let matched = {
        let mut live = LIVE_OPAQUES.lock();
        if live.get(&(ptr as usize)) == Some(&TypeId::of::<T>()) {
            live.remove(&(ptr as usize));
            true
        } else {
            false
        }
    };
    if matched {
        // SAFETY: `ptr` was allocated via `Box::into_raw(Box::new(val))` for `T`
        // and removed from `LIVE_OPAQUES` so it is dropped at most once.
        drop(unsafe { Box::from_raw(ptr.cast::<T>()) });
    }
}

/// Borrows the opaque value pointed to by `ptr` as `&T`.
///
/// # Safety
///
/// If `ptr` is non-null, it must point to a valid, initialized value of type `T`
/// that remains alive and unmutated for lifetime `'a`.
#[inline]
pub unsafe fn ref_opaque<'a, T>(ptr: *mut c_void) -> Option<&'a T> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees non-null `ptr` points to a valid `T` for `'a`.
        Some(unsafe { &*ptr.cast::<T>() })
    }
}

/// Mutably borrows the opaque value pointed to by `ptr` as `&mut T`.
///
/// # Safety
///
/// If `ptr` is non-null, it must point to a valid, initialized value of type `T`
/// with exclusive access for lifetime `'a`.
#[inline]
pub unsafe fn mut_opaque<'a, T>(ptr: *mut c_void) -> Option<&'a mut T> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees non-null `ptr` points to an exclusively accessible `T` for `'a`.
        Some(unsafe { &mut *ptr.cast::<T>() })
    }
}

/// Boxes `val` and stores its opaque pointer in `out` via `set`.
///
/// # Safety
///
/// If `out` is non-null, it must be valid for reads and writes, properly
/// aligned for `H`, and exclusively accessible for the duration of the call.
pub unsafe fn write_handle<H, T: 'static>(out: *mut H, val: T, set: fn(&mut H, *mut c_void)) {
    if !out.is_null() {
        // SAFETY: Caller guarantees non-null `out` is valid and exclusively accessible.
        set(unsafe { &mut *out }, box_opaque(val));
    }
}

macro_rules! impl_opaque_ref {
    ($fn:ident, $c_ty:ty, $data:ty) => {
        fn $fn<'a>(h: *mut $c_ty) -> Option<&'a $data> {
            if h.is_null() {
                None
            } else {
                // SAFETY: Internal helper called with SDK-owned handle pointers validated non-null.
                unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) }
            }
        }
    };
    ($fn:ident, $c_ty:ty, $data:ty, [$idx:expr]) => {
        fn $fn<'a>(h: *mut $c_ty) -> Option<&'a $data> {
            if h.is_null() {
                None
            } else {
                // SAFETY: Internal helper called with SDK-owned handle pointers validated non-null.
                unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque[$idx]) }
            }
        }
    };
}

macro_rules! impl_lifecycle {
    ($c_ty:ty, $data:ty, init = $init:ident, drop = $drop:ident, clone = $clone:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $init(h: *mut $c_ty) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a writable handle slot.
                    unsafe { (*h).opaque = crate::social::handles::box_opaque(<$data>::default()) };
                }
            }
        }
        impl_lifecycle!($c_ty, $data, drop = $drop, clone = $clone);
    };
    ($c_ty:ty, $data:ty, drop = $drop:ident, clone = $clone:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $drop(h: *mut $c_ty) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle slot owning `$data` or null.
                    unsafe { crate::social::handles::drop_opaque::<$data>(&mut (*h).opaque) };
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $clone(dst: *mut $c_ty, src: *const $c_ty) {
                if dst.is_null() {
                    return;
                }
                let cloned = if src.is_null() {
                    std::ptr::null_mut()
                } else {
                    // SAFETY: Caller guarantees non-null `src` points to a valid handle containing `$data` or null.
                    if let Some(v) = unsafe { crate::social::handles::ref_opaque::<$data>((*src).opaque) } {
                        crate::social::handles::box_opaque(v.clone())
                    } else {
                        std::ptr::null_mut()
                    }
                };
                // SAFETY: Caller guarantees non-null `dst` points to a writable handle slot.
                unsafe { (*dst).opaque = cloned };
            }
        }
    };
}

macro_rules! impl_copy_prop {
    ($c_ty:ty, $data:ty, $field:ident, $val_ty:ty, set = $set:ident, get = $get:ident, default = $def:expr) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: $val_ty) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::mut_opaque::<$data>((*h).opaque) } {
                        d.$field = value;
                    }
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty) -> $val_ty {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) } {
                        return d.$field;
                    }
                }
                $def
            }
        }
    };
}

macro_rules! impl_str_prop {
    ($c_ty:ty, $data:ty, $field:ident, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: crate::social::abi::Discord_String) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::mut_opaque::<$data>((*h).opaque) } {
                        d.$field = crate::social::abi::read_string(value);
                    }
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut crate::social::abi::Discord_String) {
                let text = if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) }
                        .map_or("", |d| d.$field.as_str())
                } else {
                    ""
                };
                // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
                unsafe { crate::social::abi::write_string_out(out, text) };
            }
        }
    };
}

macro_rules! impl_opt_str_prop {
    ($c_ty:ty, $data:ty, $field:ident, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: *const crate::social::abi::Discord_String) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::mut_opaque::<$data>((*h).opaque) } {
                        // SAFETY: Caller guarantees non-null `value` points to a valid `Discord_String`.
                        d.$field = unsafe { crate::social::abi::read_opt_string(value) };
                    }
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut crate::social::abi::Discord_String) -> bool {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) } {
                        // SAFETY: Caller guarantees non-null `out` is a writable `Discord_String` slot.
                        return unsafe { crate::social::abi::write_opt_string_out(out, d.$field.as_deref()) };
                    }
                }
                false
            }
        }
    };
}

macro_rules! impl_opt_copy_prop {
    ($c_ty:ty, $data:ty, $field:ident, $val_ty:ty, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: *const $val_ty) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::mut_opaque::<$data>((*h).opaque) } {
                        d.$field = if value.is_null() {
                            None
                        } else {
                            // SAFETY: Caller guarantees non-null `value` points to a valid `$val_ty`.
                            Some(unsafe { *value })
                        };
                    }
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut $val_ty) -> bool {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) }
                        && let Some(v) = d.$field
                    {
                        if !out.is_null() {
                            // SAFETY: Caller guarantees non-null `out` is valid for writes.
                            unsafe { *out = v };
                        }
                        return true;
                    }
                }
                false
            }
        }
    };
}

macro_rules! impl_opt_handle_prop {
    ($c_ty:ty, $data:ty, $field:ident, $sub_c:ty, $sub_data:ty, set = $set:ident, get = $get:ident) => {
        ffi_fn! {
            pub unsafe extern "C" fn $set(h: *mut $c_ty, value: *const $sub_c) {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::mut_opaque::<$data>((*h).opaque) } {
                        d.$field = if value.is_null() {
                            None
                        } else {
                            // SAFETY: Caller guarantees non-null `value` points to a valid `$sub_c` handle.
                            unsafe { crate::social::handles::ref_opaque::<$sub_data>((*value).opaque) }.cloned()
                        };
                    }
                }
            }
        }
        ffi_fn! {
            pub unsafe extern "C" fn $get(h: *mut $c_ty, out: *mut $sub_c) -> bool {
                if !h.is_null() {
                    // SAFETY: Caller guarantees non-null `h` points to a valid handle containing `$data` or null.
                    if let Some(d) = unsafe { crate::social::handles::ref_opaque::<$data>((*h).opaque) }
                        && let Some(v) = &d.$field
                    {
                        if !out.is_null() {
                            // SAFETY: Caller guarantees non-null `out` is a writable `$sub_c` handle slot.
                            unsafe { (*out).opaque = crate::social::handles::box_opaque(v.clone()) };
                        }
                        return true;
                    }
                }
                false
            }
        }
    };
}

mod activity;
mod auth_voice;
mod call;
mod channels_users;
mod lobby_msg;

pub use activity::*;
pub use auth_voice::*;
pub use call::*;
pub use channels_users::*;
pub use lobby_msg::*;
