#[cfg(windows)]
use std::time::{Duration, SystemTime};

use eframe::egui::{self, Color32, Margin, Rect, Sense, pos2, vec2};

use super::store::Settings;
use super::theme::{ACCENT, TEXT};
use super::*;
use crate::t;

impl App {
    /// Creates a lightweight embedded `App` for CLI-launched split-screen sessions (skips the
    /// welcome modal and defers library disk scanning until the user opens the Library tab).
    pub(crate) fn new_embedded(ctx: egui::Context) -> App {
        let settings = Settings::load();
        let mut app = Self::with(ctx, settings, false);
        app.modals.welcome = None;
        app.shell.embedded_live_session = true;
        app.shell.library_scan_started = false;
        app
    }

    /// Rebinds this `App` to `ShellUi`'s `egui::Context` when entering an in-game session.
    pub(crate) fn attach_embedded(&mut self, ctx: egui::Context, live_session: bool) {
        self.ctx = ctx;
        self.icons.icons.clear();
        // Pause launcher's PadThread while SessionHost's InputHub owns controller polling.
        self.nav.pads.set_front(false);
        self.shell.embedded_live_session = live_session;
        self.modals.pending_switch_game = None;
        self.nav.focus_configure = false;
        let loaded = Settings::load();
        if !loaded.unread {
            self.settings = loaded.clone();
            self.settings_sync.base = loaded;
            self.settings_sync.seen = store::Settings::modified();
        }
        self.lib.reload_recent();
        self.lib.rebuild(&self.settings);
    }

    /// True if an embedded modal (such as Input Stage) or Switch Game confirmation is open.
    pub(crate) fn has_embedded_modal(&self) -> bool {
        self.modals.input_stage.is_some() || self.modals.pending_switch_game.is_some()
    }

    /// True while the Input Stage modal is open inside the embedded Library.
    pub(crate) fn has_input_stage_open(&self) -> bool {
        self.modals.input_stage.is_some()
    }

    /// True while the Input Stage modal is open and its press-to-assign wizard is idle,
    /// so right-stick smooth scrolling can drive the modal's scroll area.
    pub(crate) fn input_stage_allows_scroll(&self) -> bool {
        self.modals
            .input_stage
            .as_ref()
            .is_some_and(|s| !s.wizard_active())
    }

    /// True if any full-window modal dialog (welcome, Input Stage, Switch Game) is open.
    #[cfg(windows)]
    pub(crate) fn has_modal(&self) -> bool {
        self.modals.welcome.is_some() || self.has_embedded_modal()
    }

    /// Logical-point rect of the empty middle top-bar spacer for native Win32 `HTCAPTION` hit-testing.
    #[cfg(windows)]
    pub(crate) fn titlebar_drag_rect(&self) -> Option<Rect> {
        self.window.titlebar_drag_rect
    }

    /// Closes an active embedded modal on Esc/B; returns true if one was handled.
    pub(crate) fn dismiss_embedded_modal(&mut self) -> bool {
        if let Some(stage) = self.modals.input_stage.as_mut() {
            if !stage.is_closing() && stage.dismiss_step() {
                if theme::effects() {
                    stage.begin_close();
                } else {
                    self.modals.input_stage = None;
                    self.nav.focus_configure = true;
                }
            }
            return true;
        }
        self.modals.pending_switch_game.take().is_some()
    }

    /// Requests keyboard focus on the Library search input (e.g. on `Ctrl+F` inside `ShellUi`).
    pub(crate) fn focus_library_search(&mut self) {
        self.lib.focus_search = true;
    }

    /// Triggers a library rescan when not already scanning (e.g. on `F5` / `Ctrl+R` inside `ShellUi`).
    pub(crate) fn rescan_embedded(&mut self) {
        if !self.lib.scanning {
            self.rescan();
        }
    }

    /// Detaches from an in-game session so the `App` can cleanly return to the desktop shell.
    pub(crate) fn detach_embedded(&mut self) {
        self.shell.embedded_live_session = false;
        self.modals.pending_switch_game = None;
        self.nav.focus_configure = false;
        self.icons.icons.clear();
    }

    /// Evicts cached game icon textures (paired with `ctx.forget_all_images()`).
    pub(crate) fn clear_cached_textures(&mut self) {
        self.icons.icons.clear();
    }

    /// Advances background scan/icon/update/firewall/snackbar state while embedded in `ShellUi`.
    /// Returns `true` when any embedded state changed or an active animation/spinner needs a redraw.
    pub(crate) fn step_embedded(&mut self, ctx: &egui::Context) -> bool {
        let before_entries = self.lib.entries.len();
        let before_scanning = self.lib.scanning;
        let before_snack = self.modals.snack.as_ref().map(|s| s.at);
        let done = self.lib.poll_scan(&self.settings);
        if done {
            self.rekey_moved_games();
        }
        let icons_arrived = self.icons.poll(ctx);
        let async_done = self.lib.poll_game_scans() | self.saves_view.poll();
        self.updates_tick(ctx);
        self.tick();
        let update_busy = crate::update::busy();
        let update_changed = update_busy || self.checks.update_was_busy;
        self.checks.update_was_busy = update_busy;
        let steam_id_pending = self.checks.steam_ids.values().any(|s| {
            matches!(
                s,
                SteamIdState::Checking(_)
                    | SteamIdState::Ready {
                        recheck: Some(_),
                        ..
                    }
            )
        });
        let after_snack = self.modals.snack.as_ref().map(|s| s.at);
        done || icons_arrived
            || async_done
            || update_changed
            || steam_id_pending
            || self.saves_view.is_loading()
            || matches!(self.lib.root_exes, RootExesState::Loading(..))
            || matches!(self.lib.programs, ProgramsState::Loading(..))
            || self.views.settings_tab_anim_at.is_some()
            || self.views.details_anim_at.is_some()
            || self.lib.entries.len() != before_entries
            || self.lib.scanning != before_scanning
            || self.lib.scanning
            || after_snack != before_snack
            || self.modals.snack.is_some()
            || self.modals.input_stage.is_some()
            || self.checks.fixing.is_some()
            || self.checks.inviting.is_some()
            || !self.diag.pending.is_empty()
            || self.nav.recording.is_some()
            || self.nav.binding_input.is_some()
    }

    /// Number of games currently in the library (for the top-bar badge).
    pub(crate) fn library_count(&self) -> usize {
        self.lib.entries.len()
    }

    /// Current user overlay UI scale factor (`0.75..=1.5`), shared between `shell_win`'s
    /// launching bridge and `ShellUi` so text and chrome never rescale on handoff.
    #[cfg(windows)]
    pub(crate) fn overlay_scale(&self) -> f32 {
        self.settings.prefs.overlay_scale
    }

    /// Syncs preference changes initiated by `SessionHost` (e.g. room code or toggles) into `App`.
    pub(crate) fn sync_prefs_from_host(&mut self, prefs: &store::Prefs) {
        if self.settings.prefs != *prefs {
            self.settings.prefs = prefs.clone();
            self.settings_sync.base.prefs = prefs.clone();
            self.settings_sync.seen = store::Settings::modified();
        }
    }

    /// Queues a game switch requested from the in-game Library so the desktop shell launches it
    /// with full 1P, 2P non-split, or split-screen handling after the previous session exits.
    #[cfg(windows)]
    pub(crate) fn queue_inprocess_switch(&mut self, req: SwitchGameRequest) {
        self.lib.selected = Some(req.key.clone());
        self.play(&req.key);
    }

    /// Draws the complete PeerParty Library (grid, covers, search, categories, game detail
    /// drawer, Input Stage modal, Saves, and Switch Game confirmation) inside `ShellUi`.
    pub(crate) fn draw_library_embedded(
        &mut self,
        ui: &mut egui::Ui,
        live_game_name: &str,
        live_players: usize,
        live_fps: f32,
        confirm_close: &mut bool,
        live_pads: &[crate::host::pad::DeviceInfo],
        live_kbm: &[crate::host::input_hub::KbmDeviceInfo],
    ) -> EmbeddedLibraryOutcome {
        if !self.shell.library_scan_started {
            self.shell.library_scan_started = true;
            self.lib.rescan(ui.ctx(), &self.settings);
        }
        let mut outcome = EmbeddedLibraryOutcome::default();
        let ctx = ui.ctx().clone();

        // Compact "Now Playing" live session strip at the top of the embedded Library.
        let live_out = ui
            .push_id("embedded-now-playing", |ui| {
                nav::scope(ui, "shell-library", |ui| {
                    egui::Frame::new()
                        .fill(theme::CARD)
                        .stroke(egui::Stroke::new(1.0, theme::line()))
                        .corner_radius(egui::CornerRadius::same(theme::R_MD))
                        .inner_margin(Margin::symmetric(14, 9))
                        .show(ui, |ui| {
                            widgets::action_row(
                                ui,
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    if shell_chrome::resume_button(ui, t!("shell.return_to_game"))
                                        .clicked()
                                    {
                                        outcome.resume = true;
                                    }
                                    let close_lbl = if *confirm_close {
                                        t!("shell.confirm_close_all")
                                    } else {
                                        t!("shell.close_session")
                                    };
                                    let mut armed_now = false;
                                    if shell_chrome::danger_button(ui, close_lbl, *confirm_close) {
                                        if *confirm_close {
                                            outcome.close_session = true;
                                            *confirm_close = false;
                                        } else {
                                            *confirm_close = true;
                                            armed_now = widgets::nav_mode();
                                        }
                                    }
                                    if *confirm_close {
                                        ui.push_id("embedded-close-cancel", |ui| {
                                            let cancel = shell_chrome::pill_button_resp(
                                                ui,
                                                t!("common.cancel"),
                                                false,
                                            );
                                            if armed_now {
                                                cancel.request_focus();
                                            }
                                            if cancel.clicked() {
                                                *confirm_close = false;
                                            }
                                        });
                                    }
                                },
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 10.0;
                                    let (dr, _) =
                                        ui.allocate_exact_size(vec2(12.0, 14.0), Sense::hover());
                                    fx::dot(ui.painter(), dr.center(), 4.2, theme::GOOD);
                                    let stat = if live_fps >= 1.0 {
                                        format!("{live_players}P · {:.0} FPS", live_fps)
                                    } else {
                                        format!("{live_players}P")
                                    };
                                    shell_chrome::status_pill(ui, &stat, Some(theme::GOOD), false);
                                    let title = if live_game_name.is_empty() {
                                        t!("shell.live_session")
                                    } else {
                                        live_game_name
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(t!("shell.is_live", game = title))
                                                .font(theme::strong(13.5))
                                                .color(TEXT),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                        })
                })
            })
            .inner;
        let lr = live_out.response.rect;
        let lhi = Rect::from_min_size(
            lr.min + vec2(theme::R_MD as f32, 1.0),
            vec2((lr.width() - 2.0 * theme::R_MD as f32).max(0.0), 1.0),
        );
        ui.painter()
            .rect_filled(lhi, 0.5, Color32::from_white_alpha(20));

        // Inline Switch Game confirmation bar when the player clicked Play on another game.
        ui.push_id("embedded-switch-confirm", |ui| {
            if let Some(req) = self.modals.pending_switch_game.clone() {
                ui.add_space(8.0);
                let sw_out = nav::scope_trapped(ui, "shell-switch-confirm", |ui| {
                    egui::Frame::new()
                        .fill(ACCENT.gamma_multiply(0.14))
                        .stroke(egui::Stroke::new(1.2, ACCENT.gamma_multiply(0.65)))
                        .corner_radius(egui::CornerRadius::same(theme::R_MD))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            widgets::action_row(
                                ui,
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    if shell_chrome::pill_button(ui, t!("common.cancel"), false) {
                                        self.modals.pending_switch_game = None;
                                    }
                                    if shell_chrome::resume_button(ui, t!("shell.switch_game"))
                                        .clicked()
                                    {
                                        outcome.switch_game =
                                            self.modals.pending_switch_game.take();
                                    }
                                },
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(t!(
                                                "shell.switch_confirm",
                                                next = req.name,
                                                current = live_game_name
                                            ))
                                            .font(theme::strong(13.0))
                                            .color(TEXT),
                                        )
                                        .wrap(),
                                    );
                                },
                            );
                        })
                });
                let sr = sw_out.response.rect;
                let shi = Rect::from_min_size(
                    sr.min + vec2(theme::R_MD as f32, 1.0),
                    vec2((sr.width() - 2.0 * theme::R_MD as f32).max(0.0), 1.0),
                );
                ui.painter()
                    .rect_filled(shi, 0.5, Color32::from_white_alpha(24));
            }
        });

        ui.add_space(6.0);

        // Full Library grid + elevated right-side Game Details card matching the other tabs.
        let had_stage = self.modals.input_stage.is_some();
        if let Some(key) = self.lib.selected.clone() {
            nav::bridge_horizontal(&ctx, "shell-library", "shell-details");
            let (det_ease, det_slide) = self.details_anim(&ctx);
            let wide = ui.available_width() >= 1120.0;
            egui::Panel::right("embedded-game-details")
                .resizable(false)
                .show_separator_line(false)
                .exact_size(if wide { 424.0 } else { 392.0 })
                .frame(
                    egui::Frame::new()
                        .fill(Color32::TRANSPARENT)
                        .inner_margin(Margin {
                            left: (8 + det_slide).max(0),
                            right: (20 - det_slide).max(0),
                            top: 6,
                            bottom: 14,
                        }),
                )
                .show(ui, |ui| {
                    if det_ease < 1.0 {
                        ui.multiply_opacity(det_ease);
                    }
                    let card_out = egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(
                            theme::SURFACE.r(),
                            theme::SURFACE.g(),
                            theme::SURFACE.b(),
                            248,
                        ))
                        .stroke(egui::Stroke::new(1.0, theme::line_strong()))
                        .corner_radius(egui::CornerRadius::same(14))
                        .shadow(egui::Shadow {
                            offset: [0, 4],
                            blur: 12,
                            spread: 0,
                            color: Color32::from_black_alpha(76),
                        })
                        .inner_margin(Margin::ZERO)
                        .show(ui, |ui| {
                            nav::scope(ui, "shell-details", |ui| self.details(ui, key))
                        });
                    let pr = card_out.response.rect;
                    let phi = Rect::from_min_size(
                        pr.min + vec2(14.0, 1.0),
                        vec2((pr.width() - 28.0).max(0.0), 1.0),
                    );
                    ui.painter()
                        .rect_filled(phi, 0.5, Color32::from_white_alpha(26));
                });
        } else {
            self.lib.details_rect = None;
            self.views.details_anim_at = None;
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(Color32::TRANSPARENT)
                    .inner_margin(Margin {
                        left: 0,
                        right: 16,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
                let p = ui.painter();
                let full = ui.clip_rect();
                fx::light(
                    p,
                    pos2(full.left() + full.width() * 0.3, full.top() - 40.0),
                    vec2(full.width() * 0.6, 260.0),
                    ACCENT.gamma_multiply(0.06),
                );
                nav::scope(ui, "shell-library", |ui| self.library(ui));
            });
        nav::bridge_down(&ctx, "shell-top-bar", "shell-library");

        if let Some(mut stage) = self.modals.input_stage.take() {
            if !had_stage && live_pads.is_empty() && live_kbm.is_empty() {
                // Defer painting by 1 frame so SessionHost sees `input_stage_open() == true`
                // and supplies live InputHub pads/KBM before the dock first appears.
                self.modals.input_stage = Some(stage);
                ctx.request_repaint();
            } else {
                stage.pad_scroll_vel = self.nav.pad_scroll_y;
                let key = stage.game_key.clone();
                let mut o = self.settings.options(&key);
                let count = usize::from(
                    o.players
                        .clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8),
                );
                let names: Vec<String> = (0..count).map(|i| self.player_name(i as u32)).collect();
                let active_pad = live_pads.iter().find(|d| d.active);
                let (closed, changed) = input_stage::show_modal(
                    &ctx, &mut stage, &mut o, &names, live_pads, active_pad, live_kbm,
                );
                if changed {
                    self.settings.games.insert(key, o);
                    self.save_settings();
                }
                if closed {
                    if self.nav.pad_mode || widgets::nav_mode() {
                        self.nav.focus_configure = true;
                    }
                    ctx.request_repaint();
                } else {
                    self.modals.input_stage = Some(stage);
                }
            }
        }
        outcome
    }

    /// Draws the Players configuration sections (rooms, public sessions, invites/voice,
    /// internet toggle, player names) inline inside `ShellUi`'s unified `Players` panel;
    /// returns `(before, after)` `Prefs` whenever any setting changed.
    pub(crate) fn draw_together_embedded_sections(
        &mut self,
        ui: &mut egui::Ui,
    ) -> Option<(store::Prefs, store::Prefs)> {
        let before = self.settings.prefs.clone();
        self.together_embedded_sections(ui);
        (self.settings.prefs != before).then(|| (before, self.settings.prefs.clone()))
    }

    /// Takes any transient snackbar message emitted by embedded `Players` cards so `ShellUi`
    /// can present it with its unified toast pill (preserving full tone & icon semantics).
    pub(crate) fn take_embedded_snack(&mut self) -> Option<(String, SnackTone)> {
        self.modals.snack.take().map(|s| (s.text, s.tone))
    }

    /// Forwards right-stick smooth scroll velocity (`px/s`) from `ShellUi` into the embedded
    /// Library / Settings scroll areas.
    pub(crate) fn set_embedded_pad_scroll(&mut self, vel: f32) {
        self.nav.pad_scroll_y = vel;
    }

    /// Syncs `ShellUi`'s active controller-vs-pointer navigation mode into the embedded `App`.
    pub(crate) fn set_embedded_pad_mode(&mut self, pad_mode: bool) {
        self.nav.pad_mode = pad_mode;
        widgets::set_pad_mode(&self.ctx, pad_mode);
    }

    /// Draws the complete Settings page inside `ShellUi`; returns `(before, after)` `Prefs`
    /// whenever any preference changed so the live session diffs only the edited fields.
    pub(crate) fn draw_settings_embedded(
        &mut self,
        ui: &mut egui::Ui,
    ) -> Option<(store::Prefs, store::Prefs)> {
        let before = self.settings.prefs.clone();
        self.settings_page(ui);
        (self.settings.prefs != before).then(|| (before, self.settings.prefs.clone()))
    }

    /// Arms `first_focus` on the next embedded Play Together / Settings frame so gamepad
    /// navigation lands directly inside the panel rather than the top bar.
    pub(crate) fn request_embedded_focus(&mut self) {
        self.nav.focus_first = true;
    }

    #[cfg(windows)]
    pub(super) fn enable_inprocess_split(&mut self) {
        self.shell.inprocess_split_enabled = true;
    }

    #[cfg(windows)]
    pub(super) fn set_window_chrome(&mut self, custom_chrome: bool, maximized: bool) {
        self.window.custom_chrome = custom_chrome;
        self.window.maximized = maximized;
    }

    #[cfg(windows)]
    pub(super) fn reset_gpu_context(&mut self, ctx: egui::Context) {
        self.ctx = ctx;
        self.icons.icons.clear();
    }

    #[cfg(windows)]
    pub(super) fn has_pending_inprocess_split(&self) -> bool {
        self.shell.pending_inprocess_split.is_some()
    }

    #[cfg(windows)]
    pub(super) fn take_inprocess_split(&mut self) -> Option<(String, String, Vec<String>, u8)> {
        self.shell.pending_inprocess_split.take()
    }

    #[cfg(windows)]
    pub(super) fn on_inprocess_split_ended(
        &mut self,
        key: &str,
        name: &str,
        split_players: u8,
        started_wall: SystemTime,
        run_duration: Duration,
        result: Result<u32, String>,
    ) {
        self.lib.selected = Some(key.to_string());
        self.lib.reload_recent();
        let loaded = Settings::load();
        if !loaded.unread {
            self.settings = loaded.clone();
            self.settings_sync.base = loaded;
            self.settings_sync.seen = store::Settings::modified();
        }
        self.lib.rebuild(&self.settings);
        let (exit_code, stderr, user_closed) = match &result {
            Ok(code) => (Some(*code as i32), String::new(), *code == 0),
            Err(err) => (Some(1), err.clone(), false),
        };
        if let Err(err) = result {
            self.say(t!("snack.didnt_start_split", game = name, why = err), false);
        } else if let Ok(code) = result
            && code != 0
        {
            self.say(
                format!("{name} ({split_players}P) exited with code {code}"),
                false,
            );
        }
        if !key.is_empty() {
            self.diag.results.remove(key);
            self.diag.pending.retain(|d| d.key != key);
            self.analyze_run_end(
                key.to_string(),
                split_players.max(1),
                started_wall,
                run_duration,
                exit_code,
                stderr,
                user_closed,
            );
        }
    }

    #[cfg(windows)]
    pub(super) fn save_window_place(&mut self, place: Option<store::WindowPlace>) {
        let Some(place) = place else { return };
        if self.settings.window != Some(place) {
            self.settings.window = Some(place);
            self.save_settings();
        }
    }
}

impl peerparty_launcher_shell_ui::EmbeddedApp for App {
    fn new_embedded(ctx: egui::Context) -> Self {
        App::new_embedded(ctx)
    }

    fn install_image_loaders(ctx: &egui::Context) {
        crate::ui::covers::install(ctx);
    }

    fn version_tag() -> String {
        crate::update::current_version_tag()
    }

    fn attach_embedded(&mut self, ctx: egui::Context, live_session: bool) {
        App::attach_embedded(self, ctx, live_session);
    }

    fn detach_embedded(&mut self) {
        App::detach_embedded(self);
    }

    fn sync_prefs_from_host(&mut self, prefs: &store::Prefs) {
        App::sync_prefs_from_host(self, prefs);
    }

    fn step_embedded(&mut self, ctx: &egui::Context) -> bool {
        App::step_embedded(self, ctx)
    }

    fn embedded_modal_state(&self) -> peerparty_launcher_shell_ui::EmbeddedModalState {
        peerparty_launcher_shell_ui::EmbeddedModalState {
            modal_open: App::has_embedded_modal(self),
            input_stage_open: App::has_input_stage_open(self),
            input_stage_allows_scroll: App::input_stage_allows_scroll(self),
        }
    }

    fn dismiss_embedded_modal(&mut self) -> bool {
        App::dismiss_embedded_modal(self)
    }

    fn sync_embedded_input(&mut self, input: peerparty_launcher_shell_ui::EmbeddedInput) {
        App::set_embedded_pad_mode(self, input.pad_mode);
        App::set_embedded_pad_scroll(self, input.pad_scroll_y);
    }

    fn embedded_command(&mut self, cmd: peerparty_launcher_shell_ui::EmbeddedCommand) {
        match cmd {
            peerparty_launcher_shell_ui::EmbeddedCommand::FocusLibrarySearch => {
                App::focus_library_search(self);
            }
            peerparty_launcher_shell_ui::EmbeddedCommand::RescanLibrary => {
                App::rescan_embedded(self);
            }
            peerparty_launcher_shell_ui::EmbeddedCommand::RequestFocus => {
                App::request_embedded_focus(self);
            }
            peerparty_launcher_shell_ui::EmbeddedCommand::ClearCachedTextures => {
                App::clear_cached_textures(self);
            }
        }
    }

    fn library_count(&self) -> usize {
        App::library_count(self)
    }

    fn draw_library_embedded(
        &mut self,
        ui: &mut egui::Ui,
        live_game_name: &str,
        live_players: usize,
        live_fps: f32,
        confirm_close: &mut bool,
        live_pads: &[crate::host::pad::DeviceInfo],
        live_kbm: &[crate::host::input_hub::KbmDeviceInfo],
    ) -> EmbeddedLibraryOutcome {
        App::draw_library_embedded(
            self,
            ui,
            live_game_name,
            live_players,
            live_fps,
            confirm_close,
            live_pads,
            live_kbm,
        )
    }

    fn draw_settings_embedded(
        &mut self,
        ui: &mut egui::Ui,
    ) -> Option<(store::Prefs, store::Prefs)> {
        App::draw_settings_embedded(self, ui)
    }

    fn draw_together_embedded_sections(
        &mut self,
        ui: &mut egui::Ui,
    ) -> Option<(store::Prefs, store::Prefs)> {
        App::draw_together_embedded_sections(self, ui)
    }

    fn take_embedded_snack(&mut self) -> Option<(String, SnackTone)> {
        App::take_embedded_snack(self)
    }
}
