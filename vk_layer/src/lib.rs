//! Native Linux Vulkan implicit capture layer (`libpeerparty_vk_layer.so`) for
//! PeerParty's zero-copy DMA-BUF split-screen frame sharing.
//!
//! When `PEERPARTY_VK_LAYER=1` and `PEERPARTY_DMABUF_SOCK` are set, the layer intercepts
//! swapchain creation and presentation to copy each presented frame into a ring of
//! DMA-BUF-exported linear `VkImage`s and hand them to the Linux host compositor over a
//! Unix domain socket (`SCM_RIGHTS`). When inactive or on any error, every hook fails
//! open as a transparent pass-through and never panics across C FFI.

#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

pub(crate) mod ffi;
pub(crate) mod gl;
pub(crate) mod vk;

#[cfg(target_os = "linux")]
mod capture;
#[cfg(target_os = "linux")]
mod ipc;
#[cfg(target_os = "linux")]
mod pace;
#[cfg(target_os = "linux")]
mod virtual_swapchain;

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use peerparty_protocol::env;

/// Count of currently live Vulkan capture swapchains (virtual or real) in this process.
/// When > 0, the preloaded OpenGL capture hooks pass through to avoid double-capturing
/// GL-over-Vulkan translation layers (e.g. Mesa Zink) while still allowing GL capture if
/// Vulkan only probed and destroyed a temporary swapchain.
static VK_ACTIVE_SWAPCHAINS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static IN_INTERNAL_VK_ALLOC: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn inc_vk_capture_swapchains() {
    VK_ACTIVE_SWAPCHAINS.fetch_add(1, Ordering::AcqRel);
}

pub(crate) fn dec_vk_capture_swapchains(count: usize) {
    if count == 0 {
        return;
    }
    let _ = VK_ACTIVE_SWAPCHAINS.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
        Some(cur.saturating_sub(count))
    });
}

pub(crate) fn vk_capture_active() -> bool {
    VK_ACTIVE_SWAPCHAINS.load(Ordering::Acquire) > 0
}

pub(crate) fn in_internal_vk_alloc() -> bool {
    IN_INTERNAL_VK_ALLOC.with(Cell::get)
}

pub(crate) fn with_internal_vk_alloc<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            IN_INTERNAL_VK_ALLOC.with(|flag| flag.set(self.0));
        }
    }
    let prev = IN_INTERNAL_VK_ALLOC.with(|flag| flag.replace(true));
    let _reset = Reset(prev);
    f()
}

fn check_enabled(vk_layer: Option<&str>, dmabuf_sock: Option<&str>) -> bool {
    vk_layer.is_some_and(|v| v.trim() == "1") && dmabuf_sock.is_some_and(|s| !s.trim().is_empty())
}

/// Returns `true` when `PEERPARTY_VK_LAYER=1` and `PEERPARTY_DMABUF_SOCK` is non-empty.
pub fn is_layer_enabled() -> bool {
    let layer = std::env::var(env::VK_LAYER).ok();
    let sock = std::env::var(env::DMABUF_SOCK).ok();
    check_enabled(layer.as_deref(), sock.as_deref())
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, MutexGuard, OnceLock, RwLockReadGuard, RwLockWriteGuard};
    use std::time::{Duration, Instant};

    use crate::ffi::ffi_fn;

    use peerparty_protocol::dmabuf::{
        DRM_FORMAT_MOD_INVALID, MAX_PLANES, RAW_VK_FORMATS, vk_color_space_to_dxgi,
        vk_format_to_dxgi,
    };

    /// Non-poisoning mutex wrapper so a caught panic inside a Vulkan entry point
    /// cannot permanently poison layer state for the rest of the game session.
    pub(crate) struct Mutex<T>(std::sync::Mutex<T>);

    impl<T> Mutex<T> {
        pub(crate) const fn new(v: T) -> Self {
            Self(std::sync::Mutex::new(v))
        }

        pub(crate) fn lock(&self) -> MutexGuard<'_, T> {
            self.0.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    /// Non-poisoning reader-writer lock wrapper for read-heavy lookup maps so a caught
    /// panic inside a Vulkan entry point cannot permanently poison layer state.
    pub(crate) struct RwLock<T>(std::sync::RwLock<T>);

    impl<T> RwLock<T> {
        pub(crate) const fn new(v: T) -> Self {
            Self(std::sync::RwLock::new(v))
        }

        pub(crate) fn read(&self) -> RwLockReadGuard<'_, T> {
            self.0.read().unwrap_or_else(|e| e.into_inner())
        }

        pub(crate) fn write(&self) -> RwLockWriteGuard<'_, T> {
            self.0.write().unwrap_or_else(|e| e.into_inner())
        }
    }

    use crate::capture::{
        CaptureFuncs, LocalModifierSupport, PresentAction, SwapchainCapture, SwapchainMeta,
    };
    use crate::ipc::DmabufClient;
    use crate::pace::{FramePacer, PaceRing};
    use crate::virtual_swapchain::{
        DrainOutcome, VIRTUAL_SWAPCHAIN_HANDLE_BASE, VirtualSwapchain,
        is_virtual_swapchain_eligible, is_virtual_swapchain_enabled, record_and_submit_present,
    };
    use crate::{is_layer_enabled, vk};

    const EXT_EXTERNAL_MEMORY: &CStr = c"VK_KHR_external_memory";
    const EXT_EXTERNAL_MEMORY_FD: &CStr = c"VK_KHR_external_memory_fd";
    const EXT_EXTERNAL_MEMORY_DMABUF: &CStr = c"VK_EXT_external_memory_dma_buf";
    const EXT_DEDICATED_ALLOC: &CStr = c"VK_KHR_dedicated_allocation";
    const EXT_GET_MEM_REQ2: &CStr = c"VK_KHR_get_memory_requirements2";
    const EXT_EXTERNAL_FENCE: &CStr = c"VK_KHR_external_fence";
    const EXT_EXTERNAL_FENCE_FD: &CStr = c"VK_KHR_external_fence_fd";
    const EXT_DRM_FORMAT_MODIFIER: &CStr = c"VK_EXT_image_drm_format_modifier";
    const DRM_MODIFIER_DEPS: [&CStr; 4] = [
        c"VK_KHR_bind_memory2",
        c"VK_KHR_image_format_list",
        c"VK_KHR_sampler_ycbcr_conversion",
        c"VK_KHR_maintenance1",
    ];

    struct InstanceData {
        next_gipa: vk::PfnVkGetInstanceProcAddr,
        destroy_instance: Option<vk::PfnVkDestroyInstance>,
        enumerate_device_ext: Option<vk::PfnVkEnumerateDeviceExtensionProperties>,
        get_phys_mem_props: Option<vk::PfnVkGetPhysicalDeviceMemoryProperties>,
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

    struct DeviceState {
        device_handle: usize,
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

        fn ensure_queue_lock(&self, queue: vk::VkQueue) {
            let key = queue as usize;
            if self.queue_submit_locks.read().contains_key(&key) {
                return;
            }
            self.queue_submit_locks
                .write()
                .entry(key)
                .or_insert_with(|| Arc::new(Mutex::new(())));
        }

        fn queue_lock(&self, queue: vk::VkQueue) -> Arc<Mutex<()>> {
            let key = queue as usize;
            if let Some(lock) = self.queue_submit_locks.read().get(&key) {
                return Arc::clone(lock);
            }
            let mut map = self.queue_submit_locks.write();
            Arc::clone(map.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
        }

        fn with_all_queues_locked<R>(&self, f: impl FnOnce() -> R) -> R {
            let map = self.queue_submit_locks.write();
            let mut entries: Vec<(usize, &Arc<Mutex<()>>)> =
                map.iter().map(|(&k, v)| (k, v)).collect();
            entries.sort_unstable_by_key(|&(k, _)| k);
            let _guards: Vec<MutexGuard<'_, ()>> =
                entries.into_iter().map(|(_, m)| m.lock()).collect();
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
                allocate_command_buffers: load_device_proc(
                    gdpa,
                    device,
                    c"vkAllocateCommandBuffers",
                )?,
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

    unsafe fn find_layer_instance_info(
        p_next: *const c_void,
    ) -> *mut vk::VkLayerInstanceCreateInfo {
        let mut cur = p_next.cast::<vk::VkBaseInStructure>();
        while !cur.is_null() {
            let s_type = unsafe { (*cur).s_type };
            if s_type == vk::VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO {
                let info = cur.cast_mut().cast::<vk::VkLayerInstanceCreateInfo>();
                if unsafe { (*info).function } == vk::VK_LAYER_LINK_INFO {
                    return info;
                }
            }
            cur = unsafe { (*cur).p_next };
        }
        ptr::null_mut()
    }

    unsafe fn find_layer_device_info(p_next: *const c_void) -> *mut vk::VkLayerDeviceCreateInfo {
        let mut cur = p_next.cast::<vk::VkBaseInStructure>();
        while !cur.is_null() {
            let s_type = unsafe { (*cur).s_type };
            if s_type == vk::VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO {
                let info = cur.cast_mut().cast::<vk::VkLayerDeviceCreateInfo>();
                if unsafe { (*info).function } == vk::VK_LAYER_LINK_INFO {
                    return info;
                }
            }
            cur = unsafe { (*cur).p_next };
        }
        ptr::null_mut()
    }

    unsafe fn query_device_extensions(
        enumerate: vk::PfnVkEnumerateDeviceExtensionProperties,
        phys_dev: vk::VkPhysicalDevice,
    ) -> Vec<String> {
        let mut count = 0u32;
        if unsafe { enumerate(phys_dev, ptr::null(), &mut count, ptr::null_mut()) }
            != vk::VK_SUCCESS
            || count == 0
        {
            return Vec::new();
        }
        let mut props = vec![
            vk::VkExtensionProperties {
                extension_name: [0; vk::VK_MAX_EXTENSION_NAME_SIZE],
                spec_version: 0,
            };
            count as usize
        ];
        if unsafe { enumerate(phys_dev, ptr::null(), &mut count, props.as_mut_ptr()) } < 0 {
            return Vec::new();
        }
        props
            .iter()
            .take(count as usize)
            .filter_map(|p| {
                let cstr = unsafe { CStr::from_ptr(p.extension_name.as_ptr()) };
                cstr.to_str().ok().map(ToOwned::to_owned)
            })
            .collect()
    }

    fn ext_list_has(list: &[*const c_char], name: &CStr) -> bool {
        list.iter()
            .any(|&p| !p.is_null() && unsafe { CStr::from_ptr(p) } == name)
    }

    fn supported_has(supported: &[String], name: &CStr) -> bool {
        supported.iter().any(|s| s.as_bytes() == name.to_bytes())
    }

    unsafe fn query_local_modifier_support(
        phys: vk::VkPhysicalDevice,
        get_props2: vk::PfnVkGetPhysicalDeviceProperties2,
        get_fmt2: vk::PfnVkGetPhysicalDeviceFormatProperties2,
        get_img_fmt2: vk::PfnVkGetPhysicalDeviceImageFormatProperties2,
    ) -> Option<LocalModifierSupport> {
        let mut id_props = vk::VkPhysicalDeviceIDProperties {
            s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES,
            p_next: ptr::null_mut(),
            device_uuid: [0u8; 16],
            driver_uuid: [0u8; 16],
            device_luid: [0u8; 8],
            device_node_mask: 0,
            device_luid_valid: 0,
        };
        let mut props2 = vk::VkPhysicalDeviceProperties2 {
            s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
            p_next: (&mut id_props as *mut vk::VkPhysicalDeviceIDProperties).cast::<c_void>(),
            properties_raw: [0u64; 128],
        };
        unsafe { get_props2(phys, &mut props2) };
        if id_props.device_uuid == [0u8; 16] {
            return None;
        }

        let need_features =
            vk::VK_FORMAT_FEATURE_TRANSFER_DST_BIT | vk::VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT;
        let usage = vk::VK_IMAGE_USAGE_TRANSFER_DST_BIT | vk::VK_IMAGE_USAGE_SAMPLED_BIT;
        let mut formats = Vec::with_capacity(RAW_VK_FORMATS.len());

        for &vk_format in &RAW_VK_FORMATS {
            let mut mod_list = vk::VkDrmFormatModifierPropertiesListEXT {
                s_type: vk::VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT,
                p_next: ptr::null_mut(),
                drm_format_modifier_count: 0,
                p_drm_format_modifier_properties: ptr::null_mut(),
            };
            let mut fmt_props2 = vk::VkFormatProperties2 {
                s_type: vk::VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2,
                p_next: (&mut mod_list as *mut vk::VkDrmFormatModifierPropertiesListEXT)
                    .cast::<c_void>(),
                format_properties: vk::VkFormatProperties::default(),
            };
            unsafe { get_fmt2(phys, vk_format, &mut fmt_props2) };
            let count = (mod_list.drm_format_modifier_count as usize).min(256);
            if count == 0 {
                continue;
            }
            let mut entries = vec![vk::VkDrmFormatModifierPropertiesEXT::default(); count];
            mod_list.drm_format_modifier_count = count as u32;
            mod_list.p_drm_format_modifier_properties = entries.as_mut_ptr();
            unsafe { get_fmt2(phys, vk_format, &mut fmt_props2) };

            let mut supported_mods = Vec::new();
            for entry in entries
                .iter()
                .take(mod_list.drm_format_modifier_count as usize)
            {
                let m = entry.drm_format_modifier;
                let planes = entry.drm_format_modifier_plane_count;
                if m == DRM_FORMAT_MOD_INVALID
                    || !(1..=MAX_PLANES as u32).contains(&planes)
                    || (entry.drm_format_modifier_tiling_features & need_features) != need_features
                {
                    continue;
                }
                let mod_info = vk::VkPhysicalDeviceImageDrmFormatModifierInfoEXT {
                    s_type:
                        vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
                    p_next: ptr::null(),
                    drm_format_modifier: m,
                    sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
                    queue_family_index_count: 0,
                    p_queue_family_indices: ptr::null(),
                };
                let ext_info = vk::VkPhysicalDeviceExternalImageFormatInfo {
                    s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
                    p_next: (&mod_info as *const vk::VkPhysicalDeviceImageDrmFormatModifierInfoEXT)
                        .cast::<c_void>(),
                    handle_type: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                };
                let img_info = vk::VkPhysicalDeviceImageFormatInfo2 {
                    s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
                    p_next: (&ext_info as *const vk::VkPhysicalDeviceExternalImageFormatInfo)
                        .cast::<c_void>(),
                    format: vk_format,
                    image_type: vk::VK_IMAGE_TYPE_2D,
                    tiling: vk::VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
                    usage,
                    flags: 0,
                };
                let mut ext_props = vk::VkExternalImageFormatProperties {
                    s_type: vk::VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES,
                    p_next: ptr::null_mut(),
                    external_memory_properties: vk::VkExternalMemoryProperties::default(),
                };
                let mut img_props2 = vk::VkImageFormatProperties2 {
                    s_type: vk::VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2,
                    p_next: (&mut ext_props as *mut vk::VkExternalImageFormatProperties)
                        .cast::<c_void>(),
                    image_format_properties: vk::VkImageFormatProperties::default(),
                };
                if unsafe { get_img_fmt2(phys, &img_info, &mut img_props2) } == vk::VK_SUCCESS
                    && (ext_props
                        .external_memory_properties
                        .external_memory_features
                        & vk::VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT)
                        != 0
                {
                    supported_mods.push((m, planes));
                }
            }
            if !supported_mods.is_empty() {
                formats.push((vk_format, supported_mods));
            }
        }
        Some(LocalModifierSupport {
            device_uuid: id_props.device_uuid,
            driver_uuid: id_props.driver_uuid,
            formats,
        })
    }

    ffi_fn! {
        on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
        unsafe extern "C" fn create_instance(
            p_create_info: *const vk::VkInstanceCreateInfo,
            p_allocator: *const c_void,
            p_instance: *mut vk::VkInstance,
        ) -> vk::VkResult {
            unsafe {
                if p_create_info.is_null() || p_instance.is_null() {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                }
                let layer_info = find_layer_instance_info((*p_create_info).p_next);
                if layer_info.is_null() || (*layer_info).p_layer_info.is_null() {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                }
                let Some(next_gipa) = (*(*layer_info).p_layer_info).pfn_next_get_instance_proc_addr
                else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                // Advance the link list for the next layer in the chain.
                (*layer_info).p_layer_info = (*(*layer_info).p_layer_info).p_next;

                let Some(next_create): Option<vk::PfnVkCreateInstance> =
                    load_instance_proc(next_gipa, ptr::null_mut(), c"vkCreateInstance")
                else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };

                let res = next_create(p_create_info, p_allocator, p_instance);
                if res == vk::VK_SUCCESS && !(*p_instance).is_null() {
                    let inst = *p_instance;
                    let key = dispatch_key(inst);
                    let data = InstanceData {
                        next_gipa,
                        destroy_instance: load_instance_proc(next_gipa, inst, c"vkDestroyInstance"),
                        enumerate_device_ext: load_instance_proc(
                            next_gipa,
                            inst,
                            c"vkEnumerateDeviceExtensionProperties",
                        ),
                        get_phys_mem_props: load_instance_proc(
                            next_gipa,
                            inst,
                            c"vkGetPhysicalDeviceMemoryProperties",
                        ),
                        get_phys_props2: load_instance_proc(
                            next_gipa,
                            inst,
                            c"vkGetPhysicalDeviceProperties2",
                        )
                        .or_else(|| {
                            load_instance_proc(next_gipa, inst, c"vkGetPhysicalDeviceProperties2KHR")
                        }),
                        get_phys_format_props2: load_instance_proc(
                            next_gipa,
                            inst,
                            c"vkGetPhysicalDeviceFormatProperties2",
                        )
                        .or_else(|| {
                            load_instance_proc(
                                next_gipa,
                                inst,
                                c"vkGetPhysicalDeviceFormatProperties2KHR",
                            )
                        }),
                        get_phys_image_format_props2: load_instance_proc(
                            next_gipa,
                            inst,
                            c"vkGetPhysicalDeviceImageFormatProperties2",
                        )
                        .or_else(|| {
                            load_instance_proc(
                                next_gipa,
                                inst,
                                c"vkGetPhysicalDeviceImageFormatProperties2KHR",
                            )
                        }),
                    };
                    instances().lock().insert(key, data);
                }
                res
            }
        }
    }

    ffi_fn! {
        unsafe extern "C" fn destroy_instance(
            instance: vk::VkInstance,
            p_allocator: *const c_void,
        ) {
            unsafe {
                if instance.is_null() {
                    return;
                }
                let key = dispatch_key(instance);
                let data = instances().lock().remove(&key);
                if let Some(d) = data
                    && let Some(destroy) = d.destroy_instance
                {
                    destroy(instance, p_allocator);
                }
            }
        }
    }

    ffi_fn! {
        on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
        unsafe extern "C" fn create_device(
            physical_device: vk::VkPhysicalDevice,
            p_create_info: *const vk::VkDeviceCreateInfo,
            p_allocator: *const c_void,
            p_device: *mut vk::VkDevice,
        ) -> vk::VkResult {
            unsafe {
                if physical_device.is_null() || p_create_info.is_null() || p_device.is_null() {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                }
                let layer_info = find_layer_device_info((*p_create_info).p_next);
                if layer_info.is_null() || (*layer_info).p_layer_info.is_null() {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                }
                let link = (*layer_info).p_layer_info;
                let (Some(next_gipa), Some(next_gdpa)) =
                    ((*link).pfn_next_get_instance_proc_addr, (*link).pfn_next_get_device_proc_addr)
                else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                // Advance the link list for the next layer in the chain; save `next_link` so
                // a fail-open retry can restore the downstream chain cleanly.
                let next_link = (*link).p_next;
                (*layer_info).p_layer_info = next_link;

                let Some(next_create): Option<vk::PfnVkCreateDevice> =
                    load_instance_proc(next_gipa, ptr::null_mut(), c"vkCreateDevice")
                else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };

                let inst_key = dispatch_key(physical_device);
                let (
                    enumerate_ext,
                    get_mem_props,
                    get_phys_props2,
                    get_phys_format_props2,
                    get_phys_image_format_props2,
                ) = instances()
                    .lock()
                    .get(&inst_key)
                    .map(|d| {
                        (
                            d.enumerate_device_ext,
                            d.get_phys_mem_props,
                            d.get_phys_props2,
                            d.get_phys_format_props2,
                            d.get_phys_image_format_props2,
                        )
                    })
                    .unwrap_or((None, None, None, None, None));

                let mut mem_props = vk::VkPhysicalDeviceMemoryProperties::default();
                if let Some(get_props) = get_mem_props {
                    get_props(physical_device, &mut mem_props);
                }

                let layer_active = is_layer_enabled() && !crate::in_internal_vk_alloc();
                let orig_info = *p_create_info;
                let mut ext_ptrs: Vec<*const c_char> = Vec::new();
                let mut modified_info = orig_info;
                let mut has_dmabuf_export = false;
                let mut has_drm_modifier = false;
                let mut has_external_fence_fd = false;

                if layer_active && let Some(enumerate) = enumerate_ext {
                    let supported = query_device_extensions(enumerate, physical_device);
                    if supported_has(&supported, EXT_EXTERNAL_MEMORY_FD)
                        && supported_has(&supported, EXT_EXTERNAL_MEMORY_DMABUF)
                    {
                        if !orig_info.pp_enabled_extension_names.is_null() {
                            for i in 0..orig_info.enabled_extension_count as usize {
                                ext_ptrs.push(*orig_info.pp_enabled_extension_names.add(i));
                            }
                        }
                        let mut maybe_add = |name: &'static CStr| -> bool {
                            if ext_list_has(&ext_ptrs, name) {
                                return true;
                            }
                            if supported_has(&supported, name) {
                                ext_ptrs.push(name.as_ptr());
                                return true;
                            }
                            false
                        };

                        maybe_add(EXT_EXTERNAL_MEMORY);
                        let got_fd = maybe_add(EXT_EXTERNAL_MEMORY_FD);
                        let got_dmabuf = maybe_add(EXT_EXTERNAL_MEMORY_DMABUF);
                        has_dmabuf_export = got_fd && got_dmabuf;

                        maybe_add(EXT_GET_MEM_REQ2);
                        maybe_add(EXT_DEDICATED_ALLOC);

                        if supported_has(&supported, EXT_EXTERNAL_FENCE_FD) {
                            maybe_add(EXT_EXTERNAL_FENCE);
                            has_external_fence_fd = maybe_add(EXT_EXTERNAL_FENCE_FD);
                        }

                        let drm_deps_ok =
                            DRM_MODIFIER_DEPS.iter().all(|d| supported_has(&supported, d));
                        if drm_deps_ok && supported_has(&supported, EXT_DRM_FORMAT_MODIFIER) {
                            for dep in DRM_MODIFIER_DEPS {
                                maybe_add(dep);
                            }
                            has_drm_modifier = maybe_add(EXT_DRM_FORMAT_MODIFIER);
                        }

                        if has_dmabuf_export {
                            modified_info.enabled_extension_count = ext_ptrs.len() as u32;
                            modified_info.pp_enabled_extension_names = ext_ptrs.as_ptr();
                        }
                    }
                }

                let create_ptr = if has_dmabuf_export { &modified_info } else { p_create_info };
                let mut res = next_create(physical_device, create_ptr, p_allocator, p_device);
                if res != vk::VK_SUCCESS && has_dmabuf_export {
                    // Fail-open: restore the downstream layer link and retry with the
                    // application's untouched VkDeviceCreateInfo.
                    has_dmabuf_export = false;
                    has_drm_modifier = false;
                    has_external_fence_fd = false;
                    (*layer_info).p_layer_info = next_link;
                    res = next_create(physical_device, p_create_info, p_allocator, p_device);
                }

                if res == vk::VK_SUCCESS && !(*p_device).is_null() {
                    let dev = *p_device;
                    let key = dispatch_key(dev);
                    let capture_funcs = if has_dmabuf_export {
                        load_capture_funcs(next_gdpa, dev)
                    } else {
                        None
                    };
                    let capture_enabled = has_dmabuf_export && capture_funcs.is_some();
                    let local_mods = if capture_enabled
                        && has_drm_modifier
                        && let (Some(p2), Some(f2), Some(if2)) =
                            (get_phys_props2, get_phys_format_props2, get_phys_image_format_props2)
                    {
                        query_local_modifier_support(physical_device, p2, f2, if2)
                    } else {
                        None
                    };
                    let state = Arc::new(DeviceState {
                        device_handle: dev as usize,
                        next_gdpa,
                        destroy_device: load_device_proc(next_gdpa, dev, c"vkDestroyDevice"),
                        get_device_queue: load_device_proc(next_gdpa, dev, c"vkGetDeviceQueue"),
                        get_device_queue2: load_device_proc(next_gdpa, dev, c"vkGetDeviceQueue2"),
                        create_swapchain: load_device_proc(next_gdpa, dev, c"vkCreateSwapchainKHR"),
                        destroy_swapchain: load_device_proc(next_gdpa, dev, c"vkDestroySwapchainKHR"),
                        get_swapchain_images: load_device_proc(
                            next_gdpa,
                            dev,
                            c"vkGetSwapchainImagesKHR",
                        ),
                        acquire_next_image: load_device_proc(
                            next_gdpa,
                            dev,
                            c"vkAcquireNextImageKHR",
                        ),
                        acquire_next_image2: load_device_proc(
                            next_gdpa,
                            dev,
                            c"vkAcquireNextImage2KHR",
                        ),
                        queue_present: load_device_proc(next_gdpa, dev, c"vkQueuePresentKHR"),
                        queue_submit: load_device_proc(next_gdpa, dev, c"vkQueueSubmit"),
                        queue_submit2: load_device_proc(next_gdpa, dev, c"vkQueueSubmit2"),
                        queue_submit2_khr: load_device_proc(next_gdpa, dev, c"vkQueueSubmit2KHR"),
                        capture_funcs,
                        mem_props,
                        local_mods,
                        has_drm_modifier,
                        has_external_fence_fd,
                        capture_enabled,
                        virtual_swapchain_enabled: capture_enabled && is_virtual_swapchain_enabled(),
                        has_virtual_swapchain: AtomicBool::new(false),
                        client_connect_lock: Mutex::new(()),
                        queue_submit_locks: RwLock::new(HashMap::new()),
                        inner: Mutex::new(DeviceInner {
                            queue_families: HashMap::new(),
                            default_queue: None,
                            swapchains: HashMap::new(),
                            surface_force_linear: HashMap::new(),
                            client: None,
                            client_attempted: false,
                            next_generation: 1,
                            next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
                        }),
                        pacer: Mutex::new(FramePacer::default()),
                    });
                    devices().write().insert(key, state);
                }
                res
            }
        }
    }

    ffi_fn! {
        unsafe extern "C" fn destroy_device(device: vk::VkDevice, p_allocator: *const c_void) {
            unsafe {
                if device.is_null() {
                    return;
                }
                let key = dispatch_key(device);
                let state = devices().write().remove(&key);
                if let Some(state) = state {
                    let mut drained = Vec::new();
                    let mut drained_virtual = Vec::new();
                    let mut drained_count = 0usize;
                    {
                        let mut inner = state.inner.lock();
                        for (_, entry) in inner.swapchains.drain() {
                            drained_count += 1;
                            match entry {
                                SwapchainEntry::Real(mut real) => {
                                    if let Some(cap) = real.capture.take() {
                                        drained.push(cap);
                                    }
                                }
                                SwapchainEntry::Virtual(vsc) => drained_virtual.push(vsc),
                            }
                        }
                        inner.client = None;
                    }
                    crate::dec_vk_capture_swapchains(drained_count);
                    state.has_virtual_swapchain.store(false, Ordering::Release);
                    if let Some(funcs) = state.capture_funcs.as_ref() {
                        for mut cap in drained {
                            cap.destroy(device, funcs);
                        }
                        if !drained_virtual.is_empty() {
                            state.with_all_queues_locked(|| {
                                for mut vsc in drained_virtual {
                                    vsc.destroy(device, funcs);
                                }
                            });
                        }
                    }
                    if let Some(destroy) = state.destroy_device {
                        destroy(device, p_allocator);
                    }
                }
            }
        }
    }

    ffi_fn! {
        unsafe extern "C" fn get_device_queue(
            device: vk::VkDevice,
            queue_family_index: u32,
            queue_index: u32,
            p_queue: *mut vk::VkQueue,
        ) {
            unsafe {
                let state = devices().read().get(&dispatch_key(device)).cloned();
                if let Some(state) = state {
                    if let Some(f) = state.get_device_queue {
                        f(device, queue_family_index, queue_index, p_queue);
                    }
                    if !p_queue.is_null() && !(*p_queue).is_null() {
                        let q = *p_queue;
                        {
                            let mut inner = state.inner.lock();
                            inner.queue_families.insert(q as usize, queue_family_index);
                            if inner.default_queue.is_none() {
                                inner.default_queue = Some((q, queue_family_index));
                            }
                        }
                        state.ensure_queue_lock(q);
                    }
                }
            }
        }
    }

    ffi_fn! {
        unsafe extern "C" fn get_device_queue2(
            device: vk::VkDevice,
            p_queue_info: *const vk::VkDeviceQueueInfo2,
            p_queue: *mut vk::VkQueue,
        ) {
            unsafe {
                let state = devices().read().get(&dispatch_key(device)).cloned();
                if let Some(state) = state {
                    if let Some(f) = state.get_device_queue2 {
                        f(device, p_queue_info, p_queue);
                    }
                    if !p_queue_info.is_null() && !p_queue.is_null() && !(*p_queue).is_null() {
                        let q = *p_queue;
                        let family = (*p_queue_info).queue_family_index;
                        {
                            let mut inner = state.inner.lock();
                            inner.queue_families.insert(q as usize, family);
                            if inner.default_queue.is_none() {
                                inner.default_queue = Some((q, family));
                            }
                        }
                        state.ensure_queue_lock(q);
                    }
                }
            }
        }
    }

    fn refresh_has_virtual_swapchain(state: &DeviceState, inner: &DeviceInner) {
        let any_virtual = inner
            .swapchains
            .values()
            .any(|e| matches!(e, SwapchainEntry::Virtual(_)));
        state
            .has_virtual_swapchain
            .store(any_virtual, Ordering::Release);
    }

    /// Drains the shared device-level `DmabufClient` and dispatches `Release` and
    /// `SurfaceReject` messages to every matching virtual swapchain so messages for
    /// one swapchain are never silently dropped while another drains the socket.
    fn drain_device_messages(
        inner: &mut DeviceInner,
        local_mods: Option<&LocalModifierSupport>,
        target_sc: vk::VkSwapchainKHR,
    ) -> DrainOutcome {
        let DeviceInner {
            swapchains,
            surface_force_linear,
            client,
            ..
        } = inner;
        let Some(client_ref) = client.as_mut() else {
            return DrainOutcome::SocketDead;
        };
        let mut releases = Vec::new();
        let mut rejects = Vec::new();
        if client_ref
            .try_recv_messages(|rel| releases.push(rel), |rej| rejects.push(rej))
            .is_err()
            || client_ref.is_dead()
        {
            *client = None;
            return DrainOutcome::SocketDead;
        }
        for rel in releases {
            for entry in swapchains.values_mut() {
                if let SwapchainEntry::Virtual(vsc) = entry
                    && vsc.generation() == rel.generation
                {
                    vsc.on_release(rel.slot);
                }
            }
        }
        for rej in rejects {
            for entry in swapchains.values_mut() {
                if let SwapchainEntry::Virtual(vsc) = entry
                    && vsc.generation() == rej.generation
                {
                    vsc.on_surface_reject(rej.force_linear);
                    if rej.force_linear {
                        surface_force_linear.insert(vsc.surface(), true);
                    }
                }
            }
        }
        let host_caps = client.as_ref().and_then(DmabufClient::host_caps);
        let Some(SwapchainEntry::Virtual(vsc)) = swapchains.get_mut(&target_sc) else {
            return DrainOutcome::OutOfDate {
                force_linear: false,
            };
        };
        vsc.evaluate_status(local_mods, host_caps)
    }

    /// Strips a virtual `old_swapchain` handle before forwarding to the ICD's
    /// `vkCreateSwapchainKHR` so synthetic handles are never passed downstream.
    fn sanitize_old_swapchain(
        orig: vk::VkSwapchainCreateInfoKHR,
        old_is_virtual: bool,
    ) -> vk::VkSwapchainCreateInfoKHR {
        let mut sanitized = orig;
        if old_is_virtual {
            sanitized.old_swapchain = 0;
        }
        sanitized
    }

    fn prepare_connected_client(
        mut connected: Option<DmabufClient>,
        wait_for_caps: bool,
        wait_timeout: Duration,
    ) -> Option<DmabufClient> {
        if wait_for_caps && let Some(client) = connected.as_mut() {
            client.wait_for_host_caps(wait_timeout);
        }
        connected.filter(|client| !client.is_dead())
    }

    ffi_fn! {
        on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
        unsafe extern "C" fn create_swapchain_khr(
            device: vk::VkDevice,
            p_create_info: *const vk::VkSwapchainCreateInfoKHR,
            p_allocator: *const c_void,
            p_swapchain: *mut vk::VkSwapchainKHR,
        ) -> vk::VkResult {
            unsafe {
                let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                let Some(next_create) = state.create_swapchain else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                if p_create_info.is_null() || p_swapchain.is_null() || !state.capture_enabled {
                    return next_create(device, p_create_info, p_allocator, p_swapchain);
                }

                let orig = *p_create_info;
                let (old_is_virtual, inherited_force_linear) = {
                    let inner = state.inner.lock();
                    let (is_v, old_fl) = match inner.swapchains.get(&orig.old_swapchain) {
                        Some(SwapchainEntry::Virtual(v)) => (true, v.force_linear()),
                        _ => (false, false),
                    };
                    let surf_fl = inner.surface_force_linear.get(&orig.surface).copied().unwrap_or(false);
                    (is_v, old_fl || surf_fl)
                };

                // Try zero-copy virtual DMA-BUF swapchain first; seamlessly fall back to real WSI
                // swapchain + vkCmdCopyImage if unavailable or rejected by the driver.
                if state.virtual_swapchain_enabled
                    && state.has_external_fence_fd
                    && is_virtual_swapchain_eligible(&orig)
                    && let Some(funcs) = state.capture_funcs.as_ref()
                {
                    // Connect and wait briefly for HostCaps outside `state.inner` so other device
                    // hooks are never blocked while the compositor finishes opening its Vulkan context.
                    let can_drm_mod = state.has_drm_modifier
                        && funcs.get_image_drm_format_modifier_properties.is_some();
                    if !state.inner.lock().client_attempted {
                        let _connect_guard = state.client_connect_lock.lock();
                        if !state.inner.lock().client_attempted {
                            let connected = prepare_connected_client(
                                DmabufClient::connect(),
                                can_drm_mod && !inherited_force_linear,
                                Duration::from_millis(500),
                            );
                            let mut inner = state.inner.lock();
                            if !inner.client_attempted {
                                inner.client_attempted = true;
                                inner.client = connected;
                            }
                        }
                    }
                    let mut inner = state.inner.lock();
                    let mut socket_dead = false;
                    let created = {
                        let DeviceInner { client, next_generation, .. } = &mut *inner;
                        if let Some(client) = client.as_mut() {
                            if client.is_dead() {
                                socket_dead = true;
                                None
                            } else {
                                let generation = *next_generation;
                                *next_generation = next_generation.wrapping_add(1).max(1);
                                let vsc = VirtualSwapchain::new(
                                    device,
                                    funcs,
                                    &state.mem_props,
                                    &orig,
                                    generation,
                                    state.has_drm_modifier,
                                    state.has_external_fence_fd,
                                    state.local_mods.as_ref(),
                                    inherited_force_linear,
                                    client,
                                );
                                socket_dead = client.is_dead();
                                vsc
                            }
                        } else {
                            None
                        }
                    };
                    if socket_dead {
                        inner.client = None;
                    }
                    if let Some(vsc) = created {
                        if old_is_virtual
                            && let Some(SwapchainEntry::Virtual(old_vsc)) =
                                inner.swapchains.get_mut(&orig.old_swapchain)
                        {
                            old_vsc.retire();
                        }
                        let handle = inner.next_virtual_handle;
                        inner.next_virtual_handle = inner
                            .next_virtual_handle
                            .wrapping_add(1)
                            .max(VIRTUAL_SWAPCHAIN_HANDLE_BASE);
                        if inner.swapchains.insert(handle, SwapchainEntry::Virtual(vsc)).is_none() {
                            crate::inc_vk_capture_swapchains();
                        }
                        state.has_virtual_swapchain.store(true, Ordering::Release);
                        *p_swapchain = handle;
                        return vk::VK_SUCCESS;
                    }
                }

                let sanitized = sanitize_old_swapchain(orig, old_is_virtual);
                let base_ptr = if old_is_virtual { &sanitized as *const _ } else { p_create_info };

                let format_ok = vk_format_to_dxgi(sanitized.image_format).is_some();
                let mut added_transfer_src = false;
                let res = if format_ok
                    && (sanitized.image_usage & vk::VK_IMAGE_USAGE_TRANSFER_SRC_BIT) == 0
                {
                    let mut modified = sanitized;
                    modified.image_usage |= vk::VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
                    added_transfer_src = true;
                    let r = next_create(device, &modified, p_allocator, p_swapchain);
                    if r != vk::VK_SUCCESS {
                        added_transfer_src = false;
                        next_create(device, base_ptr, p_allocator, p_swapchain)
                    } else {
                        r
                    }
                } else {
                    next_create(device, base_ptr, p_allocator, p_swapchain)
                };

                if res == vk::VK_SUCCESS && old_is_virtual {
                    let mut inner = state.inner.lock();
                    if let Some(SwapchainEntry::Virtual(old_vsc)) =
                        inner.swapchains.get_mut(&orig.old_swapchain)
                    {
                        old_vsc.retire();
                    }
                }

                let can_copy = format_ok
                    && ((sanitized.image_usage & vk::VK_IMAGE_USAGE_TRANSFER_SRC_BIT) != 0
                        || added_transfer_src);
                if res == vk::VK_SUCCESS && can_copy && *p_swapchain != 0 {
                    let swapchain = *p_swapchain;
                    let mut images = Vec::new();
                    if let Some(get_imgs) = state.get_swapchain_images {
                        let mut count = 0u32;
                        if get_imgs(device, swapchain, &mut count, ptr::null_mut()) == vk::VK_SUCCESS
                            && count > 0
                        {
                            images.resize(count as usize, 0);
                            if get_imgs(device, swapchain, &mut count, images.as_mut_ptr())
                                != vk::VK_SUCCESS
                            {
                                images.clear();
                            } else {
                                images.truncate(count as usize);
                            }
                        }
                    }
                    if !images.is_empty() {
                        let meta = SwapchainMeta {
                            width: sanitized.image_extent.width,
                            height: sanitized.image_extent.height,
                            vk_format: sanitized.image_format,
                            color_space: vk_color_space_to_dxgi(sanitized.image_color_space),
                            images,
                        };
                        if state
                            .inner
                            .lock()
                            .swapchains
                            .insert(
                                swapchain,
                                SwapchainEntry::Real(RealSwapchainEntry {
                                    meta,
                                    capture: None,
                                    capture_failed: false,
                                    force_linear: inherited_force_linear,
                                }),
                            )
                            .is_none()
                        {
                            crate::inc_vk_capture_swapchains();
                        }
                    }
                }
                res
            }
        }
    }

    ffi_fn! {
        unsafe extern "C" fn destroy_swapchain_khr(
            device: vk::VkDevice,
            swapchain: vk::VkSwapchainKHR,
            p_allocator: *const c_void,
        ) {
            unsafe {
                let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                    return;
                };
                let removed = {
                    let mut inner = state.inner.lock();
                    let entry = inner.swapchains.remove(&swapchain);
                    refresh_has_virtual_swapchain(&state, &inner);
                    entry
                };
                if removed.is_some() {
                    crate::dec_vk_capture_swapchains(1);
                }
                match removed {
                    Some(SwapchainEntry::Virtual(mut vsc)) => {
                        if let Some(funcs) = state.capture_funcs.as_ref() {
                            state.with_all_queues_locked(|| vsc.destroy(device, funcs));
                        }
                    }
                    Some(SwapchainEntry::Real(mut real)) => {
                        if let Some(mut cap) = real.capture.take()
                            && let Some(funcs) = state.capture_funcs.as_ref()
                        {
                            cap.destroy(device, funcs);
                        }
                        if let Some(destroy) = state.destroy_swapchain {
                            destroy(device, swapchain, p_allocator);
                        }
                    }
                    None => {
                        if let Some(destroy) = state.destroy_swapchain {
                            destroy(device, swapchain, p_allocator);
                        }
                    }
                }
            }
        }
    }

    ffi_fn! {
        on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
        unsafe extern "C" fn get_swapchain_images_khr(
            device: vk::VkDevice,
            swapchain: vk::VkSwapchainKHR,
            p_swapchain_image_count: *mut u32,
            p_swapchain_images: *mut vk::VkImage,
        ) -> vk::VkResult {
            unsafe {
                let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                {
                    let inner = state.inner.lock();
                    if let Some(SwapchainEntry::Virtual(vsc)) = inner.swapchains.get(&swapchain) {
                        return vsc.get_swapchain_images(p_swapchain_image_count, p_swapchain_images);
                    }
                }
                let Some(next_get) = state.get_swapchain_images else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                next_get(device, swapchain, p_swapchain_image_count, p_swapchain_images)
            }
        }
    }

    unsafe fn signal_acquire_sync(
        state: &DeviceState,
        device: vk::VkDevice,
        funcs: &CaptureFuncs,
        signal_queue: Option<vk::VkQueue>,
        semaphore: vk::VkSemaphore,
        fence: vk::VkFence,
    ) -> vk::VkResult {
        if semaphore == 0 && fence == 0 {
            return vk::VK_SUCCESS;
        }
        let queue = match signal_queue {
            Some(q) if !q.is_null() => q,
            _ => {
                let mut q: vk::VkQueue = ptr::null_mut();
                if let Some(get_q) = state.get_device_queue {
                    unsafe { get_q(device, 0, 0, &mut q) };
                }
                if q.is_null() {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                }
                q
            }
        };
        let submit_info = vk::VkSubmitInfo {
            s_type: vk::VK_STRUCTURE_TYPE_SUBMIT_INFO,
            p_next: ptr::null(),
            wait_semaphore_count: 0,
            p_wait_semaphores: ptr::null(),
            p_wait_dst_stage_mask: ptr::null(),
            command_buffer_count: 0,
            p_command_buffers: ptr::null(),
            signal_semaphore_count: u32::from(semaphore != 0),
            p_signal_semaphores: if semaphore != 0 {
                &semaphore
            } else {
                ptr::null()
            },
        };
        let qlock = state.queue_lock(queue);
        let _qguard = qlock.lock();
        if semaphore != 0 {
            unsafe { (funcs.queue_submit)(queue, 1, &submit_info, fence) }
        } else {
            unsafe { (funcs.queue_submit)(queue, 0, ptr::null(), fence) }
        }
    }

    unsafe fn acquire_virtual_swapchain(
        state: &DeviceState,
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        timeout: u64,
        semaphore: vk::VkSemaphore,
        fence: vk::VkFence,
        p_image_index: *mut u32,
    ) -> Option<vk::VkResult> {
        {
            let inner = state.inner.lock();
            if !matches!(
                inner.swapchains.get(&swapchain),
                Some(SwapchainEntry::Virtual(_))
            ) {
                return None;
            }
        }
        if p_image_index.is_null() {
            return Some(vk::VK_ERROR_INITIALIZATION_FAILED);
        }
        let Some(funcs) = state.capture_funcs.as_ref() else {
            return Some(vk::VK_ERROR_OUT_OF_DATE_KHR);
        };
        let deadline = if timeout == 0 || timeout == u64::MAX {
            None
        } else {
            Instant::now().checked_add(Duration::from_nanos(timeout))
        };

        loop {
            let mut poll_fds: Vec<libc::pollfd> = Vec::with_capacity(4);
            let acquired = {
                let mut inner = state.inner.lock();
                match drain_device_messages(&mut inner, state.local_mods.as_ref(), swapchain) {
                    DrainOutcome::Ok => {}
                    DrainOutcome::OutOfDate { force_linear } => {
                        if force_linear
                            && let Some(SwapchainEntry::Virtual(vsc)) =
                                inner.swapchains.get(&swapchain)
                        {
                            let surf = vsc.surface();
                            inner.surface_force_linear.insert(surf, true);
                        }
                        return Some(vk::VK_ERROR_OUT_OF_DATE_KHR);
                    }
                    DrainOutcome::SocketDead => {
                        return Some(vk::VK_ERROR_OUT_OF_DATE_KHR);
                    }
                }
                let DeviceInner {
                    swapchains,
                    client,
                    default_queue,
                    ..
                } = &mut *inner;
                let Some(SwapchainEntry::Virtual(vsc)) = swapchains.get_mut(&swapchain) else {
                    return Some(vk::VK_ERROR_OUT_OF_DATE_KHR);
                };
                if let Some(slot_idx) = vsc.try_acquire_slot(device, funcs) {
                    let suboptimal = vsc.is_suboptimal();
                    let signal_queue = vsc
                        .present_queue()
                        .or_else(|| default_queue.map(|(q, _)| q));
                    Some((slot_idx, suboptimal, signal_queue))
                } else {
                    if timeout == 0 {
                        return Some(vk::VK_NOT_READY);
                    }
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return Some(vk::VK_TIMEOUT);
                    }
                    if let Some(client_ref) = client.as_ref() {
                        poll_fds.push(libc::pollfd {
                            fd: client_ref.raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        });
                    }
                    for fd in vsc.collect_wait_fds() {
                        poll_fds.push(libc::pollfd {
                            fd,
                            events: libc::POLLIN,
                            revents: 0,
                        });
                    }
                    None
                }
            };

            if let Some((slot_idx, suboptimal, signal_queue)) = acquired {
                let sync_res = unsafe {
                    signal_acquire_sync(state, device, funcs, signal_queue, semaphore, fence)
                };
                if sync_res != vk::VK_SUCCESS {
                    let mut inner = state.inner.lock();
                    if let Some(SwapchainEntry::Virtual(vsc)) = inner.swapchains.get_mut(&swapchain)
                    {
                        vsc.cancel_acquired(slot_idx);
                    }
                    return Some(sync_res);
                }
                unsafe { *p_image_index = slot_idx as u32 };
                return Some(if suboptimal {
                    vk::VK_SUBOPTIMAL_KHR
                } else {
                    vk::VK_SUCCESS
                });
            }

            let wait_ms = match deadline {
                Some(d) => match d.checked_duration_since(Instant::now()) {
                    Some(rem) => (rem.as_millis().min(5) as i32).max(1),
                    None => return Some(vk::VK_TIMEOUT),
                },
                None => 5,
            };
            if !poll_fds.is_empty() {
                unsafe {
                    libc::poll(
                        poll_fds.as_mut_ptr(),
                        poll_fds.len() as libc::nfds_t,
                        wait_ms,
                    );
                }
            }
        }
    }

    ffi_fn! {
        on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
        unsafe extern "C" fn acquire_next_image_khr(
            device: vk::VkDevice,
            swapchain: vk::VkSwapchainKHR,
            timeout: u64,
            semaphore: vk::VkSemaphore,
            fence: vk::VkFence,
            p_image_index: *mut u32,
        ) -> vk::VkResult {
            unsafe {
                let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                if let Some(res) = acquire_virtual_swapchain(
                    &state,
                    device,
                    swapchain,
                    timeout,
                    semaphore,
                    fence,
                    p_image_index,
                ) {
                    return res;
                }
                let Some(next_acquire) = state.acquire_next_image else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                next_acquire(device, swapchain, timeout, semaphore, fence, p_image_index)
            }
        }
    }

    ffi_fn! {
        on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
        unsafe extern "C" fn acquire_next_image2_khr(
            device: vk::VkDevice,
            p_acquire_info: *const vk::VkAcquireNextImageInfoKHR,
            p_image_index: *mut u32,
        ) -> vk::VkResult {
            unsafe {
                let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                if !p_acquire_info.is_null() {
                    let info = *p_acquire_info;
                    if let Some(res) = acquire_virtual_swapchain(
                        &state,
                        device,
                        info.swapchain,
                        info.timeout,
                        info.semaphore,
                        info.fence,
                        p_image_index,
                    ) {
                        return res;
                    }
                }
                let Some(next_acquire2) = state.acquire_next_image2 else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                next_acquire2(device, p_acquire_info, p_image_index)
            }
        }
    }

    ffi_fn! {
        on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
        unsafe extern "C" fn queue_submit(
            queue: vk::VkQueue,
            submit_count: u32,
            p_submits: *const vk::VkSubmitInfo,
            fence: vk::VkFence,
        ) -> vk::VkResult {
            unsafe {
                let Some(state) = devices().read().get(&dispatch_key(queue)).cloned() else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                let Some(next_submit) = state.queue_submit else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                if state.has_virtual_swapchain.load(Ordering::Acquire) {
                    let qlock = state.queue_lock(queue);
                    let _guard = qlock.lock();
                    next_submit(queue, submit_count, p_submits, fence)
                } else {
                    next_submit(queue, submit_count, p_submits, fence)
                }
            }
        }
    }

    ffi_fn! {
        on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
        unsafe extern "C" fn queue_submit2(
            queue: vk::VkQueue,
            submit_count: u32,
            p_submits: *const c_void,
            fence: vk::VkFence,
        ) -> vk::VkResult {
            unsafe {
                let Some(state) = devices().read().get(&dispatch_key(queue)).cloned() else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                let Some(next_submit2) = state.queue_submit2 else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                if state.has_virtual_swapchain.load(Ordering::Acquire) {
                    let qlock = state.queue_lock(queue);
                    let _guard = qlock.lock();
                    next_submit2(queue, submit_count, p_submits, fence)
                } else {
                    next_submit2(queue, submit_count, p_submits, fence)
                }
            }
        }
    }

    ffi_fn! {
        on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
        unsafe extern "C" fn queue_submit2_khr(
            queue: vk::VkQueue,
            submit_count: u32,
            p_submits: *const c_void,
            fence: vk::VkFence,
        ) -> vk::VkResult {
            unsafe {
                let Some(state) = devices().read().get(&dispatch_key(queue)).cloned() else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                let Some(next_submit2) = state.queue_submit2_khr else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                if state.has_virtual_swapchain.load(Ordering::Acquire) {
                    let qlock = state.queue_lock(queue);
                    let _guard = qlock.lock();
                    next_submit2(queue, submit_count, p_submits, fence)
                } else {
                    next_submit2(queue, submit_count, p_submits, fence)
                }
            }
        }
    }

    fn merge_present_result(acc: vk::VkResult, item: vk::VkResult) -> vk::VkResult {
        if acc < 0 {
            acc
        } else if item < 0 {
            item
        } else if acc == vk::VK_SUBOPTIMAL_KHR || item == vk::VK_SUBOPTIMAL_KHR {
            vk::VK_SUBOPTIMAL_KHR
        } else {
            vk::VK_SUCCESS
        }
    }

    ffi_fn! {
        on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
        unsafe extern "C" fn queue_present_khr(
            queue: vk::VkQueue,
            p_present_info: *const vk::VkPresentInfoKHR,
        ) -> vk::VkResult {
            unsafe {
                let Some(state) = devices().read().get(&dispatch_key(queue)).cloned() else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                let Some(next_present) = state.queue_present else {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                };
                if !state.capture_enabled || p_present_info.is_null() {
                    return next_present(queue, p_present_info);
                }
                let Some(funcs) = state.capture_funcs.as_ref() else {
                    return next_present(queue, p_present_info);
                };

                let present_info = *p_present_info;
                if present_info.swapchain_count == 0
                    || present_info.p_swapchains.is_null()
                    || present_info.p_image_indices.is_null()
                {
                    return next_present(queue, p_present_info);
                }

                // Partition batch into virtual vs real swapchains (fast path: swapchain_count == 1).
                let count = present_info.swapchain_count as usize;
                let mut virtual_items: Vec<(usize, vk::VkSwapchainKHR, usize)> = Vec::new();
                let mut real_indices: Vec<usize> = Vec::new();
                let queue_family = {
                    let inner = state.inner.lock();
                    for i in 0..count {
                        let sc = *present_info.p_swapchains.add(i);
                        let img_idx = *present_info.p_image_indices.add(i) as usize;
                        if matches!(inner.swapchains.get(&sc), Some(SwapchainEntry::Virtual(_))) {
                            virtual_items.push((i, sc, img_idx));
                        } else {
                            real_indices.push(i);
                        }
                    }
                    inner.queue_families.get(&(queue as usize)).copied().unwrap_or(0)
                };

                if !virtual_items.is_empty() {
                    let mut overall_res = vk::VK_SUCCESS;
                    let mut pace_ring: Option<Arc<PaceRing>> = None;
                    let mut orig_waits_consumed = false;
                    let mut carry_wait_sem: Option<vk::VkSemaphore> = None;
                    let has_real = !real_indices.is_empty();

                    for (v_pos, &(batch_i, sc, img_idx)) in virtual_items.iter().enumerate() {
                        let need_signal_sem = has_real || (v_pos + 1 < virtual_items.len());
                        let prep = {
                            let mut inner = state.inner.lock();
                            if let Some(SwapchainEntry::Virtual(vsc)) = inner.swapchains.get_mut(&sc) {
                                vsc.prepare_present(state.device(), funcs, img_idx, queue_family, queue)
                            } else {
                                None
                            }
                        };

                        let mut item_res = vk::VK_SUCCESS;
                        if let Some(prep) = prep {
                            let carried = if orig_waits_consumed { carry_wait_sem.take() } else { None };
                            let (wait_ptr, wait_cnt) = if !orig_waits_consumed {
                                (present_info.p_wait_semaphores, present_info.wait_semaphore_count)
                            } else if let Some(ref sem) = carried {
                                (sem as *const vk::VkSemaphore, 1)
                            } else {
                                (ptr::null(), 0)
                            };
                            let submit_res = {
                                let qlock = state.queue_lock(queue);
                                let _qguard = qlock.lock();
                                record_and_submit_present(
                                    state.device(),
                                    queue,
                                    funcs,
                                    &prep,
                                    wait_ptr,
                                    wait_cnt,
                                    need_signal_sem,
                                )
                            };
                            if submit_res.is_some() {
                                orig_waits_consumed = true;
                                if need_signal_sem {
                                    carry_wait_sem = Some(prep.done_semaphore);
                                }
                            } else {
                                item_res = vk::VK_ERROR_OUT_OF_DATE_KHR;
                            }

                            let mut inner = state.inner.lock();
                            let mut had_client = false;
                            {
                                let DeviceInner { swapchains, client, .. } = &mut *inner;
                                if let Some(SwapchainEntry::Virtual(vsc)) = swapchains.get_mut(&sc) {
                                    if let Some(client_ref) = client.as_mut() {
                                        had_client = true;
                                        vsc.finish_present(img_idx, submit_res, client_ref);
                                    } else {
                                        vsc.cancel_acquired(img_idx);
                                        if let Some((fd, _)) = submit_res
                                            && fd >= 0
                                        {
                                            libc::close(fd);
                                        }
                                        item_res = vk::VK_ERROR_OUT_OF_DATE_KHR;
                                    }
                                } else if let Some((fd, _)) = submit_res
                                    && fd >= 0
                                {
                                    libc::close(fd);
                                }
                            }
                            if had_client {
                                match drain_device_messages(&mut inner, state.local_mods.as_ref(), sc) {
                                    DrainOutcome::Ok => {
                                        if item_res >= 0
                                            && let Some(SwapchainEntry::Virtual(vsc)) =
                                                inner.swapchains.get(&sc)
                                            && vsc.is_suboptimal()
                                        {
                                            item_res = vk::VK_SUBOPTIMAL_KHR;
                                        }
                                    }
                                    DrainOutcome::OutOfDate { .. } | DrainOutcome::SocketDead => {
                                        item_res = vk::VK_ERROR_OUT_OF_DATE_KHR;
                                    }
                                }
                            }
                            if pace_ring.is_none() {
                                pace_ring = inner.client.as_ref().and_then(DmabufClient::pace_ring);
                            }
                        } else {
                            item_res = vk::VK_ERROR_OUT_OF_DATE_KHR;
                        }

                        if !present_info.p_results.is_null() {
                            *present_info.p_results.add(batch_i) = item_res;
                        }
                        overall_res = merge_present_result(overall_res, item_res);
                    }

                    // Mixed batch: forward any non-virtual swapchains to the ICD.
                    if has_real {
                        let real_scs: Vec<vk::VkSwapchainKHR> = real_indices
                            .iter()
                            .map(|&i| *present_info.p_swapchains.add(i))
                            .collect();
                        let real_imgs: Vec<u32> = real_indices
                            .iter()
                            .map(|&i| *present_info.p_image_indices.add(i))
                            .collect();
                        let mut real_results = vec![vk::VK_SUCCESS; real_indices.len()];
                        let mut sub_present = present_info;
                        sub_present.swapchain_count = real_scs.len() as u32;
                        sub_present.p_swapchains = real_scs.as_ptr();
                        sub_present.p_image_indices = real_imgs.as_ptr();
                        sub_present.p_results = if present_info.p_results.is_null() {
                            ptr::null_mut()
                        } else {
                            real_results.as_mut_ptr()
                        };
                        if let Some(ref sem) = carry_wait_sem {
                            sub_present.wait_semaphore_count = 1;
                            sub_present.p_wait_semaphores = sem;
                        } else if orig_waits_consumed {
                            sub_present.wait_semaphore_count = 0;
                            sub_present.p_wait_semaphores = ptr::null();
                        }
                        let real_res = {
                            let qlock = state.queue_lock(queue);
                            let _qguard = qlock.lock();
                            next_present(queue, &sub_present)
                        };
                        if !present_info.p_results.is_null() {
                            for (&orig_i, &r) in real_indices.iter().zip(real_results.iter()) {
                                *present_info.p_results.add(orig_i) = r;
                            }
                        }
                        overall_res = merge_present_result(overall_res, real_res);
                    }

                    if let Some(ring) = pace_ring {
                        state.pacer.lock().pace(&ring);
                    }
                    return overall_res;
                }

                let mut done_semaphore: Option<vk::VkSemaphore> = None;
                let mut dead_captures: Vec<SwapchainCapture> = Vec::new();
                let mut pace_ring: Option<Arc<PaceRing>> = None;
                let submit_qlock = state
                    .has_virtual_swapchain
                    .load(Ordering::Acquire)
                    .then(|| state.queue_lock(queue));
                {
                    let mut inner = state.inner.lock();
                    // Pick the first tracked real swapchain in this present batch.
                    let mut target: Option<(vk::VkSwapchainKHR, usize)> = None;
                    for i in 0..count {
                        let sc = *present_info.p_swapchains.add(i);
                        if matches!(inner.swapchains.get(&sc), Some(SwapchainEntry::Real(_))) {
                            let img_idx = *present_info.p_image_indices.add(i) as usize;
                            target = Some((sc, img_idx));
                            break;
                        }
                    }

                    if let Some((sc, img_idx)) = target {
                        if !inner.client_attempted {
                            inner.client_attempted = true;
                            inner.client = DmabufClient::connect();
                        }
                        let mut socket_dead = false;
                        {
                            let DeviceInner { swapchains, client, next_generation, .. } = &mut *inner;
                            if let (Some(client), Some(SwapchainEntry::Real(entry))) =
                                (client.as_mut(), swapchains.get_mut(&sc))
                            {
                                if entry.capture.is_none() && !entry.capture_failed {
                                    let generation = *next_generation;
                                    *next_generation = next_generation.wrapping_add(1).max(1);
                                    match SwapchainCapture::new(
                                        state.device(),
                                        funcs,
                                        &state.mem_props,
                                        &entry.meta,
                                        queue_family,
                                        generation,
                                        state.has_drm_modifier,
                                        state.has_external_fence_fd,
                                        state.local_mods.as_ref(),
                                        entry.force_linear,
                                        client,
                                    ) {
                                        Some(cap) => entry.capture = Some(cap),
                                        None => entry.capture_failed = true,
                                    }
                                }
                                let mut action = PresentAction::Keep;
                                if let Some(cap) = entry.capture.as_mut()
                                    && let Some(&swap_img) = entry.meta.images.get(img_idx)
                                {
                                    let (sem, act) = cap.on_present(
                                        state.device(),
                                        funcs,
                                        swap_img,
                                        &present_info,
                                        state.local_mods.as_ref(),
                                        client,
                                        |submit_info, fence| {
                                            let _qguard = submit_qlock.as_deref().map(Mutex::lock);
                                            (funcs.queue_submit)(queue, 1, submit_info, fence)
                                        },
                                    );
                                    done_semaphore = sem;
                                    action = act;
                                }
                                match action {
                                    PresentAction::Keep => {}
                                    PresentAction::RebuildLinear => {
                                        entry.force_linear = true;
                                        if let Some(cap) = entry.capture.take() {
                                            dead_captures.push(cap);
                                        }
                                    }
                                    PresentAction::UpgradeTiled => {
                                        if let Some(cap) = entry.capture.take() {
                                            dead_captures.push(cap);
                                        }
                                    }
                                }
                                socket_dead = client.is_dead();
                            }
                        }
                        if socket_dead {
                            inner.client = None;
                            for entry in inner.swapchains.values_mut() {
                                if let SwapchainEntry::Real(real) = entry {
                                    if let Some(cap) = real.capture.take() {
                                        dead_captures.push(cap);
                                    }
                                    real.capture_failed = true;
                                }
                            }
                        } else {
                            pace_ring = inner.client.as_ref().and_then(DmabufClient::pace_ring);
                        }
                    }
                }

                let call_next_present = |info: *const vk::VkPresentInfoKHR| {
                    if state.has_virtual_swapchain.load(Ordering::Acquire) {
                        let qlock = state.queue_lock(queue);
                        let _qguard = qlock.lock();
                        next_present(queue, info)
                    } else {
                        next_present(queue, info)
                    }
                };
                let res = if let Some(sem) = done_semaphore {
                    let mut modified = present_info;
                    modified.wait_semaphore_count = 1;
                    modified.p_wait_semaphores = &sem;
                    call_next_present(&modified)
                } else {
                    call_next_present(p_present_info)
                };
                for mut cap in dead_captures {
                    cap.destroy(state.device(), funcs);
                }
                if let Some(ring) = pace_ring {
                    state.pacer.lock().pace(&ring);
                }
                res
            }
        }
    }

    fn intercepted_device_proc(
        name: &CStr,
        capture_enabled: bool,
        state: Option<&DeviceState>,
    ) -> vk::PfnVkVoidFunction {
        if name == c"vkGetDeviceProcAddr" {
            return as_void_fn(peerparty_vkGetDeviceProcAddr as *const ());
        }
        if name == c"vkDestroyDevice" {
            return as_void_fn(destroy_device as *const ());
        }
        if !capture_enabled {
            return None;
        }
        if name == c"vkGetDeviceQueue" {
            return as_void_fn(get_device_queue as *const ());
        }
        if name == c"vkGetDeviceQueue2" {
            return as_void_fn(get_device_queue2 as *const ());
        }
        if name == c"vkCreateSwapchainKHR" {
            return as_void_fn(create_swapchain_khr as *const ());
        }
        if name == c"vkDestroySwapchainKHR" {
            return as_void_fn(destroy_swapchain_khr as *const ());
        }
        if name == c"vkGetSwapchainImagesKHR" {
            return as_void_fn(get_swapchain_images_khr as *const ());
        }
        if name == c"vkAcquireNextImageKHR" {
            return as_void_fn(acquire_next_image_khr as *const ());
        }
        if name == c"vkAcquireNextImage2KHR"
            && state.is_none_or(|s| s.acquire_next_image2.is_some())
        {
            return as_void_fn(acquire_next_image2_khr as *const ());
        }
        if name == c"vkQueuePresentKHR" {
            return as_void_fn(queue_present_khr as *const ());
        }
        if name == c"vkQueueSubmit" {
            return as_void_fn(queue_submit as *const ());
        }
        if name == c"vkQueueSubmit2" && state.is_none_or(|s| s.queue_submit2.is_some()) {
            return as_void_fn(queue_submit2 as *const ());
        }
        if name == c"vkQueueSubmit2KHR" && state.is_none_or(|s| s.queue_submit2_khr.is_some()) {
            return as_void_fn(queue_submit2_khr as *const ());
        }
        None
    }

    ffi_fn! {
        /// # Safety
        /// Called by the Khronos Vulkan loader per the `vkGetInstanceProcAddr` ABI contract.
        /// Prefixed so `LD_PRELOAD` of `libpeerparty_vk_layer.so` never collides with `libvulkan.so.1`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn peerparty_vkGetInstanceProcAddr(
            instance: vk::VkInstance,
            p_name: *const c_char,
        ) -> vk::PfnVkVoidFunction {
            unsafe {
                if p_name.is_null() {
                    return None;
                }
                let name = CStr::from_ptr(p_name);
                if name == c"vkGetInstanceProcAddr" {
                    return as_void_fn(peerparty_vkGetInstanceProcAddr as *const ());
                }
                if name == c"vkCreateInstance" {
                    return as_void_fn(create_instance as *const ());
                }
                if instance.is_null() {
                    return None;
                }
                if name == c"vkDestroyInstance" {
                    return as_void_fn(destroy_instance as *const ());
                }
                if name == c"vkCreateDevice" {
                    return as_void_fn(create_device as *const ());
                }
                if let Some(f) = intercepted_device_proc(name, is_layer_enabled(), None) {
                    return Some(f);
                }
                let next_gipa = instances().lock().get(&dispatch_key(instance)).map(|d| d.next_gipa)?;
                next_gipa(instance, p_name)
            }
        }
    }

    ffi_fn! {
        /// # Safety
        /// Called by the Khronos Vulkan loader per the `vkGetDeviceProcAddr` ABI contract.
        /// Prefixed so `LD_PRELOAD` of `libpeerparty_vk_layer.so` never collides with `libvulkan.so.1`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn peerparty_vkGetDeviceProcAddr(
            device: vk::VkDevice,
            p_name: *const c_char,
        ) -> vk::PfnVkVoidFunction {
            unsafe {
                if p_name.is_null() {
                    return None;
                }
                let name = CStr::from_ptr(p_name);
                if name == c"vkGetDeviceProcAddr" {
                    return as_void_fn(peerparty_vkGetDeviceProcAddr as *const ());
                }
                if device.is_null() {
                    return None;
                }
                let state = devices().read().get(&dispatch_key(device)).cloned()?;
                if let Some(f) = intercepted_device_proc(name, state.capture_enabled, Some(&state)) {
                    return Some(f);
                }
                (state.next_gdpa)(device, p_name)
            }
        }
    }

    ffi_fn! {
        on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
        /// # Safety
        /// Called by the Khronos Vulkan loader with a valid `VkNegotiateLayerInterface` pointer.
        /// Prefixed so `LD_PRELOAD` of `libpeerparty_vk_layer.so` never collides with `libvulkan.so.1`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn peerparty_vkNegotiateLoaderLayerInterfaceVersion(
            p_version_struct: *mut vk::VkNegotiateLayerInterface,
        ) -> vk::VkResult {
            unsafe {
                if p_version_struct.is_null() {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                }
                let v = &mut *p_version_struct;
                if v.s_type != vk::LAYER_NEGOTIATE_INTERFACE_STRUCT {
                    return vk::VK_ERROR_INITIALIZATION_FAILED;
                }
                if v.loader_layer_interface_version > vk::CURRENT_LOADER_LAYER_INTERFACE_VERSION {
                    v.loader_layer_interface_version = vk::CURRENT_LOADER_LAYER_INTERFACE_VERSION;
                }
                v.pfn_get_instance_proc_addr = Some(peerparty_vkGetInstanceProcAddr);
                v.pfn_get_device_proc_addr = Some(peerparty_vkGetDeviceProcAddr);
                v.pfn_get_physical_device_proc_addr = None;
                vk::VK_SUCCESS
            }
        }
    }

    #[cfg(test)]
    mod virtual_hook_tests {
        use super::*;
        use std::ffi::c_int;
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use peerparty_protocol::dmabuf::{DmabufMsg, DmabufRelease, DmabufSurfaceReject};
        use peerparty_protocol::frame_ring::SLOTS;

        use crate::ipc::send_msg_with_fds;

        static NEXT_PRESENT_CALLS: AtomicUsize = AtomicUsize::new(0);
        static NEXT_DESTROY_CALLS: AtomicUsize = AtomicUsize::new(0);
        static NEXT_CREATE_OLD_SC: AtomicUsize = AtomicUsize::new(usize::MAX);
        static COPY_IMAGE_CALLS: AtomicUsize = AtomicUsize::new(0);
        static SUBMIT_CALLS: AtomicUsize = AtomicUsize::new(0);
        static MOCK_HANDLE_SEQ: AtomicUsize = AtomicUsize::new(500);

        unsafe extern "C" fn mock_gdpa(_: vk::VkDevice, _: *const c_char) -> vk::PfnVkVoidFunction {
            None
        }
        unsafe extern "C" fn mock_next_create(
            _: vk::VkDevice,
            info: *const vk::VkSwapchainCreateInfoKHR,
            _: *const c_void,
            out: *mut vk::VkSwapchainKHR,
        ) -> vk::VkResult {
            NEXT_CREATE_OLD_SC.store(unsafe { (*info).old_swapchain } as usize, Ordering::SeqCst);
            unsafe { *out = 0x9999 };
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_next_destroy(
            _: vk::VkDevice,
            _: vk::VkSwapchainKHR,
            _: *const c_void,
        ) {
            NEXT_DESTROY_CALLS.fetch_add(1, Ordering::SeqCst);
        }
        unsafe extern "C" fn mock_next_present(
            _: vk::VkQueue,
            _: *const vk::VkPresentInfoKHR,
        ) -> vk::VkResult {
            NEXT_PRESENT_CALLS.fetch_add(1, Ordering::SeqCst);
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_create_image(
            _: vk::VkDevice,
            _: *const vk::VkImageCreateInfo,
            _: *const c_void,
            out: *mut vk::VkImage,
        ) -> vk::VkResult {
            unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_destroy_image(_: vk::VkDevice, _: vk::VkImage, _: *const c_void) {
        }
        unsafe extern "C" fn mock_get_reqs(
            _: vk::VkDevice,
            _: vk::VkImage,
            out: *mut vk::VkMemoryRequirements,
        ) {
            unsafe {
                *out = vk::VkMemoryRequirements {
                    size: 4096,
                    alignment: 64,
                    memory_type_bits: 1,
                };
            }
        }
        unsafe extern "C" fn mock_get_layout(
            _: vk::VkDevice,
            _: vk::VkImage,
            _: *const vk::VkImageSubresource,
            out: *mut vk::VkSubresourceLayout,
        ) {
            unsafe {
                *out = vk::VkSubresourceLayout {
                    offset: 0,
                    size: 1280 * 720 * 4,
                    row_pitch: 1280 * 4,
                    array_pitch: 0,
                    depth_pitch: 0,
                };
            }
        }
        unsafe extern "C" fn mock_alloc_mem(
            _: vk::VkDevice,
            _: *const vk::VkMemoryAllocateInfo,
            _: *const c_void,
            out: *mut vk::VkDeviceMemory,
        ) -> vk::VkResult {
            unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_free_mem(
            _: vk::VkDevice,
            _: vk::VkDeviceMemory,
            _: *const c_void,
        ) {
        }
        unsafe extern "C" fn mock_bind_mem(
            _: vk::VkDevice,
            _: vk::VkImage,
            _: vk::VkDeviceMemory,
            _: vk::VkDeviceSize,
        ) -> vk::VkResult {
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_get_mem_fd(
            _: vk::VkDevice,
            _: *const vk::VkMemoryGetFdInfoKHR,
            out: *mut c_int,
        ) -> vk::VkResult {
            let mut fds = [-1 as c_int; 2];
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            unsafe {
                libc::close(fds[1]);
                *out = fds[0];
            }
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_create_pool(
            _: vk::VkDevice,
            _: *const vk::VkCommandPoolCreateInfo,
            _: *const c_void,
            out: *mut vk::VkCommandPool,
        ) -> vk::VkResult {
            unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_destroy_pool(
            _: vk::VkDevice,
            _: vk::VkCommandPool,
            _: *const c_void,
        ) {
        }
        unsafe extern "C" fn mock_alloc_cmds(
            _: vk::VkDevice,
            info: *const vk::VkCommandBufferAllocateInfo,
            out: *mut vk::VkCommandBuffer,
        ) -> vk::VkResult {
            let count = unsafe { (*info).command_buffer_count } as usize;
            for i in 0..count {
                unsafe {
                    *out.add(i) =
                        MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as vk::VkCommandBuffer;
                }
            }
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_reset_cmd(
            _: vk::VkCommandBuffer,
            _: vk::VkFlags,
        ) -> vk::VkResult {
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_begin_cmd(
            _: vk::VkCommandBuffer,
            _: *const vk::VkCommandBufferBeginInfo,
        ) -> vk::VkResult {
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_end_cmd(_: vk::VkCommandBuffer) -> vk::VkResult {
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_barrier(
            _: vk::VkCommandBuffer,
            _: vk::VkFlags,
            _: vk::VkFlags,
            _: vk::VkFlags,
            _: u32,
            _: *const c_void,
            _: u32,
            _: *const c_void,
            _: u32,
            _: *const vk::VkImageMemoryBarrier,
        ) {
        }
        unsafe extern "C" fn mock_copy_image(
            _: vk::VkCommandBuffer,
            _: vk::VkImage,
            _: u32,
            _: vk::VkImage,
            _: u32,
            _: u32,
            _: *const vk::VkImageCopy,
        ) {
            COPY_IMAGE_CALLS.fetch_add(1, Ordering::SeqCst);
        }
        unsafe extern "C" fn mock_queue_submit(
            _: vk::VkQueue,
            _: u32,
            _: *const vk::VkSubmitInfo,
            _: vk::VkFence,
        ) -> vk::VkResult {
            SUBMIT_CALLS.fetch_add(1, Ordering::SeqCst);
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_create_fence(
            _: vk::VkDevice,
            _: *const vk::VkFenceCreateInfo,
            _: *const c_void,
            out: *mut vk::VkFence,
        ) -> vk::VkResult {
            unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_destroy_fence(_: vk::VkDevice, _: vk::VkFence, _: *const c_void) {
        }
        unsafe extern "C" fn mock_reset_fences(
            _: vk::VkDevice,
            _: u32,
            _: *const vk::VkFence,
        ) -> vk::VkResult {
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_get_fence_status(
            _: vk::VkDevice,
            _: vk::VkFence,
        ) -> vk::VkResult {
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_get_fence_fd(
            _: vk::VkDevice,
            _: *const vk::VkFenceGetFdInfoKHR,
            out: *mut c_int,
        ) -> vk::VkResult {
            unsafe { *out = -1 };
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_create_sem(
            _: vk::VkDevice,
            _: *const vk::VkSemaphoreCreateInfo,
            _: *const c_void,
            out: *mut vk::VkSemaphore,
        ) -> vk::VkResult {
            unsafe { *out = MOCK_HANDLE_SEQ.fetch_add(1, Ordering::Relaxed) as u64 };
            vk::VK_SUCCESS
        }
        unsafe extern "C" fn mock_destroy_sem(
            _: vk::VkDevice,
            _: vk::VkSemaphore,
            _: *const c_void,
        ) {
        }
        unsafe extern "C" fn mock_device_wait_idle(_: vk::VkDevice) -> vk::VkResult {
            vk::VK_SUCCESS
        }

        fn mock_capture_funcs() -> CaptureFuncs {
            CaptureFuncs {
                create_image: mock_create_image,
                destroy_image: mock_destroy_image,
                get_image_memory_requirements: mock_get_reqs,
                get_image_subresource_layout: mock_get_layout,
                get_image_drm_format_modifier_properties: None,
                allocate_memory: mock_alloc_mem,
                free_memory: mock_free_mem,
                bind_image_memory: mock_bind_mem,
                get_memory_fd: mock_get_mem_fd,
                create_command_pool: mock_create_pool,
                destroy_command_pool: mock_destroy_pool,
                allocate_command_buffers: mock_alloc_cmds,
                reset_command_buffer: mock_reset_cmd,
                begin_command_buffer: mock_begin_cmd,
                end_command_buffer: mock_end_cmd,
                cmd_pipeline_barrier: mock_barrier,
                cmd_copy_image: mock_copy_image,
                queue_submit: mock_queue_submit,
                create_fence: mock_create_fence,
                destroy_fence: mock_destroy_fence,
                reset_fences: mock_reset_fences,
                get_fence_status: mock_get_fence_status,
                get_fence_fd: Some(mock_get_fence_fd),
                create_semaphore: mock_create_sem,
                destroy_semaphore: mock_destroy_sem,
                device_wait_idle: mock_device_wait_idle,
            }
        }

        #[test]
        fn sanitize_old_swapchain_strips_only_virtual_handles() {
            let mut info = vk::VkSwapchainCreateInfoKHR {
                s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
                p_next: ptr::null(),
                flags: 0,
                surface: 1,
                min_image_count: 3,
                image_format: 44,
                image_color_space: 0,
                image_extent: vk::VkExtent2D {
                    width: 640,
                    height: 480,
                },
                image_array_layers: 1,
                image_usage: vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                image_sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
                queue_family_index_count: 0,
                p_queue_family_indices: ptr::null(),
                pre_transform: 0,
                composite_alpha: 0,
                present_mode: 0,
                clipped: vk::VK_TRUE,
                old_swapchain: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
            };
            assert_eq!(sanitize_old_swapchain(info, true).old_swapchain, 0);
            info.old_swapchain = 0x1234;
            assert_eq!(sanitize_old_swapchain(info, false).old_swapchain, 0x1234);
        }

        #[test]
        fn virtual_swapchain_end_to_end_acquire_present_timeout_and_fallback() {
            let (client_stream, host_stream) = UnixStream::pair().expect("pair");
            client_stream.set_nonblocking(true).expect("nonblocking");

            // Fake dispatchable handles: first word is the shared dispatch key.
            let dispatch_key_val: usize = 0xDEAD_BEEF_1234_5678;
            let mut fake_dev_obj: usize = dispatch_key_val;
            let mut fake_queue_obj: usize = dispatch_key_val;
            let fake_dev = (&mut fake_dev_obj as *mut usize).cast::<c_void>();
            let fake_queue = (&mut fake_queue_obj as *mut usize).cast::<c_void>();

            let mut mem_props = vk::VkPhysicalDeviceMemoryProperties {
                memory_type_count: 1,
                ..Default::default()
            };
            mem_props.memory_types[0].property_flags = vk::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;

            let mut inner = DeviceInner {
                queue_families: HashMap::new(),
                default_queue: Some((fake_queue, 0)),
                swapchains: HashMap::new(),
                surface_force_linear: HashMap::new(),
                client: Some(DmabufClient::from_stream(client_stream)),
                client_attempted: true,
                next_generation: 1,
                next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
            };
            inner.queue_families.insert(fake_queue as usize, 0);

            let state = Arc::new(DeviceState {
                device_handle: fake_dev as usize,
                next_gdpa: mock_gdpa,
                destroy_device: None,
                get_device_queue: None,
                get_device_queue2: None,
                create_swapchain: Some(mock_next_create),
                destroy_swapchain: Some(mock_next_destroy),
                get_swapchain_images: None,
                acquire_next_image: None,
                acquire_next_image2: None,
                queue_present: Some(mock_next_present),
                queue_submit: Some(mock_queue_submit),
                queue_submit2: None,
                queue_submit2_khr: None,
                capture_funcs: Some(mock_capture_funcs()),
                mem_props,
                local_mods: None,
                has_drm_modifier: false,
                has_external_fence_fd: true,
                capture_enabled: true,
                virtual_swapchain_enabled: true,
                has_virtual_swapchain: AtomicBool::new(false),
                client_connect_lock: Mutex::new(()),
                queue_submit_locks: RwLock::new(HashMap::new()),
                inner: Mutex::new(inner),
                pacer: Mutex::new(FramePacer::default()),
            });
            devices().write().insert(dispatch_key_val, state.clone());

            let next_present_before = NEXT_PRESENT_CALLS.load(Ordering::SeqCst);
            let next_destroy_before = NEXT_DESTROY_CALLS.load(Ordering::SeqCst);
            let copy_before = COPY_IMAGE_CALLS.load(Ordering::SeqCst);
            let submit_before = SUBMIT_CALLS.load(Ordering::SeqCst);

            let info = vk::VkSwapchainCreateInfoKHR {
                s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
                p_next: ptr::null(),
                flags: 0,
                surface: 0xABCD,
                min_image_count: 3,
                image_format: 44,
                image_color_space: 0,
                image_extent: vk::VkExtent2D {
                    width: 1280,
                    height: 720,
                },
                image_array_layers: 1,
                image_usage: vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                image_sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
                queue_family_index_count: 0,
                p_queue_family_indices: ptr::null(),
                pre_transform: 0,
                composite_alpha: 0,
                present_mode: 0,
                clipped: vk::VK_TRUE,
                old_swapchain: 0,
            };

            let mut sc: vk::VkSwapchainKHR = 0;
            assert_eq!(
                unsafe { create_swapchain_khr(fake_dev, &info, ptr::null(), &mut sc) },
                vk::VK_SUCCESS
            );
            assert_eq!(sc, VIRTUAL_SWAPCHAIN_HANDLE_BASE);

            // vkGetSwapchainImagesKHR returns SLOTS images.
            let mut count = 0u32;
            assert_eq!(
                unsafe { get_swapchain_images_khr(fake_dev, sc, &mut count, ptr::null_mut()) },
                vk::VK_SUCCESS
            );
            assert_eq!(count as usize, SLOTS);

            // Acquire & present all SLOTS slots via vkAcquireNextImageKHR / vkAcquireNextImage2KHR.
            for expected in 0..SLOTS as u32 {
                let mut idx = u32::MAX;
                if expected % 2 == 0 {
                    assert_eq!(
                        unsafe { acquire_next_image_khr(fake_dev, sc, 0, 0x11, 0x22, &mut idx) },
                        vk::VK_SUCCESS
                    );
                } else {
                    let acq_info = vk::VkAcquireNextImageInfoKHR {
                        s_type: vk::VK_STRUCTURE_TYPE_ACQUIRE_NEXT_IMAGE_INFO_KHR,
                        p_next: ptr::null(),
                        swapchain: sc,
                        timeout: 0,
                        semaphore: 0x33,
                        fence: 0,
                        device_mask: 1,
                    };
                    assert_eq!(
                        unsafe { acquire_next_image2_khr(fake_dev, &acq_info, &mut idx) },
                        vk::VK_SUCCESS
                    );
                }
                assert_eq!(idx, expected);

                let mut result = vk::VK_ERROR_INITIALIZATION_FAILED;
                let present_info = vk::VkPresentInfoKHR {
                    s_type: vk::VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
                    p_next: ptr::null(),
                    wait_semaphore_count: 0,
                    p_wait_semaphores: ptr::null(),
                    swapchain_count: 1,
                    p_swapchains: &sc,
                    p_image_indices: &idx,
                    p_results: &mut result,
                };
                assert_eq!(
                    unsafe { queue_present_khr(fake_queue, &present_info) },
                    vk::VK_SUCCESS
                );
                assert_eq!(result, vk::VK_SUCCESS);
            }

            // Zero next_present and zero vkCmdCopyImage calls on virtual swapchains!
            assert_eq!(
                NEXT_PRESENT_CALLS.load(Ordering::SeqCst),
                next_present_before
            );
            assert_eq!(COPY_IMAGE_CALLS.load(Ordering::SeqCst), copy_before);
            // Each acquire (signaling semaphore/fence) + each present submitted to the queue.
            assert!(SUBMIT_CALLS.load(Ordering::SeqCst) - submit_before >= SLOTS * 2);

            // All slots busy -> timeout == 0 returns VK_NOT_READY; short timeout returns VK_TIMEOUT.
            let mut idx = 0u32;
            assert_eq!(
                unsafe { acquire_next_image_khr(fake_dev, sc, 0, 0, 0, &mut idx) },
                vk::VK_NOT_READY
            );
            assert_eq!(
                unsafe { acquire_next_image_khr(fake_dev, sc, 2_000_000, 0, 0, &mut idx) },
                vk::VK_TIMEOUT
            );

            // Release slot 0 -> acquire succeeds again.
            send_msg_with_fds(
                host_stream.as_raw_fd(),
                &DmabufMsg::Release(DmabufRelease {
                    generation: 1,
                    slot: 0,
                })
                .encode(),
                &[],
            )
            .expect("send release");
            assert_eq!(
                unsafe { acquire_next_image_khr(fake_dev, sc, 5_000_000, 0, 0, &mut idx) },
                vk::VK_SUCCESS
            );
            assert_eq!(idx, 0);

            // SurfaceReject -> VK_ERROR_OUT_OF_DATE_KHR.
            send_msg_with_fds(
                host_stream.as_raw_fd(),
                &DmabufMsg::SurfaceReject(DmabufSurfaceReject {
                    generation: 1,
                    force_linear: true,
                })
                .encode(),
                &[],
            )
            .expect("send reject");
            assert_eq!(
                unsafe { acquire_next_image_khr(fake_dev, sc, 0, 0, 0, &mut idx) },
                vk::VK_ERROR_OUT_OF_DATE_KHR
            );

            // Creating an ineligible swapchain with old_swapchain = virtual handle must fall
            // back to next_create with old_swapchain stripped to 0!
            let mut fallback_info = info;
            fallback_info.image_array_layers = 2;
            fallback_info.old_swapchain = sc;
            let mut real_sc: vk::VkSwapchainKHR = 0;
            assert_eq!(
                unsafe {
                    create_swapchain_khr(fake_dev, &fallback_info, ptr::null(), &mut real_sc)
                },
                vk::VK_SUCCESS
            );
            assert_eq!(real_sc, 0x9999);
            assert_eq!(NEXT_CREATE_OLD_SC.load(Ordering::SeqCst), 0);

            // Destroying virtual swapchain must NOT call next_destroy.
            unsafe { destroy_swapchain_khr(fake_dev, sc, ptr::null()) };
            assert_eq!(
                NEXT_DESTROY_CALLS.load(Ordering::SeqCst),
                next_destroy_before
            );
            assert!(!state.has_virtual_swapchain.load(Ordering::Acquire));

            devices().write().remove(&dispatch_key_val);
        }

        #[test]
        fn multi_swapchain_drain_routes_releases_and_retires_replaced_swapchain() {
            let (client_stream, host_stream) = UnixStream::pair().expect("pair");
            client_stream.set_nonblocking(true).expect("nonblocking");

            let dispatch_key_val: usize = 0xCAFE_BABE_1234_5678;
            let mut fake_dev_obj: usize = dispatch_key_val;
            let mut fake_queue_obj: usize = dispatch_key_val;
            let fake_dev = (&mut fake_dev_obj as *mut usize).cast::<c_void>();
            let fake_queue = (&mut fake_queue_obj as *mut usize).cast::<c_void>();

            let mut mem_props = vk::VkPhysicalDeviceMemoryProperties {
                memory_type_count: 1,
                ..Default::default()
            };
            mem_props.memory_types[0].property_flags = vk::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;

            let mut inner = DeviceInner {
                queue_families: HashMap::new(),
                default_queue: Some((fake_queue, 0)),
                swapchains: HashMap::new(),
                surface_force_linear: HashMap::new(),
                client: Some(DmabufClient::from_stream(client_stream)),
                client_attempted: true,
                next_generation: 1,
                next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
            };
            inner.queue_families.insert(fake_queue as usize, 0);

            let state = Arc::new(DeviceState {
                device_handle: fake_dev as usize,
                next_gdpa: mock_gdpa,
                destroy_device: None,
                get_device_queue: None,
                get_device_queue2: None,
                create_swapchain: Some(mock_next_create),
                destroy_swapchain: Some(mock_next_destroy),
                get_swapchain_images: None,
                acquire_next_image: None,
                acquire_next_image2: None,
                queue_present: Some(mock_next_present),
                queue_submit: Some(mock_queue_submit),
                queue_submit2: None,
                queue_submit2_khr: None,
                capture_funcs: Some(mock_capture_funcs()),
                mem_props,
                local_mods: None,
                has_drm_modifier: false,
                has_external_fence_fd: true,
                capture_enabled: true,
                virtual_swapchain_enabled: true,
                has_virtual_swapchain: AtomicBool::new(false),
                client_connect_lock: Mutex::new(()),
                queue_submit_locks: RwLock::new(HashMap::new()),
                inner: Mutex::new(inner),
                pacer: Mutex::new(FramePacer::default()),
            });
            devices().write().insert(dispatch_key_val, state);

            let info = vk::VkSwapchainCreateInfoKHR {
                s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
                p_next: ptr::null(),
                flags: 0,
                surface: 0x1111,
                min_image_count: 3,
                image_format: 44,
                image_color_space: 0,
                image_extent: vk::VkExtent2D {
                    width: 640,
                    height: 360,
                },
                image_array_layers: 1,
                image_usage: vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                image_sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
                queue_family_index_count: 0,
                p_queue_family_indices: ptr::null(),
                pre_transform: 0,
                composite_alpha: 0,
                present_mode: 0,
                clipped: vk::VK_TRUE,
                old_swapchain: 0,
            };

            let mut sc1: vk::VkSwapchainKHR = 0;
            let mut sc2: vk::VkSwapchainKHR = 0;
            assert_eq!(
                unsafe { create_swapchain_khr(fake_dev, &info, ptr::null(), &mut sc1) },
                vk::VK_SUCCESS
            );
            let mut info2 = info;
            info2.surface = 0x2222;
            assert_eq!(
                unsafe { create_swapchain_khr(fake_dev, &info2, ptr::null(), &mut sc2) },
                vk::VK_SUCCESS
            );

            // Exhaust all SLOTS on sc2 (generation 2).
            for _ in 0..SLOTS {
                let mut idx = 0u32;
                assert_eq!(
                    unsafe { acquire_next_image_khr(fake_dev, sc2, 0, 0, 0, &mut idx) },
                    vk::VK_SUCCESS
                );
                let present_info = vk::VkPresentInfoKHR {
                    s_type: vk::VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
                    p_next: ptr::null(),
                    wait_semaphore_count: 0,
                    p_wait_semaphores: ptr::null(),
                    swapchain_count: 1,
                    p_swapchains: &sc2,
                    p_image_indices: &idx,
                    p_results: ptr::null_mut(),
                };
                assert_eq!(
                    unsafe { queue_present_khr(fake_queue, &present_info) },
                    vk::VK_SUCCESS
                );
            }
            let mut idx = 0u32;
            assert_eq!(
                unsafe { acquire_next_image_khr(fake_dev, sc2, 0, 0, 0, &mut idx) },
                vk::VK_NOT_READY
            );

            // Host sends Release for sc2 (generation 2, slot 0), but sc1 drains the socket first.
            send_msg_with_fds(
                host_stream.as_raw_fd(),
                &DmabufMsg::Release(DmabufRelease {
                    generation: 2,
                    slot: 0,
                })
                .encode(),
                &[],
            )
            .expect("send release");
            assert_eq!(
                unsafe { acquire_next_image_khr(fake_dev, sc1, 0, 0, 0, &mut idx) },
                vk::VK_SUCCESS
            );

            // sc2 MUST still see its Release and acquire slot 0 (not deadlock!).
            assert_eq!(
                unsafe { acquire_next_image_khr(fake_dev, sc2, 0, 0, 0, &mut idx) },
                vk::VK_SUCCESS
            );
            assert_eq!(idx, 0);

            // Replacing sc1 via old_swapchain retires sc1.
            let mut info3 = info;
            info3.old_swapchain = sc1;
            let mut sc3: vk::VkSwapchainKHR = 0;
            assert_eq!(
                unsafe { create_swapchain_khr(fake_dev, &info3, ptr::null(), &mut sc3) },
                vk::VK_SUCCESS
            );
            assert_eq!(
                unsafe { acquire_next_image_khr(fake_dev, sc1, 0, 0, 0, &mut idx) },
                vk::VK_ERROR_OUT_OF_DATE_KHR
            );

            unsafe {
                destroy_swapchain_khr(fake_dev, sc1, ptr::null());
                destroy_swapchain_khr(fake_dev, sc2, ptr::null());
                destroy_swapchain_khr(fake_dev, sc3, ptr::null());
            }
            devices().write().remove(&dispatch_key_val);
        }

        #[test]
        fn prepare_connected_client_drops_dead_client_and_create_swapchain_clears_stale_dead_client()
         {
            // 1. If the peer disconnects during the HostCaps wait, prepare_connected_client
            //    must discard the dead DmabufClient instead of storing it in DeviceInner.
            let (client_stream, host_stream) = UnixStream::pair().expect("pair");
            client_stream.set_nonblocking(true).expect("nonblocking");
            drop(host_stream);
            let client = DmabufClient::from_stream(client_stream);
            assert!(
                prepare_connected_client(Some(client), true, Duration::from_millis(200)).is_none(),
                "dead client after HostCaps wait must not be retained"
            );

            // 2. If DeviceInner already holds a dead client, create_swapchain_khr must clear
            //    inner.client to None and fall back cleanly to the real WSI swapchain.
            let (client_stream, host_stream) = UnixStream::pair().expect("pair");
            client_stream.set_nonblocking(true).expect("nonblocking");
            drop(host_stream);
            let mut dead_client = DmabufClient::from_stream(client_stream);
            dead_client.wait_for_host_caps(Duration::from_millis(50));
            assert!(dead_client.is_dead());

            let dispatch_key_val: usize = 0xDEAD_BEEF_CAFE_0423;
            let mut fake_dev_obj: usize = dispatch_key_val;
            let mut fake_queue_obj: usize = dispatch_key_val;
            let fake_dev = (&mut fake_dev_obj as *mut usize).cast::<c_void>();
            let fake_queue = (&mut fake_queue_obj as *mut usize).cast::<c_void>();

            let mut mem_props = vk::VkPhysicalDeviceMemoryProperties {
                memory_type_count: 1,
                ..Default::default()
            };
            mem_props.memory_types[0].property_flags = vk::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;

            let mut inner = DeviceInner {
                queue_families: HashMap::new(),
                default_queue: Some((fake_queue, 0)),
                swapchains: HashMap::new(),
                surface_force_linear: HashMap::new(),
                client: Some(dead_client),
                client_attempted: true,
                next_generation: 1,
                next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
            };
            inner.queue_families.insert(fake_queue as usize, 0);

            let state = Arc::new(DeviceState {
                device_handle: fake_dev as usize,
                next_gdpa: mock_gdpa,
                destroy_device: None,
                get_device_queue: None,
                get_device_queue2: None,
                create_swapchain: Some(mock_next_create),
                destroy_swapchain: Some(mock_next_destroy),
                get_swapchain_images: None,
                acquire_next_image: None,
                acquire_next_image2: None,
                queue_present: Some(mock_next_present),
                queue_submit: Some(mock_queue_submit),
                queue_submit2: None,
                queue_submit2_khr: None,
                capture_funcs: Some(mock_capture_funcs()),
                mem_props,
                local_mods: None,
                has_drm_modifier: false,
                has_external_fence_fd: true,
                capture_enabled: true,
                virtual_swapchain_enabled: true,
                has_virtual_swapchain: AtomicBool::new(false),
                client_connect_lock: Mutex::new(()),
                queue_submit_locks: RwLock::new(HashMap::new()),
                inner: Mutex::new(inner),
                pacer: Mutex::new(FramePacer::default()),
            });
            devices().write().insert(dispatch_key_val, state.clone());

            let info = vk::VkSwapchainCreateInfoKHR {
                s_type: vk::VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
                p_next: ptr::null(),
                flags: 0,
                surface: 0x3333,
                min_image_count: 3,
                image_format: 44,
                image_color_space: 0,
                image_extent: vk::VkExtent2D {
                    width: 640,
                    height: 360,
                },
                image_array_layers: 1,
                image_usage: vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                image_sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
                queue_family_index_count: 0,
                p_queue_family_indices: ptr::null(),
                pre_transform: 0,
                composite_alpha: 0,
                present_mode: 0,
                clipped: vk::VK_TRUE,
                old_swapchain: 0,
            };

            let mut sc: vk::VkSwapchainKHR = 0;
            assert_eq!(
                unsafe { create_swapchain_khr(fake_dev, &info, ptr::null(), &mut sc) },
                vk::VK_SUCCESS
            );
            assert!(
                sc != 0 && sc < VIRTUAL_SWAPCHAIN_HANDLE_BASE,
                "expected real WSI fallback"
            );
            assert!(
                state.inner.lock().client.is_none(),
                "stale dead DmabufClient must be cleared from DeviceInner"
            );

            devices().write().remove(&dispatch_key_val);
        }

        #[test]
        fn per_queue_submit_locks_do_not_serialize_distinct_queues() {
            let state = Arc::new(DeviceState {
                device_handle: 0,
                next_gdpa: mock_gdpa,
                destroy_device: None,
                get_device_queue: None,
                get_device_queue2: None,
                create_swapchain: None,
                destroy_swapchain: None,
                get_swapchain_images: None,
                acquire_next_image: None,
                acquire_next_image2: None,
                queue_present: None,
                queue_submit: None,
                queue_submit2: None,
                queue_submit2_khr: None,
                capture_funcs: None,
                mem_props: unsafe { std::mem::zeroed() },
                local_mods: None,
                has_drm_modifier: false,
                has_external_fence_fd: false,
                capture_enabled: true,
                virtual_swapchain_enabled: true,
                has_virtual_swapchain: AtomicBool::new(true),
                client_connect_lock: Mutex::new(()),
                queue_submit_locks: RwLock::new(HashMap::new()),
                inner: Mutex::new(DeviceInner {
                    queue_families: HashMap::new(),
                    default_queue: None,
                    swapchains: HashMap::new(),
                    surface_force_linear: HashMap::new(),
                    client: None,
                    client_attempted: false,
                    next_generation: 1,
                    next_virtual_handle: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
                }),
                pacer: Mutex::new(FramePacer::default()),
            });

            let q1 = 0x1001usize as vk::VkQueue;
            let q2 = 0x1002usize as vk::VkQueue;
            state.ensure_queue_lock(q1);
            state.ensure_queue_lock(q2);
            assert!(Arc::ptr_eq(&state.queue_lock(q1), &state.queue_lock(q1)));
            assert!(!Arc::ptr_eq(&state.queue_lock(q1), &state.queue_lock(q2)));

            // Two distinct queues can hold their submit locks concurrently without blocking.
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let s1 = Arc::clone(&state);
            let b1 = Arc::clone(&barrier);
            let t1 = std::thread::spawn(move || {
                let lock = s1.queue_lock(0x1001usize as vk::VkQueue);
                let _g = lock.lock();
                b1.wait();
            });
            {
                let lock = state.queue_lock(q2);
                let _g = lock.lock();
                barrier.wait();
            }
            t1.join().expect("queue 1 thread completed");

            // `with_all_queues_locked` drains active per-queue locks before running.
            let all_done = Arc::new(AtomicBool::new(false));
            let s2 = Arc::clone(&state);
            let done_clone = Arc::clone(&all_done);
            let q1_lock = state.queue_lock(q1);
            let q1_guard = q1_lock.lock();
            let t2 = std::thread::spawn(move || {
                s2.with_all_queues_locked(|| {
                    done_clone.store(true, Ordering::Release);
                });
            });
            std::thread::sleep(Duration::from_millis(20));
            assert!(
                !all_done.load(Ordering::Acquire),
                "with_all_queues_locked must wait for active per-queue lock"
            );
            drop(q1_guard);
            t2.join().expect("all-queues thread completed");
            assert!(all_done.load(Ordering::Acquire));
        }
    }
}

#[cfg(target_os = "linux")]
pub use gl::imp::{
    eglGetProcAddress, eglSwapBuffers, glXGetProcAddress, glXGetProcAddressARB, glXSwapBuffers,
};
#[cfg(target_os = "linux")]
pub use linux::{
    peerparty_vkGetDeviceProcAddr, peerparty_vkGetInstanceProcAddr,
    peerparty_vkNegotiateLoaderLayerInterfaceVersion,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_activation_requires_flag_and_socket_path() {
        assert!(!check_enabled(None, None));
        assert!(!check_enabled(Some("1"), None));
        assert!(!check_enabled(Some("1"), Some("")));
        assert!(!check_enabled(Some("1"), Some("   ")));
        assert!(!check_enabled(Some("0"), Some("/tmp/pp.sock")));
        assert!(!check_enabled(Some("true"), Some("/tmp/pp.sock")));
        assert!(check_enabled(Some("1"), Some("/tmp/pp.sock")));
        assert!(check_enabled(Some(" 1 "), Some("/run/user/1000/pp.sock")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn negotiate_loader_layer_interface_version_contract() {
        use std::ptr;

        assert_eq!(
            unsafe { peerparty_vkNegotiateLoaderLayerInterfaceVersion(ptr::null_mut()) },
            vk::VK_ERROR_INITIALIZATION_FAILED
        );

        let mut bad = vk::VkNegotiateLayerInterface {
            s_type: 999,
            p_next: ptr::null_mut(),
            loader_layer_interface_version: 2,
            pfn_get_instance_proc_addr: None,
            pfn_get_device_proc_addr: None,
            pfn_get_physical_device_proc_addr: None,
        };
        assert_eq!(
            unsafe { peerparty_vkNegotiateLoaderLayerInterfaceVersion(&mut bad) },
            vk::VK_ERROR_INITIALIZATION_FAILED
        );

        let mut iface = vk::VkNegotiateLayerInterface {
            s_type: vk::LAYER_NEGOTIATE_INTERFACE_STRUCT,
            p_next: ptr::null_mut(),
            loader_layer_interface_version: 3,
            pfn_get_instance_proc_addr: None,
            pfn_get_device_proc_addr: None,
            pfn_get_physical_device_proc_addr: None,
        };
        assert_eq!(
            unsafe { peerparty_vkNegotiateLoaderLayerInterfaceVersion(&mut iface) },
            vk::VK_SUCCESS
        );
        assert_eq!(
            iface.loader_layer_interface_version,
            vk::CURRENT_LOADER_LAYER_INTERFACE_VERSION
        );
        assert!(iface.pfn_get_instance_proc_addr.is_some());
        assert!(iface.pfn_get_device_proc_addr.is_some());
        assert!(iface.pfn_get_physical_device_proc_addr.is_none());

        assert!(
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkCreateInstance".as_ptr())
            }
            .is_some()
        );
        assert!(
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkGetInstanceProcAddr".as_ptr())
            }
            .is_some()
        );
        assert!(
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkDestroyInstance".as_ptr())
            }
            .is_none()
        );
        assert!(
            unsafe { peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkCreateDevice".as_ptr()) }
                .is_none()
        );
        assert!(
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkGetDeviceProcAddr".as_ptr())
            }
            .is_none()
        );
        assert!(
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkDestroyDevice".as_ptr())
            }
            .is_none()
        );
        assert!(
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkQueuePresentKHR".as_ptr())
            }
            .is_none()
        );
        assert!(
            unsafe {
                peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkCreateSwapchainKHR".as_ptr())
            }
            .is_none()
        );
        assert!(
            unsafe { peerparty_vkGetInstanceProcAddr(ptr::null_mut(), c"vkDoesNotExist".as_ptr()) }
                .is_none()
        );
        assert!(
            unsafe {
                peerparty_vkGetDeviceProcAddr(ptr::null_mut(), c"vkGetDeviceProcAddr".as_ptr())
            }
            .is_some()
        );
        assert!(
            unsafe { peerparty_vkGetDeviceProcAddr(ptr::null_mut(), c"vkDoesNotExist".as_ptr()) }
                .is_none()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mutex_recovers_after_panic() {
        let m = std::sync::Arc::new(linux::Mutex::new(1u32));
        let m2 = std::sync::Arc::clone(&m);
        assert!(
            std::thread::spawn(move || {
                let mut g = m2.lock();
                *g = 2;
                panic!("simulated panic while holding lock");
            })
            .join()
            .is_err()
        );
        assert_eq!(*m.lock(), 2);
    }
}
