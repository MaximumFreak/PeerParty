//! Desktop & embedded launcher UI panels (`Library`, `Play Together`, `Settings`, `Welcome`,
//! `Input Stage`, `Game Details`, `Saves`, `Updates`), decoupled from `launcher` via
//! [`crate::backend::AppBackend`].

use peerparty_ui_kit::{theme, widgets};

mod actions;
mod actions_helpers;
mod bars;
mod chrome;
mod controller;
mod embedded;
pub use embedded::EmbeddedLibraryArgs;
mod game;
mod icon_loader;
mod input_stage;
mod library;
mod saves;
mod session_mgr;
mod settings;
mod settings_help;
mod settings_sync;
mod state;
mod steamos_ui;
mod system_checks;
#[cfg(test)]
mod tests;
mod together;
mod together_cards;
mod updates;
mod welcome;
mod welcome_steps;

pub(crate) use actions_helpers::{file_uri, source_name};
pub(crate) use icon_loader::{IconDone, IconJob, IconLoader, IconSlot};
pub(crate) use library::state::{LibraryState, rekey_moved};
pub(crate) use session_mgr::{CloseConfirm, PendingStart, START_GUARD, SessionManager};
pub(crate) use settings_sync::SettingsSync;
pub(crate) use state::{
    Action, Category, CompatDone, CompatJob, DangerConfirm, DiagState, InputNav, ModalState,
    PendingDiag, ProgramsState, RootExesState, ShellState, Snack, ViewState, WindowState,
};

#[cfg(all(test, windows))]
pub(crate) use library::state::owner;
#[cfg(test)]
pub(crate) use session_mgr::Session;

/// Takes the focus for the first control of a page when asked.
pub(crate) fn first_focus(r: &egui::Response, flag: &mut bool) {
    if std::mem::take(flag) {
        r.request_focus();
        r.scroll_to_me(Some(egui::Align::Center));
    }
}

/// The pointer, if it's over `rect`.
pub(crate) fn hover_in(ui: &egui::Ui, rect: egui::Rect) -> Option<egui::Pos2> {
    ui.ctx().pointer_hover_pos().filter(|p| rect.contains(*p))
}

pub(crate) type App = DesktopState;
pub(crate) use system_checks::{SteamIdState, SteamOsInstall, SteamOsState, SystemChecks};

use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::time::SystemTime;

use eframe::egui;
#[cfg(windows)]
use eframe::egui::Rect;

use crate::backend::AppBackend;
use crate::types::{SnackTone, SwitchGameRequest};
use peerparty_rt::store::{self, Prefs, Settings};
#[cfg(windows)]
use peerparty_rt::t;

/// Default non-maximized window size in logical points (fits comfortably at 1280x800).
pub const DEFAULT_WINDOW_SIZE: [f32; 2] = [1080.0, 700.0];

/// Minimum window size in logical points.
pub const MIN_WINDOW_SIZE: [f32; 2] = [900.0, 560.0];

/// Returns the finite physical width in pixels if at least 320 px.
pub fn couch_physical_width(logical_w: f32, pixels_per_point: f32) -> Option<f32> {
    let phys = logical_w * pixels_per_point;
    (phys.is_finite() && phys >= 320.0).then_some(phys)
}

/// Returns the finite physical `(width, height)` in pixels if at least 320x240 px.
pub fn couch_physical_size(logical: egui::Rect, pixels_per_point: f32) -> Option<(f32, f32)> {
    let w = couch_physical_width(logical.width(), pixels_per_point)?;
    let h = logical.height() * pixels_per_point;
    (h.is_finite() && h >= 240.0).then_some((w, h))
}

pub use peerparty_rt::shell_state::couch_target_ppp;

/// Computes the clamped egui zoom factor needed to achieve `target_ppp` over `native_ppp`.
pub fn couch_zoom_for_native(target_ppp: f32, native_ppp: f32) -> f32 {
    let native = if native_ppp.is_finite() && native_ppp > 0.05 {
        native_ppp
    } else {
        1.0
    };
    (target_ppp / native).clamp(0.25, 4.0)
}

/// Unified desktop and embedded launcher state.
pub struct DesktopState {
    pub(crate) ctx: egui::Context,
    pub(crate) backend: Arc<dyn AppBackend>,
    pub(crate) settings: Settings,
    pub(crate) settings_sync: SettingsSync,
    pub(crate) lib: LibraryState,
    pub(crate) sessions: SessionManager,
    pub(crate) icons: IconLoader,
    pub(crate) nav: InputNav,
    pub(crate) checks: SystemChecks,
    pub(crate) views: ViewState,
    pub(crate) modals: ModalState,
    /// Play together's state (the code being typed, the blocked players).
    pub(crate) together: together::State,
    /// The Saves card's state.
    pub(crate) saves_view: saves::SavesView,
    pub(crate) diag: DiagState,
    pub(crate) shell: ShellState,
    pub(crate) window: WindowState,
    /// SteamOS / Linux Gaming Mode self-installation prompt and Settings card state.
    pub(crate) steamos: SteamOsState,
}

/// The window's place to remember now, from its viewport: None while minimized,
/// fullscreen, or not yet known. Maximized, it keeps the place it had before (`saved`),
/// to go back to.
fn window_place(
    saved: Option<store::WindowPlace>,
    info: &egui::ViewportInfo,
) -> Option<store::WindowPlace> {
    if info.minimized == Some(true) || info.fullscreen == Some(true) {
        return None;
    }
    let outer = info.outer_rect?;
    let dpi = info
        .native_pixels_per_point
        .filter(|&s| s.is_finite() && s > 0.0)
        .map(|s| ((s * 96.0).round() as u32).clamp(48, 576));
    if info.maximized == Some(true) {
        let before = saved.unwrap_or(store::WindowPlace {
            x: outer.min.x,
            y: outer.min.y,
            w: DEFAULT_WINDOW_SIZE[0],
            h: DEFAULT_WINDOW_SIZE[1],
            maximized: false,
            dpi,
        });
        return Some(store::WindowPlace {
            maximized: true,
            ..before
        });
    }
    let inner = info.inner_rect?;
    Some(store::WindowPlace {
        x: outer.min.x.round(),
        y: outer.min.y.round(),
        w: inner.width().round(),
        h: inner.height().round(),
        maximized: false,
        dpi,
    })
}

/// Error returned when an in-process split-screen session fails to start or exits unexpectedly.
#[cfg(windows)]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InProcessSplitError {
    /// Launching the session failed with a CLI or startup error message.
    #[error("{0}")]
    Launch(String),
    /// The dedicated session thread terminated without reporting an outcome.
    #[error("session thread exited unexpectedly")]
    ThreadExitedUnexpectedly,
}

impl DesktopState {
    /// Saves where the window is once it has stayed there a moment.
    fn remember_window(&mut self, ctx: &egui::Context) {
        #[cfg(not(windows))]
        if self.window.couch_mode {
            self.window.settling = None;
            return;
        }
        let Some(now) = ctx.input(|i| window_place(self.settings.window, i.viewport())) else {
            self.window.settling = None;
            return;
        };
        if Some(now) == self.settings.window {
            self.window.settling = None;
            return;
        }
        match self.window.settling {
            Some((place, since))
                if place == now && since.elapsed() >= Duration::from_millis(600) =>
            {
                self.window.settling = None;
                self.settings.window = Some(now);
                self.save_settings();
            }
            Some((place, _)) if place == now => {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
            _ => {
                self.window.settling = Some((now, Instant::now()));
                ctx.request_repaint_after(Duration::from_millis(700));
            }
        }
    }

    /// Creates a new desktop launcher state with initial library scanning enabled.
    pub fn new(ctx: egui::Context, settings: Settings, backend: Arc<dyn AppBackend>) -> Self {
        Self::with(ctx, settings, true, backend)
    }

    /// The window's state; `scan` looks for installed games (tests show their own).
    pub fn with(
        ctx: egui::Context,
        settings: Settings,
        scan: bool,
        backend: Arc<dyn AppBackend>,
    ) -> Self {
        let welcome =
            (!settings.onboarded).then(|| welcome::Welcome::new(&settings.prefs, &*backend));
        let suspend_secs = backend.linux_suspend_secs();
        let lib = LibraryState::new(&ctx, settings.folders.clone(), scan, &backend);
        let steamos = SteamOsState::detect(scan, &ctx, &backend);
        let settings_sync = SettingsSync::new(settings.clone(), ctx.clone());
        let mut app = Self {
            nav: InputNav::start(ctx.clone()),
            icons: IconLoader::start(ctx.clone(), Arc::clone(&backend)),
            sessions: SessionManager::new(),
            checks: SystemChecks::new(scan),
            lib,
            ctx,
            backend,
            settings,
            settings_sync,
            views: ViewState::default(),
            modals: ModalState {
                welcome,
                ..ModalState::default()
            },
            together: together::State::default(),
            saves_view: saves::SavesView::default(),
            diag: DiagState::default(),
            shell: ShellState::new(scan),
            window: WindowState::new(suspend_secs),
            steamos,
        };
        app.rebuild();
        app
    }

    /// Creates a lightweight embedded `DesktopState` for CLI-launched split-screen sessions
    /// (skips the welcome modal and defers library disk scanning until the user opens Library).
    pub fn new_embedded(ctx: egui::Context, backend: Arc<dyn AppBackend>) -> Self {
        let settings = Settings::load();
        let mut app = Self::with(ctx, settings, false, backend);
        app.modals.welcome = None;
        app.shell.embedded_live_session = true;
        app.shell.library_scan_started = false;
        app
    }

    /// Rebinds this `DesktopState` to `ShellUi`'s `egui::Context` when entering an in-game session.
    pub fn attach_embedded(&mut self, ctx: egui::Context, live_session: bool) {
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

    /// Detaches from an in-game session so the `DesktopState` can cleanly return to the desktop shell.
    pub fn detach_embedded(&mut self) {
        self.shell.embedded_live_session = false;
        self.modals.pending_switch_game = None;
        self.nav.focus_configure = false;
        self.icons.clear();
    }

    /// Shows a brief status notification using the launcher snackbar.
    pub fn say_public(&mut self, msg: impl Into<String>, ok: bool) {
        self.say(msg, ok);
    }

    /// Updates couch-mode scaling state and enables controller navigation when active.
    pub fn set_couch_mode(&mut self, couch: bool, w: u32, h: u32, native_milli: u32, zoom: f32) {
        #[cfg(not(windows))]
        {
            self.window.couch_mode = couch;
            self.window.last_couch_phys_w = w;
            self.window.last_couch_phys_h = h;
            self.window.last_couch_native_milli = native_milli;
            self.window.last_couch_zoom = zoom;
        }
        #[cfg(windows)]
        let _ = (w, h, native_milli, zoom);
        if couch || self.steamos.on_steamos {
            self.nav.pad_mode = true;
            widgets::set_nav_mode(&self.ctx, true);
        }
    }

    /// Returns `true` if an embedded modal (Input Stage or game switch) is open.
    pub fn has_embedded_modal(&self) -> bool {
        self.modals.input_stage.is_some() || self.modals.pending_switch_game.is_some()
    }

    /// Returns `true` if the Input Stage modal is currently open.
    pub fn has_input_stage_open(&self) -> bool {
        self.modals.input_stage.is_some()
    }

    /// Returns `true` if the open Input Stage modal permits right-stick scrolling.
    pub fn input_stage_allows_scroll(&self) -> bool {
        self.modals
            .input_stage
            .as_ref()
            .is_some_and(|s| !s.wizard_active())
    }

    /// Returns `true` if any launcher modal (including welcome) is open.
    #[cfg(windows)]
    pub fn has_modal(&self) -> bool {
        self.modals.welcome.is_some() || self.has_embedded_modal()
    }

    /// Returns the draggable title-bar rectangle for custom window chrome.
    #[cfg(windows)]
    pub fn titlebar_drag_rect(&self) -> Option<Rect> {
        self.window.titlebar_drag_rect
    }

    /// Steps/dismisses the active embedded modal and returns `true` if handled.
    pub fn dismiss_embedded_modal(&mut self) -> bool {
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

    /// Requests focus on the library search input on the next frame.
    pub fn focus_library_search(&mut self) {
        self.lib.focus_search = true;
    }

    /// Triggers a library rescan when embedded if one is not already running.
    pub fn rescan_embedded(&mut self) {
        if !self.lib.scanning {
            self.rescan();
        }
    }

    /// Clears cached icon/artwork GPU textures.
    pub fn clear_cached_textures(&mut self) {
        self.icons.clear();
    }

    /// Advances background polling for embedded mode and returns `true` if UI state changed.
    pub fn step_embedded(&mut self, ctx: &egui::Context) -> bool {
        let before_entries = self.lib.entries.len();
        let before_scanning = self.lib.scanning;
        let before_snack = self.modals.snack.as_ref().map(|s| s.at);
        let before_saves_loading = self.saves_view.is_loading();
        let before_root_exes_loading = matches!(self.lib.root_exes, RootExesState::Loading(..));
        let before_programs_loading = matches!(self.lib.programs, ProgramsState::Loading(..));
        let before_input_stage = self.modals.input_stage.is_some();
        let done = self.lib.poll_scan(&self.settings);
        if done {
            self.rekey_moved_games();
        }
        let icons_arrived = self.icons.poll(ctx);
        let async_done = self.lib.poll_game_scans() | self.saves_view.poll();
        self.updates_tick(ctx);
        self.tick();
        let update_busy = self.backend.update_busy();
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
        let snack_animating = self.modals.snack.as_ref().is_some_and(|s| {
            let age = s.at.elapsed();
            let Some(lasts) = s.lasts() else {
                // Persistent error snack: animate only the 180 ms fade-in.
                return theme::effects() && age < Duration::from_millis(180);
            };
            if age >= lasts {
                return true;
            }
            let left = lasts.saturating_sub(age);
            let fade_in = theme::effects() && age < Duration::from_millis(180);
            let fade_out = theme::effects() && left < Duration::from_millis(300);
            if fade_in || fade_out {
                true
            } else {
                // Static middle of toast: wake right when fade-out (or expiry) begins.
                let wake_in = if theme::effects() {
                    left.saturating_sub(Duration::from_millis(300))
                } else {
                    left
                };
                ctx.request_repaint_after(wake_in);
                false
            }
        });
        let after_snack = self.modals.snack.as_ref().map(|s| s.at);
        done || icons_arrived
            || async_done
            || update_changed
            || steam_id_pending
            || self.saves_view.is_loading() != before_saves_loading
            || matches!(self.lib.root_exes, RootExesState::Loading(..)) != before_root_exes_loading
            || matches!(self.lib.programs, ProgramsState::Loading(..)) != before_programs_loading
            || self.views.settings_tab_anim_at.is_some()
            || self.views.details_anim_at.is_some()
            || self.lib.entries.len() != before_entries
            || self.lib.scanning != before_scanning
            || after_snack != before_snack
            || snack_animating
            || self.modals.input_stage.is_some() != before_input_stage
            || self
                .modals
                .input_stage
                .as_ref()
                .is_some_and(|s| s.is_closing())
            || self.checks.fixing.is_some()
            || self.checks.inviting.is_some()
            || !self.diag.pending.is_empty()
            || self.nav.recording.is_some()
            || self.nav.binding_input.is_some()
    }

    /// Returns the number of games discovered in the library.
    pub fn library_count(&self) -> usize {
        self.lib.entries.len()
    }

    /// Returns the configured overlay scale factor.
    #[cfg(windows)]
    pub fn overlay_scale(&self) -> f32 {
        self.settings.prefs.overlay_scale
    }

    /// Updates local preferences from the session host snapshot.
    pub fn sync_prefs_from_host(&mut self, prefs: &Prefs) {
        if self.settings.prefs != *prefs {
            self.settings.prefs = prefs.clone();
            self.settings_sync.base.prefs = prefs.clone();
            self.settings_sync.seen = store::Settings::modified();
        }
    }

    /// Queues an in-process game switch request from the embedded Library.
    #[cfg(windows)]
    pub fn queue_inprocess_switch(&mut self, req: SwitchGameRequest) {
        self.lib.selected = Some(req.key.clone());
        if let Some(slot) = req.solo_slot {
            self.play_solo(&req.key, slot);
        } else {
            self.play(&req.key);
        }
    }

    /// Renders embedded Play Together sections and returns `(before, after)` if preferences changed.
    pub fn draw_together_embedded_sections(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        let before = self.settings.prefs.clone();
        self.together_embedded_sections(ui);
        (self.settings.prefs != before).then(|| (before, self.settings.prefs.clone()))
    }

    /// Consumes any pending snackbar notification produced while embedded.
    pub fn take_embedded_snack(&mut self) -> Option<(String, SnackTone)> {
        self.modals.snack.take().map(|s| (s.text, s.tone))
    }

    /// Updates the right-stick vertical scroll velocity for embedded views.
    pub fn set_embedded_pad_scroll(&mut self, vel: f32) {
        self.nav.pad_scroll_y = vel;
    }

    /// Updates whether controller navigation mode is active for embedded views.
    pub fn set_embedded_pad_mode(&mut self, pad_mode: bool) {
        self.nav.pad_mode = pad_mode;
        widgets::set_pad_mode(&self.ctx, pad_mode);
    }

    /// Renders the embedded Settings panel and returns `(before, after)` if preferences changed.
    pub fn draw_settings_embedded(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        let before = self.settings.prefs.clone();
        self.settings_page(ui);
        (self.settings.prefs != before).then(|| (before, self.settings.prefs.clone()))
    }

    /// Requests focus on the first control in the embedded panel on the next frame.
    pub fn request_embedded_focus(&mut self) {
        self.nav.focus_first = true;
    }

    /// Enables in-process split-screen launches on Windows.
    #[cfg(windows)]
    pub fn enable_inprocess_split(&mut self) {
        self.shell.inprocess_split_enabled = true;
    }

    /// Updates custom chrome and maximized flags for the desktop window.
    #[cfg(windows)]
    pub fn set_window_chrome(&mut self, custom_chrome: bool, maximized: bool) {
        self.window.custom_chrome = custom_chrome;
        self.window.maximized = maximized;
    }

    /// Rebinds the desktop state to a recreated `egui::Context` and clears GPU texture caches.
    #[cfg(windows)]
    pub fn reset_gpu_context(&mut self, ctx: egui::Context) {
        self.ctx = ctx;
        self.icons.icons.clear();
    }

    /// Returns `true` if an in-process split-screen launch is queued.
    #[cfg(windows)]
    pub fn has_pending_inprocess_split(&self) -> bool {
        self.shell.pending_inprocess_split.is_some()
    }

    /// Takes the queued in-process split-screen launch request, if any.
    #[cfg(windows)]
    pub fn take_inprocess_split(&mut self) -> Option<(String, String, Vec<String>, u8)> {
        self.shell.pending_inprocess_split.take()
    }

    /// Records the outcome of a finished in-process split-screen session and triggers diagnostics.
    #[cfg(windows)]
    pub fn on_inprocess_split_ended(
        &mut self,
        key: &str,
        name: &str,
        split_players: u8,
        started_wall: SystemTime,
        run_duration: Duration,
        result: Result<u32, InProcessSplitError>,
    ) {
        if !key.is_empty() {
            self.lib.selected = Some(key.to_string());
        }
        self.lib.reload_recent();
        let loaded = Settings::load();
        let modified = store::Settings::modified();
        if self
            .settings_sync
            .sync_after_inprocess_session(&mut self.settings, loaded, modified)
        {
            self.save_settings();
        }
        self.lib.rebuild(&self.settings);
        let (exit_code, stderr, user_closed) = match &result {
            Ok(code) => (Some(*code as i32), String::new(), *code == 0),
            Err(err) => (Some(1), err.to_string(), false),
        };
        if let Err(err) = result {
            self.say(t!("snack.didnt_start_split", game = name, why = err), false);
        } else if let Ok(code) = result
            && code != 0
        {
            self.say(
                t!(
                    "snack.exited_with_code",
                    name = name,
                    players = split_players,
                    code = code
                ),
                false,
            );
        }
        if !key.is_empty() {
            self.diag.results.remove(key);
            self.diag.pending.retain(|d| d.key != key);
            self.analyze_run_end(actions::AnalyzeRunEndArgs {
                key: key.to_string(),
                players: split_players.max(1),
                started_wall,
                run_duration,
                exit_code,
                stderr,
                user_closed,
            });
        }
    }

    /// Persists the provided window placement if it differs from the saved value.
    #[cfg(windows)]
    pub fn save_window_place(&mut self, place: Option<store::WindowPlace>) {
        let Some(place) = place else { return };
        if self.settings.window != Some(place) {
            self.settings.window = Some(place);
            self.save_settings();
        }
    }
}
