//! Arming one detour: the steps every hooked function goes through, in one place.
//! Each slot is a `OnceLock<GenericDetour<T>>` the detour function calls the original
//! through; it's filled once and never emptied (a hook stays for the process's life).
//! All of it happens under the process-wide hook lock (`hook::hook_lock`), so two
//! layers arming at once never patch the same prologue together.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use retour::GenericDetour;

use crate::log;
use crate::sys::hook::{frozen, hook_lock};
use crate::sys::lock_order::assert_no_locks_held;
use crate::sys::pe::Export;

/// Write-once detour slot wrapping `OnceLock<GenericDetour<T>>` with non-panicking
/// original-call accessors and checked arming.
pub struct DetourSlot<T: retour::Function>(OnceLock<GenericDetour<T>>);

impl<T: retour::Function> DetourSlot<T> {
    /// Creates an empty, unarmed detour slot.
    pub const fn new() -> Self {
        Self(OnceLock::new())
    }

    /// Returns `true` if a detour has been installed in this slot.
    #[inline]
    pub fn is_armed(&self) -> bool {
        self.0.get().is_some()
    }

    /// Returns a reference to the armed detour, if installed.
    #[inline]
    pub fn get(&self) -> Option<&GenericDetour<T>> {
        self.0.get()
    }

    /// Invokes `f` with the armed detour, returning `fallback` without panicking if
    /// the slot is not yet populated.
    #[inline]
    pub fn call_or<R>(&self, fallback: R, f: impl FnOnce(&GenericDetour<T>) -> R) -> R {
        call_original(&self.0, fallback, f)
    }

    /// Invokes `f` with the armed detour, returning `R::default()` without panicking
    /// if the slot is not yet populated.
    #[inline]
    pub fn call_or_default<R: Default>(&self, f: impl FnOnce(&GenericDetour<T>) -> R) -> R {
        call_original_or_default(&self.0, f)
    }

    /// Exposes the underlying `OnceLock` for interop with `detour::*` helpers.
    #[inline]
    pub fn as_once_lock(&self) -> &OnceLock<GenericDetour<T>> {
        &self.0
    }
}

/// Constructs a new `GenericDetour` for callers that manage slot assignment and locking
/// themselves (e.g. indexed slot tables).
///
/// # Safety
/// Caller guarantees `target` and `detour` are valid compatible functions and that
/// prologue inspection is serialized by the process hook lock.
#[inline]
pub unsafe fn create<T: retour::Function>(
    target: T,
    detour: T,
) -> retour::Result<GenericDetour<T>> {
    // SAFETY: Caller guarantees compatible functions and hook-lock serialization.
    unsafe { GenericDetour::new(target, detour) }
}

impl<T: retour::Function> Default for DetourSlot<T> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

/// Write-once detour slot that can cooperatively re-wrap a function if another module
/// overwrites its prologue after PeerParty armed it.
///
/// - `inner` holds PeerParty's initial detour (its trampoline calls the real OS function).
/// - `outer` is armed lazily via [`Self::rewrap_if_overwritten`] only when the target's
///   entry bytes change after `inner` was armed (its trampoline chains into the later
///   module's detour).
pub struct RewrapSlot<T: retour::Function> {
    inner: DetourSlot<T>,
    outer: DetourSlot<T>,
    target: AtomicUsize,
    prologue: OnceLock<[u8; 14]>,
}

impl<T: retour::Function> RewrapSlot<T> {
    /// Creates an empty, unarmed re-wrappable detour slot.
    pub const fn new() -> Self {
        Self {
            inner: DetourSlot::new(),
            outer: DetourSlot::new(),
            target: AtomicUsize::new(0),
            prologue: OnceLock::new(),
        }
    }

    /// Returns `true` if the initial (`inner`) detour is armed.
    #[inline]
    pub fn is_armed(&self) -> bool {
        self.inner.is_armed()
    }

    /// Returns `true` if a cooperative `outer` detour has been armed over a third-party patch.
    #[inline]
    pub fn is_outer_armed(&self) -> bool {
        self.outer.is_armed()
    }

    /// Returns the 14-byte target prologue captured right after `inner` was armed.
    #[inline]
    pub fn inner_prologue(&self) -> Option<[u8; 14]> {
        self.prologue.get().copied()
    }

    /// Returns a reference to the `inner` detour (whose trampoline calls the real OS function).
    #[inline]
    pub fn get(&self) -> Option<&GenericDetour<T>> {
        self.inner.get()
    }

    /// Invokes `f` with the `inner` detour (the real, unpatched OS function).
    #[inline]
    pub fn call_real<R>(&self, fallback: R, f: impl FnOnce(&GenericDetour<T>) -> R) -> R {
        self.inner.call_or(fallback, f)
    }

    /// Invokes `f` with the `outer` detour (chaining through the later third-party hook),
    /// falling back to `inner` if `outer` is not armed.
    #[inline]
    pub fn call_chained<R>(&self, fallback: R, f: impl FnOnce(&GenericDetour<T>) -> R) -> R {
        if let Some(outer) = self.outer.get() {
            f(outer)
        } else {
            self.inner.call_or(fallback, f)
        }
    }

    /// Returns `true` when `inner` is armed, `outer` is not yet armed, and the target's
    /// first 14 bytes no longer match the prologue captured when `inner` was armed.
    pub fn is_overwritten(&self) -> bool {
        if !self.inner.is_armed() || self.outer.is_armed() {
            return false;
        }
        let addr = self.target.load(Ordering::Acquire);
        let Some(expected) = self.prologue.get() else {
            return false;
        };
        if addr == 0 || !crate::sys::read::readable(addr, expected.len()) {
            return false;
        }
        let mut now = [0u8; 14];
        // SAFETY: `readable` verified 14 readable bytes at `addr`.
        unsafe { std::ptr::copy_nonoverlapping(addr as *const u8, now.as_mut_ptr(), now.len()) };
        &now != expected
    }
}

impl<T: retour::Function> Default for RewrapSlot<T> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<T> RewrapSlot<T>
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    /// Arms `inner_detour` on `target` without freezing other threads and snapshots the
    /// resulting 14-byte entry prologue for later overwrite detection.
    pub fn arm(&self, target: T, inner_detour: T, tag: &str, label: &str) -> bool {
        let ok = self.inner.arm(target, inner_detour, tag, label);
        if ok {
            let addr = target.to_ptr() as usize;
            self.target.store(addr, Ordering::Release);
            if crate::sys::read::readable(addr, 14) {
                let mut bytes = [0u8; 14];
                // SAFETY: `readable` verified 14 readable bytes at `addr`.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        addr as *const u8,
                        bytes.as_mut_ptr(),
                        bytes.len(),
                    );
                }
                let _ = self.prologue.set(bytes);
            }
        }
        ok
    }

    /// If another module overwrote the target's prologue after [`Self::arm`], installs
    /// `outer_detour` on top (pausing other threads, or joining an active [`batch`]) so
    /// PeerParty's local/LAN traffic can bypass third-party blockers while external calls
    /// still chain cleanly through the other module.
    pub fn rewrap_if_overwritten(&self, outer_detour: T, tag: &str, label: &str) -> bool {
        if !self.is_overwritten() {
            return false;
        }
        let addr = self.target.load(Ordering::Acquire);
        let armed = self.outer.try_arm_at(addr, outer_detour, tag, label, true);
        if armed == Armed::Hooked {
            log!("{tag}: {label} was patched by another module; re-wrapped for PeerParty traffic");
            true
        } else {
            false
        }
    }
}

/// RAII helper for marking a thread-local reentrancy flag while an `outer` detour chains
/// into a third-party hook that may itself call back into PeerParty's `inner` detour.
pub fn with_reentry_guard<R>(
    flag: &'static std::thread::LocalKey<Cell<bool>>,
    f: impl FnOnce() -> R,
) -> R {
    struct Guard {
        flag: &'static std::thread::LocalKey<Cell<bool>>,
        prev: bool,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            self.flag.with(|c| c.set(self.prev));
        }
    }
    let prev = flag.with(|c| c.replace(true));
    let _guard = Guard { flag, prev };
    f()
}

impl<T> DetourSlot<T>
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    /// Arms `detour` on `target` into this slot (see [`try_arm`]).
    #[inline]
    pub fn try_arm(&self, target: T, detour: T, tag: &str, label: &str, freeze: bool) -> Armed {
        try_arm_inner(&self.0, target, detour, tag, label, freeze, false)
    }

    /// Arms `detour` on the function at `addr` into this slot, returning
    /// [`Armed::Untouched`] if `addr == 0` (see [`try_arm`]).
    #[inline]
    pub fn try_arm_at(
        &self,
        addr: usize,
        detour: T,
        tag: &str,
        label: &str,
        freeze: bool,
    ) -> Armed {
        if addr == 0 {
            return Armed::Untouched;
        }
        // SAFETY: Caller guarantees non-zero `addr` points to a function matching `T`'s ABI.
        let target: T = unsafe { T::from_ptr(addr as *const ()) };
        try_arm_inner(&self.0, target, detour, tag, label, freeze, false)
    }

    /// Arms `detour` on the function at `addr` into a `'static` slot, deferring enable
    /// into an enclosing [`batch`] so all detours in the batch share one thread-freeze
    /// pause. Returns [`Armed::Untouched`] if `addr == 0`.
    #[inline]
    pub fn try_arm_at_batched(
        &'static self,
        addr: usize,
        detour: T,
        tag: &str,
        label: &str,
        freeze: bool,
    ) -> Armed {
        if addr == 0 {
            return Armed::Untouched;
        }
        // SAFETY: Caller guarantees non-zero `addr` points to a function matching `T`'s ABI.
        let target: T = unsafe { T::from_ptr(addr as *const ()) };
        try_arm_inner(&self.0, target, detour, tag, label, freeze, true)
    }

    /// Arms `detour` on `target` without freezing other threads (see [`arm`]).
    #[inline]
    pub fn arm(&self, target: T, detour: T, tag: &str, label: &str) -> bool {
        arm(&self.0, target, detour, tag, label)
    }

    /// Arms `detour` at `addr` without freezing other threads (see [`arm_at`]).
    #[inline]
    pub fn arm_at(&self, addr: usize, detour: T, tag: &str, label: &str) -> bool {
        arm_at(&self.0, addr, detour, tag, label)
    }
}

/// Invokes `f` with the armed detour in `slot`, returning `fallback` without panicking
/// if `slot` has not been populated.
#[inline]
pub fn call_original<T: retour::Function, R>(
    slot: &OnceLock<GenericDetour<T>>,
    fallback: R,
    f: impl FnOnce(&GenericDetour<T>) -> R,
) -> R {
    match slot.get() {
        Some(hook) => f(hook),
        None => fallback,
    }
}

/// Invokes `f` with the armed detour in `slot`, returning `R::default()` without
/// panicking if `slot` has not been populated.
#[inline]
pub fn call_original_or_default<T: retour::Function, R: Default>(
    slot: &OnceLock<GenericDetour<T>>,
    f: impl FnOnce(&GenericDetour<T>) -> R,
) -> R {
    call_original(slot, R::default(), f)
}

/// What arming did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Armed {
    /// The detour is in place.
    Hooked,
    /// Nothing was patched (retour couldn't make the detour, or the slot was taken):
    /// the function runs as it was, and the generic logging pass may still hook it.
    Untouched,
    /// Enabling failed part-way: the prologue may have been written, so nothing else
    /// may patch it again.
    Failed,
}

/// Arms `detour` on `target` into `slot` (once). `tag` and `label` name it in the log
/// ("dns", "getaddrinfo"). `freeze` stops the process's other threads while the
/// prologue is written, for a function they may be running (one found after start-up).
///
/// Generic only where it must be (the slot's type): the lock, the log lines and the
/// freezing are in `enable`, one copy for every hook there is (hundreds of signatures
/// each had a whole copy of all of it).
#[inline]
pub fn try_arm<T>(
    slot: &'static OnceLock<GenericDetour<T>>,
    target: T,
    detour: T,
    tag: &str,
    label: &str,
    freeze: bool,
) -> Armed
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    try_arm_inner(slot, target, detour, tag, label, freeze, true)
}

#[inline]
fn try_arm_inner<T>(
    slot: &OnceLock<GenericDetour<T>>,
    target: T,
    detour: T,
    tag: &str,
    label: &str,
    freeze: bool,
    allow_defer: bool,
) -> Armed
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    assert_no_locks_held("detour::try_arm");
    // Warm Wine detection before acquiring HOOK_LOCK so hook::freeze() never calls
    // GetModuleHandleA/GetProcAddress while holding HOOK_LOCK.
    let _ = crate::sys::wine::is_wine();
    let _g = hook_lock();
    if slot.get().is_some() {
        let target_at = target.to_ptr() as usize;
        if is_deferred_enable_failed(target_at) {
            log!("{tag} {label} enable previously failed in deferred batch");
            return Armed::Failed;
        }
        return untouched(tag, label, None);
    }
    // SAFETY: Caller guarantees `target` and `detour` are valid compatible functions;
    // `hook_lock()` serializes prologue inspection and detour creation.
    let hook = match unsafe { GenericDetour::new(target, detour) } {
        Ok(h) => h,
        Err(e) => return untouched(tag, label, Some(&e)),
    };
    if slot.set(hook).is_err() {
        return Armed::Untouched;
    }
    let Some(hook) = slot.get() else {
        return Armed::Untouched;
    };
    if freeze
        && allow_defer
        && defer(
            target.to_ptr() as usize,
            (hook as *const GenericDetour<T>).cast(),
            enable_one::<T>,
            tag,
            label,
        )
    {
        return Armed::Hooked;
    }
    let enable_cb = || {
        // SAFETY: `hook` is stored permanently in `slot` and `hook_lock()` is held here.
        unsafe { hook.enable() }
    };
    enable(&enable_cb, target.to_ptr() as usize, freeze, tag, label)
}

/// Enables the detour at `hook` (a `GenericDetour<T>` in a slot, which lives as long
/// as the process).
unsafe fn enable_one<T: retour::Function>(hook: *const ()) -> retour::Result<()> {
    // SAFETY: Caller guarantees `hook` points to a live leaked `GenericDetour<T>` and holds `hook_lock()`.
    unsafe { (*hook.cast::<GenericDetour<T>>()).enable() }
}

/// A detour made inside `batch`, to be enabled at its end.
struct Deferred {
    at: usize,
    hook: *const (),
    enable: unsafe fn(*const ()) -> retour::Result<()>,
    name: String,
}

thread_local! {
    /// While this thread runs `batch`: the detours it made, waiting to be enabled.
    static BATCH: std::cell::RefCell<Option<Vec<Deferred>>> = const { std::cell::RefCell::new(None) };
}

/// Inside `batch`: notes a detour to enable at its end (true), else false.
#[inline(never)]
fn defer(
    at: usize,
    hook: *const (),
    enable: unsafe fn(*const ()) -> retour::Result<()>,
    tag: &str,
    label: &str,
) -> bool {
    BATCH.with(|b| match b.borrow_mut().as_mut() {
        Some(list) => {
            list.push(Deferred {
                at,
                hook,
                enable,
                name: format!("{tag} {label}"),
            });
            true
        }
        None => false,
    })
}

/// Inside `batch`: queues `hook` (a `&'static GenericDetour<T>` at `at`) to be enabled
/// together when the enclosing `batch` finishes, returning `true`. Returns `false` if
/// no `batch` is active on the current thread.
#[inline]
pub fn defer_enable<T: retour::Function>(
    at: usize,
    hook: &'static GenericDetour<T>,
    tag: &str,
    label: &str,
) -> bool {
    defer(
        at,
        (hook as *const GenericDetour<T>).cast(),
        enable_one::<T>,
        tag,
        label,
    )
}

/// Runs `f`, whose `try_arm`s with freezing are enabled together at its end, with the
/// game's other threads paused once for all of them rather than once each (each pause
/// lists and stops every thread: dozens in a row were a stutter). `f` mustn't hold the
/// hook lock; a `batch` inside another is part of it.
pub fn batch<R>(f: impl FnOnce() -> R) -> R {
    if BATCH.with(|b| b.borrow().is_some()) {
        return f();
    }
    BATCH.with(|b| *b.borrow_mut() = Some(Vec::new()));
    // Enabled however `f` ends (a panic too), so nothing stays made and switched off.
    struct Finish;
    impl Drop for Finish {
        fn drop(&mut self) {
            finish();
        }
    }
    let _finish = Finish;
    f()
}

static FAILED_DEFERRED_TARGETS: peerparty_core::sync::traced::Mutex<Vec<usize>> =
    peerparty_core::sync::traced::Mutex::new("rt.detour.failed_deferred", Vec::new());

fn record_deferred_enable_failed(at: usize) {
    let mut list = FAILED_DEFERRED_TARGETS.lock();
    if !list.contains(&at) {
        list.push(at);
    }
}

fn is_deferred_enable_failed(at: usize) -> bool {
    FAILED_DEFERRED_TARGETS.lock().contains(&at)
}

#[inline(never)]
fn finish() {
    let list = BATCH.with(|b| b.borrow_mut().take()).unwrap_or_default();
    if list.is_empty() {
        return;
    }
    assert_no_locks_held("detour::finish");
    // Warm Wine detection before acquiring HOOK_LOCK so hook::freeze() never calls
    // GetModuleHandleA/GetProcAddress while holding HOOK_LOCK.
    let _ = crate::sys::wine::is_wine();
    let _g = hook_lock();
    let at: Vec<usize> = list.iter().map(|d| d.at).collect();
    // Made before the pause: nothing may allocate while the other threads are stopped.
    let mut failed: Vec<Option<retour::Error>> = Vec::with_capacity(list.len());
    let paused = {
        let guard = crate::sys::hook::freeze(&at);
        let paused = guard.is_some();
        for d in &list {
            // SAFETY: Each `d.hook` is a permanent `GenericDetour<T>` paired with its `enable_one::<T>`,
            // and `hook_lock()` is held while threads are paused.
            let res = unsafe { (d.enable)(d.hook) };
            failed.push(res.err());
        }
        paused
    };
    let mut n = 0;
    for (d, e) in list.iter().zip(failed) {
        match e {
            Some(e) => {
                record_deferred_enable_failed(d.at);
                log!("{} enable failed: {e}", d.name);
            }
            None => n += 1,
        }
    }
    if paused {
        log!(
            "hooks: {n} of {} enabled with the game's threads paused once",
            list.len()
        );
    } else {
        log!("hooks: {n} of {} enabled", list.len());
    }
}

/// A detour not made: already there (`None`), or retour's reason.
#[inline(never)]
fn untouched(tag: &str, label: &str, why: Option<&retour::Error>) -> Armed {
    match why {
        None => log!("{tag} {label} already hooked"),
        Some(e) => log!("{tag} {label} not hooked: {e}"),
    }
    Armed::Untouched
}

/// Enables a detour just made on the function at `at` (with the other threads paused
/// when `freeze`), under the hook lock the caller holds.
#[inline(never)]
fn enable(
    on: &dyn Fn() -> retour::Result<()>,
    at: usize,
    freeze: bool,
    tag: &str,
    label: &str,
) -> Armed {
    let enabled = if freeze { frozen(at, on) } else { on() };
    match enabled {
        Ok(()) => Armed::Hooked,
        Err(e) => {
            log!("{tag} {label} enable failed: {e}");
            Armed::Failed
        }
    }
}

/// `try_arm` without freezing: whether the detour is in place now.
#[inline]
pub fn arm<T>(
    slot: &OnceLock<GenericDetour<T>>,
    target: T,
    detour: T,
    tag: &str,
    label: &str,
) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    try_arm_inner(slot, target, detour, tag, label, false, false) == Armed::Hooked
}

/// `arm` for a function known by its address.
#[inline]
pub fn arm_at<T>(
    slot: &OnceLock<GenericDetour<T>>,
    addr: usize,
    detour: T,
    tag: &str,
    label: &str,
) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if addr == 0 {
        return false;
    }
    // SAFETY: Caller guarantees non-zero `addr` points to a function matching `T`'s ABI.
    let target: T = unsafe { T::from_ptr(addr as *const ()) };
    arm(slot, target, detour, tag, label)
}

/// Where a group of hooks finds its functions: an export list (read as the module
/// loads, before the game runs in it), or a module already loaded (the game may be
/// running in it: other threads are paused while each prologue is written).
pub enum Source<'a> {
    /// Export table read during module load before game threads execute in it.
    Exports(&'a [Export]),
    /// Resolver callback for an already-loaded module whose threads may be running.
    Loaded(&'a dyn Fn(&std::ffi::CStr) -> Option<usize>),
}

impl Source<'_> {
    /// `name`'s address (a missing export is logged).
    #[inline(never)]
    pub fn addr(&self, tag: &str, name: &std::ffi::CStr) -> Option<usize> {
        match self {
            Source::Exports(exports) => {
                export_addr(exports, tag, name.to_str().unwrap_or("")).map(|a| a as usize)
            }
            Source::Loaded(find) => find(name),
        }
    }
}

/// Arms `detour` on `name` from `src` into `slot`: 1 when hooked.
#[inline]
pub fn arm_from<T>(
    src: &Source,
    slot: &OnceLock<GenericDetour<T>>,
    name: &std::ffi::CStr,
    detour: T,
    tag: &str,
) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    let Some(a) = src.addr(tag, name) else {
        return 0;
    };
    // SAFETY: `src.addr` returned an exported/loaded function address matching `T`'s ABI.
    let target: T = unsafe { T::from_ptr(a as *const ()) };
    usize::from(
        try_arm_inner(
            slot,
            target,
            detour,
            tag,
            name.to_str().unwrap_or(""),
            matches!(src, Source::Loaded(_)),
            false,
        ) == Armed::Hooked,
    )
}

/// Finds the export `name` and hands its address to `install`: 1 when that hooked it.
#[inline]
pub fn hook_one(
    exports: &[Export],
    tag: &str,
    name: &str,
    install: impl FnOnce(*const ()) -> bool,
) -> usize {
    export_addr(exports, tag, name).map_or(0, |a| usize::from(install(a)))
}

/// The export `name`'s address, or a log line saying there's none.
#[inline(never)]
pub fn export_addr(exports: &[Export], tag: &str, name: &str) -> Option<*const ()> {
    let Some(export) = exports.iter().find(|e| e.name == name) else {
        log!("{tag} {name} not exported");
        return None;
    };
    Some(export.addr)
}

#[cfg(test)]
mod tests {
    use super::*;

    type F = extern "system" fn(u64, u64, u64) -> u64;

    /// Long enough a prologue for a detour, with no jump back into it.
    #[inline(never)]
    extern "system" fn target(a: u64, b: u64, c: u64) -> u64 {
        let (a, b, c) = (
            std::hint::black_box(a),
            std::hint::black_box(b),
            std::hint::black_box(c),
        );
        a.wrapping_mul(1_000_003).wrapping_add(b.rotate_left(7)) ^ c.wrapping_mul(31)
    }

    static SLOT: OnceLock<GenericDetour<F>> = OnceLock::new();

    extern "system" fn doubled(a: u64, b: u64, c: u64) -> u64 {
        SLOT.get().unwrap().call(a, b, c).wrapping_mul(2)
    }

    #[inline(never)]
    extern "system" fn other(a: u64, b: u64, c: u64) -> u64 {
        let (a, b, c) = (
            std::hint::black_box(a),
            std::hint::black_box(b),
            std::hint::black_box(c),
        );
        a.wrapping_mul(7_000_001).wrapping_sub(b.rotate_right(5)) ^ c.wrapping_mul(17)
    }

    static OTHER: OnceLock<GenericDetour<F>> = OnceLock::new();

    extern "system" fn tripled(a: u64, b: u64, c: u64) -> u64 {
        OTHER.get().unwrap().call(a, b, c).wrapping_mul(3)
    }

    /// Inside `batch`, a frozen arm is enabled at the end, not before.
    #[test]
    fn a_batch_enables_at_its_end() {
        let f = other as F;
        let want = other(3, 4, 5);
        let armed = batch(|| {
            let a = try_arm(&OTHER, f, tripled as F, "test", "other", true);
            if a == Armed::Hooked {
                assert_eq!(std::hint::black_box(f)(3, 4, 5), want, "not enabled yet");
            }
            a
        });
        if armed == Armed::Hooked {
            assert_eq!(std::hint::black_box(f)(3, 4, 5), want.wrapping_mul(3));
        }
        assert!(BATCH.with(|b| b.borrow().is_none()));
    }

    #[test]
    fn a_slot_is_armed_once() {
        let f = target as F;
        let want = target(3, 4, 5);
        let first = try_arm(&SLOT, f, doubled as F, "test", "target", false);
        assert_ne!(first, Armed::Failed);
        if first == Armed::Hooked {
            assert_eq!(std::hint::black_box(f)(3, 4, 5), want.wrapping_mul(2));
            assert_eq!(
                try_arm(&SLOT, f, doubled as F, "test", "target", true),
                Armed::Untouched,
                "taken"
            );
        }
        assert!(!arm_at(&SLOT, 0, doubled as F, "test", "nothing"));
        assert_eq!(hook_one(&[], "test", "missing", |_| true), 0);
    }

    #[inline(never)]
    extern "system" fn slot_target(a: u64, b: u64, c: u64) -> u64 {
        let (a, b, c) = (
            std::hint::black_box(a),
            std::hint::black_box(b),
            std::hint::black_box(c),
        );
        a.wrapping_mul(3_000_007).wrapping_add(b.rotate_left(3)) ^ c.wrapping_mul(13)
    }

    static DETOUR_SLOT: DetourSlot<F> = DetourSlot::new();

    extern "system" fn quadrupled(a: u64, b: u64, c: u64) -> u64 {
        DETOUR_SLOT
            .call_or(0, |hook| hook.call(a, b, c))
            .wrapping_mul(4)
    }

    #[test]
    fn detour_slot_handles_unarmed_fallback_and_armed_calls() {
        let empty: DetourSlot<F> = DetourSlot::new();
        assert!(!empty.is_armed());
        assert_eq!(empty.call_or(99, |h| h.call(1, 2, 3)), 99);
        assert_eq!(empty.call_or_default(|h| h.call(1, 2, 3)), 0);
        assert_eq!(
            empty.try_arm_at(0, quadrupled as F, "test", "null", false),
            Armed::Untouched
        );

        let f = slot_target as F;
        let want = slot_target(2, 3, 4);
        let armed = DETOUR_SLOT.try_arm(f, quadrupled as F, "test", "slot_target", false);
        assert_ne!(armed, Armed::Failed);
        if armed == Armed::Hooked {
            assert!(DETOUR_SLOT.is_armed());
            assert_eq!(std::hint::black_box(f)(2, 3, 4), want.wrapping_mul(4));
        }
    }

    #[inline(never)]
    extern "system" fn deferred_target(a: u64, b: u64, c: u64) -> u64 {
        let (a, b, c) = (
            std::hint::black_box(a),
            std::hint::black_box(b),
            std::hint::black_box(c),
        );
        a.wrapping_mul(5_000_011).wrapping_add(b.rotate_left(11)) ^ c.wrapping_mul(29)
    }

    static DEFERRED_SLOT: OnceLock<GenericDetour<F>> = OnceLock::new();

    extern "system" fn quintupled(a: u64, b: u64, c: u64) -> u64 {
        DEFERRED_SLOT
            .get()
            .map_or(0, |h| h.call(a, b, c))
            .wrapping_mul(5)
    }

    #[test]
    fn defer_enable_queues_inside_batch_and_returns_false_outside() {
        let f = deferred_target as F;
        let want = deferred_target(4, 5, 6);
        // SAFETY: `f` and `quintupled` are valid test functions with matching ABI.
        let Ok(detour) = (unsafe { GenericDetour::new(f, quintupled as F) }) else {
            return;
        };
        assert!(DEFERRED_SLOT.set(detour).is_ok());
        let Some(hook) = DEFERRED_SLOT.get() else {
            panic!("slot just populated");
        };
        let addr = f as *const () as usize;
        assert!(!defer_enable(addr, hook, "test", "deferred_target"));
        assert_eq!(std::hint::black_box(f)(4, 5, 6), want);

        batch(|| {
            assert!(defer_enable(addr, hook, "test", "deferred_target"));
            assert_eq!(
                std::hint::black_box(f)(4, 5, 6),
                want,
                "not enabled until batch finishes"
            );
        });
        assert_eq!(std::hint::black_box(f)(4, 5, 6), want.wrapping_mul(5));
        assert!(BATCH.with(|b| b.borrow().is_none()));
    }

    #[test]
    #[should_panic(expected = "callout under lock")]
    fn try_arm_rejects_callout_while_holding_lock() {
        static BLOCKED_SLOT: OnceLock<GenericDetour<F>> = OnceLock::new();
        let _held = crate::sys::lock_order::enter(
            crate::sys::lock_order::LockLevel::SwappedTable,
            "test.swapped",
        );
        let _ = try_arm(
            &BLOCKED_SLOT,
            target as F,
            doubled as F,
            "test",
            "blocked",
            false,
        );
    }

    #[cfg(windows)]
    #[inline(never)]
    extern "system" fn rewrap_target(a: u64, b: u64, c: u64) -> u64 {
        let (a, b, c) = (
            std::hint::black_box(a),
            std::hint::black_box(b),
            std::hint::black_box(c),
        );
        a.wrapping_mul(9_000_017).wrapping_add(b.rotate_left(5)) ^ c.wrapping_mul(19)
    }

    #[cfg(windows)]
    static REWRAP_SLOT: RewrapSlot<F> = RewrapSlot::new();
    #[cfg(windows)]
    static REWRAP_THIRD: OnceLock<GenericDetour<F>> = OnceLock::new();
    #[cfg(windows)]
    static REWRAP_INNER_HITS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    #[cfg(windows)]
    static REWRAP_THIRD_HITS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    #[cfg(windows)]
    thread_local! {
        static REWRAP_IN_OUTER: Cell<bool> = const { Cell::new(false) };
    }

    #[cfg(windows)]
    extern "system" fn rewrap_inner(a: u64, b: u64, c: u64) -> u64 {
        if REWRAP_IN_OUTER.with(|f| f.get()) {
            return REWRAP_SLOT.call_real(0, |h| h.call(a, b, c));
        }
        REWRAP_INNER_HITS.fetch_add(1, Ordering::Relaxed);
        REWRAP_SLOT
            .call_real(0, |h| h.call(a, b, c))
            .wrapping_add(10)
    }

    #[cfg(windows)]
    extern "system" fn rewrap_third_party(a: u64, b: u64, c: u64) -> u64 {
        REWRAP_THIRD_HITS.fetch_add(1, Ordering::Relaxed);
        if a == 0 {
            return 999;
        }
        REWRAP_THIRD
            .get()
            .map_or(0, |h| h.call(a, b, c))
            .wrapping_add(100)
    }

    #[cfg(windows)]
    extern "system" fn rewrap_outer(a: u64, b: u64, c: u64) -> u64 {
        if a == 0 {
            return REWRAP_SLOT
                .call_real(0, |h| h.call(a, b, c))
                .wrapping_add(10);
        }
        with_reentry_guard(&REWRAP_IN_OUTER, || {
            REWRAP_SLOT.call_chained(0, |h| h.call(a, b, c))
        })
    }

    #[cfg(windows)]
    #[test]
    fn rewrap_slot_bypasses_third_party_for_own_and_chains_for_other() {
        let f = rewrap_target as F;
        let base_local = rewrap_target(0, 2, 3);
        let base_ext = rewrap_target(7, 2, 3);
        if !REWRAP_SLOT.arm(f, rewrap_inner as F, "test", "rewrap_target") {
            return;
        }
        assert!(REWRAP_SLOT.is_armed());
        assert!(!REWRAP_SLOT.is_outer_armed());
        assert!(!REWRAP_SLOT.is_overwritten());
        assert_eq!(
            std::hint::black_box(f)(0, 2, 3),
            base_local.wrapping_add(10)
        );

        // Simulate a late-loaded third-party DLL overwriting our prologue.
        let third_armed = try_arm(
            &REWRAP_THIRD,
            f,
            rewrap_third_party as F,
            "test",
            "third_party",
            false,
        );
        if third_armed != Armed::Hooked {
            return;
        }
        assert!(REWRAP_SLOT.is_overwritten());
        assert_eq!(std::hint::black_box(f)(0, 2, 3), 999);

        // Cooperatively re-wrap on top of the third-party patch.
        let rewrapped =
            batch(|| REWRAP_SLOT.rewrap_if_overwritten(rewrap_outer as F, "test", "rewrap_target"));
        assert!(rewrapped);
        assert!(REWRAP_SLOT.is_outer_armed());
        assert!(!REWRAP_SLOT.is_overwritten());

        let inner_before = REWRAP_INNER_HITS.load(Ordering::Relaxed);
        let third_before = REWRAP_THIRD_HITS.load(Ordering::Relaxed);

        // Local/PeerParty traffic (`a == 0`) bypasses the third-party blocker.
        assert_eq!(
            std::hint::black_box(f)(0, 2, 3),
            base_local.wrapping_add(10)
        );
        assert_eq!(REWRAP_THIRD_HITS.load(Ordering::Relaxed), third_before);

        // External traffic (`a != 0`) chains through the third-party hook without
        // double-running PeerParty's inner detour.
        assert_eq!(std::hint::black_box(f)(7, 2, 3), base_ext.wrapping_add(100));
        assert_eq!(REWRAP_THIRD_HITS.load(Ordering::Relaxed), third_before + 1);
        assert_eq!(REWRAP_INNER_HITS.load(Ordering::Relaxed), inner_before);
    }
}
#[cfg(test)]
#[path = "detour_tests.rs"]
mod detour_tests;
