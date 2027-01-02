//! Lock-free fast-path dispatch, handle, and per-queue submit tables shared between
//! `vk_layer` (Linux) and `hook_video` (Windows).
//!
//! Vulkan hot paths (`vkQueueSubmit*`, `vkQueuePresentKHR`, `vkAcquireNextImage*KHR`)
//! execute thousands of times per second across multiple threads. These fixed-capacity
//! inline tables resolve the common case (<= 8 live devices or queues) without acquiring
//! any `RwLock` or hashing into a `HashMap`, spilling transparently into a non-poisoning
//! `RwLock<HashMap<..>>` overflow map only when an application exceeds inline capacity
//! (or passes a `0` sentinel key).

use std::collections::HashMap;
use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering, fence};
use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
};

use crate::vk_ffi::{
    PfnVkAllocateCommandBuffers, PfnVkAllocateMemory, PfnVkBeginCommandBuffer,
    PfnVkBindImageMemory, PfnVkCmdCopyImage, PfnVkCmdPipelineBarrier, PfnVkCreateCommandPool,
    PfnVkCreateFence, PfnVkCreateImage, PfnVkCreateSemaphore, PfnVkDestroyCommandPool,
    PfnVkDestroyFence, PfnVkDestroyImage, PfnVkDestroySemaphore, PfnVkDeviceWaitIdle,
    PfnVkEndCommandBuffer, PfnVkFreeMemory, PfnVkGetDeviceProcAddr, PfnVkGetFenceFdKHR,
    PfnVkGetFenceStatus, PfnVkGetImageDrmFormatModifierPropertiesEXT,
    PfnVkGetImageMemoryRequirements, PfnVkGetImageSubresourceLayout, PfnVkGetInstanceProcAddr,
    PfnVkGetMemoryFdKHR, PfnVkQueueSubmit, PfnVkResetCommandBuffer, PfnVkResetFences,
    PfnVkVoidFunction, VkDevice, VkInstance, raw,
};

/// Default inline slot count for lock-free per-`VkQueue` tables.
pub const FAST_QUEUE_SLOTS: usize = 8;

/// Default inline slot count for lock-free per-`VkDevice` dispatch tables.
pub const FAST_DEVICE_SLOTS: usize = 8;

/// Acquires `m`, recovering the inner value if a prior holder panicked.
///
/// Soundness: every `Mutex` in this module is `Mutex<()>` (no protected Rust state to
/// leave half-mutated on unwind).
#[inline]
fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Acquires a shared read lock on `rw`, recovering from poison.
///
/// Soundness: writers in this module only mutate `HashMap` entries and seqlock slots
/// whose `seq` counter returns to even on every individual slot write, so table
/// invariants hold even if a caller-supplied predicate panics (see `retain_values`).
#[inline]
fn read_unpoison<T>(rw: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    rw.read().unwrap_or_else(PoisonError::into_inner)
}

/// Acquires an exclusive write lock on `rw`, recovering from poison.
///
/// Soundness: see [`read_unpoison`]. Call sites that invoke a user closure while
/// mutating an overflow `HashMap` sync `overflow_len` via a drop guard so the cached
/// length stays accurate even on unwind.
#[inline]
fn write_unpoison<T>(rw: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    rw.write().unwrap_or_else(PoisonError::into_inner)
}

/// Ensures `overflow_len` is synchronized with `map.len()` even if a closure panics.
struct OverflowLenGuard<'a, V> {
    len: &'a AtomicUsize,
    map: RwLockWriteGuard<'a, HashMap<usize, V>>,
}

impl<V> Drop for OverflowLenGuard<'_, V> {
    fn drop(&mut self) {
        self.len.store(self.map.len(), Ordering::Release);
    }
}

/// Seqlock-protected `(key, val)` inline slot for `FastHandleMap`.
struct HandleSlot {
    /// Even = quiescent; odd = writer active. Incremented before and after every mutation
    /// so lock-free readers never observe a torn `(key, val)` pair across slot reuse.
    seq: AtomicUsize,
    /// `0` means empty; any non-zero value is a live handle key.
    key: AtomicUsize,
    val: AtomicUsize,
}

impl HandleSlot {
    const fn empty() -> Self {
        Self {
            seq: AtomicUsize::new(0),
            key: AtomicUsize::new(0),
            val: AtomicUsize::new(0),
        }
    }

    /// Writes `(key, val)` while the caller holds the table's overflow write lock.
    #[inline]
    fn write_locked(&self, key: usize, val: usize) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.key.store(key, Ordering::Relaxed);
        self.val.store(val, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }
}

/// Lock-free `usize -> usize` handle map (e.g. `VkQueue -> VkDevice`) with `N` inline
/// seqlock slots and a non-poisoning `RwLock<HashMap<usize, usize>>` overflow fallback.
pub struct FastHandleMap<const N: usize> {
    slots: [HandleSlot; N],
    overflow_len: AtomicUsize,
    overflow: OnceLock<RwLock<HashMap<usize, usize>>>,
}

impl<const N: usize> Default for FastHandleMap<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> FastHandleMap<N> {
    /// Creates an empty `FastHandleMap` suitable for `static` initialization.
    pub const fn new() -> Self {
        Self {
            slots: [const { HandleSlot::empty() }; N],
            overflow_len: AtomicUsize::new(0),
            overflow: OnceLock::new(),
        }
    }

    fn overflow(&self) -> &RwLock<HashMap<usize, usize>> {
        self.overflow.get_or_init(|| RwLock::new(HashMap::new()))
    }

    /// Looks up `key` without taking any lock on the common inline path.
    #[inline]
    pub fn get(&self, key: usize) -> Option<usize> {
        let mut saw_torn = false;
        if key != 0 {
            for slot in &self.slots {
                let s1 = slot.seq.load(Ordering::Acquire);
                if (s1 & 1) != 0 {
                    saw_torn = true;
                    continue;
                }
                let k = slot.key.load(Ordering::Relaxed);
                let v = slot.val.load(Ordering::Relaxed);
                fence(Ordering::Acquire);
                let s2 = slot.seq.load(Ordering::Relaxed);
                if s1 != s2 {
                    saw_torn = true;
                    continue;
                }
                if k == key {
                    return Some(v);
                }
            }
        }
        if saw_torn || key == 0 || self.overflow_len.load(Ordering::Acquire) > 0 {
            return self.get_slow(key);
        }
        None
    }

    #[cold]
    fn get_slow(&self, key: usize) -> Option<usize> {
        let map = read_unpoison(self.overflow());
        if key != 0 {
            for slot in &self.slots {
                if slot.key.load(Ordering::Relaxed) == key {
                    return Some(slot.val.load(Ordering::Relaxed));
                }
            }
        }
        map.get(&key).copied()
    }

    /// Inserts or updates `key -> val`.
    pub fn insert(&self, key: usize, val: usize) {
        let mut map = write_unpoison(self.overflow());
        if key != 0 {
            for slot in &self.slots {
                if slot.key.load(Ordering::Relaxed) == key {
                    slot.write_locked(key, val);
                    return;
                }
            }
            if let Some(entry) = map.get_mut(&key) {
                *entry = val;
                return;
            }
            for slot in &self.slots {
                if slot.key.load(Ordering::Relaxed) == 0 {
                    slot.write_locked(key, val);
                    return;
                }
            }
        }
        map.insert(key, val);
        self.overflow_len.store(map.len(), Ordering::Release);
    }

    /// Removes `key` from either the inline table or overflow map.
    pub fn remove(&self, key: usize) {
        let mut map = write_unpoison(self.overflow());
        if key != 0 {
            for slot in &self.slots {
                if slot.key.load(Ordering::Relaxed) == key {
                    slot.write_locked(0, 0);
                    return;
                }
            }
        }
        if map.remove(&key).is_some() {
            self.overflow_len.store(map.len(), Ordering::Release);
        }
    }

    /// Retains only entries whose value satisfies `keep` (e.g. removing all queues owned
    /// by a destroyed `VkDevice`).
    pub fn retain_values(&self, keep: impl Fn(usize) -> bool) {
        let mut guard = OverflowLenGuard {
            len: &self.overflow_len,
            map: write_unpoison(self.overflow()),
        };
        for slot in &self.slots {
            if slot.key.load(Ordering::Relaxed) != 0 && !keep(slot.val.load(Ordering::Relaxed)) {
                slot.write_locked(0, 0);
            }
        }
        guard.map.retain(|_, v| keep(*v));
    }

    /// Returns `true` when `key` currently occupies an inline fast-path slot.
    pub fn is_in_fast_table(&self, key: usize) -> bool {
        if key == 0 {
            return false;
        }
        let _map = read_unpoison(self.overflow());
        self.slots
            .iter()
            .any(|slot| slot.key.load(Ordering::Relaxed) == key)
    }

    /// Clears all inline slots and overflow entries.
    pub fn clear(&self) {
        let mut map = write_unpoison(self.overflow());
        for slot in &self.slots {
            if slot.key.load(Ordering::Relaxed) != 0 {
                slot.write_locked(0, 0);
            }
        }
        map.clear();
        self.overflow_len.store(0, Ordering::Release);
    }
}

/// Seqlock-protected per-device dispatch slot holding `M` function pointers (`usize`).
struct DispatchSlot<const M: usize> {
    seq: AtomicUsize,
    key: AtomicUsize,
    fns: [AtomicUsize; M],
}

impl<const M: usize> DispatchSlot<M> {
    const fn empty() -> Self {
        Self {
            seq: AtomicUsize::new(0),
            key: AtomicUsize::new(0),
            fns: [const { AtomicUsize::new(0) }; M],
        }
    }

    #[inline]
    fn set_fn_locked(&self, key: usize, idx: usize, pfn: usize) {
        let Some(slot_fn) = self.fns.get(idx) else {
            return;
        };
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.key.store(key, Ordering::Relaxed);
        slot_fn.store(pfn, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    #[inline]
    fn clear_locked(&self) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.key.store(0, Ordering::Relaxed);
        for slot_fn in &self.fns {
            slot_fn.store(0, Ordering::Relaxed);
        }
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }
}

/// Lock-free Vulkan dispatch table mapping `Option<VkDevice> -> Pfn` across `M` entry
/// points, with `N` inline per-device slots, an atomic global fallback table, and a
/// non-poisoning overflow map for devices beyond `N`.
pub struct FastDispatchTable<const N: usize, const M: usize> {
    global: [AtomicUsize; M],
    slots: [DispatchSlot<M>; N],
    overflow_len: AtomicUsize,
    overflow: OnceLock<RwLock<HashMap<usize, [usize; M]>>>,
}

impl<const N: usize, const M: usize> Default for FastDispatchTable<N, M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize, const M: usize> FastDispatchTable<N, M> {
    /// Creates an empty dispatch table suitable for `static` initialization.
    pub const fn new() -> Self {
        Self {
            global: [const { AtomicUsize::new(0) }; M],
            slots: [const { DispatchSlot::empty() }; N],
            overflow_len: AtomicUsize::new(0),
            overflow: OnceLock::new(),
        }
    }

    fn overflow(&self) -> &RwLock<HashMap<usize, [usize; M]>> {
        self.overflow.get_or_init(|| RwLock::new(HashMap::new()))
    }

    /// Loads the global/loader fallback function pointer at `idx`.
    #[inline]
    pub fn get_global(&self, idx: usize) -> usize {
        self.global
            .get(idx)
            .map_or(0, |a| a.load(Ordering::Acquire))
    }

    /// Stores the global/loader fallback function pointer at `idx`.
    #[inline]
    pub fn set_global(&self, idx: usize, pfn: usize) {
        if let Some(a) = self.global.get(idx) {
            a.store(pfn, Ordering::Release);
        }
    }

    /// Records `pfn` at `idx`: when `dev` is `None`, updates the global fallback
    /// unconditionally; when `dev` is `Some(d)`, records `pfn` in `d`'s per-device
    /// dispatch entry and seeds the global fallback only if currently empty (`0`).
    pub fn set(&self, dev: Option<usize>, idx: usize, pfn: usize) {
        let Some(d) = dev else {
            self.set_global(idx, pfn);
            return;
        };
        if let Some(a) = self.global.get(idx) {
            let _ = a.compare_exchange(0, pfn, Ordering::AcqRel, Ordering::Acquire);
        }
        let mut map = write_unpoison(self.overflow());
        if d != 0 {
            for slot in &self.slots {
                if slot.key.load(Ordering::Relaxed) == d {
                    slot.set_fn_locked(d, idx, pfn);
                    return;
                }
            }
            if let Some(entry) = map.get_mut(&d) {
                if let Some(cell) = entry.get_mut(idx) {
                    *cell = pfn;
                }
                return;
            }
            for slot in &self.slots {
                if slot.key.load(Ordering::Relaxed) == 0 {
                    slot.set_fn_locked(d, idx, pfn);
                    return;
                }
            }
        }
        let entry = map.entry(d).or_insert([0; M]);
        if let Some(cell) = entry.get_mut(idx) {
            *cell = pfn;
        }
        self.overflow_len.store(map.len(), Ordering::Release);
    }

    /// Resolves the function pointer at `idx` for `dev` (per-device driver pointer when
    /// present and non-zero, otherwise global fallback), lock-free on the common path.
    #[inline]
    pub fn get(&self, dev: Option<usize>, idx: usize) -> usize {
        if let Some(d) = dev {
            let mut saw_torn = false;
            if d != 0 {
                for slot in &self.slots {
                    let s1 = slot.seq.load(Ordering::Acquire);
                    if (s1 & 1) != 0 {
                        saw_torn = true;
                        continue;
                    }
                    let k = slot.key.load(Ordering::Relaxed);
                    let pfn = slot.fns.get(idx).map_or(0, |f| f.load(Ordering::Relaxed));
                    fence(Ordering::Acquire);
                    let s2 = slot.seq.load(Ordering::Relaxed);
                    if s1 != s2 {
                        saw_torn = true;
                        continue;
                    }
                    if k == d {
                        return if pfn != 0 { pfn } else { self.get_global(idx) };
                    }
                }
            }
            if saw_torn || d == 0 || self.overflow_len.load(Ordering::Acquire) > 0 {
                return self.get_slow(d, idx);
            }
        }
        self.get_global(idx)
    }

    #[cold]
    fn get_slow(&self, d: usize, idx: usize) -> usize {
        let map = read_unpoison(self.overflow());
        if d != 0 {
            for slot in &self.slots {
                if slot.key.load(Ordering::Relaxed) == d {
                    let pfn = slot.fns.get(idx).map_or(0, |f| f.load(Ordering::Relaxed));
                    return if pfn != 0 { pfn } else { self.get_global(idx) };
                }
            }
        }
        if let Some(&pfn) = map.get(&d).and_then(|entry| entry.get(idx))
            && pfn != 0
        {
            return pfn;
        }
        self.get_global(idx)
    }

    /// Removes `dev`'s per-device dispatch entry and frees its inline slot for reuse.
    pub fn remove_device(&self, dev: usize) {
        let mut map = write_unpoison(self.overflow());
        if dev != 0 {
            for slot in &self.slots {
                if slot.key.load(Ordering::Relaxed) == dev {
                    slot.clear_locked();
                    return;
                }
            }
        }
        if map.remove(&dev).is_some() {
            self.overflow_len.store(map.len(), Ordering::Release);
        }
    }

    /// Returns `true` when `dev` currently occupies an inline fast-path slot.
    pub fn is_in_fast_table(&self, dev: usize) -> bool {
        if dev == 0 {
            return false;
        }
        let _map = read_unpoison(self.overflow());
        self.slots
            .iter()
            .any(|slot| slot.key.load(Ordering::Relaxed) == dev)
    }

    /// Clears all global entries, inline slots, and overflow entries.
    pub fn clear(&self) {
        let mut map = write_unpoison(self.overflow());
        for g in &self.global {
            g.store(0, Ordering::Release);
        }
        for slot in &self.slots {
            if slot.key.load(Ordering::Relaxed) != 0 {
                slot.clear_locked();
            }
        }
        map.clear();
        self.overflow_len.store(0, Ordering::Release);
    }
}

/// Cached downstream `vkQueueSubmit*` function pointers stored alongside a `FastQueueSlot`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FastQueueFns {
    /// Raw `vkQueueSubmit` function pointer (`0` when unset).
    pub submit: usize,
    /// Raw `vkQueueSubmit2` function pointer (`0` when unset).
    pub submit2: usize,
    /// Raw `vkQueueSubmit2KHR` function pointer (`0` when unset).
    pub submit2_khr: usize,
}

/// Cache-line-aligned lock-free fast-path slot for a live `VkQueue`.
///
/// Aligning each slot to 64 bytes prevents false sharing between independent queues
/// (e.g. graphics vs. async compute/transfer) on the `vkQueueSubmit*` hot path.
#[repr(align(64))]
pub struct FastQueueSlot {
    /// `0` means empty; any non-zero value is a live `VkQueue` handle (`queue as usize`).
    queue: AtomicUsize,
    /// Owning device key (`0` when untracked), used for `set_owner_active`,
    /// `clear_owner`, and `with_owner_locks`.
    owner: AtomicUsize,
    /// Mirrors whether the owning device currently has an active virtual swapchain.
    active: AtomicBool,
    /// Cached Vulkan queue family index (`u32::MAX` = unset).
    queue_family: AtomicU32,
    /// Cached downstream `vkQueueSubmit` function pointer (`0` = `None`).
    fn_submit: AtomicUsize,
    /// Cached downstream `vkQueueSubmit2` function pointer (`0` = `None`).
    fn_submit2: AtomicUsize,
    /// Cached downstream `vkQueueSubmit2KHR` function pointer (`0` = `None`).
    fn_submit2_khr: AtomicUsize,
    /// Per-queue mutex serializing submissions while a virtual swapchain is active.
    lock: Mutex<()>,
}

impl FastQueueSlot {
    const fn empty() -> Self {
        Self {
            queue: AtomicUsize::new(0),
            owner: AtomicUsize::new(0),
            active: AtomicBool::new(false),
            queue_family: AtomicU32::new(u32::MAX),
            fn_submit: AtomicUsize::new(0),
            fn_submit2: AtomicUsize::new(0),
            fn_submit2_khr: AtomicUsize::new(0),
            lock: Mutex::new(()),
        }
    }

    /// Returns whether the owning device currently has an active virtual swapchain.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Returns the cached Vulkan queue family index (`None` when unset).
    #[inline]
    pub fn queue_family(&self) -> Option<u32> {
        let family = self.queue_family.load(Ordering::Acquire);
        (family != u32::MAX).then_some(family)
    }

    /// Cached downstream `vkQueueSubmit` function pointer (`null` when unset).
    #[inline]
    pub fn fn_submit_ptr(&self) -> *const () {
        std::ptr::with_exposed_provenance(self.fn_submit.load(Ordering::Relaxed))
    }

    /// Cached downstream `vkQueueSubmit2` function pointer (`null` when unset).
    #[inline]
    pub fn fn_submit2_ptr(&self) -> *const () {
        std::ptr::with_exposed_provenance(self.fn_submit2.load(Ordering::Relaxed))
    }

    /// Cached downstream `vkQueueSubmit2KHR` function pointer (`null` when unset).
    #[inline]
    pub fn fn_submit2_khr_ptr(&self) -> *const () {
        std::ptr::with_exposed_provenance(self.fn_submit2_khr.load(Ordering::Relaxed))
    }

    /// Acquires this queue's submit mutex (recovering from poison so a caught FFI panic
    /// cannot permanently wedge the queue).
    #[inline]
    pub fn lock(&self) -> MutexGuard<'_, ()> {
        lock_unpoison(&self.lock)
    }
}

/// Handle to a per-queue submit mutex from either an inline fast slot or the overflow map.
pub enum QueueLock<'a> {
    /// Borrowed mutex stored in an inline cache-line-aligned fast slot.
    Fast(&'a Mutex<()>),
    /// Cloned `Arc` mutex stored in the overflow map.
    Overflow(Arc<Mutex<()>>),
}

impl QueueLock<'_> {
    /// Acquires the underlying per-queue submit mutex (non-poisoning).
    #[inline]
    pub fn lock(&self) -> MutexGuard<'_, ()> {
        match self {
            Self::Fast(m) => lock_unpoison(m),
            Self::Overflow(m) => lock_unpoison(m),
        }
    }

    /// Returns `true` when two `QueueLock` handles refer to the exact same mutex instance.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        let a: *const Mutex<()> = match self {
            Self::Fast(m) => *m,
            Self::Overflow(m) => Arc::as_ptr(m),
        };
        let b: *const Mutex<()> = match other {
            Self::Fast(m) => *m,
            Self::Overflow(m) => Arc::as_ptr(m),
        };
        std::ptr::eq(a, b)
    }
}

struct OverflowQueueEntry {
    owner: usize,
    lock: Arc<Mutex<()>>,
}

/// Lock-free per-`VkQueue` submit-lock and dispatch-cache table with `N` cache-line-aligned
/// inline slots and a non-poisoning overflow map.
///
/// # Lock ordering
/// Cold-path mutations and `with_owner_locks` acquire the internal `overflow` lock before
/// any per-queue mutex; callers must never acquire `overflow` (e.g. call `register`,
/// `ensure`, `clear_owner`, `remove_queues`, or `with_owner_locks`) while already holding
/// a per-queue mutex.
pub struct FastQueueSubmitTable<const N: usize> {
    slots: [FastQueueSlot; N],
    overflow_len: AtomicUsize,
    overflow: OnceLock<RwLock<HashMap<usize, OverflowQueueEntry>>>,
}

impl<const N: usize> Default for FastQueueSubmitTable<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> FastQueueSubmitTable<N> {
    /// Creates an empty queue table suitable for `static` initialization.
    pub const fn new() -> Self {
        Self {
            slots: [const { FastQueueSlot::empty() }; N],
            overflow_len: AtomicUsize::new(0),
            overflow: OnceLock::new(),
        }
    }

    fn overflow(&self) -> &RwLock<HashMap<usize, OverflowQueueEntry>> {
        self.overflow.get_or_init(|| RwLock::new(HashMap::new()))
    }

    /// Lock-free lookup of `queue` in the inline fast-path table.
    #[inline]
    pub fn fast_slot(&self, queue: usize) -> Option<&FastQueueSlot> {
        if queue == 0 {
            return None;
        }
        self.slots
            .iter()
            .find(|slot| slot.queue.load(Ordering::Acquire) == queue)
    }

    /// Returns `true` when `queue` currently occupies an inline fast-path slot.
    pub fn is_in_fast_table(&self, queue: usize) -> bool {
        self.fast_slot(queue).is_some()
    }

    /// Registers `queue` (if not already present) and returns its `QueueLock`.
    pub fn register(
        &self,
        queue: usize,
        owner: usize,
        active: bool,
        fns: FastQueueFns,
    ) -> QueueLock<'_> {
        let mut overflow = write_unpoison(self.overflow());
        if queue != 0 {
            for slot in &self.slots {
                if slot.queue.load(Ordering::Relaxed) == queue {
                    return QueueLock::Fast(&slot.lock);
                }
            }
        }
        if let Some(entry) = overflow.get(&queue) {
            return QueueLock::Overflow(Arc::clone(&entry.lock));
        }
        if queue != 0 {
            for slot in &self.slots {
                if slot.queue.load(Ordering::Relaxed) == 0 {
                    slot.owner.store(owner, Ordering::Relaxed);
                    slot.active.store(active, Ordering::Relaxed);
                    slot.fn_submit.store(fns.submit, Ordering::Relaxed);
                    slot.fn_submit2.store(fns.submit2, Ordering::Relaxed);
                    slot.fn_submit2_khr
                        .store(fns.submit2_khr, Ordering::Relaxed);
                    slot.queue.store(queue, Ordering::Release);
                    return QueueLock::Fast(&slot.lock);
                }
            }
        }
        let lock = Arc::new(Mutex::new(()));
        overflow.insert(
            queue,
            OverflowQueueEntry {
                owner,
                lock: Arc::clone(&lock),
            },
        );
        self.overflow_len.store(overflow.len(), Ordering::Release);
        QueueLock::Overflow(lock)
    }

    /// Ensures `queue` is registered in either the inline fast table or overflow map.
    pub fn ensure(&self, queue: usize, owner: usize, active: bool, fns: FastQueueFns) {
        if self.fast_slot(queue).is_some() {
            return;
        }
        if self.overflow_len.load(Ordering::Acquire) > 0
            && read_unpoison(self.overflow()).contains_key(&queue)
        {
            return;
        }
        let _ = self.register(queue, owner, active, fns);
    }

    /// Returns the `QueueLock` for `queue`, registering it on the cold path if absent.
    pub fn lock_for(
        &self,
        queue: usize,
        owner: usize,
        active: bool,
        fns: FastQueueFns,
    ) -> QueueLock<'_> {
        if let Some(slot) = self.fast_slot(queue) {
            return QueueLock::Fast(&slot.lock);
        }
        self.lock_for_slow(queue, owner, active, fns)
    }

    #[cold]
    fn lock_for_slow(
        &self,
        queue: usize,
        owner: usize,
        active: bool,
        fns: FastQueueFns,
    ) -> QueueLock<'_> {
        if self.overflow_len.load(Ordering::Acquire) > 0
            && let Some(entry) = read_unpoison(self.overflow()).get(&queue)
        {
            return QueueLock::Overflow(Arc::clone(&entry.lock));
        }
        self.register(queue, owner, active, fns)
    }

    /// Runs `f` while holding `queue`'s per-queue submit mutex (lock-free lookup on the
    /// common inline path).
    #[inline]
    pub fn with_lock<R>(&self, queue: usize, f: impl FnOnce() -> R) -> R {
        if let Some(slot) = self.fast_slot(queue) {
            let _guard = slot.lock();
            return f();
        }
        let lock = self.lock_for_slow(queue, 0, false, FastQueueFns::default());
        let _guard = lock.lock();
        f()
    }

    /// Updates the `active` (`has_virtual_swapchain`) flag on all inline slots owned by
    /// `owner`.
    pub fn set_owner_active(&self, owner: usize, active: bool) {
        let _overflow = write_unpoison(self.overflow());
        for slot in &self.slots {
            if slot.queue.load(Ordering::Relaxed) != 0
                && slot.owner.load(Ordering::Relaxed) == owner
            {
                slot.active.store(active, Ordering::Release);
            }
        }
    }

    /// Caches the Vulkan queue family index on `queue`'s inline fast slot if present.
    #[inline]
    pub fn set_queue_family(&self, queue: usize, family: u32) {
        if let Some(slot) = self.fast_slot(queue) {
            slot.queue_family.store(family, Ordering::Release);
        }
    }

    fn clear_fast_slot(slot: &FastQueueSlot) {
        slot.queue.store(0, Ordering::Release);
        slot.owner.store(0, Ordering::Relaxed);
        slot.active.store(false, Ordering::Relaxed);
        slot.queue_family.store(u32::MAX, Ordering::Relaxed);
        slot.fn_submit.store(0, Ordering::Relaxed);
        slot.fn_submit2.store(0, Ordering::Relaxed);
        slot.fn_submit2_khr.store(0, Ordering::Relaxed);
    }

    /// Removes specific queue handles from either the inline table or overflow map.
    pub fn remove_queues(&self, queues: &[usize]) {
        if queues.is_empty() {
            return;
        }
        let mut overflow = write_unpoison(self.overflow());
        let before = overflow.len();
        for &q in queues {
            let mut cleared_fast = false;
            if q != 0 {
                for slot in &self.slots {
                    if slot.queue.load(Ordering::Relaxed) == q {
                        Self::clear_fast_slot(slot);
                        cleared_fast = true;
                        break;
                    }
                }
            }
            if !cleared_fast {
                overflow.remove(&q);
            }
        }
        if overflow.len() != before {
            self.overflow_len.store(overflow.len(), Ordering::Release);
        }
    }

    /// Clears all inline slots and overflow entries owned by `owner` (e.g. on
    /// `vkDestroyDevice`), leaving other devices' queues untouched.
    pub fn clear_owner(&self, owner: usize) {
        let mut overflow = write_unpoison(self.overflow());
        for slot in &self.slots {
            if slot.queue.load(Ordering::Relaxed) != 0
                && slot.owner.load(Ordering::Relaxed) == owner
            {
                Self::clear_fast_slot(slot);
            }
        }
        let before = overflow.len();
        overflow.retain(|_, entry| entry.owner != owner);
        if overflow.len() != before {
            self.overflow_len.store(overflow.len(), Ordering::Release);
        }
    }

    /// Acquires all per-queue submit mutexes belonging to `owner` (inline slots in index
    /// order, then overflow entries in sorted queue-key order) before running `f`.
    pub fn with_owner_locks<R>(&self, owner: usize, f: impl FnOnce() -> R) -> R {
        let overflow = write_unpoison(self.overflow());
        let mut fast_guards: Vec<MutexGuard<'_, ()>> = Vec::with_capacity(N);
        for slot in &self.slots {
            if slot.queue.load(Ordering::Relaxed) != 0
                && slot.owner.load(Ordering::Relaxed) == owner
            {
                fast_guards.push(slot.lock());
            }
        }
        let mut entries: Vec<(usize, &Arc<Mutex<()>>)> = overflow
            .iter()
            .filter_map(|(&k, entry)| (entry.owner == owner).then_some((k, &entry.lock)))
            .collect();
        entries.sort_unstable_by_key(|&(k, _)| k);
        let _overflow_guards: Vec<MutexGuard<'_, ()>> =
            entries.into_iter().map(|(_, m)| lock_unpoison(m)).collect();
        f()
    }
}

mod loaders;
pub use loaders::{
    RawDeviceCoreFns, RawGfxPipelineFns, VkCaptureDeviceFns, as_void_fn, cast_void_fn,
    load_device_proc, load_instance_proc, load_raw_proc, load_raw_proc_ptr,
};

#[cfg(test)]
mod tests;
