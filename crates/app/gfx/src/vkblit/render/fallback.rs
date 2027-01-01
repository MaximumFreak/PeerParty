//! Fallback `vkCmdBlitImage` / CPU compositor path and queue submission for `Blitter`.

use super::super::*;

impl Blitter {
    pub(super) fn alloc_pane_image(
        &mut self,
        i: usize,
        frames: &Arc<PixelFrames>,
        raw_info: Option<(u32, usize, u32)>,
    ) -> bool {
        let want_raw = raw_info.is_some();
        // Ensure neither in-flight frame is still referencing the old pane's buffers/image.
        if self.panes.get(i).is_some_and(Option::is_some) {
            let idle = self.wait_all_idle();
            if let Some(old) = self.panes.get_mut(i).and_then(Option::take) {
                if idle {
                    self.drop_pane(old);
                } else {
                    self.retired_panes.push(old);
                }
            }
        }
        let (w, h) = (frames.width, frames.height);
        let (vk_fmt, bpp, shader_mode, usage) = match raw_info {
            Some((fmt, bpp, mode)) => (fmt, bpp, mode, 0x2 | 0x4), // TRANSFER_DST | SAMPLED
            None => (B8G8R8A8_UNORM, 4, 0, 0x1 | 0x2),             // TRANSFER_SRC | TRANSFER_DST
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
        let Some(slot_pane) = self.panes.get_mut(i) else {
            if let Some(g) = self.gfx.as_ref() {
                g.free_image_set(self.dev, view, set);
            }
            // SAFETY: `image`, `image_mem`, and `buffers` were just created and never bound to any command buffer.
            unsafe {
                (self.fx.destroy_image)(self.dev, image, 0);
                (self.fx.free_mem)(self.dev, image_mem, 0);
                for (buf, mem, _) in buffers {
                    (self.fx.destroy_buffer)(self.dev, buf, 0);
                    (self.fx.free_mem)(self.dev, mem, 0);
                }
            }
            return false;
        };
        *slot_pane = Some(PaneImage {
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
        true
    }

    /// Fallback `vkCmdBlitImage` / CPU path if a driver cannot render into the target image.
    pub(super) fn record_fallback(&mut self, args: super::RecordFallbackArgs<'_>) {
        let super::RecordFallbackArgs {
            target,
            size,
            target_is_rgba,
            layout,
            final_layout,
            panes,
            valid_ov,
        } = args;
        self.target_history.retain(|(k, _)| k.0 != target);
        self.drawn_indices_scratch.clear();
        for (i, pane) in panes.iter().enumerate() {
            if let (Some(f), Some(t)) = (&pane.frames, pane.take)
                && pane.dest.width > 0
                && pane.dest.height > 0
                && self.stage(i, f, t, false)
            {
                self.drawn_indices_scratch.push(i);
            }
        }
        crate::frame_plan::sort_pane_order(&mut self.drawn_indices_scratch, |&i| {
            (panes.get(i).map_or(0, |p| p.z), i)
        });

        let slot = self.slot;
        let Some(&cmd) = self.cmds.get(slot) else {
            self.drawn_indices_scratch.clear();
            return;
        };
        let any_rotated = self
            .drawn_indices_scratch
            .iter()
            .any(|&i| panes.get(i).is_some_and(|p| (p.rotation & 3) != 0));
        let out_bytes = (size.0 as usize)
            .checked_mul(size.1 as usize)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n > 0);
        if (valid_ov.is_some() || any_rotated)
            && let Some(out_len) = out_bytes
            && self.ensure_overlay_stage(slot, size)
            && let Some(stage) = self.overlay_stage.get(slot).and_then(Option::as_ref)
        {
            let stage_ptr = stage.mapped;
            let stage_buf = stage.buffer;
            // SAFETY: `overlay_stage[slot]` is persistently mapped Vulkan memory (4-byte aligned)
            // for at least `out_len` bytes and its slot fence has signaled.
            unsafe {
                clear_fallback_bg(stage_ptr, out_len, &self.drawn_indices_scratch, panes, size)
            };
            // SAFETY: `overlay_stage[slot]` is persistently mapped for at least `size.0 * size.1 * 4` bytes and its slot fence has signaled.
            let dst = unsafe { std::slice::from_raw_parts_mut(stage_ptr, out_len) };
            let mut lut_scratch = std::mem::take(&mut self.cpu_lut_scratch);
            for &i in &self.drawn_indices_scratch {
                let (Some(p), Some(pane)) =
                    (self.panes.get(i).and_then(Option::as_ref), panes.get(i))
                else {
                    continue;
                };
                let Some(buf) = p.buffers.get(p.staged_buf) else {
                    continue;
                };
                let sw = p.frames.width as usize;
                let sh = p.frames.height as usize;
                let Some(src_len) = sw.checked_mul(sh).and_then(|n| n.checked_mul(4)) else {
                    continue;
                };
                // SAFETY: `p.buffers[p.staged_buf]` is persistently mapped for at least `src_len` bytes.
                let src = unsafe { std::slice::from_raw_parts(buf.2, src_len) };
                blit_bgra_cpu_with_scratch(
                    dst,
                    CpuBlitArgs {
                        src,
                        sw,
                        sh,
                        uv: pane.uv,
                        rotation: pane.rotation,
                        dw: size.0 as usize,
                        dh: size.1 as usize,
                        dest: pane.dest,
                    },
                    &mut lut_scratch,
                );
            }
            self.cpu_lut_scratch = lut_scratch;
            if let Some(ov) = valid_ov {
                blend_overlay_rgba_over_bgra(ov, dst, size.0 as usize, size.1 as usize);
            }
            if target_is_rgba {
                swizzle_bgra_to_rgba_in_place(dst);
            }

            let fx = &self.fx;
            // SAFETY: `cmd` is ready to record for `slot` and `target` / `stage_buf` remain valid until submission completes.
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
                    &image_barrier(target, layout, TRANSFER_DST, 0, 0x1000),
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
                    &image_barrier(target, TRANSFER_DST, final_layout, 0x1000, to),
                );
            }
            return;
        }

        let fx = &self.fx;
        let range: [u32; 5] = [1, 0, 1, 0, 1];
        // SAFETY: `cmd` is ready to record for `slot` and `target` is a valid image in `layout`.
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
                &image_barrier(target, layout, TRANSFER_DST, 0, 0x1000),
            );
            (fx.clear)(cmd, target, TRANSFER_DST, &[0.0, 0.0, 0.0, 1.0], 1, &range);
        }
        for idx in 0..self.drawn_indices_scratch.len() {
            let Some(&i) = self.drawn_indices_scratch.get(idx) else {
                continue;
            };
            let (Some(p), Some(pane)) =
                (self.panes.get_mut(i).and_then(Option::as_mut), panes.get(i))
            else {
                continue;
            };
            let Some(buf) = p.buffers.get(p.staged_buf) else {
                continue;
            };
            let (w, h) = (p.frames.width, p.frames.height);
            // SAFETY: `cmd` is recording and `p.image`, `p.buffers[p.staged_buf]`, and `target` are valid handles.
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
                        &image_barrier(p.image, p.layout, TRANSFER_DST, 0, 0x1000),
                    );
                    let region = BufferImageCopy::color_2d(0, 0, 0, w, h);
                    (fx.copy_to_image)(cmd, buf.0, p.image, TRANSFER_DST, 1, &region);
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
                        &image_barrier(p.image, TRANSFER_DST, TRANSFER_SRC, 0x1000, 0x800),
                    );
                    p.layout = TRANSFER_SRC;
                    p.copied = true;
                }
                let Some(clipped_dst) = crate::geometry::clamp_rect_to_bounds(pane.dest, size)
                else {
                    continue;
                };
                let Some([sx0, sy0, sx1, sy1]) =
                    clipped_blit_src_rect(pane.dest, clipped_dst, pane.uv, (w, h))
                else {
                    continue;
                };
                let [x0, y0, x1, y1] = clipped_dst.map(|v| v as i32);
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
        // SAFETY: `cmd` is recording and `target` is currently in `TRANSFER_DST`.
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
                &image_barrier(target, TRANSFER_DST, final_layout, 0x1000, to),
            );
        }
    }

    pub(in crate::vkblit) fn destroy_overlay_stage(&self, stage: OverlayStage) {
        // SAFETY: Callers wait for any in-flight command buffer referencing `stage` before freeing it on `self.dev`.
        unsafe {
            (self.fx.destroy_buffer)(self.dev, stage.buffer, 0);
            (self.fx.free_mem)(self.dev, stage.memory, 0);
        }
    }

    fn ensure_overlay_stage(&mut self, slot: usize, size: (u32, u32)) -> bool {
        if self
            .overlay_stage
            .get(slot)
            .and_then(Option::as_ref)
            .is_some_and(|s| s.size == size)
        {
            return true;
        }
        if self.overlay_stage.get(slot).is_some_and(Option::is_some) {
            if !self.wait_all_idle() {
                return false;
            }
            if let Some(old) = self.overlay_stage.get_mut(slot).and_then(Option::take) {
                self.destroy_overlay_stage(old);
            }
        }
        let Some(bytes) = (size.0 as usize)
            .checked_mul(size.1 as usize)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n > 0)
        else {
            return false;
        };
        let Some((buffer, memory, mapped)) = self.buffer(bytes, 0x1) else {
            return false;
        };
        if let Some(slot_stage) = self.overlay_stage.get_mut(slot) {
            *slot_stage = Some(OverlayStage {
                size,
                buffer,
                memory,
                mapped,
            });
            true
        } else {
            self.destroy_overlay_stage(OverlayStage {
                size,
                buffer,
                memory,
                mapped,
            });
            false
        }
    }

    /// Ends the current slot's command buffer and submits it, after `wait` (0: nothing)
    /// and signalling `signal`, then advances to the next frame-in-flight slot.
    pub fn submit(&mut self, wait: u64, signal: u64) -> bool {
        let s = self.slot;
        let (Some(&cmd), Some(&fence)) = (self.cmds.get(s), self.fences.get(s)) else {
            return false;
        };
        // Wait at COLOR_ATTACHMENT_OUTPUT | TRANSFER so both render-pass and fallback paths wait cleanly.
        let stage = 0x400u32 | 0x1000u32;
        // SAFETY: `cmd` is recording for `s` and `fence` is not currently pending on the GPU.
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
        // SAFETY: `self.queue`, `si` (and its semaphore/cmd slices), and `fence` are valid for this submission.
        let ok = unsafe { (self.fx.submit)(self.queue, 1, &si, fence) } == 0;
        #[cfg(unix)]
        if !ok {
            if let Some(sems) = self.slot_temp_sems.get_mut(s) {
                // Submit failed so the GPU never consumed these temporary SYNC_FD semaphores;
                // destroy rather than pool them because their temporary import state is indeterminate.
                for sem in sems.drain(..) {
                    // SAFETY: Submission failed so `sem` is unused on the GPU and must be destroyed.
                    unsafe { (self.fx.destroy_semaphore)(self.dev, sem, 0) };
                }
            }
            for dp in self.dmabuf_panes.iter_mut().flatten() {
                if dp.last_used_in_slot == Some(s) {
                    dp.last_used_in_slot = None;
                }
            }
        }
        if let Some(in_flight) = self.in_flight.get_mut(s) {
            *in_flight = ok;
        }
        self.slot = (s + 1) % FRAMES;
        ok
    }
}

/// Computes the proportionally clipped source rect `[sx0, sy0, sx1, sy1]` in pixels for a
/// `vkCmdBlitImage` fallback blit when `dest` has been clamped to `clipped_dst` against the
/// target bounds, preventing the source image from squashing into the visible slice.
pub(in crate::vkblit) fn clipped_blit_src_rect(
    dest: PaneRect,
    clipped_dst: [u32; 4],
    uv: [f32; 4],
    src_size: (u32, u32),
) -> Option<[i32; 4]> {
    let (w, h) = src_size;
    if w == 0 || h == 0 || dest.width == 0 || dest.height == 0 {
        return None;
    }
    let [x0, y0, x1, y1] = clipped_dst;
    let rw = dest.width as f32;
    let rh = dest.height as f32;
    let fx0 = ((x0 as f32 - dest.x as f32) / rw).clamp(0.0, 1.0);
    let fy0 = ((y0 as f32 - dest.y as f32) / rh).clamp(0.0, 1.0);
    let fx1 = ((x1 as f32 - dest.x as f32) / rw).clamp(0.0, 1.0);
    let fy1 = ((y1 as f32 - dest.y as f32) / rh).clamp(0.0, 1.0);

    let u0 = uv[0].clamp(0.0, 1.0);
    let v0 = uv[1].clamp(0.0, 1.0);
    let u1 = uv[2].clamp(u0, 1.0);
    let v1 = uv[3].clamp(v0, 1.0);

    let cu0 = u0 + fx0 * (u1 - u0);
    let cv0 = v0 + fy0 * (v1 - v0);
    let cu1 = u0 + fx1 * (u1 - u0);
    let cv1 = v0 + fy1 * (v1 - v0);

    let wi = i32::try_from(w).ok()?;
    let hi = i32::try_from(h).ok()?;
    let sx0 = ((cu0 * w as f32).round() as i32).clamp(0, wi - 1);
    let sy0 = ((cv0 * h as f32).round() as i32).clamp(0, hi - 1);
    let sx1 = ((cu1 * w as f32).round() as i32).clamp(sx0 + 1, wi);
    let sy1 = ((cv1 * h as f32).round() as i32).clamp(sy0 + 1, hi);
    Some([sx0, sy0, sx1, sy1])
}

/// Clears the persistently mapped fallback staging buffer to opaque black unless drawn panes
/// already cover the full output target.
///
/// # Safety
/// `stage_ptr` must be 4-byte aligned and valid for writes of `out_len` bytes with no concurrent
/// GPU access.
unsafe fn clear_fallback_bg(
    stage_ptr: *mut u8,
    out_len: usize,
    drawn: &[usize],
    panes: &[BlitPane],
    size: (u32, u32),
) {
    let skip_clear = crate::frame_plan::should_skip_clear(
        true,
        false,
        false,
        drawn.iter().filter_map(|&i| panes.get(i).map(|p| p.dest)),
        size,
    );
    if !skip_clear {
        // SAFETY: Caller guarantees `stage_ptr` is 4-byte aligned and writable for `out_len` bytes.
        let dst_u32 =
            unsafe { std::slice::from_raw_parts_mut(stage_ptr.cast::<u32>(), out_len / 4) };
        dst_u32.fill(u32::from_ne_bytes([0, 0, 0, 255]));
    }
}
