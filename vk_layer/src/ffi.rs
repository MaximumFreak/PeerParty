//! Panic boundaries for C FFI entry points exported by the Vulkan/OpenGL capture layer.
//!
//! Rust edition 2024 treats `extern "C"` as `nounwind`: any uncaught panic reaching the
//! boundary aborts the game process via `panic_cannot_unwind`. Wrapping entry points with
//! [`ffi_fn!`] structurally enforces `catch_unwind` with a safe fallback return value.

use std::panic::{AssertUnwindSafe, catch_unwind};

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
macro_rules! ffi_fn {
    (on_panic = $fallback:expr; $(#[$m:meta])* $vis:vis unsafe extern $abi:tt fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $(#[$m])*
        $vis unsafe extern $abi fn $name($($a: $t),*) $(-> $r)? {
            #[inline(always)]
            unsafe fn inner($($a: $t),*) $(-> $r)? $body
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
        assert_eq!(unsafe { guarded_default(21) }, 42);
        assert_eq!(unsafe { guarded_default(-1) }, 0);
        assert_eq!(unsafe { guarded_custom(21) }, 22);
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
}
