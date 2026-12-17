//! Vulkan overlay rendering pipeline, swapchain target management, and command rings.

use super::*;

/// Whether a swap chain format is sRGB-encoded (the texture is then read as sRGB too, so
/// the overlay's colours come out as they were drawn).
pub(super) fn srgb(format: u32) -> bool {
    matches!(format, 29 | 36 | 43 | 50 | 57)
}

/// How a swap chain's images take the frame's (sRGB-encoded) pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Encoding {
    /// As they are (or through the texture's sRGB view, for an sRGB format).
    Plain,
    /// R16G16B16A16_SFLOAT: scRGB, linear light where 1.0 is 80 nits.
    ScRgb,
    /// A2B10G10R10 / A2R10G10B10 in HDR10_ST2084: PQ-encoded BT.2020.
    Pq,
}

/// A swap chain's `Encoding`, from its `VkFormat` and `VkColorSpaceKHR` (a float one is
/// taken as scRGB whatever its colour space says, as on DXGI).
pub(super) fn encoding(format: u32, color_space: u32) -> Encoding {
    match (format, color_space) {
        (97, _) => Encoding::ScRgb,
        (58 | 64, 1000104008) => Encoding::Pq,
        _ => Encoding::Plain,
    }
}

/// The overlay's texture and pipeline objects on one device.
pub(super) struct Gfx {
    pub(super) phys: usize,
    pub(super) sampler: u64,
    pub(super) set_layout: u64,
    pub(super) desc_pool: u64,
    pub(super) set: u64,
    pub(super) layout: u64,
    pub(super) vert: u64,
    pub(super) frag: u64,
    /// PeerParty's own, for HDR swap chains (`Encoding`).
    pub(super) hdr_vert: u64,
    pub(super) scrgb_frag: u64,
    pub(super) pq_frag: u64,
    /// (swap chain format, layout the image is in, encoding) -> (render pass, pipeline).
    pub(super) passes: HashMap<(u32, u32, Encoding), (u64, u64)>,
    /// The texture: image, memory, size, its UNORM and sRGB views, whether it holds a
    /// frame (so is in SHADER_READ_ONLY), and which view the set points at.
    pub(super) tex: Option<(u64, u64, u32, u32, [u64; 2], bool, Option<usize>)>,
    /// The quad's vertices: buffer, memory, mapped pointer, the frame size they're for.
    pub(super) quad: Option<(u64, u64, *mut u8, (u32, u32))>,
    /// Host-visible staging buffers (one per command-ring slot so updating the overlay
    /// never drains in-flight frames on other slots): buffer, memory, mapped pointer, size.
    pub(super) staging: [Option<(u64, u64, *mut u8, usize)>; RING],
    /// The frame in each staging slot, the latest staged slot, and the one in the texture.
    pub(super) staged: Option<(u32, usize)>,
    pub(super) uploaded: Option<u32>,
}

unsafe impl Send for Gfx {}

fn query_mem_props(
    fx: &Funcs,
    phys: usize,
) -> peerparty_vk_proto::vk_ffi::VkPhysicalDeviceMemoryProperties {
    let mut props = peerparty_vk_proto::vk_ffi::VkPhysicalDeviceMemoryProperties::default();
    unsafe { (fx.mem_props)(phys, std::ptr::from_mut(&mut props).cast()) };
    props
}

pub(super) fn memory_type(fx: &Funcs, phys: usize, bits: u64, wanted: u32) -> Option<u32> {
    let props = query_mem_props(fx, phys);
    peerparty_vk_proto::vk_swapchain::find_memory_type_with_flags(&props, bits as u32, wanted)
}

pub(super) fn device_local_memory_type(fx: &Funcs, phys: usize, bits: u64) -> Option<u32> {
    let props = query_mem_props(fx, phys);
    peerparty_vk_proto::vk_swapchain::find_device_local_memory_type(&props, bits as u32)
}

/// Whether a `vkCreate*` / `vkAllocate*` call (result `r`) made its object; when not, its
/// output is set to no object (a failed call leaves it undefined), so cleanup can't free
/// something that isn't ours.
pub(super) fn made(r: i32, out: &mut u64) -> bool {
    if r != 0 {
        *out = 0;
    }
    r == 0
}

/// A host-visible, coherent, mapped buffer; nothing left behind when it can't be made.
pub(super) fn host_buffer(
    fx: &Funcs,
    dev: usize,
    phys: usize,
    size: usize,
    usage: u32,
) -> Option<(u64, u64, *mut u8)> {
    let bi = BufferInfo {
        s_type: 12,
        next: 0,
        flags: 0,
        size: size as u64,
        usage,
        sharing: 0,
        family_count: 0,
        families: 0,
    };
    let mut buf = 0u64;
    if !made(
        unsafe { (fx.create_buffer)(dev, &bi, 0, &mut buf) },
        &mut buf,
    ) {
        return None;
    }
    let mut reqs = [0u64; 3]; // size, alignment, memoryTypeBits
    unsafe { (fx.buffer_reqs)(dev, buf, &mut reqs) };
    let mut mem = 0u64;
    let mut ptr = std::ptr::null_mut();
    // HOST_VISIBLE | HOST_COHERENT
    let ok = memory_type(fx, phys, reqs[2], 0x2 | 0x4).is_some_and(|type_index| {
        let ma = MemAlloc {
            s_type: 5,
            next: 0,
            size: reqs[0],
            type_index,
        };
        made(unsafe { (fx.alloc_mem)(dev, &ma, 0, &mut mem) }, &mut mem)
            && unsafe { (fx.bind_buffer)(dev, buf, mem, 0) } == 0
            && unsafe { (fx.map)(dev, mem, 0, u64::MAX, 0, &mut ptr) } == 0
    });
    if !ok {
        // What was made goes (freeing memory unmaps it; 0 is no object).
        unsafe {
            (fx.destroy_buffer)(dev, buf, 0);
            (fx.free_mem)(dev, mem, 0);
        }
        return None;
    }
    Some((buf, mem, ptr))
}

/// A host-visible mapped buffer optimized for CPU readback (GPU writes, CPU reads):
/// prefers `HOST_CACHED | HOST_COHERENT`, then `HOST_CACHED` (caller must invalidate),
/// falling back to uncached `HOST_VISIBLE | HOST_COHERENT`. Returns `(buf, mem, ptr, coherent)`.
pub(super) fn readback_buffer(
    fx: &Funcs,
    dev: usize,
    phys: usize,
    size: usize,
    usage: u32,
) -> Option<(u64, u64, *mut u8, bool)> {
    let bi = BufferInfo {
        s_type: 12,
        next: 0,
        flags: 0,
        size: size as u64,
        usage,
        sharing: 0,
        family_count: 0,
        families: 0,
    };
    let mut buf = 0u64;
    if !made(
        unsafe { (fx.create_buffer)(dev, &bi, 0, &mut buf) },
        &mut buf,
    ) {
        return None;
    }
    let mut reqs = [0u64; 3]; // size, alignment, memoryTypeBits
    unsafe { (fx.buffer_reqs)(dev, buf, &mut reqs) };
    let mut mem = 0u64;
    let mut ptr = std::ptr::null_mut();
    // Prefer HOST_VISIBLE | HOST_COHERENT | HOST_CACHED (0xE) so CPU reads hit cached RAM
    // at 15-30 GB/s instead of uncached Write-Combined VRAM BAR (~100-400 MB/s).
    let mem_props = query_mem_props(fx, phys);
    let picked =
        peerparty_vk_proto::vk_swapchain::find_readback_memory_type(&mem_props, reqs[2] as u32);
    let coherent = picked.map(|(_, c)| c).unwrap_or(true);
    let ok = picked.is_some_and(|(type_index, _)| {
        let ma = MemAlloc {
            s_type: 5,
            next: 0,
            size: reqs[0],
            type_index,
        };
        made(unsafe { (fx.alloc_mem)(dev, &ma, 0, &mut mem) }, &mut mem)
            && unsafe { (fx.bind_buffer)(dev, buf, mem, 0) } == 0
            && unsafe { (fx.map)(dev, mem, 0, u64::MAX, 0, &mut ptr) } == 0
    });
    if !ok {
        unsafe {
            (fx.destroy_buffer)(dev, buf, 0);
            (fx.free_mem)(dev, mem, 0);
        }
        return None;
    }
    Some((buf, mem, ptr, coherent))
}

impl Gfx {
    /// The objects that don't depend on the swap chain or the frame; none left behind
    /// when one can't be made.
    pub(super) fn new(fx: &Funcs, dev: usize, phys: usize) -> Option<Gfx> {
        let mut g = Gfx {
            phys,
            sampler: 0,
            set_layout: 0,
            desc_pool: 0,
            set: 0,
            layout: 0,
            vert: 0,
            frag: 0,
            hdr_vert: 0,
            scrgb_frag: 0,
            pq_frag: 0,
            passes: HashMap::new(),
            tex: None,
            quad: None,
            staging: [None; RING],
            staged: None,
            uploaded: None,
        };
        if g.make(fx, dev) {
            Some(g)
        } else {
            log!(
                "video: the overlay's Vulkan objects couldn't be made; it isn't drawn into this device's frames"
            );
            g.destroy(fx, dev);
            None
        }
    }

    /// Everything it made on `dev` (idle, or done with all of it).
    pub(super) fn destroy(self, fx: &Funcs, dev: usize) {
        unsafe {
            for (_, (pass, pipeline)) in self.passes {
                (fx.gfx.destroy_pipeline)(dev, pipeline, 0);
                (fx.gfx.destroy_render_pass)(dev, pass, 0);
            }
            if let Some((image, mem, _, _, views, _, _)) = self.tex {
                for v in views {
                    (fx.gfx.destroy_view)(dev, v, 0);
                }
                (fx.destroy_image)(dev, image, 0);
                (fx.free_mem)(dev, mem, 0);
            }
            if let Some((buf, mem, _, _)) = self.quad {
                (fx.destroy_buffer)(dev, buf, 0);
                (fx.free_mem)(dev, mem, 0);
            }
            for s in self.staging.into_iter().flatten() {
                (fx.destroy_buffer)(dev, s.0, 0);
                (fx.free_mem)(dev, s.1, 0);
            }
            for m in [
                self.vert,
                self.frag,
                self.hdr_vert,
                self.scrgb_frag,
                self.pq_frag,
            ] {
                (fx.gfx.destroy_shader)(dev, m, 0);
            }
            (fx.gfx.destroy_pipeline_layout)(dev, self.layout, 0);
            // Its set goes with it.
            (fx.gfx.destroy_desc_pool)(dev, self.desc_pool, 0);
            (fx.gfx.destroy_set_layout)(dev, self.set_layout, 0);
            (fx.gfx.destroy_sampler)(dev, self.sampler, 0);
        }
    }

    pub(super) fn make(&mut self, fx: &Funcs, dev: usize) -> bool {
        let si = SamplerInfo {
            s_type: 31,
            next: 0,
            flags: 0,
            mag: 0, // NEAREST: the frame maps 1:1 onto the game's pixels
            min: 0,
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
        if !made(
            unsafe { (fx.gfx.create_sampler)(dev, &si, 0, &mut self.sampler) },
            &mut self.sampler,
        ) {
            return false;
        }
        // For the fragment shaders: a combined image sampler (ImGui's), and the same texture
        // and sampler apart (PeerParty's HDR ones).
        let bindings = [
            SetLayoutBinding {
                binding: 0,
                desc_type: 1,
                count: 1,
                stages: 0x10,
                samplers: 0,
            },
            SetLayoutBinding {
                binding: 1,
                desc_type: 2,
                count: 1,
                stages: 0x10,
                samplers: 0,
            },
            SetLayoutBinding {
                binding: 2,
                desc_type: 0,
                count: 1,
                stages: 0x10,
                samplers: 0,
            },
        ];
        let sli = SetLayoutInfo {
            s_type: 32,
            next: 0,
            flags: 0,
            count: bindings.len() as u32,
            bindings: bindings.as_ptr(),
        };
        if !made(
            unsafe { (fx.gfx.create_set_layout)(dev, &sli, 0, &mut self.set_layout) },
            &mut self.set_layout,
        ) {
            return false;
        }
        // (type, count): COMBINED_IMAGE_SAMPLER, SAMPLED_IMAGE, SAMPLER.
        let sizes = [[1u32, 1], [2, 1], [0, 1]];
        let dpi = DescPoolInfo {
            s_type: 33,
            next: 0,
            flags: 0,
            max_sets: 1,
            size_count: sizes.len() as u32,
            sizes: sizes.as_ptr(),
        };
        if !made(
            unsafe { (fx.gfx.create_desc_pool)(dev, &dpi, 0, &mut self.desc_pool) },
            &mut self.desc_pool,
        ) {
            return false;
        }
        let sai = SetAllocInfo {
            s_type: 34,
            next: 0,
            pool: self.desc_pool,
            count: 1,
            layouts: &self.set_layout,
        };
        if !made(
            unsafe { (fx.gfx.alloc_sets)(dev, &sai, &mut self.set) },
            &mut self.set,
        ) {
            return false;
        }
        // uScale, uTranslate for the vertex shader.
        let push = [0x1u32, 0, 16];
        let pli = PipelineLayoutInfo {
            s_type: 30,
            next: 0,
            flags: 0,
            set_count: 1,
            sets: &self.set_layout,
            push_count: 1,
            pushes: &push,
        };
        if !made(
            unsafe { (fx.gfx.create_pipeline_layout)(dev, &pli, 0, &mut self.layout) },
            &mut self.layout,
        ) {
            return false;
        }
        for (code, out) in [
            (&vkshaders::VERT[..], &mut self.vert),
            (&vkshaders::FRAG[..], &mut self.frag),
            (&vkshaders::HDR_VERT[..], &mut self.hdr_vert),
            (&vkshaders::SCRGB_FRAG[..], &mut self.scrgb_frag),
            (&vkshaders::PQ_FRAG[..], &mut self.pq_frag),
        ] {
            let info = ShaderInfo {
                s_type: 16,
                next: 0,
                flags: 0,
                size: code.len() * 4,
                code: code.as_ptr(),
            };
            if !made(
                unsafe { (fx.gfx.create_shader)(dev, &info, 0, &mut *out) },
                out,
            ) {
                return false;
            }
        }
        true
    }

    /// A render pass that keeps what's in the image (in `layout` before and after) and
    /// its pipeline, per format and encoding.
    pub(super) fn pass(
        &mut self,
        fx: &Funcs,
        dev: usize,
        format: u32,
        layout: u32,
        enc: Encoding,
    ) -> Option<(u64, u64)> {
        if let Some(p) = self.passes.get(&(format, layout, enc)) {
            return Some(*p);
        }
        let (vert, frag) = match enc {
            Encoding::Plain => (self.vert, self.frag),
            Encoding::ScRgb => (self.hdr_vert, self.scrgb_frag),
            Encoding::Pq => (self.hdr_vert, self.pq_frag),
        };
        // LOAD, STORE; stencil DONT_CARE.
        let attachment = [0u32, format, 1, 0, 0, 2, 1, layout, layout];
        let color = [0u32, 2]; // COLOR_ATTACHMENT_OPTIMAL
        let subpass = SubpassInfo {
            flags: 0,
            bind_point: 0,
            input_count: 0,
            inputs: 0,
            color_count: 1,
            colors: &color,
            resolve: 0,
            depth: 0,
            preserve_count: 0,
            preserve: 0,
        };
        // After whatever the game (and the semaphores it handed to present) did; drawing
        // reads and writes the colour attachment.
        let dependency = [
            u32::MAX,
            0,
            0x400 | 0x1000,
            0x400,
            0x100 | 0x1000,
            0x80 | 0x100,
            0,
        ];
        let rpi = RenderPassInfo {
            s_type: 38,
            next: 0,
            flags: 0,
            attachment_count: 1,
            attachments: &attachment,
            subpass_count: 1,
            subpasses: &subpass,
            dep_count: 1,
            deps: (&dependency as *const [u32; 7]) as usize,
        };
        let mut pass = 0u64;
        if !made(
            unsafe { (fx.gfx.create_render_pass)(dev, &rpi, 0, &mut pass) },
            &mut pass,
        ) {
            return None;
        }
        let main = c"main";
        let stages = [
            StageInfo {
                s_type: 18,
                next: 0,
                flags: 0,
                stage: 0x1,
                module: vert,
                name: main.as_ptr(),
                specialization: 0,
            },
            StageInfo {
                s_type: 18,
                next: 0,
                flags: 0,
                stage: 0x10,
                module: frag,
                name: main.as_ptr(),
                specialization: 0,
            },
        ];
        // Position and UV (2 floats each), colour (4 bytes): 20 bytes a vertex.
        let binding = [0u32, 20, 0];
        let attributes = [[0u32, 0, 103, 0], [1, 0, 103, 8], [2, 0, 37, 16]];
        let vertex = VertexInput {
            s_type: 19,
            next: 0,
            flags: 0,
            binding_count: 1,
            bindings: (&binding as *const [u32; 3]) as usize,
            attribute_count: 3,
            attributes: attributes.as_ptr() as usize,
        };
        let assembly = InputAssembly {
            s_type: 20,
            next: 0,
            flags: 0,
            topology: 3,
            restart: 0,
        }; // TRIANGLE_LIST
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
        let multisample = Multisample {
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
        // Premultiplied "over": ONE, ONE_MINUS_SRC_ALPHA, ADD, for colour and alpha.
        let blend_attachment = [1u32, 1, 7, 0, 1, 7, 0, 0xF];
        let blend = BlendState {
            s_type: 26,
            next: 0,
            flags: 0,
            logic_enable: 0,
            logic_op: 0,
            count: 1,
            attachments: &blend_attachment,
            constants: [0.0; 4],
        };
        let dynamic_states = [0u32, 1]; // VIEWPORT, SCISSOR
        let dynamic = DynamicState {
            s_type: 27,
            next: 0,
            flags: 0,
            count: 2,
            states: dynamic_states.as_ptr(),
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
            multi: &multisample,
            depth: 0,
            blend: &blend,
            dynamic: &dynamic,
            layout: self.layout,
            pass,
            subpass: 0,
            base: 0,
            base_index: -1,
        };
        let mut pipeline = 0u64;
        if unsafe { (fx.gfx.create_pipelines)(dev, 0, 1, &pi, 0, &mut pipeline) } != 0 {
            unsafe { (fx.gfx.destroy_render_pass)(dev, pass, 0) };
            return None;
        }
        if enc != Encoding::Plain {
            log!(
                "video: the overlay is drawn into an HDR Vulkan swap chain (format {format}, {enc:?}): at SDR white, encoded for it"
            );
        }
        self.passes.insert((format, layout, enc), (pass, pipeline));
        Some((pass, pipeline))
    }

    /// The texture (frame-sized, BGRA, viewable as UNORM or sRGB) and the quad's vertices.
    /// `wait` is called before anything the GPU may still be reading is replaced.
    pub(super) fn ensure_frame_objects(
        &mut self,
        fx: &Funcs,
        dev: usize,
        w: u32,
        h: u32,
        wait: &dyn Fn(),
    ) -> bool {
        if self.tex.is_none_or(|t| (t.2, t.3) != (w, h)) {
            wait();
            if let Some((image, mem, _, _, views, _, _)) = self.tex.take() {
                unsafe {
                    for v in views {
                        (fx.gfx.destroy_view)(dev, v, 0);
                    }
                    (fx.destroy_image)(dev, image, 0);
                    (fx.free_mem)(dev, mem, 0);
                }
            }
            let ii = ImageInfo {
                s_type: 14,
                next: 0,
                flags: 0x8, // MUTABLE_FORMAT: viewed as UNORM or sRGB
                image_type: 1,
                format: BGRA_UNORM,
                extent: [w, h, 1],
                mips: 1,
                layers: 1,
                samples: 1,
                tiling: 0,
                usage: 0x2 | 0x4, // TRANSFER_DST | SAMPLED
                sharing: 0,
                family_count: 0,
                families: 0,
                initial_layout: 0,
            };
            let mut image = 0u64;
            if !made(
                unsafe { (fx.create_image)(dev, &ii, 0, &mut image) },
                &mut image,
            ) {
                return false;
            }
            let mut reqs = [0u64; 3];
            unsafe { (fx.image_reqs)(dev, image, &mut reqs) };
            let mut mem = 0u64;
            let mut views = [0u64; 2];
            let ok = device_local_memory_type(fx, self.phys, reqs[2]).is_some_and(|type_index| {
                let ma = MemAlloc {
                    s_type: 5,
                    next: 0,
                    size: reqs[0],
                    type_index,
                };
                made(unsafe { (fx.alloc_mem)(dev, &ma, 0, &mut mem) }, &mut mem)
                    && unsafe { (fx.bind_image)(dev, image, mem, 0) } == 0
            }) && [BGRA_UNORM, BGRA_SRGB]
                .into_iter()
                .zip(views.iter_mut())
                .all(|(format, view)| {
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
                    made(
                        unsafe { (fx.gfx.create_view)(dev, &vi, 0, &mut *view) },
                        view,
                    )
                });
            if !ok {
                unsafe {
                    for v in views {
                        (fx.gfx.destroy_view)(dev, v, 0);
                    }
                    (fx.destroy_image)(dev, image, 0);
                    (fx.free_mem)(dev, mem, 0);
                }
                return false;
            }
            self.tex = Some((image, mem, w, h, views, false, None));
            self.uploaded = None;
        }
        if self.quad.is_none_or(|q| q.3 != (w, h)) {
            wait();
            if self.quad.is_none() {
                let Some((buf, mem, ptr)) = host_buffer(fx, dev, self.phys, 6 * 20, 0x80) else {
                    return false;
                }; // VERTEX_BUFFER
                self.quad = Some((buf, mem, ptr, (0, 0)));
            }
            let Some(q) = self.quad.as_mut() else {
                return false;
            };
            let (fw, fh) = (w as f32, h as f32);
            let corners = [
                (0.0, 0.0),
                (fw, 0.0),
                (0.0, fh),
                (fw, 0.0),
                (fw, fh),
                (0.0, fh),
            ];
            for (i, (x, y)) in corners.into_iter().enumerate() {
                let v = [x, y, x / fw, y / fh];
                unsafe {
                    std::ptr::copy_nonoverlapping(v.as_ptr() as *const u8, q.2.add(i * 20), 16);
                    std::ptr::write_unaligned(q.2.add(i * 20 + 16) as *mut u32, u32::MAX); // white, opaque
                }
            }
            q.3 = (w, h);
        }
        true
    }

    /// Points the descriptor set at the texture's view for this swap chain's encoding
    /// (the combined sampler; the HDR shaders' texture is always the UNORM view, which
    /// they decode themselves).
    pub(super) fn bind_view(&mut self, fx: &Funcs, dev: usize, srgb: bool, wait: &dyn Fn()) {
        let Some(t) = self.tex.as_mut() else { return };
        let which = usize::from(srgb);
        if t.6 == Some(which) {
            return;
        }
        if t.6.is_some() {
            wait();
        }
        let combined = ImageDesc {
            sampler: self.sampler,
            view: t.4[which],
            layout: SHADER_READ,
        };
        let texture = ImageDesc {
            sampler: 0,
            view: t.4[0],
            layout: SHADER_READ,
        };
        let sampler = ImageDesc {
            sampler: self.sampler,
            view: 0,
            layout: 0,
        };
        let write = |binding, kind, image: &ImageDesc| WriteSet {
            s_type: 35,
            next: 0,
            set: self.set,
            binding,
            elem: 0,
            count: 1,
            desc_type: kind,
            image,
            buffer: 0,
            texel: 0,
        };
        let writes = [
            write(0, 1, &combined),
            write(1, 2, &texture),
            write(2, 0, &sampler),
        ];
        unsafe { (fx.gfx.update_sets)(dev, writes.len() as u32, writes.as_ptr(), 0, 0) };
        t.6 = Some(which);
    }

    /// Records into `cmd`: the texture upload from staging (when the frame changed), then
    /// the quad drawn over `framebuffer` (sw x sh) in `pass`.
    pub(super) fn record(
        &mut self,
        fx: &Funcs,
        cmd: usize,
        pass: (u64, u64),
        framebuffer: u64,
        sw: u32,
        sh: u32,
    ) {
        let Some(t) = self.tex.as_mut() else { return };
        let Some(quad) = self.quad else { return };
        let tex_image = t.0;
        let barrier = |old, new, src, dst| ImageBarrier {
            s_type: 45,
            next: 0,
            src_access: src,
            dst_access: dst,
            old_layout: old,
            new_layout: new,
            src_family: u32::MAX,
            dst_family: u32::MAX,
            image: tex_image,
            aspect: 1,
            base_mip: 0,
            mips: 1,
            base_layer: 0,
            layers: 1,
        };
        if let Some((seq, slot)) = self.staged
            && self.uploaded != Some(seq)
            && let Some(staging) = self.staging[slot]
        {
            let (old, src_stage, src_access) = if t.5 {
                (SHADER_READ, 0x80, 0x20)
            } else {
                (0, 0x1, 0)
            };
            let to_dst = barrier(old, TRANSFER_DST, src_access, 0x1000);
            let to_read = barrier(TRANSFER_DST, SHADER_READ, 0x1000, 0x20);
            let region = BufferImageCopy::color_2d(0, t.2, t.3, t.2, t.3);
            unsafe {
                (fx.barrier)(cmd, src_stage, 0x1000, 0, 0, 0, 0, 0, 1, &to_dst);
                (fx.copy_to_image)(cmd, staging.0, t.0, TRANSFER_DST, 1, &region);
                (fx.barrier)(cmd, 0x1000, 0x80, 0, 0, 0, 0, 0, 1, &to_read);
            }
            t.5 = true;
            self.uploaded = Some(seq);
        }
        if !t.5 {
            return;
        }
        let begin = PassBegin {
            s_type: 43,
            next: 0,
            pass: pass.0,
            framebuffer,
            area: [0, 0, sw, sh],
            clear_count: 0,
            clears: std::ptr::null(),
        };
        let viewport = [0.0, 0.0, sw as f32, sh as f32, 0.0, 1.0];
        let scissor = [0, 0, sw, sh];
        // The quad's pixels to clip space, top-left at (-1, -1): the frame fills the
        // swapchain image whatever their sizes, as on the other back ends.
        let (qw, qh) = self.quad.map_or((sw, sh), |q| q.3);
        let push = [2.0 / qw.max(1) as f32, 2.0 / qh.max(1) as f32, -1.0, -1.0];
        let offset = 0u64;
        unsafe {
            (fx.gfx.begin_pass)(cmd, &begin, 0);
            (fx.gfx.bind_pipeline)(cmd, 0, pass.1);
            (fx.gfx.set_viewport)(cmd, 0, 1, &viewport);
            (fx.gfx.set_scissor)(cmd, 0, 1, &scissor);
            (fx.gfx.bind_sets)(cmd, 0, self.layout, 0, 1, &self.set, 0, 0);
            (fx.gfx.bind_vertex_buffers)(cmd, 0, 1, &quad.0, &offset);
            (fx.gfx.push_raw)(cmd, self.layout, 0x1, 0, 16, push.as_ptr().cast());
            (fx.gfx.draw)(cmd, 6, 1, 0, 0);
            (fx.gfx.end_pass)(cmd);
        }
    }

    /// Copies the shared frame into staging slot `slot` (already fence-waited by caller)
    /// when it's newer than what's staged. Never drains unrelated in-flight fences unless
    /// a buffer needs to grow.
    pub(super) fn stage(
        &mut self,
        fx: &Funcs,
        dev: usize,
        f: &super::super::Frame,
        slot: usize,
        wait: &dyn Fn(),
    ) -> bool {
        let Some(row) = (f.w as usize).checked_mul(4) else {
            return false;
        };
        let Some(need) = row.checked_mul(f.h as usize).filter(|&n| n > 0) else {
            return false;
        };
        if self.staged.is_some_and(|(seq, _)| seq == f.seq) {
            return true;
        }
        if self.staging[slot].is_none_or(|s| s.3 < need) {
            // Only drain all fences when replacing an existing buffer in this slot.
            if self.staging[slot].is_some() {
                wait();
            }
            let Some((buf, mem, ptr)) = host_buffer(fx, dev, self.phys, need, 0x1) else {
                return false;
            }; // TRANSFER_SRC
            if let Some((old_buf, old_mem, _, _)) =
                self.staging[slot].replace((buf, mem, ptr, need))
            {
                unsafe {
                    (fx.destroy_buffer)(dev, old_buf, 0);
                    (fx.free_mem)(dev, old_mem, 0);
                }
            }
            if self.staged.is_some_and(|(_, s)| s == slot) {
                self.staged = None;
            }
        }
        if !f.writing()
            && let Some(buf) = self.staging[slot]
            && unsafe { f.copy_to(buf.2, row) }
        {
            self.staged = Some((f.seq, slot));
        }
        self.staged.is_some()
    }
}

/// The swap chain's images, the first time they're needed.
pub(super) fn ensure_images(fx: &Funcs, dev: usize, swap_id: u64, swap: &mut Swap) {
    if swap.images.is_empty() {
        let mut n = 0u32;
        if unsafe { (fx.get_images)(dev, swap_id, &mut n, std::ptr::null_mut()) } != 0 || n == 0 {
            return;
        }
        let mut images = vec![0; n as usize];
        if unsafe { (fx.get_images)(dev, swap_id, &mut n, images.as_mut_ptr()) } == 0 {
            images.truncate(n as usize);
            swap.targets = vec![(0, 0); images.len()];
            swap.images = images;
        }
    }
}

/// Draws the overlay over the image `present` is about to show. Returns the semaphore
/// the present must wait on instead of the game's, or None to present untouched.
pub(super) fn draw(queue: usize, info: &PresentInfo) -> Option<u64> {
    let f = frame()?;
    if info.swap_count == 0 || info.swaps.is_null() || info.indices.is_null() {
        return None;
    }
    let mut w = crate::sys::lock(&STATE.world);
    let (dev, family) = *w.queues.get(&queue)?;
    let swap_id = unsafe { *info.swaps };
    let index = unsafe { *info.indices } as usize;
    let world = &mut *w;
    let swap = world.swaps.get_mut(&swap_id)?;
    if !swap.drawable {
        return None;
    }
    let d = world.devices.get_mut(&dev)?;
    let flags = d.family_flags(family);
    if flags != 0 && flags & 0x1 == 0 {
        // A queue that only presents: no drawing can be recorded for it.
        crate::log_throttled!(1, |_| {
            log!(
                "video: the game presents on a Vulkan queue without graphics (family {family}, flags {flags:#x}); the overlay isn't drawn into its frames"
            )
        });
        return None;
    }
    if d.funcs.is_none() {
        d.funcs = funcs(dev);
    }
    let fx = d.funcs.as_ref()?;
    ensure_images(fx, dev, swap_id, swap);
    let image = *swap.images.get(index)?;
    let (sw, sh) = (swap.width, swap.height);
    // Command pool and ring for this queue family.
    if let std::collections::hash_map::Entry::Vacant(e) = d.pools.entry(family) {
        let ring = command_ring(fx, dev, family, RING, true)?;
        e.insert(ring);
    }
    // Wait on the next ring slot's own fence up front so its staging buffer can be
    // written without draining unrelated in-flight frames on other slots.
    let (at, cmd, fence, sem) = {
        let (_, ring, next) = d.pools.get(&family)?;
        let at = *next;
        let (cmd, fence, sem) = ring[at];
        (at, cmd, fence, sem)
    };
    unsafe { (fx.wait_fences)(dev, 1, &fence, 1, 1_000_000_000) };
    // Listed only when a full drain is needed (resize or texture recreation), not every frame.
    let wait = || unsafe {
        let all_fences: Vec<u64> = d
            .pools
            .values()
            .flat_map(|p| p.1.iter().map(|r| r.1))
            .collect();
        (fx.wait_fences)(
            dev,
            all_fences.len() as u32,
            all_fences.as_ptr(),
            1,
            1_000_000_000,
        );
    };
    if d.gfx.is_none() {
        d.gfx = Gfx::new(fx, dev, d.phys);
    }
    let g = d.gfx.as_mut()?;
    if !g.stage(fx, dev, &f, at, &wait) || !g.ensure_frame_objects(fx, dev, f.w, f.h, &wait) {
        return None;
    }
    let enc = encoding(swap.format, swap.color_space);
    g.bind_view(fx, dev, enc == Encoding::Plain && srgb(swap.format), &wait);
    let pass = g.pass(fx, dev, swap.format, PRESENT_SRC, enc)?;
    // A view and framebuffer per swap chain image, made the first time it's drawn into.
    let target = swap.targets.get_mut(index)?;
    if target.1 == 0 {
        let vi = ViewInfo {
            s_type: 15,
            next: 0,
            flags: 0,
            image,
            view_type: 1,
            format: swap.format,
            components: [0; 4],
            range: [1, 0, 1, 0, 1],
        };
        if !made(
            unsafe { (fx.gfx.create_view)(dev, &vi, 0, &mut target.0) },
            &mut target.0,
        ) {
            return None;
        }
        let fbi = FramebufferInfo {
            s_type: 37,
            next: 0,
            flags: 0,
            pass: pass.0,
            count: 1,
            attachments: &target.0,
            width: sw,
            height: sh,
            layers: 1,
        };
        if !made(
            unsafe { (fx.gfx.create_framebuffer)(dev, &fbi, 0, &mut target.1) },
            &mut target.1,
        ) {
            unsafe { (fx.gfx.destroy_view)(dev, target.0, 0) };
            target.0 = 0;
            return None;
        }
    }
    let framebuffer = target.1;
    let (_, _, next) = d.pools.get_mut(&family)?;
    *next = (at + 1) % RING;
    unsafe {
        (fx.reset_fences)(dev, 1, &fence);
        (fx.reset_cmd)(cmd, 0);
        let begin = BeginInfo {
            s_type: 42,
            next: 0,
            flags: 0x1,
            inheritance: 0,
        }; // ONE_TIME_SUBMIT
        (fx.begin)(cmd, &begin);
    }
    g.record(fx, cmd, pass, framebuffer, sw, sh);
    unsafe { (fx.end)(cmd) };
    // COLOR_ATTACHMENT_OUTPUT for each semaphore the game's present waits on: a handful,
    // so on the stack unless a game passes more.
    let (short, long);
    let stages: &[u32] = if info.wait_count <= 16 {
        short = [0x10000u32; 16];
        &short[..info.wait_count as usize]
    } else {
        long = vec![0x10000u32; info.wait_count as usize];
        &long
    };
    let submit = SubmitInfo {
        s_type: 4,
        next: 0,
        wait_count: info.wait_count,
        waits: info.waits,
        stages: stages.as_ptr(),
        cmd_count: 1,
        cmds: &cmd,
        signal_count: 1,
        signals: &sem,
    };
    let submit_fn = fx.submit;
    // Release WORLD before acquiring the per-queue submit lock / calling into the driver so
    // we never invert lock order with hooked queue submits or block other threads on WORLD.
    drop(w);
    let submit_res = if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) {
        virtual_swapchain::with_queue_submit_lock(queue, || unsafe {
            (submit_fn)(queue, 1, &submit, fence)
        })
    } else {
        unsafe { (submit_fn)(queue, 1, &submit, fence) }
    };
    if submit_res != 0 {
        // The fence was reset for this submit and nothing will signal it now: a signalled
        // one takes its place, or every later use of this entry would wait a second on it.
        let mut w = crate::sys::lock(&STATE.world);
        if let Some(d) = w.devices.get_mut(&dev)
            && let Some(fx) = d.funcs.as_ref()
        {
            let fence_info = Flagged {
                s_type: 8,
                next: 0,
                flags: 1,
                extra: 0,
            };
            let mut fresh = 0u64;
            let replaced = if let Some((_, ring, _)) = d.pools.get_mut(&family)
                && ring.get(at).is_some_and(|e| e.1 == fence)
            {
                unsafe { (fx.destroy_fence)(dev, fence, 0) };
                ring[at].1 = 0;
                if made(
                    unsafe { (fx.create_fence)(dev, &fence_info, 0, &mut fresh) },
                    &mut fresh,
                ) {
                    ring[at].1 = fresh;
                    true
                } else {
                    false
                }
            } else {
                true
            };
            if !replaced {
                // No fence: the ring goes, and is made again at the next frame.
                if let Some((pool, ring, _)) = d.pools.remove(&family) {
                    let remaining: Vec<u64> =
                        ring.iter().map(|r| r.1).filter(|&f| f != 0).collect();
                    if !remaining.is_empty() {
                        unsafe {
                            (fx.wait_fences)(
                                dev,
                                remaining.len() as u32,
                                remaining.as_ptr(),
                                1,
                                1_000_000_000,
                            )
                        };
                    }
                    destroy_ring(fx, dev, pool, ring);
                }
            }
        }
        crate::log_throttled!(3, |n| log!(
            "video: the overlay's Vulkan commands couldn't be submitted (call {n}); the frame is shown without it"
        ));
        return None;
    }
    Some(sem)
}

/// A command pool on queue `family` (its buffers resettable) and `n` entries of a
/// command buffer, a fence (`signalled` or not) and a semaphore; none of it left behind
/// when something can't be made.
pub(super) fn command_ring(
    fx: &Funcs,
    dev: usize,
    family: u32,
    n: usize,
    signalled: bool,
) -> Option<(u64, Vec<(usize, u64, u64)>, usize)> {
    let pool_info = Flagged {
        s_type: 39,
        next: 0,
        flags: 0x2,
        extra: family,
    };
    let mut pool = 0u64;
    if !made(
        unsafe { (fx.create_pool)(dev, &pool_info, 0, &mut pool) },
        &mut pool,
    ) {
        return None;
    }
    let mut ring = Vec::new();
    for _ in 0..n {
        let mut cmd = 0usize;
        let ai = AllocInfo {
            s_type: 40,
            next: 0,
            pool,
            level: 0,
            count: 1,
        };
        let (mut fence, mut sem) = (0u64, 0u64);
        let fence_info = Flagged {
            s_type: 8,
            next: 0,
            flags: u32::from(signalled),
            extra: 0,
        };
        let sem_info = Flagged {
            s_type: 9,
            next: 0,
            flags: 0,
            extra: 0,
        };
        let ok = unsafe { (fx.alloc_cmd)(dev, &ai, &mut cmd) } == 0 && cmd != 0;
        let ok = ok
            && made(
                unsafe { (fx.create_fence)(dev, &fence_info, 0, &mut fence) },
                &mut fence,
            );
        let ok = ok
            && made(
                unsafe { (fx.create_semaphore)(dev, &sem_info, 0, &mut sem) },
                &mut sem,
            );
        if !ok {
            unsafe {
                (fx.destroy_fence)(dev, fence, 0);
            }
            destroy_ring(fx, dev, pool, ring);
            log!("video: Vulkan command buffers couldn't be made on queue family {family}");
            return None;
        }
        // A command buffer is dispatchable: it carries the device's dispatch pointer,
        // which the loader expects to find set when it's allocated outside the loader.
        unsafe { *(cmd as *mut usize) = *(dev as *const usize) };
        ring.push((cmd, fence, sem));
    }
    Some((pool, ring, 0))
}

/// A `command_ring`'s objects (none in use any more).
pub(super) fn destroy_ring(fx: &Funcs, dev: usize, pool: u64, ring: Vec<(usize, u64, u64)>) {
    unsafe {
        for (_, fence, sem) in ring {
            (fx.destroy_fence)(dev, fence, 0);
            (fx.destroy_semaphore)(dev, sem, 0);
        }
        // Its command buffers go with it.
        (fx.destroy_pool)(dev, pool, 0);
    }
}
