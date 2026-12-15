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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering, fence};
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

#[inline]
fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[inline]
fn read_unpoison<T>(rw: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    rw.read().unwrap_or_else(PoisonError::into_inner)
}

#[inline]
fn write_unpoison<T>(rw: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    rw.write().unwrap_or_else(PoisonError::into_inner)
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
        let mut map = write_unpoison(self.overflow());
        for slot in &self.slots {
            if slot.key.load(Ordering::Relaxed) != 0 && !keep(slot.val.load(Ordering::Relaxed)) {
                slot.write_locked(0, 0);
            }
        }
        let before = map.len();
        map.retain(|_, v| keep(*v));
        if map.len() != before {
            self.overflow_len.store(map.len(), Ordering::Release);
        }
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
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.key.store(key, Ordering::Relaxed);
        self.fns[idx].store(pfn, Ordering::Relaxed);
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
        self.global[idx].load(Ordering::Acquire)
    }

    /// Stores the global/loader fallback function pointer at `idx`.
    #[inline]
    pub fn set_global(&self, idx: usize, pfn: usize) {
        self.global[idx].store(pfn, Ordering::Release);
    }

    /// Records `pfn` as the global fallback at `idx`, and when `dev` is `Some(d)`, also
    /// records it in `d`'s per-device dispatch entry.
    pub fn set(&self, dev: Option<usize>, idx: usize, pfn: usize) {
        self.set_global(idx, pfn);
        let Some(d) = dev else { return };
        let mut map = write_unpoison(self.overflow());
        if d != 0 {
            for slot in &self.slots {
                if slot.key.load(Ordering::Relaxed) == d {
                    slot.set_fn_locked(d, idx, pfn);
                    return;
                }
            }
            if let Some(entry) = map.get_mut(&d) {
                entry[idx] = pfn;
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
        entry[idx] = pfn;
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
                    let pfn = slot.fns[idx].load(Ordering::Relaxed);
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
                    let pfn = slot.fns[idx].load(Ordering::Relaxed);
                    return if pfn != 0 { pfn } else { self.get_global(idx) };
                }
            }
        }
        if let Some(entry) = map.get(&d)
            && entry[idx] != 0
        {
            return entry[idx];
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
    pub submit: usize,
    pub submit2: usize,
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

    /// Cached downstream `vkQueueSubmit` function pointer (`null` when unset).
    #[inline]
    pub fn fn_submit_ptr(&self) -> *const () {
        self.fn_submit.load(Ordering::Relaxed) as *const ()
    }

    /// Cached downstream `vkQueueSubmit2` function pointer (`null` when unset).
    #[inline]
    pub fn fn_submit2_ptr(&self) -> *const () {
        self.fn_submit2.load(Ordering::Relaxed) as *const ()
    }

    /// Cached downstream `vkQueueSubmit2KHR` function pointer (`null` when unset).
    #[inline]
    pub fn fn_submit2_khr_ptr(&self) -> *const () {
        self.fn_submit2_khr.load(Ordering::Relaxed) as *const ()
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
    Fast(&'a Mutex<()>),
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
                        slot.queue.store(0, Ordering::Release);
                        slot.owner.store(0, Ordering::Relaxed);
                        slot.active.store(false, Ordering::Relaxed);
                        slot.fn_submit.store(0, Ordering::Relaxed);
                        slot.fn_submit2.store(0, Ordering::Relaxed);
                        slot.fn_submit2_khr.store(0, Ordering::Relaxed);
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
                slot.queue.store(0, Ordering::Release);
                slot.owner.store(0, Ordering::Relaxed);
                slot.active.store(false, Ordering::Relaxed);
                slot.fn_submit.store(0, Ordering::Relaxed);
                slot.fn_submit2.store(0, Ordering::Relaxed);
                slot.fn_submit2_khr.store(0, Ordering::Relaxed);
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
        let _ = &fast_guards;
        f()
    }
}

// --- Shared Vulkan proc-address loaders and common device dispatch tables ----------------

/// Converts a raw function pointer into a Vulkan `PFN_vkVoidFunction`.
///
/// # Safety
/// `ptr` must be a valid non-null `extern "C"` function pointer with the signature
/// expected by the caller of `vkGetInstanceProcAddr` / `vkGetDeviceProcAddr`.
#[inline]
pub unsafe fn as_void_fn(ptr: *const ()) -> PfnVkVoidFunction {
    Some(unsafe { std::mem::transmute::<*const (), unsafe extern "C" fn()>(ptr) })
}

/// Converts a non-zero raw `vkGet*ProcAddr` address into a typed function pointer `T`.
///
/// # Safety
/// When `pfn != 0`, `pfn` must be a valid function pointer with exact ABI type `T`
/// (`size_of::<T>() == size_of::<raw::Pfn>()`).
#[inline]
pub unsafe fn load_raw_proc_ptr<T: Copy>(pfn: raw::Pfn) -> Option<T> {
    debug_assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<raw::Pfn>());
    if pfn == 0 {
        None
    } else {
        Some(unsafe { std::mem::transmute_copy(&pfn) })
    }
}

/// Looks up `name` via `get` and converts a non-zero result into function pointer `T`.
///
/// # Safety
/// The non-zero pointer returned by `get(name)` must have exact ABI type `T`.
#[inline]
pub unsafe fn load_raw_proc<T: Copy>(get: impl Fn(&CStr) -> raw::Pfn, name: &CStr) -> Option<T> {
    unsafe { load_raw_proc_ptr(get(name)) }
}

/// Resolves an instance-level Vulkan entry point via `gipa` and transmutes it to `T`.
///
/// # Safety
/// `gipa` and `instance` must be valid for `vkGetInstanceProcAddr`, and the returned
/// function pointer for `name` must match ABI type `T`.
#[inline]
pub unsafe fn load_instance_proc<T: Copy>(
    gipa: PfnVkGetInstanceProcAddr,
    instance: VkInstance,
    name: &CStr,
) -> Option<T> {
    let f = unsafe { gipa(instance, name.as_ptr()) }?;
    Some(unsafe { std::mem::transmute_copy(&f) })
}

/// Resolves a device-level Vulkan entry point via `gdpa` and transmutes it to `T`.
///
/// # Safety
/// `gdpa` and `device` must be valid for `vkGetDeviceProcAddr`, and the returned
/// function pointer for `name` must match ABI type `T`.
#[inline]
pub unsafe fn load_device_proc<T: Copy>(
    gdpa: PfnVkGetDeviceProcAddr,
    device: VkDevice,
    name: &CStr,
) -> Option<T> {
    let f = unsafe { gdpa(device, name.as_ptr()) }?;
    Some(unsafe { std::mem::transmute_copy(&f) })
}

/// Core device-level Vulkan functions (`extern "system"`, compact `usize`/`u64` handles)
/// shared between `hook_video` (overlay + capture) and `launcher_gfx` (compositor blitter).
#[derive(Clone, Copy)]
pub struct RawDeviceCoreFns {
    pub create_pool: raw::PfnCreateFlagged,
    pub destroy_pool: raw::PfnDestroyHandle,
    pub alloc_cmd: raw::PfnAllocCmdBuffers,
    pub begin: raw::PfnBeginCmdBuffer,
    pub end: raw::PfnEndCmdBuffer,
    pub reset_cmd: raw::PfnResetCmdBuffer,
    pub barrier: raw::PfnCmdPipelineBarrier,
    pub copy_to_image: raw::PfnCmdCopyBufferToImage,
    pub submit: raw::PfnQueueSubmit,
    pub create_fence: raw::PfnCreateFlagged,
    pub destroy_fence: raw::PfnDestroyHandle,
    pub wait_fences: raw::PfnWaitForFences,
    pub reset_fences: raw::PfnResetFences,
    pub create_semaphore: raw::PfnCreateFlagged,
    pub destroy_semaphore: raw::PfnDestroyHandle,
    pub create_image: raw::PfnCreateImage,
    pub destroy_image: raw::PfnDestroyHandle,
    pub image_reqs: raw::PfnGetMemReqs,
    pub bind_image: raw::PfnBindMemory,
    pub create_buffer: raw::PfnCreateBuffer,
    pub destroy_buffer: raw::PfnDestroyHandle,
    pub buffer_reqs: raw::PfnGetMemReqs,
    pub bind_buffer: raw::PfnBindMemory,
    pub alloc_mem: raw::PfnAllocateMemory,
    pub free_mem: raw::PfnDestroyHandle,
    pub map: raw::PfnMapMemory,
    pub device_wait_idle: raw::PfnDeviceWaitIdle,
}

impl RawDeviceCoreFns {
    /// Loads all core device functions using `get` (typically `vkGetDeviceProcAddr`).
    /// Returns `None` if any required entry point resolves to `0`.
    ///
    /// # Safety
    /// Every non-zero pointer returned by `get` must match the corresponding Vulkan
    /// device function signature.
    pub unsafe fn load(get: impl Fn(&CStr) -> raw::Pfn) -> Option<Self> {
        unsafe {
            Some(Self {
                create_pool: load_raw_proc(&get, c"vkCreateCommandPool")?,
                destroy_pool: load_raw_proc(&get, c"vkDestroyCommandPool")?,
                alloc_cmd: load_raw_proc(&get, c"vkAllocateCommandBuffers")?,
                begin: load_raw_proc(&get, c"vkBeginCommandBuffer")?,
                end: load_raw_proc(&get, c"vkEndCommandBuffer")?,
                reset_cmd: load_raw_proc(&get, c"vkResetCommandBuffer")?,
                barrier: load_raw_proc(&get, c"vkCmdPipelineBarrier")?,
                copy_to_image: load_raw_proc(&get, c"vkCmdCopyBufferToImage")?,
                submit: load_raw_proc(&get, c"vkQueueSubmit")?,
                create_fence: load_raw_proc(&get, c"vkCreateFence")?,
                destroy_fence: load_raw_proc(&get, c"vkDestroyFence")?,
                wait_fences: load_raw_proc(&get, c"vkWaitForFences")?,
                reset_fences: load_raw_proc(&get, c"vkResetFences")?,
                create_semaphore: load_raw_proc(&get, c"vkCreateSemaphore")?,
                destroy_semaphore: load_raw_proc(&get, c"vkDestroySemaphore")?,
                create_image: load_raw_proc(&get, c"vkCreateImage")?,
                destroy_image: load_raw_proc(&get, c"vkDestroyImage")?,
                image_reqs: load_raw_proc(&get, c"vkGetImageMemoryRequirements")?,
                bind_image: load_raw_proc(&get, c"vkBindImageMemory")?,
                create_buffer: load_raw_proc(&get, c"vkCreateBuffer")?,
                destroy_buffer: load_raw_proc(&get, c"vkDestroyBuffer")?,
                buffer_reqs: load_raw_proc(&get, c"vkGetBufferMemoryRequirements")?,
                bind_buffer: load_raw_proc(&get, c"vkBindBufferMemory")?,
                alloc_mem: load_raw_proc(&get, c"vkAllocateMemory")?,
                free_mem: load_raw_proc(&get, c"vkFreeMemory")?,
                map: load_raw_proc(&get, c"vkMapMemory")?,
                device_wait_idle: load_raw_proc(&get, c"vkDeviceWaitIdle")?,
            })
        }
    }
}

/// Graphics pipeline device functions (`extern "system"`, compact `usize`/`u64` handles)
/// shared between `hook_video` (in-game overlay) and `launcher_gfx` (GPU shader compositor).
#[derive(Clone, Copy)]
pub struct RawGfxPipelineFns {
    pub create_view: raw::PfnCreateImageView,
    pub destroy_view: raw::PfnDestroyHandle,
    pub create_sampler: raw::PfnCreateSampler,
    pub destroy_sampler: raw::PfnDestroyHandle,
    pub create_set_layout: raw::PfnCreateSetLayout,
    pub destroy_set_layout: raw::PfnDestroyHandle,
    pub create_desc_pool: raw::PfnCreateDescPool,
    pub destroy_desc_pool: raw::PfnDestroyHandle,
    pub alloc_sets: raw::PfnAllocDescSets,
    pub update_sets: raw::PfnUpdateDescSets,
    pub create_pipeline_layout: raw::PfnCreatePipelineLayout,
    pub destroy_pipeline_layout: raw::PfnDestroyHandle,
    pub create_shader: raw::PfnCreateShaderModule,
    pub destroy_shader: raw::PfnDestroyHandle,
    pub create_render_pass: raw::PfnCreateRenderPass,
    pub destroy_render_pass: raw::PfnDestroyHandle,
    pub create_pipelines: raw::PfnCreateGraphicsPipelines,
    pub destroy_pipeline: raw::PfnDestroyHandle,
    pub create_framebuffer: raw::PfnCreateFramebuffer,
    pub destroy_framebuffer: raw::PfnDestroyHandle,
    pub begin_pass: raw::PfnCmdBeginRenderPass,
    pub end_pass: raw::PfnCmdEndRenderPass,
    pub bind_pipeline: raw::PfnCmdBindPipeline,
    pub bind_sets: raw::PfnCmdBindDescSets,
    pub bind_vertex_buffers: raw::PfnCmdBindVertexBuffers,
    pub push_raw: raw::PfnCmdPushConstants,
    pub set_viewport: raw::PfnCmdSetViewport,
    pub set_scissor: raw::PfnCmdSetScissor,
    pub draw: raw::PfnCmdDraw,
}

impl RawGfxPipelineFns {
    /// Loads all graphics pipeline device functions using `get`.
    /// Returns `None` if any required entry point resolves to `0`.
    ///
    /// # Safety
    /// Every non-zero pointer returned by `get` must match the corresponding Vulkan
    /// device function signature.
    pub unsafe fn load(get: impl Fn(&CStr) -> raw::Pfn) -> Option<Self> {
        unsafe {
            Some(Self {
                create_view: load_raw_proc(&get, c"vkCreateImageView")?,
                destroy_view: load_raw_proc(&get, c"vkDestroyImageView")?,
                create_sampler: load_raw_proc(&get, c"vkCreateSampler")?,
                destroy_sampler: load_raw_proc(&get, c"vkDestroySampler")?,
                create_set_layout: load_raw_proc(&get, c"vkCreateDescriptorSetLayout")?,
                destroy_set_layout: load_raw_proc(&get, c"vkDestroyDescriptorSetLayout")?,
                create_desc_pool: load_raw_proc(&get, c"vkCreateDescriptorPool")?,
                destroy_desc_pool: load_raw_proc(&get, c"vkDestroyDescriptorPool")?,
                alloc_sets: load_raw_proc(&get, c"vkAllocateDescriptorSets")?,
                update_sets: load_raw_proc(&get, c"vkUpdateDescriptorSets")?,
                create_pipeline_layout: load_raw_proc(&get, c"vkCreatePipelineLayout")?,
                destroy_pipeline_layout: load_raw_proc(&get, c"vkDestroyPipelineLayout")?,
                create_shader: load_raw_proc(&get, c"vkCreateShaderModule")?,
                destroy_shader: load_raw_proc(&get, c"vkDestroyShaderModule")?,
                create_render_pass: load_raw_proc(&get, c"vkCreateRenderPass")?,
                destroy_render_pass: load_raw_proc(&get, c"vkDestroyRenderPass")?,
                create_pipelines: load_raw_proc(&get, c"vkCreateGraphicsPipelines")?,
                destroy_pipeline: load_raw_proc(&get, c"vkDestroyPipeline")?,
                create_framebuffer: load_raw_proc(&get, c"vkCreateFramebuffer")?,
                destroy_framebuffer: load_raw_proc(&get, c"vkDestroyFramebuffer")?,
                begin_pass: load_raw_proc(&get, c"vkCmdBeginRenderPass")?,
                end_pass: load_raw_proc(&get, c"vkCmdEndRenderPass")?,
                bind_pipeline: load_raw_proc(&get, c"vkCmdBindPipeline")?,
                bind_sets: load_raw_proc(&get, c"vkCmdBindDescriptorSets")?,
                bind_vertex_buffers: load_raw_proc(&get, c"vkCmdBindVertexBuffers")?,
                push_raw: load_raw_proc(&get, c"vkCmdPushConstants")?,
                set_viewport: load_raw_proc(&get, c"vkCmdSetViewport")?,
                set_scissor: load_raw_proc(&get, c"vkCmdSetScissor")?,
                draw: load_raw_proc(&get, c"vkCmdDraw")?,
            })
        }
    }
}

/// Canonical `extern "C"` device-level Vulkan functions used by `vk_layer` for DMA-BUF
/// capture and zero-copy virtual swapchains.
#[derive(Clone, Copy)]
pub struct VkCaptureDeviceFns {
    pub create_image: PfnVkCreateImage,
    pub destroy_image: PfnVkDestroyImage,
    pub get_image_memory_requirements: PfnVkGetImageMemoryRequirements,
    pub get_image_subresource_layout: PfnVkGetImageSubresourceLayout,
    pub get_image_drm_format_modifier_properties:
        Option<PfnVkGetImageDrmFormatModifierPropertiesEXT>,
    pub allocate_memory: PfnVkAllocateMemory,
    pub free_memory: PfnVkFreeMemory,
    pub bind_image_memory: PfnVkBindImageMemory,
    pub get_memory_fd: PfnVkGetMemoryFdKHR,
    pub create_command_pool: PfnVkCreateCommandPool,
    pub destroy_command_pool: PfnVkDestroyCommandPool,
    pub allocate_command_buffers: PfnVkAllocateCommandBuffers,
    pub reset_command_buffer: PfnVkResetCommandBuffer,
    pub begin_command_buffer: PfnVkBeginCommandBuffer,
    pub end_command_buffer: PfnVkEndCommandBuffer,
    pub cmd_pipeline_barrier: PfnVkCmdPipelineBarrier,
    pub cmd_copy_image: PfnVkCmdCopyImage,
    pub queue_submit: PfnVkQueueSubmit,
    pub create_fence: PfnVkCreateFence,
    pub destroy_fence: PfnVkDestroyFence,
    pub reset_fences: PfnVkResetFences,
    pub get_fence_status: PfnVkGetFenceStatus,
    pub get_fence_fd: Option<PfnVkGetFenceFdKHR>,
    pub create_semaphore: PfnVkCreateSemaphore,
    pub destroy_semaphore: PfnVkDestroySemaphore,
    pub device_wait_idle: PfnVkDeviceWaitIdle,
}

impl VkCaptureDeviceFns {
    /// Loads all required (and optional extension) capture device functions via `gdpa`.
    /// Returns `None` if any required entry point is missing.
    ///
    /// # Safety
    /// `gdpa` and `device` must be valid for `vkGetDeviceProcAddr`.
    pub unsafe fn load(gdpa: PfnVkGetDeviceProcAddr, device: VkDevice) -> Option<Self> {
        unsafe {
            Some(Self {
                create_image: load_device_proc(gdpa, device, c"vkCreateImage")?,
                destroy_image: load_device_proc(gdpa, device, c"vkDestroyImage")?,
                get_image_memory_requirements: load_device_proc(
                    gdpa,
                    device,
                    c"vkGetImageMemoryRequirements",
                )?,
                get_image_subresource_layout: load_device_proc(
                    gdpa,
                    device,
                    c"vkGetImageSubresourceLayout",
                )?,
                get_image_drm_format_modifier_properties: load_device_proc(
                    gdpa,
                    device,
                    c"vkGetImageDrmFormatModifierPropertiesEXT",
                ),
                allocate_memory: load_device_proc(gdpa, device, c"vkAllocateMemory")?,
                free_memory: load_device_proc(gdpa, device, c"vkFreeMemory")?,
                bind_image_memory: load_device_proc(gdpa, device, c"vkBindImageMemory")?,
                get_memory_fd: load_device_proc(gdpa, device, c"vkGetMemoryFdKHR")?,
                create_command_pool: load_device_proc(gdpa, device, c"vkCreateCommandPool")?,
                destroy_command_pool: load_device_proc(gdpa, device, c"vkDestroyCommandPool")?,
                allocate_command_buffers: load_device_proc(
                    gdpa,
                    device,
                    c"vkAllocateCommandBuffers",
                )?,
                reset_command_buffer: load_device_proc(gdpa, device, c"vkResetCommandBuffer")?,
                begin_command_buffer: load_device_proc(gdpa, device, c"vkBeginCommandBuffer")?,
                end_command_buffer: load_device_proc(gdpa, device, c"vkEndCommandBuffer")?,
                cmd_pipeline_barrier: load_device_proc(gdpa, device, c"vkCmdPipelineBarrier")?,
                cmd_copy_image: load_device_proc(gdpa, device, c"vkCmdCopyImage")?,
                queue_submit: load_device_proc(gdpa, device, c"vkQueueSubmit")?,
                create_fence: load_device_proc(gdpa, device, c"vkCreateFence")?,
                destroy_fence: load_device_proc(gdpa, device, c"vkDestroyFence")?,
                reset_fences: load_device_proc(gdpa, device, c"vkResetFences")?,
                get_fence_status: load_device_proc(gdpa, device, c"vkGetFenceStatus")?,
                get_fence_fd: load_device_proc(gdpa, device, c"vkGetFenceFdKHR"),
                create_semaphore: load_device_proc(gdpa, device, c"vkCreateSemaphore")?,
                destroy_semaphore: load_device_proc(gdpa, device, c"vkDestroySemaphore")?,
                device_wait_idle: load_device_proc(gdpa, device, c"vkDeviceWaitIdle")?,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn fast_handle_map_inline_overflow_eviction_and_reuse() {
        let map = FastHandleMap::<4>::new();
        assert_eq!(map.get(0x10), None);
        assert_eq!(map.get(0), None);

        // Fill inline slots (4) plus overflow (3) plus sentinel key 0.
        for i in 1..=7usize {
            map.insert(0x100 + i, 0xA00 + (i % 2));
        }
        map.insert(0, 0x999);
        assert_eq!(map.get(0), Some(0x999));
        assert!(!map.is_in_fast_table(0));

        let fast_count = (1..=7usize)
            .filter(|i| map.is_in_fast_table(0x100 + i))
            .count();
        assert_eq!(fast_count, 4);
        for i in 1..=7usize {
            assert_eq!(map.get(0x100 + i), Some(0xA00 + (i % 2)));
        }

        // Update existing inline and overflow entries in place.
        map.insert(0x101, 0xBEEF);
        map.insert(0x107, 0xCAFE);
        assert_eq!(map.get(0x101), Some(0xBEEF));
        assert_eq!(map.get(0x107), Some(0xCAFE));

        // Evict one device's entries via retain_values and verify slot reuse.
        map.retain_values(|v| v != 0xA00);
        assert_eq!(map.get(0x102), None);
        assert_eq!(map.get(0x104), None);
        assert_eq!(map.get(0x106), None);
        assert_eq!(map.get(0x101), Some(0xBEEF));
        assert_eq!(map.get(0x107), Some(0xCAFE));

        map.insert(0x200, 0xD00);
        assert!(map.is_in_fast_table(0x200));
        assert_eq!(map.get(0x200), Some(0xD00));

        map.remove(0x200);
        assert_eq!(map.get(0x200), None);
        assert!(!map.is_in_fast_table(0x200));

        map.clear();
        assert_eq!(map.get(0), None);
        assert_eq!(map.get(0x101), None);
        assert_eq!(map.get(0x107), None);
    }

    #[test]
    fn fast_handle_map_concurrent_readers_never_see_torn_pairs() {
        let map = Arc::new(FastHandleMap::<4>::new());
        let stop = Arc::new(AtomicBool::new(false));
        let start = Arc::new(Barrier::new(5));

        let mut handles = Vec::new();
        for _ in 0..4 {
            let m = Arc::clone(&map);
            let s = Arc::clone(&stop);
            let b = Arc::clone(&start);
            handles.push(thread::spawn(move || {
                b.wait();
                while !s.load(Ordering::Relaxed) {
                    for k in 1..=8usize {
                        if let Some(v) = m.get(k) {
                            // Writer always stores `k * 1000` for key `k`.
                            assert_eq!(v, k * 1000, "torn read for key {k}: got {v}");
                        }
                    }
                }
            }));
        }

        start.wait();
        for round in 0..200usize {
            let k = (round % 8) + 1;
            map.insert(k, k * 1000);
            if round % 3 == 0 {
                map.remove(((round + 4) % 8) + 1);
            }
        }
        stop.store(true, Ordering::Relaxed);
        for h in handles {
            h.join().expect("reader thread");
        }
    }

    #[test]
    fn fast_dispatch_table_device_override_global_fallback_overflow_and_eviction() {
        let table = FastDispatchTable::<2, 4>::new();
        table.set_global(0, 0x1000);
        table.set_global(1, 0x1001);

        // No device -> global fallback.
        assert_eq!(table.get(None, 0), 0x1000);
        assert_eq!(table.get(Some(0xD1), 0), 0x1000);

        // Device 1 overrides slot 0 only; slot 1 falls back to global.
        table.set(Some(0xD1), 0, 0x2000);
        assert!(table.is_in_fast_table(0xD1));
        assert_eq!(table.get(Some(0xD1), 0), 0x2000);
        assert_eq!(table.get(Some(0xD1), 1), 0x1001);
        // `set` also updates global fallback (matching `ours()` semantics).
        assert_eq!(table.get(None, 0), 0x2000);

        // Fill second inline slot and spill third device into overflow.
        table.set(Some(0xD2), 0, 0x3000);
        table.set(Some(0xD3), 0, 0x4000);
        assert!(table.is_in_fast_table(0xD2));
        assert!(!table.is_in_fast_table(0xD3));
        assert_eq!(table.get(Some(0xD1), 0), 0x2000);
        assert_eq!(table.get(Some(0xD2), 0), 0x3000);
        assert_eq!(table.get(Some(0xD3), 0), 0x4000);
        assert_eq!(table.get(Some(0xD3), 1), 0x1001);

        // Evict inline device 0xD1 and reuse its slot for 0xD4.
        table.remove_device(0xD1);
        assert!(!table.is_in_fast_table(0xD1));
        // Removed device falls back to global.
        assert_eq!(table.get(Some(0xD1), 0), 0x4000);

        table.set(Some(0xD4), 2, 0x5002);
        assert!(table.is_in_fast_table(0xD4));
        assert_eq!(table.get(Some(0xD4), 2), 0x5002);

        // Evict overflow device 0xD3.
        table.remove_device(0xD3);
        assert_eq!(table.get(Some(0xD3), 0), 0x4000);

        table.clear();
        assert_eq!(table.get(None, 0), 0);
        assert_eq!(table.get(Some(0xD4), 2), 0);
    }

    #[test]
    fn fast_queue_submit_table_inline_overflow_owner_cleanup_and_locking() {
        let table = Arc::new(FastQueueSubmitTable::<3>::new());
        let fns_a = FastQueueFns {
            submit: 0xAA01,
            submit2: 0xAA02,
            submit2_khr: 0xAA03,
        };
        let fns_b = FastQueueFns {
            submit: 0xBB01,
            submit2: 0,
            submit2_khr: 0,
        };

        // 2 queues on owner A (inline), 1 queue on owner B (inline), 2 more on owner A (overflow).
        table.ensure(0x11, 0xA, false, fns_a);
        table.ensure(0x12, 0xA, false, fns_a);
        table.ensure(0x21, 0xB, false, fns_b);
        table.ensure(0x13, 0xA, false, fns_a);
        table.ensure(0x14, 0xA, false, fns_a);

        assert!(table.is_in_fast_table(0x11));
        assert!(table.is_in_fast_table(0x12));
        assert!(table.is_in_fast_table(0x21));
        assert!(!table.is_in_fast_table(0x13));
        assert!(!table.is_in_fast_table(0x14));

        // Cached function pointers and owner active flag propagate cleanly.
        let s11 = table.fast_slot(0x11).expect("0x11 in fast table");
        assert_eq!(s11.fn_submit_ptr() as usize, 0xAA01);
        assert_eq!(s11.fn_submit2_ptr() as usize, 0xAA02);
        assert_eq!(s11.fn_submit2_khr_ptr() as usize, 0xAA03);
        assert!(!s11.is_active());

        table.set_owner_active(0xA, true);
        assert!(s11.is_active());
        assert!(!table.fast_slot(0x21).expect("0x21").is_active());

        // `with_owner_locks` waits for an active per-queue lock on owner A (overflow queue too).
        let drained = Arc::new(AtomicBool::new(false));
        let t_clone = Arc::clone(&table);
        let d_clone = Arc::clone(&drained);
        let q13_lock = table.lock_for(0x13, 0xA, true, fns_a);
        let q13_guard = q13_lock.lock();
        let waiter = thread::spawn(move || {
            t_clone.with_owner_locks(0xA, || {
                d_clone.store(true, Ordering::Release);
            });
        });
        thread::sleep(Duration::from_millis(20));
        assert!(
            !drained.load(Ordering::Acquire),
            "with_owner_locks must wait for active overflow queue lock"
        );
        drop(q13_guard);
        waiter.join().expect("owner lock waiter");
        assert!(drained.load(Ordering::Acquire));

        // Clearing owner A frees A's inline & overflow slots without touching owner B.
        table.clear_owner(0xA);
        assert!(!table.is_in_fast_table(0x11));
        assert!(!table.is_in_fast_table(0x12));
        assert!(table.is_in_fast_table(0x21));

        // Freed inline slot is immediately reusable.
        table.ensure(0x31, 0xC, false, FastQueueFns::default());
        assert!(table.is_in_fast_table(0x31));

        // Zero sentinel never claims an inline slot.
        table.ensure(0, 0xC, false, FastQueueFns::default());
        assert!(!table.is_in_fast_table(0));
        table.remove_queues(&[0, 0x31]);
        assert!(!table.is_in_fast_table(0x31));
        assert!(table.is_in_fast_table(0x21));
        table.clear_owner(0xB);
        assert!(!table.is_in_fast_table(0x21));
    }

    #[test]
    fn fast_queue_submit_table_serializes_same_queue_and_allows_distinct_queues() {
        let table = Arc::new(FastQueueSubmitTable::<4>::new());
        table.ensure(0x100, 1, true, FastQueueFns::default());
        table.ensure(0x200, 1, true, FastQueueFns::default());

        // Distinct queues run concurrently without blocking each other.
        let both = Arc::new(Barrier::new(2));
        let t1 = Arc::clone(&table);
        let b1 = Arc::clone(&both);
        let j1 = thread::spawn(move || {
            t1.with_lock(0x100, || {
                b1.wait();
            });
        });
        table.with_lock(0x200, || {
            both.wait();
        });
        j1.join().expect("distinct queue thread");

        // Same queue serializes across threads.
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::new();
        for _ in 0..4 {
            let t = Arc::clone(&table);
            let a = Arc::clone(&active);
            let m = Arc::clone(&max_active);
            threads.push(thread::spawn(move || {
                for _ in 0..25 {
                    t.with_lock(0x100, || {
                        let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
                        let _ = m.fetch_max(cur, Ordering::SeqCst);
                        thread::yield_now();
                        a.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            }));
        }
        for h in threads {
            h.join().expect("same queue thread");
        }
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
    }

    unsafe extern "C" fn dummy_c_fn() {}

    unsafe extern "system" fn dummy_sys_fn() {}

    #[test]
    fn raw_proc_and_device_table_loaders_handle_complete_and_missing_symbols() {
        let dummy = dummy_sys_fn as *const () as raw::Pfn;
        assert!(unsafe { load_raw_proc_ptr::<unsafe extern "system" fn()>(0) }.is_none());
        let resolved: unsafe extern "system" fn() =
            unsafe { load_raw_proc_ptr(dummy) }.expect("non-zero raw proc");
        assert_eq!(resolved as *const () as usize, dummy);

        let via_get: unsafe extern "system" fn() =
            unsafe { load_raw_proc(|n| if n == c"vkTest" { dummy } else { 0 }, c"vkTest") }
                .expect("resolved via get");
        assert_eq!(via_get as *const () as usize, dummy);
        assert!(
            unsafe { load_raw_proc::<unsafe extern "system" fn()>(|_| 0, c"vkMissing") }.is_none()
        );

        let core = unsafe { RawDeviceCoreFns::load(|_| dummy) }.expect("all core fns");
        assert_eq!(core.submit as *const () as usize, dummy);
        assert_eq!(core.device_wait_idle as *const () as usize, dummy);

        let missing_core =
            unsafe { RawDeviceCoreFns::load(|n| if n == c"vkQueueSubmit" { 0 } else { dummy }) };
        assert!(missing_core.is_none());

        let gfx = unsafe { RawGfxPipelineFns::load(|_| dummy) }.expect("all gfx fns");
        assert_eq!(gfx.draw as *const () as usize, dummy);
        assert_eq!(gfx.push_raw as *const () as usize, dummy);

        let missing_gfx =
            unsafe { RawGfxPipelineFns::load(|n| if n == c"vkCmdDraw" { 0 } else { dummy }) };
        assert!(missing_gfx.is_none());
    }

    #[test]
    fn c_proc_and_capture_device_loaders_handle_required_and_optional_symbols() {
        unsafe extern "C" fn mock_gipa(
            _: VkInstance,
            name: *const std::ffi::c_char,
        ) -> PfnVkVoidFunction {
            let s = unsafe { CStr::from_ptr(name) };
            if s == c"vkCreateDevice" {
                unsafe { as_void_fn(dummy_c_fn as *const ()) }
            } else {
                None
            }
        }

        unsafe extern "C" fn mock_gdpa_all(
            _: VkDevice,
            _: *const std::ffi::c_char,
        ) -> PfnVkVoidFunction {
            unsafe { as_void_fn(dummy_c_fn as *const ()) }
        }

        unsafe extern "C" fn mock_gdpa_no_opts(
            _: VkDevice,
            name: *const std::ffi::c_char,
        ) -> PfnVkVoidFunction {
            let s = unsafe { CStr::from_ptr(name) };
            if s == c"vkGetImageDrmFormatModifierPropertiesEXT" || s == c"vkGetFenceFdKHR" {
                None
            } else {
                unsafe { as_void_fn(dummy_c_fn as *const ()) }
            }
        }

        unsafe extern "C" fn mock_gdpa_missing_req(
            _: VkDevice,
            name: *const std::ffi::c_char,
        ) -> PfnVkVoidFunction {
            let s = unsafe { CStr::from_ptr(name) };
            if s == c"vkGetMemoryFdKHR" {
                None
            } else {
                unsafe { as_void_fn(dummy_c_fn as *const ()) }
            }
        }

        assert!(
            unsafe {
                load_instance_proc::<unsafe extern "C" fn()>(
                    mock_gipa,
                    std::ptr::null_mut(),
                    c"vkCreateDevice",
                )
            }
            .is_some()
        );
        assert!(
            unsafe {
                load_instance_proc::<unsafe extern "C" fn()>(
                    mock_gipa,
                    std::ptr::null_mut(),
                    c"vkMissing",
                )
            }
            .is_none()
        );

        let full =
            unsafe { VkCaptureDeviceFns::load(mock_gdpa_all, std::ptr::null_mut()) }.expect("full");
        assert!(full.get_image_drm_format_modifier_properties.is_some());
        assert!(full.get_fence_fd.is_some());

        let no_opts = unsafe { VkCaptureDeviceFns::load(mock_gdpa_no_opts, std::ptr::null_mut()) }
            .expect("optional extensions may be absent");
        assert!(no_opts.get_image_drm_format_modifier_properties.is_none());
        assert!(no_opts.get_fence_fd.is_none());

        assert!(
            unsafe { VkCaptureDeviceFns::load(mock_gdpa_missing_req, std::ptr::null_mut()) }
                .is_none()
        );
    }
}
