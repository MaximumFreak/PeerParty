//! Vulkan loader/export detours and hooked entry points.

use std::sync::atomic::AtomicU64;

use crate::sys::detour::DetourSlot;

use peerparty_vk_proto::vk_dispatch::{
    FAST_DEVICE_SLOTS, FAST_QUEUE_SLOTS, FastDispatchTable, FastHandleMap,
};
use peerparty_vk_proto::vk_ffi::{
    VkCalibratedTimestampInfoKHR, VkGetLatencyMarkerInfoNV, VkHdrMetadataEXT, VkLatencySleepInfoNV,
    VkPastPresentationTimingInfoEXT, VkPastPresentationTimingPropertiesEXT,
    VkReleaseSwapchainImagesInfoEXT, VkSemaphoreSignalInfo, VkSwapchainTimeDomainPropertiesEXT,
    VkSwapchainTimingPropertiesEXT,
};
use peerparty_vk_proto::vk_swapchain::{
    PresentPNextSlice, calibrated_timestamp_swapchain, extract_present_fence,
};

use super::*;

pub(super) use peerparty_vk_proto::vk_ffi::raw::{
    Pfn, PfnDestroyDevice as DestroyDevice, PfnDestroyHandle as DestroySwapchain,
    PfnGetProcAddr as GetProc, PfnQueueSubmit as QueueSubmit,
};
pub(super) type CreateDevice =
    unsafe extern "system" fn(usize, *const u8, usize, *mut usize) -> i32;
pub(super) type GetQueue = unsafe extern "system" fn(usize, u32, u32, *mut usize);
pub(super) type GetQueue2 = unsafe extern "system" fn(usize, *const QueueInfo2, *mut usize);
pub(super) type CreateSwapchain =
    unsafe extern "system" fn(usize, *const SwapchainInfo, usize, *mut u64) -> i32;
pub(super) type GetSwapchainImages =
    unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32;
pub(super) type AcquireNextImage =
    unsafe extern "system" fn(usize, u64, u64, u64, u64, *mut u32) -> i32;
pub(super) type AcquireNextImage2 =
    unsafe extern "system" fn(usize, *const AcquireNextImageInfo, *mut u32) -> i32;
pub(super) type ReleaseSwapchainImages =
    unsafe extern "system" fn(usize, *const VkReleaseSwapchainImagesInfoEXT) -> i32;
pub(super) type WaitForPresent = unsafe extern "system" fn(usize, u64, u64, u64) -> i32;
pub(super) type WaitForPresent2 =
    unsafe extern "system" fn(usize, u64, *const std::ffi::c_void) -> i32;
pub(super) type SetSwapchainPresentTimingQueueSize =
    unsafe extern "system" fn(usize, u64, u32) -> i32;
pub(super) type GetSwapchainTimingProperties =
    unsafe extern "system" fn(usize, u64, *mut VkSwapchainTimingPropertiesEXT, *mut u64) -> i32;
pub(super) type GetSwapchainTimeDomainProperties =
    unsafe extern "system" fn(usize, u64, *mut VkSwapchainTimeDomainPropertiesEXT, *mut u64) -> i32;
pub(super) type GetPastPresentationTiming = unsafe extern "system" fn(
    usize,
    *const VkPastPresentationTimingInfoEXT,
    *mut VkPastPresentationTimingPropertiesEXT,
) -> i32;
pub(super) type GetCalibratedTimestamps = unsafe extern "system" fn(
    usize,
    u32,
    *const VkCalibratedTimestampInfoKHR,
    *mut u64,
    *mut u64,
) -> i32;
pub(super) type SetHdrMetadata =
    unsafe extern "system" fn(usize, u32, *const u64, *const VkHdrMetadataEXT);
pub(super) type SetLatencySleepMode =
    unsafe extern "system" fn(usize, u64, *const std::ffi::c_void) -> i32;
pub(super) type SetLatencyMarker = unsafe extern "system" fn(usize, u64, *const std::ffi::c_void);
pub(super) type LatencySleep =
    unsafe extern "system" fn(usize, u64, *mut VkLatencySleepInfoNV) -> i32;
pub(super) type GetLatencyTimings =
    unsafe extern "system" fn(usize, u64, *mut VkGetLatencyMarkerInfoNV);
pub(super) type SignalSemaphore =
    unsafe extern "system" fn(usize, *const VkSemaphoreSignalInfo) -> i32;
pub(super) type QueuePresent = unsafe extern "system" fn(usize, *const PresentInfo) -> i32;
pub(super) type QueueSubmit2 = unsafe extern "system" fn(usize, u32, usize, u64) -> i32;
pub(super) type CreateSurface =
    unsafe extern "system" fn(usize, *const SurfaceInfo, usize, *mut u64) -> i32;
pub(super) type GetMemProps2 =
    unsafe extern "system" fn(usize, *mut super::super::vram::VkMemoryProperties2);

/// Index of each hooked Vulkan entry point inside `HookState::dispatch`.
#[repr(usize)]
#[derive(Clone, Copy)]
pub(super) enum DispatchFn {
    CreateDevice = 0,
    GetQueue = 1,
    GetQueue2 = 2,
    CreateSwapchain = 3,
    DestroySwapchain = 4,
    GetSwapchainImages = 5,
    AcquireNextImage = 6,
    AcquireNextImage2 = 7,
    Present = 8,
    QueueSubmit = 9,
    QueueSubmit2 = 10,
    QueueSubmit2Khr = 11,
    DestroyDevice = 12,
    CreateSurface = 13,
    GetMemProps2 = 14,
    GetMemProps2Khr = 15,
    ReleaseSwapchainImagesExt = 16,
    ReleaseSwapchainImagesKhr = 17,
    WaitForPresentKhr = 18,
    WaitForPresent2Khr = 19,
    SetSwapchainPresentTimingQueueSizeExt = 20,
    SetLatencySleepModeNv = 21,
    SetLatencyMarkerNv = 22,
    LatencySleepNv = 23,
    GetLatencyTimingsNv = 24,
    GetSwapchainTimingPropertiesExt = 25,
    GetSwapchainTimeDomainPropertiesExt = 26,
    GetPastPresentationTimingExt = 27,
    GetCalibratedTimestampsKhr = 28,
    GetCalibratedTimestampsExt = 29,
    SetHdrMetadataExt = 30,
}

const DISPATCH_FN_COUNT: usize = 31;

pub(super) const MAX_SURFACES: usize = 32;

/// Export detour paired with the raw loader-export address it patched so non-export
/// `vkGet*ProcAddr` wrappers route through the original trampoline whenever `HOOKS.dispatch`
/// resolves to a patched loader export (avoiding double-hooking and submit-lock self-deadlock).
pub(super) struct ExportDetour<T: retour::Function + Copy + Send + Sync + 'static> {
    slot: DetourSlot<T>,
    pub(super) patched_addr: AtomicUsize,
}

impl<T: retour::Function + Copy + Send + Sync + 'static> ExportDetour<T> {
    pub(super) const fn new() -> Self {
        Self {
            slot: DetourSlot::new(),
            patched_addr: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub(super) fn get(&self) -> Option<&retour::GenericDetour<T>> {
        self.slot.get()
    }

    #[inline]
    pub(super) fn as_once_lock(&self) -> &OnceLock<retour::GenericDetour<T>> {
        self.slot.as_once_lock()
    }

    /// Returns the detour trampoline when `pfn` is the loader export patched by this slot.
    #[inline]
    pub(super) fn detour_for(&self, pfn: Pfn) -> Option<&retour::GenericDetour<T>> {
        if pfn != 0 && self.patched_addr.load(Ordering::Acquire) == pfn {
            self.slot.get()
        } else {
            None
        }
    }
}

/// Detours installed on `vulkan-1.dll` / `winevulkan.dll` loader exports.
pub(super) struct ExportDetours {
    pub(super) get_device_proc: ExportDetour<GetProc>,
    pub(super) get_instance_proc: ExportDetour<GetProc>,
    pub(super) create_device: ExportDetour<CreateDevice>,
    pub(super) get_queue: ExportDetour<GetQueue>,
    pub(super) get_queue2: ExportDetour<GetQueue2>,
    pub(super) create_swapchain: ExportDetour<CreateSwapchain>,
    pub(super) destroy_swapchain: ExportDetour<DestroySwapchain>,
    pub(super) get_swapchain_images: ExportDetour<GetSwapchainImages>,
    pub(super) acquire_next_image: ExportDetour<AcquireNextImage>,
    pub(super) acquire_next_image2: ExportDetour<AcquireNextImage2>,
    pub(super) present: ExportDetour<QueuePresent>,
    pub(super) queue_submit: ExportDetour<QueueSubmit>,
    pub(super) queue_submit2: ExportDetour<QueueSubmit2>,
    pub(super) destroy_device: ExportDetour<DestroyDevice>,
    pub(super) create_surface: ExportDetour<CreateSurface>,
    pub(super) get_mem_props2: ExportDetour<GetMemProps2>,
}

impl ExportDetours {
    const fn new() -> Self {
        Self {
            get_device_proc: ExportDetour::new(),
            get_instance_proc: ExportDetour::new(),
            create_device: ExportDetour::new(),
            get_queue: ExportDetour::new(),
            get_queue2: ExportDetour::new(),
            create_swapchain: ExportDetour::new(),
            destroy_swapchain: ExportDetour::new(),
            get_swapchain_images: ExportDetour::new(),
            acquire_next_image: ExportDetour::new(),
            acquire_next_image2: ExportDetour::new(),
            present: ExportDetour::new(),
            queue_submit: ExportDetour::new(),
            queue_submit2: ExportDetour::new(),
            destroy_device: ExportDetour::new(),
            create_surface: ExportDetour::new(),
            get_mem_props2: ExportDetour::new(),
        }
    }
}

/// Surface-to-HWND and swapchain-to-HWND tracking state.
pub(super) struct WindowTracker {
    /// The surfaces made, and their windows (the most recent last, a few kept).
    pub(super) surfaces: Mutex<Vec<(u64, usize)>>,
    /// The swap chains alive and their windows (0 when not known).
    pub(super) windows: Mutex<Vec<(u64, usize)>>,
    /// Lock-free mirror of `windows.len()` for `presents_anywhere()`.
    pub(super) windowed: AtomicUsize,
}

impl WindowTracker {
    const fn new() -> Self {
        Self {
            surfaces: Mutex::new("video.vk.surfaces", Vec::new()),
            windows: Mutex::new("video.vk.windows", Vec::new()),
            windowed: AtomicUsize::new(0),
        }
    }
}

/// Present-activity timestamp tracker (milliseconds since `base`, `0`: never).
pub(super) struct PresentClock {
    pub(super) last_ms: AtomicU64,
    pub(super) base: OnceLock<std::time::Instant>,
}

impl PresentClock {
    const fn new() -> Self {
        Self {
            last_ms: AtomicU64::new(0),
            base: OnceLock::new(),
        }
    }
}

/// Consolidated Vulkan hook, lock-free dispatch, export-detour, and window-tracking state.
///
/// # Lock ordering
/// Never acquire locks in reverse of this order:
/// 1. `STATE.loading` (in `vulkan::mod`, cold hook-installation serialization)
/// 2. `HOOK_LOCK` (`sys::hook::with_lock`) -> `HOOKS.patched`
/// 3. `STATE.world` (devices, queues, swapchains, virtual swapchains) -> `HOOKS.windows.windows`
/// 4. `HOOKS.queue_devs` / `HOOKS.dispatch` internal overflow locks (cold-path mutations
///    only; hot-path lookups are lock-free)
/// 5. `virtual_swapchain` per-queue submit locks (never held while acquiring `STATE.world`)
///
/// `HOOKS.windows.surfaces` is a leaf lock and never nests any other lock.
pub(super) struct HookState {
    pub(super) detours: ExportDetours,
    /// Lock-free `Option<VkDevice> -> Pfn` dispatch table (`vkGetDeviceProcAddr` per-device
    /// entries with atomic loader/instance fallback).
    pub(super) dispatch: FastDispatchTable<FAST_DEVICE_SLOTS, DISPATCH_FN_COUNT>,
    /// Lock-free `VkQueue -> VkDevice` mirror so hot-path `vkQueueSubmit*` and
    /// `vkQueuePresentKHR` calls never contend on `WORLD` or an `RwLock`.
    pub(super) queue_devs: FastHandleMap<FAST_QUEUE_SLOTS>,
    /// The loader exports patched (`patch_exports`): a lookup that hands one out isn't
    /// wrapped again.
    pub(super) patched: Mutex<Vec<Pfn>>,
    pub(super) windows: WindowTracker,
    pub(super) present_clock: PresentClock,
}

impl HookState {
    const fn new() -> Self {
        Self {
            detours: ExportDetours::new(),
            dispatch: FastDispatchTable::new(),
            queue_devs: FastHandleMap::new(),
            patched: Mutex::new("video.vk.patched", Vec::new()),
            windows: WindowTracker::new(),
            present_clock: PresentClock::new(),
        }
    }
}

pub(super) static HOOKS: HookState = HookState::new();

#[inline]
pub(super) fn device_for_queue(queue: usize) -> Option<usize> {
    HOOKS.queue_devs.get(queue)
}

/// The real `func` for `dev`: its own driver's when the game looked it up on that device,
/// else the last one handed out (lock-free on the common inline path).
#[inline]
pub(super) fn real_for(dev: Option<usize>, func: DispatchFn) -> Pfn {
    HOOKS.dispatch.get(dev, func as usize)
}

struct PendingExport {
    addr: usize,
    hook: *const (),
    enable: unsafe fn(*const ()) -> retour::Result<()>,
    patched_addr: &'static std::sync::atomic::AtomicUsize,
}

unsafe fn enable_export<T: retour::Function>(hook: *const ()) -> retour::Result<()> {
    unsafe { (&*hook.cast::<retour::GenericDetour<T>>()).enable() }
}

fn prepare_patch<T>(
    slot: &'static ExportDetour<T>,
    addr: Option<usize>,
    detour: T,
) -> Option<PendingExport>
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    let addr = addr?;
    let target: T = unsafe { T::from_ptr(addr as *const ()) };
    let h = unsafe { retour::GenericDetour::new(target, detour) }.ok()?;
    if slot.as_once_lock().set(h).is_err() {
        return None; // patched already
    }
    let detour = slot.get()?;
    // Publish `patched_addr` before enabling so any concurrent non-export hook routes
    // through the original trampoline the instant the inline patch goes live.
    slot.patched_addr.store(addr, Ordering::Release);
    Some(PendingExport {
        addr,
        hook: (detour as *const retour::GenericDetour<T>).cast(),
        enable: enable_export::<T>,
        patched_addr: &slot.patched_addr,
    })
}

pub(super) fn patch<T>(slot: &ExportDetour<T>, addr: Option<usize>, detour: T) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    let Some(addr) = addr else { return 0 };
    let target: T = unsafe { T::from_ptr(addr as *const ()) };
    let Ok(h) = (unsafe { retour::GenericDetour::new(target, detour) }) else {
        return 0;
    };
    if slot.as_once_lock().set(h).is_err() {
        return 0; // patched already
    }
    let Some(detour) = slot.get() else {
        return 0;
    };
    // Publish `patched_addr` before enabling so any concurrent non-export hook routes
    // through the original trampoline the instant the inline patch goes live.
    slot.patched_addr.store(addr, Ordering::Release);
    if crate::sys::hook::frozen(addr, || unsafe { detour.enable() }).is_ok() {
        crate::sys::lock(&HOOKS.patched).push(addr);
        1
    } else {
        slot.patched_addr.store(0, Ordering::Release);
        0
    }
}

/// The loader's own exports, for a game that calls them directly.
pub(super) fn patch_exports(m: windows_sys::Win32::Foundation::HMODULE) {
    // Resolve every export and warm Wine detection before taking HOOK_LOCK: GetProcAddress
    // acquires the loader lock (under Wine especially), while module-load callbacks take
    // HOOK_LOCK under it.
    let _ = crate::sys::wine::is_wine();
    let create_device = com::proc(m, c"vkCreateDevice");
    let get_queue = com::proc(m, c"vkGetDeviceQueue");
    let get_queue2 = com::proc(m, c"vkGetDeviceQueue2");
    let create_swapchain = com::proc(m, c"vkCreateSwapchainKHR");
    let destroy_swapchain = com::proc(m, c"vkDestroySwapchainKHR");
    let get_swapchain_images = com::proc(m, c"vkGetSwapchainImagesKHR");
    let acquire_next_image = com::proc(m, c"vkAcquireNextImageKHR");
    let acquire_next_image2 = com::proc(m, c"vkAcquireNextImage2KHR");
    let present = com::proc(m, c"vkQueuePresentKHR");
    let queue_submit = com::proc(m, c"vkQueueSubmit");
    let queue_submit2 = com::proc(m, c"vkQueueSubmit2");
    let destroy_device = com::proc(m, c"vkDestroyDevice");
    let n = with_lock(|| {
        let mut pending = Vec::with_capacity(12);
        pending.extend(prepare_patch(
            &HOOKS.detours.create_device,
            create_device,
            create_device_export as CreateDevice,
        ));
        pending.extend(prepare_patch(
            &HOOKS.detours.get_queue,
            get_queue,
            get_queue_export as GetQueue,
        ));
        pending.extend(prepare_patch(
            &HOOKS.detours.get_queue2,
            get_queue2,
            get_queue2_export as GetQueue2,
        ));
        pending.extend(prepare_patch(
            &HOOKS.detours.create_swapchain,
            create_swapchain,
            create_swapchain_export as CreateSwapchain,
        ));
        pending.extend(prepare_patch(
            &HOOKS.detours.destroy_swapchain,
            destroy_swapchain,
            destroy_swapchain_export as DestroySwapchain,
        ));
        pending.extend(prepare_patch(
            &HOOKS.detours.get_swapchain_images,
            get_swapchain_images,
            get_swapchain_images_export as GetSwapchainImages,
        ));
        pending.extend(prepare_patch(
            &HOOKS.detours.acquire_next_image,
            acquire_next_image,
            acquire_next_image_export as AcquireNextImage,
        ));
        pending.extend(prepare_patch(
            &HOOKS.detours.acquire_next_image2,
            acquire_next_image2,
            acquire_next_image2_export as AcquireNextImage2,
        ));
        pending.extend(prepare_patch(
            &HOOKS.detours.present,
            present,
            queue_present_export as QueuePresent,
        ));
        pending.extend(prepare_patch(
            &HOOKS.detours.queue_submit,
            queue_submit,
            queue_submit_export as QueueSubmit,
        ));
        pending.extend(prepare_patch(
            &HOOKS.detours.queue_submit2,
            queue_submit2,
            queue_submit2_export as QueueSubmit2,
        ));
        pending.extend(prepare_patch(
            &HOOKS.detours.destroy_device,
            destroy_device,
            destroy_device_export as DestroyDevice,
        ));
        if pending.is_empty() {
            return 0;
        }
        let addrs: Vec<usize> = pending.iter().map(|p| p.addr).collect();
        // Pre-allocate before freeze so no heap allocation happens while threads are paused.
        let mut results: Vec<bool> = Vec::with_capacity(pending.len());
        {
            let _guard = crate::sys::hook::freeze(&addrs);
            for p in &pending {
                results.push(unsafe { (p.enable)(p.hook) }.is_ok());
            }
        }
        let mut n = 0;
        let mut patched = crate::sys::lock(&HOOKS.patched);
        for (p, ok) in pending.iter().zip(results) {
            if ok {
                patched.push(p.addr);
                n += 1;
            } else {
                p.patched_addr.store(0, Ordering::Release);
            }
        }
        n
    });
    log!(
        "present: {n} of Vulkan's exports patched too (the session's window draws this copy's frames)"
    );
}

/// Our version of `name`, after noting the real one: for every device, or (a
/// `vkGetDeviceProcAddr` lookup) for `dev`'s.
pub(super) fn ours(name: &str, real: Pfn, dev: Option<usize>) -> Option<Pfn> {
    if real == 0 || crate::sys::lock(&HOOKS.patched).contains(&real) {
        return None;
    }
    let (slot, mine): (DispatchFn, Pfn) = match name {
        "vkCreateDevice" => (
            DispatchFn::CreateDevice,
            create_device as *const () as usize,
        ),
        "vkGetDeviceQueue" => (DispatchFn::GetQueue, get_queue as *const () as usize),
        "vkGetDeviceQueue2" => (DispatchFn::GetQueue2, get_queue2 as *const () as usize),
        "vkCreateSwapchainKHR" => (
            DispatchFn::CreateSwapchain,
            create_swapchain as *const () as usize,
        ),
        "vkDestroySwapchainKHR" => (
            DispatchFn::DestroySwapchain,
            destroy_swapchain as *const () as usize,
        ),
        "vkGetSwapchainImagesKHR" => (
            DispatchFn::GetSwapchainImages,
            get_swapchain_images as *const () as usize,
        ),
        "vkAcquireNextImageKHR" => (
            DispatchFn::AcquireNextImage,
            acquire_next_image as *const () as usize,
        ),
        "vkAcquireNextImage2KHR" => (
            DispatchFn::AcquireNextImage2,
            acquire_next_image2 as *const () as usize,
        ),
        "vkReleaseSwapchainImagesEXT" => (
            DispatchFn::ReleaseSwapchainImagesExt,
            release_swapchain_images_ext as *const () as usize,
        ),
        "vkReleaseSwapchainImagesKHR" => (
            DispatchFn::ReleaseSwapchainImagesKhr,
            release_swapchain_images_khr as *const () as usize,
        ),
        "vkWaitForPresentKHR" => (
            DispatchFn::WaitForPresentKhr,
            wait_for_present_khr as *const () as usize,
        ),
        "vkWaitForPresent2KHR" => (
            DispatchFn::WaitForPresent2Khr,
            wait_for_present2_khr as *const () as usize,
        ),
        "vkSetSwapchainPresentTimingQueueSizeEXT" => (
            DispatchFn::SetSwapchainPresentTimingQueueSizeExt,
            set_swapchain_present_timing_queue_size_ext as *const () as usize,
        ),
        "vkGetSwapchainTimingPropertiesEXT" => (
            DispatchFn::GetSwapchainTimingPropertiesExt,
            get_swapchain_timing_properties_ext as *const () as usize,
        ),
        "vkGetSwapchainTimeDomainPropertiesEXT" => (
            DispatchFn::GetSwapchainTimeDomainPropertiesExt,
            get_swapchain_time_domain_properties_ext as *const () as usize,
        ),
        "vkGetPastPresentationTimingEXT" => (
            DispatchFn::GetPastPresentationTimingExt,
            get_past_presentation_timing_ext as *const () as usize,
        ),
        "vkGetCalibratedTimestampsKHR" => (
            DispatchFn::GetCalibratedTimestampsKhr,
            get_calibrated_timestamps_khr as *const () as usize,
        ),
        "vkGetCalibratedTimestampsEXT" => (
            DispatchFn::GetCalibratedTimestampsExt,
            get_calibrated_timestamps_ext as *const () as usize,
        ),
        "vkSetHdrMetadataEXT" => (
            DispatchFn::SetHdrMetadataExt,
            set_hdr_metadata_ext as *const () as usize,
        ),
        "vkSetLatencySleepModeNV" => (
            DispatchFn::SetLatencySleepModeNv,
            set_latency_sleep_mode_nv as *const () as usize,
        ),
        "vkSetLatencyMarkerNV" => (
            DispatchFn::SetLatencyMarkerNv,
            set_latency_marker_nv as *const () as usize,
        ),
        "vkLatencySleepNV" => (
            DispatchFn::LatencySleepNv,
            latency_sleep_nv as *const () as usize,
        ),
        "vkGetLatencyTimingsNV" => (
            DispatchFn::GetLatencyTimingsNv,
            get_latency_timings_nv as *const () as usize,
        ),
        "vkQueuePresentKHR" => (DispatchFn::Present, queue_present as *const () as usize),
        "vkQueueSubmit" => (DispatchFn::QueueSubmit, queue_submit as *const () as usize),
        "vkQueueSubmit2" => (
            DispatchFn::QueueSubmit2,
            queue_submit2 as *const () as usize,
        ),
        "vkQueueSubmit2KHR" => (
            DispatchFn::QueueSubmit2Khr,
            queue_submit2_khr as *const () as usize,
        ),
        "vkDestroyDevice" => (
            DispatchFn::DestroyDevice,
            destroy_device as *const () as usize,
        ),
        "vkCreateWin32SurfaceKHR" => (
            DispatchFn::CreateSurface,
            create_surface as *const () as usize,
        ),
        "vkGetPhysicalDeviceMemoryProperties2" if super::super::vram::share().is_some() => (
            DispatchFn::GetMemProps2,
            get_mem_props2 as *const () as usize,
        ),
        "vkGetPhysicalDeviceMemoryProperties2KHR" if super::super::vram::share().is_some() => (
            DispatchFn::GetMemProps2Khr,
            get_mem_props2_khr as *const () as usize,
        ),
        _ => return None,
    };
    HOOKS.dispatch.set(dev, slot as usize, real);
    Some(mine)
}

pub(super) fn name_of<'a>(name: *const c_char) -> &'a str {
    const MAX_PROC_NAME_BYTES: usize = 256;
    if name.is_null() {
        return "";
    }
    let Some(end) = crate::sys::win::readable_end(name as usize) else {
        return "";
    };
    let max_bytes = end.saturating_sub(name as usize).min(MAX_PROC_NAME_BYTES);
    unsafe { crate::sys::ffi::bounded_cstr(name, max_bytes) }
        .and_then(|c| c.to_str().ok())
        .unwrap_or("")
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_device_proc(dev: usize, name: *const c_char) -> Pfn {
        let Some(detour) = HOOKS.detours.get_device_proc.get() else {
            return 0;
        };
        let real = unsafe { detour.call(dev, name) };
        std::panic::catch_unwind(|| ours(name_of(name), real, Some(dev))).ok().flatten().unwrap_or(real)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_instance_proc(inst: usize, name: *const c_char) -> Pfn {
        let Some(detour) = HOOKS.detours.get_instance_proc.get() else {
            return 0;
        };
        let real = unsafe { detour.call(inst, name) };
        std::panic::catch_unwind(|| ours(name_of(name), real, None)).ok().flatten().unwrap_or(real)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_surface(inst: usize, info: *const SurfaceInfo, alloc: usize, out: *mut u64) -> i32 {
        let pfn = real_for(None, DispatchFn::CreateSurface);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let r = if let Some(detour) = HOOKS.detours.create_surface.detour_for(pfn) {
            unsafe { detour.call(inst, info, alloc, out) }
        } else {
            let real: CreateSurface = unsafe { std::mem::transmute(pfn) };
            unsafe { real(inst, info, alloc, out) }
        };
        note_surface(r, info, out);
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_surface_export(inst: usize, info: *const SurfaceInfo, alloc: usize, out: *mut u64) -> i32 {
        let Some(detour) = HOOKS.detours.create_surface.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        let r = unsafe { detour.call(inst, info, alloc, out) };
        note_surface(r, info, out);
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_mem_props2(phys: usize, props: *mut super::super::vram::VkMemoryProperties2) {
        let pfn = real_for(None, DispatchFn::GetMemProps2);
        if pfn == 0 {
            return;
        }
        if let Some(detour) = HOOKS.detours.get_mem_props2.detour_for(pfn) {
            unsafe { detour.call(phys, props) };
        } else {
            let real: GetMemProps2 = unsafe { std::mem::transmute(pfn) };
            unsafe { real(phys, props) };
        }
        let _ = std::panic::catch_unwind(|| super::super::vram::clamp_vulkan_budget(props));
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_mem_props2_khr(phys: usize, props: *mut super::super::vram::VkMemoryProperties2) {
        let pfn = real_for(None, DispatchFn::GetMemProps2Khr);
        if pfn == 0 {
            return;
        }
        if let Some(detour) = HOOKS.detours.get_mem_props2.detour_for(pfn) {
            unsafe { detour.call(phys, props) };
        } else {
            let real: GetMemProps2 = unsafe { std::mem::transmute(pfn) };
            unsafe { real(phys, props) };
        }
        let _ = std::panic::catch_unwind(|| super::super::vram::clamp_vulkan_budget(props));
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_mem_props2_export(phys: usize, props: *mut super::super::vram::VkMemoryProperties2) {
        let Some(detour) = HOOKS.detours.get_mem_props2.get() else {
            return;
        };
        unsafe { detour.call(phys, props) };
        let _ = std::panic::catch_unwind(|| super::super::vram::clamp_vulkan_budget(props));
    }
}

pub(super) fn note_surface(r: i32, info: *const SurfaceInfo, out: *mut u64) {
    if r != 0 || info.is_null() || out.is_null() {
        return;
    }
    let (surface, hwnd) = unsafe { (*out, (*info).hwnd) };
    let mut s = crate::sys::lock(&HOOKS.windows.surfaces);
    s.retain(|e| e.0 != surface);
    if s.len() >= MAX_SURFACES {
        s.remove(0);
    }
    s.push((surface, hwnd));
}

pub(super) fn surface_window(surface: u64) -> usize {
    crate::sys::lock(&HOOKS.windows.surfaces)
        .iter()
        .rev()
        .find(|e| e.0 == surface)
        .map_or(0, |e| e.1)
}

/// Whether a swap chain alive presents to `hwnd` (a translation layer's, when the game
/// draws with another API).
pub fn presents_to(hwnd: usize) -> bool {
    hwnd != 0
        && crate::sys::lock(&HOOKS.windows.windows)
            .iter()
            .any(|w| w.1 == hwnd)
}

/// Whether Vulkan presents at all: a swap chain alive on a known window, or a present in
/// the last second.
pub fn presents_anywhere() -> bool {
    HOOKS.windows.windowed.load(Ordering::Acquire) > 0 || presented_recently()
}

pub(super) fn note_window(swap: u64, hwnd: usize) {
    if hwnd == 0 {
        return;
    }
    let mut w = crate::sys::lock(&HOOKS.windows.windows);
    w.retain(|e| e.0 != swap);
    if !w.iter().any(|e| e.1 == hwnd) {
        crate::log_throttled!(4, |n| {
            log!(
                "video: a Vulkan swap chain presents to window 0x{hwnd:x}: drawn into and copied with Vulkan; the API above it, if any, leaves its frames alone (window {n})"
            )
        });
    }
    w.push((swap, hwnd));
    HOOKS.windows.windowed.store(w.len(), Ordering::Release);
}

pub(super) fn forget_window(swaps: &[u64]) {
    let mut w = crate::sys::lock(&HOOKS.windows.windows);
    w.retain(|e| !swaps.contains(&e.0));
    HOOKS.windows.windowed.store(w.len(), Ordering::Release);
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_device(phys: usize, info: *const u8, alloc: usize, out: *mut usize) -> i32 {
        let pfn = real_for(None, DispatchFn::CreateDevice);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.create_device.detour_for(pfn) {
            return creating_device(&|p, i, a, o| unsafe { detour.call(p, i, a, o) }, phys, info, alloc, out);
        }
        let real: CreateDevice = unsafe { std::mem::transmute(pfn) };
        creating_device(&|p, i, a, o| unsafe { real(p, i, a, o) }, phys, info, alloc, out)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_device_export(phys: usize, info: *const u8, alloc: usize, out: *mut usize) -> i32 {
        let Some(detour) = HOOKS.detours.create_device.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        creating_device(&|p, i, a, o| unsafe { detour.call(p, i, a, o) }, phys, info, alloc, out)
    }
}

/// Extracts the first `flags == 0` queue family with `queueCount > 0` from
/// `VkDeviceCreateInfo::pQueueCreateInfos`, so `vkGetDeviceQueue(dev, fam, 0, ..)` is
/// guaranteed valid even if the game calls `vkAcquireNextImageKHR` before `vkGetDeviceQueue`.
pub(super) fn default_queue_family_from_create_info(info: *const u8) -> Option<u32> {
    if info.is_null() {
        return None;
    }
    let given = unsafe { *(info as *const vkcapture::DeviceCreateInfo) };
    if given.queues == 0 || given.queue_count == 0 {
        return None;
    }
    let ptr = given.queues as *const peerparty_vk_proto::vk_ffi::raw::QueueInfo;
    let n = (given.queue_count as usize).min(64);
    for i in 0..n {
        let q = unsafe { *ptr.add(i) };
        if q.flags == 0 && q.count > 0 {
            return Some(q.family);
        }
    }
    None
}

/// Makes the device, with what importing shared textures (and, when supported, signalling
/// the shared content fence via timeline semaphore) takes added for a split-screen copy
/// whose frames the session draws (falling back to memory-import-only or as the game asked).
pub(super) fn creating_device(
    real: &dyn Fn(usize, *const u8, usize, *mut usize) -> i32,
    phys: usize,
    info: *const u8,
    alloc: usize,
    out: *mut usize,
) -> i32 {
    let default_queue_family = default_queue_family_from_create_info(info);
    let mut can_capture = false;
    let mut can_timeline = false;
    let mut r = None;
    if super::super::capture::wanted() && !info.is_null() {
        let given = unsafe { *(info as *const vkcapture::DeviceCreateInfo) };
        let plan = vkcapture::extensions_for(phys, &given);
        if plan.can_import {
            let need_timeline_feature =
                plan.can_timeline && !vkcapture::has_timeline_feature_struct(given.next);
            if plan.list.is_some() || need_timeline_feature {
                let mut tl = vkcapture::TimelineSemaphoreFeatures {
                    s_type: 1000207000,
                    next: given.next,
                    timeline_semaphore: 1,
                };
                let (ext_count, exts) = match plan.list.as_ref() {
                    Some(list) => (list.len() as u32, list.as_ptr()),
                    None => (given.ext_count, given.exts),
                };
                let changed = vkcapture::DeviceCreateInfo {
                    next: if need_timeline_feature {
                        &mut tl as *mut _ as usize
                    } else {
                        given.next
                    },
                    ext_count,
                    exts,
                    ..given
                };
                let hr = real(
                    phys,
                    &changed as *const vkcapture::DeviceCreateInfo as *const u8,
                    alloc,
                    out,
                );
                if hr == 0 {
                    can_capture = true;
                    can_timeline = plan.can_timeline;
                    r = Some(hr);
                } else if plan.can_timeline {
                    // Retry with shared-texture import extensions only (without timeline/win32 semaphore).
                    if let Some(mem_list) = plan.mem_only {
                        let changed_mem = vkcapture::DeviceCreateInfo {
                            ext_count: mem_list.len() as u32,
                            exts: mem_list.as_ptr(),
                            ..given
                        };
                        let hr2 = real(
                            phys,
                            &changed_mem as *const vkcapture::DeviceCreateInfo as *const u8,
                            alloc,
                            out,
                        );
                        if hr2 == 0 {
                            can_capture = true;
                            r = Some(hr2);
                        } else {
                            log!(
                                "video: the Vulkan device refused the extensions for shared textures ({hr2}); made as the game asked"
                            );
                        }
                    } else {
                        // Memory-import extensions were already requested by the game.
                        can_capture = true;
                    }
                } else {
                    log!(
                        "video: the Vulkan device refused the extensions for shared textures ({hr}); made as the game asked"
                    );
                }
            } else {
                can_capture = true;
                can_timeline = plan.can_timeline;
            }
        }
    }
    let r = r.unwrap_or_else(|| real(phys, info, alloc, out));
    if r == 0 && !out.is_null() {
        let d = unsafe { *out };
        // Without importing, its frames can still be read back (pixel mode).
        let capture = super::super::capture::wanted()
            .then(|| vkcapture::VkCapture::new(vkcapture::luid(phys), can_capture, can_timeline));
        let mut dev_state = Dev::new(phys, capture);
        dev_state.default_queue_family = default_queue_family;
        crate::sys::lock(&STATE.world).devices.insert(d, dev_state);
    }
    r
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_queue(dev: usize, family: u32, index: u32, out: *mut usize) {
        let pfn = real_for(Some(dev), DispatchFn::GetQueue);
        if pfn == 0 {
            return;
        }
        if let Some(detour) = HOOKS.detours.get_queue.detour_for(pfn) {
            unsafe { detour.call(dev, family, index, out) };
        } else {
            let real: GetQueue = unsafe { std::mem::transmute(pfn) };
            unsafe { real(dev, family, index, out) };
        }
        note_queue(out, dev, family);
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_queue_export(dev: usize, family: u32, index: u32, out: *mut usize) {
        let Some(detour) = HOOKS.detours.get_queue.get() else {
            return;
        };
        unsafe { detour.call(dev, family, index, out) };
        note_queue(out, dev, family);
    }
}

pub(super) fn note_queue(out: *mut usize, dev: usize, family: u32) {
    if !out.is_null() {
        let q = unsafe { *out };
        if q != 0 {
            crate::sys::lock(&STATE.world)
                .queues
                .insert(q, (dev, family));
            HOOKS.queue_devs.insert(q, dev);
            virtual_swapchain::ensure_queue_submit_lock(q);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_queue2(dev: usize, info: *const QueueInfo2, out: *mut usize) {
        let pfn = real_for(Some(dev), DispatchFn::GetQueue2);
        if pfn == 0 {
            return;
        }
        if let Some(detour) = HOOKS.detours.get_queue2.detour_for(pfn) {
            unsafe { detour.call(dev, info, out) };
        } else {
            let real: GetQueue2 = unsafe { std::mem::transmute(pfn) };
            unsafe { real(dev, info, out) };
        }
        if !info.is_null() {
            note_queue(out, dev, unsafe { (*info).family });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_queue2_export(dev: usize, info: *const QueueInfo2, out: *mut usize) {
        let Some(detour) = HOOKS.detours.get_queue2.get() else {
            return;
        };
        unsafe { detour.call(dev, info, out) };
        if !info.is_null() {
            note_queue(out, dev, unsafe { (*info).family });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_swapchain(dev: usize, info: *const SwapchainInfo, alloc: usize, out: *mut u64) -> i32 {
        let pfn = real_for(Some(dev), DispatchFn::CreateSwapchain);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.create_swapchain.detour_for(pfn) {
            return creating_swapchain(&|d, i, a, o| unsafe { detour.call(d, i, a, o) }, dev, info, alloc, out);
        }
        let real: CreateSwapchain = unsafe { std::mem::transmute(pfn) };
        creating_swapchain(&|d, i, a, o| unsafe { real(d, i, a, o) }, dev, info, alloc, out)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_swapchain_export(dev: usize, info: *const SwapchainInfo, alloc: usize, out: *mut u64) -> i32 {
        let Some(detour) = HOOKS.detours.create_swapchain.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        creating_swapchain(&|d, i, a, o| unsafe { detour.call(d, i, a, o) }, dev, info, alloc, out)
    }
}

/// The image usages `surface` supports for swap chains of `dev` (None when not known).
pub(super) fn surface_usage(dev: usize, surface: u64) -> Option<u32> {
    let phys = crate::sys::lock(&STATE.world).devices.get(&dev)?.phys;
    type Caps = unsafe extern "system" fn(usize, u64, *mut [u32; 13]) -> i32;
    let caps: Caps = unsafe {
        std::mem::transmute(com::proc(
            module(),
            c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
        )?)
    };
    let mut c = [0u32; 13];
    // VkSurfaceCapabilitiesKHR: supportedUsageFlags is its last field.
    (unsafe { caps(phys, surface, &mut c) } == 0).then_some(c[12])
}

/// Picks a non-blocking present mode (`MAILBOX` preferred, then `IMMEDIATE`) when the
/// compositor is pacing the copy on Windows, or in Linux pixel mode whenever PeerParty's
/// frame pacer (`pace_active`) is actively capping this copy, eliminating double-VSync stutter.
pub(super) fn preferred_present_mode(dev: usize, surface: u64, given_mode: u32) -> u32 {
    if given_mode != 2
        || !super::super::capture::wanted()
        || (super::super::capture::pixels() && !super::super::capture::pace_active())
    {
        return given_mode;
    }
    let Some(phys) = crate::sys::lock(&STATE.world)
        .devices
        .get(&dev)
        .map(|d| d.phys)
    else {
        return given_mode;
    };
    type GetModes = unsafe extern "system" fn(usize, u64, *mut u32, *mut u32) -> i32;
    let Some(f) = com::proc(module(), c"vkGetPhysicalDeviceSurfacePresentModesKHR") else {
        return given_mode;
    };
    let get_modes: GetModes = unsafe { std::mem::transmute(f) };
    let mut n = 0u32;
    if unsafe { get_modes(phys, surface, &mut n, std::ptr::null_mut()) } != 0 || n == 0 {
        return given_mode;
    }
    let mut modes = [0u32; 8];
    let cap = (n as usize).min(modes.len());
    let mut count = cap as u32;
    if unsafe { get_modes(phys, surface, &mut count, modes.as_mut_ptr()) } < 0 {
        return given_mode;
    }
    let list = &modes[..(count as usize).min(cap)];
    // MAILBOX (1) never blocks and never tears; IMMEDIATE (0) is the fallback.
    if list.contains(&1) {
        1
    } else if list.contains(&0) {
        0
    } else {
        given_mode
    }
}

/// Makes the swap chain with COLOR_ATTACHMENT (the overlay draws into its images) and,
/// for a copy whose frames the session draws, TRANSFER_SRC, as far as the surface
/// supports them. Tried once when the surface says what it supports, or when the game
/// hands an old swap chain over (a failed try retires it, and a retired one can't be
/// handed over again); else with less if the surface refuses, down to what the game
/// asked.
pub(super) fn creating_swapchain(
    real: &dyn Fn(usize, *const SwapchainInfo, usize, *mut u64) -> i32,
    dev: usize,
    info: *const SwapchainInfo,
    alloc: usize,
    out: *mut u64,
) -> i32 {
    if info.is_null() {
        return real(dev, info, alloc, out);
    }
    let given = unsafe { *info };
    // Retire any virtual oldSwapchain up front; if we fall back to a real WSI swapchain,
    // clear `old` so the Vulkan driver never receives our synthetic handle.
    let old_was_virtual =
        if given.old != 0 && virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) {
            let mut w = crate::sys::lock(&STATE.world);
            if let Some(old_vsc) = w.virtual_swaps.get_mut(&given.old) {
                old_vsc.retire();
                true
            } else {
                false
            }
        } else {
            false
        };

    if !out.is_null() && virtual_swapchain::should_try() {
        let created = std::panic::catch_unwind(|| {
            let mut w = crate::sys::lock(&STATE.world);
            virtual_swapchain::VirtualSwapchain::try_create(&mut w, dev, &given)
        })
        .ok()
        .flatten();
        if let Some((handle, images)) = created {
            let _ = std::panic::catch_unwind(|| {
                let hwnd = surface_window(given.surface);
                super::super::report_viewport(given.width, given.height, hwnd, "vulkan");
                let mut s = Swap::new(
                    dev,
                    &SwapchainInfo {
                        usage: virtual_swapchain::virtual_image_usage(given.usage),
                        ..given
                    },
                );
                s.targets = vec![(0, 0); images.len()];
                s.images = images;
                s.capturable = true;
                crate::sys::lock(&STATE.world).swaps.insert(handle, s);
                note_window(handle, hwnd);
            });
            unsafe { *out = handle };
            return VK_SUCCESS;
        }
    }

    let fallback_given = SwapchainInfo {
        old: sanitize_old_swapchain_handle(given.old, old_was_virtual),
        ..given
    };
    let mode = std::panic::catch_unwind(|| {
        preferred_present_mode(dev, fallback_given.surface, fallback_given.mode)
    })
    .unwrap_or(fallback_given.mode);
    let wanted = if super::super::capture::wanted() {
        0x10 | 0x1
    } else {
        0x10
    }; // COLOR_ATTACHMENT, TRANSFER_SRC
    let tries = match std::panic::catch_unwind(|| surface_usage(dev, fallback_given.surface))
        .ok()
        .flatten()
    {
        Some(supported) => vec![fallback_given.usage | wanted & supported],
        // Every surface supports COLOR_ATTACHMENT.
        None if fallback_given.old != 0 => vec![fallback_given.usage | 0x10],
        None if wanted != 0x10 => vec![
            fallback_given.usage | wanted,
            fallback_given.usage | 0x10,
            fallback_given.usage,
        ],
        None => vec![fallback_given.usage | 0x10, fallback_given.usage],
    };
    let mut r = 0;
    for usage in tries {
        let copy = SwapchainInfo {
            usage,
            mode,
            ..fallback_given
        };
        r = real(dev, &copy, alloc, out);
        if r == 0 {
            if !out.is_null() {
                let _ = std::panic::catch_unwind(|| note_swapchain(dev, unsafe { *out }, &copy));
            }
            return 0;
        }
        if fallback_given.old != 0 {
            log!(
                "video: the Vulkan swap chain couldn't be made with usage {usage:#x} ({r}); not tried again, its old one is retired"
            );
            return r;
        }
    }
    r
}

pub(super) fn note_swapchain(dev: usize, swap: u64, info: &SwapchainInfo) {
    let hwnd = surface_window(info.surface);
    super::super::report_viewport(info.width, info.height, hwnd, "vulkan");
    let s = Swap::new(dev, info);
    if !s.drawable || super::super::capture::wanted() && !s.capturable {
        log!(
            "video: a Vulkan swap chain made without {} (usage {:#x}): {}",
            if s.drawable {
                "TRANSFER_SRC"
            } else {
                "COLOR_ATTACHMENT"
            },
            info.usage,
            if s.drawable {
                "its frames aren't copied for the session"
            } else {
                "the overlay isn't drawn into it"
            }
        );
    }
    crate::sys::lock(&STATE.world).swaps.insert(swap, s);
    note_window(swap, hwnd);
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn destroy_swapchain(dev: usize, swap: u64, alloc: usize) {
        let was_virtual = std::panic::catch_unwind(|| forget_swapchain(dev, swap)).unwrap_or(false);
        if was_virtual {
            return;
        }
        let pfn = real_for(Some(dev), DispatchFn::DestroySwapchain);
        if pfn == 0 {
            return;
        }
        if let Some(detour) = HOOKS.detours.destroy_swapchain.detour_for(pfn) {
            return unsafe { detour.call(dev, swap, alloc) };
        }
        let real: DestroySwapchain = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swap, alloc) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn destroy_swapchain_export(dev: usize, swap: u64, alloc: usize) {
        let was_virtual = std::panic::catch_unwind(|| forget_swapchain(dev, swap)).unwrap_or(false);
        if was_virtual {
            return;
        }
        let Some(detour) = HOOKS.detours.destroy_swapchain.get() else {
            return;
        };
        unsafe { detour.call(dev, swap, alloc) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_swapchain_images(dev: usize, swap: u64, count: *mut u32, images: *mut u64) -> i32 {
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::get_images(swap, count, images) }) {
            return r;
        }
        let pfn = real_for(Some(dev), DispatchFn::GetSwapchainImages);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.get_swapchain_images.detour_for(pfn) {
            return unsafe { detour.call(dev, swap, count, images) };
        }
        let real: GetSwapchainImages = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swap, count, images) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_swapchain_images_export(dev: usize, swap: u64, count: *mut u32, images: *mut u64) -> i32 {
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::get_images(swap, count, images) }) {
            return r;
        }
        let Some(detour) = HOOKS.detours.get_swapchain_images.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        unsafe { detour.call(dev, swap, count, images) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn acquire_next_image(dev: usize, swap: u64, timeout: u64, semaphore: u64, fence: u64, index: *mut u32) -> i32 {
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, swap, timeout, semaphore, fence, index) }) {
            return r;
        }
        let pfn = real_for(Some(dev), DispatchFn::AcquireNextImage);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.acquire_next_image.detour_for(pfn) {
            return unsafe { detour.call(dev, swap, timeout, semaphore, fence, index) };
        }
        let real: AcquireNextImage = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swap, timeout, semaphore, fence, index) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn acquire_next_image_export(dev: usize, swap: u64, timeout: u64, semaphore: u64, fence: u64, index: *mut u32) -> i32 {
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, swap, timeout, semaphore, fence, index) }) {
            return r;
        }
        let Some(detour) = HOOKS.detours.acquire_next_image.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        unsafe { detour.call(dev, swap, timeout, semaphore, fence, index) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn acquire_next_image2(dev: usize, info: *const AcquireNextImageInfo, index: *mut u32) -> i32 {
        if !info.is_null() {
            let i = unsafe { *info };
            if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, i.swapchain, i.timeout, i.semaphore, i.fence, index) }) {
                return r;
            }
        }
        let pfn = real_for(Some(dev), DispatchFn::AcquireNextImage2);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.acquire_next_image2.detour_for(pfn) {
            return unsafe { detour.call(dev, info, index) };
        }
        let real: AcquireNextImage2 = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, info, index) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn acquire_next_image2_export(dev: usize, info: *const AcquireNextImageInfo, index: *mut u32) -> i32 {
        if !info.is_null() {
            let i = unsafe { *info };
            if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, i.swapchain, i.timeout, i.semaphore, i.fence, index) }) {
                return r;
            }
        }
        let Some(detour) = HOOKS.detours.acquire_next_image2.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        unsafe { detour.call(dev, info, index) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit(queue: usize, count: u32, submits: *const SubmitInfo, fence: u64) -> i32 {
        let dev = device_for_queue(queue);
        let pfn = real_for(dev, DispatchFn::QueueSubmit);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let call_real = || {
            if let Some(detour) = HOOKS.detours.queue_submit.detour_for(pfn) {
                unsafe { detour.call(queue, count, submits, fence) }
            } else {
                let real: QueueSubmit = unsafe { std::mem::transmute(pfn) };
                unsafe { real(queue, count, submits, fence) }
            }
        };
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) && !virtual_swapchain::in_internal_submit() {
            return virtual_swapchain::with_queue_submit_lock(queue, call_real);
        }
        call_real()
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit_export(queue: usize, count: u32, submits: *const SubmitInfo, fence: u64) -> i32 {
        let Some(detour) = HOOKS.detours.queue_submit.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) && !virtual_swapchain::in_internal_submit() {
            return virtual_swapchain::with_queue_submit_lock(queue, || unsafe { detour.call(queue, count, submits, fence) });
        }
        unsafe { detour.call(queue, count, submits, fence) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit2(queue: usize, count: u32, submits: usize, fence: u64) -> i32 {
        let dev = device_for_queue(queue);
        let pfn = real_for(dev, DispatchFn::QueueSubmit2);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let call_real = || {
            if let Some(detour) = HOOKS.detours.queue_submit2.detour_for(pfn) {
                unsafe { detour.call(queue, count, submits, fence) }
            } else {
                let real: QueueSubmit2 = unsafe { std::mem::transmute(pfn) };
                unsafe { real(queue, count, submits, fence) }
            }
        };
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) && !virtual_swapchain::in_internal_submit() {
            return virtual_swapchain::with_queue_submit_lock(queue, call_real);
        }
        call_real()
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit2_khr(queue: usize, count: u32, submits: usize, fence: u64) -> i32 {
        let dev = device_for_queue(queue);
        let pfn = real_for(dev, DispatchFn::QueueSubmit2Khr);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let call_real = || {
            if let Some(detour) = HOOKS.detours.queue_submit2.detour_for(pfn) {
                unsafe { detour.call(queue, count, submits, fence) }
            } else {
                let real: QueueSubmit2 = unsafe { std::mem::transmute(pfn) };
                unsafe { real(queue, count, submits, fence) }
            }
        };
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) && !virtual_swapchain::in_internal_submit() {
            return virtual_swapchain::with_queue_submit_lock(queue, call_real);
        }
        call_real()
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit2_export(queue: usize, count: u32, submits: usize, fence: u64) -> i32 {
        let Some(detour) = HOOKS.detours.queue_submit2.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) && !virtual_swapchain::in_internal_submit() {
            return virtual_swapchain::with_queue_submit_lock(queue, || unsafe { detour.call(queue, count, submits, fence) });
        }
        unsafe { detour.call(queue, count, submits, fence) }
    }
}

/// PeerParty's views and framebuffers of a swap chain's images go before it does, once
/// the overlay's draws into them and the session's copies of them are done. Returns
/// `true` when `swap` was a PeerParty-owned virtual swapchain (so the caller must skip
/// the real driver's `vkDestroySwapchainKHR`).
pub(super) fn forget_swapchain(dev: usize, swap: u64) -> bool {
    forget_window(&[swap]);
    let mut w = crate::sys::lock(&STATE.world);
    let world = &mut *w;
    let vsc = world.virtual_swaps.remove(&swap);
    let was_virtual = vsc.is_some();
    if was_virtual {
        virtual_swapchain::sync_has_virtual_swapchain(world);
    }
    let s = world.swaps.remove(&swap);
    if let Some(d) = world.devices.get_mut(&dev) {
        if let Some(c) = d.capture.as_mut() {
            c.idle(d.funcs.as_ref(), dev);
        }
        if let Some(fx) = d.funcs.as_ref() {
            let fences: Vec<u64> = d
                .pools
                .values()
                .flat_map(|p| p.1.iter().map(|r| r.1))
                .collect();
            if !fences.is_empty() {
                unsafe {
                    (fx.wait_fences)(dev, fences.len() as u32, fences.as_ptr(), 1, 1_000_000_000)
                };
            }
            if let Some(s) = s {
                destroy_targets(fx, dev, s.targets);
            }
            if let Some(vsc) = vsc {
                vsc.destroy(fx, dev);
            }
        }
    }
    was_virtual
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn destroy_device(dev: usize, alloc: usize) {
        let pfn = real_for(Some(dev), DispatchFn::DestroyDevice);
        let _ = std::panic::catch_unwind(|| forget_device(dev));
        if pfn == 0 {
            return;
        }
        if let Some(detour) = HOOKS.detours.destroy_device.detour_for(pfn) {
            return unsafe { detour.call(dev, alloc) };
        }
        let real: DestroyDevice = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, alloc) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn destroy_device_export(dev: usize, alloc: usize) {
        let _ = std::panic::catch_unwind(|| forget_device(dev));
        let Some(detour) = HOOKS.detours.destroy_device.get() else {
            return;
        };
        unsafe { detour.call(dev, alloc) }
    }
}

/// Everything PeerParty made on a device goes before it does (after it's idle), with
/// what it knew of its queues and swap chains.
pub(super) fn forget_device(dev: usize) {
    let (d, swaps, vswaps, removed_queues) = {
        let mut w = crate::sys::lock(&STATE.world);
        let Some(d) = w.devices.remove(&dev) else {
            return;
        };
        let mut removed_queues = Vec::new();
        w.queues.retain(|&q, info| {
            if info.0 == dev {
                removed_queues.push(q);
                false
            } else {
                true
            }
        });
        let ids: Vec<u64> = w
            .swaps
            .iter()
            .filter(|(_, s)| s.dev == dev)
            .map(|(id, _)| *id)
            .collect();
        let swaps: Vec<Swap> = ids.iter().filter_map(|id| w.swaps.remove(id)).collect();
        let vids: Vec<u64> = w
            .virtual_swaps
            .iter()
            .filter(|(_, v)| v.dev == dev)
            .map(|(id, _)| *id)
            .collect();
        let vswaps: Vec<virtual_swapchain::VirtualSwapchain> = vids
            .iter()
            .filter_map(|id| w.virtual_swaps.remove(id))
            .collect();
        virtual_swapchain::sync_has_virtual_swapchain(&w);
        forget_window(&ids);
        (d, swaps, vswaps, removed_queues)
    };
    let drew = d.gfx.is_some();
    let copied = d.capture.as_ref().is_some_and(|c| c.made_anything()) || !vswaps.is_empty();
    d.destroy(dev, swaps, vswaps);
    HOOKS.queue_devs.retain_values(|d| d != dev);
    virtual_swapchain::forget_queue_submit_locks(&removed_queues);
    HOOKS.dispatch.remove_device(dev);
    if drew || copied {
        log!(
            "video: the game destroyed a Vulkan device; what PeerParty made on it (the overlay's objects, the frames' copies) went first"
        );
    }
}

pub(super) fn now_ms() -> u64 {
    HOOKS
        .present_clock
        .base
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
        + 1
}

pub(super) fn note_present() {
    HOOKS
        .present_clock
        .last_ms
        .store(now_ms(), Ordering::Relaxed);
}

/// Whether a Vulkan swap chain presented in the last second.
pub fn presented_recently() -> bool {
    let t = HOOKS.present_clock.last_ms.load(Ordering::Relaxed);
    t != 0 && now_ms().saturating_sub(t) < 1000
}

fn release_swapchain_images_impl(
    dev: usize,
    info: *const VkReleaseSwapchainImagesInfoEXT,
    slot: DispatchFn,
) -> i32 {
    if info.is_null() {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    let rel = unsafe { *info };
    const MAX_RELEASE_SWAPCHAIN_IMAGES: usize = 256;
    if rel.swapchain != 0 {
        let count = rel.image_index_count as usize;
        let indices: &[u32] = if count > 0 {
            let Some(byte_len) = count.checked_mul(size_of::<u32>()) else {
                return VK_ERROR_INITIALIZATION_FAILED;
            };
            if count > MAX_RELEASE_SWAPCHAIN_IMAGES
                || !crate::sys::win::readable(rel.p_image_indices as usize, byte_len)
            {
                return VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(slice) = (unsafe {
                crate::sys::ffi::bounded_slice(
                    rel.p_image_indices,
                    count,
                    MAX_RELEASE_SWAPCHAIN_IMAGES,
                )
            }) else {
                return VK_ERROR_INITIALIZATION_FAILED;
            };
            slice
        } else {
            &[]
        };
        if std::panic::catch_unwind(|| virtual_swapchain::release_images(rel.swapchain, indices))
            .unwrap_or(false)
        {
            return VK_SUCCESS;
        }
    }
    let pfn = real_for(Some(dev), slot);
    if pfn == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    let real: ReleaseSwapchainImages = unsafe { std::mem::transmute(pfn) };
    unsafe { real(dev, info) }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn release_swapchain_images_ext(
        dev: usize,
        info: *const VkReleaseSwapchainImagesInfoEXT,
    ) -> i32 {
        release_swapchain_images_impl(dev, info, DispatchFn::ReleaseSwapchainImagesExt)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn release_swapchain_images_khr(
        dev: usize,
        info: *const VkReleaseSwapchainImagesInfoEXT,
    ) -> i32 {
        release_swapchain_images_impl(dev, info, DispatchFn::ReleaseSwapchainImagesKhr)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn wait_for_present_khr(
        dev: usize,
        swapchain: u64,
        present_id: u64,
        timeout: u64,
    ) -> i32 {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            return VK_SUCCESS;
        }
        let pfn = real_for(Some(dev), DispatchFn::WaitForPresentKhr);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let real: WaitForPresent = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swapchain, present_id, timeout) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn wait_for_present2_khr(
        dev: usize,
        swapchain: u64,
        info: *const std::ffi::c_void,
    ) -> i32 {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            return VK_SUCCESS;
        }
        let pfn = real_for(Some(dev), DispatchFn::WaitForPresent2Khr);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let real: WaitForPresent2 = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swapchain, info) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn set_swapchain_present_timing_queue_size_ext(
        dev: usize,
        swapchain: u64,
        size: u32,
    ) -> i32 {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            return VK_SUCCESS;
        }
        let pfn = real_for(Some(dev), DispatchFn::SetSwapchainPresentTimingQueueSizeExt);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let real: SetSwapchainPresentTimingQueueSize = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swapchain, size) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn set_latency_sleep_mode_nv(
        dev: usize,
        swapchain: u64,
        info: *const std::ffi::c_void,
    ) -> i32 {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            return VK_SUCCESS;
        }
        let pfn = real_for(Some(dev), DispatchFn::SetLatencySleepModeNv);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let real: SetLatencySleepMode = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swapchain, info) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn set_latency_marker_nv(
        dev: usize,
        swapchain: u64,
        info: *const std::ffi::c_void,
    ) {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            return;
        }
        let pfn = real_for(Some(dev), DispatchFn::SetLatencyMarkerNv);
        if pfn == 0 {
            return;
        }
        let real: SetLatencyMarker = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swapchain, info) };
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_swapchain_timing_properties_ext(
        dev: usize,
        swapchain: u64,
        props: *mut VkSwapchainTimingPropertiesEXT,
        counter: *mut u64,
    ) -> i32 {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            if !props.is_null() {
                unsafe {
                    (*props).refresh_duration = 0;
                    (*props).refresh_interval = 0;
                }
            }
            if !counter.is_null() {
                unsafe { *counter = 1 };
            }
            return VK_SUCCESS;
        }
        let pfn = real_for(Some(dev), DispatchFn::GetSwapchainTimingPropertiesExt);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let real: GetSwapchainTimingProperties = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swapchain, props, counter) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_swapchain_time_domain_properties_ext(
        dev: usize,
        swapchain: u64,
        props: *mut VkSwapchainTimeDomainPropertiesEXT,
        counter: *mut u64,
    ) -> i32 {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            if !props.is_null() {
                unsafe { (*props).time_domain_count = 0 };
            }
            if !counter.is_null() {
                unsafe { *counter = 1 };
            }
            return VK_SUCCESS;
        }
        let pfn = real_for(Some(dev), DispatchFn::GetSwapchainTimeDomainPropertiesExt);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let real: GetSwapchainTimeDomainProperties = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swapchain, props, counter) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_past_presentation_timing_ext(
        dev: usize,
        info: *const VkPastPresentationTimingInfoEXT,
        props: *mut VkPastPresentationTimingPropertiesEXT,
    ) -> i32 {
        if !info.is_null() {
            let sc = unsafe { (*info).swapchain };
            if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(sc)).unwrap_or(false) {
                if !props.is_null() {
                    unsafe {
                        (*props).timing_properties_counter = 1;
                        (*props).time_domains_counter = 1;
                        (*props).presentation_timing_count = 0;
                    }
                }
                return VK_SUCCESS;
            }
        }
        let pfn = real_for(Some(dev), DispatchFn::GetPastPresentationTimingExt);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let real: GetPastPresentationTiming = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, info, props) }
    }
}

unsafe fn get_calibrated_timestamps_common(
    dev: usize,
    timestamp_count: u32,
    infos: *const VkCalibratedTimestampInfoKHR,
    timestamps: *mut u64,
    max_deviation: *mut u64,
    which: DispatchFn,
) -> i32 {
    if !infos.is_null() && timestamp_count > 0 {
        let mut has_virtual = false;
        for i in 0..timestamp_count as usize {
            let p_next = unsafe { (*infos.add(i)).p_next };
            if let Some(sc) = unsafe { calibrated_timestamp_swapchain(p_next) }
                && std::panic::catch_unwind(|| virtual_swapchain::is_virtual(sc)).unwrap_or(false)
            {
                has_virtual = true;
                break;
            }
        }
        if has_virtual {
            if !timestamps.is_null() {
                for i in 0..timestamp_count as usize {
                    unsafe { *timestamps.add(i) = 0 };
                }
            }
            if !max_deviation.is_null() {
                unsafe { *max_deviation = 1 };
            }
            return VK_SUCCESS;
        }
    }
    let pfn = real_for(Some(dev), which);
    if pfn == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    let real: GetCalibratedTimestamps = unsafe { std::mem::transmute(pfn) };
    unsafe { real(dev, timestamp_count, infos, timestamps, max_deviation) }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_calibrated_timestamps_khr(
        dev: usize,
        timestamp_count: u32,
        infos: *const VkCalibratedTimestampInfoKHR,
        timestamps: *mut u64,
        max_deviation: *mut u64,
    ) -> i32 {
        unsafe {
            get_calibrated_timestamps_common(
                dev,
                timestamp_count,
                infos,
                timestamps,
                max_deviation,
                DispatchFn::GetCalibratedTimestampsKhr,
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_calibrated_timestamps_ext(
        dev: usize,
        timestamp_count: u32,
        infos: *const VkCalibratedTimestampInfoKHR,
        timestamps: *mut u64,
        max_deviation: *mut u64,
    ) -> i32 {
        unsafe {
            get_calibrated_timestamps_common(
                dev,
                timestamp_count,
                infos,
                timestamps,
                max_deviation,
                DispatchFn::GetCalibratedTimestampsExt,
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn set_hdr_metadata_ext(
        dev: usize,
        swapchain_count: u32,
        swapchains: *const u64,
        metadata: *const VkHdrMetadataEXT,
    ) {
        if swapchain_count == 0 || swapchains.is_null() {
            return;
        }
        let count = swapchain_count as usize;
        let filtered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let w = crate::sys::lock(&STATE.world);
            let mut saw_virtual = false;
            let mut real_scs: Option<Vec<u64>> = None;
            let mut real_meta: Option<Vec<VkHdrMetadataEXT>> = None;
            for i in 0..count {
                let sc = unsafe { *swapchains.add(i) };
                let is_virtual = sc != 0 && w.virtual_swaps.contains_key(&sc);
                if is_virtual {
                    if !saw_virtual {
                        saw_virtual = true;
                        if i > 0 && !metadata.is_null() {
                            let mut scs = Vec::with_capacity(count - 1);
                            let mut meta = Vec::with_capacity(count - 1);
                            for j in 0..i {
                                scs.push(unsafe { *swapchains.add(j) });
                                meta.push(unsafe { *metadata.add(j) });
                            }
                            real_scs = Some(scs);
                            real_meta = Some(meta);
                        }
                    }
                } else if saw_virtual && !metadata.is_null() {
                    real_scs
                        .get_or_insert_with(|| Vec::with_capacity(count - i))
                        .push(sc);
                    real_meta
                        .get_or_insert_with(|| Vec::with_capacity(count - i))
                        .push(unsafe { *metadata.add(i) });
                }
            }
            (saw_virtual, real_scs, real_meta)
        }));
        let Ok((saw_virtual, real_scs, real_meta)) = filtered else {
            return;
        };
        let pfn = real_for(Some(dev), DispatchFn::SetHdrMetadataExt);
        if pfn == 0 {
            return;
        }
        let real: SetHdrMetadata = unsafe { std::mem::transmute(pfn) };
        if !saw_virtual {
            unsafe { real(dev, swapchain_count, swapchains, metadata) };
            return;
        }
        if let (Some(scs), Some(meta)) = (real_scs, real_meta)
            && !scs.is_empty()
        {
            unsafe { real(dev, scs.len() as u32, scs.as_ptr(), meta.as_ptr()) };
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn latency_sleep_nv(
        dev: usize,
        swapchain: u64,
        info: *mut VkLatencySleepInfoNV,
    ) -> i32 {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            if !info.is_null() {
                let sleep_info = unsafe { *info };
                if sleep_info.signal_semaphore != 0 {
                    let signal_fn = std::panic::catch_unwind(|| {
                        crate::sys::lock(&STATE.world)
                            .devices
                            .get(&dev)
                            .and_then(|d| d.funcs.as_ref())
                            .and_then(|fx| fx.signal_semaphore)
                    })
                    .ok()
                    .flatten();
                    if let Some(signal_sem) = signal_fn {
                        let sig = VkSemaphoreSignalInfo {
                            s_type: VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
                            p_next: std::ptr::null(),
                            semaphore: sleep_info.signal_semaphore,
                            value: sleep_info.value,
                        };
                        return unsafe { signal_sem(dev, &sig) };
                    }
                }
            }
            return VK_SUCCESS;
        }
        let pfn = real_for(Some(dev), DispatchFn::LatencySleepNv);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let real: LatencySleep = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swapchain, info) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_latency_timings_nv(
        dev: usize,
        swapchain: u64,
        info: *mut VkGetLatencyMarkerInfoNV,
    ) {
        if std::panic::catch_unwind(|| virtual_swapchain::is_virtual(swapchain)).unwrap_or(false) {
            if !info.is_null() {
                unsafe { (*info).timing_count = 0 };
            }
            return;
        }
        let pfn = real_for(Some(dev), DispatchFn::GetLatencyTimingsNv);
        if pfn == 0 {
            return;
        }
        let real: GetLatencyTimings = unsafe { std::mem::transmute(pfn) };
        unsafe { real(dev, swapchain, info) };
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_present(queue: usize, info: *const PresentInfo) -> i32 {
        let dev = device_for_queue(queue);
        let pfn = real_for(dev, DispatchFn::Present);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.present.detour_for(pfn) {
            return presenting(&|q, i| unsafe { detour.call(q, i) }, queue, info);
        }
        let real: QueuePresent = unsafe { std::mem::transmute(pfn) };
        presenting(&|q, i| unsafe { real(q, i) }, queue, info)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_present_export(queue: usize, info: *const PresentInfo) -> i32 {
        let Some(detour) = HOOKS.detours.present.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        presenting(&|q, i| unsafe { detour.call(q, i) }, queue, info)
    }
}

use peerparty_vk_proto::swapchain_lifecycle::{
    PresentBatchBackend, PresentBatchItem, PresentVirtualOutcome, drive_present_batch,
};
use peerparty_vk_proto::vk_swapchain::sanitize_old_swapchain_handle;

/// The overlay drawn into the image, then the image copied for the session's window (or,
/// for a virtual swapchain, released directly to `VK_QUEUE_FAMILY_EXTERNAL` with the shared
/// timeline fence signalled and real WSI present skipped).
pub(super) fn presenting(
    real: &dyn Fn(usize, *const PresentInfo) -> i32,
    queue: usize,
    info: *const PresentInfo,
) -> i32 {
    if info.is_null() {
        return real(queue, info);
    }
    note_present();
    super::super::presented();
    let i = unsafe { &*info };

    if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire)
        && i.swap_count > 0
        && !i.swaps.is_null()
        && !i.indices.is_null()
    {
        let count = i.swap_count as usize;
        let mut virtual_items: Vec<PresentBatchItem> = Vec::new();
        let mut real_indices: Vec<usize> = Vec::new();
        {
            let w = crate::sys::lock(&STATE.world);
            for idx in 0..count {
                let sc = unsafe { *i.swaps.add(idx) };
                let img_idx = unsafe { *i.indices.add(idx) } as usize;
                if w.virtual_swaps.contains_key(&sc) {
                    virtual_items.push(PresentBatchItem {
                        batch_index: idx,
                        swapchain: sc,
                        image_index: img_idx,
                    });
                } else {
                    real_indices.push(idx);
                }
            }
        }
        if !virtual_items.is_empty() {
            struct WinPresentBatchBackend<'a> {
                real: &'a dyn Fn(usize, *const PresentInfo) -> i32,
                queue: usize,
                info: &'a PresentInfo,
                real_indices: &'a [usize],
            }

            impl PresentBatchBackend for WinPresentBatchBackend<'_> {
                fn present_virtual(
                    &mut self,
                    item: PresentBatchItem,
                    wait_count: u32,
                    wait_semaphores: *const u64,
                    need_signal_sem: bool,
                ) -> PresentVirtualOutcome {
                    let present_fence = unsafe {
                        extract_present_fence(
                            self.info.next as *const std::ffi::c_void,
                            item.batch_index,
                        )
                    };
                    if !virtual_swapchain::check_presentable(item.swapchain, item.image_index) {
                        let consumed_waits = virtual_swapchain::signal_refused_present_sync(
                            self.queue,
                            !need_signal_sem,
                            wait_count,
                            wait_semaphores,
                            present_fence,
                        );
                        return PresentVirtualOutcome {
                            result: VK_ERROR_OUT_OF_DATE_KHR,
                            consumed_waits,
                            next_semaphore: None,
                        };
                    }
                    let slot_u32 = item.image_index as u32;
                    let single_info = PresentInfo {
                        s_type: self.info.s_type,
                        next: 0,
                        wait_count,
                        waits: wait_semaphores,
                        swap_count: 1,
                        swaps: &item.swapchain,
                        indices: &slot_u32,
                        results: std::ptr::null_mut(),
                    };
                    let drew = std::panic::catch_unwind(|| draw(self.queue, &single_info))
                        .ok()
                        .flatten();
                    if drew.is_some() {
                        super::super::drew("Vulkan");
                    }
                    let (cur_wait_count, cur_waits) = match drew.as_ref() {
                        Some(sem) => (1u32, sem as *const u64),
                        None => (wait_count, wait_semaphores),
                    };
                    let outcome = std::panic::catch_unwind(|| {
                        virtual_swapchain::present_slot(
                            self.queue,
                            item.swapchain,
                            item.image_index,
                            cur_wait_count,
                            cur_waits,
                            need_signal_sem,
                            present_fence,
                        )
                    })
                    .unwrap_or(PresentVirtualOutcome {
                        result: VK_ERROR_OUT_OF_DATE_KHR,
                        consumed_waits: false,
                        next_semaphore: None,
                    });
                    if outcome.consumed_waits {
                        outcome
                    } else if drew.is_some() {
                        // Overlay already consumed the wait semaphores and signalled `drew`.
                        // If this is the last item, consume `drew` and signal `present_fence`;
                        // otherwise signal `present_fence` and carry `drew` forward.
                        if !need_signal_sem {
                            let _ = virtual_swapchain::signal_refused_present_sync(
                                self.queue,
                                true,
                                cur_wait_count,
                                cur_waits,
                                present_fence,
                            );
                            PresentVirtualOutcome {
                                result: outcome.result,
                                consumed_waits: true,
                                next_semaphore: None,
                            }
                        } else {
                            let _ = virtual_swapchain::signal_refused_present_sync(
                                self.queue,
                                false,
                                0,
                                std::ptr::null(),
                                present_fence,
                            );
                            PresentVirtualOutcome {
                                result: outcome.result,
                                consumed_waits: true,
                                next_semaphore: drew,
                            }
                        }
                    } else {
                        let consumed_waits = virtual_swapchain::signal_refused_present_sync(
                            self.queue,
                            !need_signal_sem,
                            wait_count,
                            wait_semaphores,
                            present_fence,
                        );
                        PresentVirtualOutcome {
                            result: outcome.result,
                            consumed_waits,
                            next_semaphore: None,
                        }
                    }
                }

                fn present_real(
                    &mut self,
                    swapchains: &[u64],
                    image_indices: &[u32],
                    results_out: *mut i32,
                    wait_count: u32,
                    wait_semaphores: *const u64,
                ) -> i32 {
                    let p_next_slice = unsafe {
                        PresentPNextSlice::new(
                            self.info.next as *const std::ffi::c_void,
                            self.real_indices,
                        )
                    };
                    let filtered = PresentInfo {
                        s_type: self.info.s_type,
                        next: p_next_slice.as_ptr() as usize,
                        wait_count,
                        waits: wait_semaphores,
                        swap_count: swapchains.len() as u32,
                        swaps: swapchains.as_ptr(),
                        indices: image_indices.as_ptr(),
                        results: results_out,
                    };
                    virtual_swapchain::with_queue_submit_lock(self.queue, || {
                        (self.real)(self.queue, &filtered)
                    })
                }
            }

            let mut backend = WinPresentBatchBackend {
                real,
                queue,
                info: i,
                real_indices: &real_indices,
            };
            let overall_res = unsafe {
                drive_present_batch(
                    &virtual_items,
                    &real_indices,
                    i.swaps,
                    i.indices,
                    i.results,
                    i.wait_count,
                    i.waits,
                    &mut backend,
                )
            };
            super::super::capture::pace();
            return overall_res;
        }
    }

    let drew = std::panic::catch_unwind(|| draw(queue, i)).ok().flatten();
    if drew.is_some() {
        super::super::drew("Vulkan");
    }
    let copied = std::panic::catch_unwind(|| vkcapture::capture(queue, i, drew))
        .ok()
        .flatten();
    let call_real = |p: *const PresentInfo| {
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire)
            && !virtual_swapchain::in_internal_submit()
        {
            virtual_swapchain::with_queue_submit_lock(queue, || real(queue, p))
        } else {
            real(queue, p)
        }
    };
    let r = match copied.or(drew) {
        Some(sem) => {
            let changed = PresentInfo {
                s_type: i.s_type,
                next: i.next,
                wait_count: 1,
                waits: &sem,
                swap_count: i.swap_count,
                swaps: i.swaps,
                indices: i.indices,
                results: i.results,
            };
            call_real(&changed)
        }
        None => call_real(info),
    };
    super::super::capture::pace();
    r
}
