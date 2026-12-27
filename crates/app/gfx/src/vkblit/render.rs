//! Per-frame staging, GPU render pass recording, fallback blit path, and queue submit.

use super::*;
pub(super) use crate::frame_plan::{
    PaneSnapshot, PartialCompositeInput, PartialPlan, TargetHistory,
    pane_quad_rects as pane_quad_push_rects, should_skip_clear, should_use_pane_in_pass,
};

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
    crate::frame_plan::plan_partial_composite(
        prev,
        current,
        PartialCompositeInput {
            has_overlay,
            caller_layout,
            final_layout,
            preserved_layout: PRESENT_SRC,
            size,
        },
        dirty_flags,
    )
}

mod fallback;
#[cfg(test)]
pub(super) use fallback::clipped_blit_src_rect;

struct GpuPassTarget {
    target: u64,
    framebuffer: u64,
    size: (u32, u32),
    target_format: u32,
    layout: u32,
    final_layout: u32,
    passes: FormatPasses,
}

struct RecordGpuArgs<'a> {
    target: u64,
    size: (u32, u32),
    target_format: u32,
    layout: u32,
    final_layout: u32,
    panes: &'a [BlitPane],
    valid_ov: Option<&'a OverlayPixels>,
    overlay_rev: u64,
    egui_layer: Option<(
        &'a super::super::gpu_egui::EguiLayer,
        u64,
        &'a super::super::gpu_egui::EguiTextureCache,
    )>,
}

pub(super) struct RecordFallbackArgs<'a> {
    pub(super) target: u64,
    pub(super) size: (u32, u32),
    pub(super) target_is_rgba: bool,
    pub(super) layout: u32,
    pub(super) final_layout: u32,
    pub(super) panes: &'a [BlitPane],
    pub(super) valid_ov: Option<&'a OverlayPixels>,
}

/// Swapchain or offscreen target image parameters for a Vulkan blit/composite pass.
#[derive(Clone, Copy, Debug)]
pub struct BlitTarget {
    /// Target `VkImage` handle.
    pub target: u64,
    /// Target dimensions `(width, height)` in pixels.
    pub size: (u32, u32),
    /// Vulkan image format (`B8G8R8A8_UNORM` or `R8G8B8A8_UNORM`).
    pub format: u32,
    /// Whether the target image supports `COLOR_ATTACHMENT` for the GPU render pass.
    pub can_render_target: bool,
    /// Initial `VkImageLayout` of `target` before recording.
    pub layout: u32,
    /// Final `VkImageLayout` to leave `target` in after recording.
    pub final_layout: u32,
}

/// Optional premultiplied RGBA8 overlay and its monotonic revision for upload deduplication.
#[derive(Clone, Copy)]
pub struct OverlayBlit<'a> {
    /// Premultiplied RGBA8 overlay pixels to composite above all panes.
    pub pixels: Option<&'a OverlayPixels>,
    /// Monotonic revision key; unchanged revisions reuse the uploaded GPU texture.
    pub rev: u64,
}

impl Blitter {
    /// Stages pane `i`'s newest frame into the current slot's staging buffer (`self.slot`).
    /// When the full-GPU shader compositor is active, copies raw game pixels via `memcpy`
    /// with zero CPU pixel conversion or tone mapping.
    pub(super) fn stage(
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
                    // SAFETY: `image` and `image_mem` were just created and never bound to any command buffer.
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
            let Some(buffers) = (w as usize)
                .checked_mul(h as usize)
                .and_then(|n| n.checked_mul(bpp))
                .and_then(|n| self.alloc_staging_pair(n))
            else {
                if let Some(g) = self.gfx.as_ref() {
                    g.free_image_set(self.dev, view, set);
                }
                // SAFETY: `image` and `image_mem` were just created and never bound to any command buffer.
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
                let Some(row) = w.checked_mul(p.bpp) else {
                    return false;
                };
                let Some(total) = row.checked_mul(h) else {
                    return false;
                };
                let src = frames.slot(take.0);
                let stride = frames.stride as usize;
                if stride == row && src.len() >= total {
                    // SAFETY: `dst_ptr` maps a `w * h * p.bpp` staging buffer and `src.len() >= total`.
                    unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), dst_ptr, total) };
                } else {
                    for y in 0..h {
                        let Some(off) = y.checked_mul(stride) else {
                            return false;
                        };
                        let Some(end) = off.checked_add(row) else {
                            return false;
                        };
                        let Some(dst_off) = y.checked_mul(row) else {
                            return false;
                        };
                        if end <= src.len() {
                            // SAFETY: `end <= src.len()` and `dst_off + row <= w * h * p.bpp` for the mapped staging buffer.
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    src.as_ptr().add(off),
                                    dst_ptr.add(dst_off),
                                    row,
                                )
                            };
                        }
                    }
                }
            } else {
                let Some(dst_len) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else {
                    return false;
                };
                // SAFETY: `dst_ptr` maps a `w * h * 4` host-visible staging buffer not in flight for `slot`.
                let dst = unsafe { std::slice::from_raw_parts_mut(dst_ptr, dst_len) };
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
                // SAFETY: `image` and `image_mem` were just created and are not referenced by any command buffer.
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, image_mem, 0);
                }
                return None;
            };
            let Some(buffers) = (ov.width as usize)
                .checked_mul(ov.height as usize)
                .and_then(|n| n.checked_mul(4))
                .filter(|&n| n > 0)
                .and_then(|n| self.alloc_staging_pair(n))
            else {
                if let Some(g) = self.gfx.as_ref() {
                    g.free_image_set(self.dev, view, set);
                }
                // SAFETY: `image` and `image_mem` were just created and are not referenced by any command buffer.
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
        let need_upload =
            overlay_key.0 == 0 || o.uploaded_key != overlay_key || o.layout == UNDEFINED;
        if need_upload {
            let bytes = (ov.width as usize)
                .checked_mul(ov.height as usize)
                .and_then(|n| n.checked_mul(4))
                .filter(|&n| n > 0)?;
            // SAFETY: `ov.rgba` is validated by the caller to contain at least `bytes` and `o.buffers[slot]` is mapped for `bytes`.
            unsafe { std::ptr::copy_nonoverlapping(ov.rgba.as_ptr(), o.buffers[slot].2, bytes) };
            o.uploaded_key = overlay_key;
        }
        Some((o.set, need_upload))
    }

    /// Records into the current slot's command buffer: `target` (BGRA8, `size`, in `layout`)
    /// cleared black, each pane composited with UV crop, Z-order, rotation, and tone mapping,
    /// and the target left in `final_layout`. Returns the panes drawn.
    pub fn record(
        &mut self,
        target: u64,
        size: (u32, u32),
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
    ) -> Vec<usize> {
        self.record_with_overlay(
            BlitTarget {
                target,
                size,
                format: B8G8R8A8_UNORM,
                can_render_target: true,
                layout,
                final_layout,
            },
            panes,
            None,
        )
    }

    /// Same as `record`, plus optional premultiplied RGBA8 UI overlay (`OverlayPixels`)
    /// alpha-composited on top of all panes (enabling Layout Studio & Overlay on Linux/SteamOS).
    /// When `target.format` is `R8G8B8A8_UNORM`, uses `R8G8B8A8_UNORM` on the GPU path and
    /// swizzles the CPU staging buffer from BGRA to RGBA before `vkCmdCopyBufferToImage`
    /// on the fallback path.
    pub fn record_with_overlay(
        &mut self,
        target: BlitTarget,
        panes: &[BlitPane],
        overlay: Option<&OverlayPixels>,
    ) -> Vec<usize> {
        self.record_with_overlay_fmt(
            target,
            panes,
            OverlayBlit {
                pixels: overlay,
                rev: 0,
            },
        )
    }

    /// Full-control entry point used by `x11.rs` / `wayland.rs`: specifies the swapchain's
    /// [`BlitTarget`] and [`OverlayBlit`] so static overlays never re-upload across game frames.
    pub fn record_with_overlay_fmt(
        &mut self,
        target: BlitTarget,
        panes: &[BlitPane],
        overlay: OverlayBlit<'_>,
    ) -> Vec<usize> {
        self.record_with_egui_fmt(target, panes, overlay, None)
    }

    /// Same as `record_with_overlay_fmt`, plus an optional native GPU `egui` UI layer
    /// `(layer, layer_rev, tex_cache)` rendered directly inside the Vulkan render pass
    /// without CPU software rasterization or full-screen texture uploads.
    pub fn record_with_egui_fmt(
        &mut self,
        target: BlitTarget,
        panes: &[BlitPane],
        overlay: OverlayBlit<'_>,
        egui_layer: Option<(
            &super::super::gpu_egui::EguiLayer,
            u64,
            &super::super::gpu_egui::EguiTextureCache,
        )>,
    ) -> Vec<usize> {
        let BlitTarget {
            target,
            size,
            format: target_format,
            can_render_target,
            layout,
            final_layout,
        } = target;
        let OverlayBlit {
            pixels: overlay,
            rev: overlay_rev,
        } = overlay;
        let valid_ov = overlay.filter(|ov| {
            ov.width > 0
                && ov.height > 0
                && (ov.width as usize)
                    .checked_mul(ov.height as usize)
                    .and_then(|n| n.checked_mul(4))
                    .is_some_and(|need| need > 0 && ov.rgba.len() >= need)
        });
        let use_gpu = can_render_target && size.0 > 0 && size.1 > 0 && self.gfx.is_some();

        if use_gpu
            && let Some(drawn) = self.record_gpu(RecordGpuArgs {
                target,
                size,
                target_format,
                layout,
                final_layout,
                panes,
                valid_ov,
                overlay_rev,
                egui_layer,
            })
        {
            return drawn;
        }
        self.record_fallback(RecordFallbackArgs {
            target,
            size,
            target_is_rgba: target_format == R8G8B8A8_UNORM,
            layout,
            final_layout,
            panes,
            valid_ov,
        })
    }

    fn record_gpu(&mut self, args: RecordGpuArgs<'_>) -> Option<Vec<usize>> {
        let RecordGpuArgs {
            target,
            size,
            target_format,
            layout,
            final_layout,
            panes,
            valid_ov,
            overlay_rev,
            egui_layer,
        } = args;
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

        self.prepare_gpu_panes(panes);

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

        let ov_upload = ov_staged.is_some_and(|(_, u)| u);
        self.record_gpu_uploads(partial_plan, ov_upload);
        if egui_ready {
            let slot = self.slot;
            self.record_egui_uploads(self.cmds[slot], slot);
        }
        if partial_plan != PartialPlan::SkipPass {
            let pass_target = GpuPassTarget {
                target,
                framebuffer,
                size,
                target_format,
                layout,
                final_layout,
                passes,
            };
            let ov_draw = ov_staged.and_then(|(ov_set, _)| valid_ov.map(|ov| (ov_set, ov)));
            self.record_gpu_render_pass(&pass_target, panes, partial_plan, ov_draw, egui_ready);
        }
        let hist = self.target_history.entry(target_key).or_default();
        hist.panes.clone_from(&self.pane_snapshots_scratch);
        hist.had_overlay = has_overlay;
        hist.final_layout = final_layout;
        Some(self.drawn_scratch.iter().map(|&(i, _)| i).collect())
    }

    fn prepare_gpu_panes(&mut self, panes: &[BlitPane]) {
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
        crate::frame_plan::sort_pane_order(&mut self.drawn_scratch, |&(i, _)| (panes[i].z, i));

        self.pane_snapshots_scratch.clear();
        let mut keep_len = 0usize;
        for idx in 0..self.drawn_scratch.len() {
            let (i, is_dmabuf) = self.drawn_scratch[idx];
            if let Some((source_key, content_seq, src_size, shader_mode, y_flip)) =
                self.snapshot_meta_for(i, is_dmabuf)
            {
                let pane = &panes[i];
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
    }

    #[expect(
        clippy::type_complexity,
        reason = "internal tuple carries (source_key, gen, size, fmt, is_dmabuf) directly into cache lookup"
    )]
    fn snapshot_meta_for(
        &self,
        i: usize,
        is_dmabuf: bool,
    ) -> Option<(u64, u64, (u32, u32), u32, bool)> {
        #[cfg(unix)]
        if is_dmabuf {
            return self.dmabuf_panes[i].as_ref().and_then(|dp| {
                let cur = dp.current_slot?;
                dp.slots.get(cur)?;
                let source_key = (Arc::as_ptr(&dp.receiver) as usize as u64)
                    .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                    ^ dp.surface_epoch.wrapping_mul(0xbf58_476d_1ce4_e5b9)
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
            });
        }
        #[cfg(not(unix))]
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
    }

    fn pane_draw_binding(&self, i: usize, is_dmabuf: bool) -> Option<(u64, (u32, u32), u32, bool)> {
        #[cfg(unix)]
        if is_dmabuf {
            let dp = self.dmabuf_panes[i].as_ref()?;
            let cur = dp.current_slot?;
            let slot_img = dp.slots.get(cur)?;
            return Some((
                slot_img.set,
                (dp.width, dp.height),
                dp.shader_mode,
                dp.y_flip,
            ));
        }
        #[cfg(not(unix))]
        let _ = is_dmabuf;
        let p = self.panes[i].as_ref()?;
        Some((
            p.set,
            (p.frames.width, p.frames.height),
            p.shader_mode,
            false,
        ))
    }

    fn record_gpu_uploads(&mut self, partial_plan: PartialPlan, ov_upload: bool) {
        let slot = self.slot;
        let cmd = self.cmds[slot];

        // 1. Batch pre-upload barriers (UNDEFINED / SHADER_READ -> TRANSFER_DST).
        self.barriers_scratch.clear();
        for &(i, is_dmabuf) in &self.drawn_scratch {
            if !is_dmabuf
                && let Some(p) = self.panes[i].as_ref()
                && !p.copied
            {
                let src_acc = if p.layout == SHADER_READ { 0x20 } else { 0 };
                self.barriers_scratch.push(image_barrier(
                    p.image,
                    p.layout,
                    TRANSFER_DST,
                    src_acc,
                    0x1000,
                ));
            }
        }
        if ov_upload && let Some(o) = self.gfx.as_ref().and_then(|g| g.overlay.as_ref()) {
            let src_acc = if o.layout == SHADER_READ { 0x20 } else { 0 };
            self.barriers_scratch.push(image_barrier(
                o.image,
                o.layout,
                TRANSFER_DST,
                src_acc,
                0x1000,
            ));
        }

        // SAFETY: Command buffer `cmd` belongs to the current waited slot; all barriers, copies, and image/buffer handles are valid for this recording.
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
                    let pane_will_draw =
                        should_use_pane_in_pass(partial_plan, &self.dirty_flags_scratch, k);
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
                    self.barriers_scratch.push(image_barrier(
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
                self.barriers_scratch.push(image_barrier(
                    o.image,
                    TRANSFER_DST,
                    SHADER_READ,
                    0x1000,
                    0x20,
                ));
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
    }

    fn record_gpu_render_pass(
        &mut self,
        pass_target: &GpuPassTarget,
        panes: &[BlitPane],
        partial_plan: PartialPlan,
        ov_draw: Option<(u64, &OverlayPixels)>,
        egui_ready: bool,
    ) {
        let slot = self.slot;
        let cmd = self.cmds[slot];
        let size = pass_target.size;
        let (active_pass, use_clear, render_area, att_dst_acc) = match partial_plan {
            PartialPlan::Partial { dirty_area } => (
                pass_target.passes.load_pass,
                false,
                dirty_area,
                0x80 | 0x100, // COLOR_ATTACHMENT_READ | COLOR_ATTACHMENT_WRITE
            ),
            PartialPlan::Full => {
                let skip_clear = should_skip_clear(
                    true,
                    false,
                    false,
                    self.pane_snapshots_scratch.iter().map(|s| s.dest),
                    size,
                );
                (
                    if skip_clear {
                        pass_target.passes.dont_care_pass
                    } else {
                        pass_target.passes.clear_pass
                    },
                    !skip_clear,
                    [0, 0, size.0, size.1],
                    0x100, // COLOR_ATTACHMENT_WRITE
                )
            }
            PartialPlan::SkipPass => return,
        };
        // SAFETY: Command buffer `cmd` is currently recording; `pass_target` handles and `render_area` are valid for this render pass.
        unsafe {
            // 3. Transition target into COLOR_ATTACHMENT_OPTIMAL and run one render pass.
            let to_att = image_barrier(
                pass_target.target,
                pass_target.layout,
                COLOR_ATTACHMENT,
                0,
                att_dst_acc,
            );
            (self.fx.barrier)(cmd, 0x400 | 0x1, 0x400, 0, 0, 0, 0, 0, 1, &to_att);

            let Some(g) = self.gfx.as_ref() else {
                return;
            };
            let clear = [0.0f32, 0.0, 0.0, 1.0];
            let pb = PassBegin {
                s_type: 43,
                next: 0,
                pass: active_pass,
                framebuffer: pass_target.framebuffer,
                area: render_area,
                clear_count: u32::from(use_clear),
                clears: if use_clear { &clear } else { std::ptr::null() },
            };
            (g.f.begin_pass)(cmd, &pb, 0);
            let vp: [f32; 6] = [0.0, 0.0, size.0 as f32, size.1 as f32, 0.0, 1.0];
            (g.f.set_viewport)(cmd, 0, 1, &vp);
            (g.f.set_scissor)(cmd, 0, 1, &render_area);

            self.record_gpu_pane_draws(cmd, g, pass_target, panes, partial_plan);
            if let Some((ov_set, ov)) = ov_draw {
                Self::record_gpu_overlay_draw(cmd, g, pass_target, ov_set, ov);
            }
        }
        if egui_ready {
            self.record_egui_draw(
                cmd,
                slot,
                pass_target.target_format,
                pass_target.passes.clear_pass,
                size,
            );
        }
        // SAFETY: Matches the active render pass begun above on `cmd` and transitions `pass_target.target` to `final_layout`.
        unsafe {
            let Some(g) = self.gfx.as_ref() else {
                return;
            };
            (g.f.end_pass)(cmd);

            // 4. Transition target out to `final_layout` (PRESENT_SRC or TRANSFER_SRC).
            let (dst_stage, dst_acc) = if pass_target.final_layout == PRESENT_SRC {
                (0x2000, 0)
            } else {
                (0x1000, 0x800)
            };
            let to_final = image_barrier(
                pass_target.target,
                COLOR_ATTACHMENT,
                pass_target.final_layout,
                0x100,
                dst_acc,
            );
            (self.fx.barrier)(cmd, 0x400, dst_stage, 0, 0, 0, 0, 0, 1, &to_final);
        }
    }

    /// # Safety
    ///
    /// `cmd` must be an actively recording command buffer with a compatible render pass begun
    /// for `pass_target`, and `g` must belong to `self.dev`.
    unsafe fn record_gpu_pane_draws(
        &self,
        cmd: usize,
        g: &Gfx,
        pass_target: &GpuPassTarget,
        panes: &[BlitPane],
        partial_plan: PartialPlan,
    ) {
        if self.drawn_scratch.is_empty() {
            return;
        }
        // SAFETY: Caller guarantees `cmd` is inside a compatible render pass for `pass_target.passes.opaque_pipe`.
        unsafe { (g.f.bind_pipeline)(cmd, 0, pass_target.passes.opaque_pipe) };
        for (k, &(i, is_dmabuf)) in self.drawn_scratch.iter().enumerate() {
            if !should_use_pane_in_pass(partial_plan, &self.dirty_flags_scratch, k) {
                continue;
            }
            let Some((desc_set, src_size, shader_mode, y_flip)) =
                self.pane_draw_binding(i, is_dmabuf)
            else {
                continue;
            };
            let d = panes[i].dest;
            let raw_ndc = crate::frame_plan::pane_dest_ndc(d, pass_target.size);
            let uv = panes[i].uv;
            let (dest_ndc, uv_rect) = pane_quad_push_rects(raw_ndc, uv, panes[i].rotation, y_flip);
            let src_inv = crate::frame_plan::texel_step(src_size);
            let sharpen =
                cas_strength_for_pane(uv, src_size, d, panes[i].sharpen, panes[i].rotation);
            let push = Push {
                dest_ndc,
                uv_rect,
                src_inv,
                sharpen,
                mode: shader_mode,
                rotation: u32::from(panes[i].rotation & 3),
            };
            // SAFETY: `desc_set` and `push` match `g.pipeline_layout` and `cmd` is inside the active render pass.
            unsafe {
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
    }

    /// # Safety
    ///
    /// `cmd` must be an actively recording command buffer with a compatible render pass begun
    /// for `pass_target`, `g` must belong to the active device, and `ov_set` must be a valid
    /// sampled-image descriptor set for `ov`.
    unsafe fn record_gpu_overlay_draw(
        cmd: usize,
        g: &Gfx,
        pass_target: &GpuPassTarget,
        ov_set: u64,
        ov: &OverlayPixels,
    ) {
        // Draw overlay at 1:1 pixels anchored at top-left (matching legacy CPU blend).
        let dest_ndc = crate::frame_plan::pane_dest_ndc(
            PaneRect {
                x: 0,
                y: 0,
                width: ov.width,
                height: ov.height,
            },
            pass_target.size,
        );
        let push = Push {
            dest_ndc,
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            src_inv: [0.0, 0.0],
            sharpen: 0.0,
            mode: 3,
            rotation: 0,
        };
        // SAFETY: Caller guarantees `cmd` is inside a compatible render pass and `ov_set` is valid for `g.pipeline_layout`.
        unsafe {
            (g.f.bind_pipeline)(cmd, 0, pass_target.passes.blend_pipe);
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
}
