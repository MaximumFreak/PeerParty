use std::sync::Arc;

use peerparty_base::com::d3d11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11DepthStencilState, ID3D11Device, ID3D11Device1,
    ID3D11Device5, ID3D11Device5Ext, ID3D11DeviceContext, ID3D11DeviceContext4,
    ID3D11DeviceContextExt, ID3D11DeviceExt, ID3D11PixelShader, ID3D11RasterizerState,
    ID3D11RenderTargetView, ID3D11SamplerState, ID3D11VertexShader, Texture2dDesc,
};
use peerparty_base::com::dcomp::{IDCompositionDevice, IDCompositionTarget, IDCompositionVisual};
use peerparty_base::com::dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGIFactory4, IDXGISwapChain1, IDXGISwapChain2, IDXGISwapChain3,
};
use peerparty_base::com::{ComIid, ComPtr, Guid};
use peerparty_protocol::frame_ring::SLOTS;
use windows_sys::Win32::Foundation::HWND;

use super::display::*;
use super::render_loop::{client_size, note_external_osd, resolve_target_size};
use super::*;

/// Independent per-backend failure latches so a broken swap-chain path is not retried
/// every frame (both may trip if both DirectComposition and HWND flip fail).
#[derive(Default)]
pub(super) struct SwapFallbacks {
    pub(super) dcomp_failed: bool,
    pub(super) hwnd_flip_failed: bool,
}

pub(super) struct Renderer {
    pub(super) hwnd: HWND,
    /// The adapter the device is on.
    pub(super) luid: Luid,
    /// GPU `egui` mesh/texture painter for Layer 0 (underlay) and Layer 2 (overlay).
    /// Declared before D3D11/DirectComposition COM fields so child resources drop first.
    pub(super) egui: Option<crate::gpu_egui::D3d11Egui>,
    pub(super) dcomp_visual: Option<ComPtr<IDCompositionVisual>>,
    pub(super) dcomp_target: Option<ComPtr<IDCompositionTarget>>,
    pub(super) dcomp_dev: Option<ComPtr<IDCompositionDevice>>,
    pub(super) rtv: Option<ComPtr<ID3D11RenderTargetView>>,
    pub(super) swap: Option<ComPtr<IDXGISwapChain1>>,
    /// Explicit pipeline states bound on every draw so injected overlays (such as RTSS)
    /// that leave D3D11 blend, rasterizer, scissor, depth, or shader state dirty cannot
    /// cull or black out the compositor's frames.
    pub(super) depth: ComPtr<ID3D11DepthStencilState>,
    pub(super) raster: ComPtr<ID3D11RasterizerState>,
    pub(super) raster_scissor: ComPtr<ID3D11RasterizerState>,
    pub(super) cursor_blend: ComPtr<ID3D11BlendState>,
    pub(super) blend: ComPtr<ID3D11BlendState>,
    pub(super) sampler: ComPtr<ID3D11SamplerState>,
    /// `cbuffer Pane`, and what it holds now.
    pub(super) cb: ComPtr<ID3D11Buffer>,
    pub(super) cursor_ps: ComPtr<ID3D11PixelShader>,
    pub(super) ps: ComPtr<ID3D11PixelShader>,
    pub(super) vs: ComPtr<ID3D11VertexShader>,
    pub(super) ctx4: ComPtr<ID3D11DeviceContext4>,
    pub(super) ctx: ComPtr<ID3D11DeviceContext>,
    pub(super) dev5: ComPtr<ID3D11Device5>,
    pub(super) dev1: ComPtr<ID3D11Device1>,
    pub(super) dev: ComPtr<ID3D11Device>,
    /// True when `swap` is bound through DirectComposition (transparent alpha); false
    /// when `swap` is an opaque HWND flip-model swap chain (Independent Flip eligible).
    pub(super) composition: bool,
    /// True when DXGI reports `DXGI_FEATURE_PRESENT_ALLOW_TEARING` support on this OS/GPU.
    pub(super) allow_tearing: bool,
    pub(super) fallbacks: SwapFallbacks,
    /// Deferred `IDCompositionDevice::Commit()` so freshly created or resized swap chains
    /// are only committed immediately after `Present()` renders a valid frame.
    pub(super) needs_dcomp_commit: bool,
    pub(super) waitable: HANDLE,
    pub(super) size: (u32, u32),
    pub(super) params: Option<PaneParams>,
    /// The window's monitor as last looked at (the swap chain's format follows it), and
    /// what the probe thread last found it shows.
    pub(super) display: Display,
    pub(super) monitor: usize,
    pub(super) probe: Arc<DisplayProbe>,
    /// Reusable scratch buffers for `draw_layered` to avoid per-frame `Vec` allocations.
    pub(super) order_scratch: Vec<usize>,
    pub(super) drawn_scratch: Vec<(usize, usize)>,
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.egui = None;
        if !self.waitable.is_null() {
            // SAFETY: `self.waitable` is non-null, owned by `self`, and closed once on drop.
            unsafe { CloseHandle(self.waitable) };
        }
        if let Some(visual) = &self.dcomp_visual {
            visual.set_content(None);
        }
        if let Some(target) = &self.dcomp_target {
            target.set_root(None);
        }
        if let Some(dcomp_dev) = &self.dcomp_dev {
            dcomp_dev.commit();
        }
        self.ctx.clear_state();
        self.ctx.flush();
    }
}

impl Renderer {
    /// A device on the adapter `luid` and a swap chain on `hwnd` (starting in
    /// DirectComposition mode so startup labels and fallback thumbnails show through).
    #[cfg_attr(not(test), expect(dead_code, reason = "used only by unit tests"))]
    pub(super) fn new(hwnd: HWND, luid: Luid) -> Option<Renderer> {
        Renderer::new_with_mode(hwnd, luid, true)
    }

    /// A device on the adapter `luid` and a swap chain on `hwnd`, choosing
    /// DirectComposition when `use_composition` is true or an opaque HWND flip-model swap
    /// chain (Independent Flip + tearing eligible) when false.
    pub(super) fn new_with_mode(hwnd: HWND, luid: Luid, use_composition: bool) -> Option<Renderer> {
        let r = Renderer::try_new_with_mode(hwnd, luid, use_composition);
        if r.is_none() {
            eprintln!(
                "peerparty: session: the window can't draw the copies' frames itself; their windows are shown instead"
            );
        }
        r
    }

    fn try_new_with_mode(hwnd: HWND, luid: Luid, use_composition: bool) -> Option<Renderer> {
        let f = factory()?;
        let f4 = f.query::<IDXGIFactory4>()?;
        let f2 = f.query::<IDXGIFactory2>()?;
        let allow_tearing = query_allow_tearing(&f);
        let adapter = f4.enum_adapter_by_luid(luid)?;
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
        // SAFETY: `D3D11CreateDevice` from `d3d11.dll` in System32 matches the `Create` signature.
        let create: Create =
            unsafe { std::mem::transmute(system_proc("d3d11.dll", c"D3D11CreateDevice")?) };
        let (mut dev_raw, mut ctx_raw, mut fl) = (0usize, 0usize, 0u32);
        // SAFETY: `adapter` is valid and all out-pointers point to initialized stack locals.
        let hr = unsafe {
            create(
                adapter.as_raw(),
                0,
                0,
                0x20,
                std::ptr::null(),
                0,
                7,
                &mut dev_raw,
                &mut fl,
                &mut ctx_raw,
            )
        };
        if hr < 0 {
            return None;
        }
        // SAFETY: On success `D3D11CreateDevice` returns owned COM pointers for device and context.
        let dev = unsafe { ComPtr::<ID3D11Device>::from_raw(dev_raw) }?;
        // SAFETY: `ctx_raw` is an owned COM pointer returned alongside `dev_raw`.
        let ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) }?;
        let dev1 = dev.query::<ID3D11Device1>()?;
        let dev5 = dev.query::<ID3D11Device5>()?;
        let ctx4 = ctx.query::<ID3D11DeviceContext4>()?;

        let (vs_bc, ps_bc, cursor_ps_bc) = (
            compile(c"vs", c"vs_4_0")?,
            compile(c"ps", c"ps_4_0")?,
            compile(c"cursor_ps", c"ps_4_0")?,
        );
        // D3D11_BUFFER_DESC: 48 bytes, DEFAULT, CONSTANT_BUFFER.
        let cb_desc: [u32; 6] = [std::mem::size_of::<PaneParams>() as u32, 0, 0x4, 0, 0, 0];
        let vs = dev.create_vertex_shader(&vs_bc).ok()?;
        let ps = dev.create_pixel_shader(&ps_bc).ok()?;
        let cursor_ps = dev.create_pixel_shader(&cursor_ps_bc).ok()?;
        let cb = dev.create_buffer(&cb_desc).ok()?;

        // D3D11_BLEND_DESC: opaque overwrite on render target 0, all colour channels on.
        let mut blend_desc = [0u32; 2 + 8 * 8];
        blend_desc[2] = 0; // BlendEnable = FALSE
        blend_desc[3] = 2; // SrcBlend ONE
        blend_desc[4] = 1; // DestBlend ZERO
        blend_desc[5] = 1; // BlendOp ADD
        blend_desc[6] = 2; // SrcBlendAlpha ONE
        blend_desc[7] = 1; // DestBlendAlpha ZERO
        blend_desc[8] = 1; // BlendOpAlpha ADD
        blend_desc[9] = 0xf; // RenderTargetWriteMask ALL
        // Premultiplied alpha blend for GPU virtual cursor quads.
        let mut cursor_blend_desc = [0u32; 2 + 8 * 8];
        cursor_blend_desc[2] = 1; // BlendEnable = TRUE
        cursor_blend_desc[3] = 2; // SrcBlend ONE
        cursor_blend_desc[4] = 6; // DestBlend INV_SRC_ALPHA
        cursor_blend_desc[5] = 1; // BlendOp ADD
        cursor_blend_desc[6] = 2; // SrcBlendAlpha ONE
        cursor_blend_desc[7] = 6; // DestBlendAlpha INV_SRC_ALPHA
        cursor_blend_desc[8] = 1; // BlendOpAlpha ADD
        cursor_blend_desc[9] = 0xf; // RenderTargetWriteMask ALL
        // D3D11_RASTERIZER_DESC: solid, no culling, depth clip on, scissor off.
        let raster_desc: [u32; 10] = [3, 1, 0, 0, 0, 0, 1, 0, 0, 0];
        let raster_scissor_desc: [u32; 10] = [3, 1, 0, 0, 0, 0, 1, 1, 0, 0];
        // D3D11_DEPTH_STENCIL_DESC: depth and stencil off (valid comparison functions).
        let depth_desc: [u32; 13] = [0, 0, 8, 0, 0xffff, 1, 1, 1, 8, 1, 1, 1, 8];
        // D3D11_SAMPLER_DESC: bilinear, clamped.
        let mut sampler_desc = [0u32; 13];
        sampler_desc[0] = 0x15;
        sampler_desc[1] = 3;
        sampler_desc[2] = 3;
        sampler_desc[3] = 3;
        sampler_desc[5] = 1;
        sampler_desc[6] = 1;
        sampler_desc[12] = f32::MAX.to_bits();

        let blend = dev.create_blend_state(&blend_desc).ok()?;
        let cursor_blend = dev.create_blend_state(&cursor_blend_desc).ok()?;
        let depth = dev.create_depth_stencil_state(&depth_desc).ok()?;
        let raster = dev.create_rasterizer_state(&raster_desc).ok()?;
        let raster_scissor = dev.create_rasterizer_state(&raster_scissor_desc).ok()?;
        let sampler = dev.create_sampler_state(&sampler_desc).ok()?;

        note_external_osd();
        let egui = crate::gpu_egui::D3d11Egui::new(dev.as_raw());
        let monitor = monitor_of(hwnd);
        let display = display_of(monitor);
        let mut r = Renderer {
            hwnd,
            luid,
            egui,
            dcomp_visual: None,
            dcomp_target: None,
            dcomp_dev: None,
            rtv: None,
            swap: None,
            depth,
            raster,
            raster_scissor,
            cursor_blend,
            blend,
            sampler,
            cb,
            cursor_ps,
            ps,
            vs,
            ctx4,
            ctx,
            dev5,
            dev1,
            dev,
            composition: false,
            allow_tearing,
            fallbacks: SwapFallbacks::default(),
            needs_dcomp_commit: false,
            waitable: std::ptr::null_mut(),
            size: (0, 0),
            params: None,
            display,
            monitor,
            probe: DisplayProbe::start(monitor),
            order_scratch: Vec::with_capacity(8),
            drawn_scratch: Vec::with_capacity(8),
        };
        if !r.attach_swap_chain(&f2, use_composition, true) {
            return None;
        }
        if r.display.hdr {
            eprintln!(
                "peerparty: session: the window's display is in HDR; it draws in scRGB (SDR white {:.0} nits)",
                r.display.sdr_white * 80.0
            );
        }
        Some(r)
    }

    pub(super) fn swap_flags(&self) -> u32 {
        let mut flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
        if !self.composition && self.allow_tearing {
            flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;
        }
        flags
    }

    pub(super) fn swap_mode_desc(&self) -> &'static str {
        if self.composition {
            "DirectComposition"
        } else if self.allow_tearing {
            "HWND flip (Independent Flip, tearing-capable)"
        } else {
            "HWND flip (Independent Flip)"
        }
    }

    /// Creates and binds either a premultiplied DirectComposition flip swap chain (when
    /// GDI labels or fallback DWM thumbnails need to show through) or an opaque HWND
    /// flip-model swap chain (allowing Windows Independent Flip and tearing).
    pub(super) fn attach_swap_chain(
        &mut self,
        f2: &ComPtr<IDXGIFactory2>,
        use_composition: bool,
        allow_no_tearing: bool,
    ) -> bool {
        let (w, h) = client_size(self.hwnd);
        let (w, h) = (w.max(1), h.max(1));
        let (format, space) = self.display.swap_format();
        if use_composition {
            if !self.setup_composition(f2, w, h, format) {
                self.fallbacks.dcomp_failed = true;
                if !self.setup_hwnd_flip(f2, w, h, format, true) {
                    return false;
                }
            }
        } else if !self.setup_hwnd_flip(f2, w, h, format, allow_no_tearing) {
            self.fallbacks.hwnd_flip_failed = true;
            if !self.setup_composition(f2, w, h, format) {
                self.fallbacks.dcomp_failed = true;
                return false;
            }
        }
        self.set_color_space(space);
        // No Alt+Enter fullscreen of DXGI's own: the window manages itself.
        f2.make_window_association(self.hwnd, 0x1 | 0x2);
        if let Some(swap2) = self
            .swap
            .as_ref()
            .and_then(ComPtr::query::<IDXGISwapChain2>)
        {
            swap2.set_maximum_frame_latency(1);
            self.waitable = swap2.frame_latency_waitable_object();
        }
        self.size = (w, h);
        true
    }

    /// Releases the current swap chain (and any DirectComposition visual tree) without
    /// touching the D3D11 device or opened pane textures.
    pub(super) fn teardown_swap_chain(&mut self) {
        if !self.waitable.is_null() {
            // SAFETY: `self.waitable` is owned by `self` and immediately nulled after closing.
            unsafe { CloseHandle(self.waitable) };
            self.waitable = std::ptr::null_mut();
        }
        if let Some(visual) = &self.dcomp_visual {
            visual.set_content(None);
        }
        if let Some(target) = &self.dcomp_target {
            target.set_root(None);
        }
        if let Some(dcomp_dev) = &self.dcomp_dev {
            dcomp_dev.commit();
            dcomp_dev.wait_for_commit_completion();
        }
        self.ctx.clear_state();
        self.ctx.flush();
        self.dcomp_visual = None;
        self.dcomp_target = None;
        self.dcomp_dev = None;
        self.rtv = None;
        self.swap = None;
        self.composition = false;
        self.needs_dcomp_commit = false;
        self.size = (0, 0);
    }

    /// Switches between DirectComposition and opaque HWND flip-model swap chain in place
    /// without recreating the D3D11 device or reopening any copy's shared textures.
    /// Returns true if the requested mode is now active.
    #[cfg(test)]
    pub(super) fn switch_swap_chain(&mut self, use_composition: bool) -> bool {
        self.switch_swap_chain_for(use_composition, true)
    }

    pub(super) fn switch_swap_chain_for(
        &mut self,
        use_composition: bool,
        allow_no_tearing: bool,
    ) -> bool {
        if self.composition == use_composition && self.swap.is_some() {
            return true;
        }
        let Some(f) = factory() else { return false };
        let Some(f2) = f.query::<IDXGIFactory2>() else {
            return false;
        };
        drop(f);
        self.teardown_swap_chain();
        let ok = self.attach_swap_chain(&f2, use_composition, allow_no_tearing);
        ok && self.composition == use_composition
    }

    /// Creates an opaque HWND flip-discard swap chain (3 buffers), enabling
    /// `DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING` when supported. When `allow_no_tearing_fallback`
    /// is false (switching specifically for unsynced tearing), a tearing rejection fails so
    /// the caller stays on DirectComposition instead of creating a throwaway swap chain.
    pub(super) fn setup_hwnd_flip(
        &mut self,
        f2: &ComPtr<IDXGIFactory2>,
        w: u32,
        h: u32,
        format: u32,
        allow_no_tearing_fallback: bool,
    ) -> bool {
        let mut flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
        if self.allow_tearing {
            flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;
        }
        // DXGI_SWAP_CHAIN_DESC1: 3 buffers, DXGI_SCALING_STRETCH (0),
        // DXGI_SWAP_EFFECT_FLIP_DISCARD (4), DXGI_ALPHA_MODE_UNSPECIFIED (0).
        let mut desc: [u32; 12] = [w, h, format, 0, 1, 0, 0x20, 3, 0, 4, 0, flags];
        if let Ok(swap) = f2.create_swap_chain_for_hwnd(&self.dev, self.hwnd, &desc) {
            self.swap = Some(swap);
            self.composition = false;
            return true;
        }
        // Retry without ALLOW_TEARING only when HWND flip is the fallback for missing dcomp.
        if self.allow_tearing {
            self.allow_tearing = false;
            if allow_no_tearing_fallback {
                desc[11] = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
                if let Ok(swap) = f2.create_swap_chain_for_hwnd(&self.dev, self.hwnd, &desc) {
                    self.swap = Some(swap);
                    self.composition = false;
                    return true;
                }
            }
        }
        self.swap = None;
        false
    }

    /// Creates a premultiplied DirectComposition flip-discard swap chain (3 buffers) and
    /// binds it to `self.hwnd` via `dcomp.dll` from System32.
    pub(super) fn setup_composition(
        &mut self,
        f2: &ComPtr<IDXGIFactory2>,
        w: u32,
        h: u32,
        format: u32,
    ) -> bool {
        type CreateDComp = unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32;
        let Some(create_fn) = system_proc("dcomp.dll", c"DCompositionCreateDevice") else {
            return false;
        };
        // SAFETY: `DCompositionCreateDevice` from `dcomp.dll` in System32 matches `CreateDComp`.
        let create: CreateDComp = unsafe { std::mem::transmute(create_fn) };
        let Some(dxgi_dev) = self.dev.query::<IDXGIDevice>() else {
            return false;
        };
        let mut dcomp_dev_raw = 0usize;
        // SAFETY: `dxgi_dev` is live and out-pointer points to a stack local.
        let hr = unsafe {
            create(
                dxgi_dev.as_raw(),
                &IDCompositionDevice::IID,
                &mut dcomp_dev_raw,
            )
        };
        drop(dxgi_dev);
        let Some(dcomp_dev) = (hr >= 0)
            // SAFETY: On success `DCompositionCreateDevice` returns an owned `IDCompositionDevice`.
            .then(|| unsafe { ComPtr::<IDCompositionDevice>::from_raw(dcomp_dev_raw) })
            .flatten()
        else {
            return false;
        };
        // DXGI_SWAP_CHAIN_DESC1: 3 buffers, DXGI_SCALING_STRETCH (0),
        // DXGI_SWAP_EFFECT_FLIP_DISCARD (4), DXGI_ALPHA_MODE_PREMULTIPLIED (1),
        // DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT (0x40).
        let desc: [u32; 12] = [
            w,
            h,
            format,
            0,
            1,
            0,
            0x20,
            3,
            0,
            4,
            1,
            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
        ];
        // `Commit()` is deferred until immediately after `Present()` draws a valid frame.
        let swap = f2.create_swap_chain_for_composition(&self.dev, &desc).ok();
        let target = swap
            .as_ref()
            .and_then(|_| dcomp_dev.create_target_for_hwnd(self.hwnd, true).ok());
        let visual = target.as_ref().and_then(|_| dcomp_dev.create_visual().ok());
        let ok = match (&swap, &target, &visual) {
            (Some(s), Some(t), Some(v)) => v.set_content(Some(s)) >= 0 && t.set_root(Some(v)) >= 0,
            _ => false,
        };
        if !ok {
            if let Some(v) = &visual {
                v.set_content(None);
            }
            if let Some(t) = &target {
                t.set_root(None);
            }
            dcomp_dev.commit();
            drop(visual);
            drop(target);
            drop(swap);
            drop(dcomp_dev);
            return false;
        }
        self.swap = swap;
        self.composition = true;
        self.dcomp_dev = Some(dcomp_dev);
        self.dcomp_target = target;
        self.dcomp_visual = visual;
        self.needs_dcomp_commit = true;
        true
    }

    /// IDXGISwapChain3::SetColorSpace1 (38), where the swap chain has it.
    pub(super) fn set_color_space(&self, space: u32) {
        if let Some(swap3) = self
            .swap
            .as_ref()
            .and_then(ComPtr::query::<IDXGISwapChain3>)
        {
            swap3.set_color_space1(space);
        }
    }

    /// Looks at the window's monitor at once when it moved to another one, else takes
    /// the probe thread's latest look (`DisplayProbe`), and moves the swap chain to the
    /// format it wants. Whether anything changed (everything is drawn again).
    pub(super) fn check_display(&mut self) -> bool {
        let monitor = monitor_of(self.hwnd);
        let d = if monitor != self.monitor {
            self.monitor = monitor;
            self.probe
                .monitor
                .store(monitor, std::sync::atomic::Ordering::Release);
            display_of(monitor)
        } else {
            match self.probe.take(monitor) {
                Some(d) => d,
                None => return false,
            }
        };
        if d == self.display {
            return false;
        }
        let was = std::mem::replace(&mut self.display, d);
        self.params = None;
        if was.hdr != d.hdr {
            eprintln!(
                "peerparty: session: the window's display is {}",
                if d.hdr {
                    "in HDR now; it draws in scRGB"
                } else {
                    "in SDR now"
                }
            );
            // Resized at the next `target`, in the new format.
            self.size = (0, 0);
        }
        true
    }

    /// The back buffer's view, the buffers resized first if the window's client area was
    /// (or the display wants another format, or a DirectComposition `size_override` is active).
    pub(super) fn target(
        &mut self,
        size_override: Option<(u32, u32)>,
    ) -> Option<ComPtr<ID3D11RenderTargetView>> {
        let (w, h) = resolve_target_size(
            self.composition && self.dcomp_dev.is_some(),
            client_size(self.hwnd),
            size_override,
        );
        if (w, h) != self.size && w > 0 && h > 0 {
            self.rtv = None;
            self.ctx.clear_state();
            let (format, space) = self.display.swap_format();
            // IDXGISwapChain::ResizeBuffers (13), same count, the display's format, the
            // same flags (`ALLOW_TEARING` must be preserved when created with it).
            let flags = self.swap_flags();
            if self.swap.as_ref()?.resize_buffers(0, w, h, format, flags) < 0 {
                return None;
            }
            self.set_color_space(space);
            if self.dcomp_dev.is_some() {
                self.needs_dcomp_commit = true;
            }
            self.size = (w, h);
        }
        if self.rtv.is_none() {
            let tex = self.swap.as_ref()?.get_buffer(0).ok()?;
            self.rtv = self.dev.create_render_target_view(&tex).ok();
        }
        self.rtv.clone()
    }

    /// A pixel pane's frame in `slot` (sequence `seq`) uploaded, unless it already is.
    pub(super) fn upload(&self, o: &mut Opened, slot: usize, seq: u32) {
        let Some(p) = o
            .surface
            .pixels
            .as_ref()
            .filter(|_| o.uploaded != Some((slot, seq)))
        else {
            return;
        };
        let Some(tex) = o.tex[0].as_ref() else {
            return;
        };
        // ID3D11DeviceContext::Map (14), WRITE_DISCARD; Unmap (15).
        let Ok(mapped) = self.ctx.map(tex, 0, 4, 0) else {
            return;
        };
        let pitch = mapped.row_pitch as usize;
        let rows = p.slot(slot);
        let n = (p.width as usize).saturating_mul(
            peerparty_protocol::frame_ring::bytes_per_pixel(p.format).unwrap_or(4) as usize,
        );
        let stride = p.stride as usize;
        let height = p.height as usize;
        let valid = !mapped.data.is_null()
            && n <= stride
            && n <= pitch
            && rows.len() >= height.saturating_mul(stride);
        if valid {
            for y in 0..height {
                let from = &rows[y * stride..y * stride + n];
                // SAFETY: `valid` ensures `mapped.data` is non-null, `n <= stride`, `n <= pitch`,
                // and `rows.len() >= height * stride`, so each row copy is in bounds and disjoint.
                unsafe {
                    std::ptr::copy_nonoverlapping(from.as_ptr(), mapped.data.add(y * pitch), n)
                };
            }
        }
        self.ctx.unmap(tex, 0);
        if valid {
            o.uploaded = Some((slot, seq));
        }
    }

    /// A copy's textures and fences, opened here; for pixels, a texture to upload them to.
    pub(super) fn open(&self, s: &Arc<SharedSurface>) -> Option<Opened> {
        let format = if s.pixels.is_some() {
            view_format(s.format)
        } else {
            shared_srv_format(s.format)
        };
        let input = input_of(format, s.color_space);
        let mut o = Opened {
            surface: s.clone(),
            srv: [const { None }; SLOTS],
            tex: [const { None }; SLOTS],
            content: None,
            armed_fence: 0,
            last_submitted_fence: 0,
            stall_cooldown: 0,
            last_present_waited: false,
            release: None,
            released: 0,
            input,
            pixels: false,
            uploaded: None,
            last: None,
        };
        if let Some(p) = &s.pixels {
            // D3D11_TEXTURE2D_DESC: DYNAMIC, SHADER_RESOURCE, CPU_ACCESS_WRITE.
            let desc = Texture2dDesc {
                width: p.width,
                height: p.height,
                mip_levels: 1,
                array_size: 1,
                format,
                sample_count: 1,
                sample_quality: 0,
                usage: 2,
                bind_flags: 0x8,
                cpu_access: 0x10000,
                misc: 0,
            };
            let tex = self.dev.create_texture_2d(&desc, None).ok()?;
            let srv = self.dev.create_shader_resource_view(&tex).ok()?;
            o.tex[0] = Some(tex);
            o.srv[0] = Some(srv);
            o.pixels = true;
            return Some(o);
        }
        for i in 0..SLOTS {
            let tex = self.dev1.open_shared_resource1(s.textures[i]).ok()?;
            // D3D11_SHADER_RESOURCE_VIEW_DESC: TEXTURE2D, mip 0, one level.
            let desc: [u32; 6] = [format, 4, 0, 1, 0, 0];
            let srv = self
                .dev
                .create_shader_resource_view_with_desc(&tex, &desc)
                .ok()?;
            o.tex[i] = Some(tex);
            o.srv[i] = Some(srv);
        }
        let content_fence = self.dev5.open_shared_fence(s.content).ok()?;
        let release_fence = self.dev5.open_shared_fence(s.release).ok()?;
        // `ID3D11Fence::GetCompletedValue()` returns `u64::MAX` when the device is removed:
        // reject the surface instead of storing `u64::MAX` (which would overflow `o.released + 1`).
        if content_fence.completed_value() == u64::MAX {
            return None;
        }
        let completed = release_fence.completed_value();
        if completed == u64::MAX {
            return None;
        }
        o.content = Some(content_fence);
        // Start where the release fence is (another device may have signalled it).
        o.released = completed;
        o.release = Some(release_fence);
        Some(o)
    }
}
