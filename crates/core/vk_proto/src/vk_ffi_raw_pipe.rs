//! Descriptor, shader, render pass, framebuffer, and graphics pipeline `#[repr(C)]` structs
//! for [`super`].

use std::ffi::c_char;

/// `VkDescriptorSetLayoutBinding`.
#[repr(C)]
pub struct SetLayoutBinding {
    /// Binding slot index.
    pub binding: u32,
    /// `VkDescriptorType`.
    pub desc_type: u32,
    /// Number of descriptors in this binding.
    pub count: u32,
    /// `VkShaderStageFlags`.
    pub stages: u32,
    /// Pointer to immutable samplers array (or 0).
    pub samplers: usize,
}

/// `VkDescriptorSetLayoutCreateInfo`.
#[repr(C)]
pub struct SetLayoutInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Layout creation flags.
    pub flags: u32,
    /// Number of bindings.
    pub count: u32,
    /// Pointer to [`SetLayoutBinding`] array.
    pub bindings: *const SetLayoutBinding,
}

/// `VkWriteDescriptorSet`.
#[repr(C)]
pub struct WriteSet {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Destination descriptor set handle.
    pub set: u64,
    /// Destination binding slot index.
    pub binding: u32,
    /// Starting array element index.
    pub elem: u32,
    /// Number of descriptors to update.
    pub count: u32,
    /// `VkDescriptorType`.
    pub desc_type: u32,
    /// Pointer to [`ImageDesc`] array.
    pub image: *const ImageDesc,
    /// Pointer to buffer info array (or 0).
    pub buffer: usize,
    /// Pointer to texel buffer view array (or 0).
    pub texel: usize,
}

/// `VkVertexInputBindingDescription`.
#[repr(C)]
pub struct VertexBinding {
    /// Binding index.
    pub binding: u32,
    /// Byte stride between consecutive elements.
    pub stride: u32,
    /// `VkVertexInputRate`.
    pub input_rate: u32,
}

/// `VkVertexInputAttributeDescription`.
#[repr(C)]
pub struct VertexAttribute {
    /// Shader input location.
    pub location: u32,
    /// Source binding index.
    pub binding: u32,
    /// Attribute `VkFormat`.
    pub format: u32,
    /// Byte offset from the start of the element.
    pub offset: u32,
}

/// `VkPipelineVertexInputStateCreateInfo`.
#[repr(C)]
pub struct VertexInput {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// Number of vertex bindings.
    pub binding_count: u32,
    /// Pointer to [`VertexBinding`] array (or 0).
    pub bindings: usize,
    /// Number of vertex attributes.
    pub attribute_count: u32,
    /// Pointer to [`VertexAttribute`] array (or 0).
    pub attributes: usize,
}

/// `VkGraphicsPipelineCreateInfo`.
#[repr(C)]
pub struct PipelineInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Pipeline creation flags.
    pub flags: u32,
    /// Number of shader stages.
    pub stage_count: u32,
    /// Pointer to [`StageInfo`] array.
    pub stages: *const StageInfo,
    /// Pointer to [`VertexInput`].
    pub vertex: *const VertexInput,
    /// Pointer to [`InputAssembly`].
    pub assembly: *const InputAssembly,
    /// Pointer to tessellation state (or 0).
    pub tess: usize,
    /// Pointer to [`ViewportState`].
    pub viewport: *const ViewportState,
    /// Pointer to [`Raster`].
    pub raster: *const Raster,
    /// Pointer to [`Multisample`].
    pub multi: *const Multisample,
    /// Pointer to depth-stencil state (or 0).
    pub depth: usize,
    /// Pointer to [`BlendState`].
    pub blend: *const BlendState,
    /// Pointer to [`DynamicState`].
    pub dynamic: *const DynamicState,
    /// Pipeline layout handle.
    pub layout: u64,
    /// Render pass handle.
    pub pass: u64,
    /// Subpass index within the render pass.
    pub subpass: u32,
    /// Base pipeline handle for derivatives (or 0).
    pub base: u64,
    /// Base pipeline index for derivatives.
    pub base_index: i32,
}

/// `VkSubpassDescription`.
#[repr(C)]
pub struct Subpass {
    /// Subpass flags.
    pub flags: u32,
    /// `VkPipelineBindPoint`.
    pub bind_point: u32,
    /// Number of input attachments.
    pub input_count: u32,
    /// Pointer to input attachment references (or 0).
    pub inputs: usize,
    /// Number of color attachments.
    pub color_count: u32,
    /// Pointer to `(attachment, layout)` color reference pairs.
    pub colors: *const [u32; 2],
    /// Pointer to resolve attachment references (or 0).
    pub resolve: usize,
    /// Pointer to depth-stencil attachment reference (or 0).
    pub depth: usize,
    /// Number of preserve attachment indices.
    pub preserve_count: u32,
    /// Pointer to preserve attachment index array (or 0).
    pub preserve: usize,
}

/// `VkRenderPassCreateInfo`.
#[repr(C)]
pub struct RenderPassInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Render pass creation flags.
    pub flags: u32,
    /// Number of attachment descriptions.
    pub attachment_count: u32,
    /// Pointer to 9-word attachment description array.
    pub attachments: *const [u32; 9],
    /// Number of subpasses.
    pub subpass_count: u32,
    /// Pointer to [`Subpass`] array.
    pub subpasses: *const Subpass,
    /// Number of subpass dependencies.
    pub dep_count: u32,
    /// Pointer to subpass dependency array (or 0).
    pub deps: usize,
}

/// `VkRenderPassBeginInfo`.
#[repr(C)]
pub struct PassBegin {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Render pass handle.
    pub pass: u64,
    /// Target framebuffer handle.
    pub framebuffer: u64,
    /// Render area `(x, y, width, height)`.
    pub area: [u32; 4],
    /// Number of clear values.
    pub clear_count: u32,
    /// Pointer to RGBA clear value array.
    pub clears: *const [f32; 4],
}

/// `VkDescriptorPoolCreateInfo`.
#[repr(C)]
pub struct DescPoolInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Pool creation flags.
    pub flags: u32,
    /// Maximum number of descriptor sets allocatable from this pool.
    pub max_sets: u32,
    /// Number of pool size entries.
    pub size_count: u32,
    /// `(type, count)` pairs.
    pub sizes: *const [u32; 2],
}

/// `VkDescriptorSetAllocateInfo`.
#[repr(C)]
pub struct SetAllocInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Source descriptor pool handle.
    pub pool: u64,
    /// Number of sets to allocate.
    pub count: u32,
    /// Pointer to descriptor set layout handles.
    pub layouts: *const u64,
}

/// `VkDescriptorImageInfo`.
#[repr(C)]
pub struct ImageDesc {
    /// Sampler handle.
    pub sampler: u64,
    /// Image view handle.
    pub view: u64,
    /// `VkImageLayout`.
    pub layout: u32,
}

/// `VkPipelineLayoutCreateInfo`.
#[repr(C)]
pub struct PipelineLayoutInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// Number of descriptor set layouts.
    pub set_count: u32,
    /// Pointer to descriptor set layout handles.
    pub sets: *const u64,
    /// Number of push constant ranges.
    pub push_count: u32,
    /// `(stages, offset, size)` push constant ranges.
    pub pushes: *const [u32; 3],
}

/// `VkShaderModuleCreateInfo`.
#[repr(C)]
pub struct ShaderInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// Size of the SPIR-V bytecode in bytes.
    pub size: usize,
    /// Pointer to SPIR-V words.
    pub code: *const u32,
}

/// `VkPipelineShaderStageCreateInfo`.
#[repr(C)]
pub struct StageInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Stage creation flags.
    pub flags: u32,
    /// `VkShaderStageFlagBits`.
    pub stage: u32,
    /// Shader module handle.
    pub module: u64,
    /// Entry-point function name C string.
    pub name: *const c_char,
    /// Pointer to specialization info (or 0).
    pub specialization: usize,
}

/// `sType`, `pNext`, `flags`, `topology`, `primitiveRestartEnable`.
#[repr(C)]
pub struct InputAssembly {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// `VkPrimitiveTopology`.
    pub topology: u32,
    /// Non-zero to enable primitive restart.
    pub restart: u32,
}

/// `VkPipelineViewportStateCreateInfo`.
#[repr(C)]
pub struct ViewportState {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// Number of viewports.
    pub viewport_count: u32,
    /// Pointer to static viewports array (or 0 when dynamic).
    pub viewports: usize,
    /// Number of scissor rectangles.
    pub scissor_count: u32,
    /// Pointer to static scissors array (or 0 when dynamic).
    pub scissors: usize,
}

/// `VkPipelineRasterizationStateCreateInfo`.
#[repr(C)]
pub struct Raster {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// Non-zero to enable depth clamping.
    pub depth_clamp: u32,
    /// Non-zero to enable rasterizer discard.
    pub discard: u32,
    /// `VkPolygonMode`.
    pub polygon: u32,
    /// `VkCullModeFlags`.
    pub cull: u32,
    /// `VkFrontFace`.
    pub front: u32,
    /// Non-zero to enable depth bias.
    pub depth_bias: u32,
    /// Depth bias `(constant, clamp, slope)`.
    pub bias: [f32; 3],
    /// Rasterized line width in pixels.
    pub line_width: f32,
}

/// `VkPipelineMultisampleStateCreateInfo`.
#[repr(C)]
pub struct Multisample {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// `VkSampleCountFlagBits`.
    pub samples: u32,
    /// Non-zero to enable sample shading.
    pub sample_shading: u32,
    /// Minimum fraction of samples shaded per fragment.
    pub min_sample_shading: f32,
    /// Pointer to sample mask array (or 0).
    pub mask: usize,
    /// Non-zero to enable alpha-to-coverage.
    pub alpha_to_coverage: u32,
    /// Non-zero to enable alpha-to-one.
    pub alpha_to_one: u32,
}

/// `VkPipelineColorBlendStateCreateInfo`.
#[repr(C)]
pub struct BlendState {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// Non-zero to enable logical operations.
    pub logic_enable: u32,
    /// `VkLogicOp`.
    pub logic_op: u32,
    /// Number of color blend attachment entries.
    pub count: u32,
    /// `enable, src colour, dst colour, op, src alpha, dst alpha, op, write mask`.
    pub attachments: *const [u32; 8],
    /// RGBA blend constants.
    pub constants: [f32; 4],
}

/// `VkPipelineDynamicStateCreateInfo`.
#[repr(C)]
pub struct DynamicState {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Reserved creation flags.
    pub flags: u32,
    /// Number of dynamic state entries.
    pub count: u32,
    /// Pointer to `VkDynamicState` values.
    pub states: *const u32,
}

/// `VkFramebufferCreateInfo`.
#[repr(C)]
pub struct FramebufferInfo {
    /// Vulkan structure type.
    pub s_type: u32,
    /// Pointer to extension structure chain (or 0).
    pub next: usize,
    /// Framebuffer creation flags.
    pub flags: u32,
    /// Compatible render pass handle.
    pub pass: u64,
    /// Number of attachment image views.
    pub count: u32,
    /// Pointer to image view handles.
    pub attachments: *const u64,
    /// Framebuffer width in pixels.
    pub width: u32,
    /// Framebuffer height in pixels.
    pub height: u32,
    /// Number of framebuffer layers.
    pub layers: u32,
}
