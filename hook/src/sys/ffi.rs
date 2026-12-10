//! Panic boundaries for FFI entry points invoked by game threads.
//!
//! Rust edition 2024 treats `extern "C"`, `extern "system"`, and `extern "thiscall"` as
//! `nounwind`: any uncaught panic reaching the boundary aborts the game process via
//! `panic_cannot_unwind`. Wrapping entry points with [`catch_ffi`] keeps `log::install_panic_hook`
//! logging the panic while returning a safe fallback value to the caller.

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catch_ffi_returns_value_or_fallback_on_panic() {
        assert_eq!(catch_ffi(-1i32, || 42), 42);
        assert_eq!(catch_ffi(-1i32, || panic!("simulated hook panic")), -1);
    }

    #[test]
    fn ffi_default_covers_primitives_and_raw_pointers() {
        assert_eq!(<() as FfiDefault>::ffi_default(), ());
        assert!(!<bool as FfiDefault>::ffi_default());
        assert_eq!(<u32 as FfiDefault>::ffi_default(), 0);
        assert_eq!(<i64 as FfiDefault>::ffi_default(), 0);
        assert_eq!(<f32 as FfiDefault>::ffi_default(), 0.0);
        assert!(<*const std::ffi::c_char as FfiDefault>::ffi_default().is_null());
        assert!(<*mut u8 as FfiDefault>::ffi_default().is_null());
        assert!(<Option<u32> as FfiDefault>::ffi_default().is_none());
    }
}
