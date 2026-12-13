//! GPU `egui` mesh & texture renderer shared by the compositor's UI layers:
//! Layer 0 (underlay / launcher shell) and Layer 2 (live overlay / Layout Studio / Input Stage).
//!
//! Keeps a CPU mirror of every uploaded `egui` texture (`EguiTextureCache`) so device resets
//! or multi-GPU adapter migrations restore fonts and covers automatically without asking `egui`
//! to re-emit its atlas. On Windows, `D3d11Egui` renders premultiplied-alpha tessellated
//! triangles directly onto the compositor's D3D11 swap chain (both SDR `BGRA8` and HDR scRGB
//! `RGBA16F` at Windows' SDR white level) using only System32 `d3d11.dll` and `d3dcompiler_47.dll`.
//! On Linux/SteamOS, `vkblit::egui::VulkanEgui` renders the same `EguiLayer` meshes directly
//! onto the Vulkan compositor swap chain.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use eframe::egui;
pub use eframe::egui::TexturesDelta;

static NEXT_TEXTURE_CACHE_ID: AtomicU64 = AtomicU64::new(1);

/// One tessellated `egui` frame ready for GPU composition.
#[derive(Clone)]
pub struct EguiLayer {
    pub shapes: Vec<egui::ClippedPrimitive>,
    pub pixels_per_point: f32,
}

/// CPU-side RGBA8 mirror of an `egui` texture (font atlas, cover art, icons).
#[derive(Clone)]
pub struct CachedTexture {
    pub width: u32,
    pub height: u32,
    /// Premultiplied sRGBA8 pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
    /// Filtering and wrap options supplied with the latest `ImageDelta`.
    pub options: egui::TextureOptions,
    /// Monotonic revision incremented on every create/sub-rect update.
    pub rev: u64,
}

/// CPU mirror of all live textures for one `egui::Context` (underlay, overlay, or HUD/toast).
pub struct EguiTextureCache {
    id: u64,
    textures: HashMap<egui::TextureId, CachedTexture>,
    next_rev: u64,
}

impl Default for EguiTextureCache {
    fn default() -> Self {
        Self {
            id: NEXT_TEXTURE_CACHE_ID.fetch_add(1, Ordering::Relaxed),
            textures: HashMap::new(),
            next_rev: 0,
        }
    }
}

impl EguiTextureCache {
    /// Globally unique identifier for this cache instance so GPU backends can keep
    /// multiple independent `egui::Context` texture caches warm without `TextureId` collisions.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn apply_delta(&mut self, mut delta: egui::TexturesDelta) {
        for (id, deltas) in &delta.set {
            for img_delta in deltas {
                let (w, h, src) = image_delta_rgba(&img_delta.image);
                if w == 0 || h == 0 {
                    continue;
                }
                self.next_rev = self.next_rev.wrapping_add(1).max(1);
                let rev = self.next_rev;
                if let Some(pos) = img_delta.pos {
                    if let Some(existing) = self.textures.get_mut(id) {
                        let ew = existing.width as usize;
                        let eh = existing.height as usize;
                        for row in 0..h {
                            let dy = pos[1] + row;
                            if dy >= eh {
                                break;
                            }
                            let copy_w = w.min(ew.saturating_sub(pos[0]));
                            if copy_w == 0 {
                                continue;
                            }
                            let dst_off = (dy * ew + pos[0]) * 4;
                            let src_off = row * w * 4;
                            existing.rgba[dst_off..dst_off + copy_w * 4]
                                .copy_from_slice(&src[src_off..src_off + copy_w * 4]);
                        }
                        existing.options = img_delta.options;
                        existing.rev = rev;
                        continue;
                    }
                    peerparty_launcher_rt::logging::shell_note(&format!(
                        "gpu_egui: partial texture patch ({w}x{h} at {},{}) arrived for missing texture {id:?}; GPU device was likely recreated without resetting egui::Context",
                        pos[0], pos[1]
                    ));
                }
                self.textures.insert(
                    *id,
                    CachedTexture {
                        width: w as u32,
                        height: h as u32,
                        rgba: src,
                        options: img_delta.options,
                        rev,
                    },
                );
            }
        }
        for id in &delta.free {
            self.textures.remove(id);
        }
        delta.clear();
    }

    pub fn get(&self, id: &egui::TextureId) -> Option<&CachedTexture> {
        self.textures.get(id)
    }

    /// Evicts all CPU-mirrored textures for this layer (e.g., freeing launcher cover art
    /// when transitioning the persistent window into gameplay, or overlay textures on exit).
    pub fn clear(&mut self) {
        self.textures.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = (&egui::TextureId, &CachedTexture)> {
        self.textures.iter()
    }

    /// Builds a full `TexturesDelta` containing every live texture in this cache,
    /// suitable for seeding another monitor's GPU overlay cache without asking `egui`
    /// to re-emit its font atlas or cover textures.
    pub fn snapshot_delta(&self) -> egui::TexturesDelta {
        let mut delta = egui::TexturesDelta::default();
        for (&id, c) in &self.textures {
            let expected = (c.width as usize)
                .saturating_mul(c.height as usize)
                .saturating_mul(4);
            if c.width == 0 || c.height == 0 || c.rgba.len() != expected {
                continue;
            }
            let img = egui::ColorImage::from_rgba_premultiplied(
                [c.width as usize, c.height as usize],
                &c.rgba,
            );
            delta.push(
                id,
                egui::epaint::ImageDelta::full(
                    egui::ImageData::Color(std::sync::Arc::new(img)),
                    c.options,
                ),
            );
        }
        delta
    }
}

/// Converts an `egui::ImageData` (`ColorImage` or `FontImage`) into premultiplied sRGBA8 bytes.
fn image_delta_rgba(img: &egui::ImageData) -> (usize, usize, Vec<u8>) {
    match img {
        egui::ImageData::Color(c) => {
            let mut out = Vec::with_capacity(c.pixels.len() * 4);
            for p in &c.pixels {
                out.extend_from_slice(&p.to_array());
            }
            (c.width(), c.height(), out)
        }
    }
}

#[cfg(windows)]
pub use d3d11::D3d11Egui;

#[cfg(windows)]
mod d3d11 {
    use std::collections::HashMap;

    use eframe::egui;

    use super::{EguiLayer, EguiTextureCache};
    use peerparty_launcher_rt::os::windows::com_release as release;

    /// Calls method `slot` of COM object `obj` (stdcall, `this` first).
    macro_rules! vcall {
        ($obj:expr, $slot:expr, fn($($t:ty),*) -> $r:ty $(, $arg:expr)* $(,)?) => {{
            let obj = $obj as usize;
            let vt = unsafe { *(obj as *const *const usize) };
            let f: unsafe extern "system" fn(usize $(, $t)*) -> $r = unsafe { std::mem::transmute(*vt.add($slot)) };
            unsafe { f(obj $(, $arg)*) }
        }};
    }

    const EGUI_HLSL: &str = r#"
cbuffer EguiParams : register(b0) {
    float2 screen_size;
    float sdr_white;
    uint output_hdr;
};
struct VsIn {
    float2 pos : POSITION;
    float2 uv  : TEXCOORD0;
    float4 col : COLOR0;
};
struct VsOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
    float4 col : COLOR0;
};
VsOut egui_vs(VsIn i) {
    VsOut o;
    float2 ndc = float2(
        (i.pos.x / max(screen_size.x, 1.0)) * 2.0 - 1.0,
        1.0 - (i.pos.y / max(screen_size.y, 1.0)) * 2.0
    );
    o.pos = float4(ndc, 0.0, 1.0);
    o.uv = i.uv;
    o.col = i.col;
    return o;
}
Texture2D tex : register(t0);
SamplerState smp : register(s0);
float3 srgb_decode(float3 e) {
    e = saturate(e);
    return e <= 0.04045 ? e / 12.92 : pow((e + 0.055) / 1.055, 2.4);
}
float4 egui_ps(VsOut i) : SV_Target {
    float4 t = tex.Sample(smp, i.uv);
    float4 c = i.col * t;
    if (output_hdr != 0) {
        float3 unpremul = c.a > 1e-5 ? saturate(c.rgb / c.a) : 0.0;
        float3 lin = srgb_decode(unpremul) * sdr_white;
        return float4(lin * c.a, c.a);
    }
    return c;
}
"#;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct GpuVertex {
        pos: [f32; 2],
        uv: [f32; 2],
        color: [u8; 4],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct EguiParams {
        screen_size: [f32; 2],
        sdr_white: f32,
        output_hdr: u32,
    }

    struct GpuTex {
        tex: usize,
        srv: usize,
        width: u32,
        height: u32,
        rev: u64,
    }

    impl Drop for GpuTex {
        fn drop(&mut self) {
            release(self.srv);
            release(self.tex);
        }
    }

    struct DrawBatch {
        scissor: [i32; 4],
        tex_id: egui::TextureId,
        index_start: u32,
        index_count: u32,
        base_vertex: i32,
    }

    /// Cached compiled GPU geometry for one layer namespace (`0` = underlay, `1` = overlay),
    /// eliminating per-game-frame CPU tessellation flattening and `WRITE_DISCARD` uploads
    /// whenever the UI layer is static.
    #[derive(Default)]
    struct LayerMesh {
        vb: usize,
        vb_cap: usize,
        ib: usize,
        ib_cap: usize,
        batches: Vec<DrawBatch>,
        /// `(layer_rev, target_w, target_h)` for the cached VB/IB/batches (`layer_rev == 0` disables caching).
        cached_key: (u64, u32, u32),
    }

    impl LayerMesh {
        fn release(&mut self) {
            release(self.ib);
            release(self.vb);
            self.ib = 0;
            self.vb = 0;
            self.ib_cap = 0;
            self.vb_cap = 0;
            self.batches.clear();
            self.cached_key = (0, 0, 0);
        }

        fn ensure_buffers(&mut self, dev: usize, verts: usize, idxs: usize) -> bool {
            if verts > self.vb_cap {
                release(self.vb);
                self.vb = 0;
                let cap = verts.next_power_of_two().max(1024);
                let bytes = (cap * std::mem::size_of::<GpuVertex>()) as u32;
                // D3D11_USAGE_DYNAMIC = 2, D3D11_BIND_VERTEX_BUFFER = 1, D3D11_CPU_ACCESS_WRITE = 0x10000.
                let desc: [u32; 6] = [bytes, 2, 1, 0x10000, 0, 0];
                if vcall!(
                    dev,
                    3,
                    fn(*const u32, usize, *mut usize) -> i32,
                    desc.as_ptr(),
                    0,
                    &mut self.vb
                ) < 0
                {
                    self.vb_cap = 0;
                    return false;
                }
                self.vb_cap = cap;
            }
            if idxs > self.ib_cap {
                release(self.ib);
                self.ib = 0;
                let cap = idxs.next_power_of_two().max(2048);
                let bytes = (cap * std::mem::size_of::<u32>()) as u32;
                // D3D11_USAGE_DYNAMIC = 2, D3D11_BIND_INDEX_BUFFER = 2, D3D11_CPU_ACCESS_WRITE = 0x10000.
                let desc: [u32; 6] = [bytes, 2, 2, 0x10000, 0, 0];
                if vcall!(
                    dev,
                    3,
                    fn(*const u32, usize, *mut usize) -> i32,
                    desc.as_ptr(),
                    0,
                    &mut self.ib
                ) < 0
                {
                    self.ib_cap = 0;
                    return false;
                }
                self.ib_cap = cap;
            }
            true
        }
    }

    /// Per-device D3D11 pipeline and dynamic vertex/index/texture caches for rendering
    /// `egui` tessellated meshes on the compositor swap chain.
    pub struct D3d11Egui {
        vs: usize,
        ps: usize,
        layout: usize,
        cb: usize,
        last_params: Option<[u32; 4]>,
        /// Per-layer cached vertex/index buffers & coalesced draw batches (`0` = underlay, `1` = overlay).
        meshes: [LayerMesh; 2],
        /// Reusable CPU staging scratch buffers (zero steady-state allocs even on UI redraws).
        verts_scratch: Vec<GpuVertex>,
        idxs_scratch: Vec<u32>,
        /// GPU textures mirrored per layer namespace (`0` = underlay, `1` = overlay).
        textures: [HashMap<egui::TextureId, GpuTex>; 2],
    }

    impl Drop for D3d11Egui {
        fn drop(&mut self) {
            self.textures[0].clear();
            self.textures[1].clear();
            self.meshes[0].release();
            self.meshes[1].release();
            for o in [self.cb, self.layout, self.ps, self.vs] {
                release(o);
            }
        }
    }

    fn compile_egui(entry: &std::ffi::CStr, target: &std::ffi::CStr) -> Option<Vec<u8>> {
        type Compile = unsafe extern "system" fn(
            *const u8,
            usize,
            *const i8,
            usize,
            usize,
            *const i8,
            *const i8,
            u32,
            u32,
            *mut usize,
            *mut usize,
        ) -> i32;
        let f: Compile = unsafe {
            std::mem::transmute(super::super::gpu::system_proc_pub(
                "d3dcompiler_47.dll",
                c"D3DCompile",
            )?)
        };
        let (mut code, mut errors) = (0usize, 0usize);
        let hr = unsafe {
            f(
                EGUI_HLSL.as_ptr(),
                EGUI_HLSL.len(),
                std::ptr::null(),
                0,
                0,
                entry.as_ptr(),
                target.as_ptr(),
                0,
                0,
                &mut code,
                &mut errors,
            )
        };
        release(errors);
        if hr < 0 || code == 0 {
            return None;
        }
        let p = vcall!(code, 3, fn() -> *const u8);
        let n = vcall!(code, 4, fn() -> usize);
        let out = unsafe { std::slice::from_raw_parts(p, n) }.to_vec();
        release(code);
        Some(out)
    }

    #[repr(C)]
    struct InputElemDesc {
        semantic_name: *const i8,
        semantic_index: u32,
        format: u32,
        input_slot: u32,
        aligned_byte_offset: u32,
        input_slot_class: u32,
        instance_data_step_rate: u32,
    }

    impl D3d11Egui {
        pub fn new(dev: usize) -> Option<D3d11Egui> {
            let vs_bc = compile_egui(c"egui_vs", c"vs_4_0")?;
            let ps_bc = compile_egui(c"egui_ps", c"ps_4_0")?;
            let mut vs = 0usize;
            let mut ps = 0usize;
            let mut layout = 0usize;
            let mut cb = 0usize;
            // DXGI_FORMAT_R32G32_FLOAT = 16, DXGI_FORMAT_R8G8B8A8_UNORM = 28.
            let elems = [
                InputElemDesc {
                    semantic_name: c"POSITION".as_ptr(),
                    semantic_index: 0,
                    format: 16,
                    input_slot: 0,
                    aligned_byte_offset: 0,
                    input_slot_class: 0,
                    instance_data_step_rate: 0,
                },
                InputElemDesc {
                    semantic_name: c"TEXCOORD".as_ptr(),
                    semantic_index: 0,
                    format: 16,
                    input_slot: 0,
                    aligned_byte_offset: 8,
                    input_slot_class: 0,
                    instance_data_step_rate: 0,
                },
                InputElemDesc {
                    semantic_name: c"COLOR".as_ptr(),
                    semantic_index: 0,
                    format: 28,
                    input_slot: 0,
                    aligned_byte_offset: 16,
                    input_slot_class: 0,
                    instance_data_step_rate: 0,
                },
            ];
            let cb_desc: [u32; 6] = [std::mem::size_of::<EguiParams>() as u32, 0, 0x4, 0, 0, 0];
            let ok = vcall!(
                dev,
                12,
                fn(*const u8, usize, usize, *mut usize) -> i32,
                vs_bc.as_ptr(),
                vs_bc.len(),
                0,
                &mut vs
            ) >= 0
                && vcall!(
                    dev,
                    15,
                    fn(*const u8, usize, usize, *mut usize) -> i32,
                    ps_bc.as_ptr(),
                    ps_bc.len(),
                    0,
                    &mut ps
                ) >= 0
                && vcall!(
                    dev,
                    11,
                    fn(*const InputElemDesc, u32, *const u8, usize, *mut usize) -> i32,
                    elems.as_ptr(),
                    elems.len() as u32,
                    vs_bc.as_ptr(),
                    vs_bc.len(),
                    &mut layout
                ) >= 0
                && vcall!(
                    dev,
                    3,
                    fn(*const u32, usize, *mut usize) -> i32,
                    cb_desc.as_ptr(),
                    0,
                    &mut cb
                ) >= 0;
            if !ok {
                for o in [cb, layout, ps, vs] {
                    release(o);
                }
                return None;
            }
            Some(D3d11Egui {
                vs,
                ps,
                layout,
                cb,
                last_params: None,
                meshes: [LayerMesh::default(), LayerMesh::default()],
                verts_scratch: Vec::new(),
                idxs_scratch: Vec::new(),
                textures: [HashMap::new(), HashMap::new()],
            })
        }

        /// Releases all D3D11 GPU textures & SRVs for layer namespace `ns` (`0` = underlay, `1` = overlay).
        pub fn evict_slot(&mut self, ns: usize) {
            if let Some(map) = self.textures.get_mut(ns) {
                map.clear();
            }
            if let Some(m) = self.meshes.get_mut(ns) {
                m.cached_key = (0, 0, 0);
            }
        }

        fn sync_textures(&mut self, dev: usize, ctx: usize, ns: usize, cache: &EguiTextureCache) {
            let map = &mut self.textures[ns];
            map.retain(|id, _| cache.get(id).is_some());
            for (&id, c) in cache.iter() {
                if map.get(&id).is_some_and(|g| g.rev == c.rev) {
                    continue;
                }
                if c.width == 0 || c.height == 0 || c.rgba.len() < (c.width * c.height * 4) as usize
                {
                    continue;
                }
                // Update DEFAULT texture in place when dimensions match (avoids destroying
                // and recreating the entire font atlas texture + SRV on glyph patches).
                if let Some(existing) = map.get_mut(&id)
                    && existing.width == c.width
                    && existing.height == c.height
                {
                    vcall!(
                        ctx,
                        48,
                        fn(usize, u32, usize, *const u8, u32, u32) -> (),
                        existing.tex,
                        0,
                        0,
                        c.rgba.as_ptr(),
                        c.width * 4,
                        0
                    );
                    existing.rev = c.rev;
                    continue;
                }
                // DXGI_FORMAT_R8G8B8A8_UNORM = 28, DEFAULT = 0, SHADER_RESOURCE = 0x8.
                let desc: [u32; 11] = [c.width, c.height, 1, 1, 28, 1, 0, 0, 0x8, 0, 0];
                #[repr(C)]
                struct SubData {
                    mem: *const u8,
                    pitch: u32,
                    slice_pitch: u32,
                }
                let init = SubData {
                    mem: c.rgba.as_ptr(),
                    pitch: c.width * 4,
                    slice_pitch: 0,
                };
                let (mut tex, mut srv) = (0usize, 0usize);
                if vcall!(
                    dev,
                    5,
                    fn(*const u32, *const SubData, *mut usize) -> i32,
                    desc.as_ptr(),
                    &init,
                    &mut tex
                ) >= 0
                    && vcall!(
                        dev,
                        7,
                        fn(usize, usize, *mut usize) -> i32,
                        tex,
                        0,
                        &mut srv
                    ) >= 0
                {
                    map.insert(
                        id,
                        GpuTex {
                            tex,
                            srv,
                            width: c.width,
                            height: c.height,
                            rev: c.rev,
                        },
                    );
                } else {
                    release(srv);
                    release(tex);
                }
            }
        }

        /// Draws one tessellated `EguiLayer` into the currently bound D3D11 render target.
        #[cfg(test)]
        #[allow(clippy::too_many_arguments)]
        pub fn draw(
            &mut self,
            dev: usize,
            ctx: usize,
            ns: usize,
            cache: &EguiTextureCache,
            layer: &EguiLayer,
            target_size: (u32, u32),
            hdr: bool,
            sdr_white: f32,
            blend: usize,
            raster_scissor: usize,
            depth: usize,
            sampler: usize,
        ) {
            self.draw_rev(
                dev,
                ctx,
                ns,
                cache,
                layer,
                0,
                target_size,
                hdr,
                sdr_white,
                blend,
                raster_scissor,
                depth,
                sampler,
            );
        }

        /// Draws one tessellated `EguiLayer` into the currently bound D3D11 render target.
        /// When `layer_rev != 0` matches the cached revision & `target_size`, skips all CPU
        /// vertex rebuilding and GPU VB/IB uploads (zero allocations on static UI frames).
        #[allow(clippy::too_many_arguments)]
        pub fn draw_rev(
            &mut self,
            dev: usize,
            ctx: usize,
            ns: usize,
            cache: &EguiTextureCache,
            layer: &EguiLayer,
            layer_rev: u64,
            target_size: (u32, u32),
            hdr: bool,
            sdr_white: f32,
            blend: usize,
            raster_scissor: usize,
            depth: usize,
            sampler: usize,
        ) {
            if target_size.0 == 0 || target_size.1 == 0 || layer.shapes.is_empty() {
                return;
            }
            self.sync_textures(dev, ctx, ns, cache);
            let cache_key = (layer_rev, target_size.0, target_size.1);
            let hit = layer_rev != 0
                && self.meshes[ns].cached_key == cache_key
                && self.meshes[ns].vb != 0
                && self.meshes[ns].ib != 0;
            if !hit {
                let ppp = layer.pixels_per_point.max(0.25);
                self.verts_scratch.clear();
                self.idxs_scratch.clear();
                let mesh_slot = &mut self.meshes[ns];
                mesh_slot.batches.clear();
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
                    let base = self.verts_scratch.len() as u32;
                    let index_start = self.idxs_scratch.len() as u32;
                    for v in &mesh.vertices {
                        self.verts_scratch.push(GpuVertex {
                            pos: [v.pos.x * ppp, v.pos.y * ppp],
                            uv: [v.uv.x, v.uv.y],
                            color: v.color.to_array(),
                        });
                    }
                    // Bake `base` into indices so consecutive batches with identical
                    // `(scissor, tex_id)` coalesce into one DrawIndexed call.
                    self.idxs_scratch.reserve(mesh.indices.len());
                    for &idx in &mesh.indices {
                        self.idxs_scratch.push(base + idx);
                    }
                    let scissor = [left, top, right, bottom];
                    if let Some(prev) = mesh_slot.batches.last_mut()
                        && prev.scissor == scissor
                        && prev.tex_id == mesh.texture_id
                    {
                        prev.index_count += mesh.indices.len() as u32;
                    } else {
                        mesh_slot.batches.push(DrawBatch {
                            scissor,
                            tex_id: mesh.texture_id,
                            index_start,
                            index_count: mesh.indices.len() as u32,
                            base_vertex: 0,
                        });
                    }
                }
                if mesh_slot.batches.is_empty()
                    || !mesh_slot.ensure_buffers(
                        dev,
                        self.verts_scratch.len(),
                        self.idxs_scratch.len(),
                    )
                {
                    mesh_slot.cached_key = (0, 0, 0);
                    return;
                }
                // Upload vertex and index data once per revision with WRITE_DISCARD (4).
                let mut mapped = [0usize; 2];
                if vcall!(
                    ctx,
                    14,
                    fn(usize, u32, u32, u32, *mut [usize; 2]) -> i32,
                    mesh_slot.vb,
                    0,
                    4,
                    0,
                    &mut mapped
                ) < 0
                {
                    mesh_slot.cached_key = (0, 0, 0);
                    return;
                }
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.verts_scratch.as_ptr(),
                        mapped[0] as *mut GpuVertex,
                        self.verts_scratch.len(),
                    );
                }
                vcall!(ctx, 15, fn(usize, u32) -> (), mesh_slot.vb, 0);

                if vcall!(
                    ctx,
                    14,
                    fn(usize, u32, u32, u32, *mut [usize; 2]) -> i32,
                    mesh_slot.ib,
                    0,
                    4,
                    0,
                    &mut mapped
                ) < 0
                {
                    mesh_slot.cached_key = (0, 0, 0);
                    return;
                }
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.idxs_scratch.as_ptr(),
                        mapped[0] as *mut u32,
                        self.idxs_scratch.len(),
                    );
                }
                vcall!(ctx, 15, fn(usize, u32) -> (), mesh_slot.ib, 0);
                mesh_slot.cached_key = cache_key;
            }

            let mesh_slot = &self.meshes[ns];
            if mesh_slot.batches.is_empty() {
                return;
            }
            let params_key = [
                target_size.0,
                target_size.1,
                sdr_white.to_bits(),
                u32::from(hdr),
            ];
            if self.last_params != Some(params_key) {
                let params = EguiParams {
                    screen_size: [target_size.0 as f32, target_size.1 as f32],
                    sdr_white,
                    output_hdr: u32::from(hdr),
                };
                vcall!(
                    ctx,
                    48,
                    fn(usize, u32, usize, *const EguiParams, u32, u32) -> (),
                    self.cb,
                    0,
                    0,
                    &params,
                    0,
                    0
                );
                self.last_params = Some(params_key);
            }

            let vp: [f32; 6] = [
                0.0,
                0.0,
                target_size.0 as f32,
                target_size.1 as f32,
                0.0,
                1.0,
            ];
            vcall!(ctx, 44, fn(u32, *const [f32; 6]) -> (), 1, &vp);
            vcall!(
                ctx,
                35,
                fn(usize, *const f32, u32) -> (),
                blend,
                [0f32; 4].as_ptr(),
                0xffff_ffff
            );
            vcall!(ctx, 36, fn(usize, u32) -> (), depth, 0);
            vcall!(ctx, 43, fn(usize) -> (), raster_scissor);
            vcall!(ctx, 17, fn(usize) -> (), self.layout);
            vcall!(ctx, 24, fn(u32) -> (), 4); // D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST
            let stride = std::mem::size_of::<GpuVertex>() as u32;
            let offset = 0u32;
            // IASetVertexBuffers (18), IASetIndexBuffer (19, R32_UINT = 42).
            vcall!(
                ctx,
                18,
                fn(u32, u32, *const usize, *const u32, *const u32) -> (),
                0,
                1,
                &mesh_slot.vb,
                &stride,
                &offset
            );
            vcall!(ctx, 19, fn(usize, u32, u32) -> (), mesh_slot.ib, 42, 0);
            vcall!(ctx, 11, fn(usize, usize, u32) -> (), self.vs, 0, 0);
            vcall!(ctx, 9, fn(usize, usize, u32) -> (), self.ps, 0, 0);
            vcall!(ctx, 7, fn(u32, u32, *const usize) -> (), 0, 1, &self.cb); // VSSetConstantBuffers
            vcall!(ctx, 16, fn(u32, u32, *const usize) -> (), 0, 1, &self.cb); // PSSetConstantBuffers
            vcall!(ctx, 10, fn(u32, u32, *const usize) -> (), 0, 1, &sampler);

            let map = &self.textures[ns];
            let mut bound_tex: Option<egui::TextureId> = None;
            let mut bound_scissor: Option<[i32; 4]> = None;
            for b in &mesh_slot.batches {
                let Some(tex) = map.get(&b.tex_id) else {
                    continue;
                };
                if bound_scissor != Some(b.scissor) {
                    vcall!(ctx, 45, fn(u32, *const [i32; 4]) -> (), 1, &b.scissor);
                    bound_scissor = Some(b.scissor);
                }
                if bound_tex != Some(b.tex_id) {
                    vcall!(ctx, 8, fn(u32, u32, *const usize) -> (), 0, 1, &tex.srv);
                    bound_tex = Some(b.tex_id);
                }
                // ID3D11DeviceContext::DrawIndexed is slot 12.
                vcall!(
                    ctx,
                    12,
                    fn(u32, u32, i32) -> (),
                    b.index_count,
                    b.index_start,
                    b.base_vertex
                );
            }
            let null = 0usize;
            vcall!(ctx, 8, fn(u32, u32, *const usize) -> (), 0, 1, &null);
            vcall!(ctx, 45, fn(u32, usize) -> (), 0, 0);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Renders a real `egui` panel through `D3d11Egui` on a D3D11 WARP software device
        /// in both SDR (`R8G8B8A8_UNORM`) and HDR scRGB (`R16G16B16A16_FLOAT`) and verifies
        /// visible pixels and HDR white scaling.
        #[test]
        fn d3d11_egui_renders_panel_in_sdr_and_hdr_scrgb() {
            type Create = unsafe extern "system" fn(
                usize,
                u32,
                usize,
                u32,
                *const u32,
                u32,
                u32,
                *mut usize,
                *mut u32,
                *mut usize,
            ) -> i32;
            let create: Create = unsafe {
                std::mem::transmute(
                    super::super::super::gpu::system_proc_pub("d3d11.dll", c"D3D11CreateDevice")
                        .expect("d3d11"),
                )
            };
            let (mut dev, mut ctx, mut fl) = (0usize, 0usize, 0u32);
            // D3D_DRIVER_TYPE_WARP = 5, D3D11_SDK_VERSION = 7.
            assert!(
                unsafe {
                    create(
                        0,
                        5,
                        0,
                        0,
                        std::ptr::null(),
                        0,
                        7,
                        &mut dev,
                        &mut fl,
                        &mut ctx,
                    )
                } >= 0
            );

            let mut egui_gpu = D3d11Egui::new(dev).expect("compile egui shaders");

            // Build shared blend, raster_scissor, depth, sampler states.
            let mut blend_desc = [0u32; 2 + 8 * 8];
            blend_desc[2] = 1;
            blend_desc[3] = 2;
            blend_desc[4] = 6;
            blend_desc[5] = 1;
            blend_desc[6] = 2;
            blend_desc[7] = 6;
            blend_desc[8] = 1;
            blend_desc[9] = 0xf;
            let raster_desc: [u32; 10] = [3, 1, 0, 0, 0, 0, 1, 1, 0, 0];
            let depth_desc: [u32; 13] = [0, 0, 8, 0, 0xffff, 1, 1, 1, 8, 1, 1, 1, 8];
            let mut smp_desc = [0u32; 13];
            smp_desc[0] = 0x15;
            smp_desc[1] = 3;
            smp_desc[2] = 3;
            smp_desc[3] = 3;
            smp_desc[5] = 1;
            smp_desc[6] = 1;
            smp_desc[12] = f32::MAX.to_bits();
            let (mut blend, mut raster, mut depth, mut sampler) = (0usize, 0usize, 0usize, 0usize);
            assert!(
                vcall!(
                    dev,
                    20,
                    fn(*const u32, *mut usize) -> i32,
                    blend_desc.as_ptr(),
                    &mut blend
                ) >= 0
            );
            assert!(
                vcall!(
                    dev,
                    21,
                    fn(*const u32, *mut usize) -> i32,
                    depth_desc.as_ptr(),
                    &mut depth
                ) >= 0
            );
            assert!(
                vcall!(
                    dev,
                    22,
                    fn(*const u32, *mut usize) -> i32,
                    raster_desc.as_ptr(),
                    &mut raster
                ) >= 0
            );
            assert!(
                vcall!(
                    dev,
                    23,
                    fn(*const u32, *mut usize) -> i32,
                    smp_desc.as_ptr(),
                    &mut sampler
                ) >= 0
            );

            // Generate a real egui frame with a solid white box.
            let ectx = egui::Context::default();
            ectx.set_pixels_per_point(1.0);
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(128.0, 128.0),
                )),
                ..Default::default()
            };
            let out = ectx.run_ui(raw, |ui| {
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(egui::pos2(16.0, 16.0), egui::vec2(64.0, 64.0)),
                    0.0,
                    egui::Color32::WHITE,
                );
            });
            let mut cache = EguiTextureCache::default();
            cache.apply_delta(out.textures_delta);
            let shapes = ectx.tessellate(out.shapes, 1.0);
            let layer = EguiLayer {
                shapes,
                pixels_per_point: 1.0,
            };

            // 1. SDR R8G8B8A8_UNORM (28) render target.
            let rt_desc: [u32; 11] = [128, 128, 1, 1, 28, 1, 0, 0, 0x20, 0, 0];
            let stg_desc: [u32; 11] = [128, 128, 1, 1, 28, 1, 0, 3, 0, 0x20000, 0];
            let (mut rt, mut rtv, mut stg) = (0usize, 0usize, 0usize);
            assert!(
                vcall!(
                    dev,
                    5,
                    fn(*const u32, usize, *mut usize) -> i32,
                    rt_desc.as_ptr(),
                    0,
                    &mut rt
                ) >= 0
            );
            assert!(vcall!(dev, 9, fn(usize, usize, *mut usize) -> i32, rt, 0, &mut rtv) >= 0);
            assert!(
                vcall!(
                    dev,
                    5,
                    fn(*const u32, usize, *mut usize) -> i32,
                    stg_desc.as_ptr(),
                    0,
                    &mut stg
                ) >= 0
            );
            let clear = [0.0f32, 0.0, 0.0, 0.0];
            vcall!(ctx, 50, fn(usize, *const f32) -> (), rtv, clear.as_ptr());
            vcall!(ctx, 33, fn(u32, *const usize, usize) -> (), 1, &rtv, 0);
            egui_gpu.draw(
                dev,
                ctx,
                0,
                &cache,
                &layer,
                (128, 128),
                false,
                1.0,
                blend,
                raster,
                depth,
                sampler,
            );
            vcall!(ctx, 47, fn(usize, usize) -> (), stg, rt); // CopyResource
            let mut mapped = [0usize; 2];
            assert!(
                vcall!(
                    ctx,
                    14,
                    fn(usize, u32, u32, u32, *mut [usize; 2]) -> i32,
                    stg,
                    0,
                    1,
                    0,
                    &mut mapped
                ) >= 0
            );
            let pitch = mapped[1] & 0xffff_ffff;
            let px_inside = unsafe {
                std::slice::from_raw_parts((mapped[0] + 40 * pitch + 40 * 4) as *const u8, 4)
            };
            let px_outside = unsafe {
                std::slice::from_raw_parts((mapped[0] + 4 * pitch + 4 * 4) as *const u8, 4)
            };
            assert_eq!(px_inside, &[255, 255, 255, 255], "SDR white box rendered");
            assert_eq!(px_outside, &[0, 0, 0, 0], "outside box stays transparent");
            vcall!(ctx, 15, fn(usize, u32) -> (), stg, 0);

            // 2. HDR scRGB R16G16B16A16_FLOAT (10) render target at sdr_white = 2.5 (200 nits).
            let hdr_rt_desc: [u32; 11] = [128, 128, 1, 1, 10, 1, 0, 0, 0x20, 0, 0];
            let hdr_stg_desc: [u32; 11] = [128, 128, 1, 1, 10, 1, 0, 3, 0, 0x20000, 0];
            let (mut hrt, mut hrtv, mut hstg) = (0usize, 0usize, 0usize);
            assert!(
                vcall!(
                    dev,
                    5,
                    fn(*const u32, usize, *mut usize) -> i32,
                    hdr_rt_desc.as_ptr(),
                    0,
                    &mut hrt
                ) >= 0
            );
            assert!(
                vcall!(
                    dev,
                    9,
                    fn(usize, usize, *mut usize) -> i32,
                    hrt,
                    0,
                    &mut hrtv
                ) >= 0
            );
            assert!(
                vcall!(
                    dev,
                    5,
                    fn(*const u32, usize, *mut usize) -> i32,
                    hdr_stg_desc.as_ptr(),
                    0,
                    &mut hstg
                ) >= 0
            );
            vcall!(ctx, 50, fn(usize, *const f32) -> (), hrtv, clear.as_ptr());
            vcall!(ctx, 33, fn(u32, *const usize, usize) -> (), 1, &hrtv, 0);
            egui_gpu.draw(
                dev,
                ctx,
                0,
                &cache,
                &layer,
                (128, 128),
                true,
                2.5,
                blend,
                raster,
                depth,
                sampler,
            );
            vcall!(ctx, 47, fn(usize, usize) -> (), hstg, hrt);
            assert!(
                vcall!(
                    ctx,
                    14,
                    fn(usize, u32, u32, u32, *mut [usize; 2]) -> i32,
                    hstg,
                    0,
                    1,
                    0,
                    &mut mapped
                ) >= 0
            );
            let hpitch = mapped[1] & 0xffff_ffff;
            let f16_to_f32 = |h: u16| -> f32 {
                let s = u32::from((h >> 15) & 1) << 31;
                let e = i32::from((h >> 10) & 0x1f);
                let m = u32::from(h & 0x3ff);
                if e == 0 {
                    0.0
                } else {
                    f32::from_bits(s | (((e - 15 + 127) as u32) << 23) | (m << 13))
                }
            };
            let hpx = unsafe {
                std::slice::from_raw_parts((mapped[0] + 40 * hpitch + 40 * 8) as *const u16, 4)
            };
            let r_lin = f16_to_f32(hpx[0]);
            let a_lin = f16_to_f32(hpx[3]);
            assert!(
                (r_lin - 2.5).abs() < 0.05,
                "HDR scRGB white scaled to sdr_white=2.5, got {r_lin}"
            );
            assert!(
                (a_lin - 1.0).abs() < 0.01,
                "HDR scRGB alpha=1.0, got {a_lin}"
            );
            vcall!(ctx, 15, fn(usize, u32) -> (), hstg, 0);

            for o in [
                hstg, hrtv, hrt, stg, rtv, rt, sampler, depth, raster, blend, ctx, dev,
            ] {
                release(o);
            }
        }
    }
}
