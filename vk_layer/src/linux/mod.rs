//! Linux Vulkan implicit capture layer state, dispatch, and hooks.

mod dispatch;
mod lifecycle;
mod swapchain;

#[cfg(test)]
mod virtual_hook_tests;

pub use dispatch::{
    peerparty_vkGetDeviceProcAddr, peerparty_vkGetInstanceProcAddr,
    peerparty_vkNegotiateLoaderLayerInterfaceVersion,
};

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use peerparty_vk_proto::vk_dispatch::{
    FAST_QUEUE_SLOTS, FastQueueFns, FastQueueSlot, FastQueueSubmitTable, QueueLock,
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
    capture_failed: bool,
    force_linear: bool,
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

static FAST_QUEUE_TABLE: FastQueueSubmitTable<FAST_QUEUE_SLOTS> = FastQueueSubmitTable::new();

#[inline]
fn fast_queue_slot(queue: usize) -> Option<&'static FastQueueSlot> {
    FAST_QUEUE_TABLE.fast_slot(queue)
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
}

impl DeviceState {
    #[inline]
    fn device(&self) -> vk::VkDevice {
        self.device_handle as vk::VkDevice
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

// Raw Vulkan handles inside `SwapchainCapture` (`VkCommandBuffer`) are only accessed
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
        unsafe { *(handle as *const usize) }
    }
}

#[inline]
fn as_void_fn(ptr: *const ()) -> vk::PfnVkVoidFunction {
    Some(unsafe { std::mem::transmute::<*const (), unsafe extern "C" fn()>(ptr) })
}

unsafe fn load_instance_proc<T>(
    gipa: vk::PfnVkGetInstanceProcAddr,
    instance: vk::VkInstance,
    name: &CStr,
) -> Option<T> {
    let f = unsafe { gipa(instance, name.as_ptr()) }?;
    Some(unsafe { std::mem::transmute_copy(&f) })
}

unsafe fn load_device_proc<T>(
    gdpa: vk::PfnVkGetDeviceProcAddr,
    device: vk::VkDevice,
    name: &CStr,
) -> Option<T> {
    let f = unsafe { gdpa(device, name.as_ptr()) }?;
    Some(unsafe { std::mem::transmute_copy(&f) })
}

unsafe fn load_capture_funcs(
    gdpa: vk::PfnVkGetDeviceProcAddr,
    device: vk::VkDevice,
) -> Option<CaptureFuncs> {
    unsafe {
        Some(CaptureFuncs {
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
            allocate_command_buffers: load_device_proc(gdpa, device, c"vkAllocateCommandBuffers")?,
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
