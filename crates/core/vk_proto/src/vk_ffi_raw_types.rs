//! Core, WSI, resource, barrier, and external-handle `#[repr(C)]` structs for [`super`].

use std::ffi::c_char;

/// `VkApplicationInfo`.
#[repr(C)]
pub struct AppInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Application name C string.
    pub name: *const c_char,
    /// Application version.
    pub version: u32,
    /// Engine name C string.
    pub engine: *const c_char,
    /// Engine version.
    pub engine_version: u32,
    /// Requested Vulkan API version.
    pub api: u32,
}

/// `VkInstanceCreateInfo`.
#[repr(C)]
pub struct InstanceInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// Pointer to [`AppInfo`].
    pub app: *const AppInfo,
    /// Number of enabled validation/instance layers.
    pub layer_count: u32,
    /// Pointer to layer name array (or 0).
    pub layers: usize,
    /// Number of enabled instance extensions.
    pub ext_count: u32,
    /// Pointer to extension name array.
    pub exts: *const *const c_char,
}

/// `VkDeviceQueueCreateInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct QueueInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Queue creation flags.
    pub flags: u32,
    /// Queue family index.
    pub family: u32,
    /// Number of queues to create from this family.
    pub count: u32,
    /// Pointer to per-queue priority array.
    pub priorities: *const f32,
}

/// `VkDeviceCreateInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DeviceInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// Number of [`QueueInfo`] entries.
    pub queue_count: u32,
    /// Pointer to [`QueueInfo`] array.
    pub queues: *const QueueInfo,
    /// Number of legacy enabled layers.
    pub layer_count: u32,
    /// Pointer to legacy layer name array (or 0).
    pub layers: usize,
    /// Number of enabled device extensions.
    pub ext_count: u32,
    /// Pointer to extension name array.
    pub exts: *const *const c_char,
    /// Pointer to enabled `VkPhysicalDeviceFeatures` (or 0).
    pub features: usize,
}

/// `VkWin32SurfaceCreateInfoKHR`.
#[repr(C)]
pub struct SurfaceInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// Win32 `HINSTANCE`.
    pub instance: usize,
    /// Win32 `HWND`.
    pub hwnd: usize,
}

/// `VkDeviceQueueInfo2`.
#[repr(C)]
pub struct QueueInfo2 {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Queue creation flags.
    pub flags: u32,
    /// Queue family index.
    pub family: u32,
    /// Queue index within the family.
    pub index: u32,
}

/// `VkSwapchainCreateInfoKHR`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SwapchainInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Swapchain creation flags.
    pub flags: u32,
    /// Target surface handle.
    pub surface: u64,
    /// Minimum number of swapchain images.
    pub min_images: u32,
    /// Image `VkFormat`.
    pub format: u32,
    /// Image `VkColorSpaceKHR`.
    pub color_space: u32,
    /// Swapchain width in pixels.
    pub width: u32,
    /// Swapchain height in pixels.
    pub height: u32,
    /// Number of image array layers.
    pub layers: u32,
    /// `VkImageUsageFlags`.
    pub usage: u32,
    /// `VkSharingMode`.
    pub sharing: u32,
    /// Number of queue family indices.
    pub family_count: u32,
    /// Pointer to queue family index array (or 0).
    pub families: usize,
    /// Pre-transform flags.
    pub transform: u32,
    /// Composite alpha mode.
    pub alpha: u32,
    /// `VkPresentModeKHR`.
    pub mode: u32,
    /// Non-zero if clipped rendering is allowed.
    pub clipped: u32,
    /// Previous swapchain handle (or 0).
    pub old: u64,
}

/// `VkPresentInfoKHR`.
#[repr(C)]
pub struct PresentInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Number of wait semaphores.
    pub wait_count: u32,
    /// Pointer to wait semaphore handles.
    pub waits: *const u64,
    /// Number of swapchains to present.
    pub swap_count: u32,
    /// Pointer to swapchain handles.
    pub swaps: *const u64,
    /// Pointer to swapchain image indices.
    pub indices: *const u32,
    /// Optional per-swapchain result output array.
    pub results: *mut i32,
}

/// `VkAcquireNextImageInfoKHR`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AcquireNextImageInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Target swapchain handle.
    pub swapchain: u64,
    /// Timeout in nanoseconds.
    pub timeout: u64,
    /// Semaphore to signal (or 0).
    pub semaphore: u64,
    /// Fence to signal (or 0).
    pub fence: u64,
    /// Physical device mask.
    pub device_mask: u32,
}

/// `VkImageFormatListCreateInfo`.
#[repr(C)]
pub struct ImageFormatListInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Number of view formats.
    pub view_format_count: u32,
    /// Pointer to view format array.
    pub view_formats: *const u32,
}

/// `sType`, `pNext`, `flags`, and one more `u32`: command pool (queue family), fence, and
/// semaphore create infos.
#[repr(C)]
pub struct Flagged {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Creation flags.
    pub flags: u32,
    /// Extra word (e.g. queue family index for command pool create info).
    pub extra: u32,
}

/// `VkCommandBufferBeginInfo`.
#[repr(C)]
pub struct BeginInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// `VkCommandBufferUsageFlags`.
    pub flags: u32,
    /// Pointer to inheritance info (or 0).
    pub inheritance: usize,
}

/// `VkBufferImageCopy`.
#[repr(C)]
pub struct BufferImageCopy {
    /// Byte offset in the buffer.
    pub offset: u64,
    /// Row length in texels (0 means tightly packed).
    pub row_length: u32,
    /// Image height in rows (0 means tightly packed).
    pub image_height: u32,
    /// `VkImageAspectFlags`.
    pub aspect: u32,
    /// Mip level index.
    pub mip: u32,
    /// Starting array layer index.
    pub base_layer: u32,
    /// Number of array layers.
    pub layers: u32,
    /// Image offset X coordinate.
    pub x: i32,
    /// Image offset Y coordinate.
    pub y: i32,
    /// Image offset Z coordinate.
    pub z: i32,
    /// Copy extent width.
    pub w: u32,
    /// Copy extent height.
    pub h: u32,
    /// Copy extent depth.
    pub d: u32,
}

impl BufferImageCopy {
    /// Construct a 2D color-aspect copy region at origin `(0, 0, 0)` with extent `(w, h, 1)`.
    pub const fn color_2d(offset: u64, row_length: u32, image_height: u32, w: u32, h: u32) -> Self {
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

/// `VkCommandBufferAllocateInfo`.
#[repr(C)]
pub struct AllocInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Source command pool handle.
    pub pool: u64,
    /// `VkCommandBufferLevel`.
    pub level: u32,
    /// Number of command buffers to allocate.
    pub count: u32,
}

/// `VkImageMemoryBarrier`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ImageBarrier {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Source access mask.
    pub src_access: u32,
    /// Destination access mask.
    pub dst_access: u32,
    /// Old `VkImageLayout`.
    pub old_layout: u32,
    /// New `VkImageLayout`.
    pub new_layout: u32,
    /// Source queue family index.
    pub src_family: u32,
    /// Destination queue family index.
    pub dst_family: u32,
    /// Target image handle.
    pub image: u64,
    /// `VkImageAspectFlags`.
    pub aspect: u32,
    /// First mip level affected.
    pub base_mip: u32,
    /// Number of mip levels affected.
    pub mips: u32,
    /// First array layer affected.
    pub base_layer: u32,
    /// Number of array layers affected.
    pub layers: u32,
}

/// `VkSubmitInfo`.
#[repr(C)]
pub struct SubmitInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Number of wait semaphores.
    pub wait_count: u32,
    /// Pointer to wait semaphore handles.
    pub waits: *const u64,
    /// Pointer to wait pipeline stage flags.
    pub stages: *const u32,
    /// Number of command buffers to submit.
    pub cmd_count: u32,
    /// Pointer to command buffer handles.
    pub cmds: *const usize,
    /// Number of signal semaphores.
    pub signal_count: u32,
    /// Pointer to signal semaphore handles.
    pub signals: *const u64,
}

/// `VkBufferCreateInfo`.
#[repr(C)]
pub struct BufferInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Buffer creation flags.
    pub flags: u32,
    /// Buffer size in bytes.
    pub size: u64,
    /// `VkBufferUsageFlags`.
    pub usage: u32,
    /// `VkSharingMode`.
    pub sharing: u32,
    /// Number of queue family indices.
    pub family_count: u32,
    /// Pointer to queue family index array (or 0).
    pub families: usize,
}

/// `VkMemoryAllocateInfo`.
#[repr(C)]
pub struct MemAlloc {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Allocation size in bytes.
    pub size: u64,
    /// Memory type index.
    pub type_index: u32,
}

/// `VkImageCreateInfo`.
#[repr(C)]
pub struct ImageInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Image creation flags.
    pub flags: u32,
    /// `VkImageType`.
    pub image_type: u32,
    /// `VkFormat`.
    pub format: u32,
    /// Image extent `(width, height, depth)`.
    pub extent: [u32; 3],
    /// Number of mip levels.
    pub mips: u32,
    /// Number of array layers.
    pub layers: u32,
    /// `VkSampleCountFlagBits`.
    pub samples: u32,
    /// `VkImageTiling`.
    pub tiling: u32,
    /// `VkImageUsageFlags`.
    pub usage: u32,
    /// `VkSharingMode`.
    pub sharing: u32,
    /// Number of queue family indices.
    pub family_count: u32,
    /// Pointer to queue family index array (or 0).
    pub families: usize,
    /// Initial `VkImageLayout`.
    pub initial_layout: u32,
}

/// `VkImageViewCreateInfo`.
#[repr(C)]
pub struct ViewInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Image view creation flags.
    pub flags: u32,
    /// Source image handle.
    pub image: u64,
    /// `VkImageViewType`.
    pub view_type: u32,
    /// View `VkFormat`.
    pub format: u32,
    /// Component swizzle mapping `(r, g, b, a)`.
    pub components: [u32; 4],
    /// Subresource range: aspect, base mip, mip count, base layer, layer count.
    pub range: [u32; 5],
}

/// `VkSamplerCreateInfo`.
#[repr(C)]
pub struct SamplerInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Sampler creation flags.
    pub flags: u32,
    /// Magnification filter.
    pub mag: u32,
    /// Minification filter.
    pub min: u32,
    /// Mipmap filter mode.
    pub mipmap: u32,
    /// Address modes `(u, v, w)`.
    pub address: [u32; 3],
    /// Mipmap LOD bias.
    pub lod_bias: f32,
    /// Non-zero to enable anisotropic filtering.
    pub anisotropy: u32,
    /// Maximum anisotropy clamp.
    pub max_anisotropy: f32,
    /// Non-zero to enable depth comparison.
    pub compare: u32,
    /// Comparison operator.
    pub compare_op: u32,
    /// Minimum LOD clamp.
    pub min_lod: f32,
    /// Maximum LOD clamp.
    pub max_lod: f32,
    /// Border color preset.
    pub border: u32,
    /// Non-zero to use unnormalized coordinates.
    pub unnormalized: u32,
}

/// `VkPhysicalDeviceTimelineSemaphoreFeatures` (`sType = 1000207000`).
#[repr(C)]
pub struct TimelineSemaphoreFeatures {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Non-zero if timeline semaphores are supported/enabled.
    pub timeline_semaphore: u32,
}

/// `VkSemaphoreWaitInfo` (`sType = 1000207004`).
#[repr(C)]
pub struct SemaphoreWaitInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Wait flags.
    pub flags: u32,
    /// Number of semaphores to wait on.
    pub semaphore_count: u32,
    /// Pointer to semaphore handles.
    pub semaphores: *const u64,
    /// Pointer to target timeline values.
    pub values: *const u64,
}

/// `VkSemaphoreTypeCreateInfo` (`sType = 1000207002`).
#[repr(C)]
pub struct SemaphoreTypeInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// `VkSemaphoreType` (0 = binary, 1 = timeline).
    pub semaphore_type: u32,
    /// Initial counter value for timeline semaphores.
    pub initial_value: u64,
}

/// `VkImportSemaphoreWin32HandleInfoKHR` (`sType = 1000078000`).
#[repr(C)]
pub struct ImportSemaphoreWin32 {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Target semaphore handle.
    pub semaphore: u64,
    /// Import flags.
    pub flags: u32,
    /// External handle type bit.
    pub handle_type: u32,
    /// Win32 OS handle value.
    pub handle: usize,
    /// Optional wide-string handle name pointer (or 0).
    pub name: usize,
}

/// `VkTimelineSemaphoreSubmitInfo` (`sType = 1000207003`).
#[repr(C)]
pub struct TimelineSubmitInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Number of wait semaphore values.
    pub wait_count: u32,
    /// Pointer to wait semaphore values.
    pub wait_values: *const u64,
    /// Number of signal semaphore values.
    pub signal_count: u32,
    /// Pointer to signal semaphore values.
    pub signal_values: *const u64,
}

/// `VkBufferMemoryBarrier` (`sType = 44`).
#[repr(C)]
pub struct BufferBarrier {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Source access mask.
    pub src_access: u32,
    /// Destination access mask.
    pub dst_access: u32,
    /// Source queue family index.
    pub src_family: u32,
    /// Destination queue family index.
    pub dst_family: u32,
    /// Target buffer handle.
    pub buffer: u64,
    /// Byte offset into the buffer.
    pub offset: u64,
    /// Size of the guarded region in bytes.
    pub size: u64,
}

/// `VkMappedMemoryRange` (`sType = 6`).
#[repr(C)]
pub struct MappedMemoryRange {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Mapped device memory handle.
    pub memory: u64,
    /// Byte offset into the allocation.
    pub offset: u64,
    /// Size of the range in bytes.
    pub size: u64,
}

/// `VkMemoryWin32HandlePropertiesKHR` (`sType = 1000073001`).
#[repr(C)]
pub struct Win32Props {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Bitmask of compatible memory types.
    pub bits: u32,
}

/// `VkExternalMemoryImageCreateInfo` (`sType = 1000072001`).
#[repr(C)]
pub struct ExternalImage {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Bitmask of external memory handle types.
    pub handle_types: u32,
}

/// `VkImportMemoryWin32HandleInfoKHR` (`sType = 1000073000`).
#[repr(C)]
pub struct ImportWin32Memory {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// External handle type bit.
    pub handle_type: u32,
    /// Win32 OS handle value.
    pub handle: usize,
    /// Optional wide-string handle name pointer (or 0).
    pub name: usize,
}

/// `VkMemoryDedicatedAllocateInfo` (`sType = 1000127001`).
#[repr(C)]
pub struct DedicatedAlloc {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Dedicated image handle (or 0).
    pub image: u64,
    /// Dedicated buffer handle (or 0).
    pub buffer: u64,
}
