//! Native Vulkan `egui` mesh & texture renderer for the Linux/SteamOS GPU compositor.
//!
//! Renders tessellated `EguiLayer` triangles directly inside `Blitter`'s single Vulkan render
//! pass using per-slot dynamic vertex/index buffers, coalesced draw batches, and a persistent
//! `VkImage` texture cache synced from `EguiTextureCache` — eliminating CPU software
//! rasterization, full-screen BGRA->RGBA swizzling, and full-screen VRAM uploads.

use std::collections::HashMap;
use std::ffi::c_void;

use peerparty_vk_proto::vk_ffi::{
    VK_BUFFER_USAGE_INDEX_BUFFER_BIT as VK_BUFFER_USAGE_INDEX_BUFFER,
    VK_BUFFER_USAGE_TRANSFER_SRC_BIT as VK_BUFFER_USAGE_TRANSFER_SRC,
    VK_BUFFER_USAGE_VERTEX_BUFFER_BIT as VK_BUFFER_USAGE_VERTEX_BUFFER, VK_INDEX_TYPE_UINT32,
    VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
};

use super::super::gpu_egui::{
    EguiDrawBatch, EguiLayer, EguiTextureCache, EguiVertex, build_egui_batches, egui_mesh_cache_hit,
};
use super::super::vkblit_shaders::{EGUI_FRAG, EGUI_VERT};
use super::Blitter;
use super::ffi::*;
use super::gfx::Gfx;

/// Dedicated descriptor pool capacity for egui textures (font atlas, covers, icons).
const EGUI_MAX_DESC_SETS: u32 = 256;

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
    uploaded: bool,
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
    slot_batches: [Vec<EguiDrawBatch>; FRAMES],
    /// `(cache_id, layer_rev, width, height)` cached in each swapchain frame slot.
    slot_key: [(u64, u64, u32, u32); FRAMES],
    /// Recent `(cache_id, cache_rev)` pairs from completed texture sync passes (MRU at index 0).
    synced_tex_state: [Option<(u64, u64)>; 4],
    verts_scratch: Vec<EguiVertex>,
    idxs_scratch: Vec<u32>,
    dirty_ids_scratch: Vec<(egui::TextureId, u32, u32, usize)>,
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
            synced_tex_state: [None; 4],
            verts_scratch: Vec::new(),
            idxs_scratch: Vec::new(),
            dirty_ids_scratch: Vec::new(),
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
            // SAFETY: `dev` is a live Vulkan device and `si` is valid for the duration of this call.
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
            // SAFETY: `dev` is a live Vulkan device and `dpi` points to `sizes` on the stack for this call.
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
            // SAFETY: `dev` is a live Vulkan device and `g.set_layout` / `push_range` remain valid for this call.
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
            // SAFETY: `dev` is a live Vulkan device and `EGUI_VERT` is a valid static SPIR-V slice.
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
            // SAFETY: `dev` is a live Vulkan device and `EGUI_FRAG` is a valid static SPIR-V slice.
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
        let sampler = if linear {
            self.linear_sampler
        } else {
            self.nearest_sampler
        };
        g.alloc_image_set_with(dev, self.desc_pool, image, R8G8B8A8_UNORM, sampler)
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
        // SAFETY: `dev`, `self.pipeline_layout`, `pass`, shaders, and all referenced pipeline state structs are valid for this call.
        if unsafe { (g.f.create_pipelines)(dev, 0, 1, &pi, 0, &mut pipe) } != 0 || pipe == 0 {
            return None;
        }
        self.pipelines.insert(format, pipe);
        Some(pipe)
    }

    fn abort_pending_uploads(&mut self) {
        for u in self.pending_uploads.drain(..) {
            if let Some(t) = self.textures.get_mut(&(u.cache_id, u.tex_id)) {
                t.uploaded = false;
                t.rev = 0;
            }
        }
        self.synced_tex_state = [None; 4];
    }

    fn is_tex_cache_synced(&mut self, cache_id: u64, cache_rev: u64) -> bool {
        let Some(pos) = self
            .synced_tex_state
            .iter()
            .position(|entry| *entry == Some((cache_id, cache_rev)))
        else {
            return false;
        };
        if let Some(prefix) = self.synced_tex_state.get_mut(..=pos) {
            prefix.rotate_right(1);
        }
        true
    }

    fn record_tex_cache_sync(&mut self, cache_id: u64, cache_rev: u64, ok: bool) {
        if !ok {
            for entry in &mut self.synced_tex_state {
                if entry.is_some_and(|(cid, _)| cid == cache_id) {
                    *entry = None;
                }
            }
            return;
        }
        if let Some(pos) = self
            .synced_tex_state
            .iter()
            .position(|entry| entry.is_some_and(|(cid, _)| cid == cache_id))
        {
            if let Some(prefix) = self.synced_tex_state.get_mut(..=pos) {
                prefix.rotate_right(1);
            }
        } else {
            self.synced_tex_state.rotate_right(1);
        }
        if let Some(first) = self.synced_tex_state.first_mut() {
            *first = Some((cache_id, cache_rev));
        }
    }

    pub(super) fn finish_slot(&mut self, slot: usize, dev: usize, fx: &DeviceFns, g: &Gfx) {
        let Some(retired) = self.retired.get_mut(slot) else {
            return;
        };
        for old in retired.drain(..) {
            // SAFETY: Called only after the fence for `slot` has signaled, so no GPU work references these retired resources.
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
                let upload = self.upload_stage.get_mut(s).and_then(Option::take);
                let vb = self.vb.get_mut(s).and_then(Option::take);
                let ib = self.ib.get_mut(s).and_then(Option::take);
                for buf in [upload, vb, ib].into_iter().flatten() {
                    // SAFETY: Called during teardown after waiting for all in-flight submissions.
                    unsafe {
                        (fx.destroy_buffer)(dev, buf.buffer, 0);
                        (fx.free_mem)(dev, buf.memory, 0);
                    }
                }
            }
            for (_, tex) in self.textures.drain() {
                // SAFETY: Called during teardown after waiting for all in-flight submissions.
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
        // SAFETY: Called during teardown after waiting for all in-flight submissions or on failed init.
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
        // SAFETY: Callers ensure `slot_buf` belongs to a frame slot whose fence has signaled before resizing/destroying it.
        unsafe {
            (blitter.fx.destroy_buffer)(blitter.dev, old.buffer, 0);
            (blitter.fx.free_mem)(blitter.dev, old.memory, 0);
        }
    }
    let Some(cap) = min_bytes.checked_next_power_of_two().map(|c| c.max(4096)) else {
        return false;
    };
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
        let cache_rev = cache.rev();
        egui.pending_uploads.clear();
        let mut tex_sync_ok = true;

        if !egui.is_tex_cache_synced(cache_id, cache_rev) {
            // 1. Retire textures removed from this cache (leaving other caches warm in VRAM).
            egui.textures.retain(|&(cid, id), old| {
                if cid == cache_id && cache.get(&id).is_none() {
                    if let Some(retired) = egui.retired.get_mut(slot) {
                        retired.push(RetiredTex {
                            image: old.image,
                            mem: old.mem,
                            view: old.view,
                            set: old.set,
                        });
                    }
                    false
                } else {
                    true
                }
            });

            // 2. Identify new or updated textures and allocate/recreate VkImages as needed.
            egui.dirty_ids_scratch.clear();
            let mut total_bytes: usize = 0;
            for (&id, c) in cache.iter() {
                let Some(bytes) = c.byte_len() else {
                    continue;
                };
                let linear = c.uses_linear_filter();
                let tex_key = (cache_id, id);
                let need_alloc = match egui.textures.get(&tex_key) {
                    Some(t)
                        if t.uploaded
                            && t.rev == c.rev
                            && t.width == c.width
                            && t.height == c.height
                            && t.linear == linear =>
                    {
                        continue;
                    }
                    Some(t) => t.width != c.width || t.height != c.height || t.linear != linear,
                    None => true,
                };
                if need_alloc {
                    let Some((image, mem)) =
                        self.image_fmt(c.width, c.height, R8G8B8A8_UNORM, 0x2 | 0x4)
                    else {
                        tex_sync_ok = false;
                        continue;
                    };
                    let Some((view, set)) = egui.alloc_tex_set(self.dev, g, image, linear) else {
                        // SAFETY: `image` and `mem` were just allocated and are unused because descriptor allocation failed.
                        unsafe {
                            (self.fx.destroy_image)(self.dev, image, 0);
                            (self.fx.free_mem)(self.dev, mem, 0);
                        }
                        tex_sync_ok = false;
                        continue;
                    };
                    if let Some(old) = egui.textures.remove(&tex_key)
                        && let Some(retired) = egui.retired.get_mut(slot)
                    {
                        retired.push(RetiredTex {
                            image: old.image,
                            mem: old.mem,
                            view: old.view,
                            set: old.set,
                        });
                    }
                    egui.textures.insert(
                        tex_key,
                        VkEguiTex {
                            width: c.width,
                            height: c.height,
                            rev: 0,
                            uploaded: false,
                            linear,
                            image,
                            mem,
                            view,
                            set,
                            layout: UNDEFINED,
                        },
                    );
                }
                let Some(next_total) = total_bytes.checked_add(bytes) else {
                    egui.dirty_ids_scratch.clear();
                    egui.abort_pending_uploads();
                    return false;
                };
                egui.dirty_ids_scratch.push((id, c.width, c.height, bytes));
                total_bytes = next_total;
            }

            if total_bytes > 0 {
                if let Some(upload_slot) = egui.upload_stage.get_mut(slot)
                    && ensure_host_buf(self, upload_slot, total_bytes, VK_BUFFER_USAGE_TRANSFER_SRC)
                    && let Some(stage) = upload_slot.as_ref()
                {
                    let dst_base = stage.mapped;
                    let mut off: usize = 0;
                    for (id, w, h, bytes) in egui.dirty_ids_scratch.drain(..) {
                        if let (Some(c), Some(t)) =
                            (cache.get(&id), egui.textures.get_mut(&(cache_id, id)))
                        {
                            // SAFETY: `upload_stage[slot]` is sized for `total_bytes`, `off + bytes <= total_bytes`, and `c.rgba` has at least `bytes`.
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    c.rgba.as_ptr(),
                                    dst_base.add(off),
                                    bytes,
                                );
                            }
                            t.rev = c.rev;
                            t.uploaded = true;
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
                } else {
                    tex_sync_ok = false;
                }
            }
        }

        // 3. Build and upload vertex/index buffers only when `cache_id`, `layer_rev`, or `size` changed.
        let key = (cache_id, layer_rev, size.0, size.1);
        let (Some(slot_key), Some(slot_batches), Some(vb_slot), Some(ib_slot)) = (
            egui.slot_key.get_mut(slot),
            egui.slot_batches.get_mut(slot),
            egui.vb.get_mut(slot),
            egui.ib.get_mut(slot),
        ) else {
            egui.abort_pending_uploads();
            return false;
        };
        let hit = egui_mesh_cache_hit(
            layer_rev,
            slot_key,
            &key,
            vb_slot.is_some() && ib_slot.is_some(),
        );
        if !hit {
            build_egui_batches(
                layer,
                size,
                &mut egui.verts_scratch,
                &mut egui.idxs_scratch,
                slot_batches,
            );
            if slot_batches.is_empty() {
                *slot_key = key;
                egui.record_tex_cache_sync(cache_id, cache_rev, tex_sync_ok);
                return true;
            }
            let vb_bytes = egui.verts_scratch.len() * std::mem::size_of::<EguiVertex>();
            let ib_bytes = egui.idxs_scratch.len() * std::mem::size_of::<u32>();
            if !ensure_host_buf(self, vb_slot, vb_bytes, VK_BUFFER_USAGE_VERTEX_BUFFER)
                || !ensure_host_buf(self, ib_slot, ib_bytes, VK_BUFFER_USAGE_INDEX_BUFFER)
            {
                slot_batches.clear();
                *slot_key = (0, 0, 0, 0);
                egui.abort_pending_uploads();
                return false;
            }
            let (Some(vb), Some(ib)) = (vb_slot.as_ref(), ib_slot.as_ref()) else {
                slot_batches.clear();
                *slot_key = (0, 0, 0, 0);
                egui.abort_pending_uploads();
                return false;
            };
            // SAFETY: `vb[slot]` and `ib[slot]` are persistently mapped buffers allocated for at least `vb_bytes` and `ib_bytes`.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    egui.verts_scratch.as_ptr() as *const u8,
                    vb.mapped,
                    vb_bytes,
                );
                std::ptr::copy_nonoverlapping(
                    egui.idxs_scratch.as_ptr() as *const u8,
                    ib.mapped,
                    ib_bytes,
                );
            }
            *slot_key = key;
        }
        egui.record_tex_cache_sync(cache_id, cache_rev, tex_sync_ok);
        true
    }

    /// Pushes pre-copy barriers for dirty `EguiTextureCache` entries into
    /// `self.barriers_scratch` and returns the staging buffer handle when copies are queued.
    pub(super) fn push_egui_pre_barriers(&mut self, slot: usize) -> Option<u64> {
        let egui = self.egui.as_mut()?;
        if egui.pending_uploads.is_empty() {
            return None;
        }
        let Some(stage_buf) = egui
            .upload_stage
            .get(slot)
            .and_then(Option::as_ref)
            .map(|b| b.buffer)
        else {
            egui.pending_uploads.clear();
            return None;
        };
        for u in &egui.pending_uploads {
            if let Some(t) = egui.textures.get(&(u.cache_id, u.tex_id)) {
                let src_acc = if t.layout == SHADER_READ { 0x20 } else { 0 };
                self.barriers_scratch.push(image_barrier(
                    t.image,
                    t.layout,
                    TRANSFER_DST,
                    src_acc,
                    0x1000,
                ));
            }
        }
        Some(stage_buf)
    }

    /// Issues `vkCmdCopyBufferToImage` for all queued `EguiTextureCache` uploads and appends
    /// their post-copy `TRANSFER_DST -> SHADER_READ` barriers to `self.barriers_scratch`.
    ///
    /// # Safety
    ///
    /// `cmd` must be in the recording state after the pre-copy barrier for the queued egui
    /// textures has been recorded, and `stage_buf` must be the live buffer returned by
    /// `push_egui_pre_barriers`.
    pub(super) unsafe fn record_egui_copies_and_post_barriers(
        &mut self,
        cmd: usize,
        stage_buf: u64,
    ) {
        let Some(egui) = self.egui.as_mut() else {
            return;
        };
        for u in egui.pending_uploads.drain(..) {
            if let Some(t) = egui.textures.get_mut(&(u.cache_id, u.tex_id)) {
                let region = BufferImageCopy::color_2d(u.offset, 0, 0, u.width, u.height);
                // SAFETY: Caller guarantees `cmd` is recording after the pre-copy barrier and `stage_buf` matches `egui.upload_stage`.
                unsafe {
                    (self.fx.copy_to_image)(cmd, stage_buf, t.image, TRANSFER_DST, 1, &region);
                }
                t.layout = SHADER_READ;
                self.barriers_scratch.push(image_barrier(
                    t.image,
                    TRANSFER_DST,
                    SHADER_READ,
                    0x1000,
                    0x20,
                ));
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
        if egui.slot_batches.get(slot).is_none_or(Vec::is_empty) {
            return;
        }
        let (Some(vb_buf), Some(ib_buf)) = (
            egui.vb.get(slot).and_then(Option::as_ref).map(|b| b.buffer),
            egui.ib.get(slot).and_then(Option::as_ref).map(|b| b.buffer),
        ) else {
            return;
        };
        let Some(pipe) = egui.pipeline_for(self.dev, g, target_format, pass) else {
            return;
        };
        let Some(slot_batches) = egui.slot_batches.get(slot) else {
            return;
        };
        let Some(slot_key) = egui.slot_key.get(slot) else {
            return;
        };
        let cache_id = slot_key.0;
        let screen_size = [size.0 as f32, size.1 as f32];
        let zero_off = 0u64;
        // SAFETY: `cmd` is inside an active compatible render pass, and `pipe`, `vb_buf`, `ib_buf`, descriptor sets, and push data are all live.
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
            let mut last_lookup: Option<(egui::TextureId, Option<u64>)> = None;
            for batch in slot_batches {
                let tex_set = match last_lookup {
                    Some((id, set)) if id == batch.tex_id => set,
                    _ => {
                        let set = egui
                            .textures
                            .get(&(cache_id, batch.tex_id))
                            .filter(|t| t.layout == SHADER_READ)
                            .map(|t| t.set);
                        last_lookup = Some((batch.tex_id, set));
                        set
                    }
                };
                let Some(set) = tex_set else {
                    continue;
                };
                let scissor = batch.scissor.to_vk();
                if last_scissor != Some(scissor) {
                    (g.f.set_scissor)(cmd, 0, 1, &scissor);
                    last_scissor = Some(scissor);
                }
                if last_tex != Some(batch.tex_id) {
                    (g.f.bind_sets)(cmd, 0, egui.pipeline_layout, 0, 1, &set, 0, 0);
                    last_tex = Some(batch.tex_id);
                }
                (g.f.draw_indexed)(cmd, batch.index_count, 1, batch.index_start, 0, 0);
            }
        }
    }
}
