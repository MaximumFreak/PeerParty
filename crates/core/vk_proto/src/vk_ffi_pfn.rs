//! Canonical `extern "C"` Vulkan function pointer type aliases (`PFN_vk*`).

use std::ffi::{c_char, c_int, c_void};

use super::*;

/// `PFN_vkVoidFunction`.
pub type PfnVkVoidFunction = Option<unsafe extern "C" fn()>;
/// `PFN_vkGetInstanceProcAddr`.
pub type PfnVkGetInstanceProcAddr =
    unsafe extern "C" fn(VkInstance, *const c_char) -> PfnVkVoidFunction;
/// `PFN_vkGetDeviceProcAddr`.
pub type PfnVkGetDeviceProcAddr =
    unsafe extern "C" fn(VkDevice, *const c_char) -> PfnVkVoidFunction;

/// `PFN_vkCreateInstance`.
pub type PfnVkCreateInstance =
    unsafe extern "C" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> VkResult;
/// `PFN_vkDestroyInstance`.
pub type PfnVkDestroyInstance = unsafe extern "C" fn(VkInstance, *const c_void);
/// `PFN_vkEnumeratePhysicalDevices`.
pub type PfnVkEnumeratePhysicalDevices =
    unsafe extern "C" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult;
/// `PFN_vkCreateDevice`.
pub type PfnVkCreateDevice = unsafe extern "C" fn(
    VkPhysicalDevice,
    *const VkDeviceCreateInfo,
    *const c_void,
    *mut VkDevice,
) -> VkResult;
/// `PFN_vkDestroyDevice`.
pub type PfnVkDestroyDevice = unsafe extern "C" fn(VkDevice, *const c_void);
/// `PFN_vkEnumerateDeviceExtensionProperties`.
pub type PfnVkEnumerateDeviceExtensionProperties = unsafe extern "C" fn(
    VkPhysicalDevice,
    *const c_char,
    *mut u32,
    *mut VkExtensionProperties,
) -> VkResult;
/// `PFN_vkGetPhysicalDeviceMemoryProperties`.
pub type PfnVkGetPhysicalDeviceMemoryProperties =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties);
/// `PFN_vkGetPhysicalDeviceMemoryProperties2`.
pub type PfnVkGetPhysicalDeviceMemoryProperties2 =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties2);
/// `PFN_vkGetPhysicalDeviceProperties2`.
pub type PfnVkGetPhysicalDeviceProperties2 =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceProperties2);
/// `PFN_vkGetPhysicalDeviceFormatProperties2`.
pub type PfnVkGetPhysicalDeviceFormatProperties2 =
    unsafe extern "C" fn(VkPhysicalDevice, VkFormat, *mut VkFormatProperties2);
/// `PFN_vkGetPhysicalDeviceImageFormatProperties2`.
pub type PfnVkGetPhysicalDeviceImageFormatProperties2 = unsafe extern "C" fn(
    VkPhysicalDevice,
    *const VkPhysicalDeviceImageFormatInfo2,
    *mut VkImageFormatProperties2,
) -> VkResult;
/// `PFN_vkGetPhysicalDeviceExternalSemaphoreProperties`.
pub type PfnVkGetPhysicalDeviceExternalSemaphoreProperties = unsafe extern "C" fn(
    VkPhysicalDevice,
    *const VkPhysicalDeviceExternalSemaphoreInfo,
    *mut VkExternalSemaphoreProperties,
);
/// `PFN_vkGetDeviceQueue`.
pub type PfnVkGetDeviceQueue = unsafe extern "C" fn(VkDevice, u32, u32, *mut VkQueue);
/// `PFN_vkGetDeviceQueue2`.
pub type PfnVkGetDeviceQueue2 =
    unsafe extern "C" fn(VkDevice, *const VkDeviceQueueInfo2, *mut VkQueue);

/// `PFN_vkCreateSwapchainKHR`.
pub type PfnVkCreateSwapchainKHR = unsafe extern "C" fn(
    VkDevice,
    *const VkSwapchainCreateInfoKHR,
    *const c_void,
    *mut VkSwapchainKHR,
) -> VkResult;
/// `PFN_vkDestroySwapchainKHR`.
pub type PfnVkDestroySwapchainKHR = unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *const c_void);
/// `PFN_vkGetSwapchainImagesKHR`.
pub type PfnVkGetSwapchainImagesKHR =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *mut u32, *mut VkImage) -> VkResult;
/// `PFN_vkAcquireNextImageKHR`.
pub type PfnVkAcquireNextImageKHR =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, u64, VkSemaphore, VkFence, *mut u32) -> VkResult;
/// `PFN_vkAcquireNextImage2KHR`.
pub type PfnVkAcquireNextImage2KHR =
    unsafe extern "C" fn(VkDevice, *const VkAcquireNextImageInfoKHR, *mut u32) -> VkResult;
/// `PFN_vkReleaseSwapchainImagesEXT`.
pub type PfnVkReleaseSwapchainImagesEXT =
    unsafe extern "C" fn(VkDevice, *const VkReleaseSwapchainImagesInfoEXT) -> VkResult;
/// `PFN_vkWaitForPresentKHR`.
pub type PfnVkWaitForPresentKHR =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, u64, u64) -> VkResult;
/// `PFN_vkWaitForPresent2KHR`.
pub type PfnVkWaitForPresent2KHR =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *const c_void) -> VkResult;
/// `PFN_vkSetSwapchainPresentTimingQueueSizeEXT`.
pub type PfnVkSetSwapchainPresentTimingQueueSizeEXT =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, u32) -> VkResult;
/// `PFN_vkGetSwapchainTimingPropertiesEXT`.
pub type PfnVkGetSwapchainTimingPropertiesEXT = unsafe extern "C" fn(
    VkDevice,
    VkSwapchainKHR,
    *mut VkSwapchainTimingPropertiesEXT,
    *mut u64,
) -> VkResult;
/// `PFN_vkGetSwapchainTimeDomainPropertiesEXT`.
pub type PfnVkGetSwapchainTimeDomainPropertiesEXT = unsafe extern "C" fn(
    VkDevice,
    VkSwapchainKHR,
    *mut VkSwapchainTimeDomainPropertiesEXT,
    *mut u64,
) -> VkResult;
/// `PFN_vkGetPastPresentationTimingEXT`.
pub type PfnVkGetPastPresentationTimingEXT = unsafe extern "C" fn(
    VkDevice,
    *const VkPastPresentationTimingInfoEXT,
    *mut VkPastPresentationTimingPropertiesEXT,
) -> VkResult;
/// `PFN_vkGetCalibratedTimestampsKHR`.
pub type PfnVkGetCalibratedTimestampsKHR = unsafe extern "C" fn(
    VkDevice,
    u32,
    *const VkCalibratedTimestampInfoKHR,
    *mut u64,
    *mut u64,
) -> VkResult;
/// `PFN_vkSetHdrMetadataEXT`.
pub type PfnVkSetHdrMetadataEXT =
    unsafe extern "C" fn(VkDevice, u32, *const VkSwapchainKHR, *const VkHdrMetadataEXT);
/// `PFN_vkSetLatencySleepModeNV`.
pub type PfnVkSetLatencySleepModeNV =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *const c_void) -> VkResult;
/// `PFN_vkSetLatencyMarkerNV`.
pub type PfnVkSetLatencyMarkerNV = unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *const c_void);
/// `PFN_vkLatencySleepNV`.
pub type PfnVkLatencySleepNV =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *mut VkLatencySleepInfoNV) -> VkResult;
/// `PFN_vkGetLatencyTimingsNV`.
pub type PfnVkGetLatencyTimingsNV =
    unsafe extern "C" fn(VkDevice, VkSwapchainKHR, *mut VkGetLatencyMarkerInfoNV);
/// `PFN_vkSignalSemaphore`.
pub type PfnVkSignalSemaphore =
    unsafe extern "C" fn(VkDevice, *const VkSemaphoreSignalInfo) -> VkResult;
/// `PFN_vkQueuePresentKHR`.
pub type PfnVkQueuePresentKHR = unsafe extern "C" fn(VkQueue, *const VkPresentInfoKHR) -> VkResult;
/// `PFN_vkQueueSubmit2`.
pub type PfnVkQueueSubmit2 = unsafe extern "C" fn(VkQueue, u32, *const c_void, VkFence) -> VkResult;

/// `PFN_vkCreateImage`.
pub type PfnVkCreateImage = unsafe extern "C" fn(
    VkDevice,
    *const VkImageCreateInfo,
    *const c_void,
    *mut VkImage,
) -> VkResult;
/// `PFN_vkDestroyImage`.
pub type PfnVkDestroyImage = unsafe extern "C" fn(VkDevice, VkImage, *const c_void);
/// `PFN_vkGetImageMemoryRequirements`.
pub type PfnVkGetImageMemoryRequirements =
    unsafe extern "C" fn(VkDevice, VkImage, *mut VkMemoryRequirements);
/// `PFN_vkGetImageSubresourceLayout`.
pub type PfnVkGetImageSubresourceLayout =
    unsafe extern "C" fn(VkDevice, VkImage, *const VkImageSubresource, *mut VkSubresourceLayout);
/// `PFN_vkGetImageDrmFormatModifierPropertiesEXT`.
pub type PfnVkGetImageDrmFormatModifierPropertiesEXT =
    unsafe extern "C" fn(VkDevice, VkImage, *mut VkImageDrmFormatModifierPropertiesEXT) -> VkResult;
/// `PFN_vkAllocateMemory`.
pub type PfnVkAllocateMemory = unsafe extern "C" fn(
    VkDevice,
    *const VkMemoryAllocateInfo,
    *const c_void,
    *mut VkDeviceMemory,
) -> VkResult;
/// `PFN_vkFreeMemory`.
pub type PfnVkFreeMemory = unsafe extern "C" fn(VkDevice, VkDeviceMemory, *const c_void);
/// `PFN_vkBindImageMemory`.
pub type PfnVkBindImageMemory =
    unsafe extern "C" fn(VkDevice, VkImage, VkDeviceMemory, VkDeviceSize) -> VkResult;
/// `PFN_vkGetMemoryFdKHR`.
pub type PfnVkGetMemoryFdKHR =
    unsafe extern "C" fn(VkDevice, *const VkMemoryGetFdInfoKHR, *mut c_int) -> VkResult;

/// `PFN_vkCreateCommandPool`.
pub type PfnVkCreateCommandPool = unsafe extern "C" fn(
    VkDevice,
    *const VkCommandPoolCreateInfo,
    *const c_void,
    *mut VkCommandPool,
) -> VkResult;
/// `PFN_vkDestroyCommandPool`.
pub type PfnVkDestroyCommandPool = unsafe extern "C" fn(VkDevice, VkCommandPool, *const c_void);
/// `PFN_vkAllocateCommandBuffers`.
pub type PfnVkAllocateCommandBuffers = unsafe extern "C" fn(
    VkDevice,
    *const VkCommandBufferAllocateInfo,
    *mut VkCommandBuffer,
) -> VkResult;
/// `PFN_vkResetCommandBuffer`.
pub type PfnVkResetCommandBuffer = unsafe extern "C" fn(VkCommandBuffer, VkFlags) -> VkResult;
/// `PFN_vkBeginCommandBuffer`.
pub type PfnVkBeginCommandBuffer =
    unsafe extern "C" fn(VkCommandBuffer, *const VkCommandBufferBeginInfo) -> VkResult;
/// `PFN_vkEndCommandBuffer`.
pub type PfnVkEndCommandBuffer = unsafe extern "C" fn(VkCommandBuffer) -> VkResult;
/// `PFN_vkCmdPipelineBarrier`.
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
/// `PFN_vkCmdCopyImage`.
pub type PfnVkCmdCopyImage =
    unsafe extern "C" fn(VkCommandBuffer, VkImage, u32, VkImage, u32, u32, *const VkImageCopy);
/// `PFN_vkQueueSubmit`.
pub type PfnVkQueueSubmit =
    unsafe extern "C" fn(VkQueue, u32, *const VkSubmitInfo, VkFence) -> VkResult;

/// `PFN_vkCreateFence`.
pub type PfnVkCreateFence = unsafe extern "C" fn(
    VkDevice,
    *const VkFenceCreateInfo,
    *const c_void,
    *mut VkFence,
) -> VkResult;
/// `PFN_vkDestroyFence`.
pub type PfnVkDestroyFence = unsafe extern "C" fn(VkDevice, VkFence, *const c_void);
/// `PFN_vkResetFences`.
pub type PfnVkResetFences = unsafe extern "C" fn(VkDevice, u32, *const VkFence) -> VkResult;
/// `PFN_vkGetFenceStatus`.
pub type PfnVkGetFenceStatus = unsafe extern "C" fn(VkDevice, VkFence) -> VkResult;
/// `PFN_vkGetFenceFdKHR`.
pub type PfnVkGetFenceFdKHR =
    unsafe extern "C" fn(VkDevice, *const VkFenceGetFdInfoKHR, *mut c_int) -> VkResult;

/// `PFN_vkCreateSemaphore`.
pub type PfnVkCreateSemaphore = unsafe extern "C" fn(
    VkDevice,
    *const VkSemaphoreCreateInfo,
    *const c_void,
    *mut VkSemaphore,
) -> VkResult;
/// `PFN_vkDestroySemaphore`.
pub type PfnVkDestroySemaphore = unsafe extern "C" fn(VkDevice, VkSemaphore, *const c_void);
/// `PFN_vkGetSemaphoreFdKHR`.
pub type PfnVkGetSemaphoreFdKHR =
    unsafe extern "C" fn(VkDevice, *const VkSemaphoreGetFdInfoKHR, *mut c_int) -> VkResult;
/// `PFN_vkDeviceWaitIdle`.
pub type PfnVkDeviceWaitIdle = unsafe extern "C" fn(VkDevice) -> VkResult;
