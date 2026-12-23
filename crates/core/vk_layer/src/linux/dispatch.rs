//! Vulkan loader negotiation and proc-address dispatch entry points.

use std::ffi::{CStr, c_char};

use crate::ffi::{MAX_CSTR_NAME_BYTES, bounded_cstr, ffi_fn};
use crate::{is_layer_enabled, vk};

use super::lifecycle::{
    create_device, create_instance, destroy_device, destroy_instance, destroy_surface_khr,
    get_device_queue, get_device_queue2, get_physical_device_memory_properties2,
    get_physical_device_memory_properties2_khr,
};
use super::swapchain::{
    acquire_next_image_khr, acquire_next_image2_khr, create_swapchain_khr, destroy_swapchain_khr,
    get_calibrated_timestamps_ext, get_calibrated_timestamps_khr, get_latency_timings_nv,
    get_past_presentation_timing_ext, get_swapchain_images_khr,
    get_swapchain_time_domain_properties_ext, get_swapchain_timing_properties_ext,
    latency_sleep_nv, queue_present_khr, queue_submit, queue_submit2, queue_submit2_khr,
    release_swapchain_images_ext, release_swapchain_images_khr, set_hdr_metadata_ext,
    set_latency_marker_nv, set_latency_sleep_mode_nv, set_swapchain_present_timing_queue_size_ext,
    wait_for_present_khr, wait_for_present2_khr,
};
use super::{DeviceState, as_void_fn, devices, dispatch_key, instances};

pub(super) fn intercepted_device_proc(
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
    if name == c"vkAcquireNextImage2KHR" && state.is_none_or(|s| s.acquire_next_image2.is_some()) {
        return as_void_fn(acquire_next_image2_khr as *const ());
    }
    if name == c"vkReleaseSwapchainImagesEXT"
        && state.is_none_or(|s| s.release_swapchain_images_ext.is_some())
    {
        return as_void_fn(release_swapchain_images_ext as *const ());
    }
    if name == c"vkReleaseSwapchainImagesKHR"
        && state.is_none_or(|s| s.release_swapchain_images_khr.is_some())
    {
        return as_void_fn(release_swapchain_images_khr as *const ());
    }
    if name == c"vkWaitForPresentKHR" && state.is_none_or(|s| s.wait_for_present_khr.is_some()) {
        return as_void_fn(wait_for_present_khr as *const ());
    }
    if name == c"vkWaitForPresent2KHR" && state.is_none_or(|s| s.wait_for_present2_khr.is_some()) {
        return as_void_fn(wait_for_present2_khr as *const ());
    }
    if name == c"vkSetSwapchainPresentTimingQueueSizeEXT"
        && state.is_none_or(|s| s.set_swapchain_present_timing_queue_size_ext.is_some())
    {
        return as_void_fn(set_swapchain_present_timing_queue_size_ext as *const ());
    }
    if name == c"vkGetSwapchainTimingPropertiesEXT"
        && state.is_none_or(|s| s.get_swapchain_timing_properties_ext.is_some())
    {
        return as_void_fn(get_swapchain_timing_properties_ext as *const ());
    }
    if name == c"vkGetSwapchainTimeDomainPropertiesEXT"
        && state.is_none_or(|s| s.get_swapchain_time_domain_properties_ext.is_some())
    {
        return as_void_fn(get_swapchain_time_domain_properties_ext as *const ());
    }
    if name == c"vkGetPastPresentationTimingEXT"
        && state.is_none_or(|s| s.get_past_presentation_timing_ext.is_some())
    {
        return as_void_fn(get_past_presentation_timing_ext as *const ());
    }
    if name == c"vkGetCalibratedTimestampsKHR"
        && state.is_none_or(|s| s.get_calibrated_timestamps_khr.is_some())
    {
        return as_void_fn(get_calibrated_timestamps_khr as *const ());
    }
    if name == c"vkGetCalibratedTimestampsEXT"
        && state.is_none_or(|s| s.get_calibrated_timestamps_ext.is_some())
    {
        return as_void_fn(get_calibrated_timestamps_ext as *const ());
    }
    if name == c"vkSetHdrMetadataEXT" && state.is_none_or(|s| s.set_hdr_metadata_ext.is_some()) {
        return as_void_fn(set_hdr_metadata_ext as *const ());
    }
    if name == c"vkSetLatencySleepModeNV"
        && state.is_none_or(|s| s.set_latency_sleep_mode_nv.is_some())
    {
        return as_void_fn(set_latency_sleep_mode_nv as *const ());
    }
    if name == c"vkSetLatencyMarkerNV" && state.is_none_or(|s| s.set_latency_marker_nv.is_some()) {
        return as_void_fn(set_latency_marker_nv as *const ());
    }
    if name == c"vkLatencySleepNV" && state.is_none_or(|s| s.latency_sleep_nv.is_some()) {
        return as_void_fn(latency_sleep_nv as *const ());
    }
    if name == c"vkGetLatencyTimingsNV" && state.is_none_or(|s| s.get_latency_timings_nv.is_some())
    {
        return as_void_fn(get_latency_timings_nv as *const ());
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

pub(super) unsafe fn resolve_instance_device_proc(
    instance: vk::VkInstance,
    p_name: *const c_char,
    name: &CStr,
    capture_enabled: bool,
    next_gipa: vk::PfnVkGetInstanceProcAddr,
) -> vk::PfnVkVoidFunction {
    // SAFETY: Caller passes a valid `instance`, NUL-terminated `p_name`, and chained `next_gipa`.
    let next = unsafe { next_gipa(instance, p_name) };
    if next.is_some()
        && let Some(f) = intercepted_device_proc(name, capture_enabled, None)
    {
        return Some(f);
    }
    next
}

ffi_fn! {
    /// Resolves Vulkan instance and intercepted device entry points for this layer.
    ///
    /// # Safety
    /// Called by the Khronos Vulkan loader per the `vkGetInstanceProcAddr` ABI contract.
    /// Prefixed so `LD_PRELOAD` of `libpeerparty_vk_layer.so` never collides with `libvulkan.so.1`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn peerparty_vkGetInstanceProcAddr(
        instance: vk::VkInstance,
        p_name: *const c_char,
    ) -> vk::PfnVkVoidFunction {
        // SAFETY: Caller satisfies the `vkGetInstanceProcAddr` ABI contract; `p_name` is read with `bounded_cstr`.
        unsafe {
            let name = bounded_cstr(p_name, MAX_CSTR_NAME_BYTES)?;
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
            if name == c"vkDestroySurfaceKHR"
                && instances()
                    .lock()
                    .get(&dispatch_key(instance))
                    .is_some_and(|d| d.destroy_surface.is_some())
            {
                return as_void_fn(destroy_surface_khr as *const ());
            }
            if name == c"vkCreateDevice" {
                return as_void_fn(create_device as *const ());
            }
            if name == c"vkGetPhysicalDeviceMemoryProperties2"
                && crate::vram::vram_share().is_some()
                && instances()
                    .lock()
                    .get(&dispatch_key(instance))
                    .is_some_and(|d| d.get_phys_mem_props2.is_some())
            {
                return as_void_fn(get_physical_device_memory_properties2 as *const ());
            }
            if name == c"vkGetPhysicalDeviceMemoryProperties2KHR"
                && crate::vram::vram_share().is_some()
                && instances()
                    .lock()
                    .get(&dispatch_key(instance))
                    .is_some_and(|d| d.get_phys_mem_props2_khr.is_some())
            {
                return as_void_fn(get_physical_device_memory_properties2_khr as *const ());
            }
            let next_gipa = instances().lock().get(&dispatch_key(instance)).map(|d| d.next_gipa)?;
            resolve_instance_device_proc(instance, p_name, name, is_layer_enabled(), next_gipa)
        }
    }
}

ffi_fn! {
    /// Resolves Vulkan device entry points intercepted by this layer.
    ///
    /// # Safety
    /// Called by the Khronos Vulkan loader per the `vkGetDeviceProcAddr` ABI contract.
    /// Prefixed so `LD_PRELOAD` of `libpeerparty_vk_layer.so` never collides with `libvulkan.so.1`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn peerparty_vkGetDeviceProcAddr(
        device: vk::VkDevice,
        p_name: *const c_char,
    ) -> vk::PfnVkVoidFunction {
        // SAFETY: Caller satisfies the `vkGetDeviceProcAddr` ABI contract; `p_name` is read with `bounded_cstr`.
        unsafe {
            let name = bounded_cstr(p_name, MAX_CSTR_NAME_BYTES)?;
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
    /// Negotiates the Vulkan loader-layer interface version and registers proc-address hooks.
    ///
    /// # Safety
    /// Called by the Khronos Vulkan loader with a valid `VkNegotiateLayerInterface` pointer.
    /// Prefixed so `LD_PRELOAD` of `libpeerparty_vk_layer.so` never collides with `libvulkan.so.1`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn peerparty_vkNegotiateLoaderLayerInterfaceVersion(
        p_version_struct: *mut vk::VkNegotiateLayerInterface,
    ) -> vk::VkResult {
        // SAFETY: Nullness is checked below; when non-null, caller guarantees a valid writable `VkNegotiateLayerInterface`.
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
