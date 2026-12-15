//! Top navigation/session bar, bottom controller hint bar, snackbar, and view transitions.
//!
//! Delegates all top-bar, bottom-hint-bar, tab-transition, and toast/snackbar rendering to
//! the unified [`peerparty_launcher_shell_ui::ShellUi`] so Idle (out-of-game) and Session
//! (in-game) render through ONE shared shell implementation.

use std::time::Instant;

use eframe::egui::{self, Rect};
use peerparty_launcher_shell_ui::{
    IdleBottomBarState, IdlePendingLaunch, IdleTopBarState, NoopEmbeddedApp, ShellUi,
};

use crate::host::pad;
use crate::ui::theme::{self, ACCENT};
use crate::ui::{
    App, CloseConfirm, DangerConfirm, View, nav, settings, shell_chrome, together, widgets,
};

impl App {
    pub(crate) fn select_game(&mut self, key: Option<String>) {
        if self.lib.selected != key {
            self.views.details_anim_at = if key.is_some() && theme::effects() {
                Some(Instant::now())
            } else {
                None
            };
            self.lib.selected = key;
        }
    }

    pub(crate) fn details_anim(&mut self, ctx: &egui::Context) -> (f32, i8) {
        if !theme::effects() {
            self.views.details_anim_at = None;
            return (1.0, 0);
        }
        let Some(at) = self.views.details_anim_at else {
            return (1.0, 0);
        };
        let t = (at.elapsed().as_secs_f32() / 0.12).clamp(0.0, 1.0);
        if t < 1.0 {
            ctx.request_repaint();
            let ease = 1.0 - (1.0 - t).powi(3);
            (ease, ((1.0 - ease) * 8.0).round() as i8)
        } else {
            self.views.details_anim_at = None;
            (1.0, 0)
        }
    }

    pub(crate) fn set_settings_tab(&mut self, next: settings::Tab, focus: bool) {
        if self.views.settings_tab != next {
            let old_idx = settings::Tab::ALL
                .iter()
                .position(|t| *t == self.views.settings_tab)
                .unwrap_or(0);
            let new_idx = settings::Tab::ALL
                .iter()
                .position(|t| *t == next)
                .unwrap_or(0);
            self.views.settings_tab_slide_dir = if new_idx >= old_idx { 1.0 } else { -1.0 };
            self.views.settings_tab_anim_at = Some(Instant::now());
            self.views.settings_tab = next;
        }
        if focus {
            self.nav.focus_first = true;
        }
    }

    pub(crate) fn open_view(&mut self, v: View, focus: bool) {
        self.idle_shell.tab = self.views.current.to_shell_tab();
        if self.views.current != v {
            self.idle_shell.switch_tab(v.to_shell_tab(), false);
            self.nav.focus_configure = false;
            self.nav.pad_page_jump = 0;
            if self.views.current == View::Together {
                self.together.clear_confirmations();
                self.nav.danger_confirm_btns[DangerConfirm::LeaveRoom as usize] = None;
                self.nav.danger_confirm_btns[DangerConfirm::UnblockAll as usize] = None;
            }
            self.ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            nav::reset(&self.ctx);
        }
        if self.views.current == View::Library && v != View::Library {
            // Free decoded library cover art whenever the Library tab isn't in view.
            self.ctx.forget_all_images();
        }
        self.views.current = v;
        self.nav.focus_first = focus && v != View::Library;
        if v == View::Together {
            self.together.refresh();
        }
    }

    // ---- drawing ----

    /// Unified top navigation bar shared across Desktop, Couch / Steam Deck, and In-Session
    /// modes via [`ShellUi::draw_idle_top_bar`].
    pub(crate) fn unified_top_bar(&mut self, ui: &mut egui::Ui) {
        self.nav.shell_bar_ids.clear();
        #[cfg(windows)]
        {
            self.window.titlebar_drag_rect = None;
        }
        if self.sessions.sessions.is_empty() {
            self.sessions.confirm_close = None;
        }
        self.nav.danger_confirm_btns[DangerConfirm::CloseAll as usize] = None;
        self.idle_shell.tab = self.views.current.to_shell_tab();

        let focus_close_cancel = self
            .sessions
            .confirm_close
            .as_mut()
            .is_some_and(|c| std::mem::take(&mut c.focus));
        let pad_count = self.nav.pads.device_count();
        let pad_tooltip = if pad_count > 0 {
            self.nav
                .pads
                .devices()
                .into_iter()
                .map(|d| d.label)
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            String::new()
        };
        let room_summary = together::summary(&self.settings.prefs);
        let room_dot = if !self.settings.prefs.room.is_empty() || self.settings.prefs.public {
            Some(if self.settings.prefs.internet {
                theme::GOOD
            } else {
                theme::WARN
            })
        } else {
            Some(ACCENT)
        };
        let version_tag = crate::update::current_version_tag();
        let pending_launch = self.sessions.pending.first().map(|pend| IdlePendingLaunch {
            key: &pend.key,
            name: &pend.name,
            player: pend.player,
            secs_left: pend.at.saturating_duration_since(Instant::now()).as_secs() + 1,
        });
        let state = IdleTopBarState {
            library_count: self.lib.entries.len(),
            pad_mode: self.nav.pad_mode,
            pad_style: self.glyph_style(),
            pad_count,
            pad_tooltip,
            room_summary: &room_summary,
            room_dot,
            version_tag: &version_tag,
            custom_chrome: self.window.custom_chrome,
            maximized: self.window.maximized,
            embedded_live_session: self.shell.embedded_live_session,
            running_sessions: self.sessions.sessions.len(),
            confirm_close: self.sessions.confirm_close.is_some(),
            focus_close_cancel,
            close_hold_progress: self.nav.close_hold.progress(Instant::now()),
            pending_launch,
        };

        let out = self.idle_shell.draw_idle_top_bar(ui, &state);
        self.nav.shell_bar_ids.extend(out.bar_ids);
        self.nav.danger_confirm_btns[DangerConfirm::CloseAll as usize] = out.close_confirm_btn_id;

        if let Some(act) = out.window_action {
            match act {
                shell_chrome::WindowChromeAction::Minimize => ui
                    .ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                shell_chrome::WindowChromeAction::ToggleMaximize => ui
                    .ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Maximized(!self.window.maximized)),
                shell_chrome::WindowChromeAction::Close => {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close)
                }
            }
        }
        if let Some(drag_rect) = out.drag_rect {
            #[cfg(windows)]
            {
                self.window.titlebar_drag_rect = Some(drag_rect);
            }
            #[cfg(not(windows))]
            {
                let bar_resp = ui.interact(
                    drag_rect,
                    ui.scope_id().with("titlebar-drag"),
                    egui::Sense::click_and_drag(),
                );
                if bar_resp.double_clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(
                        !self.window.maximized,
                    ));
                } else if bar_resp.drag_started_by(egui::PointerButton::Primary) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
            }
        }
        if let Some(tab) = out.switched_tab
            && let Some(view) = View::from_shell_tab(tab)
        {
            self.open_view(view, false);
        }
        if out.open_room {
            self.open_view(View::Together, false);
        }
        if let Some(focus) = out.arm_close_confirm {
            self.sessions.confirm_close = Some(CloseConfirm { focus });
        }
        if out.cancel_close_confirm {
            self.sessions.confirm_close = None;
        }
        if out.invite_everyone {
            self.invite_everyone();
        }
        if out.close_all {
            self.close_all();
        }
        if let Some(k) = out.start_pending {
            self.start_pending_now(&k);
        }
        if let Some(k) = out.cancel_pending {
            self.cancel_pending(&k);
        }
    }

    /// Returns the destructive confirmation kind if `focused` currently sits on an active
    /// hold-to-confirm danger button in standalone controller mode.
    pub(super) fn focused_danger_confirm(
        &self,
        focused: Option<egui::Id>,
    ) -> Option<DangerConfirm> {
        if !self.nav.pad_mode || self.shell.embedded_live_session {
            return None;
        }
        let fid = focused?;
        DangerConfirm::ALL
            .into_iter()
            .find(|&kind| self.nav.danger_confirm_btns[kind as usize] == Some(fid))
            .filter(|kind| match kind {
                DangerConfirm::CloseAll => self.sessions.confirm_close.is_some(),
                DangerConfirm::LeaveRoom => {
                    self.views.current == View::Together && self.together.confirming_leave()
                }
                DangerConfirm::UnblockAll => {
                    self.views.current == View::Together && self.together.confirming_unblock()
                }
            })
    }

    /// Resolves the controller glyph style for the launcher's bottom hint bar, honoring
    /// the user's `Settings > Overlay > Button icons` override before falling back to
    /// the auto-detected controller style.
    pub(crate) fn glyph_style(&self) -> pad::Style {
        match self.settings.prefs.glyphs.as_str() {
            "xbox" => pad::Style::Xbox,
            "playstation" => pad::Style::PlayStation,
            "nintendo" => pad::Style::Nintendo,
            _ => self.nav.pads.style,
        }
    }

    /// Unified 34px bottom hint bar delegated to [`ShellUi::draw_idle_bottom_bar`].
    pub(crate) fn bottom_bar(&mut self, ui: &mut egui::Ui) -> usize {
        self.idle_shell.tab = self.views.current.to_shell_tab();
        let visible_count = if self.views.current == View::Library {
            self.visible_len()
        } else {
            0
        };
        let focused = ui.ctx().memory(|m| m.focused());
        let typing = widgets::focused_is_text_edit(ui.ctx());
        let update_modal_open = self.update_modal_open();
        let in_grid = self.views.current == View::Library
            && focused.is_none()
            && self.modals.welcome.is_none()
            && self.modals.input_stage.is_none()
            && !update_modal_open;
        let page_step = if self.settings.list_view {
            8
        } else {
            self.lib.grid_cols.max(1) * 2
        };
        let version_tag = crate::update::current_version_tag();
        let state = IdleBottomBarState {
            pad_mode: self.nav.pad_mode,
            pad_style: self.glyph_style(),
            visible_count,
            scanning: self.lib.scanning,
            version_tag: &version_tag,
            has_selected_game: self.lib.selected.is_some(),
            search_non_empty: !self.lib.search.is_empty(),
            in_grid,
            typing,
            can_open_osk: self.can_open_osk(),
            on_danger_confirm: self.focused_danger_confirm(focused).is_some(),
            can_start_play: self.views.current == View::Library
                && self.lib.selected.is_some()
                && !focused.is_some_and(|id| {
                    self.lib.is_header_id(id) || self.nav.shell_bar_ids.contains(&id)
                }),
            show_page_hint: visible_count > page_step,
            welcome_open: self.modals.welcome.is_some(),
            input_stage_open: self.modals.input_stage.is_some(),
            update_modal_open,
            update_restarting: matches!(
                crate::update::status(),
                Some(crate::update::Status::Restarting)
            ),
        };
        self.idle_shell.draw_idle_bottom_bar(ui, &state)
    }

    /// The message of the moment, floating over the bottom of the content, rendered via
    /// the unified [`ShellUi::draw_snack_pill`] toast renderer.
    pub(crate) fn snackbar(&mut self, ctx: &egui::Context, area: Rect) {
        let Some(s) = &self.modals.snack else { return };
        if let Some((rect, dismissed)) =
            ShellUi::<NoopEmbeddedApp>::draw_snack_pill(ctx, area, &s.text, s.tone, s.at, s.lasts())
        {
            #[cfg(test)]
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("snack-rect"), rect));
            let _ = rect;
            if dismissed {
                self.modals.snack = None;
            }
        }
    }
}
