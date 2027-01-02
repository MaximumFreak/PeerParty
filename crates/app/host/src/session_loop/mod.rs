use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HostMsg;

use super::*;
use peerparty_display::desktop;
use peerparty_input::input_hub;

pub(super) mod focus;
pub(super) mod pacing;
pub(super) mod session_tick;
pub(super) mod stagger;
mod tick_helpers;

#[cfg(test)]
mod tests;

/// Collects enabled overlay hotkey virtual-key codes into a stack buffer without heap allocation.
pub(super) fn active_hotkeys(enabled: bool, hotkeys: [(bool, u32); 4]) -> ([u32; 4], usize) {
    let mut buf = [0u32; 4];
    let mut len = 0;
    if enabled {
        for (on, vk) in hotkeys {
            if on && let Some(slot) = buf.get_mut(len) {
                *slot = vk;
                len += 1;
            }
        }
    }
    (buf, len)
}

/// Computes the next full-tick deadline without pushing an unexpired deadline forward on
/// early wakes (which would starve `tick()` / `CLOSE_WAIT` when `open == true` and
/// `has_unblocked_kbm_instance()` is active), while still allowing `open` to tighten a
/// longer idle deadline.
fn next_step_due(due: Instant, now: Instant, open: bool, wait_ms: u32) -> Instant {
    let target = now + Duration::from_millis(wait_ms.into());
    if now >= due || (open && target < due) {
        target
    } else {
        due
    }
}

/// Which lightweight path `SessionHost::step()` can take on an early wakeup before `due`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepFastPath {
    FullTick,
    KbmOnly,
    PadOnly,
    PadAndKbm,
}

/// Idle host tick cap (ms) on platforms without XInput polling (Unix/Linux), where
/// gamepad, keyboard/mouse, and IPC hook messages all wake `desktop::wait` via
/// `desktop::notify_input()`. Active timers (chord hold, stagger spawns, close timeouts,
/// perf HUD sampling) clamp below this cap as needed.
const IDLE_EVENT_DRIVEN_WAIT_MS: u32 = 66;

#[derive(Default)]
struct StepLifecycle {
    closing: bool,
    panes_stale: bool,
}

#[derive(Default)]
struct StepTiming {
    due_elapsed: bool,
    hook_msg_changed: bool,
}

#[derive(Default)]
struct StepOverlay {
    open: bool,
    open_input_pending: bool,
    has_unblocked_kbm: bool,
}

#[derive(Default)]
struct StepInputChanges {
    kbm_others: bool,
    pad: bool,
    home: bool,
}

#[derive(Default)]
struct StepInputs {
    lifecycle: StepLifecycle,
    timing: StepTiming,
    overlay: StepOverlay,
    input: StepInputChanges,
}

fn classify_step(s: StepInputs) -> StepFastPath {
    if s.lifecycle.closing
        || s.lifecycle.panes_stale
        || s.input.home
        || s.timing.hook_msg_changed
        || s.input.kbm_others
        || s.timing.due_elapsed
        || s.overlay.open_input_pending
    {
        return StepFastPath::FullTick;
    }
    if s.overlay.open {
        return if !s.input.pad && s.overlay.has_unblocked_kbm {
            StepFastPath::KbmOnly
        } else {
            StepFastPath::FullTick
        };
    }
    if s.input.pad {
        if s.overlay.has_unblocked_kbm {
            StepFastPath::PadAndKbm
        } else {
            StepFastPath::PadOnly
        }
    } else {
        StepFastPath::KbmOnly
    }
}

impl SessionHost {
    pub(super) fn run(mut self) {
        peerparty_input::pad::set_input_wake(Some(std::sync::Arc::new(desktop::notify_input)));
        // When the next whole tick is due. Raw input from a moving mouse or an event-driven
        // HID/evdev controller wakes the wait between 60 Hz ticks: before `due`, with no
        // overlay open and no key/button/home transition needing a full tick, only the
        // lightweight `kbm_tick` / `pad_tick` path runs.
        let mut due = Instant::now();
        let mut others = self.input.hub.kbm_others();
        let mut pad_seq =
            peerparty_input::pad::input_seq().wrapping_add(u64::from(self.companion.pad_seq()));
        let mut pad_home = peerparty_input::pad::home_seq();
        while self.step(&mut due, &mut others, &mut pad_seq, &mut pad_home) {}
        self.finish();
    }

    /// Runs one non-blocking/bounded-wait step of the session host loop. Returns `false`
    /// once every game copy in the session has exited.
    pub(crate) fn step(
        &mut self,
        due: &mut Instant,
        others: &mut u64,
        pad_seq: &mut u64,
        pad_home: &mut u64,
    ) -> bool {
        let open = self.overlay.any_open() || self.shell_active();
        let now = Instant::now();
        let wait_target = pacing::tick_wait_at(self, open, now, self.in_front());
        *due = next_step_due(*due, now, open, wait_target);
        let rem = due.saturating_duration_since(now);
        let wait_ms = if rem.is_zero() {
            0
        } else {
            ((rem.as_nanos().saturating_add(999_999)) / 1_000_000) as u32
        };
        if self.wait(wait_ms) {
            return false;
        }
        let o = self.input.hub.kbm_others();
        let ps =
            peerparty_input::pad::input_seq().wrapping_add(u64::from(self.companion.pad_seq()));
        let ph = peerparty_input::pad::home_seq();
        let hm = pipe::hook_msg_seq();
        let fast = classify_step(StepInputs {
            lifecycle: StepLifecycle {
                closing: self.lifecycle.close.is_closing(),
                panes_stale: self.lifecycle.panes_stale,
            },
            timing: StepTiming {
                due_elapsed: Instant::now() >= *due,
                hook_msg_changed: hm != self.lifecycle.last_hook_msg_seq,
            },
            overlay: StepOverlay {
                open,
                open_input_pending: open && input::pending(),
                has_unblocked_kbm: self.has_unblocked_kbm_instance(),
            },
            input: StepInputChanges {
                kbm_others: o != *others,
                pad: ps != *pad_seq,
                home: ph != *pad_home,
            },
        });
        match fast {
            StepFastPath::KbmOnly => {
                if let Err(e) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.kbm_tick()))
                {
                    self.tick_failed(e);
                }
                return true;
            }
            StepFastPath::PadOnly => {
                *pad_seq = ps;
                if let Err(e) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.pad_tick()))
                {
                    self.tick_failed(e);
                }
                return true;
            }
            StepFastPath::PadAndKbm => {
                *pad_seq = ps;
                if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.pad_tick();
                    self.kbm_tick();
                })) {
                    self.tick_failed(e);
                }
                return true;
            }
            StepFastPath::FullTick => {}
        }
        *others = o;
        *pad_seq = ps;
        *pad_home = ph;
        self.lifecycle.last_hook_msg_seq = hm;
        // The next wait starts over from its full length, as after any tick.
        *due = Instant::now();
        if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.tick())) {
            self.tick_failed(e);
        }
        true
    }

    /// Tears down input capture, direct routing, and flushes saved preferences after a session ends.
    pub(crate) fn finish(mut self) {
        let had_compositor = self.compositor.is_some();
        if had_compositor || self.lifecycle.close.is_closing() {
            peerparty_rt::logging::shell_note("session: all copies exited; finishing host");
        }
        self.input
            .hub
            .set_direct_routing(input_hub::DirectRouting::default());
        peerparty_input::pad::set_input_wake(None);
        platform::clear_input_capture_state();
        input::capture(false);
        input::watch_hotkeys(&[]);
        self.shell.ui.detach_desktop();
        self.companion.stop(self.compositor.as_mut());
        self.prefs.finish();
        if had_compositor {
            self.compositor = None;
            peerparty_rt::logging::shell_note("session: compositor closed");
        }
        if let Some(args) = self.lifecycle.pending_switch_args.take()
            && let Ok(exe) = std::env::current_exe()
            && let Err(e) = std::process::Command::new(exe).args(&args).spawn()
        {
            peerparty_rt::logging::shell_note(&format!(
                "session: failed to spawn switched game process: {e}"
            ));
        }
    }

    /// A tick panicked: said (the first few times) in the focused copy's log.
    pub(super) fn tick_failed(&mut self, e: Box<dyn std::any::Any + Send>) {
        self.lifecycle.panics += 1;
        if self.lifecycle.panics <= 3 {
            let what = e
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| e.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            peerparty_rt::logging::shell_note(&format!(
                "session: host tick panicked ({what}); continuing"
            ));
            if let Some(cur) = self.cur() {
                cur.send(&HostMsg::Note {
                    text: format!(
                        "overlay: the overlay's host failed a tick ({what}); it carries on"
                    ),
                });
            }
        }
    }

    /// The lightweight path between ticks when raw input from a moving mouse wakes the
    /// wait: forwards queued mouse/key messages and publishes each copy's KBM input block.
    pub(super) fn kbm_tick(&mut self) {
        let _ = self.kbm_tick_with_front(self.in_front());
    }

    fn kbm_tick_with_front(&mut self, mut front: bool) -> bool {
        if self.forward_queued_input() {
            front = self.in_front();
        }
        let focus = self.compositor.as_ref().map(|_| *self.focus).filter(|_| {
            front && !*self.input.routing.kbm_off && !self.pane_blocked_by_ui(*self.focus)
        });
        let multi_mouse = self.multi_mouse_active();
        let focus_cursor = if multi_mouse {
            None
        } else {
            focus.and_then(|f| self.compositor.as_ref().and_then(|c| c.cursor_screen(f)))
        };
        let focus_pane = self.focus_pane_projection(focus, front);
        focus::fill_pane_compositor_hwnds(
            &mut self.scratch.pane_hwnds,
            self.compositor.as_ref(),
            self.instances.len(),
        );
        self.sync_direct_routing(front);
        let remote_ov = self
            .companion
            .remote_overlay(self.compositor.as_ref(), &self.instances);
        self.input.hub.set_remote_overlay(remote_ov);
        self.input.hub.publish_kbm_profiles(
            &mut self.instances,
            &self.input.routing.profiles,
            multi_mouse,
            (focus, focus_cursor, focus_pane, &self.scratch.pane_hwnds),
        );
        if let Some(c) = self.compositor.as_ref() {
            let _ = c.take_cursor_dirty();
        }
        front
    }

    /// Fast controller-only publish path between full ticks when an event-driven HID/evdev
    /// gamepad thread wakes `desktop::wait` without any open overlay or hotkey/home change.
    pub(super) fn pad_tick(&mut self) {
        self.scratch.open.clear();
        for i in 0..self.overlay.panes.len() {
            self.scratch.open.push(self.pane_blocked_by_ui(i));
        }
        let front = !self.shell.ui.single_copy() || self.in_front();
        self.fill_pads_held(front);
        let remote_ov = self
            .companion
            .remote_overlay(self.compositor.as_ref(), &self.instances);
        self.input.hub.set_remote_overlay(remote_ov);
        self.input.hub.publish_pads_profiles(
            &mut self.instances,
            &self.input.routing.profiles,
            &self.input.routing.seat_map,
            &self.scratch.open,
            &self.scratch.pads_held,
        );
    }

    /// Waits up to `ms` for the first running copy to exit or input to arrive.
    /// Returns `true` when every copy in the session has exited.
    pub(super) fn wait(&mut self, ms: u32) -> bool {
        let Some(first) = self.instances.iter().position(|i| !i.is_gone()) else {
            return true;
        };
        let ended = match self.instances.get(first).and_then(|inst| inst.ended()) {
            Some(e) => desktop::wait(e, ms),
            None => {
                std::thread::sleep(Duration::from_millis(ms.into()));
                false
            }
        };
        if ended && let Some(inst) = self.instances.get_mut(first) {
            inst.end();
        }
        let mut any_ended = ended;
        for inst in self.instances.iter_mut().skip(first + 1) {
            any_ended |= !inst.is_gone() && inst.check_ended();
        }
        if self.instances.iter().all(|i| i.is_gone()) {
            return true;
        }
        if any_ended {
            self.lifecycle.panes_stale = true;
            for i in 0..self.instances.len() {
                if self.instances.get(i).is_some_and(|inst| inst.is_gone()) {
                    self.hide(i);
                }
            }
            if self
                .instances
                .get(*self.focus)
                .is_some_and(|inst| inst.is_gone())
            {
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

    fn forward_queued_input(&mut self) -> bool {
        let clicked = session_tick::forward_queued_input(
            *self.focus,
            self.overlay.any_open() || self.shell_active(),
            &self.input.routing,
            &self.instances,
            self.compositor.as_mut(),
            &mut self.scratch.can_click,
        );
        if let Some(pane) = clicked {
            self.apply_session_focus(Some(pane), None);
            true
        } else {
            false
        }
    }

    fn messages(&mut self) -> bool {
        let mut msgs = std::mem::take(&mut self.scratch.msgs);
        let mut any = false;
        for i in 0..self.instances.len() {
            msgs.clear();
            if let Some(p) = self.instances.get(i).and_then(|inst| inst.pipe()) {
                msgs.extend(p.rx.try_iter());
            }
            if !msgs.is_empty() {
                any = true;
            }
            for msg in msgs.drain(..) {
                self.message(i, msg);
            }
        }
        self.scratch.msgs = msgs;
        any
    }

    fn reload_prefs(&mut self) {
        let Some(reloaded) = self.prefs.reload() else {
            return;
        };
        if reloaded.auto_accept_changed {
            let val = if self.prefs.auto_accept {
                "auto"
            } else {
                "ask"
            };
            for inst in self.instances.iter().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "auto_accept".into(),
                    value: val.into(),
                });
            }
        }
        self.overlay
            .refresh_hints(&self.prefs, *self.focus, self.compositor.is_some());
        self.overlay.redraw_all();
        if let Some(cur) = self.cur() {
            cur.send(&HostMsg::Note {
                text: format!("overlay: settings updated ({})", reloaded.what.join(", ")),
            });
        }
    }

    fn firewall_tick(&mut self) {
        let lan_unreachable = self
            .overlay
            .panes
            .get(*self.focus)
            .is_some_and(|p| p.overlay.state.lan_unreachable.is_some());
        let Some(effect) = self.firewall.poll(lan_unreachable) else {
            return;
        };
        match effect {
            session_overlay::FirewallTickEffect::Fixed { message, ok } => {
                let until = Instant::now() + Duration::from_secs(6);
                for p in &mut self.overlay.panes {
                    p.overlay.notice = Some((message.clone(), until));
                    p.render.dirty = true;
                }
                if self.shell.ui.is_visible() {
                    let color = if ok {
                        peerparty_ui_kit::theme::GOOD
                    } else {
                        peerparty_ui_kit::theme::WARN
                    };
                    self.shell.ui.show_toast(message.clone(), color);
                }
                if let Some(cur) = self.cur() {
                    cur.send(&HostMsg::Note {
                        text: format!("firewall: {message}"),
                    });
                }
            }
            session_overlay::FirewallTickEffect::Checked { row, newly_blocked } => {
                let f = *self.focus;
                if newly_blocked && self.overlay.panes.get(f).is_some_and(|p| !p.visible) {
                    let hint = self
                        .overlay
                        .open_hint(&self.prefs, f, self.compositor.is_some());
                    let title = row.as_ref().map(|r| r.title.clone()).unwrap_or_default();
                    if let Some(pane) = self.overlay.panes.get_mut(f) {
                        pane.overlay.toast(
                            title,
                            peerparty_rt::t!("toast.firewall_blocks", keys = hint),
                        );
                    }
                }
                for p in &mut self.overlay.panes {
                    if p.overlay.firewall != row {
                        p.overlay.firewall = row.clone();
                        p.render.dirty = true;
                    }
                }
            }
        }
    }

    fn stagger_tick(&mut self) -> bool {
        let spawned = self.lifecycle.stagger.tick(stagger::StaggerTickCtx {
            instances: &mut self.instances,
            compositor: &mut self.compositor,
            input: &mut self.input.hub,
            pads: &mut self.input.pads,
            routing: &mut self.input.routing,
            overlay: &mut self.overlay,
            audio: &mut self.audio,
            perf: &self.perf,
            prefs: &self.prefs,
            pixels: self.lifecycle.pixels,
            started: self.lifecycle.started,
            closing: self.lifecycle.close.is_closing(),
            game_title: &self.lifecycle.game_title,
        });
        if spawned {
            self.lifecycle.panes_stale = true;
            self.overlay
                .refresh_hints(&self.prefs, *self.focus, self.compositor.is_some());
            self.sync_audio_monitors();
        }
        spawned
    }

    fn session_tick(&mut self, kbm_already_forwarded: bool) -> bool {
        if self.compositor.is_none() {
            return false;
        }
        let shell_on = self.shell_active();
        if !self.reconcile_compositor_monitors() {
            return true;
        }
        if let Some(c) = self.compositor.as_mut()
            && !ClosePhase::advance(
                &mut self.lifecycle.close,
                &mut self.lifecycle.pending_switch_args,
                c,
                &mut self.instances,
            )
        {
            return true;
        }
        let actions = if let Some(c) = self.compositor.as_mut() {
            session_tick::poll_session_focus_and_hotkeys(
                c,
                *self.focus,
                shell_on,
                &self.instances,
                &self.input.routing,
                &mut self.overlay,
                &mut self.shell,
            )
        } else {
            return false;
        };
        if actions.layout_cycled {
            self.sync_audio_monitors();
        }
        self.lifecycle.panes_stale |= actions.panes_stale;
        let prev_focus = *self.focus;
        self.apply_session_focus(actions.focus, actions.keyed);
        let had_stale = self.lifecycle.panes_stale;
        self.sync_stale_panes();
        if actions.cycle_hud {
            let focus_idx = *self.focus;
            if let Some(inst) = self.instances.get(focus_idx)
                && let Some((title, detail)) = self.perf.cycle_hud_mode(&mut self.prefs, inst)
                && self.prefs.ui.toasts
                && let Some(pane) = self.overlay.panes.get_mut(focus_idx)
            {
                pane.overlay.toast(title, detail);
            }
        }
        if actions.toggle_studio {
            if self.shell.studio.active && !self.shell.ui.is_visible() {
                session_shell::close_layout_studio(self);
            } else {
                session_shell::open_layout_studio(self);
            }
        }
        session_tick::maintain_compositor_and_notes(
            self.compositor.as_mut(),
            &self.instances,
            &self.lifecycle.stagger,
            &mut self.scratch.pending,
        );
        let needs_forward = !kbm_already_forwarded
            || had_stale
            || actions.layout_cycled
            || actions.focus.is_some()
            || actions.keyed.is_some();
        let clicked = needs_forward && self.forward_queued_input();
        *self.focus != prev_focus
            || actions.keyed.is_some()
            || actions.layout_cycled
            || actions.toggle_studio
            || had_stale
            || clicked
    }

    fn reconcile_compositor_monitors(&mut self) -> bool {
        let poll_monitors = !self.lifecycle.close.is_closing();
        let (reconciled, hz_changed) = {
            let Some(c) = self.compositor.as_mut() else {
                return false;
            };
            let rec = if c.tick_with_poll(poll_monitors) {
                self.lifecycle.panes_stale = true;
                Some((
                    c.take_recreated_outputs(),
                    c.take_monitor_remap(),
                    c.monitors().len(),
                    c.slots().to_vec(),
                ))
            } else {
                None
            };
            (rec, c.take_refresh_hz_changed())
        };
        let mut shell_mon_gone = false;
        let mut studio_mon_changed = false;
        if let Some((recreated, remap, mon_count, slots)) = reconciled {
            self.shell.bump_external_view();
            self.perf.monitor_refresh_at = None;
            if self.shell.ui.is_visible() {
                self.shell.ui.studio.set_slots(slots.clone());
            }
            if self.shell.studio.active {
                self.shell.studio.set_slots(slots);
            }
            let (gone, studio_changed) = self.apply_monitor_remap(remap.as_deref(), mon_count);
            shell_mon_gone = gone;
            studio_mon_changed = studio_changed;
            if !shell_mon_gone && self.shell.ui.is_visible() {
                let max_mon = mon_count.saturating_sub(1);
                let host_mon = self.shell.monitor.unwrap_or(0).min(max_mon);
                let active_mon = self.shell.ui.studio.active_monitor.min(max_mon);
                if let Some(c) = self.compositor.as_mut() {
                    c.set_stage_monitor_on(
                        host_mon,
                        (active_mon != host_mon).then_some(active_mon),
                        &self.instances,
                    );
                }
            }
            self.reset_recreated_monitor_overlays(&recreated, mon_count);
            self.sync_audio_monitors();
        }
        if hz_changed {
            self.perf.monitor_refresh_at = None;
            self.sync_all_fps_caps();
        }
        if shell_mon_gone {
            session_shell::finish_shell_close(self, "monitor disconnected");
            return false;
        }
        if studio_mon_changed {
            self.update_capture();
        }
        true
    }

    fn apply_session_focus(&mut self, focus: Option<usize>, keyed: Option<usize>) {
        if let Some(i) = keyed {
            let (pid, slot) = self
                .instances
                .get(*self.focus)
                .map_or((0, None), |inst| (inst.pid, Some(inst.spec.slot)));
            match self.instances.get(i) {
                Some(inst) if !inst.is_gone() => peerparty_rt::logging::note_for_slot(
                    inst.pid,
                    Some(inst.spec.slot),
                    &format!(
                        "session: Ctrl+Alt+{}: player {}'s pane has the keyboard and mouse",
                        i + 1,
                        i + 1
                    ),
                ),
                _ => peerparty_rt::logging::note_for_slot(
                    pid,
                    slot,
                    &format!(
                        "session: Ctrl+Alt+{}: there's no player {} in this session",
                        i + 1,
                        i + 1
                    ),
                ),
            }
        }
        if let Some(i) =
            focus.filter(|&i| self.instances.get(i).is_some_and(|inst| !inst.is_gone()))
        {
            let was_kbm_off = *self.input.routing.kbm_off;
            if keyed == Some(i) {
                self.input.routing.kbm_off.set(false);
            }
            if i != *self.focus {
                self.set_focus(i);
                self.lifecycle.panes_stale = true;
            } else if keyed == Some(i)
                && was_kbm_off
                && let Some(c) = self.compositor.as_ref()
            {
                c.activate_pane(i, &self.instances);
            }
            if keyed == Some(i)
                && self.prefs.ui.toasts
                && let Some(pane) = self.overlay.panes.get_mut(i)
            {
                pane.overlay.toast(
                    peerparty_rt::t!("toast.kbm_here", n = i + 1),
                    peerparty_rt::t!("toast.kbm_here_detail"),
                );
            }
        }
    }

    fn sync_stale_panes(&mut self) {
        for inst in &mut self.instances {
            if inst.refresh_window() {
                self.lifecycle.panes_stale = true;
            }
        }
        if std::mem::take(&mut self.lifecycle.panes_stale) {
            if let Some(c) = self.compositor.as_mut() {
                self.companion.release_stale_source(c, &self.instances);
                c.sync_instances(&mut self.instances);
                for (i, inst) in self.instances.iter_mut().enumerate() {
                    if !inst.is_gone() {
                        let ev = c.frame_event_for(i);
                        inst.sync_capture_event(ev.as_deref());
                    }
                }
            }
            self.reconcile_pane_overlay_monitors();
            self.sync_all_fps_caps();
            self.update_capture();
            self.overlay.redraw_all();
            let hidden = self
                .compositor
                .as_ref()
                .map(|c| self.overlay.hidden_open_panes(c))
                .unwrap_or_default();
            for i in hidden {
                self.hide(i);
            }
        }
    }

    pub(super) fn tick(&mut self) {
        input::heartbeat();
        let mut front = self.in_front();
        // Forward queued mouse/key messages and publish KBM immediately before controller
        // polling and window maintenance so clicks and moves never stall behind a full tick.
        let mut kbm_state: Option<(bool, usize, usize, bool, bool)> = None;
        if !self.overlay.under_steam_overlay
            && ((!self.overlay.any_open() && !self.shell_active())
                || self.has_unblocked_kbm_instance())
        {
            front = self.kbm_tick_with_front(front);
            kbm_state = Some((
                front,
                *self.focus,
                self.instances.len(),
                self.overlay.any_open() || self.shell_active(),
                *self.input.routing.kbm_off,
            ));
        }
        // Poll controllers before handling hook messages: when the game opens the
        // overlay on a controller button press (its own Invite button), `show()` must
        // see that button already down in `pad_prev` so `gather()` doesn't fire Row 0
        // on the very first frame.
        self.poll_pads();
        if self.messages() {
            kbm_state = None;
        }
        self.reload_prefs();
        focus::note_fronts(self.compositor.as_ref(), *self.focus, &mut self.instances);
        if let Some(i) = focus::front_copy(self.compositor.as_ref(), &self.instances)
            .filter(|&i| i != *self.focus)
        {
            // In composited split screen, keyboard focus moves only by explicit user
            // action (clicking a pane, Ctrl+Alt+1-9, or overlay/Layout Studio) — never
            // silently when a background copy opens a Win32 dialog or steals foreground.
            if self.compositor.is_none() && !focus::opened_in_front(&self.instances, i) {
                self.set_focus(i);
                kbm_state = None;
            }
        }
        if self.session_tick(kbm_state.is_some()) {
            front = self.in_front();
            kbm_state = None;
        }
        if self
            .companion
            .tick(self.compositor.as_mut(), &self.instances)
        {
            self.lifecycle.panes_stale = true;
            self.shell.bump_external_view();
            kbm_state = None;
        }
        if self.stagger_tick() {
            kbm_state = None;
        }
        if self.audio.refresh.elapsed() >= Duration::from_secs(2) {
            self.audio.refresh = Instant::now();
            let audio = self.audio.get_mut();
            audio.refresh();
            if let Some(msg) = platform::take_audio_fallback_toast(audio)
                && self.prefs.ui.toasts
                && let Some(p) = self.overlay.panes.get_mut(*self.focus)
            {
                p.overlay.toast(msg, String::new());
                p.render.dirty = true;
            }
        }
        self.firewall_tick();
        let focus_idx = *self.focus;
        if let Some(inst) = self.instances.get_mut(focus_idx) {
            session_ipc::track_focus(inst, front);
        }
        let focus_blocked = self.pane_blocked_by_ui(focus_idx);
        self.input.routing.watch_keyboard(
            front,
            focus_idx,
            focus_blocked,
            &self.instances,
            self.compositor.as_ref(),
            &mut self.input.hub,
        );
        let (fg_for_shell, fg_is_gamebar, gamebar, sys_overlay) = self.poll_system_overlays(front);
        let was_focus_open = self
            .overlay
            .panes
            .get(*self.focus)
            .is_some_and(|p| p.visible);
        self.tick_pane_overlays(front, sys_overlay);
        let focus_just_closed = was_focus_open
            && self
                .overlay
                .panes
                .get(*self.focus)
                .is_some_and(|p| !p.visible);
        let shell_front = front && desktop::in_front(std::process::id());
        self.tick_shell_and_studio(shell_front, fg_for_shell, fg_is_gamebar, sys_overlay);
        self.sync_hotkeys_and_open(front, gamebar, sys_overlay, focus_just_closed);
        for i in 0..self.overlay.panes.len() {
            let pad = self.pane_pad(i);
            if let Some(inst) = self.instances.get(i) {
                self.overlay.release_pads(i, pad, inst);
            }
        }
        if !self.overlay.hint_shown
            && !self.shell_active()
            && self
                .instances
                .iter()
                .any(|inst| !inst.is_gone() && (inst.viewport.is_some() || inst.surface.is_some()))
        {
            self.maybe_show_overlay_hint_toast();
        }
        session_overlay::toasts::frame_toasts(self, front);
        platform::frame_perf_hud(self);
        self.perf.tick_handheld_auto_pacer(
            &self.instances,
            self.compositor.as_ref(),
            &self.prefs,
            self.shell.ui.is_visible(),
            self.overlay.any_open(),
        );
        let kbm_synced = kbm_state
            == Some((
                front,
                *self.focus,
                self.instances.len(),
                self.overlay.any_open() || self.shell_active(),
                *self.input.routing.kbm_off,
            ));
        self.publish_tick_input(front, kbm_synced);
        self.update_pointer(front, shell_front);
    }
}
