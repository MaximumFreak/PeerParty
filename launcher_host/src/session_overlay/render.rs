use std::time::{Duration, Instant};

use eframe::egui;
use peerparty_protocol::ipc::HostMsg;

use super::super::*;

/// Per-frame input gathered for an open compact pane overlay.
struct OpenFrameInput {
    nav: Nav,
    events: Vec<egui::Event>,
    moved: bool,
}

/// Target monitor and pane geometry for rendering a compact pane overlay on GPU Layer 2.
struct GpuOverlayTarget {
    mon: usize,
    pane_local: PaneRect,
    mon_size: [u32; 2],
}

impl SessionHost {
    /// Copy `i`'s open overlay: its input, and a frame when something changed.
    pub(in super::super) fn frame_open(&mut self, i: usize) {
        self.overlay.panes[i].render.fonts();
        let Some(r) = self.pane_rect(i) else { return };
        let pending = i == *self.focus && !self.shell_active() && input::pending();
        if pending && self.overlay.panes[i].render.last_frame.elapsed() < FRAME_GAP {
            // Soon: the loop wakes again when the gap is over.
            return;
        }
        let size = self.canvas_size(i, &r);
        let scale = scale_for(size.1 as f32, self.prefs.overlay_scale);
        self.sync_open_pane_state(i, r, size, scale);
        let (nav, events, moved) = self.gather(i, r);
        let frame = OpenFrameInput { nav, events, moved };
        let mut cmds = Vec::new();
        let mut prefs = self.prefs.clone();
        if let Some(target) = self.gpu_overlay_target(i) {
            self.render_open_pane_gpu(i, target, frame, &mut prefs, &mut cmds);
        } else if !self.render_open_pane_software(i, r, frame, &mut prefs, &mut cmds) {
            return;
        }
        if self.prefs.set(prefs) {
            self.save_prefs();
            for k in 0..self.instances.len() {
                self.send_settings(k);
            }
            // The footers name the hotkeys.
            self.refresh_hints();
            self.redraw_all();
        }
        self.apply_open_pane_commands(i, cmds);
    }

    /// Synchronizes canvas dimensions, expired notices, controller seats, audio mute/output,
    /// live FPS telemetry, and monitor badge state into pane `i`'s overlay before drawing.
    fn sync_open_pane_state(&mut self, i: usize, r: Rect, (w, h): (usize, usize), scale: f32) {
        {
            let canvas = &self.overlay.panes[i].render.render.canvas;
            let pane = (
                usize::try_from(r.right - r.left).unwrap_or(0),
                usize::try_from(r.bottom - r.top).unwrap_or(0),
            );
            if (canvas.w, canvas.h) != (w, h) && (w, h) != pane {
                self.instances[i].send(&HostMsg::Note {
                    text: format!(
                        "overlay: drawn inside the game's {w}x{h} frames (its pane on screen is {}x{})",
                        pane.0, pane.1
                    ),
                });
            }
            self.overlay.panes[i].render.fit(w, h, scale);
            self.overlay.expire_notice(i, Instant::now());
        }
        let seats = self.seats(i);
        if self.overlay.panes[i].overlay.seats != seats {
            self.overlay.panes[i].overlay.seats = seats;
            self.overlay.panes[i].render.dirty = true;
        }
        let audio_muted = self.audio.is_slot_muted(i, self.instances[i].pid);
        let audio_output =
            platform::pane_audio_output_label(&self.audio, self.compositor.as_ref(), i);
        let (fps, frame_ms) = self.sample_open_pane_perf(i);
        let (can_open_full_menu, monitor_label) =
            match self.compositor.as_ref().filter(|c| c.hwnd() != 0) {
                Some(c) => {
                    let mon = c.pane_monitor(i);
                    let label = if c.monitors().len() > 1 {
                        Some(format!("Monitor {}", mon + 1))
                    } else {
                        None
                    };
                    (true, label)
                }
                None => (false, None),
            };
        let ov = &mut self.overlay.panes[i].overlay;
        if ov.audio_muted != audio_muted
            || ov.audio_output != audio_output
            || ov.fps != fps
            || ov.frame_ms != frame_ms
            || ov.can_open_full_menu != can_open_full_menu
            || ov.monitor_label != monitor_label
        {
            ov.audio_muted = audio_muted;
            ov.audio_output = audio_output;
            ov.fps = fps;
            ov.frame_ms = frame_ms;
            ov.can_open_full_menu = can_open_full_menu;
            ov.monitor_label = monitor_label;
            self.overlay.panes[i].render.dirty = true;
        }
    }

    /// Samples or reuses the latest per-copy FPS / frame time telemetry for pane `i`.
    fn sample_open_pane_perf(&mut self, i: usize) -> (Option<f32>, Option<f32>) {
        let snap = if self.perf.monitor.needs_sample(
            self.instances.len(),
            perf::SampleMode::Full,
            Instant::now(),
        ) {
            let pane_mon = self.compositor.as_ref().map_or(0, |c| c.pane_monitor(i));
            let target_hz = self.cached_monitor_refresh_hz(pane_mon);
            let diag = self.diag_context();
            perf::sample_instances(
                &mut self.perf.monitor,
                &self.instances,
                self.compositor.as_ref(),
                target_hz,
                &self.perf.monitor_refresh_hz,
                diag,
                perf::SampleMode::Full,
            )
        } else {
            self.perf.monitor.snapshot()
        };
        snap.copies
            .get(i)
            .filter(|c| !c.gone && c.fps > 0.0)
            .map_or((None, None), |c| (Some(c.fps), Some(c.frame_ms)))
    }

    /// Returns GPU Layer 2 overlay target geometry when pane `i`'s monitor supports GPU
    /// overlays and is not currently owned by `ShellUi`.
    fn gpu_overlay_target(&self, i: usize) -> Option<GpuOverlayTarget> {
        let c = self.compositor.as_ref().filter(|c| c.hwnd() != 0)?;
        let mon = c.pane_monitor(i);
        if c.supports_gpu_overlay(mon) && self.shell.monitor != Some(mon) {
            let pane_local = c.display_panes().get(i).copied()?;
            let mon_b = c.monitors().get(mon).copied().unwrap_or_else(|| c.bounds());
            Some(GpuOverlayTarget {
                mon,
                pane_local,
                mon_size: [mon_b.width, mon_b.height],
            })
        } else {
            None
        }
    }

    /// Draws pane `i`'s compact overlay onto the compositor's GPU Layer 2 pipeline and
    /// synchronizes the monitor's GPU texture cache on owner transitions.
    fn render_open_pane_gpu(
        &mut self,
        i: usize,
        target: GpuOverlayTarget,
        frame: OpenFrameInput,
        prefs: &mut Prefs,
        cmds: &mut Vec<Cmd>,
    ) {
        let started = self.started;
        let gpu_frame = {
            let p = &mut self.overlay.panes[i];
            if frame.nav.any() || !frame.events.is_empty() || frame.moved {
                p.render.dirty = true;
            }
            if !p.render.dirty {
                None
            } else {
                let PaneOverlay {
                    overlay,
                    render: draw,
                    nav: pnav,
                    ..
                } = p;
                let ppp = draw.ppp.clamp(0.5, 4.0);
                let off = egui::vec2(
                    target.pane_local.x as f32 / ppp,
                    target.pane_local.y as f32 / ppp,
                );
                let mon_events: Vec<egui::Event> = frame
                    .events
                    .into_iter()
                    .map(|ev| match ev {
                        egui::Event::PointerMoved(pos) => egui::Event::PointerMoved(pos + off),
                        egui::Event::PointerButton {
                            pos,
                            button,
                            pressed,
                            modifiers,
                        } => egui::Event::PointerButton {
                            pos: pos + off,
                            button,
                            pressed,
                            modifiers,
                        },
                        other => other,
                    })
                    .collect();
                let cursor = pnav.pointer.then_some(pnav.cursor + off);
                let pane_rect = [
                    target.pane_local.x as f32,
                    target.pane_local.y as f32,
                    target.pane_local.width as f32,
                    target.pane_local.height as f32,
                ];
                draw.draw_gpu(
                    overlay,
                    pane_rect,
                    target.mon_size,
                    ppp,
                    started.elapsed().as_secs_f64(),
                    frame.nav,
                    mon_events,
                    cursor,
                    prefs,
                    cmds,
                )
            }
        };
        if let Some((layer, delta)) = gpu_frame {
            let owner = OverlayOwner::Pane(i);
            let need_snapshot = self
                .shell
                .monitor_overlay_owner
                .get(target.mon)
                .copied()
                .flatten()
                != Some(owner);
            let mut out_delta = if need_snapshot {
                self.overlay.panes[i].render.gpu_tex_cache.snapshot_delta()
            } else {
                eframe::egui::TexturesDelta::default()
            };
            self.overlay.panes[i]
                .render
                .gpu_tex_cache
                .apply_delta(delta.clone());
            out_delta.append(delta);
            if let Some(c) = self.compositor.as_ref() {
                c.set_overlay_ui(target.mon, Some(layer), out_delta);
                self.set_monitor_overlay_owner(target.mon, Some(owner));
            } else {
                out_delta.clear();
            }
        }
    }

    /// Rasterizes pane `i`'s compact overlay on the CPU canvas and presents it to the
    /// layered window, in-game hook ring, or Unix compositor overlay surface.
    /// Returns `false` when the frame was skipped (nothing dirty and pointer unchanged).
    fn render_open_pane_software(
        &mut self,
        i: usize,
        r: Rect,
        frame: OpenFrameInput,
        prefs: &mut Prefs,
        cmds: &mut Vec<Cmd>,
    ) -> bool {
        let started = self.started;
        let needs_recomposite = platform::needs_software_recomposite(self, i);
        let p = &mut self.overlay.panes[i];
        if frame.nav.any() || !frame.events.is_empty() {
            p.render.dirty = true;
        }
        let want_pointer = p.nav.pointer && !matches!(p.render.cursor_icon, egui::CursorIcon::None);
        let pointer_changed = frame.moved || want_pointer != p.render.render.pointer_shown();
        if !p.render.dirty && !pointer_changed && !needs_recomposite {
            return false;
        }
        p.render.last_frame = Instant::now();
        let mut rects: Vec<[i32; 4]> = Vec::new();
        // The pointer comes off first: what's under it is the frame without it.
        p.render.render.pointer_off(&mut rects);
        let PaneOverlay {
            overlay,
            render: draw,
            nav: pnav,
            ..
        } = p;
        if draw.dirty {
            draw.dirty = false;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    draw.screen_points(),
                )),
                time: Some(started.elapsed().as_secs_f64()),
                events: frame.events,
                ..Default::default()
            };
            draw.ctx.set_pixels_per_point(draw.ppp);
            overlay.paints_background = false;
            let out = draw
                .ctx
                .run_ui(input, |ui| overlay.frame(ui, frame.nav, prefs, cmds));
            draw.cursor_icon = out.platform_output.cursor_icon;
            if out
                .viewport_output
                .values()
                .any(|v| v.repaint_delay < Duration::from_millis(100))
            {
                draw.dirty = true;
            }
            draw.render.draw(
                &draw.ctx,
                out,
                |screen| ui::background(ui::panel_rect(screen)),
                &mut rects,
            );
        }
        if pnav.pointer {
            draw.render.pointer_on(
                &draw.ctx,
                pnav.cursor,
                draw.ppp,
                draw.cursor_icon,
                &mut rects,
            );
        }
        if !rects.is_empty() || needs_recomposite {
            if let Some(mon) = platform::present_composited_panes(self, i) {
                self.set_monitor_overlay_owner(mon, Some(OverlayOwner::Pane(i)));
                self.instances[i].unseen.reset();
                if let Some(f) = self.instances[i].frame.as_mut() {
                    f.hide();
                }
                return true;
            }
            let ingame = self.use_ingame_for(i);
            let p = &mut self.overlay.panes[i];
            p.render.present(
                &mut self.instances[i],
                &p.overlay,
                ingame,
                r.left,
                r.top,
                &rects,
            );
        }
        true
    }

    /// Dispatches UI commands emitted by pane `i`'s compact overlay during `frame_open`.
    fn apply_open_pane_commands(&mut self, i: usize, cmds: Vec<Cmd>) {
        for c in cmds {
            match c {
                // Internet play is the session's, not one player's: every copy switches.
                Cmd::Hook(m @ HostMsg::Set { .. }) if matches!(&m, HostMsg::Set { key, .. } if key == "internet") => {
                    for inst in self.instances.iter().filter(|c| !c.is_gone()) {
                        inst.send(&m);
                    }
                }
                Cmd::Hook(m) => self.instances[i].send(&m),
                Cmd::Close => self.hide(i),
                Cmd::Prefs => {}
                Cmd::FixFirewall(_) if self.firewall.watcher.fixing() => {}
                Cmd::FixFirewall(public) => {
                    if desktop::exclusive_fullscreen() {
                        // Windows' permission prompt would hide behind the game.
                        let p = &mut self.overlay.panes[i];
                        p.overlay.notice = Some((
                            peerparty_launcher_rt::t!("toast.fullscreen_fix").into(),
                            Instant::now() + Duration::from_secs(10),
                        ));
                        p.render.dirty = true;
                    } else {
                        self.hide(i);
                        self.firewall.watcher.fix(public);
                    }
                }
                Cmd::SwapSeat(k) => self.swap_seat(k, i),
                Cmd::FreeSeat(k) => self.free_seat(k, i),
                Cmd::AddPadSlot(k) => {
                    if let Some(mut prof) = self.routing.profiles.get(k).cloned()
                        && prof.pads.len() < peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE
                    {
                        prof.pads.push(PadPortBinding::AnyPad);
                        self.apply_live_profile(k, prof);
                    }
                }
                Cmd::KeyboardStep(d) => self.keyboard_step(d),
                Cmd::OpenLayoutStudio => {
                    if !self.open_shell_from_compact_overlay(i, shell_ui::ShellTab::Layout) {
                        self.open_layout_studio();
                    }
                }
                Cmd::ToggleGameAudioMute => {
                    if let Some(inst) = self.instances.get(i) {
                        let muted = self.audio.get_mut().toggle_slot(i, inst.pid);
                        self.overlay.panes[i].overlay.audio_muted = muted;
                        self.overlay.panes[i].render.dirty = true;
                        let msg = if muted {
                            format!("session: muted player {}'s game audio", i + 1)
                        } else {
                            format!("session: unmuted player {}'s game audio", i + 1)
                        };
                        inst.send(&HostMsg::Note { text: msg });
                    }
                }
                Cmd::OpenFullMenu => {
                    self.open_shell_from_compact_overlay(i, shell_ui::ShellTab::Players);
                }
            }
        }
    }

    /// Transitions from pane `i`'s compact overlay into `ShellUi` on the pane's monitor,
    /// or shows a notice when `ShellUi` is already open on a different monitor.
    /// Returns `false` if no compositor window is active.
    fn open_shell_from_compact_overlay(&mut self, i: usize, tab: shell_ui::ShellTab) -> bool {
        let Some(target_mon) = self
            .compositor
            .as_ref()
            .filter(|c| c.hwnd() != 0)
            .map(|c| c.pane_monitor(i))
        else {
            return false;
        };
        if self.shell_active() && self.shell.monitor.is_some_and(|m| m != target_mon) {
            let other = self.shell.monitor.unwrap_or(0);
            let msg = format!("Full Menu is open on Monitor {}", other + 1);
            self.overlay.panes[i].overlay.notice =
                Some((msg.clone(), Instant::now() + Duration::from_secs(4)));
            self.overlay.panes[i].overlay.toast(msg, String::new());
            self.overlay.panes[i].render.dirty = true;
        } else {
            self.hide(i);
            self.open_shell_on(target_mon, Some(i), tab, "compact-overlay", false, false);
        }
        true
    }
}
