//! Fair-share GPU memory budget reporting for split-screen copies (`PEERPARTY_VRAM_SHARE`).
//!
//! Hooks Windows `IDXGIAdapter3::QueryVideoMemoryInfo` (D3D11/12) and delegates shared
//! fair-share budget math and Vulkan `VK_EXT_memory_budget` `pNext` clamping to
//! [`peerparty_vk_proto::vram`].

use peerparty_base::sync::traced::Mutex;
use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

pub use peerparty_vk_proto::vk_ffi::VkPhysicalDeviceMemoryProperties2 as VkMemoryProperties2;
use peerparty_vk_proto::vram::{clamp_vulkan_budget_with, fair_budget};
use retour::GenericDetour;

use super::com::{self, Guid, IID_IDXGIFACTORY1, release, vcall};
use crate::log;

/// `IID_IDXGIAdapter3` (`{645967A4-1392-4310-A798-8053CE3E93FD}`).
const IID_IDXGIADAPTER3: Guid = Guid(
    0x645967a4,
    0x1392,
    0x4310,
    [0xa7, 0x98, 0x80, 0x53, 0xce, 0x3e, 0x93, 0xfd],
);

/// `DXGI_MEMORY_SEGMENT_GROUP_LOCAL`.
const SEGMENT_LOCAL: u32 = 0;

/// `DXGI_QUERY_VIDEO_MEMORY_INFO`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoMemoryInfo {
    pub budget: u64,
    pub current_usage: u64,
    pub available_for_reservation: u64,
    pub current_reservation: u64,
}

/// `DXGI_ADAPTER_DESC1` (ABI-exact on x86 and x64).
#[repr(C)]
struct AdapterDesc1 {
    description: [u16; 128],
    vendor_id: u32,
    device_id: u32,
    sub_sys_id: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    luid_low: u32,
    luid_high: i32,
    flags: u32,
}

type QueryVideoMemoryInfoFn =
    unsafe extern "system" fn(usize, u32, u32, *mut VideoMemoryInfo) -> i32;

/// Armed DXGI VRAM budget detour (`OnceLock`, write-once during install, lock-free on read).
struct VramHooks {
    query_video_mem: OnceLock<GenericDetour<QueryVideoMemoryInfoFn>>,
}

impl VramHooks {
    const fn new() -> Self {
        Self {
            query_video_mem: OnceLock::new(),
        }
    }
}

/// Consolidated VRAM budget cache and one-shot diagnostic state.
///
/// Lock discipline:
/// - `adapter_vram` is a leaf `traced::Mutex` holding at most 16 adapter entries; never
///   acquired while holding any other `video` mutex or during COM `GetDesc1` vcalls.
/// - `logged_dxgi` and `logged_vk` are lock-free `AtomicBool`s (`Relaxed`).
struct VramState {
    adapter_vram: Mutex<BTreeMap<usize, u64>>,
    logged_dxgi: AtomicBool,
    logged_vk: AtomicBool,
}

impl VramState {
    const fn new() -> Self {
        Self {
            adapter_vram: Mutex::new("video.vram.adapter_vram", BTreeMap::new()),
            logged_dxgi: AtomicBool::new(false),
            logged_vk: AtomicBool::new(false),
        }
    }

    fn cached_vram(&self, adapter: usize) -> Option<u64> {
        crate::sys::lock(&self.adapter_vram).get(&adapter).copied()
    }

    fn cache_vram(&self, adapter: usize, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut cache = crate::sys::lock(&self.adapter_vram);
        if cache.len() >= 16 && !cache.contains_key(&adapter) {
            cache.clear();
        }
        cache.insert(adapter, bytes);
    }
}

static HOOKS: VramHooks = VramHooks::new();
static STATE: VramState = VramState::new();

/// Fair-share divisor (`2..=16`) when `PEERPARTY_VRAM_SHARE` is enabled, else None.
pub fn share() -> Option<u32> {
    crate::config::HookConfig::global()
        .vram_share
        .filter(|&n| n >= 2)
}

/// Hooks `IDXGIAdapter3::QueryVideoMemoryInfo` (slot 14) once `dxgi.dll` is loaded, when
/// fair-share VRAM budgeting is requested.
pub fn install_dxgi() -> bool {
    let Some(n) = share() else { return false };
    if HOOKS.query_video_mem.get().is_some() {
        return true;
    }
    let dxgi = com::module("dxgi.dll");
    if dxgi.is_null() {
        return false;
    }
    let Some(create_ptr) = com::proc(dxgi, c"CreateDXGIFactory1") else {
        return false;
    };
    type CreateFactory1 = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let create: CreateFactory1 = unsafe { std::mem::transmute(create_ptr) };
    let mut factory = 0usize;
    if unsafe { create(&IID_IDXGIFACTORY1, &mut factory) } < 0 || factory == 0 {
        return false;
    }
    let mut adapter = 0usize;
    // IDXGIFactory1::EnumAdapters1 is slot 12.
    let hr = vcall!(factory, 12, fn(u32, *mut usize) -> i32, 0, &mut adapter);
    release(factory);
    if hr < 0 || adapter == 0 {
        return false;
    }
    let a3 = com::query(adapter, &IID_IDXGIADAPTER3);
    release(adapter);
    if a3 == 0 {
        return false;
    }
    let addr = com::slot(a3, 14);
    release(a3);
    if addr == 0 {
        return false;
    }
    let target: QueryVideoMemoryInfoFn = unsafe { std::mem::transmute(addr) };
    let armed = crate::sys::detour::try_arm(
        &HOOKS.query_video_mem,
        target,
        query_video_memory_info_hook as QueryVideoMemoryInfoFn,
        "video",
        "IDXGIAdapter3::QueryVideoMemoryInfo",
        true,
    );
    if armed == crate::sys::detour::Armed::Hooked {
        log!("video: DXGI VRAM budget sharing active (fair share for {n} copies)");
        true
    } else {
        HOOKS.query_video_mem.get().is_some()
    }
}

fn dedicated_vram_of(adapter: usize) -> u64 {
    if let Some(bytes) = STATE.cached_vram(adapter) {
        return bytes;
    }
    let mut desc: AdapterDesc1 = unsafe { std::mem::zeroed() };
    // IDXGIAdapter1::GetDesc1 is slot 10.
    if vcall!(adapter, 10, fn(*mut AdapterDesc1) -> i32, &mut desc) < 0 {
        return 0;
    }
    let bytes = desc.dedicated_video_memory as u64;
    STATE.cache_vram(adapter, bytes);
    bytes
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn query_video_memory_info_hook(
        adapter: usize,
        node: u32,
        segment_group: u32,
        info: *mut VideoMemoryInfo,
    ) -> i32 {
        let hr = unsafe {
            HOOKS
                .query_video_mem
                .get()
                .unwrap()
                .call(adapter, node, segment_group, info)
        };
        if hr < 0 || segment_group != SEGMENT_LOCAL || info.is_null() {
            return hr;
        }
        let Some(n) = share() else { return hr };
        let _ = std::panic::catch_unwind(|| {
            let dedicated = dedicated_vram_of(adapter);
            let mem = unsafe { &mut *info };
            let before = mem.budget;
            let capped = fair_budget(dedicated, before, n);
            if capped < before {
                mem.budget = capped;
                mem.available_for_reservation = mem.available_for_reservation.min(capped / 2);
                if !STATE.logged_dxgi.swap(true, Ordering::Relaxed) {
                    log!(
                        "video: DXGI local VRAM budget {} MiB -> {} MiB (fair share for {n} copies of {} MiB GPU)",
                        before / (1024 * 1024),
                        capped / (1024 * 1024),
                        dedicated / (1024 * 1024)
                    );
                }
            }
        });
        hr
    }
}

/// Walks a `VkPhysicalDeviceMemoryProperties2`'s `pNext` chain and clamps any
/// `VkPhysicalDeviceMemoryBudgetPropertiesEXT` device-local heap budgets to this copy's
/// fair share (`PEERPARTY_VRAM_SHARE`).
pub fn clamp_vulkan_budget(props: *mut VkMemoryProperties2) {
    let Some(n) = share() else { return };
    if let Some(clamped) = unsafe { clamp_vulkan_budget_with(props, n) }
        && !STATE.logged_vk.swap(true, Ordering::Relaxed)
    {
        log!(
            "video: Vulkan device-local VRAM budget {} MiB -> {} MiB (fair share for {n} copies of {} MiB heap)",
            clamped.before / (1024 * 1024),
            clamped.capped / (1024 * 1024),
            clamped.heap_size / (1024 * 1024)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn vram_state_caches_adapters_and_bounds_entries() {
        let state = VramState::new();
        assert_eq!(state.cached_vram(1), None);
        state.cache_vram(1, 0);
        assert_eq!(state.cached_vram(1), None, "zero bytes not cached");
        for i in 1..=16usize {
            state.cache_vram(i, (i as u64) * GIB);
        }
        assert_eq!(state.cached_vram(1), Some(GIB));
        assert_eq!(state.cached_vram(16), Some(16 * GIB));
        // Updating an existing key at capacity does not clear the cache.
        state.cache_vram(1, 2 * GIB);
        assert_eq!(state.cached_vram(16), Some(16 * GIB));
        // Inserting a 17th distinct adapter clears prior entries before inserting.
        state.cache_vram(17, 17 * GIB);
        assert_eq!(state.cached_vram(1), None);
        assert_eq!(state.cached_vram(17), Some(17 * GIB));
    }
}
