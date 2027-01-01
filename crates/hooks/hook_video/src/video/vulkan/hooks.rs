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

use super::*;

#[path = "hooks_device.rs"]
mod device;
#[path = "hooks_ext.rs"]
mod ext;
#[path = "hooks_present.rs"]
mod present;
#[path = "hooks_swapchain.rs"]
mod swapchain;

pub(super) use device::{
    create_device, get_queue, get_queue2, note_queue, queue_wait_lock, remove_queue_wait_locks,
};
use device::{create_device_export, get_queue_export, get_queue2_export};
#[cfg(test)]
pub(super) use device::{default_queue_family_from_create_info, register_queue_wait_lock};
use ext::*;
#[cfg(test)]
pub(super) use present::queue_present;
use present::*;
pub use swapchain::presented_recently;
#[cfg(test)]
pub(super) use swapchain::{
    acquire_next_image, acquire_next_image2, create_swapchain, creating_swapchain, destroy_device,
    destroy_swapchain, forget_device, forget_swapchain, get_swapchain_images, queue_submit,
    queue_submit2, queue_submit2_khr,
};
#[cfg(not(test))]
use swapchain::{
    acquire_next_image, acquire_next_image2, create_swapchain, destroy_device, destroy_swapchain,
    get_swapchain_images, queue_submit, queue_submit2, queue_submit2_khr,
};
use swapchain::{
    acquire_next_image_export, acquire_next_image2_export, create_swapchain_export,
    destroy_device_export, destroy_swapchain_export, get_swapchain_images_export, note_present,
    queue_submit_export, queue_submit2_export,
};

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

/// Enables a prepared `retour::GenericDetour<T>` stored behind a type-erased pointer.
///
/// # Safety
/// `hook` must point to a live, initialized `retour::GenericDetour<T>` for the same `T`.
unsafe fn enable_export<T: retour::Function>(hook: *const ()) -> retour::Result<()> {
    // SAFETY: Caller guarantees `hook` points to a valid `retour::GenericDetour<T>`.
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
    // SAFETY: `addr` is a resolved Vulkan loader export matching signature `T`.
    let target: T = unsafe { T::from_ptr(addr as *const ()) };
    // SAFETY: `target` and `detour` share the exact FFI signature `T`.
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
    // SAFETY: `addr` is a resolved Vulkan loader export matching signature `T`.
    let target: T = unsafe { T::from_ptr(addr as *const ()) };
    // SAFETY: `target` and `detour` share the exact FFI signature `T`.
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
    // SAFETY: Enabling the detour while other threads are frozen at `addr`.
    match crate::sys::hook::try_frozen(addr, || unsafe { detour.enable() }) {
        Ok(Ok(())) => {
            crate::sys::lock(&HOOKS.patched).push(addr);
            1
        }
        Ok(Err(_)) | Err(_) => {
            slot.patched_addr.store(0, Ordering::Release);
            0
        }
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
            let Ok(_guard) = crate::sys::hook::try_freeze(&addrs) else {
                for p in &pending {
                    p.patched_addr.store(0, Ordering::Release);
                }
                log!("present: timed out freezing threads to patch Vulkan exports");
                return 0;
            };
            for p in &pending {
                // SAFETY: `p.hook` is a live prepared `GenericDetour<T>` and threads are frozen.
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
    // SAFETY: `name` is non-null and readable up to `max_bytes`.
    unsafe { crate::sys::ffi::bounded_cstr(name, max_bytes) }
        .and_then(|c| c.to_str().ok())
        .unwrap_or("")
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_device_proc(dev: usize, name: *const c_char) -> Pfn {
        let Some(detour) = HOOKS.detours.get_device_proc.get() else {
            return 0;
        };
        // SAFETY: Calling the saved `vkGetDeviceProcAddr` export detour trampoline.
        let real = unsafe { detour.call(dev, name) };
        std::panic::catch_unwind(|| ours(name_of(name), real, Some(dev))).ok().flatten().unwrap_or(real)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_instance_proc(inst: usize, name: *const c_char) -> Pfn {
        let Some(detour) = HOOKS.detours.get_instance_proc.get() else {
            return 0;
        };
        // SAFETY: Calling the saved `vkGetInstanceProcAddr` export detour trampoline.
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
            // SAFETY: Calling the saved `vkCreateWin32SurfaceKHR` export detour trampoline.
            unsafe { detour.call(inst, info, alloc, out) }
        } else {
            // SAFETY: `pfn` was captured from Vulkan for `vkCreateWin32SurfaceKHR`.
            let real: CreateSurface = unsafe { std::mem::transmute(pfn) };
            // SAFETY: Forwarding original Vulkan arguments unchanged.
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
        // SAFETY: Calling the saved `vkCreateWin32SurfaceKHR` export detour trampoline.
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
            // SAFETY: Calling the saved `vkGetPhysicalDeviceMemoryProperties2` export detour trampoline.
            unsafe { detour.call(phys, props) };
        } else {
            // SAFETY: `pfn` was captured from Vulkan for `vkGetPhysicalDeviceMemoryProperties2`.
            let real: GetMemProps2 = unsafe { std::mem::transmute(pfn) };
            // SAFETY: Forwarding original Vulkan arguments unchanged.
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
            // SAFETY: Calling the saved `vkGetPhysicalDeviceMemoryProperties2` export detour trampoline.
            unsafe { detour.call(phys, props) };
        } else {
            // SAFETY: `pfn` was captured from Vulkan for `vkGetPhysicalDeviceMemoryProperties2KHR`.
            let real: GetMemProps2 = unsafe { std::mem::transmute(pfn) };
            // SAFETY: Forwarding original Vulkan arguments unchanged.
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
        // SAFETY: Calling the saved `vkGetPhysicalDeviceMemoryProperties2` export detour trampoline.
        unsafe { detour.call(phys, props) };
        let _ = std::panic::catch_unwind(|| super::super::vram::clamp_vulkan_budget(props));
    }
}

pub(super) fn note_surface(r: i32, info: *const SurfaceInfo, out: *mut u64) {
    if r != 0 || info.is_null() || out.is_null() {
        return;
    }
    // SAFETY: Caller checked `info` and `out` are non-null and creation succeeded.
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
            );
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
