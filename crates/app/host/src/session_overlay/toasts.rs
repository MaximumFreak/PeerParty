use std::time::Instant;

use super::super::*;

/// Parameters for [`OverlayController::frame_pane_toast_fallback`].
pub(in super::super) struct PaneToastFallbackArgs<'a> {
    pub i: usize,
    pub inst: &'a mut InstanceConn,
    pub rect: Option<Rect>,
    pub ingame: bool,
    pub front: bool,
    pub shell_open: bool,
    pub scale: f32,
    pub time: f64,
}

impl OverlayController {
    /// Renders or delays a single pane's corner notifications when not handled directly
    /// by the compositor's native toast layer.
    pub(in super::super) fn frame_pane_toast_fallback(&mut self, args: PaneToastFallbackArgs<'_>) {
        let PaneToastFallbackArgs {
            i,
            inst,
            rect,
            ingame,
            front,
            shell_open,
            scale,
            time,
        } = args;
        // A toast in a window of its own is topmost: while another program or the
        // split-screen shell UI is in front it would sit over it, so it waits (one
        // drawn inside the game goes wherever the game goes), and the time away
        // doesn't count against it (the last three are kept).
        if !(ingame && inst.frame.is_some()) && (!front || shell_open) {
            let p = &mut self.panes[i];
            p.render.hide_toast_window();
            let now = Instant::now();
            if let Some(last) = p.toasts_held.replace(now) {
                p.overlay.delay_toasts(now - last);
            }
            return;
        }
        self.panes[i].toasts_held = None;
        let Some(r) = rect else {
            self.panes[i].render.hide_toast_window();
            return;
        };
        let frames = inst
            .viewport
            .as_ref()
            .filter(|v| ingame && v.width > 100 && v.height > 100)
            .map(|v| (v.width, v.height));
        let p = &mut self.panes[i];
        p.render.fonts();
        p.render.toasts(overlay_render::ToastDrawArgs {
            inst,
            overlay: &mut p.overlay,
            ingame,
            r,
            frames,
            overlay_scale: scale,
            time,
        });
    }
}

/// Each copy's corner notifications, inside its own pane, while its overlay is closed.
pub(in super::super) fn frame_toasts(host: &mut SessionHost) {
    let front = host.in_front();
    let shell_open = host.shell_active();
    let time = host.lifecycle.started.elapsed().as_secs_f64();
    let scale = host.prefs.overlay_scale;
    platform::frame_compositor_toasts_pre(host, scale, time);
    for i in 0..host.overlay.panes.len() {
        if host.overlay.panes[i].visible {
            platform::clear_pane_toast(host.compositor.as_mut(), i);
            continue;
        }
        if host.instances[i].is_gone() || !host.overlay.panes[i].overlay.has_toasts() {
            host.overlay.panes[i].render.hide_toast_window();
            platform::clear_pane_toast(host.compositor.as_mut(), i);
            host.overlay.panes[i].toasts_held = None;
            if let Some(f) = host.instances[i].frame.as_mut() {
                f.hide();
            }
            continue;
        }
        if platform::try_compositor_pane_toast(host, i, scale, time) {
            continue;
        }
        let ingame = session_overlay::use_ingame_for(&host.instances[i], &host.prefs);
        let rect = if !(ingame && host.instances[i].frame.is_some()) && (!front || shell_open) {
            None
        } else {
            host.pane_rect(i)
        };
        host.overlay
            .frame_pane_toast_fallback(PaneToastFallbackArgs {
                i,
                inst: &mut host.instances[i],
                rect,
                ingame,
                front,
                shell_open,
                scale,
                time,
            });
    }
}
