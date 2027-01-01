use std::sync::Arc;

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{
    ID3D11DeviceContextExt, ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D,
    Texture2dDesc,
};
use peerparty_protocol::session::PaneRect;

use super::display::*;
use super::pane::{CursorTex, Pane, ToastTex, fallback_arrow_bgra};
use super::renderer::Renderer;
use super::types::{PaneToast, StageTransform};

/// Bundled layer and cache borrows for [`Renderer::draw_layered`].
pub(super) struct DrawLayeredArgs<'a> {
    pub(super) rtv: &'a ComPtr<ID3D11RenderTargetView>,
    pub(super) panes: &'a mut [Pane],
    pub(super) take: &'a [Option<(usize, u64)>],
    pub(super) underlay: Option<&'a crate::gpu_egui::EguiLayer>,
    pub(super) underlay_cache: &'a crate::gpu_egui::EguiTextureCache,
    pub(super) overlay: Option<&'a crate::gpu_egui::EguiLayer>,
    pub(super) overlay_cache: &'a crate::gpu_egui::EguiTextureCache,
    pub(super) ui_rev: u64,
    pub(super) stage: Option<StageTransform>,
}

impl Renderer {
    #[cfg(test)]
    pub(super) fn draw(
        &mut self,
        rtv: &ComPtr<ID3D11RenderTargetView>,
        panes: &mut [Pane],
        take: &[Option<(usize, u64)>],
    ) -> Vec<(usize, usize)> {
        let empty = crate::gpu_egui::EguiTextureCache::default();
        self.draw_layered(DrawLayeredArgs {
            rtv,
            panes,
            take,
            underlay: None,
            underlay_cache: &empty,
            overlay: None,
            overlay_cache: &empty,
            ui_rev: 0,
            stage: None,
        })
        .to_vec()
    }

    /// Draws Layer 0 (underlay), Layer 1 (game panes), Layer 2 (overlay / Layout Studio),
    /// and Layer 3 (multi-mouse GPU virtual cursors) into `args.rtv`. Returns the panes drawn
    /// with their slots.
    pub(super) fn draw_layered(&mut self, args: DrawLayeredArgs<'_>) -> &[(usize, usize)] {
        let DrawLayeredArgs {
            rtv,
            panes,
            take,
            underlay,
            underlay_cache,
            overlay,
            overlay_cache,
            ui_rev,
            stage,
        } = args;
        let skip_clear = crate::frame_plan::should_skip_clear(
            self.dcomp_dev.is_none(),
            underlay.is_some(),
            stage.is_some(),
            panes.iter().enumerate().filter_map(|(i, p)| {
                (p.shown().is_some()
                    && take.get(i).is_some_and(Option::is_some)
                    && p.draw.dest.width > 0
                    && p.draw.dest.height > 0)
                    .then_some(p.draw.dest)
            }),
            self.size,
        );
        // DirectComposition sits above the window's black GDI background and any fallback
        // DWM thumbnails: clear transparent outside drawn GPU panes during fullscreen play
        // so thumbnails and GDI labels show through, and clear opaque black when `stage` is
        // active so Win32 GDI `paint_labels` can never bleed through `stage_rect`. On opaque
        // HWND flip with no underlay/stage, skip the clear when drawn panes cover the target.
        if !skip_clear {
            let clear = if self.dcomp_dev.is_some() && underlay.is_none() && stage.is_none() {
                [0.0f32, 0.0, 0.0, 0.0]
            } else {
                [0.0f32, 0.0, 0.0, 1.0]
            };
            self.ctx.clear_render_target_view(rtv, &clear);
        }
        self.ctx.om_set_render_target(rtv);
        // Layer 0: GPU `egui` underlay / launcher shell.
        if let (Some(egui), Some(layer)) = (self.egui.as_mut(), underlay) {
            egui.draw_rev(
                crate::gpu_egui::D3d11DrawContext {
                    dev: self.dev.as_raw(),
                    ctx: self.ctx.as_raw(),
                    ns: 0,
                },
                underlay_cache,
                layer,
                ui_rev,
                crate::gpu_egui::D3d11DrawTarget {
                    target_size: self.size,
                    hdr: self.display.hdr,
                    sdr_white: self.display.sdr_white,
                },
                crate::gpu_egui::D3d11PipelineState {
                    blend: self.cursor_blend.as_raw(),
                    raster_scissor: self.raster_scissor.as_raw(),
                    depth: self.depth.as_raw(),
                    sampler: self.sampler.as_raw(),
                    sampler_nearest: self.sampler_nearest.as_raw(),
                },
            );
        }
        // Layer 1: Bind our own blend, depth-stencil, rasterizer, scissor and empty GS/HS/DS on
        // every draw so injected OSD hooks (such as RTSS) that leave D3D11 state dirty
        // after Present cannot cull, scissor, or mask out the panes.
        self.ctx
            .om_set_blend_state(Some(&self.blend), &[0.0; 4], 0xffff_ffff);
        self.ctx.om_set_depth_stencil_state(Some(&self.depth), 0);
        self.ctx.rs_set_state(Some(&self.raster));
        self.ctx.rs_set_scissor_rect(None);
        self.ctx.ia_clear_input_layout();
        self.ctx.ia_set_primitive_topology(5); // TRIANGLESTRIP
        self.ctx.vs_set_shader(&self.vs);
        self.ctx.ps_set_shader(&self.ps);
        self.ctx.gs_clear_shader();
        self.ctx.hs_clear_shader();
        self.ctx.ds_clear_shader();
        self.ctx.ps_set_constant_buffer(0, &self.cb);
        self.ctx.ps_set_sampler(0, Some(&self.sampler));
        self.order_scratch.clear();
        self.order_scratch.extend(0..panes.len());
        crate::frame_plan::sort_pane_order(&mut self.order_scratch, |&i| {
            (panes.get(i).map_or(0, |p| p.draw.z), i)
        });
        self.drawn_scratch.clear();
        let mut overlay_active = false;
        let order_len = self.order_scratch.len();
        for idx in 0..order_len {
            let Some(&i) = self.order_scratch.get(idx) else {
                continue;
            };
            let Some(p) = panes.get_mut(i) else {
                continue;
            };
            if let (Some(o), Some(&Some((slot, ready)))) = (p.shown(), take.get(i)) {
                let d = match stage {
                    Some(st) => st.map_rect(p.draw.dest),
                    None => p.draw.dest,
                };
                if d.width > 0 && d.height > 0 {
                    if overlay_active {
                        self.restore_layer1_state();
                        overlay_active = false;
                    }
                    if ready > 0
                        && !o.pixels
                        && let Some(content) = o.content.as_ref()
                    {
                        // ID3D11DeviceContext4::Wait (148): the GPU waits for the copy's frame.
                        self.ctx4.wait(content, ready);
                    }
                    let vp: [f32; 6] = [
                        d.x as f32,
                        d.y as f32,
                        d.width as f32,
                        d.height as f32,
                        0.0,
                        1.0,
                    ];
                    self.ctx.rs_set_viewport(&vp);
                    let params = self.display.params(
                        o.input,
                        p.draw.uv,
                        o.surface.size,
                        d,
                        p.draw.sharpen,
                        p.draw.rotation,
                    );
                    if self.params != Some(params) {
                        // SAFETY: `params` is a 48-byte `#[repr(C)] PaneParams` matching `self.cb`.
                        unsafe {
                            self.ctx.update_subresource(
                                &self.cb,
                                0,
                                (&raw const params).cast(),
                                0,
                                0,
                            );
                        }
                        self.params = Some(params);
                    }
                    let srv_idx = if o.pixels { 0 } else { slot };
                    self.ctx
                        .ps_set_shader_resource(0, o.srv.get(srv_idx).and_then(Option::as_ref));
                    self.ctx.draw(4, 0);
                    self.drawn_scratch.push((i, slot));
                }
            }
            if p.draw.hud.is_some() && stage.is_none() {
                self.draw_pane_overlay_bitmap(p, stage, false, &mut overlay_active);
            }
            if p.draw.toast.is_some() {
                self.draw_pane_overlay_bitmap(p, stage, true, &mut overlay_active);
            }
        }
        if overlay_active {
            self.restore_layer1_state();
        }
        // Layer 2: GPU `egui` overlay / Layout Studio / Input Stage (native HDR-aware).
        if let (Some(egui), Some(layer)) = (self.egui.as_mut(), overlay) {
            egui.draw_rev(
                crate::gpu_egui::D3d11DrawContext {
                    dev: self.dev.as_raw(),
                    ctx: self.ctx.as_raw(),
                    ns: 1,
                },
                overlay_cache,
                layer,
                ui_rev,
                crate::gpu_egui::D3d11DrawTarget {
                    target_size: self.size,
                    hdr: self.display.hdr,
                    sdr_white: self.display.sdr_white,
                },
                crate::gpu_egui::D3d11PipelineState {
                    blend: self.cursor_blend.as_raw(),
                    raster_scissor: self.raster_scissor.as_raw(),
                    depth: self.depth.as_raw(),
                    sampler: self.sampler.as_raw(),
                    sampler_nearest: self.sampler_nearest.as_raw(),
                },
            );
            // Restore quad VS/topology/layout before cursor pass.
            self.ctx.ia_clear_input_layout();
            self.ctx.ia_set_primitive_topology(5);
            self.ctx.vs_set_shader(&self.vs);
            self.ctx.ps_set_constant_buffer(0, &self.cb);
        }
        // Layer 3: Multi-mouse GPU virtual cursor quads (paused while the zoom-out shell owns input).
        if stage.is_none() {
            self.draw_cursors(panes);
        }
        self.ctx.ps_set_shader_resource(0, None);
        &self.drawn_scratch
    }

    fn sync_pane_bitmap_tex<'a>(
        &self,
        src: Option<&Arc<PaneToast>>,
        cache: &'a mut Option<ToastTex>,
    ) -> Option<&'a ComPtr<ID3D11ShaderResourceView>> {
        let Some(bitmap) = src else {
            *cache = None;
            return None;
        };
        let reuse = if let Some(cur) = cache.as_mut() {
            if Arc::ptr_eq(&cur.src, bitmap) {
                true
            } else if cur.width == bitmap.width
                && cur.height == bitmap.height
                && self.update_dynamic_bgra_tex(&cur.tex, bitmap.width, bitmap.height, &bitmap.bgra)
            {
                cur.src = Arc::clone(bitmap);
                true
            } else {
                false
            }
        } else {
            false
        };
        if !reuse {
            let (tex, srv) =
                self.create_dynamic_bgra_tex(bitmap.width, bitmap.height, &bitmap.bgra)?;
            *cache = Some(ToastTex {
                srv,
                tex,
                width: bitmap.width,
                height: bitmap.height,
                src: Arc::clone(bitmap),
            });
        }
        cache.as_ref().map(|cur| &cur.srv)
    }

    /// Ensures `pane.toast_tex` matches `pane.draw.toast` and returns its SRV, reusing the
    /// underlying dynamic D3D11 texture via `WRITE_DISCARD` whenever dimensions match.
    pub(super) fn sync_toast_tex<'a>(
        &self,
        pane: &'a mut Pane,
    ) -> Option<&'a ComPtr<ID3D11ShaderResourceView>> {
        self.sync_pane_bitmap_tex(pane.draw.toast.as_ref(), &mut pane.toast_tex)
    }

    /// Ensures `pane.hud_tex` matches `pane.draw.hud` and returns its SRV, reusing the
    /// underlying dynamic D3D11 texture via `WRITE_DISCARD` whenever dimensions match.
    pub(super) fn sync_hud_tex<'a>(
        &self,
        pane: &'a mut Pane,
    ) -> Option<&'a ComPtr<ID3D11ShaderResourceView>> {
        self.sync_pane_bitmap_tex(pane.draw.hud.as_ref(), &mut pane.hud_tex)
    }

    fn restore_layer1_state(&mut self) {
        self.ctx
            .om_set_blend_state(Some(&self.blend), &[0.0; 4], 0xffff_ffff);
        self.ctx.ps_set_shader(&self.ps);
        self.ctx.rs_set_state(Some(&self.raster));
        self.ctx.rs_set_scissor_rect(None);
    }

    fn draw_pane_overlay_bitmap(
        &mut self,
        pane: &mut Pane,
        stage: Option<StageTransform>,
        is_toast: bool,
        overlay_active: &mut bool,
    ) {
        let (pr, tx, ty, tw, th) = {
            let bmp = if is_toast {
                pane.draw.toast.as_ref()
            } else {
                pane.draw.hud.as_ref()
            };
            let Some(t) = bmp else {
                return;
            };
            (pane.draw.pane, t.x, t.y, t.width, t.height)
        };
        let srv = if is_toast {
            self.sync_toast_tex(pane)
        } else {
            self.sync_hud_tex(pane)
        };
        let Some(srv) = srv else {
            return;
        };
        self.draw_pane_bitmap(pr, (tx, ty, tw, th), srv, stage, overlay_active);
    }

    fn draw_pane_bitmap(
        &mut self,
        pr: PaneRect,
        (tx, ty, tw, th): (i32, i32, u32, u32),
        srv: &ComPtr<ID3D11ShaderResourceView>,
        stage: Option<StageTransform>,
        overlay_active: &mut bool,
    ) {
        if pr.width == 0 || pr.height == 0 {
            return;
        }
        let pane_clip = match stage {
            Some(st) => st.map_rect(pr),
            None => pr,
        };
        if pane_clip.width == 0 || pane_clip.height == 0 {
            return;
        }
        let raw = PaneRect {
            x: pr.x.saturating_add(tx),
            y: pr.y.saturating_add(ty),
            width: tw,
            height: th,
        };
        let td = match stage {
            Some(st) => st.map_rect(raw),
            None => raw,
        };
        if td.width == 0 || td.height == 0 {
            return;
        }
        let toast_params = PaneParams {
            input: 1,
            output: u32::from(self.display.hdr),
            sdr_white: self.display.sdr_white,
            hdr_white: HDR_WHITE_NITS,
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            src_inv: [0.0, 0.0],
            sharpen: 0.0,
            rotation: 0,
        };
        if !*overlay_active {
            self.ctx
                .om_set_blend_state(Some(&self.cursor_blend), &[0.0; 4], 0xffff_ffff);
            self.ctx.ps_set_shader(&self.cursor_ps);
            self.ctx.rs_set_state(Some(&self.raster_scissor));
            *overlay_active = true;
        }
        let scissor = crate::geometry::pane_scissor_rect(pane_clip);
        self.ctx.rs_set_scissor_rect(Some(&scissor));
        if self.params != Some(toast_params) {
            // SAFETY: `toast_params` is a 48-byte `#[repr(C)] PaneParams` matching `self.cb`.
            unsafe {
                self.ctx
                    .update_subresource(&self.cb, 0, (&raw const toast_params).cast(), 0, 0);
            }
            self.params = Some(toast_params);
        }
        let vp: [f32; 6] = [
            td.x as f32,
            td.y as f32,
            td.width as f32,
            td.height as f32,
            0.0,
            1.0,
        ];
        self.ctx.rs_set_viewport(&vp);
        self.ctx.ps_set_shader_resource(0, Some(srv));
        self.ctx.draw(4, 0);
    }

    /// Creates a `D3D11_USAGE_DYNAMIC` BGRA8 texture + SRV seeded with `bgra` so HUD and
    /// toast updates of the same dimensions upload via `Map(WRITE_DISCARD)` without
    /// recreating D3D11 textures or SRVs.
    pub(super) fn create_dynamic_bgra_tex(
        &self,
        w: u32,
        h: u32,
        bgra: &[u8],
    ) -> Option<(ComPtr<ID3D11Texture2D>, ComPtr<ID3D11ShaderResourceView>)> {
        let pitch = w.checked_mul(4)?;
        let need = (pitch as usize).checked_mul(h as usize)?;
        if w == 0 || h == 0 || bgra.len() < need {
            return None;
        }
        // D3D11_TEXTURE2D_DESC: BGRA8_UNORM (87), DYNAMIC (2), SHADER_RESOURCE (0x8), CPU_ACCESS_WRITE (0x10000).
        let desc = Texture2dDesc {
            width: w,
            height: h,
            mip_levels: 1,
            array_size: 1,
            format: 87,
            sample_count: 1,
            sample_quality: 0,
            usage: 2,
            bind_flags: 0x8,
            cpu_access: 0x10000,
            misc: 0,
        };
        let tex = self
            .dev
            .create_texture_2d(&desc, Some((bgra, pitch)))
            .ok()?;
        let srv = self.dev.create_shader_resource_view(&tex).ok()?;
        Some((tex, srv))
    }

    /// Uploads a new `w x h` BGRA8 bitmap into an existing `D3D11_USAGE_DYNAMIC` texture
    /// using `D3D11_MAP_WRITE_DISCARD` (zero resource creation/destruction).
    pub(super) fn update_dynamic_bgra_tex(
        &self,
        tex: &ComPtr<ID3D11Texture2D>,
        w: u32,
        h: u32,
        bgra: &[u8],
    ) -> bool {
        let Some(row_bytes) = (w as usize).checked_mul(4) else {
            return false;
        };
        let Some(need) = row_bytes.checked_mul(h as usize) else {
            return false;
        };
        if w == 0 || h == 0 || bgra.len() < need {
            return false;
        }
        // ID3D11DeviceContext::Map (14), D3D11_MAP_WRITE_DISCARD (4); Unmap (15).
        let Ok(mapped) = self.ctx.map(tex, 0, 4, 0) else {
            return false;
        };
        let pitch = mapped.row_pitch as usize;
        let h_usize = h as usize;
        let valid = !mapped.data.is_null() && row_bytes <= pitch;
        if valid {
            if pitch == row_bytes {
                // SAFETY: `valid` ensures `mapped.data` is non-null, `bgra.len() >= need`, and
                // `pitch == row_bytes` so the mapped region covers `need` contiguous bytes.
                unsafe { std::ptr::copy_nonoverlapping(bgra.as_ptr(), mapped.data, need) };
            } else {
                for y in 0..h_usize {
                    // SAFETY: `valid` ensures `row_bytes <= pitch` and `bgra.len() >= h * row_bytes`,
                    // so row `y` is in bounds and non-overlapping in both source and mapped texture.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            bgra.as_ptr().add(y * row_bytes),
                            mapped.data.add(y * pitch),
                            row_bytes,
                        );
                    }
                }
            }
        }
        self.ctx.unmap(tex, 0);
        valid
    }

    /// Uploads a BGRA8 cursor image (`w x h`) into an immutable D3D11 texture + SRV.
    pub(super) fn upload_cursor_tex(
        &self,
        w: u32,
        h: u32,
        bgra: &[u8],
    ) -> Option<(ComPtr<ID3D11Texture2D>, ComPtr<ID3D11ShaderResourceView>)> {
        let pitch = w.checked_mul(4)?;
        let need = (pitch as usize).checked_mul(h as usize)?;
        if w == 0 || h == 0 || bgra.len() < need {
            return None;
        }
        // D3D11_TEXTURE2D_DESC: BGRA8_UNORM (87), IMMUTABLE (1), SHADER_RESOURCE (0x8).
        let desc = Texture2dDesc {
            width: w,
            height: h,
            mip_levels: 1,
            array_size: 1,
            format: 87,
            sample_count: 1,
            sample_quality: 0,
            usage: 1,
            bind_flags: 0x8,
            cpu_access: 0,
            misc: 0,
        };
        let tex = self
            .dev
            .create_texture_2d(&desc, Some((bgra, pitch)))
            .ok()?;
        let srv = self.dev.create_shader_resource_view(&tex).ok()?;
        Some((tex, srv))
    }

    /// Ensures `pane.cursor_tex` matches the latest `CursorBitmapSlot` (or a crisp
    /// player-accented fallback arrow when the game hasn't published a bitmap).
    pub(super) fn sync_cursor_tex<'a>(
        &mut self,
        pane: &'a mut Pane,
    ) -> Option<(&'a ComPtr<ID3D11ShaderResourceView>, u32, u32, i32, i32)> {
        let bmp = pane.draw.input.as_ref().and_then(|m| m.cursor_bitmap());
        let mut updated = false;
        if let Some(slot) = bmp {
            let sgen = slot.current_shape_gen();
            if sgen != 0 {
                let already_current = pane
                    .cursor_tex
                    .as_ref()
                    .is_some_and(|c| !c.is_fallback && c.shape_gen == sgen);
                if already_current {
                    updated = true;
                } else {
                    self.cursor_scratch.clear();
                    if let Some(meta) = slot.read_into(&mut self.cursor_scratch)
                        && meta.width > 0
                        && meta.height > 0
                        && let Some((tex, srv)) =
                            self.upload_cursor_tex(meta.width, meta.height, &self.cursor_scratch)
                    {
                        pane.cursor_tex = Some(CursorTex {
                            srv,
                            _tex: tex,
                            shape_gen: meta.shape_gen,
                            width: meta.width,
                            height: meta.height,
                            hot_x: meta.hotspot_x,
                            hot_y: meta.hotspot_y,
                            is_fallback: false,
                            accent: pane.draw.accent,
                        });
                        updated = true;
                    }
                }
            }
        }
        if !updated {
            let fallback_current = pane
                .cursor_tex
                .as_ref()
                .is_some_and(|c| c.is_fallback && c.accent == pane.draw.accent);
            if !fallback_current {
                let pixels = fallback_arrow_bgra(pane.draw.accent);
                let (tex, srv) = self.upload_cursor_tex(24, 24, &pixels)?;
                pane.cursor_tex = Some(CursorTex {
                    srv,
                    _tex: tex,
                    shape_gen: 0,
                    width: 24,
                    height: 24,
                    hot_x: 1,
                    hot_y: 1,
                    is_fallback: true,
                    accent: pane.draw.accent,
                });
            }
        }
        pane.cursor_tex
            .as_ref()
            .map(|cur| (&cur.srv, cur.width, cur.height, cur.hot_x, cur.hot_y))
    }

    /// Multi-mouse GPU virtual cursor quad pass (sub-ms, drawn right before `Present`).
    pub(super) fn draw_cursors(&mut self, panes: &mut [Pane]) {
        let mut any_cursor = false;
        for &i in &self.order_scratch {
            let Some(p) = panes.get(i) else {
                continue;
            };
            if p.draw.dest.width == 0 || p.draw.dest.height == 0 {
                continue;
            }
            if p.draw
                .input
                .as_ref()
                .and_then(|m| m.fast_mouse())
                .is_some_and(|fm| fm.is_virtual_cursor())
            {
                any_cursor = true;
                break;
            }
        }
        if !any_cursor {
            return;
        }
        self.ctx
            .om_set_blend_state(Some(&self.cursor_blend), &[0.0; 4], 0xffff_ffff);
        self.ctx.ps_set_shader(&self.cursor_ps);
        // Ensure `cbuffer Pane` carries current display `output` and `sdr_white` for HDR cursors.
        let cursor_params = PaneParams {
            input: 0,
            output: u32::from(self.display.hdr),
            sdr_white: self.display.sdr_white,
            hdr_white: HDR_WHITE_NITS,
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            src_inv: [0.0, 0.0],
            sharpen: 0.0,
            rotation: 0,
        };
        if self.params != Some(cursor_params) {
            // SAFETY: `cursor_params` is a 48-byte `#[repr(C)] PaneParams` matching `self.cb`.
            unsafe {
                self.ctx
                    .update_subresource(&self.cb, 0, (&raw const cursor_params).cast(), 0, 0);
            }
            self.params = Some(cursor_params);
        }
        self.ctx.rs_set_state(Some(&self.raster_scissor));
        for idx in 0..self.order_scratch.len() {
            let Some(&i) = self.order_scratch.get(idx) else {
                continue;
            };
            let Some(p) = panes.get_mut(i) else {
                continue;
            };
            let d = p.draw.dest;
            if d.width == 0 || d.height == 0 {
                continue;
            }
            let Some(mapping) = p.draw.input.as_ref() else {
                continue;
            };
            let Some(fm) = mapping.fast_mouse() else {
                continue;
            };
            if !fm.is_virtual_cursor() {
                continue;
            }
            p.last_cursor_gen = fm.generation();
            // Respect game-requested cursor hiding / FPS mouselook recentering.
            if let Some((fb, _)) = mapping.cursor_channel().and_then(|ch| ch.read_feedback())
                && (fb.hidden_show() || fb.hidden_shape() || fb.recentering())
            {
                continue;
            }
            let (gx, gy) = fm.cursor_xy();
            let src_size = p
                .shown()
                .map(|o| o.surface.size)
                .filter(|&(w, h)| w > 0 && h > 0)
                .unwrap_or((d.width, d.height));
            let (sx, sy) = project_cursor_pos(gx, gy, src_size, d, p.draw.uv, p.draw.rotation);
            let Some((srv, cw, ch, hx, hy)) = self.sync_cursor_tex(p) else {
                continue;
            };
            let scissor = crate::geometry::pane_scissor_rect(d);
            self.ctx.rs_set_scissor_rect(Some(&scissor));
            let vp: [f32; 6] = [
                sx - hx as f32,
                sy - hy as f32,
                cw as f32,
                ch as f32,
                0.0,
                1.0,
            ];
            self.ctx.rs_set_viewport(&vp);
            self.ctx.ps_set_shader_resource(0, Some(srv));
            self.ctx.draw(4, 0);
        }
        self.ctx.rs_set_state(Some(&self.raster));
        self.ctx.rs_set_scissor_rect(None);
    }
}

pub(super) use crate::geometry::project_cursor_pos;
