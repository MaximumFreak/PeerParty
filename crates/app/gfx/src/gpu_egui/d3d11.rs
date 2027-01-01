//! D3D11 backend for rendering tessellated `EguiLayer` meshes directly onto the
//! compositor swap chain (both SDR `BGRA8` and HDR scRGB `RGBA16F`).

use std::collections::HashMap;

use peerparty_base::com::d3d11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11DepthStencilState, ID3D11Device, ID3D11DeviceContext,
    ID3D11InputLayout, ID3D11PixelShader, ID3D11RasterizerState, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, ID3DBlob, InputElementDesc,
    Texture2dDesc,
};
use peerparty_base::com::{ComPtr, ComRef};

use super::{
    EguiDrawBatch, EguiLayer, EguiTextureCache, EguiVertex, build_egui_batches, egui_mesh_cache_hit,
};

/// D3D11 device, context, and texture namespace identifiers for drawing an egui layer.
pub struct D3d11DrawContext {
    /// Raw `ID3D11Device` pointer.
    pub dev: usize,
    /// Raw `ID3D11DeviceContext` pointer.
    pub ctx: usize,
    /// Texture cache namespace distinguishing underlay/overlay layers.
    pub ns: usize,
}

/// Render target dimensions and color-space parameters for drawing an egui layer.
pub struct D3d11DrawTarget {
    /// Target viewport size in physical pixels `(width, height)`.
    pub target_size: (u32, u32),
    /// Whether the target swapchain uses HDR10/scRGB output.
    pub hdr: bool,
    /// SDR reference white level in nits when `hdr` is enabled.
    pub sdr_white: f32,
}

/// Borrowed D3D11 pipeline state objects bound when drawing an egui layer.
pub struct D3d11PipelineState {
    /// Raw `ID3D11BlendState` pointer.
    pub blend: usize,
    /// Raw `ID3D11RasterizerState` pointer with scissor enabled.
    pub raster_scissor: usize,
    /// Raw `ID3D11DepthStencilState` pointer.
    pub depth: usize,
    /// Raw `ID3D11SamplerState` pointer for bilinear filtering.
    pub sampler: usize,
    /// Raw `ID3D11SamplerState` pointer for nearest-neighbor filtering.
    pub sampler_nearest: usize,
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
    linear: bool,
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
    fn ensure_buffers(&mut self, dev: &ComPtr<ID3D11Device>, verts: usize, idxs: usize) -> bool {
        if verts > self.vb_cap {
            self.vb = None;
            let cap = verts.next_power_of_two().max(1024);
            let Some(bytes) = cap
                .checked_mul(std::mem::size_of::<EguiVertex>())
                .and_then(|n| u32::try_from(n).ok())
            else {
                self.vb_cap = 0;
                return false;
            };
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
            let Some(bytes) = cap
                .checked_mul(std::mem::size_of::<u32>())
                .and_then(|n| u32::try_from(n).ok())
            else {
                self.ib_cap = 0;
                return false;
            };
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
    /// `(cache_id, cache_rev)` from the last completed texture sync pass per layer namespace.
    synced_tex_state: [Option<(u64, u64)>; 2],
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
    // SAFETY: `D3DCompile` in `d3dcompiler_47.dll` has the exact signature of `Compile`.
    let f: Compile = unsafe {
        std::mem::transmute(super::super::gpu::system_proc_pub(
            "d3dcompiler_47.dll",
            c"D3DCompile",
        )?)
    };
    let (mut code, mut errors) = (0usize, 0usize);
    // SAFETY: `EGUI_HLSL` and both NUL-terminated C strings remain valid for the duration of `D3DCompile`.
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
    // SAFETY: `D3DCompile` transfers ownership of any non-null error blob to the caller.
    let _errors = unsafe { ComPtr::<ID3DBlob>::from_raw(errors) };
    if hr < 0 {
        return None;
    }
    // SAFETY: On success `D3DCompile` transfers ownership of `code` to the caller.
    let code = unsafe { ComPtr::<ID3DBlob>::from_raw(code) }?;
    Some(code.as_bytes().to_vec())
}

impl D3d11Egui {
    /// Creates a new `D3d11Egui` renderer for the given raw `ID3D11Device` pointer.
    pub fn new(dev: usize) -> Option<D3d11Egui> {
        // SAFETY: Caller supplies a live `ID3D11Device` raw pointer borrowed for the duration of this call.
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
            synced_tex_state: [None, None],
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
        if let Some(state) = self.synced_tex_state.get_mut(ns) {
            *state = None;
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
        let cache_state = (cache.id(), cache.rev());
        if self.synced_tex_state.get(ns).copied().flatten() == Some(cache_state) {
            return;
        }
        let Some(map) = self.textures.get_mut(ns) else {
            return;
        };
        let mut sync_ok = true;
        map.retain(|id, _| cache.get(id).is_some());
        for (&id, c) in cache.iter() {
            if c.byte_len().is_none() {
                continue;
            }
            let linear = c.uses_linear_filter();
            // Update DEFAULT texture in place when dimensions match (avoids destroying
            // and recreating the entire font atlas texture + SRV on glyph patches).
            if let Some(existing) = map.get_mut(&id) {
                if existing.rev == c.rev && existing.linear == linear {
                    continue;
                }
                if existing.width == c.width && existing.height == c.height {
                    if existing.rev != c.rev {
                        // SAFETY: `c.byte_len().is_some()` verified `c.rgba` contains at least `c.width * c.height * 4` bytes matching `existing.tex`.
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
                    }
                    existing.linear = linear;
                    continue;
                }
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
                        linear,
                    },
                );
            } else {
                sync_ok = false;
            }
        }
        if let Some(state) = self.synced_tex_state.get_mut(ns) {
            *state = sync_ok.then_some(cache_state);
        }
    }

    /// Draws one tessellated `EguiLayer` into the currently bound D3D11 render target.
    /// When `layer_rev != 0` matches the cached revision & `target_size`, skips all CPU
    /// vertex rebuilding and GPU VB/IB uploads (zero allocations on static UI frames).
    pub fn draw_rev(
        &mut self,
        dc: D3d11DrawContext,
        cache: &EguiTextureCache,
        layer: &EguiLayer,
        layer_rev: u64,
        target: D3d11DrawTarget,
        state: D3d11PipelineState,
    ) {
        let D3d11DrawContext { dev, ctx, ns } = dc;
        let D3d11DrawTarget {
            target_size,
            hdr,
            sdr_white,
        } = target;
        let D3d11PipelineState {
            blend,
            raster_scissor,
            depth,
            sampler,
            sampler_nearest,
        } = state;
        if target_size.0 == 0 || target_size.1 == 0 || layer.shapes.is_empty() {
            return;
        }
        // SAFETY: Caller supplies live borrowed `ID3D11Device` and `ID3D11DeviceContext` raw pointers.
        let (Some(dev), Some(ctx)) = (unsafe { ComRef::<ID3D11Device>::from_raw(dev) }, unsafe {
            ComRef::<ID3D11DeviceContext>::from_raw(ctx)
        }) else {
            return;
        };
        self.sync_textures(&dev, &ctx, ns, cache);
        let cache_key = (layer_rev, target_size.0, target_size.1);
        let Some(mesh_slot) = self.meshes.get(ns) else {
            return;
        };
        let hit = egui_mesh_cache_hit(
            layer_rev,
            &mesh_slot.cached_key,
            &cache_key,
            mesh_slot.vb.is_some() && mesh_slot.ib.is_some(),
        );
        if !hit {
            let Some(mesh_slot) = self.meshes.get_mut(ns) else {
                return;
            };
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
            if mapped.data.is_null() {
                ctx.unmap(vb, 0);
                mesh_slot.cached_key = (0, 0, 0);
                return;
            }
            // SAFETY: `vb` was ensured to hold at least `self.verts_scratch.len()` vertices, is mapped with `WRITE_DISCARD`, and `mapped.data` is non-null.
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
            if mapped.data.is_null() {
                ctx.unmap(ib, 0);
                mesh_slot.cached_key = (0, 0, 0);
                return;
            }
            // SAFETY: `ib` was ensured to hold at least `self.idxs_scratch.len()` indices, is mapped with `WRITE_DISCARD`, and `mapped.data` is non-null.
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

        let Some(mesh_slot) = self.meshes.get(ns) else {
            return;
        };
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
            // SAFETY: `self.cb` is sized to `size_of::<EguiParams>()` and `params` lives on the stack for this call.
            unsafe {
                ctx.update_subresource(&self.cb, 0, (&params as *const EguiParams).cast(), 0, 0);
            }
            self.last_params = Some(params_key);
        }

        // SAFETY: Caller supplies live borrowed D3D11 state object pointers (or 0 for null/default state).
        let blend = unsafe { ComRef::<ID3D11BlendState>::from_raw(blend) };
        // SAFETY: Caller supplies a live borrowed `ID3D11RasterizerState` pointer (or 0).
        let raster = unsafe { ComRef::<ID3D11RasterizerState>::from_raw(raster_scissor) };
        // SAFETY: Caller supplies a live borrowed `ID3D11DepthStencilState` pointer (or 0).
        let depth = unsafe { ComRef::<ID3D11DepthStencilState>::from_raw(depth) };
        // SAFETY: Caller supplies a live borrowed `ID3D11SamplerState` pointer (or 0).
        let sampler = unsafe { ComRef::<ID3D11SamplerState>::from_raw(sampler) };
        // SAFETY: Caller supplies a live borrowed `ID3D11SamplerState` pointer (or 0).
        let sampler_nearest = unsafe { ComRef::<ID3D11SamplerState>::from_raw(sampler_nearest) };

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

        let Some(map) = self.textures.get(ns) else {
            return;
        };
        let mut bound_tex: Option<egui::TextureId> = None;
        let mut bound_linear: Option<bool> = None;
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
            if bound_linear != Some(tex.linear) {
                let s = if tex.linear {
                    sampler.as_deref()
                } else {
                    sampler_nearest.as_deref()
                };
                ctx.ps_set_sampler(0, s);
                bound_linear = Some(tex.linear);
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
        // SAFETY: `D3D11CreateDevice` in `d3d11.dll` has the exact signature of `Create`.
        let create: Create = unsafe {
            std::mem::transmute(
                super::super::super::gpu::system_proc_pub("d3d11.dll", c"D3D11CreateDevice")
                    .expect("d3d11"),
            )
        };
        let (mut dev_raw, mut ctx_raw, mut fl) = (0usize, 0usize, 0u32);
        // D3D_DRIVER_TYPE_WARP = 5, D3D11_SDK_VERSION = 7.
        assert!(
            // SAFETY: Output pointers are valid stack locals for `D3D11CreateDevice`.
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
        // SAFETY: `D3D11CreateDevice` transferred ownership of `dev_raw` and `ctx_raw` on success.
        let dev = unsafe { ComPtr::<ID3D11Device>::from_raw(dev_raw) }.expect("d3d11 dev");
        // SAFETY: See above.
        let ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) }.expect("d3d11 ctx");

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
        let mut smp_nearest_desc = smp_desc;
        smp_nearest_desc[0] = 0x00;
        let sampler_nearest = dev
            .create_sampler_state(&smp_nearest_desc)
            .expect("nearest sampler state");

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
        egui_gpu.draw_rev(
            D3d11DrawContext {
                dev: dev.as_raw(),
                ctx: ctx.as_raw(),
                ns: 0,
            },
            &cache,
            &layer,
            0,
            D3d11DrawTarget {
                target_size: (128, 128),
                hdr: false,
                sdr_white: 1.0,
            },
            D3d11PipelineState {
                blend: blend.as_raw(),
                raster_scissor: raster.as_raw(),
                depth: depth.as_raw(),
                sampler: sampler.as_raw(),
                sampler_nearest: sampler_nearest.as_raw(),
            },
        );
        ctx.copy_resource(&stg, &rt);
        let mapped = ctx.map(&stg, 0, 1, 0).expect("map sdr");
        let pitch = mapped.row_pitch as usize;
        // SAFETY: Mapped 128x128 RGBA8 staging texture contains at least 40 * pitch + 40 * 4 + 4 bytes.
        let px_inside =
            unsafe { std::slice::from_raw_parts(mapped.data.add(40 * pitch + 40 * 4), 4) };
        // SAFETY: Mapped 128x128 RGBA8 staging texture contains at least 4 * pitch + 4 * 4 + 4 bytes.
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
        egui_gpu.draw_rev(
            D3d11DrawContext {
                dev: dev.as_raw(),
                ctx: ctx.as_raw(),
                ns: 0,
            },
            &cache,
            &layer,
            0,
            D3d11DrawTarget {
                target_size: (128, 128),
                hdr: true,
                sdr_white: 2.5,
            },
            D3d11PipelineState {
                blend: blend.as_raw(),
                raster_scissor: raster.as_raw(),
                depth: depth.as_raw(),
                sampler: sampler.as_raw(),
                sampler_nearest: sampler_nearest.as_raw(),
            },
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
        // SAFETY: Mapped 128x128 RGBA16F staging texture contains at least 40 * hpitch + 40 * 8 + 8 bytes.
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
