//! Shared Linux Vulkan compositor frame-loop helpers used by both the Wayland and
//! X11/Gamescope compositor backends (`wayland.rs` and `x11/event_loop.rs`).

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN};
use peerparty_protocol::session::PaneRect;

use crate::x11::{
    OUT_OF_DATE, PresentInfo, SUBOPTIMAL, Shared, Swap, SwapFns, Want, effective_egui_layer,
    effective_overlay, lock, pane_became_live, present_mode_name, should_detach_old_ring,
};
use peerparty_gfx::gpu_egui::{EguiLayer, EguiTextureCache};
use peerparty_gfx::vkblit::{
    BlitPane, BlitTarget, Blitter, OverlayBlit, OverlayPixels, PRESENT_SRC, UNDEFINED,
};

mod pacing;
#[cfg(test)]
mod tests;

use pacing::{
    CoalesceAction, FrameCoalescer, PaceAction, PaceTimer, PollSummary, idle_poll_timeout_ms,
    next_present_timestamp, pace_action,
};
#[cfg(test)]
use pacing::{coalesce_skew_window, late_latch_window, pace_action_at};

/// Samples up to 64 evenly-spaced BGRA/RGBA pixels to check whether a captured frame
/// contains any non-black RGB content (diagnostic-only, called once per surface set).
pub(super) fn sample_frame_nonblack(data: &[u8]) -> bool {
    let pixels = data.len() / 4;
    if pixels == 0 {
        return false;
    }
    let step = (pixels / 64).max(1);
    let mut idx = 0usize;
    while idx < pixels {
        let off = idx * 4;
        if let Some(&[r, g, b]) = data.get(off..off + 3)
            && (r != 0 || g != 0 || b != 0)
        {
            return true;
        }
        idx += step;
    }
    false
}

/// Synchronizes `shared.want` into the compositor's local `wants` list, detaching
/// superseded `RingHeader`s and resetting per-pane blit/DMA-BUF tracking.
/// Returns `true` when the want revision changed.
pub(super) fn sync_wants(
    shared: &Shared,
    seen: &mut u64,
    wants: &mut Vec<Want>,
    takes: &mut Vec<Option<(usize, u32)>>,
    dmabuf_seqs: &mut Vec<u64>,
    blitter: &mut Blitter,
) -> bool {
    if shared.want_rev.load(Ordering::Acquire) == *seen {
        return false;
    }
    let w = lock(&shared.want);
    *seen = shared.want_rev.load(Ordering::Acquire);
    for (i, (old, new)) in wants.iter().zip(w.1.iter()).enumerate() {
        let same = match (&old.frames, &new.frames) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same_dmabuf = match (&old.dmabuf, &new.dmabuf) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same || !same_dmabuf {
            if let Some(t) = takes.get_mut(i) {
                *t = None;
            }
            if let Some(s) = dmabuf_seqs.get_mut(i) {
                *s = 0;
            }
            blitter.forget(i);
        }
        let new_has_source = new.frames.is_some() || new.dmabuf.is_some();
        if should_detach_old_ring(
            old.preview,
            new.preview,
            same && same_dmabuf,
            new_has_source,
        ) && let Some(r) = &old.ring
        {
            r.header().set_flag(FLAG_COMPOSITOR_LIVE, false);
            r.header().set_flag(FLAG_HIDDEN, false);
            r.header().stop_reading();
            r.signal_pace();
        }
    }
    let still_owned = |ring: &Arc<peerparty_gfx::ring::RingBlock>| {
        w.1.iter()
            .any(|x| !x.preview && x.ring.as_ref().is_some_and(|r| Arc::ptr_eq(r, ring)))
    };
    for (i, old) in wants.iter().enumerate().skip(w.1.len()) {
        blitter.forget(i);
        if !old.preview
            && let Some(r) = &old.ring
            && !still_owned(r)
        {
            r.header().set_flag(FLAG_COMPOSITOR_LIVE, false);
            r.header().set_flag(FLAG_HIDDEN, false);
            r.header().stop_reading();
            r.signal_pace();
        }
    }
    *wants = w.1.clone();
    let host_caps = blitter.host_dmabuf_caps_ref();
    for want in wants.iter() {
        if let Some(dmabuf) = &want.dmabuf {
            dmabuf.set_host_caps_ref(host_caps);
        }
    }
    takes.resize(wants.len(), None);
    dmabuf_seqs.resize(wants.len(), 0);
    true
}

/// Updates `RingHeader` live/hidden pacing flags, polls DMA-BUF & ring-buffer sources
/// for newly published frames, and refreshes `live_buf`.
pub(super) fn poll_sources(
    shared: &Shared,
    wants: &[Want],
    takes: &mut [Option<(usize, u32)>],
    dmabuf_seqs: &mut [u64],
    live_buf: &mut Vec<bool>,
) -> PollSummary {
    let mut summary = PollSummary::default();
    let any_visible = shared.session_any_visible.load(Ordering::Acquire)
        || wants.iter().any(|w| w.dest.width > 0 && w.dest.height > 0);
    for (i, want) in wants.iter().enumerate() {
        let visible = want.dest.width > 0 && want.dest.height > 0;
        let has_dmabuf_surface = want.dmabuf.as_ref().is_some_and(|d| d.has_surface());
        if !want.preview
            && let Some(ring) = &want.ring
        {
            let live_now = want.frames.is_some() || has_dmabuf_surface;
            let hidden_now = any_visible && !visible;
            let was_live = ring.header().set_flag(FLAG_COMPOSITOR_LIVE, live_now);
            let was_hidden = ring.header().set_flag(FLAG_HIDDEN, hidden_now);
            if (was_live && !live_now) || (was_hidden && !hidden_now) {
                ring.signal_pace();
            }
        }
        if visible {
            let mut pane_fresh = false;
            if let Some(dmabuf) = &want.dmabuf {
                let seq = dmabuf.latest_seq();
                if let Some(slot) = dmabuf_seqs.get_mut(i)
                    && seq != *slot
                {
                    *slot = seq;
                    pane_fresh = true;
                }
            }
            if let (Some(frames), Some(ring)) = (&want.frames, &want.ring) {
                let frame = if want.preview {
                    ring.header().peek_published(frames.generation)
                } else {
                    ring.header().take(frames.generation)
                };
                if let Some(p) = frame
                    && let Some(t_slot) = takes.get_mut(i)
                {
                    if *t_slot != Some((p.slot, p.seq)) {
                        pane_fresh = true;
                    }
                    *t_slot = Some((p.slot, p.seq));
                }
            }
            if pane_fresh {
                summary.any_fresh = true;
                if i < 64 {
                    summary.fresh_mask |= 1u64 << i;
                }
            }
        }
    }
    live_buf.clear();
    for (i, (w, t)) in wants.iter().zip(takes.iter()).enumerate() {
        let has_dmabuf = w.dmabuf.as_ref().is_some_and(|d| d.has_surface());
        let has_imported_dmabuf = has_dmabuf && w.dmabuf.as_ref().is_some_and(|d| d.is_imported());
        let is_live = (w.frames.is_some() && t.is_some())
            || (has_dmabuf && dmabuf_seqs.get(i).copied().unwrap_or(0) > 0);
        live_buf.push(is_live);
        if (w.frames.is_some() || has_dmabuf) && w.dest.width > 0 && w.dest.height > 0 {
            summary.any_visible_source = true;
            if i < 64 {
                summary.visible_source_mask |= 1u64 << i;
            }
            if w.frames.is_some() && !has_imported_dmabuf {
                summary.any_visible_shm = true;
            }
        }
    }
    summary
}

fn sync_opt_arc<T>(dst: &mut Option<Arc<T>>, src: &Option<Arc<T>>) {
    let same = match (dst.as_ref(), src.as_ref()) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    if !same {
        *dst = src.clone();
    }
}

/// Fills `panes_buf` with `BlitPane` descriptors in place, avoiding per-frame
/// `Arc` clone/drop churn when `frames` and `dmabuf` identities are unchanged.
pub(super) fn build_blit_panes(
    wants: &[Want],
    takes: &[Option<(usize, u32)>],
    cur_stage: Option<((u32, u32), [f32; 4])>,
    cur_upscale: bool,
    panes_buf: &mut Vec<BlitPane>,
) {
    let len = wants.len().min(takes.len());
    panes_buf.truncate(len);
    for (i, (w, t)) in wants.iter().zip(takes.iter()).enumerate() {
        let dest = if let Some(((sw, sh), [rx, ry, rw, rh])) = cur_stage {
            let sx = rw.max(1.0) / sw.max(1) as f32;
            let sy = rh.max(1.0) / sh.max(1) as f32;
            let x0 = (rx + w.dest.x as f32 * sx).round();
            let y0 = (ry + w.dest.y as f32 * sy).round();
            let x1 = (rx + (w.dest.x as f32 + w.dest.width as f32) * sx).round();
            let y1 = (ry + (w.dest.y as f32 + w.dest.height as f32) * sy).round();
            PaneRect {
                x: x0 as i32,
                y: y0 as i32,
                width: (x1 - x0).max(0.0) as u32,
                height: (y1 - y0).max(0.0) as u32,
            }
        } else {
            w.dest
        };
        if let Some(slot) = panes_buf.get_mut(i) {
            slot.dest = dest;
            slot.uv = w.uv;
            slot.z = w.z;
            slot.rotation = w.rotation;
            slot.sharpen = cur_upscale;
            slot.take = *t;
            sync_opt_arc(&mut slot.frames, &w.frames);
            sync_opt_arc(&mut slot.dmabuf, &w.dmabuf);
        } else {
            panes_buf.push(BlitPane {
                dest,
                uv: w.uv,
                z: w.z,
                rotation: w.rotation,
                sharpen: cur_upscale,
                frames: w.frames.clone(),
                take: *t,
                dmabuf: w.dmabuf.clone(),
            });
        }
    }
}

/// Inputs for logging first-frame diagnostics and marking presented ring slots.
pub(super) struct FinishDrawnArgs<'a> {
    pub backend: &'a str,
    pub monitor: usize,
    pub wants: &'a [Want],
    pub takes: &'a [Option<(usize, u32)>],
    pub panes_buf: &'a [BlitPane],
    pub logged_frame_gen: &'a mut Vec<Option<u32>>,
    pub swap: Option<&'a Swap>,
}

/// Logs first-frame non-black diagnostics once per surface set and marks non-preview
/// `RingHeader`s as presented for every pane in `drawn`.
pub(super) fn finish_drawn_panes(
    drawn: impl IntoIterator<Item = usize>,
    args: FinishDrawnArgs<'_>,
) {
    let FinishDrawnArgs {
        backend,
        monitor,
        wants,
        takes,
        panes_buf,
        logged_frame_gen,
        swap,
    } = args;
    for i in drawn {
        if let (Some(frames), Some((slot, _))) = (
            wants.get(i).and_then(|w| w.frames.as_ref()),
            takes.get(i).copied().flatten(),
        ) {
            if logged_frame_gen.len() <= i {
                logged_frame_gen.resize(i + 1, None);
            }
            if let Some(log_slot) = logged_frame_gen.get_mut(i)
                && *log_slot != Some(frames.generation)
            {
                *log_slot = Some(frames.generation);
                let nonblack = sample_frame_nonblack(frames.slot(slot));
                let mode_name = swap.map_or("NONE", |s| present_mode_name(s.present_mode));
                let (dst_w, dst_h) = panes_buf
                    .get(i)
                    .map_or((0, 0), |p| (p.dest.width, p.dest.height));
                peerparty_rt::logging::shell_note(&format!(
                    "{backend}: mon {monitor} first frame pane={} set={} src={}x{} dst={}x{} nonblack={nonblack} mode={mode_name}",
                    i + 1,
                    frames.generation,
                    frames.width,
                    frames.height,
                    dst_w,
                    dst_h,
                ));
            }
        }
    }
    for (i, w) in wants.iter().enumerate() {
        let has_frame = takes.get(i).copied().flatten().is_some()
            || w.dmabuf.as_ref().is_some_and(|d| d.has_surface());
        if has_frame
            && !w.preview
            && w.dest.width > 0
            && w.dest.height > 0
            && let Some(ring) = &w.ring
        {
            ring.header().presented();
            ring.signal_pace();
        }
    }
}

/// Clears compositor live/hidden flags and stops reading on every non-preview ring
/// during compositor shutdown.
pub(super) fn detach_all_rings(wants: &[Want]) {
    for w in wants {
        if !w.preview
            && let Some(r) = &w.ring
        {
            r.header().set_flag(FLAG_COMPOSITOR_LIVE, false);
            r.header().set_flag(FLAG_HIDDEN, false);
            r.header().stop_reading();
            r.signal_pace();
        }
    }
}

/// Shared Vulkan compositor frame-loop state and present step used by both X11 and
/// native Wayland backends.
pub(super) struct PresentLoop {
    wants: Vec<Want>,
    seen: u64,
    overlay_stage_seen: u64,
    toast_state_seen: u64,
    ov_seen: u64,
    egui_seen: u64,
    egui_toast_seen: u64,
    toast_seen: u64,
    stage_seen: u64,
    cur_overlay: Option<Arc<OverlayPixels>>,
    cur_egui: Option<Arc<EguiLayer>>,
    egui_tex_cache: EguiTextureCache,
    cur_egui_toast: Option<Arc<EguiLayer>>,
    egui_toast_tex_cache: EguiTextureCache,
    cur_toast: Option<Arc<OverlayPixels>>,
    cur_stage: Option<((u32, u32), [f32; 4])>,
    takes: Vec<Option<(usize, u32)>>,
    dmabuf_seqs: Vec<u64>,
    live_buf: Vec<bool>,
    last_live: Vec<bool>,
    logged_frame_gen: Vec<Option<u32>>,
    panes_buf: Vec<BlitPane>,
    last_frame_at: Instant,
    pub dirty: bool,
    pub last_present: Option<Instant>,
    coalescer: FrameCoalescer,
    pace_timer: PaceTimer,
}

impl PresentLoop {
    pub(super) fn new() -> Self {
        Self {
            wants: Vec::new(),
            seen: u64::MAX,
            overlay_stage_seen: u64::MAX,
            toast_state_seen: u64::MAX,
            ov_seen: 0,
            egui_seen: 0,
            egui_toast_seen: 0,
            toast_seen: 0,
            stage_seen: 0,
            cur_overlay: None,
            cur_egui: None,
            egui_tex_cache: EguiTextureCache::default(),
            cur_egui_toast: None,
            egui_toast_tex_cache: EguiTextureCache::default(),
            cur_toast: None,
            cur_stage: None,
            takes: Vec::new(),
            dmabuf_seqs: Vec::new(),
            live_buf: Vec::new(),
            last_live: Vec::new(),
            logged_frame_gen: Vec::new(),
            panes_buf: Vec::new(),
            last_frame_at: Instant::now(),
            dirty: true,
            last_present: None,
            coalescer: FrameCoalescer::new(),
            pace_timer: PaceTimer::new(),
        }
    }

    pub(super) fn overlay_open(&self) -> bool {
        self.cur_overlay.is_some() || self.cur_egui.is_some()
    }

    /// Synchronizes overlay, GPU egui, toast, and stage state from `shared`.
    /// Returns `true` if a full overlay/shell layer just opened (was previously closed).
    pub(super) fn sync_overlays(&mut self, shared: &Shared) -> bool {
        let mut shell_opened = false;
        if shared.overlay_stage_rev.load(Ordering::Acquire) != self.overlay_stage_seen {
            let (ov_update, egui_deltas, egui_next, stage_update) = {
                let mut os = lock(&shared.overlay_stage);
                self.overlay_stage_seen = shared.overlay_stage_rev.load(Ordering::Acquire);
                let ov_update = if os.overlay.0 != self.ov_seen {
                    self.ov_seen = os.overlay.0;
                    Some(os.overlay.1.clone())
                } else {
                    None
                };
                let egui_deltas = std::mem::take(&mut os.egui_overlay.deltas);
                let egui_next = if os.egui_overlay.rev != self.egui_seen {
                    self.egui_seen = os.egui_overlay.rev;
                    Some(os.egui_overlay.layer.clone())
                } else {
                    None
                };
                let stage_update = if os.stage.0 != self.stage_seen {
                    self.stage_seen = os.stage.0;
                    Some(os.stage.1)
                } else {
                    None
                };
                (ov_update, egui_deltas, egui_next, stage_update)
            };
            if let Some(ov) = ov_update {
                if self.cur_overlay.is_none() && self.cur_egui.is_none() && ov.is_some() {
                    shell_opened = true;
                }
                self.cur_overlay = ov;
                self.dirty = true;
            }
            let had_deltas = !egui_deltas.is_empty();
            for d in egui_deltas {
                self.egui_tex_cache.apply_delta(d);
            }
            if let Some(layer) = egui_next {
                if self.cur_overlay.is_none() && self.cur_egui.is_none() && layer.is_some() {
                    shell_opened = true;
                }
                self.cur_egui = layer;
                self.dirty = true;
            } else if had_deltas && self.cur_egui.is_some() {
                self.dirty = true;
            }
            if let Some(st) = stage_update {
                self.cur_stage = st;
                self.dirty = true;
            }
        }
        if shared.toast_state_rev.load(Ordering::Acquire) != self.toast_state_seen {
            let (egui_deltas, egui_next, toast_update) = {
                let mut ts = lock(&shared.toast_state);
                self.toast_state_seen = shared.toast_state_rev.load(Ordering::Acquire);
                let egui_deltas = std::mem::take(&mut ts.egui_toast.deltas);
                let egui_next = if ts.egui_toast.rev != self.egui_toast_seen {
                    self.egui_toast_seen = ts.egui_toast.rev;
                    Some(ts.egui_toast.layer.clone())
                } else {
                    None
                };
                let toast_update = if ts.toast.0 != self.toast_seen {
                    self.toast_seen = ts.toast.0;
                    Some(ts.toast.1.clone())
                } else {
                    None
                };
                (egui_deltas, egui_next, toast_update)
            };
            let had_deltas = !egui_deltas.is_empty();
            for d in egui_deltas {
                self.egui_toast_tex_cache.apply_delta(d);
            }
            if let Some(layer) = egui_next {
                self.cur_egui_toast = layer;
                if !self.overlay_open() {
                    self.dirty = true;
                }
            } else if had_deltas && self.cur_egui_toast.is_some() && !self.overlay_open() {
                self.dirty = true;
            }
            if let Some(t) = toast_update {
                self.cur_toast = t;
                if !self.overlay_open() {
                    self.dirty = true;
                }
            }
        }
        shell_opened
    }

    /// Synchronizes pane wants, polls all DMA-BUF/SHM sources, and updates `shared.live`.
    /// Returns `(poll, Some((newly_live, any_live)))` when pane liveness changed.
    pub(super) fn sync_wants_and_poll(
        &mut self,
        shared: &Shared,
        blitter: &mut Blitter,
    ) -> (PollSummary, Option<(bool, bool)>) {
        if sync_wants(
            shared,
            &mut self.seen,
            &mut self.wants,
            &mut self.takes,
            &mut self.dmabuf_seqs,
            blitter,
        ) {
            self.dirty = true;
        }
        let poll = poll_sources(
            shared,
            &self.wants,
            &mut self.takes,
            &mut self.dmabuf_seqs,
            &mut self.live_buf,
        );
        self.coalescer.note_poll(poll);
        if poll.any_fresh {
            self.last_frame_at = Instant::now();
        }
        let live_change = if self.live_buf != self.last_live {
            let newly_live = pane_became_live(&self.last_live, &self.live_buf);
            let any_live = self.live_buf.iter().any(|&v| v);
            self.last_live.clone_from(&self.live_buf);
            lock(&shared.live).clone_from(&self.live_buf);
            Some((newly_live, any_live))
        } else {
            None
        };
        (poll, live_change)
    }

    /// Runs idle wait, pacing, coalescing, swapchain acquire, record/submit, present, and
    /// `OUT_OF_DATE`/`SUBOPTIMAL` recreation for one loop iteration. Returns `false` if
    /// the compositor loop should terminate (quit requested or fatal poll error).
    pub(super) fn step_present(
        &mut self,
        args: StepPresentArgs<'_>,
        mut poll_fn: impl FnMut(i32) -> bool,
        mut recreate_swap: impl FnMut(&mut Blitter, &mut Option<Swap>) -> bool,
    ) -> bool {
        let StepPresentArgs {
            backend,
            monitor,
            shared,
            cur_sync,
            cur_upscale,
            poll,
            b,
            f,
            swap,
        } = args;
        if swap.is_none() {
            if !poll_fn(50) {
                return false;
            }
            if shared.quit.load(Ordering::Acquire) {
                return false;
            }
            recreate_swap(b, swap);
            if swap.is_some() {
                self.last_present = None;
                self.dirty = true;
            }
            return true;
        }
        if !self.coalescer.has_pending_frame() && !self.dirty {
            let timeout_ms = idle_poll_timeout_ms(
                poll.any_visible_source,
                poll.any_visible_shm,
                self.last_frame_at.elapsed(),
            );
            return poll_fn(timeout_ms);
        }
        let is_mailbox = pacing::swap_is_mailbox(swap.as_ref());
        let refresh_hz = shared.refresh_hz.load(Ordering::Acquire);
        let mut paced_finish = false;
        match pace_action(is_mailbox, cur_sync, refresh_hz, self.last_present) {
            PaceAction::PresentNow => {}
            PaceAction::PollMs(timeout_ms) => return poll_fn(timeout_ms),
            PaceAction::FinishAt(deadline) => {
                paced_finish = true;
                self.pace_timer.finish_deadline(deadline, &shared.quit);
                if shared.quit.load(Ordering::Acquire) {
                    return false;
                }
                let late_poll = poll_sources(
                    shared,
                    &self.wants,
                    &mut self.takes,
                    &mut self.dmabuf_seqs,
                    &mut self.live_buf,
                );
                self.coalescer.note_poll(late_poll);
                if late_poll.any_fresh {
                    self.last_frame_at = Instant::now();
                }
            }
        }
        if !paced_finish {
            match self.coalescer.action(
                cur_sync,
                refresh_hz,
                self.dirty,
                self.last_present,
                poll.any_visible_shm,
            ) {
                CoalesceAction::PresentNow => {}
                CoalesceAction::WaitMs(timeout_ms) => return poll_fn(timeout_ms),
            }
        }
        if shared.quit.load(Ordering::Acquire) {
            return false;
        }
        if !b.wait_slot() {
            return true;
        }
        if shared.quit.load(Ordering::Acquire) {
            return false;
        }
        let Some(s) = swap.as_ref() else {
            return true;
        };
        let Some(&acq_sem) = s.acquired.get(b.frame_slot()) else {
            return true;
        };
        let (swap_handle, swap_size, swap_format, can_render_target) =
            (s.swap, s.size, s.format, s.can_render_target);
        let mut index = 0u32;
        // SAFETY: `f.acquire` was loaded from `b.dev`, `swap_handle` and `acq_sem` belong
        // to the live swapchain created on `b.dev`, and `&mut index` is a valid aligned `u32`.
        let acquire_res =
            unsafe { (f.acquire)(b.dev, swap_handle, 1_000_000_000, acq_sem, 0, &mut index) };
        if acquire_res == OUT_OF_DATE {
            recreate_swap(b, swap);
            self.last_present = None;
            self.dirty = true;
            return true;
        }
        if acquire_res != 0 && acquire_res != SUBOPTIMAL {
            return true;
        }
        build_blit_panes(
            &self.wants,
            &self.takes,
            self.cur_stage,
            cur_upscale,
            &mut self.panes_buf,
        );
        let Some((target, target_layout, rendered)) = swap.as_ref().and_then(|s| {
            Some((
                *s.images.get(index as usize)?,
                *s.image_layouts.get(index as usize)?,
                *s.rendered.get(index as usize)?,
            ))
        }) else {
            recreate_swap(b, swap);
            self.last_present = None;
            self.dirty = true;
            return true;
        };
        let active_egui = effective_egui_layer(
            self.cur_egui
                .as_deref()
                .map(|layer| (layer, self.egui_seen, &self.egui_tex_cache)),
            self.cur_overlay.is_some(),
            self.cur_egui_toast
                .as_deref()
                .map(|layer| (layer, self.egui_toast_seen, &self.egui_toast_tex_cache)),
        );
        let active_overlay = if active_egui.is_some() {
            None
        } else {
            effective_overlay(self.cur_overlay.as_deref(), self.cur_toast.as_deref())
        };
        let active_overlay_rev = if self.cur_overlay.is_some() {
            (self.ov_seen << 1) | 1
        } else {
            self.toast_seen << 1
        };
        b.record_with_egui_fmt_scratch(
            BlitTarget {
                target,
                size: swap_size,
                format: swap_format,
                can_render_target,
                layout: target_layout,
                final_layout: PRESENT_SRC,
            },
            &self.panes_buf,
            OverlayBlit {
                pixels: active_overlay,
                rev: active_overlay_rev,
            },
            active_egui,
        );
        if !b.submit(acq_sem, rendered) {
            recreate_swap(b, swap);
            self.last_present = None;
            self.dirty = true;
            return true;
        }
        if shared.quit.load(Ordering::Acquire) {
            return false;
        }
        let pi = PresentInfo {
            s_type: 1000001001,
            next: 0,
            wait_count: 1,
            waits: &rendered,
            swap_count: 1,
            swaps: &swap_handle,
            indices: &index,
            results: std::ptr::null_mut(),
        };
        // SAFETY: `f.present` was loaded from `b.dev`, `b.queue` is a valid queue on `b.dev`,
        // and `pi` borrows stack-local `rendered`, `swap_handle`, and `index` for this call.
        let present_res = unsafe { (f.present)(b.queue, &pi) };
        if let Some(s) = swap.as_mut()
            && let Some(l) = s.image_layouts.get_mut(index as usize)
        {
            *l = if present_res == 0 || present_res == SUBOPTIMAL {
                PRESENT_SRC
            } else {
                UNDEFINED
            };
        }
        if present_res == 0 || present_res == SUBOPTIMAL {
            self.last_present = Some(next_present_timestamp(
                is_mailbox,
                cur_sync,
                shared.refresh_hz.load(Ordering::Acquire),
                self.last_present,
                Instant::now(),
            ));
        }
        finish_drawn_panes(
            b.last_drawn_indices().iter().copied(),
            FinishDrawnArgs {
                backend,
                monitor,
                wants: &self.wants,
                takes: &self.takes,
                panes_buf: &self.panes_buf,
                logged_frame_gen: &mut self.logged_frame_gen,
                swap: swap.as_ref(),
            },
        );
        self.coalescer.on_present(self.dirty);
        self.dirty = false;
        if swapchain_needs_recreate_after_present(acquire_res, present_res) {
            b.wait();
            let resized = recreate_swap(b, swap);
            if present_res == OUT_OF_DATE || resized {
                self.last_present = None;
                self.dirty = true;
            }
        }
        true
    }

    pub(super) fn detach_all_rings(&self) {
        detach_all_rings(&self.wants);
    }
}

fn swapchain_needs_recreate_after_present(acquire_res: i32, present_res: i32) -> bool {
    acquire_res == SUBOPTIMAL || present_res == OUT_OF_DATE || present_res == SUBOPTIMAL
}

/// Inputs for one iteration of [`PresentLoop::step_present`].
pub(super) struct StepPresentArgs<'a> {
    pub(super) backend: &'a str,
    pub(super) monitor: usize,
    pub(super) shared: &'a Shared,
    pub(super) cur_sync: u8,
    pub(super) cur_upscale: bool,
    pub(super) poll: PollSummary,
    pub(super) b: &'a mut Blitter,
    pub(super) f: &'a SwapFns,
    pub(super) swap: &'a mut Option<Swap>,
}
