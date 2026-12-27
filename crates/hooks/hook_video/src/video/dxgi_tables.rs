use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use peerparty_base::seqlock::SeqLock;
use peerparty_base::sync::traced::Mutex;

use super::{
    CreateDevice11, CreateDevice12, CreateDeviceAndSwap11, CreateFactory, CreateFactory2, Present,
    Present1, Resize, Resize1, SetColorSpace, State,
};
use crate::sys::detour::DetourSlot;
use crate::sys::lock_order::{LockLevel, lock_ordered};

pub(super) const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005u32 as i32;
pub(super) const DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007u32 as i32;
pub(super) const MAX_COLOR_SPACES: usize = 8;
pub(super) const MAX_STATES: usize = 4;
const PENDING_EVICT_CAP: usize = 32;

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

/// Bounded map of swap chains to their last `SetColorSpace1` value (`swap -> (space, tick)`).
pub(super) struct ColorSpaceTable {
    entries: BTreeMap<usize, (u32, u64)>,
    clock: u64,
}

impl ColorSpaceTable {
    pub(super) const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            clock: 0,
        }
    }

    pub(super) fn set(&mut self, swap: usize, space: u32) {
        self.clock = self.clock.wrapping_add(1);
        if let Some(entry) = self.entries.get_mut(&swap) {
            *entry = (space, self.clock);
            return;
        }
        if self.entries.len() >= MAX_COLOR_SPACES
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, tick))| *tick)
                .map(|(s, _)| *s)
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(swap, (space, self.clock));
    }

    pub(super) fn get(&self, swap: usize) -> Option<u32> {
        self.entries.get(&swap).map(|(space, _)| *space)
    }

    pub(super) fn forget(&mut self, swap: usize) -> bool {
        self.entries.remove(&swap).is_some()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Bounded LRU map of per-swap-chain runtime states (`swap -> (last_used, T)`),
/// providing O(log N) lookup and in-place LRU timestamp updates without `Vec` shifts.
pub(super) struct SwapStateTable<T> {
    entries: BTreeMap<usize, (u64, T)>,
    clock: u64,
}

impl<T> SwapStateTable<T> {
    pub(super) const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            clock: 0,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    #[cfg(test)]
    pub(super) fn get_mut(&mut self, swap: usize) -> Option<&mut T> {
        let tick = self.next_tick();
        let entry = self.entries.get_mut(&swap)?;
        entry.0 = tick;
        Some(&mut entry.1)
    }

    pub(super) fn touch_or_insert(
        &mut self,
        swap: usize,
        make: impl FnOnce() -> T,
        evicted: &mut Vec<T>,
    ) -> &mut T {
        if !self.entries.contains_key(&swap) {
            self.insert(swap, make(), evicted)
        } else {
            let tick = self.next_tick();
            match self.entries.entry(swap) {
                Entry::Occupied(o) => {
                    let entry = o.into_mut();
                    entry.0 = tick;
                    &mut entry.1
                }
                Entry::Vacant(v) => &mut v.insert((tick, make())).1,
            }
        }
    }

    pub(super) fn peek_mut(&mut self, swap: usize) -> Option<&mut T> {
        self.entries.get_mut(&swap).map(|(_, v)| v)
    }

    pub(super) fn insert(&mut self, swap: usize, value: T, evicted: &mut Vec<T>) -> &mut T {
        let tick = self.next_tick();
        if !self.entries.contains_key(&swap)
            && self.entries.len() >= MAX_STATES
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (last_used, _))| *last_used)
                .map(|(s, _)| *s)
            && let Some((_, old)) = self.entries.remove(&oldest)
        {
            evicted.push(old);
        }
        match self.entries.entry(swap) {
            Entry::Occupied(o) => {
                let entry = o.into_mut();
                entry.0 = tick;
                let old = std::mem::replace(&mut entry.1, value);
                evicted.push(old);
                &mut entry.1
            }
            Entry::Vacant(v) => &mut v.insert((tick, value)).1,
        }
    }

    pub(super) fn remove(&mut self, swap: usize) -> Option<T> {
        self.entries.remove(&swap).map(|(_, v)| v)
    }

    pub(super) fn remove_where(&mut self, mut pred: impl FnMut(&T) -> bool) -> Vec<T> {
        let keys: Vec<usize> = self
            .entries
            .iter()
            .filter(|(_, (_, v))| pred(v))
            .map(|(k, _)| *k)
            .collect();
        let mut removed = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some((_, v)) = self.entries.remove(&key) {
                removed.push(v);
            }
        }
        removed
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn any(&self, mut pred: impl FnMut(&T) -> bool) -> bool {
        self.entries.values().any(|(_, v)| pred(v))
    }
}

/// Consolidated DXGI swap-chain, color-space, and lifecycle state.
pub(super) struct DxgiState {
    pub(super) early_done: AtomicBool,
    pub(super) viewport_dirty: AtomicBool,
    pub(super) color_spaces: Mutex<ColorSpaceTable>,
    pub(super) has_color_spaces: AtomicBool,
    cs_seq: AtomicU32,
    pub(super) cs_last_swap: AtomicUsize,
    cs_last_space: AtomicU32,
    pub(super) states: Mutex<SwapStateTable<State>>,
    pending_evicts: [AtomicUsize; PENDING_EVICT_CAP],
    pending_evict_cursor: AtomicUsize,
    has_pending_evicts: AtomicBool,
}

impl DxgiState {
    pub(super) const fn new() -> Self {
        Self {
            early_done: AtomicBool::new(false),
            viewport_dirty: AtomicBool::new(true),
            color_spaces: Mutex::new("video.dxgi.color_spaces", ColorSpaceTable::new()),
            has_color_spaces: AtomicBool::new(false),
            cs_seq: AtomicU32::new(0),
            cs_last_swap: AtomicUsize::new(0),
            cs_last_space: AtomicU32::new(0),
            states: Mutex::new("video.dxgi.states", SwapStateTable::new()),
            pending_evicts: [const { AtomicUsize::new(0) }; PENDING_EVICT_CAP],
            pending_evict_cursor: AtomicUsize::new(0),
            has_pending_evicts: AtomicBool::new(false),
        }
    }

    pub(super) fn queue_pending_evict(&self, swap: usize) {
        if swap == 0 {
            return;
        }
        for slot in &self.pending_evicts {
            let cur = slot.load(Ordering::Relaxed);
            if cur == swap {
                self.has_pending_evicts.store(true, Ordering::Release);
                return;
            }
            if cur == 0
                && slot
                    .compare_exchange(0, swap, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                self.has_pending_evicts.store(true, Ordering::Release);
                return;
            }
        }
        let idx = self.pending_evict_cursor.fetch_add(1, Ordering::Relaxed) % PENDING_EVICT_CAP;
        self.pending_evicts[idx].store(swap, Ordering::Release);
        self.has_pending_evicts.store(true, Ordering::Release);
    }

    pub(super) fn take_pending_evicts(&self) -> Vec<usize> {
        if !self.has_pending_evicts.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(PENDING_EVICT_CAP);
        for slot in &self.pending_evicts {
            let swap = slot.swap(0, Ordering::AcqRel);
            if swap != 0 {
                out.push(swap);
            }
        }
        out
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
        table.set(swap, space);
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
}
