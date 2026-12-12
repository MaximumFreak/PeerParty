//! Native Linux Vulkan implicit capture layer (`libpeerparty_vk_layer.so`) for
//! PeerParty's zero-copy DMA-BUF split-screen frame sharing.
//!
//! When `PEERPARTY_VK_LAYER=1` and `PEERPARTY_DMABUF_SOCK` are set, the layer intercepts
//! swapchain creation and presentation to copy each presented frame into a ring of
//! DMA-BUF-exported linear `VkImage`s and hand them to the Linux host compositor over a
//! Unix domain socket (`SCM_RIGHTS`). When inactive or on any error, every hook fails
//! open as a transparent pass-through and never panics across C FFI.

#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

pub(crate) mod vk;

#[cfg(target_os = "linux")]
mod capture;
#[cfg(target_os = "linux")]
mod ipc;
#[cfg(target_os = "linux")]
mod pace;

use peerparty_protocol::env;

fn check_enabled(vk_layer: Option<&str>, dmabuf_sock: Option<&str>) -> bool {
    vk_layer.is_some_and(|v| v.trim() == "1")
        && dmabuf_sock.is_some_and(|s| !s.trim().is_empty())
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
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr;
    use std::sync::{Arc, MutexGuard, OnceLock};

    use peerparty_protocol::dmabuf::{
        DRM_FORMAT_MOD_INVALID, MAX_PLANES, RAW_VK_FORMATS, vk_color_space_to_dxgi,
        vk_format_to_dxgi,
    };

    /// Non-poisoning mutex wrapper so a caught panic inside a Vulkan entry point
    /// cannot permanently poison layer state for the rest of the game session.
    pub(super) struct Mutex<T>(std::sync::Mutex<T>);

    impl<T> Mutex<T> {
        pub(super) const fn new(v: T) -> Self {
            Self(std::sync::Mutex::new(v))
        }

        pub(super) fn lock(&self) -> MutexGuard<'_, T> {
            self.0.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    use crate::capture::{
        CaptureFuncs, LocalModifierSupport, PresentAction, SwapchainCapture, SwapchainMeta,
    };
    use crate::ipc::DmabufClient;
    use crate::pace::{FramePacer, PaceRing};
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

    struct SwapchainEntry {
        meta: SwapchainMeta,
        capture: Option<SwapchainCapture>,
        capture_failed: bool,
        force_linear: bool,
    }

    struct DeviceInner {
        queue_families: HashMap<usize, u32>,
        swapchains: HashMap<vk::VkSwapchainKHR, SwapchainEntry>,
        client: Option<DmabufClient>,
        client_attempted: bool,
        next_generation: u32,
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
        queue_present: Option<vk::PfnVkQueuePresentKHR>,
        capture_funcs: Option<CaptureFuncs>,
        mem_props: vk::VkPhysicalDeviceMemoryProperties,
        local_mods: Option<LocalModifierSupport>,
        has_drm_modifier: bool,
        has_external_fence_fd: bool,
        capture_enabled: bool,
        inner: Mutex<DeviceInner>,
        pacer: Mutex<FramePacer>,
    }

    impl DeviceState {
        #[inline]
        fn device(&self) -> vk::VkDevice {
            self.device_handle as vk::VkDevice
        }
    }

    // Raw Vulkan handles inside `SwapchainCapture` (`VkCommandBuffer`) are only accessed
    // while holding `DeviceState::inner`.
    unsafe impl Send for DeviceInner {}

    static INSTANCES: OnceLock<Mutex<HashMap<usize, InstanceData>>> = OnceLock::new();
    static DEVICES: OnceLock<Mutex<HashMap<usize, Arc<DeviceState>>>> = OnceLock::new();

    fn instances() -> &'static Mutex<HashMap<usize, InstanceData>> {
        INSTANCES.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn devices() -> &'static Mutex<HashMap<usize, Arc<DeviceState>>> {
        DEVICES.get_or_init(|| Mutex::new(HashMap::new()))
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
        if unsafe { enumerate(phys_dev, ptr::null(), &mut count, ptr::null_mut()) } != vk::VK_SUCCESS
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
        list.iter().any(|&p| !p.is_null() && unsafe { CStr::from_ptr(p) } == name)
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
            for entry in entries.iter().take(mod_list.drm_format_modifier_count as usize) {
                let m = entry.drm_format_modifier;
                let planes = entry.drm_format_modifier_plane_count;
                if m == DRM_FORMAT_MOD_INVALID
                    || !(1..=MAX_PLANES as u32).contains(&planes)
                    || (entry.drm_format_modifier_tiling_features & need_features) != need_features
                {
                    continue;
                }
                let mod_info = vk::VkPhysicalDeviceImageDrmFormatModifierInfoEXT {
                    s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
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
                    && (ext_props.external_memory_properties.external_memory_features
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

    unsafe extern "C" fn create_instance(
        p_create_info: *const vk::VkInstanceCreateInfo,
        p_allocator: *const c_void,
        p_instance: *mut vk::VkInstance,
    ) -> vk::VkResult {
        catch_unwind(AssertUnwindSafe(|| unsafe {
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
        }))
        .unwrap_or(vk::VK_ERROR_INITIALIZATION_FAILED)
    }

    unsafe extern "C" fn destroy_instance(
        instance: vk::VkInstance,
        p_allocator: *const c_void,
    ) {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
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
        }));
    }

    unsafe extern "C" fn create_device(
        physical_device: vk::VkPhysicalDevice,
        p_create_info: *const vk::VkDeviceCreateInfo,
        p_allocator: *const c_void,
        p_device: *mut vk::VkDevice,
    ) -> vk::VkResult {
        catch_unwind(AssertUnwindSafe(|| unsafe {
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

            let layer_active = is_layer_enabled();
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
                    queue_present: load_device_proc(next_gdpa, dev, c"vkQueuePresentKHR"),
                    capture_funcs,
                    mem_props,
                    local_mods,
                    has_drm_modifier,
                    has_external_fence_fd,
                    capture_enabled,
                    inner: Mutex::new(DeviceInner {
                        queue_families: HashMap::new(),
                        swapchains: HashMap::new(),
                        client: None,
                        client_attempted: false,
                        next_generation: 1,
                    }),
                    pacer: Mutex::new(FramePacer::default()),
                });
                devices().lock().insert(key, state);
            }
            res
        }))
        .unwrap_or(vk::VK_ERROR_INITIALIZATION_FAILED)
    }

    unsafe extern "C" fn destroy_device(device: vk::VkDevice, p_allocator: *const c_void) {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            if device.is_null() {
                return;
            }
            let key = dispatch_key(device);
            let state = devices().lock().remove(&key);
            if let Some(state) = state {
                let mut drained = Vec::new();
                {
                    let mut inner = state.inner.lock();
                    for (_, mut entry) in inner.swapchains.drain() {
                        if let Some(cap) = entry.capture.take() {
                            drained.push(cap);
                        }
                    }
                    inner.client = None;
                }
                if let Some(funcs) = state.capture_funcs.as_ref() {
                    for mut cap in drained {
                        cap.destroy(device, funcs);
                    }
                }
                if let Some(destroy) = state.destroy_device {
                    destroy(device, p_allocator);
                }
            }
        }));
    }

    unsafe extern "C" fn get_device_queue(
        device: vk::VkDevice,
        queue_family_index: u32,
        queue_index: u32,
        p_queue: *mut vk::VkQueue,
    ) {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            let state = devices().lock().get(&dispatch_key(device)).cloned();
            if let Some(state) = state {
                if let Some(f) = state.get_device_queue {
                    f(device, queue_family_index, queue_index, p_queue);
                }
                if !p_queue.is_null() && !(*p_queue).is_null() {
                    state.inner.lock().queue_families.insert(*p_queue as usize, queue_family_index);
                }
            }
        }));
    }

    unsafe extern "C" fn get_device_queue2(
        device: vk::VkDevice,
        p_queue_info: *const vk::VkDeviceQueueInfo2,
        p_queue: *mut vk::VkQueue,
    ) {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            let state = devices().lock().get(&dispatch_key(device)).cloned();
            if let Some(state) = state {
                if let Some(f) = state.get_device_queue2 {
                    f(device, p_queue_info, p_queue);
                }
                if !p_queue_info.is_null() && !p_queue.is_null() && !(*p_queue).is_null() {
                    let family = (*p_queue_info).queue_family_index;
                    state.inner.lock().queue_families.insert(*p_queue as usize, family);
                }
            }
        }));
    }

    unsafe extern "C" fn create_swapchain_khr(
        device: vk::VkDevice,
        p_create_info: *const vk::VkSwapchainCreateInfoKHR,
        p_allocator: *const c_void,
        p_swapchain: *mut vk::VkSwapchainKHR,
    ) -> vk::VkResult {
        catch_unwind(AssertUnwindSafe(|| unsafe {
            let Some(state) = devices().lock().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            let Some(next_create) = state.create_swapchain else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if p_create_info.is_null() || p_swapchain.is_null() || !state.capture_enabled {
                return next_create(device, p_create_info, p_allocator, p_swapchain);
            }

            let orig = *p_create_info;
            let format_ok = vk_format_to_dxgi(orig.image_format).is_some();
            let mut added_transfer_src = false;
            let res = if format_ok && (orig.image_usage & vk::VK_IMAGE_USAGE_TRANSFER_SRC_BIT) == 0
            {
                let mut modified = orig;
                modified.image_usage |= vk::VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
                added_transfer_src = true;
                let r = next_create(device, &modified, p_allocator, p_swapchain);
                if r != vk::VK_SUCCESS {
                    added_transfer_src = false;
                    next_create(device, p_create_info, p_allocator, p_swapchain)
                } else {
                    r
                }
            } else {
                next_create(device, p_create_info, p_allocator, p_swapchain)
            };

            let can_copy = format_ok
                && ((orig.image_usage & vk::VK_IMAGE_USAGE_TRANSFER_SRC_BIT) != 0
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
                        width: orig.image_extent.width,
                        height: orig.image_extent.height,
                        vk_format: orig.image_format,
                        color_space: vk_color_space_to_dxgi(orig.image_color_space),
                        images,
                    };
                    state.inner.lock().swapchains.insert(
                        swapchain,
                        SwapchainEntry {
                            meta,
                            capture: None,
                            capture_failed: false,
                            force_linear: false,
                        },
                    );
                }
            }
            res
        }))
        .unwrap_or(vk::VK_ERROR_INITIALIZATION_FAILED)
    }

    unsafe extern "C" fn destroy_swapchain_khr(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_allocator: *const c_void,
    ) {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            let Some(state) = devices().lock().get(&dispatch_key(device)).cloned() else {
                return;
            };
            let removed = state.inner.lock().swapchains.remove(&swapchain);
            if let Some(mut entry) = removed
                && let Some(mut cap) = entry.capture.take()
                && let Some(funcs) = state.capture_funcs.as_ref()
            {
                cap.destroy(device, funcs);
            }
            if let Some(destroy) = state.destroy_swapchain {
                destroy(device, swapchain, p_allocator);
            }
        }));
    }

    unsafe extern "C" fn queue_present_khr(
        queue: vk::VkQueue,
        p_present_info: *const vk::VkPresentInfoKHR,
    ) -> vk::VkResult {
        catch_unwind(AssertUnwindSafe(|| unsafe {
            let Some(state) = devices().lock().get(&dispatch_key(queue)).cloned() else {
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

            let mut done_semaphore: Option<vk::VkSemaphore> = None;
            let mut dead_captures: Vec<SwapchainCapture> = Vec::new();
            let mut pace_ring: Option<Arc<PaceRing>> = None;
            {
                let mut inner = state.inner.lock();
                let queue_family = inner.queue_families.get(&(queue as usize)).copied().unwrap_or(0);
                // Pick the first tracked swapchain in this present batch.
                let mut target: Option<(vk::VkSwapchainKHR, usize)> = None;
                for i in 0..present_info.swapchain_count as usize {
                    let sc = *present_info.p_swapchains.add(i);
                    if inner.swapchains.contains_key(&sc) {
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
                        if let (Some(client), Some(entry)) = (client.as_mut(), swapchains.get_mut(&sc))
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
                                    queue,
                                    funcs,
                                    swap_img,
                                    &present_info,
                                    state.local_mods.as_ref(),
                                    client,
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
                            if let Some(cap) = entry.capture.take() {
                                dead_captures.push(cap);
                            }
                            entry.capture_failed = true;
                        }
                    } else {
                        pace_ring = inner.client.as_ref().and_then(DmabufClient::pace_ring);
                    }
                }
            }

            let res = if let Some(sem) = done_semaphore {
                let mut modified = present_info;
                modified.wait_semaphore_count = 1;
                modified.p_wait_semaphores = &sem;
                next_present(queue, &modified)
            } else {
                next_present(queue, p_present_info)
            };
            for mut cap in dead_captures {
                cap.destroy(state.device(), funcs);
            }
            if let Some(ring) = pace_ring {
                state.pacer.lock().pace(&ring);
            }
            res
        }))
        .unwrap_or(vk::VK_ERROR_INITIALIZATION_FAILED)
    }

    fn intercepted_device_proc(name: &CStr, capture_enabled: bool) -> vk::PfnVkVoidFunction {
        if name == c"vkGetDeviceProcAddr" {
            return as_void_fn(vkGetDeviceProcAddr as *const ());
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
        if name == c"vkQueuePresentKHR" {
            return as_void_fn(queue_present_khr as *const ());
        }
        None
    }

    /// # Safety
    /// Called by the Khronos Vulkan loader per the `vkGetInstanceProcAddr` ABI contract.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn vkGetInstanceProcAddr(
        instance: vk::VkInstance,
        p_name: *const c_char,
    ) -> vk::PfnVkVoidFunction {
        catch_unwind(AssertUnwindSafe(|| unsafe {
            if p_name.is_null() {
                return None;
            }
            let name = CStr::from_ptr(p_name);
            if name == c"vkGetInstanceProcAddr" {
                return as_void_fn(vkGetInstanceProcAddr as *const ());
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
            if let Some(f) = intercepted_device_proc(name, is_layer_enabled()) {
                return Some(f);
            }
            let next_gipa = instances().lock().get(&dispatch_key(instance)).map(|d| d.next_gipa)?;
            next_gipa(instance, p_name)
        }))
        .unwrap_or(None)
    }

    /// # Safety
    /// Called by the Khronos Vulkan loader per the `vkGetDeviceProcAddr` ABI contract.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn vkGetDeviceProcAddr(
        device: vk::VkDevice,
        p_name: *const c_char,
    ) -> vk::PfnVkVoidFunction {
        catch_unwind(AssertUnwindSafe(|| unsafe {
            if p_name.is_null() {
                return None;
            }
            let name = CStr::from_ptr(p_name);
            if name == c"vkGetDeviceProcAddr" {
                return as_void_fn(vkGetDeviceProcAddr as *const ());
            }
            if device.is_null() {
                return None;
            }
            let state = devices().lock().get(&dispatch_key(device)).cloned()?;
            if let Some(f) = intercepted_device_proc(name, state.capture_enabled) {
                return Some(f);
            }
            (state.next_gdpa)(device, p_name)
        }))
        .unwrap_or(None)
    }

    /// # Safety
    /// Called by the Khronos Vulkan loader with a valid `VkNegotiateLayerInterface` pointer.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn vkNegotiateLoaderLayerInterfaceVersion(
        p_version_struct: *mut vk::VkNegotiateLayerInterface,
    ) -> vk::VkResult {
        catch_unwind(AssertUnwindSafe(|| unsafe {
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
            v.pfn_get_instance_proc_addr = Some(vkGetInstanceProcAddr);
            v.pfn_get_device_proc_addr = Some(vkGetDeviceProcAddr);
            v.pfn_get_physical_device_proc_addr = None;
            vk::VK_SUCCESS
        }))
        .unwrap_or(vk::VK_ERROR_INITIALIZATION_FAILED)
    }
}

#[cfg(target_os = "linux")]
pub use linux::{
    vkGetDeviceProcAddr, vkGetInstanceProcAddr, vkNegotiateLoaderLayerInterfaceVersion,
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
            unsafe { vkNegotiateLoaderLayerInterfaceVersion(ptr::null_mut()) },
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
            unsafe { vkNegotiateLoaderLayerInterfaceVersion(&mut bad) },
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
            unsafe { vkNegotiateLoaderLayerInterfaceVersion(&mut iface) },
            vk::VK_SUCCESS
        );
        assert_eq!(
            iface.loader_layer_interface_version,
            vk::CURRENT_LOADER_LAYER_INTERFACE_VERSION
        );
        assert!(iface.pfn_get_instance_proc_addr.is_some());
        assert!(iface.pfn_get_device_proc_addr.is_some());
        assert!(iface.pfn_get_physical_device_proc_addr.is_none());

        assert!(unsafe { vkGetInstanceProcAddr(ptr::null_mut(), c"vkCreateInstance".as_ptr()) }.is_some());
        assert!(unsafe { vkGetInstanceProcAddr(ptr::null_mut(), c"vkGetInstanceProcAddr".as_ptr()) }.is_some());
        assert!(unsafe { vkGetInstanceProcAddr(ptr::null_mut(), c"vkDestroyInstance".as_ptr()) }.is_none());
        assert!(unsafe { vkGetInstanceProcAddr(ptr::null_mut(), c"vkCreateDevice".as_ptr()) }.is_none());
        assert!(unsafe { vkGetInstanceProcAddr(ptr::null_mut(), c"vkGetDeviceProcAddr".as_ptr()) }.is_none());
        assert!(unsafe { vkGetInstanceProcAddr(ptr::null_mut(), c"vkDestroyDevice".as_ptr()) }.is_none());
        assert!(unsafe { vkGetInstanceProcAddr(ptr::null_mut(), c"vkQueuePresentKHR".as_ptr()) }.is_none());
        assert!(unsafe { vkGetInstanceProcAddr(ptr::null_mut(), c"vkCreateSwapchainKHR".as_ptr()) }.is_none());
        assert!(unsafe { vkGetInstanceProcAddr(ptr::null_mut(), c"vkDoesNotExist".as_ptr()) }.is_none());
        assert!(unsafe { vkGetDeviceProcAddr(ptr::null_mut(), c"vkGetDeviceProcAddr".as_ptr()) }.is_some());
        assert!(unsafe { vkGetDeviceProcAddr(ptr::null_mut(), c"vkDoesNotExist".as_ptr()) }.is_none());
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
