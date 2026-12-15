use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HostMsg;

use super::super::*;
use super::IDLE_EVENT_DRIVEN_WAIT_MS;

impl PerfState {
    /// Builds diagnostic context flags for `PerfMonitor::sample`.
    pub(in super::super) fn diag_context(
        &self,
        compositor: Option<&CompositorWindow>,
        instances: &[InstanceConn],
    ) -> perf::DiagContext {
        let render_scale = match compositor {
            Some(c) if c.render_scale() == peerparty_protocol::session::RENDER_SCALE_AUTO => {
                instances
                    .iter()
                    .enumerate()
                    .filter(|(_, inst)| !inst.is_gone())
                    .map(|(i, _)| c.pane_render_scale(i))
                    .max()
                    .unwrap_or(100)
            }
            Some(c) => c.render_scale(),
            None => 100,
        };
        perf::DiagContext {
            vram_budget_on: *self.vram_budget_saved,
            cpu_balance_on: *self.cpu_balance_live,
            priority_boost_on: *self.priority_boost,
            render_scale,
        }
    }

    /// Effective FPS cap for copy `i` (per-player override if set, else global `self.fps_cap`,
    /// falling back to `self.auto_fps_cap` when global cap is `Display`).
    pub(in super::super) fn effective_fps_cap_for(
        &self,
        i: usize,
    ) -> peerparty_launcher_rt::launch_types::FpsCap {
        match self.pane_fps_caps.get(i).copied().flatten() {
            Some(fps) if fps > 0 => {
                peerparty_launcher_rt::launch_types::FpsCap::Fixed(fps.clamp(15, 240))
            }
            _ if *self.fps_cap != peerparty_launcher_rt::launch_types::FpsCap::Display => {
                *self.fps_cap
            }
            _ => self.auto_fps_cap.map_or(
                *self.fps_cap,
                peerparty_launcher_rt::launch_types::FpsCap::Fixed,
            ),
        }
    }

    /// Resets any active handheld auto-pace cap when the player manually changes FPS or sync.
    pub(in super::super) fn clear_auto_fps_cap(&mut self, reason: &str) {
        if let Some(prev) = self.auto_fps_cap.take() {
            peerparty_launcher_rt::logging::shell_note(&format!(
                "perf: handheld auto-pace {prev} FPS -> off ({reason})"
            ));
        }
        self.auto_pacer.reset_with_settle(Instant::now());
    }

    /// Re-applies the active FPS cap / VSync divisor to every running copy using its
    /// per-player override (when set) and hosting monitor's current refresh rate.
    pub(in super::super) fn sync_all_fps_caps(
        &self,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
    ) {
        for (i, inst) in instances.iter().enumerate() {
            if !inst.is_gone() {
                let hz = compositor.map_or(60, |c| c.pane_refresh_hz(i));
                inst.set_fps_cap(self.effective_fps_cap_for(i), *self.sync_frames, hz);
            }
        }
    }

    /// Cached refresh rate (Hz) for compositor monitor `mon`, refreshing OS display metadata
    /// at most once every 5 seconds so `frame_shell_inner` never polls XRandR/GDI every frame.
    pub(in super::super) fn cached_monitor_refresh_hz(
        &mut self,
        mon: usize,
        compositor: Option<&CompositorWindow>,
    ) -> u32 {
        let stale = self
            .monitor_refresh_at
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
        if stale {
            let infos = MonitorBounds::all_info();
            let comp_mons: Vec<MonitorBounds> = compositor
                .map(|c| c.monitors().to_vec())
                .unwrap_or_default();
            self.monitor_refresh_hz = if comp_mons.is_empty() {
                infos.iter().map(|m| m.refresh_hz.max(30)).collect()
            } else {
                comp_mons
                    .iter()
                    .enumerate()
                    .map(|(idx, cb)| {
                        infos
                            .iter()
                            .find(|m| {
                                m.bounds.x == cb.x
                                    && m.bounds.y == cb.y
                                    && m.bounds.width == cb.width
                                    && m.bounds.height == cb.height
                            })
                            .or_else(|| infos.get(idx))
                            .map_or(60, |m| m.refresh_hz.max(30))
                    })
                    .collect()
            };
            self.monitor_refresh_at = Some(Instant::now());
        }
        self.monitor_refresh_hz
            .get(mon)
            .copied()
            .unwrap_or(60)
            .max(30)
    }

    pub(in super::super) fn studio_sync(&self) -> StudioSync {
        if !*self.sync_frames {
            StudioSync::Off
        } else {
            match self.fps_cap.sync_divisor() {
                2 => StudioSync::Half,
                3 => StudioSync::Third,
                _ => StudioSync::Full,
            }
        }
    }

    /// Samples or reuses the latest per-copy FPS / frame time telemetry for pane `i`.
    pub(in super::super) fn sample_open_pane(
        &mut self,
        i: usize,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
    ) -> (Option<f32>, Option<f32>) {
        let snap =
            if self
                .monitor
                .needs_sample(instances.len(), perf::SampleMode::Full, Instant::now())
            {
                let pane_mon = compositor.map_or(0, |c| c.pane_monitor(i));
                let target_hz = self.cached_monitor_refresh_hz(pane_mon, compositor);
                let diag = self.diag_context(compositor, instances);
                perf::sample_instances(
                    &mut self.monitor,
                    instances,
                    compositor,
                    target_hz,
                    &self.monitor_refresh_hz,
                    diag,
                    perf::SampleMode::Full,
                )
            } else {
                self.monitor.snapshot()
            };
        snap.copies
            .get(i)
            .filter(|c| !c.gone && c.fps > 0.0)
            .map_or((None, None), |c| (Some(c.fps), Some(c.frame_ms)))
    }

    /// Earliest sampling deadline when the in-game Performance HUD is enabled.
    pub(in super::super) fn idle_deadline(&self, prefs: &Prefs, now: Instant) -> Option<Instant> {
        if perf::PerfHudMode::from_pref(&prefs.perf_hud) != perf::PerfHudMode::Off {
            Some(self.monitor.next_sample_at().unwrap_or(now))
        } else {
            None
        }
    }

    /// Cycles the in-game Performance HUD mode on `Ctrl+Alt+P`, updates `prefs`, and
    /// returns an optional toast `(title, detail)` when toasts are enabled.
    pub(in super::super) fn cycle_hud_mode(
        &mut self,
        prefs: &mut PrefsState,
        cur: &InstanceConn,
    ) -> Option<(String, String)> {
        let next = perf::PerfHudMode::from_pref(&prefs.perf_hud).next();
        prefs.edit_if(|p| {
            p.perf_hud = next.as_pref().into();
            true
        });
        self.platform_hud.invalidate_hud();
        let text = format!(
            "session: Ctrl+Alt+P cycled performance HUD to {}",
            next.as_pref()
        );
        cur.send(&HostMsg::Note { text });
        prefs.toasts.then(|| {
            (
                peerparty_launcher_rt::t!("perf.hud_title").to_string(),
                peerparty_launcher_rt::t!("perf.toast_hud_mode", mode = next.label()),
            )
        })
    }

    /// Runs the closed-loop handheld fair-share FPS pacer at ~1 Hz on SteamOS split-screen
    /// sessions when no manual FPS cap or per-player override is set.
    pub(in super::super) fn tick_handheld_auto_pacer(
        &mut self,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
        prefs: &Prefs,
        shell_visible: bool,
        any_pane_overlay: bool,
    ) {
        if !peerparty_launcher_rt::steamos::is_steamos() || compositor.is_none() {
            return;
        }
        if *self.fps_cap != peerparty_launcher_rt::launch_types::FpsCap::Display
            || self.pane_fps_caps.iter().any(Option::is_some)
        {
            return;
        }
        let now = Instant::now();
        if self
            .auto_pace_at
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1))
        {
            return;
        }
        self.auto_pace_at = Some(now);
        let live_count = instances.iter().filter(|i| !i.is_gone()).count();
        if live_count < 2 {
            if self.auto_fps_cap.is_some() {
                self.clear_auto_fps_cap("fewer than 2 live copies");
                self.sync_all_fps_caps(instances, compositor);
            }
            return;
        }
        // Pause hysteresis timers while the Full Menu is open so menu stalls never trigger
        // an immediate cap change upon closing.
        if shell_visible {
            self.auto_pacer.pause_until_settled(now);
            return;
        }
        if !self.auto_pace_logged {
            self.auto_pace_logged = true;
            self.auto_pacer.pause_until_settled(now);
            let boosted = if !*self.priority_boost {
                let n = perf::apply_priority_boost_live(instances, true);
                if n > 0 {
                    self.priority_boost.set(true);
                }
                n
            } else {
                live_count
            };
            peerparty_launcher_rt::logging::shell_note(&format!(
                "perf: handheld auto-pacer armed (live={live_count}, mode=Auto, priority_boost={boosted}/{live_count})"
            ));
        }
        let hud_on = perf::PerfHudMode::from_pref(&prefs.perf_hud) != perf::PerfHudMode::Off;
        let sample_mode = if hud_on || any_pane_overlay {
            perf::SampleMode::Full
        } else {
            perf::SampleMode::SystemOnly
        };
        let snap = if self.monitor.needs_sample(instances.len(), sample_mode, now) {
            let target_hz = self.cached_monitor_refresh_hz(0, compositor);
            let diag = self.diag_context(compositor, instances);
            perf::sample_instances(
                &mut self.monitor,
                instances,
                compositor,
                target_hz,
                &self.monitor_refresh_hz,
                diag,
                sample_mode,
            )
        } else {
            self.monitor.snapshot()
        };
        let Some(change) = self
            .auto_pacer
            .update(&snap.copies, snap.system.gpu_pct, now)
        else {
            return;
        };
        let prev_cap = *self.auto_fps_cap;
        self.auto_fps_cap.set(change.cap);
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
        self.sync_all_fps_caps(instances, compositor);
    }
}

/// Earliest active timer deadline that must wake an idle event-driven compositor loop
/// before `IDLE_EVENT_DRIVEN_WAIT_MS` elapses.
pub(in super::super) fn idle_compositor_deadline(
    overlay: &OverlayController,
    lifecycle: &SessionLifecycle,
    perf: &PerfState,
    prefs: &Prefs,
    now: Instant,
) -> Option<Instant> {
    let mut earliest: Option<Instant> = None;
    let mut fold = |at: Option<Instant>| {
        if let Some(at) = at {
            earliest = Some(earliest.map_or(at, |cur| cur.min(at)));
        }
    };
    let close = *lifecycle.close;
    fold(overlay.idle_deadline());
    fold(close.idle_deadline());
    fold(lifecycle.stagger.idle_deadline(close.is_closing(), now));
    fold(perf.idle_deadline(prefs, now));
    earliest
}

/// Computes how long the host loop should wait before its next tick (ms).
pub(in super::super) fn tick_wait_at(
    host: &SessionHost,
    open: bool,
    now: Instant,
    in_front: bool,
) -> u32 {
    let last_frame = if host.shell.ui.is_visible() {
        host.shell.ui.last_frame
    } else if host.shell.studio.active {
        host.shell.studio.last_frame
    } else {
        host.overlay.panes[*host.focus].render.last_frame
    };
    if host.shell.ui.is_fast_animating() {
        // Smooth 60+ fps zoom-out / zoom-in easing curve.
        return 8;
    }
    if open && input::pending() {
        // Input waits: the next frame as soon as the last one is far enough behind.
        FRAME_GAP
            .saturating_sub(now.saturating_duration_since(last_frame))
            .as_millis() as u32
    } else if host.shell.ui.is_visible() && !host.shell.ui.is_dirty() && !host.overlay.any_open() {
        // Settled in-game shell: halve idle polling to ~30 Hz (keeping gamepad response
        // snappy) while honoring any earlier scheduled wakeup (e.g. toast fade-out).
        let cap = Duration::from_millis(33);
        let wait = match host.shell.ui.next_wakeup() {
            Some(at) => at.saturating_duration_since(now).min(cap),
            None => cap,
        };
        wait.as_millis().clamp(1, 33) as u32
    } else if open || host.overlay.panes.iter().any(|p| p.overlay.has_toasts()) {
        16
    } else if host.compositor.is_some() && in_front {
        if host.input.hub.uses_xinput_polling() {
            // Windows XInput requires 60 Hz polling because XInput has no event wake API.
            16
        } else {
            // Unix/Linux: HID/evdev, KBM, and IPC hook messages all wake `desktop::wait`
            // immediately via `desktop::notify_input()`, so relax idle pacing to ~15 Hz
            // while clamping to any active timer deadline.
            let cap = Duration::from_millis(u64::from(IDLE_EVENT_DRIVEN_WAIT_MS));
            let deadline = idle_compositor_deadline(
                &host.overlay,
                &host.lifecycle,
                &host.perf,
                &host.prefs,
                now,
            );
            let wait = match deadline {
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
