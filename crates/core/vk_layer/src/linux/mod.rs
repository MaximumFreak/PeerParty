//! Linux Vulkan implicit capture layer state, dispatch, and hooks.

mod dispatch;
pub(crate) mod drm_modifiers;
mod fast_device;
mod lifecycle;
mod swapchain;

#[cfg(test)]
mod virtual_hook_tests;

pub use dispatch::{
    peerparty_vkGetDeviceProcAddr, peerparty_vkGetInstanceProcAddr,
    peerparty_vkNegotiateLoaderLayerInterfaceVersion,
};

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use peerparty_vk_proto::vk_dispatch::{
    FAST_QUEUE_SLOTS, FastQueueFns, FastQueueSlot, FastQueueSubmitTable, QueueLock,
    load_device_proc, load_instance_proc,
};

use crate::capture::{CaptureFuncs, LocalModifierSupport, SwapchainCapture, SwapchainMeta};
use crate::ipc::DmabufClient;
use crate::pace::FramePacer;
use crate::sync::{Mutex, RwLock};
use crate::virtual_swapchain::VirtualSwapchain;
use crate::vk;

struct InstanceData {
    next_gipa: vk::PfnVkGetInstanceProcAddr,
    destroy_instance: Option<vk::PfnVkDestroyInstance>,
    destroy_surface: Option<vk::PfnVkDestroySurfaceKHR>,
    enumerate_device_ext: Option<vk::PfnVkEnumerateDeviceExtensionProperties>,
    get_phys_mem_props: Option<vk::PfnVkGetPhysicalDeviceMemoryProperties>,
    get_phys_mem_props2: Option<vk::PfnVkGetPhysicalDeviceMemoryProperties2>,
    get_phys_mem_props2_khr: Option<vk::PfnVkGetPhysicalDeviceMemoryProperties2>,
    get_phys_props2: Option<vk::PfnVkGetPhysicalDeviceProperties2>,
    get_phys_format_props2: Option<vk::PfnVkGetPhysicalDeviceFormatProperties2>,
    get_phys_image_format_props2: Option<vk::PfnVkGetPhysicalDeviceImageFormatProperties2>,
}

struct RealSwapchainEntry {
    meta: SwapchainMeta,
    capture: Option<SwapchainCapture>,
    /// Generation of a capture currently checked out or being initialized off-lock.
    in_flight_generation: Option<u32>,
    /// True while a thread is running `SwapchainCapture::prepare` outside `state.inner`.
    capture_in_flight: bool,
    /// Bitmask of `Release` slot indices received while `capture` was checked out.
    pending_release_mask: u8,
    /// Whether a `SurfaceReject { force_linear: true }` arrived while `capture` was checked out.
    pending_force_linear: bool,
    capture_failed: bool,
    capture_failures: u8,
    force_linear: bool,
}

impl RealSwapchainEntry {
    fn new(meta: SwapchainMeta, force_linear: bool) -> Self {
        Self {
            meta,
            capture: None,
            in_flight_generation: None,
            capture_in_flight: false,
            pending_release_mask: 0,
            pending_force_linear: false,
            capture_failed: false,
            capture_failures: 0,
            force_linear,
        }
    }

    fn record_pending_release(&mut self, slot: u8) {
        if slot < u8::BITS as u8 {
            self.pending_release_mask |= 1u8 << slot;
        }
    }

    fn apply_pending_events(&mut self, cap: &mut SwapchainCapture) {
        let mut mask = self.pending_release_mask;
        self.pending_release_mask = 0;
        while mask != 0 {
            let bit = mask.trailing_zeros();
            cap.on_release(bit as u8);
            mask &= mask - 1;
        }
        if self.pending_force_linear {
            self.pending_force_linear = false;
            cap.on_surface_reject(true);
        }
    }

    fn clear_checkout(&mut self) {
        self.capture_in_flight = false;
        self.in_flight_generation = None;
        self.pending_release_mask = 0;
        self.pending_force_linear = false;
    }
}

enum SwapchainEntry {
    Real(RealSwapchainEntry),
    Virtual(VirtualSwapchain),
}

struct DeviceInner {
    queue_families: HashMap<usize, u32>,
    default_queue: Option<(vk::VkQueue, u32)>,
    swapchains: HashMap<vk::VkSwapchainKHR, SwapchainEntry>,
    surface_force_linear: HashMap<vk::VkSurfaceKHR, bool>,
    client: Option<DmabufClient>,
    client_attempted: bool,
    next_generation: u32,
    next_virtual_handle: vk::VkSwapchainKHR,
}

const MAX_SURFACE_FORCE_LINEAR_ENTRIES: usize = 256;

pub(super) fn record_surface_force_linear(
    map: &mut HashMap<vk::VkSurfaceKHR, bool>,
    surface: vk::VkSurfaceKHR,
) {
    if surface == 0 {
        return;
    }
    if map.len() >= MAX_SURFACE_FORCE_LINEAR_ENTRIES && !map.contains_key(&surface) {
        map.clear();
    }
    map.insert(surface, true);
}

static FAST_QUEUE_TABLE: FastQueueSubmitTable<FAST_QUEUE_SLOTS> = FastQueueSubmitTable::new();

#[inline]
fn fast_queue_slot(queue: usize) -> Option<&'static FastQueueSlot> {
    FAST_QUEUE_TABLE.fast_slot(queue)
}

#[inline]
fn queue_family_cached(queue: vk::VkQueue) -> Option<u32> {
    fast_queue_slot(queue as usize).and_then(FastQueueSlot::queue_family)
}

#[inline]
fn queue_family_from_inner(inner: &DeviceInner, queue: vk::VkQueue) -> u32 {
    inner
        .queue_families
        .get(&(queue as usize))
        .copied()
        .unwrap_or(0)
}

#[cfg(test)]
fn is_in_fast_queue_table(queue: usize) -> bool {
    FAST_QUEUE_TABLE.is_in_fast_table(queue)
}

fn clear_fast_queues_for_device(device_key: usize) {
    FAST_QUEUE_TABLE.clear_owner(device_key);
}

struct DeviceState {
    device_handle: usize,
    dispatch_key: usize,
    next_gdpa: vk::PfnVkGetDeviceProcAddr,
    destroy_device: Option<vk::PfnVkDestroyDevice>,
    get_device_queue: Option<vk::PfnVkGetDeviceQueue>,
    get_device_queue2: Option<vk::PfnVkGetDeviceQueue2>,
    create_swapchain: Option<vk::PfnVkCreateSwapchainKHR>,
    destroy_swapchain: Option<vk::PfnVkDestroySwapchainKHR>,
    get_swapchain_images: Option<vk::PfnVkGetSwapchainImagesKHR>,
    acquire_next_image: Option<vk::PfnVkAcquireNextImageKHR>,
    acquire_next_image2: Option<vk::PfnVkAcquireNextImage2KHR>,
    release_swapchain_images_ext: Option<vk::PfnVkReleaseSwapchainImagesEXT>,
    release_swapchain_images_khr: Option<vk::PfnVkReleaseSwapchainImagesEXT>,
    wait_for_present_khr: Option<vk::PfnVkWaitForPresentKHR>,
    wait_for_present2_khr: Option<vk::PfnVkWaitForPresent2KHR>,
    set_swapchain_present_timing_queue_size_ext:
        Option<vk::PfnVkSetSwapchainPresentTimingQueueSizeEXT>,
    get_swapchain_timing_properties_ext: Option<vk::PfnVkGetSwapchainTimingPropertiesEXT>,
    get_swapchain_time_domain_properties_ext: Option<vk::PfnVkGetSwapchainTimeDomainPropertiesEXT>,
    get_past_presentation_timing_ext: Option<vk::PfnVkGetPastPresentationTimingEXT>,
    get_calibrated_timestamps_khr: Option<vk::PfnVkGetCalibratedTimestampsKHR>,
    get_calibrated_timestamps_ext: Option<vk::PfnVkGetCalibratedTimestampsKHR>,
    set_hdr_metadata_ext: Option<vk::PfnVkSetHdrMetadataEXT>,
    set_latency_sleep_mode_nv: Option<vk::PfnVkSetLatencySleepModeNV>,
    set_latency_marker_nv: Option<vk::PfnVkSetLatencyMarkerNV>,
    latency_sleep_nv: Option<vk::PfnVkLatencySleepNV>,
    get_latency_timings_nv: Option<vk::PfnVkGetLatencyTimingsNV>,
    signal_semaphore: Option<vk::PfnVkSignalSemaphore>,
    queue_present: Option<vk::PfnVkQueuePresentKHR>,
    queue_submit: Option<vk::PfnVkQueueSubmit>,
    queue_submit2: Option<vk::PfnVkQueueSubmit2>,
    queue_submit2_khr: Option<vk::PfnVkQueueSubmit2>,
    capture_funcs: Option<CaptureFuncs>,
    mem_props: vk::VkPhysicalDeviceMemoryProperties,
    local_mods: Option<LocalModifierSupport>,
    has_drm_modifier: bool,
    has_external_fence_fd: bool,
    capture_enabled: bool,
    virtual_swapchain_enabled: bool,
    has_virtual_swapchain: AtomicBool,
    client_connect_lock: Mutex<()>,
    inner: Mutex<DeviceInner>,
    pacer: Mutex<FramePacer>,
    pace_ring: OnceLock<Arc<crate::pace::PaceRing>>,
    pace_active: AtomicBool,
}

impl DeviceState {
    #[inline]
    fn device(&self) -> vk::VkDevice {
        self.device_handle as vk::VkDevice
    }

    #[inline]
    fn cache_pace_ring(&self, client: Option<&DmabufClient>) {
        if let Some(client) = client {
            if self.pace_ring.get().is_none()
                && let Some(ring) = client.pace_ring()
            {
                let _ = self.pace_ring.set(ring);
                self.pace_active.store(true, Ordering::Release);
            }
        } else {
            self.pace_active.store(false, Ordering::Release);
        }
    }

    fn fast_queue_fns(&self) -> FastQueueFns {
        FastQueueFns {
            submit: self.queue_submit.map_or(0, |f| f as *const () as usize),
            submit2: self.queue_submit2.map_or(0, |f| f as *const () as usize),
            submit2_khr: self
                .queue_submit2_khr
                .map_or(0, |f| f as *const () as usize),
        }
    }

    fn set_has_virtual_swapchain(&self, active: bool) {
        self.has_virtual_swapchain.store(active, Ordering::Release);
        FAST_QUEUE_TABLE.set_owner_active(self.dispatch_key, active);
        fast_device::FAST_DEVICE_TABLE.set_has_virtual_swapchain(self.dispatch_key, active);
    }

    fn ensure_queue_lock(&self, queue: vk::VkQueue) {
        FAST_QUEUE_TABLE.ensure(
            queue as usize,
            self.dispatch_key,
            self.has_virtual_swapchain.load(Ordering::Acquire),
            self.fast_queue_fns(),
        );
    }

    fn queue_lock(&self, queue: vk::VkQueue) -> QueueLock<'static> {
        FAST_QUEUE_TABLE.lock_for(
            queue as usize,
            self.dispatch_key,
            self.has_virtual_swapchain.load(Ordering::Acquire),
            self.fast_queue_fns(),
        )
    }

    fn with_all_queues_locked<R>(&self, f: impl FnOnce() -> R) -> R {
        FAST_QUEUE_TABLE.with_owner_locks(self.dispatch_key, f)
    }
}

// SAFETY: Raw Vulkan handles inside `SwapchainCapture` (`VkCommandBuffer`) are only accessed
// while holding `DeviceState::inner`.
unsafe impl Send for DeviceInner {}

static INSTANCES: OnceLock<Mutex<HashMap<usize, InstanceData>>> = OnceLock::new();
static DEVICES: OnceLock<RwLock<HashMap<usize, Arc<DeviceState>>>> = OnceLock::new();

fn instances() -> &'static Mutex<HashMap<usize, InstanceData>> {
    INSTANCES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn devices() -> &'static RwLock<HashMap<usize, Arc<DeviceState>>> {
    DEVICES.get_or_init(|| RwLock::new(HashMap::new()))
}

#[inline]
unsafe fn dispatch_key(handle: *mut c_void) -> usize {
    if handle.is_null() {
        0
    } else {
        // SAFETY: Non-null Vulkan dispatchable handles store the loader dispatch table pointer in their first word.
        unsafe { *(handle as *const usize) }
    }
}

#[inline]
fn as_void_fn(ptr: *const ()) -> vk::PfnVkVoidFunction {
    // SAFETY: Caller passes a valid `extern "C"` function pointer to be returned as `PFN_vkVoidFunction`.
    unsafe { peerparty_vk_proto::vk_dispatch::as_void_fn(ptr) }
}
