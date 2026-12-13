use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HostMsg;

use super::*;

mod focus;
mod pacing;
mod session_tick;
mod stagger;

#[cfg(test)]
mod tests;

/// Collects enabled overlay hotkey virtual-key codes into a stack buffer without heap allocation.
fn active_hotkeys(enabled: bool, hotkeys: [(bool, u32); 4]) -> ([u32; 4], usize) {
    let mut buf = [0u32; 4];
    let mut len = 0;
    if enabled {
        for (on, vk) in hotkeys {
            if on {
                buf[len] = vk;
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

fn classify_step(
    closing: bool,
    panes_stale: bool,
    open: bool,
    has_unblocked_kbm: bool,
    kbm_others_changed: bool,
    pad_changed: bool,
    home_changed: bool,
    hook_msg_changed: bool,
    due_elapsed: bool,
    open_input_pending: bool,
) -> StepFastPath {
    if closing
        || panes_stale
        || home_changed
        || hook_msg_changed
        || kbm_others_changed
        || due_elapsed
        || open_input_pending
    {
        return StepFastPath::FullTick;
    }
    if open {
        return if !pad_changed && has_unblocked_kbm {
            StepFastPath::KbmOnly
        } else {
            StepFastPath::FullTick
        };
    }
    if pad_changed {
        if has_unblocked_kbm {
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
        peerparty_launcher_input::pad::set_input_wake(Some(std::sync::Arc::new(
            desktop::notify_input,
        )));
        // When the next whole tick is due. Raw input from a moving mouse or an event-driven
        // HID/evdev controller wakes the wait between 60 Hz ticks: before `due`, with no
        // overlay open and no key/button/home transition needing a full tick, only the
        // lightweight `kbm_tick` / `pad_tick` path runs.
        let mut due = Instant::now();
        let mut others = self.input.kbm_others();
        let mut pad_seq = peerparty_launcher_input::pad::input_seq();
        let mut pad_home = peerparty_launcher_input::pad::home_seq();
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
        let open = self.any_open() || self.shell_active();
        let now = Instant::now();
        *due = next_step_due(*due, now, open, self.tick_wait(open));
        let rem = due.saturating_duration_since(now);
        let wait_ms = if rem.is_zero() {
            0
        } else {
            ((rem.as_nanos().saturating_add(999_999)) / 1_000_000) as u32
        };
        if self.wait(wait_ms) {
            return false;
        }
        let o = self.input.kbm_others();
        let ps = peerparty_launcher_input::pad::input_seq();
        let ph = peerparty_launcher_input::pad::home_seq();
        let hm = pipe::hook_msg_seq();
        let fast = classify_step(
            self.close.is_closing(),
            self.panes_stale,
            open,
            self.has_unblocked_kbm_instance(),
            o != *others,
            ps != *pad_seq,
            ph != *pad_home,
            hm != self.last_hook_msg_seq,
            Instant::now() >= *due,
            open && input::pending(),
        );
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
        self.last_hook_msg_seq = hm;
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
        if had_compositor || self.close.is_closing() {
            peerparty_launcher_rt::logging::shell_note(
                "session: all copies exited; finishing host",
            );
        }
        self.input
            .set_direct_routing(input_hub::DirectRouting::default());
        peerparty_launcher_input::pad::set_input_wake(None);
        platform::clear_input_capture_state();
        input::capture(false);
        input::watch_hotkeys(&[]);
        self.prefs.finish();
        if had_compositor {
            self.compositor = None;
            peerparty_launcher_rt::logging::shell_note("session: compositor closed");
        }
    }

    /// A tick panicked: said (the first few times) in the focused copy's log.
    pub(super) fn tick_failed(&mut self, e: Box<dyn std::any::Any + Send>) {
        self.panics += 1;
        if self.panics <= 3 {
            let what = e
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| e.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            peerparty_launcher_rt::logging::shell_note(&format!(
                "session: host tick panicked ({what}); continuing"
            ));
            self.cur().send(&HostMsg::Note {
                text: format!("overlay: the overlay's host failed a tick ({what}); it carries on"),
            });
        }
    }

    pub(super) fn tick(&mut self) {
        input::heartbeat();
        // Forward queued mouse/key messages and publish KBM immediately before controller
        // polling and window maintenance so clicks and moves never stall behind a full tick.
        if !self.overlay.under_steam_overlay
            && ((!self.any_open() && !self.shell_active()) || self.has_unblocked_kbm_instance())
        {
            self.kbm_tick();
        }
        // Poll controllers before handling hook messages: when the game opens the
        // overlay on a controller button press (its own Invite button), `show()` must
        // see that button already down in `pad_prev` so `gather()` doesn't fire Row 0
        // on the very first frame.
        self.poll_pads();
        self.messages();
        self.reload_prefs();
        self.note_fronts();
        if let Some(i) = self.front_copy().filter(|&i| i != *self.focus) {
            // In composited split screen, keyboard focus moves only by explicit user
            // action (clicking a pane, Ctrl+Alt+1-9, or overlay/Layout Studio) — never
            // silently when a background copy opens a Win32 dialog or steals foreground.
            if self.compositor.is_none() && !self.opened_in_front(i) {
                self.set_focus(i);
            }
        }
        self.session_tick();
        self.stagger_tick();
        if self.audio.refresh.elapsed() >= Duration::from_secs(2) {
            self.audio.refresh = Instant::now();
            let audio = self.audio.get_mut();
            audio.refresh();
            if let Some(msg) = platform::take_audio_fallback_toast(audio)
                && self.prefs.toasts
                && let Some(p) = self.overlay.panes.get_mut(*self.focus)
            {
                p.overlay.toast(msg, String::new());
                p.render.dirty = true;
            }
        }
        self.firewall_tick();
        let front = self.in_front();
        self.track_focus(front);
        self.watch_keyboard(front);
        // Game Bar opens over the whole screen: when `ShellUi` is open, scope the check to
        // `shell_monitor` so Game Bar on another monitor doesn't pause `ShellUi`; otherwise
        // check every active session monitor.
        let gamebar = if !front {
            false
        } else if let Some(c) = self.compositor.as_ref().filter(|c| c.hwnd() != 0) {
            let to_rect = |b: MonitorBounds| {
                let (w, h) = (
                    i32::try_from(b.width).unwrap_or(i32::MAX),
                    i32::try_from(b.height).unwrap_or(i32::MAX),
                );
                Rect {
                    left: b.x,
                    top: b.y,
                    right: b.x.saturating_add(w),
                    bottom: b.y.saturating_add(h),
                }
            };
            if self.shell_active() {
                let mon = if self.shell.ui.is_visible() {
                    self.shell.monitor.unwrap_or(0)
                } else {
                    self.layout_studio.active_monitor
                };
                let b = c.monitors().get(mon).copied().unwrap_or_else(|| c.bounds());
                self.overlay.gamebar.open(Some(to_rect(b)))
            } else {
                c.monitors()
                    .iter()
                    .copied()
                    .map(to_rect)
                    .any(|r| self.overlay.gamebar.open(Some(r)))
            }
        } else {
            let rect = self.game_rect();
            self.overlay.gamebar.open(rect)
        };
        if gamebar != self.overlay.under_gamebar {
            self.overlay.under_gamebar = gamebar;
            self.gamebar_changed(gamebar);
        }
        let steam_overlay = platform::is_steam_overlay_active();
        if steam_overlay != self.overlay.under_steam_overlay {
            self.overlay.under_steam_overlay = steam_overlay;
            self.steam_overlay_changed(steam_overlay);
        }
        let sys_overlay = gamebar || steam_overlay;
        let was_focus_open = self.overlay.panes[*self.focus].visible;
        for i in 0..self.overlay.panes.len() {
            if !self.overlay.panes[i].visible {
                continue;
            }
            if !front {
                self.hide(i);
            } else if self.instances[i]
                .unseen
                .too_long(self.instances[i].ingame, Instant::now())
            {
                // Open, holding the keyboard, mouse and controllers, and on no screen:
                // to the player the game has frozen. Close, and say why where it can
                // be read (the log; a toast once the game leaves fullscreen).
                self.instances[i].send(&HostMsg::Note { text: "overlay: closed again: it was to be drawn inside the game's frames (the game is fullscreen, or drawing is set to in-game) and the game's graphics API isn't one PeerParty draws into".into() });
                self.hide(i);
                self.overlay.panes[i].overlay.toast(
                    peerparty_launcher_rt::t!("toast.cant_draw"),
                    peerparty_launcher_rt::t!("toast.cant_draw_detail"),
                );
            } else if sys_overlay {
                // Game Bar or SteamOS menu has the controller, keyboard and mouse.
                // Buttons pressed in it don't act here once it closes.
                let pad = self.pane_pad(i);
                let nav = &mut self.overlay.panes[i].nav;
                nav.pad_prev = pad;
                nav.repeat.reset();
            } else {
                self.frame_open(i);
            }
        }
        let focus_just_closed = was_focus_open && !self.overlay.panes[*self.focus].visible;
        let shell_front = front && desktop::in_front(std::process::id());
        if self.shell.ui.is_visible() {
            let fg = if !shell_front {
                Some(desktop::foreground())
            } else {
                None
            };
            let fg_is_gamebar = fg.as_ref().is_some_and(|f| is_gamebar_pid(f.pid));
            let guide_grace = self
                .shell
                .opened_by_guide_at
                .is_some_and(|t| t.elapsed() < Duration::from_millis(600));
            if sys_overlay || fg_is_gamebar {
                // Game Bar or SteamOS menu popped up: keep the shell open underneath and
                // pause input until the system menu closes.
                let pad_btns = self.shell_pad(self.shell.monitor.unwrap_or(0)).buttons;
                self.shell.ui.sync_pad_held(pad_btns);
                if fg_is_gamebar && !self.overlay.under_gamebar {
                    self.overlay.under_gamebar = true;
                    self.gamebar_changed(true);
                }
            } else if !shell_front
                && (guide_grace || self.shell.ui.is_auto_zoom_pending() || self.close.is_closing())
            {
                // Brief foreground blip right after pressing Xbox Guide, while a booting
                // game copy pops up a startup dialog/splash, or while the session is shutting
                // down: keep the shell visible underneath, but release low-level input capture
                // so the foreground popup gets the real mouse and keyboard immediately.
                self.set_shell_unfocused(true);
                let pad_btns = self.shell_pad(self.shell.monitor.unwrap_or(0)).buttons;
                self.shell.ui.sync_pad_held(pad_btns);
                if self.shell.ui.is_auto_zoom_pending() || self.close.is_closing() {
                    self.frame_shell(false);
                }
            } else if !shell_front {
                let who = fg
                    .map(|f| format!("{} (pid {})", fg_process_label(f.pid, f.none), f.pid))
                    .unwrap_or_else(|| "unknown".into());
                self.finish_shell_close(&format!("lost foreground to {who}"));
            } else {
                self.set_shell_unfocused(false);
                if !self.pads.homes.is_empty() {
                    peerparty_launcher_rt::logging::shell_note(
                        "shell: Home/Guide pressed while open (ignored — Guide only opens, never closes)",
                    );
                }
                self.frame_shell(true);
            }
        } else if self.layout_studio.active {
            let fg_is_gamebar = !shell_front && is_gamebar_pid(desktop::foreground().pid);
            if sys_overlay || fg_is_gamebar {
                // Pause while Game Bar or SteamOS menu is over us.
                let pad_btns = self.shell_pad(self.layout_studio.active_monitor).buttons;
                self.layout_studio.sync_pad_held(pad_btns);
            } else if !shell_front {
                self.close_layout_studio();
            } else {
                self.frame_studio();
            }
        }
        let multi_mon = self
            .compositor
            .as_ref()
            .is_some_and(|c| c.monitors().len() > 1);
        let (claimed_buf, claimed_len) = active_hotkeys(self.prefs.overlay, self.hotkeys());
        let claimed_hotkeys = &claimed_buf[..claimed_len];
        for i in 0..self.overlay.panes.len() {
            if self.overlay.panes[i].sent_hotkeys.as_deref() != Some(claimed_hotkeys) {
                let vks = claimed_hotkeys.to_vec();
                self.instances[i].send(&HostMsg::Hotkeys { vks: vks.clone() });
                self.overlay.panes[i].sent_hotkeys = Some(vks);
            }
        }
        if front && self.prefs.overlay && !sys_overlay && (!self.shell_active() || multi_mon) {
            if !self.shell_active() {
                // The game doesn't get the opening hotkeys (input.rs `watch_hotkeys`).
                input::watch_hotkeys(claimed_hotkeys);
            } else {
                input::watch_hotkeys(&[]);
            }
            if focus_just_closed {
                let _ = input::take_hotkey();
                self.overlay.latch_open_keys();
            } else {
                self.check_open();
            }
        } else {
            input::watch_hotkeys(&[]);
            if !self.shell_active() {
                self.why_not_open(front, gamebar);
            }
            // A Home or hotkey still down when the game comes back to the front (Guide
            // closing Game Bar) isn't a press.
            self.input.pads().hold_home();
            self.overlay.latch_open_keys();
        }
        for i in 0..self.overlay.panes.len() {
            self.release_pads(i);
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
        self.frame_toasts();
        self.frame_perf_hud();
        self.tick_handheld_auto_pacer();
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
        // The keyboard and mouse are the focused player's only while the session is in
        // front, the focused pane is not blocked by an open UI layer, and KB/M to games is enabled.
        let focus =
            self.compositor.as_ref().map(|_| *self.focus).filter(|_| {
                front && !*self.routing.kbm_off && !self.pane_blocked_by_ui(*self.focus)
            });
        let virtual_cursors = self.multi_mouse_active();
        let focus_cursor = if virtual_cursors {
            None
        } else {
            self.compositor
                .as_ref()
                .and_then(|c| c.cursor_screen(*self.focus))
        };
        let focus_pane = self.focus_pane_projection(focus, front);
        self.fill_pane_compositor_hwnds();
        self.sync_direct_routing(front);
        self.input.publish_session_profiles(
            &mut self.instances,
            &self.routing.profiles,
            &self.routing.seat_map,
            &self.scratch.open,
            &self.scratch.pads_held,
            focus,
            virtual_cursors,
            focus_cursor,
            focus_pane,
            &self.scratch.pane_hwnds,
        );
        if let Some(c) = self.compositor.as_ref() {
            let _ = c.take_cursor_dirty();
        }
        self.update_pointer(front);
    }
}
