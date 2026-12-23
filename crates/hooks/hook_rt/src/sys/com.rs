//! The little of COM the layers need: GUIDs and calls through an object's vtable.

/// A GUID, laid out as Windows' (Data1, Data2, Data3, Data4).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

impl Guid {
    /// Returns whether two GUIDs are equal.
    pub fn same(&self, o: &Guid) -> bool {
        self == o
    }
}

/// Standard COM `IUnknown` interface ID (`00000000-0000-0000-C000-000000000046`).
pub const IID_UNKNOWN: Guid = Guid(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);

/// Calls slot `$slot` of a COM object's vtable (stdcall on x86, the one convention on
/// x64): `vcall!(obj, 2, fn() -> u32)` is `IUnknown::Release`.
#[macro_export]
#[expect(
    clippy::allow_attributes,
    reason = "macro emits caller-supplied COM vtable call"
)]
#[allow(
    clippy::macro_metavars_in_unsafe,
    reason = "macro emits caller-supplied COM vtable call"
)]
macro_rules! vcall {
    ($obj:expr, $slot:expr, fn($($t:ty),* $(,)?) -> $r:ty $(, $a:expr)* $(,)?) => {{
        let obj = $obj;
        let slot: usize = $slot;
        // SAFETY: Caller guarantees `obj` is a valid COM object whose vtable slot `slot`
        // matches the supplied `extern "system"` signature.
        let f: unsafe extern "system" fn(usize $(, $t)*) -> $r = unsafe { std::mem::transmute(*(*(obj as *const *const usize)).add(slot)) };
        // SAFETY: Invokes the COM vtable slot validated above with caller-supplied arguments.
        unsafe { f(obj $(, $a)*) }
    }};
}
pub use crate::vcall;

/// IUnknown::Release, for a pointer that may be null.
pub fn release(obj: usize) {
    if obj != 0 {
        vcall!(obj, 2, fn() -> u32);
    }
}
