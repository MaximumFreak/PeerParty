use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{
    ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D, Texture2dDesc,
};

use super::com::{ID3D11DeviceContext4Ext, ID3D11DeviceContextExt};
use super::display::*;
use super::render_loop::Pane;
use super::renderer::Renderer;
use super::*;

impl Renderer {
    #[cfg(test)]
    pub(super) fn draw(
        &mut self,
        rtv: &ComPtr<ID3D11RenderTargetView>,
        panes: &mut [Pane],
        take: &[Option<(usize, u64)>],
    ) -> Vec<(usize, usize)> {
        let empty = crate::gpu_egui::EguiTextureCache::default();
        self.draw_layered(rtv, panes, take, None, &empty, None, &empty, 0, None)
            .to_vec()
    }

    /// Draws Layer 0 (underlay), Layer 1 (game panes), Layer 2 (overlay / Layout Studio),
    /// and Layer 3 (multi-mouse GPU virtual cursors) into `rtv`. Returns the panes drawn
    /// with their slots.
    pub(super) fn draw_layered(
        &mut self,
        rtv: &ComPtr<ID3D11RenderTargetView>,
        panes: &mut [Pane],
        take: &[Option<(usize, u64)>],
        underlay: Option<&crate::gpu_egui::EguiLayer>,
        underlay_cache: &crate::gpu_egui::EguiTextureCache,
        overlay: Option<&crate::gpu_egui::EguiLayer>,
        overlay_cache: &crate::gpu_egui::EguiTextureCache,
        ui_rev: u64,
        stage: Option<StageTransform>,
    ) -> &[(usize, usize)] {
        let skip_clear = crate::geometry::should_skip_d3d11_clear(
            self.dcomp_dev.is_some(),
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
                self.dev.as_raw(),
                self.ctx.as_raw(),
                0,
                underlay_cache,
                layer,
                ui_rev,
                self.size,
                self.display.hdr,
                self.display.sdr_white,
                self.cursor_blend.as_raw(),
                self.raster_scissor.as_raw(),
                self.depth.as_raw(),
                self.sampler.as_raw(),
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
        self.order_scratch.sort_by_key(|&i| (panes[i].draw.z, i));
        self.drawn_scratch.clear();
        let order_len = self.order_scratch.len();
        for idx in 0..order_len {
            let i = self.order_scratch[idx];
            if let (Some(o), Some(&Some((slot, ready)))) = (panes[i].shown(), take.get(i)) {
                let p = &panes[i];
                let d = match stage {
                    Some(st) => st.map_rect(p.draw.dest),
                    None => p.draw.dest,
                };
                if d.width > 0 && d.height > 0 {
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
                    self.ctx
                        .ps_set_shader_resource(0, o.srv[if o.pixels { 0 } else { slot }].as_ref());
                    self.ctx.draw(4, 0);
                    self.drawn_scratch.push((i, slot));
                }
            }
            if panes[i].draw.hud.is_some() && stage.is_none() {
                self.draw_pane_hud(&mut panes[i], stage);
            }
            if panes[i].draw.toast.is_some() {
                self.draw_pane_toast(&mut panes[i], stage);
            }
        }
        // Layer 2: GPU `egui` overlay / Layout Studio / Input Stage (native HDR-aware).
        if let (Some(egui), Some(layer)) = (self.egui.as_mut(), overlay) {
            egui.draw_rev(
                self.dev.as_raw(),
                self.ctx.as_raw(),
                1,
                overlay_cache,
                layer,
                ui_rev,
                self.size,
                self.display.hdr,
                self.display.sdr_white,
                self.cursor_blend.as_raw(),
                self.raster_scissor.as_raw(),
                self.depth.as_raw(),
                self.sampler.as_raw(),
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

    /// Ensures `pane.toast_tex` matches `pane.draw.toast` and returns its SRV, reusing the
    /// underlying dynamic D3D11 texture via `WRITE_DISCARD` whenever dimensions match.
    pub(super) fn sync_toast_tex(
        &self,
        pane: &mut Pane,
    ) -> Option<ComPtr<ID3D11ShaderResourceView>> {
        let Some(toast) = pane.draw.toast.as_ref() else {
            pane.toast_tex = None;
            return None;
        };
        if let Some(cur) = pane.toast_tex.as_mut() {
            if Arc::ptr_eq(&cur.src, toast) {
                return Some(cur.srv.clone());
            }
            if cur.width == toast.width
                && cur.height == toast.height
                && self.update_dynamic_bgra_tex(&cur.tex, toast.width, toast.height, &toast.bgra)
            {
                cur.src = Arc::clone(toast);
                return Some(cur.srv.clone());
            }
        }
        let (tex, srv) = self.create_dynamic_bgra_tex(toast.width, toast.height, &toast.bgra)?;
        let out = srv.clone();
        pane.toast_tex = Some(ToastTex {
            srv,
            tex,
            width: toast.width,
            height: toast.height,
            src: Arc::clone(toast),
        });
        Some(out)
    }

    /// Ensures `pane.hud_tex` matches `pane.draw.hud` and returns its SRV, reusing the
    /// underlying dynamic D3D11 texture via `WRITE_DISCARD` whenever dimensions match.
    pub(super) fn sync_hud_tex(&self, pane: &mut Pane) -> Option<ComPtr<ID3D11ShaderResourceView>> {
        let Some(hud) = pane.draw.hud.as_ref() else {
            pane.hud_tex = None;
            return None;
        };
        if let Some(cur) = pane.hud_tex.as_mut() {
            if Arc::ptr_eq(&cur.src, hud) {
                return Some(cur.srv.clone());
            }
            if cur.width == hud.width
                && cur.height == hud.height
                && self.update_dynamic_bgra_tex(&cur.tex, hud.width, hud.height, &hud.bgra)
            {
                cur.src = Arc::clone(hud);
                return Some(cur.srv.clone());
            }
        }
        let (tex, srv) = self.create_dynamic_bgra_tex(hud.width, hud.height, &hud.bgra)?;
        let out = srv.clone();
        pane.hud_tex = Some(ToastTex {
            srv,
            tex,
            width: hud.width,
            height: hud.height,
            src: Arc::clone(hud),
        });
        Some(out)
    }

    /// Draws a pane's top-left performance HUD bitmap inside its pane rect in Layer 1.
    pub(super) fn draw_pane_hud(&mut self, pane: &mut Pane, stage: Option<StageTransform>) {
        let Some((tx, ty, tw, th)) = pane
            .draw
            .hud
            .as_ref()
            .map(|t| (t.x, t.y, t.width, t.height))
        else {
            return;
        };
        let Some(srv) = self.sync_hud_tex(pane) else {
            return;
        };
        self.draw_pane_bitmap(pane.draw.pane, (tx, ty, tw, th), &srv, stage);
    }

    /// Draws a pane's corner toast inside its pane rect in Layer 1 (zoomed with `stage`
    /// and clipped to the pane so it never overlaps Shell UI or neighbouring panes).
    pub(super) fn draw_pane_toast(&mut self, pane: &mut Pane, stage: Option<StageTransform>) {
        let Some((tx, ty, tw, th)) = pane
            .draw
            .toast
            .as_ref()
            .map(|t| (t.x, t.y, t.width, t.height))
        else {
            return;
        };
        let Some(srv) = self.sync_toast_tex(pane) else {
            return;
        };
        self.draw_pane_bitmap(pane.draw.pane, (tx, ty, tw, th), &srv, stage);
    }

    fn draw_pane_bitmap(
        &mut self,
        pr: PaneRect,
        (tx, ty, tw, th): (i32, i32, u32, u32),
        srv: &ComPtr<ID3D11ShaderResourceView>,
        stage: Option<StageTransform>,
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
        self.ctx
            .om_set_blend_state(Some(&self.cursor_blend), &[0.0; 4], 0xffff_ffff);
        self.ctx.ps_set_shader(&self.cursor_ps);
        self.ctx.rs_set_state(Some(&self.raster_scissor));
        let scissor = [
            pane_clip.x.max(0),
            pane_clip.y.max(0),
            pane_clip
                .x
                .saturating_add(i32::try_from(pane_clip.width).unwrap_or(i32::MAX))
                .max(0),
            pane_clip
                .y
                .saturating_add(i32::try_from(pane_clip.height).unwrap_or(i32::MAX))
                .max(0),
        ];
        self.ctx.rs_set_scissor_rect(Some(&scissor));
        unsafe {
            self.ctx
                .update_subresource(&self.cb, 0, (&raw const toast_params).cast(), 0, 0);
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
        // Restore Layer 1 game-pane state for any subsequent panes in `order`.
        self.ctx
            .om_set_blend_state(Some(&self.blend), &[0.0; 4], 0xffff_ffff);
        self.ctx.ps_set_shader(&self.ps);
        self.ctx.rs_set_state(Some(&self.raster));
        self.ctx.rs_set_scissor_rect(None);
        self.params = None;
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
                unsafe { std::ptr::copy_nonoverlapping(bgra.as_ptr(), mapped.data, need) };
            } else {
                for y in 0..h_usize {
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
    pub(super) fn sync_cursor_tex(
        &self,
        pane: &mut Pane,
    ) -> Option<(ComPtr<ID3D11ShaderResourceView>, u32, u32, i32, i32)> {
        let bmp = pane.draw.input.as_ref().and_then(|m| m.cursor_bitmap());
        if let Some(slot) = bmp {
            let sgen = slot.current_shape_gen();
            if sgen != 0 {
                if let Some(cur) = pane
                    .cursor_tex
                    .as_ref()
                    .filter(|c| !c.is_fallback && c.shape_gen == sgen)
                {
                    return Some((cur.srv.clone(), cur.width, cur.height, cur.hot_x, cur.hot_y));
                }
                let mut pixels = Vec::new();
                if let Some(meta) = slot.read_into(&mut pixels)
                    && meta.width > 0
                    && meta.height > 0
                    && let Some((tex, srv)) =
                        self.upload_cursor_tex(meta.width, meta.height, &pixels)
                {
                    let cur = pane.cursor_tex.insert(CursorTex {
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
                    return Some((cur.srv.clone(), cur.width, cur.height, cur.hot_x, cur.hot_y));
                }
            }
        }
        if let Some(cur) = pane
            .cursor_tex
            .as_ref()
            .filter(|c| c.is_fallback && c.accent == pane.draw.accent)
        {
            return Some((cur.srv.clone(), cur.width, cur.height, cur.hot_x, cur.hot_y));
        }
        let pixels = fallback_arrow_bgra(pane.draw.accent);
        let (tex, srv) = self.upload_cursor_tex(24, 24, &pixels)?;
        let cur = pane.cursor_tex.insert(CursorTex {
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
        Some((cur.srv.clone(), cur.width, cur.height, cur.hot_x, cur.hot_y))
    }

    /// Multi-mouse GPU virtual cursor quad pass (sub-ms, drawn right before `Present`).
    pub(super) fn draw_cursors(&mut self, panes: &mut [Pane]) {
        let mut any_cursor = false;
        for &i in &self.order_scratch {
            let p = &panes[i];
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
            unsafe {
                self.ctx
                    .update_subresource(&self.cb, 0, (&raw const cursor_params).cast(), 0, 0);
            }
            self.params = Some(cursor_params);
        }
        self.ctx.rs_set_state(Some(&self.raster_scissor));
        for &i in &self.order_scratch {
            let p = &mut panes[i];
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
            let scissor: [i32; 4] = [
                d.x.max(0),
                d.y.max(0),
                d.x.saturating_add(i32::try_from(d.width).unwrap_or(i32::MAX))
                    .max(0),
                d.y.saturating_add(i32::try_from(d.height).unwrap_or(i32::MAX))
                    .max(0),
            ];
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
            self.ctx.ps_set_shader_resource(0, Some(&srv));
            self.ctx.draw(4, 0);
        }
        self.ctx.rs_set_state(Some(&self.raster));
        self.ctx.rs_set_scissor_rect(None);
    }
}

/// Projects a game-space virtual cursor `(gx, gy)` inside `src_size` into compositor
/// target pixels inside `dest`, applying the inverse of `uv` cropping and clockwise 90°
/// pane `rotation` (`0` = 0°, `1` = 90° CW, `2` = 180°, `3` = 270° CW).
pub(super) fn project_cursor_pos(
    gx: i32,
    gy: i32,
    src_size: (u32, u32),
    dest: PaneRect,
    uv: [f32; 4],
    rotation: u8,
) -> (f32, f32) {
    let (src_w, src_h) = (src_size.0.max(1) as f32, src_size.1.max(1) as f32);
    let u = (gx as f32 / src_w).clamp(0.0, 1.0);
    let v = (gy as f32 / src_h).clamp(0.0, 1.0);
    let du = (uv[2] - uv[0]).max(1e-5);
    let dv = (uv[3] - uv[1]).max(1e-5);
    let ru = ((u - uv[0]) / du).clamp(0.0, 1.0);
    let rv = ((v - uv[1]) / dv).clamp(0.0, 1.0);
    let (px, py) = match rotation & 3 {
        1 => (1.0 - rv, ru),
        2 => (1.0 - ru, 1.0 - rv),
        3 => (rv, 1.0 - ru),
        _ => (ru, rv),
    };
    (
        dest.x as f32 + px * dest.width as f32,
        dest.y as f32 + py * dest.height as f32,
    )
}

pub(super) struct CursorTex {
    // Declared before `_tex` so the SRV releases before the texture it views.
    pub(super) srv: ComPtr<ID3D11ShaderResourceView>,
    pub(super) _tex: ComPtr<ID3D11Texture2D>,
    pub(super) shape_gen: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) hot_x: i32,
    pub(super) hot_y: i32,
    pub(super) is_fallback: bool,
    pub(super) accent: [u8; 4],
}

/// Crisp 24x24 BGRA8 pointer arrow with white fill and player-accent colored outline
/// (`accent` is `[r, g, b, a]`), hotspot at `(1, 1)`.
pub(super) fn fallback_arrow_bgra(accent: [u8; 4]) -> Vec<u8> {
    const W: usize = 24;
    const H: usize = 24;
    const MASK: [&str; H] = [
        "XX......................",
        "XWX.....................",
        "XWWX....................",
        "XWWWX...................",
        "XWWWWX..................",
        "XWWWWWX.................",
        "XWWWWWWX................",
        "XWWWWWWWX...............",
        "XWWWWWWWWX..............",
        "XWWWWWWWWWX.............",
        "XWWWWWWWWWWX............",
        "XWWWWWWWWWWWX...........",
        "XWWWWWWWWWWWWX..........",
        "XWWWWWWWWWWWWWX.........",
        "XWWWWWWXXXXXXXX.........",
        "XWWWWWWX................",
        "XWWXWWWX................",
        "XWX.XWWWX...............",
        "XX..XWWWX...............",
        ".....XWWWX..............",
        ".....XWWWX..............",
        "......XWWX..............",
        "......XXX...............",
        "........................",
    ];
    let mut out = vec![0u8; W * H * 4];
    for (y, row) in MASK.iter().enumerate() {
        for (x, ch) in row.bytes().enumerate() {
            let i = (y * W + x) * 4;
            match ch {
                b'W' => {
                    out[i] = 255;
                    out[i + 1] = 255;
                    out[i + 2] = 255;
                    out[i + 3] = 255;
                }
                b'X' => {
                    out[i] = accent[2];
                    out[i + 1] = accent[1];
                    out[i + 2] = accent[0];
                    out[i + 3] = 255;
                }
                _ => {}
            }
        }
    }
    out
}

/// Cached dynamic GPU texture for a pane's corner toast or performance HUD bitmap.
pub(super) struct ToastTex {
    // Declared before `tex` so the SRV releases before the texture it views.
    pub(super) srv: ComPtr<ID3D11ShaderResourceView>,
    pub(super) tex: ComPtr<ID3D11Texture2D>,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) src: Arc<PaneToast>,
}
