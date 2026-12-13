use std::time::Instant;

use super::super::*;

impl SessionHost {
    /// Each copy's corner notifications, inside its own pane, while its overlay is closed.
    pub(in super::super) fn frame_toasts(&mut self) {
        let front = self.in_front();
        let shell_open = self.shell_active();
        let time = self.started.elapsed().as_secs_f64();
        let scale = self.prefs.overlay_scale;
        platform::frame_compositor_toasts_pre(self, scale, time);
        for i in 0..self.overlay.panes.len() {
            if self.overlay.panes[i].visible {
                platform::clear_pane_toast(self.compositor.as_mut(), i);
                continue;
            }
            if self.instances[i].is_gone() || !self.overlay.panes[i].overlay.has_toasts() {
                self.overlay.panes[i].render.hide_toast_window();
                platform::clear_pane_toast(self.compositor.as_mut(), i);
                self.overlay.panes[i].toasts_held = None;
                if let Some(f) = self.instances[i].frame.as_mut() {
                    f.hide();
                }
                continue;
            }
            if platform::try_compositor_pane_toast(self, i, scale, time) {
                continue;
            }
            // A toast in a window of its own is topmost: while another program or the
            // split-screen shell UI is in front it would sit over it, so it waits (one
            // drawn inside the game goes wherever the game goes), and the time away
            // doesn't count against it (the last three are kept).
            let ingame = self.use_ingame_for(i);
            if !(ingame && self.instances[i].frame.is_some()) && (!front || shell_open) {
                let p = &mut self.overlay.panes[i];
                p.render.hide_toast_window();
                let now = Instant::now();
                if let Some(last) = p.toasts_held.replace(now) {
                    p.overlay.delay_toasts(now - last);
                }
                continue;
            }
            self.overlay.panes[i].toasts_held = None;
            let Some(r) = self.pane_rect(i) else {
                self.overlay.panes[i].render.hide_toast_window();
                continue;
            };
            let frames = self.instances[i]
                .viewport
                .as_ref()
                .filter(|v| ingame && v.width > 100 && v.height > 100)
                .map(|v| (v.width, v.height));
            let p = &mut self.overlay.panes[i];
            p.render.fonts();
            p.render.toasts(
                &mut self.instances[i],
                &mut p.overlay,
                ingame,
                r,
                frames,
                scale,
                time,
            );
        }
    }

    /// Updates optional RTSS-style top-left per-pane Performance HUDs during live play
    /// at 2 Hz (Windows Layer 1 GPU quad; Linux handled inside `frame_compositor_toasts_pre`).
    /// Does zero sampling or allocation when `PerfHudMode::Off`.
    pub(in super::super) fn frame_perf_hud(&mut self) {
        platform::frame_perf_hud(self);
    }
}
