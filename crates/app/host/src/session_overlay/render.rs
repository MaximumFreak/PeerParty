use std::time::{Duration, Instant};

use eframe::egui;
use peerparty_protocol::ipc::HostMsg;

use super::super::*;
use peerparty_display::desktop;
use peerparty_overlay as ui;
use peerparty_shell_ui as shell_ui;

/// Per-frame input gathered for an open compact pane overlay.
pub(super) struct OpenFrameInput {
    pub nav: Nav,
    pub events: Vec<egui::Event>,
    pub moved: bool,
}

/// Target monitor and pane geometry for rendering a compact pane overlay on GPU Layer 2.
pub(super) struct GpuOverlayTarget {
    pub mon: usize,
    pub pane_local: PaneRect,
    pub mon_size: [u32; 2],
}

/// Outcome of the CPU software rasterization pass for an open compact pane overlay.
enum SoftwarePassOutcome {
    Skipped,
    Empty,
    Ready(Vec<[i32; 4]>),
}

/// Parameters for [`OverlayController::sync_open_pane_state`].
pub(super) struct SyncOpenPaneArgs<'a> {
    pub i: usize,
    pub r: Rect,
    pub canvas_size: (usize, usize),
    pub scale: f32,
    pub seats: Option<ui::Seats>,
    pub audio_muted: bool,
    pub audio_output: Option<String>,
    pub perf_readout: (Option<f32>, Option<f32>),
    pub inst: &'a InstanceConn,
    pub compositor: Option<&'a CompositorWindow>,
}

/// Parameters for [`OverlayController::render_open_pane_gpu`].
pub(super) struct RenderOpenPaneGpuArgs<'a> {
    pub i: usize,
    pub target: GpuOverlayTarget,
    pub frame: OpenFrameInput,
    pub started: Instant,
    pub prefs: &'a mut Prefs,
    pub cmds: &'a mut Vec<Cmd>,
    pub compositor: Option<&'a CompositorWindow>,
    pub shell: &'a mut ShellState,
}

fn update_monitor_label(dst: &mut Option<String>, mon: usize, mon_count: usize) -> bool {
    if mon_count <= 1 {
        return dst.take().is_some();
    }
    let mut buf = [0u8; 32];
    let mut cur = std::io::Cursor::new(buf.as_mut_slice());
    let _ = std::io::Write::write_fmt(&mut cur, format_args!("Monitor {}", mon + 1));
    let len = cur.position() as usize;
    let want = buf
        .get(..len)
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("");
    if dst.as_deref() == Some(want) {
        return false;
    }
    match dst {
        Some(s) => {
            s.clear();
            s.push_str(want);
        }
        None => *dst = Some(want.to_string()),
    }
    true
}

impl OverlayController {
    /// Synchronizes canvas dimensions, expired notices, controller seats, audio mute/output,
    /// live FPS telemetry, and monitor badge state into pane `i`'s overlay before drawing.
    pub(super) fn sync_open_pane_state(&mut self, args: SyncOpenPaneArgs<'_>) {
        let SyncOpenPaneArgs {
            i,
            r,
            canvas_size: (w, h),
            scale,
            seats,
            audio_muted,
            audio_output,
            perf_readout: (fps, frame_ms),
            inst,
            compositor,
        } = args;
        let Some(pane_entry) = self.panes.get_mut(i) else {
            return;
        };
        let canvas = &pane_entry.render.render.canvas;
        let pane = (
            usize::try_from(r.right.saturating_sub(r.left)).unwrap_or(0),
            usize::try_from(r.bottom.saturating_sub(r.top)).unwrap_or(0),
        );
        if (canvas.w, canvas.h) != (w, h) && (w, h) != pane {
            inst.send(&HostMsg::Note {
                text: format!(
                    "overlay: drawn inside the game's {w}x{h} frames (its pane on screen is {}x{})",
                    pane.0, pane.1
                ),
            });
        }
        pane_entry.render.fit(w, h, scale);
        self.expire_notice(i, Instant::now());
        let Some(pane_entry) = self.panes.get_mut(i) else {
            return;
        };
        if pane_entry.overlay.seats != seats {
            pane_entry.overlay.seats = seats;
            pane_entry.render.dirty = true;
        }
        let (can_open_full_menu, mon_info) = match compositor.filter(|c| c.hwnd() != 0) {
            Some(c) => (true, Some((c.pane_monitor(i), c.monitors().len()))),
            None => (false, None),
        };
        let ov = &mut pane_entry.overlay;
        let monitor_changed = match mon_info {
            Some((mon, mon_count)) => update_monitor_label(&mut ov.monitor_label, mon, mon_count),
            None => ov.monitor_label.take().is_some(),
        };
        if ov.audio_muted != audio_muted
            || ov.audio_output != audio_output
            || ov.fps != fps
            || ov.frame_ms != frame_ms
            || ov.can_open_full_menu != can_open_full_menu
            || monitor_changed
        {
            ov.audio_muted = audio_muted;
            ov.audio_output = audio_output;
            ov.fps = fps;
            ov.frame_ms = frame_ms;
            ov.can_open_full_menu = can_open_full_menu;
            pane_entry.render.dirty = true;
        }
    }

    /// Returns GPU Layer 2 overlay target geometry when pane `i`'s monitor supports GPU
    /// overlays and is not currently owned by `ShellUi`.
    pub(super) fn gpu_overlay_target(
        i: usize,
        compositor: Option<&CompositorWindow>,
        shell_monitor: Option<usize>,
    ) -> Option<GpuOverlayTarget> {
        let c = compositor.filter(|c| c.hwnd() != 0)?;
        let mon = c.pane_monitor(i);
        if c.supports_gpu_overlay(mon) && shell_monitor != Some(mon) {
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
    pub(super) fn render_open_pane_gpu(&mut self, args: RenderOpenPaneGpuArgs<'_>) {
        let RenderOpenPaneGpuArgs {
            i,
            target,
            frame,
            started,
            prefs,
            cmds,
            compositor,
            shell,
        } = args;
        let gpu_frame = {
            let Some(p) = self.panes.get_mut(i) else {
                return;
            };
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
                draw.draw_gpu(overlay_render::GpuOverlayDrawArgs {
                    overlay,
                    pane_rect,
                    monitor_size: target.mon_size,
                    scale: ppp,
                    time: started.elapsed().as_secs_f64(),
                    nav: frame.nav,
                    events: mon_events,
                    cursor,
                    prefs,
                    cmds,
                })
            }
        };
        if let Some((layer, delta)) = gpu_frame {
            let owner = OverlayOwner::Pane(i);
            let need_snapshot = shell
                .monitor_overlay_owner
                .get(target.mon)
                .copied()
                .flatten()
                != Some(owner);
            let Some(pane) = self.panes.get_mut(i) else {
                return;
            };
            let mut out_delta = if need_snapshot {
                pane.render.gpu_tex_cache.snapshot_delta()
            } else {
                eframe::egui::TexturesDelta::default()
            };
            pane.render.gpu_tex_cache.apply_delta(delta.clone());
            out_delta.append(delta);
            if let Some(c) = compositor {
                c.set_overlay_ui(target.mon, Some(layer), out_delta);
                shell.set_monitor_overlay_owner(target.mon, Some(owner));
            } else {
                out_delta.clear();
            }
        }
    }

    /// Rasterizes pane `i`'s compact overlay onto its CPU canvas, returning dirty rects
    /// ready for presentation (or `Skipped` when nothing changed).
    fn render_open_pane_software_pass(
        &mut self,
        i: usize,
        frame: OpenFrameInput,
        started: Instant,
        needs_recomposite: bool,
        prefs: &mut Prefs,
        cmds: &mut Vec<Cmd>,
    ) -> SoftwarePassOutcome {
        let Some(p) = self.panes.get_mut(i) else {
            return SoftwarePassOutcome::Skipped;
        };
        if frame.nav.any() || !frame.events.is_empty() {
            p.render.dirty = true;
        }
        let want_pointer = p.nav.pointer && !matches!(p.render.cursor_icon, egui::CursorIcon::None);
        let pointer_changed = frame.moved || want_pointer != p.render.render.pointer_shown();
        if !p.render.dirty && !pointer_changed && !needs_recomposite {
            return SoftwarePassOutcome::Skipped;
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
            SoftwarePassOutcome::Ready(rects)
        } else {
            SoftwarePassOutcome::Empty
        }
    }
}

/// Copy `i`'s open overlay: its input, and a frame when something changed.
pub(in super::super) fn frame_open(host: &mut SessionHost, i: usize) {
    let Some(pane) = host.overlay.panes.get_mut(i) else {
        return;
    };
    pane.render.fonts();
    let Some(r) = host.pane_rect(i) else { return };
    let pending = i == *host.focus && !host.shell_active() && input::pending();
    if pending
        && host
            .overlay
            .panes
            .get(i)
            .is_some_and(|p| p.render.last_frame.elapsed() < FRAME_GAP)
    {
        // Soon: the loop wakes again when the gap is over.
        return;
    }
    let size = host.canvas_size(i, &r);
    let scale = scale_for(size.1 as f32, host.prefs.overlay_scale);
    let seats = host.seats(i);
    let Some(inst_pid) = host.instances.get(i).map(|inst| inst.pid) else {
        return;
    };
    let audio_muted = host.audio.is_slot_muted(i, inst_pid);
    let audio_output = platform::pane_audio_output_label(&host.audio, host.compositor.as_ref(), i);
    let perf_readout = host
        .perf
        .sample_open_pane(i, &host.instances, host.compositor.as_ref());
    let Some(inst) = host.instances.get(i) else {
        return;
    };
    host.overlay.sync_open_pane_state(SyncOpenPaneArgs {
        i,
        r,
        canvas_size: size,
        scale,
        seats,
        audio_muted,
        audio_output,
        perf_readout,
        inst,
        compositor: host.compositor.as_ref(),
    });
    let (nav, events, moved) = host.gather(i, r);
    let frame = OpenFrameInput { nav, events, moved };
    let gpu_target =
        OverlayController::gpu_overlay_target(i, host.compositor.as_ref(), host.shell.monitor);
    let needs_recomposite = gpu_target.is_none() && platform::needs_software_recomposite(host, i);
    let needs_render = host.overlay.panes.get(i).is_some_and(|p| {
        if gpu_target.is_some() {
            p.render.dirty || frame.nav.any() || !frame.events.is_empty() || frame.moved
        } else {
            let want_pointer =
                p.nav.pointer && !matches!(p.render.cursor_icon, egui::CursorIcon::None);
            let pointer_changed = frame.moved || want_pointer != p.render.render.pointer_shown();
            p.render.dirty
                || frame.nav.any()
                || !frame.events.is_empty()
                || pointer_changed
                || needs_recomposite
        }
    });
    if !needs_render {
        return;
    }
    let mut cmds = Vec::new();
    let mut prefs = (*host.prefs).clone();
    if let Some(target) = gpu_target {
        host.overlay.render_open_pane_gpu(RenderOpenPaneGpuArgs {
            i,
            target,
            frame,
            started: host.lifecycle.started,
            prefs: &mut prefs,
            cmds: &mut cmds,
            compositor: host.compositor.as_ref(),
            shell: &mut host.shell,
        });
    } else {
        match host.overlay.render_open_pane_software_pass(
            i,
            frame,
            host.lifecycle.started,
            needs_recomposite,
            &mut prefs,
            &mut cmds,
        ) {
            SoftwarePassOutcome::Skipped => return,
            SoftwarePassOutcome::Empty => {}
            SoftwarePassOutcome::Ready(rects) => {
                if let Some(mon) = platform::present_composited_panes(host, i) {
                    host.shell
                        .set_monitor_overlay_owner(mon, Some(OverlayOwner::Pane(i)));
                    if let Some(inst) = host.instances.get_mut(i) {
                        inst.unseen.reset();
                        if let Some(f) = inst.frame.as_mut() {
                            f.hide();
                        }
                    }
                } else if let (Some(inst), Some(p)) =
                    (host.instances.get_mut(i), host.overlay.panes.get_mut(i))
                {
                    let ingame = session_overlay::use_ingame_for(inst, &host.prefs);
                    p.render
                        .present(inst, &p.overlay, ingame, r.left, r.top, &rects);
                }
            }
        }
    }
    if host.prefs.set(prefs) {
        host.save_prefs();
        for inst in &host.instances {
            host.prefs.send_settings(inst);
        }
        // The footers name the hotkeys.
        host.refresh_hints();
        host.overlay.redraw_all();
    }
    apply_open_pane_commands(host, i, cmds);
}

/// Dispatches UI commands emitted by pane `i`'s compact overlay during `frame_open`.
fn apply_open_pane_commands(host: &mut SessionHost, i: usize, cmds: Vec<Cmd>) {
    for c in cmds {
        match c {
            // Internet play is the session's, not one player's: every copy switches.
            Cmd::Hook(m @ HostMsg::Set { .. }) if matches!(&m, HostMsg::Set { key, .. } if key == "internet") => {
                for inst in host.instances.iter().filter(|c| !c.is_gone()) {
                    inst.send(&m);
                }
            }
            Cmd::Hook(m) => {
                if let Some(inst) = host.instances.get(i) {
                    inst.send(&m);
                }
            }
            Cmd::Close => host.hide(i),
            Cmd::Prefs => {}
            Cmd::FixFirewall(_) if host.firewall.watcher.fixing() => {}
            Cmd::FixFirewall(public) => {
                if desktop::exclusive_fullscreen() {
                    // Windows' permission prompt would hide behind the game.
                    if let Some(p) = host.overlay.panes.get_mut(i) {
                        p.overlay.notice = Some((
                            peerparty_rt::t!("toast.fullscreen_fix").into(),
                            Instant::now() + Duration::from_secs(10),
                        ));
                        p.render.dirty = true;
                    }
                } else {
                    host.hide(i);
                    host.firewall.watcher.fix(public);
                }
            }
            Cmd::SwapSeat(k) => {
                if let Some(pair) = host.input.routing.swap_seat(
                    k,
                    i,
                    &host.instances,
                    &mut host.input.hub,
                    &mut host.input.pads,
                ) {
                    for j in pair {
                        let pad = host.pane_pad(j);
                        if let Some(pane) = host.overlay.panes.get_mut(j) {
                            if pane.visible {
                                pane.nav.pad_prev = pad;
                                pane.nav.repeat.reset();
                            } else if pad & PAD_BUTTONS != 0 {
                                pane.nav.pads_held = Some(Instant::now());
                            }
                        }
                    }
                }
            }
            Cmd::FreeSeat(k) => {
                host.input
                    .routing
                    .free_seat(k, i, &host.instances, &mut host.input.hub);
            }
            Cmd::AddPadSlot(k) => {
                if let Some(mut prof) = host.input.routing.profiles.get(k).cloned()
                    && prof.pads.len() < peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE
                {
                    prof.pads.push(PadPortBinding::AnyPad);
                    host.apply_live_profile(k, prof);
                }
            }
            Cmd::KeyboardStep(d) => host.keyboard_step(d),
            Cmd::OpenLayoutStudio => {
                if !open_shell_from_compact_overlay(host, i, shell_ui::ShellTab::Layout) {
                    host.open_layout_studio();
                }
            }
            Cmd::ToggleGameAudioMute => {
                if let Some(inst) = host.instances.get(i) {
                    let muted = host.audio.get_mut().toggle_slot(i, inst.pid);
                    if let Some(pane) = host.overlay.panes.get_mut(i) {
                        pane.overlay.audio_muted = muted;
                        pane.render.dirty = true;
                    }
                    let msg = if muted {
                        format!("session: muted player {}'s game audio", i + 1)
                    } else {
                        format!("session: unmuted player {}'s game audio", i + 1)
                    };
                    inst.send(&HostMsg::Note { text: msg });
                }
            }
            Cmd::OpenFullMenu => {
                open_shell_from_compact_overlay(host, i, shell_ui::ShellTab::Players);
            }
        }
    }
}

/// Transitions from pane `i`'s compact overlay into `ShellUi` on the pane's monitor,
/// or shows a notice when `ShellUi` is already open on a different monitor.
/// Returns `false` if no compositor window is active.
fn open_shell_from_compact_overlay(
    host: &mut SessionHost,
    i: usize,
    tab: shell_ui::ShellTab,
) -> bool {
    let Some(target_mon) = host.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
        let m = c.pane_monitor(i);
        if c.is_companion_monitor(m) { 0 } else { m }
    }) else {
        return false;
    };
    if host.shell_active() && host.shell.monitor.is_some_and(|m| m != target_mon) {
        let other = host.shell.monitor.unwrap_or(0);
        let msg = format!("Full Menu is open on Monitor {}", other + 1);
        if let Some(pane) = host.overlay.panes.get_mut(i) {
            pane.overlay.notice = Some((msg.clone(), Instant::now() + Duration::from_secs(4)));
            pane.overlay.toast(msg, String::new());
            pane.render.dirty = true;
        }
    } else {
        host.hide(i);
        host.open_shell_on(target_mon, Some(i), tab, "compact-overlay", false, false);
    }
    true
}
