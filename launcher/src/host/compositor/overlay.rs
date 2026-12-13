use std::sync::Arc;

use peerparty_protocol::session::PaneSlot;

use super::{CompositorWindow, HIDDEN};
use crate::host::instance::InstanceConn;

impl CompositorWindow {
    /// Copy `i`'s new set of frames (`HookMsg::Surface`), and its ring block: cached on
    /// `CompositorWindow` so moving copy `i` across monitors hands the exact same textures
    /// to the destination monitor's GPU with zero restart.
    pub fn set_frames(
        &mut self,
        i: usize,
        m: &peerparty_protocol::SurfaceMsg,
        ring: Option<Arc<crate::host::ring::RingBlock>>,
    ) -> bool {
        let mon = self.pane_monitor(i);
        #[cfg(windows)]
        {
            if !self.outputs.iter().any(Option::is_some) {
                return true;
            }
            let Some(s) = crate::host::gpu::SharedSurface::duplicate(m) else {
                if let Some(w) = self.outputs.get_mut(mon).and_then(Option::as_mut) {
                    w.mark_surface_failed(i);
                }
                return false;
            };
            let surface = Arc::new(s);
            if self.cached_surfaces.len() <= i {
                self.cached_surfaces.resize(i + 1, (None, None));
            }
            self.cached_surfaces[i] = (ring.clone(), Some(surface.clone()));
            let mon_previewing_other = self.stage_host_monitor == Some(mon)
                && self.stage_monitor.is_some_and(|sm| sm != mon);
            if !mon_previewing_other
                && let Some(w) = self.outputs.get_mut(mon).and_then(Option::as_mut)
            {
                w.set_surface(i, Some(surface.clone()), ring.clone());
            }
            if let Some(hm) = self.stage_host_monitor
                && hm != mon
                && self.stage_monitor == Some(mon)
                && let Some(wh) = self.outputs.get_mut(hm).and_then(Option::as_mut)
            {
                wh.set_preview_surface(i, Some(surface), ring);
            }
            return true;
        }
        #[cfg(unix)]
        {
            if !self.outputs.iter().any(Option::is_some) {
                return true;
            }
            let Some(p) = crate::host::ring::PixelFrames::open(m) else {
                return false;
            };
            let frames = Arc::new(p);
            if self.cached_pixels.len() <= i {
                self.cached_pixels.resize(i + 1, (None, None));
            }
            self.cached_pixels[i] = (ring.clone(), Some(frames.clone()));
            let mon_previewing_other = self.stage_host_monitor == Some(mon)
                && self.stage_monitor.is_some_and(|sm| sm != mon);
            if !mon_previewing_other
                && let Some(w) = self.outputs.get_mut(mon).and_then(Option::as_mut)
            {
                w.set_pixels(i, Some(frames.clone()), ring.clone());
            }
            if let Some(hm) = self.stage_host_monitor
                && hm != mon
                && self.stage_monitor == Some(mon)
                && let Some(wh) = self.outputs.get_mut(hm).and_then(Option::as_mut)
            {
                wh.set_preview_pixels(i, Some(frames), ring);
            }
            return true;
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (i, m, ring, mon);
            true
        }
    }

    /// Attaches or clears copy `i`'s zero-copy DMA-BUF receiver on its owning Linux output,
    /// caching it so cross-monitor pane moves carry the receiver along with its ring block.
    #[cfg(unix)]
    pub fn set_dmabuf(
        &mut self,
        i: usize,
        dmabuf: Option<Arc<crate::host::dmabuf::DmabufReceiver>>,
        ring: Option<Arc<crate::host::ring::RingBlock>>,
    ) {
        if self.cached_dmabufs.len() <= i {
            self.cached_dmabufs.resize(i + 1, None);
        }
        self.cached_dmabufs[i] = dmabuf.clone();
        if ring.is_some() {
            if self.cached_pixels.len() <= i {
                self.cached_pixels.resize(i + 1, (None, None));
            }
            if self.cached_pixels[i].0.is_none() {
                self.cached_pixels[i].0 = ring.clone();
            }
        }
        let mon = self.pane_monitor(i);
        let mon_previewing_other =
            self.stage_host_monitor == Some(mon) && self.stage_monitor.is_some_and(|sm| sm != mon);
        if !mon_previewing_other && let Some(w) = self.outputs.get_mut(mon).and_then(Option::as_mut)
        {
            if let Some((cached_ring, cached_frames)) = self.cached_pixels.get(i).cloned()
                && cached_frames.is_none()
                && cached_ring.is_some()
            {
                w.set_pixels(i, None, cached_ring);
            }
            w.set_dmabuf(i, dmabuf);
        }
    }

    /// Returns copy `i`'s active Linux frame dimensions, preferring a live DMA-BUF surface
    /// over cached CPU `PixelFrames`.
    #[cfg(unix)]
    pub(super) fn unix_source_size(&self, i: usize) -> Option<(u32, u32)> {
        self.cached_dmabufs
            .get(i)
            .and_then(Option::as_ref)
            .and_then(|d| d.surface())
            .map(|s| (s.surface.width, s.surface.height))
            .filter(|&(w, h)| w > 0 && h > 0)
            .or_else(|| {
                self.cached_pixels
                    .get(i)
                    .and_then(|(_, f)| f.as_ref())
                    .map(|f| (f.width, f.height))
                    .filter(|&(w, h)| w > 0 && h > 0)
            })
    }

    /// Drops copy `i`'s shared frame surface across all outputs.
    pub fn clear_frames(&mut self, i: usize) {
        #[cfg(windows)]
        {
            if let Some(slot) = self.cached_surfaces.get_mut(i) {
                *slot = (None, None);
            }
            for w in self.outputs.iter_mut().flatten() {
                w.set_surface(i, None, None);
            }
        }
        #[cfg(unix)]
        {
            if let Some(slot) = self.cached_pixels.get_mut(i) {
                *slot = (None, None);
            }
            for w in self.outputs.iter_mut().flatten() {
                w.set_pixels(i, None, None);
            }
        }
        #[cfg(not(any(windows, unix)))]
        let _ = i;
    }

    /// The name of the event copy `i`'s hook sets after each frame (its hosting monitor's
    /// GPU event, falling back to monitor 0's).
    pub fn frame_event_for(&self, i: usize) -> Option<String> {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            return self
                .outputs
                .get(m)
                .and_then(Option::as_ref)
                .or_else(|| self.outputs.first().and_then(Option::as_ref))
                .and_then(|w| w.gpu.as_ref())
                .map(|g| g.event_name.clone());
        }
        #[cfg(not(windows))]
        {
            let _ = i;
            None
        }
    }

    /// What changed in each copy's pane since last asked (for the copies' logs).
    pub fn take_notes(&mut self) -> Vec<(usize, String)> {
        #[cfg(windows)]
        {
            let mut out = Vec::new();
            for w in self.outputs.iter_mut().flatten() {
                out.append(&mut w.notes);
            }
            out
        }
        #[cfg(not(windows))]
        Vec::new()
    }

    /// Whether any output window draws the copies' frames itself (so they should be shared).
    pub fn draws_frames(&self) -> bool {
        if self.dwm_mode {
            return false;
        }
        #[cfg(windows)]
        return self.outputs.iter().flatten().any(|w| w.gpu.is_some());
        #[cfg(unix)]
        return self.outputs.iter().any(Option::is_some);
    }

    /// Whether monitor `m`'s output can composite GPU `egui` UI layers directly on its swap chain.
    pub fn supports_gpu_overlay(&self, m: usize) -> bool {
        #[cfg(windows)]
        return self
            .outputs
            .get(m)
            .and_then(Option::as_ref)
            .is_some_and(|w| w.gpu.is_some());
        #[cfg(unix)]
        return self
            .outputs
            .get(m)
            .and_then(Option::as_ref)
            .is_some_and(|w| w.supports_gpu_overlay());
        #[cfg(not(any(windows, unix)))]
        {
            let _ = m;
            false
        }
    }

    /// Pushes GPU Layer 2 (overlay / Layout Studio) to monitor `m` only, leaving other
    /// monitors' independent overlays intact.
    pub fn set_overlay_ui(
        &self,
        m: usize,
        layer: Option<crate::host::gpu_egui::EguiLayer>,
        mut delta: eframe::egui::TexturesDelta,
    ) {
        #[cfg(windows)]
        {
            if let Some(gpu) = self
                .outputs
                .get(m)
                .and_then(Option::as_ref)
                .and_then(|w| w.gpu.as_ref())
            {
                let d = std::mem::take(&mut delta);
                gpu.set_overlay(layer, d);
            } else {
                delta.clear();
            }
        }
        #[cfg(unix)]
        {
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                let d = std::mem::take(&mut delta);
                w.set_overlay_ui(layer, d);
            } else {
                delta.clear();
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (m, layer);
            delta.clear();
        }
    }

    /// Atomically updates both the GPU `egui` overlay layer and the stage zoom transform
    /// on monitor `m` before waking the Linux Vulkan compositor thread once.
    #[cfg(unix)]
    pub fn set_overlay_ui_and_stage(
        &self,
        m: usize,
        layer: Option<crate::host::gpu_egui::EguiLayer>,
        mut delta: eframe::egui::TexturesDelta,
        stage: Option<([u32; 2], [f32; 4])>,
    ) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            let d = std::mem::take(&mut delta);
            w.set_overlay_ui_and_stage(
                layer,
                d,
                stage.map(|(src, dest_rect)| ((src[0], src[1]), dest_rect)),
            );
        } else {
            delta.clear();
        }
    }

    /// Sets or clears the GPU stage zoom transform on monitor `m` (mapping Layer 1 panes
    /// into the zoomed-out live stage frame without resizing the running games).
    pub fn set_stage_transform(&mut self, m: usize, stage: Option<([u32; 2], [f32; 4])>) {
        #[cfg(windows)]
        if let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut) {
            w.set_stage_transform(
                stage.map(|(src, dest_rect)| crate::host::gpu::StageTransform {
                    source_size: (src[0], src[1]),
                    dest_rect,
                }),
            );
        }
        #[cfg(unix)]
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            w.set_stage_transform(stage.map(|(src, dest_rect)| ((src[0], src[1]), dest_rect)));
        }
        #[cfg(not(any(windows, unix)))]
        let _ = (m, stage);
    }

    /// Pushes `target_m`'s live panes/surfaces onto `host_mon`'s output window.
    fn apply_stage_output(&mut self, host_mon: usize, target_m: usize, instances: &[InstanceConn]) {
        let shown = self.display_panes();
        let pane_mons: Vec<usize> = (0..instances.len().max(shown.len()))
            .map(|i| self.pane_monitor(i))
            .collect();
        let preview = target_m != host_mon;
        #[cfg(windows)]
        if let Some(wh) = self.outputs.get_mut(host_mon).and_then(Option::as_mut) {
            for (i, inst) in instances.iter().enumerate() {
                let on_target = pane_mons.get(i).copied().unwrap_or(0) == target_m;
                let (ring, surf) = if on_target {
                    self.cached_surfaces.get(i).cloned().unwrap_or((None, None))
                } else {
                    (None, None)
                };
                if preview {
                    wh.set_preview_surface(i, surf, ring);
                } else {
                    wh.set_surface(i, surf, ring);
                }
                let toast = if on_target && !inst.gone {
                    self.pane_toasts.get(i).cloned().flatten()
                } else {
                    None
                };
                wh.set_pane_toast(i, toast);
                let hud = if on_target && !inst.gone {
                    self.pane_huds.get(i).cloned().flatten()
                } else {
                    None
                };
                wh.set_pane_hud(i, hud);
                let slot =
                    self.slots.get(i).copied().unwrap_or_else(|| {
                        PaneSlot::new(peerparty_protocol::session::NormRect::FULL)
                    });
                let display_pane = if on_target {
                    shown.get(i).copied().unwrap_or(HIDDEN)
                } else {
                    HIDDEN
                };
                let vp = inst.viewport.as_ref().map(|v| (v.width, v.height));
                wh.preview_pane(
                    i,
                    display_pane,
                    slot.fit,
                    slot.z,
                    slot.rotation,
                    slot.aspect,
                    vp,
                );
            }
            wh.push_panes();
        }
        #[cfg(unix)]
        if let Some(wh) = self.outputs.get_mut(host_mon).and_then(Option::as_mut) {
            let mut mon_panes = Vec::with_capacity(shown.len());
            for (i, &p) in shown.iter().enumerate() {
                let on_target = pane_mons.get(i).copied().unwrap_or(0) == target_m;
                let (ring, frames) = if on_target {
                    self.cached_pixels.get(i).cloned().unwrap_or((None, None))
                } else {
                    (None, None)
                };
                if preview {
                    wh.set_preview_pixels(i, frames.clone(), ring);
                } else {
                    wh.set_pixels(i, frames.clone(), ring);
                }
                let slot =
                    self.slots.get(i).copied().unwrap_or_else(|| {
                        PaneSlot::new(peerparty_protocol::session::NormRect::FULL)
                    });
                if !on_target {
                    mon_panes.push((HIDDEN, [0.0, 0.0, 1.0, 1.0], slot.z, slot.rotation));
                    continue;
                }
                let (sw, sh) = self
                    .cached_dmabufs
                    .get(i)
                    .and_then(Option::as_ref)
                    .and_then(|d| d.surface())
                    .map(|s| (s.surface.width, s.surface.height))
                    .or_else(|| frames.as_ref().map(|f| (f.width, f.height)))
                    .or_else(|| {
                        instances
                            .get(i)
                            .and_then(|inst| inst.viewport.as_ref())
                            .map(|v| (v.width, v.height))
                    })
                    .unwrap_or((0, 0));
                let (dest, uv) = super::compute_fit_rotated_aspect(
                    p,
                    sw,
                    sh,
                    slot.fit,
                    slot.rotation,
                    slot.aspect,
                );
                mon_panes.push((dest, uv, slot.z, slot.rotation));
            }
            wh.show_panes(mon_panes);
        }
        #[cfg(not(any(windows, unix)))]
        let _ = (host_mon, target_m, shown, pane_mons, instances);
    }

    /// Switches which monitor's live panes are previewed inside `host_mon`'s zoomed-out
    /// Live Stage (`None` or `Some(host_mon)` restores `host_mon`'s own panes; `Some(p)`
    /// with `p != host_mon` mirrors monitor `p`'s live GPU/pixel panes onto `host_mon`).
    pub fn set_stage_monitor_on(
        &mut self,
        host_mon: usize,
        preview_mon: Option<usize>,
        instances: &[InstanceConn],
    ) {
        if host_mon >= self.monitors.len() {
            return;
        }
        let clamped = preview_mon.filter(|&p| p != host_mon && p < self.monitors.len());
        let new_state = clamped.map(|p| (host_mon, p));
        let cur_state = match (self.stage_host_monitor, self.stage_monitor) {
            (Some(hm), Some(pm)) => Some((hm, pm)),
            _ => None,
        };
        if cur_state == new_state {
            return;
        }
        let prev_host = self.stage_host_monitor;
        match new_state {
            Some((hm, pm)) => {
                self.stage_host_monitor = Some(hm);
                self.stage_monitor = Some(pm);
                if let Some(prev) = prev_host
                    && prev != hm
                {
                    self.apply_stage_output(prev, prev, instances);
                }
                self.apply_stage_output(hm, pm, instances);
            }
            None => {
                self.stage_host_monitor = None;
                self.stage_monitor = None;
                let restore_mon = prev_host.unwrap_or(host_mon);
                self.apply_stage_output(restore_mon, restore_mon, instances);
            }
        }
    }

    /// Switches which monitor's live panes are previewed inside monitor 0's zoomed-out
    /// Live Stage (`None` or `Some(0)` restores monitor 0's own panes; `Some(m)` with
    /// `m > 0` mirrors monitor `m`'s live GPU/pixel panes onto monitor 0 for single-screen
    /// multi-monitor editing).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_stage_monitor(&mut self, preview_mon: Option<usize>, instances: &[InstanceConn]) {
        self.set_stage_monitor_on(0, preview_mon, instances);
    }

    /// Current DXGI `Present()` sequence number for monitor `m`.
    pub fn present_seq(&self, m: usize) -> u64 {
        #[cfg(windows)]
        if let Some(gpu) = self
            .outputs
            .get(m)
            .and_then(|o| o.as_ref())
            .and_then(|o| o.gpu.as_ref())
        {
            return gpu.present_seq();
        }
        #[cfg(not(windows))]
        let _ = m;
        0
    }

    /// Blocks until monitor `m`'s GPU compositor has presented at least one
    /// frame past `after` (or until `timeout` elapses).
    pub fn wait_for_present_since(&self, m: usize, after: u64, timeout: std::time::Duration) {
        #[cfg(windows)]
        if let Some(gpu) = self
            .outputs
            .get(m)
            .and_then(|o| o.as_ref())
            .and_then(|o| o.gpu.as_ref())
        {
            gpu.wait_for_present(after, timeout);
        }
        #[cfg(not(windows))]
        let _ = (m, after, timeout);
    }

    /// Queues an `egui` overlay texture delta in-order on monitor `m` without waking the
    /// render thread (used by offscreen warm-up passes prior to `swap_underlay_to_overlay`).
    pub fn queue_overlay_delta(&mut self, m: usize, mut delta: eframe::egui::TexturesDelta) {
        #[cfg(windows)]
        {
            if let Some(gpu) = self
                .outputs
                .get(m)
                .and_then(|o| o.as_ref())
                .and_then(|o| o.gpu.as_ref())
            {
                gpu.queue_overlay_delta(std::mem::take(&mut delta));
                return;
            }
        }
        #[cfg(unix)]
        {
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                w.queue_overlay_delta(std::mem::take(&mut delta));
                return;
            }
        }
        #[cfg(not(any(windows, unix)))]
        let _ = m;
        delta.clear();
    }

    /// Atomically swaps Layer 0 (launcher underlay) out and installs Layer 2 (overlay) plus
    /// `stage` on monitor `m` in a single `Present()` with zero empty/black frame.
    pub fn swap_underlay_to_overlay(
        &mut self,
        m: usize,
        layer: Option<crate::host::gpu_egui::EguiLayer>,
        mut delta: eframe::egui::TexturesDelta,
        stage: Option<([u32; 2], [f32; 4])>,
    ) {
        #[cfg(windows)]
        {
            let mut layer = layer;
            let mut delivered = false;
            for (idx, out) in self.outputs.iter_mut().enumerate() {
                let Some(w) = out.as_mut() else { continue };
                if idx == m {
                    let st = stage.map(|(src, dest_rect)| crate::host::gpu::StageTransform {
                        source_size: (src[0], src[1]),
                        dest_rect,
                    });
                    w.apply_stage_local(st);
                    if let Some(gpu) = w.gpu.as_ref() {
                        let d = std::mem::take(&mut delta);
                        gpu.swap_underlay_to_overlay(layer.take(), d, st);
                        delivered = true;
                    }
                } else if let Some(gpu) = w.gpu.as_ref() {
                    gpu.clear_overlay();
                }
            }
            if !delivered {
                delta.clear();
            }
        }
        #[cfg(unix)]
        {
            let mut layer = layer;
            let mut delivered = false;
            let st = stage.map(|(src, dest_rect)| ((src[0], src[1]), dest_rect));
            for (idx, out) in self.outputs.iter().enumerate() {
                let Some(w) = out.as_ref() else { continue };
                if idx == m {
                    let d = std::mem::take(&mut delta);
                    w.set_overlay_ui_and_stage(layer.take(), d, st);
                    delivered = true;
                } else {
                    w.clear_overlay_ui();
                }
            }
            if !delivered {
                delta.clear();
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (m, layer, stage);
            delta.clear();
        }
    }

    /// Clears GPU Layer 2 (overlay / Layout Studio) on monitor `m` only.
    pub fn clear_overlay_ui(&self, m: usize) {
        #[cfg(windows)]
        if let Some(gpu) = self
            .outputs
            .get(m)
            .and_then(Option::as_ref)
            .and_then(|w| w.gpu.as_ref())
        {
            gpu.clear_overlay();
        }
        #[cfg(unix)]
        if let Some(out) = self.outputs.get(m).and_then(Option::as_ref) {
            out.clear_overlay_ui();
        }
        #[cfg(not(any(windows, unix)))]
        let _ = m;
    }

    /// Sets premultiplied RGBA8 overlay pixels on monitor `m` only (Linux Vulkan compositor).
    #[cfg(unix)]
    pub fn set_overlay_pixels(
        &self,
        m: usize,
        overlay: Option<Arc<crate::host::vkblit::OverlayPixels>>,
    ) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            w.set_overlay_pixels(overlay);
        }
    }

    /// Atomically updates premultiplied RGBA8 overlay pixels and stage zoom transform on
    /// monitor `m` before waking the Vulkan compositor thread once.
    #[cfg(unix)]
    pub fn set_overlay_and_stage(
        &self,
        m: usize,
        overlay: Option<Arc<crate::host::vkblit::OverlayPixels>>,
        stage: Option<([u32; 2], [f32; 4])>,
    ) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            w.set_overlay_and_stage(
                overlay,
                stage.map(|(src, dest_rect)| ((src[0], src[1]), dest_rect)),
            );
        }
    }

    /// True if monitor `m` has an active Linux Vulkan compositor output capable of
    /// compositing corner toast fallback pixels.
    #[cfg(unix)]
    pub fn has_unix_toast_output(&self, m: usize) -> bool {
        self.outputs.get(m).and_then(Option::as_ref).is_some()
    }

    /// Sets or clears the lightweight native GPU `egui` Performance HUD / corner-toast
    /// layer on monitor `m` only (Linux Vulkan compositor; automatically hidden underneath
    /// any active full overlay).
    #[cfg(unix)]
    pub fn set_toast_ui(
        &self,
        m: usize,
        layer: Option<crate::host::gpu_egui::EguiLayer>,
        mut delta: eframe::egui::TexturesDelta,
    ) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            let d = std::mem::take(&mut delta);
            w.set_toast_ui(layer, d);
        } else {
            delta.clear();
        }
    }

    /// Sets or clears premultiplied RGBA8 corner-toast fallback pixels on monitor `m` only
    /// (Linux Vulkan compositor; automatically hidden underneath any active full overlay).
    #[cfg(unix)]
    pub fn set_toast_pixels(
        &self,
        m: usize,
        toast: Option<Arc<crate::host::vkblit::OverlayPixels>>,
    ) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            w.set_toast_pixels(toast);
        }
    }

    /// True when monitor `m`'s GPU toast texture cache has not yet received the current
    /// host-side toast/HUD font-atlas snapshot (new/recreated output or cross-monitor glyph delta).
    #[cfg(unix)]
    pub fn needs_unix_toast_gpu_snapshot(&self, m: usize) -> bool {
        !self.unix_toast_gpu_seeded.get(m).copied().unwrap_or(false)
    }

    /// Records whether monitor `m`'s GPU toast texture cache is synced with the host cache.
    #[cfg(unix)]
    pub fn mark_unix_toast_gpu_seeded(&mut self, m: usize, seeded: bool) {
        if self.unix_toast_gpu_seeded.len() <= m {
            self.unix_toast_gpu_seeded.resize(m + 1, false);
        }
        self.unix_toast_gpu_seeded[m] = seeded;
    }

    /// Marks every other monitor's GPU toast texture cache as needing a fresh snapshot
    /// after monitor `except_mon` emitted a non-empty `TexturesDelta` from the shared context.
    #[cfg(unix)]
    pub fn invalidate_other_unix_toast_gpu_seeds(&mut self, except_mon: usize) {
        for (idx, seeded) in self.unix_toast_gpu_seeded.iter_mut().enumerate() {
            if idx != except_mon {
                *seeded = false;
            }
        }
    }

    /// Compares and updates monitor `m`'s cached Unix corner-toast key. Returns `true`
    /// when the toast state changed and the monitor's toast layer must be re-pushed.
    #[cfg(unix)]
    pub fn update_unix_toast_key(&mut self, m: usize, key: Option<u64>) -> bool {
        if self.unix_toast_keys.len() <= m {
            self.unix_toast_keys.resize(m + 1, None);
        }
        if self.unix_toast_keys[m] == key {
            return false;
        }
        self.unix_toast_keys[m] = key;
        true
    }
}

#[cfg(all(test, unix))]
mod unix_toast_tests {
    use super::*;
    use crate::host::compositor::MonitorBounds;
    use peerparty_protocol::session::LayoutPreset;

    #[test]
    fn update_unix_toast_key_tracks_change_and_expiry() {
        let mut c = CompositorWindow::new_multi(
            LayoutPreset::Horizontal,
            vec![
                MonitorBounds {
                    x: 0,
                    y: 0,
                    width: 1280,
                    height: 800,
                    dpi: 96,
                },
                MonitorBounds {
                    x: 1280,
                    y: 0,
                    width: 1920,
                    height: 1080,
                    dpi: 96,
                },
            ],
            2,
        );
        assert!(!c.has_unix_toast_output(0));
        assert!(!c.has_unix_toast_output(1));
        assert!(!c.update_unix_toast_key(1, None));
        assert!(c.update_unix_toast_key(1, Some(0x1234)));
        assert!(!c.update_unix_toast_key(1, Some(0x1234)));
        assert!(c.update_unix_toast_key(1, Some(0x5678)));
        assert!(c.update_unix_toast_key(1, None));
        assert!(!c.update_unix_toast_key(1, None));
    }

    #[test]
    fn unix_toast_gpu_seed_tracking_invalidates_other_monitors_only() {
        let mut c = CompositorWindow::new_multi(
            LayoutPreset::Horizontal,
            vec![
                MonitorBounds {
                    x: 0,
                    y: 0,
                    width: 1280,
                    height: 800,
                    dpi: 96,
                },
                MonitorBounds {
                    x: 1280,
                    y: 0,
                    width: 1920,
                    height: 1080,
                    dpi: 96,
                },
            ],
            2,
        );
        assert!(c.needs_unix_toast_gpu_snapshot(0));
        assert!(c.needs_unix_toast_gpu_snapshot(1));
        c.mark_unix_toast_gpu_seeded(0, true);
        c.mark_unix_toast_gpu_seeded(1, true);
        assert!(!c.needs_unix_toast_gpu_snapshot(0));
        assert!(!c.needs_unix_toast_gpu_snapshot(1));
        c.invalidate_other_unix_toast_gpu_seeds(1);
        assert!(c.needs_unix_toast_gpu_snapshot(0));
        assert!(!c.needs_unix_toast_gpu_snapshot(1));
    }
}
