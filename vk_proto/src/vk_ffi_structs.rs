//! Core and WSI `#[repr(C)]` Vulkan struct definitions.

use std::ffi::{c_char, c_void};

use super::*;

/// `VkBaseInStructure`.
#[repr(C)]
pub struct VkBaseInStructure {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Pointer to the next read-only structure in the `pNext` chain.
    pub p_next: *const VkBaseInStructure,
}

/// `VkBaseOutStructure`.
#[repr(C)]
pub struct VkBaseOutStructure {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Pointer to the next mutable structure in the `pNext` chain.
    pub p_next: *mut VkBaseOutStructure,
}

/// `VkApplicationInfo`.
#[repr(C)]
pub struct VkApplicationInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Optional UTF-8 application name.
    pub p_application_name: *const c_char,
    /// Application-defined version number.
    pub application_version: u32,
    /// Optional UTF-8 engine name.
    pub p_engine_name: *const c_char,
    /// Engine-defined version number.
    pub engine_version: u32,
    /// Highest Vulkan API version the application is designed to use.
    pub api_version: u32,
}

/// `VkDeviceQueueCreateInfo`.
#[repr(C)]
pub struct VkDeviceQueueCreateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Queue creation flags.
    pub flags: VkFlags,
    /// Queue family index.
    pub queue_family_index: u32,
    /// Number of queues to create.
    pub queue_count: u32,
    /// Per-queue priority array.
    pub p_queue_priorities: *const f32,
}

/// `VkInstanceCreateInfo`.
#[repr(C)]
pub struct VkInstanceCreateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Instance creation flags.
    pub flags: VkFlags,
    /// Optional pointer to [`VkApplicationInfo`].
    pub p_application_info: *const c_void,
    /// Number of enabled layers.
    pub enabled_layer_count: u32,
    /// Enabled layer name array.
    pub pp_enabled_layer_names: *const *const c_char,
    /// Number of enabled instance extensions.
    pub enabled_extension_count: u32,
    /// Enabled instance extension name array.
    pub pp_enabled_extension_names: *const *const c_char,
}

/// `VkDeviceCreateInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDeviceCreateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Device creation flags.
    pub flags: VkFlags,
    /// Number of queue create infos.
    pub queue_create_info_count: u32,
    /// Pointer to [`VkDeviceQueueCreateInfo`] array.
    pub p_queue_create_infos: *const c_void,
    /// Number of enabled layers (deprecated).
    pub enabled_layer_count: u32,
    /// Enabled layer names (deprecated).
    pub pp_enabled_layer_names: *const *const c_char,
    /// Number of enabled device extensions.
    pub enabled_extension_count: u32,
    /// Enabled device extension names.
    pub pp_enabled_extension_names: *const *const c_char,
    /// Optional pointer to `VkPhysicalDeviceFeatures`.
    pub p_enabled_features: *const c_void,
}

/// `VkDeviceQueueInfo2`.
#[repr(C)]
pub struct VkDeviceQueueInfo2 {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Queue flags matching creation.
    pub flags: VkFlags,
    /// Queue family index.
    pub queue_family_index: u32,
    /// Queue index within the family.
    pub queue_index: u32,
}

/// `VkExtensionProperties`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkExtensionProperties {
    /// Null-terminated extension name.
    pub extension_name: [c_char; VK_MAX_EXTENSION_NAME_SIZE],
    /// Extension specification version.
    pub spec_version: u32,
}

/// `VkExtent2D`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkExtent2D {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// `VkExtent3D`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkExtent3D {
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Depth in texels.
    pub depth: u32,
}

/// `VkOffset3D`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkOffset3D {
    /// X offset in texels.
    pub x: i32,
    /// Y offset in texels.
    pub y: i32,
    /// Z offset in texels.
    pub z: i32,
}

/// `VkSwapchainCreateInfoKHR`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainCreateInfoKHR {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Swapchain creation flags.
    pub flags: VkFlags,
    /// Target presentation surface.
    pub surface: VkSurfaceKHR,
    /// Minimum number of presentable images.
    pub min_image_count: u32,
    /// Image pixel format.
    pub image_format: VkFormat,
    /// Image color space.
    pub image_color_space: VkColorSpaceKHR,
    /// Image dimensions.
    pub image_extent: VkExtent2D,
    /// Number of views per image.
    pub image_array_layers: u32,
    /// Image usage flags.
    pub image_usage: VkFlags,
    /// Sharing mode (`EXCLUSIVE` or `CONCURRENT`).
    pub image_sharing_mode: u32,
    /// Number of queue families accessing the images concurrently.
    pub queue_family_index_count: u32,
    /// Concurrent queue family index array.
    pub p_queue_family_indices: *const u32,
    /// Surface pre-transform flags.
    pub pre_transform: VkFlags,
    /// Composite alpha mode flags.
    pub composite_alpha: VkFlags,
    /// Presentation mode.
    pub present_mode: u32,
    /// Whether obscured pixels may be discarded.
    pub clipped: VkBool32,
    /// Optional previous swapchain being replaced.
    pub old_swapchain: VkSwapchainKHR,
}

/// `VkPresentInfoKHR`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPresentInfoKHR {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Number of semaphores to wait on before presenting.
    pub wait_semaphore_count: u32,
    /// Wait semaphore array.
    pub p_wait_semaphores: *const VkSemaphore,
    /// Number of swapchains to present.
    pub swapchain_count: u32,
    /// Swapchain handle array.
    pub p_swapchains: *const VkSwapchainKHR,
    /// Image index array (one per swapchain).
    pub p_image_indices: *const u32,
    /// Optional per-swapchain result output array.
    pub p_results: *mut VkResult,
}

/// `VkSwapchainPresentFenceInfoEXT`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainPresentFenceInfoEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Number of swapchains/fences.
    pub swapchain_count: u32,
    /// Fence handle array.
    pub p_fences: *const VkFence,
}

/// `VkSwapchainPresentModeInfoEXT`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainPresentModeInfoEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Number of swapchains/present modes.
    pub swapchain_count: u32,
    /// Present mode array.
    pub p_present_modes: *const u32,
}

/// `VkPresentIdKHR`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPresentIdKHR {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Number of swapchains/present IDs.
    pub swapchain_count: u32,
    /// Present ID array.
    pub p_present_ids: *const u64,
}

/// `VkReleaseSwapchainImagesInfoEXT`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkReleaseSwapchainImagesInfoEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Swapchain handle.
    pub swapchain: VkSwapchainKHR,
    /// Number of image indices to release.
    pub image_index_count: u32,
    /// Image index array.
    pub p_image_indices: *const u32,
}

/// `VkGetLatencyMarkerInfoNV`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkGetLatencyMarkerInfoNV {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Number of timing entries.
    pub timing_count: u32,
    /// Optional output timings pointer.
    pub p_timings: *mut c_void,
}

/// `VkLatencySleepInfoNV`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkLatencySleepInfoNV {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Timeline semaphore to signal when sleep completes.
    pub signal_semaphore: VkSemaphore,
    /// Value to signal on `signal_semaphore`.
    pub value: u64,
}

/// `VkSemaphoreSignalInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSemaphoreSignalInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Timeline semaphore handle.
    pub semaphore: VkSemaphore,
    /// Value to signal.
    pub value: u64,
}

/// `VkXYColorEXT`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkXYColorEXT {
    /// Chromaticity x coordinate.
    pub x: f32,
    /// Chromaticity y coordinate.
    pub y: f32,
}

/// `VkHdrMetadataEXT`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkHdrMetadataEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Red primary chromaticity.
    pub display_primary_red: VkXYColorEXT,
    /// Green primary chromaticity.
    pub display_primary_green: VkXYColorEXT,
    /// Blue primary chromaticity.
    pub display_primary_blue: VkXYColorEXT,
    /// White point chromaticity.
    pub white_point: VkXYColorEXT,
    /// Maximum display luminance (nits).
    pub max_luminance: f32,
    /// Minimum display luminance (nits).
    pub min_luminance: f32,
    /// Maximum content light level (MaxCLL).
    pub max_content_light_level: f32,
    /// Maximum frame-average light level (MaxFALL).
    pub max_frame_average_light_level: f32,
}

/// `VkSwapchainTimingPropertiesEXT`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainTimingPropertiesEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Display refresh duration (ns).
    pub refresh_duration: u64,
    /// Display refresh interval (ns).
    pub refresh_interval: u64,
}

/// `VkSwapchainTimeDomainPropertiesEXT`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainTimeDomainPropertiesEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Number of time domains.
    pub time_domain_count: u32,
    /// Output time domain array.
    pub p_time_domains: *mut u32,
    /// Output time domain ID array.
    pub p_time_domain_ids: *mut u64,
}

/// `VkPastPresentationTimingInfoEXT`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPastPresentationTimingInfoEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Query flags.
    pub flags: VkFlags,
    /// Swapchain handle.
    pub swapchain: VkSwapchainKHR,
}

/// `VkPastPresentationTimingPropertiesEXT`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPastPresentationTimingPropertiesEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *mut c_void,
    /// Timing properties generation counter.
    pub timing_properties_counter: u64,
    /// Time domains generation counter.
    pub time_domains_counter: u64,
    /// Number of presentation timing entries.
    pub presentation_timing_count: u32,
    /// Output presentation timing entry array.
    pub p_presentation_timings: *mut c_void,
}

/// `VkCalibratedTimestampInfoKHR`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkCalibratedTimestampInfoKHR {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Time domain enum.
    pub time_domain: u32,
}

/// `VkSwapchainCalibratedTimestampInfoEXT`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSwapchainCalibratedTimestampInfoEXT {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Swapchain handle.
    pub swapchain: VkSwapchainKHR,
    /// Present stage bitmask.
    pub present_stage: VkFlags,
    /// Time domain identifier.
    pub time_domain_id: u64,
}

/// `VkAcquireNextImageInfoKHR`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkAcquireNextImageInfoKHR {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Swapchain handle.
    pub swapchain: VkSwapchainKHR,
    /// Timeout in nanoseconds.
    pub timeout: u64,
    /// Optional semaphore to signal.
    pub semaphore: VkSemaphore,
    /// Optional fence to signal.
    pub fence: VkFence,
    /// Device group mask.
    pub device_mask: u32,
}

/// `VkImageFormatListCreateInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkImageFormatListCreateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Number of view formats in `p_view_formats`.
    pub view_format_count: u32,
    /// View format array.
    pub p_view_formats: *const VkFormat,
}

/// `VkMemoryType`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkMemoryType {
    /// Memory property bitmask.
    pub property_flags: VkFlags,
    /// Owning memory heap index.
    pub heap_index: u32,
}

/// `VkMemoryHeap`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkMemoryHeap {
    /// Total heap size in bytes.
    pub size: VkDeviceSize,
    /// Memory heap flags.
    pub flags: VkFlags,
}

/// `VkPhysicalDeviceMemoryProperties`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceMemoryProperties {
    /// Number of valid entries in `memory_types`.
    pub memory_type_count: u32,
    /// Available memory types.
    pub memory_types: [VkMemoryType; VK_MAX_MEMORY_TYPES],
    /// Number of valid entries in `memory_heaps`.
    pub memory_heap_count: u32,
    /// Available memory heaps.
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

/// `VkImageCreateInfo`.
#[repr(C)]
pub struct VkImageCreateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Image creation flags.
    pub flags: VkFlags,
    /// Image dimensionality (`VkImageType`).
    pub image_type: u32,
    /// Image pixel format.
    pub format: VkFormat,
    /// Image extent in texels.
    pub extent: VkExtent3D,
    /// Number of mip levels.
    pub mip_levels: u32,
    /// Number of array layers.
    pub array_layers: u32,
    /// Sample count bit.
    pub samples: VkFlags,
    /// Image tiling mode.
    pub tiling: u32,
    /// Image usage flags.
    pub usage: VkFlags,
    /// Sharing mode.
    pub sharing_mode: u32,
    /// Number of concurrent queue family indices.
    pub queue_family_index_count: u32,
    /// Concurrent queue family index array.
    pub p_queue_family_indices: *const u32,
    /// Initial image layout.
    pub initial_layout: u32,
}

/// `VkMemoryRequirements`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkMemoryRequirements {
    /// Required allocation size in bytes.
    pub size: VkDeviceSize,
    /// Required byte alignment.
    pub alignment: VkDeviceSize,
    /// Bitmask of compatible memory type indices.
    pub memory_type_bits: u32,
}

/// `VkMemoryAllocateInfo`.
#[repr(C)]
pub struct VkMemoryAllocateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Allocation size in bytes.
    pub allocation_size: VkDeviceSize,
    /// Memory type index.
    pub memory_type_index: u32,
}

/// `VkImageSubresource`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkImageSubresource {
    /// Aspect bitmask.
    pub aspect_mask: VkFlags,
    /// Mip level index.
    pub mip_level: u32,
    /// Array layer index.
    pub array_layer: u32,
}

/// `VkSubresourceLayout`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkSubresourceLayout {
    /// Byte offset from the start of the image allocation.
    pub offset: VkDeviceSize,
    /// Size of the subresource in bytes.
    pub size: VkDeviceSize,
    /// Bytes between consecutive rows.
    pub row_pitch: VkDeviceSize,
    /// Bytes between consecutive array layers.
    pub array_pitch: VkDeviceSize,
    /// Bytes between consecutive depth slices.
    pub depth_pitch: VkDeviceSize,
}

/// `VkImageSubresourceRange`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkImageSubresourceRange {
    /// Aspect bitmask.
    pub aspect_mask: VkFlags,
    /// First mip level.
    pub base_mip_level: u32,
    /// Number of mip levels.
    pub level_count: u32,
    /// First array layer.
    pub base_array_layer: u32,
    /// Number of array layers.
    pub layer_count: u32,
}

/// `VkImageSubresourceLayers`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkImageSubresourceLayers {
    /// Aspect bitmask.
    pub aspect_mask: VkFlags,
    /// Mip level index.
    pub mip_level: u32,
    /// First array layer.
    pub base_array_layer: u32,
    /// Number of array layers.
    pub layer_count: u32,
}

/// `VkImageCopy`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkImageCopy {
    /// Source subresource layers.
    pub src_subresource: VkImageSubresourceLayers,
    /// Source offset.
    pub src_offset: VkOffset3D,
    /// Destination subresource layers.
    pub dst_subresource: VkImageSubresourceLayers,
    /// Destination offset.
    pub dst_offset: VkOffset3D,
    /// Region extent.
    pub extent: VkExtent3D,
}

/// `VkImageMemoryBarrier`.
#[repr(C)]
pub struct VkImageMemoryBarrier {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Source access mask.
    pub src_access_mask: VkFlags,
    /// Destination access mask.
    pub dst_access_mask: VkFlags,
    /// Previous image layout.
    pub old_layout: u32,
    /// New image layout.
    pub new_layout: u32,
    /// Source queue family index.
    pub src_queue_family_index: u32,
    /// Destination queue family index.
    pub dst_queue_family_index: u32,
    /// Target image handle.
    pub image: VkImage,
    /// Affected subresource range.
    pub subresource_range: VkImageSubresourceRange,
}

/// `VkCommandPoolCreateInfo`.
#[repr(C)]
pub struct VkCommandPoolCreateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Pool creation flags.
    pub flags: VkFlags,
    /// Queue family index.
    pub queue_family_index: u32,
}

/// `VkCommandBufferAllocateInfo`.
#[repr(C)]
pub struct VkCommandBufferAllocateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Owning command pool handle.
    pub command_pool: VkCommandPool,
    /// Command buffer level (`PRIMARY` or `SECONDARY`).
    pub level: u32,
    /// Number of command buffers to allocate.
    pub command_buffer_count: u32,
}

/// `VkCommandBufferBeginInfo`.
#[repr(C)]
pub struct VkCommandBufferBeginInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Command buffer usage flags.
    pub flags: VkFlags,
    /// Optional secondary command buffer inheritance info.
    pub p_inheritance_info: *const c_void,
}

/// `VkSubmitInfo`.
#[repr(C)]
pub struct VkSubmitInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Number of wait semaphores.
    pub wait_semaphore_count: u32,
    /// Wait semaphore array.
    pub p_wait_semaphores: *const VkSemaphore,
    /// Wait destination stage mask array.
    pub p_wait_dst_stage_mask: *const VkFlags,
    /// Number of command buffers to submit.
    pub command_buffer_count: u32,
    /// Command buffer handle array.
    pub p_command_buffers: *const VkCommandBuffer,
    /// Number of signal semaphores.
    pub signal_semaphore_count: u32,
    /// Signal semaphore array.
    pub p_signal_semaphores: *const VkSemaphore,
}

/// `VkFenceCreateInfo`.
#[repr(C)]
pub struct VkFenceCreateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Fence creation flags.
    pub flags: VkFlags,
}

/// `VkSemaphoreCreateInfo`.
#[repr(C)]
pub struct VkSemaphoreCreateInfo {
    /// Structure type discriminator.
    pub s_type: VkStructureType,
    /// Extension structure chain pointer.
    pub p_next: *const c_void,
    /// Semaphore creation flags.
    pub flags: VkFlags,
}
