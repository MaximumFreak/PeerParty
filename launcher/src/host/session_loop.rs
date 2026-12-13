use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HostMsg;

use super::*;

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

/// Focus and hotkey actions collected during a single `session_tick` pass.
#[derive(Default)]
struct SessionKeyActions {
    focus: Option<usize>,
    keyed: Option<usize>,
    toggle_studio: bool,
    cycle_hud: bool,
    layout_cycled: bool,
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
            crate::launch::shell_note("session: all copies exited; finishing host");
        }
        self.input
            .set_direct_routing(input_hub::DirectRouting::default());
        peerparty_launcher_input::pad::set_input_wake(None);
        #[cfg(windows)]
        input::set_local_fallback_monitor(None);
        input::capture(false);
        input::watch_hotkeys(&[]);
        self.prefs.finish();
        if had_compositor {
            self.compositor = None;
            crate::launch::shell_note("session: compositor closed");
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
            crate::launch::shell_note(&format!("session: host tick panicked ({what}); continuing"));
            self.cur().send(&HostMsg::Note {
                text: format!("overlay: the overlay's host failed a tick ({what}); it carries on"),
            });
        }
    }

    /// Per-pane compositor window handles (one per instance slot), so each pane carries
    /// its own monitor's compositor HWND even when unfocused or while a UI layer is open.
    pub(super) fn pane_compositor_hwnds(&self) -> Vec<u64> {
        let Some(c) = self.compositor.as_ref() else {
            return Vec::new();
        };
        (0..self.instances.len())
            .map(|i| c.hwnd_for_pane(i))
            .collect()
    }

    /// Fills `self.scratch.pane_hwnds` with per-pane compositor window handles without allocating.
    fn fill_pane_compositor_hwnds(&mut self) {
        self.scratch.pane_hwnds.clear();
        let Some(c) = self.compositor.as_ref() else {
            return;
        };
        for i in 0..self.instances.len() {
            self.scratch.pane_hwnds.push(c.hwnd_for_pane(i));
        }
    }

    /// Screen-space pane projection of `focus` (with live-OS-pointer flag and foreground
    /// status), for in-process hardware `GetCursorPos` and one-shot `SetCursorPos` warps.
    pub(super) fn focus_pane_projection(
        &self,
        focus: Option<usize>,
        front: bool,
    ) -> peerparty_protocol::input_shm::PaneProjection {
        let Some(c) = self.compositor.as_ref() else {
            return peerparty_protocol::input_shm::PaneProjection::default();
        };
        let overlay_open = self.pane_blocked_by_ui(*self.focus);
        let hwnd = focus.map_or_else(|| c.hwnd(), |f| c.hwnd_for_pane(f));
        let comp_front = front
            && !overlay_open
            && !*self.routing.kbm_off
            && hwnd != 0
            && desktop::in_front(std::process::id());
        match focus {
            // Live in-process OS cursor projection requires native Win32 cursor coordinates;
            // under Linux/Wine the compositor projects X11/Wayland coordinates into SHM and
            // forwards `WM_MOUSEMOVE` directly.
            Some(f) => c.pane_projection(f, cfg!(windows), comp_front),
            None => peerparty_protocol::input_shm::PaneProjection {
                compositor_hwnd: hwnd,
                ..Default::default()
            },
        }
    }

    /// Between ticks: forward queued mouse/key messages first (so a pane-switching click
    /// updates focus and `cursor_screen` is up to date), publish keyboards and mice to
    /// SHM, and apply any instant cursor shape/visibility/confinement update signalled
    /// via `WM_APP_CURSOR`.
    pub(super) fn kbm_tick(&mut self) {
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
    pub(super) fn pad_tick(&mut self) {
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
    pub(super) fn idle_compositor_deadline(&self, now: Instant) -> Option<Instant> {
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
    pub(super) fn tick_wait(&self, open: bool) -> u32 {
        self.tick_wait_at(open, Instant::now(), self.in_front())
    }

    pub(super) fn tick_wait_at(&self, open: bool, now: Instant, in_front: bool) -> u32 {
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
    pub(super) fn wait(&mut self, ms: u32) -> bool {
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

    /// The focused copy.
    pub(super) fn cur(&self) -> &InstanceConn {
        &self.instances[*self.focus]
    }

    /// Whether some copy's overlay is open.
    pub(super) fn any_open(&self) -> bool {
        self.overlay.any_open()
    }

    /// The copy in front: while a session's window is in front, the copy in its focused
    /// pane; otherwise the copy whose own window is in front.
    pub(super) fn front_copy(&self) -> Option<usize> {
        if let Some(c) = self.compositor.as_ref().filter(|c| c.hwnd() != 0)
            && desktop::in_front(std::process::id())
        {
            let i = c.focused();
            if self.instances.get(i).is_some_and(|i| !i.is_gone()) {
                return Some(i);
            }
        }
        self.instances.iter().position(|i| i.in_front())
    }

    /// Whether the game is on screen: the focused copy is the one in front (a session's
    /// other copies are on screen with it, in their panes).
    pub(super) fn in_front(&self) -> bool {
        self.front_copy() == Some(*self.focus)
    }

    /// Each copy's window: in front as it opened, or since (`Front`). A split-screen
    /// session's only; a copy alone follows the front as before.
    pub(super) fn note_fronts(&mut self) {
        if self.compositor.is_none() || self.instances.len() <= 1 {
            return;
        }
        let fg = desktop::foreground().pid;
        for k in 0..self.instances.len() {
            let inst = &mut self.instances[k];
            if inst.is_gone() {
                continue;
            }
            let was = inst.front;
            inst.front = was.next(inst.pid == fg);
            if inst.front == instance::Front::Opened
                && was == instance::Front::Never
                && k != *self.focus
            {
                let text = format!(
                    "session: player {}'s window came to the front as it opened: the keyboard and mouse stay with player {} (click a pane, or Ctrl+Alt+1-4, to move them)",
                    k + 1,
                    *self.focus + 1
                );
                inst.send(&HostMsg::Note { text: text.clone() });
                self.instances[*self.focus].send(&HostMsg::Note { text });
            }
        }
    }

    /// Copy `i`'s window is in front only because it just opened (`Front::Opened`).
    pub(super) fn opened_in_front(&self, i: usize) -> bool {
        self.instances
            .get(i)
            .is_some_and(|c| c.in_front() && c.front == instance::Front::Opened)
    }

    /// The PC's keyboard and mouse go to copy `i` (and its overlay) from now on.
    pub(super) fn set_focus(&mut self, i: usize) {
        self.set_focus_inner(i, true);
    }

    pub(super) fn set_focus_inner(&mut self, i: usize, activate: bool) {
        if i >= self.instances.len() || i == *self.focus {
            return;
        }
        let prev = *self.focus;
        self.focus.set(i);
        if let Some(exe) = crate::platform::process_exe(self.instances[i].pid) {
            self.firewall.watcher.set_exe(exe);
        }
        if let Some(c) = self.compositor.as_mut() {
            c.focus_pane(i);
            if activate {
                c.activate_pane(i, &self.instances);
            }
        }
        self.routing.pointer_to_focus = true;
        self.update_capture();
        if self.instances.len() > 1 {
            let text = format!(
                "session: keyboard and mouse focus moved from player {} to player {}",
                prev + 1,
                i + 1
            );
            self.instances[i].send(&HostMsg::Note { text });
        }
    }

    /// True if any running, non-WatchOnly instance is not blocked by an open UI layer
    /// and receives keyboard or mouse input (either pinned KBM or shared KBM on `focus`).
    pub(super) fn has_unblocked_kbm_instance(&self) -> bool {
        if *self.routing.kbm_off {
            return false;
        }
        self.routing.profiles.iter().enumerate().any(|(i, p)| {
            !self.instances.get(i).is_some_and(|inst| inst.is_gone())
                && p.mode != InstanceInputMode::WatchOnly
                && !self.pane_blocked_by_ui(i)
                && (p.has_pinned_kbm()
                    || (i == *self.focus
                        && (p.keyboard == KbmDeviceBinding::Shared
                            || p.mouse == KbmDeviceBinding::Shared)))
        })
    }

    /// True if any running, unblocked instance on a monitor *other* than the one hosting
    /// the active overlay / `ShellUi` has a pinned keyboard or pinned mouse.
    ///
    /// Win32 tradeoff: `WH_KEYBOARD_LL` and `WH_MOUSE_LL` are device-blind (`KBDLLHOOKSTRUCT`
    /// and `MSLLHOOKSTRUCT` carry no `hDevice`), so returning `1` from `WH_KEYBOARD_LL` drops
    /// key events before Windows ever dispatches `WM_INPUT` to `input_hub/raw.rs`. Leaving
    /// low-level capture off while another monitor has an active pinned KBM keeps that
    /// monitor's pinned keyboard and mouse live via Raw Input; the open UI on the blocked
    /// monitor stays controllable via both its monitor-scoped gamepad and local compositor
    /// `WM_*` fallback events (`set_local_fallback_monitor`), while the blocked monitor's own
    /// panes stay isolated via `pane_blocked_by_ui`.
    pub(super) fn other_monitor_has_unblocked_pinned_kbm(&self) -> bool {
        // Only Win32's global WH_KEYBOARD_LL/WH_MOUSE_LL hooks swallow WM_INPUT across
        // monitors; Unix X11 capture is already scoped per-monitor via `set_capture_monitor`.
        if !cfg!(windows) {
            return false;
        }
        let Some(c) = self.compositor.as_ref() else {
            return false;
        };
        if c.monitors().len() <= 1 {
            return false;
        }
        let max_mon = c.monitors().len().saturating_sub(1);
        let ui_mon = if self.shell.ui.is_visible() {
            Some(self.shell.monitor.unwrap_or(0).min(max_mon))
        } else if self.layout_studio.active {
            Some(self.layout_studio.active_monitor.min(max_mon))
        } else if self.overlay.is_open(*self.focus) {
            Some(c.pane_monitor(*self.focus))
        } else {
            None
        };
        let Some(ui_mon) = ui_mon else { return false };
        self.routing.profiles.iter().enumerate().any(|(i, p)| {
            !self.instances.get(i).is_some_and(|inst| inst.is_gone())
                && p.mode != InstanceInputMode::WatchOnly
                && !self.pane_blocked_by_ui(i)
                && c.pane_monitor(i) != ui_mon
                && p.has_pinned_kbm()
        })
    }

    /// The keyboard and mouse are taken from the games while the focused copy's overlay
    /// or Layout Studio is open (and neither Game Bar nor a foreground popup is over it);
    /// another copy's open overlay is worked with its player's controller alone.
    pub(super) fn update_capture(&self) {
        let overlay = self.overlay.panes[*self.focus].visible;
        let shell = self.shell_active() && !self.shell.unfocused;
        let avoid_swallow = self.other_monitor_has_unblocked_pinned_kbm();
        let max_mon = self
            .compositor
            .as_ref()
            .map_or(0, |c| c.monitors().len().saturating_sub(1));
        let target_mon = if self.shell.ui.is_visible() && !self.shell.unfocused {
            Some(self.shell.monitor.unwrap_or(0).min(max_mon))
        } else if self.layout_studio.active && !self.shell.unfocused {
            Some(self.layout_studio.active_monitor.min(max_mon))
        } else if overlay {
            self.compositor
                .as_ref()
                .map(|c| c.pane_monitor(*self.focus))
        } else {
            None
        };
        let ui_wants_capture = (overlay || shell) && !self.overlay.any_system_overlay();
        let want_capture = ui_wants_capture && !avoid_swallow;
        #[cfg(unix)]
        if want_capture {
            input::set_capture_monitor(target_mon);
        }
        #[cfg(windows)]
        input::set_local_fallback_monitor(if ui_wants_capture && avoid_swallow {
            target_mon
        } else {
            None
        });
        input::capture(want_capture);
        #[cfg(unix)]
        if want_capture && self.pane_blocked_by_ui(*self.focus) {
            crate::host::input_hub::linux_raw::release_x11_fallback();
        }
    }

    /// Releases or restores low-level input capture while the Unified Shell stays visible
    /// underneath a foreground popup (e.g. a startup dialog during launch).
    pub(super) fn set_shell_unfocused(&mut self, unfocused: bool) {
        if self.shell.unfocused == unfocused {
            return;
        }
        self.shell.unfocused = unfocused;
        if !unfocused {
            let _ = input::take();
            let shell_mon = self.shell.monitor.unwrap_or(0);
            let pad_btns = self.shell_pad(shell_mon).buttons;
            self.shell.ui.sync_pad_held(pad_btns);
            if let Some(mon_bounds) = self.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
                c.monitors()
                    .get(shell_mon)
                    .copied()
                    .unwrap_or_else(|| c.bounds())
            }) {
                self.shell.ui.sync_cursor_rel(
                    (mon_bounds.width, mon_bounds.height),
                    current_cursor_rel_to(mon_bounds),
                );
            }
        }
        self.update_capture();
    }

    /// Smart ready-gate launch staggering: spawns the next queued split-screen copy once
    /// the latest running copy is ready (first frame / viewport + short settle floor, or
    /// fallback timeout), or drops the queue immediately if the session is closing.
    pub(super) fn stagger_tick(&mut self) {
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
                #[cfg(unix)]
                let has_dmabuf = last.dmabuf.as_ref().is_some_and(|d| d.surface().is_some());
                #[cfg(not(unix))]
                let has_dmabuf = false;
                if last.is_gone()
                    || last.surface.is_some()
                    || has_dmabuf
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
                let input = launch.input;
                let mut conn =
                    InstanceConn::new(launch.spec, launch.process, launch.pid, launch.pipe);
                conn.input = launch.input_block;
                #[cfg(unix)]
                {
                    conn.dmabuf = launch.dmabuf;
                }
                conn.stop = launch.stop;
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
                }
                #[cfg(unix)]
                if draws
                    && let Some(dmabuf) = conn.dmabuf.clone()
                    && let Some(comp) = self.compositor.as_mut()
                {
                    comp.set_dmabuf(slot as usize, Some(dmabuf), conn.ring.clone());
                }
                let seat_idx = self.instances.len();
                #[cfg(unix)]
                let launch_pid = conn.launch_pid;
                self.instances.push(conn);
                #[cfg(unix)]
                {
                    let mon_name = self
                        .compositor
                        .as_ref()
                        .and_then(|c| c.pane_monitor_name(seat_idx))
                        .map(str::to_string);
                    self.audio
                        .get_mut()
                        .register_slot(seat_idx, launch_pid, mon_name);
                }
                let mut pane_ov = PaneOverlay::new(self.game_title.clone());
                if self.prefs.toasts {
                    self.stagger.pending_seat_toasts.retain(|(s, name)| {
                        if *s == seat_idx {
                            pane_ov.overlay.toast(
                                crate::t!("toast.pad_connected", name = name.as_str()),
                                crate::t!("toast.pad_connected_detail", n = seat_idx + 1),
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

    /// Where the overlay or a toast goes for copy `i`: copy `i`'s pane of a session's
    /// window, else copy `i`'s own window.
    pub(super) fn pane_rect(&mut self, i: usize) -> Option<Rect> {
        if let Some(c) = self.compositor.as_ref().filter(|c| c.hwnd() != 0) {
            let b = c.pane_bounds(i);
            let p = c
                .display_panes()
                .get(i)
                .copied()
                .filter(|p| p.width > 100 && p.height > 100)?;
            let (w, h) = (
                i32::try_from(p.width).unwrap_or(i32::MAX),
                i32::try_from(p.height).unwrap_or(i32::MAX),
            );
            let (left, top) = (b.x.saturating_add(p.x), b.y.saturating_add(p.y));
            return Some(Rect {
                left,
                top,
                right: left.saturating_add(w),
                bottom: top.saturating_add(h),
            });
        }
        self.instances.get_mut(i)?.game_rect()
    }

    /// The focused copy's pane or window.
    pub(super) fn game_rect(&mut self) -> Option<Rect> {
        self.pane_rect(*self.focus)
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
            #[cfg(unix)]
            if let Some(msg) = audio.take_fallback_toast()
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
        #[cfg(unix)]
        let steam_overlay = crate::host::x11::gamescope_steam_overlay_active();
        #[cfg(not(unix))]
        let steam_overlay = false;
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
                    crate::t!("toast.cant_draw"),
                    crate::t!("toast.cant_draw_detail"),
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
                    crate::launch::shell_note(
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

    /// Runs the closed-loop handheld fair-share FPS pacer at ~1 Hz on SteamOS split-screen
    /// sessions when no manual FPS cap or per-player override is set.
    fn tick_handheld_auto_pacer(&mut self) {
        if !crate::steamos::is_steamos() || self.compositor.is_none() {
            return;
        }
        if *self.perf.fps_cap != crate::launch::FpsCap::Display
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
            crate::launch::shell_note(&format!(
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
        crate::launch::shell_note(&format!(
            "perf: handheld auto-pace {} -> {} (reason={}, gpu={gpu_str}, copies=[{}])",
            fmt_cap(prev_cap),
            fmt_cap(change.cap),
            change.reason,
            copy_summary.join(", ")
        ));
        self.sync_all_fps_caps();
    }

    /// Every overlay draws its next frame whole (the panes moved or changed size).
    pub(super) fn redraw_all(&mut self) {
        self.overlay.redraw_all();
    }

    /// Clears stale per-monitor overlay ownership and dirties active overlays on any
    /// monitor whose output window was recreated during monitor reconciliation so the
    /// new GPU/swapchain receives a full font-atlas / pixel snapshot on the next frame.
    pub(super) fn reset_recreated_monitor_overlays(
        &mut self,
        recreated: &[usize],
        mon_count: usize,
    ) {
        if self.shell.monitor_overlay_owner.len() > mon_count {
            self.shell.monitor_overlay_owner.truncate(mon_count);
        }
        for &m in recreated {
            if let Some(slot) = self.shell.monitor_overlay_owner.get_mut(m) {
                *slot = None;
            }
            if self.shell.last_gpu_mon == Some(m) || self.shell.monitor == Some(m) {
                if self.shell.last_gpu_mon == Some(m) {
                    self.shell.last_gpu_mon = None;
                }
                self.shell.ui.mark_dirty();
            }
            if self.layout_studio.active && self.layout_studio.active_monitor == m {
                self.layout_studio.mark_dirty();
            }
            #[cfg(unix)]
            if self.studio_last_unix_mon == Some(m) {
                self.studio_last_unix_mon = None;
                if self.layout_studio.active {
                    self.layout_studio.mark_dirty();
                }
            }
            if let Some(c) = self.compositor.as_ref() {
                for (i, p) in self.overlay.panes.iter_mut().enumerate() {
                    if p.visible && c.pane_monitor(i) == m {
                        p.render.dirty = true;
                    }
                }
            }
        }
    }

    /// Remaps `SessionHost` monitor-indexed state (`shell_monitor`, `active_monitor`,
    /// `monitor_overlay_owner`, and GPU/Unix overlay caches) through the `old_m -> Option<new_m>`
    /// table produced by `CompositorWindow::reconcile_monitors_with_names()`.
    /// Returns `(shell_mon_gone, studio_mon_changed)`.
    pub(super) fn apply_monitor_remap(
        &mut self,
        remap: Option<&[Option<usize>]>,
        mon_count: usize,
    ) -> (bool, bool) {
        let max_mon = mon_count.saturating_sub(1);
        let map_mon = |m: usize| -> Option<usize> {
            match remap {
                Some(table) => table.get(m).copied().flatten().filter(|&nm| nm < mon_count),
                None => (m < mon_count).then_some(m),
            }
        };
        if let Some(table) = remap {
            let mut next_owners = vec![None; mon_count];
            for (old_m, owner) in self.shell.monitor_overlay_owner.iter().copied().enumerate() {
                if let Some(new_m) = table
                    .get(old_m)
                    .copied()
                    .flatten()
                    .filter(|&nm| nm < mon_count)
                {
                    next_owners[new_m] = owner;
                }
            }
            self.shell.monitor_overlay_owner = next_owners;
            self.shell.last_gpu_mon = self.shell.last_gpu_mon.and_then(&map_mon);
            #[cfg(unix)]
            {
                self.studio_last_unix_mon = self.studio_last_unix_mon.and_then(&map_mon);
            }
        }
        let shell_mon_gone = if let Some(old_m) = self.shell.monitor {
            if let Some(new_m) = map_mon(old_m) {
                self.shell.monitor = Some(new_m);
                false
            } else {
                self.shell.monitor = None;
                self.shell_active()
            }
        } else {
            false
        };
        let mut studio_changed = false;
        if !shell_mon_gone && self.shell.ui.is_visible() {
            let fallback_mon = self.shell.monitor.unwrap_or(0).min(max_mon);
            let next_active = map_mon(self.shell.ui.studio.active_monitor).unwrap_or(fallback_mon);
            self.shell.ui.studio.active_monitor = next_active;
            self.shell.ui.studio.sync_selected_to_monitor(mon_count);
            self.shell.ui.mark_dirty();
        }
        if self.layout_studio.active {
            let prev = self.layout_studio.active_monitor;
            let next = map_mon(prev).unwrap_or(0).min(max_mon);
            if next != prev {
                self.layout_studio.active_monitor = next;
                studio_changed = true;
            }
            self.layout_studio.sync_selected_to_monitor(mon_count);
        }
        (shell_mon_gone, studio_changed)
    }

    /// A split-screen session's window: a click on a pane focuses its copy, its keys
    /// switch the layout, zoom and focus, and the copies are told their panes when they
    /// changed.
    pub(super) fn session_tick(&mut self) {
        if self.compositor.is_none() {
            return;
        }
        let shell_on = self.shell_active();
        if !self.reconcile_compositor_monitors() {
            return;
        }
        if !self.advance_close_escalation() {
            return;
        }
        let actions = self.poll_session_focus_and_hotkeys(shell_on);
        if actions.layout_cycled {
            self.sync_audio_monitors();
        }
        self.apply_session_focus(actions.focus, actions.keyed);
        self.sync_stale_panes();
        if actions.cycle_hud {
            self.cycle_perf_hud_mode();
        }
        if actions.toggle_studio {
            self.toggle_layout_studio_hotkey();
        }
        self.maintain_compositor_and_notes();
        self.forward_queued_input();
    }

    /// Ticks the compositor's monitor/output reconciliation and refresh-rate tracking.
    /// Returns `false` if `ShellUi`'s host monitor disconnected and the shell was closed
    /// (signaling `session_tick` to return early).
    fn reconcile_compositor_monitors(&mut self) -> bool {
        let poll_monitors = !self.close.is_closing();
        let (reconciled, hz_changed) = {
            let Some(c) = self.compositor.as_mut() else {
                return false;
            };
            let rec = if c.tick_with_poll(poll_monitors) {
                self.panes_stale = true;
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
            self.bump_external_view();
            self.perf.monitor_refresh_at = None;
            if self.shell.ui.is_visible() {
                self.shell.ui.studio.set_slots(slots.clone());
            }
            if self.layout_studio.active {
                self.layout_studio.set_slots(slots);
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
            self.finish_shell_close("monitor disconnected");
            return false;
        }
        if studio_mon_changed {
            self.update_capture();
        }
        true
    }

    /// Advances graceful-close -> force-terminate -> detach escalation for the session.
    /// Returns `false` once remaining copies are detached so `session_tick` exits early.
    fn advance_close_escalation(&mut self) -> bool {
        let Some(c) = self.compositor.as_mut() else {
            return false;
        };
        let window_close = c.take_close_requested();
        let close_all = peerparty_launcher_rt::shell_state::take_close_asked();
        if window_close || close_all {
            let how = if window_close {
                "the session's window was closed"
            } else {
                "Close all in PeerParty's window"
            };
            match *self.close {
                ClosePhase::Idle => {
                    c.close_instances(&self.instances, how);
                    self.close.set(ClosePhase::Waiting {
                        since: Instant::now(),
                    });
                }
                ClosePhase::Waiting { .. } => {
                    // Asked again while they close: ended now.
                    self.close.set(ClosePhase::Escalated { at: Instant::now() });
                    c.terminate_instances(&self.instances, &format!("{how} again while closing"));
                }
                ClosePhase::Escalated { .. } => {}
            }
        } else if let ClosePhase::Waiting { since } = *self.close
            && since.elapsed() >= CLOSE_WAIT
        {
            self.close.set(ClosePhase::Escalated { at: Instant::now() });
            c.terminate_instances(
                &self.instances,
                &format!(
                    "still running {} s after being asked to close",
                    CLOSE_WAIT.as_secs()
                ),
            );
        } else if let ClosePhase::Escalated { at } = *self.close
            && at.elapsed() >= FORCE_CLOSE_WAIT
        {
            c.terminate_instances(
                &self.instances,
                &format!(
                    "still alive {} s after force close; detaching",
                    FORCE_CLOSE_WAIT.as_secs()
                ),
            );
            crate::launch::shell_note(&format!(
                "session: detaching remaining copy(ies) {}s after force close so session can exit",
                FORCE_CLOSE_WAIT.as_secs()
            ));
            for inst in &mut self.instances {
                if !inst.is_gone() {
                    inst.end();
                }
            }
            return false;
        }
        true
    }

    /// Consumes compositor pane clicks and polls `Ctrl+Alt+<key>` split-screen session
    /// hotkeys (layout cycle, zoom toggle, Layout Studio, player focus, and HUD cycle).
    fn poll_session_focus_and_hotkeys(&mut self, shell_on: bool) -> SessionKeyActions {
        let Some(c) = self.compositor.as_mut() else {
            return SessionKeyActions::default();
        };
        let click = c.take_click_with_monitor();
        let clicked_pane = if *self.routing.kbm_off || shell_on {
            None
        } else {
            click.and_then(|(m, x, y)| c.pane_at_on(m, x, y))
        };
        let has_kbm = self
            .routing
            .profiles
            .iter()
            .any(InstanceInputs::wants_shared_kbm_focus);
        let mut actions = SessionKeyActions {
            focus: clicked_pane.filter(|&i| {
                !(has_kbm
                    && self
                        .routing
                        .inputs
                        .get(i)
                        .is_some_and(SlotInput::is_controller))
            }),
            ..Default::default()
        };
        // A focus asked for by Ctrl+Alt+1–9: said in that pane (outside a zoom nothing on
        // screen changes, so the keys seemed to do nothing).
        let ours = c.hwnd() != 0 && desktop::in_front(std::process::id());
        let held = ours || self.instances.iter().any(|i| i.in_front());
        let chord = held && ctrl_alt(down);
        for (k, vk) in SESSION_KEYS.iter().enumerate() {
            let d = chord && down(*vk);
            if d && !self.overlay.nav.session_keys[k] {
                match k {
                    0 => {
                        c.cycle_layout();
                        let text = format!("session: the {} layout", c.layout().as_str());
                        self.instances[*self.focus].send(&HostMsg::Note { text });
                        if self.shell.ui.is_visible() {
                            self.shell.ui.studio.set_slots(c.slots().to_vec());
                        }
                        if self.layout_studio.active {
                            self.layout_studio.set_slots(c.slots().to_vec());
                        }
                        actions.layout_cycled = true;
                        self.panes_stale = true;
                    }
                    1 => {
                        c.set_zoomed(!c.zoomed());
                        let text = if c.zoomed() {
                            format!(
                                "session: player {}'s pane zoomed onto the whole window: its game is told the window's size",
                                c.focused() + 1
                            )
                        } else {
                            format!(
                                "session: back to the {} layout from the zoom",
                                c.layout().as_str()
                            )
                        };
                        crate::launch::note(self.instances[c.focused()].pid, &text);
                        self.panes_stale = true;
                    }
                    20 => {
                        actions.toggle_studio = true;
                    }
                    21 | 22 => {
                        actions.focus = Some(9);
                        actions.keyed = Some(9);
                    }
                    23 | 24 => {
                        let len = self.instances.len();
                        if len > 1 {
                            let step = if k == 24 { 1 } else { len - 1 };
                            for offset in 1..=len {
                                let cand = (*self.focus + offset * step) % len;
                                if !self.instances[cand].is_gone() {
                                    actions.focus = Some(cand);
                                    actions.keyed = Some(cand);
                                    break;
                                }
                            }
                        }
                    }
                    25 => {
                        actions.cycle_hud = true;
                    }
                    n => {
                        let i = (n - 2) % 9;
                        actions.focus = Some(i);
                        actions.keyed = Some(i);
                    }
                }
            }
            self.overlay.nav.session_keys[k] = d;
        }
        actions
    }

    /// Applies a focus change requested by a pane click or `Ctrl+Alt+<n>` hotkey.
    fn apply_session_focus(&mut self, focus: Option<usize>, keyed: Option<usize>) {
        if let Some(i) = keyed {
            let pid = self.instances.get(*self.focus).map_or(0, |inst| inst.pid);
            match self.instances.get(i) {
                Some(inst) if !inst.is_gone() => crate::launch::note(
                    inst.pid,
                    &format!(
                        "session: Ctrl+Alt+{}: player {}'s pane has the keyboard and mouse",
                        i + 1,
                        i + 1
                    ),
                ),
                _ => crate::launch::note(
                    pid,
                    &format!(
                        "session: Ctrl+Alt+{}: there's no player {} in this session",
                        i + 1,
                        i + 1
                    ),
                ),
            }
        }
        if let Some(i) = focus.filter(|&i| i < self.instances.len() && !self.instances[i].is_gone())
        {
            let was_kbm_off = *self.routing.kbm_off;
            if keyed == Some(i) {
                self.routing.kbm_off.set(false);
            }
            if i != *self.focus {
                // `set_focus` updates `c.focus_pane(i)` and activates the pane once; never
                // re-post WM_ACTIVATE on clicks inside the already-focused pane (an
                // activation message arriving while a mouse button is down in SHM causes
                // SDL2 to treat the click as a focus-only click and swallow its release).
                self.set_focus(i);
                self.panes_stale = true;
            } else if keyed == Some(i)
                && was_kbm_off
                && let Some(c) = self.compositor.as_ref()
            {
                c.activate_pane(i, &self.instances);
            }
            if keyed == Some(i) && self.prefs.toasts {
                self.overlay.panes[i].overlay.toast(
                    crate::t!("toast.kbm_here", n = i + 1),
                    crate::t!("toast.kbm_here_detail"),
                );
            }
        }
    }

    /// Refreshes instance windows and pushes updated pane layouts, capture events, FPS
    /// caps, and overlay geometry whenever `panes_stale` is set.
    fn sync_stale_panes(&mut self) {
        for inst in &mut self.instances {
            if inst.refresh_window() {
                self.panes_stale = true;
            }
        }
        if std::mem::take(&mut self.panes_stale) {
            if let Some(c) = self.compositor.as_mut() {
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
            self.redraw_all();
            self.close_hidden_overlays();
        }
    }

    /// Cycles the in-game Performance HUD mode on `Ctrl+Alt+P` and persists the pref.
    fn cycle_perf_hud_mode(&mut self) {
        let next = perf::PerfHudMode::from_pref(&self.prefs.perf_hud).next();
        self.prefs.edit_if(|p| {
            p.perf_hud = next.as_pref().into();
            true
        });
        self.save_prefs();
        #[cfg(windows)]
        {
            self.perf.hud_gen = None;
        }
        let text = format!(
            "session: Ctrl+Alt+P cycled performance HUD to {}",
            next.as_pref()
        );
        self.cur().send(&HostMsg::Note { text });
        if self.prefs.toasts {
            self.overlay.panes[*self.focus].overlay.toast(
                crate::t!("perf.hud_title"),
                crate::t!("perf.toast_hud_mode", mode = next.label()),
            );
        }
    }

    /// Toggles Layout Studio (or switches `ShellUi` to the Layout tab) on `Ctrl+Alt+L`.
    fn toggle_layout_studio_hotkey(&mut self) {
        if self.shell.ui.is_visible() {
            self.open_layout_studio();
        } else if self.layout_studio.active {
            self.close_layout_studio();
        } else {
            self.open_layout_studio();
        }
    }

    /// Runs compositor maintenance and drains per-pane diagnostic notes into copy logs.
    fn maintain_compositor_and_notes(&mut self) {
        self.scratch.pending.clear();
        self.scratch
            .pending
            .extend(self.stagger.pending_spawns.iter().copied());
        if let Some(c) = self.compositor.as_mut() {
            c.maintain(&self.instances, &self.scratch.pending);
            // What changed in the panes, into each copy's log (a pane whose copy hasn't
            // started yet: player 1's).
            for (i, line) in c.take_notes() {
                if let Some(inst) = self.instances.get(i).or(self.instances.first()) {
                    crate::launch::note(inst.pid, &line);
                }
            }
        }
    }

    /// The keyboard and mouse messages the session's window got, to the focused copy's
    /// window (a click on another pane focuses it). Between ticks too: a game that moves
    /// its cursor by its window's mouse messages got them only every tick (33 ms), in
    /// bursts, and its cursor lagged and stepped behind the mouse.
    pub(super) fn forward_queued_input(&mut self) {
        let overlay_open = self.pane_blocked_by_ui(*self.focus);
        let any_pinned_kb = self.routing.profiles.iter().enumerate().any(|(i, p)| {
            !self.instances.get(i).is_some_and(|inst| inst.is_gone())
                && p.mode != InstanceInputMode::WatchOnly
                && matches!(p.keyboard, KbmDeviceBinding::Pinned(_))
        });
        let focus_kb_shared = self.routing.profiles.get(*self.focus).is_none_or(|p| {
            p.mode != InstanceInputMode::WatchOnly && p.keyboard == KbmDeviceBinding::Shared
        });
        let focus_ms_shared = self.routing.profiles.get(*self.focus).is_none_or(|p| {
            p.mode != InstanceInputMode::WatchOnly && p.mouse == KbmDeviceBinding::Shared
        });
        let forward_kb =
            !overlay_open && !*self.routing.kbm_off && !any_pinned_kb && focus_kb_shared;
        let forward_mouse = !overlay_open
            && !*self.routing.kbm_off
            && !self.multi_mouse_active()
            && focus_ms_shared;
        self.scratch.can_click.clear();
        for i in 0..self.instances.len() {
            self.scratch.can_click.push(self.click_can_focus(i));
        }
        let clicked_focus = match self.compositor.as_mut() {
            Some(c) => c.forward_input(
                *self.focus,
                forward_kb,
                forward_mouse,
                &self.scratch.can_click,
                &self.instances,
            ),
            None => None,
        };
        if let Some(i) = clicked_focus.filter(|&i| {
            i != *self.focus && i < self.instances.len() && !self.instances[i].is_gone()
        }) {
            // `forward_input` already activated pane `i` before posting the button-down
            // message; don't post a second WM_ACTIVATE after the click.
            self.set_focus_inner(i, false);
        }
    }

    /// An open overlay on a pane the session's window doesn't show now (another pane is
    /// zoomed) closes: left open, it would hold its player's controller and keep showing
    /// over the zoomed pane.
    pub(super) fn close_hidden_overlays(&mut self) {
        let Some(c) = self.compositor.as_ref() else {
            return;
        };
        let shown = c.display_panes();
        for i in 0..self.overlay.panes.len() {
            let hidden = shown
                .get(i)
                .is_none_or(|p| p.width <= 100 || p.height <= 100);
            if hidden && self.overlay.panes[i].visible {
                self.instances[i].send(&HostMsg::Note {
                    text: format!(
                        "overlay: closed: player {}'s pane isn't shown (another pane is zoomed)",
                        i + 1
                    ),
                });
                self.hide(i);
            }
        }
    }

    /// The size of copy `i`'s overlay canvas over `r` (its pane on screen): the game's
    /// frames' when it's drawn inside them (the session's window shows them scaled into
    /// the pane, letterboxed), else the pane's.
    pub(super) fn canvas_size(&self, i: usize, r: &Rect) -> (usize, usize) {
        let pane = (
            usize::try_from(r.right - r.left).unwrap_or(0),
            usize::try_from(r.bottom - r.top).unwrap_or(0),
        );
        #[cfg(unix)]
        if self.uses_unix_compositor_overlay(i) {
            return pane;
        }
        if !self.use_ingame_for(i) {
            return pane;
        }
        match self.instances[i]
            .viewport
            .as_ref()
            .filter(|v| v.width > 100 && v.height > 100)
        {
            Some(v) => (v.width as usize, v.height as usize),
            None => pane,
        }
    }

    /// The controller kind whose button pictures copy `i`'s overlay shows: its own
    /// player's controller in a split-screen session, else the one last used.
    pub(super) fn pane_styles(&mut self) -> Vec<pad::Style> {
        let pads = self.input.pads();
        let last = pads.style;
        if self.compositor.is_none() || self.instances.len() <= 1 {
            return vec![last; self.overlay.panes.len()];
        }
        let seats = pads.seat_info();
        (0..self.overlay.panes.len())
            .map(|i| {
                self.routing
                    .seat_map
                    .get(i)
                    .and_then(|ports| {
                        ports
                            .iter()
                            .find_map(|&flat| seats.get(flat).and_then(|s| s.as_ref()))
                    })
                    .map_or(last, |s| s.style)
            })
            .collect()
    }

    /// The buttons down when copy `i`'s overlay closed: once they're up, the game gets
    /// its controllers back. While it's open, the ones down when it opened: once they're
    /// up, the game's HID controllers are held at a report with them up.
    pub(super) fn release_pads(&mut self, i: usize) {
        let Some(since) = self.overlay.panes[i].nav.pads_held else {
            return;
        };
        if pads_let_go(self.pane_pad(i), since, Instant::now()) {
            self.overlay.panes[i].nav.pads_held = None;
            self.instances[i].send(&HostMsg::PadsHeld { on: false });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_step_due_never_pushes_unexpired_deadline_forward_when_open() {
        let t0 = Instant::now();
        let due = t0 + Duration::from_millis(20);
        let early_wake = t0 + Duration::from_millis(5);
        // An early wake with open=true and a 33ms wait must keep the 20ms deadline
        // instead of pushing it out to t0+38ms and starving tick()/CLOSE_WAIT.
        assert_eq!(next_step_due(due, early_wake, true, 33), due);
        // A shorter animation wait (8ms -> t0+13ms) still tightens the deadline.
        assert_eq!(
            next_step_due(due, early_wake, true, 8),
            early_wake + Duration::from_millis(8)
        );
        // Once expired, the deadline advances from `now`.
        let expired = t0 + Duration::from_millis(25);
        assert_eq!(
            next_step_due(due, expired, true, 33),
            expired + Duration::from_millis(33)
        );
        // When closed, unexpired deadlines remain untouched even for shorter waits.
        assert_eq!(next_step_due(due, early_wake, false, 4), due);
    }

    #[test]
    fn classify_step_routes_event_driven_pad_and_kbm_wakeups() {
        // Closed, early wake on HID/evdev pad change, controller-only -> PadOnly.
        assert_eq!(
            classify_step(
                false, false, false, false, false, true, false, false, false, false
            ),
            StepFastPath::PadOnly
        );
        // Closed, early wake on HID/evdev pad change, KBM also active -> PadAndKbm.
        assert_eq!(
            classify_step(
                false, false, false, true, false, true, false, false, false, false
            ),
            StepFastPath::PadAndKbm
        );
        // Closed, mouse move only -> KbmOnly.
        assert_eq!(
            classify_step(
                false, false, false, true, false, false, false, false, false, false
            ),
            StepFastPath::KbmOnly
        );
        // Home/Guide transition -> FullTick so overlay/shell opens immediately.
        assert_eq!(
            classify_step(
                false, false, false, false, false, true, true, false, false, false
            ),
            StepFastPath::FullTick
        );
        // Incoming HookMsg over IPC -> FullTick immediately even before `due` elapses.
        assert_eq!(
            classify_step(
                false, false, false, false, false, false, false, true, false, false
            ),
            StepFastPath::FullTick
        );
        // Overlay open + pad changed -> FullTick so overlay/shell responds immediately.
        assert_eq!(
            classify_step(
                false, false, true, true, false, true, false, false, false, false
            ),
            StepFastPath::FullTick
        );
        // Overlay open + no pad change + unblocked KBM on another monitor -> KbmOnly.
        assert_eq!(
            classify_step(
                false, false, true, true, false, false, false, false, false, false
            ),
            StepFastPath::KbmOnly
        );
        // Due elapsed -> FullTick.
        assert_eq!(
            classify_step(
                false, false, false, false, false, true, false, false, true, false
            ),
            StepFastPath::FullTick
        );
    }

    #[test]
    fn active_hotkeys_collects_enabled_vks_on_stack() {
        let hotkeys = [(true, 0x09), (false, 0x72), (true, 0x70), (false, 0x71)];
        let (buf, len) = active_hotkeys(true, hotkeys);
        assert_eq!(&buf[..len], &[0x09, 0x70]);

        let (buf, len) = active_hotkeys(false, hotkeys);
        assert!(buf[..len].is_empty());
    }
}
