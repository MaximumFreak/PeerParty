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
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, MutexGuard, OnceLock};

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

const FAST_QUEUE_SLOTS: usize = 8;

/// Cache-line-aligned lock-free fast-path slot for a live `VkQueue`.
///
/// Eliminates both `RwLock`s (`DEVICES` and `queue_submit_locks`), both `HashMap`
/// lookups, and both `Arc` clones from `vkQueueSubmit`, `vkQueueSubmit2`, and
/// `vkQueueSubmit2KHR` on the hot path.
#[repr(align(64))]
struct FastQueueSlot {
    /// `0` means empty; any non-zero value is a live `VkQueue` handle (`queue as usize`).
    queue: AtomicUsize,
    /// Owning device dispatch key, used for `vkDestroyDevice` cleanup and
    /// `has_virtual_swapchain` / `with_all_queues_locked` synchronization.
    device_key: AtomicUsize,
    /// Mirrors `DeviceState::has_virtual_swapchain` for the owning device.
    has_virtual_swapchain: AtomicBool,
    /// Cached downstream `vkQueueSubmit` function pointer (`null` = `None`).
    queue_submit: AtomicPtr<()>,
    /// Cached downstream `vkQueueSubmit2` function pointer (`null` = `None`).
    queue_submit2: AtomicPtr<()>,
    /// Cached downstream `vkQueueSubmit2KHR` function pointer (`null` = `None`).
    queue_submit2_khr: AtomicPtr<()>,
    /// Per-queue mutex serializing submissions while a virtual swapchain is active.
    lock: Mutex<()>,
}

impl FastQueueSlot {
    const fn empty() -> Self {
        Self {
            queue: AtomicUsize::new(0),
            device_key: AtomicUsize::new(0),
            has_virtual_swapchain: AtomicBool::new(false),
            queue_submit: AtomicPtr::new(ptr::null_mut()),
            queue_submit2: AtomicPtr::new(ptr::null_mut()),
            queue_submit2_khr: AtomicPtr::new(ptr::null_mut()),
            lock: Mutex::new(()),
        }
    }
}

static FAST_QUEUE_TABLE: [FastQueueSlot; FAST_QUEUE_SLOTS] =
    [const { FastQueueSlot::empty() }; FAST_QUEUE_SLOTS];

/// Serializes cold-path mutations to `FAST_QUEUE_TABLE` (registration, virtual
/// swapchain flag updates, and `vkDestroyDevice` cleanup). Lock order is strictly
/// `FAST_QUEUE_TABLE_LOCK` -> `DeviceState::queue_submit_locks` -> per-queue mutexes.
static FAST_QUEUE_TABLE_LOCK: Mutex<()> = Mutex::new(());

#[inline]
fn fast_queue_slot(queue: usize) -> Option<&'static FastQueueSlot> {
    if queue == 0 {
        return None;
    }
    FAST_QUEUE_TABLE
        .iter()
        .find(|slot| slot.queue.load(Ordering::Acquire) == queue)
}

#[cfg(test)]
fn is_in_fast_queue_table(queue: usize) -> bool {
    fast_queue_slot(queue).is_some()
}

fn set_fast_queues_virtual_swapchain(device_key: usize, active: bool) {
    let _guard = FAST_QUEUE_TABLE_LOCK.lock();
    for slot in &FAST_QUEUE_TABLE {
        if slot.queue.load(Ordering::Relaxed) != 0
            && slot.device_key.load(Ordering::Relaxed) == device_key
        {
            slot.has_virtual_swapchain.store(active, Ordering::Release);
        }
    }
}

fn clear_fast_queues_for_device(device_key: usize) {
    let _guard = FAST_QUEUE_TABLE_LOCK.lock();
    for slot in &FAST_QUEUE_TABLE {
        if slot.queue.load(Ordering::Relaxed) != 0
            && slot.device_key.load(Ordering::Relaxed) == device_key
        {
            slot.queue.store(0, Ordering::Release);
            slot.device_key.store(0, Ordering::Relaxed);
            slot.has_virtual_swapchain.store(false, Ordering::Relaxed);
            slot.queue_submit.store(ptr::null_mut(), Ordering::Relaxed);
            slot.queue_submit2.store(ptr::null_mut(), Ordering::Relaxed);
            slot.queue_submit2_khr
                .store(ptr::null_mut(), Ordering::Relaxed);
        }
    }
}

enum QueueLock {
    Fast(&'static Mutex<()>),
    Overflow(Arc<Mutex<()>>),
}

impl QueueLock {
    #[inline]
    fn lock(&self) -> MutexGuard<'_, ()> {
        match self {
            Self::Fast(m) => m.lock(),
            Self::Overflow(m) => m.lock(),
        }
    }

    #[cfg(test)]
    fn ptr_eq(&self, other: &Self) -> bool {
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
    queue_submit_locks: RwLock<HashMap<usize, Arc<Mutex<()>>>>,
    inner: Mutex<DeviceInner>,
    pacer: Mutex<FramePacer>,
}

impl DeviceState {
    #[inline]
    fn device(&self) -> vk::VkDevice {
        self.device_handle as vk::VkDevice
    }

    fn set_has_virtual_swapchain(&self, active: bool) {
        self.has_virtual_swapchain.store(active, Ordering::Release);
        set_fast_queues_virtual_swapchain(self.dispatch_key, active);
    }

    fn register_queue_lock(&self, key: usize) -> QueueLock {
        let _table_guard = FAST_QUEUE_TABLE_LOCK.lock();
        if key != 0 {
            for slot in &FAST_QUEUE_TABLE {
                if slot.queue.load(Ordering::Relaxed) == key {
                    return QueueLock::Fast(&slot.lock);
                }
            }
        }
        let mut overflow = self.queue_submit_locks.write();
        if let Some(lock) = overflow.get(&key) {
            return QueueLock::Overflow(Arc::clone(lock));
        }
        if key != 0 {
            for slot in &FAST_QUEUE_TABLE {
                if slot.queue.load(Ordering::Relaxed) == 0 {
                    slot.device_key.store(self.dispatch_key, Ordering::Relaxed);
                    slot.has_virtual_swapchain.store(
                        self.has_virtual_swapchain.load(Ordering::Acquire),
                        Ordering::Relaxed,
                    );
                    slot.queue_submit.store(
                        self.queue_submit
                            .map_or(ptr::null_mut(), |f| f as *const () as *mut ()),
                        Ordering::Relaxed,
                    );
                    slot.queue_submit2.store(
                        self.queue_submit2
                            .map_or(ptr::null_mut(), |f| f as *const () as *mut ()),
                        Ordering::Relaxed,
                    );
                    slot.queue_submit2_khr.store(
                        self.queue_submit2_khr
                            .map_or(ptr::null_mut(), |f| f as *const () as *mut ()),
                        Ordering::Relaxed,
                    );
                    slot.queue.store(key, Ordering::Release);
                    return QueueLock::Fast(&slot.lock);
                }
            }
        }
        let lock = Arc::new(Mutex::new(()));
        overflow.insert(key, Arc::clone(&lock));
        QueueLock::Overflow(lock)
    }

    fn ensure_queue_lock(&self, queue: vk::VkQueue) {
        let key = queue as usize;
        if fast_queue_slot(key).is_some() {
            return;
        }
        if self.queue_submit_locks.read().contains_key(&key) {
            return;
        }
        let _ = self.register_queue_lock(key);
    }

    fn queue_lock(&self, queue: vk::VkQueue) -> QueueLock {
        let key = queue as usize;
        if let Some(slot) = fast_queue_slot(key) {
            return QueueLock::Fast(&slot.lock);
        }
        if let Some(lock) = self.queue_submit_locks.read().get(&key) {
            return QueueLock::Overflow(Arc::clone(lock));
        }
        self.register_queue_lock(key)
    }

    fn with_all_queues_locked<R>(&self, f: impl FnOnce() -> R) -> R {
        let mut fast_locks: [Option<&'static Mutex<()>>; FAST_QUEUE_SLOTS] =
            [None; FAST_QUEUE_SLOTS];
        let mut fast_len = 0usize;
        let map = {
            let _table_guard = FAST_QUEUE_TABLE_LOCK.lock();
            for slot in &FAST_QUEUE_TABLE {
                if slot.queue.load(Ordering::Relaxed) != 0
                    && slot.device_key.load(Ordering::Relaxed) == self.dispatch_key
                {
                    fast_locks[fast_len] = Some(&slot.lock);
                    fast_len += 1;
                }
            }
            self.queue_submit_locks.write()
        };
        let mut fast_guards: Vec<MutexGuard<'_, ()>> = Vec::with_capacity(fast_len);
        for lock in fast_locks.into_iter().take(fast_len).flatten() {
            fast_guards.push(lock.lock());
        }
        let mut entries: Vec<(usize, &Arc<Mutex<()>>)> = map.iter().map(|(&k, v)| (k, v)).collect();
        entries.sort_unstable_by_key(|&(k, _)| k);
        let _overflow_guards: Vec<MutexGuard<'_, ()>> =
            entries.into_iter().map(|(_, m)| m.lock()).collect();
        let _ = &fast_guards;
        f()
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
