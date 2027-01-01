//! Windows Layer 1 toast and Performance HUD presentation hooks.

use std::sync::Arc;
use std::time::Instant;

use peerparty_gfx::gpu;

use crate::{SessionHost, perf};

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
    let mut updates: Vec<(usize, Option<Arc<gpu::PaneToast>>)> =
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
        let tfps = perf::hud_target_fps(
            host.perf.pane_fps_caps.get(i).copied().flatten(),
            global_cap,
            copy.monitor_hz,
            sync,
        );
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
