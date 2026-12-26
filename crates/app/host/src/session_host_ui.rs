use super::*;

impl SessionHost {
    pub(crate) fn show(&mut self, i: usize, page: Page, invite_mode: bool, why: &str) {
        // Panes hosted on the headless virtual Companion Screen cannot display a native
        // compact overlay window; redirect to the Full Unified Shell on Monitor 0 instead
        // of opening an invisible off-screen overlay that softlocks input.
        if self
            .compositor
            .as_ref()
            .is_some_and(|c| c.is_companion_monitor(c.pane_monitor(i)))
        {
            if !self.shell.ui.is_visible() {
                self.open_shell_on(0, Some(i), shell_ui::ShellTab::Players, why, false, false);
            }
            return;
        }
        let rect = self.pane_rect(i);
        let canvas = rect.map(|r| self.canvas_size(i, &r));
        let pad = self.pane_pad(i);
        let focus = *self.focus;
        let opened = self
            .overlay
            .show_pane(session_overlay::lifecycle::ShowPaneArgs {
                i,
                page,
                invite_mode,
                why,
                focus,
                rect,
                canvas_size: canvas,
                pad,
                overlay_scale: self.prefs.overlay_scale,
                inst: &self.instances[i],
                compositor: self.compositor.as_mut(),
            });
        if opened {
            self.update_capture();
        }
    }

    pub(crate) fn hide(&mut self, i: usize) {
        let pad = self.pane_pad(i);
        let studio_mon = self
            .shell
            .studio
            .active
            .then_some(self.shell.studio.active_monitor);
        let outcome = self.overlay.hide_pane(
            i,
            pad,
            &mut self.instances[i],
            self.compositor.as_ref(),
            self.shell.monitor,
            studio_mon,
        );
        if outcome.was_open {
            if let Some(mon) = outcome.cleared_mon {
                self.shell.set_monitor_overlay_owner(mon, None);
            } else {
                platform::on_pane_overlay_hidden_fallback(self, i);
            }
            self.update_capture();
        }
    }

    pub(crate) fn reconcile_pane_overlay_monitors(&mut self) {
        let Some(c) = self.compositor.as_ref() else {
            return;
        };
        let shell_mon = self
            .shell
            .ui
            .is_visible()
            .then(|| self.shell.monitor.unwrap_or(0));
        let studio_mon = self
            .shell
            .studio
            .active
            .then_some(self.shell.studio.active_monitor);
        let to_hide = self
            .overlay
            .conflicting_pane_overlays(*self.focus, c, shell_mon, studio_mon);
        for i in to_hide {
            self.hide(i);
        }
        if let Some(c) = self.compositor.as_ref() {
            self.overlay
                .clear_stale_pane_owners(c, &mut self.shell, studio_mon);
        }
    }

    pub(crate) fn message(&mut self, i: usize, msg: HookMsg) {
        let effects = session_ipc::handle_message(
            i,
            msg,
            session_ipc::IpcMessageCtx {
                focus: *self.focus,
                instances: &mut self.instances,
                overlay: &mut self.overlay,
                compositor: &mut self.compositor,
                audio: &mut self.audio,
                firewall: &mut self.firewall,
                prefs: &self.prefs,
            },
        );
        if effects.panes_stale {
            self.lifecycle.panes_stale = true;
        }
        if let Some(pane) = effects.hide_pane {
            self.hide(pane);
        }
        if let Some(req) = effects.open_request {
            let asked = format!("{} {}", req.page, req.peer.as_deref().unwrap_or(""));
            let invite = req.page == "invite";
            let friend_add = req.page == "friendadd";
            let seats = self.seats(req.pane);
            let landing = self.overlay.landing(req.pane, seats);
            let page = match req.page.as_str() {
                "friends" | "invite" | "invites" | "friendadd" => Page::Players,
                "profile" => match req.peer {
                    Some(p) => Page::Profile(p),
                    None => Page::Players,
                },
                _ => landing,
            };
            let again = self.overlay.panes[req.pane].visible
                && self.overlay.panes[req.pane].nav.game_asked.as_deref() == Some(asked.as_str());
            if self.prefs.overlay && !again {
                self.show(req.pane, page, invite, "the game");
                if self.overlay.panes[req.pane].visible {
                    if friend_add {
                        self.overlay.panes[req.pane].overlay.players_mode =
                            ui::PlayersMode::FriendAdd;
                    }
                    self.overlay.panes[req.pane].render.dirty = true;
                    self.overlay.panes[req.pane].nav.game_asked = Some(asked);
                }
            }
        }
        if effects.refresh_hints {
            self.refresh_hints();
        }
    }

    pub(crate) fn open_shell_launching(&mut self) {
        session_shell::open_shell_launching(self);
    }

    pub(crate) fn open_shell_on(
        &mut self,
        target_mon: usize,
        invoker: Option<usize>,
        tab: shell_ui::ShellTab,
        why: &str,
        allow_toggle: bool,
        from_guide: bool,
    ) {
        session_shell::open_shell_on(
            self,
            target_mon,
            invoker,
            tab,
            why,
            allow_toggle,
            from_guide,
        );
    }

    /// One copy on screen: the shell, its keys and the overlay drop what only makes
    /// sense with several panes.
    pub(crate) fn set_single_copy(&mut self, single: bool) {
        self.shell.ui.set_single_copy(single);
        for pane in &mut self.overlay.panes {
            pane.overlay.single_copy = single;
        }
    }

    pub(crate) fn open_layout_studio(&mut self) {
        session_shell::open_layout_studio(self);
    }

    pub(crate) fn keyboard_step(&mut self, d: i32) {
        if let Some(next) = self
            .input
            .routing
            .keyboard_step(d, *self.focus, &self.instances)
        {
            self.set_focus(next);
        }
    }

    pub(crate) fn apply_monitor_remap(
        &mut self,
        remap: Option<&[Option<usize>]>,
        mon_count: usize,
    ) -> (bool, bool) {
        self.shell.apply_monitor_remap(remap, mon_count)
    }

    pub(crate) fn reset_recreated_monitor_overlays(
        &mut self,
        recreated: &[usize],
        mon_count: usize,
    ) {
        self.shell.reset_recreated_monitor_overlays(
            recreated,
            mon_count,
            &mut self.overlay,
            self.compositor.as_ref(),
        );
    }

    pub(crate) fn gather(&mut self, i: usize, r: Rect) -> (Nav, Vec<egui::Event>, bool) {
        let hotkeys = self
            .overlay
            .hotkeys(&self.prefs, *self.focus, self.compositor.is_some());
        let pad = self.pane_pad(i);
        let style = session_loop::focus::pane_styles(
            &mut self.input.hub,
            &self.input.routing,
            self.instances.len(),
            self.overlay.panes.len(),
            self.compositor.is_some(),
        )
        .get(i)
        .copied();
        self.overlay
            .gather(i, r, i == *self.focus, hotkeys, pad, style)
    }

    pub(crate) fn landing(&mut self, i: usize) -> Page {
        let seats = self.seats(i);
        self.overlay.landing(i, seats)
    }

    pub(crate) fn collect_open_triggers(&mut self) -> Vec<(usize, String, bool, bool)> {
        self.overlay
            .collect_open_triggers(session_overlay::lifecycle::OpenTriggersArgs {
                focus: *self.focus,
                shell_active: self.shell_active(),
                prefs: &self.prefs,
                routing: &self.input.routing,
                input: &mut self.input.hub,
                pads: &self.input.pads,
                pads_logged: &mut self.input.pads_logged,
                instances: &self.instances,
                compositor: self.compositor.as_ref(),
            })
    }

    #[cfg(test)]
    pub(crate) fn apply_shell_actions(&mut self, actions: Vec<shell_ui::ShellAction>) {
        session_actions::apply_shell_actions(self, actions);
    }

    #[cfg(test)]
    pub(crate) fn build_studio_info(&self) -> StudioInfo {
        session_shell::build_studio_info(self)
    }

    #[cfg(test)]
    pub(crate) fn finish_shell_close(&mut self, why: &str) {
        session_shell::finish_shell_close(self, why);
    }

    #[cfg(test)]
    pub(crate) fn click_can_focus(&self, i: usize) -> bool {
        self.input.routing.click_can_focus(i)
    }

    #[cfg(test)]
    pub(crate) fn idle_compositor_deadline(&self, now: Instant) -> Option<Instant> {
        session_loop::pacing::idle_compositor_deadline(
            &self.overlay,
            &self.lifecycle,
            &self.perf,
            &self.prefs,
            now,
        )
    }

    #[cfg(test)]
    pub(crate) fn tick_wait_at(&self, open: bool, now: Instant, in_front: bool) -> u32 {
        session_loop::pacing::tick_wait_at(self, open, now, in_front)
    }

    #[cfg(test)]
    pub(crate) fn overlay_owns_mask(&self, ours: bool, hw_shell_cursor: bool) -> u64 {
        self.overlay
            .overlay_owns_mask(&self.shell, self.compositor.as_ref(), ours, hw_shell_cursor)
    }

    #[cfg(test)]
    pub(crate) fn pane_for_pad(&self, k: Option<usize>) -> usize {
        self.input
            .routing
            .pane_for_pad(k, *self.focus, &self.instances, self.compositor.as_ref())
    }

    #[cfg(test)]
    pub(crate) fn rebuild_seat_map(&mut self) {
        self.input
            .rebuild_seat_map(*self.lifecycle.stagger.total_count, self.instances.len());
    }

    #[cfg(test)]
    pub(crate) fn seat_open(&self) -> Option<Vec<pad::Open>> {
        self.input.routing.seat_open(
            *self.lifecycle.stagger.total_count,
            &self.instances,
            self.compositor.is_some(),
        )
    }

    #[cfg(all(windows, test))]
    pub(crate) fn use_ingame(&self) -> bool {
        session_overlay::use_ingame_for(&self.instances[*self.focus], &self.prefs)
    }
}
