//! Unix Studio, Shell UI, and Compact Overlay compositor hooks.

use std::sync::Arc;

use peerparty_layout::LayoutStudio;
use peerparty_shell_ui as shell_ui;

use super::crate_exports;
use crate::compositor::CompositorWindow;
use crate::session_overlay::{UnixToastHudRenderer, unix_toast_hud};
use crate::{OverlayOwner, SessionHost};

#[derive(Default)]
pub(crate) struct StudioPlatformState {
    pub(crate) last_mon: Option<usize>,
}

impl StudioPlatformState {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn reset(&mut self) {
        self.last_mon = None;
    }

    pub(crate) fn clear_other_monitor(
        &mut self,
        compositor: Option<&CompositorWindow>,
        active_mon: usize,
    ) {
        if let Some(c) = compositor {
            if let Some(prev_mon) = self.last_mon.take()
                && prev_mon != active_mon
            {
                c.clear_overlay_ui(prev_mon);
            }
        } else {
            self.last_mon = None;
        }
    }

    pub(crate) fn clear_if_changed(
        &mut self,
        compositor: Option<&CompositorWindow>,
        active_mon: usize,
        studio: &mut LayoutStudio,
    ) {
        if let Some(prev_mon) = self.last_mon
            && prev_mon != active_mon
        {
            if let Some(c) = compositor {
                c.clear_overlay_ui(prev_mon);
            }
            self.last_mon = None;
            studio.mark_dirty();
        }
    }

    pub(crate) fn record_gpu_monitor(&mut self, active_mon: usize) {
        self.last_mon = Some(active_mon);
    }

    pub(crate) fn on_monitor_recreated(&mut self, mon: usize, studio: &mut LayoutStudio) {
        if self.last_mon == Some(mon) {
            self.last_mon = None;
            if studio.active {
                studio.mark_dirty();
            }
        }
    }

    pub(crate) fn remap_monitors(&mut self, map_mon: impl Fn(usize) -> Option<usize>) {
        self.last_mon = self.last_mon.and_then(map_mon);
    }

    pub(crate) fn present_software_studio(
        &mut self,
        compositor: Option<&CompositorWindow>,
        active_mon: usize,
        monitor_count: usize,
        studio: &mut LayoutStudio,
    ) {
        let target_mon = studio.active_monitor.min(monitor_count.saturating_sub(1));
        if let Some(prev_mon) = self.last_mon
            && prev_mon != target_mon
        {
            if let Some(c) = compositor {
                c.set_overlay_pixels(prev_mon, None);
            }
            self.last_mon = None;
            studio.mark_dirty();
        }
        if target_mon != active_mon {
            // Monitor changed mid-tick (e.g., pressing `M`); redraw next tick against
            // the new monitor's bounds and avoid uploading old-monitor pixels to it.
            studio.mark_dirty();
        } else if let Some(ov) = studio.take_overlay_pixels()
            && let Some(c) = compositor
        {
            c.set_overlay_pixels(target_mon, Some(ov));
            self.last_mon = Some(target_mon);
        }
    }
}

#[derive(Default)]
pub(crate) struct PerfHudPlatformState {
    pub(crate) unix_toast_gpu: UnixToastHudRenderer,
}

impl PerfHudPlatformState {
    pub(crate) fn invalidate_hud(&mut self) {}
}

pub(crate) fn mark_shell_dirty_if_needed(
    ui: &mut shell_ui::ShellUi,
    use_gpu: bool,
    need_snapshot: bool,
) {
    if !use_gpu && need_snapshot {
        ui.mark_dirty();
    }
}

pub(crate) fn present_shell_frame(
    c: &mut CompositorWindow,
    ui: &mut shell_ui::ShellUi,
    shell_mon: usize,
    use_gpu: bool,
    gpu_frame: Option<(
        peerparty_gfx::gpu_egui::EguiLayer,
        eframe::egui::TexturesDelta,
    )>,
    stage_arg: Option<([u32; 2], [f32; 4])>,
) -> bool {
    if use_gpu {
        if let Some((layer, delta)) = gpu_frame {
            c.set_overlay_ui_and_stage(shell_mon, Some(layer), delta, stage_arg);
        } else {
            c.set_stage_transform(shell_mon, stage_arg);
        }
        false
    } else if let Some(ov) = ui.take_overlay_pixels() {
        c.set_overlay_and_stage(shell_mon, Some(ov), stage_arg);
        true
    } else {
        c.set_stage_transform(shell_mon, stage_arg);
        false
    }
}

pub(crate) fn clear_pane_toast(_compositor: Option<&mut CompositorWindow>, _i: usize) {}

/// Whether copy `i`'s Compact Overlay composites directly onto its Linux/SteamOS
/// Vulkan compositor window rather than depending on in-game frame injection.
pub(crate) fn uses_compositor_overlay(
    compositor: Option<&CompositorWindow>,
    shell_monitor: Option<usize>,
    i: usize,
) -> bool {
    compositor.filter(|c| c.hwnd() != 0).is_some_and(|c| {
        let mon = c.pane_monitor(i);
        shell_monitor != Some(mon) && !c.is_companion_monitor(mon)
    })
}

pub(crate) fn needs_software_recomposite(host: &SessionHost, i: usize) -> bool {
    host.uses_compositor_overlay(i)
        && host.compositor.as_ref().is_some_and(|c| {
            let mon = c.pane_monitor(i);
            matches!(
                host.shell.monitor_overlay_owner.get(mon).copied().flatten(),
                None | Some(OverlayOwner::Shell)
            )
        })
}

/// Blits all open pane canvases on pane `i`'s monitor into a monitor-sized RGBA buffer
/// for the Unix Vulkan compositor fallback path, returning the target monitor index.
pub(crate) fn present_composited_panes(host: &SessionHost, i: usize) -> Option<usize> {
    if !host.uses_compositor_overlay(i) {
        return None;
    }
    let c = host.compositor.as_ref()?;
    let mon = c.pane_monitor(i);
    let mon_b = c.monitors().get(mon).copied().unwrap_or_else(|| c.bounds());
    let (mw, mh) = (mon_b.width as usize, mon_b.height as usize);
    if mw == 0 || mh == 0 {
        return None;
    }
    let rgba_len = mw.checked_mul(mh).and_then(|n| n.checked_mul(4))?;
    let mut rgba = vec![0u8; rgba_len];
    let display_panes = c.display_panes();
    for (k, pane_ov) in host.overlay.panes.iter().enumerate() {
        if pane_ov.visible
            && c.pane_monitor(k) == mon
            && let Some(pr) = display_panes.get(k)
        {
            unix_toast_hud::blit_canvas_into_monitor_rgba(
                &mut rgba,
                mw,
                mh,
                &pane_ov.render.render.canvas,
                pr.x,
                pr.y,
            );
        }
    }
    let ov = Arc::new(crate_exports::vkblit::OverlayPixels {
        width: mon_b.width,
        height: mon_b.height,
        rgba,
    });
    c.set_overlay_pixels(mon, Some(ov));
    Some(mon)
}

pub(crate) fn on_pane_overlay_hidden_fallback(host: &mut SessionHost, i: usize) {
    if let Some(mon) = host.compositor.as_ref().map(|c| c.pane_monitor(i))
        && host.shell.monitor != Some(mon)
        && !(host.shell.studio.active && host.shell.studio.active_monitor == mon)
    {
        host.set_monitor_overlay_owner(mon, None);
    }
}
