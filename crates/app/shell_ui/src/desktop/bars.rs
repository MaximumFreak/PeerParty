//! Top navigation/session bar, bottom controller hint bar, snackbar, and view transitions.
//!
//! Delegates all top-bar, bottom-hint-bar, tab-transition, and toast/snackbar rendering to
//! the unified [`peerparty_shell_ui::ShellUi`] so Idle (out-of-game) and Session
//! (in-game) render through ONE shared shell implementation.

use std::time::Instant;

use crate::{
    IdleBottomBarState, IdlePendingLaunch, IdleShellUi, IdleTopBarState, ShellTab, ShellUi,
};
use eframe::egui::{self, Rect};

use crate::desktop::{CloseConfirm, DangerConfirm, DesktopState, settings, together};
use peerparty_input::pad;
use peerparty_ui_kit::theme::{self, ACCENT};
use peerparty_ui_kit::{nav, shell_chrome, widgets};

impl DesktopState {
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

    pub(crate) fn open_view(&mut self, v: ShellTab, focus: bool) {
        if self.views.current != v {
            self.views.pending_tab_switch = Some(v);
            self.nav.focus_configure = false;
            self.nav.pad_page_jump = 0;
            if self.views.current == ShellTab::Players {
                self.together.clear_confirmations();
                if let Some(slot) = self
                    .nav
                    .danger_confirm_btns
                    .get_mut(DangerConfirm::LeaveRoom as usize)
                {
                    *slot = None;
                }
                if let Some(slot) = self
                    .nav
                    .danger_confirm_btns
                    .get_mut(DangerConfirm::UnblockAll as usize)
                {
                    *slot = None;
                }
            }
            self.ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            nav::reset(&self.ctx);
        }
        if self.views.current == ShellTab::Library && v != ShellTab::Library {
            // Free decoded library cover art whenever the Library tab isn't in view.
            self.ctx.forget_all_images();
            self.clear_cached_textures();
        }
        self.views.current = v;
        self.nav.focus_first = focus && v != ShellTab::Library;
        if v == ShellTab::Players {
            self.together.refresh(&*self.backend);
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
            .find(|&kind| {
                self.nav
                    .danger_confirm_btns
                    .get(kind as usize)
                    .copied()
                    .flatten()
                    == Some(fid)
            })
            .filter(|kind| match kind {
                DangerConfirm::CloseAll => self.sessions.confirm_close.is_some(),
                DangerConfirm::LeaveRoom => {
                    self.views.current == ShellTab::Players && self.together.confirming_leave()
                }
                DangerConfirm::UnblockAll => {
                    self.views.current == ShellTab::Players && self.together.confirming_unblock()
                }
            })
    }

    /// Resolves the controller glyph style for the launcher's bottom hint bar, honoring
    /// the user's `Settings > Overlay > Button icons` override before falling back to
    /// the auto-detected controller style.
    pub(crate) fn glyph_style(&self) -> pad::Style {
        crate::resolve_glyph_style(&self.settings.prefs.glyphs, self.nav.pads.style)
    }

    /// The message of the moment, floating over the bottom of the content, rendered via
    /// the unified [`ShellUi::draw_snack_pill`] toast renderer.
    pub(crate) fn snackbar(&mut self, ctx: &egui::Context, area: Rect) {
        let Some(s) = &self.modals.snack else { return };
        if let Some((rect, dismissed)) =
            ShellUi::<()>::draw_snack_pill(ctx, area, &s.text, s.tone, s.at, s.lasts())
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

fn cached_version_tag(backend: &dyn crate::backend::AppBackend) -> &'static str {
    static VERSION_TAG: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION_TAG.get_or_init(|| backend.version_tag()).as_str()
}

fn cached_room_summary(
    prefs: &peerparty_rt::store::Prefs,
    backend: &dyn crate::backend::AppBackend,
) -> std::sync::Arc<str> {
    struct Entry {
        room: String,
        public: bool,
        internet: bool,
        lang: &'static str,
        summary: std::sync::Arc<str>,
    }
    std::thread_local! {
        static CACHE: std::cell::RefCell<Option<Entry>> = const { std::cell::RefCell::new(None) };
    }
    let lang = peerparty_rt::i18n::code();
    CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        if let Some(entry) = guard.as_ref()
            && entry.room == prefs.room
            && entry.public == prefs.public
            && entry.internet == prefs.internet
            && entry.lang == lang
        {
            return std::sync::Arc::clone(&entry.summary);
        }
        let summary: std::sync::Arc<str> = std::sync::Arc::from(together::summary(prefs, backend));
        *guard = Some(Entry {
            room: prefs.room.clone(),
            public: prefs.public,
            internet: prefs.internet,
            lang,
            summary: std::sync::Arc::clone(&summary),
        });
        summary
    })
}

fn cached_pad_tooltip(
    pads: &peerparty_ui_kit::pads::PadThread,
    pad_count: usize,
) -> std::sync::Arc<str> {
    if pad_count == 0 {
        static EMPTY: std::sync::OnceLock<std::sync::Arc<str>> = std::sync::OnceLock::new();
        return std::sync::Arc::clone(EMPTY.get_or_init(|| std::sync::Arc::from("")));
    }
    std::thread_local! {
        static CACHE: std::cell::RefCell<Option<(u64, std::sync::Arc<str>)>> =
            const { std::cell::RefCell::new(None) };
    }
    let devices_gen = pads.devices_gen();
    CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        if let Some((cached_gen, text)) = guard.as_ref()
            && *cached_gen == devices_gen
        {
            return std::sync::Arc::clone(text);
        }
        let devs = pads.devices();
        let cap: usize = devs.iter().map(|dev| dev.label.len() + 1).sum();
        let mut out = String::with_capacity(cap);
        for (i, dev) in devs.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&dev.label);
        }
        let arc: std::sync::Arc<str> = std::sync::Arc::from(out);
        *guard = Some((devices_gen, std::sync::Arc::clone(&arc)));
        arc
    })
}

impl IdleShellUi {
    /// Unified top navigation bar shared across Desktop, Couch / Steam Deck, and In-Session
    /// modes via [`ShellUi::draw_idle_top_bar`].
    pub(crate) fn unified_top_bar(&mut self, ui: &mut egui::Ui) {
        let close_hold_progress = self.desktop().nav.close_hold.progress(Instant::now());
        let state = {
            let d = self.desktop_mut();
            d.nav.shell_bar_ids.clear();
            #[cfg(windows)]
            {
                d.window.titlebar_drag_rect = None;
            }
            if d.sessions.sessions.is_empty() {
                d.sessions.confirm_close = None;
            }
            if let Some(slot) = d
                .nav
                .danger_confirm_btns
                .get_mut(DangerConfirm::CloseAll as usize)
            {
                *slot = None;
            }
            let current_tab = d.views.current;

            let focus_close_cancel = d
                .sessions
                .confirm_close
                .as_mut()
                .is_some_and(|c| std::mem::take(&mut c.focus));
            let pad_count = d.nav.pads.device_count();
            let pad_tooltip = cached_pad_tooltip(&d.nav.pads, pad_count);
            let room_summary = cached_room_summary(&d.settings.prefs, &*d.backend);
            let room_dot = if !d.settings.prefs.room.is_empty() || d.settings.prefs.public {
                Some(if d.settings.prefs.internet {
                    theme::GOOD
                } else {
                    theme::WARN
                })
            } else {
                Some(ACCENT)
            };
            let version_tag = cached_version_tag(&*d.backend);
            let pending_launch = d.sessions.pending.first().map(|pend| IdlePendingLaunch {
                key: pend.key.clone(),
                name: pend.name.clone(),
                player: pend.player,
                secs_left: pend.at.saturating_duration_since(Instant::now()).as_secs() + 1,
            });
            let state = IdleTopBarState {
                library_count: d.lib.entries.len(),
                pad_mode: d.nav.pad_mode,
                pad_style: d.glyph_style(),
                pad_count,
                pad_tooltip,
                room_summary,
                room_dot,
                version_tag,
                custom_chrome: d.window.custom_chrome,
                maximized: d.window.maximized,
                embedded_live_session: d.shell.embedded_live_session,
                running_sessions: d.sessions.sessions.len(),
                confirm_close: d.sessions.confirm_close.is_some(),
                focus_close_cancel,
                close_hold_progress,
                pending_launch,
            };
            (state, current_tab)
        };
        let (state, current_tab) = state;
        self.tab = current_tab;

        let out = self.draw_idle_top_bar(ui, &state);
        let d = self.desktop_mut();
        d.nav.shell_bar_ids.extend(out.bar_ids);
        if let Some(slot) = d
            .nav
            .danger_confirm_btns
            .get_mut(DangerConfirm::CloseAll as usize)
        {
            *slot = out.close_confirm_btn_id;
        }

        if let Some(act) = out.window_action {
            match act {
                shell_chrome::WindowChromeAction::Minimize => ui
                    .ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                shell_chrome::WindowChromeAction::ToggleMaximize => ui
                    .ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Maximized(!d.window.maximized)),
                shell_chrome::WindowChromeAction::Close => {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        if let Some(drag_rect) = out.drag_rect {
            #[cfg(windows)]
            {
                d.window.titlebar_drag_rect = Some(drag_rect);
            }
            #[cfg(not(windows))]
            {
                let bar_resp = ui.interact(
                    drag_rect,
                    ui.scope_id().with("titlebar-drag"),
                    egui::Sense::click_and_drag(),
                );
                if bar_resp.double_clicked() {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Maximized(!d.window.maximized));
                } else if bar_resp.drag_started_by(egui::PointerButton::Primary) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
            }
        }
        if let Some(tab) = out.switched_tab {
            d.open_view(tab, false);
        }
        if out.open_room {
            d.open_view(ShellTab::Players, false);
        }
        if let Some(focus) = out.arm_close_confirm {
            d.sessions.confirm_close = Some(CloseConfirm { focus });
        }
        if out.cancel_close_confirm {
            d.sessions.confirm_close = None;
        }
        if out.invite_everyone {
            d.invite_everyone();
        }
        if out.close_all {
            d.close_all();
        }
        if let Some(k) = out.start_pending {
            d.start_pending_now(&k);
        }
        if let Some(k) = out.cancel_pending {
            d.cancel_pending(&k);
        }
        self.sync_desktop_tab_anim();
    }

    /// Unified 34px bottom hint bar delegated to [`ShellUi::draw_idle_bottom_bar`].
    pub(crate) fn bottom_bar(&mut self, ui: &mut egui::Ui) -> usize {
        let (state, current_tab) = {
            let d = self.desktop();
            let visible_count = if d.views.current == ShellTab::Library {
                d.visible_len()
            } else {
                0
            };
            let focused = ui.ctx().memory(|m| m.focused());
            let typing = widgets::focused_is_text_edit(ui.ctx());
            let update_modal_open = d.update_modal_open();
            let in_grid = d.views.current == ShellTab::Library
                && focused.is_none()
                && d.modals.welcome.is_none()
                && d.modals.input_stage.is_none()
                && !update_modal_open;
            let page_step = if d.settings.list_view {
                8
            } else {
                d.lib.grid_cols.max(1) * 2
            };
            let version_tag = cached_version_tag(&*d.backend);
            let state = IdleBottomBarState {
                pad_mode: d.nav.pad_mode,
                pad_style: d.glyph_style(),
                visible_count,
                scanning: d.lib.scanning,
                version_tag,
                focus: crate::IdleBottomBarFocus {
                    has_selected_game: d.lib.selected.is_some(),
                    search_non_empty: !d.lib.search.is_empty(),
                    in_grid,
                    typing,
                    can_open_osk: d.can_open_osk(),
                    on_danger_confirm: d.focused_danger_confirm(focused).is_some(),
                },
                can_start_play: d.views.current == ShellTab::Library
                    && d.lib.selected.is_some()
                    && !focused.is_some_and(|id| {
                        d.lib.is_header_id(id) || d.nav.shell_bar_ids.contains(&id)
                    }),
                show_page_hint: visible_count > page_step,
                modals: crate::IdleBottomBarModals {
                    welcome_open: d.modals.welcome.is_some(),
                    input_stage_open: d.modals.input_stage.is_some(),
                    update_modal_open,
                    update_restarting: matches!(
                        d.backend.update_status(),
                        Some(crate::backend::UpdateStatus::Restarting)
                    ),
                },
            };
            (state, d.views.current)
        };
        self.tab = current_tab;
        self.draw_idle_bottom_bar(ui, &state)
    }
}
