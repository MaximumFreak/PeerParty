use std::time::Instant;

use super::*;
use peerparty_display::desktop;
use peerparty_shell_ui as shell_ui;

mod layout;
mod view;

pub(super) use layout::{build_studio_info, close_layout_studio, frame_studio, open_layout_studio};
#[cfg(test)]
pub(crate) use session_actions::match_named_layout_preset;

/// Runs one tick of the Unified Zoom-Out Top-Tab Shell (`Session` · `Layout` · `Inputs` ·
/// `Performance` · `Play Together` · `Settings`) on Monitor 0's Layer 2 GPU swap chain.
pub(super) fn frame_shell(host: &mut SessionHost, accept_input: bool) {
    frame_shell_inner(host, accept_input, ShellPresentMode::Normal);
}

pub(super) fn frame_shell_inner(
    host: &mut SessionHost,
    accept_input: bool,
    mode: ShellPresentMode,
) {
    let shell_mon = host.shell.monitor.unwrap_or(0);
    let Some((shell_mon, mon_bounds, mon_count, active_mon_bounds)) = host
        .compositor
        .as_ref()
        .filter(|c| c.hwnd() != 0)
        .and_then(|c| {
            let mons = c.monitors();
            let clamped = shell_mon.min(mons.len().saturating_sub(1));
            let active = host
                .shell
                .ui
                .studio
                .active_monitor
                .min(mons.len().saturating_sub(1));
            let clamped_bounds = mons.get(clamped).copied()?;
            Some((
                clamped,
                clamped_bounds,
                mons.len().max(1),
                mons.get(active).copied().unwrap_or(clamped_bounds),
            ))
        })
    else {
        session_shell::finish_shell_close(host, "compositor unavailable");
        return;
    };
    // Request a background telemetry refresh at most every ~500ms while shell is open
    // so the Performance badge and top-bar FPS readout stay live with zero main-thread blocking.
    if host
        .perf
        .monitor
        .needs_sample(host.instances.len(), perf::SampleMode::Full, Instant::now())
    {
        let target_hz = host
            .perf
            .cached_monitor_refresh_hz(shell_mon, host.compositor.as_ref());
        let diag = host
            .perf
            .diag_context(host.compositor.as_ref(), &host.instances);
        let _ = perf::sample_instances(
            &mut host.perf.monitor,
            &host.instances,
            host.compositor.as_ref(),
            target_hz,
            &host.perf.monitor_refresh_hz,
            diag,
            perf::SampleMode::Full,
        );
    }
    let (perf_gen, perf_snap) = host.perf.monitor.snapshot_with_gen();
    let fast_sig = host.shell.fast_sig(super::session_shell::FastSigCtx {
        shell_mon,
        mon_count,
        active_mon_bounds,
        focus: *host.focus,
        instances: &host.instances,
        compositor: host.compositor.as_ref(),
        routing: &host.input.routing,
        pads: &host.input.pads,
        input: &mut host.input.hub,
    });
    host.shell.sync_fast_sig(fast_sig);
    let view_gen = host.view_gen();
    let pad = host.shell_pad(shell_mon);
    let use_gpu = host
        .compositor
        .as_ref()
        .is_some_and(|c| c.supports_gpu_overlay(shell_mon));
    let comp_hwnd = host
        .compositor
        .as_ref()
        .map_or(0usize, |c| c.hwnd_for_monitor(shell_mon) as usize);
    let dpi_scale = ShellState::dpi_scale(host.compositor.as_ref(), shell_mon, mon_bounds);
    let need_snapshot = host
        .shell
        .monitor_overlay_owner
        .get(shell_mon)
        .copied()
        .flatten()
        != Some(OverlayOwner::Shell);
    if mode != ShellPresentMode::Normal {
        host.shell.ui.mark_dirty();
    }
    platform::mark_shell_dirty_if_needed(&mut host.shell.ui, use_gpu, need_snapshot);
    let hw_cursor = cfg!(windows) && use_gpu && !host.overlay.under_gamebar;
    host.shell
        .ui
        .set_hardware_cursor(hw_cursor, (mon_bounds.x, mon_bounds.y));
    let prev_cursor_vis = host.shell.ui.pointer_visible();
    let prev_cursor_icon = host.shell.ui.cursor_icon();
    let (actions, frame, stage_px) = if let Some(prepared) =
        host.shell.ui.prepare_tick(shell_ui::ShellPrepareTickArgs {
            screen_px: (mon_bounds.width, mon_bounds.height),
            dpi_scale,
            overlay_scale: host.prefs.overlay_scale,
            pad,
            view_gen,
            perf_gen,
            accept_input,
        }) {
        let studio_info = build_studio_info(host);
        let view = view::build_shell_session_view(host, mon_count);
        host.shell.ui.finish_tick(shell_ui::ShellFinishTickArgs {
            prepared,
            time: host.lifecycle.started.elapsed().as_secs_f64(),
            studio_info: &studio_info,
            view: &view,
            perf: &perf_snap,
            gpu_mode: use_gpu,
            hwnd: comp_hwnd,
        })
    } else {
        (Vec::new(), None, host.shell.ui.last_stage_px())
    };
    if mode == ShellPresentMode::Normal
        && (host.shell.ui.pointer_visible() != prev_cursor_vis
            || host.shell.ui.cursor_icon() != prev_cursor_icon)
    {
        let shell_front = desktop::in_front(std::process::id());
        host.update_pointer(shell_front, shell_front);
    }
    if mode == ShellPresentMode::WarmupOnly {
        if use_gpu
            && let Some((_layer, delta)) = frame
            && let Some(c) = host.compositor.as_mut()
        {
            host.shell.tex_cache.apply_delta(delta.clone());
            c.queue_overlay_delta(shell_mon, delta);
            host.shell.last_gpu_mon = Some(shell_mon);
            host.shell
                .set_monitor_overlay_owner(shell_mon, Some(OverlayOwner::Shell));
        }
        return;
    }
    let prev_gpu_mon = host.shell.last_gpu_mon;
    let clear_old_mon = prev_gpu_mon.filter(|&old| {
        old != shell_mon
            && !host.overlay.panes.iter().enumerate().any(|(i, p)| {
                p.visible
                    && host
                        .compositor
                        .as_ref()
                        .is_some_and(|c| c.pane_monitor(i) == old)
            })
    });
    let gpu_frame = if use_gpu {
        frame.map(|(layer, delta)| {
            let mut out_delta = if need_snapshot {
                host.shell.tex_cache.snapshot_delta()
            } else {
                eframe::egui::TexturesDelta::default()
            };
            host.shell.tex_cache.apply_delta(delta.clone());
            out_delta.append(delta);
            host.shell.last_gpu_mon = Some(shell_mon);
            host.shell
                .set_monitor_overlay_owner(shell_mon, Some(OverlayOwner::Shell));
            (layer, out_delta)
        })
    } else {
        None
    };
    if let Some(old_mon) = clear_old_mon {
        host.shell.set_monitor_overlay_owner(old_mon, None);
        host.shell.ui.mark_dirty();
    }
    let mut owner_updated = false;
    if let Some(c) = host.compositor.as_mut() {
        if let Some(old_mon) = clear_old_mon {
            c.clear_overlay_ui(old_mon);
        }
        let stage_arg = stage_px.map(|r| ([active_mon_bounds.width, active_mon_bounds.height], r));
        if mode == ShellPresentMode::AtomicHandoff && use_gpu {
            if let Some((layer, delta)) = gpu_frame {
                c.swap_underlay_to_overlay(shell_mon, Some(layer), delta, stage_arg);
            } else {
                c.swap_underlay_to_overlay(
                    shell_mon,
                    None,
                    eframe::egui::TexturesDelta::default(),
                    stage_arg,
                );
            }
        } else {
            owner_updated = platform::present_shell_frame(
                c,
                &mut host.shell.ui,
                shell_mon,
                use_gpu,
                gpu_frame,
                stage_arg,
            );
        }
    }
    if owner_updated {
        host.shell
            .set_monitor_overlay_owner(shell_mon, Some(OverlayOwner::Shell));
    }
    let fx = session_actions::apply_shell_actions(host, actions);
    if let Some(reason) = fx.close_shell {
        session_shell::finish_shell_close(host, reason);
    }
    if fx.close_studio {
        close_layout_studio(host);
    }
    if !host.shell.ui.is_visible() {
        session_shell::finish_shell_close(host, "zoom-in animation finished");
    }
}
