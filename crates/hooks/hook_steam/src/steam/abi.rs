//! Leaf ABI helpers, vtable macros, and cross-module hook slots for `hook_steam`.
//!
//! Kept free of sibling `steam::*` imports so stand-in modules (`gns`, `gs`, `lan`,
//! `mm`, `own`, `p2p`, `remote`) can use `call_vmethod!`, `call_real!`, `vtable_group!`,
//! and `bytes` without creating import cycles through `steam::obj` or `steam::lan`.

use std::sync::OnceLock;

/// Signature of `steam::obj::real_method`, registered once when `steam::obj` creates or
/// attaches stand-in interfaces.
pub(crate) type RealMethodFn = unsafe fn(usize, &str) -> Option<(usize, usize)>;
/// Signature of `steam::obj::flat_id`, registered alongside `real_method`.
pub(crate) type FlatIdFn = fn(usize, &dyn Fn(*mut u64) -> u64, &dyn Fn() -> u64) -> u64;

static REAL_METHOD: OnceLock<RealMethodFn> = OnceLock::new();
static UNWRAP: OnceLock<fn(usize) -> usize> = OnceLock::new();
static SEEN: OnceLock<fn(&str) -> Option<usize>> = OnceLock::new();
static FLAT_ID: OnceLock<FlatIdFn> = OnceLock::new();
static SYNC_OWN_ID: OnceLock<fn()> = OnceLock::new();
static OWN_ID_ON: OnceLock<fn() -> bool> = OnceLock::new();
static PUMP: OnceLock<fn()> = OnceLock::new();

/// Registers the `steam::pump::pump` callback used by `gns::sockets` and `gs::server`.
pub(crate) fn set_pump(f: fn()) {
    let _ = PUMP.set(f);
}

/// Runs `steam::pump::pump` if registered.
pub(crate) fn pump() {
    if let Some(f) = PUMP.get() {
        f();
    }
}

/// Registers the `steam::obj::real_method` resolver used by [`call_real!`].
pub(crate) fn set_real_method(f: RealMethodFn) {
    let _ = REAL_METHOD.set(f);
}

/// Registers the `steam::obj::unwrap` callback.
pub(crate) fn set_unwrap(f: fn(usize) -> usize) {
    let _ = UNWRAP.set(f);
}

/// Unwraps a stand-in object pointer to its real interface pointer (identity before registration).
pub(crate) fn unwrap(p: usize) -> usize {
    match UNWRAP.get() {
        Some(f) => f(p),
        None => p,
    }
}

/// Registers the `steam::obj::seen` callback.
pub(crate) fn set_seen(f: fn(&str) -> Option<usize>) {
    let _ = SEEN.set(f);
}

/// Returns the stand-in for an interface family the game has fetched, if registered.
pub(crate) fn seen(family: &str) -> Option<usize> {
    SEEN.get()?(family)
}

/// Registers the `steam::obj::flat_id` callback used by [`call_flat_id!`].
pub(crate) fn set_flat_id(f: FlatIdFn) {
    let _ = FLAT_ID.set(f);
}

/// Dispatches a flat CSteamID-returning call through `steam::obj::flat_id` if registered.
pub(crate) fn flat_id(
    arg_bytes: usize,
    class: &dyn Fn(*mut u64) -> u64,
    register: &dyn Fn() -> u64,
) -> u64 {
    match FLAT_ID.get() {
        Some(f) => f(arg_bytes, class, register),
        None => register(),
    }
}

/// Calls steam_api's flat function `$f` that returns a CSteamID, the way this build's
/// flat API returns one (`flat_id`): through a hidden pointer before `self`, or as a
/// plain number in a register. Gives the SteamID.
macro_rules! call_flat_id {
    ($f:expr, $self:expr $(, $a:expr => $t:ty)* $(,)?) => {{
        let f: usize = $f;
        let this: usize = $self;
        let class = |out: *mut u64| -> u64 {
            // SAFETY: caller supplies a valid flat Steam API function pointer matching the class-return ABI.
            let f: unsafe extern "C" fn(*mut u64, usize $(, $t)*) -> u64 = unsafe { std::mem::transmute(f) };
            // SAFETY: caller passes a valid `this` pointer, writable `out`, and ABI-compatible arguments.
            unsafe { f(out, this $(, $a)*) }
        };
        let register = || {
            // SAFETY: caller supplies a valid flat Steam API function pointer matching the register-return ABI.
            let f: unsafe extern "C" fn(usize $(, $t)*) -> u64 = unsafe { std::mem::transmute(f) };
            // SAFETY: caller passes a valid `this` pointer and ABI-compatible arguments.
            unsafe { f(this $(, $a)*) }
        };
        $crate::steam::abi::flat_id(0 $(+ std::mem::size_of::<$t>())*, &class, &register)
    }};
}
pub(crate) use call_flat_id;

/// Resolves `(real_object, real_method_ptr)` for a stand-in `this` pointer and method name.
///
/// # Safety
/// If `this` is a PeerParty stand-in, it must point to a live `Proxy` whose `real` object
/// has a valid vtable pointer.
pub(crate) unsafe fn real_method(this: usize, name: &str) -> Option<(usize, usize)> {
    let f = REAL_METHOD.get()?;
    // SAFETY: Caller upholds the safety contract of `real_method`; `f` is registered by `steam::obj`.
    unsafe { f(this, name) }
}

/// Registers `steam::lan`'s `sync_own_id` and `own_id_on` callbacks for `steam::own`.
pub(crate) fn set_own_hooks(sync: fn(), own_id_on: fn() -> bool) {
    let _ = SYNC_OWN_ID.set(sync);
    let _ = OWN_ID_ON.set(own_id_on);
}

/// Runs `steam::lan::sync_own_id` if registered.
pub(crate) fn sync_own_id() {
    if let Some(f) = SYNC_OWN_ID.get() {
        f();
    }
}

/// Returns `steam::lan::own_id_on()` if registered, or `false` before attachment.
pub(crate) fn own_id_on() -> bool {
    OWN_ID_ON.get().is_some_and(|f| f())
}

/// Copies a plain `#[repr(C)]` callback payload struct into a byte vector.
pub fn bytes<T>(v: &T) -> Vec<u8> {
    // SAFETY: Caller passes a plain `#[repr(C)]` callback payload struct with no padding invariants violated by reading bytes.
    unsafe { std::slice::from_raw_parts(v as *const T as *const u8, size_of::<T>()) }.to_vec()
}

/// Invokes a C++ virtual method pointer `f` on `this` (x86 `thiscall`, x64 `C`).
macro_rules! call_vmethod {
    ($f:expr, $this:expr, fn($($t:ty),* $(,)?) $(-> $r:ty)? $(, $arg:expr)* $(,)?) => {{
        #[cfg(target_arch = "x86")]
        let f: unsafe extern "thiscall" fn(usize $(, $t)*) $(-> $r)? =
            // SAFETY: caller supplies a valid C++ vtable method pointer matching this signature.
            unsafe { std::mem::transmute($f) };
        #[cfg(not(target_arch = "x86"))]
        let f: unsafe extern "C" fn(usize $(, $t)*) $(-> $r)? =
            // SAFETY: caller supplies a valid C++ vtable method pointer matching this signature.
            unsafe { std::mem::transmute($f) };
        // SAFETY: caller supplies a valid `this` object pointer and ABI-compatible arguments.
        unsafe { f($this $(, $arg)*) }
    }};
}
pub(crate) use call_vmethod;

/// Calls the real object's method `name` for a stand-in `this`, or gives `default`
/// when this version has no such method.
macro_rules! call_real {
    ($this:expr, $name:expr, fn($($t:ty),*) -> $r:ty, $default:expr $(, $arg:expr)* $(,)?) => {{
        // SAFETY: caller passes a valid stand-in `this` pointer from a Steam interface call.
        match unsafe { $crate::steam::abi::real_method($this, $name) } {
            Some((real, f)) => $crate::steam::abi::call_vmethod!(f, real, fn($($t),*) -> $r $(, $arg)*),
            None => $default,
        }
    }};
}
pub(crate) use call_real;

/// Defines a `$vis fn $group() -> Vec<(&'static str, usize)>` registration table alongside
/// its `vmethod!` definitions, preserving literal `-> bool` for `vmethod!`'s ABI arm.
macro_rules! vtable_group {
    ($vis:vis fn $group:ident() { $($body:tt)* }) => {
        $crate::steam::abi::vtable_group!(@parse [$vis] $group [] $($body)*);
    };
    (@parse [$vis:vis] $group:ident [$($entry:expr,)*]) => {
        $vis fn $group() -> Vec<(&'static str, usize)> {
            vec![$($entry,)*]
        }
    };
    (@parse [$vis:vis] $group:ident [$($entry:expr,)*]
        $slot:literal => $target:ident; $($rest:tt)*
    ) => {
        $crate::steam::abi::vtable_group!(@parse [$vis] $group [$($entry,)* ($slot, $target as *const () as usize),] $($rest)*);
    };
    (@parse [$vis:vis] $group:ident [$($entry:expr,)*]
        $(#[$m:meta])*
        $slot:literal $(| $alias:literal)* $mvis:vis fn $name:ident($($a:ident: $t:ty),* $(,)?) -> bool $body:block
        $($rest:tt)*
    ) => {
        $crate::sys::vtable::vmethod! { $(#[$m])* $mvis fn $name($($a: $t),*) -> bool $body }
        $crate::steam::abi::vtable_group!(@parse [$vis] $group
            [$($entry,)* ($slot, $name as *const () as usize), $(($alias, $name as *const () as usize),)*]
            $($rest)*
        );
    };
    (@parse [$vis:vis] $group:ident [$($entry:expr,)*]
        $(#[$m:meta])*
        $slot:literal $(| $alias:literal)* $mvis:vis fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block
        $($rest:tt)*
    ) => {
        $crate::sys::vtable::vmethod! { $(#[$m])* $mvis fn $name($($a: $t),*) $(-> $r)? $body }
        $crate::steam::abi::vtable_group!(@parse [$vis] $group
            [$($entry,)* ($slot, $name as *const () as usize), $(($alias, $name as *const () as usize),)*]
            $($rest)*
        );
    };
}
pub(crate) use vtable_group;
