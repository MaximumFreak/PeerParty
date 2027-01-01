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
        let n = instances.len();
        let mut layout_buf = [HIDDEN; 8];
        let mut mons_buf = [0usize; 8];
        let mut layout_vec: Vec<PaneRect> = Vec::new();
        let mut mons_vec: Vec<usize> = Vec::new();
        let (layout_sizes, target_mons) = split_sync_buffers(
            n,
            &mut layout_buf,
            &mut mons_buf,
            &mut layout_vec,
            &mut mons_vec,
        );
        for (i, inst) in instances.iter_mut().enumerate() {
            let mon = self.pane_monitor(i);
            if let Some(m_slot) = target_mons.get_mut(i) {
                *m_slot = mon;
            }
            let mb = self.monitor_bounds(mon);
            let Some(pane) = self.screen_pane(i) else {
                continue;
            };
            let (vw, vh) = self.virtual_size(i).unwrap_or((pane.width, pane.height));
            let told_pane = PaneRect {
                x: pane.x,
                y: pane.y,
                width: vw,
                height: vh,
            };
            if let Some(l_slot) = layout_sizes.get_mut(i) {
                *l_slot = PaneRect {
                    x: pane.x.saturating_sub(mb.x),
                    y: pane.y.saturating_sub(mb.y),
                    width: vw,
                    height: vh,
                };
            }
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
        let zoomed_shown = self.zoomed.then(|| self.display_panes());
        let shown: &[PaneRect] = zoomed_shown.as_deref().unwrap_or(&self.panes);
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
            target_mons,
            layout_sizes,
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

fn split_sync_buffers<'a>(
    n: usize,
    layout_buf: &'a mut [PaneRect; 8],
    mons_buf: &'a mut [usize; 8],
    layout_vec: &'a mut Vec<PaneRect>,
    mons_vec: &'a mut Vec<usize>,
) -> (&'a mut [PaneRect], &'a mut [usize]) {
    if n <= layout_buf.len() {
        (
            layout_buf.get_mut(..n).unwrap_or(&mut []),
            mons_buf.get_mut(..n).unwrap_or(&mut []),
        )
    } else {
        layout_vec.resize(n, HIDDEN);
        mons_vec.resize(n, 0);
        (layout_vec.as_mut_slice(), mons_vec.as_mut_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_buffers_use_stack_up_to_8_and_vec_above_8() {
        for n in [0usize, 1, 4, 8] {
            let mut layout_buf = [HIDDEN; 8];
            let mut mons_buf = [0usize; 8];
            let mut layout_vec = Vec::new();
            let mut mons_vec = Vec::new();
            let (layouts, mons) = split_sync_buffers(
                n,
                &mut layout_buf,
                &mut mons_buf,
                &mut layout_vec,
                &mut mons_vec,
            );
            assert_eq!(layouts.len(), n);
            assert_eq!(mons.len(), n);
            assert!(layout_vec.is_empty());
            assert!(mons_vec.is_empty());
        }
        for n in [9usize, 12] {
            let mut layout_buf = [HIDDEN; 8];
            let mut mons_buf = [0usize; 8];
            let mut layout_vec = Vec::new();
            let mut mons_vec = Vec::new();
            let (layouts, mons) = split_sync_buffers(
                n,
                &mut layout_buf,
                &mut mons_buf,
                &mut layout_vec,
                &mut mons_vec,
            );
            assert_eq!(layouts.len(), n);
            assert_eq!(mons.len(), n);
            assert_eq!(layout_vec.len(), n);
            assert_eq!(mons_vec.len(), n);
        }
    }
}
