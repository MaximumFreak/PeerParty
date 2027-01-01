#[cfg(windows)]
use std::sync::Arc;

use super::surface::CachedPane;
#[cfg(windows)]
use super::surface::CompositorOutput;
use super::types::CompositorWindow;

impl CompositorWindow {
    /// Current quality & pacing getters (used by the live Performance tab).
    pub fn render_scale(&self) -> u8 {
        self.render_scale
    }

    /// Effective resolution scale (`MIN_RENDER_SCALE..=100`) for copy `i` (per-player override
    /// or global, resolving `RENDER_SCALE_AUTO` against copy `i`'s aspect-fitted virtual pane
    /// dimensions and active player count).
    pub fn pane_render_scale(&self, i: usize) -> u8 {
        let raw = self
            .pane_render_scales
            .get(i)
            .copied()
            .flatten()
            .unwrap_or(self.render_scale);
        if raw == peerparty_protocol::session::RENDER_SCALE_AUTO
            && let Some((w, h)) = self.unscaled_virtual_size(i)
        {
            return peerparty_protocol::session::auto_low_power_render_scale_for(w, h, self.count);
        }
        peerparty_protocol::session::resolve_render_scale_for(1280, 800, raw, self.count)
    }

    /// Explicit per-player resolution scale override for copy `i` (`None` = follows global).
    pub fn pane_render_scale_override(&self, i: usize) -> Option<u8> {
        self.pane_render_scales.get(i).copied().flatten()
    }

    /// Sets or clears copy `i`'s per-player resolution scale (`Some(MIN_RENDER_SCALE..=100)` or `None` = follow global).
    pub fn set_pane_render_scale(&mut self, i: usize, scale: Option<u8>) {
        if self.pane_render_scales.len() <= i {
            self.pane_render_scales.resize(i + 1, None);
        }
        if let Some(slot) = self.pane_render_scales.get_mut(i) {
            *slot = scale.map(|s| {
                if s == peerparty_protocol::session::RENDER_SCALE_AUTO {
                    peerparty_protocol::session::RENDER_SCALE_AUTO
                } else if s == 0 || s >= 100 {
                    100
                } else {
                    s.clamp(peerparty_protocol::session::MIN_RENDER_SCALE, 100)
                }
            });
        }
    }

    /// Clears all per-player resolution scale overrides so every player follows the global scale.
    pub fn clear_pane_render_scales(&mut self) {
        self.pane_render_scales.clear();
    }

    /// Whether CAS sharpening is enabled when upscaling panes.
    pub fn upscale(&self) -> bool {
        self.upscale
    }

    /// True if pane `i` is currently drawn directly by the GPU compositor (zero-copy
    /// shared texture on Windows or Vulkan pixel ring on Linux), or actively captured for
    /// the virtual Companion Screen display.
    pub fn is_gpu_live(&self, i: usize) -> bool {
        let m = self.pane_monitor(i);
        if self.companion_monitor == Some(m) {
            return self.cached_panes.get(i).is_some_and(CachedPane::has_frame);
        }
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .is_some_and(|w| w.is_gpu_live(i))
    }

    /// Returns the 0-based virtual monitor index reserved for Companion Screen, if attached.
    pub fn companion_monitor(&self) -> Option<usize> {
        self.companion_monitor
    }

    /// True if monitor `m` is the virtual Companion Screen display.
    pub fn is_companion_monitor(&self, m: usize) -> bool {
        self.companion_monitor == Some(m)
    }

    /// Returns all pane indices currently assigned to the virtual Companion Screen display.
    pub fn companion_panes(&self) -> Vec<usize> {
        let Some(cm) = self.companion_monitor else {
            return Vec::new();
        };
        (0..self.count)
            .filter(|&i| self.pane_monitor(i) == cm)
            .collect()
    }

    /// Returns `true` when `pane` currently has a live [`peerparty_companion::CompanionSource`]
    /// on the Companion Screen display, without cloning any `Arc` handles.
    pub fn has_companion_source(&self, pane: usize) -> bool {
        let Some(cm) = self.companion_monitor else {
            return false;
        };
        if self.pane_monitor(pane) != cm {
            return false;
        }
        self.cached_panes
            .get(pane)
            .is_some_and(CachedPane::has_companion_source)
    }

    /// Extracts the live [`peerparty_companion::CompanionSource`] for `pane` when it is
    /// hosted on the Companion Screen display.
    ///
    /// Companion always owns the ring for panes on the virtual display — even while Monitor 0
    /// shows a Live Stage mirror (`preview = true`), because preview mirrors explicitly perform
    /// non-owning peeks without asserting `FLAG_COMPOSITOR_LIVE` or releasing frames.
    pub fn companion_source_for(
        &self,
        pane: usize,
    ) -> Option<peerparty_companion::CompanionSource> {
        let cm = self.companion_monitor?;
        if self.pane_monitor(pane) != cm {
            return None;
        }
        self.cached_panes.get(pane)?.companion_source(pane, true)
    }

    /// True if pane `i` is actively showing through DWM thumbnail fallback (either explicit
    /// `PEERPARTY_COMPOSITOR=dwm` or after GPU capture failed for that pane).
    pub fn is_dwm_fallback(&self, i: usize) -> bool {
        let m = self.pane_monitor(i);
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .is_some_and(|w| w.is_dwm_fallback(i))
    }

    /// Enables or disables explicit DWM thumbnail mode (`PEERPARTY_COMPOSITOR=dwm`) across
    /// all active outputs (and any secondary outputs opened later).
    pub fn set_dwm_mode(&mut self, dwm: bool) {
        self.dwm_mode = dwm;
        for w in self.outputs.iter_mut().flatten() {
            w.set_dwm_mode(dwm);
        }
    }

    /// Sets the virtual render scale percentage (`MIN_RENDER_SCALE..=100` or `RENDER_SCALE_AUTO`)
    /// and whether CAS sharpening runs on upscaled panes.
    pub fn set_quality(&mut self, render_scale: u8, upscale: bool) {
        self.render_scale = if render_scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
            peerparty_protocol::session::RENDER_SCALE_AUTO
        } else if render_scale == 0 || render_scale >= 100 {
            100
        } else {
            render_scale.clamp(peerparty_protocol::session::MIN_RENDER_SCALE, 100)
        };
        self.upscale = upscale;
        for w in self.outputs.iter_mut().flatten() {
            w.set_upscale(upscale);
        }
    }

    /// Sets the compositor's VSync interval (`0` = unsynced / tearing when supported,
    /// `1` = full refresh, `2` = 1/2, `3` = 1/3) across all active monitor outputs.
    pub fn set_sync_interval(&mut self, interval: u8) {
        let interval = interval.min(4);
        self.sync_interval = interval;
        for w in self.outputs.iter_mut().flatten() {
            w.set_sync_interval(interval);
        }
    }
}

#[cfg(windows)]
impl CompositorWindow {
    /// True if pane `i`'s output window has an active GPU compositor capable of drawing
    /// per-pane corner toasts inside Layer 1 (under the Shell UI).
    pub fn has_gpu_toast(&self, i: usize) -> bool {
        let m = self.pane_monitor(i);
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .is_some_and(CompositorOutput::has_gpu_toast)
    }

    fn update_pane_bitmap(
        &mut self,
        i: usize,
        bmp: Option<Arc<crate::gpu::PaneToast>>,
        set_cached: fn(&mut CachedPane, Option<Arc<crate::gpu::PaneToast>>) -> bool,
        push: fn(&mut CompositorOutput, usize, Option<Arc<crate::gpu::PaneToast>>),
    ) {
        if self.cached_panes.len() <= i {
            self.cached_panes.resize_with(i + 1, CachedPane::default);
        }
        let Some(slot) = self.cached_panes.get_mut(i) else {
            return;
        };
        if !set_cached(slot, bmp.clone()) {
            return;
        }
        let m = self.pane_monitor(i);
        if !self.is_previewing_other_monitor(m)
            && let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut)
        {
            push(w, i, bmp.clone());
        }
        if let Some(hm) = self.preview_host_for(m)
            && let Some(wh) = self.outputs.get_mut(hm).and_then(Option::as_mut)
        {
            push(wh, i, bmp);
        }
    }

    /// Sets or clears pane `i`'s GPU corner toast (drawn inside pane `i` in Layer 1).
    pub fn set_pane_toast(&mut self, i: usize, toast: Option<Arc<crate::gpu::PaneToast>>) {
        self.update_pane_bitmap(
            i,
            toast,
            CachedPane::set_toast,
            CompositorOutput::set_pane_toast_and_push,
        );
    }

    /// Sets or clears pane `i`'s top-left GPU performance HUD (drawn in Layer 1 during live play).
    pub fn set_pane_hud(&mut self, i: usize, hud: Option<Arc<crate::gpu::PaneToast>>) {
        self.update_pane_bitmap(
            i,
            hud,
            CachedPane::set_hud,
            CompositorOutput::set_pane_hud_and_push,
        );
    }

    /// Ref-counted Win32 event handle waking the GPU compositor thread hosting pane `i`.
    pub fn gpu_wake_handle_for(&self, i: usize) -> Option<Arc<crate::gpu::WakeHandle>> {
        let m = self.pane_monitor(i);
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .or_else(|| self.outputs.first().and_then(Option::as_ref))
            .and_then(CompositorOutput::gpu_wake_handle)
    }
}
