//! Windows Studio, Shell UI, Overlay, Layer 1 toast, and Performance HUD hooks.

use std::sync::Arc;
use std::time::Instant;

use peerparty_layout::{LayoutStudio, StudioSync};
use peerparty_shell_ui as shell_ui;

use super::crate_exports;
use crate::compositor::CompositorWindow;
use crate::{SessionHost, perf};

#[derive(Default)]
pub(crate) struct StudioPlatformState;

impl StudioPlatformState {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn reset(&mut self) {}

    pub(crate) fn clear_other_monitor(
        &mut self,
        _compositor: Option<&CompositorWindow>,
        _active_mon: usize,
    ) {
    }

    pub(crate) fn clear_if_changed(
        &mut self,
        _compositor: Option<&CompositorWindow>,
        _active_mon: usize,
        _studio: &mut LayoutStudio,
    ) {
    }

    pub(crate) fn record_gpu_monitor(&mut self, _active_mon: usize) {}

    pub(crate) fn on_monitor_recreated(&mut self, _mon: usize, _studio: &mut LayoutStudio) {}

    pub(crate) fn remap_monitors(&mut self, _map_mon: impl Fn(usize) -> Option<usize>) {}

    pub(crate) fn present_software_studio(
        &mut self,
        _compositor: Option<&CompositorWindow>,
        _active_mon: usize,
        _monitor_count: usize,
        _studio: &mut LayoutStudio,
    ) {
    }
}

#[derive(Default)]
pub(crate) struct PerfHudPlatformState {
    pub(crate) hud_gen: Option<u64>,
    pub(crate) hud_pushed: bool,
}

impl PerfHudPlatformState {
    pub(crate) fn invalidate_hud(&mut self) {
        self.hud_gen = None;
    }
}

pub(crate) fn mark_shell_dirty_if_needed(
    _ui: &mut shell_ui::ShellUi,
    _use_gpu: bool,
    _need_snapshot: bool,
) {
}

pub(crate) fn present_shell_frame(
    c: &mut CompositorWindow,
    _ui: &mut shell_ui::ShellUi,
    shell_mon: usize,
    use_gpu: bool,
    gpu_frame: Option<(
        peerparty_gfx::gpu_egui::EguiLayer,
        eframe::egui::TexturesDelta,
    )>,
    stage_arg: Option<([u32; 2], [f32; 4])>,
) -> bool {
    c.set_stage_transform(shell_mon, stage_arg);
    if use_gpu && let Some((layer, delta)) = gpu_frame {
        c.set_overlay_ui(shell_mon, Some(layer), delta);
    }
    false
}

pub(crate) fn clear_pane_toast(compositor: Option<&mut CompositorWindow>, i: usize) {
    if let Some(c) = compositor {
        c.set_pane_toast(i, None);
    }
}

pub(crate) fn uses_compositor_overlay(
    _compositor: Option<&CompositorWindow>,
    _shell_monitor: Option<usize>,
    _i: usize,
) -> bool {
    false
}

pub(crate) fn needs_software_recomposite(_host: &SessionHost, _i: usize) -> bool {
    false
}

pub(crate) fn present_composited_panes(_host: &SessionHost, _i: usize) -> Option<usize> {
    None
}

pub(crate) fn on_pane_overlay_hidden_fallback(_host: &mut SessionHost, _i: usize) {}

pub(crate) fn frame_compositor_toasts_pre(_host: &mut SessionHost, _scale: f32, _time: f64) {}

pub(crate) fn try_compositor_pane_toast(
    host: &mut SessionHost,
    i: usize,
    scale: f32,
    time: f64,
) -> bool {
    // In composited split screen, draw toasts inside each pane in Layer 1 so they
    // scale with the pane and stay under the Shell UI / Layout Studio.
    if !host.compositor.as_ref().is_some_and(|c| c.has_gpu_toast(i)) {
        return false;
    }
    let Some(p) = host.overlay.panes.get_mut(i) else {
        return true;
    };
    p.toasts_held = None;
    let Some(r) = host.pane_rect(i) else {
        if let Some(p) = host.overlay.panes.get_mut(i) {
            p.render.hide_toast_window();
        }
        if let Some(c) = host.compositor.as_mut() {
            c.set_pane_toast(i, None);
        }
        return true;
    };
    let update = {
        let Some(p) = host.overlay.panes.get_mut(i) else {
            return true;
        };
        p.render.toasts_compositor(&mut p.overlay, r, scale, time)
    };
    if let Some(update) = update
        && let Some(c) = host.compositor.as_mut()
    {
        c.set_pane_toast(i, update);
    }
    true
}

/// Updates optional RTSS-style top-left per-pane Performance HUDs during live play
/// at 2 Hz on Windows Layer 1 GPU quads. Does zero sampling or allocation when `Off`.
pub(crate) fn frame_perf_hud(host: &mut SessionHost) {
    let mode = perf::PerfHudMode::from_pref(&host.prefs.perf_hud);
    if mode == perf::PerfHudMode::Off {
        if host.perf.platform_hud.hud_pushed {
            host.perf.platform_hud.hud_pushed = false;
            host.perf.platform_hud.hud_gen = None;
            if let Some(c) = host.compositor.as_mut() {
                for i in 0..host.instances.len() {
                    c.set_pane_hud(i, None);
                }
            }
        }
        return;
    }
    if host.compositor.as_ref().is_none_or(|c| c.hwnd() == 0) {
        return;
    }
    if host
        .perf
        .monitor
        .needs_sample(host.instances.len(), perf::SampleMode::Full, Instant::now())
    {
        let target_hz = host.cached_monitor_refresh_hz(0);
        let diag = host.diag_context();
        perf::sample_instances(
            &mut host.perf.monitor,
            &host.instances,
            host.compositor.as_ref(),
            target_hz,
            &host.perf.monitor_refresh_hz,
            diag,
            perf::SampleMode::Full,
        );
    }
    let (snap_gen, snap) = host.perf.monitor.snapshot_with_gen();
    if snap_gen == 0 || host.perf.platform_hud.hud_gen == Some(snap_gen) {
        return;
    }
    host.perf.platform_hud.hud_gen = Some(snap_gen);
    let scale = host.prefs.overlay_scale;
    let time = host.lifecycle.started.elapsed().as_secs_f64();
    let show_graph = host.prefs.ui.perf_hud_graph;
    let sync = host.studio_sync();
    let global_cap = match *host.perf.fps_cap {
        peerparty_rt::launch_types::FpsCap::Fixed(n) => n,
        _ => 0,
    };
    let Some((display_panes, upscale)) = host
        .compositor
        .as_ref()
        .map(|c| (c.display_panes(), c.upscale()))
    else {
        return;
    };
    let mut updates: Vec<(usize, Option<Arc<crate_exports::gpu::PaneToast>>)> =
        Vec::with_capacity(host.instances.len());
    for (i, inst) in host.instances.iter().enumerate() {
        if inst.is_gone() || host.overlay.panes.get(i).is_some_and(|p| p.visible) {
            updates.push((i, None));
            continue;
        }
        let Some(pr) = display_panes
            .get(i)
            .copied()
            .filter(|p| p.width >= 120 && p.height >= 60)
        else {
            updates.push((i, None));
            continue;
        };
        let Some(copy) = snap.copies.get(i) else {
            updates.push((i, None));
            continue;
        };
        let cap = host
            .perf
            .pane_fps_caps
            .get(i)
            .copied()
            .flatten()
            .unwrap_or(global_cap);
        let tfps = if cap > 0 {
            f32::from(cap)
        } else {
            let hz = copy.monitor_hz.max(30) as f32;
            match sync {
                StudioSync::Half => hz * 0.5,
                StudioSync::Third => hz / 3.0,
                _ => hz,
            }
        };
        let hud = host
            .perf
            .hud_renderer
            .render_win_hud(peerparty_perf::hud::HudRenderArgs {
                pane_w: pr.width,
                pane_h: pr.height,
                scale,
                time,
                copy,
                target_fps: tfps,
                mode,
                show_graph,
                upscale,
            });
        updates.push((i, hud));
    }
    if let Some(c) = host.compositor.as_mut() {
        for (i, hud) in updates {
            c.set_pane_hud(i, hud);
        }
    }
    host.perf.platform_hud.hud_pushed = true;
}
