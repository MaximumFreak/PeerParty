//! Unix Vulkan compositor toast and performance HUD rendering (GPU egui & CPU fallback).

use std::sync::Arc;
use std::time::Instant;

use peerparty_gfx::vkblit;
use peerparty_layout::StudioSync;

use crate::session_overlay::unix_toast_hud;
use crate::{SessionHost, perf};

/// Composites lightweight corner toasts (and optional 2 Hz RTSS performance HUDs)
/// directly onto each active Linux/SteamOS Vulkan compositor monitor whenever no full
/// `ShellUi`, `LayoutStudio`, or Compact Overlay owns that monitor.
pub(crate) fn frame_compositor_toasts_pre(host: &mut SessionHost, scale: f32, time: f64) {
    let hud_mode = perf::PerfHudMode::from_pref(&host.prefs.perf_hud);
    let hud_active = hud_mode != perf::PerfHudMode::Off;
    if !hud_active && !host.overlay.panes.iter().any(|p| p.overlay.has_toasts()) {
        if let Some(c) = host.compositor.as_mut() {
            let mon_count = c.monitors().len();
            for mon in 0..mon_count {
                if c.has_unix_toast_output(mon) && c.update_unix_toast_key(mon, None) {
                    c.set_toast_pixels(mon, None);
                }
            }
        }
        return;
    }
    let (hud_tick, perf_snap) = sample_unix_hud_snapshot(host, hud_active);
    let mut mons_stack = [(0u32, 0u32); 8];
    let mut mons_vec = Vec::new();
    let mut panes_stack = [peerparty_protocol::session::PaneRect {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    }; 8];
    let mut panes_vec = Vec::new();
    let mut pmons_stack = [0usize; 8];
    let mut pmons_vec = Vec::new();
    let (mon_dims, display_panes, pane_monitors, upscale) = {
        let Some(c) = host.compositor.as_ref() else {
            return;
        };
        let mon_src = c.monitors();
        let mons: &[(u32, u32)] = if mon_src.len() <= mons_stack.len() {
            for (slot, m) in mons_stack.iter_mut().zip(mon_src.iter()) {
                *slot = (m.width, m.height);
            }
            mons_stack.get(..mon_src.len()).unwrap_or(&[])
        } else {
            mons_vec.clear();
            mons_vec.extend(mon_src.iter().map(|m| (m.width, m.height)));
            mons_vec.as_slice()
        };
        let panes_cow = c.display_panes_cow();
        let panes: &[peerparty_protocol::session::PaneRect] =
            if panes_cow.len() <= panes_stack.len() {
                for (slot, &p) in panes_stack.iter_mut().zip(panes_cow.iter()) {
                    *slot = p;
                }
                panes_stack.get(..panes_cow.len()).unwrap_or(&[])
            } else {
                panes_vec.clear();
                panes_vec.extend_from_slice(&panes_cow);
                panes_vec.as_slice()
            };
        let p_count = host.overlay.panes.len();
        let pmons: &[usize] = if p_count <= pmons_stack.len() {
            for (i, slot) in pmons_stack.iter_mut().take(p_count).enumerate() {
                *slot = c.pane_monitor(i);
            }
            pmons_stack.get(..p_count).unwrap_or(&[])
        } else {
            pmons_vec.clear();
            pmons_vec.extend((0..p_count).map(|i| c.pane_monitor(i)));
            pmons_vec.as_slice()
        };
        (mons, panes, pmons, c.upscale())
    };
    let mon_count = mon_dims.len();
    let studio_mon = host.shell.studio.active.then(|| {
        host.shell
            .studio
            .active_monitor
            .min(mon_count.saturating_sub(1))
    });
    let sync = host.studio_sync();
    let global_cap = match *host.perf.fps_cap {
        peerparty_rt::launch_types::FpsCap::Fixed(n) => n,
        _ => 0,
    };
    let show_graph = host.prefs.ui.perf_hud_graph;
    for (mon, &(mon_w, mon_h)) in mon_dims.iter().enumerate() {
        let Some(use_gpu_egui) = host
            .compositor
            .as_ref()
            .filter(|c| c.has_unix_toast_output(mon))
            .map(|c| c.supports_gpu_overlay(mon))
        else {
            continue;
        };
        let owner = host.shell.monitor_overlay_owner.get(mon).copied().flatten();
        let (mw, mh) = (mon_w as usize, mon_h as usize);
        let allowed =
            unix_toast_hud::unix_monitor_allows_toast(mon, host.shell.monitor, studio_mon, owner)
                && mw > 0
                && mh > 0;
        let (active_panes, hud_panes) = collect_unix_monitor_toast_panes(
            host,
            mon,
            allowed,
            hud_active,
            pane_monitors,
            display_panes,
        );
        let key = unix_toast_hud::unix_monitor_toast_key_with_hud(
            mon_w,
            mon_h,
            scale,
            &active_panes,
            if hud_panes.is_empty() {
                None
            } else {
                hud_tick.map(|t| (t, hud_mode as u8, u8::from(show_graph)))
            },
            use_gpu_egui,
        );
        let changed = host
            .compositor
            .as_mut()
            .is_some_and(|c| c.update_unix_toast_key(mon, key));
        if !changed {
            continue;
        }
        if key.is_none() {
            if let Some(c) = host.compositor.as_ref() {
                c.set_toast_pixels(mon, None);
            }
            continue;
        }
        let args = UnixToastRenderArgs {
            mon,
            mon_w,
            mon_h,
            scale,
            time,
            hud_panes: &hud_panes,
            perf_snap: perf_snap.as_deref(),
            global_cap,
            sync,
            hud_mode,
            show_graph,
            upscale,
            active_panes: &active_panes,
        };
        if use_gpu_egui {
            render_unix_monitor_toasts_gpu(host, args);
            continue;
        }
        render_unix_monitor_toasts_cpu(host, args);
    }
}

pub(crate) fn try_compositor_pane_toast(
    host: &mut SessionHost,
    i: usize,
    _scale: f32,
    _time: f64,
) -> bool {
    let has_out = host
        .compositor
        .as_ref()
        .is_some_and(|c| c.has_unix_toast_output(c.pane_monitor(i)));
    if !has_out {
        return false;
    }
    if let Some(pane) = host.overlay.panes.get_mut(i) {
        pane.toasts_held = None;
    }
    if let Some(f) = host
        .instances
        .get_mut(i)
        .and_then(|inst| inst.frame.as_mut())
    {
        f.hide();
    }
    true
}

pub(crate) fn frame_perf_hud(_host: &mut SessionHost) {}

fn sample_unix_hud_snapshot(
    host: &mut SessionHost,
    hud_active: bool,
) -> (Option<u64>, Option<Arc<perf::PerfSnapshot>>) {
    if !hud_active {
        return (None, None);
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
    (Some(snap_gen), Some(snap))
}

type ToastPane = (
    usize,
    peerparty_protocol::session::PaneRect,
    Vec<(String, String)>,
);
type HudPane = (usize, peerparty_protocol::session::PaneRect);

fn collect_unix_monitor_toast_panes(
    host: &mut SessionHost,
    mon: usize,
    allowed: bool,
    hud_active: bool,
    pane_monitors: &[usize],
    display_panes: &[peerparty_protocol::session::PaneRect],
) -> (Vec<ToastPane>, Vec<HudPane>) {
    let mut active_panes = Vec::new();
    let mut hud_panes = Vec::new();
    if !allowed {
        return (active_panes, hud_panes);
    }
    for (i, pane_ov) in host.overlay.panes.iter_mut().enumerate() {
        if pane_monitors.get(i).copied() != Some(mon)
            || pane_ov.visible
            || host.instances.get(i).is_none_or(|inst| inst.is_gone())
        {
            continue;
        }
        let Some(pr) = display_panes
            .get(i)
            .copied()
            .filter(|p| p.width > 0 && p.height > 0)
        else {
            continue;
        };
        if hud_active && pr.width >= 120 && pr.height >= 60 {
            hud_panes.push((i, pr));
        }
        if pane_ov.overlay.has_toasts() {
            let list = pane_ov.overlay.toast_list();
            if !list.is_empty() {
                active_panes.push((i, pr, list));
            }
        }
    }
    (active_panes, hud_panes)
}

struct UnixToastRenderArgs<'a> {
    mon: usize,
    mon_w: u32,
    mon_h: u32,
    scale: f32,
    time: f64,
    hud_panes: &'a [HudPane],
    perf_snap: Option<&'a perf::PerfSnapshot>,
    global_cap: u16,
    sync: StudioSync,
    hud_mode: perf::PerfHudMode,
    show_graph: bool,
    upscale: bool,
    active_panes: &'a [ToastPane],
}

fn render_unix_monitor_toasts_gpu(host: &mut SessionHost, args: UnixToastRenderArgs<'_>) {
    let need_snapshot = host
        .compositor
        .as_ref()
        .is_none_or(|c| c.needs_unix_toast_gpu_snapshot(args.mon));
    let toast_rects: Vec<(usize, peerparty_protocol::session::PaneRect)> = args
        .active_panes
        .iter()
        .map(|&(i, pr, _)| (i, pr))
        .collect();
    let panes = &mut host.overlay.panes;
    let (layer, mut out_delta, raw_delta_non_empty) =
        host.perf.platform_hud.unix_toast_gpu.render_monitor(
            unix_toast_hud::ToastMonitorFrame {
                mon_w: args.mon_w,
                mon_h: args.mon_h,
                scale: args.scale,
                time: args.time,
                hud_panes: args.hud_panes,
                perf_snap: args.perf_snap,
                pane_fps_caps: &host.perf.pane_fps_caps,
                global_cap: args.global_cap,
                sync: args.sync,
                hud_mode: args.hud_mode,
                show_graph: args.show_graph,
                upscale: args.upscale,
                toast_panes: &toast_rects,
                need_snapshot,
            },
            |i, ui| panes.get_mut(i).and_then(|p| p.overlay.toasts_frame(ui)),
        );
    if let Some(c) = host.compositor.as_mut() {
        c.set_toast_ui(args.mon, layer, out_delta);
        c.mark_unix_toast_gpu_seeded(args.mon, true);
        if raw_delta_non_empty {
            c.invalidate_other_unix_toast_gpu_seeds(args.mon);
        }
    } else {
        out_delta.clear();
    }
}

/// CPU OverlayPixels fallback strictly when the Vulkan swap chain lacks native GPU egui.
fn render_unix_monitor_toasts_cpu(host: &mut SessionHost, args: UnixToastRenderArgs<'_>) {
    use unix_toast_hud::blend_canvas_into_monitor_rgba as blend;
    if let Some(c) = host.compositor.as_mut() {
        c.mark_unix_toast_gpu_seeded(args.mon, false);
    }
    let (mw, mh) = (args.mon_w as usize, args.mon_h as usize);
    let Some(rgba_len) = mw.checked_mul(mh).and_then(|n| n.checked_mul(4)) else {
        return;
    };
    let mut rgba = vec![0u8; rgba_len];
    let mut any_drawn = false;
    if let Some(snap) = args.perf_snap {
        for &(i, pr) in args.hud_panes {
            let Some(copy) = snap.copies.get(i) else {
                continue;
            };
            let tfps = perf::hud_target_fps(
                host.perf.pane_fps_caps.get(i).copied().flatten(),
                args.global_cap,
                copy.monitor_hz,
                args.sync,
            );
            if let Some((ox, oy, _, _)) =
                host.perf
                    .hud_renderer
                    .rasterize_pane(peerparty_perf::hud::HudRenderArgs {
                        pane_w: pr.width,
                        pane_h: pr.height,
                        scale: args.scale,
                        time: args.time,
                        copy,
                        target_fps: tfps,
                        mode: args.hud_mode,
                        show_graph: args.show_graph,
                        upscale: args.upscale,
                    })
            {
                let c = host.perf.hud_renderer.canvas();
                blend(&mut rgba, mw, mh, c, pr.x + ox, pr.y + oy);
                any_drawn = true;
            }
        }
    }
    for &(i, pr, _) in args.active_panes {
        let Some(p) = host.overlay.panes.get_mut(i) else {
            continue;
        };
        if let Some((ox, oy, canvas)) = p.render.rasterize_toast_for_pane(
            &mut p.overlay,
            pr.width,
            pr.height,
            args.scale,
            args.time,
        ) {
            blend(&mut rgba, mw, mh, canvas, pr.x + ox, pr.y + oy);
            any_drawn = true;
        }
    }
    let ov = any_drawn.then(|| {
        Arc::new(vkblit::OverlayPixels {
            width: args.mon_w,
            height: args.mon_h,
            rgba,
        })
    });
    if let Some(c) = host.compositor.as_ref() {
        c.set_toast_pixels(args.mon, ov);
    }
}
