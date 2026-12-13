//! Per-frame staging, GPU render pass recording, fallback blit path, and queue submit.

use super::*;

/// Per-pane visual + content identity recorded on a swapchain target image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PaneSnapshot {
    pub(super) pane_index: usize,
    pub(super) dest: PaneRect,
    pub(super) uv_bits: [u32; 4],
    pub(super) z: u8,
    pub(super) rotation: u8,
    pub(super) sharpen: bool,
    pub(super) source_key: u64,
    pub(super) content_seq: u64,
    pub(super) src_size: (u32, u32),
    pub(super) shader_mode: u32,
    pub(super) y_flip: bool,
}

impl PaneSnapshot {
    fn same_geometry_and_style(&self, other: &Self) -> bool {
        self.pane_index == other.pane_index
            && self.dest == other.dest
            && self.uv_bits == other.uv_bits
            && self.z == other.z
            && self.rotation == other.rotation
            && self.sharpen == other.sharpen
            && self.src_size == other.src_size
            && self.shader_mode == other.shader_mode
            && self.y_flip == other.y_flip
    }

    fn same_content(&self, other: &Self) -> bool {
        self.source_key == other.source_key && self.content_seq == other.content_seq
    }
}

/// Last composited state preserved on a swapchain target image.
#[derive(Clone, Debug, Default)]
pub(super) struct TargetHistory {
    pub(super) panes: Vec<PaneSnapshot>,
    pub(super) had_overlay: bool,
    pub(super) final_layout: u32,
}

/// Render-pass strategy for compositing the current frame onto `target`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PartialPlan {
    /// Full redraw required (`clear_pass` or `dont_care_pass`).
    Full,
    /// `target` already holds all current panes unchanged in `PRESENT_SRC`; skip the pass.
    SkipPass,
    /// Preserve clean panes via `load_pass` with tight `dirty_area` (`[x, y, w, h]`),
    /// drawing only panes flagged `true` in `dirty_flags`.
    Partial { dirty_area: [u32; 4] },
}

fn rects_overlap(a: PaneRect, b: PaneRect) -> bool {
    let a_x1 = i64::from(a.x) + i64::from(a.width);
    let a_y1 = i64::from(a.y) + i64::from(a.height);
    let b_x1 = i64::from(b.x) + i64::from(b.width);
    let b_y1 = i64::from(b.y) + i64::from(b.height);
    i64::from(a.x) < b_x1 && i64::from(b.x) < a_x1 && i64::from(a.y) < b_y1 && i64::from(b.y) < a_y1
}

fn clamp_dirty_bounds(
    panes: &[PaneSnapshot],
    dirty_flags: &[bool],
    size: (u32, u32),
) -> Option<[u32; 4]> {
    let max_x = i64::from(size.0);
    let max_y = i64::from(size.1);
    let mut x0 = max_x;
    let mut y0 = max_y;
    let mut x1 = 0i64;
    let mut y1 = 0i64;
    for (p, &dirty) in panes.iter().zip(dirty_flags.iter()) {
        if !dirty {
            continue;
        }
        let px0 = i64::from(p.dest.x).clamp(0, max_x);
        let py0 = i64::from(p.dest.y).clamp(0, max_y);
        let px1 = (i64::from(p.dest.x) + i64::from(p.dest.width)).clamp(0, max_x);
        let py1 = (i64::from(p.dest.y) + i64::from(p.dest.height)).clamp(0, max_y);
        if px1 > px0 && py1 > py0 {
            x0 = x0.min(px0);
            y0 = y0.min(py0);
            x1 = x1.max(px1);
            y1 = y1.max(py1);
        }
    }
    if x1 > x0 && y1 > y0 {
        Some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
    } else {
        None
    }
}

/// Decides whether `target` can preserve clean panes via `LOAD_OP_LOAD` (or skip the
/// render pass altogether) instead of re-sampling every pane.
pub(super) fn plan_partial_composite(
    prev: Option<&TargetHistory>,
    current: &[PaneSnapshot],
    has_overlay: bool,
    caller_layout: u32,
    final_layout: u32,
    size: (u32, u32),
    dirty_flags: &mut Vec<bool>,
) -> PartialPlan {
    dirty_flags.clear();
    dirty_flags.resize(current.len(), true);
    if caller_layout != PRESENT_SRC || final_layout != PRESENT_SRC || has_overlay {
        return PartialPlan::Full;
    }
    let Some(h) = prev else {
        return PartialPlan::Full;
    };
    if h.had_overlay
        || h.final_layout != PRESENT_SRC
        || current.is_empty()
        || h.panes.len() != current.len()
    {
        return PartialPlan::Full;
    }
    for (cur, old) in current.iter().zip(h.panes.iter()) {
        if !cur.same_geometry_and_style(old) {
            return PartialPlan::Full;
        }
    }
    for (k, (cur, old)) in current.iter().zip(h.panes.iter()).enumerate() {
        dirty_flags[k] = !cur.same_content(old);
    }
    // If a lower-z pane is dirty and a higher-z pane overlaps it, redraw the higher-z
    // pane on top so z-order stays intact.
    for a in 0..current.len() {
        if !dirty_flags[a] {
            continue;
        }
        for b in (a + 1)..current.len() {
            if !dirty_flags[b] && rects_overlap(current[a].dest, current[b].dest) {
                dirty_flags[b] = true;
            }
        }
    }
    let dirty_count = dirty_flags.iter().filter(|&&d| d).count();
    if dirty_count == 0 {
        return PartialPlan::SkipPass;
    }
    if dirty_count == current.len() {
        return PartialPlan::Full;
    }
    match clamp_dirty_bounds(current, dirty_flags, size) {
        Some(dirty_area) => PartialPlan::Partial { dirty_area },
        None => PartialPlan::SkipPass,
    }
}

impl Blitter {
    /// Stages pane `i`'s newest frame into the current slot's staging buffer (`self.slot`).
    /// When the full-GPU shader compositor is active, copies raw game pixels via `memcpy`
    /// with zero CPU pixel conversion or tone mapping.
    fn stage(
        &mut self,
        i: usize,
        frames: &Arc<PixelFrames>,
        take: (usize, u32),
        use_gpu: bool,
    ) -> bool {
        if !super::super::tonemap::supported(frames.format) {
            return false;
        }
        if self.panes.len() <= i {
            self.panes.resize_with(i + 1, || None);
        }
        let raw_info = if use_gpu {
            raw_vk_format(frames.format, frames.color_space)
        } else {
            None
        };
        let want_raw = raw_info.is_some();
        let same = self.panes[i]
            .as_ref()
            .is_some_and(|p| Arc::ptr_eq(&p.frames, frames) && p.raw_gpu == want_raw);
        if !same {
            // Ensure neither in-flight frame is still referencing the old pane's buffers/image.
            if self.panes[i].is_some() {
                self.wait();
                if let Some(old) = self.panes[i].take() {
                    self.drop_pane(old);
                }
            }
            let (w, h) = (frames.width, frames.height);
            let (vk_fmt, bpp, shader_mode, usage) = match raw_info {
                Some((fmt, bpp, mode)) => (fmt, bpp, mode, 0x2 | 0x4), // TRANSFER_DST | SAMPLED
                None => (B8G8R8A8_UNORM, 4, 0, 0x1 | 0x2), // TRANSFER_SRC | TRANSFER_DST
            };
            let Some((image, image_mem)) = self.image_fmt(w, h, vk_fmt, usage) else {
                return false;
            };
            let (view, set) = if want_raw {
                let Some(vs) = self
                    .gfx
                    .as_ref()
                    .and_then(|g| g.alloc_image_set(self.dev, image, vk_fmt))
                else {
                    unsafe {
                        (self.fx.destroy_image)(self.dev, image, 0);
                        (self.fx.free_mem)(self.dev, image_mem, 0);
                    }
                    return false;
                };
                vs
            } else {
                (0, 0)
            };
            let Some(buffers) = self.alloc_staging_pair(w as usize * h as usize * bpp) else {
                if let Some(g) = self.gfx.as_ref() {
                    g.free_image_set(self.dev, view, set);
                }
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, image_mem, 0);
                }
                return false;
            };
            self.panes[i] = Some(PaneImage {
                frames: frames.clone(),
                image,
                image_mem,
                view,
                set,
                raw_gpu: want_raw,
                shader_mode,
                bpp,
                buffers,
                staged: None,
                staged_buf: 0,
                copied: false,
                layout: UNDEFINED,
            });
        }
        let slot = self.slot;
        let Some(p) = self.panes[i].as_mut() else {
            return false;
        };
        if p.staged != Some(take) {
            let (w, h) = (frames.width as usize, frames.height as usize);
            let dst_ptr = p.buffers[slot].2;
            if p.raw_gpu {
                let row = w * p.bpp;
                let src = frames.slot(take.0);
                let stride = frames.stride as usize;
                if stride == row && src.len() >= row * h {
                    unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), dst_ptr, row * h) };
                } else {
                    for y in 0..h {
                        let off = y * stride;
                        if off + row <= src.len() {
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    src.as_ptr().add(off),
                                    dst_ptr.add(y * row),
                                    row,
                                )
                            };
                        }
                    }
                }
            } else {
                let dst = unsafe { std::slice::from_raw_parts_mut(dst_ptr, w * h * 4) };
                super::super::tonemap::to_bgra(
                    frames.format,
                    frames.color_space,
                    frames.slot(take.0),
                    frames.stride as usize,
                    w,
                    h,
                    dst,
                );
            }
            p.staged = Some(take);
            p.staged_buf = slot;
            p.copied = false;
        }
        true
    }

    /// Ensures the GPU overlay texture matches `ov`'s size and stages new bytes only when
    /// `overlay_key` changes. Returns `(desc_set, needs_upload)`.
    fn stage_overlay_gpu(
        &mut self,
        ov: &OverlayPixels,
        overlay_key: (u64, usize),
    ) -> Option<(u64, bool)> {
        let need_recreate = self
            .gfx
            .as_ref()?
            .overlay
            .as_ref()
            .is_none_or(|o| o.width != ov.width || o.height != ov.height);
        if need_recreate {
            self.wait();
            if let Some(g) = self.gfx.as_mut() {
                g.drop_overlay(self.dev, &self.fx);
            }
            let (image, image_mem) =
                self.image_fmt(ov.width, ov.height, R8G8B8A8_UNORM, 0x2 | 0x4)?;
            let Some((view, set)) = self
                .gfx
                .as_ref()
                .and_then(|g| g.alloc_image_set(self.dev, image, R8G8B8A8_UNORM))
            else {
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, image_mem, 0);
                }
                return None;
            };
            let Some(buffers) = self.alloc_staging_pair(ov.width as usize * ov.height as usize * 4)
            else {
                if let Some(g) = self.gfx.as_ref() {
                    g.free_image_set(self.dev, view, set);
                }
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, image_mem, 0);
                }
                return None;
            };
            if let Some(g) = self.gfx.as_mut() {
                g.overlay = Some(OverlayTex {
                    width: ov.width,
                    height: ov.height,
                    image,
                    image_mem,
                    view,
                    set,
                    buffers,
                    layout: UNDEFINED,
                    uploaded_key: (0, 0),
                });
            }
        }
        let slot = self.slot;
        let g = self.gfx.as_mut()?;
        let o = g.overlay.as_mut()?;
        let need_upload = o.uploaded_key != overlay_key || o.layout == UNDEFINED;
        if need_upload {
            let bytes = ov.width as usize * ov.height as usize * 4;
            unsafe { std::ptr::copy_nonoverlapping(ov.rgba.as_ptr(), o.buffers[slot].2, bytes) };
            o.uploaded_key = overlay_key;
        }
        Some((o.set, need_upload))
    }

    /// Records into the current slot's command buffer: `target` (BGRA8, `size`, in `layout`)
    /// cleared black, each pane composited with UV crop, Z-order, rotation, and tone mapping,
    /// and the target left in `final_layout`. Returns the panes drawn.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn record(
        &mut self,
        target: u64,
        size: (u32, u32),
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
    ) -> Vec<usize> {
        self.record_with_overlay(target, size, layout, final_layout, panes, None, false)
    }

    /// Same as `record`, plus optional premultiplied RGBA8 UI overlay (`OverlayPixels`)
    /// alpha-composited on top of all panes (enabling Layout Studio & Overlay on Linux/SteamOS).
    /// When `target_is_rgba` is true (`VK_FORMAT_R8G8B8A8_UNORM`), uses `R8G8B8A8_UNORM` on the
    /// GPU path and swizzles the CPU staging buffer from BGRA to RGBA before `vkCmdCopyBufferToImage`
    /// on the fallback path.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn record_with_overlay(
        &mut self,
        target: u64,
        size: (u32, u32),
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
        overlay: Option<&OverlayPixels>,
        target_is_rgba: bool,
    ) -> Vec<usize> {
        let fmt = if target_is_rgba {
            R8G8B8A8_UNORM
        } else {
            B8G8R8A8_UNORM
        };
        self.record_with_overlay_fmt(
            target,
            size,
            fmt,
            true,
            layout,
            final_layout,
            panes,
            overlay,
            0,
        )
    }

    /// Full-control entry point used by `x11.rs` / `wayland.rs`: specifies the swapchain's
    /// `target_format`, whether the target supports `COLOR_ATTACHMENT`, and the monotonic
    /// `overlay_rev` so static overlays never re-upload across game frames.
    pub fn record_with_overlay_fmt(
        &mut self,
        target: u64,
        size: (u32, u32),
        target_format: u32,
        can_render_target: bool,
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
        overlay: Option<&OverlayPixels>,
        overlay_rev: u64,
    ) -> Vec<usize> {
        self.record_with_egui_fmt(
            target,
            size,
            target_format,
            can_render_target,
            layout,
            final_layout,
            panes,
            overlay,
            overlay_rev,
            None,
        )
    }

    /// Same as `record_with_overlay_fmt`, plus an optional native GPU `egui` UI layer
    /// `(layer, layer_rev, tex_cache)` rendered directly inside the Vulkan render pass
    /// without CPU software rasterization or full-screen texture uploads.
    pub fn record_with_egui_fmt(
        &mut self,
        target: u64,
        size: (u32, u32),
        target_format: u32,
        can_render_target: bool,
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
        overlay: Option<&OverlayPixels>,
        overlay_rev: u64,
        egui_layer: Option<(
            &super::super::gpu_egui::EguiLayer,
            u64,
            &super::super::gpu_egui::EguiTextureCache,
        )>,
    ) -> Vec<usize> {
        let valid_ov = overlay.filter(|ov| {
            ov.width > 0
                && ov.height > 0
                && ov.rgba.len() >= (ov.width as usize * ov.height as usize * 4)
        });
        let use_gpu = can_render_target && size.0 > 0 && size.1 > 0 && self.gfx.is_some();

        if use_gpu
            && let Some(drawn) = self.record_gpu(
                target,
                size,
                target_format,
                layout,
                final_layout,
                panes,
                valid_ov,
                overlay_rev,
                egui_layer,
            )
        {
            return drawn;
        }
        self.record_fallback(
            target,
            size,
            target_format == R8G8B8A8_UNORM,
            layout,
            final_layout,
            panes,
            valid_ov,
        )
    }

    fn record_gpu(
        &mut self,
        target: u64,
        size: (u32, u32),
        target_format: u32,
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
        valid_ov: Option<&OverlayPixels>,
        overlay_rev: u64,
        egui_layer: Option<(
            &super::super::gpu_egui::EguiLayer,
            u64,
            &super::super::gpu_egui::EguiTextureCache,
        )>,
    ) -> Option<Vec<usize>> {
        #[cfg(unix)]
        self.pending_wait_sems.clear();

        let passes = self.gfx.as_mut()?.pass_for(self.dev, target_format)?;
        let framebuffer = self.gfx.as_mut()?.framebuffer_for(
            self.dev,
            target,
            size,
            target_format,
            passes.clear_pass,
        )?;
        // Stage the GPU overlay before mutating any pane or DMA-BUF sync/release state so
        // an overlay allocation failure falls back to `record_fallback` cleanly without
        // leaving dangling DMA-BUF wait semaphores or slot releases queued on this slot.
        let egui_ready = if let Some((layer, rev, cache)) = egui_layer {
            self.prepare_egui(layer, rev, cache, size)
        } else {
            false
        };
        let ov_staged = if !egui_ready && let Some(ov) = valid_ov {
            let key = (overlay_rev, ov.rgba.as_ptr() as usize);
            Some(self.stage_overlay_gpu(ov, key)?)
        } else {
            None
        };

        self.drawn_scratch.clear();
        for (i, pane) in panes.iter().enumerate() {
            if pane.dest.width == 0 || pane.dest.height == 0 {
                continue;
            }
            #[cfg(unix)]
            if let Some(dmabuf) = &pane.dmabuf
                && self.prepare_dmabuf_pane(i, dmabuf)
            {
                self.drawn_scratch.push((i, true));
                continue;
            }
            if let (Some(f), Some(t)) = (&pane.frames, pane.take)
                && self.stage(i, f, t, true)
            {
                self.drawn_scratch.push((i, false));
            }
        }
        self.drawn_scratch.sort_by_key(|&(i, _)| (panes[i].z, i));

        self.pane_snapshots_scratch.clear();
        let mut keep_len = 0usize;
        for idx in 0..self.drawn_scratch.len() {
            let (i, is_dmabuf) = self.drawn_scratch[idx];
            let pane = &panes[i];
            #[cfg(unix)]
            let meta = if is_dmabuf {
                self.dmabuf_panes[i].as_ref().and_then(|dp| {
                    let cur = dp.current_slot?;
                    dp.slots.get(cur)?;
                    let source_key = (Arc::as_ptr(&dp.receiver) as usize as u64)
                        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                        ^ (u64::from(dp.generation) << 1)
                        | 1;
                    let content_seq = (u64::from(dp.last_seq) << 8) | (cur as u64 & 0xff);
                    Some((
                        source_key,
                        content_seq,
                        (dp.width, dp.height),
                        dp.shader_mode,
                        dp.y_flip,
                    ))
                })
            } else {
                self.panes[i].as_ref().map(|p| {
                    let source_key = ((Arc::as_ptr(&p.frames) as usize as u64)
                        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                        ^ (u64::from(p.frames.generation) << 1))
                        & !1;
                    let (s, seq) = p.staged.unwrap_or((0, 0));
                    let content_seq = (u64::from(seq) << 8) | (s as u64 & 0xff);
                    (
                        source_key,
                        content_seq,
                        (p.frames.width, p.frames.height),
                        p.shader_mode,
                        false,
                    )
                })
            };
            #[cfg(not(unix))]
            let meta = {
                let _ = is_dmabuf;
                self.panes[i].as_ref().map(|p| {
                    let source_key = ((Arc::as_ptr(&p.frames) as usize as u64)
                        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                        ^ (u64::from(p.frames.generation) << 1))
                        & !1;
                    let (s, seq) = p.staged.unwrap_or((0, 0));
                    let content_seq = (u64::from(seq) << 8) | (s as u64 & 0xff);
                    (
                        source_key,
                        content_seq,
                        (p.frames.width, p.frames.height),
                        p.shader_mode,
                        false,
                    )
                })
            };
            if let Some((source_key, content_seq, src_size, shader_mode, y_flip)) = meta {
                self.drawn_scratch[keep_len] = (i, is_dmabuf);
                keep_len += 1;
                self.pane_snapshots_scratch.push(PaneSnapshot {
                    pane_index: i,
                    dest: pane.dest,
                    uv_bits: [
                        pane.uv[0].to_bits(),
                        pane.uv[1].to_bits(),
                        pane.uv[2].to_bits(),
                        pane.uv[3].to_bits(),
                    ],
                    z: pane.z,
                    rotation: pane.rotation & 3,
                    sharpen: pane.sharpen,
                    source_key,
                    content_seq,
                    src_size,
                    shader_mode,
                    y_flip,
                });
            }
        }
        self.drawn_scratch.truncate(keep_len);

        let target_key = (target, size.0, size.1, target_format);
        let has_overlay = egui_ready || ov_staged.is_some();
        let partial_plan = plan_partial_composite(
            self.target_history.get(&target_key),
            &self.pane_snapshots_scratch,
            has_overlay,
            layout,
            final_layout,
            size,
            &mut self.dirty_flags_scratch,
        );

        let slot = self.slot;
        let cmd = self.cmds[slot];
        let bar = |image, old, new, src_acc, dst_acc| ImageBarrier {
            s_type: 45,
            next: 0,
            src_access: src_acc,
            dst_access: dst_acc,
            old_layout: old,
            new_layout: new,
            src_family: IGNORED,
            dst_family: IGNORED,
            image,
            aspect: 1,
            base_mip: 0,
            mips: 1,
            base_layer: 0,
            layers: 1,
        };

        // 1. Batch pre-upload barriers (UNDEFINED / SHADER_READ -> TRANSFER_DST).
        self.barriers_scratch.clear();
        for &(i, is_dmabuf) in &self.drawn_scratch {
            if !is_dmabuf
                && let Some(p) = self.panes[i].as_ref()
                && !p.copied
            {
                let src_acc = if p.layout == SHADER_READ { 0x20 } else { 0 };
                self.barriers_scratch
                    .push(bar(p.image, p.layout, TRANSFER_DST, src_acc, 0x1000));
            }
        }
        let ov_upload = ov_staged.is_some_and(|(_, u)| u);
        if ov_upload && let Some(o) = self.gfx.as_ref().and_then(|g| g.overlay.as_ref()) {
            let src_acc = if o.layout == SHADER_READ { 0x20 } else { 0 };
            self.barriers_scratch
                .push(bar(o.image, o.layout, TRANSFER_DST, src_acc, 0x1000));
        }

        unsafe {
            (self.fx.reset_cmd)(cmd, 0);
            let begin: [usize; 4] = [42, 0, 0x1, 0];
            (self.fx.begin)(cmd, &begin);

            if !self.barriers_scratch.is_empty() {
                (self.fx.barrier)(
                    cmd,
                    0x80 | 0x1,
                    0x1000,
                    0,
                    0,
                    0,
                    0,
                    0,
                    self.barriers_scratch.len() as u32,
                    self.barriers_scratch.as_ptr(),
                );
            }

            // 2. Copy newly staged panes (zero copy for DMA-BUF panes) and (only when dirty) the overlay texture.
            self.barriers_scratch.clear();
            for (k, &(i, is_dmabuf)) in self.drawn_scratch.iter().enumerate() {
                if is_dmabuf {
                    let pane_will_draw = match partial_plan {
                        PartialPlan::Full => true,
                        PartialPlan::SkipPass => false,
                        PartialPlan::Partial { .. } => self.dirty_flags_scratch[k],
                    };
                    #[cfg(unix)]
                    if pane_will_draw
                        && let Some(dp) = self.dmabuf_panes[i].as_mut()
                        && let Some(cur) = dp.current_slot
                        && let Some(slot_img) = dp.slots.get(cur)
                    {
                        dp.last_used_in_slot = Some(slot);
                        if dp.needs_barrier {
                            self.barriers_scratch
                                .push(dmabuf_acquire_barrier(slot_img.image, self.family));
                            dp.needs_barrier = false;
                        }
                    }
                    #[cfg(not(unix))]
                    let _ = pane_will_draw;
                    continue;
                }
                if let Some(p) = self.panes[i].as_mut()
                    && !p.copied
                {
                    let (w, h) = (p.frames.width, p.frames.height);
                    let region = BufferImageCopy::color_2d(0, 0, 0, w, h);
                    (self.fx.copy_to_image)(
                        cmd,
                        p.buffers[p.staged_buf].0,
                        p.image,
                        TRANSFER_DST,
                        1,
                        &region,
                    );
                    p.layout = SHADER_READ;
                    p.copied = true;
                    self.barriers_scratch.push(bar(
                        p.image,
                        TRANSFER_DST,
                        SHADER_READ,
                        0x1000,
                        0x20,
                    ));
                }
            }
            if ov_upload && let Some(o) = self.gfx.as_mut().and_then(|g| g.overlay.as_mut()) {
                let region = BufferImageCopy::color_2d(0, 0, 0, o.width, o.height);
                (self.fx.copy_to_image)(cmd, o.buffers[slot].0, o.image, TRANSFER_DST, 1, &region);
                o.layout = SHADER_READ;
                self.barriers_scratch
                    .push(bar(o.image, TRANSFER_DST, SHADER_READ, 0x1000, 0x20));
            }
            if !self.barriers_scratch.is_empty() {
                (self.fx.barrier)(
                    cmd,
                    0x1000 | 0x80 | 0x1,
                    0x80,
                    0,
                    0,
                    0,
                    0,
                    0,
                    self.barriers_scratch.len() as u32,
                    self.barriers_scratch.as_ptr(),
                );
            }
        }
        if egui_ready {
            self.record_egui_uploads(cmd, slot);
        }
        if partial_plan != PartialPlan::SkipPass {
            let (active_pass, use_clear, render_area, att_dst_acc) = match partial_plan {
                PartialPlan::Partial { dirty_area } => (
                    passes.load_pass,
                    false,
                    dirty_area,
                    0x80 | 0x100, // COLOR_ATTACHMENT_READ | COLOR_ATTACHMENT_WRITE
                ),
                PartialPlan::Full => {
                    let skip_clear = crate::geometry::panes_cover_viewport(
                        self.pane_snapshots_scratch.iter().map(|s| s.dest),
                        size,
                    );
                    (
                        if skip_clear {
                            passes.dont_care_pass
                        } else {
                            passes.clear_pass
                        },
                        !skip_clear,
                        [0, 0, size.0, size.1],
                        0x100, // COLOR_ATTACHMENT_WRITE
                    )
                }
                PartialPlan::SkipPass => unreachable!(),
            };
            unsafe {
                // 3. Transition target into COLOR_ATTACHMENT_OPTIMAL and run one render pass.
                let to_att = bar(target, layout, COLOR_ATTACHMENT, 0, att_dst_acc);
                (self.fx.barrier)(cmd, 0x400 | 0x1, 0x400, 0, 0, 0, 0, 0, 1, &to_att);

                let g = self.gfx.as_ref().expect("gfx checked");
                let clear = [0.0f32, 0.0, 0.0, 1.0];
                let pb = PassBegin {
                    s_type: 43,
                    next: 0,
                    pass: active_pass,
                    framebuffer,
                    area: render_area,
                    clear_count: u32::from(use_clear),
                    clears: if use_clear { &clear } else { std::ptr::null() },
                };
                (g.f.begin_pass)(cmd, &pb, 0);
                let vp: [f32; 6] = [0.0, 0.0, size.0 as f32, size.1 as f32, 0.0, 1.0];
                (g.f.set_viewport)(cmd, 0, 1, &vp);
                (g.f.set_scissor)(cmd, 0, 1, &render_area);

                let inv_w = 2.0 / size.0 as f32;
                let inv_h = 2.0 / size.1 as f32;
                if !self.drawn_scratch.is_empty() {
                    (g.f.bind_pipeline)(cmd, 0, passes.opaque_pipe);
                    for (k, &(i, is_dmabuf)) in self.drawn_scratch.iter().enumerate() {
                        if matches!(partial_plan, PartialPlan::Partial { .. })
                            && !self.dirty_flags_scratch[k]
                        {
                            continue;
                        }
                        #[cfg(unix)]
                        let (desc_set, src_size, shader_mode, y_flip) = if is_dmabuf {
                            let Some(dp) = self.dmabuf_panes[i].as_ref() else {
                                continue;
                            };
                            let Some(cur) = dp.current_slot else { continue };
                            let Some(slot_img) = dp.slots.get(cur) else {
                                continue;
                            };
                            (
                                slot_img.set,
                                (dp.width, dp.height),
                                dp.shader_mode,
                                dp.y_flip,
                            )
                        } else {
                            let Some(p) = self.panes[i].as_ref() else {
                                continue;
                            };
                            (
                                p.set,
                                (p.frames.width, p.frames.height),
                                p.shader_mode,
                                false,
                            )
                        };
                        #[cfg(not(unix))]
                        let (desc_set, src_size, shader_mode, y_flip) = {
                            let _ = is_dmabuf;
                            let Some(p) = self.panes[i].as_ref() else {
                                continue;
                            };
                            (
                                p.set,
                                (p.frames.width, p.frames.height),
                                p.shader_mode,
                                false,
                            )
                        };
                        let d = panes[i].dest;
                        let x0 = d.x as f32 * inv_w - 1.0;
                        let y0 = d.y as f32 * inv_h - 1.0;
                        let x1 = (d.x + d.width as i32) as f32 * inv_w - 1.0;
                        let y1 = (d.y + d.height as i32) as f32 * inv_h - 1.0;
                        let uv = panes[i].uv;
                        let (dest_ndc, uv_rect) =
                            pane_quad_push_rects([x0, y0, x1, y1], uv, panes[i].rotation, y_flip);
                        let src_inv = [
                            if src_size.0 > 0 {
                                1.0 / src_size.0 as f32
                            } else {
                                0.0
                            },
                            if src_size.1 > 0 {
                                1.0 / src_size.1 as f32
                            } else {
                                0.0
                            },
                        ];
                        let sharpen = cas_strength_for_pane(
                            uv,
                            src_size,
                            d,
                            panes[i].sharpen,
                            panes[i].rotation,
                        );
                        let push = Push {
                            dest_ndc,
                            uv_rect,
                            src_inv,
                            sharpen,
                            mode: shader_mode,
                            rotation: u32::from(panes[i].rotation & 3),
                        };
                        (g.f.bind_sets)(cmd, 0, g.pipeline_layout, 0, 1, &desc_set, 0, 0);
                        (g.f.push)(
                            cmd,
                            g.pipeline_layout,
                            0x1 | 0x10,
                            0,
                            std::mem::size_of::<Push>() as u32,
                            &push,
                        );
                        (g.f.draw)(cmd, 4, 1, 0, 0);
                    }
                }
                if let Some((ov_set, _)) = ov_staged {
                    let ov = valid_ov.expect("valid_ov");
                    // Draw overlay at 1:1 pixels anchored at top-left (matching legacy CPU blend).
                    let x1 = ov.width as f32 * inv_w - 1.0;
                    let y1 = ov.height as f32 * inv_h - 1.0;
                    let push = Push {
                        dest_ndc: [-1.0, -1.0, x1, y1],
                        uv_rect: [0.0, 0.0, 1.0, 1.0],
                        src_inv: [0.0, 0.0],
                        sharpen: 0.0,
                        mode: 3,
                        rotation: 0,
                    };
                    (g.f.bind_pipeline)(cmd, 0, passes.blend_pipe);
                    (g.f.bind_sets)(cmd, 0, g.pipeline_layout, 0, 1, &ov_set, 0, 0);
                    (g.f.push)(
                        cmd,
                        g.pipeline_layout,
                        0x1 | 0x10,
                        0,
                        std::mem::size_of::<Push>() as u32,
                        &push,
                    );
                    (g.f.draw)(cmd, 4, 1, 0, 0);
                }
            }
            if egui_ready {
                self.record_egui_draw(cmd, slot, target_format, passes.clear_pass, size);
            }
            unsafe {
                let g = self.gfx.as_ref().expect("gfx checked");
                (g.f.end_pass)(cmd);

                // 4. Transition target out to `final_layout` (PRESENT_SRC or TRANSFER_SRC).
                let (dst_stage, dst_acc) = if final_layout == PRESENT_SRC {
                    (0x2000, 0)
                } else {
                    (0x1000, 0x800)
                };
                let to_final = bar(target, COLOR_ATTACHMENT, final_layout, 0x100, dst_acc);
                (self.fx.barrier)(cmd, 0x400, dst_stage, 0, 0, 0, 0, 0, 1, &to_final);
            }
        }
        let hist = self.target_history.entry(target_key).or_default();
        hist.panes.clone_from(&self.pane_snapshots_scratch);
        hist.had_overlay = has_overlay;
        hist.final_layout = final_layout;
        Some(self.drawn_scratch.iter().map(|&(i, _)| i).collect())
    }

    /// Fallback `vkCmdBlitImage` / CPU path if a driver cannot render into the target image.
    fn record_fallback(
        &mut self,
        target: u64,
        size: (u32, u32),
        target_is_rgba: bool,
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
        valid_ov: Option<&OverlayPixels>,
    ) -> Vec<usize> {
        self.target_history.retain(|k, _| k.0 != target);
        let mut drawn = Vec::new();
        for (i, pane) in panes.iter().enumerate() {
            if let (Some(f), Some(t)) = (&pane.frames, pane.take)
                && pane.dest.width > 0
                && pane.dest.height > 0
                && self.stage(i, f, t, false)
            {
                drawn.push(i);
            }
        }
        drawn.sort_by_key(|&i| (panes[i].z, i));

        let slot = self.slot;
        let cmd = self.cmds[slot];
        let any_rotated = drawn.iter().any(|&i| (panes[i].rotation & 3) != 0);
        if (valid_ov.is_some() || any_rotated)
            && size.0 > 0
            && size.1 > 0
            && self.ensure_overlay_stage(slot, size)
        {
            let stage = self.overlay_stage[slot].as_ref().expect("ensured");
            let stage_ptr = stage.mapped;
            let stage_buf = stage.buffer;
            let out_len = size.0 as usize * size.1 as usize * 4;
            let dst = unsafe { std::slice::from_raw_parts_mut(stage_ptr, out_len) };
            for px in dst.as_chunks_mut::<4>().0 {
                *px = [0, 0, 0, 255];
            }
            for &i in &drawn {
                let Some(p) = self.panes[i].as_ref() else {
                    continue;
                };
                let sw = p.frames.width as usize;
                let sh = p.frames.height as usize;
                let src =
                    unsafe { std::slice::from_raw_parts(p.buffers[p.staged_buf].2, sw * sh * 4) };
                blit_bgra_cpu(
                    src,
                    sw,
                    sh,
                    panes[i].uv,
                    panes[i].rotation,
                    dst,
                    size.0 as usize,
                    size.1 as usize,
                    panes[i].dest,
                );
            }
            if let Some(ov) = valid_ov {
                blend_overlay_rgba_over_bgra(ov, dst, size.0 as usize, size.1 as usize);
            }
            if target_is_rgba {
                swizzle_bgra_to_rgba_in_place(dst);
            }

            let fx = &self.fx;
            let bar = |image, old, new, src, dst_acc| ImageBarrier {
                s_type: 45,
                next: 0,
                src_access: src,
                dst_access: dst_acc,
                old_layout: old,
                new_layout: new,
                src_family: IGNORED,
                dst_family: IGNORED,
                image,
                aspect: 1,
                base_mip: 0,
                mips: 1,
                base_layer: 0,
                layers: 1,
            };
            unsafe {
                (fx.reset_cmd)(cmd, 0);
                let begin: [usize; 4] = [42, 0, 0x1, 0];
                (fx.begin)(cmd, &begin);
                (fx.barrier)(
                    cmd,
                    0x1000,
                    0x1000,
                    0,
                    0,
                    0,
                    0,
                    0,
                    1,
                    &bar(target, layout, TRANSFER_DST, 0, 0x1000),
                );
                let region = BufferImageCopy::color_2d(0, 0, 0, size.0, size.1);
                (fx.copy_to_image)(cmd, stage_buf, target, TRANSFER_DST, 1, &region);
                let to = if final_layout == PRESENT_SRC {
                    0
                } else {
                    0x800
                };
                (fx.barrier)(
                    cmd,
                    0x1000,
                    0x1000 | 0x2000,
                    0,
                    0,
                    0,
                    0,
                    0,
                    1,
                    &bar(target, TRANSFER_DST, final_layout, 0x1000, to),
                );
            }
            return drawn;
        }

        let fx = &self.fx;
        let bar = |image, old, new, src, dst| ImageBarrier {
            s_type: 45,
            next: 0,
            src_access: src,
            dst_access: dst,
            old_layout: old,
            new_layout: new,
            src_family: IGNORED,
            dst_family: IGNORED,
            image,
            aspect: 1,
            base_mip: 0,
            mips: 1,
            base_layer: 0,
            layers: 1,
        };
        let range: [u32; 5] = [1, 0, 1, 0, 1];
        unsafe {
            (fx.reset_cmd)(cmd, 0);
            let begin: [usize; 4] = [42, 0, 0x1, 0];
            (fx.begin)(cmd, &begin);
            (fx.barrier)(
                cmd,
                0x1000,
                0x1000,
                0,
                0,
                0,
                0,
                0,
                1,
                &bar(target, layout, TRANSFER_DST, 0, 0x1000),
            );
            (fx.clear)(cmd, target, TRANSFER_DST, &[0.0, 0.0, 0.0, 1.0], 1, &range);
        }
        for &i in &drawn {
            let Some(p) = self.panes[i].as_mut() else {
                continue;
            };
            let (w, h) = (p.frames.width, p.frames.height);
            unsafe {
                if !p.copied {
                    (fx.barrier)(
                        cmd,
                        0x1000,
                        0x1000,
                        0,
                        0,
                        0,
                        0,
                        0,
                        1,
                        &bar(p.image, p.layout, TRANSFER_DST, 0, 0x1000),
                    );
                    let region = BufferImageCopy::color_2d(0, 0, 0, w, h);
                    (fx.copy_to_image)(
                        cmd,
                        p.buffers[p.staged_buf].0,
                        p.image,
                        TRANSFER_DST,
                        1,
                        &region,
                    );
                    (fx.barrier)(
                        cmd,
                        0x1000,
                        0x1000,
                        0,
                        0,
                        0,
                        0,
                        0,
                        1,
                        &bar(p.image, TRANSFER_DST, TRANSFER_SRC, 0x1000, 0x800),
                    );
                    p.layout = TRANSFER_SRC;
                    p.copied = true;
                }
                let d = panes[i].dest;
                let (x0, y0) = (d.x.clamp(0, size.0 as i32), d.y.clamp(0, size.1 as i32));
                let x1 = d.x.saturating_add(d.width as i32).clamp(x0, size.0 as i32);
                let y1 = d.y.saturating_add(d.height as i32).clamp(y0, size.1 as i32);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                let uv = panes[i].uv;
                let sx0 = (uv[0].clamp(0.0, 1.0) * w as f32).round() as i32;
                let sy0 = (uv[1].clamp(0.0, 1.0) * h as f32).round() as i32;
                let sx1 = ((uv[2].clamp(0.0, 1.0) * w as f32).round() as i32)
                    .max(sx0 + 1)
                    .min(w as i32);
                let sy1 = ((uv[3].clamp(0.0, 1.0) * h as f32).round() as i32)
                    .max(sy0 + 1)
                    .min(h as i32);
                let blit: [i32; 20] = [
                    1, 0, 0, 1, sx0, sy0, 0, sx1, sy1, 1, 1, 0, 0, 1, x0, y0, 0, x1, y1, 1,
                ];
                (fx.blit)(
                    cmd,
                    p.image,
                    TRANSFER_SRC,
                    target,
                    TRANSFER_DST,
                    1,
                    &blit,
                    1,
                );
            }
        }
        unsafe {
            let to = if final_layout == PRESENT_SRC {
                0
            } else {
                0x800
            };
            (fx.barrier)(
                cmd,
                0x1000,
                0x1000 | 0x2000,
                0,
                0,
                0,
                0,
                0,
                1,
                &bar(target, TRANSFER_DST, final_layout, 0x1000, to),
            );
        }
        drawn
    }

    pub(super) fn destroy_overlay_stage(&self, stage: OverlayStage) {
        unsafe {
            (self.fx.destroy_buffer)(self.dev, stage.buffer, 0);
            (self.fx.free_mem)(self.dev, stage.memory, 0);
        }
    }

    fn ensure_overlay_stage(&mut self, slot: usize, size: (u32, u32)) -> bool {
        if self.overlay_stage[slot]
            .as_ref()
            .is_some_and(|s| s.size == size)
        {
            return true;
        }
        if self.overlay_stage[slot].is_some() {
            self.wait();
            if let Some(old) = self.overlay_stage[slot].take() {
                self.destroy_overlay_stage(old);
            }
        }
        let bytes = size.0 as usize * size.1 as usize * 4;
        let Some((buffer, memory, mapped)) = self.buffer(bytes, 0x1) else {
            return false;
        };
        self.overlay_stage[slot] = Some(OverlayStage {
            size,
            buffer,
            memory,
            mapped,
        });
        true
    }

    /// Ends the current slot's command buffer and submits it, after `wait` (0: nothing)
    /// and signalling `signal`, then advances to the next frame-in-flight slot.
    pub fn submit(&mut self, wait: u64, signal: u64) -> bool {
        let s = self.slot;
        let cmd = self.cmds[s];
        let fence = self.fences[s];
        // Wait at COLOR_ATTACHMENT_OUTPUT | TRANSFER so both render-pass and fallback paths wait cleanly.
        let stage = 0x400u32 | 0x1000u32;
        unsafe {
            (self.fx.end)(cmd);
            (self.fx.reset_fences)(self.dev, 1, &fence);
        }
        #[cfg(unix)]
        let si = {
            self.wait_sems_scratch.clear();
            self.wait_stages_scratch.clear();
            if wait != 0 {
                self.wait_sems_scratch.push(wait);
                self.wait_stages_scratch.push(stage);
            }
            for (sem, st) in self.pending_wait_sems.drain(..) {
                self.wait_sems_scratch.push(sem);
                self.wait_stages_scratch.push(st);
            }
            SubmitInfo {
                s_type: 4,
                next: 0,
                wait_count: self.wait_sems_scratch.len() as u32,
                waits: if self.wait_sems_scratch.is_empty() {
                    std::ptr::null()
                } else {
                    self.wait_sems_scratch.as_ptr()
                },
                stages: if self.wait_stages_scratch.is_empty() {
                    std::ptr::null()
                } else {
                    self.wait_stages_scratch.as_ptr()
                },
                cmd_count: 1,
                cmds: &cmd,
                signal_count: u32::from(signal != 0),
                signals: &signal,
            }
        };
        #[cfg(not(unix))]
        let si = SubmitInfo {
            s_type: 4,
            next: 0,
            wait_count: u32::from(wait != 0),
            waits: &wait,
            stages: &stage,
            cmd_count: 1,
            cmds: &cmd,
            signal_count: u32::from(signal != 0),
            signals: &signal,
        };
        let ok = unsafe { (self.fx.submit)(self.queue, 1, &si, fence) } == 0;
        self.in_flight[s] = ok;
        self.slot = (s + 1) % FRAMES;
        ok
    }
}

/// Computes `(dest_ndc, uv_rect)` push constants for `compositor.vert`.
///
/// When `y_flip` is `true` (bottom-up OpenGL DMA-BUF surface), vertically mirrors the
/// sampled source image without modifying the precompiled SPIR-V shaders by remapping
/// `uv_rect` to `[u0, 1 - v1, du, dv]` (keeping `du >= 0` and `dv >= 0` so `sample_cas`
/// neighbor clamping stays valid) and swapping the destination NDC axis corresponding
/// to source Y (`cull` is `VK_CULL_MODE_NONE`).
pub(super) fn pane_quad_push_rects(
    dest_ndc: [f32; 4],
    uv: [f32; 4],
    rotation: u8,
    y_flip: bool,
) -> ([f32; 4], [f32; 4]) {
    let u0 = uv[0].clamp(0.0, 1.0);
    let v0 = uv[1].clamp(0.0, 1.0);
    let u1 = uv[2].clamp(0.0, 1.0);
    let v1 = uv[3].clamp(0.0, 1.0);
    let du = (u1 - u0).clamp(0.0, 1.0);
    let dv = (v1 - v0).clamp(0.0, 1.0);
    if !y_flip {
        return (dest_ndc, [u0, v0, du, dv]);
    }
    let uv_rect = [u0, (1.0 - v1).clamp(0.0, 1.0), du, dv];
    let flipped_ndc = if (rotation & 3) % 2 == 1 {
        // 90° / 270° rotation: source vertical axis maps to screen X.
        [dest_ndc[2], dest_ndc[1], dest_ndc[0], dest_ndc[3]]
    } else {
        // 0° / 180° rotation: source vertical axis maps to screen Y.
        [dest_ndc[0], dest_ndc[3], dest_ndc[2], dest_ndc[1]]
    };
    (flipped_ndc, uv_rect)
}
