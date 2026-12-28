//! Panic boundaries for C FFI entry points exported by the Vulkan/OpenGL capture layer.
//!
//! Rust edition 2024 treats `extern "C"` as `nounwind`: any uncaught panic reaching the
//! boundary aborts the game process via `panic_cannot_unwind`. Wrapping entry points with
//! [`ffi_fn!`] structurally enforces `catch_unwind` with a safe fallback return value.
//!
//! Intentionally decoupled from `peerparty_hook_rt::sys::ffi`: `peerparty_vk_layer` is a
//! standalone graphics capture `cdylib` that depends only on `peerparty_protocol`,
//! `peerparty_vk_proto`, and (on Unix) `libc`, avoiding any dependency on the Windows/BaaS
//! hook runtime (`peerparty_hook_rt` and `peerparty_core`).

use std::ffi::{CStr, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Maximum byte length (including terminating NUL) scanned when reading Vulkan/GL
/// symbol or extension names from raw C pointers.
pub(crate) const MAX_CSTR_NAME_BYTES: usize = 256;

/// Reads a NUL-terminated C string from `ptr`, scanning at most `max_bytes` bytes (including
/// the terminating NUL). Returns `None` if `ptr` is null, `max_bytes == 0`, `max_bytes`
/// exceeds `isize::MAX`, or no NUL byte is found within `max_bytes`.
///
/// # Safety
/// `ptr`, when non-null, must be readable up to and including the first NUL byte or
/// `max_bytes` bytes (whichever comes first) for lifetime `'a`.
pub(crate) unsafe fn bounded_cstr<'a>(ptr: *const c_char, max_bytes: usize) -> Option<&'a CStr> {
    if ptr.is_null() || max_bytes == 0 || max_bytes > isize::MAX as usize {
        return None;
    }
    let p = ptr.cast::<u8>();
    let limit = (usize::MAX - (p as usize)).min(max_bytes);
    for i in 0..limit {
        // SAFETY: Caller guarantees `ptr` is readable through the first NUL or `max_bytes`, and `i < limit <= max_bytes`.
        if unsafe { p.add(i).read() } == 0 {
            // SAFETY: Bytes `0..=i` were just read without hitting unmapped memory and end in NUL.
            let bytes = unsafe { std::slice::from_raw_parts(p, i + 1) };
            return CStr::from_bytes_with_nul(bytes).ok();
        }
    }
    None
}

/// Fallback values returned across an FFI boundary if a Rust panic is caught.
pub(crate) trait FfiDefault {
    fn ffi_default() -> Self;
}

impl FfiDefault for () {
    #[inline]
    fn ffi_default() -> Self {}
}

impl FfiDefault for bool {
    #[inline]
    fn ffi_default() -> Self {
        false
    }
}

macro_rules! impl_ffi_default_zero {
    ($($t:ty => $v:expr),* $(,)?) => {
        $(
            impl FfiDefault for $t {
                #[inline]
                fn ffi_default() -> Self {
                    $v
                }
            }
        )*
    };
}

impl_ffi_default_zero!(
    u8 => 0,
    i8 => 0,
    u16 => 0,
    i16 => 0,
    u32 => 0,
    i32 => 0,
    u64 => 0,
    i64 => 0,
    usize => 0,
    isize => 0,
    f32 => 0.0,
    f64 => 0.0,
);

impl<T> FfiDefault for *const T {
    #[inline]
    fn ffi_default() -> Self {
        std::ptr::null()
    }
}

impl<T> FfiDefault for *mut T {
    #[inline]
    fn ffi_default() -> Self {
        std::ptr::null_mut()
    }
}

impl<T> FfiDefault for Option<T> {
    #[inline]
    fn ffi_default() -> Self {
        None
    }
}

/// Runs `f` inside `catch_unwind`, returning `fallback` if `f` panics so the unwind
/// never crosses an `extern` boundary and aborts the game process.
#[inline]
pub(crate) fn catch_ffi<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// Defines an FFI entry point wrapped in [`catch_ffi`], returning either an explicit
/// `on_panic = <expr>;` fallback or [`FfiDefault::ffi_default()`] if the body panics so an
/// unwind never crosses an `extern` boundary.
#[cfg_attr(
    all(not(target_os = "linux"), not(test)),
    expect(unused_macros, reason = "used only on Linux targets and tests")
)]
macro_rules! ffi_fn {
    (on_panic = $fallback:expr; $(#[$m:meta])* $vis:vis unsafe extern $abi:tt fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $(#[$m])*
        $vis unsafe extern $abi fn $name($($a: $t),*) $(-> $r)? {
            #[inline(always)]
            unsafe fn inner($($a: $t),*) $(-> $r)? $body
            // SAFETY: Caller satisfies the safety contract documented on the outer extern entry point.
            $crate::ffi::catch_ffi($fallback, || unsafe { inner($($a),*) })
        }
    };
    (on_panic = $fallback:expr; $(#[$m:meta])* $vis:vis extern $abi:tt fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $(#[$m])*
        $vis extern $abi fn $name($($a: $t),*) $(-> $r)? {
            #[inline(always)]
            fn inner($($a: $t),*) $(-> $r)? $body
            $crate::ffi::catch_ffi($fallback, || inner($($a),*))
        }
    };
    ($(#[$m:meta])* $vis:vis unsafe extern $abi:tt fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $(#[$m])*
        $vis unsafe extern $abi fn $name($($a: $t),*) $(-> $r)? {
            #[inline(always)]
            unsafe fn inner($($a: $t),*) $(-> $r)? $body
            // SAFETY: Caller satisfies the safety contract documented on the outer extern entry point.
            $crate::ffi::catch_ffi($crate::ffi::FfiDefault::ffi_default(), || unsafe { inner($($a),*) })
        }
    };
    ($(#[$m:meta])* $vis:vis extern $abi:tt fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $(#[$m])*
        $vis extern $abi fn $name($($a: $t),*) $(-> $r)? {
            #[inline(always)]
            fn inner($($a: $t),*) $(-> $r)? $body
            $crate::ffi::catch_ffi($crate::ffi::FfiDefault::ffi_default(), || inner($($a),*))
        }
    };
}
pub(crate) use ffi_fn;

#[cfg(test)]
mod tests {
    use super::*;

    ffi_fn! {
        unsafe extern "C" fn guarded_default(x: i32) -> i32 {
            if x < 0 {
                panic!("simulated ffi_fn panic");
            }
            x * 2
        }
    }

    ffi_fn! {
        on_panic = -3;
        unsafe extern "C" fn guarded_custom(x: i32) -> i32 {
            if x < 0 {
                panic!("simulated custom ffi_fn panic");
            }
            x + 1
        }
    }

    #[test]
    fn catch_ffi_returns_value_or_fallback_on_panic() {
        assert_eq!(catch_ffi(-1i32, || 42), 42);
        assert_eq!(catch_ffi(-1i32, || panic!("simulated layer panic")), -1);
    }

    #[test]
    fn ffi_fn_catches_panics_and_returns_fallback() {
        // SAFETY: `guarded_default` and `guarded_custom` have no raw-pointer preconditions.
        assert_eq!(unsafe { guarded_default(21) }, 42);
        // SAFETY: Tests panic-catching fallback with negative input.
        assert_eq!(unsafe { guarded_default(-1) }, 0);
        // SAFETY: No pointer preconditions.
        assert_eq!(unsafe { guarded_custom(21) }, 22);
        // SAFETY: Tests custom panic-catching fallback with negative input.
        assert_eq!(unsafe { guarded_custom(-1) }, -3);
    }

    #[test]
    fn ffi_default_covers_primitives_and_raw_pointers() {
        let (): () = FfiDefault::ffi_default();
        assert!(!<bool as FfiDefault>::ffi_default());
        assert_eq!(<u32 as FfiDefault>::ffi_default(), 0);
        assert_eq!(<i64 as FfiDefault>::ffi_default(), 0);
        assert_eq!(<f32 as FfiDefault>::ffi_default(), 0.0);
        assert!(<*const std::ffi::c_char as FfiDefault>::ffi_default().is_null());
        assert!(<*mut u8 as FfiDefault>::ffi_default().is_null());
        assert!(<Option<u32> as FfiDefault>::ffi_default().is_none());
    }

    #[test]
    fn bounded_cstr_checks_null_and_bounds() {
        // SAFETY: Null pointer is explicitly handled by `bounded_cstr`.
        assert_eq!(unsafe { bounded_cstr(std::ptr::null(), 16) }, None);
        let s = b"hello\0";
        let p = s.as_ptr().cast::<c_char>();
        // SAFETY: `s` is valid for 6 bytes and `bounded_cstr` rejects `max_bytes == 0`.
        assert_eq!(unsafe { bounded_cstr(p, 0) }, None);
        // SAFETY: `s` is valid for 6 bytes; scanning 5 bytes hits no NUL and returns `None`.
        assert_eq!(unsafe { bounded_cstr(p, 5) }, None);
        // SAFETY: `bounded_cstr` rejects `max_bytes > isize::MAX` before dereferencing.
        assert_eq!(unsafe { bounded_cstr(p, (isize::MAX as usize) + 1) }, None);
        assert_eq!(
            // SAFETY: `s` is valid for 6 bytes and NUL-terminated at index 5.
            unsafe { bounded_cstr(p, 6) }.and_then(|c| c.to_str().ok()),
            Some("hello")
        );
        let empty = b"\0";
        assert_eq!(
            // SAFETY: `empty` is valid for 1 byte and NUL-terminated at index 0.
            unsafe { bounded_cstr(empty.as_ptr().cast::<c_char>(), 1) }
                .and_then(|c| c.to_str().ok()),
            Some("")
        );
    }
}
