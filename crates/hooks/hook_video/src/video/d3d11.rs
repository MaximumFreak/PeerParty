//! Drawing the overlay frame with Direct3D 11: one dynamic BGRA texture (uploaded only
//! when the launcher's frame changed), a full-screen triangle made from the vertex id,
//! premultiplied alpha blending. Every piece of pipeline state touched is saved first and
//! put back after, so the game's next frame starts as it left off. Also used for D3D12,
//! through D3D11On12 (d3d12.rs).
//!
//! Vtable slots are from d3d11.h: ID3D11Device and ID3D11DeviceContext in declaration
//! order after IUnknown (and ID3D11DeviceChild for the context).

use std::sync::OnceLock;

use peerparty_base::com::ComPtr;
#[cfg(test)]
use peerparty_base::com::ComRef;
use peerparty_base::com::d3d11::{
    ID3D11BlendState, ID3D11DepthStencilState, ID3D11Device, ID3D11DeviceContext,
    ID3D11InputLayout, ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
    Texture2dDesc,
};

use super::Frame;
use super::com::{
    D3d11ContextExt, D3d11DeviceExt, D3d11RtvExt, ID3D11DomainShader, ID3D11GeometryShader,
    ID3D11HullShader, RtvDesc, SavedOutputMerger, UAV_SLOTS_11_1, Viewport, compile,
};

const HLSL: &str = r#"
struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
V vs(uint id : SV_VertexID) {
    V o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.uv = uv;
    o.pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return o;
}
Texture2D t : register(t0);
SamplerState s : register(s0);
float4 ps(V i) : SV_Target { return t.Sample(s, i.uv); }
// For targets that hold linear light: the frame's sRGB colour is decoded first (an
// sRGB target encodes it again as it writes, and blends in linear light), and scaled
// to SDR white for an scRGB (float) one, where 1.0 is only 80 nits.
float4 linear_of(float4 c, float gain) {
    if (c.a <= 0) return c;
    float3 e = saturate(c.rgb / c.a);
    float3 l = e <= 0.04045 ? e / 12.92 : pow((e + 0.055) / 1.055, 2.4);
    return float4(l * c.a * gain, c.a);
}
float4 ps_srgb(V i) : SV_Target { return linear_of(t.Sample(s, i.uv), 1.0); }
float4 ps_scrgb(V i) : SV_Target { return linear_of(t.Sample(s, i.uv), SDR_WHITE); }
// HDR10 targets hold PQ-encoded BT.2020: the frame's colour, at SDR white, encoded so
// (and blended in that encoding, as a plain target blends in sRGB's).
float4 ps_pq(V i) : SV_Target {
    float4 c = t.Sample(s, i.uv);
    if (c.a <= 0) return c;
    float3 l = linear_of(float4(c.rgb / c.a, 1), SDR_WHITE * 80.0 / 10000.0).rgb;
    float3x3 to2020 = { 0.6274040, 0.3292820, 0.0433136,
                        0.0690970, 0.9195400, 0.0113612,
                        0.0163916, 0.0880132, 0.8955950 };
    float3 y = pow(saturate(mul(to2020, l)), 0.1593017578125);
    float3 p = pow((0.8359375 + 18.8515625 * y) / (1 + 18.6875 * y), 78.84375);
    return float4(p * c.a, c.a);
}
"#;

/// What scRGB 1.0 (80 nits) is multiplied by for the overlay's white: 200 nits, about
/// where Windows puts SDR content on an HDR display by default.
const SDR_WHITE: &str = "2.5";

/// How a render target's format takes the frame's (sRGB-encoded) pixels.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Target {
    /// As they are (UNORM formats, which hold sRGB-encoded values).
    Plain,
    /// An `_SRGB` format: the hardware encodes what is written.
    Srgb,
    /// R16G16B16A16_FLOAT: scRGB, linear light (HDR swap chains).
    ScRgb,
    /// R10G10B10A2_UNORM in HDR10's colour space: PQ-encoded BT.2020.
    Pq,
}

fn typed_rtv_format(format: u32) -> u32 {
    match format {
        27 => 28, // R8G8B8A8_TYPELESS -> UNORM
        90 => 87, // B8G8R8A8_TYPELESS -> UNORM
        92 => 88, // B8G8R8X8_TYPELESS -> UNORM
        23 => 24, // R10G10B10A2_TYPELESS -> UNORM
        9 => 10,  // R16G16B16A16_TYPELESS -> FLOAT
        f => f,
    }
}

fn target_of(format: u32, hdr10: bool) -> Target {
    match format {
        29 | 91 | 93 => Target::Srgb, // R8G8B8A8 / B8G8R8A8 / B8G8R8X8 _UNORM_SRGB
        10 => Target::ScRgb,          // R16G16B16A16_FLOAT
        24 if hdr10 => Target::Pq,    // R10G10B10A2_UNORM
        _ => Target::Plain,
    }
}

const FORMAT_B8G8R8A8_UNORM: u32 = 87;

/// RAII backup of every Direct3D 11 pipeline state slot touched by [`Renderer::draw_rtv`].
/// Restores the game's state on drop, then releases the COM references returned by `Get*`.
struct StateGuard<'a> {
    ctx: &'a ComPtr<ID3D11DeviceContext>,
    om: SavedOutputMerger,
    blend: Option<ComPtr<ID3D11BlendState>>,
    factor: [f32; 4],
    mask: u32,
    depth: Option<ComPtr<ID3D11DepthStencilState>>,
    stencil_ref: u32,
    raster: Option<ComPtr<ID3D11RasterizerState>>,
    nvp: u32,
    vps: [Viewport; 16],
    layout: Option<ComPtr<ID3D11InputLayout>>,
    topology: u32,
    vs: Option<ComPtr<ID3D11VertexShader>>,
    ps: Option<ComPtr<ID3D11PixelShader>>,
    gs: Option<ComPtr<ID3D11GeometryShader>>,
    hs: Option<ComPtr<ID3D11HullShader>>,
    ds: Option<ComPtr<ID3D11DomainShader>>,
    srv0: Option<ComPtr<ID3D11ShaderResourceView>>,
    samp0: Option<ComPtr<ID3D11SamplerState>>,
}

impl<'a> StateGuard<'a> {
    fn save(ctx: &'a ComPtr<ID3D11DeviceContext>, uav_slots: usize) -> Self {
        // Save. With the RTVs the pixel shader's UAVs, which share their slots: setting
        // the render targets alone would unbind them.
        let om = ctx.om_get_render_targets_and_uavs(uav_slots);
        let (blend, factor, mask) = ctx.om_get_blend_state();
        let (depth, stencil_ref) = ctx.om_get_depth_stencil_state();
        let raster = ctx.rs_get_state();
        let (nvp, vps) = ctx.rs_get_viewports();
        let layout = ctx.ia_get_input_layout();
        let topology = ctx.ia_get_primitive_topology();
        let vs = ctx.vs_get_shader();
        let ps = ctx.ps_get_shader();
        let gs = ctx.gs_get_shader();
        let hs = ctx.hs_get_shader();
        let ds = ctx.ds_get_shader();
        let srv0 = ctx.ps_get_shader_resource(0);
        let samp0 = ctx.ps_get_sampler(0);
        Self {
            ctx,
            om,
            blend,
            factor,
            mask,
            depth,
            stencil_ref,
            raster,
            nvp,
            vps,
            layout,
            topology,
            vs,
            ps,
            gs,
            hs,
            ds,
            srv0,
            samp0,
        }
    }
}

fn uav_span<T>(uavs: &[Option<T>]) -> Option<(usize, usize)> {
    let first = uavs.iter().position(Option::is_some)?;
    let last = first
        + uavs
            .get(first..)?
            .iter()
            .rposition(Option::is_some)
            .unwrap_or(0);
    Some((first, last))
}

impl Drop for StateGuard<'_> {
    fn drop(&mut self) {
        // Restore (the Get calls added a reference to each object; Set takes its own,
        // and Rust drops our owned ComPtr fields immediately after this method returns).
        if let Some((first, last)) = uav_span(&self.om.uavs) {
            // No RTV is bound at or past the first UAV's slot (D3D11 refuses the
            // overlap), so the RTVs below it are all there were. A count of -1 keeps
            // each append/consume buffer's counter where the game left it.
            let n = last - first + 1;
            let counts = [u32::MAX; UAV_SLOTS_11_1];
            if let (Some(rtvs), Some(uavs), Some(cnts)) = (
                self.om.rtvs.get(..first.min(8)),
                self.om.uavs.get(first..first + n),
                counts.get(..n),
            ) {
                self.ctx.om_set_render_targets_and_uavs(
                    rtvs,
                    self.om.dsv.as_ref(),
                    first as u32,
                    uavs,
                    cnts,
                );
            } else {
                self.ctx
                    .om_set_render_targets(&self.om.rtvs, self.om.dsv.as_ref());
            }
        } else {
            self.ctx
                .om_set_render_targets(&self.om.rtvs, self.om.dsv.as_ref());
        }
        self.ctx
            .om_set_blend_state(self.blend.as_ref(), &self.factor, self.mask);
        self.ctx
            .om_set_depth_stencil_state(self.depth.as_ref(), self.stencil_ref);
        self.ctx.rs_set_state(self.raster.as_ref());
        if let Some(vps) = self.vps.get(..(self.nvp as usize).min(self.vps.len())) {
            self.ctx.rs_set_viewports(vps);
        }
        self.ctx.ia_set_input_layout_opt(self.layout.as_ref());
        self.ctx.ia_set_primitive_topology(self.topology);
        self.ctx.vs_set_shader_opt(self.vs.as_ref());
        self.ctx.ps_set_shader_opt(self.ps.as_ref());
        if self.gs.is_some() {
            self.ctx.gs_set_shader(self.gs.as_ref());
        }
        if self.hs.is_some() {
            self.ctx.hs_set_shader(self.hs.as_ref());
        }
        if self.ds.is_some() {
            self.ctx.ds_set_shader(self.ds.as_ref());
        }
        self.ctx.ps_set_shader_resource(0, self.srv0.as_ref());
        self.ctx.ps_set_sampler(0, self.samp0.as_ref());
    }
}

/// Overlay renderer on a Direct3D 11 device.
///
/// Field declaration order ensures child resources and the immediate context are released
/// before `device`.
pub struct Renderer {
    rtv_cache: [Option<(usize, u32, ComPtr<ID3D11RenderTargetView>)>; 4],
    rtv_cache_next: usize,
    srv: Option<ComPtr<ID3D11ShaderResourceView>>,
    tex: Option<ComPtr<ID3D11Texture2D>>,
    sampler: ComPtr<ID3D11SamplerState>,
    depth: ComPtr<ID3D11DepthStencilState>,
    raster: ComPtr<ID3D11RasterizerState>,
    blend: ComPtr<ID3D11BlendState>,
    /// The pixel shaders for linear targets (`Target::Srgb`, `Target::ScRgb`) and HDR10,
    /// made the first time a target needs one (`None` until then).
    ps_pq: Option<ComPtr<ID3D11PixelShader>>,
    ps_scrgb: Option<ComPtr<ID3D11PixelShader>>,
    ps_srgb: Option<ComPtr<ID3D11PixelShader>>,
    ps: ComPtr<ID3D11PixelShader>,
    vs: ComPtr<ID3D11VertexShader>,
    ctx: ComPtr<ID3D11DeviceContext>,
    device: ComPtr<ID3D11Device>,
    /// The target is in HDR10's colour space (the swap chain's, `dxgi::color_space`).
    pub hdr10: bool,
    size: (u32, u32),
    seq: Option<u32>,
    /// The output-merger slots a UAV can sit in: 8 below feature level 11_1, 64 from it
    /// (D3D11_1_UAV_SLOT_COUNT); RTVs share the first 8.
    uav_slots: usize,
}

// SAFETY: The objects are only used from the game's render thread, under the present lock.
unsafe impl Send for Renderer {}

impl Renderer {
    pub fn new(device: usize) -> Option<Renderer> {
        // SAFETY: `device` is a live borrowed `ID3D11Device` pointer supplied by the caller.
        let device = unsafe { ComPtr::<ID3D11Device>::from_borrowed(device) }?;
        let ctx = device.immediate_context()?;
        let uav_slots = if device.feature_level() >= 0xb100 {
            UAV_SLOTS_11_1
        } else {
            8
        };
        let vs_code = shader_code(Shader::Vs)?;
        let vs = device.create_vertex_shader(vs_code).ok()?;
        let ps_code = shader_code(Shader::Ps)?;
        let ps = device.create_pixel_shader(ps_code).ok()?;
        // D3D11_BLEND_DESC: premultiplied "over" on render target 0.
        let mut blend_desc = [0u32; 2 + 8 * 8];
        blend_desc[2] = 1; // BlendEnable
        blend_desc[3] = 2; // SrcBlend ONE
        blend_desc[4] = 6; // DestBlend INV_SRC_ALPHA
        blend_desc[5] = 1; // BlendOp ADD
        blend_desc[6] = 2; // SrcBlendAlpha ONE
        blend_desc[7] = 6; // DestBlendAlpha INV_SRC_ALPHA
        blend_desc[8] = 1; // BlendOpAlpha ADD
        blend_desc[9] = 0xf; // RenderTargetWriteMask ALL
        // D3D11_RASTERIZER_DESC: solid, no culling, depth clip on.
        let raster_desc: [u32; 10] = [3, 1, 0, 0, 0, 0, 1, 0, 0, 0];
        // D3D11_DEPTH_STENCIL_DESC: everything off (functions still valid values).
        let depth_desc: [u32; 13] = [0, 0, 8, 0, 0xffff, 1, 1, 1, 8, 1, 1, 1, 8];
        // D3D11_SAMPLER_DESC: point filtering, clamp.
        let mut sampler_desc = [0u32; 13];
        sampler_desc[1] = 3;
        sampler_desc[2] = 3;
        sampler_desc[3] = 3;
        sampler_desc[5] = 1;
        sampler_desc[6] = 1;
        sampler_desc[12] = f32::MAX.to_bits();
        let blend = device.create_blend_state(&blend_desc).ok()?;
        let raster = device.create_rasterizer_state(&raster_desc).ok()?;
        let depth = device.create_depth_stencil_state(&depth_desc).ok()?;
        let sampler = device.create_sampler_state(&sampler_desc).ok()?;
        Some(Renderer {
            rtv_cache: [const { None }; 4],
            rtv_cache_next: 0,
            srv: None,
            tex: None,
            sampler,
            depth,
            raster,
            blend,
            ps_pq: None,
            ps_scrgb: None,
            ps_srgb: None,
            ps,
            vs,
            ctx,
            device,
            hdr10: false,
            size: (0, 0),
            seq: None,
            uav_slots,
        })
    }

    fn ensure_texture(&mut self, w: u32, h: u32) -> bool {
        if self.size == (w, h) && self.tex.is_some() {
            return true;
        }
        self.srv = None;
        self.tex = None;
        self.seq = None;
        let desc = Texture2dDesc {
            width: w,
            height: h,
            mip_levels: 1,
            array_size: 1,
            format: FORMAT_B8G8R8A8_UNORM,
            sample_count: 1,
            sample_quality: 0,
            usage: 2,            // DYNAMIC
            bind_flags: 8,       // SHADER_RESOURCE
            cpu_access: 0x10000, // WRITE
            misc: 0,
        };
        let Ok(tex) = self.device.create_texture_2d(&desc, None) else {
            return false;
        };
        let Ok(srv) = self.device.create_shader_resource_view(&tex) else {
            return false;
        };
        self.tex = Some(tex);
        self.srv = Some(srv);
        self.size = (w, h);
        true
    }

    fn upload(&mut self, f: &Frame) {
        if self.seq == Some(f.seq) || f.writing() {
            return;
        }
        let Some(tex) = self.tex.as_ref() else {
            return;
        };
        // The frame read whole first: WRITE_DISCARD hands back undefined memory, which
        // must not be left unwritten (the texture would be drawn with it).
        let Some(px) = f.stable() else { return };
        let Ok(m) = self.ctx.map(tex, 0, 4, 0) else {
            return;
        };
        let valid = !m.data.is_null()
            && (f.w as usize)
                .checked_mul(4)
                .is_some_and(|row| (m.row_pitch as usize) >= row);
        if valid {
            // SAFETY: `m.data` is non-null with `m.row_pitch >= f.w * 4` for the mapped texture.
            unsafe { f.write_rows(&px, m.data, m.row_pitch as usize) };
        }
        self.ctx.unmap(tex, 0);
        if valid {
            self.seq = Some(f.seq);
        }
    }

    /// A render target view for a back buffer (typeless formats get their UNORM view).
    pub(super) fn rtv_for_tex(
        &self,
        texture: &ComPtr<ID3D11Texture2D>,
    ) -> Option<ComPtr<ID3D11RenderTargetView>> {
        let desc = texture.desc();
        self.rtv_for_tex_desc(
            texture,
            typed_rtv_format(desc.format),
            desc.sample_count > 1,
        )
    }

    /// A render target view for `texture` using an explicit typed `format`.
    pub(super) fn rtv_for_tex_format(
        &self,
        texture: &ComPtr<ID3D11Texture2D>,
        format: u32,
    ) -> Option<ComPtr<ID3D11RenderTargetView>> {
        let multisampled = texture.desc().sample_count > 1;
        self.rtv_for_tex_desc(texture, format, multisampled)
    }

    fn rtv_for_tex_desc(
        &self,
        texture: &ComPtr<ID3D11Texture2D>,
        format: u32,
        multisampled: bool,
    ) -> Option<ComPtr<ID3D11RenderTargetView>> {
        let desc = RtvDesc {
            format,
            dimension: if multisampled { 6 } else { 4 },
            mip_slice: 0,
            pad: [0; 2],
        };
        self.device
            .create_render_target_view_with_desc(texture, &desc)
            .ok()
    }

    /// Releases cached render target views across swapchain resize or device reset.
    pub(super) fn clear_rtv_cache(&mut self) {
        self.rtv_cache = [const { None }; 4];
        self.rtv_cache_next = 0;
    }

    /// Draws `f` over back-buffer `texture` (`w` x `h` pixels), reusing cached RTVs keyed
    /// by `(tex.as_raw(), actual_format)` so steady-state overlay frames skip `GetDesc()`
    /// and `CreateRenderTargetView`/`Release`. Returns `false` if RTV creation failed.
    pub(super) fn draw_tex(
        &mut self,
        texture: &ComPtr<ID3D11Texture2D>,
        format: u32,
        w: u32,
        h: u32,
        f: &Frame,
    ) -> bool {
        let tex_raw = texture.as_raw();
        let typed_format = typed_rtv_format(format);
        let (slot_idx, rtv_format) =
            match self.rtv_cache.iter().enumerate().find_map(|(idx, entry)| {
                let (raw, fmt, _) = entry.as_ref()?;
                (*raw == tex_raw && *fmt == typed_format).then_some((idx, *fmt))
            }) {
                Some(hit) => hit,
                None => {
                    let desc = texture.desc();
                    let actual_format = typed_rtv_format(desc.format);
                    let Some(rtv) =
                        self.rtv_for_tex_desc(texture, actual_format, desc.sample_count > 1)
                    else {
                        return false;
                    };
                    let idx = self.rtv_cache_next % self.rtv_cache.len();
                    self.rtv_cache_next = idx.wrapping_add(1);
                    let Some(slot) = self.rtv_cache.get_mut(idx) else {
                        return false;
                    };
                    *slot = Some((tex_raw, actual_format, rtv));
                    (idx, actual_format)
                }
            };
        if !self.ensure_texture(f.w, f.h) {
            return true;
        }
        self.upload(f);
        if self.seq.is_none() {
            return true;
        }
        let target = target_of(rtv_format, self.hdr10);
        if !self.ensure_pixel_shader(target) {
            return true;
        }
        let Some(rtv) = self
            .rtv_cache
            .get(slot_idx)
            .and_then(Option::as_ref)
            .map(|(_, _, rtv)| rtv)
        else {
            return false;
        };
        self.draw_rtv_with_target(rtv, target, w, h);
        true
    }

    /// Raw-handle adapter for [`Self::rtv_for_tex`] (transfers an owned COM reference).
    #[cfg(test)]
    pub fn rtv_for(&self, texture: usize) -> usize {
        // SAFETY: `texture` is a live `ID3D11Texture2D` pointer supplied by the test caller.
        let Some(tex_ref) = (unsafe { ComRef::<ID3D11Texture2D>::from_raw(texture) }) else {
            return 0;
        };
        self.rtv_for_tex(&tex_ref).map_or(0, ComPtr::into_raw)
    }

    /// Draws `f` over render target `rtv` (`w` x `h` pixels), leaving the game's state.
    ///
    /// Queries `ID3D11RenderTargetView::GetDesc` for the target format so non-cached callers
    /// (such as D3D12) can never observe a stale format on a recycled pointer.
    pub(super) fn draw_rtv(
        &mut self,
        rtv: &ComPtr<ID3D11RenderTargetView>,
        w: u32,
        h: u32,
        f: &Frame,
    ) {
        self.draw_rtv_with_format(rtv, w, h, f, None);
    }

    /// Draws `f` over render target `rtv` (`w` x `h` pixels), skipping `rtv.desc()` when the
    /// caller already knows the exact `known_format` of `rtv`.
    pub(super) fn draw_rtv_with_format(
        &mut self,
        rtv: &ComPtr<ID3D11RenderTargetView>,
        w: u32,
        h: u32,
        f: &Frame,
        known_format: Option<u32>,
    ) {
        if !self.ensure_texture(f.w, f.h) {
            return;
        }
        self.upload(f);
        if self.seq.is_none() {
            return;
        }
        let format = known_format.unwrap_or_else(|| rtv.desc().format);
        let target = target_of(format, self.hdr10);
        if !self.ensure_pixel_shader(target) {
            return;
        }
        self.draw_rtv_with_target(rtv, target, w, h);
    }

    fn draw_rtv_with_target(
        &self,
        rtv: &ComPtr<ID3D11RenderTargetView>,
        target: Target,
        w: u32,
        h: u32,
    ) {
        let Some(shader) = (match target {
            Target::Plain => Some(&self.ps),
            Target::Srgb => self.ps_srgb.as_ref(),
            Target::ScRgb => self.ps_scrgb.as_ref(),
            Target::Pq => self.ps_pq.as_ref(),
        }) else {
            return;
        };
        let guard = StateGuard::save(&self.ctx, self.uav_slots);

        // Draw.
        let vp = [0.0, 0.0, w as f32, h as f32, 0.0, 1.0];
        self.ctx.om_set_render_target(rtv);
        self.ctx
            .om_set_blend_state(Some(&self.blend), &[0f32; 4], 0xffff_ffff);
        self.ctx.om_set_depth_stencil_state(Some(&self.depth), 0);
        self.ctx.rs_set_state(Some(&self.raster));
        self.ctx.rs_set_viewport(&vp);
        self.ctx.ia_set_input_layout_opt(None);
        self.ctx.ia_set_primitive_topology(4); // TRIANGLELIST
        self.ctx.vs_set_shader(&self.vs);
        self.ctx.ps_set_shader(shader);
        if guard.gs.is_some() {
            self.ctx.gs_set_shader(None);
        }
        if guard.hs.is_some() {
            self.ctx.hs_set_shader(None);
        }
        if guard.ds.is_some() {
            self.ctx.ds_set_shader(None);
        }
        self.ctx.ps_set_shader_resource(0, self.srv.as_ref());
        self.ctx.ps_set_sampler(0, Some(&self.sampler));
        self.ctx.draw(3, 0);
    }

    /// Raw-handle adapter for [`Self::draw_rtv`].
    #[cfg(test)]
    pub fn draw(&mut self, rtv: usize, w: u32, h: u32, f: &Frame) {
        // SAFETY: `rtv` is a live `ID3D11RenderTargetView` pointer supplied by the test caller.
        let Some(rtv_ref) = (unsafe { ComRef::<ID3D11RenderTargetView>::from_raw(rtv) }) else {
            return;
        };
        self.draw_rtv(&rtv_ref, w, h, f);
    }

    pub fn flush(&self) {
        self.ctx.flush();
    }

    /// Ensures the pixel shader for `target` has been created.
    fn ensure_pixel_shader(&mut self, target: Target) -> bool {
        let (slot, which) = match target {
            Target::Plain => return true,
            Target::Srgb => (&mut self.ps_srgb, Shader::PsSrgb),
            Target::ScRgb => (&mut self.ps_scrgb, Shader::PsScRgb),
            Target::Pq => (&mut self.ps_pq, Shader::PsPq),
        };
        if slot.is_none()
            && let Some(code) = shader_code(which)
            && let Ok(ps) = self.device.create_pixel_shader(code)
        {
            *slot = Some(ps);
        }
        slot.is_some()
    }
}

#[derive(Clone, Copy)]
enum Shader {
    Vs,
    Ps,
    PsSrgb,
    PsScRgb,
    PsPq,
}

/// A shader's bytecode, compiled once a process: a renderer is made again for each new
/// device or swap chain, and compiling is what made the overlay's first frame slow.
fn shader_code(which: Shader) -> Option<&'static [u8]> {
    static CODE: [OnceLock<Option<Vec<u8>>>; 5] = [const { OnceLock::new() }; 5];
    let (i, entry, target) = match which {
        Shader::Vs => (0, c"vs", c"vs_4_0"),
        Shader::Ps => (1, c"ps", c"ps_4_0"),
        Shader::PsSrgb => (2, c"ps_srgb", c"ps_4_0"),
        Shader::PsScRgb => (3, c"ps_scrgb", c"ps_4_0"),
        Shader::PsPq => (4, c"ps_pq", c"ps_4_0"),
    };
    CODE.get(i)?
        .get_or_init(|| {
            compile(
                &format!("#define SDR_WHITE {SDR_WHITE}\n{HLSL}"),
                entry,
                target,
            )
        })
        .as_deref()
}

/// Reads back a render target texture's top-left pixel region, for tests.
#[cfg(test)]
pub fn read_pixels(device: usize, ctx: usize, tex: usize, w: u32, h: u32) -> Vec<u32> {
    // SAFETY: Caller supplies live `ID3D11Device`, `ID3D11DeviceContext`, and `ID3D11Texture2D` pointers.
    let device = unsafe { ComRef::<ID3D11Device>::from_raw(device) }.expect("device");
    // SAFETY: `ctx` is a live `ID3D11DeviceContext` pointer.
    let ctx = unsafe { ComRef::<ID3D11DeviceContext>::from_raw(ctx) }.expect("ctx");
    // SAFETY: `tex` is a live `ID3D11Texture2D` pointer.
    let tex = unsafe { ComRef::<ID3D11Texture2D>::from_raw(tex) }.expect("tex");
    let desc = Texture2dDesc {
        width: w,
        height: h,
        mip_levels: 1,
        array_size: 1,
        format: FORMAT_B8G8R8A8_UNORM,
        sample_count: 1,
        sample_quality: 0,
        usage: 3,
        bind_flags: 0,
        cpu_access: 0x20000,
        misc: 0,
    };
    let staging = device
        .create_texture_2d(&desc, None)
        .expect("staging texture");
    ctx.copy_resource(&staging, &tex);
    let m = ctx.map(&staging, 0, 1, 0).expect("map staging");
    assert!(!m.data.is_null(), "mapped staging buffer is null");
    assert!(
        (m.data as usize).is_multiple_of(4),
        "mapped staging buffer pointer is not 4-byte aligned"
    );
    assert!(
        (m.row_pitch as usize).is_multiple_of(4),
        "mapped staging buffer row_pitch is not 4-byte aligned"
    );
    assert!(
        (w as usize) * 4 <= m.row_pitch as usize,
        "mapped staging buffer row_pitch smaller than requested width"
    );
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in 0..h as usize {
        // SAFETY: `m.data` points to the mapped `w`x`h` BGRA8 staging buffer with pitch `m.row_pitch`.
        let row = unsafe {
            std::slice::from_raw_parts(
                m.data.add(y * m.row_pitch as usize) as *const u32,
                w as usize,
            )
        };
        out.extend_from_slice(row);
    }
    ctx.unmap(&staging, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::super::com::ref_count;
    use super::*;

    fn create_warp_device(
        level: Option<u32>,
    ) -> (ComPtr<ID3D11Device>, ComPtr<ID3D11DeviceContext>) {
        let m = super::super::com::load("d3d11.dll");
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
        // SAFETY: `D3D11CreateDevice` matches the `Create` signature from d3d11.h.
        let create: Create = unsafe {
            std::mem::transmute(super::super::com::proc(m, c"D3D11CreateDevice").unwrap())
        };
        let (levels_ptr, levels_len) = match &level {
            Some(l) => (l as *const u32, 1),
            None => (std::ptr::null(), 0),
        };
        let (mut device, mut ctx, mut fl) = (0usize, 0usize, 0u32);
        // SAFETY: Local out-parameters and optional feature level pointer are valid for `D3D11CreateDevice`.
        let hr = unsafe {
            create(
                0,
                5,
                0,
                0x20,
                levels_ptr,
                levels_len,
                7,
                &mut device,
                &mut fl,
                &mut ctx,
            )
        };
        assert!(hr >= 0, "D3D11CreateDevice {level:?} {hr:#x}");
        // SAFETY: `D3D11CreateDevice` succeeded and returned owned `device` and `ctx` pointers.
        let device = unsafe { ComPtr::<ID3D11Device>::from_raw(device) }.unwrap();
        // SAFETY: `D3D11CreateDevice` succeeded and returned an owned `ID3D11DeviceContext`.
        let ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx) }.unwrap();
        (device, ctx)
    }

    fn upload_test_frame(
        r: &mut Renderer,
        ctx: &ComPtr<ID3D11DeviceContext>,
        w: u32,
        h: u32,
        px: &[u32],
    ) {
        assert!(r.ensure_texture(w, h));
        let tex = r.tex.as_ref().expect("tex");
        let m = ctx.map(tex, 0, 4, 0).unwrap();
        for y in 0..h as usize {
            // SAFETY: `px` holds `w * h` u32s and `m.data` is a mapped `w`x`h` BGRA8 texture.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    px.as_ptr().add(y * w as usize) as *const u8,
                    m.data.add(y * m.row_pitch as usize),
                    w as usize * 4,
                );
            }
        }
        ctx.unmap(tex, 0);
        r.seq = Some(2);
    }

    /// A WARP device, an offscreen render target filled blue, and a frame that is half
    /// clear and half 50% red: the blend must leave blue on the clear half and mix the
    /// other. No window, no GPU.
    #[test]
    fn draws_a_frame_over_a_render_target() {
        let (device, ctx) = create_warp_device(None);
        let (w, h) = (64u32, 32u32);
        let desc = Texture2dDesc {
            width: w,
            height: h,
            mip_levels: 1,
            array_size: 1,
            format: FORMAT_B8G8R8A8_UNORM,
            sample_count: 1,
            sample_quality: 0,
            usage: 0,
            bind_flags: 0x20,
            cpu_access: 0,
            misc: 0,
        };
        let target = device.create_texture_2d(&desc, None).unwrap();
        let mut r = Renderer::new(device.as_raw()).expect("renderer");
        let rtv = r.rtv_for_tex(&target).expect("rtv");
        ctx.clear_render_target_view(&rtv, &[0.0, 0.0, 1.0, 1.0]);
        // Left half clear, right half 50% red, premultiplied.
        let mut px = vec![0u32; (w * h) as usize];
        for y in 0..h as usize {
            for x in (w as usize / 2)..w as usize {
                px[y * w as usize + x] = 0x8080_0000;
            }
        }
        let f = Frame {
            seq: 2,
            w,
            h,
            px: px.as_ptr(),
            header: None,
        };
        // The frame isn't in shared memory: upload it by hand.
        upload_test_frame(&mut r, &ctx, w, h, &px);
        r.draw_rtv(&rtv, w, h, &f);
        let out = read_pixels(device.as_raw(), ctx.as_raw(), target.as_raw(), w, h);
        let left = out[(h as usize / 2) * w as usize + 4];
        let right = out[(h as usize / 2) * w as usize + w as usize - 4];
        assert_eq!(left & 0x00ff_ffff, 0x0000_00ff, "left {left:#x}");
        let (rr, bb) = ((right >> 16) & 0xff, right & 0xff);
        assert!(
            (rr as i32 - 128).abs() <= 2 && (bb as i32 - 127).abs() <= 2,
            "right {right:#x}"
        );
    }

    /// A game's pixel-shader UAV, bound beside its render target, must still be bound
    /// (with its append counter as it was) once the overlay is drawn, and the saved
    /// references dropped again. Slot 1 at feature level 11_0; slot 9, past the RTVs'
    /// eight, at 11_1.
    #[test]
    fn keeps_the_games_pixel_shader_uavs() {
        for (level, slot) in [(0xb000u32, 1usize), (0xb100, 9)] {
            let (device, ctx) = create_warp_device(Some(level));
            let (w, h) = (16u32, 16u32);
            let desc = Texture2dDesc {
                width: w,
                height: h,
                mip_levels: 1,
                array_size: 1,
                format: FORMAT_B8G8R8A8_UNORM,
                sample_count: 1,
                sample_quality: 0,
                usage: 0,
                bind_flags: 0x20,
                cpu_access: 0,
                misc: 0,
            };
            let target = device.create_texture_2d(&desc, None).unwrap();
            // An append buffer: structured, 16 uints, its UAV with a counter.
            let buf_desc: [u32; 6] = [64, 0, 0x80, 0, 0x40, 4];
            let buf = device.create_buffer(&buf_desc).unwrap();
            let uav_desc: [u32; 5] = [0, 1, 0, 16, 4];
            let uav = device
                .create_unordered_access_view(&buf, &uav_desc)
                .unwrap();
            let mut r = Renderer::new(device.as_raw()).expect("renderer");
            let rtv = r.rtv_for_tex(&target).expect("rtv");
            ctx.om_set_render_targets_and_uavs(
                &[Some(rtv.clone())],
                None,
                slot as u32,
                &[Some(uav.clone())],
                &[5u32],
            );
            let (rtv_refs, uav_refs) = (ref_count(&rtv), ref_count(&uav));
            let px = vec![0x8080_8080u32; (w * h) as usize];
            let f = Frame {
                seq: 2,
                w,
                h,
                px: px.as_ptr(),
                header: None,
            };
            assert!(r.ensure_texture(w, h));
            r.seq = Some(2);
            r.draw_rtv(&rtv, w, h, &f);

            let saved = ctx.om_get_render_targets_and_uavs(r.uav_slots);
            assert_eq!(
                saved.rtvs[0].as_ref().map(ComPtr::as_raw),
                Some(rtv.as_raw()),
                "feature level {level:#x}"
            );
            assert_eq!(
                saved.uavs[slot].as_ref().map(ComPtr::as_raw),
                Some(uav.as_raw()),
                "feature level {level:#x}"
            );
            assert_eq!(saved.uavs.iter().filter(|u| u.is_some()).count(), 1);
            drop(saved);
            assert_eq!(
                (ref_count(&rtv), ref_count(&uav)),
                (rtv_refs, uav_refs),
                "references left behind"
            );
            // The counter is still the 5 it was bound with (an initial count of 0 would
            // have reset it).
            let staging_desc: [u32; 6] = [16, 3, 0, 0x20000, 0, 0];
            let staging = device.create_buffer(&staging_desc).unwrap();
            ctx.copy_structure_count(&staging, 0, &uav);
            let mp = ctx.map(&staging, 0, 1, 0).unwrap();
            // SAFETY: `staging` is a mapped 16-byte buffer holding the copied `u32` counter.
            let count = unsafe { *(mp.data as *const u32) };
            ctx.unmap(&staging, 0);
            assert_eq!(count, 5, "feature level {level:#x}");

            ctx.clear_state();
        }
    }

    /// An sRGB back buffer encodes what is written: the overlay's grey must land as the
    /// same grey (encoded once), not brightened by a second encoding.
    #[test]
    fn an_srgb_target_gets_the_frame_encoded_once() {
        let (device, ctx) = create_warp_device(None);
        let (w, h) = (16u32, 16u32);
        let desc = Texture2dDesc {
            width: w,
            height: h,
            mip_levels: 1,
            array_size: 1,
            format: 91,
            sample_count: 1,
            sample_quality: 0,
            usage: 0,
            bind_flags: 0x20,
            cpu_access: 0,
            misc: 0,
        };
        let target = device.create_texture_2d(&desc, None).unwrap();
        let mut r = Renderer::new(device.as_raw()).expect("renderer");
        let rtv = r.rtv_for_tex(&target).expect("rtv");
        ctx.clear_render_target_view(&rtv, &[0.0, 0.0, 0.0, 1.0]);
        let px = vec![0xff80_8080u32; (w * h) as usize];
        let f = Frame {
            seq: 2,
            w,
            h,
            px: px.as_ptr(),
            header: None,
        };
        upload_test_frame(&mut r, &ctx, w, h, &px);
        r.draw_rtv(&rtv, w, h, &f);
        let out = read_pixels(device.as_raw(), ctx.as_raw(), target.as_raw(), w, h);
        let g = out[(h as usize / 2) * w as usize + 4] & 0xff;
        assert!(
            (g as i32 - 0x80).abs() <= 2,
            "grey {:#x}",
            out[(h as usize / 2) * w as usize + 4]
        );
        assert_eq!(target_of(10, false), Target::ScRgb);
        assert_eq!(target_of(87, true), Target::Plain);
        assert_eq!(target_of(24, false), Target::Plain);
        assert_eq!(target_of(24, true), Target::Pq);
    }

    #[test]
    fn uav_span_matches_two_pass_position_rposition() {
        let two_pass = |uavs: &[Option<u8>]| match (
            uavs.iter().position(Option::is_some),
            uavs.iter().rposition(Option::is_some),
        ) {
            (Some(f), Some(l)) => Some((f, l)),
            _ => None,
        };

        type SpanCase<'a> = (&'a [usize], Option<(usize, usize)>);
        let cases: &[SpanCase<'_>] = &[
            (&[], None),
            (&[0], Some((0, 0))),
            (&[31], Some((31, 31))),
            (&[63], Some((63, 63))),
            (&[0, 63], Some((0, 63))),
            (&[5, 11, 19], Some((5, 19))),
            (&[12, 12], Some((12, 12))),
        ];
        for (indices, expected) in cases {
            let mut uavs = [None; UAV_SLOTS_11_1];
            for &i in *indices {
                uavs[i] = Some(1u8);
            }
            assert_eq!(uav_span(&uavs), *expected);
            assert_eq!(uav_span(&uavs), two_pass(&uavs));
        }
    }
}
