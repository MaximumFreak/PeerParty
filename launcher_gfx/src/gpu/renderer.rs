use std::sync::Arc;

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
    pub(super) dev: usize,
    pub(super) dev1: usize,
    pub(super) dev5: usize,
    pub(super) ctx: usize,
    pub(super) ctx4: usize,
    pub(super) swap: usize,
    /// True when `swap` is bound through DirectComposition (transparent alpha); false
    /// when `swap` is an opaque HWND flip-model swap chain (Independent Flip eligible).
    pub(super) composition: bool,
    /// True when DXGI reports `DXGI_FEATURE_PRESENT_ALLOW_TEARING` support on this OS/GPU.
    pub(super) allow_tearing: bool,
    pub(super) fallbacks: SwapFallbacks,
    pub(super) dcomp_dev: usize,
    pub(super) dcomp_target: usize,
    pub(super) dcomp_visual: usize,
    /// Deferred `IDCompositionDevice::Commit()` so freshly created or resized swap chains
    /// are only committed immediately after `Present()` renders a valid frame.
    pub(super) needs_dcomp_commit: bool,
    pub(super) waitable: HANDLE,
    pub(super) rtv: usize,
    pub(super) size: (u32, u32),
    pub(super) vs: usize,
    pub(super) ps: usize,
    pub(super) cursor_ps: usize,
    /// `cbuffer Pane`, and what it holds now.
    pub(super) cb: usize,
    pub(super) params: Option<PaneParams>,
    pub(super) sampler: usize,
    /// Explicit pipeline states bound on every draw so injected overlays (such as RTSS)
    /// that leave D3D11 blend, rasterizer, scissor, depth, or shader state dirty cannot
    /// cull or black out the compositor's frames.
    pub(super) blend: usize,
    pub(super) cursor_blend: usize,
    pub(super) raster: usize,
    pub(super) raster_scissor: usize,
    pub(super) depth: usize,
    /// The window's monitor as last looked at (the swap chain's format follows it), and
    /// what the probe thread last found it shows.
    pub(super) display: Display,
    pub(super) monitor: usize,
    pub(super) probe: Arc<DisplayProbe>,
    /// GPU `egui` mesh/texture painter for Layer 0 (underlay) and Layer 2 (overlay).
    pub(super) egui: Option<crate::gpu_egui::D3d11Egui>,
    /// Reusable scratch buffers for `draw_layered` to avoid per-frame `Vec` allocations.
    pub(super) order_scratch: Vec<usize>,
    pub(super) drawn_scratch: Vec<(usize, usize)>,
}

/// What a monitor shows, looked at again once a second on a thread of its own: building
/// a DXGI factory and walking every output, then the display config, took milliseconds
/// on the render thread, a stutter a second on some setups. The thread ends within a
/// second of its renderer.

impl Drop for Renderer {
    fn drop(&mut self) {
        self.egui = None;
        if !self.waitable.is_null() {
            unsafe { CloseHandle(self.waitable) };
        }
        if self.dcomp_visual != 0 {
            vcall!(self.dcomp_visual, 15, fn(usize) -> i32, 0); // SetContent(NULL)
        }
        if self.dcomp_target != 0 {
            vcall!(self.dcomp_target, 3, fn(usize) -> i32, 0); // SetRoot(NULL)
        }
        if self.dcomp_dev != 0 {
            vcall!(self.dcomp_dev, 3, fn() -> i32); // Commit
        }
        if self.ctx != 0 {
            vcall!(self.ctx, 110, fn() -> ()); // ClearState
            vcall!(self.ctx, 111, fn() -> ()); // Flush
        }
        for o in [
            self.dcomp_visual,
            self.dcomp_target,
            self.dcomp_dev,
            self.rtv,
            self.swap,
            self.depth,
            self.raster,
            self.raster_scissor,
            self.cursor_blend,
            self.blend,
            self.sampler,
            self.cb,
            self.cursor_ps,
            self.ps,
            self.vs,
            self.ctx4,
            self.ctx,
            self.dev5,
            self.dev1,
            self.dev,
        ] {
            release(o);
        }
    }
}

/// What the window's monitor shows: HDR (Windows runs it in HDR10) or not, and Windows'
/// SDR white level on it in scRGB (1.0 = 80 nits; what SDR content's white is shown at).

impl Renderer {
    /// A device on the adapter `luid` and a swap chain on `hwnd` (starting in
    /// DirectComposition mode so startup labels and fallback thumbnails show through).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn new(hwnd: HWND, luid: Luid) -> Option<Renderer> {
        Renderer::new_with_mode(hwnd, luid, true)
    }

    /// A device on the adapter `luid` and a swap chain on `hwnd`, choosing
    /// DirectComposition when `use_composition` is true or an opaque HWND flip-model swap
    /// chain (Independent Flip + tearing eligible) when false.
    pub(super) fn new_with_mode(hwnd: HWND, luid: Luid, use_composition: bool) -> Option<Renderer> {
        let f = factory()?;
        let f4 = query(f, &IID_IDXGIFACTORY4);
        let f2 = query(f, &IID_IDXGIFACTORY2);
        let allow_tearing = query_allow_tearing(f);
        let mut adapter = 0usize;
        if f4 != 0 {
            // IDXGIFactory4::EnumAdapterByLuid is slot 26.
            vcall!(
                f4,
                26,
                fn(Luid, *const Guid, *mut usize) -> i32,
                luid,
                &IID_IDXGIADAPTER,
                &mut adapter
            );
        }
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
        let create: Option<Create> = system_proc("d3d11.dll", c"D3D11CreateDevice")
            .map(|p| unsafe { std::mem::transmute(p) });
        let mut r = Renderer {
            hwnd,
            luid,
            dev: 0,
            dev1: 0,
            dev5: 0,
            ctx: 0,
            ctx4: 0,
            swap: 0,
            composition: false,
            allow_tearing,
            fallbacks: SwapFallbacks::default(),
            dcomp_dev: 0,
            dcomp_target: 0,
            dcomp_visual: 0,
            needs_dcomp_commit: false,
            waitable: std::ptr::null_mut(),
            rtv: 0,
            size: (0, 0),
            vs: 0,
            ps: 0,
            cursor_ps: 0,
            cb: 0,
            params: None,
            sampler: 0,
            blend: 0,
            cursor_blend: 0,
            raster: 0,
            raster_scissor: 0,
            depth: 0,
            display: Display::SDR,
            monitor: monitor_of(hwnd),
            probe: DisplayProbe::start(monitor_of(hwnd)),
            egui: None,
            order_scratch: Vec::with_capacity(8),
            drawn_scratch: Vec::with_capacity(8),
        };
        r.display = display_of(r.monitor);
        let mut fl = 0u32;
        let ok = adapter != 0
            && create.is_some_and(|c| unsafe { c(adapter, 0, 0, 0x20, std::ptr::null(), 0, 7, &mut r.dev, &mut fl, &mut r.ctx) } >= 0)
            && r.setup(f2, use_composition);
        for o in [adapter, f2, f4, f] {
            release(o);
        }
        if !ok {
            eprintln!(
                "peerparty: session: the window can't draw the copies' frames itself; their windows are shown instead"
            );
        }
        ok.then_some(r)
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

    pub(super) fn setup(&mut self, f2: usize, use_composition: bool) -> bool {
        self.dev1 = query(self.dev, &IID_ID3D11DEVICE1);
        self.dev5 = query(self.dev, &IID_ID3D11DEVICE5);
        self.ctx4 = query(self.ctx, &IID_ID3D11DEVICECONTEXT4);
        if self.dev1 == 0 || self.dev5 == 0 || self.ctx4 == 0 || f2 == 0 {
            return false;
        }
        let (Some(vs), Some(ps), Some(cursor_ps)) = (
            compile(c"vs", c"vs_4_0"),
            compile(c"ps", c"ps_4_0"),
            compile(c"cursor_ps", c"ps_4_0"),
        ) else {
            return false;
        };
        let ok = |hr: i32| hr >= 0;
        // D3D11_BUFFER_DESC: 16 bytes, DEFAULT, CONSTANT_BUFFER.
        let cb: [u32; 6] = [std::mem::size_of::<PaneParams>() as u32, 0, 0x4, 0, 0, 0];
        if !ok(vcall!(
            self.dev,
            12,
            fn(*const u8, usize, usize, *mut usize) -> i32,
            vs.as_ptr(),
            vs.len(),
            0,
            &mut self.vs
        )) || !ok(vcall!(
            self.dev,
            15,
            fn(*const u8, usize, usize, *mut usize) -> i32,
            ps.as_ptr(),
            ps.len(),
            0,
            &mut self.ps
        )) || !ok(vcall!(
            self.dev,
            15,
            fn(*const u8, usize, usize, *mut usize) -> i32,
            cursor_ps.as_ptr(),
            cursor_ps.len(),
            0,
            &mut self.cursor_ps
        )) || !ok(vcall!(
            self.dev,
            3,
            fn(*const u32, usize, *mut usize) -> i32,
            cb.as_ptr(),
            0,
            &mut self.cb
        )) {
            return false;
        }
        // D3D11_BLEND_DESC: opaque overwrite on render target 0, all colour channels on.
        let mut blend = [0u32; 2 + 8 * 8];
        blend[2] = 0; // BlendEnable = FALSE
        blend[3] = 2; // SrcBlend ONE
        blend[4] = 1; // DestBlend ZERO
        blend[5] = 1; // BlendOp ADD
        blend[6] = 2; // SrcBlendAlpha ONE
        blend[7] = 1; // DestBlendAlpha ZERO
        blend[8] = 1; // BlendOpAlpha ADD
        blend[9] = 0xf; // RenderTargetWriteMask ALL
        // Premultiplied alpha blend for GPU virtual cursor quads.
        let mut cursor_blend = [0u32; 2 + 8 * 8];
        cursor_blend[2] = 1; // BlendEnable = TRUE
        cursor_blend[3] = 2; // SrcBlend ONE
        cursor_blend[4] = 6; // DestBlend INV_SRC_ALPHA
        cursor_blend[5] = 1; // BlendOp ADD
        cursor_blend[6] = 2; // SrcBlendAlpha ONE
        cursor_blend[7] = 6; // DestBlendAlpha INV_SRC_ALPHA
        cursor_blend[8] = 1; // BlendOpAlpha ADD
        cursor_blend[9] = 0xf; // RenderTargetWriteMask ALL
        // D3D11_RASTERIZER_DESC: solid, no culling, depth clip on, scissor off.
        let raster: [u32; 10] = [3, 1, 0, 0, 0, 0, 1, 0, 0, 0];
        let raster_scissor: [u32; 10] = [3, 1, 0, 0, 0, 0, 1, 1, 0, 0];
        // D3D11_DEPTH_STENCIL_DESC: depth and stencil off (valid comparison functions).
        let depth: [u32; 13] = [0, 0, 8, 0, 0xffff, 1, 1, 1, 8, 1, 1, 1, 8];
        // D3D11_SAMPLER_DESC: bilinear, clamped.
        let mut sampler = [0u32; 13];
        sampler[0] = 0x15;
        sampler[1] = 3;
        sampler[2] = 3;
        sampler[3] = 3;
        sampler[5] = 1;
        sampler[6] = 1;
        sampler[12] = f32::MAX.to_bits();
        if !ok(vcall!(
            self.dev,
            20,
            fn(*const u32, *mut usize) -> i32,
            blend.as_ptr(),
            &mut self.blend
        )) || !ok(vcall!(
            self.dev,
            20,
            fn(*const u32, *mut usize) -> i32,
            cursor_blend.as_ptr(),
            &mut self.cursor_blend
        )) || !ok(vcall!(
            self.dev,
            21,
            fn(*const u32, *mut usize) -> i32,
            depth.as_ptr(),
            &mut self.depth
        )) || !ok(vcall!(
            self.dev,
            22,
            fn(*const u32, *mut usize) -> i32,
            raster.as_ptr(),
            &mut self.raster
        )) || !ok(vcall!(
            self.dev,
            22,
            fn(*const u32, *mut usize) -> i32,
            raster_scissor.as_ptr(),
            &mut self.raster_scissor
        )) || !ok(vcall!(
            self.dev,
            23,
            fn(*const u32, *mut usize) -> i32,
            sampler.as_ptr(),
            &mut self.sampler
        )) {
            return false;
        }
        note_external_osd();
        self.egui = crate::gpu_egui::D3d11Egui::new(self.dev);
        if !self.attach_swap_chain(f2, use_composition, true) {
            return false;
        }
        if self.display.hdr {
            eprintln!(
                "peerparty: session: the window's display is in HDR; it draws in scRGB (SDR white {:.0} nits)",
                self.display.sdr_white * 80.0
            );
        }
        true
    }

    /// Creates and binds either a premultiplied DirectComposition flip swap chain (when
    /// GDI labels or fallback DWM thumbnails need to show through) or an opaque HWND
    /// flip-model swap chain (allowing Windows Independent Flip and tearing).
    pub(super) fn attach_swap_chain(
        &mut self,
        f2: usize,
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
        vcall!(f2, 8, fn(HWND, u32) -> i32, self.hwnd, 0x1 | 0x2);
        let swap2 = query(self.swap, &IID_IDXGISWAPCHAIN2);
        if swap2 != 0 {
            vcall!(swap2, 31, fn(u32) -> i32, 1); // SetMaximumFrameLatency
            self.waitable = vcall!(swap2, 33, fn() -> HANDLE); // GetFrameLatencyWaitableObject
            release(swap2);
        }
        self.size = (w, h);
        true
    }

    /// Releases the current swap chain (and any DirectComposition visual tree) without
    /// touching the D3D11 device or opened pane textures.
    pub(super) fn teardown_swap_chain(&mut self) {
        if !self.waitable.is_null() {
            unsafe { CloseHandle(self.waitable) };
            self.waitable = std::ptr::null_mut();
        }
        if self.dcomp_visual != 0 {
            vcall!(self.dcomp_visual, 15, fn(usize) -> i32, 0); // SetContent(NULL)
        }
        if self.dcomp_target != 0 {
            vcall!(self.dcomp_target, 3, fn(usize) -> i32, 0); // SetRoot(NULL)
        }
        if self.dcomp_dev != 0 {
            vcall!(self.dcomp_dev, 3, fn() -> i32); // Commit
            vcall!(self.dcomp_dev, 4, fn() -> i32); // WaitForCommitCompletion
        }
        if self.ctx != 0 {
            vcall!(self.ctx, 110, fn() -> ()); // ClearState
            vcall!(self.ctx, 111, fn() -> ()); // Flush
        }
        for o in [
            &mut self.dcomp_visual,
            &mut self.dcomp_target,
            &mut self.dcomp_dev,
            &mut self.rtv,
            &mut self.swap,
        ] {
            release(*o);
            *o = 0;
        }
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
        if self.composition == use_composition && self.swap != 0 {
            return true;
        }
        let Some(f) = factory() else { return false };
        let f2 = query(f, &IID_IDXGIFACTORY2);
        release(f);
        if f2 == 0 {
            return false;
        }
        self.teardown_swap_chain();
        let ok = self.attach_swap_chain(f2, use_composition, allow_no_tearing);
        release(f2);
        ok && self.composition == use_composition
    }

    /// Creates an opaque HWND flip-discard swap chain (3 buffers), enabling
    /// `DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING` when supported. When `allow_no_tearing_fallback`
    /// is false (switching specifically for unsynced tearing), a tearing rejection fails so
    /// the caller stays on DirectComposition instead of creating a throwaway swap chain.
    pub(super) fn setup_hwnd_flip(
        &mut self,
        f2: usize,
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
        // IDXGIFactory2::CreateSwapChainForHwnd is slot 15.
        let hr = vcall!(
            f2,
            15,
            fn(usize, HWND, *const u32, usize, usize, *mut usize) -> i32,
            self.dev,
            self.hwnd,
            desc.as_ptr(),
            0,
            0,
            &mut self.swap
        );
        if hr >= 0 && self.swap != 0 {
            self.composition = false;
            return true;
        }
        // Retry without ALLOW_TEARING only when HWND flip is the fallback for missing dcomp.
        if self.allow_tearing {
            self.allow_tearing = false;
            if allow_no_tearing_fallback {
                desc[11] = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
                let hr = vcall!(
                    f2,
                    15,
                    fn(usize, HWND, *const u32, usize, usize, *mut usize) -> i32,
                    self.dev,
                    self.hwnd,
                    desc.as_ptr(),
                    0,
                    0,
                    &mut self.swap
                );
                if hr >= 0 && self.swap != 0 {
                    self.composition = false;
                    return true;
                }
            }
        }
        self.swap = 0;
        false
    }

    /// Creates a premultiplied DirectComposition flip-discard swap chain (3 buffers) and
    /// binds it to `self.hwnd` via `dcomp.dll` from System32.
    pub(super) fn setup_composition(&mut self, f2: usize, w: u32, h: u32, format: u32) -> bool {
        type CreateDComp = unsafe extern "system" fn(usize, *const Guid, *mut usize) -> i32;
        let Some(create_fn) = system_proc("dcomp.dll", c"DCompositionCreateDevice") else {
            return false;
        };
        let create: CreateDComp = unsafe { std::mem::transmute(create_fn) };
        let dxgi_dev = query(self.dev, &IID_IDXGIDEVICE);
        if dxgi_dev == 0 {
            return false;
        }
        let mut dcomp_dev = 0usize;
        let hr = unsafe { create(dxgi_dev, &IID_IDCOMPOSITIONDEVICE, &mut dcomp_dev) };
        release(dxgi_dev);
        if hr < 0 || dcomp_dev == 0 {
            return false;
        }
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
        let mut swap = 0usize;
        let mut target = 0usize;
        let mut visual = 0usize;
        // IDXGIFactory2::CreateSwapChainForComposition (24),
        // IDCompositionDevice::CreateTargetForHwnd (6, topmost=TRUE) & CreateVisual (7),
        // IDCompositionVisual::SetContent (15), IDCompositionTarget::SetRoot (3).
        // `Commit()` is deferred until immediately after `Present()` draws a valid frame.
        let ok = vcall!(
            f2,
            24,
            fn(usize, *const u32, usize, *mut usize) -> i32,
            self.dev,
            desc.as_ptr(),
            0,
            &mut swap
        ) >= 0
            && swap != 0
            && vcall!(
                dcomp_dev,
                6,
                fn(HWND, i32, *mut usize) -> i32,
                self.hwnd,
                1,
                &mut target
            ) >= 0
            && target != 0
            && vcall!(dcomp_dev, 7, fn(*mut usize) -> i32, &mut visual) >= 0
            && visual != 0
            && vcall!(visual, 15, fn(usize) -> i32, swap) >= 0
            && vcall!(target, 3, fn(usize) -> i32, visual) >= 0;
        if !ok {
            if visual != 0 {
                vcall!(visual, 15, fn(usize) -> i32, 0);
            }
            if target != 0 {
                vcall!(target, 3, fn(usize) -> i32, 0);
            }
            vcall!(dcomp_dev, 3, fn() -> i32);
            for o in [visual, target, swap, dcomp_dev] {
                release(o);
            }
            return false;
        }
        self.swap = swap;
        self.composition = true;
        self.dcomp_dev = dcomp_dev;
        self.dcomp_target = target;
        self.dcomp_visual = visual;
        self.needs_dcomp_commit = true;
        true
    }

    /// IDXGISwapChain3::SetColorSpace1 (38), where the swap chain has it.
    pub(super) fn set_color_space(&self, space: u32) {
        let swap3 = query(self.swap, &IID_IDXGISWAPCHAIN3);
        if swap3 != 0 {
            vcall!(swap3, 38, fn(u32) -> i32, space);
            release(swap3);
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
    pub(super) fn target(&mut self, size_override: Option<(u32, u32)>) -> Option<usize> {
        let (w, h) = resolve_target_size(
            self.composition && self.dcomp_dev != 0,
            client_size(self.hwnd),
            size_override,
        );
        if (w, h) != self.size && w > 0 && h > 0 {
            release(self.rtv);
            self.rtv = 0;
            vcall!(self.ctx, 110, fn() -> ());
            let (format, space) = self.display.swap_format();
            // IDXGISwapChain::ResizeBuffers (13), same count, the display's format, the
            // same flags (`ALLOW_TEARING` must be preserved when created with it).
            let flags = self.swap_flags();
            if vcall!(
                self.swap,
                13,
                fn(u32, u32, u32, u32, u32) -> i32,
                0,
                w,
                h,
                format,
                flags
            ) < 0
            {
                return None;
            }
            self.set_color_space(space);
            if self.dcomp_dev != 0 {
                self.needs_dcomp_commit = true;
            }
            self.size = (w, h);
        }
        if self.rtv == 0 {
            let mut tex = 0usize;
            if vcall!(
                self.swap,
                9,
                fn(u32, *const Guid, *mut usize) -> i32,
                0,
                &IID_ID3D11TEXTURE2D,
                &mut tex
            ) < 0
            {
                return None;
            }
            vcall!(
                self.dev,
                9,
                fn(usize, usize, *mut usize) -> i32,
                tex,
                0,
                &mut self.rtv
            );
            release(tex);
        }
        (self.rtv != 0).then_some(self.rtv)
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
        let mut mapped = [0usize; 2];
        // ID3D11DeviceContext::Map (14), WRITE_DISCARD; Unmap (15).
        if vcall!(
            self.ctx,
            14,
            fn(usize, u32, u32, u32, *mut [usize; 2]) -> i32,
            o.tex[0],
            0,
            4,
            0,
            &mut mapped
        ) < 0
        {
            return;
        }
        let pitch = mapped[1] & 0xffff_ffff;
        let rows = p.slot(slot);
        let n = (p.width as usize).saturating_mul(
            peerparty_protocol::frame_ring::bytes_per_pixel(p.format).unwrap_or(4) as usize,
        );
        let stride = p.stride as usize;
        let height = p.height as usize;
        let valid = mapped[0] != 0
            && n <= stride
            && n <= pitch
            && rows.len() >= height.saturating_mul(stride);
        if valid {
            for y in 0..height {
                let from = &rows[y * stride..y * stride + n];
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        from.as_ptr(),
                        (mapped[0] + y * pitch) as *mut u8,
                        n,
                    )
                };
            }
        }
        vcall!(self.ctx, 15, fn(usize, u32) -> (), o.tex[0], 0);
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
            tex: [0; SLOTS],
            srv: [0; SLOTS],
            content: 0,
            armed_fence: 0,
            last_submitted_fence: 0,
            stall_cooldown: 0,
            last_present_waited: false,
            release: 0,
            released: 0,
            input,
            pixels: false,
            uploaded: None,
            last: None,
        };
        if let Some(p) = &s.pixels {
            // D3D11_TEXTURE2D_DESC: DYNAMIC, SHADER_RESOURCE, CPU_ACCESS_WRITE.
            let desc: [u32; 11] = [p.width, p.height, 1, 1, format, 1, 0, 2, 0x8, 0x10000, 0];
            if vcall!(
                self.dev,
                5,
                fn(*const u32, usize, *mut usize) -> i32,
                desc.as_ptr(),
                0,
                &mut o.tex[0]
            ) < 0
                || vcall!(
                    self.dev,
                    7,
                    fn(usize, usize, *mut usize) -> i32,
                    o.tex[0],
                    0,
                    &mut o.srv[0]
                ) < 0
            {
                return None;
            }
            o.pixels = true;
            return Some(o);
        }
        for i in 0..SLOTS {
            // ID3D11Device1::OpenSharedResource1 is slot 48.
            if vcall!(
                self.dev1,
                48,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                s.textures[i],
                &IID_ID3D11TEXTURE2D,
                &mut o.tex[i]
            ) < 0
            {
                return None;
            }
            // D3D11_SHADER_RESOURCE_VIEW_DESC: TEXTURE2D, mip 0, one level.
            let desc: [u32; 6] = [format, 4, 0, 1, 0, 0];
            if vcall!(
                self.dev,
                7,
                fn(usize, *const u32, *mut usize) -> i32,
                o.tex[i],
                desc.as_ptr(),
                &mut o.srv[i]
            ) < 0
            {
                return None;
            }
        }
        // ID3D11Device5::OpenSharedFence is slot 67.
        for (h, out) in [(s.content, &mut o.content), (s.release, &mut o.release)] {
            if vcall!(
                self.dev5,
                67,
                fn(HANDLE, *const Guid, *mut usize) -> i32,
                h,
                &IID_ID3D11FENCE,
                out
            ) < 0
            {
                return None;
            }
        }
        // Start where the release fence is (another device may have signalled it).
        o.released = vcall!(o.release, 8, fn() -> u64);
        Some(o)
    }
}
