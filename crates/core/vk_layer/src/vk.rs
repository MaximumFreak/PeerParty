//! Raw `#[repr(C)]` Vulkan types, constants, and Khronos loader layer interface structs
//! used by PeerParty's native Linux Vulkan DMA-BUF capture layer.
//!
//! Shared Vulkan types, constants, structs, and PFN aliases live in
//! `peerparty_vk_proto::vk_ffi`; this module adds only the Khronos loader-layer handshake
//! types specific to `libpeerparty_vk_layer.so`.

use std::ffi::{c_char, c_void};

#[expect(
    unused_imports,
    reason = "re-exports shared vk_ffi surface across Linux targets and tests"
)]
pub use peerparty_vk_proto::vk_ffi::{
    PfnVkAcquireNextImage2KHR, PfnVkAcquireNextImageKHR, PfnVkAllocateCommandBuffers,
    PfnVkAllocateMemory, PfnVkBeginCommandBuffer, PfnVkBindImageMemory, PfnVkCmdCopyImage,
    PfnVkCmdPipelineBarrier, PfnVkCreateCommandPool, PfnVkCreateDevice, PfnVkCreateFence,
    PfnVkCreateImage, PfnVkCreateInstance, PfnVkCreateSemaphore, PfnVkCreateSwapchainKHR,
    PfnVkDestroyCommandPool, PfnVkDestroyDevice, PfnVkDestroyFence, PfnVkDestroyImage,
    PfnVkDestroyInstance, PfnVkDestroySemaphore, PfnVkDestroySwapchainKHR, PfnVkDeviceWaitIdle,
    PfnVkEndCommandBuffer, PfnVkEnumerateDeviceExtensionProperties, PfnVkEnumeratePhysicalDevices,
    PfnVkFreeMemory, PfnVkGetCalibratedTimestampsKHR, PfnVkGetDeviceProcAddr, PfnVkGetDeviceQueue,
    PfnVkGetDeviceQueue2, PfnVkGetFenceFdKHR, PfnVkGetFenceStatus,
    PfnVkGetImageDrmFormatModifierPropertiesEXT, PfnVkGetImageMemoryRequirements,
    PfnVkGetImageSubresourceLayout, PfnVkGetInstanceProcAddr, PfnVkGetLatencyTimingsNV,
    PfnVkGetMemoryFdKHR, PfnVkGetPastPresentationTimingEXT,
    PfnVkGetPhysicalDeviceExternalSemaphoreProperties, PfnVkGetPhysicalDeviceFormatProperties2,
    PfnVkGetPhysicalDeviceImageFormatProperties2, PfnVkGetPhysicalDeviceMemoryProperties,
    PfnVkGetPhysicalDeviceMemoryProperties2, PfnVkGetPhysicalDeviceProperties2,
    PfnVkGetSemaphoreFdKHR, PfnVkGetSwapchainImagesKHR, PfnVkGetSwapchainTimeDomainPropertiesEXT,
    PfnVkGetSwapchainTimingPropertiesEXT, PfnVkLatencySleepNV, PfnVkQueuePresentKHR,
    PfnVkQueueSubmit, PfnVkQueueSubmit2, PfnVkReleaseSwapchainImagesEXT, PfnVkResetCommandBuffer,
    PfnVkResetFences, PfnVkSetHdrMetadataEXT, PfnVkSetLatencyMarkerNV, PfnVkSetLatencySleepModeNV,
    PfnVkSetSwapchainPresentTimingQueueSizeEXT, PfnVkSignalSemaphore, PfnVkVoidFunction,
    PfnVkWaitForPresent2KHR, PfnVkWaitForPresentKHR, VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
    VK_ACCESS_MEMORY_READ_BIT, VK_ACCESS_MEMORY_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT,
    VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_TRANSFER_READ_BIT, VK_ACCESS_TRANSFER_WRITE_BIT,
    VK_BUFFER_USAGE_INDEX_BUFFER_BIT, VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
    VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, VK_COMMAND_BUFFER_LEVEL_PRIMARY,
    VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT, VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
    VK_ERROR_INITIALIZATION_FAILED, VK_ERROR_OUT_OF_DATE_KHR,
    VK_EXTERNAL_FENCE_HANDLE_TYPE_SYNC_FD_BIT, VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT,
    VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT, VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT,
    VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT, VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT,
    VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT,
    VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT,
    VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT, VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
    VK_FENCE_CREATE_SIGNALED_BIT, VK_FORMAT_A2B10G10R10_UNORM_PACK32, VK_FORMAT_B8G8R8A8_SRGB,
    VK_FORMAT_B8G8R8A8_UNORM, VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT,
    VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT, VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT,
    VK_FORMAT_FEATURE_TRANSFER_DST_BIT, VK_FORMAT_R8G8B8A8_UNORM, VK_FORMAT_R16G16B16A16_SFLOAT,
    VK_FORMAT_R32G32_SFLOAT, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_ASPECT_MEMORY_PLANE_0_BIT_EXT,
    VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
    VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
    VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_UNDEFINED,
    VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT, VK_IMAGE_TILING_LINEAR, VK_IMAGE_TYPE_2D,
    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_IMAGE_USAGE_SAMPLED_BIT, VK_IMAGE_USAGE_STORAGE_BIT,
    VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_INCOMPLETE,
    VK_INDEX_TYPE_UINT32, VK_MAX_EXTENSION_NAME_SIZE, VK_MAX_MEMORY_HEAPS, VK_MAX_MEMORY_TYPES,
    VK_MEMORY_HEAP_DEVICE_LOCAL_BIT, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
    VK_MEMORY_PROPERTY_HOST_CACHED_BIT, VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, VK_NOT_READY, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
    VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
    VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
    VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
    VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, VK_QUEUE_FAMILY_EXTERNAL,
    VK_QUEUE_FAMILY_IGNORED, VK_SAMPLE_COUNT_1_BIT, VK_SEMAPHORE_IMPORT_TEMPORARY_BIT,
    VK_SEMAPHORE_TYPE_TIMELINE, VK_SEMAPHORE_WAIT_ANY_BIT, VK_SHARING_MODE_CONCURRENT,
    VK_SHARING_MODE_EXCLUSIVE, VK_STRUCTURE_TYPE_ACQUIRE_NEXT_IMAGE_INFO_KHR,
    VK_STRUCTURE_TYPE_APPLICATION_INFO, VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER,
    VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
    VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
    VK_STRUCTURE_TYPE_DEVICE_GROUP_PRESENT_INFO_KHR, VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
    VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT,
    VK_STRUCTURE_TYPE_EXPORT_FENCE_CREATE_INFO, VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,
    VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO,
    VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES,
    VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
    VK_STRUCTURE_TYPE_EXTERNAL_SEMAPHORE_PROPERTIES, VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
    VK_STRUCTURE_TYPE_FENCE_GET_FD_INFO_KHR, VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2,
    VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
    VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT,
    VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT,
    VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT,
    VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2,
    VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR,
    VK_STRUCTURE_TYPE_IMPORT_MEMORY_WIN32_HANDLE_INFO_KHR,
    VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_FD_INFO_KHR,
    VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_WIN32_HANDLE_INFO_KHR,
    VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,
    VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO,
    VK_STRUCTURE_TYPE_MEMORY_FD_PROPERTIES_KHR, VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR,
    VK_STRUCTURE_TYPE_MEMORY_WIN32_HANDLE_PROPERTIES_KHR,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_SEMAPHORE_INFO,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, VK_STRUCTURE_TYPE_PRESENT_ID_2_KHR,
    VK_STRUCTURE_TYPE_PRESENT_ID_KHR, VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
    VK_STRUCTURE_TYPE_PRESENT_REGIONS_KHR, VK_STRUCTURE_TYPE_PRESENT_TIMES_INFO_GOOGLE,
    VK_STRUCTURE_TYPE_PRESENT_TIMINGS_INFO_EXT,
    VK_STRUCTURE_TYPE_RELEASE_SWAPCHAIN_IMAGES_INFO_EXT, VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
    VK_STRUCTURE_TYPE_SEMAPHORE_GET_FD_INFO_KHR, VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
    VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
    VK_STRUCTURE_TYPE_SUBMIT_INFO, VK_STRUCTURE_TYPE_SWAPCHAIN_CALIBRATED_TIMESTAMP_INFO_EXT,
    VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
    VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT,
    VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_MODE_INFO_EXT,
    VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO,
    VK_STRUCTURE_TYPE_WIN32_SURFACE_CREATE_INFO_KHR, VK_SUBOPTIMAL_KHR, VK_SUCCESS,
    VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR, VK_SWAPCHAIN_CREATE_PRESENT_ID_2_BIT_KHR,
    VK_SWAPCHAIN_CREATE_PRESENT_TIMING_BIT_EXT, VK_SWAPCHAIN_CREATE_PRESENT_WAIT_2_BIT_KHR,
    VK_SWAPCHAIN_CREATE_PROTECTED_BIT_KHR, VK_SWAPCHAIN_CREATE_SPLIT_INSTANCE_BIND_REGIONS_BIT_KHR,
    VK_TIMEOUT, VK_TRUE, VkAcquireNextImageInfoKHR, VkApplicationInfo, VkBaseInStructure,
    VkBaseOutStructure, VkBool32, VkCalibratedTimestampInfoKHR, VkColorSpaceKHR, VkCommandBuffer,
    VkCommandBufferAllocateInfo, VkCommandBufferBeginInfo, VkCommandPool, VkCommandPoolCreateInfo,
    VkDevice, VkDeviceCreateInfo, VkDeviceMemory, VkDeviceQueueCreateInfo, VkDeviceQueueInfo2,
    VkDeviceSize, VkDrmFormatModifierPropertiesEXT, VkDrmFormatModifierPropertiesListEXT,
    VkExportFenceCreateInfo, VkExportMemoryAllocateInfo, VkExportSemaphoreCreateInfo,
    VkExtensionProperties, VkExtent2D, VkExtent3D, VkExternalImageFormatProperties,
    VkExternalMemoryImageCreateInfo, VkExternalMemoryProperties, VkExternalSemaphoreProperties,
    VkFence, VkFenceCreateInfo, VkFenceGetFdInfoKHR, VkFlags, VkFormat, VkFormatProperties,
    VkFormatProperties2, VkGetLatencyMarkerInfoNV, VkHdrMetadataEXT, VkImage, VkImageCopy,
    VkImageCreateInfo, VkImageDrmFormatModifierExplicitCreateInfoEXT,
    VkImageDrmFormatModifierListCreateInfoEXT, VkImageDrmFormatModifierPropertiesEXT,
    VkImageFormatListCreateInfo, VkImageFormatProperties, VkImageFormatProperties2,
    VkImageMemoryBarrier, VkImageSubresource, VkImageSubresourceLayers, VkImageSubresourceRange,
    VkImportMemoryFdInfoKHR, VkImportSemaphoreFdInfoKHR, VkInstance, VkInstanceCreateInfo,
    VkLatencySleepInfoNV, VkMemoryAllocateInfo, VkMemoryDedicatedAllocateInfo,
    VkMemoryFdPropertiesKHR, VkMemoryGetFdInfoKHR, VkMemoryHeap, VkMemoryRequirements,
    VkMemoryType, VkOffset3D, VkPastPresentationTimingInfoEXT,
    VkPastPresentationTimingPropertiesEXT, VkPhysicalDevice,
    VkPhysicalDeviceExternalImageFormatInfo, VkPhysicalDeviceExternalSemaphoreInfo,
    VkPhysicalDeviceIDProperties, VkPhysicalDeviceImageDrmFormatModifierInfoEXT,
    VkPhysicalDeviceImageFormatInfo2, VkPhysicalDeviceMemoryBudgetPropertiesEXT,
    VkPhysicalDeviceMemoryProperties, VkPhysicalDeviceMemoryProperties2,
    VkPhysicalDeviceProperties2, VkPresentIdKHR, VkPresentInfoKHR, VkQueue,
    VkReleaseSwapchainImagesInfoEXT, VkResult, VkSemaphore, VkSemaphoreCreateInfo,
    VkSemaphoreGetFdInfoKHR, VkSemaphoreSignalInfo, VkStructureType, VkSubmitInfo,
    VkSubresourceLayout, VkSurfaceKHR, VkSwapchainCalibratedTimestampInfoEXT,
    VkSwapchainCreateInfoKHR, VkSwapchainKHR, VkSwapchainPresentFenceInfoEXT,
    VkSwapchainPresentModeInfoEXT, VkSwapchainTimeDomainPropertiesEXT,
    VkSwapchainTimingPropertiesEXT, VkXYColorEXT, raw,
};

// --- Khronos loader layer interface constants --------------------------------------------

pub const VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO: VkStructureType = 47;
pub const VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO: VkStructureType = 48;

pub const LAYER_NEGOTIATE_INTERFACE_STRUCT: u32 = 1;
pub const CURRENT_LOADER_LAYER_INTERFACE_VERSION: u32 = 2;
pub const VK_LAYER_LINK_INFO: u32 = 0;

pub type PfnGetPhysicalDeviceProcAddr =
    unsafe extern "C" fn(VkInstance, *const c_char) -> PfnVkVoidFunction;
pub type PfnVkDestroySurfaceKHR = unsafe extern "C" fn(VkInstance, VkSurfaceKHR, *const c_void);

// --- Loader layer interface structs ------------------------------------------------------

#[repr(C)]
pub struct VkNegotiateLayerInterface {
    pub s_type: u32,
    pub p_next: *mut c_void,
    pub loader_layer_interface_version: u32,
    pub pfn_get_instance_proc_addr: Option<PfnVkGetInstanceProcAddr>,
    pub pfn_get_device_proc_addr: Option<PfnVkGetDeviceProcAddr>,
    pub pfn_get_physical_device_proc_addr: Option<PfnGetPhysicalDeviceProcAddr>,
}

#[repr(C)]
pub struct VkLayerInstanceLink {
    pub p_next: *mut VkLayerInstanceLink,
    pub pfn_next_get_instance_proc_addr: Option<PfnVkGetInstanceProcAddr>,
    pub pfn_next_get_physical_device_proc_addr: Option<PfnGetPhysicalDeviceProcAddr>,
}

#[repr(C)]
pub struct VkLayerInstanceCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub function: u32,
    pub p_layer_info: *mut VkLayerInstanceLink,
}

#[repr(C)]
pub struct VkLayerDeviceLink {
    pub p_next: *mut VkLayerDeviceLink,
    pub pfn_next_get_instance_proc_addr: Option<PfnVkGetInstanceProcAddr>,
    pub pfn_next_get_device_proc_addr: Option<PfnVkGetDeviceProcAddr>,
}

#[repr(C)]
pub struct VkLayerDeviceCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub function: u32,
    pub p_layer_info: *mut VkLayerDeviceLink,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn loader_layer_constants_and_layouts_match_c_abi() {
        assert_eq!(VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO, 47);
        assert_eq!(VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO, 48);
        assert_eq!(
            offset_of!(VkLayerInstanceCreateInfo, p_layer_info),
            size_of::<usize>() * 3
        );
        assert_eq!(
            offset_of!(VkLayerDeviceCreateInfo, p_layer_info),
            size_of::<usize>() * 3
        );
        assert_eq!(
            size_of::<VkNegotiateLayerInterface>(),
            size_of::<usize>() * 6
        );
    }
}
