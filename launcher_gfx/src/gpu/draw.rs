use super::display::*;
use super::render_loop::Pane;
use super::renderer::Renderer;
use super::*;

impl Renderer {
    #[cfg(test)]
    pub(super) fn draw(
        &mut self,
        rtv: usize,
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
        rtv: usize,
        panes: &mut [Pane],
        take: &[Option<(usize, u64)>],
        underlay: Option<&crate::gpu_egui::EguiLayer>,
        underlay_cache: &crate::gpu_egui::EguiTextureCache,
        overlay: Option<&crate::gpu_egui::EguiLayer>,
        overlay_cache: &crate::gpu_egui::EguiTextureCache,
        ui_rev: u64,
        stage: Option<StageTransform>,
    ) -> &[(usize, usize)] {
        let ctx = self.ctx;
        let skip_clear = crate::geometry::should_skip_d3d11_clear(
            self.dcomp_dev != 0,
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
            let clear = if self.dcomp_dev != 0 && underlay.is_none() && stage.is_none() {
                [0.0f32, 0.0, 0.0, 0.0]
            } else {
                [0.0f32, 0.0, 0.0, 1.0]
            };
            vcall!(ctx, 50, fn(usize, *const f32) -> (), rtv, clear.as_ptr());
        }
        vcall!(ctx, 33, fn(u32, *const usize, usize) -> (), 1, &rtv, 0);
        // Layer 0: GPU `egui` underlay / launcher shell.
        if let (Some(egui), Some(layer)) = (self.egui.as_mut(), underlay) {
            egui.draw_rev(
                self.dev,
                ctx,
                0,
                underlay_cache,
                layer,
                ui_rev,
                self.size,
                self.display.hdr,
                self.display.sdr_white,
                self.cursor_blend,
                self.raster_scissor,
                self.depth,
                self.sampler,
            );
        }
        // Layer 1: Bind our own blend, depth-stencil, rasterizer, scissor and empty GS/HS/DS on
        // every draw so injected OSD hooks (such as RTSS) that leave D3D11 state dirty
        // after Present cannot cull, scissor, or mask out the panes.
        vcall!(
            ctx,
            35,
            fn(usize, *const f32, u32) -> (),
            self.blend,
            [0f32; 4].as_ptr(),
            0xffff_ffff
        );
        vcall!(ctx, 36, fn(usize, u32) -> (), self.depth, 0);
        vcall!(ctx, 43, fn(usize) -> (), self.raster);
        vcall!(ctx, 45, fn(u32, usize) -> (), 0, 0); // RSSetScissorRects
        vcall!(ctx, 17, fn(usize) -> (), 0); // IASetInputLayout
        vcall!(ctx, 24, fn(u32) -> (), 5); // TRIANGLESTRIP
        vcall!(ctx, 11, fn(usize, usize, u32) -> (), self.vs, 0, 0);
        vcall!(ctx, 9, fn(usize, usize, u32) -> (), self.ps, 0, 0);
        vcall!(ctx, 23, fn(usize, usize, u32) -> (), 0, 0, 0); // GSSetShader
        vcall!(ctx, 60, fn(usize, usize, u32) -> (), 0, 0, 0); // HSSetShader
        vcall!(ctx, 64, fn(usize, usize, u32) -> (), 0, 0, 0); // DSSetShader
        vcall!(ctx, 16, fn(u32, u32, *const usize) -> (), 0, 1, &self.cb); // PSSetConstantBuffers
        vcall!(
            ctx,
            10,
            fn(u32, u32, *const usize) -> (),
            0,
            1,
            &self.sampler
        );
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
                    if ready > 0 && !o.pixels {
                        // ID3D11DeviceContext4::Wait (148): the GPU waits for the copy's frame.
                        vcall!(self.ctx4, 148, fn(usize, u64) -> i32, o.content, ready);
                    }
                    let vp: [f32; 6] = [
                        d.x as f32,
                        d.y as f32,
                        d.width as f32,
                        d.height as f32,
                        0.0,
                        1.0,
                    ];
                    vcall!(ctx, 44, fn(u32, *const [f32; 6]) -> (), 1, &vp);
                    let params = self.display.params(
                        o.input,
                        p.draw.uv,
                        o.surface.size,
                        d,
                        p.draw.sharpen,
                        p.draw.rotation,
                    );
                    if self.params != Some(params) {
                        // ID3D11DeviceContext::UpdateSubresource is slot 48.
                        vcall!(
                            ctx,
                            48,
                            fn(usize, u32, usize, *const PaneParams, u32, u32) -> (),
                            self.cb,
                            0,
                            0,
                            &params,
                            0,
                            0
                        );
                        self.params = Some(params);
                    }
                    vcall!(
                        ctx,
                        8,
                        fn(u32, u32, *const usize) -> (),
                        0,
                        1,
                        &o.srv[if o.pixels { 0 } else { slot }]
                    );
                    vcall!(ctx, 13, fn(u32, u32) -> (), 4, 0);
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
                self.dev,
                ctx,
                1,
                overlay_cache,
                layer,
                ui_rev,
                self.size,
                self.display.hdr,
                self.display.sdr_white,
                self.cursor_blend,
                self.raster_scissor,
                self.depth,
                self.sampler,
            );
            // Restore quad VS/topology/layout before cursor pass.
            vcall!(ctx, 17, fn(usize) -> (), 0);
            vcall!(ctx, 24, fn(u32) -> (), 5);
            vcall!(ctx, 11, fn(usize, usize, u32) -> (), self.vs, 0, 0);
            vcall!(ctx, 16, fn(u32, u32, *const usize) -> (), 0, 1, &self.cb);
        }
        // Layer 3: Multi-mouse GPU virtual cursor quads (paused while the zoom-out shell owns input).
        if stage.is_none() {
            self.draw_cursors(panes);
        }
        let null = 0usize;
        vcall!(ctx, 8, fn(u32, u32, *const usize) -> (), 0, 1, &null);
        &self.drawn_scratch
    }

    /// Ensures `pane.toast_tex` matches `pane.draw.toast` and returns its SRV, reusing the
    /// underlying dynamic D3D11 texture via `WRITE_DISCARD` whenever dimensions match.
    pub(super) fn sync_toast_tex(&self, pane: &mut Pane) -> Option<usize> {
        let Some(toast) = pane.draw.toast.as_ref() else {
            pane.toast_tex = None;
            return None;
        };
        if let Some(cur) = pane.toast_tex.as_mut() {
            if Arc::ptr_eq(&cur.src, toast) {
                return Some(cur.srv);
            }
            if cur.width == toast.width
                && cur.height == toast.height
                && self.update_dynamic_bgra_tex(cur.tex, toast.width, toast.height, &toast.bgra)
            {
                cur.src = Arc::clone(toast);
                return Some(cur.srv);
            }
        }
        let (tex, srv) = self.create_dynamic_bgra_tex(toast.width, toast.height, &toast.bgra)?;
        pane.toast_tex = Some(ToastTex {
            tex,
            srv,
            width: toast.width,
            height: toast.height,
            src: Arc::clone(toast),
        });
        Some(srv)
    }

    /// Ensures `pane.hud_tex` matches `pane.draw.hud` and returns its SRV, reusing the
    /// underlying dynamic D3D11 texture via `WRITE_DISCARD` whenever dimensions match.
    pub(super) fn sync_hud_tex(&self, pane: &mut Pane) -> Option<usize> {
        let Some(hud) = pane.draw.hud.as_ref() else {
            pane.hud_tex = None;
            return None;
        };
        if let Some(cur) = pane.hud_tex.as_mut() {
            if Arc::ptr_eq(&cur.src, hud) {
                return Some(cur.srv);
            }
            if cur.width == hud.width
                && cur.height == hud.height
                && self.update_dynamic_bgra_tex(cur.tex, hud.width, hud.height, &hud.bgra)
            {
                cur.src = Arc::clone(hud);
                return Some(cur.srv);
            }
        }
        let (tex, srv) = self.create_dynamic_bgra_tex(hud.width, hud.height, &hud.bgra)?;
        pane.hud_tex = Some(ToastTex {
            tex,
            srv,
            width: hud.width,
            height: hud.height,
            src: Arc::clone(hud),
        });
        Some(srv)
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
        self.draw_pane_bitmap(pane.draw.pane, (tx, ty, tw, th), srv, stage);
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
        self.draw_pane_bitmap(pane.draw.pane, (tx, ty, tw, th), srv, stage);
    }

    fn draw_pane_bitmap(
        &mut self,
        pr: PaneRect,
        (tx, ty, tw, th): (i32, i32, u32, u32),
        srv: usize,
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
        let ctx = self.ctx;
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
        vcall!(
            ctx,
            35,
            fn(usize, *const f32, u32) -> (),
            self.cursor_blend,
            [0f32; 4].as_ptr(),
            0xffff_ffff
        );
        vcall!(ctx, 9, fn(usize, usize, u32) -> (), self.cursor_ps, 0, 0);
        vcall!(ctx, 43, fn(usize) -> (), self.raster_scissor);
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
        vcall!(ctx, 45, fn(u32, *const [i32; 4]) -> (), 1, &scissor);
        vcall!(
            ctx,
            48,
            fn(usize, u32, usize, *const PaneParams, u32, u32) -> (),
            self.cb,
            0,
            0,
            &toast_params,
            0,
            0
        );
        let vp: [f32; 6] = [
            td.x as f32,
            td.y as f32,
            td.width as f32,
            td.height as f32,
            0.0,
            1.0,
        ];
        vcall!(ctx, 44, fn(u32, *const [f32; 6]) -> (), 1, &vp);
        vcall!(ctx, 8, fn(u32, u32, *const usize) -> (), 0, 1, &srv);
        vcall!(ctx, 13, fn(u32, u32) -> (), 4, 0);
        // Restore Layer 1 game-pane state for any subsequent panes in `order`.
        vcall!(
            ctx,
            35,
            fn(usize, *const f32, u32) -> (),
            self.blend,
            [0f32; 4].as_ptr(),
            0xffff_ffff
        );
        vcall!(ctx, 9, fn(usize, usize, u32) -> (), self.ps, 0, 0);
        vcall!(ctx, 43, fn(usize) -> (), self.raster);
        vcall!(ctx, 45, fn(u32, usize) -> (), 0, 0);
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
    ) -> Option<(usize, usize)> {
        let pitch = w.checked_mul(4)?;
        let need = (pitch as usize).checked_mul(h as usize)?;
        if w == 0 || h == 0 || bgra.len() < need {
            return None;
        }
        // D3D11_TEXTURE2D_DESC: BGRA8_UNORM (87), DYNAMIC (2), SHADER_RESOURCE (0x8), CPU_ACCESS_WRITE (0x10000).
        let desc: [u32; 11] = [w, h, 1, 1, 87, 1, 0, 2, 0x8, 0x10000, 0];
        #[repr(C)]
        struct SubData {
            mem: *const u8,
            pitch: u32,
            slice_pitch: u32,
        }
        let init = SubData {
            mem: bgra.as_ptr(),
            pitch,
            slice_pitch: 0,
        };
        let (mut tex, mut srv) = (0usize, 0usize);
        if vcall!(
            self.dev,
            5,
            fn(*const u32, *const SubData, *mut usize) -> i32,
            desc.as_ptr(),
            &init,
            &mut tex
        ) < 0
            || vcall!(
                self.dev,
                7,
                fn(usize, usize, *mut usize) -> i32,
                tex,
                0,
                &mut srv
            ) < 0
        {
            release(srv);
            release(tex);
            return None;
        }
        Some((tex, srv))
    }

    /// Uploads a new `w x h` BGRA8 bitmap into an existing `D3D11_USAGE_DYNAMIC` texture
    /// using `D3D11_MAP_WRITE_DISCARD` (zero resource creation/destruction).
    pub(super) fn update_dynamic_bgra_tex(&self, tex: usize, w: u32, h: u32, bgra: &[u8]) -> bool {
        let Some(row_bytes) = (w as usize).checked_mul(4) else {
            return false;
        };
        let Some(need) = row_bytes.checked_mul(h as usize) else {
            return false;
        };
        if tex == 0 || w == 0 || h == 0 || bgra.len() < need {
            return false;
        }
        let mut mapped = [0usize; 2];
        // ID3D11DeviceContext::Map (14), D3D11_MAP_WRITE_DISCARD (4); Unmap (15).
        if vcall!(
            self.ctx,
            14,
            fn(usize, u32, u32, u32, *mut [usize; 2]) -> i32,
            tex,
            0,
            4,
            0,
            &mut mapped
        ) < 0
        {
            return false;
        }
        let pitch = mapped[1] & 0xffff_ffff;
        let h_usize = h as usize;
        let valid = mapped[0] != 0 && row_bytes <= pitch;
        if valid {
            if pitch == row_bytes {
                unsafe { std::ptr::copy_nonoverlapping(bgra.as_ptr(), mapped[0] as *mut u8, need) };
            } else {
                for y in 0..h_usize {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            bgra.as_ptr().add(y * row_bytes),
                            (mapped[0] + y * pitch) as *mut u8,
                            row_bytes,
                        );
                    }
                }
            }
        }
        vcall!(self.ctx, 15, fn(usize, u32) -> (), tex, 0);
        valid
    }

    /// Uploads a BGRA8 cursor image (`w x h`) into an immutable D3D11 texture + SRV.
    pub(super) fn upload_cursor_tex(&self, w: u32, h: u32, bgra: &[u8]) -> Option<(usize, usize)> {
        let pitch = w.checked_mul(4)?;
        let need = (pitch as usize).checked_mul(h as usize)?;
        if w == 0 || h == 0 || bgra.len() < need {
            return None;
        }
        // D3D11_TEXTURE2D_DESC: BGRA8_UNORM (87), IMMUTABLE (1), SHADER_RESOURCE (0x8).
        let desc: [u32; 11] = [w, h, 1, 1, 87, 1, 0, 1, 0x8, 0, 0];
        #[repr(C)]
        struct SubData {
            mem: *const u8,
            pitch: u32,
            slice_pitch: u32,
        }
        let init = SubData {
            mem: bgra.as_ptr(),
            pitch,
            slice_pitch: 0,
        };
        let (mut tex, mut srv) = (0usize, 0usize);
        if vcall!(
            self.dev,
            5,
            fn(*const u32, *const SubData, *mut usize) -> i32,
            desc.as_ptr(),
            &init,
            &mut tex
        ) < 0
            || vcall!(
                self.dev,
                7,
                fn(usize, usize, *mut usize) -> i32,
                tex,
                0,
                &mut srv
            ) < 0
        {
            release(srv);
            release(tex);
            return None;
        }
        Some((tex, srv))
    }

    /// Ensures `pane.cursor_tex` matches the latest `CursorBitmapSlot` (or a crisp
    /// player-accented fallback arrow when the game hasn't published a bitmap).
    pub(super) fn sync_cursor_tex(&self, pane: &mut Pane) -> Option<(usize, u32, u32, i32, i32)> {
        let bmp = pane.draw.input.as_ref().and_then(|m| m.cursor_bitmap());
        if let Some(slot) = bmp {
            let sgen = slot.current_shape_gen();
            if sgen != 0 {
                if let Some(cur) = pane
                    .cursor_tex
                    .as_ref()
                    .filter(|c| !c.is_fallback && c.shape_gen == sgen)
                {
                    return Some((cur.srv, cur.width, cur.height, cur.hot_x, cur.hot_y));
                }
                let mut pixels = Vec::new();
                if let Some(meta) = slot.read_into(&mut pixels)
                    && meta.width > 0
                    && meta.height > 0
                    && let Some((tex, srv)) =
                        self.upload_cursor_tex(meta.width, meta.height, &pixels)
                {
                    pane.cursor_tex = Some(CursorTex {
                        tex,
                        srv,
                        shape_gen: meta.shape_gen,
                        width: meta.width,
                        height: meta.height,
                        hot_x: meta.hotspot_x,
                        hot_y: meta.hotspot_y,
                        is_fallback: false,
                        accent: pane.draw.accent,
                    });
                    let cur = pane.cursor_tex.as_ref().unwrap();
                    return Some((cur.srv, cur.width, cur.height, cur.hot_x, cur.hot_y));
                }
            }
        }
        if let Some(cur) = pane
            .cursor_tex
            .as_ref()
            .filter(|c| c.is_fallback && c.accent == pane.draw.accent)
        {
            return Some((cur.srv, cur.width, cur.height, cur.hot_x, cur.hot_y));
        }
        let pixels = fallback_arrow_bgra(pane.draw.accent);
        let (tex, srv) = self.upload_cursor_tex(24, 24, &pixels)?;
        pane.cursor_tex = Some(CursorTex {
            tex,
            srv,
            shape_gen: 0,
            width: 24,
            height: 24,
            hot_x: 1,
            hot_y: 1,
            is_fallback: true,
            accent: pane.draw.accent,
        });
        let cur = pane.cursor_tex.as_ref().unwrap();
        Some((cur.srv, cur.width, cur.height, cur.hot_x, cur.hot_y))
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
        let ctx = self.ctx;
        vcall!(
            ctx,
            35,
            fn(usize, *const f32, u32) -> (),
            self.cursor_blend,
            [0f32; 4].as_ptr(),
            0xffff_ffff
        );
        vcall!(ctx, 9, fn(usize, usize, u32) -> (), self.cursor_ps, 0, 0);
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
            vcall!(
                ctx,
                48,
                fn(usize, u32, usize, *const PaneParams, u32, u32) -> (),
                self.cb,
                0,
                0,
                &cursor_params,
                0,
                0
            );
            self.params = Some(cursor_params);
        }
        vcall!(ctx, 43, fn(usize) -> (), self.raster_scissor);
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
            vcall!(ctx, 45, fn(u32, *const [i32; 4]) -> (), 1, &scissor);
            let vp: [f32; 6] = [
                sx - hx as f32,
                sy - hy as f32,
                cw as f32,
                ch as f32,
                0.0,
                1.0,
            ];
            vcall!(ctx, 44, fn(u32, *const [f32; 6]) -> (), 1, &vp);
            vcall!(ctx, 8, fn(u32, u32, *const usize) -> (), 0, 1, &srv);
            vcall!(ctx, 13, fn(u32, u32) -> (), 4, 0);
        }
        vcall!(ctx, 43, fn(usize) -> (), self.raster);
        vcall!(ctx, 45, fn(u32, usize) -> (), 0, 0);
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
    pub(super) tex: usize,
    pub(super) srv: usize,
    pub(super) shape_gen: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) hot_x: i32,
    pub(super) hot_y: i32,
    pub(super) is_fallback: bool,
    pub(super) accent: [u8; 4],
}

impl Drop for CursorTex {
    fn drop(&mut self) {
        release(self.srv);
        release(self.tex);
    }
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
    pub(super) tex: usize,
    pub(super) srv: usize,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) src: Arc<PaneToast>,
}

impl Drop for ToastTex {
    fn drop(&mut self) {
        release(self.srv);
        release(self.tex);
    }
}
