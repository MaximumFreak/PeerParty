use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use peerparty_base::seqlock::SeqLock;
use peerparty_base::sync::traced::Mutex;

use super::super::com::{Guid, SwapChainDesc};
use super::super::lru_table::LruTable;
use crate::sys::detour::DetourSlot;
use crate::sys::lock_order::{LockLevel, lock_ordered};

pub(super) const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005u32 as i32;
pub(super) const DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007u32 as i32;
pub(super) const MAX_COLOR_SPACES: usize = 8;
pub(super) const MAX_STATES: usize = 4;

pub(super) type Present = unsafe extern "system" fn(usize, u32, u32) -> i32;
pub(super) type Present1 = unsafe extern "system" fn(usize, u32, u32, usize) -> i32;
pub(super) type Resize = unsafe extern "system" fn(usize, u32, u32, u32, u32, u32) -> i32;
pub(super) type Resize1 =
    unsafe extern "system" fn(usize, u32, u32, u32, u32, u32, *const u32, *const usize) -> i32;
pub(super) type SetColorSpace = unsafe extern "system" fn(usize, u32) -> i32;

pub(super) type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
pub(super) type CreateFactory2 = unsafe extern "system" fn(u32, *const Guid, *mut usize) -> i32;
pub(super) type CreateDevice11 = unsafe extern "system" fn(
    usize,
    u32,
    usize,
    u32,
    *const u32,
    u32,
    u32,
    *mut usize,
    *mut u32,
    *mut usize,
) -> i32;
pub(super) type CreateDeviceAndSwap11 = unsafe extern "system" fn(
    usize,
    u32,
    usize,
    u32,
    *const u32,
    u32,
    u32,
    *const SwapChainDesc,
    *mut usize,
    *mut usize,
    *mut u32,
    *mut usize,
) -> i32;
pub(super) type CreateDevice12 =
    unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;

pub(super) static HOOKS: DxgiHooks = DxgiHooks::new();

pub(super) fn is_device_removed_hr(hr: i32) -> bool {
    matches!(hr, DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET)
}

/// Armed DXGI, D3D11, and D3D12 entry-point detours (`DetourSlot`, write-once during
/// install or early redirect, lock-free on read).
pub(super) struct DxgiHooks {
    pub(super) present: DetourSlot<Present>,
    pub(super) present1: DetourSlot<Present1>,
    pub(super) resize: DetourSlot<Resize>,
    pub(super) resize1: DetourSlot<Resize1>,
    pub(super) set_color_space: DetourSlot<SetColorSpace>,
    pub(super) create_factory: DetourSlot<CreateFactory>,
    pub(super) create_factory1: DetourSlot<CreateFactory>,
    pub(super) create_factory2: DetourSlot<CreateFactory2>,
    pub(super) d3d11_create_dev: DetourSlot<CreateDevice11>,
    pub(super) d3d11_create_dev_swap: DetourSlot<CreateDeviceAndSwap11>,
    pub(super) d3d12_create_dev: DetourSlot<CreateDevice12>,
}

impl DxgiHooks {
    pub(super) const fn new() -> Self {
        Self {
            present: DetourSlot::new(),
            present1: DetourSlot::new(),
            resize: DetourSlot::new(),
            resize1: DetourSlot::new(),
            set_color_space: DetourSlot::new(),
            create_factory: DetourSlot::new(),
            create_factory1: DetourSlot::new(),
            create_factory2: DetourSlot::new(),
            d3d11_create_dev: DetourSlot::new(),
            d3d11_create_dev_swap: DetourSlot::new(),
            d3d12_create_dev: DetourSlot::new(),
        }
    }

    pub(super) fn has_early_redirect(&self) -> bool {
        self.create_factory.is_armed()
            || self.create_factory1.is_armed()
            || self.create_factory2.is_armed()
            || self.d3d11_create_dev.is_armed()
            || self.d3d11_create_dev_swap.is_armed()
            || self.d3d12_create_dev.is_armed()
    }
}

/// Bounded map of swap chains to their last `SetColorSpace1` value (`swap -> (last_used, (space, write_gen))`).
pub(super) struct ColorSpaceTable(LruTable<usize, (u32, u64)>);

impl ColorSpaceTable {
    pub(super) const fn new() -> Self {
        Self(LruTable::new(MAX_COLOR_SPACES))
    }

    pub(super) fn set(&mut self, swap: usize, space: u32, write_gen: u64) {
        let _ = self.0.insert_replacing(swap, (space, write_gen));
    }

    pub(super) fn get(&self, swap: usize) -> Option<u32> {
        self.0.get(swap).map(|&(space, _)| space)
    }

    pub(super) fn forget(&mut self, swap: usize) -> bool {
        self.0.remove(swap).is_some()
    }

    pub(super) fn forget_if_older(&mut self, swap: usize, max_gen: u64) -> bool {
        if self
            .0
            .get(swap)
            .is_some_and(|&(_, write_gen)| write_gen <= max_gen)
        {
            self.0.remove(swap).is_some()
        } else {
            false
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Bounded LRU map of per-swap-chain runtime states (`swap -> (last_used, T)`).
pub(super) type SwapStateTable<T> = LruTable<usize, T>;

/// Consolidated DXGI swap-chain, color-space, and lifecycle state.
pub(super) struct DxgiState<S> {
    pub(super) early_done: AtomicBool,
    pub(super) viewport_dirty: AtomicBool,
    pub(super) color_spaces: Mutex<ColorSpaceTable>,
    pub(super) has_color_spaces: AtomicBool,
    cs_write_gen: AtomicU64,
    cs_seq: AtomicU32,
    pub(super) cs_last_swap: AtomicUsize,
    cs_last_space: AtomicU32,
    pub(super) states: Mutex<SwapStateTable<S>>,
    pub(super) has_states: AtomicBool,
    next_epoch: AtomicU64,
    pending_evicts: Mutex<Vec<(usize, u64)>>,
    has_pending_evicts: AtomicBool,
    pending_cs_evicts: Mutex<Vec<(usize, u64)>>,
    has_pending_cs_evicts: AtomicBool,
}

impl<S> DxgiState<S> {
    pub(super) const fn new() -> Self {
        Self {
            early_done: AtomicBool::new(false),
            viewport_dirty: AtomicBool::new(true),
            color_spaces: Mutex::new("video.dxgi.color_spaces", ColorSpaceTable::new()),
            has_color_spaces: AtomicBool::new(false),
            cs_write_gen: AtomicU64::new(0),
            cs_seq: AtomicU32::new(0),
            cs_last_swap: AtomicUsize::new(0),
            cs_last_space: AtomicU32::new(0),
            states: Mutex::new("video.dxgi.states", SwapStateTable::new(MAX_STATES)),
            has_states: AtomicBool::new(false),
            next_epoch: AtomicU64::new(1),
            pending_evicts: Mutex::new("video.dxgi.pending_evicts", Vec::new()),
            has_pending_evicts: AtomicBool::new(false),
            pending_cs_evicts: Mutex::new("video.dxgi.pending_cs_evicts", Vec::new()),
            has_pending_cs_evicts: AtomicBool::new(false),
        }
    }

    #[inline]
    pub(super) fn sync_has_states(&self, table: &SwapStateTable<S>) {
        self.has_states.store(!table.is_empty(), Ordering::Release);
    }

    pub(super) fn next_swap_epoch(&self) -> u64 {
        let e = self.next_epoch.fetch_add(1, Ordering::Relaxed);
        if e == 0 {
            self.next_epoch.fetch_add(1, Ordering::Relaxed)
        } else {
            e
        }
    }

    pub(super) fn current_cs_gen(&self) -> u64 {
        self.cs_write_gen.load(Ordering::Acquire)
    }

    pub(super) fn queue_pending_evict(&self, swap: usize, epoch: u64) {
        if swap == 0 {
            return;
        }
        let mut pending = crate::sys::lock(&self.pending_evicts);
        let entry = (swap, epoch);
        if !pending.contains(&entry) {
            pending.push(entry);
        }
        self.has_pending_evicts.store(true, Ordering::Release);
    }

    pub(super) fn take_pending_evicts(&self) -> Vec<(usize, u64)> {
        if !self.has_pending_evicts.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        let mut pending = crate::sys::lock(&self.pending_evicts);
        std::mem::take(&mut *pending)
    }

    pub(super) fn queue_pending_cs_evict(&self, swap: usize, max_gen: u64) {
        if swap == 0 {
            return;
        }
        let mut pending = crate::sys::lock(&self.pending_cs_evicts);
        if let Some((_, existing)) = pending.iter_mut().find(|(s, _)| *s == swap) {
            *existing = (*existing).max(max_gen);
        } else {
            pending.push((swap, max_gen));
        }
        self.has_pending_cs_evicts.store(true, Ordering::Release);
    }

    pub(super) fn take_pending_cs_evicts(&self) -> Vec<(usize, u64)> {
        if !self.has_pending_cs_evicts.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        let mut pending = crate::sys::lock(&self.pending_cs_evicts);
        std::mem::take(&mut *pending)
    }

    /// Updates the lock-free seqlock cache (must only be called while holding `color_spaces`).
    pub(super) fn write_cs_cache(&self, swap: usize, space: u32) {
        SeqLock::new(&self.cs_seq).write(|| {
            self.cs_last_swap.store(swap, Ordering::Relaxed);
            self.cs_last_space.store(space, Ordering::Relaxed);
        });
    }

    pub(super) fn lookup_color_space(&self, swap: usize) -> Option<u32> {
        if !self.has_color_spaces.load(Ordering::Acquire) {
            return None;
        }
        if let Some((cached_swap, cached_space)) =
            SeqLock::new(&self.cs_seq).read_once(false, |_| {
                (
                    self.cs_last_swap.load(Ordering::Relaxed),
                    self.cs_last_space.load(Ordering::Relaxed),
                )
            })
            && cached_swap == swap
            && cached_swap != 0
        {
            return Some(cached_space);
        }
        lock_ordered(
            &self.color_spaces,
            LockLevel::Video,
            "video.dxgi.color_spaces",
        )
        .get(swap)
    }

    pub(super) fn note_color_space(&self, swap: usize, space: u32) {
        let mut table = lock_ordered(
            &self.color_spaces,
            LockLevel::Video,
            "video.dxgi.color_spaces",
        );
        let write_gen = self
            .cs_write_gen
            .fetch_add(1, Ordering::Release)
            .wrapping_add(1);
        table.set(swap, space, write_gen);
        self.write_cs_cache(swap, space);
        self.has_color_spaces.store(true, Ordering::Release);
    }

    pub(super) fn forget_color_space(&self, swap: usize) {
        if !self.has_color_spaces.load(Ordering::Acquire) {
            return;
        }
        let mut table = lock_ordered(
            &self.color_spaces,
            LockLevel::Video,
            "video.dxgi.color_spaces",
        );
        table.forget(swap);
        if self.cs_last_swap.load(Ordering::Relaxed) == swap {
            self.write_cs_cache(0, 0);
        }
        self.has_color_spaces
            .store(!table.is_empty(), Ordering::Release);
    }

    pub(super) fn forget_color_space_if_older(&self, swap: usize, max_gen: u64) {
        if !self.has_color_spaces.load(Ordering::Acquire) {
            return;
        }
        let mut table = lock_ordered(
            &self.color_spaces,
            LockLevel::Video,
            "video.dxgi.color_spaces",
        );
        if table.forget_if_older(swap, max_gen) && self.cs_last_swap.load(Ordering::Relaxed) == swap
        {
            self.write_cs_cache(0, 0);
        }
        self.has_color_spaces
            .store(!table.is_empty(), Ordering::Release);
    }
}
