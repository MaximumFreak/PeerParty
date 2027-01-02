//! Compact `usize`-handle `#[repr(C)]` Vulkan structs and `extern "system"` PFN aliases
//! shared by the overlay/compositor graphics pipelines (`hook_video` and `gfx`).

use std::ffi::{c_char, c_void};

#[path = "vk_ffi_raw_pipe.rs"]
mod pipe;
#[path = "vk_ffi_raw_types.rs"]
mod types;

pub use pipe::{
    BlendState, DescPoolInfo, DynamicState, FramebufferInfo, ImageDesc, InputAssembly, Multisample,
    PassBegin, PipelineInfo, PipelineLayoutInfo, Raster, RenderPassInfo, SetAllocInfo,
    SetLayoutBinding, SetLayoutInfo, ShaderInfo, StageInfo, Subpass, VertexAttribute,
    VertexBinding, VertexInput, ViewportState, WriteSet,
};
pub use types::{
    AcquireNextImageInfo, AllocInfo, AppInfo, BeginInfo, BufferBarrier, BufferImageCopy,
    BufferInfo, DedicatedAlloc, DeviceInfo, ExternalImage, Flagged, ImageBarrier,
    ImageFormatListInfo, ImageInfo, ImportSemaphoreWin32, ImportWin32Memory, InstanceInfo,
    MappedMemoryRange, MemAlloc, PresentInfo, QueueInfo, QueueInfo2, SamplerInfo,
    SemaphoreTypeInfo, SemaphoreWaitInfo, SubmitInfo, SurfaceInfo, SwapchainInfo,
    TimelineSemaphoreFeatures, TimelineSubmitInfo, ViewInfo, Win32Props,
};

/// Raw opaque function pointer returned by `vkGetInstanceProcAddr` / `vkGetDeviceProcAddr`.
pub type Pfn = usize;

/// Raw `vkGetInstanceProcAddr` / `vkGetDeviceProcAddr` pointer.
pub type PfnGetProcAddr = unsafe extern "system" fn(usize, *const c_char) -> Pfn;
/// Raw destroy function for a 64-bit non-dispatchable handle.
pub type PfnDestroyHandle = unsafe extern "system" fn(usize, u64, usize);
/// Raw `vkDestroyInstance` pointer.
pub type PfnDestroyInstance = unsafe extern "system" fn(usize, usize);
/// Raw `vkDestroyDevice` pointer.
pub type PfnDestroyDevice = unsafe extern "system" fn(usize, usize);
/// Raw `vkDeviceWaitIdle` pointer.
pub type PfnDeviceWaitIdle = unsafe extern "system" fn(usize) -> i32;
/// Raw `vkBindImageMemory` / `vkBindBufferMemory` pointer.
pub type PfnBindMemory = unsafe extern "system" fn(usize, u64, u64, u64) -> i32;
/// Raw `vkGetImageMemoryRequirements` / `vkGetBufferMemoryRequirements` pointer.
pub type PfnGetMemReqs = unsafe extern "system" fn(usize, u64, *mut [u64; 3]);
/// Raw `vkCreateInstance` pointer.
pub type PfnCreateInstance =
    unsafe extern "system" fn(*const InstanceInfo, usize, *mut usize) -> i32;
/// Raw `vkEnumeratePhysicalDevices` pointer.
pub type PfnEnumeratePhysicalDevices =
    unsafe extern "system" fn(usize, *mut u32, *mut usize) -> i32;
/// Raw `vkGetPhysicalDeviceQueueFamilyProperties` pointer.
pub type PfnGetPhysicalDeviceQueueFamilyProperties =
    unsafe extern "system" fn(usize, *mut u32, *mut [u32; 6]);
/// Raw `vkGetPhysicalDeviceMemoryProperties` pointer.
pub type PfnGetPhysicalDeviceMemoryProperties = unsafe extern "system" fn(usize, *mut u8);
/// Raw `vkCreateDevice` pointer.
pub type PfnCreateDevice =
    unsafe extern "system" fn(usize, *const DeviceInfo, usize, *mut usize) -> i32;
/// Raw `vkGetDeviceQueue` pointer.
pub type PfnGetDeviceQueue = unsafe extern "system" fn(usize, u32, u32, *mut usize);
/// Raw `vkGetDeviceQueue2` pointer.
pub type PfnGetDeviceQueue2 = unsafe extern "system" fn(usize, *const QueueInfo2, *mut usize);
/// Raw `vkCreateWin32SurfaceKHR` pointer.
pub type PfnCreateWin32Surface =
    unsafe extern "system" fn(usize, *const SurfaceInfo, usize, *mut u64) -> i32;
/// Raw `vkCreateSwapchainKHR` pointer.
pub type PfnCreateSwapchain =
    unsafe extern "system" fn(usize, *const SwapchainInfo, usize, *mut u64) -> i32;
/// Raw `vkGetSwapchainImagesKHR` pointer.
pub type PfnGetSwapchainImages = unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32;
/// Raw `vkAcquireNextImageKHR` pointer.
pub type PfnAcquireNextImage =
    unsafe extern "system" fn(usize, u64, u64, u64, u64, *mut u32) -> i32;
/// Raw `vkAcquireNextImage2KHR` pointer.
pub type PfnAcquireNextImage2 =
    unsafe extern "system" fn(usize, *const AcquireNextImageInfo, *mut u32) -> i32;
/// Raw `vkQueuePresentKHR` pointer.
pub type PfnQueuePresent = unsafe extern "system" fn(usize, *const PresentInfo) -> i32;
/// Raw `vkQueueSubmit2` pointer.
pub type PfnQueueSubmit2 = unsafe extern "system" fn(usize, u32, usize, u64) -> i32;
/// Raw create function taking a [`Flagged`] info struct (command pool, fence, semaphore).
pub type PfnCreateFlagged =
    unsafe extern "system" fn(usize, *const Flagged, usize, *mut u64) -> i32;
/// Raw create function taking a 3-word info array.
pub type PfnCreateFlaggedWords =
    unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32;
/// Raw `vkAllocateCommandBuffers` pointer.
pub type PfnAllocCmdBuffers = unsafe extern "system" fn(usize, *const AllocInfo, *mut usize) -> i32;
/// Raw `vkBeginCommandBuffer` pointer.
pub type PfnBeginCmdBuffer = unsafe extern "system" fn(usize, *const BeginInfo) -> i32;
/// Raw `vkBeginCommandBuffer` pointer taking a 4-word info array.
pub type PfnBeginCmdBufferWords = unsafe extern "system" fn(usize, *const [usize; 4]) -> i32;
/// Raw `vkEndCommandBuffer` pointer.
pub type PfnEndCmdBuffer = unsafe extern "system" fn(usize) -> i32;
/// Raw `vkResetCommandBuffer` pointer.
pub type PfnResetCmdBuffer = unsafe extern "system" fn(usize, u32) -> i32;
/// Raw `vkCmdPipelineBarrier` pointer.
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
/// Raw `vkCmdCopyImage` pointer.
pub type PfnCmdCopyImage =
    unsafe extern "system" fn(usize, u64, u32, u64, u32, u32, *const super::VkImageCopy);
/// Raw `vkCmdBlitImage` pointer.
pub type PfnCmdBlitImage =
    unsafe extern "system" fn(usize, u64, u32, u64, u32, u32, *const [i32; 20], u32);
/// Raw `vkCmdClearColorImage` pointer.
pub type PfnCmdClearColorImage =
    unsafe extern "system" fn(usize, u64, u32, *const [f32; 4], u32, *const [u32; 5]);
/// Raw `vkCmdCopyBufferToImage` pointer.
pub type PfnCmdCopyBufferToImage =
    unsafe extern "system" fn(usize, u64, u64, u32, u32, *const BufferImageCopy);
/// Raw `vkCmdCopyImageToBuffer` pointer.
pub type PfnCmdCopyImageToBuffer =
    unsafe extern "system" fn(usize, u64, u32, u64, u32, *const BufferImageCopy);
/// Raw `vkQueueSubmit` pointer.
pub type PfnQueueSubmit = unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32;
/// Raw `vkWaitForFences` pointer.
pub type PfnWaitForFences = unsafe extern "system" fn(usize, u32, *const u64, u32, u64) -> i32;
/// Raw `vkResetFences` pointer.
pub type PfnResetFences = unsafe extern "system" fn(usize, u32, *const u64) -> i32;
/// Raw `vkGetFenceStatus` pointer.
pub type PfnGetFenceStatus = unsafe extern "system" fn(usize, u64) -> i32;
/// Raw `vkGetMemoryWin32HandlePropertiesKHR` pointer.
pub type PfnGetMemoryWin32HandleProperties =
    unsafe extern "system" fn(usize, u32, usize, *mut Win32Props) -> i32;
/// Raw `vkImportSemaphoreWin32HandleKHR` pointer.
pub type PfnImportSemaphoreWin32Handle =
    unsafe extern "system" fn(usize, *const ImportSemaphoreWin32) -> i32;
/// Raw `vkWaitSemaphores` pointer.
pub type PfnWaitSemaphores = unsafe extern "system" fn(usize, *const SemaphoreWaitInfo, u64) -> i32;
/// Raw `vkInvalidateMappedMemoryRanges` pointer.
pub type PfnInvalidateMappedMemoryRanges =
    unsafe extern "system" fn(usize, u32, *const MappedMemoryRange) -> i32;
/// Raw `vkCreateImage` pointer.
pub type PfnCreateImage =
    unsafe extern "system" fn(usize, *const ImageInfo, usize, *mut u64) -> i32;
/// Raw `vkCreateBuffer` pointer.
pub type PfnCreateBuffer =
    unsafe extern "system" fn(usize, *const BufferInfo, usize, *mut u64) -> i32;
/// Raw `vkAllocateMemory` pointer.
pub type PfnAllocateMemory =
    unsafe extern "system" fn(usize, *const MemAlloc, usize, *mut u64) -> i32;
/// Raw `vkMapMemory` pointer.
pub type PfnMapMemory = unsafe extern "system" fn(usize, u64, u64, u64, u32, *mut *mut u8) -> i32;
/// Raw `vkCreateImageView` pointer.
pub type PfnCreateImageView =
    unsafe extern "system" fn(usize, *const ViewInfo, usize, *mut u64) -> i32;
/// Raw `vkCreateSampler` pointer.
pub type PfnCreateSampler =
    unsafe extern "system" fn(usize, *const SamplerInfo, usize, *mut u64) -> i32;
/// Raw `vkCreateDescriptorSetLayout` pointer.
pub type PfnCreateSetLayout =
    unsafe extern "system" fn(usize, *const SetLayoutInfo, usize, *mut u64) -> i32;
/// Raw `vkCreateDescriptorPool` pointer.
pub type PfnCreateDescPool =
    unsafe extern "system" fn(usize, *const DescPoolInfo, usize, *mut u64) -> i32;
/// Raw `vkAllocateDescriptorSets` pointer.
pub type PfnAllocDescSets = unsafe extern "system" fn(usize, *const SetAllocInfo, *mut u64) -> i32;
/// Raw `vkFreeDescriptorSets` pointer.
pub type PfnFreeDescSets = unsafe extern "system" fn(usize, u64, u32, *const u64) -> i32;
/// Raw `vkUpdateDescriptorSets` pointer.
pub type PfnUpdateDescSets = unsafe extern "system" fn(usize, u32, *const WriteSet, u32, usize);
/// Raw `vkCreatePipelineLayout` pointer.
pub type PfnCreatePipelineLayout =
    unsafe extern "system" fn(usize, *const PipelineLayoutInfo, usize, *mut u64) -> i32;
/// Raw `vkCreateShaderModule` pointer.
pub type PfnCreateShaderModule =
    unsafe extern "system" fn(usize, *const ShaderInfo, usize, *mut u64) -> i32;
/// Raw `vkCreateRenderPass` pointer.
pub type PfnCreateRenderPass =
    unsafe extern "system" fn(usize, *const RenderPassInfo, usize, *mut u64) -> i32;
/// Raw `vkCreateGraphicsPipelines` pointer.
pub type PfnCreateGraphicsPipelines =
    unsafe extern "system" fn(usize, u64, u32, *const PipelineInfo, usize, *mut u64) -> i32;
/// Raw `vkCreateFramebuffer` pointer.
pub type PfnCreateFramebuffer =
    unsafe extern "system" fn(usize, *const FramebufferInfo, usize, *mut u64) -> i32;
/// Raw `vkCmdBeginRenderPass` pointer.
pub type PfnCmdBeginRenderPass = unsafe extern "system" fn(usize, *const PassBegin, u32);
/// Raw `vkCmdEndRenderPass` pointer.
pub type PfnCmdEndRenderPass = unsafe extern "system" fn(usize);
/// Raw `vkCmdBindPipeline` pointer.
pub type PfnCmdBindPipeline = unsafe extern "system" fn(usize, u32, u64);
/// Raw `vkCmdBindDescriptorSets` pointer.
pub type PfnCmdBindDescSets =
    unsafe extern "system" fn(usize, u32, u64, u32, u32, *const u64, u32, usize);
/// Raw `vkCmdBindVertexBuffers` pointer.
pub type PfnCmdBindVertexBuffers =
    unsafe extern "system" fn(usize, u32, u32, *const u64, *const u64);
/// Raw `vkCmdBindIndexBuffer` pointer.
pub type PfnCmdBindIndexBuffer = unsafe extern "system" fn(usize, u64, u64, u32);
/// Raw `vkCmdPushConstants` pointer.
pub type PfnCmdPushConstants = unsafe extern "system" fn(usize, u64, u32, u32, u32, *const c_void);
/// Raw `vkCmdSetViewport` pointer.
pub type PfnCmdSetViewport = unsafe extern "system" fn(usize, u32, u32, *const [f32; 6]);
/// Raw `vkCmdSetScissor` pointer.
pub type PfnCmdSetScissor = unsafe extern "system" fn(usize, u32, u32, *const [u32; 4]);
/// Raw `vkCmdDraw` pointer.
pub type PfnCmdDraw = unsafe extern "system" fn(usize, u32, u32, u32, u32);
/// Raw `vkCmdDrawIndexed` pointer.
pub type PfnCmdDrawIndexed = unsafe extern "system" fn(usize, u32, u32, u32, i32, u32);
