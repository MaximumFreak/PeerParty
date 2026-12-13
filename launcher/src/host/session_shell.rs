use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HostMsg;

use super::*;

impl SessionHost {
    /// Controller button glyph style for Layout Studio (honors the user's glyph setting).
    pub(super) fn studio_glyph_style(&mut self) -> pad::Style {
        match self.prefs.glyphs.as_str() {
            "xbox" => pad::Style::Xbox,
            "playstation" => pad::Style::PlayStation,
            "nintendo" => pad::Style::Nintendo,
            _ => self.input.pads().style,
        }
    }

    /// Snapshot of combined controller buttons, triggers, right stick and style for Layout Studio.
    pub(super) fn studio_pad(&mut self) -> StudioPad {
        let (lt, rt, rx, ry, connected) = self.input.pads().studio_analog();
        let style = self.studio_glyph_style();
        StudioPad {
            buttons: self.pads.all,
            lt,
            rt,
            rx,
            ry,
            style,
            connected,
        }
    }

    /// Flat controller seats belonging to running panes hosted on `target_mon`.
    pub(super) fn seats_on_monitor(&self, target_mon: usize) -> Vec<usize> {
        let mut seats = Vec::new();
        for i in 0..self.instances.len() {
            if self.instances[i].gone {
                continue;
            }
            let on_mon = self
                .compositor
                .as_ref()
                .is_none_or(|c| c.pane_monitor(i) == target_mon);
            if !on_mon {
                continue;
            }
            if let Some(ports) = self.routing.seat_map.get(i) {
                seats.extend_from_slice(ports);
            } else if let InputAssignment::Controller { index } =
                self.instances[i].spec.input_assignment
                && let Ok(k) = usize::try_from(index)
            {
                seats.push(k);
            }
        }
        seats
    }

    /// Monitor-scoped snapshot of controller buttons, triggers, right stick and style for
    /// `ShellUi` on `target_mon`, isolating gamepads on other monitors while preserving
    /// navigation if the invoking pane (or all panes) moved off `target_mon`.
    pub(super) fn shell_pad(&mut self, target_mon: usize) -> StudioPad {
        let mut seats = self.seats_on_monitor(target_mon);
        let mut buttons = 0u32;
        for i in 0..self.instances.len() {
            if self.instances[i].gone {
                continue;
            }
            let on_mon = self
                .compositor
                .as_ref()
                .is_none_or(|c| c.pane_monitor(i) == target_mon);
            if on_mon {
                buttons |= self.pane_pad(i);
            }
        }
        // Keep `shell_invoker` wired into `ShellUi` even if the player just moved their
        // own pane onto another monitor in Layout Studio.
        if self.shell.ui.is_visible()
            && self.shell.monitor == Some(target_mon)
            && let Some(inv) = self.shell.invoker
            && self.instances.get(inv).is_some_and(|c| !c.gone)
        {
            buttons |= self.pane_pad(inv);
            if let Some(ports) = self.routing.seat_map.get(inv) {
                for &seat in ports {
                    if !seats.contains(&seat) {
                        seats.push(seat);
                    }
                }
            } else if let InputAssignment::Controller { index } =
                self.instances[inv].spec.input_assignment
                && let Ok(k) = usize::try_from(index)
                && !seats.contains(&k)
            {
                seats.push(k);
            }
        }
        let seat_info = self.input.pads().seat_info();
        let has_seated = seats
            .iter()
            .any(|&flat| seat_info.get(flat).is_some_and(Option::is_some));
        let invoker_unseated = self.shell.invoker.is_none_or(|inv| {
            self.routing.seat_map.get(inv).is_none_or(|ports| {
                !ports
                    .iter()
                    .any(|&flat| seat_info.get(flat).is_some_and(Option::is_some))
            })
        });
        if !has_seated || invoker_unseated {
            buttons |= self.pads.spare;
        }
        // Last-resort anti-softlock: if `ShellUi` is open on an emptied monitor with no
        // seated invoker or spare controller left, allow any connected controller to drive it.
        let fallback_all = self.shell_uses_all_pads_fallback(target_mon);
        let (lt, rt, rx, ry, connected) = if fallback_all {
            buttons |= self.pads.all;
            self.input.pads().studio_analog()
        } else {
            let (lt_val, rt_val, rx, ry) = self.input.pads().studio_analog_for(&seats);
            let connected =
                has_seated || self.pads.spare != 0 || self.input.pads().has_any_physical_pad();
            (lt_val > 0.5, rt_val > 0.5, rx, ry, connected)
        };
        let style = self.studio_glyph_style();
        StudioPad {
            buttons,
            lt,
            rt,
            rx,
            ry,
            style,
            connected,
        }
    }

    pub(super) fn studio_sync(&self) -> StudioSync {
        if !self.perf.sync_frames {
            StudioSync::Off
        } else {
            match self.perf.fps_cap.sync_divisor() {
                2 => StudioSync::Half,
                3 => StudioSync::Third,
                _ => StudioSync::Full,
            }
        }
    }

    pub(super) fn shell_active(&self) -> bool {
        self.shell.ui.is_visible() || self.layout_studio.active
    }

    /// Computes Unix/SteamOS `ShellUi` DPI scale for `mon`.
    ///
    /// Honors an explicit `PEERPARTY_UI_SCALE` override first. In couch / Gamescope mode,
    /// matches `crate::ui::couch_target_ppp` 1:1 so the launcher window and in-game
    /// `ShellUi` share the exact same scale with zero jump (and never inflate from bogus
    /// XWayland EDID physical dimensions). In desktop mode, honors `per_output_dpi`
    /// directly or clamps global `Xft.dpi` by `mon.height / 640` so a docked 4K TV at 200%
    /// never overflows a 1280×800 handheld internal display.
    #[cfg_attr(windows, allow(dead_code))]
    pub(super) fn unix_shell_dpi_scale_ex(
        mon: MonitorBounds,
        per_output_dpi: bool,
        couch: bool,
        env_scale: Option<&str>,
    ) -> f32 {
        let couch_ppp =
            crate::ui::couch_target_ppp(couch, mon.width as f32, mon.height as f32, env_scale);
        if couch || env_scale.is_some_and(|s| s.trim().parse::<f32>().is_ok_and(f32::is_finite)) {
            return couch_ppp;
        }
        if per_output_dpi {
            return ((mon.dpi.max(72) as f32) / 96.0).clamp(0.75, 4.0);
        }
        let max_for_height = (mon.height as f32 / 640.0).clamp(1.0, 2.5);
        ((mon.dpi.max(96) as f32) / 96.0).min(max_for_height)
    }

    /// Global-DPI fallback wrapper retained for unit tests and legacy callers.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn unix_shell_dpi_scale(
        mon: MonitorBounds,
        couch: bool,
        env_scale: Option<&str>,
    ) -> f32 {
        Self::unix_shell_dpi_scale_ex(mon, false, couch, env_scale)
    }

    /// Computes monitor DPI scale for `mon_idx` matching `shell_win.rs` (`dpi / 96.0`) so
    /// launching, retargeting across monitors, and closing a session have zero UI scale jump.
    pub(super) fn shell_dpi_scale(&self, mon_idx: usize, mon: MonitorBounds) -> f32 {
        #[cfg(windows)]
        {
            let hwnd = self
                .compositor
                .as_ref()
                .map_or(0usize, |c| c.hwnd_for_monitor(mon_idx) as usize);
            let dpi = if hwnd != 0 {
                let d = unsafe {
                    windows_sys::Win32::UI::HiDpi::GetDpiForWindow(
                        hwnd as windows_sys::Win32::Foundation::HWND,
                    )
                };
                if d >= 96 { d } else { mon.dpi }
            } else {
                mon.dpi
            };
            (dpi.max(96) as f32) / 96.0
        }
        #[cfg(not(windows))]
        {
            let env_scale = std::env::var(peerparty_protocol::env::UI_SCALE).ok();
            let couch = crate::ui::want_couch_fullscreen();
            let live_scale = self
                .compositor
                .as_ref()
                .and_then(|c| c.monitor_live_scale(mon_idx));
            let per_output = live_scale.is_some()
                || self
                    .compositor
                    .as_ref()
                    .is_some_and(|c| c.monitor_has_per_output_dpi(mon_idx));
            let effective_mon = if let Some(s) = live_scale {
                MonitorBounds {
                    dpi: crate::backend::linux::display::scale_to_dpi(s),
                    ..mon
                }
            } else {
                mon
            };
            Self::unix_shell_dpi_scale_ex(effective_mon, per_output, couch, env_scale.as_deref())
        }
    }

    /// Immediately opens `ShellUi` on the `Session` tab at `stage_t = 1.0` when launching
    /// from the desktop Unified Shell, renders the first GPU frame before hiding the launcher
    /// window, and arms automatic zoom-in once live game panes appear.
    pub(super) fn open_shell_launching(&mut self) {
        let Some((mon0, slots)) = self.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
            let mons = c.monitors();
            (
                mons.first().copied().unwrap_or_else(|| c.bounds()),
                c.slots().to_vec(),
            )
        }) else {
            return;
        };
        if slots.is_empty() {
            return;
        }
        self.shell.monitor = Some(0);
        if let Some(c) = self.compositor.as_mut() {
            c.set_shell_host_monitor(Some(0));
        }
        self.shell.invoker = None;
        let cursor_rel = current_cursor_rel_to(mon0);
        let init_pad = self.shell_pad(0).buttons;
        let dpi_scale = self.shell_dpi_scale(0, mon0);
        let show_pointer = !is_couch_session();
        self.shell.ui.open_launching(
            slots,
            self.studio_sync(),
            self.prefs.effects,
            (mon0.width, mon0.height),
            dpi_scale,
            self.prefs.overlay_scale,
            cursor_rel,
            init_pad,
            show_pointer,
        );
        self.shell.unfocused = !desktop::in_front(std::process::id());
        let handoff_start = Instant::now();
        // 2-pass offscreen warm-up (mirroring `shell_win.rs` on close) so `right_to_left`
        // top-bar controls, `ScrollArea::vertical`, and `widgets::action_row` have settled
        // cached sizes on Frame 0 before the atomic underlay -> overlay swap.
        for _ in 0..2 {
            self.frame_shell_inner(false, ShellPresentMode::WarmupOnly);
        }
        let warmup_done = Instant::now();
        // Capture present sequence BEFORE pushing the settled ShellUi frame, atomically swap
        // underlay -> overlay+stage in a single Present(), flush DWM, and ONLY THEN call
        // `update_capture()` (which hides the OS cursor) so the cursor never blinks out.
        let before = self.compositor.as_ref().map_or(0, |c| c.present_seq(0));
        self.frame_shell_inner(!self.shell.unfocused, ShellPresentMode::AtomicHandoff);
        if let Some(c) = self.compositor.as_ref() {
            c.wait_for_present_since(0, before, Duration::from_millis(150));
            #[cfg(windows)]
            crate::ui::shell_win::finish_session_morph_transition(
                c.hwnd() as windows_sys::Win32::Foundation::HWND
            );
            #[cfg(unix)]
            crate::backend::linux::handoff::signal_curtain_dismiss();
        }
        #[cfg(windows)]
        crate::launch::shell_note(&format!(
            "open_shell_launching handoff presented: t+{}ms (warmup={}ms present={}ms)",
            crate::ui::shell_win::launch_elapsed_ms(),
            warmup_done.duration_since(handoff_start).as_millis(),
            warmup_done.elapsed().as_millis(),
        ));
        #[cfg(not(windows))]
        crate::launch::shell_note(&format!(
            "open_shell_launching presented (unix {}x{} dpi_scale={dpi_scale:.2} warmup={}ms present={}ms)",
            mon0.width,
            mon0.height,
            warmup_done.duration_since(handoff_start).as_millis(),
            warmup_done.elapsed().as_millis(),
        ));
        self.update_capture();
        self.shell.ui.sync_modifiers();
    }

    /// Opens the Unified Zoom-Out Top-Tab Shell on `target_mon` directly on `tab` (e.g.,
    /// `Players` on `Shift+Tab` / Guide chord, or `Layout` on `Ctrl+Alt+E`).
    /// When `allow_toggle` is `false` (Xbox / Guide button), pressing it while already open
    /// keeps the shell open instead of closing it.
    pub(super) fn open_shell_on(
        &mut self,
        target_mon: usize,
        invoker: Option<usize>,
        tab: shell_ui::ShellTab,
        why: &str,
        allow_toggle: bool,
        from_guide: bool,
    ) {
        if self.shell.ui.active {
            let mon_count = self
                .compositor
                .as_ref()
                .map_or(1, |c| c.monitors().len().max(1));
            let target_mon = target_mon.min(mon_count.saturating_sub(1));
            let retarget_layout = tab == shell_ui::ShellTab::Layout
                && target_mon != self.shell.ui.studio.active_monitor;
            if self.shell.ui.tab == tab {
                if retarget_layout {
                    self.shell.ui.studio.active_monitor = target_mon;
                    self.shell.ui.studio.sync_selected_to_monitor(mon_count);
                    let host_mon = self
                        .shell
                        .monitor
                        .unwrap_or(0)
                        .min(mon_count.saturating_sub(1));
                    if let Some(c) = self.compositor.as_mut() {
                        c.set_stage_monitor_on(
                            host_mon,
                            (target_mon != host_mon).then_some(target_mon),
                            &self.instances,
                        );
                    }
                    self.shell.ui.mark_dirty();
                    crate::launch::shell_note(&format!(
                        "shell: retargeted Layout tab to monitor {target_mon} via {why}"
                    ));
                } else if allow_toggle {
                    self.close_shell(why);
                } else {
                    crate::launch::shell_note(&format!(
                        "shell: {why} pressed while already open on {} tab (kept open; Guide never closes shell)",
                        tab.label()
                    ));
                }
            } else {
                crate::launch::shell_note(&format!(
                    "shell: switched tab {} -> {} via {why}",
                    self.shell.ui.tab.label(),
                    tab.label()
                ));
                self.shell.ui.tab = tab;
                if retarget_layout {
                    self.shell.ui.studio.active_monitor = target_mon;
                    self.shell.ui.studio.sync_selected_to_monitor(mon_count);
                    let host_mon = self
                        .shell
                        .monitor
                        .unwrap_or(0)
                        .min(mon_count.saturating_sub(1));
                    if let Some(c) = self.compositor.as_mut() {
                        c.set_stage_monitor_on(
                            host_mon,
                            (target_mon != host_mon).then_some(target_mon),
                            &self.instances,
                        );
                    }
                }
                self.shell.ui.mark_dirty();
            }
            return;
        }
        let Some((target_mon, mon_bounds, slots)) =
            self.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
                let mons = c.monitors();
                let clamped = target_mon.min(mons.len().saturating_sub(1));
                (
                    clamped,
                    mons.get(clamped).copied().unwrap_or_else(|| c.bounds()),
                    c.slots().to_vec(),
                )
            })
        else {
            return;
        };
        if slots.is_empty() {
            return;
        }
        self.shell.monitor = Some(target_mon);
        if let Some(c) = self.compositor.as_mut() {
            c.set_shell_host_monitor(Some(target_mon));
        }
        self.shell.invoker = invoker;
        let cursor_rel = current_cursor_rel_to(mon_bounds);
        let init_pad = self.shell_pad(target_mon).buttons;
        let animations = self.prefs.effects;
        let dpi_scale = self.shell_dpi_scale(target_mon, mon_bounds);
        let show_pointer = !from_guide && !is_couch_session() && !why.ends_with(" held");
        self.shell.ui.open(
            tab,
            slots,
            self.studio_sync(),
            animations,
            (mon_bounds.width, mon_bounds.height),
            dpi_scale,
            self.prefs.overlay_scale,
            cursor_rel,
            init_pad,
            show_pointer,
        );
        self.shell.ui.studio.active_monitor = target_mon;
        if let Some(inv) = invoker {
            self.shell.ui.studio.selected =
                inv.min(self.shell.ui.studio.slots.len().saturating_sub(1));
        }
        self.shell.opened_by_guide_at = from_guide.then(Instant::now);
        self.shell.unfocused = false;
        // Close any compact overlay on `target_mon` while leaving other monitors' overlays alone.
        for i in 0..self.panes.len() {
            let on_target = self
                .compositor
                .as_ref()
                .is_none_or(|c| c.pane_monitor(i) == target_mon);
            if self.panes[i].visible && on_target {
                self.hide(i);
            }
        }
        self.update_capture();
        self.shell.ui.sync_modifiers();
        let line = format!(
            "session: unified shell opened on {} tab via {why} (mon={target_mon} cursor_rel={cursor_rel:?} {}x{} guide={from_guide})",
            tab.label(),
            mon_bounds.width,
            mon_bounds.height
        );
        crate::launch::shell_note(&line);
        self.cur().send(&HostMsg::Note { text: line });
    }

    /// Begins zooming back into the live game from the Unified Shell.
    pub(super) fn close_shell(&mut self, why: &str) {
        if !self.shell.ui.is_visible() || self.close.is_closing() {
            return;
        }
        crate::launch::shell_note(&format!("session: unified shell begin_close ({why})"));
        let info = self.build_studio_info();
        let acts = self.shell.ui.begin_close(&info);
        self.apply_shell_actions(acts);
        if !self.shell.ui.is_visible() {
            self.finish_shell_close(why);
        }
    }

    pub(super) fn finish_shell_close(&mut self, why: &str) {
        let shell_mon_opt = self.shell.monitor;
        let shell_mon = shell_mon_opt.unwrap_or(0);
        let fallback_all = self.shell_uses_all_pads_fallback(shell_mon);
        let invoker = self.shell.invoker.take();
        self.shell.ui.close_now();
        let eviction = self.shell.ui.drain_eviction_delta();
        self.shell.opened_by_guide_at = None;
        self.shell.unfocused = false;
        self.shell.monitor = None;
        self.shell.last_gpu_mon = None;
        if let Some(delta) = eviction.clone() {
            self.shell.tex_cache.apply_delta(delta);
        }
        if let Some(c) = self.compositor.as_mut() {
            if let Some(sm) = shell_mon_opt {
                if let Some(delta) = eviction {
                    c.set_overlay_ui(sm, None, delta);
                }
                c.set_stage_transform(sm, None);
                c.set_stage_monitor_on(sm, None, &self.instances);
                c.clear_overlay_ui(sm);
                c.set_shell_cursor_on(sm, None);
            } else if let Some(mut delta) = eviction {
                delta.clear();
            }
            c.set_shell_host_monitor(None);
        } else if let Some(mut delta) = eviction {
            delta.clear();
        }
        if let Some(sm) = shell_mon_opt {
            self.set_monitor_overlay_owner(sm, None);
        }
        // Hold back controller buttons still pressed on `shell_mon` (or on `invoker` if
        // its pane moved to another monitor while `ShellUi` was open) without touching
        // unrelated panes on other monitors.
        let now = Instant::now();
        for i in 0..self.panes.len() {
            let on_mon = self
                .compositor
                .as_ref()
                .is_none_or(|c| c.pane_monitor(i) == shell_mon);
            if (on_mon || invoker == Some(i) || fallback_all) && !self.panes[i].visible {
                let pad = self.pane_pad(i);
                if pad & PAD_BUTTONS != 0 {
                    self.panes[i].nav.pads_held = Some(now);
                    self.instances[i].send(&HostMsg::PadsHeld { on: true });
                }
            }
        }
        self.nav.keys_down = [true; 4];
        let _ = input::take_hotkey();
        self.update_capture();
        for (ci, msg) in std::mem::take(&mut self.shell.pending_after_close) {
            if self.instances.get(ci).is_some_and(|c| !c.gone) {
                if matches!(msg, HostMsg::Paste | HostMsg::Accept { .. }) && ci != self.focus {
                    self.set_focus(ci);
                }
                if let Some(inst) = self.instances.get(ci).filter(|c| !c.gone) {
                    inst.send(&msg);
                }
            }
        }
        let line = format!("session: unified shell closed ({why}); resumed live play");
        crate::launch::shell_note(&line);
        self.cur().send(&HostMsg::Note { text: line });
        self.maybe_show_overlay_hint_toast();
    }

    /// Shows a one-shot launch-time corner toast teaching players the active button combo /
    /// hotkey to open the PeerParty overlay (once per session, one toast per active monitor).
    pub(super) fn maybe_show_overlay_hint_toast(&mut self) {
        if self.overlay_hint_shown
            || !self.prefs.toasts
            || self.shell_active()
            || self.panes.is_empty()
        {
            return;
        }
        let Some(hint) = self.overlay_toast_hint() else {
            return;
        };
        self.overlay_hint_shown = true;
        let title = crate::t!("toast.overlay_menu_title");
        let detail = crate::t!("toast.overlay_menu_detail", keys = hint);
        if let Some(c) = self.compositor.as_ref() {
            let mut seen_mons: Vec<usize> = Vec::new();
            for i in 0..self.panes.len() {
                if self.instances.get(i).is_some_and(|inst| inst.gone) {
                    continue;
                }
                let m = c.pane_monitor(i);
                if !seen_mons.contains(&m) {
                    seen_mons.push(m);
                    self.panes[i].overlay.toast(title, detail.clone());
                }
            }
        } else if let Some(pane) = self.panes.first_mut() {
            pane.overlay.toast(title, detail);
        }
    }

    /// Opens the live Layout Studio inside the Unified Zoom-Out Shell (`Layout` tab).
    pub(super) fn open_layout_studio(&mut self) {
        if self.shell.ui.active || self.compositor.as_ref().is_some_and(|c| c.hwnd() != 0) {
            let target_mon = self
                .compositor
                .as_ref()
                .map_or(0, |c| c.pane_monitor(self.focus));
            self.open_shell_on(
                target_mon,
                Some(self.focus),
                shell_ui::ShellTab::Layout,
                "Ctrl+Alt+E",
                true,
                false,
            );
            return;
        }
        if self.layout_studio.active {
            return;
        }
        let Some(bounds) = self
            .compositor
            .as_ref()
            .filter(|c| c.hwnd() != 0)
            .map(|c| c.pane_bounds(self.focus))
        else {
            return;
        };
        let slots = self
            .compositor
            .as_ref()
            .map(|c| c.slots().to_vec())
            .unwrap_or_default();
        if slots.is_empty() {
            return;
        }
        let (w, h) = (
            i32::try_from(bounds.width).unwrap_or(i32::MAX),
            i32::try_from(bounds.height).unwrap_or(i32::MAX),
        );
        let rect = Rect {
            left: bounds.x,
            top: bounds.y,
            right: bounds.x.saturating_add(w),
            bottom: bounds.y.saturating_add(h),
        };
        let pad = self.studio_pad();
        self.layout_studio.open(
            slots,
            self.focus,
            self.studio_sync(),
            rect,
            self.prefs.overlay_scale,
            pad,
        );
        #[cfg(unix)]
        {
            self.studio_last_unix_mon = None;
        }
        for i in 0..self.panes.len() {
            if self.panes[i].visible {
                self.hide(i);
            }
        }
        self.update_capture();
        self.cur().send(&HostMsg::Note { text: "session: Layout Studio opened (drag dividers/corners to resize, drag panes to move or swap, Esc/B to finish)".into() });
    }

    /// Closes Layout Studio / Unified Shell and restores normal session input.
    pub(super) fn close_layout_studio(&mut self) {
        if self.shell.ui.is_visible() {
            self.finish_shell_close("layout studio closed");
        }
        if !self.layout_studio.active {
            return;
        }
        self.layout_studio.close();
        if let Some(c) = self.compositor.as_ref() {
            let active_mon = self
                .layout_studio
                .active_monitor
                .min(c.monitors().len().saturating_sub(1));
            c.clear_overlay_ui(active_mon);
            #[cfg(unix)]
            if let Some(prev_mon) = self.studio_last_unix_mon.take()
                && prev_mon != active_mon
            {
                c.clear_overlay_ui(prev_mon);
            }
        } else {
            #[cfg(unix)]
            {
                self.studio_last_unix_mon = None;
            }
        }
        self.nav.keys_down = [true; 4];
        self.update_capture();
        self.cur().send(&HostMsg::Note {
            text: "session: Layout Studio closed".into(),
        });
    }

    /// Saves the chosen split-screen layout for this game in `ui.json` (using a clean
    /// preset name when it matches a built-in preset, else `"custom"` + `slots:...`).
    pub(super) fn save_custom_layout(&self, slots: &[PaneSlot]) {
        let count = slots.len();
        let monitors = self.compositor.as_ref().map_or(1, |c| c.monitors().len());
        let named = [
            (
                "monitors",
                LayoutPreset::MultiMonitor,
                monitors >= 2 && count >= 2,
            ),
            ("horizontal", LayoutPreset::Horizontal, true),
            ("vertical", LayoutPreset::Vertical, true),
            ("grid", LayoutPreset::Grid2x2, count >= 3),
            ("top2", LayoutPreset::TopTwo, count == 3),
            ("bottom2", LayoutPreset::BottomTwo, count == 3),
        ]
        .into_iter()
        .find(|(_, p, ok)| *ok && p.to_slots_for(count, monitors) == slots)
        .map(|(name, _, _)| name.to_string());
        let encoded = LayoutPreset::format_slots(slots);
        let key = self.key.clone();
        let what = named.clone().unwrap_or_else(|| "custom".into());
        crate::ui::store::Settings::update(|s| {
            let o = s.games.entry(key).or_default();
            match named {
                Some(preset) => o.split_layout = preset,
                None => {
                    o.split_custom_layout = encoded;
                    o.split_layout = "custom".into();
                }
            }
        });
        self.cur().send(&HostMsg::Note {
            text: format!("session: saved {what} split-screen layout for this game"),
        });
    }

    /// Runs one tick of Layout Studio while it is open.
    pub(super) fn frame_studio(&mut self) {
        let Some((bounds, monitor_count, zoomed)) =
            self.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
                let mons = c.monitors();
                let active = self
                    .layout_studio
                    .active_monitor
                    .min(mons.len().saturating_sub(1));
                (
                    mons.get(active).copied().unwrap_or_else(|| c.bounds()),
                    mons.len().max(1),
                    c.zoomed().then_some(c.focused()),
                )
            })
        else {
            self.close_layout_studio();
            return;
        };
        let (w, h) = (
            i32::try_from(bounds.width).unwrap_or(i32::MAX),
            i32::try_from(bounds.height).unwrap_or(i32::MAX),
        );
        let rect = Rect {
            left: bounds.x,
            top: bounds.y,
            right: bounds.x.saturating_add(w),
            bottom: bounds.y.saturating_add(h),
        };
        let total = self.layout_studio.slots.len().max(self.instances.len());
        let info = self.build_studio_info_for(bounds, monitor_count, zoomed, total);
        let pad = self.studio_pad();
        let active_mon = self
            .layout_studio
            .active_monitor
            .min(monitor_count.saturating_sub(1));
        #[cfg(unix)]
        if let Some(prev_mon) = self.studio_last_unix_mon
            && prev_mon != active_mon
        {
            if let Some(c) = self.compositor.as_ref() {
                c.clear_overlay_ui(prev_mon);
            }
            self.studio_last_unix_mon = None;
            self.layout_studio.mark_dirty();
        }
        let use_gpu = self
            .compositor
            .as_ref()
            .is_some_and(|c| c.supports_gpu_overlay(active_mon));
        let actions = if use_gpu {
            let (actions, frame) = self.layout_studio.tick_gpu(
                rect,
                self.prefs.overlay_scale,
                self.started.elapsed().as_secs_f64(),
                pad,
                &info,
            );
            if let Some((layer, delta)) = frame
                && let Some(c) = self.compositor.as_ref()
            {
                c.set_overlay_ui(active_mon, Some(layer), delta);
                #[cfg(unix)]
                {
                    self.studio_last_unix_mon = Some(active_mon);
                }
            }
            actions
        } else {
            let acts = self.layout_studio.tick(
                rect,
                self.prefs.overlay_scale,
                self.started.elapsed().as_secs_f64(),
                pad,
                &info,
            );
            #[cfg(unix)]
            {
                let target_mon = self
                    .layout_studio
                    .active_monitor
                    .min(monitor_count.saturating_sub(1));
                if let Some(prev_mon) = self.studio_last_unix_mon
                    && prev_mon != target_mon
                {
                    if let Some(c) = self.compositor.as_ref() {
                        c.set_overlay_pixels(prev_mon, None);
                    }
                    self.studio_last_unix_mon = None;
                    self.layout_studio.mark_dirty();
                }
                if target_mon != active_mon {
                    // Monitor changed mid-tick (e.g., pressing `M`); redraw next tick against
                    // the new monitor's bounds and avoid uploading old-monitor pixels to it.
                    self.layout_studio.mark_dirty();
                } else if let Some(ov) = self.layout_studio.take_overlay_pixels()
                    && let Some(c) = self.compositor.as_ref()
                {
                    c.set_overlay_pixels(target_mon, Some(ov));
                    self.studio_last_unix_mon = Some(target_mon);
                }
            }
            acts
        };
        for action in actions {
            self.apply_studio_action(action);
        }
    }

    fn build_studio_players(&self, total: usize) -> Vec<PlayerInfo> {
        (0..total)
            .map(|i| {
                let input_summary = self.routing.profiles.get(i).map_or_else(String::new, |p| {
                    if p.mode == InstanceInputMode::WatchOnly {
                        "Watch".into()
                    } else if p.is_auto() {
                        "Auto".into()
                    } else {
                        let mut parts = Vec::new();
                        if matches!(p.keyboard, KbmDeviceBinding::Pinned(_)) {
                            parts.push("KB".into());
                        }
                        if matches!(p.mouse, KbmDeviceBinding::Pinned(_)) {
                            parts.push("Mouse".into());
                        }
                        if parts.is_empty()
                            && p.keyboard == KbmDeviceBinding::Shared
                            && p.mouse == KbmDeviceBinding::Shared
                            && p.pads.is_empty()
                        {
                            parts.push("KB/M".into());
                        }
                        if !p.pads.is_empty() {
                            parts.push(if p.pads.len() == 1 {
                                "1 Pad".into()
                            } else {
                                format!("{} Pads", p.pads.len())
                            });
                        }
                        parts.join(" + ")
                    }
                });
                match self.instances.get(i) {
                    Some(inst) => {
                        let name = if !inst.state.me.is_empty() {
                            inst.state.me.clone()
                        } else {
                            inst.spec.identity_override.clone().unwrap_or_default()
                        };
                        PlayerInfo {
                            name,
                            muted: self.audio.is_slot_muted(i, inst.pid),
                            starting: false,
                            gone: inst.gone,
                            input_summary,
                        }
                    }
                    None => PlayerInfo {
                        name: String::new(),
                        muted: false,
                        starting: true,
                        gone: false,
                        input_summary,
                    },
                }
            })
            .collect()
    }

    fn build_studio_info_for(
        &self,
        bounds: MonitorBounds,
        monitor_count: usize,
        zoomed: Option<usize>,
        total: usize,
    ) -> StudioInfo {
        StudioInfo {
            players: self.build_studio_players(total),
            screen: (bounds.width, bounds.height),
            monitor_count,
            keyboard: (!self.routing.kbm_off).then_some(self.focus),
            zoomed,
            sync: self.studio_sync(),
            pictures: (0..total)
                .map(|i| {
                    self.instances
                        .get(i)
                        .and_then(|inst| inst.viewport.as_ref())
                        .map(|v| (v.width, v.height))
                        .filter(|&(w, h)| w > 0 && h > 0)
                })
                .collect(),
        }
    }

    /// Builds the `StudioInfo` snapshot shared by `LayoutStudio` and the Unified Zoom-Out Shell.
    pub(super) fn build_studio_info(&self) -> StudioInfo {
        let (bounds, monitor_count, zoomed) =
            self.compositor
                .as_ref()
                .map_or((MonitorBounds::primary(), 1, None), |c| {
                    let mons = c.monitors();
                    let active = self
                        .shell
                        .ui
                        .studio
                        .active_monitor
                        .min(mons.len().saturating_sub(1));
                    (
                        mons.get(active).copied().unwrap_or_else(|| c.bounds()),
                        mons.len().max(1),
                        c.zoomed().then_some(c.focused()),
                    )
                });
        let total = self
            .shell
            .ui
            .studio
            .slots
            .len()
            .max(self.layout_studio.slots.len())
            .max(self.instances.len());
        self.build_studio_info_for(bounds, monitor_count, zoomed, total)
    }

    /// Runs one tick of the Unified Zoom-Out Top-Tab Shell (`Session` · `Layout` · `Inputs` ·
    /// `Performance` · `Play Together` · `Settings`) on Monitor 0's Layer 2 GPU swap chain.
    pub(super) fn frame_shell(&mut self, accept_input: bool) {
        self.frame_shell_inner(accept_input, ShellPresentMode::Normal);
    }

    /// Cached refresh rate (Hz) for compositor monitor `mon`, refreshing OS display metadata
    /// at most once every 5 seconds so `frame_shell_inner` never polls XRandR/GDI every frame.
    pub(super) fn cached_monitor_refresh_hz(&mut self, mon: usize) -> u32 {
        let stale = self
            .perf
            .monitor_refresh_at
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
        if stale {
            let infos = MonitorBounds::all_info();
            let comp_mons: Vec<MonitorBounds> = self
                .compositor
                .as_ref()
                .map(|c| c.monitors().to_vec())
                .unwrap_or_default();
            self.perf.monitor_refresh_hz = if comp_mons.is_empty() {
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
            self.perf.monitor_refresh_at = Some(Instant::now());
        }
        self.perf
            .monitor_refresh_hz
            .get(mon)
            .copied()
            .unwrap_or(60)
            .max(30)
    }

    /// Zero-allocation fingerprint of cheap host state that can change externally without
    /// going through an explicit `bump_shell_view()` call (pane GPU live/fallback transitions,
    /// controller button highlights, active monitor/tab/zoom, and Inputs-tab live input).
    fn shell_fast_sig(
        &mut self,
        shell_mon: usize,
        mon_count: usize,
        active_mon_bounds: MonitorBounds,
    ) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(0x100000001b3);
        };
        mix(self.instances.len() as u64);
        mix(self.stagger.total_count as u64);
        mix(self.focus as u64);
        mix(u64::from(self.routing.kbm_off));
        mix(self.input.pad_topology_sig());
        mix(u64::from(self.close.is_closing()));
        mix(shell_mon as u64);
        mix(mon_count as u64);
        mix(active_mon_bounds.x as u64);
        mix(active_mon_bounds.y as u64);
        mix(u64::from(active_mon_bounds.width));
        mix(u64::from(active_mon_bounds.height));
        mix(match self.shell.ui.tab {
            shell_ui::ShellTab::Library => 1,
            shell_ui::ShellTab::Players => 2,
            shell_ui::ShellTab::Settings => 3,
            shell_ui::ShellTab::Layout => 4,
            shell_ui::ShellTab::Inputs => 5,
            shell_ui::ShellTab::Performance => 6,
        });
        let input_stage_open = self.shell.ui.input_stage_open();
        mix(u64::from(input_stage_open));
        mix(self.shell.ui.studio.active_monitor as u64);
        if let Some(c) = self.compositor.as_ref() {
            mix(u64::from(c.zoomed()));
            mix(c.focused() as u64);
            mix(u64::from(c.upscale()));
            mix(u64::from(c.render_scale()));
        }
        for (i, inst) in self.instances.iter().enumerate() {
            let mut bits = u64::from(inst.gone);
            if let Some(c) = self.compositor.as_ref() {
                bits |= u64::from(c.is_gpu_live(i)) << 1;
                bits |= u64::from(c.is_dwm_fallback(i)) << 2;
                bits |= u64::from(c.pane_render_scale(i)) << 8;
            }
            let pad_pressed = (self.pane_pad(i) & PAD_BUTTONS) != 0;
            bits |= u64::from(pad_pressed) << 3;
            mix(bits);
        }
        if self.shell.ui.tab == shell_ui::ShellTab::Inputs
            || (self.shell.ui.tab == shell_ui::ShellTab::Library && input_stage_open)
        {
            mix(peerparty_launcher_input::pad::input_seq());
            mix(self.input.kbm_others());
        }
        h
    }

    /// Constructs the full `ShellSessionView` snapshot (called only when `prepare_tick`
    /// determines that UI/input state, `view_gen`, or `perf_gen` changed).
    fn build_shell_session_view(&mut self, mon_count: usize) -> shell_ui::ShellSessionView {
        let mut players = Vec::with_capacity(self.instances.len());
        for (i, inst) in self.instances.iter().enumerate() {
            let name = if !inst.state.me.is_empty() {
                inst.state.me.clone()
            } else {
                inst.spec
                    .identity_override
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| crate::t!("overlay.player_n", n = i + 1))
            };
            let pad_pressed = (self.pane_pad(i) & PAD_BUTTONS) != 0;
            let visual_state = if inst.gone {
                shell_ui::PaneVisualState::Closed
            } else if self.compositor.as_ref().is_some_and(|c| c.is_gpu_live(i)) {
                shell_ui::PaneVisualState::GpuLive
            } else if self
                .compositor
                .as_ref()
                .is_some_and(|c| c.is_dwm_fallback(i))
            {
                shell_ui::PaneVisualState::FallbackLive
            } else {
                shell_ui::PaneVisualState::Starting
            };
            players.push(shell_ui::ShellPlayerRow {
                index: i,
                name,
                gone: inst.gone,
                visual_state,
                muted: self.audio.is_slot_muted(i, inst.pid),
                zoomed: self
                    .compositor
                    .as_ref()
                    .is_some_and(|c| c.zoomed() && c.focused() == i),
                pad_pressed,
            });
        }
        // Keep staggered copies visible as "Starting…" rows in the Local Players card
        // until `stagger_tick()` spawns them.
        for i in self.instances.len()..self.stagger.total_count {
            players.push(shell_ui::ShellPlayerRow {
                index: i,
                name: crate::t!("overlay.player_n", n = i + 1),
                gone: false,
                visual_state: shell_ui::PaneVisualState::Waiting,
                muted: false,
                zoomed: false,
                pad_pressed: false,
            });
        }
        let mut invites = Vec::new();
        for (ci, inst) in self.instances.iter().enumerate() {
            for inv in &inst.state.pending {
                invites.push(shell_ui::ShellInviteRow {
                    copy_idx: ci,
                    seq: inv.id,
                    from: inv.from.clone(),
                    name: inv.name.clone(),
                    kind: inv.kind.clone(),
                    code: inv.code.clone(),
                });
            }
        }
        let game = self.cur().state.clone();
        let copies: Vec<ui::GameState> = self.instances.iter().map(|i| i.state.clone()).collect();
        let focus_copy = self.focus.min(copies.len().saturating_sub(1));
        let firewall = self
            .panes
            .get(self.focus)
            .and_then(|p| p.overlay.firewall.clone());
        let fps_cap_u16 = match self.perf.fps_cap {
            crate::launch::FpsCap::Fixed(n) => n,
            _ => 0,
        };
        let (inputs_ready, profiles, kbm_devices, pad_devices, seated_pads) = if self.shell.ui.tab
            == shell_ui::ShellTab::Inputs
        {
            input_hub::ensure_kbm_monitor();
            if self
                .routing
                .kbm_devices_at
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(80))
            {
                self.routing.kbm_devices_cache = input_hub::list_kbm_devices();
                self.routing.kbm_devices_at = Some(Instant::now());
            }
            let seats = self.input.pads().seat_info();
            let pad_devices = self.input.pads().device_list_for_ui(true);
            let total_slots = self.stagger.total_count.max(self.instances.len());
            let seated = (0..total_slots)
                .map(|i| {
                    self.routing
                        .seat_map
                        .get(i)
                        .map(|ports| {
                            ports
                                .iter()
                                .map(|&f| {
                                    if let Some(tok) = self.input.pads().seat_pin_token(f)
                                        && let Some(dev) = pad_devices.iter().find(|d| d.id == tok)
                                    {
                                        return dev.label.clone();
                                    }
                                    seats
                                        .get(f)
                                        .and_then(|s| s.as_ref())
                                        .map_or_else(String::new, |s| s.name.clone())
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .collect();
            (
                true,
                self.routing.profiles.clone(),
                self.routing.kbm_devices_cache.clone(),
                pad_devices,
                seated,
            )
        } else if self.shell.ui.tab == shell_ui::ShellTab::Library
            && self.shell.ui.input_stage_open()
        {
            input_hub::ensure_kbm_monitor();
            if self
                .routing
                .kbm_devices_at
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(80))
            {
                self.routing.kbm_devices_cache = input_hub::list_kbm_devices();
                self.routing.kbm_devices_at = Some(Instant::now());
            }
            let pad_devices = self.input.pads().device_list();
            (
                false,
                Vec::new(),
                self.routing.kbm_devices_cache.clone(),
                pad_devices,
                Vec::new(),
            )
        } else {
            (false, Vec::new(), Vec::new(), Vec::new(), Vec::new())
        };
        let gone_count = self.instances.iter().filter(|i| i.gone).count();
        let total_players = self.stagger.total_count.max(self.instances.len()).max(1);
        let pane_render_scales: Vec<u8> = (0..total_players)
            .map(|i| {
                self.compositor
                    .as_ref()
                    .map_or(100, |c| c.pane_render_scale(i))
            })
            .collect();
        let pane_scale_overrides: Vec<Option<u8>> = (0..total_players)
            .map(|i| {
                self.compositor
                    .as_ref()
                    .and_then(|c| c.pane_render_scale_override(i))
            })
            .collect();
        let pane_fps_caps: Vec<Option<u16>> = (0..total_players)
            .map(|i| self.perf.pane_fps_caps.get(i).copied().flatten())
            .collect();
        #[cfg(unix)]
        let (audio_per_display, audio_sinks, player_audio_labels) = (
            self.audio.per_display_enabled(),
            self.audio.available_sinks(),
            (0..total_players)
                .map(|i| self.audio.slot_output_label(i))
                .collect::<Vec<_>>(),
        );
        #[cfg(not(unix))]
        let (audio_per_display, audio_sinks, player_audio_labels) = (false, Vec::new(), Vec::new());
        shell_ui::ShellSessionView {
            game_name: self.game_title.clone(),
            player_count: total_players.saturating_sub(gone_count).max(1),
            total_players,
            players,
            invites,
            game,
            copies,
            focus_copy,
            firewall,
            room_code: (!self.prefs.room.is_empty()).then(|| self.prefs.room.clone()),
            kbm_off: self.routing.kbm_off,
            kbm_player: (!self.routing.kbm_off).then_some(self.focus),
            sync: self.studio_sync(),
            fps_cap: fps_cap_u16,
            upscale: self
                .compositor
                .as_ref()
                .is_none_or(CompositorWindow::upscale),
            render_scale: self
                .compositor
                .as_ref()
                .map_or(100, CompositorWindow::render_scale),
            pane_render_scales,
            pane_scale_overrides,
            pane_fps_caps,
            vram_budget_at_launch: self.perf.vram_budget_at_launch,
            vram_budget_saved: self.perf.vram_budget_saved,
            cpu_balance_at_launch: self.perf.cpu_balance_at_launch,
            cpu_balance_live: self.perf.cpu_balance_live,
            priority_boost: self.perf.priority_boost,
            perf_hud: perf::PerfHudMode::from_pref(&self.prefs.perf_hud),
            perf_hud_graph: self.prefs.perf_hud_graph,
            monitor_count: mon_count,
            closing: self.close.is_closing(),
            inputs_ready,
            profiles,
            kbm_devices,
            pad_devices,
            seated_pads,
            overlay_hint: self.overlay_toast_hint().unwrap_or_default(),
            audio_per_display,
            audio_sinks,
            player_audio_labels,
        }
    }

    pub(super) fn frame_shell_inner(&mut self, accept_input: bool, mode: ShellPresentMode) {
        let shell_mon = self.shell.monitor.unwrap_or(0);
        let Some((shell_mon, mon_bounds, mon_count, active_mon_bounds)) =
            self.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
                let mons = c.monitors();
                let clamped = shell_mon.min(mons.len().saturating_sub(1));
                let active = self
                    .shell
                    .ui
                    .studio
                    .active_monitor
                    .min(mons.len().saturating_sub(1));
                (
                    clamped,
                    mons[clamped],
                    mons.len().max(1),
                    mons.get(active).copied().unwrap_or(mons[clamped]),
                )
            })
        else {
            self.finish_shell_close("compositor unavailable");
            return;
        };
        // Request a background telemetry refresh at most every ~500ms while shell is open
        // so the Performance badge and top-bar FPS readout stay live with zero main-thread blocking.
        if self.perf.monitor.needs_sample(
            self.instances.len(),
            perf::SampleMode::Full,
            Instant::now(),
        ) {
            let target_hz = self.cached_monitor_refresh_hz(shell_mon);
            let diag = self.diag_context();
            let _ = perf::sample_instances(
                &mut self.perf.monitor,
                &self.instances,
                self.compositor.as_ref(),
                target_hz,
                &self.perf.monitor_refresh_hz,
                diag,
                perf::SampleMode::Full,
            );
        }
        let (perf_gen, perf_snap) = self.perf.monitor.snapshot_with_gen();
        let fast_sig = self.shell_fast_sig(shell_mon, mon_count, active_mon_bounds);
        if fast_sig != self.shell.last_fast_sig {
            self.shell.last_fast_sig = fast_sig;
            self.bump_shell_view();
        }
        let view_gen = self.shell.view_gen;
        let pad = self.shell_pad(shell_mon);
        let use_gpu = self
            .compositor
            .as_ref()
            .is_some_and(|c| c.supports_gpu_overlay(shell_mon));
        let comp_hwnd = self
            .compositor
            .as_ref()
            .map_or(0usize, |c| c.hwnd_for_monitor(shell_mon) as usize);
        let dpi_scale = self.shell_dpi_scale(shell_mon, mon_bounds);
        let need_snapshot = self
            .shell
            .monitor_overlay_owner
            .get(shell_mon)
            .copied()
            .flatten()
            != Some(OverlayOwner::Shell);
        if mode != ShellPresentMode::Normal {
            self.shell.ui.mark_dirty();
        }
        #[cfg(unix)]
        if !use_gpu && need_snapshot {
            self.shell.ui.mark_dirty();
        }
        let hw_cursor = cfg!(windows) && use_gpu && !self.under_gamebar;
        self.shell
            .ui
            .set_hardware_cursor(hw_cursor, (mon_bounds.x, mon_bounds.y));
        let prev_cursor_vis = self.shell.ui.pointer_visible();
        let prev_cursor_icon = self.shell.ui.cursor_icon();
        let (actions, frame, stage_px) = if let Some(prepared) = self.shell.ui.prepare_tick(
            (mon_bounds.width, mon_bounds.height),
            dpi_scale,
            self.prefs.overlay_scale,
            pad,
            view_gen,
            perf_gen,
            accept_input,
        ) {
            let studio_info = self.build_studio_info();
            let view = self.build_shell_session_view(mon_count);
            self.shell.ui.finish_tick(
                prepared,
                self.started.elapsed().as_secs_f64(),
                &studio_info,
                &view,
                &perf_snap,
                use_gpu,
                comp_hwnd,
            )
        } else {
            (Vec::new(), None, self.shell.ui.last_stage_px())
        };
        if mode == ShellPresentMode::Normal
            && (self.shell.ui.pointer_visible() != prev_cursor_vis
                || self.shell.ui.cursor_icon() != prev_cursor_icon)
        {
            self.update_pointer(desktop::in_front(std::process::id()));
        }
        if mode == ShellPresentMode::WarmupOnly {
            if use_gpu && let Some((_layer, mut delta)) = frame {
                self.shell.tex_cache.apply_delta(delta.clone());
                if let Some(c) = self.compositor.as_mut() {
                    c.queue_overlay_delta(shell_mon, delta);
                    self.shell.last_gpu_mon = Some(shell_mon);
                    self.set_monitor_overlay_owner(shell_mon, Some(OverlayOwner::Shell));
                } else {
                    delta.clear();
                }
            }
            return;
        }
        let prev_gpu_mon = self.shell.last_gpu_mon;
        let clear_old_mon = prev_gpu_mon.filter(|&old| {
            old != shell_mon
                && !self.panes.iter().enumerate().any(|(i, p)| {
                    p.visible
                        && self
                            .compositor
                            .as_ref()
                            .is_some_and(|c| c.pane_monitor(i) == old)
                })
        });
        let gpu_frame = if use_gpu {
            frame.map(|(layer, delta)| {
                let mut out_delta = if need_snapshot {
                    self.shell.tex_cache.snapshot_delta()
                } else {
                    eframe::egui::TexturesDelta::default()
                };
                self.shell.tex_cache.apply_delta(delta.clone());
                out_delta.append(delta);
                self.shell.last_gpu_mon = Some(shell_mon);
                self.set_monitor_overlay_owner(shell_mon, Some(OverlayOwner::Shell));
                (layer, out_delta)
            })
        } else {
            None
        };
        if let Some(old_mon) = clear_old_mon {
            self.set_monitor_overlay_owner(old_mon, None);
            self.shell.ui.mark_dirty();
        }
        #[cfg(unix)]
        let mut uploaded_unix_overlay = false;
        if let Some(c) = self.compositor.as_mut() {
            if let Some(old_mon) = clear_old_mon {
                c.clear_overlay_ui(old_mon);
            }
            let stage_arg =
                stage_px.map(|r| ([active_mon_bounds.width, active_mon_bounds.height], r));
            if mode == ShellPresentMode::AtomicHandoff && use_gpu {
                if let Some((layer, delta)) = gpu_frame {
                    c.swap_underlay_to_overlay(shell_mon, Some(layer), delta, stage_arg);
                } else {
                    c.swap_underlay_to_overlay(
                        shell_mon,
                        None,
                        eframe::egui::TexturesDelta::default(),
                        stage_arg,
                    );
                }
            } else {
                if use_gpu {
                    #[cfg(unix)]
                    if let Some((layer, delta)) = gpu_frame {
                        c.set_overlay_ui_and_stage(shell_mon, Some(layer), delta, stage_arg);
                    } else {
                        c.set_stage_transform(shell_mon, stage_arg);
                    }
                    #[cfg(not(unix))]
                    {
                        c.set_stage_transform(shell_mon, stage_arg);
                        if let Some((layer, delta)) = gpu_frame {
                            c.set_overlay_ui(shell_mon, Some(layer), delta);
                        }
                    }
                } else {
                    #[cfg(unix)]
                    if let Some(ov) = self.shell.ui.take_overlay_pixels() {
                        c.set_overlay_and_stage(shell_mon, Some(ov), stage_arg);
                        uploaded_unix_overlay = true;
                    } else {
                        c.set_stage_transform(shell_mon, stage_arg);
                    }
                    #[cfg(not(unix))]
                    c.set_stage_transform(shell_mon, stage_arg);
                }
            }
        }
        #[cfg(unix)]
        if uploaded_unix_overlay {
            self.set_monitor_overlay_owner(shell_mon, Some(OverlayOwner::Shell));
        }
        self.apply_shell_actions(actions);
        if !self.shell.ui.is_visible() {
            self.finish_shell_close("zoom-in animation finished");
        }
    }
}
