//! Full-GPU Vulkan graphics pipeline, render pass, descriptors, and overlay texture.

use super::*;

/// Cached compatible render passes and pipelines for a single swapchain `VkFormat`.
///
/// Per the Vulkan spec, `clear_pass` (`LOAD_OP_CLEAR`), `dont_care_pass`
/// (`LOAD_OP_DONT_CARE`), and `load_pass` (`LOAD_OP_LOAD`) are render-pass compatible
/// because they differ only in `loadOp`, so all three share `opaque_pipe`, `blend_pipe`,
/// `VulkanEgui` pipelines, and framebuffers.
#[derive(Clone, Copy)]
pub(super) struct FormatPasses {
    pub(super) clear_pass: u64,
    pub(super) dont_care_pass: u64,
    pub(super) load_pass: u64,
    pub(super) opaque_pipe: u64,
    pub(super) blend_pipe: u64,
}

/// Shared Vulkan graphics state for full-GPU pane + overlay compositing.
pub(super) struct Gfx {
    pub(super) f: GfxFns,
    pub(super) sampler: u64,
    pub(super) set_layout: u64,
    pub(super) desc_pool: u64,
    pub(super) pipeline_layout: u64,
    pub(super) vert: u64,
    pub(super) frag: u64,
    /// target VkFormat -> compatible clear / dont_care render passes and pipelines.
    pub(super) passes: HashMap<u32, FormatPasses>,
    /// (target_image, w, h, target_format) -> (image_view, framebuffer).
    pub(super) targets: HashMap<(u64, u32, u32, u32), (u64, u64)>,
    /// Cached GPU texture for the active UI overlay (uploaded only when revision changes).
    pub(super) overlay: Option<OverlayTex>,
}

pub(super) struct OverlayTex {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) image: u64,
    pub(super) image_mem: u64,
    pub(super) view: u64,
    pub(super) set: u64,
    pub(super) buffers: [(u64, u64, *mut u8); FRAMES],
    pub(super) layout: u32,
    /// Last uploaded overlay revision (or pointer identity when rev == 0).
    pub(super) uploaded_key: (u64, usize),
}

impl Gfx {
    pub(super) fn new(dev: usize, d: &impl Fn(&CStr) -> Pfn) -> Option<Gfx> {
        let f = GfxFns::load(d)?;
        let mut g = Gfx {
            f,
            sampler: 0,
            set_layout: 0,
            desc_pool: 0,
            pipeline_layout: 0,
            vert: 0,
            frag: 0,
            passes: HashMap::new(),
            targets: HashMap::new(),
            overlay: None,
        };
        let ok = (|| {
            let si = SamplerInfo {
                s_type: 31,
                next: 0,
                flags: 0,
                mag: 1, // LINEAR
                min: 1, // LINEAR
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
            // SAFETY: `dev` is a live Vulkan device, `si` is valid for this call, and `g.sampler` receives the created handle.
            if unsafe { (g.f.create_sampler)(dev, &si, 0, &mut g.sampler) } != 0 {
                return false;
            }
            let bindings = [
                Binding {
                    binding: 0,
                    desc_type: 2,
                    count: 1,
                    stages: 0x10,
                    samplers: 0,
                }, // SAMPLED_IMAGE
                Binding {
                    binding: 1,
                    desc_type: 0,
                    count: 1,
                    stages: 0x10,
                    samplers: 0,
                }, // SAMPLER
            ];
            let sli = SetLayoutInfo {
                s_type: 32,
                next: 0,
                flags: 0,
                count: 2,
                bindings: bindings.as_ptr(),
            };
            // SAFETY: `dev` is a live Vulkan device and `sli` points to `bindings` live on the stack for this call.
            if unsafe { (g.f.create_set_layout)(dev, &sli, 0, &mut g.set_layout) } != 0 {
                return false;
            }
            let sizes: [[u32; 2]; 2] = [[2, MAX_DESC_SETS], [0, MAX_DESC_SETS]];
            // flags = 0x1 (FREE_DESCRIPTOR_SET) so dropped panes recycle descriptor sets.
            let dpi = DescPoolInfo {
                s_type: 33,
                next: 0,
                flags: 1,
                max_sets: MAX_DESC_SETS,
                size_count: 2,
                sizes: sizes.as_ptr(),
            };
            // SAFETY: `dev` is a live Vulkan device and `dpi` points to `sizes` live on the stack for this call.
            if unsafe { (g.f.create_desc_pool)(dev, &dpi, 0, &mut g.desc_pool) } != 0 {
                return false;
            }
            let push_range: [u32; 3] = [0x1 | 0x10, 0, std::mem::size_of::<Push>() as u32];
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
            if unsafe { (g.f.create_pipeline_layout)(dev, &pli, 0, &mut g.pipeline_layout) } != 0 {
                return false;
            }
            let vi = ShaderInfo {
                s_type: 16,
                next: 0,
                flags: 0,
                size: std::mem::size_of_val(&COMPOSITOR_VERT),
                code: COMPOSITOR_VERT.as_ptr(),
            };
            // SAFETY: `dev` is a live Vulkan device and `COMPOSITOR_VERT` is a valid static SPIR-V slice.
            if unsafe { (g.f.create_shader)(dev, &vi, 0, &mut g.vert) } != 0 {
                return false;
            }
            let fi = ShaderInfo {
                s_type: 16,
                next: 0,
                flags: 0,
                size: std::mem::size_of_val(&COMPOSITOR_FRAG),
                code: COMPOSITOR_FRAG.as_ptr(),
            };
            // SAFETY: `dev` is a live Vulkan device and `COMPOSITOR_FRAG` is a valid static SPIR-V slice.
            unsafe { (g.f.create_shader)(dev, &fi, 0, &mut g.frag) == 0 }
        })();
        if ok {
            Some(g)
        } else {
            g.destroy(dev, None);
            None
        }
    }

    pub(super) fn alloc_image_set(
        &self,
        dev: usize,
        image: u64,
        format: u32,
    ) -> Option<(u64, u64)> {
        self.alloc_image_set_with(dev, self.desc_pool, image, format, self.sampler)
    }

    pub(super) fn alloc_image_set_with(
        &self,
        dev: usize,
        pool: u64,
        image: u64,
        format: u32,
        sampler: u64,
    ) -> Option<(u64, u64)> {
        let vi = ViewInfo {
            s_type: 15,
            next: 0,
            flags: 0,
            image,
            view_type: 1,
            format,
            components: [0; 4],
            range: [1, 0, 1, 0, 1],
        };
        let mut view = 0u64;
        // SAFETY: `dev` and `image` are valid Vulkan handles and `vi` lives on the stack for this call.
        if unsafe { (self.f.create_view)(dev, &vi, 0, &mut view) } != 0 {
            return None;
        }
        let ai = SetAllocInfo {
            s_type: 34,
            next: 0,
            pool,
            count: 1,
            layouts: &self.set_layout,
        };
        let mut set = 0u64;
        // SAFETY: `dev`, `pool`, and `self.set_layout` are valid Vulkan handles for this call.
        if unsafe { (self.f.alloc_sets)(dev, &ai, &mut set) } != 0 {
            // SAFETY: `view` was just created on `dev` and is unused.
            unsafe { (self.f.destroy_view)(dev, view, 0) };
            return None;
        }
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
        // SAFETY: `dev`, `set`, `view`, `sampler`, and both `ImageDesc` entries are valid for the duration of this call.
        unsafe { (self.f.update_sets)(dev, 2, writes.as_ptr(), 0, 0) };
        Some((view, set))
    }

    pub(super) fn free_image_set(&self, dev: usize, view: u64, set: u64) {
        // SAFETY: Callers wait for any in-flight command buffer referencing `set`/`view` before freeing them on `dev`.
        unsafe {
            if set != 0 {
                let _ = (self.f.free_sets)(dev, self.desc_pool, 1, &set);
            }
            if view != 0 {
                (self.f.destroy_view)(dev, view, 0);
            }
        }
    }

    pub(super) fn pass_for(&mut self, dev: usize, format: u32) -> Option<FormatPasses> {
        if let Some(&p) = self.passes.get(&format) {
            return Some(p);
        }
        let make_pass = |load_op: u32| -> u64 {
            // Attachment: flags=0, format, samples=1, loadOp, storeOp=STORE(0),
            // stencilLoad=DONT_CARE(2), stencilStore=DONT_CARE(1), initial=COLOR_ATT(2), final=COLOR_ATT(2).
            let att: [u32; 9] = [
                0,
                format,
                1,
                load_op,
                0,
                2,
                1,
                COLOR_ATTACHMENT,
                COLOR_ATTACHMENT,
            ];
            let color_ref: [u32; 2] = [0, COLOR_ATTACHMENT];
            let sub = Subpass {
                flags: 0,
                bind_point: 0,
                input_count: 0,
                inputs: 0,
                color_count: 1,
                colors: &color_ref,
                resolve: 0,
                depth: 0,
                preserve_count: 0,
                preserve: 0,
            };
            let rpi = RenderPassInfo {
                s_type: 38,
                next: 0,
                flags: 0,
                attachment_count: 1,
                attachments: &att,
                subpass_count: 1,
                subpasses: &sub,
                dep_count: 0,
                deps: 0,
            };
            let mut pass = 0u64;
            // SAFETY: `dev` is a live Vulkan device and `rpi` / `att` / `sub` / `color_ref` live on the stack for this call.
            if unsafe { (self.f.create_render_pass)(dev, &rpi, 0, &mut pass) } == 0 {
                pass
            } else {
                0
            }
        };
        let clear_pass = make_pass(1); // VK_ATTACHMENT_LOAD_OP_CLEAR
        if clear_pass == 0 {
            return None;
        }
        let dont_care_pass = make_pass(2); // VK_ATTACHMENT_LOAD_OP_DONT_CARE
        if dont_care_pass == 0 {
            // SAFETY: `clear_pass` was just created on `dev` and is unused.
            unsafe { (self.f.destroy_render_pass)(dev, clear_pass, 0) };
            return None;
        }
        let load_pass = make_pass(0); // VK_ATTACHMENT_LOAD_OP_LOAD
        if load_pass == 0 {
            // SAFETY: Both render passes were just created on `dev` and are unused.
            unsafe {
                (self.f.destroy_render_pass)(dev, dont_care_pass, 0);
                (self.f.destroy_render_pass)(dev, clear_pass, 0);
            }
            return None;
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
        let vertex = VertexInput {
            s_type: 19,
            next: 0,
            flags: 0,
            binding_count: 0,
            bindings: 0,
            attribute_count: 0,
            attributes: 0,
        };
        let assembly = InputAssembly {
            s_type: 20,
            next: 0,
            flags: 0,
            topology: 4,
            restart: 0,
        }; // TRIANGLE_STRIP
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

        // Opaque pipeline for game panes; premultiplied-alpha pipeline for UI overlay.
        let opaque_att: [u32; 8] = [0, 1, 0, 0, 1, 0, 0, 0xF];
        let blend_att: [u32; 8] = [1, 1, 7, 0, 1, 7, 0, 0xF]; // ONE, ONE_MINUS_SRC_ALPHA, ADD
        let opaque_blend = BlendState {
            s_type: 26,
            next: 0,
            flags: 0,
            logic_enable: 0,
            logic_op: 0,
            count: 1,
            attachments: &opaque_att,
            constants: [0.0; 4],
        };
        let alpha_blend = BlendState {
            s_type: 26,
            next: 0,
            flags: 0,
            logic_enable: 0,
            logic_op: 0,
            count: 1,
            attachments: &blend_att,
            constants: [0.0; 4],
        };

        let make_pipe = |blend: &BlendState| -> u64 {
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
                blend,
                dynamic: &dynamic,
                layout: self.pipeline_layout,
                pass: clear_pass,
                subpass: 0,
                base: 0,
                base_index: -1,
            };
            let mut pipe = 0u64;
            // SAFETY: `dev`, `self.pipeline_layout`, `clear_pass`, shaders, and all referenced state structs are valid for this call.
            if unsafe { (self.f.create_pipelines)(dev, 0, 1, &pi, 0, &mut pipe) } == 0 {
                pipe
            } else {
                0
            }
        };
        let opaque = make_pipe(&opaque_blend);
        let blended = make_pipe(&alpha_blend);
        if opaque == 0 || blended == 0 {
            // SAFETY: These pipelines and render passes were just created on `dev` and are not referenced by any command buffer.
            unsafe {
                if opaque != 0 {
                    (self.f.destroy_pipeline)(dev, opaque, 0);
                }
                if blended != 0 {
                    (self.f.destroy_pipeline)(dev, blended, 0);
                }
                (self.f.destroy_render_pass)(dev, load_pass, 0);
                (self.f.destroy_render_pass)(dev, dont_care_pass, 0);
                (self.f.destroy_render_pass)(dev, clear_pass, 0);
            }
            return None;
        }
        let entry = FormatPasses {
            clear_pass,
            dont_care_pass,
            load_pass,
            opaque_pipe: opaque,
            blend_pipe: blended,
        };
        self.passes.insert(format, entry);
        Some(entry)
    }

    pub(super) fn framebuffer_for(
        &mut self,
        dev: usize,
        target: u64,
        size: (u32, u32),
        format: u32,
        pass: u64,
    ) -> Option<u64> {
        let key = (target, size.0, size.1, format);
        if let Some(&(_, fb)) = self.targets.get(&key) {
            return Some(fb);
        }
        let vi = ViewInfo {
            s_type: 15,
            next: 0,
            flags: 0,
            image: target,
            view_type: 1,
            format,
            components: [0; 4],
            range: [1, 0, 1, 0, 1],
        };
        let mut view = 0u64;
        // SAFETY: `dev` and `target` are valid Vulkan handles and `vi` lives on the stack for this call.
        if unsafe { (self.f.create_view)(dev, &vi, 0, &mut view) } != 0 {
            return None;
        }
        let fbi = FramebufferInfo {
            s_type: 37,
            next: 0,
            flags: 0,
            pass,
            count: 1,
            attachments: &view,
            width: size.0,
            height: size.1,
            layers: 1,
        };
        let mut fb = 0u64;
        // SAFETY: `dev`, `pass`, and `view` are valid Vulkan handles for the duration of this call.
        if unsafe { (self.f.create_framebuffer)(dev, &fbi, 0, &mut fb) } != 0 {
            // SAFETY: `view` was just created on `dev` and is unused.
            unsafe { (self.f.destroy_view)(dev, view, 0) };
            return None;
        }
        self.targets.insert(key, (view, fb));
        Some(fb)
    }

    pub(super) fn clear_targets(&mut self, dev: usize) {
        for (_, (view, fb)) in self.targets.drain() {
            // SAFETY: Callers wait for all in-flight work before clearing swapchain targets.
            unsafe {
                (self.f.destroy_framebuffer)(dev, fb, 0);
                (self.f.destroy_view)(dev, view, 0);
            }
        }
    }

    pub(super) fn drop_overlay(&mut self, dev: usize, fx: &DeviceFns) {
        if let Some(ov) = self.overlay.take() {
            self.free_image_set(dev, ov.view, ov.set);
            // SAFETY: Callers wait for all in-flight command buffers before dropping the overlay resources.
            unsafe {
                (fx.destroy_image)(dev, ov.image, 0);
                (fx.free_mem)(dev, ov.image_mem, 0);
                for (buf, mem, _) in ov.buffers {
                    (fx.destroy_buffer)(dev, buf, 0);
                    (fx.free_mem)(dev, mem, 0);
                }
            }
        }
    }

    pub(super) fn destroy(mut self, dev: usize, fx: Option<&DeviceFns>) {
        if let Some(fx) = fx {
            self.drop_overlay(dev, fx);
        }
        self.clear_targets(dev);
        // SAFETY: Called only after `Blitter::wait`/`device_idle` or during failed init before any submission uses these handles.
        unsafe {
            for (_, p) in self.passes.drain() {
                (self.f.destroy_pipeline)(dev, p.blend_pipe, 0);
                (self.f.destroy_pipeline)(dev, p.opaque_pipe, 0);
                (self.f.destroy_render_pass)(dev, p.load_pass, 0);
                (self.f.destroy_render_pass)(dev, p.dont_care_pass, 0);
                (self.f.destroy_render_pass)(dev, p.clear_pass, 0);
            }
            if self.frag != 0 {
                (self.f.destroy_shader)(dev, self.frag, 0);
            }
            if self.vert != 0 {
                (self.f.destroy_shader)(dev, self.vert, 0);
            }
            if self.pipeline_layout != 0 {
                (self.f.destroy_pipeline_layout)(dev, self.pipeline_layout, 0);
            }
            if self.desc_pool != 0 {
                (self.f.destroy_desc_pool)(dev, self.desc_pool, 0);
            }
            if self.set_layout != 0 {
                (self.f.destroy_set_layout)(dev, self.set_layout, 0);
            }
            if self.sampler != 0 {
                (self.f.destroy_sampler)(dev, self.sampler, 0);
            }
        }
    }
}
