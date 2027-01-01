use peerparty_protocol::session::PaneRect;

use crate::compositor::surface::{self, MonitorSyncContext};
use crate::compositor::types::CompositorWindow;
use crate::instance::InstanceConn;
use peerparty_gfx::geometry::HIDDEN;

impl CompositorWindow {
    /// Asks each running copy to close as its close button would.
    pub fn close_instances(&self, instances: &[InstanceConn], why: &str) {
        for (i, inst) in instances
            .iter()
            .enumerate()
            .filter(|(_, inst)| !inst.is_gone())
        {
            let known = inst.best_hwnd();
            let asked = match inst.stop.as_ref() {
                Some(s) => s.ask(known),
                None => {
                    surface::post_close(known);
                    usize::from(known != 0)
                }
            };
            peerparty_rt::logging::note_for_slot(
                inst.pid,
                Some(inst.spec.slot),
                &format!(
                    "session: closing ({why}): player {}'s game was asked to close ({asked} window(s))",
                    i + 1
                ),
            );
        }
    }

    /// Ends every copy still running, all of its programs, `why` said in its log.
    pub fn terminate_instances(&self, instances: &[InstanceConn], why: &str) {
        for (i, inst) in instances
            .iter()
            .enumerate()
            .filter(|(_, inst)| !inst.is_gone())
        {
            peerparty_rt::logging::note_for_slot(
                inst.pid,
                Some(inst.spec.slot),
                &format!("session: player {}'s game is ended ({why})", i + 1),
            );
            eprintln!(
                "peerparty: session: player {}'s game is ended ({why})",
                i + 1
            );
            if let Some(s) = inst.stop.as_ref() {
                s.force();
            } else {
                surface::terminate_process(inst.pid);
            }
        }
    }

    /// Each copy's spec as its pane and hosting monitor say: virtual-desktop position,
    /// virtual screen size, hosting monitor DPI, and focus spoofing. Also moves adopted
    /// windows and cached GPU surfaces seamlessly whenever a copy switches monitors.
    pub fn sync_instances(&mut self, instances: &mut [InstanceConn]) -> usize {
        if instances.len() > self.count {
            self.set_count(instances.len());
        }
        self.sync_outputs();
        let many = self.count > 1 || instances.len() > 1;
        let mut told = 0;
        let mut layout_sizes: Vec<PaneRect> = Vec::with_capacity(instances.len());
        let mut target_mons: Vec<usize> = Vec::with_capacity(instances.len());
        for (i, inst) in instances.iter_mut().enumerate() {
            let mon = self.pane_monitor(i);
            target_mons.push(mon);
            let mb = self.monitor_bounds(mon);
            let Some(pane) = self.screen_pane(i) else {
                layout_sizes.push(HIDDEN);
                continue;
            };
            let (vw, vh) = self.virtual_size(i).unwrap_or((pane.width, pane.height));
            let told_pane = PaneRect {
                x: pane.x,
                y: pane.y,
                width: vw,
                height: vh,
            };
            layout_sizes.push(PaneRect {
                x: pane.x.saturating_sub(mb.x),
                y: pane.y.saturating_sub(mb.y),
                width: vw,
                height: vh,
            });
            let focus_spoof = many || inst.spec.compositor_capture;
            if inst.spec.pane != Some(told_pane)
                || inst.spec.virtual_width != Some(vw)
                || inst.spec.virtual_height != Some(vh)
                || inst.spec.dpi != Some(mb.dpi)
                || inst.spec.focus_spoof != focus_spoof
            {
                let raw_scale = self
                    .pane_render_scale_override(i)
                    .unwrap_or(self.render_scale);
                let eff_scale = self.pane_render_scale(i);
                let auto_tag = if raw_scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
                    format!(
                        "auto(budget={}px)",
                        peerparty_protocol::session::auto_low_power_pixel_budget(self.count)
                    )
                } else {
                    format!("{raw_scale}%")
                };
                let cas_active = self.upscale && (vw < pane.width || vh < pane.height);
                peerparty_rt::logging::shell_note(&format!(
                    "scale: P{} mon={mon} pane={}x{} players={} cfg={auto_tag} -> {eff_scale}% virtual={vw}x{vh} cas={cas_active} (upscale={})",
                    i + 1,
                    pane.width,
                    pane.height,
                    self.count,
                    self.upscale
                ));
                inst.spec.pane = Some(told_pane);
                inst.spec.virtual_width = Some(vw);
                inst.spec.virtual_height = Some(vh);
                inst.spec.dpi = Some(mb.dpi);
                inst.spec.focus_spoof = focus_spoof;
                if !inst.is_gone() {
                    inst.send_instance();
                    told += 1;
                }
            }
        }
        if self.pane_owner.len() < instances.len() {
            self.pane_owner.resize(instances.len(), None);
        }
        let shown = self.display_panes();
        let any_visible = shown.iter().any(|p| p.width > 0 && p.height > 0);
        for (i, &mon) in target_mons.iter().enumerate() {
            let owner = self.pane_owner.get(i).copied().flatten();
            if owner != Some(mon) {
                if let Some(prev) = owner
                    && let Some(old_w) = self.outputs.get_mut(prev).and_then(Option::as_mut)
                {
                    old_w.release_pane(i);
                }
                if let Some(new_w) = self.outputs.get_mut(mon).and_then(Option::as_mut) {
                    new_w.attach_migrated_pane(
                        i,
                        instances.get(i).is_some_and(|inst| !inst.is_gone()),
                        self.cached_panes.get(i),
                    );
                    if let Some(slot) = self.pane_owner.get_mut(i) {
                        *slot = Some(mon);
                    }
                } else if let Some(slot) = self.pane_owner.get_mut(i) {
                    *slot = None;
                }
            }
        }
        let ctx = MonitorSyncContext {
            instances,
            target_mons: &target_mons,
            layout_sizes: &layout_sizes,
            shown: &shown,
            slots: &self.slots,
            cached_panes: &self.cached_panes,
        };
        for m in 0..self.outputs.len() {
            let previewing_other = self.is_previewing_other_monitor(m);
            let display_mon = self.stage_target_monitor(m);
            let Some(&bounds) = self.monitors.get(m) else {
                continue;
            };
            let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut) else {
                continue;
            };
            w.set_session_any_visible(any_visible);
            w.sync_monitor_panes(m, display_mon, previewing_other, bounds, &ctx);
        }
        told
    }
}
