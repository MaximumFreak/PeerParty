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

impl CachedTexture {
    /// Returns the tight RGBA8 byte size (`width * height * 4`) when the texture has
    /// non-zero dimensions and `rgba` contains at least that many bytes.
    pub fn byte_len(&self) -> Option<usize> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let bytes = (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(4)?;
        (self.rgba.len() >= bytes).then_some(bytes)
    }

    /// Whether this texture should be sampled with bilinear filtering (`true`) or nearest-neighbor (`false`).
    pub fn uses_linear_filter(&self) -> bool {
        self.options.magnification != egui::TextureFilter::Nearest
    }
}

/// Shared GPU vertex layout for tessellated `egui` meshes across both D3D11 and Vulkan.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EguiVertex {
    pub pos: [f32; 2],
    pub uv: [f32; 2],
    pub color: [u8; 4],
}

const _: () = assert!(std::mem::size_of::<EguiVertex>() == 20);

/// Clipped pixel scissor rectangle in target-space coordinates (`[x, y, width, height]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EguiScissor {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl EguiScissor {
    /// Vulkan `VkRect2D` layout: `[offset.x, offset.y, extent.width, extent.height]`.
    pub const fn to_vk(self) -> [u32; 4] {
        [self.x, self.y, self.width, self.height]
    }

    /// D3D11 `D3D11_RECT` layout: `[left, top, right, bottom]`.
    pub const fn to_d3d11(self) -> [i32; 4] {
        let left = self.x as i32;
        let top = self.y as i32;
        [
            left,
            top,
            left.saturating_add(self.width as i32),
            top.saturating_add(self.height as i32),
        ]
    }
}

/// Coalesced GPU draw batch sharing a single `(scissor, tex_id)` state with base-vertex
/// offsets already baked into `idxs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EguiDrawBatch {
    pub scissor: EguiScissor,
    pub tex_id: egui::TextureId,
    pub index_start: u32,
    pub index_count: u32,
}

/// Returns `true` when cached GPU vertex/index buffers can be reused without re-flattening
/// or re-uploading `egui` meshes (`layer_rev == 0` disables caching).
pub fn egui_mesh_cache_hit<K: Eq>(
    layer_rev: u64,
    cached_key: &K,
    current_key: &K,
    buffers_ready: bool,
) -> bool {
    layer_rev != 0 && buffers_ready && cached_key == current_key
}

/// Backend-agnostic geometry preparation: flattens tessellated `egui` meshes into `verts`,
/// `idxs` (with base vertex baked in), and coalesced `(scissor, tex_id)` draw batches
/// clipped to `target_size`.
pub fn build_egui_batches(
    layer: &EguiLayer,
    target_size: (u32, u32),
    verts: &mut Vec<EguiVertex>,
    idxs: &mut Vec<u32>,
    batches: &mut Vec<EguiDrawBatch>,
) {
    verts.clear();
    idxs.clear();
    batches.clear();
    if target_size.0 == 0 || target_size.1 == 0 || layer.shapes.is_empty() {
        return;
    }
    let ppp = layer.pixels_per_point.max(0.25);
    let (tw, th) = (
        i32::try_from(target_size.0).unwrap_or(i32::MAX),
        i32::try_from(target_size.1).unwrap_or(i32::MAX),
    );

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
        let Ok(index_len) = u32::try_from(mesh.indices.len()) else {
            break;
        };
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
        let scissor = EguiScissor {
            x: left as u32,
            y: top as u32,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
        };
        if let Some(prev) = batches.last_mut()
            && prev.scissor == scissor
            && prev.tex_id == mesh.texture_id
            && let Some(new_count) = prev.index_count.checked_add(index_len)
        {
            prev.index_count = new_count;
        } else {
            batches.push(EguiDrawBatch {
                scissor,
                tex_id: mesh.texture_id,
                index_start,
                index_count: index_len,
            });
        }
    }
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
    use peerparty_base::com::d3d11::{
        ID3D11BlendState, ID3D11Buffer, ID3D11DepthStencilState, ID3D11Device, ID3D11DeviceContext,
        ID3D11InputLayout, ID3D11PixelShader, ID3D11RasterizerState, ID3D11SamplerState,
        ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, ID3DBlob, InputElementDesc,
        Texture2dDesc,
    };
    use peerparty_base::com::{ComPtr, ComRef};

    use super::{
        EguiDrawBatch, EguiLayer, EguiTextureCache, EguiVertex, build_egui_batches,
        egui_mesh_cache_hit,
    };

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
    struct EguiParams {
        screen_size: [f32; 2],
        sdr_white: f32,
        output_hdr: u32,
    }

    struct GpuTex {
        srv: ComPtr<ID3D11ShaderResourceView>,
        tex: ComPtr<ID3D11Texture2D>,
        width: u32,
        height: u32,
        rev: u64,
    }

    /// Cached compiled GPU geometry for one layer namespace (`0` = underlay, `1` = overlay),
    /// eliminating per-game-frame CPU tessellation flattening and `WRITE_DISCARD` uploads
    /// whenever the UI layer is static.
    #[derive(Default)]
    struct LayerMesh {
        ib: Option<ComPtr<ID3D11Buffer>>,
        ib_cap: usize,
        vb: Option<ComPtr<ID3D11Buffer>>,
        vb_cap: usize,
        batches: Vec<EguiDrawBatch>,
        /// `(layer_rev, target_w, target_h)` for the cached VB/IB/batches (`layer_rev == 0` disables caching).
        cached_key: (u64, u32, u32),
    }

    impl LayerMesh {
        fn ensure_buffers(
            &mut self,
            dev: &ComPtr<ID3D11Device>,
            verts: usize,
            idxs: usize,
        ) -> bool {
            if verts > self.vb_cap {
                self.vb = None;
                let cap = verts.next_power_of_two().max(1024);
                let bytes = (cap * std::mem::size_of::<EguiVertex>()) as u32;
                // D3D11_USAGE_DYNAMIC = 2, D3D11_BIND_VERTEX_BUFFER = 1, D3D11_CPU_ACCESS_WRITE = 0x10000.
                let desc: [u32; 6] = [bytes, 2, 1, 0x10000, 0, 0];
                let Ok(vb) = dev.create_buffer(&desc) else {
                    self.vb_cap = 0;
                    return false;
                };
                self.vb = Some(vb);
                self.vb_cap = cap;
            }
            if idxs > self.ib_cap {
                self.ib = None;
                let cap = idxs.next_power_of_two().max(2048);
                let bytes = (cap * std::mem::size_of::<u32>()) as u32;
                // D3D11_USAGE_DYNAMIC = 2, D3D11_BIND_INDEX_BUFFER = 2, D3D11_CPU_ACCESS_WRITE = 0x10000.
                let desc: [u32; 6] = [bytes, 2, 2, 0x10000, 0, 0];
                let Ok(ib) = dev.create_buffer(&desc) else {
                    self.ib_cap = 0;
                    return false;
                };
                self.ib = Some(ib);
                self.ib_cap = cap;
            }
            true
        }
    }

    /// Per-device D3D11 pipeline and dynamic vertex/index/texture caches for rendering
    /// `egui` tessellated meshes on the compositor swap chain.
    pub struct D3d11Egui {
        /// GPU textures mirrored per layer namespace (`0` = underlay, `1` = overlay).
        textures: [HashMap<egui::TextureId, GpuTex>; 2],
        /// Per-layer cached vertex/index buffers & coalesced draw batches (`0` = underlay, `1` = overlay).
        meshes: [LayerMesh; 2],
        cb: ComPtr<ID3D11Buffer>,
        layout: ComPtr<ID3D11InputLayout>,
        ps: ComPtr<ID3D11PixelShader>,
        vs: ComPtr<ID3D11VertexShader>,
        last_params: Option<[u32; 4]>,
        /// Reusable CPU staging scratch buffers (zero steady-state allocs even on UI redraws).
        verts_scratch: Vec<EguiVertex>,
        idxs_scratch: Vec<u32>,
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
        let _errors = unsafe { ComPtr::<ID3DBlob>::from_raw(errors) };
        if hr < 0 {
            return None;
        }
        let code = unsafe { ComPtr::<ID3DBlob>::from_raw(code) }?;
        Some(code.as_bytes().to_vec())
    }

    impl D3d11Egui {
        pub fn new(dev: usize) -> Option<D3d11Egui> {
            let dev = unsafe { ComRef::<ID3D11Device>::from_raw(dev) }?;
            let vs_bc = compile_egui(c"egui_vs", c"vs_4_0")?;
            let ps_bc = compile_egui(c"egui_ps", c"ps_4_0")?;
            // DXGI_FORMAT_R32G32_FLOAT = 16, DXGI_FORMAT_R8G8B8A8_UNORM = 28.
            let elems = [
                InputElementDesc {
                    semantic_name: c"POSITION".as_ptr(),
                    semantic_index: 0,
                    format: 16,
                    input_slot: 0,
                    aligned_byte_offset: 0,
                    input_slot_class: 0,
                    instance_data_step_rate: 0,
                },
                InputElementDesc {
                    semantic_name: c"TEXCOORD".as_ptr(),
                    semantic_index: 0,
                    format: 16,
                    input_slot: 0,
                    aligned_byte_offset: 8,
                    input_slot_class: 0,
                    instance_data_step_rate: 0,
                },
                InputElementDesc {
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
            let vs = dev.create_vertex_shader(&vs_bc).ok()?;
            let ps = dev.create_pixel_shader(&ps_bc).ok()?;
            let layout = dev.create_input_layout(&elems, &vs_bc).ok()?;
            let cb = dev.create_buffer(&cb_desc).ok()?;
            Some(D3d11Egui {
                textures: [HashMap::new(), HashMap::new()],
                meshes: [LayerMesh::default(), LayerMesh::default()],
                cb,
                layout,
                ps,
                vs,
                last_params: None,
                verts_scratch: Vec::new(),
                idxs_scratch: Vec::new(),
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

        fn sync_textures(
            &mut self,
            dev: &ComPtr<ID3D11Device>,
            ctx: &ComPtr<ID3D11DeviceContext>,
            ns: usize,
            cache: &EguiTextureCache,
        ) {
            let map = &mut self.textures[ns];
            map.retain(|id, _| cache.get(id).is_some());
            for (&id, c) in cache.iter() {
                if map.get(&id).is_some_and(|g| g.rev == c.rev) {
                    continue;
                }
                if c.byte_len().is_none() {
                    continue;
                }
                // Update DEFAULT texture in place when dimensions match (avoids destroying
                // and recreating the entire font atlas texture + SRV on glyph patches).
                if let Some(existing) = map.get_mut(&id)
                    && existing.width == c.width
                    && existing.height == c.height
                {
                    unsafe {
                        ctx.update_subresource(
                            &existing.tex,
                            0,
                            c.rgba.as_ptr().cast(),
                            c.width * 4,
                            0,
                        );
                    }
                    existing.rev = c.rev;
                    continue;
                }
                // DXGI_FORMAT_R8G8B8A8_UNORM = 28, DEFAULT = 0, SHADER_RESOURCE = 0x8.
                let desc = Texture2dDesc {
                    width: c.width,
                    height: c.height,
                    mip_levels: 1,
                    array_size: 1,
                    format: 28,
                    sample_count: 1,
                    sample_quality: 0,
                    usage: 0,
                    bind_flags: 0x8,
                    cpu_access: 0,
                    misc: 0,
                };
                if let Ok(tex) = dev.create_texture_2d(&desc, Some((&c.rgba, c.width * 4)))
                    && let Ok(srv) = dev.create_shader_resource_view(&tex)
                {
                    map.insert(
                        id,
                        GpuTex {
                            srv,
                            tex,
                            width: c.width,
                            height: c.height,
                            rev: c.rev,
                        },
                    );
                }
            }
        }

        /// Draws one tessellated `EguiLayer` into the currently bound D3D11 render target.
        #[cfg(test)]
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
            let (Some(dev), Some(ctx)) =
                (unsafe { ComRef::<ID3D11Device>::from_raw(dev) }, unsafe {
                    ComRef::<ID3D11DeviceContext>::from_raw(ctx)
                })
            else {
                return;
            };
            self.sync_textures(&dev, &ctx, ns, cache);
            let cache_key = (layer_rev, target_size.0, target_size.1);
            let hit = egui_mesh_cache_hit(
                layer_rev,
                &self.meshes[ns].cached_key,
                &cache_key,
                self.meshes[ns].vb.is_some() && self.meshes[ns].ib.is_some(),
            );
            if !hit {
                let mesh_slot = &mut self.meshes[ns];
                build_egui_batches(
                    layer,
                    target_size,
                    &mut self.verts_scratch,
                    &mut self.idxs_scratch,
                    &mut mesh_slot.batches,
                );
                if mesh_slot.batches.is_empty()
                    || !mesh_slot.ensure_buffers(
                        &dev,
                        self.verts_scratch.len(),
                        self.idxs_scratch.len(),
                    )
                {
                    mesh_slot.cached_key = (0, 0, 0);
                    return;
                }
                let (Some(vb), Some(ib)) = (mesh_slot.vb.as_ref(), mesh_slot.ib.as_ref()) else {
                    mesh_slot.cached_key = (0, 0, 0);
                    return;
                };
                // Upload vertex and index data once per revision with WRITE_DISCARD (4).
                let Ok(mapped) = ctx.map(vb, 0, 4, 0) else {
                    mesh_slot.cached_key = (0, 0, 0);
                    return;
                };
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.verts_scratch.as_ptr(),
                        mapped.data.cast::<EguiVertex>(),
                        self.verts_scratch.len(),
                    );
                }
                ctx.unmap(vb, 0);

                let Ok(mapped) = ctx.map(ib, 0, 4, 0) else {
                    mesh_slot.cached_key = (0, 0, 0);
                    return;
                };
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.idxs_scratch.as_ptr(),
                        mapped.data.cast::<u32>(),
                        self.idxs_scratch.len(),
                    );
                }
                ctx.unmap(ib, 0);
                mesh_slot.cached_key = cache_key;
            }

            let mesh_slot = &self.meshes[ns];
            let (Some(vb), Some(ib)) = (mesh_slot.vb.as_ref(), mesh_slot.ib.as_ref()) else {
                return;
            };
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
                unsafe {
                    ctx.update_subresource(
                        &self.cb,
                        0,
                        (&params as *const EguiParams).cast(),
                        0,
                        0,
                    );
                }
                self.last_params = Some(params_key);
            }

            let blend = unsafe { ComRef::<ID3D11BlendState>::from_raw(blend) };
            let raster = unsafe { ComRef::<ID3D11RasterizerState>::from_raw(raster_scissor) };
            let depth = unsafe { ComRef::<ID3D11DepthStencilState>::from_raw(depth) };
            let sampler = unsafe { ComRef::<ID3D11SamplerState>::from_raw(sampler) };

            let vp: [f32; 6] = [
                0.0,
                0.0,
                target_size.0 as f32,
                target_size.1 as f32,
                0.0,
                1.0,
            ];
            ctx.rs_set_viewport(&vp);
            ctx.om_set_blend_state(blend.as_deref(), &[0f32; 4], 0xffff_ffff);
            ctx.om_set_depth_stencil_state(depth.as_deref(), 0);
            ctx.rs_set_state(raster.as_deref());
            ctx.ia_set_input_layout(&self.layout);
            ctx.ia_set_primitive_topology(4); // D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST
            let stride = std::mem::size_of::<EguiVertex>() as u32;
            ctx.ia_set_vertex_buffer(0, vb, stride, 0);
            ctx.ia_set_index_buffer(ib, 42, 0); // DXGI_FORMAT_R32_UINT = 42
            ctx.vs_set_shader(&self.vs);
            ctx.ps_set_shader(&self.ps);
            ctx.vs_set_constant_buffer(0, &self.cb);
            ctx.ps_set_constant_buffer(0, &self.cb);
            ctx.ps_set_sampler(0, sampler.as_deref());

            let map = &self.textures[ns];
            let mut bound_tex: Option<egui::TextureId> = None;
            let mut bound_scissor: Option<[i32; 4]> = None;
            for b in &mesh_slot.batches {
                let Some(tex) = map.get(&b.tex_id) else {
                    continue;
                };
                let scissor = b.scissor.to_d3d11();
                if bound_scissor != Some(scissor) {
                    ctx.rs_set_scissor_rect(Some(&scissor));
                    bound_scissor = Some(scissor);
                }
                if bound_tex != Some(b.tex_id) {
                    ctx.ps_set_shader_resource(0, Some(&tex.srv));
                    bound_tex = Some(b.tex_id);
                }
                ctx.draw_indexed(b.index_count, b.index_start, 0);
            }
            ctx.ps_set_shader_resource(0, None);
            ctx.rs_set_scissor_rect(None);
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
            let (mut dev_raw, mut ctx_raw, mut fl) = (0usize, 0usize, 0u32);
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
                        &mut dev_raw,
                        &mut fl,
                        &mut ctx_raw,
                    )
                } >= 0
            );
            let dev = unsafe { ComPtr::<ID3D11Device>::from_raw(dev_raw) }.expect("d3d11 dev");
            let ctx =
                unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) }.expect("d3d11 ctx");

            let mut egui_gpu = D3d11Egui::new(dev.as_raw()).expect("compile egui shaders");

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
            let blend = dev.create_blend_state(&blend_desc).expect("blend state");
            let depth = dev
                .create_depth_stencil_state(&depth_desc)
                .expect("depth state");
            let raster = dev
                .create_rasterizer_state(&raster_desc)
                .expect("raster state");
            let sampler = dev.create_sampler_state(&smp_desc).expect("sampler state");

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

            let make_rt_desc = |format: u32| Texture2dDesc {
                width: 128,
                height: 128,
                mip_levels: 1,
                array_size: 1,
                format,
                sample_count: 1,
                sample_quality: 0,
                usage: 0,
                bind_flags: 0x20,
                cpu_access: 0,
                misc: 0,
            };
            let make_stg_desc = |format: u32| Texture2dDesc {
                width: 128,
                height: 128,
                mip_levels: 1,
                array_size: 1,
                format,
                sample_count: 1,
                sample_quality: 0,
                usage: 3,
                bind_flags: 0,
                cpu_access: 0x20000,
                misc: 0,
            };

            // 1. SDR R8G8B8A8_UNORM (28) render target.
            let rt = dev
                .create_texture_2d(&make_rt_desc(28), None)
                .expect("sdr rt");
            let rtv = dev.create_render_target_view(&rt).expect("sdr rtv");
            let stg = dev
                .create_texture_2d(&make_stg_desc(28), None)
                .expect("sdr stg");
            let clear = [0.0f32, 0.0, 0.0, 0.0];
            ctx.clear_render_target_view(&rtv, &clear);
            ctx.om_set_render_target(&rtv);
            egui_gpu.draw(
                dev.as_raw(),
                ctx.as_raw(),
                0,
                &cache,
                &layer,
                (128, 128),
                false,
                1.0,
                blend.as_raw(),
                raster.as_raw(),
                depth.as_raw(),
                sampler.as_raw(),
            );
            ctx.copy_resource(&stg, &rt);
            let mapped = ctx.map(&stg, 0, 1, 0).expect("map sdr");
            let pitch = mapped.row_pitch as usize;
            let px_inside =
                unsafe { std::slice::from_raw_parts(mapped.data.add(40 * pitch + 40 * 4), 4) };
            let px_outside =
                unsafe { std::slice::from_raw_parts(mapped.data.add(4 * pitch + 4 * 4), 4) };
            assert_eq!(px_inside, &[255, 255, 255, 255], "SDR white box rendered");
            assert_eq!(px_outside, &[0, 0, 0, 0], "outside box stays transparent");
            ctx.unmap(&stg, 0);

            // 2. HDR scRGB R16G16B16A16_FLOAT (10) render target at sdr_white = 2.5 (200 nits).
            let hrt = dev
                .create_texture_2d(&make_rt_desc(10), None)
                .expect("hdr rt");
            let hrtv = dev.create_render_target_view(&hrt).expect("hdr rtv");
            let hstg = dev
                .create_texture_2d(&make_stg_desc(10), None)
                .expect("hdr stg");
            ctx.clear_render_target_view(&hrtv, &clear);
            ctx.om_set_render_target(&hrtv);
            egui_gpu.draw(
                dev.as_raw(),
                ctx.as_raw(),
                0,
                &cache,
                &layer,
                (128, 128),
                true,
                2.5,
                blend.as_raw(),
                raster.as_raw(),
                depth.as_raw(),
                sampler.as_raw(),
            );
            ctx.copy_resource(&hstg, &hrt);
            let mapped = ctx.map(&hstg, 0, 1, 0).expect("map hdr");
            let hpitch = mapped.row_pitch as usize;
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
                std::slice::from_raw_parts(mapped.data.add(40 * hpitch + 40 * 8).cast::<u16>(), 4)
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
            ctx.unmap(&hstg, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::epaint::{ClippedPrimitive, ImageDelta, Mesh, Primitive, Vertex};
    use eframe::egui::{Color32, ColorImage, ImageData, Pos2, Rect, TextureId, TextureOptions};

    fn make_quad(x0: f32, y0: f32, x1: f32, y1: f32, tex: TextureId, c: Color32) -> Mesh {
        let mut m = Mesh::with_texture(tex);
        m.vertices = vec![
            Vertex {
                pos: Pos2::new(x0, y0),
                uv: Pos2::new(0.0, 0.0),
                color: c,
            },
            Vertex {
                pos: Pos2::new(x1, y0),
                uv: Pos2::new(1.0, 0.0),
                color: c,
            },
            Vertex {
                pos: Pos2::new(x1, y1),
                uv: Pos2::new(1.0, 1.0),
                color: c,
            },
            Vertex {
                pos: Pos2::new(x0, y1),
                uv: Pos2::new(0.0, 1.0),
                color: c,
            },
        ];
        m.indices = vec![0, 1, 2, 0, 2, 3];
        m
    }

    #[test]
    fn build_egui_batches_clips_coalesces_and_projects_scissors_for_both_backends() {
        let tex0 = TextureId::Managed(0);
        let tex1 = TextureId::Managed(1);
        let clip_a = Rect::from_min_max(Pos2::new(5.2, 10.7), Pos2::new(50.1, 60.2));
        let clip_b = Rect::from_min_max(Pos2::new(-20.0, -10.0), Pos2::new(40.0, 30.0));
        let offscreen = Rect::from_min_max(Pos2::new(200.0, 200.0), Pos2::new(250.0, 250.0));

        let layer = EguiLayer {
            shapes: vec![
                // Two adjacent quads with same scissor and texture -> coalesced into 1 batch.
                ClippedPrimitive {
                    clip_rect: clip_a,
                    primitive: Primitive::Mesh(make_quad(
                        0.0,
                        0.0,
                        10.0,
                        10.0,
                        tex0,
                        Color32::WHITE,
                    )),
                },
                ClippedPrimitive {
                    clip_rect: clip_a,
                    primitive: Primitive::Mesh(make_quad(
                        10.0,
                        0.0,
                        20.0,
                        10.0,
                        tex0,
                        Color32::RED,
                    )),
                },
                // Empty mesh -> skipped without breaking coalescing.
                ClippedPrimitive {
                    clip_rect: clip_a,
                    primitive: Primitive::Mesh(Mesh::with_texture(tex0)),
                },
                // Offscreen clip -> dropped.
                ClippedPrimitive {
                    clip_rect: offscreen,
                    primitive: Primitive::Mesh(make_quad(0.0, 0.0, 5.0, 5.0, tex0, Color32::BLUE)),
                },
                // Negative-origin clip clamped to [0, 0] -> distinct scissor splits batch.
                ClippedPrimitive {
                    clip_rect: clip_b,
                    primitive: Primitive::Mesh(make_quad(0.0, 0.0, 8.0, 8.0, tex0, Color32::GREEN)),
                },
                // Different texture -> distinct batch.
                ClippedPrimitive {
                    clip_rect: clip_b,
                    primitive: Primitive::Mesh(make_quad(
                        8.0,
                        0.0,
                        16.0,
                        8.0,
                        tex1,
                        Color32::BLACK,
                    )),
                },
            ],
            pixels_per_point: 2.0,
        };

        let mut verts = Vec::new();
        let mut idxs = Vec::new();
        let mut batches = Vec::new();
        build_egui_batches(&layer, (128, 128), &mut verts, &mut idxs, &mut batches);

        assert_eq!(verts.len(), 16);
        assert_eq!(idxs.len(), 24);
        assert_eq!(batches.len(), 3);

        // Batch 0: clip_a scaled by 2.0 -> floor(10.4)=10, floor(21.4)=21, ceil(100.2)=101, ceil(120.4)=121.
        assert_eq!(batches[0].tex_id, tex0);
        assert_eq!(batches[0].index_start, 0);
        assert_eq!(batches[0].index_count, 12);
        assert_eq!(batches[0].scissor.to_vk(), [10, 21, 91, 100]);
        assert_eq!(batches[0].scissor.to_d3d11(), [10, 21, 101, 121]);

        // Batch 1: clip_b clamped to [0, 0, 80, 60].
        assert_eq!(batches[1].tex_id, tex0);
        assert_eq!(batches[1].index_start, 12);
        assert_eq!(batches[1].index_count, 6);
        assert_eq!(batches[1].scissor.to_vk(), [0, 0, 80, 60]);
        assert_eq!(batches[1].scissor.to_d3d11(), [0, 0, 80, 60]);

        // Batch 2: tex1 with same clip_b.
        assert_eq!(batches[2].tex_id, tex1);
        assert_eq!(batches[2].index_start, 18);
        assert_eq!(batches[2].index_count, 6);
        assert_eq!(batches[2].scissor.to_vk(), [0, 0, 80, 60]);
        assert_eq!(batches[2].scissor.to_d3d11(), [0, 0, 80, 60]);

        // Base vertex offsets baked into indices for coalesced batches.
        assert_eq!(&idxs[0..6], &[0, 1, 2, 0, 2, 3]);
        assert_eq!(&idxs[6..12], &[4, 5, 6, 4, 6, 7]);
        assert_eq!(&idxs[12..18], &[8, 9, 10, 8, 10, 11]);
        assert_eq!(&idxs[18..24], &[12, 13, 14, 12, 14, 15]);

        // Zero target clears previous scratch outputs.
        build_egui_batches(&layer, (0, 128), &mut verts, &mut idxs, &mut batches);
        assert!(verts.is_empty() && idxs.is_empty() && batches.is_empty());
    }

    #[test]
    fn build_egui_batches_clamps_minimum_ppp_and_checks_cache_hits() {
        let tex0 = TextureId::Managed(0);
        let layer = EguiLayer {
            shapes: vec![ClippedPrimitive {
                clip_rect: Rect::from_min_max(Pos2::ZERO, Pos2::new(100.0, 100.0)),
                primitive: Primitive::Mesh(make_quad(0.0, 0.0, 40.0, 20.0, tex0, Color32::WHITE)),
            }],
            pixels_per_point: 0.0,
        };
        let mut verts = Vec::new();
        let mut idxs = Vec::new();
        let mut batches = Vec::new();
        build_egui_batches(&layer, (64, 64), &mut verts, &mut idxs, &mut batches);
        assert_eq!(batches.len(), 1);
        // Clamped to 0.25 ppp -> (40 * 0.25, 20 * 0.25) = (10, 5).
        assert_eq!(verts[2].pos, [10.0, 5.0]);

        // Cache hit invariants shared by D3D11 and Vulkan.
        let key_a = (1u64, 1920u32, 1080u32);
        let key_b = (2u64, 1920u32, 1080u32);
        assert!(!egui_mesh_cache_hit(0, &key_a, &key_a, true));
        assert!(!egui_mesh_cache_hit(1, &key_a, &key_a, false));
        assert!(!egui_mesh_cache_hit(1, &key_a, &key_b, true));
        assert!(egui_mesh_cache_hit(1, &key_a, &key_a, true));
    }

    #[test]
    fn texture_cache_delta_subrect_snapshot_and_validation() {
        let mut cache_a = EguiTextureCache::default();
        let cache_b = EguiTextureCache::default();
        assert_ne!(cache_a.id(), cache_b.id());

        let id = TextureId::Managed(7);
        let mut delta = TexturesDelta::default();
        let base_img = ColorImage::new(
            [4, 4],
            vec![Color32::from_rgba_premultiplied(10, 20, 30, 255); 16],
        );
        delta.push(
            id,
            ImageDelta::full(
                ImageData::Color(std::sync::Arc::new(base_img)),
                TextureOptions::LINEAR,
            ),
        );
        cache_a.apply_delta(delta);
        let tex = cache_a.get(&id).expect("inserted texture");
        assert_eq!(tex.byte_len(), Some(4 * 4 * 4));
        assert!(tex.uses_linear_filter());
        let rev1 = tex.rev;

        // Partial 2x2 patch at (1, 1) with NEAREST filter.
        let mut patch_delta = TexturesDelta::default();
        let patch_img = ColorImage::new(
            [2, 2],
            vec![Color32::from_rgba_premultiplied(200, 100, 50, 255); 4],
        );
        patch_delta.push(
            id,
            ImageDelta::partial(
                [1, 1],
                ImageData::Color(std::sync::Arc::new(patch_img)),
                TextureOptions::NEAREST,
            ),
        );
        cache_a.apply_delta(patch_delta);
        let tex = cache_a.get(&id).expect("patched texture");
        assert!(tex.rev > rev1);
        assert!(!tex.uses_linear_filter());
        // Pixel (0, 0) untouched, pixel (1, 1) updated.
        assert_eq!(&tex.rgba[0..4], &[10, 20, 30, 255]);
        let off = (4 + 1) * 4;
        assert_eq!(&tex.rgba[off..off + 4], &[200, 100, 50, 255]);

        // Snapshot seeds a fresh cache cleanly.
        let snap = cache_a.snapshot_delta();
        let mut cloned = EguiTextureCache::default();
        cloned.apply_delta(snap);
        assert_eq!(cloned.get(&id).expect("seeded").rgba, tex.rgba);

        // Truncated/empty cached texture fails byte_len validation.
        let bad = CachedTexture {
            width: 4,
            height: 4,
            rgba: vec![0u8; 8],
            options: TextureOptions::LINEAR,
            rev: 1,
        };
        assert_eq!(bad.byte_len(), None);
    }
}
