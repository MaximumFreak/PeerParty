//! DXGI's present, for Direct3D 10, 11 and 12 games. `IDXGISwapChain`'s methods live in
//! dxgi.dll and every swap chain shares them, so a throwaway WARP device and swap chain
//! (on a hidden window, released straight away) gives their addresses: `Present` (slot
//! 8), `ResizeBuffers` (13), `Present1` (22 on IDXGISwapChain1) and `ResizeBuffers1` (39
//! on IDXGISwapChain3).
//!
//! On present:
//! - Reports viewport dimensions / HWND / API (`report_viewport`) whenever dirty.
//! - When the overlay frame is visible, composites it over the back buffer via D3D11 or
//!   D3D11On12.
//! - When the session's window draws the copy's frames (`capture::enabled()`), copies the
//!   back buffer, overlay and all, into a shared texture (capture.rs: `D3d11Capture` on
//!   Direct3D 11, `D3d12Frames` on Direct3D 12's direct queue).
//! - A split-screen copy is never told its frames are hidden (`DXGI_STATUS_OCCLUDED`): its
//!   window sits behind the session's, and some engines stop drawing when they hear it.
//!
//! `SetColorSpace1` (38 on IDXGISwapChain3) says how an HDR game's values are encoded: an
//! HDR10 one's R10G10B10A2 buffers hold PQ-encoded BT.2020 colour, which looks washed out
//! read as sRGB. Games set it right after making the swap chain, before its first
//! present, and again when the player turns HDR on or off without new buffers, so each
//! swap chain's is kept from the start; the frames shared with the session and the
//! overlay drawn into them follow it.
//!
//! Under a translation layer that draws with Vulkan (DXVK on Windows or under Wine), the
//! Vulkan hooks see the same frames, last: they draw and copy them, and this side only
//! reports the viewport (`super::lower_layer_presents`).

use peerparty_base::com::d3d11::{ID3D11Device, ID3D11DeviceContext};
use peerparty_base::com::{ComPtr, ComRef};
use peerparty_base::seqlock::SeqLock;
use peerparty_base::sync::traced::Mutex;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use super::capture::{self, D3d11Capture, D3d12Frames};
pub(super) use super::com::SwapChainDesc;
use super::com::{
    self, DxgiSwapChain1Ext, DxgiSwapChain3Ext, DxgiSwapChainExt, Guid, HiddenWindow, ID3D12Device,
    IDXGISwapChain, IDXGISwapChain1, IDXGISwapChain3,
};
use super::{d3d11, d3d12, frame};
use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::lock_order::{LockLevel, lock_ordered};

type Present = unsafe extern "system" fn(usize, u32, u32) -> i32;
type Present1 = unsafe extern "system" fn(usize, u32, u32, usize) -> i32;
type Resize = unsafe extern "system" fn(usize, u32, u32, u32, u32, u32) -> i32;
type Resize1 =
    unsafe extern "system" fn(usize, u32, u32, u32, u32, u32, *const u32, *const usize) -> i32;
type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
type CreateFactory2 = unsafe extern "system" fn(u32, *const Guid, *mut usize) -> i32;
type CreateDevice11 = unsafe extern "system" fn(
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
type CreateDeviceAndSwap11 = unsafe extern "system" fn(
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
type CreateDevice12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;

type SetColorSpace = unsafe extern "system" fn(usize, u32) -> i32;
type DestructionCallback = unsafe extern "system" fn(*mut std::ffi::c_void);

com::com_interfaces! {
    /// `ID3DDestructionNotifier` (`{a06eb39a-50da-425b-8c31-4eecd6c270f3}`).
    struct ID3DDestructionNotifier = peerparty_base::com::Guid(
        0xa06e_b39a,
        0x50da,
        0x425b,
        [0x8c, 0x31, 0x4e, 0xec, 0xd6, 0xc2, 0x70, 0xf3],
    );
}

const E_FAIL: i32 = 0x8000_4005u32 as i32;
const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005u32 as i32;
const DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007u32 as i32;
const MAX_COLOR_SPACES: usize = 8;
const MAX_STATES: usize = 4;

fn is_device_removed_hr(hr: i32) -> bool {
    matches!(hr, DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET)
}

/// Armed DXGI, D3D11, and D3D12 entry-point detours (`DetourSlot`, write-once during
/// install or early redirect, lock-free on read).
struct DxgiHooks {
    present: DetourSlot<Present>,
    present1: DetourSlot<Present1>,
    resize: DetourSlot<Resize>,
    resize1: DetourSlot<Resize1>,
    set_color_space: DetourSlot<SetColorSpace>,
    create_factory: DetourSlot<CreateFactory>,
    create_factory1: DetourSlot<CreateFactory>,
    create_factory2: DetourSlot<CreateFactory2>,
    d3d11_create_dev: DetourSlot<CreateDevice11>,
    d3d11_create_dev_swap: DetourSlot<CreateDeviceAndSwap11>,
    d3d12_create_dev: DetourSlot<CreateDevice12>,
}

impl DxgiHooks {
    const fn new() -> Self {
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

    fn has_early_redirect(&self) -> bool {
        self.create_factory.is_armed()
            || self.create_factory1.is_armed()
            || self.create_factory2.is_armed()
            || self.d3d11_create_dev.is_armed()
            || self.d3d11_create_dev_swap.is_armed()
            || self.d3d12_create_dev.is_armed()
    }
}

/// Bounded map of swap chains to their last `SetColorSpace1` value (`swap -> (space, tick)`).
struct ColorSpaceTable {
    entries: BTreeMap<usize, (u32, u64)>,
    clock: u64,
}

impl ColorSpaceTable {
    const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            clock: 0,
        }
    }

    fn set(&mut self, swap: usize, space: u32) {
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

    fn get(&self, swap: usize) -> Option<u32> {
        self.entries.get(&swap).map(|(space, _)| *space)
    }

    fn forget(&mut self, swap: usize) -> bool {
        self.entries.remove(&swap).is_some()
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Bounded LRU map of per-swap-chain runtime states (`swap -> (last_used, T)`),
/// providing O(log N) lookup and in-place LRU timestamp updates without `Vec` shifts.
struct SwapStateTable<T> {
    entries: BTreeMap<usize, (u64, T)>,
    clock: u64,
}

impl<T> SwapStateTable<T> {
    const fn new() -> Self {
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
    fn get_mut(&mut self, swap: usize) -> Option<&mut T> {
        let tick = self.next_tick();
        let entry = self.entries.get_mut(&swap)?;
        entry.0 = tick;
        Some(&mut entry.1)
    }

    fn touch_or_insert(
        &mut self,
        swap: usize,
        make: impl FnOnce() -> T,
        evicted: &mut Vec<T>,
    ) -> &mut T {
        if !self.entries.contains_key(&swap) {
            return self.insert(swap, make(), evicted);
        }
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

    fn peek_mut(&mut self, swap: usize) -> Option<&mut T> {
        self.entries.get_mut(&swap).map(|(_, v)| v)
    }

    fn insert(&mut self, swap: usize, value: T, evicted: &mut Vec<T>) -> &mut T {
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

    fn remove(&mut self, swap: usize) -> Option<T> {
        self.entries.remove(&swap).map(|(_, v)| v)
    }

    fn remove_where(&mut self, mut pred: impl FnMut(&T) -> bool) -> Vec<T> {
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

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn any(&self, mut pred: impl FnMut(&T) -> bool) -> bool {
        self.entries.values().any(|(_, v)| pred(v))
    }
}

/// Consolidated DXGI swap-chain, color-space, and lifecycle state.
///
/// Lock discipline:
/// - Both `states` (`video.dxgi.states`) and `color_spaces` (`video.dxgi.color_spaces`)
///   are tracked at `LockLevel::Video` and are never nested (`on_present` reads
///   `color_space()` before acquiring `states`, and defers `d3d12::install()` until
///   after `states` is dropped).
/// - Evicted or destroyed `State` values are dropped outside `states` so COM `Release`
///   and `D3d12Capture` fence waits never execute while holding `states`.
/// - `early_done`, `viewport_dirty`, and `has_color_spaces` are lock-free `AtomicBool`s.
/// - `cs_seq` / `cs_last_swap` / `cs_last_space` form a lock-free seqlock cache for the
///   most recently set HDR swap chain so steady-state `color_space()` avoids locking.
struct DxgiState {
    early_done: AtomicBool,
    viewport_dirty: AtomicBool,
    color_spaces: Mutex<ColorSpaceTable>,
    has_color_spaces: AtomicBool,
    cs_seq: AtomicU32,
    cs_last_swap: AtomicUsize,
    cs_last_space: AtomicU32,
    states: Mutex<SwapStateTable<State>>,
    pending_evicts: [AtomicUsize; MAX_STATES],
    has_pending_evicts: AtomicBool,
}

impl DxgiState {
    const fn new() -> Self {
        Self {
            early_done: AtomicBool::new(false),
            viewport_dirty: AtomicBool::new(true),
            color_spaces: Mutex::new("video.dxgi.color_spaces", ColorSpaceTable::new()),
            has_color_spaces: AtomicBool::new(false),
            cs_seq: AtomicU32::new(0),
            cs_last_swap: AtomicUsize::new(0),
            cs_last_space: AtomicU32::new(0),
            states: Mutex::new("video.dxgi.states", SwapStateTable::new()),
            pending_evicts: [const { AtomicUsize::new(0) }; MAX_STATES],
            has_pending_evicts: AtomicBool::new(false),
        }
    }

    fn queue_pending_evict(&self, swap: usize) {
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
        self.pending_evicts[0].store(swap, Ordering::Release);
        self.has_pending_evicts.store(true, Ordering::Release);
    }

    fn take_pending_evicts(&self) -> Vec<usize> {
        if !self.has_pending_evicts.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(MAX_STATES);
        for slot in &self.pending_evicts {
            let swap = slot.swap(0, Ordering::AcqRel);
            if swap != 0 {
                out.push(swap);
            }
        }
        out
    }

    /// Updates the lock-free seqlock cache (must only be called while holding `color_spaces`).
    fn write_cs_cache(&self, swap: usize, space: u32) {
        SeqLock::new(&self.cs_seq).write(|| {
            self.cs_last_swap.store(swap, Ordering::Relaxed);
            self.cs_last_space.store(space, Ordering::Relaxed);
        });
    }

    fn lookup_color_space(&self, swap: usize) -> Option<u32> {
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

    fn note_color_space(&self, swap: usize, space: u32) {
        let mut table = lock_ordered(
            &self.color_spaces,
            LockLevel::Video,
            "video.dxgi.color_spaces",
        );
        table.set(swap, space);
        self.write_cs_cache(swap, space);
        self.has_color_spaces.store(true, Ordering::Release);
    }

    fn forget_color_space(&self, swap: usize) {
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

static HOOKS: DxgiHooks = DxgiHooks::new();
static STATE: DxgiState = DxgiState::new();

thread_local! {
    /// Inside `early_hooks` or `install`: our own throwaway factory/device creation
    /// passes straight through the early-entry detours.
    static EARLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether early DXGI/D3D11/D3D12 entry-point detours are armed and still waiting to
/// install the full DXGI hooks synchronously on the game's first factory/device call.
pub(super) fn has_early_redirect() -> bool {
    HOOKS.has_early_redirect() && !STATE.early_done.load(Ordering::Acquire)
}

/// Ensures all DXGI hooks (output mode enumeration, swap-chain creation, fullscreen
/// interception, present/resize, VRAM budget) are installed before the game's first
/// DXGI factory or D3D11/D3D12 device call returns.
fn early_hooks() {
    if STATE.early_done.load(Ordering::Acquire) || EARLY.with(|e| e.get()) {
        return;
    }
    let _guard = super::FlagGuard::enter(&EARLY);
    if super::ensure_dxgi_hooks() {
        STATE.early_done.store(true, Ordering::Release);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_factory_hook(riid: *const Guid, out: *mut usize) -> i32 {
        early_hooks();
        HOOKS
            .create_factory
            .call_or(E_FAIL, |h| unsafe { h.call(riid, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_factory1_hook(riid: *const Guid, out: *mut usize) -> i32 {
        early_hooks();
        HOOKS
            .create_factory1
            .call_or(E_FAIL, |h| unsafe { h.call(riid, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_factory2_hook(flags: u32, riid: *const Guid, out: *mut usize) -> i32 {
        early_hooks();
        HOOKS
            .create_factory2
            .call_or(E_FAIL, |h| unsafe { h.call(flags, riid, out) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn d3d11_create_device_hook(
        adapter: usize,
        driver_type: u32,
        software: usize,
        flags: u32,
        levels: *const u32,
        num_levels: u32,
        sdk_version: u32,
        device: *mut usize,
        feature_level: *mut u32,
        context: *mut usize,
    ) -> i32  {
        early_hooks();
        HOOKS.d3d11_create_dev.call_or(E_FAIL, |h| unsafe {
            h.call(adapter, driver_type, software, flags, levels, num_levels, sdk_version, device, feature_level, context)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn d3d11_create_device_and_swap_hook(
        adapter: usize,
        driver_type: u32,
        software: usize,
        flags: u32,
        levels: *const u32,
        num_levels: u32,
        sdk_version: u32,
        swap_desc: *const SwapChainDesc,
        swap_chain: *mut usize,
        device: *mut usize,
        feature_level: *mut u32,
        context: *mut usize,
    ) -> i32  {
        early_hooks();
        HOOKS.d3d11_create_dev_swap.call_or(E_FAIL, |h| unsafe {
            h.call(adapter, driver_type, software, flags, levels, num_levels, sdk_version, swap_desc, swap_chain, device, feature_level, context)
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn d3d12_create_device_hook(
        adapter: usize,
        min_feature_level: u32,
        riid: *const Guid,
        device: *mut usize,
    ) -> i32 {
        if !STATE.early_done.load(Ordering::Acquire)
            && !EARLY.with(|e| e.get())
            && com::module("dxgi.dll").is_null()
        {
            let _ = com::load("dxgi.dll");
        }
        early_hooks();
        // Keep `EARLY` set across the real `D3D12CreateDevice` call so an internal
        // `CreateDXGIFactory*` callback can never re-enter `dxgi::install()` ->
        // `d3d12::install()` -> `D3D12CreateDevice` while D3D12's internal init lock
        // is held on this thread.
        let _guard = super::FlagGuard::enter(&EARLY);
        HOOKS.d3d12_create_dev.call_or(E_FAIL, |real| unsafe {
            real.call(adapter, min_feature_level, riid, device)
        })
    }
}

/// Called from `video::module_loaded` under the loader lock when `dxgi.dll`, `d3d11.dll`,
/// or `d3d12.dll` loads in a split-screen copy: arms lightweight entry-point detours so
/// the full DXGI hooks (`install`) go in synchronously before the game's first
/// factory/device call instead of racing an async background thread. Returns true when
/// entry-point detours are armed so `module_loaded` skips spawning the background
/// `peerparty-video` thread.
pub fn redirect(name: &str, module: windows_sys::Win32::Foundation::HMODULE) -> bool {
    if !(crate::window::in_pane() || crate::window::compositor_capture())
        || STATE.early_done.load(Ordering::Acquire)
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    let (n, total) = match lower.as_str() {
        "dxgi.dll" => {
            let a0 = com::proc(module, c"CreateDXGIFactory");
            let a1 = com::proc(module, c"CreateDXGIFactory1").filter(|&a| Some(a) != a0);
            let a2 = com::proc(module, c"CreateDXGIFactory2")
                .filter(|&a| Some(a) != a0 && Some(a) != a1);
            let count = || {
                usize::from(HOOKS.create_factory.get().is_some_and(|h| h.is_enabled()))
                    + usize::from(HOOKS.create_factory1.get().is_some_and(|h| h.is_enabled()))
                    + usize::from(HOOKS.create_factory2.get().is_some_and(|h| h.is_enabled()))
            };
            let before = count();
            crate::sys::detour::batch(|| {
                if let Some(a) = a0 {
                    let _ = HOOKS.create_factory.try_arm_at(
                        a,
                        create_factory_hook as CreateFactory,
                        "video",
                        "CreateDXGIFactory",
                        true,
                    );
                }
                if let Some(a) = a1 {
                    let _ = HOOKS.create_factory1.try_arm_at(
                        a,
                        create_factory1_hook as CreateFactory,
                        "video",
                        "CreateDXGIFactory1",
                        true,
                    );
                }
                if let Some(a) = a2 {
                    let _ = HOOKS.create_factory2.try_arm_at(
                        a,
                        create_factory2_hook as CreateFactory2,
                        "video",
                        "CreateDXGIFactory2",
                        true,
                    );
                }
            });
            (count().saturating_sub(before), 3)
        }
        "d3d11.dll" => {
            let a0 = com::proc(module, c"D3D11CreateDevice");
            let a1 = com::proc(module, c"D3D11CreateDeviceAndSwapChain").filter(|&a| Some(a) != a0);
            let count = || {
                usize::from(HOOKS.d3d11_create_dev.get().is_some_and(|h| h.is_enabled()))
                    + usize::from(
                        HOOKS
                            .d3d11_create_dev_swap
                            .get()
                            .is_some_and(|h| h.is_enabled()),
                    )
            };
            let before = count();
            crate::sys::detour::batch(|| {
                if let Some(a) = a0 {
                    let _ = HOOKS.d3d11_create_dev.try_arm_at(
                        a,
                        d3d11_create_device_hook as CreateDevice11,
                        "video",
                        "D3D11CreateDevice",
                        true,
                    );
                }
                if let Some(a) = a1 {
                    let _ = HOOKS.d3d11_create_dev_swap.try_arm_at(
                        a,
                        d3d11_create_device_and_swap_hook as CreateDeviceAndSwap11,
                        "video",
                        "D3D11CreateDeviceAndSwapChain",
                        true,
                    );
                }
            });
            (count().saturating_sub(before), 2)
        }
        "d3d12.dll" => {
            let a0 = com::proc(module, c"D3D12CreateDevice");
            let before = usize::from(HOOKS.d3d12_create_dev.get().is_some_and(|h| h.is_enabled()));
            crate::sys::detour::batch(|| {
                if let Some(a) = a0 {
                    let _ = HOOKS.d3d12_create_dev.try_arm_at(
                        a,
                        d3d12_create_device_hook as CreateDevice12,
                        "video",
                        "D3D12CreateDevice",
                        true,
                    );
                }
            });
            let after = usize::from(HOOKS.d3d12_create_dev.get().is_some_and(|h| h.is_enabled()));
            (after.saturating_sub(before), 1)
        }
        _ => return HOOKS.has_early_redirect(),
    };
    if n > 0 {
        log!(
            "video: {name} loaded in a split-screen copy: {n} of {total} entry point(s) hooked; DXGI hooks go in before the game's first factory/device call"
        );
    }
    HOOKS.has_early_redirect()
}

/// Collects active D3D11/D3D12 capture ring generations from evicted swap chain states.
fn collect_generations(states: &[State]) -> Vec<u32> {
    let mut generations = Vec::new();
    for s in states {
        if let Some(g) = s.capture11.generation() {
            generations.push(g);
        }
        if let Some(g) = s.capture12.generation() {
            generations.push(g);
        }
    }
    generations
}

/// Evicts any swap chains whose destruction callback couldn't acquire `STATE.states`
/// immediately. Must be called outside `STATE.states` and `STATE.color_spaces`.
fn drain_pending_evicts() {
    let pending = STATE.take_pending_evicts();
    if pending.is_empty() {
        return;
    }
    let (removed, dead_devs) = {
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        let mut removed = Vec::with_capacity(pending.len());
        let mut dead_devs = Vec::new();
        for &swap in &pending {
            if let Some(s) = st.remove(swap) {
                if let Kind::D3d12(dev) = s.kind
                    && !st.any(|other| other.kind == Kind::D3d12(dev))
                    && !dead_devs.contains(&dev)
                {
                    dead_devs.push(dev);
                }
                removed.push(s);
            }
        }
        (removed, dead_devs)
    };
    if !removed.is_empty() {
        let count = removed.len();
        let generations = collect_generations(&removed);
        capture::clear_surface_for(&generations);
        drop(removed);
        log!("video: DXGI swap chain destroyed: released {count} swap chain state(s)");
    }
    for swap in pending {
        STATE.forget_color_space(swap);
        d3d12::forget_swap(swap);
    }
    for dev in dead_devs {
        d3d12::forget_device(dev);
    }
}

/// Evicts `swap`'s tracked runtime state (dropping COM refs outside `STATE.states`).
/// Returns `(evicted, dead_d3d12_device)` when `swap` was the last tracked swap chain
/// on a D3D12 device.
fn evict_swap_state(swap: usize) -> (bool, Option<usize>) {
    drain_pending_evicts();
    if swap == 0 {
        return (false, None);
    }
    let (removed, dead_dev) = {
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        let removed = st.remove(swap);
        let dead_dev = removed.as_ref().and_then(|s| match s.kind {
            Kind::D3d12(dev) if !st.any(|other| other.kind == Kind::D3d12(dev)) => Some(dev),
            _ => None,
        });
        (removed, dead_dev)
    };
    let evicted = if let Some(s) = removed {
        let generations = collect_generations(std::slice::from_ref(&s));
        capture::clear_surface_for(&generations);
        // Drop outside `STATE.states` so COM Release and D3d12Capture fence waits never run
        // while holding the lock (or risk re-entrant destruction callback deadlocks).
        drop(s);
        true
    } else {
        false
    };
    (evicted, dead_dev)
}

/// Non-blocking eviction invoked from `ID3DDestructionNotifier` when a swap chain's COM
/// refcount hits zero. Uses `try_lock()` and drops `State` outside the lock so it can
/// never deadlock if invoked re-entrantly on a thread already holding `STATE`.
fn evict_swap_nonblocking(swap: usize) {
    if swap == 0 {
        return;
    }
    let (removed, dead_dev) = if let Some(mut st) = STATE.states.try_lock() {
        let removed = st.remove(swap);
        let dead_dev = removed.as_ref().and_then(|s| match s.kind {
            Kind::D3d12(dev) if !st.any(|other| other.kind == Kind::D3d12(dev)) => Some(dev),
            _ => None,
        });
        (removed, dead_dev)
    } else {
        STATE.queue_pending_evict(swap);
        (None, None)
    };
    if STATE.has_color_spaces.load(Ordering::Acquire)
        && let Some(mut table) = STATE.color_spaces.try_lock()
    {
        table.forget(swap);
        if STATE.cs_last_swap.load(Ordering::Relaxed) == swap {
            STATE.write_cs_cache(0, 0);
        }
        STATE
            .has_color_spaces
            .store(!table.is_empty(), Ordering::Release);
    }
    if let Some(s) = removed {
        let generations = collect_generations(std::slice::from_ref(&s));
        capture::clear_surface_for(&generations);
        drop(s);
        log!("video: DXGI swap chain 0x{swap:x} destroyed: released 1 swap chain state(s)");
    }
    d3d12::forget_swap(swap);
    if let Some(dev) = dead_dev {
        d3d12::forget_device(dev);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn swap_destroyed_callback(data: *mut std::ffi::c_void) {
        let swap = data as usize;
        if swap == 0 {
            return;
        }
        let _ = std::panic::catch_unwind(|| evict_swap_nonblocking(swap));
    }
}

/// Registers an `ID3DDestructionNotifier` callback on `swap_ref` so its tracked state
/// and colour space are evicted automatically when the swap chain is destroyed, without
/// holding a COM reference to the swap chain. Must be called outside `STATE.states`.
fn register_swap_destruction_notifier(swap_ref: &ComPtr<IDXGISwapChain>) {
    let Some(notifier) = swap_ref.query::<ID3DDestructionNotifier>() else {
        return;
    };
    let mut callback_id = 0u32;
    let _hr: i32 = com::com_call!(
        notifier.as_raw(),
        3,
        (
            swap_destroyed_callback as DestructionCallback => DestructionCallback,
            swap_ref.as_raw() as *mut std::ffi::c_void => *mut std::ffi::c_void,
            &mut callback_id => *mut u32,
        ) -> i32
    );
}

/// Swap chain `swap` was made or retired: evict any stale runtime state and colour space
/// from an earlier swap chain at the same address.
pub(super) fn forget(swap: usize) {
    let _ = evict_swap_state(swap);
    STATE.forget_color_space(swap);
}

fn note_color_space(swap: usize, space: u32) {
    STATE.note_color_space(swap, space);
}

/// How `swap`'s frames (in `format`) are encoded: what the game set, else scRGB for a
/// float swap chain (what Windows takes those as) and sRGB for the rest.
pub(super) fn color_space(swap: usize, format: u32) -> u32 {
    use peerparty_protocol::frame_ring::{COLOR_SPACE_SCRGB, COLOR_SPACE_SRGB};
    if let Some(c) = STATE.lookup_color_space(swap) {
        return c;
    }
    if capture::typeless(format) == 9 {
        COLOR_SPACE_SCRGB
    } else {
        COLOR_SPACE_SRGB
    }
}

/// The swap chain's device, by API (its reference held by the `State`'s `HeldDevice`).
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    D3d11(usize),
    D3d12(usize),
    /// Neither (Direct3D 10): nothing drawn or copied.
    Other,
}

enum Drawer {
    D3d11(d3d11::Renderer),
    D3d12(d3d12::Renderer),
    /// It couldn't be made: not tried again for this swap chain.
    None,
}

/// Owned COM reference to the swap chain's underlying device.
enum HeldDevice {
    D3d11(ComPtr<ID3D11Device>),
    D3d12(ComPtr<ID3D12Device>),
    Other,
}

impl HeldDevice {
    fn kind(&self) -> Kind {
        match self {
            Self::D3d11(dev) => Kind::D3d11(dev.as_raw()),
            Self::D3d12(dev) => Kind::D3d12(dev.as_raw()),
            Self::Other => Kind::Other,
        }
    }
}

/// One swap chain's drawing and copying. Its device is held, so a swap chain made later
/// at a released one's address (with another device) can't be taken for it with a device
/// that's gone: the device is compared too.
struct State {
    swap: usize,
    window: usize,
    kind: Kind,
    /// Made the first time the overlay is drawn.
    drawer: Option<Drawer>,
    capture11: D3d11Capture,
    capture12: D3d12Frames,
    /// Last: let go after everything made on it.
    _device: HeldDevice,
}

/// Releases all swap chain states, capture rings, overlay drawers and D3D12 queue refs
/// owned by `hwnd` when that window is destroyed, so PeerParty drops its COM refs before
/// the game tears down its device and the compositor stops waiting on its shared fences.
pub(super) fn window_destroyed(hwnd: usize) -> bool {
    if hwnd == 0 {
        return false;
    }
    super::forget_higher_layer(hwnd);
    STATE.viewport_dirty.store(true, Ordering::Release);
    drain_pending_evicts();
    let released_virtual = super::virtual_swapchain::window_destroyed(hwnd);
    let (removed, dead_d3d12_devs) = {
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        let removed = st.remove_where(|s| s.window == hwnd);
        if removed.is_empty() {
            return released_virtual;
        }
        let mut dead_devs = Vec::new();
        for s in &removed {
            if let Kind::D3d12(dev) = s.kind
                && !dead_devs.contains(&dev)
                && !st.any(|other| other.kind == Kind::D3d12(dev))
            {
                dead_devs.push(dev);
            }
        }
        (removed, dead_devs)
    };
    // Tell the host before draining/releasing locally so the compositor starts dropping
    // its opened handles to this window's shared textures and fences without disturbing
    // surviving swap chains owned by other windows.
    let generations = collect_generations(&removed);
    capture::clear_surface_for(&generations);
    let count = removed.len();
    let swaps: Vec<usize> = removed.iter().map(|s| s.swap).collect();
    // Drop outside STATES: D3d12Capture::drop waits briefly for its last copy fence and
    // releases COM objects.
    drop(removed);
    for swap in swaps {
        forget(swap);
        super::fullscreen::forget_swap(swap);
        d3d12::forget_swap(swap);
    }
    for dev in dead_d3d12_devs {
        d3d12::forget_device(dev);
    }
    log!("video: window 0x{hwnd:x} destroyed: released {count} swap chain state(s)");
    true
}

pub fn install() -> bool {
    if com::module("dxgi.dll").is_null() {
        return false;
    }
    let _early = super::FlagGuard::enter(&EARLY);
    let Some(win) = HiddenWindow::new() else {
        return false;
    };
    type Create = unsafe extern "system" fn(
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
    let Some(f) = com::proc(com::load("d3d11.dll"), c"D3D11CreateDeviceAndSwapChain") else {
        return false;
    };
    let create: Create = unsafe { std::mem::transmute(f) };
    let desc = SwapChainDesc {
        width: 64,
        height: 64,
        refresh_num: 60,
        refresh_den: 1,
        format: 28,
        scanline: 0,
        scaling: 0,
        sample_count: 1,
        sample_quality: 0,
        usage: 0x20,
        buffer_count: 1,
        window: win.0 as usize,
        windowed: 1,
        effect: 0,
        flags: 0,
    };
    let (mut swap_raw, mut dev_raw, mut fl, mut ctx_raw) = (0usize, 0usize, 0u32, 0usize);
    // WARP, else the GPU's driver (Wine's DXGI and DXVK have no WARP).
    let mut hr = 0;
    for driver in [5u32, 1] {
        hr = unsafe {
            create(
                0,
                driver,
                0,
                0,
                std::ptr::null(),
                0,
                7,
                &desc,
                &mut swap_raw,
                &mut dev_raw,
                &mut fl,
                &mut ctx_raw,
            )
        };
        if hr >= 0 && swap_raw != 0 {
            break;
        }
        log!(
            "video: no throwaway {} swap chain ({hr:#x})",
            if driver == 5 { "WARP" } else { "hardware" }
        );
    }
    if hr < 0 {
        log!("video: no throwaway swap chain; DXGI not hooked");
        return false;
    }
    let Some(swap) = (unsafe { ComPtr::<IDXGISwapChain>::from_raw(swap_raw) }) else {
        log!("video: no throwaway swap chain; DXGI not hooked");
        return false;
    };
    let dev = unsafe { ComPtr::<ID3D11Device>::from_raw(dev_raw) };
    let ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) };
    let unwrapped_swap = unsafe { com::unwrap_reshade::<IDXGISwapChain>(swap.as_raw()) };
    let target_swap = unwrapped_swap.as_ref().unwrap_or(&swap);
    let target_swap_raw = target_swap.as_raw();
    let present = target_swap.present_slot();
    let resize = target_swap.resize_buffers_slot();
    let swap1 = target_swap.query::<IDXGISwapChain1>();
    let present1 = swap1.as_ref().map(DxgiSwapChain1Ext::present1_slot);
    let swap3 = target_swap.query::<IDXGISwapChain3>();
    let resize1 = swap3.as_ref().map(DxgiSwapChain3Ext::resize_buffers1_slot);
    let set_color_space = swap3.as_ref().map(DxgiSwapChain3Ext::set_color_space1_slot);
    let fullscreen = super::fullscreen::install_dxgi(target_swap_raw);
    drop(swap3);
    drop(swap1);
    drop(unwrapped_swap);
    drop(swap);
    drop(ctx);
    drop(dev);
    drop(win);
    d3d12::install();
    super::vram::install_dxgi();
    crate::sys::detour::batch(|| {
        arm(&HOOKS.present, present, present_hook as Present, "Present");
        arm(
            &HOOKS.resize,
            resize,
            resize_hook as Resize,
            "ResizeBuffers",
        );
        if let Some(a) = present1 {
            arm(&HOOKS.present1, a, present1_hook as Present1, "Present1");
        }
        if let Some(a) = resize1 {
            arm(&HOOKS.resize1, a, resize1_hook as Resize1, "ResizeBuffers1");
        }
        if let Some(a) = set_color_space {
            arm(
                &HOOKS.set_color_space,
                a,
                set_color_space_hook as SetColorSpace,
                "SetColorSpace1",
            );
        }
    });
    let any_enabled = HOOKS.present.get().is_some_and(|h| h.is_enabled())
        || HOOKS.resize.get().is_some_and(|h| h.is_enabled())
        || HOOKS.present1.get().is_some_and(|h| h.is_enabled())
        || HOOKS.resize1.get().is_some_and(|h| h.is_enabled())
        || HOOKS.set_color_space.get().is_some_and(|h| h.is_enabled());
    STATE.early_done.store(true, Ordering::Release);
    log!("video: {fullscreen} DXGI fullscreen calls hooked (a copy in a pane stays windowed)");
    any_enabled
}

fn arm<T>(slot: &DetourSlot<T>, addr: usize, detour: T, label: &str)
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    let _ = slot.try_arm_at(addr, detour, "video", label, true);
}

/// `swap`'s device by API, and its owned COM reference.
fn kind_of(swap: &ComPtr<IDXGISwapChain>) -> (Kind, HeldDevice) {
    if let Some(dev) = swap.device_d3d11() {
        let held = HeldDevice::D3d11(dev);
        (held.kind(), held)
    } else if let Some(dev) = swap.device_d3d12() {
        let held = HeldDevice::D3d12(dev);
        (held.kind(), held)
    } else {
        (Kind::Other, HeldDevice::Other)
    }
}

/// `swap`'s state (looked up in O(log N) and marked most recently used, or created).
fn state_for<'a>(
    st: &'a mut SwapStateTable<State>,
    swap_ref: &ComPtr<IDXGISwapChain>,
    window: usize,
    evicted: &mut Vec<State>,
    register_notifier: &mut bool,
) -> &'a mut State {
    let swap = swap_ref.as_raw();
    let existing_kind = st.peek_mut(swap).map(|s| s.kind);
    let replacement = match existing_kind {
        Some(cached_kind) => {
            // Fast path: check the cached device kind first so D3D12 doesn't pay a failing
            // `IID_ID3D11DEVICE` QI every frame.
            let same_device = match cached_kind {
                Kind::D3d11(dev) => swap_ref.device_d3d11().is_some_and(|d| d.as_raw() == dev),
                Kind::D3d12(dev) => swap_ref.device_d3d12().is_some_and(|d| d.as_raw() == dev),
                Kind::Other => false,
            };
            if same_device {
                None
            } else {
                let (kind, held) = kind_of(swap_ref);
                if cached_kind == kind {
                    None
                } else {
                    log!(
                        "video: a swap chain made where a released one was (another device): its drawing and copying start over"
                    );
                    Some((kind, held, false))
                }
            }
        }
        None => {
            let (kind, held) = kind_of(swap_ref);
            Some((kind, held, true))
        }
    };
    if let Some((kind, held, is_new)) = replacement {
        *register_notifier = true;
        let was_one = is_new && st.len() == 1;
        let s = st.insert(
            swap,
            State {
                swap,
                window,
                kind,
                drawer: None,
                capture11: D3d11Capture::default(),
                capture12: D3d12Frames::default(),
                _device: held,
            },
            evicted,
        );
        if was_one {
            log!(
                "video: the game presents more than one swap chain; each keeps its own drawing and copying"
            );
        }
        s
    } else {
        let s = st.touch_or_insert(
            swap,
            || {
                *register_notifier = true;
                let (kind, held) = kind_of(swap_ref);
                State {
                    swap,
                    window,
                    kind,
                    drawer: None,
                    capture11: D3d11Capture::default(),
                    capture12: D3d12Frames::default(),
                    _device: held,
                }
            },
            evicted,
        );
        if window != 0 {
            s.window = window;
        }
        s
    }
}

/// The overlay's drawer for `s`, made the first time. None while a Direct3D 12 game's
/// queue isn't known: neither the one its swap chain was made on nor one it submitted on
/// (its ExecuteCommandLists hook is deferred via `need_d3d12_install` so detour arming
/// runs after `STATE.states` is dropped).
fn drawer<'a>(s: &'a mut State, need_d3d12_install: &mut bool) -> Option<&'a mut Drawer> {
    let (kind, swap) = (s.kind, s.swap);
    // The swap chain moved to another queue (ResizeBuffers1) or a presenting direct queue
    // was later observed during `IN_PRESENT`: redraw on that one now.
    if let Some(Drawer::D3d12(r)) = &s.drawer
        && d3d12::swap_queue(swap)
            .or_else(|| match kind {
                Kind::D3d12(dev) => d3d12::queue_of(dev),
                _ => None,
            })
            .is_some_and(|q| q.raw() != r.queue)
    {
        s.drawer = None;
    }
    if s.drawer.is_none()
        && let Kind::D3d12(dev) = kind
        && d3d12::swap_queue(swap).is_none()
        && !d3d12::queue_known(dev)
    {
        *need_d3d12_install = true;
        return None;
    }
    Some(s.drawer.get_or_insert_with(|| {
        match kind {
            Kind::D3d11(dev) => d3d11::Renderer::new(dev)
                .map(Drawer::D3d11)
                .unwrap_or(Drawer::None),
            Kind::D3d12(dev) => d3d12::Renderer::new(dev, swap)
                .map(Drawer::D3d12)
                .unwrap_or(Drawer::None),
            Kind::Other => Drawer::None,
        }
    }))
}

/// Handles outbound capture, viewport reporting, and inbound overlay blitting for `swap`.
fn on_present(swap: usize, lower: bool) {
    let f = frame();
    let cap = capture::enabled();
    let dirty = STATE.viewport_dirty.swap(false, Ordering::AcqRel);
    let pending = super::fullscreen::has_pending_resize();
    let refresh_higher = !lower && super::higher_layer_needs_refresh();
    if f.is_none() && !cap && !dirty && !pending && !refresh_higher {
        return;
    }

    let Some(swap_ref) = (unsafe { ComRef::<IDXGISwapChain>::from_raw(swap) }) else {
        return;
    };
    let Ok(desc) = swap_ref.desc() else {
        return;
    };
    if desc.width > 0 && desc.height > 0 {
        super::fullscreen::note_backbuffer_size(swap, desc.width, desc.height);
        if pending {
            super::fullscreen::note_swapchain_present(swap, desc.width, desc.height, desc.window);
        }
    }

    // Drawn with Vulkan underneath: the Vulkan hooks draw into and copy these frames, and
    // what this side made for the swap chain goes (or the session would get two sets).
    if lower {
        let removed =
            lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states").remove(swap);
        if let Some(removed) = removed {
            drop(removed);
            log!(
                "video: this swap chain's frames go through Vulkan underneath (a translation layer): drawn into and copied there; this side's drawing and copying let go"
            );
        }
    }
    let (f, cap) = if lower { (None, false) } else { (f, cap) };
    if f.is_none() && !cap {
        let api = if swap_ref.device_d3d11().is_some() {
            "d3d11"
        } else if swap_ref.device_d3d12().is_some() {
            "d3d12"
        } else {
            "dxgi"
        };
        if !lower && api != "dxgi" {
            super::note_higher_layer_present(desc.window, api);
        }
        super::report_viewport(desc.width, desc.height, desc.window, api);
        return;
    }

    // Drain any deferred swap-chain destructions before reading color space or locking `states`.
    drain_pending_evicts();

    // Read color space before acquiring `STATE.states` so `color_spaces` and `states`
    // are never nested at `LockLevel::Video`.
    let space = color_space(swap, desc.format);
    let hdr10 = space == peerparty_protocol::frame_ring::COLOR_SPACE_HDR10;
    let mut need_d3d12_install = false;
    let mut register_notifier = false;
    {
        let mut evicted = Vec::new();
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        let s = state_for(
            &mut st,
            &swap_ref,
            desc.window,
            &mut evicted,
            &mut register_notifier,
        );
        match s.kind {
            Kind::D3d11(dev) => {
                super::note_higher_layer_present(desc.window, "d3d11");
                super::report_viewport(desc.width, desc.height, desc.window, "d3d11");
                if let Some(tex) = swap_ref.get_buffer_d3d11(0) {
                    if let Some(f) = f
                        && let Some(Drawer::D3d11(r)) = drawer(s, &mut need_d3d12_install)
                        && let Some(rtv) = r.rtv_for_tex(&tex)
                    {
                        r.hdr10 = hdr10;
                        r.draw_rtv(&rtv, desc.width, desc.height, &f);
                        super::drew("Direct3D 11");
                    }
                    // After the overlay: the session shows the frame as the window would.
                    if cap {
                        s.capture11.capture(dev, tex.as_raw(), space);
                    }
                }
            }
            Kind::D3d12(dev) => {
                super::note_higher_layer_present(desc.window, "d3d12");
                super::report_viewport(desc.width, desc.height, desc.window, "d3d12");
                if let Some(f) = f
                    && let Some(Drawer::D3d12(r)) = drawer(s, &mut need_d3d12_install)
                    && r.draw(swap, desc.width, desc.height, &f, hdr10)
                {
                    super::drew("Direct3D 12");
                }
                if cap && capture::pixels() {
                    // Under Wine a Direct3D 12 game draws through VKD3D, whose Vulkan frames are
                    // read back; Direct3D 12's own aren't (yet).
                    crate::log_throttled!(1, |_| log!(
                        "video: this Direct3D 12 game's frames can't be read back as pixels; the session doesn't show them"
                    ));
                } else if cap {
                    // The copy goes on the queue the swap chain presents on, after the frame:
                    // the one it was made on, else the first direct queue the game used (its
                    // ExecuteCommandLists hook goes in after `STATE.states` drops).
                    match d3d12::swap_queue(swap).or_else(|| d3d12::queue_of(dev)) {
                        Some(queue) => s.capture12.capture(dev, queue.raw(), swap, space),
                        None => {
                            need_d3d12_install = true;
                            crate::log_throttled!(1, |_| log!(
                                "video: waiting to see the Direct3D 12 game's command queue before copying its frames"
                            ));
                        }
                    }
                }
            }
            Kind::Other => {
                super::report_viewport(desc.width, desc.height, desc.window, "dxgi");
            }
        }
    }
    if register_notifier {
        register_swap_destruction_notifier(&swap_ref);
    }
    if need_d3d12_install {
        d3d12::install();
    }
}

/// Lets go of the back buffers before the game resizes them. The frames' copies hold
/// none between frames, so they stay: they're remade when the buffers' size, format or
/// colour space changes (a game may call this every frame without changing anything, and
/// a new set each time would leave the session's pane between sets).
fn before_resize(swap: usize, w: u32, h: u32) {
    crate::log_throttled!(3, |n| log!(
        "video: the game resizes its swap chain's buffers to {w}x{h} (0: its window's size) (call {n})"
    ));
    let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
    if let Some(s) = st.peek_mut(swap)
        && let Some(Drawer::D3d12(r)) = &mut s.drawer
    {
        r.release_buffers();
    }
}

/// Records the outcome of a `ResizeBuffers` / `ResizeBuffers1` call only once DXGI accepts
/// it; an explicit size feeds `exclusive_fit` / `swapchain_fit`, while `(0, 0)` (window's
/// client size) cancels any pending non-pane `swapchain_fit` resize on `swap`.
fn after_resize(swap: usize, w: u32, h: u32, hr: i32) {
    if hr < 0 {
        return;
    }
    STATE.viewport_dirty.store(true, Ordering::Release);
    if w > 0 && h > 0 {
        super::fullscreen::note_backbuffer_size(swap, w, h);
        super::fullscreen::note_requested(swap, w, h, window_of(swap), "DXGI");
    } else {
        super::fullscreen::cancel_pending_resize(swap);
    }
}

/// The window `swap` presents to.
fn window_of(swap: usize) -> usize {
    let Some(swap_ref) = (unsafe { ComRef::<IDXGISwapChain>::from_raw(swap) }) else {
        return 0;
    };
    swap_ref.desc().map_or(0, |d| d.window)
}

thread_local! {
    /// Inside one of our present hooks: a present that calls the other one internally
    /// draws once.
    static IN_PRESENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Inside the underlying DXGI `Present`/`Present1` call (excluding PeerParty's own
    /// `on_present` overlay/capture submissions) so `d3d12.rs` only promotes the queue
    /// DXGI itself submits on.
    static IN_REAL_PRESENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread is currently inside the underlying DXGI `Present`/`Present1` call.
pub(super) fn in_present() -> bool {
    IN_REAL_PRESENT.with(|p| p.get())
}

fn presenting(swap: usize, flags: u32, real: impl FnOnce(bool) -> i32) -> i32 {
    // Nested DXGI present inside a Direct3D 9 present (e.g. D3D9On12 presenting its
    // internal swap chain): d3d9.rs already drew the overlay, captured, and paced.
    if super::d3d9::in_present() {
        return not_occluded(real(capture::wanted()));
    }
    let guard = super::FlagGuard::enter(&IN_PRESENT);
    let outer = guard.is_outer();
    let mut pace_active = false;
    let mut suppress_sync = false;
    if outer && flags & 1 == 0 {
        let lower = super::lower_layer_presents(|| window_of(swap));
        if !lower {
            super::presented();
            pace_active = capture::pacing_wanted();
            suppress_sync = pace_active;
        } else if capture::pace_active() {
            // Vulkan (`vulkan.rs`) calls `capture::pace()` itself; clear DXGI's sync
            // interval so DXVK/VKD3D doesn't double-VSync on an occluded XWayland window
            // while PeerParty's frame pacer is already capping this copy.
            suppress_sync = true;
        }

        let _ = std::panic::catch_unwind(|| on_present(swap, lower));
    }
    let hr = {
        let _real_guard = super::FlagGuard::enter(&IN_REAL_PRESENT);
        real(suppress_sync)
    };
    drop(guard);
    if outer {
        if is_device_removed_hr(hr) {
            let _ = std::panic::catch_unwind(|| {
                let (evicted, dead_dev) = evict_swap_state(swap);
                if let Some(dev) = dead_dev {
                    d3d12::forget_device(dev);
                }
                if evicted {
                    log!(
                        "video: DXGI Present returned {hr:#x} (device removed/reset); evicted swap chain state"
                    );
                }
            });
        }
        if pace_active {
            capture::pace();
        }
    }
    not_occluded(hr)
}

/// DXGI_STATUS_OCCLUDED.
const OCCLUDED: i32 = 0x087A_0001;

/// A split-screen copy's window is behind the session's: its presents are answered as
/// shown, so a game that stops drawing while hidden keeps going.
fn not_occluded(hr: i32) -> i32 {
    if hr == OCCLUDED && crate::window::in_pane() {
        0
    } else {
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn present_hook(swap: usize, sync: u32, flags: u32) -> i32 {
        presenting(swap, flags, |paced| {
            HOOKS
                .present
                .call_or(E_FAIL, |h| unsafe { h.call(swap, if paced { 0 } else { sync }, flags) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn present1_hook(swap: usize, sync: u32, flags: u32, params: usize) -> i32 {
        presenting(swap, flags, |paced| {
            HOOKS
                .present1
                .call_or(E_FAIL, |h| unsafe { h.call(swap, if paced { 0 } else { sync }, flags, params) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn resize_hook(swap: usize, n: u32, w: u32, h: u32, fmt: u32, flags: u32) -> i32 {
        let _ = std::panic::catch_unwind(|| before_resize(swap, w, h));
        let flags = super::fullscreen::keep_flags(flags, super::fullscreen::keep_windowed());
        let hr = HOOKS
            .resize
            .call_or(E_FAIL, |hook| unsafe { hook.call(swap, n, w, h, fmt, flags) });
        let _ = std::panic::catch_unwind(|| after_resize(swap, w, h, hr));
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_color_space_hook(swap: usize, space: u32) -> i32 {
        let hr = HOOKS
            .set_color_space
            .call_or(E_FAIL, |hook| unsafe { hook.call(swap, space) });
        if hr >= 0 {
            let _ = std::panic::catch_unwind(|| {
                if color_space(swap, 0) != space {
                    log!("video: the game's frames are in colour space {space}");
                }
                note_color_space(swap, space);
            });
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn resize1_hook(swap: usize, n: u32, w: u32, h: u32, fmt: u32, flags: u32, mask: *const u32, queues: *const usize) -> i32 {
        let _ = std::panic::catch_unwind(|| before_resize(swap, w, h));
        let flags = super::fullscreen::keep_flags(flags, super::fullscreen::keep_windowed());
        let hr = HOOKS
            .resize1
            .call_or(E_FAIL, |hook| unsafe { hook.call(swap, n, w, h, fmt, flags, mask, queues) });
        let _ = std::panic::catch_unwind(|| after_resize(swap, w, h, hr));
        // A Direct3D 12 swap chain may present on another queue from here on (the first
        // buffer's): the overlay and the copies follow it. `BufferCount == 0` preserves
        // the existing buffer count (>= 1), so `queues[0]` is still valid when non-null.
        if hr >= 0 && !queues.is_null() {
            let q = unsafe { *queues };
            if q != 0 {
                let _ = std::panic::catch_unwind(|| d3d12::note_swap(swap, q));
            }
        }
        hr
    }
}

#[cfg(test)]
mod tests {
    use super::super::capture;
    use super::*;

    #[test]
    fn early_guard_restores_nested_reentrancy_flag() {
        assert!(!EARLY.with(|e| e.get()));
        {
            let _outer = super::super::FlagGuard::enter(&EARLY);
            assert!(EARLY.with(|e| e.get()));
            {
                let _inner = super::super::FlagGuard::enter(&EARLY);
                assert!(EARLY.with(|e| e.get()));
            }
            assert!(
                EARLY.with(|e| e.get()),
                "outer guard still active after inner drop"
            );
        }
        assert!(!EARLY.with(|e| e.get()), "flag cleared after outer drop");
    }

    /// What a game set sticks to its swap chain until one is made at the same address;
    /// without it a float swap chain is scRGB and the rest sRGB.
    #[test]
    fn colour_spaces_follow_their_swap_chain() {
        use peerparty_protocol::frame_ring::{
            COLOR_SPACE_HDR10, COLOR_SPACE_SCRGB, COLOR_SPACE_SRGB,
        };
        let (a, b) = (0x7000_1230usize, 0x7000_4560usize);
        assert_eq!(color_space(a, 24), COLOR_SPACE_SRGB);
        assert_eq!(color_space(a, 10), COLOR_SPACE_SCRGB);
        note_color_space(a, COLOR_SPACE_HDR10);
        assert_eq!(color_space(a, 24), COLOR_SPACE_HDR10);
        assert_eq!(
            color_space(b, 24),
            COLOR_SPACE_SRGB,
            "another swap chain's own"
        );
        note_color_space(a, COLOR_SPACE_SRGB);
        assert_eq!(color_space(a, 24), COLOR_SPACE_SRGB, "HDR turned off");
        note_color_space(a, COLOR_SPACE_HDR10);
        forget(a);
        assert_eq!(
            color_space(a, 24),
            COLOR_SPACE_SRGB,
            "a new swap chain where it was"
        );
    }

    #[test]
    fn present_hook_draws_the_shared_frame() {
        use windows_sys::Win32::System::Memory::*;
        let _turn = capture::tests::scoped_capture_test();
        let (w, h) = (64u32, 64u32);
        let name = format!(r"Local\peerparty-frame-test-{}", std::process::id());
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let size = peerparty_protocol::shm::block_size((w * h) as usize).unwrap();
        let map = unsafe {
            CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                size as u32,
                wide.as_ptr(),
            )
        };
        assert!(!map.is_null());
        let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, size) }.Value as *mut u32;
        let header =
            unsafe { peerparty_protocol::shm::FrameHeader::from_raw(view as *const u8, size) }
                .unwrap();
        header.init(w * h);
        let frame = peerparty_protocol::shm::FrameWrite {
            visible: true,
            w,
            h,
            ..Default::default()
        };
        header.publish(&frame, || {
            for i in 0..(w * h) as usize {
                unsafe { *view.add(peerparty_protocol::shm::HEADER_SIZE / 4 + i) = 0x8080_0000 };
            }
        });
        let _ = com::load("d3d11.dll");
        super::super::attach(&name);
        assert!(HOOKS.present.get().is_some(), "Present hooked");
        let win = HiddenWindow::new().unwrap();
        type Create = unsafe extern "system" fn(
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
        let create: Create = unsafe {
            std::mem::transmute(
                com::proc(com::module("d3d11.dll"), c"D3D11CreateDeviceAndSwapChain").unwrap(),
            )
        };
        let desc = SwapChainDesc {
            width: w,
            height: h,
            refresh_num: 60,
            refresh_den: 1,
            format: 87,
            scanline: 0,
            scaling: 0,
            sample_count: 1,
            sample_quality: 0,
            usage: 0x20,
            buffer_count: 1,
            window: win.0 as usize,
            windowed: 1,
            effect: 1,
            flags: 0,
        };
        let (mut swap_raw, mut dev_raw, mut fl, mut ctx_raw) = (0usize, 0usize, 0u32, 0usize);
        assert!(
            unsafe {
                create(
                    0,
                    5,
                    0,
                    0x20,
                    std::ptr::null(),
                    0,
                    7,
                    &desc,
                    &mut swap_raw,
                    &mut dev_raw,
                    &mut fl,
                    &mut ctx_raw,
                )
            } >= 0
        );
        let swap = unsafe { ComPtr::<IDXGISwapChain>::from_raw(swap_raw) }.unwrap();
        let dev = unsafe { ComPtr::<ID3D11Device>::from_raw(dev_raw) }.unwrap();
        let ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) }.unwrap();
        let tex = swap.get_buffer_d3d11(0).unwrap();
        let rtv = dev.create_render_target_view(&tex).unwrap();
        ctx.clear_render_target_view(&rtv, &[0.0, 0.0, 1.0, 1.0]);
        let hr = swap.present(0, 0);
        assert!(hr >= 0, "Present {hr:#x}");
        let px = d3d11::read_pixels(dev.as_raw(), ctx.as_raw(), tex.as_raw(), w, h);
        let p = px[(h / 2 * w + w / 2) as usize];
        let (r, b) = ((p >> 16) & 0xff, p & 0xff);
        assert!(
            (r as i32 - 128).abs() <= 2 && (b as i32 - 127).abs() <= 2,
            "pixel {p:#x}"
        );
        assert_eq!(super::super::api(), "Direct3D 11");
    }

    /// A Direct3D 12 game whose swap chain was made after the hooks went in (as an Unreal
    /// one's is): with no ExecuteCommandLists hook to learn its queue, the queue it made
    /// the swap chain on carries the copy, and its frames are published. (The present
    /// hook's work is called directly: installing every hook here would race other tests.)
    #[test]
    fn d3d12_presents_are_copied_for_the_session() {
        use super::super::com::{
            D3d12DeviceExt, DxgiFactory2Ext, DxgiFactory4Ext, IDXGIFactory2, IDXGIFactory4,
            IID_ID3D12DEVICE,
        };
        use peerparty_base::com::d3d11::IDXGIFactory1;
        let _turn = capture::tests::scoped_capture_test();
        let _ = com::load("d3d11.dll");
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);

        type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
        let cf: CreateFactory = unsafe {
            std::mem::transmute(com::proc(com::load("dxgi.dll"), c"CreateDXGIFactory1").unwrap())
        };
        let mut factory_raw = 0usize;
        assert!(unsafe { cf(&com::IID_IDXGIFACTORY1, &mut factory_raw) } >= 0);
        let factory = unsafe { ComPtr::<IDXGIFactory1>::from_raw(factory_raw) }.unwrap();
        let f2 = factory.query::<IDXGIFactory2>().unwrap();
        let f4 = factory.query::<IDXGIFactory4>().unwrap();
        let adapter = f4.enum_warp_adapter().unwrap();
        type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
        let c12: Create12 = unsafe {
            std::mem::transmute(com::proc(com::load("d3d12.dll"), c"D3D12CreateDevice").unwrap())
        };
        let mut dev_raw = 0usize;
        assert!(unsafe { c12(adapter.as_raw(), 0xb000, &IID_ID3D12DEVICE, &mut dev_raw) } >= 0);
        let dev = unsafe { ComPtr::<ID3D12Device>::from_raw(dev_raw) }.unwrap();
        let queue = dev.create_command_queue(&[0u32; 4]).unwrap();
        let win = HiddenWindow::new().unwrap();
        // DXGI_SWAP_CHAIN_DESC1: 64x32 BGRA, 2 buffers, flip-discard.
        let desc: [u32; 12] = [64, 32, 87, 0, 1, 0, 0x20, 2, 0, 4, 0, 0];
        let swap = f2
            .create_swap_chain_for_hwnd(queue.as_raw(), win.0 as usize, &desc)
            .expect("CreateSwapChainForHwnd");
        // What fullscreen.rs's CreateSwapChainForHwnd hook notes.
        d3d12::note_swap(swap.as_raw(), queue.as_raw());
        assert_eq!(
            d3d12::swap_queue(swap.as_raw()).map(|q| q.raw()),
            Some(queue.as_raw())
        );
        for _ in 0..3 {
            on_present(swap.as_raw(), false);
            let hr = swap.present(0, 0);
            assert!(hr >= 0, "Present {hr:#x}");
        }
        let p = capture::published().expect("a Direct3D 12 frame published for the session");
        assert!(p.ready > 0);
        capture::configure(false, None, None);
        // The swap chain's state goes with it.
        crate::sys::lock(&STATE.states).remove(swap.as_raw());
    }

    /// Destroying a wrapped game window (`WM_DESTROY`/`WM_NCDESTROY`) releases its swap
    /// chain state and Direct3D 12 command-queue refs before the game tears down its device.
    #[test]
    fn wm_ncdestroy_releases_d3d12_swap_chain_state() {
        use super::super::com::{
            D3d12DeviceExt, DxgiFactory2Ext, DxgiFactory4Ext, IDXGIFactory2, IDXGIFactory4,
            IID_ID3D12DEVICE,
        };
        use peerparty_base::com::d3d11::IDXGIFactory1;
        let _turn = capture::tests::scoped_capture_test();
        let _ = com::load("d3d11.dll");
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);

        type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
        let cf: CreateFactory = unsafe {
            std::mem::transmute(com::proc(com::load("dxgi.dll"), c"CreateDXGIFactory1").unwrap())
        };
        let mut factory_raw = 0usize;
        assert!(unsafe { cf(&com::IID_IDXGIFACTORY1, &mut factory_raw) } >= 0);
        let factory = unsafe { ComPtr::<IDXGIFactory1>::from_raw(factory_raw) }.unwrap();
        let f2 = factory.query::<IDXGIFactory2>().unwrap();
        let f4 = factory.query::<IDXGIFactory4>().unwrap();
        let adapter = f4.enum_warp_adapter().unwrap();
        type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
        let c12: Create12 = unsafe {
            std::mem::transmute(com::proc(com::load("d3d12.dll"), c"D3D12CreateDevice").unwrap())
        };
        let mut dev_raw = 0usize;
        assert!(unsafe { c12(adapter.as_raw(), 0xb000, &IID_ID3D12DEVICE, &mut dev_raw) } >= 0);
        let dev = unsafe { ComPtr::<ID3D12Device>::from_raw(dev_raw) }.unwrap();
        let queue = dev.create_command_queue(&[0u32; 4]).unwrap();
        let win = HiddenWindow::new().unwrap();
        let hwnd = win.0 as usize;

        let desc: [u32; 12] = [64, 32, 87, 0, 1, 0, 0x20, 2, 0, 4, 0, 0];
        let swap = f2
            .create_swap_chain_for_hwnd(queue.as_raw(), hwnd, &desc)
            .expect("CreateSwapChainForHwnd");
        d3d12::note_swap(swap.as_raw(), queue.as_raw());
        on_present(swap.as_raw(), false);
        assert!(
            crate::sys::lock(&STATE.states).any(|s| s.swap == swap.as_raw() && s.window == hwnd)
        );
        assert_eq!(
            d3d12::swap_queue(swap.as_raw()).map(|q| q.raw()),
            Some(queue.as_raw())
        );

        // Simulate WM_NCDESTROY cleanup via window_destroyed.
        drop(win);
        super::window_destroyed(hwnd);
        assert!(
            !crate::sys::lock(&STATE.states).any(|s| s.swap == swap.as_raw()),
            "swap chain state released"
        );
        assert!(
            d3d12::swap_queue(swap.as_raw()).is_none(),
            "D3D12 swap queue released"
        );

        capture::configure(false, None, None);
    }

    #[test]
    fn swap_state_table_lookup_lru_eviction_and_window_cleanup() {
        #[derive(Debug, PartialEq, Eq)]
        struct Dummy {
            swap: usize,
            window: usize,
            tag: u32,
        }
        let mut table = SwapStateTable::new();
        let mut evicted = Vec::new();
        for i in 1..=MAX_STATES {
            table.insert(
                i,
                Dummy {
                    swap: i,
                    window: if i <= 2 { 0xA } else { 0xB },
                    tag: i as u32,
                },
                &mut evicted,
            );
        }
        assert!(evicted.is_empty());
        // Touch swap 1 so swap 2 becomes least recently used.
        assert_eq!(table.get_mut(1).map(|d| d.tag), Some(1));
        // Inserting swap 5 evicts swap 2 (not swap 1).
        table.insert(
            5,
            Dummy {
                swap: 5,
                window: 0xC,
                tag: 5,
            },
            &mut evicted,
        );
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].swap, 2);
        assert!(table.get_mut(2).is_none());
        assert!(table.get_mut(1).is_some());

        // Replacing an existing swap (device changed at same address) evicts the old entry.
        evicted.clear();
        let replaced = table.insert(
            1,
            Dummy {
                swap: 1,
                window: 0xA,
                tag: 99,
            },
            &mut evicted,
        );
        assert_eq!(replaced.tag, 99);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].tag, 1);

        // Window cleanup removes all states bound to window 0xB.
        let removed = table.remove_where(|d| d.window == 0xB);
        assert_eq!(removed.len(), 2);
        assert!(!table.any(|d| d.window == 0xB));
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn color_space_table_bounded_eviction_and_seqlock_cache() {
        let state = DxgiState::new();
        assert_eq!(state.lookup_color_space(0x10), None);
        for i in 1..=MAX_COLOR_SPACES {
            state.note_color_space(0x100 + i, i as u32);
        }
        // Most recent entry hits the lock-free seqlock cache.
        assert_eq!(
            state.lookup_color_space(0x100 + MAX_COLOR_SPACES),
            Some(MAX_COLOR_SPACES as u32)
        );
        // Older entry falls back to the table.
        assert_eq!(state.lookup_color_space(0x101), Some(1));
        // Exceeding MAX_COLOR_SPACES evicts the oldest entry (0x101).
        state.note_color_space(0x999, 12);
        assert_eq!(state.lookup_color_space(0x101), None);
        assert_eq!(state.lookup_color_space(0x999), Some(12));
        // Forgetting the cached entry invalidates the seqlock cache.
        state.forget_color_space(0x999);
        assert_eq!(state.lookup_color_space(0x999), None);
        // Forgetting all remaining entries clears has_color_spaces.
        for i in 2..=MAX_COLOR_SPACES {
            state.forget_color_space(0x100 + i);
        }
        assert!(!state.has_color_spaces.load(Ordering::Acquire));
    }

    #[test]
    fn device_removed_hresults_are_detected() {
        assert!(is_device_removed_hr(DXGI_ERROR_DEVICE_REMOVED));
        assert!(is_device_removed_hr(DXGI_ERROR_DEVICE_RESET));
        assert!(!is_device_removed_hr(0));
        assert!(!is_device_removed_hr(OCCLUDED));
        assert!(!is_device_removed_hr(E_FAIL));
    }

    #[test]
    fn forget_and_nonblocking_evict_clear_swap_state_and_color_space() {
        use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, COLOR_SPACE_SRGB};
        let _turn = capture::tests::scoped_capture_test();
        let swap_a = 0x7100_1110usize;
        let swap_b = 0x7100_2220usize;
        {
            let mut evicted = Vec::new();
            let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
            st.insert(
                swap_a,
                State {
                    swap: swap_a,
                    window: 0,
                    kind: Kind::Other,
                    drawer: None,
                    capture11: D3d11Capture::default(),
                    capture12: D3d12Frames::default(),
                    _device: HeldDevice::Other,
                },
                &mut evicted,
            );
            st.insert(
                swap_b,
                State {
                    swap: swap_b,
                    window: 0,
                    kind: Kind::Other,
                    drawer: None,
                    capture11: D3d11Capture::default(),
                    capture12: D3d12Frames::default(),
                    _device: HeldDevice::Other,
                },
                &mut evicted,
            );
        }
        note_color_space(swap_a, COLOR_SPACE_HDR10);
        note_color_space(swap_b, COLOR_SPACE_HDR10);

        forget(swap_a);
        assert!(!crate::sys::lock(&STATE.states).any(|s| s.swap == swap_a));
        assert_eq!(color_space(swap_a, 24), COLOR_SPACE_SRGB);

        evict_swap_nonblocking(swap_b);
        assert!(!crate::sys::lock(&STATE.states).any(|s| s.swap == swap_b));
        assert_eq!(color_space(swap_b, 24), COLOR_SPACE_SRGB);
    }

    #[test]
    fn in_present_only_true_during_real_present() {
        assert!(!in_present());
        {
            let _outer = super::super::FlagGuard::enter(&IN_PRESENT);
            assert!(
                !in_present(),
                "on_present submissions must not mark in_present()"
            );
            {
                let _real = super::super::FlagGuard::enter(&IN_REAL_PRESENT);
                assert!(in_present());
            }
            assert!(!in_present());
        }
        assert!(!in_present());
    }

    #[test]
    fn nonblocking_evict_queues_and_drains_when_states_contended() {
        use peerparty_protocol::frame_ring::{COLOR_SPACE_HDR10, COLOR_SPACE_SRGB};
        let _turn = capture::tests::scoped_capture_test();
        let swap_c = 0x7100_3330usize;
        note_color_space(swap_c, COLOR_SPACE_HDR10);
        {
            let mut evicted = Vec::new();
            let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
            st.insert(
                swap_c,
                State {
                    swap: swap_c,
                    window: 0,
                    kind: Kind::Other,
                    drawer: None,
                    capture11: D3d11Capture::default(),
                    capture12: D3d12Frames::default(),
                    _device: HeldDevice::Other,
                },
                &mut evicted,
            );
            // Simulate a destruction callback arriving while `STATE.states` is held.
            evict_swap_nonblocking(swap_c);
            assert!(st.peek_mut(swap_c).is_some());
        }
        drain_pending_evicts();
        assert!(!crate::sys::lock(&STATE.states).any(|s| s.swap == swap_c));
        assert_eq!(color_space(swap_c, 24), COLOR_SPACE_SRGB);
    }
}
