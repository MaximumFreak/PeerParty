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

use peerparty_base::sync::traced::Mutex;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use retour::GenericDetour;

use super::capture::{self, D3d11Capture, D3d12Frames};
use super::com::{
    self, Guid, HiddenWindow, IID_ID3D11DEVICE, IID_ID3D11TEXTURE2D, IID_ID3D12DEVICE, release,
    vcall,
};
use super::{d3d11, d3d12, frame};
use crate::log;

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

type SetColorSpace = unsafe extern "system" fn(usize, u32) -> i32;

const MAX_COLOR_SPACES: usize = 8;
const MAX_STATES: usize = 4;

/// Armed DXGI and D3D11 entry-point detours (`OnceLock`, write-once during install or
/// early redirect, lock-free on read).
struct DxgiHooks {
    present: OnceLock<GenericDetour<Present>>,
    present1: OnceLock<GenericDetour<Present1>>,
    resize: OnceLock<GenericDetour<Resize>>,
    resize1: OnceLock<GenericDetour<Resize1>>,
    set_color_space: OnceLock<GenericDetour<SetColorSpace>>,
    create_factory: OnceLock<GenericDetour<CreateFactory>>,
    create_factory1: OnceLock<GenericDetour<CreateFactory>>,
    create_factory2: OnceLock<GenericDetour<CreateFactory2>>,
    d3d11_create_dev: OnceLock<GenericDetour<CreateDevice11>>,
    d3d11_create_dev_swap: OnceLock<GenericDetour<CreateDeviceAndSwap11>>,
}

impl DxgiHooks {
    const fn new() -> Self {
        Self {
            present: OnceLock::new(),
            present1: OnceLock::new(),
            resize: OnceLock::new(),
            resize1: OnceLock::new(),
            set_color_space: OnceLock::new(),
            create_factory: OnceLock::new(),
            create_factory1: OnceLock::new(),
            create_factory2: OnceLock::new(),
            d3d11_create_dev: OnceLock::new(),
            d3d11_create_dev_swap: OnceLock::new(),
        }
    }

    fn has_early_redirect(&self) -> bool {
        self.create_factory.get().is_some()
            || self.create_factory1.get().is_some()
            || self.create_factory2.get().is_some()
            || self.d3d11_create_dev.get().is_some()
            || self.d3d11_create_dev_swap.get().is_some()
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
/// - Lock order (if both are ever needed): `states` (`video.dxgi.states`) ->
///   `color_spaces` (`video.dxgi.color_spaces`). `color_spaces` is always a leaf lock.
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
        }
    }

    /// Updates the lock-free seqlock cache (must only be called while holding `color_spaces`).
    fn write_cs_cache(&self, swap: usize, space: u32) {
        let s = self.cs_seq.load(Ordering::Relaxed);
        self.cs_seq.store(s.wrapping_add(1), Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        self.cs_last_swap.store(swap, Ordering::Relaxed);
        self.cs_last_space.store(space, Ordering::Relaxed);
        self.cs_seq.store(s.wrapping_add(2), Ordering::Release);
    }

    fn lookup_color_space(&self, swap: usize) -> Option<u32> {
        if !self.has_color_spaces.load(Ordering::Acquire) {
            return None;
        }
        let s1 = self.cs_seq.load(Ordering::Acquire);
        if s1 & 1 == 0 {
            let cached_swap = self.cs_last_swap.load(Ordering::Relaxed);
            let cached_space = self.cs_last_space.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            if self.cs_seq.load(Ordering::Relaxed) == s1 && cached_swap == swap && cached_swap != 0
            {
                return Some(cached_space);
            }
        }
        crate::sys::lock(&self.color_spaces).get(swap)
    }

    fn note_color_space(&self, swap: usize, space: u32) {
        let mut table = crate::sys::lock(&self.color_spaces);
        table.set(swap, space);
        self.write_cs_cache(swap, space);
        self.has_color_spaces.store(true, Ordering::Release);
    }

    fn forget_color_space(&self, swap: usize) {
        if !self.has_color_spaces.load(Ordering::Acquire) {
            return;
        }
        let mut table = crate::sys::lock(&self.color_spaces);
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

/// Ensures all DXGI hooks (output mode enumeration, swap-chain creation, fullscreen
/// interception, present/resize, VRAM budget) are installed before the game's first
/// DXGI factory or D3D11 device call returns.
fn early_hooks() {
    if STATE.early_done.load(Ordering::Acquire) || EARLY.with(|e| e.get()) {
        return;
    }
    let _guard = super::FlagGuard::enter(&EARLY);
    super::ensure_dxgi_hooks();
    STATE.early_done.store(true, Ordering::Release);
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_factory_hook(riid: *const Guid, out: *mut usize) -> i32 {
        early_hooks();
        unsafe { HOOKS.create_factory.get().unwrap().call(riid, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_factory1_hook(riid: *const Guid, out: *mut usize) -> i32 {
        early_hooks();
        unsafe { HOOKS.create_factory1.get().unwrap().call(riid, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_factory2_hook(flags: u32, riid: *const Guid, out: *mut usize) -> i32 {
        early_hooks();
        unsafe { HOOKS.create_factory2.get().unwrap().call(flags, riid, out) }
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
        unsafe { HOOKS.d3d11_create_dev.get().unwrap().call(adapter, driver_type, software, flags, levels, num_levels, sdk_version, device, feature_level, context) }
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
        unsafe {
            HOOKS.d3d11_create_dev_swap
                .get()
                .unwrap()
                .call(adapter, driver_type, software, flags, levels, num_levels, sdk_version, swap_desc, swap_chain, device, feature_level, context)
        }
    }
}

/// Called from `video::module_loaded` under the loader lock when `dxgi.dll` or `d3d11.dll`
/// loads in a split-screen copy: arms lightweight entry-point detours so the full DXGI
/// hooks (`install`) go in synchronously before the game's first factory/device call
/// instead of racing an async background thread. Returns true when entry-point detours
/// are armed so `module_loaded` skips spawning the background `peerparty-video` thread.
pub fn redirect(name: &str, module: windows_sys::Win32::Foundation::HMODULE) -> bool {
    if !(crate::window::in_pane() || crate::window::compositor_capture())
        || STATE.early_done.load(Ordering::Acquire)
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    let mut n = 0usize;
    let total = match lower.as_str() {
        "dxgi.dll" => {
            crate::sys::detour::batch(|| {
                let a0 = com::proc(module, c"CreateDXGIFactory");
                let a1 = com::proc(module, c"CreateDXGIFactory1").filter(|&a| Some(a) != a0);
                let a2 = com::proc(module, c"CreateDXGIFactory2")
                    .filter(|&a| Some(a) != a0 && Some(a) != a1);
                if let Some(a) = a0 {
                    let target: CreateFactory = unsafe { std::mem::transmute(a) };
                    n += usize::from(
                        crate::sys::detour::try_arm(
                            &HOOKS.create_factory,
                            target,
                            create_factory_hook,
                            "video",
                            "CreateDXGIFactory",
                            true,
                        ) == crate::sys::detour::Armed::Hooked,
                    );
                }
                if let Some(a) = a1 {
                    let target: CreateFactory = unsafe { std::mem::transmute(a) };
                    n += usize::from(
                        crate::sys::detour::try_arm(
                            &HOOKS.create_factory1,
                            target,
                            create_factory1_hook,
                            "video",
                            "CreateDXGIFactory1",
                            true,
                        ) == crate::sys::detour::Armed::Hooked,
                    );
                }
                if let Some(a) = a2 {
                    let target: CreateFactory2 = unsafe { std::mem::transmute(a) };
                    n += usize::from(
                        crate::sys::detour::try_arm(
                            &HOOKS.create_factory2,
                            target,
                            create_factory2_hook,
                            "video",
                            "CreateDXGIFactory2",
                            true,
                        ) == crate::sys::detour::Armed::Hooked,
                    );
                }
            });
            3
        }
        "d3d11.dll" => {
            crate::sys::detour::batch(|| {
                let a0 = com::proc(module, c"D3D11CreateDevice");
                let a1 =
                    com::proc(module, c"D3D11CreateDeviceAndSwapChain").filter(|&a| Some(a) != a0);
                if let Some(a) = a0 {
                    let target: CreateDevice11 = unsafe { std::mem::transmute(a) };
                    n += usize::from(
                        crate::sys::detour::try_arm(
                            &HOOKS.d3d11_create_dev,
                            target,
                            d3d11_create_device_hook,
                            "video",
                            "D3D11CreateDevice",
                            true,
                        ) == crate::sys::detour::Armed::Hooked,
                    );
                }
                if let Some(a) = a1 {
                    let target: CreateDeviceAndSwap11 = unsafe { std::mem::transmute(a) };
                    n += usize::from(
                        crate::sys::detour::try_arm(
                            &HOOKS.d3d11_create_dev_swap,
                            target,
                            d3d11_create_device_and_swap_hook,
                            "video",
                            "D3D11CreateDeviceAndSwapChain",
                            true,
                        ) == crate::sys::detour::Armed::Hooked,
                    );
                }
            });
            2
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

/// Swap chain `swap` was made: one released before at its address set nothing for it.
pub(super) fn forget(swap: usize) {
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

const IID_IDXGISWAPCHAIN1: Guid = Guid(
    0x790a45f7,
    0x0d42,
    0x4876,
    [0x98, 0x3a, 0x0a, 0x55, 0xcf, 0xe6, 0xf4, 0xaa],
);

/// The swap chain's device, by API (its reference held by the `State`'s `Held`).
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

/// A COM reference PeerParty holds, let go when dropped.
struct Held(usize);

impl Drop for Held {
    fn drop(&mut self) {
        release(self.0);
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
    _device: Held,
}

/// Releases all swap chain states, capture rings, overlay drawers and D3D12 queue refs
/// owned by `hwnd` when that window is destroyed, so PeerParty drops its COM refs before
/// the game tears down its device and the compositor stops waiting on its shared fences.
pub(super) fn window_destroyed(hwnd: usize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let released_virtual = super::virtual_swapchain::window_destroyed(hwnd);
    let (removed, dead_d3d12_devs) = {
        let mut st = crate::sys::lock(&STATE.states);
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
    // its opened handles to this copy's shared textures and fences right away.
    capture::clear_surface();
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

#[repr(C)]
pub(super) struct SwapChainDesc {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) refresh_num: u32,
    pub(super) refresh_den: u32,
    pub(super) format: u32,
    pub(super) scanline: u32,
    pub(super) scaling: u32,
    pub(super) sample_count: u32,
    pub(super) sample_quality: u32,
    pub(super) usage: u32,
    pub(super) buffer_count: u32,
    pub(super) window: usize,
    pub(super) windowed: i32,
    pub(super) effect: u32,
    pub(super) flags: u32,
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
    let (mut swap, mut dev, mut fl, mut ctx) = (0usize, 0usize, 0u32, 0usize);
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
                &mut swap,
                &mut dev,
                &mut fl,
                &mut ctx,
            )
        };
        if hr >= 0 && swap != 0 {
            break;
        }
        log!(
            "video: no throwaway {} swap chain ({hr:#x})",
            if driver == 5 { "WARP" } else { "hardware" }
        );
    }
    if hr < 0 || swap == 0 {
        log!("video: no throwaway swap chain; DXGI not hooked");
        return false;
    }
    let present = com::slot(swap, 8);
    let resize = com::slot(swap, 13);
    let swap1 = com::query(swap, &IID_IDXGISWAPCHAIN1);
    let present1 = (swap1 != 0).then(|| com::slot(swap1, 22));
    let swap3 = com::query(swap, &com::IID_IDXGISWAPCHAIN3);
    let resize1 = (swap3 != 0).then(|| com::slot(swap3, 39));
    let set_color_space = (swap3 != 0).then(|| com::slot(swap3, 38));
    let mut fullscreen = 0;
    let mut n = 0;
    crate::sys::detour::batch(|| {
        fullscreen = super::fullscreen::install_dxgi(swap);
        for o in [swap3, swap1, swap, ctx, dev] {
            release(o);
        }
        drop(win);
        d3d12::install();
        super::vram::install_dxgi();
        n += arm(&HOOKS.present, present, present_hook as Present, "Present");
        n += arm(
            &HOOKS.resize,
            resize,
            resize_hook as Resize,
            "ResizeBuffers",
        );
        if let Some(a) = present1 {
            n += arm(&HOOKS.present1, a, present1_hook as Present1, "Present1");
        }
        if let Some(a) = resize1 {
            n += arm(&HOOKS.resize1, a, resize1_hook as Resize1, "ResizeBuffers1");
        }
        if let Some(a) = set_color_space {
            n += arm(
                &HOOKS.set_color_space,
                a,
                set_color_space_hook as SetColorSpace,
                "SetColorSpace1",
            );
        }
    });
    STATE.early_done.store(true, Ordering::Release);
    log!("video: {fullscreen} DXGI fullscreen calls hooked (a copy in a pane stays windowed)");
    n > 0
}

fn arm<T>(slot: &OnceLock<GenericDetour<T>>, addr: usize, detour: T, label: &str) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if addr == 0 {
        return 0;
    }
    let target: T = unsafe { T::from_ptr(addr as *const ()) };
    usize::from(
        crate::sys::detour::try_arm(slot, target, detour, "video", label, true)
            == crate::sys::detour::Armed::Hooked,
    )
}

fn device(swap: usize, iid: &Guid) -> usize {
    let mut d = 0usize;
    let hr = vcall!(swap, 7, fn(*const Guid, *mut usize) -> i32, iid, &mut d);
    if hr < 0 { 0 } else { d }
}

/// `swap`'s device by API, and its reference (held).
fn kind_of(swap: usize) -> (Kind, Held) {
    if let Some(dev) = Some(device(swap, &IID_ID3D11DEVICE)).filter(|d| *d != 0) {
        (Kind::D3d11(dev), Held(dev))
    } else if let Some(dev) = Some(device(swap, &IID_ID3D12DEVICE)).filter(|d| *d != 0) {
        (Kind::D3d12(dev), Held(dev))
    } else {
        (Kind::Other, Held(0))
    }
}

/// `swap`'s state (looked up in O(log N) and marked most recently used, or created).
fn state_for<'a>(
    st: &'a mut SwapStateTable<State>,
    swap: usize,
    window: usize,
    evicted: &mut Vec<State>,
) -> &'a mut State {
    let existing_kind = st.peek_mut(swap).map(|s| s.kind);
    let replacement = match existing_kind {
        Some(cached_kind) => {
            // Fast path: check the cached device kind first so D3D12 doesn't pay a failing
            // `IID_ID3D11DEVICE` QI every frame.
            let same_device = match cached_kind {
                Kind::D3d11(dev) => {
                    let d = device(swap, &IID_ID3D11DEVICE);
                    if d != 0 {
                        release(d);
                    }
                    d == dev
                }
                Kind::D3d12(dev) => {
                    let d = device(swap, &IID_ID3D12DEVICE);
                    if d != 0 {
                        release(d);
                    }
                    d == dev
                }
                Kind::Other => false,
            };
            if same_device {
                None
            } else {
                let (kind, held) = kind_of(swap);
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
            let (kind, held) = kind_of(swap);
            Some((kind, held, true))
        }
    };
    if let Some((kind, held, is_new)) = replacement {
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
                let (kind, held) = kind_of(swap);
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
/// (its ExecuteCommandLists hook goes in here if d3d12.dll wasn't loaded yet when the
/// other hooks did).
fn drawer(s: &mut State) -> Option<&mut Drawer> {
    let (kind, swap) = (s.kind, s.swap);
    // The swap chain moved to another queue (ResizeBuffers1): drawn on that one now.
    if let Some(Drawer::D3d12(r)) = &s.drawer
        && d3d12::swap_queue(swap).is_some_and(|q| q.raw() != r.queue)
    {
        s.drawer = None;
    }
    if s.drawer.is_none()
        && let Kind::D3d12(dev) = kind
        && d3d12::swap_queue(swap).is_none()
        && !d3d12::queue_known(dev)
    {
        d3d12::install();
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
    if f.is_none() && !cap && !dirty && !pending {
        return;
    }

    let mut desc: SwapChainDesc = unsafe { std::mem::zeroed() };
    if vcall!(swap, 12, fn(*mut SwapChainDesc) -> i32, &mut desc) < 0 {
        return;
    }
    if desc.width > 0 && desc.height > 0 {
        super::fullscreen::note_backbuffer_size(swap, desc.width, desc.height);
        if pending {
            super::fullscreen::note_swapchain_present(swap, desc.width, desc.height, desc.window);
        }
    }

    // Drawn with Vulkan underneath: the Vulkan hooks draw into and copy these frames, and
    // what this side made for the swap chain goes (or the session would get two sets).
    if lower {
        let removed = crate::sys::lock(&STATE.states).remove(swap);
        if let Some(removed) = removed {
            drop(removed);
            log!(
                "video: this swap chain's frames go through Vulkan underneath (a translation layer): drawn into and copied there; this side's drawing and copying let go"
            );
        }
    }
    let (f, cap) = if lower { (None, false) } else { (f, cap) };
    if f.is_none() && !cap {
        let api = if let Some(dev) = Some(device(swap, &IID_ID3D11DEVICE)).filter(|d| *d != 0) {
            release(dev);
            "d3d11"
        } else if let Some(dev) = Some(device(swap, &IID_ID3D12DEVICE)).filter(|d| *d != 0) {
            release(dev);
            "d3d12"
        } else {
            "dxgi"
        };
        super::report_viewport(desc.width, desc.height, desc.window, api);
        return;
    }

    let mut evicted = Vec::new();
    let mut st = crate::sys::lock(&STATE.states);
    let s = state_for(&mut st, swap, desc.window, &mut evicted);
    let space = color_space(swap, desc.format);
    let hdr10 = space == peerparty_protocol::frame_ring::COLOR_SPACE_HDR10;
    match s.kind {
        Kind::D3d11(dev) => {
            super::report_viewport(desc.width, desc.height, desc.window, "d3d11");
            let mut tex = 0usize;
            if vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &IID_ID3D11TEXTURE2D,
                &mut tex
            ) < 0
                || tex == 0
            {
                return;
            }
            if let Some(f) = f
                && let Some(Drawer::D3d11(r)) = drawer(s)
            {
                let rtv = r.rtv_for(tex);
                if rtv != 0 {
                    r.hdr10 = hdr10;
                    r.draw(rtv, desc.width, desc.height, &f);
                    super::drew("Direct3D 11");
                }
                release(rtv);
            }
            // After the overlay: the session shows the frame as the window would.
            if cap {
                s.capture11.capture(dev, tex, space);
            }
            release(tex);
        }
        Kind::D3d12(dev) => {
            super::report_viewport(desc.width, desc.height, desc.window, "d3d12");
            if let Some(f) = f
                && let Some(Drawer::D3d12(r)) = drawer(s)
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
                // ExecuteCommandLists hook goes in now if d3d12.dll came after the others).
                match d3d12::swap_queue(swap).or_else(|| d3d12::queue_of(dev)) {
                    Some(queue) => s.capture12.capture(dev, queue.raw(), swap, space),
                    None => {
                        d3d12::install();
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

/// Lets go of the back buffers before the game resizes them. The frames' copies hold
/// none between frames, so they stay: they're remade when the buffers' size, format or
/// colour space changes (a game may call this every frame without changing anything, and
/// a new set each time would leave the session's pane between sets).
fn before_resize(swap: usize, w: u32, h: u32) {
    crate::log_throttled!(3, |n| log!(
        "video: the game resizes its swap chain's buffers to {w}x{h} (0: its window's size) (call {n})"
    ));
    let mut st = crate::sys::lock(&STATE.states);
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
    let mut desc: SwapChainDesc = unsafe { std::mem::zeroed() };
    if vcall!(swap, 12, fn(*mut SwapChainDesc) -> i32, &mut desc) < 0 {
        0
    } else {
        desc.window
    }
}

thread_local! {
    /// Inside one of our present hooks: a present that calls the other one internally
    /// draws once.
    static IN_PRESENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
    let hr = real(suppress_sync);
    drop(guard);
    if outer && pace_active {
        capture::pace();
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
        presenting(swap, flags, |paced| unsafe { HOOKS.present.get().unwrap().call(swap, if paced { 0 } else { sync }, flags) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn present1_hook(swap: usize, sync: u32, flags: u32, params: usize) -> i32 {
        presenting(swap, flags, |paced| unsafe { HOOKS.present1.get().unwrap().call(swap, if paced { 0 } else { sync }, flags, params) })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn resize_hook(swap: usize, n: u32, w: u32, h: u32, fmt: u32, flags: u32) -> i32 {
        let _ = std::panic::catch_unwind(|| before_resize(swap, w, h));
        let flags = super::fullscreen::keep_flags(flags, super::fullscreen::keep_windowed());
        let hr = unsafe { HOOKS.resize.get().unwrap().call(swap, n, w, h, fmt, flags) };
        let _ = std::panic::catch_unwind(|| after_resize(swap, w, h, hr));
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_color_space_hook(swap: usize, space: u32) -> i32 {
        let hr = unsafe { HOOKS.set_color_space.get().unwrap().call(swap, space) };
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
        let hr = unsafe { HOOKS.resize1.get().unwrap().call(swap, n, w, h, fmt, flags, mask, queues) };
        let _ = std::panic::catch_unwind(|| after_resize(swap, w, h, hr));
        // A Direct3D 12 swap chain may present on another queue from here on (the first
        // buffer's): the overlay and the copies follow it.
        if hr >= 0 && !queues.is_null() && n > 0 {
            let q = unsafe { *queues };
            let _ = std::panic::catch_unwind(|| d3d12::note_swap(swap, q));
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
        let _turn = crate::sys::lock(&capture::tests::SERIAL);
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
        let (mut swap, mut dev, mut fl, mut ctx) = (0usize, 0usize, 0u32, 0usize);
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
                    &mut swap,
                    &mut dev,
                    &mut fl,
                    &mut ctx,
                )
            } >= 0
        );
        let mut tex = 0usize;
        assert!(
            vcall!(
                swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &IID_ID3D11TEXTURE2D,
                &mut tex
            ) >= 0
        );
        let mut rtv = 0usize;
        assert!(
            vcall!(
                dev,
                9,
                fn(usize, usize, *mut usize) -> i32,
                tex,
                0,
                &mut rtv
            ) >= 0
        );
        vcall!(
            ctx,
            50,
            fn(usize, *const f32) -> (),
            rtv,
            [0.0f32, 0.0, 1.0, 1.0].as_ptr()
        );
        let hr = vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0);
        assert!(hr >= 0, "Present {hr:#x}");
        let px = d3d11::read_pixels(dev, ctx, tex, w, h);
        let p = px[(h / 2 * w + w / 2) as usize];
        let (r, b) = ((p >> 16) & 0xff, p & 0xff);
        assert!(
            (r as i32 - 128).abs() <= 2 && (b as i32 - 127).abs() <= 2,
            "pixel {p:#x}"
        );
        assert_eq!(super::super::api(), "Direct3D 11");
        for o in [rtv, tex, ctx, dev, swap] {
            release(o);
        }
    }

    /// A Direct3D 12 game whose swap chain was made after the hooks went in (as an Unreal
    /// one's is): with no ExecuteCommandLists hook to learn its queue, the queue it made
    /// the swap chain on carries the copy, and its frames are published. (The present
    /// hook's work is called directly: installing every hook here would race other tests.)
    #[test]
    fn d3d12_presents_are_copied_for_the_session() {
        const IID_IDXGIFACTORY2: Guid = Guid(
            0x50c83a1c,
            0xe072,
            0x4c48,
            [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
        );
        const IID_IDXGIFACTORY4: Guid = Guid(
            0x1bc6ea02,
            0xef36,
            0x464f,
            [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a],
        );
        const IID_IDXGIADAPTER: Guid = Guid(
            0x2411e7e1,
            0x12ac,
            0x4ccf,
            [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
        );
        let _turn = crate::sys::lock(&capture::tests::SERIAL);
        let _ = com::load("d3d11.dll");
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);

        type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
        let cf: CreateFactory = unsafe {
            std::mem::transmute(com::proc(com::load("dxgi.dll"), c"CreateDXGIFactory1").unwrap())
        };
        let mut factory = 0usize;
        assert!(unsafe { cf(&com::IID_IDXGIFACTORY1, &mut factory) } >= 0);
        let (f2, f4) = (
            com::query(factory, &IID_IDXGIFACTORY2),
            com::query(factory, &IID_IDXGIFACTORY4),
        );
        let mut adapter = 0usize;
        assert!(
            vcall!(
                f4,
                27,
                fn(*const Guid, *mut usize) -> i32,
                &IID_IDXGIADAPTER,
                &mut adapter
            ) >= 0
        );
        type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
        let c12: Create12 = unsafe {
            std::mem::transmute(com::proc(com::load("d3d12.dll"), c"D3D12CreateDevice").unwrap())
        };
        let mut dev = 0usize;
        assert!(unsafe { c12(adapter, 0xb000, &IID_ID3D12DEVICE, &mut dev) } >= 0);
        let mut queue = 0usize;
        assert!(
            vcall!(
                dev,
                8,
                fn(*const u32, *const Guid, *mut usize) -> i32,
                [0u32; 4].as_ptr(),
                &com::IID_ID3D12COMMANDQUEUE,
                &mut queue
            ) >= 0
        );
        let win = HiddenWindow::new().unwrap();
        // DXGI_SWAP_CHAIN_DESC1: 64x32 BGRA, 2 buffers, flip-discard.
        let desc: [u32; 12] = [64, 32, 87, 0, 1, 0, 0x20, 2, 0, 4, 0, 0];
        let mut swap = 0usize;
        let hr = vcall!(
            f2,
            15,
            fn(usize, usize, *const u32, usize, usize, *mut usize) -> i32,
            queue,
            win.0 as usize,
            desc.as_ptr(),
            0,
            0,
            &mut swap
        );
        assert!(hr >= 0 && swap != 0, "CreateSwapChainForHwnd {hr:#x}");
        // What fullscreen.rs's CreateSwapChainForHwnd hook notes.
        d3d12::note_swap(swap, queue);
        assert_eq!(d3d12::swap_queue(swap).map(|q| q.raw()), Some(queue));
        for _ in 0..3 {
            on_present(swap, false);
            let hr = vcall!(swap, 8, fn(u32, u32) -> i32, 0, 0);
            assert!(hr >= 0, "Present {hr:#x}");
        }
        let p = capture::published().expect("a Direct3D 12 frame published for the session");
        assert!(p.ready > 0);
        capture::configure(false, None, None);
        // The swap chain's state goes with it.
        crate::sys::lock(&STATE.states).remove(swap);
        for o in [swap, queue, dev, adapter, f4, f2, factory] {
            release(o);
        }
    }

    /// Destroying a wrapped game window (`WM_DESTROY`/`WM_NCDESTROY`) releases its swap
    /// chain state and Direct3D 12 command-queue refs before the game tears down its device.
    #[test]
    fn wm_ncdestroy_releases_d3d12_swap_chain_state() {
        const IID_IDXGIFACTORY2: Guid = Guid(
            0x50c83a1c,
            0xe072,
            0x4c48,
            [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
        );
        const IID_IDXGIFACTORY4: Guid = Guid(
            0x1bc6ea02,
            0xef36,
            0x464f,
            [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a],
        );
        const IID_IDXGIADAPTER: Guid = Guid(
            0x2411e7e1,
            0x12ac,
            0x4ccf,
            [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
        );
        let _turn = crate::sys::lock(&capture::tests::SERIAL);
        let _ = com::load("d3d11.dll");
        let (_map, name) = capture::tests::session_ring();
        capture::configure(true, Some(&name), None);

        type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
        let cf: CreateFactory = unsafe {
            std::mem::transmute(com::proc(com::load("dxgi.dll"), c"CreateDXGIFactory1").unwrap())
        };
        let mut factory = 0usize;
        assert!(unsafe { cf(&com::IID_IDXGIFACTORY1, &mut factory) } >= 0);
        let (f2, f4) = (
            com::query(factory, &IID_IDXGIFACTORY2),
            com::query(factory, &IID_IDXGIFACTORY4),
        );
        let mut adapter = 0usize;
        assert!(
            vcall!(
                f4,
                27,
                fn(*const Guid, *mut usize) -> i32,
                &IID_IDXGIADAPTER,
                &mut adapter
            ) >= 0
        );
        type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
        let c12: Create12 = unsafe {
            std::mem::transmute(com::proc(com::load("d3d12.dll"), c"D3D12CreateDevice").unwrap())
        };
        let mut dev = 0usize;
        assert!(unsafe { c12(adapter, 0xb000, &IID_ID3D12DEVICE, &mut dev) } >= 0);
        let mut queue = 0usize;
        assert!(
            vcall!(
                dev,
                8,
                fn(*const u32, *const Guid, *mut usize) -> i32,
                [0u32; 4].as_ptr(),
                &com::IID_ID3D12COMMANDQUEUE,
                &mut queue
            ) >= 0
        );
        let win = HiddenWindow::new().unwrap();
        let hwnd = win.0 as usize;

        let desc: [u32; 12] = [64, 32, 87, 0, 1, 0, 0x20, 2, 0, 4, 0, 0];
        let mut swap = 0usize;
        let hr = vcall!(
            f2,
            15,
            fn(usize, usize, *const u32, usize, usize, *mut usize) -> i32,
            queue,
            hwnd,
            desc.as_ptr(),
            0,
            0,
            &mut swap
        );
        assert!(hr >= 0 && swap != 0, "CreateSwapChainForHwnd {hr:#x}");
        d3d12::note_swap(swap, queue);
        on_present(swap, false);
        assert!(crate::sys::lock(&STATE.states).any(|s| s.swap == swap && s.window == hwnd));
        assert_eq!(d3d12::swap_queue(swap).map(|q| q.raw()), Some(queue));

        // Simulate WM_NCDESTROY cleanup via window_destroyed.
        drop(win);
        super::window_destroyed(hwnd);
        assert!(
            !crate::sys::lock(&STATE.states).any(|s| s.swap == swap),
            "swap chain state released"
        );
        assert!(
            d3d12::swap_queue(swap).is_none(),
            "D3D12 swap queue released"
        );

        capture::configure(false, None, None);
        for o in [swap, queue, dev, adapter, f4, f2, factory] {
            release(o);
        }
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
}
