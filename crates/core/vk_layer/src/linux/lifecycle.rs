//! Vulkan instance, device, and queue lifecycle hooks.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use peerparty_vk_proto::dmabuf::{DRM_FORMAT_MOD_INVALID, MAX_PLANES, RAW_VK_FORMATS};

use crate::capture::LocalModifierSupport;
use crate::ffi::{bounded_cstr, ffi_fn};
use crate::pace::FramePacer;
use crate::sync::Mutex;
use crate::virtual_swapchain::{VIRTUAL_SWAPCHAIN_HANDLE_BASE, is_virtual_swapchain_enabled};
use crate::{is_layer_enabled, vk};

use super::{
    DeviceInner, DeviceState, InstanceData, SwapchainEntry, clear_fast_queues_for_device, devices,
    dispatch_key, instances, load_capture_funcs, load_device_proc, load_instance_proc,
};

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

const MAX_PNEXT_CHAIN_DEPTH: usize = 64;

unsafe fn find_layer_instance_info(p_next: *const c_void) -> *mut vk::VkLayerInstanceCreateInfo {
    let mut cur = p_next.cast::<vk::VkBaseInStructure>();
    for _ in 0..MAX_PNEXT_CHAIN_DEPTH {
        if cur.is_null() {
            break;
        }
        // SAFETY: Caller supplies a valid Vulkan `pNext` chain; depth is bounded.
        let s_type = unsafe { (*cur).s_type };
        if s_type == vk::VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO {
            let info = cur.cast_mut().cast::<vk::VkLayerInstanceCreateInfo>();
            // SAFETY: `s_type` confirms the structure is `VkLayerInstanceCreateInfo`.
            if unsafe { (*info).function } == vk::VK_LAYER_LINK_INFO {
                return info;
            }
        }
        // SAFETY: `cur` is a non-null node in the `pNext` chain.
        cur = unsafe { (*cur).p_next };
    }
    ptr::null_mut()
}

unsafe fn find_layer_device_info(p_next: *const c_void) -> *mut vk::VkLayerDeviceCreateInfo {
    let mut cur = p_next.cast::<vk::VkBaseInStructure>();
    for _ in 0..MAX_PNEXT_CHAIN_DEPTH {
        if cur.is_null() {
            break;
        }
        // SAFETY: Caller supplies a valid Vulkan `pNext` chain; depth is bounded.
        let s_type = unsafe { (*cur).s_type };
        if s_type == vk::VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO {
            let info = cur.cast_mut().cast::<vk::VkLayerDeviceCreateInfo>();
            // SAFETY: `s_type` confirms the structure is `VkLayerDeviceCreateInfo`.
            if unsafe { (*info).function } == vk::VK_LAYER_LINK_INFO {
                return info;
            }
        }
        // SAFETY: `cur` is a non-null node in the `pNext` chain.
        cur = unsafe { (*cur).p_next };
    }
    ptr::null_mut()
}

unsafe fn query_device_extensions(
    enumerate: vk::PfnVkEnumerateDeviceExtensionProperties,
    phys_dev: vk::VkPhysicalDevice,
) -> Vec<String> {
    let mut count = 0u32;
    // SAFETY: Caller supplies a valid `phys_dev` and `enumerate` function pointer.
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
    // SAFETY: `props` has capacity for `count` elements.
    if unsafe { enumerate(phys_dev, ptr::null(), &mut count, props.as_mut_ptr()) } < 0 {
        return Vec::new();
    }
    props
        .iter()
        .take(count as usize)
        .filter_map(|p| {
            // SAFETY: Vulkan guarantees `extension_name` is NUL-terminated within `VK_MAX_EXTENSION_NAME_SIZE`.
            let cstr = unsafe { CStr::from_ptr(p.extension_name.as_ptr()) };
            cstr.to_str().ok().map(ToOwned::to_owned)
        })
        .collect()
}

fn ext_list_has(list: &[*const c_char], name: &CStr) -> bool {
    // SAFETY: Extension pointers originate from the application's `VkDeviceCreateInfo` or static C literals.
    list.iter()
        .any(|&p| unsafe { bounded_cstr(p, vk::VK_MAX_EXTENSION_NAME_SIZE) } == Some(name))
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
    // SAFETY: Caller supplies a valid `phys` and `get_props2`; `props2` and chained `id_props` live for the call.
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
        // SAFETY: Valid `phys`, `vk_format`, and `fmt_props2` out-parameter.
        unsafe { get_fmt2(phys, vk_format, &mut fmt_props2) };
        let count = (mod_list.drm_format_modifier_count as usize).min(256);
        if count == 0 {
            continue;
        }
        let mut entries = vec![vk::VkDrmFormatModifierPropertiesEXT::default(); count];
        mod_list.drm_format_modifier_count = count as u32;
        mod_list.p_drm_format_modifier_properties = entries.as_mut_ptr();
        // SAFETY: `entries` has room for `count` modifier property records.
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
            // SAFETY: `img_info` and `img_props2` (with their chained structs) are live stack variables.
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
    pub(super) unsafe extern "C" fn create_instance(
        p_create_info: *const vk::VkInstanceCreateInfo,
        p_allocator: *const c_void,
        p_instance: *mut vk::VkInstance,
    ) -> vk::VkResult {
        // SAFETY: Caller satisfies the `vkCreateInstance` Vulkan layer ABI contract.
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
                    destroy_surface: load_instance_proc(next_gipa, inst, c"vkDestroySurfaceKHR"),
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
                    get_phys_mem_props2: load_instance_proc(
                        next_gipa,
                        inst,
                        c"vkGetPhysicalDeviceMemoryProperties2",
                    ),
                    get_phys_mem_props2_khr: load_instance_proc(
                        next_gipa,
                        inst,
                        c"vkGetPhysicalDeviceMemoryProperties2KHR",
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
    pub(super) unsafe extern "C" fn destroy_instance(
        instance: vk::VkInstance,
        p_allocator: *const c_void,
    ) {
        // SAFETY: Caller satisfies the `vkDestroyInstance` Vulkan ABI contract.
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
    pub(super) unsafe extern "C" fn destroy_surface_khr(
        instance: vk::VkInstance,
        surface: vk::VkSurfaceKHR,
        p_allocator: *const c_void,
    ) {
        // SAFETY: Caller satisfies the `vkDestroySurfaceKHR` Vulkan ABI contract.
        unsafe {
            if instance.is_null() {
                return;
            }
            let key = dispatch_key(instance);
            let next = instances().lock().get(&key).and_then(|d| d.destroy_surface);
            if surface != 0 {
                let active_devices: Vec<Arc<DeviceState>> =
                    devices().read().values().cloned().collect();
                for state in active_devices {
                    state.inner.lock().surface_force_linear.remove(&surface);
                }
            }
            if let Some(destroy) = next {
                destroy(instance, surface, p_allocator);
            }
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn get_physical_device_memory_properties2(
        physical_device: vk::VkPhysicalDevice,
        p_memory_properties: *mut vk::VkPhysicalDeviceMemoryProperties2,
    ) {
        // SAFETY: Caller satisfies the `vkGetPhysicalDeviceMemoryProperties2` Vulkan ABI contract.
        unsafe {
            if physical_device.is_null() {
                return;
            }
            let key = dispatch_key(physical_device);
            let next = instances()
                .lock()
                .get(&key)
                .and_then(|d| d.get_phys_mem_props2.or(d.get_phys_mem_props2_khr));
            if let Some(f) = next {
                f(physical_device, p_memory_properties);
                crate::vram::clamp_vulkan_budget(p_memory_properties);
            }
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn get_physical_device_memory_properties2_khr(
        physical_device: vk::VkPhysicalDevice,
        p_memory_properties: *mut vk::VkPhysicalDeviceMemoryProperties2,
    ) {
        // SAFETY: Caller satisfies the `vkGetPhysicalDeviceMemoryProperties2KHR` Vulkan ABI contract.
        unsafe {
            if physical_device.is_null() {
                return;
            }
            let key = dispatch_key(physical_device);
            let next = instances()
                .lock()
                .get(&key)
                .and_then(|d| d.get_phys_mem_props2_khr.or(d.get_phys_mem_props2));
            if let Some(f) = next {
                f(physical_device, p_memory_properties);
                crate::vram::clamp_vulkan_budget(p_memory_properties);
            }
        }
    }
}

struct DeviceStateInit {
    dev: vk::VkDevice,
    key: usize,
    next_gdpa: vk::PfnVkGetDeviceProcAddr,
    mem_props: vk::VkPhysicalDeviceMemoryProperties,
    local_mods: Option<LocalModifierSupport>,
    has_drm_modifier: bool,
    has_external_fence_fd: bool,
    capture_funcs: Option<crate::capture::CaptureFuncs>,
    capture_enabled: bool,
}

unsafe fn build_device_state(init: DeviceStateInit) -> Arc<DeviceState> {
    let DeviceStateInit {
        dev,
        key,
        next_gdpa,
        mem_props,
        local_mods,
        has_drm_modifier,
        has_external_fence_fd,
        capture_funcs,
        capture_enabled,
    } = init;
    // SAFETY: `dev` is a live `VkDevice` and `next_gdpa` is its chained `vkGetDeviceProcAddr`.
    unsafe {
        Arc::new(DeviceState {
            device_handle: dev as usize,
            dispatch_key: key,
            next_gdpa,
            destroy_device: load_device_proc(next_gdpa, dev, c"vkDestroyDevice"),
            get_device_queue: load_device_proc(next_gdpa, dev, c"vkGetDeviceQueue"),
            get_device_queue2: load_device_proc(next_gdpa, dev, c"vkGetDeviceQueue2"),
            create_swapchain: load_device_proc(next_gdpa, dev, c"vkCreateSwapchainKHR"),
            destroy_swapchain: load_device_proc(next_gdpa, dev, c"vkDestroySwapchainKHR"),
            get_swapchain_images: load_device_proc(next_gdpa, dev, c"vkGetSwapchainImagesKHR"),
            acquire_next_image: load_device_proc(next_gdpa, dev, c"vkAcquireNextImageKHR"),
            acquire_next_image2: load_device_proc(next_gdpa, dev, c"vkAcquireNextImage2KHR"),
            release_swapchain_images_ext: load_device_proc(
                next_gdpa,
                dev,
                c"vkReleaseSwapchainImagesEXT",
            ),
            release_swapchain_images_khr: load_device_proc(
                next_gdpa,
                dev,
                c"vkReleaseSwapchainImagesKHR",
            ),
            wait_for_present_khr: load_device_proc(next_gdpa, dev, c"vkWaitForPresentKHR"),
            wait_for_present2_khr: load_device_proc(next_gdpa, dev, c"vkWaitForPresent2KHR"),
            set_swapchain_present_timing_queue_size_ext: load_device_proc(
                next_gdpa,
                dev,
                c"vkSetSwapchainPresentTimingQueueSizeEXT",
            ),
            get_swapchain_timing_properties_ext: load_device_proc(
                next_gdpa,
                dev,
                c"vkGetSwapchainTimingPropertiesEXT",
            ),
            get_swapchain_time_domain_properties_ext: load_device_proc(
                next_gdpa,
                dev,
                c"vkGetSwapchainTimeDomainPropertiesEXT",
            ),
            get_past_presentation_timing_ext: load_device_proc(
                next_gdpa,
                dev,
                c"vkGetPastPresentationTimingEXT",
            ),
            get_calibrated_timestamps_khr: load_device_proc(
                next_gdpa,
                dev,
                c"vkGetCalibratedTimestampsKHR",
            ),
            get_calibrated_timestamps_ext: load_device_proc(
                next_gdpa,
                dev,
                c"vkGetCalibratedTimestampsEXT",
            ),
            set_hdr_metadata_ext: load_device_proc(next_gdpa, dev, c"vkSetHdrMetadataEXT"),
            set_latency_sleep_mode_nv: load_device_proc(next_gdpa, dev, c"vkSetLatencySleepModeNV"),
            set_latency_marker_nv: load_device_proc(next_gdpa, dev, c"vkSetLatencyMarkerNV"),
            latency_sleep_nv: load_device_proc(next_gdpa, dev, c"vkLatencySleepNV"),
            get_latency_timings_nv: load_device_proc(next_gdpa, dev, c"vkGetLatencyTimingsNV"),
            signal_semaphore: load_device_proc(next_gdpa, dev, c"vkSignalSemaphore")
                .or_else(|| load_device_proc(next_gdpa, dev, c"vkSignalSemaphoreKHR")),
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
        })
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn create_device(
        physical_device: vk::VkPhysicalDevice,
        p_create_info: *const vk::VkDeviceCreateInfo,
        p_allocator: *const c_void,
        p_device: *mut vk::VkDevice,
    ) -> vk::VkResult {
        // SAFETY: Caller satisfies the `vkCreateDevice` Vulkan layer ABI contract.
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
                let state = build_device_state(DeviceStateInit {
                    dev,
                    key,
                    next_gdpa,
                    mem_props,
                    local_mods,
                    has_drm_modifier,
                    has_external_fence_fd,
                    capture_funcs,
                    capture_enabled,
                });
                devices().write().insert(key, state);
            }
            res
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn destroy_device(device: vk::VkDevice, p_allocator: *const c_void) {
        // SAFETY: Caller satisfies the `vkDestroyDevice` Vulkan ABI contract.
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
                state.set_has_virtual_swapchain(false);
                if let Some(funcs) = state.capture_funcs.as_ref()
                    && (!drained.is_empty() || !drained_virtual.is_empty())
                {
                    state.with_all_queues_locked(|| {
                        for mut cap in drained {
                            cap.destroy(device, funcs);
                        }
                        for mut vsc in drained_virtual {
                            vsc.destroy(device, funcs);
                        }
                    });
                }
                clear_fast_queues_for_device(key);
                if let Some(destroy) = state.destroy_device {
                    destroy(device, p_allocator);
                }
            }
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn get_device_queue(
        device: vk::VkDevice,
        queue_family_index: u32,
        queue_index: u32,
        p_queue: *mut vk::VkQueue,
    ) {
        // SAFETY: Caller satisfies the `vkGetDeviceQueue` Vulkan ABI contract.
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
    pub(super) unsafe extern "C" fn get_device_queue2(
        device: vk::VkDevice,
        p_queue_info: *const vk::VkDeviceQueueInfo2,
        p_queue: *mut vk::VkQueue,
    ) {
        // SAFETY: Caller satisfies the `vkGetDeviceQueue2` Vulkan ABI contract.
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
