use std::time::{Duration, Instant};

use super::super::*;

impl SessionHost {
    /// Smart ready-gate launch staggering: spawns the next queued split-screen copy once
    /// the latest running copy is ready (first frame / viewport + short settle floor, or
    /// fallback timeout), or drops the queue immediately if the session is closing.
    pub(in super::super) fn stagger_tick(&mut self) {
        if self.stagger.pending_spawns.is_empty() || self.stagger.spawner.is_none() {
            return;
        }
        if self.close.is_closing() {
            self.stagger.pending_spawns.clear();
            return;
        }
        // If copy 0 died right after launch, don't pile on copies 2..N.
        if self.instances.first().is_some_and(|i| i.is_gone())
            && self.started.elapsed() < SMART_STAGGER_ABORT_WINDOW
        {
            self.stagger.pending_spawns.clear();
            return;
        }
        let now = Instant::now();
        let ready = match self.stagger.mode {
            StaggerMode::Fixed(0) => true,
            StaggerMode::Fixed(secs) => {
                self.stagger.last_spawned_at.elapsed() >= Duration::from_secs(secs.into())
            }
            StaggerMode::Smart => {
                let Some(last) = self.instances.last() else {
                    return;
                };
                if last.is_gone()
                    || last.surface.is_some()
                    || last.has_dmabuf_surface()
                    || self.stagger.last_spawned_at.elapsed() >= SMART_STAGGER_MAX
                {
                    true
                } else if last.best_hwnd() != 0
                    || last
                        .viewport
                        .as_ref()
                        .is_some_and(|v| v.width > 0 && v.height > 0)
                {
                    let since = *self.stagger.ready_at.get_or_insert(now);
                    since.elapsed() >= SMART_STAGGER_WINDOW_SETTLE
                } else {
                    false
                }
            }
        };
        if !ready {
            return;
        }
        let Some(slot) = self.stagger.pending_spawns.pop_front() else {
            return;
        };
        let pane = self
            .compositor
            .as_ref()
            .and_then(|c| c.screen_pane(slot as usize));
        let virt = self
            .compositor
            .as_ref()
            .and_then(|c| c.virtual_size(slot as usize));
        let mut initial_snap = self.input.initial_snapshot_for_slot(
            slot as usize,
            &self.routing.profiles,
            &self.routing.seat_map,
        );
        if initial_snap.pane.compositor_hwnd == 0
            && let Some(c) = self.compositor.as_ref()
        {
            initial_snap.pane.compositor_hwnd = c.hwnd_for_pane(slot as usize);
        }
        let result =
            self.stagger.spawner.as_mut().expect("checked")(slot, pane, virt, Some(initial_snap));
        self.stagger.last_spawned_at = now;
        self.stagger.ready_at = None;
        match result {
            Ok(launch) => {
                let input = launch.input.clone();
                let mut conn = InstanceConn::from_launch(launch);
                conn.make_input_block();
                let event = self
                    .compositor
                    .as_ref()
                    .and_then(|c| c.frame_event_for(slot as usize));
                let draws = self.compositor.as_ref().is_some_and(|c| c.draws_frames());
                if draws {
                    conn.make_ring(self.pixels);
                    conn.set_sync(*self.perf.sync_frames);
                    conn.set_fps_cap(
                        self.effective_fps_cap_for(slot as usize),
                        *self.perf.sync_frames,
                        self.pane_refresh_hz(slot as usize),
                    );
                    conn.send_capture(event.as_deref());
                    conn.attach_dmabuf(self.compositor.as_mut(), slot as usize, draws);
                }
                let seat_idx = self.instances.len();
                let launch_pid = conn.launch_pid();
                self.instances.push(conn);
                platform::register_audio_slot(
                    &mut self.audio,
                    self.compositor.as_ref(),
                    seat_idx,
                    launch_pid,
                );
                let mut pane_ov = PaneOverlay::new(self.game_title.clone());
                if self.prefs.toasts {
                    self.stagger.pending_seat_toasts.retain(|(s, name)| {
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
                self.overlay.panes.push(pane_ov);
                self.routing.inputs.edit_if(|inputs| {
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
                if seat_idx >= self.routing.kbm_player.len() {
                    self.routing.kbm_player.resize(seat_idx + 1, false);
                }
                self.stagger
                    .total_count
                    .set((*self.stagger.total_count).max(self.instances.len()));
                self.rebuild_seat_map();
                if self
                    .routing
                    .profiles
                    .get(seat_idx)
                    .is_some_and(|p| p.is_kbm_only() || p.has_pinned_kbm())
                {
                    self.routing.kbm_off.set(false);
                }
                self.refresh_hints();
                self.panes_stale = true;
                self.layout_studio.dirty = true;
            }
            Err(e) => {
                eprintln!(
                    "peerparty: session: couldn't start player {}: {e}",
                    slot + 1
                );
                self.stagger.pending_spawns.clear();
            }
        }
    }
}
