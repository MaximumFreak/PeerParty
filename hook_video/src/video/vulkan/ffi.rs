//! Raw Vulkan FFI structs, device function loader, and format/layout constants.

use super::*;

/// `VkWin32SurfaceCreateInfoKHR`.
#[repr(C)]
pub(super) struct SurfaceInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) instance: usize,
    pub(super) hwnd: usize,
}

#[repr(C)]
pub(super) struct QueueInfo2 {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) family: u32,
    pub(super) index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct SwapchainInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) surface: u64,
    pub(super) min_images: u32,
    pub(super) format: u32,
    pub(super) color_space: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) layers: u32,
    pub(super) usage: u32,
    pub(super) sharing: u32,
    pub(super) family_count: u32,
    pub(super) families: usize,
    pub(super) transform: u32,
    pub(super) alpha: u32,
    pub(super) mode: u32,
    pub(super) clipped: u32,
    pub(super) old: u64,
}

#[repr(C)]
pub(super) struct PresentInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) wait_count: u32,
    pub(super) waits: *const u64,
    pub(super) swap_count: u32,
    pub(super) swaps: *const u64,
    pub(super) indices: *const u32,
    pub(super) results: *mut i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct AcquireNextImageInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) swapchain: u64,
    pub(super) timeout: u64,
    pub(super) semaphore: u64,
    pub(super) fence: u64,
    pub(super) device_mask: u32,
}

#[repr(C)]
pub(super) struct ImageFormatListInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) view_format_count: u32,
    pub(super) view_formats: *const u32,
}

/// The device functions drawing uses.
pub(super) struct Funcs {
    pub(super) get_images: unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32,
    pub(super) create_pool:
        unsafe extern "system" fn(usize, *const Flagged, usize, *mut u64) -> i32,
    pub(super) alloc_cmd: unsafe extern "system" fn(usize, *const AllocInfo, *mut usize) -> i32,
    pub(super) begin: unsafe extern "system" fn(usize, *const BeginInfo) -> i32,
    pub(super) end: unsafe extern "system" fn(usize) -> i32,
    pub(super) reset_cmd: unsafe extern "system" fn(usize, u32) -> i32,
    pub(super) barrier: unsafe extern "system" fn(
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
    ),
    pub(super) copy: unsafe extern "system" fn(usize, u64, u64, u32, u32, *const BufferImageCopy),
    pub(super) submit: unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32,
    pub(super) create_semaphore:
        unsafe extern "system" fn(usize, *const Flagged, usize, *mut u64) -> i32,
    pub(super) create_fence:
        unsafe extern "system" fn(usize, *const Flagged, usize, *mut u64) -> i32,
    pub(super) wait_fences: unsafe extern "system" fn(usize, u32, *const u64, u32, u64) -> i32,
    pub(super) reset_fences: unsafe extern "system" fn(usize, u32, *const u64) -> i32,
    pub(super) create_buffer:
        unsafe extern "system" fn(usize, *const BufferInfo, usize, *mut u64) -> i32,
    pub(super) destroy_buffer: unsafe extern "system" fn(usize, u64, usize),
    pub(super) buffer_reqs: unsafe extern "system" fn(usize, u64, *mut [u64; 3]),
    pub(super) alloc_mem: unsafe extern "system" fn(usize, *const MemAlloc, usize, *mut u64) -> i32,
    pub(super) free_mem: unsafe extern "system" fn(usize, u64, usize),
    pub(super) bind: unsafe extern "system" fn(usize, u64, u64, u64) -> i32,
    pub(super) map: unsafe extern "system" fn(usize, u64, u64, u64, u32, *mut *mut u8) -> i32,
    pub(super) mem_props: unsafe extern "system" fn(usize, *mut u8),
    pub(super) create_image:
        unsafe extern "system" fn(usize, *const ImageInfo, usize, *mut u64) -> i32,
    pub(super) destroy_image: unsafe extern "system" fn(usize, u64, usize),
    pub(super) image_reqs: unsafe extern "system" fn(usize, u64, *mut [u64; 3]),
    pub(super) bind_image: unsafe extern "system" fn(usize, u64, u64, u64) -> i32,
    pub(super) create_view:
        unsafe extern "system" fn(usize, *const ViewInfo, usize, *mut u64) -> i32,
    pub(super) destroy_view: unsafe extern "system" fn(usize, u64, usize),
    pub(super) create_sampler:
        unsafe extern "system" fn(usize, *const SamplerInfo, usize, *mut u64) -> i32,
    pub(super) create_set_layout:
        unsafe extern "system" fn(usize, *const SetLayoutInfo, usize, *mut u64) -> i32,
    pub(super) create_desc_pool:
        unsafe extern "system" fn(usize, *const DescPoolInfo, usize, *mut u64) -> i32,
    pub(super) alloc_sets: unsafe extern "system" fn(usize, *const SetAllocInfo, *mut u64) -> i32,
    pub(super) update_sets: unsafe extern "system" fn(usize, u32, *const WriteSet, u32, usize),
    pub(super) create_pipeline_layout:
        unsafe extern "system" fn(usize, *const PipelineLayoutInfo, usize, *mut u64) -> i32,
    pub(super) create_shader:
        unsafe extern "system" fn(usize, *const ShaderInfo, usize, *mut u64) -> i32,
    pub(super) create_pipelines:
        unsafe extern "system" fn(usize, u64, u32, *const PipelineInfo, usize, *mut u64) -> i32,
    pub(super) create_render_pass:
        unsafe extern "system" fn(usize, *const RenderPassInfo, usize, *mut u64) -> i32,
    pub(super) create_framebuffer:
        unsafe extern "system" fn(usize, *const FramebufferInfo, usize, *mut u64) -> i32,
    pub(super) destroy_framebuffer: unsafe extern "system" fn(usize, u64, usize),
    pub(super) begin_pass: unsafe extern "system" fn(usize, *const PassBegin, u32),
    pub(super) end_pass: unsafe extern "system" fn(usize),
    pub(super) bind_pipeline: unsafe extern "system" fn(usize, u32, u64),
    pub(super) bind_sets:
        unsafe extern "system" fn(usize, u32, u64, u32, u32, *const u64, u32, usize),
    pub(super) bind_vertex: unsafe extern "system" fn(usize, u32, u32, *const u64, *const u64),
    pub(super) push: unsafe extern "system" fn(usize, u64, u32, u32, u32, *const f32),
    pub(super) set_viewport: unsafe extern "system" fn(usize, u32, u32, *const [f32; 6]),
    pub(super) set_scissor: unsafe extern "system" fn(usize, u32, u32, *const [u32; 4]),
    pub(super) draw: unsafe extern "system" fn(usize, u32, u32, u32, u32),
    pub(super) device_wait_idle: unsafe extern "system" fn(usize) -> i32,
    pub(super) destroy_pool: unsafe extern "system" fn(usize, u64, usize),
    pub(super) destroy_fence: unsafe extern "system" fn(usize, u64, usize),
    pub(super) destroy_semaphore: unsafe extern "system" fn(usize, u64, usize),
    pub(super) destroy_sampler: unsafe extern "system" fn(usize, u64, usize),
    pub(super) destroy_set_layout: unsafe extern "system" fn(usize, u64, usize),
    pub(super) destroy_desc_pool: unsafe extern "system" fn(usize, u64, usize),
    pub(super) destroy_pipeline_layout: unsafe extern "system" fn(usize, u64, usize),
    pub(super) destroy_shader: unsafe extern "system" fn(usize, u64, usize),
    pub(super) destroy_pipeline: unsafe extern "system" fn(usize, u64, usize),
    pub(super) destroy_render_pass: unsafe extern "system" fn(usize, u64, usize),
}

/// sType, pNext, flags and one more u32: command pool (queue family), fence and
/// semaphore create infos.
#[repr(C)]
pub(super) struct Flagged {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) extra: u32,
}

#[repr(C)]
pub(super) struct BeginInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) inheritance: usize,
}

#[repr(C)]
pub(super) struct AllocInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) pool: u64,
    pub(super) level: u32,
    pub(super) count: u32,
}

#[repr(C)]
pub(super) struct ImageBarrier {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) src_access: u32,
    pub(super) dst_access: u32,
    pub(super) old_layout: u32,
    pub(super) new_layout: u32,
    pub(super) src_family: u32,
    pub(super) dst_family: u32,
    pub(super) image: u64,
    pub(super) aspect: u32,
    pub(super) base_mip: u32,
    pub(super) mips: u32,
    pub(super) base_layer: u32,
    pub(super) layers: u32,
}

#[repr(C)]
pub(super) struct BufferImageCopy {
    pub(super) offset: u64,
    pub(super) row_length: u32,
    pub(super) image_height: u32,
    pub(super) aspect: u32,
    pub(super) mip: u32,
    pub(super) base_layer: u32,
    pub(super) layers: u32,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) z: i32,
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) d: u32,
}

#[repr(C)]
pub(super) struct SubmitInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) wait_count: u32,
    pub(super) waits: *const u64,
    pub(super) stages: *const u32,
    pub(super) cmd_count: u32,
    pub(super) cmds: *const usize,
    pub(super) signal_count: u32,
    pub(super) signals: *const u64,
}

#[repr(C)]
pub(super) struct BufferInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) size: u64,
    pub(super) usage: u32,
    pub(super) sharing: u32,
    pub(super) family_count: u32,
    pub(super) families: usize,
}

#[repr(C)]
pub(super) struct MemAlloc {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) size: u64,
    pub(super) type_index: u32,
}

#[repr(C)]
pub(super) struct ImageInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) image_type: u32,
    pub(super) format: u32,
    pub(super) extent: [u32; 3],
    pub(super) mips: u32,
    pub(super) layers: u32,
    pub(super) samples: u32,
    pub(super) tiling: u32,
    pub(super) usage: u32,
    pub(super) sharing: u32,
    pub(super) family_count: u32,
    pub(super) families: usize,
    pub(super) initial_layout: u32,
}

#[repr(C)]
pub(super) struct ViewInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) image: u64,
    pub(super) view_type: u32,
    pub(super) format: u32,
    pub(super) components: [u32; 4],
    /// aspect, base mip, mip count, base layer, layer count.
    pub(super) range: [u32; 5],
}

#[repr(C)]
pub(super) struct SamplerInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) mag: u32,
    pub(super) min: u32,
    pub(super) mipmap: u32,
    pub(super) address: [u32; 3],
    pub(super) lod_bias: f32,
    pub(super) anisotropy: u32,
    pub(super) max_anisotropy: f32,
    pub(super) compare: u32,
    pub(super) compare_op: u32,
    pub(super) min_lod: f32,
    pub(super) max_lod: f32,
    pub(super) border: u32,
    pub(super) unnormalized: u32,
}

#[repr(C)]
pub(super) struct SetLayoutBinding {
    pub(super) binding: u32,
    pub(super) kind: u32,
    pub(super) count: u32,
    pub(super) stages: u32,
    pub(super) immutable: usize,
}

#[repr(C)]
pub(super) struct SetLayoutInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) count: u32,
    pub(super) bindings: *const SetLayoutBinding,
}

#[repr(C)]
pub(super) struct DescPoolInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) max_sets: u32,
    pub(super) size_count: u32,
    /// (type, count) pairs.
    pub(super) sizes: *const [u32; 2],
}

#[repr(C)]
pub(super) struct SetAllocInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) pool: u64,
    pub(super) count: u32,
    pub(super) layouts: *const u64,
}

#[repr(C)]
pub(super) struct ImageDesc {
    pub(super) sampler: u64,
    pub(super) view: u64,
    pub(super) layout: u32,
}

#[repr(C)]
pub(super) struct WriteSet {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) set: u64,
    pub(super) binding: u32,
    pub(super) element: u32,
    pub(super) count: u32,
    pub(super) kind: u32,
    pub(super) images: *const ImageDesc,
    pub(super) buffers: usize,
    pub(super) texel_views: usize,
}

#[repr(C)]
pub(super) struct PipelineLayoutInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) set_count: u32,
    pub(super) sets: *const u64,
    pub(super) push_count: u32,
    /// (stages, offset, size).
    pub(super) pushes: *const [u32; 3],
}

#[repr(C)]
pub(super) struct ShaderInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) size: usize,
    pub(super) code: *const u32,
}

#[repr(C)]
pub(super) struct StageInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) stage: u32,
    pub(super) module: u64,
    pub(super) name: *const c_char,
    pub(super) specialization: usize,
}

#[repr(C)]
pub(super) struct VertexInput {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) binding_count: u32,
    /// (binding, stride, input rate).
    pub(super) bindings: *const [u32; 3],
    pub(super) attribute_count: u32,
    /// (location, binding, format, offset).
    pub(super) attributes: *const [u32; 4],
}

/// sType, pNext, then u32s: input assembly (flags, topology, restart).
#[repr(C)]
pub(super) struct InputAssembly {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) topology: u32,
    pub(super) restart: u32,
}

#[repr(C)]
pub(super) struct ViewportState {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) viewport_count: u32,
    pub(super) viewports: usize,
    pub(super) scissor_count: u32,
    pub(super) scissors: usize,
}

#[repr(C)]
pub(super) struct Raster {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) depth_clamp: u32,
    pub(super) discard: u32,
    pub(super) polygon: u32,
    pub(super) cull: u32,
    pub(super) front: u32,
    pub(super) depth_bias: u32,
    pub(super) bias: [f32; 3],
    pub(super) line_width: f32,
}

#[repr(C)]
pub(super) struct Multisample {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) samples: u32,
    pub(super) sample_shading: u32,
    pub(super) min_sample_shading: f32,
    pub(super) mask: usize,
    pub(super) alpha_to_coverage: u32,
    pub(super) alpha_to_one: u32,
}

#[repr(C)]
pub(super) struct BlendState {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) logic_enable: u32,
    pub(super) logic_op: u32,
    pub(super) count: u32,
    /// enable, src colour, dst colour, op, src alpha, dst alpha, op, write mask.
    pub(super) attachments: *const [u32; 8],
    pub(super) constants: [f32; 4],
}

#[repr(C)]
pub(super) struct DynamicState {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) count: u32,
    pub(super) states: *const u32,
}

#[repr(C)]
pub(super) struct PipelineInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) stage_count: u32,
    pub(super) stages: *const StageInfo,
    pub(super) vertex: *const VertexInput,
    pub(super) assembly: *const InputAssembly,
    pub(super) tessellation: usize,
    pub(super) viewport: *const ViewportState,
    pub(super) raster: *const Raster,
    pub(super) multisample: *const Multisample,
    pub(super) depth: usize,
    pub(super) blend: *const BlendState,
    pub(super) dynamic: *const DynamicState,
    pub(super) layout: u64,
    pub(super) pass: u64,
    pub(super) subpass: u32,
    pub(super) base: u64,
    pub(super) base_index: i32,
}

#[repr(C)]
pub(super) struct SubpassInfo {
    pub(super) flags: u32,
    pub(super) bind_point: u32,
    pub(super) input_count: u32,
    pub(super) inputs: usize,
    pub(super) color_count: u32,
    /// (attachment, layout).
    pub(super) colors: *const [u32; 2],
    pub(super) resolves: usize,
    pub(super) depth: usize,
    pub(super) preserve_count: u32,
    pub(super) preserves: usize,
}

#[repr(C)]
pub(super) struct RenderPassInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) attachment_count: u32,
    /// flags, format, samples, load, store, stencil load, stencil store, initial, final.
    pub(super) attachments: *const [u32; 9],
    pub(super) subpass_count: u32,
    pub(super) subpasses: *const SubpassInfo,
    pub(super) dependency_count: u32,
    /// src, dst, src stages, dst stages, src access, dst access, flags.
    pub(super) dependencies: *const [u32; 7],
}

#[repr(C)]
pub(super) struct FramebufferInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) pass: u64,
    pub(super) count: u32,
    pub(super) attachments: *const u64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) layers: u32,
}

#[repr(C)]
pub(super) struct PassBegin {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) pass: u64,
    pub(super) framebuffer: u64,
    /// x, y (as i32), width, height.
    pub(super) area: [u32; 4],
    pub(super) clear_count: u32,
    pub(super) clears: usize,
}

pub(super) fn funcs(dev: usize) -> Option<Funcs> {
    let gdpa = GET_DEVICE_PROC.get()?;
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

pub(super) const PRESENT_SRC: u32 = 1000001002;
pub(super) const TRANSFER_DST: u32 = 7;
pub(super) const SHADER_READ: u32 = 5;
pub(super) const RING: usize = 3;
/// The frame's own format: premultiplied BGRA.
pub(super) const BGRA_UNORM: u32 = 44;
pub(super) const BGRA_SRGB: u32 = 50;

pub(super) const VK_SUCCESS: i32 = 0;
pub(super) const VK_NOT_READY: i32 = 1;
pub(super) const VK_TIMEOUT: i32 = 2;
pub(super) const VK_INCOMPLETE: i32 = 5;
pub(super) const VK_ERROR_INITIALIZATION_FAILED: i32 = -3;
pub(super) const VK_ERROR_OUT_OF_DATE_KHR: i32 = -1000001004;

pub(super) const VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR: u32 = 0x4;
pub(super) const VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT: u32 = 0x8;
pub(super) const VK_IMAGE_USAGE_STORAGE_BIT: u32 = 0x8;
pub(super) const VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT: u32 = 0x10;
pub(super) const VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT: u32 = 0x0000_0080;
pub(super) const VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT: u32 = 0x0000_0400;
pub(super) const VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT: u32 = 0x0000_0800;
pub(super) const VK_PIPELINE_STAGE_TRANSFER_BIT: u32 = 0x0000_1000;
pub(super) const VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT: u32 = 0x0000_2000;
pub(super) const VK_ACCESS_SHADER_WRITE_BIT: u32 = 0x0000_0040;
pub(super) const VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT: u32 = 0x0000_0100;
pub(super) const VK_ACCESS_TRANSFER_WRITE_BIT: u32 = 0x0000_1000;
pub(super) const VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO: u32 = 1000147000;
