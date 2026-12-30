use super::*;
use peerparty_shell_ui as shell_ui;

mod lifecycle;
mod pads;

#[cfg(test)]
pub(crate) use lifecycle::resolve_shell_open_monitors;
pub(super) use lifecycle::{finish_shell_close, open_shell_launching, open_shell_on};
pub(super) use pads::{shell_pad, studio_pad};
pub(super) use session_shell_frame::{
    close_layout_studio, frame_shell, frame_studio, open_layout_studio, save_custom_layout,
};

/// Narrow borrows needed to compute the external shell state fingerprint.
pub(super) struct FastSigCtx<'a> {
    pub shell_mon: usize,
    pub mon_count: usize,
    pub active_mon_bounds: MonitorBounds,
    pub focus: usize,
    pub instances: &'a [InstanceConn],
    pub compositor: Option<&'a CompositorWindow>,
    pub routing: &'a InputRoutingState,
    pub pads: &'a PadFrame,
    pub input: &'a mut InputHub,
}

impl ShellState {
    /// Records which UI layer currently owns monitor `mon`'s GPU Layer 2 texture cache.
    pub(crate) fn set_monitor_overlay_owner(&mut self, mon: usize, owner: Option<OverlayOwner>) {
        if self.monitor_overlay_owner.len() <= mon {
            self.monitor_overlay_owner.resize(mon + 1, None);
        }
        if let Some(slot) = self.monitor_overlay_owner.get_mut(mon) {
            *slot = owner;
        }
    }

    /// Marks external (non-`Tracked`) host state feeding `ShellSessionView` / `StudioInfo`
    /// as changed (e.g., monitor topology hotplug, pad hotplug/seating, or `shell_fast_sig`).
    pub(crate) fn bump_external_view(&mut self) {
        self.external_view_gen = self.external_view_gen.wrapping_add(1);
    }

    /// Updates the cached `fast_sig` and bumps `external_view_gen` when external state changed.
    pub(crate) fn sync_fast_sig(&mut self, sig: u64) {
        if sig != self.last_fast_sig {
            self.last_fast_sig = sig;
            self.bump_external_view();
        }
    }

    /// Retargets the Layout tab's active monitor and synchronizes the compositor stage preview.
    pub(crate) fn retarget_layout_monitor(
        &mut self,
        target_mon: usize,
        mon_count: usize,
        compositor: Option<&mut CompositorWindow>,
        instances: &[InstanceConn],
    ) {
        self.ui.studio.active_monitor = target_mon;
        self.ui.studio.sync_selected_to_monitor(mon_count);
        let host_mon = self.monitor.unwrap_or(0).min(mon_count.saturating_sub(1));
        if let Some(c) = compositor {
            c.set_stage_monitor_on(
                host_mon,
                (target_mon != host_mon).then_some(target_mon),
                instances,
            );
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.ui.is_visible() || self.studio.active
    }

    /// Whether `ShellUi` on `target_mon` has no running pane left on `target_mon` and no
    /// live controller-seated invoker (nor spare controller), so controller navigation
    /// falls back to all pads and all panes stay blocked to prevent input leaks.
    pub(crate) fn uses_all_pads_fallback(
        &self,
        target_mon: usize,
        instances: &[InstanceConn],
        routing: &InputRoutingState,
        compositor: Option<&CompositorWindow>,
        pads: &PadFrame,
    ) -> bool {
        let has_running_pane_on = instances.iter().enumerate().any(|(i, inst)| {
            !inst.is_gone() && compositor.is_none_or(|c| c.pane_monitor(i) == target_mon)
        });
        if !self.ui.is_visible() || self.monitor != Some(target_mon) || has_running_pane_on {
            return false;
        }
        let invoker_has_seat = self.invoker.is_some_and(|inv| {
            instances.get(inv).is_some_and(|c| {
                !c.is_gone()
                    && (routing.seat_map.get(inv).is_some_and(|p| !p.is_empty())
                        || matches!(c.spec.input_assignment, InputAssignment::Controller { .. }))
            })
        });
        !invoker_has_seat && pads.spare == 0
    }

    /// Computes Unix/SteamOS `ShellUi` DPI scale for `mon`.
    ///
    /// Honors an explicit `PEERPARTY_UI_SCALE` override first. In couch / Gamescope mode,
    /// matches `peerparty_rt::shell_state::couch_target_ppp` 1:1 so the launcher window and in-game
    /// `ShellUi` share the exact same scale with zero jump (and never inflate from bogus
    /// XWayland EDID physical dimensions). In desktop mode, honors `per_output_dpi`
    /// directly or clamps global `Xft.dpi` by `mon.height / 640` so a docked 4K TV at 200%
    /// never overflows a 1280×800 handheld internal display.
    #[cfg_attr(
        all(windows, not(test)),
        expect(dead_code, reason = "used only on non-Windows or in unit tests")
    )]
    pub(super) fn unix_dpi_scale_ex(
        mon: MonitorBounds,
        per_output_dpi: bool,
        couch: bool,
        env_scale: Option<&str>,
    ) -> f32 {
        let couch_ppp = peerparty_rt::shell_state::couch_target_ppp(
            couch,
            mon.width as f32,
            mon.height as f32,
            env_scale,
        );
        if couch || env_scale.is_some_and(|s| s.trim().parse::<f32>().is_ok_and(f32::is_finite)) {
            return couch_ppp;
        }
        if per_output_dpi {
            return ((mon.dpi.max(72) as f32) / 96.0).clamp(0.75, 4.0);
        }
        let max_for_height = (mon.height as f32 / 640.0).clamp(1.0, 2.5);
        ((mon.dpi.max(96) as f32) / 96.0).min(max_for_height)
    }

    /// Computes monitor DPI scale for `mon_idx` matching `shell_win.rs` (`dpi / 96.0`) so
    /// launching, retargeting across monitors, and closing a session have zero UI scale jump.
    pub(super) fn dpi_scale(
        compositor: Option<&CompositorWindow>,
        mon_idx: usize,
        mon: MonitorBounds,
    ) -> f32 {
        platform::shell_dpi_scale(compositor, mon_idx, mon)
    }

    /// Clears stale overlay owners and dirties visible overlays on monitors whose GPU
    /// swapchains were recreated during a display topology change.
    pub(super) fn reset_recreated_monitor_overlays(
        &mut self,
        recreated: &[usize],
        mon_count: usize,
        overlay: &mut OverlayController,
        compositor: Option<&CompositorWindow>,
    ) {
        if self.monitor_overlay_owner.len() > mon_count {
            self.monitor_overlay_owner.truncate(mon_count);
        }
        for &m in recreated {
            if let Some(slot) = self.monitor_overlay_owner.get_mut(m) {
                *slot = None;
            }
            if self.last_gpu_mon == Some(m) || self.monitor == Some(m) {
                if self.last_gpu_mon == Some(m) {
                    self.last_gpu_mon = None;
                }
                self.ui.mark_dirty();
            }
            if self.studio.active && self.studio.active_monitor == m {
                self.studio.mark_dirty();
            }
            self.studio_platform
                .on_monitor_recreated(m, &mut self.studio);
            if let Some(c) = compositor {
                for (i, p) in overlay.panes.iter_mut().enumerate() {
                    if p.visible && c.pane_monitor(i) == m {
                        p.render.dirty = true;
                    }
                }
            }
        }
    }

    /// Remaps monitor-indexed state (`shell.monitor`, `active_monitor`,
    /// `monitor_overlay_owner`, and GPU/Unix overlay caches) through the `old_m -> Option<new_m>`
    /// table produced by `CompositorWindow::reconcile_monitors_with_names()`.
    pub(super) fn apply_monitor_remap(
        &mut self,
        remap: Option<&[Option<usize>]>,
        mon_count: usize,
    ) -> (bool, bool) {
        let max_mon = mon_count.saturating_sub(1);
        let map_mon = |m: usize| -> Option<usize> {
            match remap {
                Some(table) => table.get(m).copied().flatten().filter(|&nm| nm < mon_count),
                None => (m < mon_count).then_some(m),
            }
        };
        if let Some(table) = remap {
            let mut next_owners = vec![None; mon_count];
            for (old_m, owner) in self.monitor_overlay_owner.iter().copied().enumerate() {
                if let Some(new_m) = table
                    .get(old_m)
                    .copied()
                    .flatten()
                    .filter(|&nm| nm < mon_count)
                    && let Some(slot) = next_owners.get_mut(new_m)
                {
                    *slot = owner;
                }
            }
            self.monitor_overlay_owner = next_owners;
            self.last_gpu_mon = self.last_gpu_mon.and_then(map_mon);
            self.studio_platform.remap_monitors(map_mon);
        }
        let shell_mon_gone = if let Some(old_m) = self.monitor {
            if let Some(new_m) = map_mon(old_m) {
                self.monitor = Some(new_m);
                false
            } else {
                self.monitor = None;
                self.is_active()
            }
        } else {
            false
        };
        let mut studio_changed = false;
        if !shell_mon_gone && self.ui.is_visible() {
            let fallback_mon = self.monitor.unwrap_or(0).min(max_mon);
            let next_active = map_mon(self.ui.studio.active_monitor).unwrap_or(fallback_mon);
            self.ui.studio.active_monitor = next_active;
            self.ui.studio.sync_selected_to_monitor(mon_count);
            self.ui.mark_dirty();
        }
        if self.studio.active {
            let prev = self.studio.active_monitor;
            let next = map_mon(prev).unwrap_or(0).min(max_mon);
            if next != prev {
                self.studio.active_monitor = next;
                studio_changed = true;
            }
            self.studio.sync_selected_to_monitor(mon_count);
        }
        (shell_mon_gone, studio_changed)
    }

    /// Zero-allocation fingerprint of external (non-`Tracked`) host state that can change
    /// without mutating a `Tracked<T>` field (pane GPU live/fallback transitions, compositor
    /// zoom/scale/render-scale overrides, controller topology/button highlights, active
    /// monitor/tab, and Inputs-tab live input).
    pub(super) fn fast_sig(&self, ctx: FastSigCtx<'_>) -> u64 {
        let FastSigCtx {
            shell_mon,
            mon_count,
            active_mon_bounds,
            focus,
            instances,
            compositor,
            routing,
            pads,
            input,
        } = ctx;
        let mut h: u64 = 0xcbf29ce484222325;
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(0x100000001b3);
        };
        mix(input.pad_topology_sig());
        mix(shell_mon as u64);
        mix(mon_count as u64);
        mix(active_mon_bounds.x as u64);
        mix(active_mon_bounds.y as u64);
        mix(u64::from(active_mon_bounds.width));
        mix(u64::from(active_mon_bounds.height));
        mix(match self.ui.tab {
            shell_ui::ShellTab::Library => 1,
            shell_ui::ShellTab::Players => 2,
            shell_ui::ShellTab::Settings => 3,
            shell_ui::ShellTab::Layout => 4,
            shell_ui::ShellTab::Inputs => 5,
            shell_ui::ShellTab::Performance => 6,
        });
        let input_stage_open = self.ui.input_stage_open();
        mix(u64::from(input_stage_open));
        mix(self.ui.studio.active_monitor as u64);
        if let Some(c) = compositor {
            mix(u64::from(c.zoomed()));
            mix(c.focused() as u64);
            mix(u64::from(c.upscale()));
            mix(u64::from(c.render_scale()));
        }
        for i in 0..instances.len() {
            let mut bits = 0u64;
            if let Some(c) = compositor {
                bits |= u64::from(c.is_gpu_live(i)) << 1;
                bits |= u64::from(c.is_dwm_fallback(i)) << 2;
                bits |= u64::from(c.pane_render_scale(i)) << 8;
                bits |= u64::from(c.pane_render_scale_override(i).unwrap_or(0)) << 16;
            }
            let pad_pressed =
                (routing.pane_pad(i, focus, instances, compositor, pads) & PAD_BUTTONS) != 0;
            bits |= u64::from(pad_pressed) << 3;
            mix(bits);
        }
        if self.ui.tab == shell_ui::ShellTab::Inputs
            || (self.ui.tab == shell_ui::ShellTab::Library && input_stage_open)
        {
            mix(peerparty_input::pad::input_seq());
            mix(input.kbm_others());
        }
        h
    }
}
