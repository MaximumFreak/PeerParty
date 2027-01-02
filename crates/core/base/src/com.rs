//! Zero-dependency RAII [`ComPtr<T>`], borrowed [`ComRef<'a, T>`], and typed COM interface
//! wrappers for Direct3D 11, DXGI, and DirectComposition.
//!
//! The core smart-pointer layer (`ComPtr`, `ComRef`, `ComInterface`, `ComIid`, `Guid`,
//! `IUnknown`) is platform-neutral so mock-vtable unit tests run on both Windows and Linux.
//! The Direct3D 11, DXGI, and DirectComposition interface wrappers are compiled on Windows
//! (`#[cfg(windows)]`).

use std::ffi::c_void;
use std::fmt;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::ptr::NonNull;

#[cfg(windows)]
pub mod d3d11;
#[cfg(windows)]
pub mod dcomp;
#[cfg(windows)]
pub mod dxgi;

#[cfg(windows)]
pub(crate) const E_POINTER: i32 = 0x8000_4003_u32 as i32;

/// Converts a COM `(hr, out)` pair into `Result<ComPtr<T>, i32>`, mapping a null
/// out-pointer paired with a non-negative `hr` to `E_POINTER` instead of `Err(0)`.
///
/// # Safety
///
/// When `hr >= 0` and `out != 0`, `out` must be a valid owned pointer to `T`.
#[cfg(windows)]
pub(crate) unsafe fn finish_out<T: ComInterface>(hr: i32, out: usize) -> Result<ComPtr<T>, i32> {
    if hr < 0 {
        return Err(hr);
    }
    // SAFETY: Caller guarantees `out` is either null or a valid owned `T` pointer when `hr >= 0`.
    unsafe { ComPtr::from_raw(out) }.ok_or(E_POINTER)
}

/// Calls a `CreateSharedHandle(nullptr, access, nullptr, &handle)` vtable slot and
/// maps a null handle on success to `E_POINTER`.
///
/// # Safety
///
/// `obj` must be a valid COM object whose vtable slot `slot` has signature
/// `extern "system" fn(usize, usize, u32, usize, *mut *mut c_void) -> i32`.
#[cfg(windows)]
pub(crate) unsafe fn create_shared_handle_at<T: ComInterface>(
    obj: &ComPtr<T>,
    slot: usize,
    access: u32,
) -> Result<*mut c_void, i32> {
    let mut handle: *mut c_void = std::ptr::null_mut();
    // SAFETY: Caller guarantees `obj` is valid and `slot` matches `CreateSharedHandle`.
    let hr = vcall!(
        obj.as_raw(),
        slot,
        fn(usize, u32, usize, *mut *mut c_void) -> i32,
        0,
        access,
        0,
        &mut handle,
    );
    if hr < 0 {
        return Err(hr);
    }
    if handle.is_null() {
        return Err(E_POINTER);
    }
    Ok(handle)
}

/// A COM GUID, laid out as Windows' `(Data1, Data2, Data3, Data4)`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

impl Guid {
    /// Returns the little-endian 16-byte Windows `GUID` representation.
    #[inline]
    pub const fn to_bytes(self) -> [u8; 16] {
        let [a0, a1, a2, a3] = self.0.to_le_bytes();
        let [b0, b1] = self.1.to_le_bytes();
        let [c0, c1] = self.2.to_le_bytes();
        let [d0, d1, d2, d3, d4, d5, d6, d7] = self.3;
        [
            a0, a1, a2, a3, b0, b1, c0, c1, d0, d1, d2, d3, d4, d5, d6, d7,
        ]
    }
}

/// Standard COM `IUnknown` interface ID (`00000000-0000-0000-C000-000000000046`).
pub const IID_UNKNOWN: Guid = Guid(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);

/// Calls slot `$slot` of a COM object's vtable (stdcall on x86, the one convention on
/// x64): `vcall!(obj, 2, fn() -> u32)` is `IUnknown::Release`.
///
/// # Safety
/// `$obj` must be a valid live COM object pointer whose vtable has at least `$slot + 1`
/// entries, slot `$slot` must match the declared `extern "system"` function signature,
/// and all caller-supplied arguments must satisfy that method's contract.
#[macro_export]
macro_rules! vcall {
    ($obj:expr, $slot:expr, fn($($t:ty),* $(,)?) -> $r:ty $(, $a:expr)* $(,)?) => {{
        let obj: usize = $obj;
        let slot: usize = $slot;
        let obj_ptr = std::ptr::with_exposed_provenance::<*const usize>(obj);
        // SAFETY: Caller guarantees `obj` is a valid COM object whose vtable slot `slot`
        // matches the supplied `extern "system"` signature.
        let f: unsafe extern "system" fn(usize $(, $t)*) -> $r = unsafe {
            std::mem::transmute(*(*obj_ptr).add(slot))
        };
        $crate::vcall!(@invoke f, obj, ($($a,)*))
    }};
    (@invoke $f:ident, $obj:ident, ()) => {{
        // SAFETY: Invokes the COM vtable slot validated above.
        unsafe { $f($obj) }
    }};
    (@invoke $f:ident, $obj:ident, ($a0:expr,)) => {{
        let a0 = $a0;
        // SAFETY: Invokes the COM vtable slot validated above.
        unsafe { $f($obj, a0) }
    }};
    (@invoke $f:ident, $obj:ident, ($a0:expr, $a1:expr,)) => {{
        let (a0, a1) = ($a0, $a1);
        // SAFETY: Invokes the COM vtable slot validated above.
        unsafe { $f($obj, a0, a1) }
    }};
    (@invoke $f:ident, $obj:ident, ($a0:expr, $a1:expr, $a2:expr,)) => {{
        let (a0, a1, a2) = ($a0, $a1, $a2);
        // SAFETY: Invokes the COM vtable slot validated above.
        unsafe { $f($obj, a0, a1, a2) }
    }};
    (@invoke $f:ident, $obj:ident, ($a0:expr, $a1:expr, $a2:expr, $a3:expr,)) => {{
        let (a0, a1, a2, a3) = ($a0, $a1, $a2, $a3);
        // SAFETY: Invokes the COM vtable slot validated above.
        unsafe { $f($obj, a0, a1, a2, a3) }
    }};
    (@invoke $f:ident, $obj:ident, ($a0:expr, $a1:expr, $a2:expr, $a3:expr, $a4:expr,)) => {{
        let (a0, a1, a2, a3, a4) = ($a0, $a1, $a2, $a3, $a4);
        // SAFETY: Invokes the COM vtable slot validated above.
        unsafe { $f($obj, a0, a1, a2, a3, a4) }
    }};
    (@invoke $f:ident, $obj:ident, ($a0:expr, $a1:expr, $a2:expr, $a3:expr, $a4:expr, $a5:expr,)) => {{
        let (a0, a1, a2, a3, a4, a5) = ($a0, $a1, $a2, $a3, $a4, $a5);
        // SAFETY: Invokes the COM vtable slot validated above.
        unsafe { $f($obj, a0, a1, a2, a3, a4, a5) }
    }};
    (@invoke $f:ident, $obj:ident, ($a0:expr, $a1:expr, $a2:expr, $a3:expr, $a4:expr, $a5:expr, $a6:expr,)) => {{
        let (a0, a1, a2, a3, a4, a5, a6) = ($a0, $a1, $a2, $a3, $a4, $a5, $a6);
        // SAFETY: Invokes the COM vtable slot validated above.
        unsafe { $f($obj, a0, a1, a2, a3, a4, a5, a6) }
    }};
    (@invoke $f:ident, $obj:ident, ($a0:expr, $a1:expr, $a2:expr, $a3:expr, $a4:expr, $a5:expr, $a6:expr, $a7:expr,)) => {{
        let (a0, a1, a2, a3, a4, a5, a6, a7) = ($a0, $a1, $a2, $a3, $a4, $a5, $a6, $a7);
        // SAFETY: Invokes the COM vtable slot validated above.
        unsafe { $f($obj, a0, a1, a2, a3, a4, a5, a6, a7) }
    }};
    (@invoke $f:ident, $obj:ident, ($a0:expr, $a1:expr, $a2:expr, $a3:expr, $a4:expr, $a5:expr, $a6:expr, $a7:expr, $a8:expr,)) => {{
        let (a0, a1, a2, a3, a4, a5, a6, a7, a8) = ($a0, $a1, $a2, $a3, $a4, $a5, $a6, $a7, $a8);
        // SAFETY: Invokes the COM vtable slot validated above.
        unsafe { $f($obj, a0, a1, a2, a3, a4, a5, a6, a7, a8) }
    }};
    (@invoke $f:ident, $obj:ident, ($a0:expr, $a1:expr, $a2:expr, $a3:expr, $a4:expr, $a5:expr, $a6:expr, $a7:expr, $a8:expr, $a9:expr,)) => {{
        let (a0, a1, a2, a3, a4, a5, a6, a7, a8, a9) = ($a0, $a1, $a2, $a3, $a4, $a5, $a6, $a7, $a8, $a9);
        // SAFETY: Invokes the COM vtable slot validated above.
        unsafe { $f($obj, a0, a1, a2, a3, a4, a5, a6, a7, a8, a9) }
    }};
}
pub use crate::vcall;

/// Marker trait for a COM interface whose vtable starts with `IUnknown`
/// (`QueryInterface` = slot 0, `AddRef` = slot 1, `Release` = slot 2).
///
/// # Safety
/// Implementors must only represent valid COM interfaces inheriting from `IUnknown`.
pub unsafe trait ComInterface {}

/// A COM interface with a known interface identifier (`IID`) for [`ComPtr::query`].
///
/// # Safety
/// `IID` must be the exact Windows interface identifier for `Self`.
pub unsafe trait ComIid: ComInterface {
    /// Interface identifier passed to `IUnknown::QueryInterface`.
    const IID: Guid;
}

/// Base `IUnknown` COM interface marker.
pub struct IUnknown;

// SAFETY: `IUnknown` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IUnknown {}
// SAFETY: Matches the documented Windows COM IID for `IUnknown`.
unsafe impl ComIid for IUnknown {
    const IID: Guid = IID_UNKNOWN;
}

/// Owning RAII smart pointer to a COM interface (`IUnknown`-derived).
///
/// Guaranteed to be non-null and `#[repr(transparent)]` over [`NonNull<c_void>`], so
/// `Option<ComPtr<T>>` has the exact size and ABI of a raw pointer / `usize`.
/// Calls `IUnknown::AddRef` (slot 1) on [`Clone`] and `IUnknown::Release` (slot 2) on [`Drop`].
#[repr(transparent)]
pub struct ComPtr<T: ComInterface> {
    ptr: NonNull<c_void>,
    _marker: PhantomData<*const T>,
}

// Thread-safety mirrors the underlying interface marker `T`:
// e.g. `ID3D11Device` / immutable resources are `Send + Sync`, whereas single-threaded
// `ID3D11DeviceContext` is `Send` but `!Sync`.
// SAFETY: `ComPtr<T>` only holds an owned COM interface pointer, so `Send` tracks `T`.
unsafe impl<T: ComInterface + Send> Send for ComPtr<T> {}
// SAFETY: `ComPtr<T>` only holds an owned COM interface pointer, so `Sync` tracks `T`.
unsafe impl<T: ComInterface + Sync> Sync for ComPtr<T> {}

impl<T: ComInterface> fmt::Debug for ComPtr<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ComPtr({:#x})", self.as_raw())
    }
}

impl<T: ComInterface> PartialEq for ComPtr<T> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }
}

impl<T: ComInterface> Eq for ComPtr<T> {}

impl<T: ComInterface> ComPtr<T> {
    /// Takes ownership of a raw COM interface pointer without calling `AddRef`.
    /// Returns `None` if `ptr == 0`.
    ///
    /// # Safety
    /// If non-zero, `ptr` must be a valid, owned COM interface pointer of type `T` whose
    /// reference count the caller is transferring to this `ComPtr`.
    #[inline]
    pub unsafe fn from_raw(ptr: usize) -> Option<Self> {
        NonNull::new(std::ptr::with_exposed_provenance_mut::<c_void>(ptr)).map(|ptr| Self {
            ptr,
            _marker: PhantomData,
        })
    }

    /// Wraps a borrowed raw COM interface pointer and calls `IUnknown::AddRef` (slot 1).
    /// Returns `None` if `ptr == 0`.
    ///
    /// # Safety
    /// If non-zero, `ptr` must be a valid COM interface pointer of type `T`.
    #[inline]
    pub unsafe fn from_borrowed(ptr: usize) -> Option<Self> {
        // SAFETY: Caller guarantees non-zero `ptr` is a valid COM interface pointer of type `T`;
        // `add_ref` immediately increments its refcount before returning ownership.
        let owned = unsafe { Self::from_raw(ptr) }?;
        owned.add_ref();
        Some(owned)
    }

    /// Returns the raw COM interface pointer as `usize` without transferring ownership.
    #[inline]
    pub fn as_raw(&self) -> usize {
        self.ptr.as_ptr().expose_provenance()
    }

    /// Consumes this `ComPtr` and returns the raw pointer without calling `Release`.
    #[inline]
    pub fn into_raw(self) -> usize {
        let this = ManuallyDrop::new(self);
        this.ptr.as_ptr().expose_provenance()
    }

    /// Reads the `slot`-th function pointer from this COM object's vtable.
    ///
    /// # Safety
    /// `slot` must be a valid index into the COM interface's vtable for `T`.
    #[cfg(windows)]
    #[inline]
    unsafe fn vtable_slot(&self, slot: usize) -> usize {
        let obj = self.ptr.as_ptr() as *const *const usize;
        // SAFETY: `self.ptr` points to a valid COM object whose first word is its vtable
        // pointer, and the caller guarantees `slot` is in bounds for `T`'s vtable.
        unsafe { *(*obj).add(slot) }
    }

    /// Calls `IUnknown::AddRef` (vtable slot 1).
    #[inline]
    fn add_ref(&self) -> u32 {
        // SAFETY: `self.ptr` is a valid `IUnknown`-derived COM pointer whose vtable slot 1
        // has the standard `AddRef` signature.
        vcall!(self.as_raw(), 1, fn() -> u32)
    }

    /// Calls `IUnknown::QueryInterface` (vtable slot 0) for interface `U`.
    #[inline]
    pub fn query<U: ComIid>(&self) -> Option<ComPtr<U>> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `IUnknown`-derived COM pointer whose vtable slot 0
        // matches `QueryInterface`; `U::IID` and `out` are valid for the duration of the call.
        let hr = vcall!(
            self.as_raw(),
            0,
            fn(*const Guid, *mut usize) -> i32,
            &U::IID,
            &mut out,
        );
        if hr < 0 {
            return None;
        }
        // SAFETY: On success (`hr >= 0`), `QueryInterface` writes an owned `U` pointer to `out`.
        unsafe { ComPtr::from_raw(out) }
    }
}

impl<T: ComInterface> Clone for ComPtr<T> {
    #[inline]
    fn clone(&self) -> Self {
        self.add_ref();
        Self {
            ptr: self.ptr,
            _marker: PhantomData,
        }
    }
}

impl<T: ComInterface> Drop for ComPtr<T> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is a valid owned `IUnknown`-derived COM pointer whose vtable
        // slot 2 has the standard `Release` signature; this runs once on drop.
        let _ = vcall!(self.as_raw(), 2, fn() -> u32);
    }
}

/// Non-owning borrowed handle to a COM interface (does NOT call `AddRef` or `Release`).
///
/// Dereferences to [`ComPtr<T>`] so all typed `&self` interface methods can be called
/// directly on borrowed handles without reference-count traffic on hot paths.
#[repr(transparent)]
pub struct ComRef<'a, T: ComInterface> {
    inner: ManuallyDrop<ComPtr<T>>,
    _life: PhantomData<&'a T>,
}

impl<'a, T: ComInterface> ComRef<'a, T> {
    /// Borrows a raw COM interface pointer without calling `AddRef` or `Release`.
    /// Returns `None` if `ptr == 0`.
    ///
    /// # Safety
    /// If non-zero, `ptr` must remain a valid COM interface pointer of type `T` for `'a`.
    #[inline]
    pub unsafe fn from_raw(ptr: usize) -> Option<Self> {
        // SAFETY: Caller guarantees non-zero `ptr` stays valid for `'a`; `ManuallyDrop`
        // prevents `Release` from being called when this `ComRef` is dropped.
        let owned = unsafe { ComPtr::from_raw(ptr) }?;
        Some(Self {
            inner: ManuallyDrop::new(owned),
            _life: PhantomData,
        })
    }

    /// Upgrades this borrowed handle to an owned [`ComPtr<T>`] by calling `AddRef`.
    #[inline]
    pub fn to_owned_ptr(&self) -> ComPtr<T> {
        (**self).clone()
    }
}

impl<T: ComInterface> Deref for ComRef<'_, T> {
    type Target = ComPtr<T>;

    #[inline]
    fn deref(&self) -> &ComPtr<T> {
        &self.inner
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::{ComIid, ComInterface, ComPtr, ComRef, Guid, IUnknown};

    #[repr(C)]
    struct MockVtable {
        query_interface: unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32,
        add_ref: unsafe extern "system" fn(usize) -> u32,
        release: unsafe extern "system" fn(usize) -> u32,
    }

    #[repr(C)]
    struct MockObject {
        vtbl: *const MockVtable,
        refs: AtomicU32,
        add_ref_calls: AtomicU32,
        release_calls: AtomicU32,
    }

    const E_NOINTERFACE: i32 = -2147467262; // 0x80004002_u32 as i32

    struct IMockAlt;
    // SAFETY: Mock vtable in tests begins with `IUnknown` (`QueryInterface`, `AddRef`, `Release`).
    unsafe impl ComInterface for IMockAlt {}
    // SAFETY: Synthetic IID used only by `com::tests::MockObject`.
    unsafe impl ComIid for IMockAlt {
        const IID: Guid = Guid(0x12345678, 0x9abc, 0xdef0, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    struct IMockMissing;
    // SAFETY: Mock vtable in tests begins with `IUnknown` (`QueryInterface`, `AddRef`, `Release`).
    unsafe impl ComInterface for IMockMissing {}
    // SAFETY: Synthetic IID used only by `com::tests::MockObject`.
    unsafe impl ComIid for IMockMissing {
        const IID: Guid = Guid(0xdeadbeef, 0x0000, 0x0000, [0; 8]);
    }

    unsafe extern "system" fn mock_qi(this: usize, iid: *const Guid, out: *mut usize) -> i32 {
        // SAFETY: Mock vtable is only installed on live `MockObject` allocations.
        let obj = unsafe { &*(this as *const MockObject) };
        // SAFETY: `ComPtr::query` passes a valid pointer to `U::IID`.
        let want = unsafe { *iid };
        if want == IUnknown::IID || want == IMockAlt::IID {
            obj.refs.fetch_add(1, Ordering::Relaxed);
            obj.add_ref_calls.fetch_add(1, Ordering::Relaxed);
            // SAFETY: `ComPtr::query` passes a valid writable `out` slot.
            unsafe { *out = this };
            0
        } else {
            // SAFETY: `ComPtr::query` passes a valid writable `out` slot.
            unsafe { *out = 0 };
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn mock_add_ref(this: usize) -> u32 {
        // SAFETY: Mock vtable is only installed on live `MockObject` allocations.
        let obj = unsafe { &*(this as *const MockObject) };
        obj.add_ref_calls.fetch_add(1, Ordering::Relaxed);
        obj.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn mock_release(this: usize) -> u32 {
        // SAFETY: Mock vtable is only installed on live `MockObject` allocations.
        let obj = unsafe { &*(this as *const MockObject) };
        obj.release_calls.fetch_add(1, Ordering::Relaxed);
        obj.refs.fetch_sub(1, Ordering::Relaxed) - 1
    }

    static MOCK_VTBL: MockVtable = MockVtable {
        query_interface: mock_qi,
        add_ref: mock_add_ref,
        release: mock_release,
    };

    impl MockObject {
        fn new(initial_refs: u32) -> Box<Self> {
            Box::new(Self {
                vtbl: &MOCK_VTBL,
                refs: AtomicU32::new(initial_refs),
                add_ref_calls: AtomicU32::new(0),
                release_calls: AtomicU32::new(0),
            })
        }

        fn raw(&self) -> usize {
            (self as *const Self) as usize
        }
    }

    #[test]
    fn layout_matches_pointer_with_niche_optimization() {
        assert_eq!(
            std::mem::size_of::<ComPtr<IUnknown>>(),
            std::mem::size_of::<usize>()
        );
        assert_eq!(
            std::mem::size_of::<Option<ComPtr<IUnknown>>>(),
            std::mem::size_of::<usize>()
        );
        assert_eq!(
            std::mem::size_of::<Option<ComRef<'_, IUnknown>>>(),
            std::mem::size_of::<usize>()
        );
    }

    #[test]
    fn null_pointers_return_none() {
        // SAFETY: Passing 0 is documented to safely return `None` without dereferencing.
        assert!(unsafe { ComPtr::<IUnknown>::from_raw(0) }.is_none());
        // SAFETY: Passing 0 is documented to safely return `None` without dereferencing.
        assert!(unsafe { ComPtr::<IUnknown>::from_borrowed(0) }.is_none());
        // SAFETY: Passing 0 is documented to safely return `None` without dereferencing.
        assert!(unsafe { ComRef::<IUnknown>::from_raw(0) }.is_none());
    }

    #[test]
    fn from_raw_owns_and_releases_on_drop() {
        let obj = MockObject::new(1);
        {
            // SAFETY: `obj` is a valid pinned `MockObject` with 1 initial reference for this test.
            let p = unsafe { ComPtr::<IUnknown>::from_raw(obj.raw()) }.expect("non-null");
            assert_eq!(p.as_raw(), obj.raw());
            assert_eq!(obj.add_ref_calls.load(Ordering::Relaxed), 0);
            assert_eq!(obj.release_calls.load(Ordering::Relaxed), 0);
        }
        assert_eq!(obj.refs.load(Ordering::Relaxed), 0);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn from_borrowed_addrefs_and_releases() {
        let obj = MockObject::new(1);
        {
            // SAFETY: `obj` is a valid live `MockObject` whose refcount stays positive across the borrow.
            let p = unsafe { ComPtr::<IUnknown>::from_borrowed(obj.raw()) }.expect("non-null");
            assert_eq!(p.as_raw(), obj.raw());
            assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
            assert_eq!(obj.add_ref_calls.load(Ordering::Relaxed), 1);
        }
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn clone_addrefs_and_each_drop_releases() {
        let obj = MockObject::new(1);
        {
            // SAFETY: `obj` is a valid live `MockObject` with 1 initial reference owned by `p1`.
            let p1 = unsafe { ComPtr::<IUnknown>::from_raw(obj.raw()) }.expect("non-null");
            let p2 = p1.clone();
            assert_eq!(p1, p2);
            assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
            assert_eq!(obj.add_ref_calls.load(Ordering::Relaxed), 1);
            drop(p1);
            assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
            assert_eq!(obj.release_calls.load(Ordering::Relaxed), 1);
        }
        assert_eq!(obj.refs.load(Ordering::Relaxed), 0);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn into_raw_transfers_ownership_without_release() {
        let obj = MockObject::new(1);
        // SAFETY: `obj` is a valid live `MockObject` with 1 initial reference owned by `p`.
        let p = unsafe { ComPtr::<IUnknown>::from_raw(obj.raw()) }.expect("non-null");
        let raw = p.into_raw();
        assert_eq!(raw, obj.raw());
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 0);
        // Re-wrap and drop to verify cleanup.
        // SAFETY: `raw` came directly from `into_raw` above and still owns 1 reference on `obj`.
        drop(unsafe { ComPtr::<IUnknown>::from_raw(raw) });
        assert_eq!(obj.refs.load(Ordering::Relaxed), 0);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn com_ref_borrows_without_refcount_traffic() {
        let obj = MockObject::new(1);
        {
            // SAFETY: `obj` outlives `r` and remains valid for the entire inner block.
            let r = unsafe { ComRef::<IUnknown>::from_raw(obj.raw()) }.expect("non-null");
            assert_eq!(r.as_raw(), obj.raw());
            assert_eq!(obj.add_ref_calls.load(Ordering::Relaxed), 0);
            let owned = r.to_owned_ptr();
            assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
            drop(owned);
            assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
        }
        // Dropping `ComRef` must not call Release.
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
        assert_eq!(obj.release_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn query_interface_returns_typed_ptr_or_none() {
        let obj = MockObject::new(1);
        // SAFETY: `obj` is a valid live `MockObject` with 1 initial reference owned by `unk`.
        let unk = unsafe { ComPtr::<IUnknown>::from_raw(obj.raw()) }.expect("non-null");
        assert!(unk.query::<IMockMissing>().is_none());
        {
            let alt = unk.query::<IMockAlt>().expect("supported IID");
            assert_eq!(alt.as_raw(), obj.raw());
            assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
        }
        assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
        drop(unk);
        assert_eq!(obj.refs.load(Ordering::Relaxed), 0);
    }
}
