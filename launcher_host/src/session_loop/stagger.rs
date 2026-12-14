use std::time::{Duration, Instant};

use super::super::*;

/// Narrow explicit borrows required by `StaggerState::tick` to spawn the next queued copy.
pub(in super::super) struct StaggerTickCtx<'a> {
    pub instances: &'a mut Vec<InstanceConn>,
    pub compositor: &'a mut Option<CompositorWindow>,
    pub input: &'a mut InputHub,
    pub pads: &'a mut PadFrame,
    pub routing: &'a mut InputRoutingState,
    pub overlay: &'a mut OverlayController,
    pub audio: &'a mut AudioState,
    pub perf: &'a PerfState,
    pub prefs: &'a Prefs,
    pub pixels: bool,
    pub started: Instant,
    pub closing: bool,
    pub game_title: &'a str,
}

impl StaggerState {
    /// Earliest timer deadline at which `tick` may become ready to spawn the next copy.
    pub(in super::super) fn idle_deadline(&self, closing: bool, now: Instant) -> Option<Instant> {
        if self.pending_spawns.is_empty() || self.spawner.is_none() || closing {
            return None;
        }
        Some(match self.mode {
            StaggerMode::Fixed(0) => now,
            StaggerMode::Fixed(secs) => self.last_spawned_at + Duration::from_secs(secs.into()),
            StaggerMode::Smart => {
                if let Some(at) = self.ready_at {
                    at + SMART_STAGGER_WINDOW_SETTLE
                } else {
                    self.last_spawned_at + SMART_STAGGER_MAX
                }
            }
        })
    }

    /// Smart ready-gate launch staggering: spawns the next queued split-screen copy once
    /// the latest running copy is ready (first frame / viewport + short settle floor, or
    /// fallback timeout), or drops the queue immediately if the session is closing.
    /// Returns `true` when a new copy was spawned and added to the session.
    pub(in super::super) fn tick(&mut self, ctx: StaggerTickCtx<'_>) -> bool {
        if self.pending_spawns.is_empty() || self.spawner.is_none() {
            return false;
        }
        if ctx.closing {
            self.pending_spawns.clear();
            return false;
        }
        // If copy 0 died right after launch, don't pile on copies 2..N.
        if ctx.instances.first().is_some_and(|i| i.is_gone())
            && ctx.started.elapsed() < SMART_STAGGER_ABORT_WINDOW
        {
            self.pending_spawns.clear();
            return false;
        }
        let now = Instant::now();
        let ready = match self.mode {
            StaggerMode::Fixed(0) => true,
            StaggerMode::Fixed(secs) => {
                self.last_spawned_at.elapsed() >= Duration::from_secs(secs.into())
            }
            StaggerMode::Smart => {
                let Some(last) = ctx.instances.last() else {
                    return false;
                };
                if last.is_gone()
                    || last.surface.is_some()
                    || last.has_dmabuf_surface()
                    || self.last_spawned_at.elapsed() >= SMART_STAGGER_MAX
                {
                    true
                } else if last.best_hwnd() != 0
                    || last
                        .viewport
                        .as_ref()
                        .is_some_and(|v| v.width > 0 && v.height > 0)
                {
                    let since = *self.ready_at.get_or_insert(now);
                    since.elapsed() >= SMART_STAGGER_WINDOW_SETTLE
                } else {
                    false
                }
            }
        };
        if !ready {
            return false;
        }
        let Some(slot) = self.pending_spawns.pop_front() else {
            return false;
        };
        let pane = ctx
            .compositor
            .as_ref()
            .and_then(|c| c.screen_pane(slot as usize));
        let virt = ctx
            .compositor
            .as_ref()
            .and_then(|c| c.virtual_size(slot as usize));
        let mut initial_snap = ctx.input.initial_snapshot_for_slot(
            slot as usize,
            &ctx.routing.profiles,
            &ctx.routing.seat_map,
        );
        if initial_snap.pane.compositor_hwnd == 0
            && let Some(c) = ctx.compositor.as_ref()
        {
            initial_snap.pane.compositor_hwnd = c.hwnd_for_pane(slot as usize);
        }
        let result = self.spawner.as_mut().expect("checked")(slot, pane, virt, Some(initial_snap));
        self.last_spawned_at = now;
        self.ready_at = None;
        match result {
            Ok(launch) => {
                let input = launch.input.clone();
                let mut conn = InstanceConn::from_launch(launch);
                conn.make_input_block();
                let event = ctx
                    .compositor
                    .as_ref()
                    .and_then(|c| c.frame_event_for(slot as usize));
                let draws = ctx.compositor.as_ref().is_some_and(|c| c.draws_frames());
                if draws {
                    let hz = ctx
                        .compositor
                        .as_ref()
                        .map_or(60, |c| c.pane_refresh_hz(slot as usize));
                    conn.make_ring(ctx.pixels);
                    conn.set_sync(*ctx.perf.sync_frames);
                    conn.set_fps_cap(
                        ctx.perf.effective_fps_cap_for(slot as usize),
                        *ctx.perf.sync_frames,
                        hz,
                    );
                    conn.send_capture(event.as_deref());
                    conn.attach_dmabuf(ctx.compositor.as_mut(), slot as usize, draws);
                }
                let seat_idx = ctx.instances.len();
                let launch_pid = conn.launch_pid();
                ctx.instances.push(conn);
                platform::register_audio_slot(
                    ctx.audio,
                    ctx.compositor.as_ref(),
                    seat_idx,
                    launch_pid,
                );
                let mut pane_ov = PaneOverlay::new(ctx.game_title.to_string());
                if ctx.prefs.toasts {
                    self.pending_seat_toasts.retain(|(s, name)| {
                        if *s == seat_idx {
                            pane_ov.overlay.toast(
                                peerparty_launcher_rt::t!(
                                    "toast.pad_connected",
                                    name = name.as_str()
                                ),
                                peerparty_launcher_rt::t!(
                                    "toast.pad_connected_detail",
                                    n = seat_idx + 1
                                ),
                            );
                            false
                        } else {
                            true
                        }
                    });
                }
                ctx.overlay.panes.push(pane_ov);
                ctx.routing.inputs.edit_if(|inputs| {
                    if seat_idx < inputs.len() {
                        if inputs[seat_idx] == input {
                            false
                        } else {
                            inputs[seat_idx] = input;
                            true
                        }
                    } else {
                        inputs.push(input);
                        true
                    }
                });
                if seat_idx >= ctx.routing.kbm_player.len() {
                    ctx.routing.kbm_player.resize(seat_idx + 1, false);
                }
                self.total_count
                    .set((*self.total_count).max(ctx.instances.len()));
                ctx.routing.rebuild_seat_map(
                    *self.total_count,
                    ctx.instances.len(),
                    ctx.input,
                    ctx.pads,
                );
                if ctx
                    .routing
                    .profiles
                    .get(seat_idx)
                    .is_some_and(|p| p.is_kbm_only() || p.has_pinned_kbm())
                {
                    ctx.routing.kbm_off.set(false);
                }
                true
            }
            Err(e) => {
                eprintln!(
                    "peerparty: session: couldn't start player {}: {e}",
                    slot + 1
                );
                self.pending_spawns.clear();
                false
            }
        }
    }
}
