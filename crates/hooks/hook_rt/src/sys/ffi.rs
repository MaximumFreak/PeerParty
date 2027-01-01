//! Panic boundaries and audited slice/pointer helpers for FFI entry points invoked by game threads.
//!
//! Rust edition 2024 treats `extern "C"`, `extern "system"`, and `extern "thiscall"` as
//! `nounwind`: any uncaught panic reaching the boundary aborts the game process via
//! `panic_cannot_unwind`. Wrapping entry points with [`catch_ffi`] keeps `log::install_panic_hook`
//! logging the panic while returning a safe fallback value to the caller.

use std::ffi::{CStr, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Fallback values returned across an FFI boundary if a Rust panic is caught.
pub trait FfiDefault {
    /// Returns the safe fallback value for this FFI return type.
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
pub fn catch_ffi<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// Defines an FFI entry point wrapped in [`catch_ffi`], returning [`FfiDefault::ffi_default()`]
/// (or an explicit `= fallback;` value) if the body panics so an unwind never crosses an
/// `extern` boundary.
#[macro_export]
macro_rules! ffi_fn {
    (@arm $(#[$m:meta])* $vis:vis [$($unsf:tt)?] extern $abi:tt fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? = $fallback:expr; $body:block) => {
        $(#[$m])*
        #[allow(
            clippy::allow_attributes,
            clippy::too_many_arguments,
            reason = "FFI detour signature must match the hooked C/COM ABI"
        )]
        $vis $($unsf)? extern $abi fn $name($($a: $t),*) $(-> $r)? {
            #[inline(always)]
            $($unsf)? fn inner($($a: $t),*) $(-> $r)? $body
            $crate::sys::ffi::catch_ffi($fallback, || {
                // SAFETY: When `unsafe`, outer `unsafe extern` entry point transfers the caller's ABI invariants to `inner`.
                $($unsf)? { inner($($a),*) }
            })
        }
    };
    ($(#[$m:meta])* $vis:vis unsafe extern $abi:tt fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? = $fallback:expr; $body:block) => {
        $crate::ffi_fn!(@arm $(#[$m])* $vis [unsafe] extern $abi fn $name($($a: $t),*) $(-> $r)? = $fallback; $body);
    };
    ($(#[$m:meta])* $vis:vis unsafe extern $abi:tt fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $crate::ffi_fn!(@arm $(#[$m])* $vis [unsafe] extern $abi fn $name($($a: $t),*) $(-> $r)? = $crate::sys::ffi::FfiDefault::ffi_default(); $body);
    };
    ($(#[$m:meta])* $vis:vis extern $abi:tt fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? = $fallback:expr; $body:block) => {
        $crate::ffi_fn!(@arm $(#[$m])* $vis [] extern $abi fn $name($($a: $t),*) $(-> $r)? = $fallback; $body);
    };
    ($(#[$m:meta])* $vis:vis extern $abi:tt fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $crate::ffi_fn!(@arm $(#[$m])* $vis [] extern $abi fn $name($($a: $t),*) $(-> $r)? = $crate::sys::ffi::FfiDefault::ffi_default(); $body);
    };
}
pub use crate::ffi_fn;

/// Checks that `len` elements of `T` starting at `ptr` fit within `max_len`, do not exceed
/// `isize::MAX` bytes, and do not wrap the address space.
#[inline]
fn check_span<T>(ptr_addr: usize, len: usize, max_len: usize) -> bool {
    if len > max_len {
        return false;
    }
    let Some(byte_len) = len.checked_mul(size_of::<T>()) else {
        return false;
    };
    byte_len <= isize::MAX as usize && ptr_addr.checked_add(byte_len).is_some()
}

/// Forms a shared slice from a raw FFI pointer after verifying `len <= max_len`, non-null,
/// proper alignment for `T`, `len * size_of::<T>() <= isize::MAX`, and no address wraparound.
///
/// A zero `len` returns `Some(&[])` even when `ptr` is null or unaligned (matching C/C++
/// `(NULL, 0)` conventions).
///
/// # Safety
/// When `len > 0`, `ptr` must point to `len` initialized, valid values of `T` within a single
/// allocated object that is not mutated for lifetime `'a`.
#[inline]
pub unsafe fn bounded_slice<'a, T>(ptr: *const T, len: usize, max_len: usize) -> Option<&'a [T]> {
    if len == 0 {
        return Some(&[]);
    }
    if ptr.is_null() || !ptr.is_aligned() || !check_span::<T>(ptr.addr(), len, max_len) {
        return None;
    }
    // SAFETY: Caller guarantees `ptr` points to `len` initialized valid `T` values for `'a`;
    // null, alignment, `max_len`, `isize::MAX`, and wraparound were verified above.
    Some(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// Forms a mutable slice from a raw FFI pointer after verifying `len <= max_len`, non-null,
/// proper alignment for `T`, `len * size_of::<T>() <= isize::MAX`, and no address wraparound.
///
/// A zero `len` returns `Some(&mut [])` even when `ptr` is null or unaligned.
///
/// # Safety
/// When `len > 0`, `ptr` must point to `len` initialized, valid, exclusively accessible values
/// of `T` within a single allocated object for lifetime `'a`.
#[inline]
pub unsafe fn bounded_slice_mut<'a, T>(
    ptr: *mut T,
    len: usize,
    max_len: usize,
) -> Option<&'a mut [T]> {
    if len == 0 {
        return Some(&mut []);
    }
    if ptr.is_null() || !ptr.is_aligned() || !check_span::<T>(ptr.addr(), len, max_len) {
        return None;
    }
    // SAFETY: Caller guarantees `ptr` points to `len` exclusively accessible valid `T` values
    // for `'a`; null, alignment, `max_len`, `isize::MAX`, and wraparound were verified above.
    Some(unsafe { std::slice::from_raw_parts_mut(ptr, len) })
}

/// Forms a shared byte slice from a raw FFI pointer with null, `max_len`, and `isize::MAX`
/// checks. A zero `len` returns `Some(&[])`.
///
/// # Safety
/// When `len > 0`, `ptr` must point to `len` initialized, readable bytes for lifetime `'a`.
#[inline]
pub unsafe fn bounded_bytes<'a>(ptr: *const u8, len: usize, max_len: usize) -> Option<&'a [u8]> {
    // SAFETY: Same safety contract as `bounded_slice::<u8>`.
    unsafe { bounded_slice(ptr, len, max_len) }
}

/// Forms a mutable byte slice from a raw FFI pointer with null, `max_len`, and `isize::MAX`
/// checks. A zero `len` returns `Some(&mut [])`.
///
/// # Safety
/// When `len > 0`, `ptr` must point to `len` initialized, exclusively writable bytes for `'a`.
#[inline]
pub unsafe fn bounded_bytes_mut<'a>(
    ptr: *mut u8,
    len: usize,
    max_len: usize,
) -> Option<&'a mut [u8]> {
    // SAFETY: Same safety contract as `bounded_slice_mut::<u8>`.
    unsafe { bounded_slice_mut(ptr, len, max_len) }
}

/// Copies `len` elements of `T` from a potentially unaligned raw FFI pointer into a `Vec<T>`,
/// after verifying `len <= max_len`, non-null, `len * size_of::<T>() <= isize::MAX`, and no
/// address wraparound. A zero `len` returns `Some(Vec::new())`.
///
/// Use this instead of [`bounded_slice`] whenever the caller may pass an unaligned buffer
/// (for example packed structs or game-side byte buffers cast to `*const u64`/`*const i16`).
///
/// # Safety
/// When `len > 0`, `ptr` must point to `len` initialized, valid values of `T` within a single
/// allocated object.
pub unsafe fn read_unaligned_vec<T: Copy>(
    ptr: *const T,
    len: usize,
    max_len: usize,
) -> Option<Vec<T>> {
    if len == 0 {
        return Some(Vec::new());
    }
    if ptr.is_null() || !check_span::<T>(ptr.addr(), len, max_len) {
        return None;
    }
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        // SAFETY: Caller guarantees `len` initialized `T` values at `ptr`; span verified above.
        let val = unsafe { ptr.add(i).read_unaligned() };
        out.push(val);
    }
    Some(out)
}

/// Copies `dst.len()` elements of `T` from a potentially unaligned raw FFI pointer into `dst`,
/// returning `false` if `src` is null or the byte span overflows `isize::MAX` / address space.
/// An empty `dst` succeeds immediately and returns `true`.
///
/// # Safety
/// When `!dst.is_empty()`, `src` must point to `dst.len()` initialized, valid values of `T`
/// that do not overlap `dst`.
pub unsafe fn copy_from_unaligned<T: Copy>(src: *const T, dst: &mut [T]) -> bool {
    if dst.is_empty() {
        return true;
    }
    if src.is_null() || !check_span::<T>(src.addr(), dst.len(), dst.len()) {
        return false;
    }
    for (i, slot) in dst.iter_mut().enumerate() {
        // SAFETY: Caller guarantees `dst.len()` initialized `T` values at `src`; span verified above.
        *slot = unsafe { src.add(i).read_unaligned() };
    }
    true
}

/// Reads a NUL-terminated C string from `ptr`, scanning at most `max_bytes` bytes (including
/// the terminating NUL). Returns `None` if `ptr` is null, `max_bytes == 0`, `max_bytes`
/// exceeds `isize::MAX`, or no NUL byte is found within `max_bytes`.
///
/// # Safety
/// `ptr`, when non-null, must be readable up to and including the first NUL byte or
/// `max_bytes` bytes (whichever comes first) for lifetime `'a`.
pub unsafe fn bounded_cstr<'a>(ptr: *const c_char, max_bytes: usize) -> Option<&'a CStr> {
    if ptr.is_null() || max_bytes == 0 || max_bytes > isize::MAX as usize {
        return None;
    }
    let p = ptr.cast::<u8>();
    let limit = (usize::MAX - p.addr()).min(max_bytes);
    for i in 0..limit {
        // SAFETY: Caller guarantees `ptr` is readable up to the first NUL or `max_bytes`.
        let b = unsafe { p.add(i).read() };
        if b == 0 {
            // SAFETY: Bytes `0..=i` were just read within the same object and end with NUL.
            let bytes = unsafe { std::slice::from_raw_parts(p, i + 1) };
            return CStr::from_bytes_with_nul(bytes).ok();
        }
    }
    None
}

/// Hard internal upper bound on code units read by [`read_unaligned_utf16`] (64 Ki units =
/// 128 KiB), preventing hostile or corrupt guest-process lengths from triggering an OOM abort.
pub const MAX_UTF16_UNITS: usize = 65_536;

/// Reads a NUL-terminated UTF-16 string from a potentially unaligned `*const u16`, scanning at
/// most `max_units` code units (capped at [`MAX_UTF16_UNITS`], excluding the terminating NUL).
/// Returns `None` if `ptr` is null, no NUL terminator is found within the bound, or allocation
/// fails.
///
/// # Safety
/// `ptr`, when non-null, must be readable up to and including the terminating NUL `u16` or
/// `max_units.min(MAX_UTF16_UNITS) + 1` code units (whichever comes first).
pub unsafe fn read_unaligned_utf16(ptr: *const u16, max_units: usize) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let max_span = max_units
        .min(MAX_UTF16_UNITS)
        .min((isize::MAX as usize) / size_of::<u16>());
    let mut units = Vec::new();
    for i in 0..=max_span {
        let byte_off = i.checked_mul(size_of::<u16>())?;
        ptr.addr()
            .checked_add(byte_off.checked_add(size_of::<u16>())?)?;
        // SAFETY: Caller guarantees `ptr` is readable up to the terminating NUL or `max_span + 1`.
        let u = unsafe { ptr.add(i).read_unaligned() };
        if u == 0 {
            return Some(String::from_utf16_lossy(&units));
        }
        if i == max_span {
            return None;
        }
        if units.len() == units.capacity() {
            let grow = units.capacity().max(64).min(max_span - units.len());
            units.try_reserve(grow).ok()?;
        }
        units.push(u);
    }
    None
}

/// Returns the longest UTF-8 prefix of `s` that fits within `max_bytes` without
/// splitting a multi-byte character.
#[inline]
pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    s.get(..s.floor_char_boundary(max_bytes)).unwrap_or("")
}

/// Copies `src` into a caller-provided C buffer of `cap` bytes, truncating at a UTF-8
/// character boundary so at most `cap - 1` bytes are written, followed by a NUL byte.
/// Returns the number of payload bytes written (excluding the NUL). Does nothing and
/// returns `0` when `dst` is null or `cap == 0`.
///
/// # Safety
/// When `!dst.is_null()` and `cap > 0`, `dst` must be valid for writes of `cap` bytes
/// and must not overlap `src`.
pub unsafe fn copy_cstr(dst: *mut u8, cap: usize, src: &str) -> usize {
    if dst.is_null() || cap == 0 {
        return 0;
    }
    let bytes = truncate_utf8(src, cap - 1).as_bytes();
    // SAFETY: Caller guarantees `dst` is writable for `cap` bytes and does not overlap `src`;
    // `bytes.len() <= cap - 1`, leaving room for the trailing NUL byte.
    unsafe {
        if !bytes.is_empty() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        }
        dst.add(bytes.len()).write(0);
    }
    bytes.len()
}

/// Copies `src` into `dst`, truncating at a UTF-8 character boundary to leave room for
/// a trailing NUL byte. Returns the number of payload bytes written (excluding the NUL).
/// Does nothing and returns `0` when `dst` is empty.
pub fn copy_cstr_slice(dst: &mut [u8], src: &str) -> usize {
    let Some(max_bytes) = dst.len().checked_sub(1) else {
        return 0;
    };
    let bytes = truncate_utf8(src, max_bytes).as_bytes();
    if let Some(target) = dst.get_mut(..bytes.len()) {
        target.copy_from_slice(bytes);
    }
    if let Some(nul) = dst.get_mut(bytes.len()) {
        *nul = 0;
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    ffi_fn! {
        unsafe extern "system" fn guarded_panic(x: i32) -> i32 {
            if x < 0 {
                panic!("simulated ffi_fn panic");
            }
            x * 2
        }
    }

    #[test]
    fn catch_ffi_returns_value_or_fallback_on_panic() {
        assert_eq!(catch_ffi(-1i32, || 42), 42);
        assert_eq!(catch_ffi(-1i32, || panic!("simulated hook panic")), -1);
    }

    #[test]
    fn ffi_fn_catches_panics_and_returns_default() {
        // SAFETY: `guarded_panic` is a local test function with no pointer preconditions.
        unsafe {
            assert_eq!(guarded_panic(21), 42);
            assert_eq!(guarded_panic(-1), 0);
        }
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

    #[test]
    fn bounded_slice_handles_null_zero_unaligned_oversized_and_valid() {
        let data = [10u32, 20, 30, 40];
        let raw = [0u32; 4];
        // SAFETY: Null, zero-length, oversized, and misaligned inputs are rejected before
        // dereferencing; valid call points to the 4-element `data` array.
        unsafe {
            assert_eq!(bounded_slice::<u32>(std::ptr::null(), 0, 16), Some(&[][..]));
            assert_eq!(bounded_slice::<u32>(std::ptr::null(), 1, 16), None);
            assert_eq!(bounded_slice(data.as_ptr(), 4, 3), None);
            assert_eq!(
                bounded_slice(data.as_ptr(), (isize::MAX as usize) / 4 + 1, usize::MAX),
                None
            );
            assert_eq!(bounded_slice(data.as_ptr(), 4, 4), Some(&data[..]));

            let unaligned = raw.as_ptr().cast::<u8>().add(1).cast::<u32>();
            assert_eq!(bounded_slice(unaligned, 1, 4), None);
            assert_eq!(bounded_slice(unaligned, 0, 4), Some(&[][..]));
        }
    }

    #[test]
    fn bounded_slice_mut_handles_null_zero_unaligned_oversized_and_valid() {
        let mut data = [1u32, 2, 3];
        let mut raw = [0u32; 4];
        // SAFETY: Invalid calls return `None` before dereferencing; valid call borrows `data`
        // exclusively within this test.
        unsafe {
            assert_eq!(
                bounded_slice_mut::<u32>(std::ptr::null_mut(), 0, 8),
                Some(&mut [][..])
            );
            assert_eq!(bounded_slice_mut::<u32>(std::ptr::null_mut(), 1, 8), None);
            assert_eq!(bounded_slice_mut(data.as_mut_ptr(), 4, 3), None);

            let unaligned = raw.as_mut_ptr().cast::<u8>().add(1).cast::<u32>();
            assert_eq!(bounded_slice_mut(unaligned, 1, 4), None);

            let slice = bounded_slice_mut(data.as_mut_ptr(), 3, 3).unwrap();
            slice[1] = 99;
        }
        assert_eq!(data, [1, 99, 3]);
    }

    #[test]
    fn bounded_bytes_and_mut_validate_bounds() {
        let mut buf = [1u8, 2, 3, 4];
        // SAFETY: Null/oversized calls return `None`; valid calls borrow `buf` within this test.
        unsafe {
            assert_eq!(bounded_bytes(std::ptr::null(), 0, 4), Some(&[][..]));
            assert_eq!(bounded_bytes(std::ptr::null(), 2, 4), None);
            assert_eq!(bounded_bytes(buf.as_ptr(), 5, 4), None);
            assert_eq!(bounded_bytes(buf.as_ptr(), 4, 4), Some(&buf[..]));

            let out = bounded_bytes_mut(buf.as_mut_ptr(), 4, 4).unwrap();
            out[0] = 7;
        }
        assert_eq!(buf, [7, 2, 3, 4]);
    }

    #[test]
    fn read_unaligned_vec_and_copy_from_unaligned_read_unaligned_buffers() {
        let mut raw = [0u8; 1 + 2 * size_of::<u64>()];
        raw[1..9].copy_from_slice(&0x1122_3344_5566_7788u64.to_ne_bytes());
        raw[9..17].copy_from_slice(&0x99aa_bbcc_ddee_ff00u64.to_ne_bytes());
        let mut dst = [0u64; 2];
        // SAFETY: `unaligned` points to 16 initialized bytes at offset 1 of `raw`; invalid
        // lengths/nulls return early before dereferencing.
        unsafe {
            let unaligned = raw.as_ptr().add(1).cast::<u64>();
            assert_eq!(
                read_unaligned_vec::<u64>(std::ptr::null(), 0, 8),
                Some(Vec::new())
            );
            assert_eq!(read_unaligned_vec::<u64>(std::ptr::null(), 1, 8), None);
            assert_eq!(read_unaligned_vec(unaligned, 3, 2), None);
            assert_eq!(
                read_unaligned_vec(unaligned, (isize::MAX as usize) / 8 + 1, usize::MAX),
                None
            );
            assert_eq!(
                read_unaligned_vec(unaligned, 2, 8),
                Some(vec![0x1122_3344_5566_7788u64, 0x99aa_bbcc_ddee_ff00u64])
            );

            assert!(copy_from_unaligned::<u64>(std::ptr::null(), &mut []));
            assert!(!copy_from_unaligned::<u64>(std::ptr::null(), &mut dst));
            assert!(copy_from_unaligned(unaligned, &mut dst));
        }
        assert_eq!(dst, [0x1122_3344_5566_7788u64, 0x99aa_bbcc_ddee_ff00u64]);
    }

    #[test]
    fn bounded_cstr_checks_null_and_bounds() {
        let s = b"hello\0";
        let empty = b"\0";
        // SAFETY: `s` and `empty` are NUL-terminated local byte arrays; null/short calls return `None`.
        unsafe {
            assert_eq!(bounded_cstr(std::ptr::null(), 16), None);
            let p = s.as_ptr().cast::<c_char>();
            assert_eq!(bounded_cstr(p, 0), None);
            assert_eq!(bounded_cstr(p, 5), None);
            assert_eq!(
                bounded_cstr(p, 6).and_then(|c| c.to_str().ok()),
                Some("hello")
            );
            assert_eq!(
                bounded_cstr(empty.as_ptr().cast::<c_char>(), 1).and_then(|c| c.to_str().ok()),
                Some("")
            );
        }
    }

    #[test]
    fn read_unaligned_utf16_handles_unaligned_and_bounds() {
        let units: Vec<u16> = "xlive.dll\0".encode_utf16().collect();
        let mut raw = vec![0u8; 1 + units.len() * 2];
        for (i, u) in units.iter().enumerate() {
            raw[1 + i * 2..1 + i * 2 + 2].copy_from_slice(&u.to_ne_bytes());
        }
        let empty = [0u16];
        // SAFETY: `unaligned` points to a NUL-terminated UTF-16 string in `raw[1..]`; `empty` is NUL.
        unsafe {
            assert_eq!(read_unaligned_utf16(std::ptr::null(), 16), None);
            let unaligned = raw.as_ptr().add(1).cast::<u16>();
            assert_eq!(read_unaligned_utf16(unaligned, 8), None);
            assert_eq!(
                read_unaligned_utf16(unaligned, 9).as_deref(),
                Some("xlive.dll")
            );
            assert_eq!(read_unaligned_utf16(empty.as_ptr(), 0).as_deref(), Some(""));
        }

        // Unterminated buffer exceeding MAX_UTF16_UNITS stops at the internal cap and returns None
        // even when the caller supplies usize::MAX.
        let oversized = vec![b'A' as u16; MAX_UTF16_UNITS + 1];
        // SAFETY: `oversized` has `MAX_UTF16_UNITS + 1` initialized `u16` elements.
        unsafe {
            assert_eq!(read_unaligned_utf16(oversized.as_ptr(), usize::MAX), None);
        }

        // Exactly MAX_UTF16_UNITS code units followed by NUL succeeds.
        let mut exact = vec![b'B' as u16; MAX_UTF16_UNITS + 1];
        exact[MAX_UTF16_UNITS] = 0;
        // SAFETY: `exact` has `MAX_UTF16_UNITS` non-NUL units followed by a terminating NUL.
        unsafe {
            let s = read_unaligned_utf16(exact.as_ptr(), usize::MAX);
            assert_eq!(s.as_deref().map(str::len), Some(MAX_UTF16_UNITS));
        }
    }

    #[test]
    fn copy_cstr_and_slice_preserve_utf8_boundaries_and_nul() {
        assert_eq!(truncate_utf8("日本語", 0), "");
        assert_eq!(truncate_utf8("日本語", 2), "");
        assert_eq!(truncate_utf8("日本語", 3), "日");
        assert_eq!(truncate_utf8("日本語", 5), "日");
        assert_eq!(truncate_utf8("日本語", 6), "日本");
        assert_eq!(truncate_utf8("a🎮b", 4), "a");
        assert_eq!(truncate_utf8("a🎮b", 5), "a🎮");

        let mut untouched = [0xAAu8; 4];
        let mut one = [0xAAu8; 2];
        let mut buf = [0xAAu8; 6];
        // SAFETY: Each destination buffer is valid and writable for the passed `cap` and disjoint from `src`.
        let n = unsafe {
            assert_eq!(copy_cstr(std::ptr::null_mut(), 8, "abc"), 0);
            assert_eq!(copy_cstr(untouched.as_mut_ptr(), 0, "abc"), 0);
            assert_eq!(copy_cstr(one.as_mut_ptr(), 1, "日"), 0);
            copy_cstr(buf.as_mut_ptr(), buf.len(), "日本語")
        };
        assert_eq!(untouched, [0xAA; 4]);
        assert_eq!(one, [0, 0xAA]);
        // 6-byte buffer fits at most 5 payload bytes -> 1 CJK char (3 bytes) + NUL.
        assert_eq!(n, 3);
        assert_eq!(&buf[..n], "日".as_bytes());
        assert_eq!(buf[n], 0);
        assert_eq!(std::str::from_utf8(&buf[..n]), Ok("日"));

        let mut empty_slice = [];
        assert_eq!(copy_cstr_slice(&mut empty_slice, "abc"), 0);

        let mut fixed = [0xFFu8; 5];
        let m = copy_cstr_slice(&mut fixed, "a🎮b");
        assert_eq!(m, 1);
        assert_eq!(&fixed[..2], [b'a', 0]);

        let mut single = [0xEEu8];
        assert_eq!(copy_cstr_slice(&mut single, "abc"), 0);
        assert_eq!(single, [0]);

        let mut exact = [0xDDu8; 4];
        assert_eq!(copy_cstr_slice(&mut exact, "xyz"), 3);
        assert_eq!(&exact, b"xyz\0");
    }

    #[test]
    fn check_span_rejects_overflow_and_address_wraparound() {
        assert!(check_span::<u32>(0x1000, 0, 0));
        assert!(check_span::<u32>(0x1000, 4, 4));
        assert!(!check_span::<u32>(0x1000, 5, 4));
        assert!(!check_span::<u32>(0x1000, usize::MAX, usize::MAX));
        assert!(!check_span::<u32>(
            0x1000,
            (isize::MAX as usize) / size_of::<u32>() + 1,
            usize::MAX
        ));
        assert!(!check_span::<u8>(usize::MAX - 2, 4, 8));
        assert!(check_span::<u8>(usize::MAX - 2, 2, 8));
    }
}
