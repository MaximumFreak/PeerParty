//! Native Vulkan `egui` mesh & texture renderer for the Linux/SteamOS GPU compositor.
//!
//! Renders tessellated `EguiLayer` triangles directly inside `Blitter`'s single Vulkan render
//! pass using per-slot dynamic vertex/index buffers, coalesced draw batches, and a persistent
//! `VkImage` texture cache synced from `EguiTextureCache` — eliminating CPU software
//! rasterization, full-screen BGRA->RGBA swizzling, and full-screen VRAM uploads.

use std::collections::HashMap;
use std::ffi::c_void;

use eframe::egui;

use super::super::gpu_egui::{EguiLayer, EguiTextureCache};
use super::super::vkblit_shaders::{EGUI_FRAG, EGUI_VERT};
use super::Blitter;
use super::ffi::*;
use super::gfx::Gfx;

/// Dedicated descriptor pool capacity for egui textures (font atlas, covers, icons).
const EGUI_MAX_DESC_SETS: u32 = 256;
const VK_BUFFER_USAGE_TRANSFER_SRC: u32 = 0x1;
const VK_BUFFER_USAGE_INDEX_BUFFER: u32 = 0x40;
const VK_BUFFER_USAGE_VERTEX_BUFFER: u32 = 0x80;
const VK_INDEX_TYPE_UINT32: u32 = 1;
const VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct EguiVertex {
    pub(super) pos: [f32; 2],
    uv: [f32; 2],
    color: [u8; 4],
}

const _: () = assert!(std::mem::size_of::<EguiVertex>() == 20);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DrawBatch {
    pub(super) scissor: [u32; 4],
    pub(super) tex_id: egui::TextureId,
    pub(super) index_start: u32,
    pub(super) index_count: u32,
}

struct HostBuf {
    buffer: u64,
    memory: u64,
    mapped: *mut u8,
    capacity: usize,
}

struct VkEguiTex {
    width: u32,
    height: u32,
    rev: u64,
    linear: bool,
    image: u64,
    mem: u64,
    view: u64,
    set: u64,
    layout: u32,
}

struct RetiredTex {
    image: u64,
    mem: u64,
    view: u64,
    set: u64,
}

struct PendingUpload {
    cache_id: u64,
    tex_id: egui::TextureId,
    width: u32,
    height: u32,
    offset: u64,
}

/// Pure geometry helper: flattens tessellated `egui` meshes into `verts`, `idxs`, and
/// coalesced `(scissor, tex_id)` draw batches clipped to `target_size`.
pub(super) fn build_batches(
    layer: &EguiLayer,
    target_size: (u32, u32),
    verts: &mut Vec<EguiVertex>,
    idxs: &mut Vec<u32>,
    batches: &mut Vec<DrawBatch>,
) {
    verts.clear();
    idxs.clear();
    batches.clear();
    if target_size.0 == 0 || target_size.1 == 0 || layer.shapes.is_empty() {
        return;
    }
    let ppp = layer.pixels_per_point.max(0.25);
    let (tw, th) = (target_size.0 as i32, target_size.1 as i32);

    for clipped in &layer.shapes {
        let egui::epaint::Primitive::Mesh(mesh) = &clipped.primitive else {
            continue;
        };
        if mesh.vertices.is_empty() || mesh.indices.is_empty() {
            continue;
        }
        let r = clipped.clip_rect;
        let left = (r.min.x * ppp).floor().clamp(0.0, tw as f32) as i32;
        let top = (r.min.y * ppp).floor().clamp(0.0, th as f32) as i32;
        let right = (r.max.x * ppp).ceil().clamp(0.0, tw as f32) as i32;
        let bottom = (r.max.y * ppp).ceil().clamp(0.0, th as f32) as i32;
        if right <= left || bottom <= top {
            continue;
        }
        let Ok(base) = u32::try_from(verts.len()) else {
            break;
        };
        let Ok(index_start) = u32::try_from(idxs.len()) else {
            break;
        };
        let Some(max_idx) = mesh.indices.iter().copied().max() else {
            continue;
        };
        if base.checked_add(max_idx).is_none() {
            break;
        }
        verts.reserve(mesh.vertices.len());
        for v in &mesh.vertices {
            verts.push(EguiVertex {
                pos: [v.pos.x * ppp, v.pos.y * ppp],
                uv: [v.uv.x, v.uv.y],
                color: v.color.to_array(),
            });
        }
        idxs.reserve(mesh.indices.len());
        for &idx in &mesh.indices {
            idxs.push(base + idx);
        }
        let scissor = [
            left as u32,
            top as u32,
            (right - left) as u32,
            (bottom - top) as u32,
        ];
        if let Some(prev) = batches.last_mut()
            && prev.scissor == scissor
            && prev.tex_id == mesh.texture_id
        {
            prev.index_count += mesh.indices.len() as u32;
        } else {
            batches.push(DrawBatch {
                scissor,
                tex_id: mesh.texture_id,
                index_start,
                index_count: mesh.indices.len() as u32,
            });
        }
    }
}

/// Per-device Vulkan pipeline, texture cache, and per-slot dynamic buffers for `egui`.
pub(super) struct VulkanEgui {
    linear_sampler: u64,
    nearest_sampler: u64,
    desc_pool: u64,
    pipeline_layout: u64,
    vert: u64,
    frag: u64,
    /// `target_format -> VkPipeline` (created against `Gfx::pass_for`'s render pass).
    pipelines: HashMap<u32, u64>,
    /// Keyed by `(cache.id(), TextureId)` so overlay and HUD/toast caches never collide or
    /// evict each other's GPU textures when switching layers.
    textures: HashMap<(u64, egui::TextureId), VkEguiTex>,
    /// Deferred texture teardowns freed once the frame slot that last used them finishes.
    retired: [Vec<RetiredTex>; FRAMES],
    /// Per-slot reusable host-visible staging buffer for texture uploads.
    upload_stage: [Option<HostBuf>; FRAMES],
    pending_uploads: Vec<PendingUpload>,
    /// Per-slot persistently mapped vertex & index buffers and cached batch metadata.
    vb: [Option<HostBuf>; FRAMES],
    ib: [Option<HostBuf>; FRAMES],
    slot_batches: [Vec<DrawBatch>; FRAMES],
    /// `(cache_id, layer_rev, width, height)` cached in each swapchain frame slot.
    slot_key: [(u64, u64, u32, u32); FRAMES],
    verts_scratch: Vec<EguiVertex>,
    idxs_scratch: Vec<u32>,
}

impl VulkanEgui {
    pub(super) fn new(dev: usize, g: &Gfx) -> Option<VulkanEgui> {
        let mut e = VulkanEgui {
            linear_sampler: 0,
            nearest_sampler: 0,
            desc_pool: 0,
            pipeline_layout: 0,
            vert: 0,
            frag: 0,
            pipelines: HashMap::new(),
            textures: HashMap::new(),
            retired: std::array::from_fn(|_| Vec::new()),
            upload_stage: std::array::from_fn(|_| None),
            pending_uploads: Vec::new(),
            vb: std::array::from_fn(|_| None),
            ib: std::array::from_fn(|_| None),
            slot_batches: std::array::from_fn(|_| Vec::new()),
            slot_key: [(0, 0, 0, 0); FRAMES],
            verts_scratch: Vec::new(),
            idxs_scratch: Vec::new(),
        };
        let make_sampler = |filter: u32| -> Option<u64> {
            let si = SamplerInfo {
                s_type: 31,
                next: 0,
                flags: 0,
                mag: filter,
                min: filter,
                mipmap: 0,
                address: [2; 3], // CLAMP_TO_EDGE
                lod_bias: 0.0,
                anisotropy: 0,
                max_anisotropy: 1.0,
                compare: 0,
                compare_op: 0,
                min_lod: 0.0,
                max_lod: 0.0,
                border: 0,
                unnormalized: 0,
            };
            let mut s = 0u64;
            (unsafe { (g.f.create_sampler)(dev, &si, 0, &mut s) } == 0).then_some(s)
        };
        let ok = (|| {
            e.linear_sampler = make_sampler(1)?;
            e.nearest_sampler = make_sampler(0)?;
            let sizes: [[u32; 2]; 2] = [[2, EGUI_MAX_DESC_SETS], [0, EGUI_MAX_DESC_SETS]];
            let dpi = DescPoolInfo {
                s_type: 33,
                next: 0,
                flags: 1, // FREE_DESCRIPTOR_SET
                max_sets: EGUI_MAX_DESC_SETS,
                size_count: 2,
                sizes: sizes.as_ptr(),
            };
            if unsafe { (g.f.create_desc_pool)(dev, &dpi, 0, &mut e.desc_pool) } != 0 {
                return None;
            }
            // Push constant: `vec2 screen_size` (8 bytes) in vertex stage (0x1).
            let push_range: [u32; 3] = [0x1, 0, 8];
            let pli = PipelineLayoutInfo {
                s_type: 30,
                next: 0,
                flags: 0,
                set_count: 1,
                sets: &g.set_layout,
                push_count: 1,
                pushes: &push_range,
            };
            if unsafe { (g.f.create_pipeline_layout)(dev, &pli, 0, &mut e.pipeline_layout) } != 0 {
                return None;
            }
            let vi = ShaderInfo {
                s_type: 16,
                next: 0,
                flags: 0,
                size: std::mem::size_of_val(&EGUI_VERT),
                code: EGUI_VERT.as_ptr(),
            };
            if unsafe { (g.f.create_shader)(dev, &vi, 0, &mut e.vert) } != 0 {
                return None;
            }
            let fi = ShaderInfo {
                s_type: 16,
                next: 0,
                flags: 0,
                size: std::mem::size_of_val(&EGUI_FRAG),
                code: EGUI_FRAG.as_ptr(),
            };
            if unsafe { (g.f.create_shader)(dev, &fi, 0, &mut e.frag) } != 0 {
                return None;
            }
            Some(())
        })();
        if ok.is_some() {
            Some(e)
        } else {
            e.destroy(dev, None, g);
            None
        }
    }

    fn alloc_tex_set(&self, dev: usize, g: &Gfx, image: u64, linear: bool) -> Option<(u64, u64)> {
        let vi = ViewInfo {
            s_type: 15,
            next: 0,
            flags: 0,
            image,
            view_type: 1,
            format: R8G8B8A8_UNORM,
            components: [0; 4],
            range: [1, 0, 1, 0, 1],
        };
        let mut view = 0u64;
        if unsafe { (g.f.create_view)(dev, &vi, 0, &mut view) } != 0 {
            return None;
        }
        let ai = SetAllocInfo {
            s_type: 34,
            next: 0,
            pool: self.desc_pool,
            count: 1,
            layouts: &g.set_layout,
        };
        let mut set = 0u64;
        if unsafe { (g.f.alloc_sets)(dev, &ai, &mut set) } != 0 {
            unsafe { (g.f.destroy_view)(dev, view, 0) };
            return None;
        }
        let sampler = if linear {
            self.linear_sampler
        } else {
            self.nearest_sampler
        };
        let img_desc = ImageDesc {
            sampler: 0,
            view,
            layout: SHADER_READ,
        };
        let samp_desc = ImageDesc {
            sampler,
            view: 0,
            layout: 0,
        };
        let writes = [
            WriteSet {
                s_type: 35,
                next: 0,
                set,
                binding: 0,
                elem: 0,
                count: 1,
                desc_type: 2,
                image: &img_desc,
                buffer: 0,
                texel: 0,
            },
            WriteSet {
                s_type: 35,
                next: 0,
                set,
                binding: 1,
                elem: 0,
                count: 1,
                desc_type: 0,
                image: &samp_desc,
                buffer: 0,
                texel: 0,
            },
        ];
        unsafe { (g.f.update_sets)(dev, 2, writes.as_ptr(), 0, 0) };
        Some((view, set))
    }

    fn pipeline_for(&mut self, dev: usize, g: &Gfx, format: u32, pass: u64) -> Option<u64> {
        if let Some(&pipe) = self.pipelines.get(&format) {
            return Some(pipe);
        }
        let stages = [
            StageInfo {
                s_type: 18,
                next: 0,
                flags: 0,
                stage: 0x1,
                module: self.vert,
                name: c"main".as_ptr(),
                specialization: 0,
            },
            StageInfo {
                s_type: 18,
                next: 0,
                flags: 0,
                stage: 0x10,
                module: self.frag,
                name: c"main".as_ptr(),
                specialization: 0,
            },
        ];
        let binding = VertexBinding {
            binding: 0,
            stride: std::mem::size_of::<EguiVertex>() as u32,
            input_rate: 0, // VK_VERTEX_INPUT_RATE_VERTEX
        };
        let attrs = [
            VertexAttribute {
                location: 0,
                binding: 0,
                format: R32G32_SFLOAT,
                offset: 0,
            },
            VertexAttribute {
                location: 1,
                binding: 0,
                format: R32G32_SFLOAT,
                offset: 8,
            },
            VertexAttribute {
                location: 2,
                binding: 0,
                format: R8G8B8A8_UNORM,
                offset: 16,
            },
        ];
        let vertex = VertexInput {
            s_type: 19,
            next: 0,
            flags: 0,
            binding_count: 1,
            bindings: (&binding as *const VertexBinding) as usize,
            attribute_count: attrs.len() as u32,
            attributes: attrs.as_ptr() as usize,
        };
        let assembly = InputAssembly {
            s_type: 20,
            next: 0,
            flags: 0,
            topology: VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
            restart: 0,
        };
        let viewport = ViewportState {
            s_type: 22,
            next: 0,
            flags: 0,
            viewport_count: 1,
            viewports: 0,
            scissor_count: 1,
            scissors: 0,
        };
        let raster = Raster {
            s_type: 23,
            next: 0,
            flags: 0,
            depth_clamp: 0,
            discard: 0,
            polygon: 0,
            cull: 0,
            front: 0,
            depth_bias: 0,
            bias: [0.0; 3],
            line_width: 1.0,
        };
        let multi = Multisample {
            s_type: 24,
            next: 0,
            flags: 0,
            samples: 1,
            sample_shading: 0,
            min_sample_shading: 0.0,
            mask: 0,
            alpha_to_coverage: 0,
            alpha_to_one: 0,
        };
        let dyn_states: [u32; 2] = [0, 1]; // VIEWPORT, SCISSOR
        let dynamic = DynamicState {
            s_type: 27,
            next: 0,
            flags: 0,
            count: 2,
            states: dyn_states.as_ptr(),
        };
        // Premultiplied alpha blending: (ONE, ONE_MINUS_SRC_ALPHA, ADD) matching egui & D3d11Egui.
        let blend_att: [u32; 8] = [1, 1, 7, 0, 1, 7, 0, 0xF];
        let blend = BlendState {
            s_type: 26,
            next: 0,
            flags: 0,
            logic_enable: 0,
            logic_op: 0,
            count: 1,
            attachments: &blend_att,
            constants: [0.0; 4],
        };
        let pi = PipelineInfo {
            s_type: 28,
            next: 0,
            flags: 0,
            stage_count: 2,
            stages: stages.as_ptr(),
            vertex: &vertex,
            assembly: &assembly,
            tess: 0,
            viewport: &viewport,
            raster: &raster,
            multi: &multi,
            depth: 0,
            blend: &blend,
            dynamic: &dynamic,
            layout: self.pipeline_layout,
            pass,
            subpass: 0,
            base: 0,
            base_index: -1,
        };
        let mut pipe = 0u64;
        if unsafe { (g.f.create_pipelines)(dev, 0, 1, &pi, 0, &mut pipe) } != 0 || pipe == 0 {
            return None;
        }
        self.pipelines.insert(format, pipe);
        Some(pipe)
    }

    pub(super) fn finish_slot(&mut self, slot: usize, dev: usize, fx: &DeviceFns, g: &Gfx) {
        for old in self.retired[slot].drain(..) {
            unsafe {
                if old.set != 0 {
                    let _ = (g.f.free_sets)(dev, self.desc_pool, 1, &old.set);
                }
                if old.view != 0 {
                    (g.f.destroy_view)(dev, old.view, 0);
                }
                (fx.destroy_image)(dev, old.image, 0);
                (fx.free_mem)(dev, old.mem, 0);
            }
        }
    }

    pub(super) fn destroy(mut self, dev: usize, fx: Option<&DeviceFns>, g: &Gfx) {
        if let Some(fx) = fx {
            for s in 0..FRAMES {
                self.finish_slot(s, dev, fx, g);
                for buf in [
                    self.upload_stage[s].take(),
                    self.vb[s].take(),
                    self.ib[s].take(),
                ]
                .into_iter()
                .flatten()
                {
                    unsafe {
                        (fx.destroy_buffer)(dev, buf.buffer, 0);
                        (fx.free_mem)(dev, buf.memory, 0);
                    }
                }
            }
            for (_, tex) in self.textures.drain() {
                unsafe {
                    if tex.set != 0 {
                        let _ = (g.f.free_sets)(dev, self.desc_pool, 1, &tex.set);
                    }
                    if tex.view != 0 {
                        (g.f.destroy_view)(dev, tex.view, 0);
                    }
                    (fx.destroy_image)(dev, tex.image, 0);
                    (fx.free_mem)(dev, tex.mem, 0);
                }
            }
        }
        unsafe {
            for (_, pipe) in self.pipelines.drain() {
                (g.f.destroy_pipeline)(dev, pipe, 0);
            }
            if self.frag != 0 {
                (g.f.destroy_shader)(dev, self.frag, 0);
            }
            if self.vert != 0 {
                (g.f.destroy_shader)(dev, self.vert, 0);
            }
            if self.pipeline_layout != 0 {
                (g.f.destroy_pipeline_layout)(dev, self.pipeline_layout, 0);
            }
            if self.desc_pool != 0 {
                (g.f.destroy_desc_pool)(dev, self.desc_pool, 0);
            }
            if self.nearest_sampler != 0 {
                (g.f.destroy_sampler)(dev, self.nearest_sampler, 0);
            }
            if self.linear_sampler != 0 {
                (g.f.destroy_sampler)(dev, self.linear_sampler, 0);
            }
        }
    }
}

fn ensure_host_buf(
    blitter: &Blitter,
    slot_buf: &mut Option<HostBuf>,
    min_bytes: usize,
    usage: u32,
) -> bool {
    if slot_buf.as_ref().is_some_and(|b| b.capacity >= min_bytes) {
        return true;
    }
    if let Some(old) = slot_buf.take() {
        unsafe {
            (blitter.fx.destroy_buffer)(blitter.dev, old.buffer, 0);
            (blitter.fx.free_mem)(blitter.dev, old.memory, 0);
        }
    }
    let cap = min_bytes.next_power_of_two().max(4096);
    let Some((buffer, memory, mapped)) = blitter.buffer(cap, usage) else {
        return false;
    };
    *slot_buf = Some(HostBuf {
        buffer,
        memory,
        mapped,
        capacity: cap,
    });
    true
}

impl Blitter {
    /// Syncs dirty `EguiTextureCache` entries and builds/uploads per-slot vertex/index
    /// buffers for `layer` before the render pass begins.
    pub(super) fn prepare_egui(
        &mut self,
        layer: &EguiLayer,
        layer_rev: u64,
        cache: &EguiTextureCache,
        size: (u32, u32),
    ) -> bool {
        let slot = self.slot;
        let Some(mut egui) = self.egui.take() else {
            return false;
        };
        let ok = self.prepare_egui_inner(&mut egui, slot, layer, layer_rev, cache, size);
        self.egui = Some(egui);
        ok
    }

    fn prepare_egui_inner(
        &self,
        egui: &mut VulkanEgui,
        slot: usize,
        layer: &EguiLayer,
        layer_rev: u64,
        cache: &EguiTextureCache,
        size: (u32, u32),
    ) -> bool {
        let Some(g) = self.gfx.as_ref() else {
            return false;
        };

        let cache_id = cache.id();

        // 1. Retire textures removed from this cache (leaving other caches warm in VRAM).
        let stale: Vec<(u64, egui::TextureId)> = egui
            .textures
            .keys()
            .copied()
            .filter(|&(cid, id)| cid == cache_id && cache.get(&id).is_none())
            .collect();
        for key in stale {
            if let Some(old) = egui.textures.remove(&key) {
                egui.retired[slot].push(RetiredTex {
                    image: old.image,
                    mem: old.mem,
                    view: old.view,
                    set: old.set,
                });
            }
        }

        // 2. Identify new or updated textures and allocate/recreate VkImages as needed.
        egui.pending_uploads.clear();
        let mut dirty_ids: Vec<(egui::TextureId, u32, u32, usize)> = Vec::new();
        let mut total_bytes: usize = 0;
        for (&id, c) in cache.iter() {
            if c.width == 0 || c.height == 0 {
                continue;
            }
            let bytes = (c.width as usize)
                .saturating_mul(c.height as usize)
                .saturating_mul(4);
            if c.rgba.len() < bytes {
                continue;
            }
            let linear = c.options.magnification != egui::TextureFilter::Nearest;
            let tex_key = (cache_id, id);
            let up_to_date = egui.textures.get(&tex_key).is_some_and(|t| {
                t.rev == c.rev && t.width == c.width && t.height == c.height && t.linear == linear
            });
            if up_to_date {
                continue;
            }
            let need_alloc = egui
                .textures
                .get(&tex_key)
                .is_none_or(|t| t.width != c.width || t.height != c.height || t.linear != linear);
            if need_alloc {
                if let Some(old) = egui.textures.remove(&tex_key) {
                    egui.retired[slot].push(RetiredTex {
                        image: old.image,
                        mem: old.mem,
                        view: old.view,
                        set: old.set,
                    });
                }
                let Some((image, mem)) =
                    self.image_fmt(c.width, c.height, R8G8B8A8_UNORM, 0x2 | 0x4)
                else {
                    continue;
                };
                let Some((view, set)) = egui.alloc_tex_set(self.dev, g, image, linear) else {
                    unsafe {
                        (self.fx.destroy_image)(self.dev, image, 0);
                        (self.fx.free_mem)(self.dev, mem, 0);
                    }
                    continue;
                };
                egui.textures.insert(
                    tex_key,
                    VkEguiTex {
                        width: c.width,
                        height: c.height,
                        rev: 0,
                        linear,
                        image,
                        mem,
                        view,
                        set,
                        layout: UNDEFINED,
                    },
                );
            }
            dirty_ids.push((id, c.width, c.height, bytes));
            total_bytes = total_bytes.saturating_add(bytes);
        }

        if total_bytes > 0
            && ensure_host_buf(
                self,
                &mut egui.upload_stage[slot],
                total_bytes,
                VK_BUFFER_USAGE_TRANSFER_SRC,
            )
        {
            let dst_base = egui.upload_stage[slot]
                .as_ref()
                .expect("upload_stage")
                .mapped;
            let mut off: usize = 0;
            for (id, w, h, bytes) in dirty_ids {
                if let (Some(c), Some(t)) = (cache.get(&id), egui.textures.get_mut(&(cache_id, id)))
                {
                    unsafe {
                        std::ptr::copy_nonoverlapping(c.rgba.as_ptr(), dst_base.add(off), bytes)
                    };
                    t.rev = c.rev;
                    egui.pending_uploads.push(PendingUpload {
                        cache_id,
                        tex_id: id,
                        width: w,
                        height: h,
                        offset: off as u64,
                    });
                    off += bytes;
                }
            }
        }

        // 3. Build and upload vertex/index buffers only when `cache_id`, `layer_rev`, or `size` changed.
        let key = (cache_id, layer_rev, size.0, size.1);
        let hit = layer_rev != 0
            && egui.slot_key[slot] == key
            && egui.vb[slot].is_some()
            && egui.ib[slot].is_some();
        if !hit {
            build_batches(
                layer,
                size,
                &mut egui.verts_scratch,
                &mut egui.idxs_scratch,
                &mut egui.slot_batches[slot],
            );
            if egui.slot_batches[slot].is_empty() {
                egui.slot_key[slot] = key;
                return true;
            }
            let vb_bytes = egui.verts_scratch.len() * std::mem::size_of::<EguiVertex>();
            let ib_bytes = egui.idxs_scratch.len() * std::mem::size_of::<u32>();
            if !ensure_host_buf(
                self,
                &mut egui.vb[slot],
                vb_bytes,
                VK_BUFFER_USAGE_VERTEX_BUFFER,
            ) || !ensure_host_buf(
                self,
                &mut egui.ib[slot],
                ib_bytes,
                VK_BUFFER_USAGE_INDEX_BUFFER,
            ) {
                egui.slot_batches[slot].clear();
                egui.slot_key[slot] = (0, 0, 0, 0);
                return false;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(
                    egui.verts_scratch.as_ptr() as *const u8,
                    egui.vb[slot].as_ref().expect("vb").mapped,
                    vb_bytes,
                );
                std::ptr::copy_nonoverlapping(
                    egui.idxs_scratch.as_ptr() as *const u8,
                    egui.ib[slot].as_ref().expect("ib").mapped,
                    ib_bytes,
                );
            }
            egui.slot_key[slot] = key;
        }
        true
    }

    /// Records pre-render-pass texture uploads for any dirty `EguiTextureCache` entries.
    pub(super) fn record_egui_uploads(&mut self, cmd: usize, slot: usize) {
        let Some(egui) = self.egui.as_mut() else {
            return;
        };
        if egui.pending_uploads.is_empty() {
            return;
        }
        let Some(stage_buf) = egui.upload_stage[slot].as_ref().map(|b| b.buffer) else {
            egui.pending_uploads.clear();
            return;
        };
        let bar = |image, old, new, src_acc, dst_acc| ImageBarrier {
            s_type: 45,
            next: 0,
            src_access: src_acc,
            dst_access: dst_acc,
            old_layout: old,
            new_layout: new,
            src_family: IGNORED,
            dst_family: IGNORED,
            image,
            aspect: 1,
            base_mip: 0,
            mips: 1,
            base_layer: 0,
            layers: 1,
        };
        self.barriers_scratch.clear();
        for u in &egui.pending_uploads {
            if let Some(t) = egui.textures.get(&(u.cache_id, u.tex_id)) {
                let src_acc = if t.layout == SHADER_READ { 0x20 } else { 0 };
                self.barriers_scratch
                    .push(bar(t.image, t.layout, TRANSFER_DST, src_acc, 0x1000));
            }
        }
        unsafe {
            if !self.barriers_scratch.is_empty() {
                (self.fx.barrier)(
                    cmd,
                    0x80 | 0x1,
                    0x1000,
                    0,
                    0,
                    0,
                    0,
                    0,
                    self.barriers_scratch.len() as u32,
                    self.barriers_scratch.as_ptr(),
                );
            }
            self.barriers_scratch.clear();
            for u in egui.pending_uploads.drain(..) {
                if let Some(t) = egui.textures.get_mut(&(u.cache_id, u.tex_id)) {
                    let region = BufferImageCopy {
                        offset: u.offset,
                        row_length: 0,
                        image_height: 0,
                        sub: [1, 0, 0, 1],
                        offset3: [0; 3],
                        extent: [u.width, u.height, 1],
                    };
                    (self.fx.copy_to_image)(cmd, stage_buf, t.image, TRANSFER_DST, 1, &region);
                    t.layout = SHADER_READ;
                    self.barriers_scratch.push(bar(
                        t.image,
                        TRANSFER_DST,
                        SHADER_READ,
                        0x1000,
                        0x20,
                    ));
                }
            }
            if !self.barriers_scratch.is_empty() {
                (self.fx.barrier)(
                    cmd,
                    0x1000,
                    0x80,
                    0,
                    0,
                    0,
                    0,
                    0,
                    self.barriers_scratch.len() as u32,
                    self.barriers_scratch.as_ptr(),
                );
            }
        }
    }

    /// Draws the prepared `EguiLayer` batches inside the active Vulkan render pass.
    pub(super) fn record_egui_draw(
        &mut self,
        cmd: usize,
        slot: usize,
        target_format: u32,
        pass: u64,
        size: (u32, u32),
    ) {
        let (Some(g), Some(egui)) = (self.gfx.as_ref(), self.egui.as_mut()) else {
            return;
        };
        if egui.slot_batches[slot].is_empty() {
            return;
        }
        let (Some(vb_buf), Some(ib_buf)) = (
            egui.vb[slot].as_ref().map(|b| b.buffer),
            egui.ib[slot].as_ref().map(|b| b.buffer),
        ) else {
            return;
        };
        let Some(pipe) = egui.pipeline_for(self.dev, g, target_format, pass) else {
            return;
        };
        let cache_id = egui.slot_key[slot].0;
        let screen_size = [size.0 as f32, size.1 as f32];
        let zero_off = 0u64;
        unsafe {
            (g.f.bind_pipeline)(cmd, 0, pipe);
            (g.f.push_raw)(
                cmd,
                egui.pipeline_layout,
                0x1,
                0,
                8,
                screen_size.as_ptr().cast::<c_void>(),
            );
            (g.f.bind_vertex_buffers)(cmd, 0, 1, &vb_buf, &zero_off);
            (g.f.bind_index_buffer)(cmd, ib_buf, 0, VK_INDEX_TYPE_UINT32);
            let mut last_scissor: Option<[u32; 4]> = None;
            let mut last_tex: Option<egui::TextureId> = None;
            for batch in &egui.slot_batches[slot] {
                let Some(tex) = egui
                    .textures
                    .get(&(cache_id, batch.tex_id))
                    .filter(|t| t.layout == SHADER_READ)
                else {
                    continue;
                };
                if last_scissor != Some(batch.scissor) {
                    (g.f.set_scissor)(cmd, 0, 1, &batch.scissor);
                    last_scissor = Some(batch.scissor);
                }
                if last_tex != Some(batch.tex_id) {
                    (g.f.bind_sets)(cmd, 0, egui.pipeline_layout, 0, 1, &tex.set, 0, 0);
                    last_tex = Some(batch.tex_id);
                }
                (g.f.draw_indexed)(cmd, batch.index_count, 1, batch.index_start, 0, 0);
            }
        }
    }
}
