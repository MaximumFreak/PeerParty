//! Raw Vulkan FFI structs, device function loader, and format/layout constants.
//!
//! Shared Vulkan constants, compact `usize`-handle `#[repr(C)]` structs, and
//! `extern "system"` PFN aliases live in `peerparty_vk_proto::vk_ffi` and are
//! re-exported here.

use super::*;

pub(super) use peerparty_vk_proto::vk_ffi::raw::{
    AcquireNextImageInfo, AllocInfo, BeginInfo, BlendState, BufferImageCopy, BufferInfo,
    DescPoolInfo, DynamicState, Flagged, FramebufferInfo, ImageBarrier, ImageDesc,
    ImageFormatListInfo, ImageInfo, InputAssembly, MemAlloc, Multisample, PassBegin,
    PfnAllocCmdBuffers, PfnAllocDescSets, PfnAllocateMemory, PfnBindMemory, PfnCmdBeginRenderPass,
    PfnCmdBindDescSets, PfnCmdBindPipeline, PfnCmdBindVertexBuffers, PfnCmdCopyBufferToImage,
    PfnCmdDraw, PfnCmdEndRenderPass, PfnCmdPipelineBarrier, PfnCmdSetScissor, PfnCmdSetViewport,
    PfnCreateBuffer, PfnCreateDescPool, PfnCreateFramebuffer, PfnCreateGraphicsPipelines,
    PfnCreateImage, PfnCreateImageView, PfnCreatePipelineLayout, PfnCreateRenderPass,
    PfnCreateSampler, PfnCreateSetLayout, PfnCreateShaderModule, PfnDestroyHandle,
    PfnDeviceWaitIdle, PfnEndCmdBuffer, PfnGetMemReqs, PfnMapMemory, PfnQueueSubmit,
    PfnResetCmdBuffer, PfnResetFences, PfnUpdateDescSets, PfnWaitForFences, PipelineInfo,
    PipelineLayoutInfo, PresentInfo, QueueInfo2, Raster, RenderPassInfo, SamplerInfo, SetAllocInfo,
    SetLayoutBinding, SetLayoutInfo, ShaderInfo, StageInfo, SubmitInfo, Subpass as SubpassInfo,
    SurfaceInfo, SwapchainInfo, VertexInput, ViewInfo, ViewportState, WriteSet,
};
#[cfg(test)]
pub(super) use peerparty_vk_proto::vk_ffi::{
    VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_TRANSFER_WRITE_BIT,
    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_INCOMPLETE, VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT,
    VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
    VK_PIPELINE_STAGE_TRANSFER_BIT, VK_SUBOPTIMAL_KHR, VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR,
};
pub(super) use peerparty_vk_proto::vk_ffi::{
    VK_ERROR_INITIALIZATION_FAILED, VK_ERROR_OUT_OF_DATE_KHR, VK_FORMAT_B8G8R8A8_SRGB as BGRA_SRGB,
    VK_FORMAT_B8G8R8A8_UNORM as BGRA_UNORM, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR as PRESENT_SRC,
    VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL as SHADER_READ,
    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL as TRANSFER_DST, VK_IMAGE_USAGE_STORAGE_BIT, VK_NOT_READY,
    VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, VK_SUCCESS, VK_TIMEOUT,
};

/// The device functions drawing uses.
pub(super) struct Funcs {
    pub(super) get_images: unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32,
    pub(super) create_pool:
        unsafe extern "system" fn(usize, *const Flagged, usize, *mut u64) -> i32,
    pub(super) alloc_cmd: PfnAllocCmdBuffers,
    pub(super) begin: unsafe extern "system" fn(usize, *const BeginInfo) -> i32,
    pub(super) end: PfnEndCmdBuffer,
    pub(super) reset_cmd: PfnResetCmdBuffer,
    pub(super) barrier: PfnCmdPipelineBarrier,
    pub(super) copy: PfnCmdCopyBufferToImage,
    pub(super) submit: PfnQueueSubmit,
    pub(super) create_semaphore:
        unsafe extern "system" fn(usize, *const Flagged, usize, *mut u64) -> i32,
    pub(super) create_fence:
        unsafe extern "system" fn(usize, *const Flagged, usize, *mut u64) -> i32,
    pub(super) wait_fences: PfnWaitForFences,
    pub(super) reset_fences: PfnResetFences,
    pub(super) create_buffer: PfnCreateBuffer,
    pub(super) destroy_buffer: PfnDestroyHandle,
    pub(super) buffer_reqs: PfnGetMemReqs,
    pub(super) alloc_mem: PfnAllocateMemory,
    pub(super) free_mem: PfnDestroyHandle,
    pub(super) bind: PfnBindMemory,
    pub(super) map: PfnMapMemory,
    pub(super) mem_props: unsafe extern "system" fn(usize, *mut u8),
    pub(super) create_image: PfnCreateImage,
    pub(super) destroy_image: PfnDestroyHandle,
    pub(super) image_reqs: PfnGetMemReqs,
    pub(super) bind_image: PfnBindMemory,
    pub(super) create_view: PfnCreateImageView,
    pub(super) destroy_view: PfnDestroyHandle,
    pub(super) create_sampler: PfnCreateSampler,
    pub(super) create_set_layout: PfnCreateSetLayout,
    pub(super) create_desc_pool: PfnCreateDescPool,
    pub(super) alloc_sets: PfnAllocDescSets,
    pub(super) update_sets: PfnUpdateDescSets,
    pub(super) create_pipeline_layout: PfnCreatePipelineLayout,
    pub(super) create_shader: PfnCreateShaderModule,
    pub(super) create_pipelines: PfnCreateGraphicsPipelines,
    pub(super) create_render_pass: PfnCreateRenderPass,
    pub(super) create_framebuffer: PfnCreateFramebuffer,
    pub(super) destroy_framebuffer: PfnDestroyHandle,
    pub(super) begin_pass: PfnCmdBeginRenderPass,
    pub(super) end_pass: PfnCmdEndRenderPass,
    pub(super) bind_pipeline: PfnCmdBindPipeline,
    pub(super) bind_sets: PfnCmdBindDescSets,
    pub(super) bind_vertex: PfnCmdBindVertexBuffers,
    pub(super) push: unsafe extern "system" fn(usize, u64, u32, u32, u32, *const f32),
    pub(super) set_viewport: PfnCmdSetViewport,
    pub(super) set_scissor: PfnCmdSetScissor,
    pub(super) draw: PfnCmdDraw,
    pub(super) device_wait_idle: PfnDeviceWaitIdle,
    pub(super) destroy_pool: PfnDestroyHandle,
    pub(super) destroy_fence: PfnDestroyHandle,
    pub(super) destroy_semaphore: PfnDestroyHandle,
    pub(super) destroy_sampler: PfnDestroyHandle,
    pub(super) destroy_set_layout: PfnDestroyHandle,
    pub(super) destroy_desc_pool: PfnDestroyHandle,
    pub(super) destroy_pipeline_layout: PfnDestroyHandle,
    pub(super) destroy_shader: PfnDestroyHandle,
    pub(super) destroy_pipeline: PfnDestroyHandle,
    pub(super) destroy_render_pass: PfnDestroyHandle,
}

pub(super) fn funcs(dev: usize) -> Option<Funcs> {
    let gdpa = HOOKS.detours.get_device_proc.get()?;
    funcs_with(|n| unsafe { gdpa.call(dev, n.as_ptr()) }, module())
}

pub(super) fn funcs_with(
    get: impl Fn(&CStr) -> Pfn,
    m: windows_sys::Win32::Foundation::HMODULE,
) -> Option<Funcs> {
    macro_rules! f {
        ($n:literal) => {{
            let p = get($n);
            if p == 0 {
                return None;
            }
            unsafe { std::mem::transmute(p) }
        }};
    }
    Some(Funcs {
        get_images: f!(c"vkGetSwapchainImagesKHR"),
        create_pool: f!(c"vkCreateCommandPool"),
        alloc_cmd: f!(c"vkAllocateCommandBuffers"),
        begin: f!(c"vkBeginCommandBuffer"),
        end: f!(c"vkEndCommandBuffer"),
        reset_cmd: f!(c"vkResetCommandBuffer"),
        barrier: f!(c"vkCmdPipelineBarrier"),
        copy: f!(c"vkCmdCopyBufferToImage"),
        submit: f!(c"vkQueueSubmit"),
        create_semaphore: f!(c"vkCreateSemaphore"),
        create_fence: f!(c"vkCreateFence"),
        wait_fences: f!(c"vkWaitForFences"),
        reset_fences: f!(c"vkResetFences"),
        create_buffer: f!(c"vkCreateBuffer"),
        destroy_buffer: f!(c"vkDestroyBuffer"),
        buffer_reqs: f!(c"vkGetBufferMemoryRequirements"),
        alloc_mem: f!(c"vkAllocateMemory"),
        free_mem: f!(c"vkFreeMemory"),
        bind: f!(c"vkBindBufferMemory"),
        map: f!(c"vkMapMemory"),
        mem_props: unsafe {
            std::mem::transmute(com::proc(m, c"vkGetPhysicalDeviceMemoryProperties")?)
        },
        create_image: f!(c"vkCreateImage"),
        destroy_image: f!(c"vkDestroyImage"),
        image_reqs: f!(c"vkGetImageMemoryRequirements"),
        bind_image: f!(c"vkBindImageMemory"),
        create_view: f!(c"vkCreateImageView"),
        destroy_view: f!(c"vkDestroyImageView"),
        create_sampler: f!(c"vkCreateSampler"),
        create_set_layout: f!(c"vkCreateDescriptorSetLayout"),
        create_desc_pool: f!(c"vkCreateDescriptorPool"),
        alloc_sets: f!(c"vkAllocateDescriptorSets"),
        update_sets: f!(c"vkUpdateDescriptorSets"),
        create_pipeline_layout: f!(c"vkCreatePipelineLayout"),
        create_shader: f!(c"vkCreateShaderModule"),
        create_pipelines: f!(c"vkCreateGraphicsPipelines"),
        create_render_pass: f!(c"vkCreateRenderPass"),
        create_framebuffer: f!(c"vkCreateFramebuffer"),
        destroy_framebuffer: f!(c"vkDestroyFramebuffer"),
        begin_pass: f!(c"vkCmdBeginRenderPass"),
        end_pass: f!(c"vkCmdEndRenderPass"),
        bind_pipeline: f!(c"vkCmdBindPipeline"),
        bind_sets: f!(c"vkCmdBindDescriptorSets"),
        bind_vertex: f!(c"vkCmdBindVertexBuffers"),
        push: f!(c"vkCmdPushConstants"),
        set_viewport: f!(c"vkCmdSetViewport"),
        set_scissor: f!(c"vkCmdSetScissor"),
        draw: f!(c"vkCmdDraw"),
        device_wait_idle: f!(c"vkDeviceWaitIdle"),
        destroy_pool: f!(c"vkDestroyCommandPool"),
        destroy_fence: f!(c"vkDestroyFence"),
        destroy_semaphore: f!(c"vkDestroySemaphore"),
        destroy_sampler: f!(c"vkDestroySampler"),
        destroy_set_layout: f!(c"vkDestroyDescriptorSetLayout"),
        destroy_desc_pool: f!(c"vkDestroyDescriptorPool"),
        destroy_pipeline_layout: f!(c"vkDestroyPipelineLayout"),
        destroy_shader: f!(c"vkDestroyShaderModule"),
        destroy_pipeline: f!(c"vkDestroyPipeline"),
        destroy_render_pass: f!(c"vkDestroyRenderPass"),
    })
}

pub(super) const RING: usize = 3;
