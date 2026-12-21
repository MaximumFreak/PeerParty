use super::*;

// --- Shared Vulkan proc-address loaders and common device dispatch tables ----------------

/// Converts a raw function pointer into a Vulkan `PFN_vkVoidFunction`.
///
/// # Safety
/// `ptr` must be a valid non-null `extern "C"` function pointer with the signature
/// expected by the caller of `vkGetInstanceProcAddr` / `vkGetDeviceProcAddr`.
#[inline]
pub unsafe fn as_void_fn(ptr: *const ()) -> PfnVkVoidFunction {
    // SAFETY: Caller guarantees `ptr` is a valid non-null `extern "C"` Vulkan function pointer.
    Some(unsafe { std::mem::transmute::<*const (), unsafe extern "C" fn()>(ptr) })
}

/// Converts a non-zero raw `vkGet*ProcAddr` address into a typed function pointer `T`.
///
/// # Safety
/// When `pfn != 0`, `pfn` must be a valid function pointer with exact ABI type `T`
/// (`size_of::<T>() == size_of::<raw::Pfn>()`).
#[inline]
pub unsafe fn load_raw_proc_ptr<T: Copy>(pfn: raw::Pfn) -> Option<T> {
    debug_assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<raw::Pfn>());
    if pfn == 0 {
        None
    } else {
        // SAFETY: Caller guarantees non-zero `pfn` has exact ABI type `T`.
        Some(unsafe { std::mem::transmute_copy(&pfn) })
    }
}

/// Looks up `name` via `get` and converts a non-zero result into function pointer `T`.
///
/// # Safety
/// The non-zero pointer returned by `get(name)` must have exact ABI type `T`.
#[inline]
pub unsafe fn load_raw_proc<T: Copy>(get: impl Fn(&CStr) -> raw::Pfn, name: &CStr) -> Option<T> {
    // SAFETY: Caller guarantees `get(name)` returns 0 or a function pointer matching ABI type `T`.
    unsafe { load_raw_proc_ptr(get(name)) }
}

/// Resolves an instance-level Vulkan entry point via `gipa` and transmutes it to `T`.
///
/// # Safety
/// `gipa` and `instance` must be valid for `vkGetInstanceProcAddr`, and the returned
/// function pointer for `name` must match ABI type `T`.
#[inline]
pub unsafe fn load_instance_proc<T: Copy>(
    gipa: PfnVkGetInstanceProcAddr,
    instance: VkInstance,
    name: &CStr,
) -> Option<T> {
    // SAFETY: Caller guarantees `gipa` and `instance` are valid for `vkGetInstanceProcAddr`.
    let f = unsafe { gipa(instance, name.as_ptr()) }?;
    // SAFETY: Caller guarantees the resolved Vulkan function pointer matches ABI type `T`.
    Some(unsafe { std::mem::transmute_copy(&f) })
}

/// Resolves a device-level Vulkan entry point via `gdpa` and transmutes it to `T`.
///
/// # Safety
/// `gdpa` and `device` must be valid for `vkGetDeviceProcAddr`, and the returned
/// function pointer for `name` must match ABI type `T`.
#[inline]
pub unsafe fn load_device_proc<T: Copy>(
    gdpa: PfnVkGetDeviceProcAddr,
    device: VkDevice,
    name: &CStr,
) -> Option<T> {
    // SAFETY: Caller guarantees `gdpa` and `device` are valid for `vkGetDeviceProcAddr`.
    let f = unsafe { gdpa(device, name.as_ptr()) }?;
    // SAFETY: Caller guarantees the resolved Vulkan function pointer matches ABI type `T`.
    Some(unsafe { std::mem::transmute_copy(&f) })
}

/// Core device-level Vulkan functions (`extern "system"`, compact `usize`/`u64` handles)
/// shared between `hook_video` (overlay + capture) and `gfx` (compositor blitter).
#[derive(Clone, Copy)]
pub struct RawDeviceCoreFns {
    pub create_pool: raw::PfnCreateFlagged,
    pub destroy_pool: raw::PfnDestroyHandle,
    pub alloc_cmd: raw::PfnAllocCmdBuffers,
    pub begin: raw::PfnBeginCmdBuffer,
    pub end: raw::PfnEndCmdBuffer,
    pub reset_cmd: raw::PfnResetCmdBuffer,
    pub barrier: raw::PfnCmdPipelineBarrier,
    pub copy_to_image: raw::PfnCmdCopyBufferToImage,
    pub submit: raw::PfnQueueSubmit,
    pub create_fence: raw::PfnCreateFlagged,
    pub destroy_fence: raw::PfnDestroyHandle,
    pub wait_fences: raw::PfnWaitForFences,
    pub reset_fences: raw::PfnResetFences,
    pub create_semaphore: raw::PfnCreateFlagged,
    pub destroy_semaphore: raw::PfnDestroyHandle,
    pub create_image: raw::PfnCreateImage,
    pub destroy_image: raw::PfnDestroyHandle,
    pub image_reqs: raw::PfnGetMemReqs,
    pub bind_image: raw::PfnBindMemory,
    pub create_buffer: raw::PfnCreateBuffer,
    pub destroy_buffer: raw::PfnDestroyHandle,
    pub buffer_reqs: raw::PfnGetMemReqs,
    pub bind_buffer: raw::PfnBindMemory,
    pub alloc_mem: raw::PfnAllocateMemory,
    pub free_mem: raw::PfnDestroyHandle,
    pub map: raw::PfnMapMemory,
    pub device_wait_idle: raw::PfnDeviceWaitIdle,
}

impl RawDeviceCoreFns {
    /// Loads all core device functions using `get` (typically `vkGetDeviceProcAddr`).
    /// Returns `None` if any required entry point resolves to `0`.
    ///
    /// # Safety
    /// Every non-zero pointer returned by `get` must match the corresponding Vulkan
    /// device function signature.
    pub unsafe fn load(get: impl Fn(&CStr) -> raw::Pfn) -> Option<Self> {
        // SAFETY: Caller guarantees `get` / `gdpa` returns valid pointers matching the Vulkan device dispatch ABI.
        unsafe {
            Some(Self {
                create_pool: load_raw_proc(&get, c"vkCreateCommandPool")?,
                destroy_pool: load_raw_proc(&get, c"vkDestroyCommandPool")?,
                alloc_cmd: load_raw_proc(&get, c"vkAllocateCommandBuffers")?,
                begin: load_raw_proc(&get, c"vkBeginCommandBuffer")?,
                end: load_raw_proc(&get, c"vkEndCommandBuffer")?,
                reset_cmd: load_raw_proc(&get, c"vkResetCommandBuffer")?,
                barrier: load_raw_proc(&get, c"vkCmdPipelineBarrier")?,
                copy_to_image: load_raw_proc(&get, c"vkCmdCopyBufferToImage")?,
                submit: load_raw_proc(&get, c"vkQueueSubmit")?,
                create_fence: load_raw_proc(&get, c"vkCreateFence")?,
                destroy_fence: load_raw_proc(&get, c"vkDestroyFence")?,
                wait_fences: load_raw_proc(&get, c"vkWaitForFences")?,
                reset_fences: load_raw_proc(&get, c"vkResetFences")?,
                create_semaphore: load_raw_proc(&get, c"vkCreateSemaphore")?,
                destroy_semaphore: load_raw_proc(&get, c"vkDestroySemaphore")?,
                create_image: load_raw_proc(&get, c"vkCreateImage")?,
                destroy_image: load_raw_proc(&get, c"vkDestroyImage")?,
                image_reqs: load_raw_proc(&get, c"vkGetImageMemoryRequirements")?,
                bind_image: load_raw_proc(&get, c"vkBindImageMemory")?,
                create_buffer: load_raw_proc(&get, c"vkCreateBuffer")?,
                destroy_buffer: load_raw_proc(&get, c"vkDestroyBuffer")?,
                buffer_reqs: load_raw_proc(&get, c"vkGetBufferMemoryRequirements")?,
                bind_buffer: load_raw_proc(&get, c"vkBindBufferMemory")?,
                alloc_mem: load_raw_proc(&get, c"vkAllocateMemory")?,
                free_mem: load_raw_proc(&get, c"vkFreeMemory")?,
                map: load_raw_proc(&get, c"vkMapMemory")?,
                device_wait_idle: load_raw_proc(&get, c"vkDeviceWaitIdle")?,
            })
        }
    }
}

/// Graphics pipeline device functions (`extern "system"`, compact `usize`/`u64` handles)
/// shared between `hook_video` (in-game overlay) and `gfx` (GPU shader compositor).
#[derive(Clone, Copy)]
pub struct RawGfxPipelineFns {
    pub create_view: raw::PfnCreateImageView,
    pub destroy_view: raw::PfnDestroyHandle,
    pub create_sampler: raw::PfnCreateSampler,
    pub destroy_sampler: raw::PfnDestroyHandle,
    pub create_set_layout: raw::PfnCreateSetLayout,
    pub destroy_set_layout: raw::PfnDestroyHandle,
    pub create_desc_pool: raw::PfnCreateDescPool,
    pub destroy_desc_pool: raw::PfnDestroyHandle,
    pub alloc_sets: raw::PfnAllocDescSets,
    pub update_sets: raw::PfnUpdateDescSets,
    pub create_pipeline_layout: raw::PfnCreatePipelineLayout,
    pub destroy_pipeline_layout: raw::PfnDestroyHandle,
    pub create_shader: raw::PfnCreateShaderModule,
    pub destroy_shader: raw::PfnDestroyHandle,
    pub create_render_pass: raw::PfnCreateRenderPass,
    pub destroy_render_pass: raw::PfnDestroyHandle,
    pub create_pipelines: raw::PfnCreateGraphicsPipelines,
    pub destroy_pipeline: raw::PfnDestroyHandle,
    pub create_framebuffer: raw::PfnCreateFramebuffer,
    pub destroy_framebuffer: raw::PfnDestroyHandle,
    pub begin_pass: raw::PfnCmdBeginRenderPass,
    pub end_pass: raw::PfnCmdEndRenderPass,
    pub bind_pipeline: raw::PfnCmdBindPipeline,
    pub bind_sets: raw::PfnCmdBindDescSets,
    pub bind_vertex_buffers: raw::PfnCmdBindVertexBuffers,
    pub push_raw: raw::PfnCmdPushConstants,
    pub set_viewport: raw::PfnCmdSetViewport,
    pub set_scissor: raw::PfnCmdSetScissor,
    pub draw: raw::PfnCmdDraw,
}

impl RawGfxPipelineFns {
    /// Loads all graphics pipeline device functions using `get`.
    /// Returns `None` if any required entry point resolves to `0`.
    ///
    /// # Safety
    /// Every non-zero pointer returned by `get` must match the corresponding Vulkan
    /// device function signature.
    pub unsafe fn load(get: impl Fn(&CStr) -> raw::Pfn) -> Option<Self> {
        // SAFETY: Caller guarantees `get` / `gdpa` returns valid pointers matching the Vulkan device dispatch ABI.
        unsafe {
            Some(Self {
                create_view: load_raw_proc(&get, c"vkCreateImageView")?,
                destroy_view: load_raw_proc(&get, c"vkDestroyImageView")?,
                create_sampler: load_raw_proc(&get, c"vkCreateSampler")?,
                destroy_sampler: load_raw_proc(&get, c"vkDestroySampler")?,
                create_set_layout: load_raw_proc(&get, c"vkCreateDescriptorSetLayout")?,
                destroy_set_layout: load_raw_proc(&get, c"vkDestroyDescriptorSetLayout")?,
                create_desc_pool: load_raw_proc(&get, c"vkCreateDescriptorPool")?,
                destroy_desc_pool: load_raw_proc(&get, c"vkDestroyDescriptorPool")?,
                alloc_sets: load_raw_proc(&get, c"vkAllocateDescriptorSets")?,
                update_sets: load_raw_proc(&get, c"vkUpdateDescriptorSets")?,
                create_pipeline_layout: load_raw_proc(&get, c"vkCreatePipelineLayout")?,
                destroy_pipeline_layout: load_raw_proc(&get, c"vkDestroyPipelineLayout")?,
                create_shader: load_raw_proc(&get, c"vkCreateShaderModule")?,
                destroy_shader: load_raw_proc(&get, c"vkDestroyShaderModule")?,
                create_render_pass: load_raw_proc(&get, c"vkCreateRenderPass")?,
                destroy_render_pass: load_raw_proc(&get, c"vkDestroyRenderPass")?,
                create_pipelines: load_raw_proc(&get, c"vkCreateGraphicsPipelines")?,
                destroy_pipeline: load_raw_proc(&get, c"vkDestroyPipeline")?,
                create_framebuffer: load_raw_proc(&get, c"vkCreateFramebuffer")?,
                destroy_framebuffer: load_raw_proc(&get, c"vkDestroyFramebuffer")?,
                begin_pass: load_raw_proc(&get, c"vkCmdBeginRenderPass")?,
                end_pass: load_raw_proc(&get, c"vkCmdEndRenderPass")?,
                bind_pipeline: load_raw_proc(&get, c"vkCmdBindPipeline")?,
                bind_sets: load_raw_proc(&get, c"vkCmdBindDescriptorSets")?,
                bind_vertex_buffers: load_raw_proc(&get, c"vkCmdBindVertexBuffers")?,
                push_raw: load_raw_proc(&get, c"vkCmdPushConstants")?,
                set_viewport: load_raw_proc(&get, c"vkCmdSetViewport")?,
                set_scissor: load_raw_proc(&get, c"vkCmdSetScissor")?,
                draw: load_raw_proc(&get, c"vkCmdDraw")?,
            })
        }
    }
}

/// Canonical `extern "C"` device-level Vulkan functions used by `vk_layer` for DMA-BUF
/// capture and zero-copy virtual swapchains.
#[derive(Clone, Copy)]
pub struct VkCaptureDeviceFns {
    pub create_image: PfnVkCreateImage,
    pub destroy_image: PfnVkDestroyImage,
    pub get_image_memory_requirements: PfnVkGetImageMemoryRequirements,
    pub get_image_subresource_layout: PfnVkGetImageSubresourceLayout,
    pub get_image_drm_format_modifier_properties:
        Option<PfnVkGetImageDrmFormatModifierPropertiesEXT>,
    pub allocate_memory: PfnVkAllocateMemory,
    pub free_memory: PfnVkFreeMemory,
    pub bind_image_memory: PfnVkBindImageMemory,
    pub get_memory_fd: PfnVkGetMemoryFdKHR,
    pub create_command_pool: PfnVkCreateCommandPool,
    pub destroy_command_pool: PfnVkDestroyCommandPool,
    pub allocate_command_buffers: PfnVkAllocateCommandBuffers,
    pub reset_command_buffer: PfnVkResetCommandBuffer,
    pub begin_command_buffer: PfnVkBeginCommandBuffer,
    pub end_command_buffer: PfnVkEndCommandBuffer,
    pub cmd_pipeline_barrier: PfnVkCmdPipelineBarrier,
    pub cmd_copy_image: PfnVkCmdCopyImage,
    pub queue_submit: PfnVkQueueSubmit,
    pub create_fence: PfnVkCreateFence,
    pub destroy_fence: PfnVkDestroyFence,
    pub reset_fences: PfnVkResetFences,
    pub get_fence_status: PfnVkGetFenceStatus,
    pub get_fence_fd: Option<PfnVkGetFenceFdKHR>,
    pub create_semaphore: PfnVkCreateSemaphore,
    pub destroy_semaphore: PfnVkDestroySemaphore,
    pub device_wait_idle: PfnVkDeviceWaitIdle,
}

impl VkCaptureDeviceFns {
    /// Loads all required (and optional extension) capture device functions via `gdpa`.
    /// Returns `None` if any required entry point is missing.
    ///
    /// # Safety
    /// `gdpa` and `device` must be valid for `vkGetDeviceProcAddr`.
    pub unsafe fn load(gdpa: PfnVkGetDeviceProcAddr, device: VkDevice) -> Option<Self> {
        // SAFETY: Caller guarantees `get` / `gdpa` returns valid pointers matching the Vulkan device dispatch ABI.
        unsafe {
            Some(Self {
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
}
