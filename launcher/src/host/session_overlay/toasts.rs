use std::time::Instant;

#[cfg(unix)]
use eframe::egui;

use super::super::*;

impl SessionHost {
    /// Each copy's corner notifications, inside its own pane, while its overlay is closed.
    pub(in super::super) fn frame_toasts(&mut self) {
        let front = self.in_front();
        let shell_open = self.shell_active();
        let time = self.started.elapsed().as_secs_f64();
        let scale = self.prefs.overlay_scale;
        #[cfg(unix)]
        self.frame_unix_compositor_toasts(scale, time);
        for i in 0..self.overlay.panes.len() {
            if self.overlay.panes[i].visible {
                #[cfg(windows)]
                if let Some(c) = self.compositor.as_mut() {
                    c.set_pane_toast(i, None);
                }
                continue;
            }
            if self.instances[i].is_gone() || !self.overlay.panes[i].overlay.has_toasts() {
                self.overlay.panes[i].render.hide_toast_window();
                #[cfg(windows)]
                if let Some(c) = self.compositor.as_mut() {
                    c.set_pane_toast(i, None);
                }
                self.overlay.panes[i].toasts_held = None;
                if let Some(f) = self.instances[i].frame.as_mut() {
                    f.hide();
                }
                continue;
            }
            // In composited split screen, draw toasts inside each pane in Layer 1 so they
            // scale with the pane and stay under the Shell UI / Layout Studio.
            #[cfg(windows)]
            if self.compositor.as_ref().is_some_and(|c| c.has_gpu_toast(i)) {
                self.overlay.panes[i].toasts_held = None;
                let Some(r) = self.pane_rect(i) else {
                    self.overlay.panes[i].render.hide_toast_window();
                    if let Some(c) = self.compositor.as_mut() {
                        c.set_pane_toast(i, None);
                    }
                    continue;
                };
                let update = {
                    let p = &mut self.overlay.panes[i];
                    p.render.toasts_compositor(&mut p.overlay, r, scale, time)
                };
                if let Some(update) = update
                    && let Some(c) = self.compositor.as_mut()
                {
                    c.set_pane_toast(i, update);
                }
                continue;
            }
            #[cfg(unix)]
            if self
                .compositor
                .as_ref()
                .is_some_and(|c| c.has_unix_toast_output(c.pane_monitor(i)))
            {
                self.overlay.panes[i].toasts_held = None;
                if let Some(f) = self.instances[i].frame.as_mut() {
                    f.hide();
                }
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
    /// at 2 Hz (Windows Layer 1 GPU quad; Linux handled inside `frame_unix_compositor_toasts`).
    /// Does zero sampling or allocation when `PerfHudMode::Off`.
    pub(in super::super) fn frame_perf_hud(&mut self) {
        #[cfg(windows)]
        {
            let mode = perf::PerfHudMode::from_pref(&self.prefs.perf_hud);
            if mode == perf::PerfHudMode::Off {
                if self.perf.hud_pushed {
                    self.perf.hud_pushed = false;
                    self.perf.hud_gen = None;
                    if let Some(c) = self.compositor.as_mut() {
                        for i in 0..self.instances.len() {
                            c.set_pane_hud(i, None);
                        }
                    }
                }
                return;
            }
            if self.compositor.as_ref().is_none_or(|c| c.hwnd() == 0) {
                return;
            }
            if self.perf.monitor.needs_sample(
                self.instances.len(),
                perf::SampleMode::Full,
                Instant::now(),
            ) {
                let target_hz = self.cached_monitor_refresh_hz(0);
                let diag = self.diag_context();
                perf::sample_instances(
                    &mut self.perf.monitor,
                    &self.instances,
                    self.compositor.as_ref(),
                    target_hz,
                    &self.perf.monitor_refresh_hz,
                    diag,
                    perf::SampleMode::Full,
                );
            }
            let (snap_gen, snap) = self.perf.monitor.snapshot_with_gen();
            if snap_gen == 0 || self.perf.hud_gen == Some(snap_gen) {
                return;
            }
            self.perf.hud_gen = Some(snap_gen);
            let scale = self.prefs.overlay_scale;
            let time = self.started.elapsed().as_secs_f64();
            let show_graph = self.prefs.perf_hud_graph;
            let sync = self.studio_sync();
            let global_cap = match *self.perf.fps_cap {
                crate::launch::FpsCap::Fixed(n) => n,
                _ => 0,
            };
            let Some((display_panes, upscale)) = self
                .compositor
                .as_ref()
                .map(|c| (c.display_panes(), c.upscale()))
            else {
                return;
            };
            let mut updates: Vec<(usize, Option<std::sync::Arc<super::super::gpu::PaneToast>>)> =
                Vec::with_capacity(self.instances.len());
            for (i, inst) in self.instances.iter().enumerate() {
                if inst.is_gone() || self.overlay.panes.get(i).is_some_and(|p| p.visible) {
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
                let cap = self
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
                let hud = self.perf.hud_renderer.render_win_hud(
                    pr.width, pr.height, scale, time, copy, tfps, mode, show_graph, upscale,
                );
                updates.push((i, hud));
            }
            if let Some(c) = self.compositor.as_mut() {
                for (i, hud) in updates {
                    c.set_pane_hud(i, hud);
                }
            }
            self.perf.hud_pushed = true;
        }
    }

    /// Composites lightweight corner toasts (and optional 2 Hz RTSS performance HUDs)
    /// directly onto each active Linux/SteamOS Vulkan compositor monitor whenever no full
    /// `ShellUi`, `LayoutStudio`, or Compact Overlay owns that monitor.
    #[cfg(unix)]
    fn frame_unix_compositor_toasts(&mut self, scale: f32, time: f64) {
        let hud_mode = perf::PerfHudMode::from_pref(&self.prefs.perf_hud);
        let hud_active = hud_mode != perf::PerfHudMode::Off;
        let (hud_tick, perf_snap) = self.sample_unix_hud_snapshot(hud_active);
        let Some((monitors, display_panes, pane_monitors, upscale)) =
            self.compositor.as_ref().map(|c| {
                let mons = c.monitors().to_vec();
                let panes = c.display_panes();
                let p_mons: Vec<usize> = (0..self.overlay.panes.len())
                    .map(|i| c.pane_monitor(i))
                    .collect();
                (mons, panes, p_mons, c.upscale())
            })
        else {
            return;
        };
        let mon_count = monitors.len();
        let studio_mon = self.layout_studio.active.then(|| {
            self.layout_studio
                .active_monitor
                .min(mon_count.saturating_sub(1))
        });
        let sync = self.studio_sync();
        let global_cap = match *self.perf.fps_cap {
            crate::launch::FpsCap::Fixed(n) => n,
            _ => 0,
        };
        let show_graph = self.prefs.perf_hud_graph;
        for (mon, mon_b) in monitors.iter().enumerate() {
            let Some(use_gpu_egui) = self
                .compositor
                .as_ref()
                .filter(|c| c.has_unix_toast_output(mon))
                .map(|c| c.supports_gpu_overlay(mon))
            else {
                continue;
            };
            let owner = self.shell.monitor_overlay_owner.get(mon).copied().flatten();
            let (mw, mh) = (mon_b.width as usize, mon_b.height as usize);
            let allowed = super::unix_toast_hud::unix_monitor_allows_toast(
                mon,
                self.shell.monitor,
                studio_mon,
                owner,
            ) && mw > 0
                && mh > 0;
            let (active_panes, hud_panes) = self.collect_unix_monitor_toast_panes(
                mon,
                allowed,
                hud_active,
                &pane_monitors,
                &display_panes,
            );
            let key = super::unix_toast_hud::unix_monitor_toast_key_with_hud(
                mon_b.width,
                mon_b.height,
                scale,
                &active_panes,
                if hud_panes.is_empty() {
                    None
                } else {
                    hud_tick.map(|t| (t, hud_mode as u8, u8::from(show_graph)))
                },
                use_gpu_egui,
            );
            let changed = self
                .compositor
                .as_mut()
                .is_some_and(|c| c.update_unix_toast_key(mon, key));
            if !changed {
                continue;
            }
            if key.is_none() {
                if let Some(c) = self.compositor.as_ref() {
                    c.set_toast_pixels(mon, None);
                }
                continue;
            }
            if use_gpu_egui {
                self.render_unix_monitor_toasts_gpu(
                    mon,
                    mon_b.width,
                    mon_b.height,
                    scale,
                    time,
                    &hud_panes,
                    perf_snap.as_deref(),
                    global_cap,
                    sync,
                    hud_mode,
                    show_graph,
                    upscale,
                    &active_panes,
                );
                continue;
            }
            self.render_unix_monitor_toasts_cpu(
                mon,
                mon_b.width,
                mon_b.height,
                scale,
                time,
                &hud_panes,
                perf_snap.as_deref(),
                global_cap,
                sync,
                hud_mode,
                show_graph,
                upscale,
                &active_panes,
            );
        }
    }

    #[cfg(unix)]
    fn sample_unix_hud_snapshot(
        &mut self,
        hud_active: bool,
    ) -> (Option<u64>, Option<std::sync::Arc<perf::PerfSnapshot>>) {
        if !hud_active {
            return (None, None);
        }
        if self.perf.monitor.needs_sample(
            self.instances.len(),
            perf::SampleMode::Full,
            Instant::now(),
        ) {
            let target_hz = self.cached_monitor_refresh_hz(0);
            let diag = self.diag_context();
            perf::sample_instances(
                &mut self.perf.monitor,
                &self.instances,
                self.compositor.as_ref(),
                target_hz,
                &self.perf.monitor_refresh_hz,
                diag,
                perf::SampleMode::Full,
            );
        }
        let (snap_gen, snap) = self.perf.monitor.snapshot_with_gen();
        // Key directly on the published background snapshot generation so the HUD
        // redraws immediately when each ~2 Hz sample arrives and stays cached in between.
        (Some(snap_gen), Some(snap))
    }

    #[cfg(unix)]
    fn collect_unix_monitor_toast_panes(
        &mut self,
        mon: usize,
        allowed: bool,
        hud_active: bool,
        pane_monitors: &[usize],
        display_panes: &[peerparty_protocol::session::PaneRect],
    ) -> (
        Vec<(
            usize,
            peerparty_protocol::session::PaneRect,
            Vec<(String, String)>,
        )>,
        Vec<(usize, peerparty_protocol::session::PaneRect)>,
    ) {
        let mut active_panes = Vec::new();
        let mut hud_panes = Vec::new();
        if !allowed {
            return (active_panes, hud_panes);
        }
        for (i, pane_ov) in self.overlay.panes.iter_mut().enumerate() {
            if pane_monitors.get(i).copied() != Some(mon)
                || pane_ov.visible
                || self.instances[i].is_gone()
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

    #[cfg(unix)]
    #[allow(clippy::too_many_arguments)]
    fn render_unix_monitor_toasts_gpu(
        &mut self,
        mon: usize,
        mon_w: u32,
        mon_h: u32,
        scale: f32,
        time: f64,
        hud_panes: &[(usize, peerparty_protocol::session::PaneRect)],
        perf_snap: Option<&perf::PerfSnapshot>,
        global_cap: u16,
        sync: StudioSync,
        hud_mode: perf::PerfHudMode,
        show_graph: bool,
        upscale: bool,
        active_panes: &[(
            usize,
            peerparty_protocol::session::PaneRect,
            Vec<(String, String)>,
        )],
    ) {
        let need_snapshot = self
            .compositor
            .as_ref()
            .is_none_or(|c| c.needs_unix_toast_gpu_snapshot(mon));
        let toast_rects: Vec<(usize, peerparty_protocol::session::PaneRect)> =
            active_panes.iter().map(|&(i, pr, _)| (i, pr)).collect();
        let panes = &mut self.overlay.panes;
        let (layer, mut out_delta, raw_delta_non_empty) = self.perf.unix_toast_gpu.render_monitor(
            mon_w,
            mon_h,
            scale,
            time,
            hud_panes,
            perf_snap,
            &self.perf.pane_fps_caps,
            global_cap,
            sync,
            hud_mode,
            show_graph,
            upscale,
            &toast_rects,
            |i, ui| panes[i].overlay.toasts_frame(ui),
            need_snapshot,
        );
        if let Some(c) = self.compositor.as_mut() {
            c.set_toast_ui(mon, layer, out_delta);
            c.mark_unix_toast_gpu_seeded(mon, true);
            if raw_delta_non_empty {
                c.invalidate_other_unix_toast_gpu_seeds(mon);
            }
        } else {
            out_delta.clear();
        }
    }

    /// CPU OverlayPixels fallback strictly when the Vulkan swap chain lacks native GPU egui.
    #[cfg(unix)]
    #[allow(clippy::too_many_arguments)]
    fn render_unix_monitor_toasts_cpu(
        &mut self,
        mon: usize,
        mon_w: u32,
        mon_h: u32,
        scale: f32,
        time: f64,
        hud_panes: &[(usize, peerparty_protocol::session::PaneRect)],
        perf_snap: Option<&perf::PerfSnapshot>,
        global_cap: u16,
        sync: StudioSync,
        hud_mode: perf::PerfHudMode,
        show_graph: bool,
        upscale: bool,
        active_panes: &[(
            usize,
            peerparty_protocol::session::PaneRect,
            Vec<(String, String)>,
        )],
    ) {
        if let Some(c) = self.compositor.as_mut() {
            c.mark_unix_toast_gpu_seeded(mon, false);
        }
        let (mw, mh) = (mon_w as usize, mon_h as usize);
        let mut rgba = vec![0u8; mw * mh * 4];
        let mut any_drawn = false;
        if let Some(snap) = perf_snap {
            for &(i, pr) in hud_panes {
                let Some(copy) = snap.copies.get(i) else {
                    continue;
                };
                let cap = self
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
                if let Some((ox, oy, _, _)) = self.perf.hud_renderer.rasterize_pane(
                    pr.width, pr.height, scale, time, copy, tfps, hud_mode, show_graph, upscale,
                ) {
                    super::unix_toast_hud::blend_canvas_into_monitor_rgba(
                        &mut rgba,
                        mw,
                        mh,
                        self.perf.hud_renderer.canvas(),
                        pr.x + ox,
                        pr.y + oy,
                    );
                    any_drawn = true;
                }
            }
        }
        for &(i, pr, _) in active_panes {
            let p = &mut self.overlay.panes[i];
            p.render.fonts();
            let (w, h) = (pr.width as f32, pr.height as f32);
            let ppp = overlay_render::scale_for(h, scale);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(w / ppp, h / ppp),
                )),
                time: Some(time),
                ..Default::default()
            };
            p.render.ctx.set_pixels_per_point(ppp);
            let mut area = None;
            let out = p
                .render
                .ctx
                .run_ui(input, |ui| area = p.overlay.toasts_frame(ui));
            p.render.render.textures.apply(out.textures_delta);
            p.render.render.invalidate();
            if let Some(area) = area {
                let prims = p.render.ctx.tessellate(out.shapes, out.pixels_per_point);
                let x0 = (area.min.x * ppp).floor().max(0.0);
                let y0 = (area.min.y * ppp).floor().max(0.0);
                let cw = ((area.max.x * ppp).ceil() - x0).max(1.0) as usize;
                let ch = ((area.max.y * ppp).ceil() - y0).max(1.0) as usize;
                let mut canvas = super::super::raster::Canvas::new(cw, ch);
                canvas.clear(egui::Color32::TRANSPARENT);
                p.render
                    .render
                    .textures
                    .draw(&mut canvas, &prims, out.pixels_per_point, (x0, y0));
                super::unix_toast_hud::blend_canvas_into_monitor_rgba(
                    &mut rgba,
                    mw,
                    mh,
                    &canvas,
                    pr.x + x0 as i32,
                    pr.y + y0 as i32,
                );
                any_drawn = true;
            }
        }
        let ov = any_drawn.then(|| {
            std::sync::Arc::new(super::super::vkblit::OverlayPixels {
                width: mon_w,
                height: mon_h,
                rgba,
            })
        });
        if let Some(c) = self.compositor.as_ref() {
            c.set_toast_pixels(mon, ov);
        }
    }
}
