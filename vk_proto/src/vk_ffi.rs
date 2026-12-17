//! Shared `#[repr(C)]` Vulkan types, constants, PFN aliases, and compact raw structs
//! used across `vk_layer`, `hook_video`, and `launcher_gfx`.
//!
//! Zero external dependencies and zero OS calls so this builds identically for x64/x86
//! Windows hooks, the Linux capture layer, and the host compositor.

use std::ffi::{c_char, c_int, c_void};

pub type VkResult = i32;
pub type VkBool32 = u32;
pub type VkFlags = u32;
pub type VkDeviceSize = u64;
pub type VkStructureType = u32;
pub type VkFormat = u32;
pub type VkColorSpaceKHR = u32;

// Dispatchable handles (pointer-sized; first word is the loader dispatch table pointer).
pub type VkInstance = *mut c_void;
pub type VkPhysicalDevice = *mut c_void;
pub type VkDevice = *mut c_void;
pub type VkQueue = *mut c_void;
pub type VkCommandBuffer = *mut c_void;

// Non-dispatchable handles (always 64-bit on all platforms).
pub type VkSurfaceKHR = u64;
pub type VkSwapchainKHR = u64;
pub type VkImage = u64;
pub type VkDeviceMemory = u64;
pub type VkCommandPool = u64;
pub type VkFence = u64;
pub type VkSemaphore = u64;

// --- Result codes ------------------------------------------------------------------------

pub const VK_SUCCESS: VkResult = 0;
pub const VK_NOT_READY: VkResult = 1;
pub const VK_TIMEOUT: VkResult = 2;
pub const VK_INCOMPLETE: VkResult = 5;
pub const VK_SUBOPTIMAL_KHR: VkResult = 1000001003;
pub const VK_ERROR_OUT_OF_DATE_KHR: VkResult = -1000001004;
pub const VK_ERROR_INITIALIZATION_FAILED: VkResult = -3;

pub const VK_TRUE: VkBool32 = 1;

// --- Common formats ----------------------------------------------------------------------

pub const VK_FORMAT_R8G8B8A8_UNORM: VkFormat = 37;
pub const VK_FORMAT_B8G8R8A8_UNORM: VkFormat = 44;
pub const VK_FORMAT_B8G8R8A8_SRGB: VkFormat = 50;
pub const VK_FORMAT_A2B10G10R10_UNORM_PACK32: VkFormat = 64;
pub const VK_FORMAT_R16G16B16A16_SFLOAT: VkFormat = 97;
pub const VK_FORMAT_R32G32_SFLOAT: VkFormat = 103;

// --- Structure types (VkStructureType) ---------------------------------------------------

pub const VK_STRUCTURE_TYPE_APPLICATION_INFO: VkStructureType = 0;
pub const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: VkStructureType = 1;
pub const VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO: VkStructureType = 2;
pub const VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO: VkStructureType = 3;
pub const VK_STRUCTURE_TYPE_SUBMIT_INFO: VkStructureType = 4;
pub const VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO: VkStructureType = 5;
pub const VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE: VkStructureType = 6;
pub const VK_STRUCTURE_TYPE_FENCE_CREATE_INFO: VkStructureType = 8;
pub const VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO: VkStructureType = 9;
pub const VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO: VkStructureType = 14;
pub const VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO: VkStructureType = 39;
pub const VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO: VkStructureType = 40;
pub const VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO: VkStructureType = 42;
pub const VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER: VkStructureType = 44;
pub const VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER: VkStructureType = 45;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES: VkStructureType = 51;
pub const VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR: VkStructureType = 1000001000;
pub const VK_STRUCTURE_TYPE_PRESENT_INFO_KHR: VkStructureType = 1000001001;
pub const VK_STRUCTURE_TYPE_WIN32_SURFACE_CREATE_INFO_KHR: VkStructureType = 1000009000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2: VkStructureType = 1000059001;
pub const VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2: VkStructureType = 1000059002;
pub const VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2: VkStructureType = 1000059003;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2: VkStructureType = 1000059004;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2: VkStructureType = 1_000_059_006;
pub const VK_STRUCTURE_TYPE_ACQUIRE_NEXT_IMAGE_INFO_KHR: VkStructureType = 1000060010;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO: VkStructureType =
    1000071000;
pub const VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES: VkStructureType = 1000071001;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES: VkStructureType = 1000071004;
pub const VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO: VkStructureType = 1000072001;
pub const VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO: VkStructureType = 1000072002;
pub const VK_STRUCTURE_TYPE_IMPORT_MEMORY_WIN32_HANDLE_INFO_KHR: VkStructureType = 1_000_073_000;
pub const VK_STRUCTURE_TYPE_MEMORY_WIN32_HANDLE_PROPERTIES_KHR: VkStructureType = 1_000_073_001;
pub const VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR: VkStructureType = 1_000_074_000;
pub const VK_STRUCTURE_TYPE_MEMORY_FD_PROPERTIES_KHR: VkStructureType = 1_000_074_001;
pub const VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR: VkStructureType = 1000074002;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_SEMAPHORE_INFO: VkStructureType = 1000076000;
pub const VK_STRUCTURE_TYPE_EXTERNAL_SEMAPHORE_PROPERTIES: VkStructureType = 1000076001;
pub const VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO: VkStructureType = 1000077000;
pub const VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_WIN32_HANDLE_INFO_KHR: VkStructureType = 1_000_078_000;
pub const VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_FD_INFO_KHR: VkStructureType = 1_000_079_000;
pub const VK_STRUCTURE_TYPE_SEMAPHORE_GET_FD_INFO_KHR: VkStructureType = 1000079001;
pub const VK_STRUCTURE_TYPE_EXPORT_FENCE_CREATE_INFO: VkStructureType = 1000113000;
pub const VK_STRUCTURE_TYPE_FENCE_GET_FD_INFO_KHR: VkStructureType = 1000115001;
pub const VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO: VkStructureType = 1000127001;
pub const VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO: VkStructureType = 1000147000;
pub const VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT: VkStructureType = 1000158000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT: VkStructureType =
    1000158002;
pub const VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT: VkStructureType =
    1000158003;
pub const VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT: VkStructureType =
    1_000_158_004;
pub const VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT: VkStructureType = 1000158005;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES: VkStructureType =
    1_000_207_000;
pub const VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO: VkStructureType = 1_000_207_002;
pub const VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO: VkStructureType = 1000207003;
pub const VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO: VkStructureType = 1000207004;
pub const VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO: VkStructureType = 1_000_207_005;
pub const VK_STRUCTURE_TYPE_PRESENT_TIMINGS_INFO_EXT: VkStructureType = 1_000_208_003;
pub const VK_STRUCTURE_TYPE_SWAPCHAIN_CALIBRATED_TIMESTAMP_INFO_EXT: VkStructureType =
    1_000_208_009;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT: VkStructureType =
    1_000_237_000;
pub const VK_STRUCTURE_TYPE_DEVICE_GROUP_PRESENT_INFO_KHR: VkStructureType = 1_000_060_011;
pub const VK_STRUCTURE_TYPE_PRESENT_REGIONS_KHR: VkStructureType = 1_000_084_000;
pub const VK_STRUCTURE_TYPE_PRESENT_TIMES_INFO_GOOGLE: VkStructureType = 1_000_092_000;
pub const VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT: VkStructureType = 1_000_275_001;
pub const VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_MODE_INFO_EXT: VkStructureType = 1_000_275_003;
pub const VK_STRUCTURE_TYPE_RELEASE_SWAPCHAIN_IMAGES_INFO_EXT: VkStructureType = 1_000_275_005;
pub const VK_STRUCTURE_TYPE_PRESENT_ID_KHR: VkStructureType = 1_000_294_000;
pub const VK_STRUCTURE_TYPE_PRESENT_ID_2_KHR: VkStructureType = 1_000_479_001;

// --- Image / memory / barrier / sync constants -------------------------------------------

pub const VK_IMAGE_TYPE_2D: u32 = 1;
pub const VK_IMAGE_TILING_LINEAR: u32 = 1;
pub const VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT: u32 = 1000158000;

pub const VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT: VkFlags = 0x0000_0008;

pub const VK_SWAPCHAIN_CREATE_SPLIT_INSTANCE_BIND_REGIONS_BIT_KHR: VkFlags = 0x0000_0001;
pub const VK_SWAPCHAIN_CREATE_PROTECTED_BIT_KHR: VkFlags = 0x0000_0002;
pub const VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR: VkFlags = 0x0000_0004;
pub const VK_SWAPCHAIN_CREATE_PRESENT_ID_2_BIT_KHR: VkFlags = 0x0000_0040;
pub const VK_SWAPCHAIN_CREATE_PRESENT_WAIT_2_BIT_KHR: VkFlags = 0x0000_0080;
pub const VK_SWAPCHAIN_CREATE_PRESENT_TIMING_BIT_EXT: VkFlags = 0x0000_0200;

pub const VK_IMAGE_USAGE_TRANSFER_SRC_BIT: VkFlags = 0x0000_0001;
pub const VK_IMAGE_USAGE_TRANSFER_DST_BIT: VkFlags = 0x0000_0002;
pub const VK_IMAGE_USAGE_SAMPLED_BIT: VkFlags = 0x0000_0004;
pub const VK_IMAGE_USAGE_STORAGE_BIT: VkFlags = 0x0000_0008;
pub const VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT: VkFlags = 0x0000_0010;

pub const VK_IMAGE_LAYOUT_UNDEFINED: u32 = 0;
pub const VK_IMAGE_LAYOUT_GENERAL: u32 = 1;
pub const VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL: u32 = 2;
pub const VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL: u32 = 5;
pub const VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL: u32 = 6;
pub const VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL: u32 = 7;
pub const VK_IMAGE_LAYOUT_PRESENT_SRC_KHR: u32 = 1000001002;

pub const VK_SAMPLE_COUNT_1_BIT: VkFlags = 0x0000_0001;
pub const VK_SHARING_MODE_EXCLUSIVE: u32 = 0;
pub const VK_SHARING_MODE_CONCURRENT: u32 = 1;

pub const VK_IMAGE_ASPECT_COLOR_BIT: VkFlags = 0x0000_0001;
pub const VK_IMAGE_ASPECT_MEMORY_PLANE_0_BIT_EXT: VkFlags = 0x0000_0080;

pub const VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT: VkFlags = 0x0000_0001;
pub const VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT: VkFlags = 0x0000_0008;
pub const VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT: VkFlags = 0x0000_0200;
pub const VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT: VkFlags = 0x0000_0002;
pub const VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT: VkFlags = 0x0000_0004;
pub const VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT: VkFlags = 0x0000_0001;
pub const VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT: VkFlags = 0x0000_0008;
pub const VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT: VkFlags = 0x0000_0010;
pub const VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT: VkFlags = 0x0000_0001;
pub const VK_SEMAPHORE_IMPORT_TEMPORARY_BIT: VkFlags = 0x0000_0001;
pub const VK_SEMAPHORE_TYPE_TIMELINE: u32 = 1;
pub const VK_EXTERNAL_FENCE_HANDLE_TYPE_SYNC_FD_BIT: VkFlags = 0x0000_0008;

pub const VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT: VkFlags = 0x0000_0001;
pub const VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT: VkFlags = 0x0000_0080;
pub const VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT: VkFlags = 0x0000_1000;
pub const VK_FORMAT_FEATURE_TRANSFER_DST_BIT: VkFlags = 0x0000_8000;

pub const VK_QUEUE_FAMILY_IGNORED: u32 = u32::MAX;
pub const VK_QUEUE_FAMILY_EXTERNAL: u32 = 0xFFFF_FFFE;

pub const VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT: VkFlags = 0x0000_0002;
pub const VK_COMMAND_BUFFER_LEVEL_PRIMARY: u32 = 0;
pub const VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT: VkFlags = 0x0000_0001;

pub const VK_BUFFER_USAGE_TRANSFER_SRC_BIT: VkFlags = 0x0000_0001;
pub const VK_BUFFER_USAGE_INDEX_BUFFER_BIT: VkFlags = 0x0000_0040;
pub const VK_BUFFER_USAGE_VERTEX_BUFFER_BIT: VkFlags = 0x0000_0080;

pub const VK_INDEX_TYPE_UINT32: u32 = 1;
pub const VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST: u32 = 3;

pub const VK_FENCE_CREATE_SIGNALED_BIT: VkFlags = 0x0000_0001;
pub const VK_SEMAPHORE_WAIT_ANY_BIT: VkFlags = 0x0000_0001;

pub const VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT: VkFlags = 0x0000_0001;
pub const VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT: VkFlags = 0x0000_0080;
pub const VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT: VkFlags = 0x0000_0400;
pub const VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT: VkFlags = 0x0000_0800;
pub const VK_PIPELINE_STAGE_TRANSFER_BIT: VkFlags = 0x0000_1000;
pub const VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT: VkFlags = 0x0000_2000;
pub const VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT: VkFlags = 0x0000_8000;
pub const VK_PIPELINE_STAGE_ALL_COMMANDS_BIT: VkFlags = 0x0001_0000;

pub const VK_ACCESS_SHADER_READ_BIT: VkFlags = 0x0000_0020;
pub const VK_ACCESS_SHADER_WRITE_BIT: VkFlags = 0x0000_0040;
pub const VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT: VkFlags = 0x0000_0100;
pub const VK_ACCESS_TRANSFER_READ_BIT: VkFlags = 0x0000_0800;
pub const VK_ACCESS_TRANSFER_WRITE_BIT: VkFlags = 0x0000_1000;
pub const VK_ACCESS_MEMORY_READ_BIT: VkFlags = 0x0000_8000;
pub const VK_ACCESS_MEMORY_WRITE_BIT: VkFlags = 0x0001_0000;

pub const VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT: VkFlags = 0x0000_0001;
pub const VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT: VkFlags = 0x0000_0002;
pub const VK_MEMORY_PROPERTY_HOST_COHERENT_BIT: VkFlags = 0x0000_0004;
pub const VK_MEMORY_PROPERTY_HOST_CACHED_BIT: VkFlags = 0x0000_0008;
pub const VK_MEMORY_HEAP_DEVICE_LOCAL_BIT: VkFlags = 0x0000_0001;

pub const VK_MAX_EXTENSION_NAME_SIZE: usize = 256;
pub const VK_MAX_MEMORY_TYPES: usize = 32;
pub const VK_MAX_MEMORY_HEAPS: usize = 16;

// --- Function pointer types --------------------------------------------------------------

pub type PfnVkVoidFunction = Option<unsafe extern "C" fn()>;
pub type PfnVkGetInstanceProcAddr =
    unsafe extern "C" fn(VkInstance, *const c_char) -> PfnVkVoidFunction;
pub type PfnVkGetDeviceProcAddr =
    unsafe extern "C" fn(VkDevice, *const c_char) -> PfnVkVoidFunction;

pub type PfnVkCreateInstance =
    unsafe extern "C" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> VkResult;
pub type PfnVkDestroyInstance = unsafe extern "C" fn(VkInstance, *const c_void);
pub type PfnVkEnumeratePhysicalDevices =
    unsafe extern "C" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult;
pub type PfnVkCreateDevice = unsafe extern "C" fn(
    VkPhysicalDevice,
    *const VkDeviceCreateInfo,
    *const c_void,
    *mut VkDevice,
) -> VkResult;
pub type PfnVkDestroyDevice = unsafe extern "C" fn(VkDevice, *const c_void);
pub type PfnVkEnumerateDeviceExtensionProperties = unsafe extern "C" fn(
    VkPhysicalDevice,
    *const c_char,
    *mut u32,
    *mut VkExtensionProperties,
) -> VkResult;
pub type PfnVkGetPhysicalDeviceMemoryProperties =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties);
pub type PfnVkGetPhysicalDeviceMemoryProperties2 =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties2);
pub type PfnVkGetPhysicalDeviceProperties2 =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceProperties2);
pub type PfnVkGetPhysicalDeviceFormatProperties2 =
    unsafe extern "C" fn(VkPhysicalDevice, VkFormat, *mut VkFormatProperties2);
pub type PfnVkGetPhysicalDeviceImageFormatProperties2 = unsafe extern "C" fn(
    VkPhysicalDevice,
    *const VkPhysicalDeviceImageFormatInfo2,
    *mut VkImageFormatProperties2,
) -> VkResult;
pub type PfnVkGetPhysicalDeviceExternalSemaphoreProperties = unsafe extern "C" fn(
    VkPhysicalDevice,
    *const VkPhysicalDeviceExternalSemaphoreInfo,
    *mut VkExternalSemaphoreProperties,
);
pub type PfnVkGetDeviceQueue = unsafe extern "C" fn(VkDevice, u32, u32, *mut VkQueue);
pub type PfnVkGetDeviceQueue2 =
    unsafe extern "C" fn(VkDevice, *const VkDeviceQueueInfo2, *mut VkQueue);

pub type PfnVkCreateSwapchainKHR = unsafe extern "C" fn(
    VkDevice,
    *const VkSwapchainCreateInfoKHR,
    *const c_void,
    *mut VkSwapchainKHR,
) -> VkResult;
pub type PfnVkDestroySwapchainKHR = unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *const c_void);
pub type PfnVkGetSwapchainImagesKHR =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *mut u32, *mut VkImage) -> VkResult;
pub type PfnVkAcquireNextImageKHR =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, u64, VkSemaphore, VkFence, *mut u32) -> VkResult;
pub type PfnVkAcquireNextImage2KHR =
    unsafe extern "C" fn(VkDevice, *const VkAcquireNextImageInfoKHR, *mut u32) -> VkResult;
pub type PfnVkReleaseSwapchainImagesEXT =
    unsafe extern "C" fn(VkDevice, *const VkReleaseSwapchainImagesInfoEXT) -> VkResult;
pub type PfnVkWaitForPresentKHR =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, u64, u64) -> VkResult;
pub type PfnVkWaitForPresent2KHR =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *const c_void) -> VkResult;
pub type PfnVkSetSwapchainPresentTimingQueueSizeEXT =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, u32) -> VkResult;
pub type PfnVkGetSwapchainTimingPropertiesEXT = unsafe extern "C" fn(
    VkDevice,
    VkSwapchainKHR,
    *mut VkSwapchainTimingPropertiesEXT,
    *mut u64,
) -> VkResult;
pub type PfnVkGetSwapchainTimeDomainPropertiesEXT = unsafe extern "C" fn(
    VkDevice,
    VkSwapchainKHR,
    *mut VkSwapchainTimeDomainPropertiesEXT,
    *mut u64,
) -> VkResult;
pub type PfnVkGetPastPresentationTimingEXT = unsafe extern "C" fn(
    VkDevice,
    *const VkPastPresentationTimingInfoEXT,
    *mut VkPastPresentationTimingPropertiesEXT,
) -> VkResult;
pub type PfnVkGetCalibratedTimestampsKHR = unsafe extern "C" fn(
    VkDevice,
    u32,
    *const VkCalibratedTimestampInfoKHR,
    *mut u64,
    *mut u64,
) -> VkResult;
pub type PfnVkSetHdrMetadataEXT =
    unsafe extern "C" fn(VkDevice, u32, *const VkSwapchainKHR, *const VkHdrMetadataEXT);
pub type PfnVkSetLatencySleepModeNV =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *const c_void) -> VkResult;
pub type PfnVkSetLatencyMarkerNV = unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *const c_void);
pub type PfnVkLatencySleepNV =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *mut VkLatencySleepInfoNV) -> VkResult;
pub type PfnVkGetLatencyTimingsNV =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *mut VkGetLatencyMarkerInfoNV);
pub type PfnVkSignalSemaphore =
    unsafe extern "C" fn(VkDevice, *const VkSemaphoreSignalInfo) -> VkResult;
pub type PfnVkQueuePresentKHR = unsafe extern "C" fn(VkQueue, *const VkPresentInfoKHR) -> VkResult;
pub type PfnVkQueueSubmit2 = unsafe extern "C" fn(VkQueue, u32, *const c_void, VkFence) -> VkResult;

pub type PfnVkCreateImage = unsafe extern "C" fn(
    VkDevice,
    *const VkImageCreateInfo,
    *const c_void,
    *mut VkImage,
) -> VkResult;
pub type PfnVkDestroyImage = unsafe extern "C" fn(VkDevice, VkImage, *const c_void);
pub type PfnVkGetImageMemoryRequirements =
    unsafe extern "C" fn(VkDevice, VkImage, *mut VkMemoryRequirements);
pub type PfnVkGetImageSubresourceLayout =
    unsafe extern "C" fn(VkDevice, VkImage, *const VkImageSubresource, *mut VkSubresourceLayout);
pub type PfnVkGetImageDrmFormatModifierPropertiesEXT =
    unsafe extern "C" fn(VkDevice, VkImage, *mut VkImageDrmFormatModifierPropertiesEXT) -> VkResult;
pub type PfnVkAllocateMemory = unsafe extern "C" fn(
    VkDevice,
    *const VkMemoryAllocateInfo,
    *const c_void,
    *mut VkDeviceMemory,
) -> VkResult;
pub type PfnVkFreeMemory = unsafe extern "C" fn(VkDevice, VkDeviceMemory, *const c_void);
pub type PfnVkBindImageMemory =
    unsafe extern "C" fn(VkDevice, VkImage, VkDeviceMemory, VkDeviceSize) -> VkResult;
pub type PfnVkGetMemoryFdKHR =
    unsafe extern "C" fn(VkDevice, *const VkMemoryGetFdInfoKHR, *mut c_int) -> VkResult;

pub type PfnVkCreateCommandPool = unsafe extern "C" fn(
    VkDevice,
    *const VkCommandPoolCreateInfo,
    *const c_void,
    *mut VkCommandPool,
) -> VkResult;
pub type PfnVkDestroyCommandPool = unsafe extern "C" fn(VkDevice, VkCommandPool, *const c_void);
pub type PfnVkAllocateCommandBuffers = unsafe extern "C" fn(
    VkDevice,
    *const VkCommandBufferAllocateInfo,
    *mut VkCommandBuffer,
) -> VkResult;
pub type PfnVkResetCommandBuffer = unsafe extern "C" fn(VkCommandBuffer, VkFlags) -> VkResult;
pub type PfnVkBeginCommandBuffer =
    unsafe extern "C" fn(VkCommandBuffer, *const VkCommandBufferBeginInfo) -> VkResult;
pub type PfnVkEndCommandBuffer = unsafe extern "C" fn(VkCommandBuffer) -> VkResult;
pub type PfnVkCmdPipelineBarrier = unsafe extern "C" fn(
    VkCommandBuffer,
    VkFlags,
    VkFlags,
    VkFlags,
    u32,
    *const c_void,
    u32,
    *const c_void,
    u32,
    *const VkImageMemoryBarrier,
);
pub type PfnVkCmdCopyImage =
    unsafe extern "C" fn(VkCommandBuffer, VkImage, u32, VkImage, u32, u32, *const VkImageCopy);
pub type PfnVkQueueSubmit =
    unsafe extern "C" fn(VkQueue, u32, *const VkSubmitInfo, VkFence) -> VkResult;

pub type PfnVkCreateFence = unsafe extern "C" fn(
    VkDevice,
    *const VkFenceCreateInfo,
    *const c_void,
    *mut VkFence,
) -> VkResult;
pub type PfnVkDestroyFence = unsafe extern "C" fn(VkDevice, VkFence, *const c_void);
pub type PfnVkResetFences = unsafe extern "C" fn(VkDevice, u32, *const VkFence) -> VkResult;
pub type PfnVkGetFenceStatus = unsafe extern "C" fn(VkDevice, VkFence) -> VkResult;
pub type PfnVkGetFenceFdKHR =
    unsafe extern "C" fn(VkDevice, *const VkFenceGetFdInfoKHR, *mut c_int) -> VkResult;

pub type PfnVkCreateSemaphore = unsafe extern "C" fn(
    VkDevice,
    *const VkSemaphoreCreateInfo,
    *const c_void,
    *mut VkSemaphore,
) -> VkResult;
pub type PfnVkDestroySemaphore = unsafe extern "C" fn(VkDevice, VkSemaphore, *const c_void);
pub type PfnVkGetSemaphoreFdKHR =
    unsafe extern "C" fn(VkDevice, *const VkSemaphoreGetFdInfoKHR, *mut c_int) -> VkResult;
pub type PfnVkDeviceWaitIdle = unsafe extern "C" fn(VkDevice) -> VkResult;

// --- Core & WSI structs ------------------------------------------------------------------

#[repr(C)]
pub struct VkBaseInStructure {
    pub s_type: VkStructureType,
    pub p_next: *const VkBaseInStructure,
}

#[repr(C)]
pub struct VkBaseOutStructure {
    pub s_type: VkStructureType,
    pub p_next: *mut VkBaseOutStructure,
}

#[repr(C)]
pub struct VkApplicationInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub p_application_name: *const c_char,
    pub application_version: u32,
    pub p_engine_name: *const c_char,
    pub engine_version: u32,
    pub api_version: u32,
}

#[repr(C)]
pub struct VkDeviceQueueCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub flags: VkFlags,
    pub queue_family_index: u32,
    pub queue_count: u32,
    pub p_queue_priorities: *const f32,
}

#[repr(C)]
pub struct VkInstanceCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub flags: VkFlags,
    pub p_application_info: *const c_void,
    pub enabled_layer_count: u32,
    pub pp_enabled_layer_names: *const *const c_char,
    pub enabled_extension_count: u32,
    pub pp_enabled_extension_names: *const *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDeviceCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub flags: VkFlags,
    pub queue_create_info_count: u32,
    pub p_queue_create_infos: *const c_void,
    pub enabled_layer_count: u32,
    pub pp_enabled_layer_names: *const *const c_char,
    pub enabled_extension_count: u32,
    pub pp_enabled_extension_names: *const *const c_char,
    pub p_enabled_features: *const c_void,
}

#[repr(C)]
pub struct VkDeviceQueueInfo2 {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub flags: VkFlags,
    pub queue_family_index: u32,
    pub queue_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkExtensionProperties {
    pub extension_name: [c_char; VK_MAX_EXTENSION_NAME_SIZE],
    pub spec_version: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkExtent2D {
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkExtent3D {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkOffset3D {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainCreateInfoKHR {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub flags: VkFlags,
    pub surface: VkSurfaceKHR,
    pub min_image_count: u32,
    pub image_format: VkFormat,
    pub image_color_space: VkColorSpaceKHR,
    pub image_extent: VkExtent2D,
    pub image_array_layers: u32,
    pub image_usage: VkFlags,
    pub image_sharing_mode: u32,
    pub queue_family_index_count: u32,
    pub p_queue_family_indices: *const u32,
    pub pre_transform: VkFlags,
    pub composite_alpha: VkFlags,
    pub present_mode: u32,
    pub clipped: VkBool32,
    pub old_swapchain: VkSwapchainKHR,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPresentInfoKHR {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub wait_semaphore_count: u32,
    pub p_wait_semaphores: *const VkSemaphore,
    pub swapchain_count: u32,
    pub p_swapchains: *const VkSwapchainKHR,
    pub p_image_indices: *const u32,
    pub p_results: *mut VkResult,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainPresentFenceInfoEXT {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub swapchain_count: u32,
    pub p_fences: *const VkFence,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainPresentModeInfoEXT {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub swapchain_count: u32,
    pub p_present_modes: *const u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPresentIdKHR {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub swapchain_count: u32,
    pub p_present_ids: *const u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkReleaseSwapchainImagesInfoEXT {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub swapchain: VkSwapchainKHR,
    pub image_index_count: u32,
    pub p_image_indices: *const u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkGetLatencyMarkerInfoNV {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub timing_count: u32,
    pub p_timings: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkLatencySleepInfoNV {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub signal_semaphore: VkSemaphore,
    pub value: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSemaphoreSignalInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub semaphore: VkSemaphore,
    pub value: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkXYColorEXT {
    pub x: f32,
    pub y: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkHdrMetadataEXT {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub display_primary_red: VkXYColorEXT,
    pub display_primary_green: VkXYColorEXT,
    pub display_primary_blue: VkXYColorEXT,
    pub white_point: VkXYColorEXT,
    pub max_luminance: f32,
    pub min_luminance: f32,
    pub max_content_light_level: f32,
    pub max_frame_average_light_level: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainTimingPropertiesEXT {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub refresh_duration: u64,
    pub refresh_interval: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainTimeDomainPropertiesEXT {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub time_domain_count: u32,
    pub p_time_domains: *mut u32,
    pub p_time_domain_ids: *mut u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPastPresentationTimingInfoEXT {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub flags: VkFlags,
    pub swapchain: VkSwapchainKHR,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPastPresentationTimingPropertiesEXT {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub timing_properties_counter: u64,
    pub time_domains_counter: u64,
    pub presentation_timing_count: u32,
    pub p_presentation_timings: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkCalibratedTimestampInfoKHR {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub time_domain: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainCalibratedTimestampInfoEXT {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub swapchain: VkSwapchainKHR,
    pub present_stage: VkFlags,
    pub time_domain_id: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkAcquireNextImageInfoKHR {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub swapchain: VkSwapchainKHR,
    pub timeout: u64,
    pub semaphore: VkSemaphore,
    pub fence: VkFence,
    pub device_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkImageFormatListCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub view_format_count: u32,
    pub p_view_formats: *const VkFormat,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkMemoryType {
    pub property_flags: VkFlags,
    pub heap_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkMemoryHeap {
    pub size: VkDeviceSize,
    pub flags: VkFlags,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceMemoryProperties {
    pub memory_type_count: u32,
    pub memory_types: [VkMemoryType; VK_MAX_MEMORY_TYPES],
    pub memory_heap_count: u32,
    pub memory_heaps: [VkMemoryHeap; VK_MAX_MEMORY_HEAPS],
}

impl Default for VkPhysicalDeviceMemoryProperties {
    fn default() -> Self {
        Self {
            memory_type_count: 0,
            memory_types: [VkMemoryType::default(); VK_MAX_MEMORY_TYPES],
            memory_heap_count: 0,
            memory_heaps: [VkMemoryHeap::default(); VK_MAX_MEMORY_HEAPS],
        }
    }
}

#[repr(C)]
pub struct VkImageCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub flags: VkFlags,
    pub image_type: u32,
    pub format: VkFormat,
    pub extent: VkExtent3D,
    pub mip_levels: u32,
    pub array_layers: u32,
    pub samples: VkFlags,
    pub tiling: u32,
    pub usage: VkFlags,
    pub sharing_mode: u32,
    pub queue_family_index_count: u32,
    pub p_queue_family_indices: *const u32,
    pub initial_layout: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkMemoryRequirements {
    pub size: VkDeviceSize,
    pub alignment: VkDeviceSize,
    pub memory_type_bits: u32,
}

#[repr(C)]
pub struct VkMemoryAllocateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub allocation_size: VkDeviceSize,
    pub memory_type_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkImageSubresource {
    pub aspect_mask: VkFlags,
    pub mip_level: u32,
    pub array_layer: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkSubresourceLayout {
    pub offset: VkDeviceSize,
    pub size: VkDeviceSize,
    pub row_pitch: VkDeviceSize,
    pub array_pitch: VkDeviceSize,
    pub depth_pitch: VkDeviceSize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkImageSubresourceRange {
    pub aspect_mask: VkFlags,
    pub base_mip_level: u32,
    pub level_count: u32,
    pub base_array_layer: u32,
    pub layer_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkImageSubresourceLayers {
    pub aspect_mask: VkFlags,
    pub mip_level: u32,
    pub base_array_layer: u32,
    pub layer_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkImageCopy {
    pub src_subresource: VkImageSubresourceLayers,
    pub src_offset: VkOffset3D,
    pub dst_subresource: VkImageSubresourceLayers,
    pub dst_offset: VkOffset3D,
    pub extent: VkExtent3D,
}

#[repr(C)]
pub struct VkImageMemoryBarrier {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub src_access_mask: VkFlags,
    pub dst_access_mask: VkFlags,
    pub old_layout: u32,
    pub new_layout: u32,
    pub src_queue_family_index: u32,
    pub dst_queue_family_index: u32,
    pub image: VkImage,
    pub subresource_range: VkImageSubresourceRange,
}

#[repr(C)]
pub struct VkCommandPoolCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub flags: VkFlags,
    pub queue_family_index: u32,
}

#[repr(C)]
pub struct VkCommandBufferAllocateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub command_pool: VkCommandPool,
    pub level: u32,
    pub command_buffer_count: u32,
}

#[repr(C)]
pub struct VkCommandBufferBeginInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub flags: VkFlags,
    pub p_inheritance_info: *const c_void,
}

#[repr(C)]
pub struct VkSubmitInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub wait_semaphore_count: u32,
    pub p_wait_semaphores: *const VkSemaphore,
    pub p_wait_dst_stage_mask: *const VkFlags,
    pub command_buffer_count: u32,
    pub p_command_buffers: *const VkCommandBuffer,
    pub signal_semaphore_count: u32,
    pub p_signal_semaphores: *const VkSemaphore,
}

#[repr(C)]
pub struct VkFenceCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub flags: VkFlags,
}

#[repr(C)]
pub struct VkSemaphoreCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub flags: VkFlags,
}

// --- External memory, DRM format modifier, and external fence structs --------------------

#[repr(C)]
pub struct VkExternalMemoryImageCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub handle_types: VkFlags,
}

#[repr(C)]
pub struct VkExportMemoryAllocateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub handle_types: VkFlags,
}

#[repr(C)]
pub struct VkMemoryDedicatedAllocateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub image: VkImage,
    pub buffer: u64,
}

#[repr(C)]
pub struct VkMemoryGetFdInfoKHR {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub memory: VkDeviceMemory,
    pub handle_type: VkFlags,
}

#[repr(C)]
pub struct VkPhysicalDeviceProperties2 {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    /// Oversized 8-byte-aligned buffer covering `VkPhysicalDeviceProperties` (824 bytes on x86_64).
    pub properties_raw: [u64; 128],
}

#[repr(C)]
pub struct VkPhysicalDeviceIDProperties {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub device_uuid: [u8; 16],
    pub driver_uuid: [u8; 16],
    pub device_luid: [u8; 8],
    pub device_node_mask: u32,
    pub device_luid_valid: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkFormatProperties {
    pub linear_tiling_features: VkFlags,
    pub optimal_tiling_features: VkFlags,
    pub buffer_features: VkFlags,
}

#[repr(C)]
pub struct VkFormatProperties2 {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub format_properties: VkFormatProperties,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkDrmFormatModifierPropertiesEXT {
    pub drm_format_modifier: u64,
    pub drm_format_modifier_plane_count: u32,
    pub drm_format_modifier_tiling_features: VkFlags,
}

#[repr(C)]
pub struct VkDrmFormatModifierPropertiesListEXT {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub drm_format_modifier_count: u32,
    pub p_drm_format_modifier_properties: *mut VkDrmFormatModifierPropertiesEXT,
}

#[repr(C)]
pub struct VkPhysicalDeviceImageFormatInfo2 {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub format: VkFormat,
    pub image_type: u32,
    pub tiling: u32,
    pub usage: VkFlags,
    pub flags: VkFlags,
}

#[repr(C)]
pub struct VkPhysicalDeviceExternalImageFormatInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub handle_type: VkFlags,
}

#[repr(C)]
pub struct VkPhysicalDeviceImageDrmFormatModifierInfoEXT {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub drm_format_modifier: u64,
    pub sharing_mode: u32,
    pub queue_family_index_count: u32,
    pub p_queue_family_indices: *const u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkImageFormatProperties {
    pub max_extent: VkExtent3D,
    pub max_mip_levels: u32,
    pub max_array_layers: u32,
    pub sample_counts: VkFlags,
    pub max_resource_size: VkDeviceSize,
}

#[repr(C)]
pub struct VkImageFormatProperties2 {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub image_format_properties: VkImageFormatProperties,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkExternalMemoryProperties {
    pub external_memory_features: VkFlags,
    pub export_from_imported_handle_types: VkFlags,
    pub compatible_handle_types: VkFlags,
}

#[repr(C)]
pub struct VkExternalImageFormatProperties {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub external_memory_properties: VkExternalMemoryProperties,
}

#[repr(C)]
pub struct VkImageDrmFormatModifierListCreateInfoEXT {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub drm_format_modifier_count: u32,
    pub p_drm_format_modifiers: *const u64,
}

#[repr(C)]
pub struct VkImageDrmFormatModifierPropertiesEXT {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub drm_format_modifier: u64,
}

#[repr(C)]
pub struct VkPhysicalDeviceExternalSemaphoreInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub handle_type: VkFlags,
}

#[repr(C)]
pub struct VkExternalSemaphoreProperties {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub export_from_imported_handle_types: VkFlags,
    pub compatible_handle_types: VkFlags,
    pub external_semaphore_features: VkFlags,
}

#[repr(C)]
pub struct VkExportSemaphoreCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub handle_types: VkFlags,
}

#[repr(C)]
pub struct VkSemaphoreGetFdInfoKHR {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub semaphore: VkSemaphore,
    pub handle_type: VkFlags,
}

#[repr(C)]
pub struct VkPhysicalDeviceMemoryProperties2 {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub memory_properties: VkPhysicalDeviceMemoryProperties,
}

#[repr(C)]
pub struct VkPhysicalDeviceMemoryBudgetPropertiesEXT {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub heap_budget: [VkDeviceSize; VK_MAX_MEMORY_HEAPS],
    pub heap_usage: [VkDeviceSize; VK_MAX_MEMORY_HEAPS],
}

#[repr(C)]
pub struct VkImageDrmFormatModifierExplicitCreateInfoEXT {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub drm_format_modifier: u64,
    pub drm_format_modifier_plane_count: u32,
    pub p_plane_layouts: *const VkSubresourceLayout,
}

#[repr(C)]
pub struct VkMemoryFdPropertiesKHR {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub memory_type_bits: u32,
}

#[repr(C)]
pub struct VkImportMemoryFdInfoKHR {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub handle_type: VkFlags,
    pub fd: c_int,
}

#[repr(C)]
pub struct VkImportSemaphoreFdInfoKHR {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub semaphore: VkSemaphore,
    pub flags: VkFlags,
    pub handle_type: VkFlags,
    pub fd: c_int,
}

#[repr(C)]
pub struct VkExportFenceCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub handle_types: VkFlags,
}

#[repr(C)]
pub struct VkFenceGetFdInfoKHR {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub fence: VkFence,
    pub handle_type: VkFlags,
}

/// Compact `usize`-handle `#[repr(C)]` Vulkan structs and `extern "system"` PFN aliases
/// shared by the overlay/compositor graphics pipelines (`hook_video` and `launcher_gfx`).
pub mod raw {
    use std::ffi::{c_char, c_void};

    /// Raw opaque function pointer returned by `vkGetInstanceProcAddr` / `vkGetDeviceProcAddr`.
    pub type Pfn = usize;

    pub type PfnGetProcAddr = unsafe extern "system" fn(usize, *const c_char) -> Pfn;
    pub type PfnDestroyHandle = unsafe extern "system" fn(usize, u64, usize);
    pub type PfnDestroyInstance = unsafe extern "system" fn(usize, usize);
    pub type PfnDestroyDevice = unsafe extern "system" fn(usize, usize);
    pub type PfnDeviceWaitIdle = unsafe extern "system" fn(usize) -> i32;
    pub type PfnBindMemory = unsafe extern "system" fn(usize, u64, u64, u64) -> i32;
    pub type PfnGetMemReqs = unsafe extern "system" fn(usize, u64, *mut [u64; 3]);
    pub type PfnCreateInstance =
        unsafe extern "system" fn(*const InstanceInfo, usize, *mut usize) -> i32;
    pub type PfnEnumeratePhysicalDevices =
        unsafe extern "system" fn(usize, *mut u32, *mut usize) -> i32;
    pub type PfnGetPhysicalDeviceQueueFamilyProperties =
        unsafe extern "system" fn(usize, *mut u32, *mut [u32; 6]);
    pub type PfnGetPhysicalDeviceMemoryProperties = unsafe extern "system" fn(usize, *mut u8);
    pub type PfnCreateDevice =
        unsafe extern "system" fn(usize, *const DeviceInfo, usize, *mut usize) -> i32;
    pub type PfnGetDeviceQueue = unsafe extern "system" fn(usize, u32, u32, *mut usize);
    pub type PfnGetDeviceQueue2 = unsafe extern "system" fn(usize, *const QueueInfo2, *mut usize);
    pub type PfnCreateWin32Surface =
        unsafe extern "system" fn(usize, *const SurfaceInfo, usize, *mut u64) -> i32;
    pub type PfnCreateSwapchain =
        unsafe extern "system" fn(usize, *const SwapchainInfo, usize, *mut u64) -> i32;
    pub type PfnGetSwapchainImages =
        unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32;
    pub type PfnAcquireNextImage =
        unsafe extern "system" fn(usize, u64, u64, u64, u64, *mut u32) -> i32;
    pub type PfnAcquireNextImage2 =
        unsafe extern "system" fn(usize, *const AcquireNextImageInfo, *mut u32) -> i32;
    pub type PfnQueuePresent = unsafe extern "system" fn(usize, *const PresentInfo) -> i32;
    pub type PfnQueueSubmit2 = unsafe extern "system" fn(usize, u32, usize, u64) -> i32;
    pub type PfnCreateFlagged =
        unsafe extern "system" fn(usize, *const Flagged, usize, *mut u64) -> i32;
    pub type PfnCreateFlaggedWords =
        unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32;
    pub type PfnAllocCmdBuffers =
        unsafe extern "system" fn(usize, *const AllocInfo, *mut usize) -> i32;
    pub type PfnBeginCmdBuffer = unsafe extern "system" fn(usize, *const BeginInfo) -> i32;
    pub type PfnBeginCmdBufferWords = unsafe extern "system" fn(usize, *const [usize; 4]) -> i32;
    pub type PfnEndCmdBuffer = unsafe extern "system" fn(usize) -> i32;
    pub type PfnResetCmdBuffer = unsafe extern "system" fn(usize, u32) -> i32;
    pub type PfnCmdPipelineBarrier = unsafe extern "system" fn(
        usize,
        u32,
        u32,
        u32,
        u32,
        usize,
        u32,
        usize,
        u32,
        *const ImageBarrier,
    );
    pub type PfnCmdCopyImage =
        unsafe extern "system" fn(usize, u64, u32, u64, u32, u32, *const super::VkImageCopy);
    pub type PfnCmdBlitImage =
        unsafe extern "system" fn(usize, u64, u32, u64, u32, u32, *const [i32; 20], u32);
    pub type PfnCmdClearColorImage =
        unsafe extern "system" fn(usize, u64, u32, *const [f32; 4], u32, *const [u32; 5]);
    pub type PfnCmdCopyBufferToImage =
        unsafe extern "system" fn(usize, u64, u64, u32, u32, *const BufferImageCopy);
    pub type PfnCmdCopyImageToBuffer =
        unsafe extern "system" fn(usize, u64, u32, u64, u32, *const BufferImageCopy);
    pub type PfnQueueSubmit = unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32;
    pub type PfnWaitForFences = unsafe extern "system" fn(usize, u32, *const u64, u32, u64) -> i32;
    pub type PfnResetFences = unsafe extern "system" fn(usize, u32, *const u64) -> i32;
    pub type PfnGetFenceStatus = unsafe extern "system" fn(usize, u64) -> i32;
    pub type PfnGetMemoryWin32HandleProperties =
        unsafe extern "system" fn(usize, u32, usize, *mut Win32Props) -> i32;
    pub type PfnImportSemaphoreWin32Handle =
        unsafe extern "system" fn(usize, *const ImportSemaphoreWin32) -> i32;
    pub type PfnWaitSemaphores =
        unsafe extern "system" fn(usize, *const SemaphoreWaitInfo, u64) -> i32;
    pub type PfnInvalidateMappedMemoryRanges =
        unsafe extern "system" fn(usize, u32, *const MappedMemoryRange) -> i32;
    pub type PfnCreateImage =
        unsafe extern "system" fn(usize, *const ImageInfo, usize, *mut u64) -> i32;
    pub type PfnCreateBuffer =
        unsafe extern "system" fn(usize, *const BufferInfo, usize, *mut u64) -> i32;
    pub type PfnAllocateMemory =
        unsafe extern "system" fn(usize, *const MemAlloc, usize, *mut u64) -> i32;
    pub type PfnMapMemory =
        unsafe extern "system" fn(usize, u64, u64, u64, u32, *mut *mut u8) -> i32;
    pub type PfnCreateImageView =
        unsafe extern "system" fn(usize, *const ViewInfo, usize, *mut u64) -> i32;
    pub type PfnCreateSampler =
        unsafe extern "system" fn(usize, *const SamplerInfo, usize, *mut u64) -> i32;
    pub type PfnCreateSetLayout =
        unsafe extern "system" fn(usize, *const SetLayoutInfo, usize, *mut u64) -> i32;
    pub type PfnCreateDescPool =
        unsafe extern "system" fn(usize, *const DescPoolInfo, usize, *mut u64) -> i32;
    pub type PfnAllocDescSets =
        unsafe extern "system" fn(usize, *const SetAllocInfo, *mut u64) -> i32;
    pub type PfnFreeDescSets = unsafe extern "system" fn(usize, u64, u32, *const u64) -> i32;
    pub type PfnUpdateDescSets = unsafe extern "system" fn(usize, u32, *const WriteSet, u32, usize);
    pub type PfnCreatePipelineLayout =
        unsafe extern "system" fn(usize, *const PipelineLayoutInfo, usize, *mut u64) -> i32;
    pub type PfnCreateShaderModule =
        unsafe extern "system" fn(usize, *const ShaderInfo, usize, *mut u64) -> i32;
    pub type PfnCreateRenderPass =
        unsafe extern "system" fn(usize, *const RenderPassInfo, usize, *mut u64) -> i32;
    pub type PfnCreateGraphicsPipelines =
        unsafe extern "system" fn(usize, u64, u32, *const PipelineInfo, usize, *mut u64) -> i32;
    pub type PfnCreateFramebuffer =
        unsafe extern "system" fn(usize, *const FramebufferInfo, usize, *mut u64) -> i32;
    pub type PfnCmdBeginRenderPass = unsafe extern "system" fn(usize, *const PassBegin, u32);
    pub type PfnCmdEndRenderPass = unsafe extern "system" fn(usize);
    pub type PfnCmdBindPipeline = unsafe extern "system" fn(usize, u32, u64);
    pub type PfnCmdBindDescSets =
        unsafe extern "system" fn(usize, u32, u64, u32, u32, *const u64, u32, usize);
    pub type PfnCmdBindVertexBuffers =
        unsafe extern "system" fn(usize, u32, u32, *const u64, *const u64);
    pub type PfnCmdBindIndexBuffer = unsafe extern "system" fn(usize, u64, u64, u32);
    pub type PfnCmdPushConstants =
        unsafe extern "system" fn(usize, u64, u32, u32, u32, *const c_void);
    pub type PfnCmdSetViewport = unsafe extern "system" fn(usize, u32, u32, *const [f32; 6]);
    pub type PfnCmdSetScissor = unsafe extern "system" fn(usize, u32, u32, *const [u32; 4]);
    pub type PfnCmdDraw = unsafe extern "system" fn(usize, u32, u32, u32, u32);
    pub type PfnCmdDrawIndexed = unsafe extern "system" fn(usize, u32, u32, u32, i32, u32);

    #[repr(C)]
    pub struct AppInfo {
        pub s_type: u32,
        pub next: usize,
        pub name: *const c_char,
        pub version: u32,
        pub engine: *const c_char,
        pub engine_version: u32,
        pub api: u32,
    }

    #[repr(C)]
    pub struct InstanceInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub app: *const AppInfo,
        pub layer_count: u32,
        pub layers: usize,
        pub ext_count: u32,
        pub exts: *const *const c_char,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct QueueInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub family: u32,
        pub count: u32,
        pub priorities: *const f32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct DeviceInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub queue_count: u32,
        pub queues: *const QueueInfo,
        pub layer_count: u32,
        pub layers: usize,
        pub ext_count: u32,
        pub exts: *const *const c_char,
        pub features: usize,
    }

    /// `VkWin32SurfaceCreateInfoKHR`.
    #[repr(C)]
    pub struct SurfaceInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub instance: usize,
        pub hwnd: usize,
    }

    #[repr(C)]
    pub struct QueueInfo2 {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub family: u32,
        pub index: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct SwapchainInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub surface: u64,
        pub min_images: u32,
        pub format: u32,
        pub color_space: u32,
        pub width: u32,
        pub height: u32,
        pub layers: u32,
        pub usage: u32,
        pub sharing: u32,
        pub family_count: u32,
        pub families: usize,
        pub transform: u32,
        pub alpha: u32,
        pub mode: u32,
        pub clipped: u32,
        pub old: u64,
    }

    #[repr(C)]
    pub struct PresentInfo {
        pub s_type: u32,
        pub next: usize,
        pub wait_count: u32,
        pub waits: *const u64,
        pub swap_count: u32,
        pub swaps: *const u64,
        pub indices: *const u32,
        pub results: *mut i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct AcquireNextImageInfo {
        pub s_type: u32,
        pub next: usize,
        pub swapchain: u64,
        pub timeout: u64,
        pub semaphore: u64,
        pub fence: u64,
        pub device_mask: u32,
    }

    #[repr(C)]
    pub struct ImageFormatListInfo {
        pub s_type: u32,
        pub next: usize,
        pub view_format_count: u32,
        pub view_formats: *const u32,
    }

    /// sType, pNext, flags and one more u32: command pool (queue family), fence and
    /// semaphore create infos.
    #[repr(C)]
    pub struct Flagged {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub extra: u32,
    }

    #[repr(C)]
    pub struct BeginInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub inheritance: usize,
    }

    #[repr(C)]
    pub struct BufferImageCopy {
        pub offset: u64,
        pub row_length: u32,
        pub image_height: u32,
        pub aspect: u32,
        pub mip: u32,
        pub base_layer: u32,
        pub layers: u32,
        pub x: i32,
        pub y: i32,
        pub z: i32,
        pub w: u32,
        pub h: u32,
        pub d: u32,
    }

    impl BufferImageCopy {
        /// Construct a 2D color-aspect copy region at origin `(0, 0, 0)` with extent `(w, h, 1)`.
        pub const fn color_2d(
            offset: u64,
            row_length: u32,
            image_height: u32,
            w: u32,
            h: u32,
        ) -> Self {
            Self {
                offset,
                row_length,
                image_height,
                aspect: 1,
                mip: 0,
                base_layer: 0,
                layers: 1,
                x: 0,
                y: 0,
                z: 0,
                w,
                h,
                d: 1,
            }
        }
    }

    #[repr(C)]
    pub struct SetLayoutBinding {
        pub binding: u32,
        pub desc_type: u32,
        pub count: u32,
        pub stages: u32,
        pub samplers: usize,
    }

    #[repr(C)]
    pub struct SetLayoutInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub count: u32,
        pub bindings: *const SetLayoutBinding,
    }

    #[repr(C)]
    pub struct WriteSet {
        pub s_type: u32,
        pub next: usize,
        pub set: u64,
        pub binding: u32,
        pub elem: u32,
        pub count: u32,
        pub desc_type: u32,
        pub image: *const ImageDesc,
        pub buffer: usize,
        pub texel: usize,
    }

    #[repr(C)]
    pub struct VertexBinding {
        pub binding: u32,
        pub stride: u32,
        pub input_rate: u32,
    }

    #[repr(C)]
    pub struct VertexAttribute {
        pub location: u32,
        pub binding: u32,
        pub format: u32,
        pub offset: u32,
    }

    #[repr(C)]
    pub struct VertexInput {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub binding_count: u32,
        pub bindings: usize,
        pub attribute_count: u32,
        pub attributes: usize,
    }

    #[repr(C)]
    pub struct PipelineInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub stage_count: u32,
        pub stages: *const StageInfo,
        pub vertex: *const VertexInput,
        pub assembly: *const InputAssembly,
        pub tess: usize,
        pub viewport: *const ViewportState,
        pub raster: *const Raster,
        pub multi: *const Multisample,
        pub depth: usize,
        pub blend: *const BlendState,
        pub dynamic: *const DynamicState,
        pub layout: u64,
        pub pass: u64,
        pub subpass: u32,
        pub base: u64,
        pub base_index: i32,
    }

    #[repr(C)]
    pub struct Subpass {
        pub flags: u32,
        pub bind_point: u32,
        pub input_count: u32,
        pub inputs: usize,
        pub color_count: u32,
        pub colors: *const [u32; 2],
        pub resolve: usize,
        pub depth: usize,
        pub preserve_count: u32,
        pub preserve: usize,
    }

    #[repr(C)]
    pub struct RenderPassInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub attachment_count: u32,
        pub attachments: *const [u32; 9],
        pub subpass_count: u32,
        pub subpasses: *const Subpass,
        pub dep_count: u32,
        pub deps: usize,
    }

    #[repr(C)]
    pub struct PassBegin {
        pub s_type: u32,
        pub next: usize,
        pub pass: u64,
        pub framebuffer: u64,
        pub area: [u32; 4],
        pub clear_count: u32,
        pub clears: *const [f32; 4],
    }

    #[repr(C)]
    pub struct AllocInfo {
        pub s_type: u32,
        pub next: usize,
        pub pool: u64,
        pub level: u32,
        pub count: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct ImageBarrier {
        pub s_type: u32,
        pub next: usize,
        pub src_access: u32,
        pub dst_access: u32,
        pub old_layout: u32,
        pub new_layout: u32,
        pub src_family: u32,
        pub dst_family: u32,
        pub image: u64,
        pub aspect: u32,
        pub base_mip: u32,
        pub mips: u32,
        pub base_layer: u32,
        pub layers: u32,
    }

    #[repr(C)]
    pub struct SubmitInfo {
        pub s_type: u32,
        pub next: usize,
        pub wait_count: u32,
        pub waits: *const u64,
        pub stages: *const u32,
        pub cmd_count: u32,
        pub cmds: *const usize,
        pub signal_count: u32,
        pub signals: *const u64,
    }

    #[repr(C)]
    pub struct BufferInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub size: u64,
        pub usage: u32,
        pub sharing: u32,
        pub family_count: u32,
        pub families: usize,
    }

    #[repr(C)]
    pub struct MemAlloc {
        pub s_type: u32,
        pub next: usize,
        pub size: u64,
        pub type_index: u32,
    }

    #[repr(C)]
    pub struct ImageInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub image_type: u32,
        pub format: u32,
        pub extent: [u32; 3],
        pub mips: u32,
        pub layers: u32,
        pub samples: u32,
        pub tiling: u32,
        pub usage: u32,
        pub sharing: u32,
        pub family_count: u32,
        pub families: usize,
        pub initial_layout: u32,
    }

    #[repr(C)]
    pub struct ViewInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub image: u64,
        pub view_type: u32,
        pub format: u32,
        pub components: [u32; 4],
        /// aspect, base mip, mip count, base layer, layer count.
        pub range: [u32; 5],
    }

    #[repr(C)]
    pub struct SamplerInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub mag: u32,
        pub min: u32,
        pub mipmap: u32,
        pub address: [u32; 3],
        pub lod_bias: f32,
        pub anisotropy: u32,
        pub max_anisotropy: f32,
        pub compare: u32,
        pub compare_op: u32,
        pub min_lod: f32,
        pub max_lod: f32,
        pub border: u32,
        pub unnormalized: u32,
    }

    #[repr(C)]
    pub struct DescPoolInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub max_sets: u32,
        pub size_count: u32,
        /// (type, count) pairs.
        pub sizes: *const [u32; 2],
    }

    #[repr(C)]
    pub struct SetAllocInfo {
        pub s_type: u32,
        pub next: usize,
        pub pool: u64,
        pub count: u32,
        pub layouts: *const u64,
    }

    #[repr(C)]
    pub struct ImageDesc {
        pub sampler: u64,
        pub view: u64,
        pub layout: u32,
    }

    #[repr(C)]
    pub struct PipelineLayoutInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub set_count: u32,
        pub sets: *const u64,
        pub push_count: u32,
        /// (stages, offset, size).
        pub pushes: *const [u32; 3],
    }

    #[repr(C)]
    pub struct ShaderInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub size: usize,
        pub code: *const u32,
    }

    #[repr(C)]
    pub struct StageInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub stage: u32,
        pub module: u64,
        pub name: *const c_char,
        pub specialization: usize,
    }

    /// sType, pNext, flags, topology, primitiveRestartEnable.
    #[repr(C)]
    pub struct InputAssembly {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub topology: u32,
        pub restart: u32,
    }

    #[repr(C)]
    pub struct ViewportState {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub viewport_count: u32,
        pub viewports: usize,
        pub scissor_count: u32,
        pub scissors: usize,
    }

    #[repr(C)]
    pub struct Raster {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub depth_clamp: u32,
        pub discard: u32,
        pub polygon: u32,
        pub cull: u32,
        pub front: u32,
        pub depth_bias: u32,
        pub bias: [f32; 3],
        pub line_width: f32,
    }

    #[repr(C)]
    pub struct Multisample {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub samples: u32,
        pub sample_shading: u32,
        pub min_sample_shading: f32,
        pub mask: usize,
        pub alpha_to_coverage: u32,
        pub alpha_to_one: u32,
    }

    #[repr(C)]
    pub struct BlendState {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub logic_enable: u32,
        pub logic_op: u32,
        pub count: u32,
        /// enable, src colour, dst colour, op, src alpha, dst alpha, op, write mask.
        pub attachments: *const [u32; 8],
        pub constants: [f32; 4],
    }

    #[repr(C)]
    pub struct DynamicState {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub count: u32,
        pub states: *const u32,
    }

    #[repr(C)]
    pub struct FramebufferInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub pass: u64,
        pub count: u32,
        pub attachments: *const u64,
        pub width: u32,
        pub height: u32,
        pub layers: u32,
    }

    /// `VkPhysicalDeviceTimelineSemaphoreFeatures` (`sType = 1000207000`).
    #[repr(C)]
    pub struct TimelineSemaphoreFeatures {
        pub s_type: u32,
        pub next: usize,
        pub timeline_semaphore: u32,
    }

    /// `VkSemaphoreWaitInfo` (`sType = 1000207004`).
    #[repr(C)]
    pub struct SemaphoreWaitInfo {
        pub s_type: u32,
        pub next: usize,
        pub flags: u32,
        pub semaphore_count: u32,
        pub semaphores: *const u64,
        pub values: *const u64,
    }

    /// `VkSemaphoreTypeCreateInfo` (`sType = 1000207002`).
    #[repr(C)]
    pub struct SemaphoreTypeInfo {
        pub s_type: u32,
        pub next: usize,
        pub semaphore_type: u32,
        pub initial_value: u64,
    }

    /// `VkImportSemaphoreWin32HandleInfoKHR` (`sType = 1000078000`).
    #[repr(C)]
    pub struct ImportSemaphoreWin32 {
        pub s_type: u32,
        pub next: usize,
        pub semaphore: u64,
        pub flags: u32,
        pub handle_type: u32,
        pub handle: usize,
        pub name: usize,
    }

    /// `VkTimelineSemaphoreSubmitInfo` (`sType = 1000207003`).
    #[repr(C)]
    pub struct TimelineSubmitInfo {
        pub s_type: u32,
        pub next: usize,
        pub wait_count: u32,
        pub wait_values: *const u64,
        pub signal_count: u32,
        pub signal_values: *const u64,
    }

    /// `VkBufferMemoryBarrier` (`sType = 44`).
    #[repr(C)]
    pub struct BufferBarrier {
        pub s_type: u32,
        pub next: usize,
        pub src_access: u32,
        pub dst_access: u32,
        pub src_family: u32,
        pub dst_family: u32,
        pub buffer: u64,
        pub offset: u64,
        pub size: u64,
    }

    /// `VkMappedMemoryRange` (`sType = 6`).
    #[repr(C)]
    pub struct MappedMemoryRange {
        pub s_type: u32,
        pub next: usize,
        pub memory: u64,
        pub offset: u64,
        pub size: u64,
    }

    /// `VkMemoryWin32HandlePropertiesKHR` (`sType = 1000073001`).
    #[repr(C)]
    pub struct Win32Props {
        pub s_type: u32,
        pub next: usize,
        pub bits: u32,
    }

    /// `VkExternalMemoryImageCreateInfo` (`sType = 1000072001`).
    #[repr(C)]
    pub struct ExternalImage {
        pub s_type: u32,
        pub next: usize,
        pub handle_types: u32,
    }

    /// `VkImportMemoryWin32HandleInfoKHR` (`sType = 1000073000`).
    #[repr(C)]
    pub struct ImportWin32Memory {
        pub s_type: u32,
        pub next: usize,
        pub handle_type: u32,
        pub handle: usize,
        pub name: usize,
    }

    /// `VkMemoryDedicatedAllocateInfo` (`sType = 1000127001`).
    #[repr(C)]
    pub struct DedicatedAlloc {
        pub s_type: u32,
        pub next: usize,
        pub image: u64,
        pub buffer: u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn vulkan_structure_types_and_constants_match_spec() {
        assert_eq!(VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, 3);
        assert_eq!(VK_STRUCTURE_TYPE_SUBMIT_INFO, 4);
        assert_eq!(VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, 5);
        assert_eq!(VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, 8);
        assert_eq!(VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, 9);
        assert_eq!(VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, 14);
        assert_eq!(VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, 39);
        assert_eq!(VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, 40);
        assert_eq!(VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, 42);
        assert_eq!(VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, 45);
        assert_eq!(VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR, 1000001000);
        assert_eq!(VK_STRUCTURE_TYPE_PRESENT_INFO_KHR, 1000001001);
        assert_eq!(VK_STRUCTURE_TYPE_ACQUIRE_NEXT_IMAGE_INFO_KHR, 1000060010);
        assert_eq!(VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, 1000147000);
        assert_eq!(
            VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO,
            1_000_207_003
        );
        assert_eq!(VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO, 1_000_207_004);
        assert_eq!(VK_TIMEOUT, 2);
        assert_eq!(VK_INCOMPLETE, 5);
        assert_eq!(VK_ERROR_OUT_OF_DATE_KHR, -1000001004);
        assert_eq!(
            VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
            1000072001
        );
        assert_eq!(VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO, 1000072002);
        assert_eq!(VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR, 1000074002);
        assert_eq!(
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_SEMAPHORE_INFO,
            1000076000
        );
        assert_eq!(VK_STRUCTURE_TYPE_EXTERNAL_SEMAPHORE_PROPERTIES, 1000076001);
        assert_eq!(VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO, 1000077000);
        assert_eq!(VK_STRUCTURE_TYPE_SEMAPHORE_GET_FD_INFO_KHR, 1000079001);
        assert_eq!(VK_STRUCTURE_TYPE_EXPORT_FENCE_CREATE_INFO, 1000113000);
        assert_eq!(VK_STRUCTURE_TYPE_FENCE_GET_FD_INFO_KHR, 1000115001);
        assert_eq!(VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, 1000127001);
        assert_eq!(
            VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT,
            1000158003
        );
        assert_eq!(
            VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT,
            1000158005
        );
        assert_eq!(VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT, 0x0000_0200);
        assert_eq!(VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT, 0x0000_0001);
        assert_eq!(VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT, 0x0000_0010);
        assert_eq!(VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT, 0x0000_0001);
        assert_eq!(VK_EXTERNAL_FENCE_HANDLE_TYPE_SYNC_FD_BIT, 0x0000_0008);
        assert_eq!(VK_IMAGE_TILING_LINEAR, 1);
        assert_eq!(VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT, 1000158000);
        assert_eq!(VK_IMAGE_ASPECT_MEMORY_PLANE_0_BIT_EXT, 0x0000_0080);
        assert_eq!(VK_QUEUE_FAMILY_EXTERNAL, 0xFFFF_FFFE);
    }

    #[test]
    fn vulkan_struct_layouts_match_c_abi() {
        assert_eq!(size_of::<VkExtensionProperties>(), 260);
        assert_eq!(size_of::<VkPhysicalDeviceMemoryProperties>(), 520);
        assert_eq!(size_of::<VkMemoryRequirements>(), 24);
        assert_eq!(size_of::<VkSubresourceLayout>(), 40);
        assert_eq!(size_of::<VkImageCopy>(), 68);
        assert_eq!(
            offset_of!(VkExternalMemoryImageCreateInfo, handle_types),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkExportMemoryAllocateInfo, handle_types),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkMemoryDedicatedAllocateInfo, image),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkMemoryGetFdInfoKHR, memory),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkPhysicalDeviceExternalSemaphoreInfo, handle_type),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(
                VkExternalSemaphoreProperties,
                export_from_imported_handle_types
            ),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkExternalSemaphoreProperties, external_semaphore_features),
            size_of::<usize>() * 2 + 8
        );
        assert_eq!(
            offset_of!(VkExportSemaphoreCreateInfo, handle_types),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkSemaphoreGetFdInfoKHR, semaphore),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkExportFenceCreateInfo, handle_types),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkFenceGetFdInfoKHR, fence),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkImageDrmFormatModifierPropertiesEXT, drm_format_modifier),
            size_of::<usize>() * 2
        );
        assert_eq!(size_of::<VkDrmFormatModifierPropertiesEXT>(), 16);
        assert_eq!(
            offset_of!(VkPhysicalDeviceIDProperties, device_uuid),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkPhysicalDeviceIDProperties, driver_uuid),
            size_of::<usize>() * 2 + 16
        );
        assert_eq!(
            offset_of!(
                VkDrmFormatModifierPropertiesListEXT,
                p_drm_format_modifier_properties
            ),
            size_of::<usize>() * 3
        );
        assert_eq!(
            offset_of!(
                VkPhysicalDeviceImageDrmFormatModifierInfoEXT,
                drm_format_modifier
            ),
            size_of::<usize>() * 2
        );
        assert_eq!(size_of::<VkImageFormatProperties>(), 32);
        assert_eq!(size_of::<VkExternalMemoryProperties>(), 12);
        assert_eq!(
            offset_of!(VkAcquireNextImageInfoKHR, swapchain),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkAcquireNextImageInfoKHR, device_mask),
            size_of::<usize>() * 2 + 32
        );
        assert_eq!(
            offset_of!(VkImageFormatListCreateInfo, view_format_count),
            size_of::<usize>() * 2
        );
        assert_eq!(
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
            1_000_059_006
        );
        assert_eq!(
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
            1_000_237_000
        );
        assert_eq!(
            offset_of!(VkPhysicalDeviceMemoryProperties2, memory_properties),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkPhysicalDeviceMemoryBudgetPropertiesEXT, heap_budget),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkPhysicalDeviceMemoryBudgetPropertiesEXT, heap_usage),
            size_of::<usize>() * 2 + size_of::<VkDeviceSize>() * VK_MAX_MEMORY_HEAPS
        );
        assert_eq!(
            offset_of!(
                VkImageDrmFormatModifierExplicitCreateInfoEXT,
                drm_format_modifier
            ),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkMemoryFdPropertiesKHR, memory_type_bits),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkImportMemoryFdInfoKHR, handle_type),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkImportMemoryFdInfoKHR, fd),
            size_of::<usize>() * 2 + 4
        );
        assert_eq!(
            offset_of!(VkImportSemaphoreFdInfoKHR, semaphore),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkImportSemaphoreFdInfoKHR, fd),
            size_of::<usize>() * 2 + 16
        );
    }

    #[test]
    fn raw_structs_match_canonical_vk_sizes() {
        assert_eq!(size_of::<raw::AppInfo>(), size_of::<VkApplicationInfo>());
        assert_eq!(
            size_of::<raw::InstanceInfo>(),
            size_of::<VkInstanceCreateInfo>()
        );
        assert_eq!(
            size_of::<raw::QueueInfo>(),
            size_of::<VkDeviceQueueCreateInfo>()
        );
        assert_eq!(
            size_of::<raw::DeviceInfo>(),
            size_of::<VkDeviceCreateInfo>()
        );
        assert_eq!(
            size_of::<raw::QueueInfo2>(),
            size_of::<VkDeviceQueueInfo2>()
        );
        assert_eq!(
            size_of::<raw::SwapchainInfo>(),
            size_of::<VkSwapchainCreateInfoKHR>()
        );
        assert_eq!(size_of::<raw::PresentInfo>(), size_of::<VkPresentInfoKHR>());
        assert_eq!(
            size_of::<raw::AcquireNextImageInfo>(),
            size_of::<VkAcquireNextImageInfoKHR>()
        );
        assert_eq!(
            size_of::<raw::ImageFormatListInfo>(),
            size_of::<VkImageFormatListCreateInfo>()
        );
        assert_eq!(
            size_of::<raw::BeginInfo>(),
            size_of::<VkCommandBufferBeginInfo>()
        );
        assert_eq!(
            size_of::<raw::ImageBarrier>(),
            size_of::<VkImageMemoryBarrier>()
        );
        assert_eq!(size_of::<raw::SubmitInfo>(), size_of::<VkSubmitInfo>());
        assert_eq!(size_of::<raw::ImageInfo>(), size_of::<VkImageCreateInfo>());
        assert_eq!(
            size_of::<raw::MemAlloc>(),
            size_of::<VkMemoryAllocateInfo>()
        );
        assert_eq!(
            size_of::<raw::AllocInfo>(),
            size_of::<VkCommandBufferAllocateInfo>()
        );
        assert_eq!(size_of::<raw::BufferImageCopy>(), 56);
        assert_eq!(offset_of!(raw::SetLayoutBinding, samplers), 16);
        assert_eq!(offset_of!(raw::WriteSet, set), size_of::<usize>() * 2);
        assert_eq!(offset_of!(raw::PassBegin, pass), size_of::<usize>() * 2);
        assert_eq!(
            size_of::<raw::ExternalImage>(),
            size_of::<VkExternalMemoryImageCreateInfo>()
        );
        assert_eq!(
            size_of::<raw::DedicatedAlloc>(),
            size_of::<VkMemoryDedicatedAllocateInfo>()
        );
        assert_eq!(
            offset_of!(raw::TimelineSemaphoreFeatures, timeline_semaphore),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(raw::SemaphoreWaitInfo, flags),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(raw::SemaphoreTypeInfo, semaphore_type),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(raw::ImportSemaphoreWin32, semaphore),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(raw::TimelineSubmitInfo, wait_count),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(raw::BufferBarrier, buffer),
            size_of::<usize>() * 2 + 16
        );
        assert_eq!(
            offset_of!(raw::MappedMemoryRange, memory),
            size_of::<usize>() * 2
        );
        assert_eq!(offset_of!(raw::Win32Props, bits), size_of::<usize>() * 2);
        assert_eq!(
            offset_of!(raw::ImportWin32Memory, handle_type),
            size_of::<usize>() * 2
        );
        assert_eq!(VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, 6);
        assert_eq!(VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER, 44);
        assert_eq!(VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, 51);
        assert_eq!(
            VK_STRUCTURE_TYPE_IMPORT_MEMORY_WIN32_HANDLE_INFO_KHR,
            1_000_073_000
        );
        assert_eq!(
            VK_STRUCTURE_TYPE_MEMORY_WIN32_HANDLE_PROPERTIES_KHR,
            1_000_073_001
        );
        assert_eq!(
            VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_WIN32_HANDLE_INFO_KHR,
            1_000_078_000
        );
        assert_eq!(
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES,
            1_000_207_000
        );
        assert_eq!(VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, 1_000_207_002);
        assert_eq!(VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT, 0x8);
        assert_eq!(VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT, 0x8);
        assert_eq!(VK_SEMAPHORE_TYPE_TIMELINE, 1);
    }
}
