use std::time::{Duration, Instant};

use super::super::*;
use super::IDLE_EVENT_DRIVEN_WAIT_MS;

impl SessionHost {
    /// Between ticks: forward queued mouse/key messages first (so a pane-switching click
    /// updates focus and `cursor_screen` is up to date), publish keyboards and mice to
    /// SHM, and apply any instant cursor shape/visibility/confinement update signalled
    /// via `WM_APP_CURSOR`.
    pub(in super::super) fn kbm_tick(&mut self) {
        self.forward_queued_input();
        let front = self.in_front();
        let focus =
            self.compositor.as_ref().map(|_| *self.focus).filter(|_| {
                front && !*self.routing.kbm_off && !self.pane_blocked_by_ui(*self.focus)
            });
        let multi_mouse = self.multi_mouse_active();
        // When `multi_mouse` is active, OS mouse forwarding is disabled so `combined_excluding`
        // uses unpinned Raw Input mouse client coordinates instead of `cursor_screen`.
        let focus_cursor = if multi_mouse {
            None
        } else {
            focus.and_then(|f| self.compositor.as_ref().and_then(|c| c.cursor_screen(f)))
        };
        let focus_pane = self.focus_pane_projection(focus, front);
        self.fill_pane_compositor_hwnds();
        self.sync_direct_routing(front);
        self.input.publish_kbm_profiles(
            &mut self.instances,
            &self.routing.profiles,
            focus,
            multi_mouse,
            focus_cursor,
            focus_pane,
            &self.scratch.pane_hwnds,
        );
        if self
            .compositor
            .as_ref()
            .is_some_and(|c| c.take_cursor_dirty())
        {
            self.update_pointer(front);
        }
    }

    /// Between ticks: publish updated event-driven HID/evdev controller states directly to
    /// `MultiPadsBlock` for unblocked `Virtual` copies without running the full 60 Hz host
    /// tick (`session_tick`, `gamebar`, `compositor.maintain`, etc.).
    pub(in super::super) fn pad_tick(&mut self) {
        self.scratch.open.clear();
        for i in 0..self.overlay.panes.len() {
            self.scratch.open.push(self.pane_blocked_by_ui(i));
        }
        self.scratch.pads_held.clear();
        self.scratch.pads_held.extend(
            self.overlay
                .panes
                .iter()
                .map(|p| !p.visible && p.nav.pads_held.is_some()),
        );
        self.input.publish_pads_profiles(
            &mut self.instances,
            &self.routing.profiles,
            &self.routing.seat_map,
            &self.scratch.open,
            &self.scratch.pads_held,
        );
    }

    /// Earliest active timer deadline that must wake an idle event-driven compositor loop
    /// before `IDLE_EVENT_DRIVEN_WAIT_MS` elapses.
    pub(in super::super) fn idle_compositor_deadline(&self, now: Instant) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        let mut fold = |at: Instant| {
            earliest = Some(earliest.map_or(at, |cur| cur.min(at)));
        };
        let chord_hold = if is_couch_session() {
            COUCH_CHORD_HOLD
        } else {
            CHORD_HOLD
        };
        for p in &self.overlay.panes {
            if let ChordState::Holding { since } = p.nav.chord {
                fold(since + chord_hold);
            }
            if !p.visible
                && let Some(since) = p.nav.pads_held
            {
                fold(since + PADS_HELD_MAX);
            }
        }
        match *self.close {
            ClosePhase::Idle => {}
            ClosePhase::Waiting { since } => fold(since + CLOSE_WAIT),
            ClosePhase::Escalated { at } => fold(at + FORCE_CLOSE_WAIT),
        }
        if !self.stagger.pending_spawns.is_empty()
            && self.stagger.spawner.is_some()
            && !self.close.is_closing()
        {
            match self.stagger.mode {
                StaggerMode::Fixed(0) => fold(now),
                StaggerMode::Fixed(secs) => {
                    fold(self.stagger.last_spawned_at + Duration::from_secs(secs.into()));
                }
                StaggerMode::Smart => {
                    if let Some(at) = self.stagger.ready_at {
                        fold(at + SMART_STAGGER_WINDOW_SETTLE);
                    } else {
                        fold(self.stagger.last_spawned_at + SMART_STAGGER_MAX);
                    }
                }
            }
        }
        if perf::PerfHudMode::from_pref(&self.prefs.perf_hud) != perf::PerfHudMode::Off {
            fold(self.perf.monitor.next_sample_at().unwrap_or(now));
        }
        earliest
    }

    /// How long the loop waits before its next tick (ms).
    pub(in super::super) fn tick_wait(&self, open: bool) -> u32 {
        self.tick_wait_at(open, Instant::now(), self.in_front())
    }

    pub(in super::super) fn tick_wait_at(&self, open: bool, now: Instant, in_front: bool) -> u32 {
        let last_frame = if self.shell.ui.is_visible() {
            self.shell.ui.last_frame
        } else if self.layout_studio.active {
            self.layout_studio.last_frame
        } else {
            self.overlay.panes[*self.focus].render.last_frame
        };
        if self.shell.ui.is_fast_animating() {
            // Smooth 60+ fps zoom-out / zoom-in easing curve.
            return 8;
        }
        if open && input::pending() {
            // Input waits: the next frame as soon as the last one is far enough behind.
            FRAME_GAP
                .saturating_sub(now.saturating_duration_since(last_frame))
                .as_millis() as u32
        } else if self.shell.ui.is_visible() && !self.shell.ui.is_dirty() && !self.any_open() {
            // Settled in-game shell: halve idle polling to ~30 Hz (keeping gamepad response
            // snappy) while honoring any earlier scheduled wakeup (e.g. toast fade-out).
            let cap = Duration::from_millis(33);
            let wait = match self.shell.ui.next_wakeup() {
                Some(at) => at.saturating_duration_since(now).min(cap),
                None => cap,
            };
            wait.as_millis().clamp(1, 33) as u32
        } else if open || self.overlay.panes.iter().any(|p| p.overlay.has_toasts()) {
            16
        } else if self.compositor.is_some() && in_front {
            if self.input.uses_xinput_polling() {
                // Windows XInput requires 60 Hz polling because XInput has no event wake API.
                16
            } else {
                // Unix/Linux: HID/evdev, KBM, and IPC hook messages all wake `desktop::wait`
                // immediately via `desktop::notify_input()`, so relax idle pacing to ~15 Hz
                // while clamping to any active timer deadline.
                let cap = Duration::from_millis(u64::from(IDLE_EVENT_DRIVEN_WAIT_MS));
                let wait = match self.idle_compositor_deadline(now) {
                    Some(at) => at.saturating_duration_since(now).min(cap),
                    None => cap,
                };
                wait.as_millis()
                    .clamp(1, u128::from(IDLE_EVENT_DRIVEN_WAIT_MS)) as u32
            }
        } else if in_front {
            33
        } else {
            // Often enough to see a Home / Guide press that can't open the overlay
            // (`why_not_open`).
            50
        }
    }

    /// Waits up to `ms` on the first copy still running, handing the host's windows
    /// their messages meanwhile, then looks at the others. True once every copy has
    /// ended.
    pub(in super::super) fn wait(&mut self, ms: u32) -> bool {
        let Some(first) = self.instances.iter().position(|i| !i.is_gone()) else {
            return true;
        };
        let ended = match self.instances[first].ended() {
            Some(e) => desktop::wait(e, ms),
            None => {
                std::thread::sleep(Duration::from_millis(ms.into()));
                false
            }
        };
        if ended {
            self.instances[first].end();
        }
        let mut any_ended = ended;
        for inst in self.instances.iter_mut().skip(first + 1) {
            any_ended |= !inst.is_gone() && inst.check_ended();
        }
        if self.instances.iter().all(|i| i.is_gone()) {
            return true;
        }
        if any_ended {
            self.panes_stale = true;
            for i in 0..self.instances.len() {
                if self.instances[i].is_gone() {
                    self.hide(i);
                }
            }
            if self.instances[*self.focus].is_gone() {
                // The keyboard goes to a copy still running.
                let next = self
                    .instances
                    .iter()
                    .position(|i| !i.is_gone())
                    .unwrap_or(0);
                self.set_focus(next);
            }
        }
        false
    }

    /// Runs the closed-loop handheld fair-share FPS pacer at ~1 Hz on SteamOS split-screen
    /// sessions when no manual FPS cap or per-player override is set.
    pub(super) fn tick_handheld_auto_pacer(&mut self) {
        if !peerparty_launcher_rt::steamos::is_steamos() || self.compositor.is_none() {
            return;
        }
        if *self.perf.fps_cap != peerparty_launcher_rt::launch_types::FpsCap::Display
            || self.perf.pane_fps_caps.iter().any(Option::is_some)
        {
            return;
        }
        let now = Instant::now();
        if self
            .perf
            .auto_pace_at
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1))
        {
            return;
        }
        self.perf.auto_pace_at = Some(now);
        let live_count = self.instances.iter().filter(|i| !i.is_gone()).count();
        if live_count < 2 {
            if self.perf.auto_fps_cap.is_some() {
                self.clear_auto_fps_cap("fewer than 2 live copies");
                self.sync_all_fps_caps();
            }
            return;
        }
        // Pause hysteresis timers while the Full Menu is open so menu stalls never trigger
        // an immediate cap change upon closing.
        if self.shell.ui.is_visible() {
            self.perf.auto_pacer.pause_until_settled(now);
            return;
        }
        if !self.perf.auto_pace_logged {
            self.perf.auto_pace_logged = true;
            self.perf.auto_pacer.pause_until_settled(now);
            let boosted = if !*self.perf.priority_boost {
                let n = perf::apply_priority_boost_live(&self.instances, true);
                if n > 0 {
                    self.perf.priority_boost.set(true);
                }
                n
            } else {
                live_count
            };
            peerparty_launcher_rt::logging::shell_note(&format!(
                "perf: handheld auto-pacer armed (live={live_count}, mode=Auto, priority_boost={boosted}/{live_count})"
            ));
        }
        let hud_on = perf::PerfHudMode::from_pref(&self.prefs.perf_hud) != perf::PerfHudMode::Off;
        let any_pane_overlay = self.overlay.panes.iter().any(|p| p.visible);
        let sample_mode = if hud_on || any_pane_overlay {
            perf::SampleMode::Full
        } else {
            perf::SampleMode::SystemOnly
        };
        let snap = if self
            .perf
            .monitor
            .needs_sample(self.instances.len(), sample_mode, now)
        {
            let target_hz = self.cached_monitor_refresh_hz(0);
            let diag = self.diag_context();
            perf::sample_instances(
                &mut self.perf.monitor,
                &self.instances,
                self.compositor.as_ref(),
                target_hz,
                &self.perf.monitor_refresh_hz,
                diag,
                sample_mode,
            )
        } else {
            self.perf.monitor.snapshot()
        };
        let Some(change) = self
            .perf
            .auto_pacer
            .update(&snap.copies, snap.system.gpu_pct, now)
        else {
            return;
        };
        let prev_cap = *self.perf.auto_fps_cap;
        self.perf.auto_fps_cap.set(change.cap);
        let gpu_str = snap
            .system
            .gpu_pct
            .map_or_else(|| "n/a".into(), |g| format!("{g:.0}%"));
        let copy_summary: Vec<String> = snap
            .copies
            .iter()
            .filter(|c| !c.gone)
            .map(|c| {
                format!(
                    "P{}={:.0}fps(low={:.0},jit={:.1}ms)@{}Hz",
                    c.index + 1,
                    c.fps,
                    c.fps_1pct_low,
                    c.pacing_jitter_ms,
                    c.monitor_hz
                )
            })
            .collect();
        let fmt_cap =
            |cap: Option<u16>| cap.map_or_else(|| "off".to_string(), |f| format!("{f} FPS"));
        peerparty_launcher_rt::logging::shell_note(&format!(
            "perf: handheld auto-pace {} -> {} (reason={}, gpu={gpu_str}, copies=[{}])",
            fmt_cap(prev_cap),
            fmt_cap(change.cap),
            change.reason,
            copy_summary.join(", ")
        ));
        self.sync_all_fps_caps();
    }
}
