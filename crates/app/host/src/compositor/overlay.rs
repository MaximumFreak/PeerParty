use std::sync::Arc;

use super::CompositorWindow;
use super::surface::{CachedPane, CompositorOutput, FrameHandle, MonitorSyncContext};
use crate::instance::InstanceConn;

impl CompositorWindow {
    /// Copy `i`'s new set of frames (`HookMsg::Surface`), and its ring block: cached on
    /// `CompositorWindow` so moving copy `i` across monitors hands the exact same textures
    /// to the destination monitor's GPU with zero restart.
    pub fn set_frames(
        &mut self,
        i: usize,
        m: &peerparty_protocol::SurfaceMsg,
        ring: Option<Arc<peerparty_gfx::ring::RingBlock>>,
    ) -> bool {
        let mon = self.pane_monitor(i);
        if !self.outputs.iter().any(Option::is_some) {
            return true;
        }
        let Some(handle) = FrameHandle::open(m) else {
            if let Some(w) = self.outputs.get_mut(mon).and_then(Option::as_mut) {
                w.mark_surface_failed(i);
            }
            return false;
        };
        if self.cached_panes.len() <= i {
            self.cached_panes.resize_with(i + 1, CachedPane::default);
        }
        if let Some(slot) = self.cached_panes.get_mut(i) {
            slot.set_frame(ring.clone(), Some(handle.clone()));
        }
        if !self.is_previewing_other_monitor(mon)
            && let Some(w) = self.outputs.get_mut(mon).and_then(Option::as_mut)
        {
            w.apply_frame(i, ring.clone(), Some(handle.clone()), false);
        }
        if let Some(hm) = self.preview_host_for(mon)
            && let Some(wh) = self.outputs.get_mut(hm).and_then(Option::as_mut)
        {
            wh.apply_frame(i, ring, Some(handle), true);
        }
        true
    }

    /// Drops copy `i`'s shared frame surface across all outputs.
    pub fn clear_frames(&mut self, i: usize) {
        if let Some(slot) = self.cached_panes.get_mut(i) {
            slot.clear_frame();
        }
        for w in self.outputs.iter_mut().flatten() {
            w.clear_frame(i);
        }
    }

    /// The name of the event copy `i`'s hook sets after each frame (its hosting monitor's
    /// GPU event, falling back to monitor 0's).
    pub fn frame_event_for(&self, i: usize) -> Option<String> {
        let m = self.pane_monitor(i);
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .or_else(|| self.outputs.first().and_then(Option::as_ref))
            .and_then(CompositorOutput::frame_event_name)
    }

    /// What changed in each copy's pane since last asked (for the copies' logs).
    pub fn take_notes(&mut self) -> Vec<(usize, String)> {
        if cfg!(unix) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for w in self.outputs.iter_mut().flatten() {
            let mut notes = w.take_notes();
            if !notes.is_empty() {
                out.append(&mut notes);
            }
        }
        out
    }

    /// Whether any output window draws the copies' frames itself (so they should be shared).
    pub fn draws_frames(&self) -> bool {
        if self.dwm_mode {
            return false;
        }
        self.outputs
            .iter()
            .flatten()
            .any(CompositorOutput::draws_frames)
    }

    /// Whether monitor `m`'s output can composite GPU `egui` UI layers directly on its swap chain.
    pub fn supports_gpu_overlay(&self, m: usize) -> bool {
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .is_some_and(CompositorOutput::supports_gpu_overlay)
    }

    /// Pushes GPU Layer 2 (overlay / Layout Studio) to monitor `m` only, leaving other
    /// monitors' independent overlays intact.
    pub fn set_overlay_ui(
        &self,
        m: usize,
        layer: Option<peerparty_gfx::gpu_egui::EguiLayer>,
        mut delta: eframe::egui::TexturesDelta,
    ) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            w.set_overlay_ui(layer, &mut delta);
        } else {
            delta.clear();
        }
    }

    /// Sets or clears the GPU stage zoom transform on monitor `m` (mapping Layer 1 panes
    /// into the zoomed-out live stage frame without resizing the running games).
    pub fn set_stage_transform(&mut self, m: usize, stage: Option<([u32; 2], [f32; 4])>) {
        if let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut) {
            w.set_stage_transform(stage);
        }
    }

    /// Pushes `target_m`'s live panes/surfaces onto `host_mon`'s output window.
    fn apply_stage_output(&mut self, host_mon: usize, target_m: usize, instances: &[InstanceConn]) {
        let zoomed_shown = self.zoomed.then(|| self.display_panes());
        let n = instances
            .len()
            .max(zoomed_shown.as_deref().unwrap_or(&self.panes).len());
        let mut mons_buf = [0usize; 8];
        let mut mons_vec = Vec::new();
        let pane_mons: &mut [usize] = if n <= mons_buf.len() {
            mons_buf.get_mut(..n).unwrap_or(&mut [])
        } else {
            mons_vec.resize(n, 0);
            mons_vec.as_mut_slice()
        };
        for (i, slot) in pane_mons.iter_mut().enumerate() {
            *slot = self.pane_monitor(i);
        }
        let shown = zoomed_shown.as_deref().unwrap_or(&self.panes);
        let preview = target_m != host_mon;
        let ctx = MonitorSyncContext {
            instances,
            target_mons: pane_mons,
            layout_sizes: &[],
            shown,
            slots: &self.slots,
            cached_panes: &self.cached_panes,
        };
        if let Some(wh) = self.outputs.get_mut(host_mon).and_then(Option::as_mut) {
            wh.apply_stage_output(target_m, preview, &ctx);
        }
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

    /// Current DXGI `Present()` sequence number for monitor `m`.
    pub fn present_seq(&self, m: usize) -> u64 {
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .map_or(0, CompositorOutput::present_seq)
    }

    /// Blocks until monitor `m`'s GPU compositor has presented at least one
    /// frame past `after` (or until `timeout` elapses).
    pub fn wait_for_present_since(&self, m: usize, after: u64, timeout: std::time::Duration) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            w.wait_for_present(after, timeout);
        }
    }

    /// Queues an `egui` overlay texture delta in-order on monitor `m` without waking the
    /// render thread (used by offscreen warm-up passes prior to `swap_underlay_to_overlay`).
    pub fn queue_overlay_delta(&mut self, m: usize, mut delta: eframe::egui::TexturesDelta) {
        let delivered = self
            .outputs
            .get(m)
            .and_then(Option::as_ref)
            .is_some_and(|w| w.queue_overlay_delta(&mut delta));
        if !delivered {
            delta.clear();
        }
    }

    /// Atomically swaps Layer 0 (launcher underlay) out and installs Layer 2 (overlay) plus
    /// `stage` on monitor `m` in a single `Present()` with zero empty/black frame.
    pub fn swap_underlay_to_overlay(
        &mut self,
        m: usize,
        layer: Option<peerparty_gfx::gpu_egui::EguiLayer>,
        mut delta: eframe::egui::TexturesDelta,
        stage: Option<([u32; 2], [f32; 4])>,
    ) {
        let mut layer = layer;
        let mut delivered = false;
        for (idx, out) in self.outputs.iter_mut().enumerate() {
            let Some(w) = out.as_mut() else { continue };
            if idx == m {
                delivered = w.swap_underlay_to_overlay(layer.take(), &mut delta, stage);
            } else {
                w.clear_overlay_ui();
            }
        }
        if !delivered {
            delta.clear();
        }
    }

    /// Clears GPU Layer 2 (overlay / Layout Studio) on monitor `m` only.
    pub fn clear_overlay_ui(&self, m: usize) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            w.clear_overlay_ui();
        }
    }
}

#[cfg(unix)]
impl CompositorWindow {
    /// Attaches or clears copy `i`'s zero-copy DMA-BUF receiver on its owning Linux output,
    /// caching it so cross-monitor pane moves carry the receiver along with its ring block.
    pub fn set_dmabuf(
        &mut self,
        i: usize,
        dmabuf: Option<Arc<crate::dmabuf::DmabufReceiver>>,
        ring: Option<Arc<peerparty_gfx::ring::RingBlock>>,
    ) {
        if self.cached_panes.len() <= i {
            self.cached_panes.resize_with(i + 1, CachedPane::default);
        }
        if let Some(pane) = self.cached_panes.get_mut(i) {
            pane.set_dmabuf(dmabuf.clone(), ring);
        }
        let mon = self.pane_monitor(i);
        if !self.is_previewing_other_monitor(mon)
            && let Some(w) = self.outputs.get_mut(mon).and_then(Option::as_mut)
        {
            if let Some(cached) = self.cached_panes.get(i)
                && cached.frames.is_none()
                && cached.ring.is_some()
            {
                w.raw_mut().set_pixels(i, None, cached.ring.clone());
            }
            w.raw_mut().set_dmabuf(i, dmabuf);
        }
    }

    /// Returns copy `i`'s active Linux frame dimensions, preferring a live DMA-BUF surface
    /// over cached CPU `PixelFrames`.
    pub(super) fn unix_source_size(&self, i: usize) -> Option<(u32, u32)> {
        self.cached_panes.get(i).and_then(CachedPane::source_size)
    }

    /// Atomically updates both the GPU `egui` overlay layer and the stage zoom transform
    /// on monitor `m` before waking the Linux Vulkan compositor thread once.
    pub fn set_overlay_ui_and_stage(
        &self,
        m: usize,
        layer: Option<peerparty_gfx::gpu_egui::EguiLayer>,
        mut delta: eframe::egui::TexturesDelta,
        stage: Option<([u32; 2], [f32; 4])>,
    ) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            let d = std::mem::take(&mut delta);
            w.raw().set_overlay_ui_and_stage(
                layer,
                d,
                stage.map(|(src, dest_rect)| ((src[0], src[1]), dest_rect)),
            );
        } else {
            delta.clear();
        }
    }

    /// Sets premultiplied RGBA8 overlay pixels on monitor `m` only (Linux Vulkan compositor).
    pub fn set_overlay_pixels(&self, m: usize, overlay: Option<Arc<crate::vkblit::OverlayPixels>>) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            w.raw().set_overlay_pixels(overlay);
        }
    }

    /// Atomically updates premultiplied RGBA8 overlay pixels and stage zoom transform on
    /// monitor `m` before waking the Vulkan compositor thread once.
    pub fn set_overlay_and_stage(
        &self,
        m: usize,
        overlay: Option<Arc<crate::vkblit::OverlayPixels>>,
        stage: Option<([u32; 2], [f32; 4])>,
    ) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            w.raw().set_overlay_and_stage(
                overlay,
                stage.map(|(src, dest_rect)| ((src[0], src[1]), dest_rect)),
            );
        }
    }

    /// True if monitor `m` has an active Linux Vulkan compositor output capable of
    /// compositing corner toast fallback pixels.
    pub fn has_unix_toast_output(&self, m: usize) -> bool {
        self.outputs.get(m).and_then(Option::as_ref).is_some()
    }

    /// Sets or clears the lightweight native GPU `egui` Performance HUD / corner-toast
    /// layer on monitor `m` only (Linux Vulkan compositor; automatically hidden underneath
    /// any active full overlay).
    pub fn set_toast_ui(
        &self,
        m: usize,
        layer: Option<peerparty_gfx::gpu_egui::EguiLayer>,
        mut delta: eframe::egui::TexturesDelta,
    ) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            let d = std::mem::take(&mut delta);
            w.raw().set_toast_ui(layer, d);
        } else {
            delta.clear();
        }
    }

    /// Sets or clears premultiplied RGBA8 corner-toast fallback pixels on monitor `m` only
    /// (Linux Vulkan compositor; automatically hidden underneath any active full overlay).
    pub fn set_toast_pixels(&self, m: usize, toast: Option<Arc<crate::vkblit::OverlayPixels>>) {
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            w.raw().set_toast_pixels(toast);
        }
    }

    /// True when monitor `m`'s GPU toast texture cache has not yet received the current
    /// host-side toast/HUD font-atlas snapshot (new/recreated output or cross-monitor glyph delta).
    pub fn needs_unix_toast_gpu_snapshot(&self, m: usize) -> bool {
        !self
            .platform
            .unix_toast_gpu_seeded
            .get(m)
            .copied()
            .unwrap_or(false)
    }

    /// Records whether monitor `m`'s GPU toast texture cache is synced with the host cache.
    pub fn mark_unix_toast_gpu_seeded(&mut self, m: usize, seeded: bool) {
        if self.platform.unix_toast_gpu_seeded.len() <= m {
            self.platform.unix_toast_gpu_seeded.resize(m + 1, false);
        }
        if let Some(slot) = self.platform.unix_toast_gpu_seeded.get_mut(m) {
            *slot = seeded;
        }
    }

    /// Marks every other monitor's GPU toast texture cache as needing a fresh snapshot
    /// after monitor `except_mon` emitted a non-empty `TexturesDelta` from the shared context.
    pub fn invalidate_other_unix_toast_gpu_seeds(&mut self, except_mon: usize) {
        for (idx, seeded) in self.platform.unix_toast_gpu_seeded.iter_mut().enumerate() {
            if idx != except_mon {
                *seeded = false;
            }
        }
    }

    /// Compares and updates monitor `m`'s cached Unix corner-toast key. Returns `true`
    /// when the toast state changed and the monitor's toast layer must be re-pushed.
    pub fn update_unix_toast_key(&mut self, m: usize, key: Option<u64>) -> bool {
        if self.platform.unix_toast_keys.len() <= m {
            self.platform.unix_toast_keys.resize(m + 1, None);
        }
        let Some(slot) = self.platform.unix_toast_keys.get_mut(m) else {
            return false;
        };
        if *slot == key {
            return false;
        }
        *slot = key;
        true
    }
}

#[cfg(all(test, unix))]
mod unix_toast_tests {
    use super::*;
    use crate::compositor::MonitorBounds;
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
