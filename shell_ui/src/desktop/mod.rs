//! Desktop & embedded launcher UI panels (`Library`, `Play Together`, `Settings`, `Welcome`,
//! `Input Stage`, `Game Details`, `Saves`, `Updates`), decoupled from `launcher` via
//! [`crate::backend::AppBackend`].

pub use peerparty_ui_kit::{fx, icons, nav, shared, shell_chrome, theme, widgets};

mod actions;
mod actions_helpers;
mod bars;
mod chrome;
mod controller;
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
mod system_checks;
#[cfg(test)]
mod tests;
mod together;
mod together_cards;
mod updates;
mod welcome;
mod welcome_steps;

pub(crate) use actions_helpers::{brand_mark, file_uri, source_name};
pub(crate) use chrome::{first_focus, hover_in};
pub(crate) use icon_loader::*;
pub(crate) use library::state::*;
pub(crate) use session_mgr::*;
pub(crate) use settings_sync::*;
pub(crate) use state::*;

pub(crate) type App = DesktopState;
pub(crate) type View = ShellTab;
pub(crate) use system_checks::*;

use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::time::SystemTime;

use eframe::egui::{self, Color32, Margin, Rect, Sense, pos2, vec2};

use crate::backend::AppBackend;
use crate::types::LibraryPanelOutcome;
use crate::{ShellTab, SnackTone, SwitchGameRequest};
use peerparty_input::input_hub::KbmDeviceInfo;
use peerparty_input::pad::DeviceInfo;
use peerparty_rt::store::{self, Prefs, Settings};
use peerparty_rt::t;
use peerparty_ui_kit::theme::{ACCENT, TEXT};

/// Default non-maximized window size in logical points (fits comfortably at 1280x800).
pub const DEFAULT_WINDOW_SIZE: [f32; 2] = [1080.0, 700.0];

pub const MIN_WINDOW_SIZE: [f32; 2] = [900.0, 560.0];

pub fn couch_physical_width(logical_w: f32, pixels_per_point: f32) -> Option<f32> {
    let phys = logical_w * pixels_per_point;
    (phys.is_finite() && phys >= 320.0).then_some(phys)
}

pub fn couch_physical_size(logical: egui::Rect, pixels_per_point: f32) -> Option<(f32, f32)> {
    let w = couch_physical_width(logical.width(), pixels_per_point)?;
    let h = logical.height() * pixels_per_point;
    (h.is_finite() && h >= 240.0).then_some((w, h))
}

pub use peerparty_rt::shell_state::couch_target_ppp;

pub fn couch_zoom_for_native(target_ppp: f32, native_ppp: f32) -> f32 {
    let native = if native_ppp.is_finite() && native_ppp > 0.05 {
        native_ppp
    } else {
        1.0
    };
    (target_ppp / native).clamp(0.25, 4.0)
}

/// Ownership slot for [`DesktopState`] inside [`crate::ShellUi`].
///
/// Idle mode holds [`DesktopSlot::Owned`]; in-process Windows sessions temporarily borrow a
/// [`DesktopSlot::Shared`] handle so the live desktop state survives across session enter/exit;
/// out-of-process CLI sessions lazily construct [`DesktopSlot::Owned`] on demand.
#[derive(Default)]
pub enum DesktopSlot {
    #[default]
    Empty,
    Owned(Box<DesktopState>),
    Shared(Arc<Mutex<Option<Box<DesktopState>>>>),
}

impl DesktopSlot {
    pub(crate) fn with_ref<R>(&self, f: impl FnOnce(&DesktopState) -> R) -> Option<R> {
        match self {
            DesktopSlot::Empty => None,
            DesktopSlot::Owned(d) => Some(f(d)),
            DesktopSlot::Shared(slot) => slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref()
                .map(f),
        }
    }

    pub(crate) fn with_mut<R>(&mut self, f: impl FnOnce(&mut DesktopState) -> R) -> Option<R> {
        match self {
            DesktopSlot::Empty => None,
            DesktopSlot::Owned(d) => Some(f(d)),
            DesktopSlot::Shared(slot) => slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref_mut()
                .map(f),
        }
    }

    pub(crate) fn ensure_with<R>(
        &mut self,
        ctx: &egui::Context,
        backend: &Arc<dyn AppBackend>,
        f: impl FnOnce(&mut DesktopState) -> R,
    ) -> R {
        match self {
            DesktopSlot::Empty => {
                let mut d = Box::new(DesktopState::new_embedded(ctx.clone(), Arc::clone(backend)));
                let r = f(&mut d);
                *self = DesktopSlot::Owned(d);
                r
            }
            DesktopSlot::Owned(d) => f(d),
            DesktopSlot::Shared(slot) => {
                let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                let d = guard.get_or_insert_with(|| {
                    Box::new(DesktopState::new_embedded(ctx.clone(), Arc::clone(backend)))
                });
                f(d)
            }
        }
    }
}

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
                ctx.request_repaint_after(Duration::from_millis(200))
            }
            _ => {
                self.window.settling = Some((now, Instant::now()));
                ctx.request_repaint_after(Duration::from_millis(700));
            }
        }
    }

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
        self.icons.icons.clear();
    }

    pub fn say_public(&mut self, msg: impl Into<String>, ok: bool) {
        self.say(msg, ok);
    }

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
            widgets::set_nav_mode(true);
        }
    }

    pub fn has_embedded_modal(&self) -> bool {
        self.modals.input_stage.is_some() || self.modals.pending_switch_game.is_some()
    }

    pub fn has_input_stage_open(&self) -> bool {
        self.modals.input_stage.is_some()
    }

    pub fn input_stage_allows_scroll(&self) -> bool {
        self.modals
            .input_stage
            .as_ref()
            .is_some_and(|s| !s.wizard_active())
    }

    #[cfg(windows)]
    pub fn has_modal(&self) -> bool {
        self.modals.welcome.is_some() || self.has_embedded_modal()
    }

    #[cfg(windows)]
    pub fn titlebar_drag_rect(&self) -> Option<Rect> {
        self.window.titlebar_drag_rect
    }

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

    pub fn focus_library_search(&mut self) {
        self.lib.focus_search = true;
    }

    pub fn rescan_embedded(&mut self) {
        if !self.lib.scanning {
            self.rescan();
        }
    }

    pub fn clear_cached_textures(&mut self) {
        self.icons.icons.clear();
    }

    pub fn step_embedded(&mut self, ctx: &egui::Context) -> bool {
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

    pub fn library_count(&self) -> usize {
        self.lib.entries.len()
    }

    #[cfg(windows)]
    pub fn overlay_scale(&self) -> f32 {
        self.settings.prefs.overlay_scale
    }

    pub fn sync_prefs_from_host(&mut self, prefs: &Prefs) {
        if self.settings.prefs != *prefs {
            self.settings.prefs = prefs.clone();
            self.settings_sync.base.prefs = prefs.clone();
            self.settings_sync.seen = store::Settings::modified();
        }
    }

    #[cfg(windows)]
    pub fn queue_inprocess_switch(&mut self, req: SwitchGameRequest) {
        self.lib.selected = Some(req.key.clone());
        if let Some(slot) = req.solo_slot {
            self.play_solo(&req.key, slot);
        } else {
            self.play(&req.key);
        }
    }

    pub fn draw_library_embedded(
        &mut self,
        ui: &mut egui::Ui,
        live_game_name: &str,
        live_players: usize,
        live_fps: f32,
        confirm_close: &mut bool,
        live_pads: &[DeviceInfo],
        live_kbm: &[KbmDeviceInfo],
    ) -> LibraryPanelOutcome {
        if !self.shell.library_scan_started {
            self.shell.library_scan_started = true;
            self.lib.rescan(ui.ctx(), &self.settings, &self.backend);
        }
        let mut outcome = LibraryPanelOutcome::default();
        let ctx = ui.ctx().clone();

        embedded_now_playing_bar(
            ui,
            live_game_name,
            live_players,
            live_fps,
            confirm_close,
            &mut outcome,
        );
        self.embedded_switch_confirm_bar(ui, live_game_name, &mut outcome);
        ui.add_space(6.0);

        let had_stage = self.modals.input_stage.is_some();
        self.embedded_details_drawer(ui, &ctx);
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
        self.embedded_input_stage_modal(&ctx, had_stage, live_pads, live_kbm);
        outcome
    }

    fn embedded_switch_confirm_bar(
        &mut self,
        ui: &mut egui::Ui,
        live_game_name: &str,
        outcome: &mut LibraryPanelOutcome,
    ) {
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
    }

    fn embedded_details_drawer(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if let Some(key) = self.lib.selected.clone() {
            nav::bridge_horizontal(ctx, "shell-library", "shell-details");
            let (det_ease, det_slide) = self.details_anim(ctx);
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
    }

    fn embedded_input_stage_modal(
        &mut self,
        ctx: &egui::Context,
        had_stage: bool,
        live_pads: &[DeviceInfo],
        live_kbm: &[KbmDeviceInfo],
    ) {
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
                let count = usize::from(o.players.clamp(
                    2,
                    peerparty_rt::launch_types::SplitScreen::MAX_INSTANCES as u8,
                ));
                let names: Vec<String> = (0..count).map(|i| self.player_name(i as u32)).collect();
                let active_pad = live_pads.iter().find(|d| d.active);
                let (closed, changed) = input_stage::show_modal(
                    ctx, &mut stage, &mut o, &names, live_pads, active_pad, live_kbm,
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
    }

    pub fn draw_together_embedded_sections(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        let before = self.settings.prefs.clone();
        self.together_embedded_sections(ui);
        (self.settings.prefs != before).then(|| (before, self.settings.prefs.clone()))
    }

    pub fn take_embedded_snack(&mut self) -> Option<(String, SnackTone)> {
        self.modals.snack.take().map(|s| (s.text, s.tone))
    }

    pub fn set_embedded_pad_scroll(&mut self, vel: f32) {
        self.nav.pad_scroll_y = vel;
    }

    pub fn set_embedded_pad_mode(&mut self, pad_mode: bool) {
        self.nav.pad_mode = pad_mode;
        widgets::set_pad_mode(&self.ctx, pad_mode);
    }

    pub fn draw_settings_embedded(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        let before = self.settings.prefs.clone();
        self.settings_page(ui);
        (self.settings.prefs != before).then(|| (before, self.settings.prefs.clone()))
    }

    pub fn request_embedded_focus(&mut self) {
        self.nav.focus_first = true;
    }

    #[cfg(windows)]
    pub fn enable_inprocess_split(&mut self) {
        self.shell.inprocess_split_enabled = true;
    }

    #[cfg(windows)]
    pub fn set_window_chrome(&mut self, custom_chrome: bool, maximized: bool) {
        self.window.custom_chrome = custom_chrome;
        self.window.maximized = maximized;
    }

    #[cfg(windows)]
    pub fn reset_gpu_context(&mut self, ctx: egui::Context) {
        self.ctx = ctx;
        self.icons.icons.clear();
    }

    #[cfg(windows)]
    pub fn has_pending_inprocess_split(&self) -> bool {
        self.shell.pending_inprocess_split.is_some()
    }

    #[cfg(windows)]
    pub fn take_inprocess_split(&mut self) -> Option<(String, String, Vec<String>, u8)> {
        self.shell.pending_inprocess_split.take()
    }

    #[cfg(windows)]
    pub fn on_inprocess_split_ended(
        &mut self,
        key: &str,
        name: &str,
        split_players: u8,
        started_wall: SystemTime,
        run_duration: Duration,
        result: Result<u32, String>,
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
    pub fn save_window_place(&mut self, place: Option<store::WindowPlace>) {
        let Some(place) = place else { return };
        if self.settings.window != Some(place) {
            self.settings.window = Some(place);
            self.save_settings();
        }
    }

    pub(super) fn show_steamos_prompt(&self) -> bool {
        if self.shell.embedded_live_session
            || self.modals.welcome.is_some()
            || self.steamos.install.is_deferred()
        {
            return false;
        }
        if self.steamos.install.is_installing() {
            return true;
        }
        self.backend.steamos_prompt_should_show(
            self.steamos.on_steamos,
            self.steamos.install.is_registered(),
            self.settings.steamos_prompt_dismissed,
            self.settings.steamos_prompt_dismissed_version.as_deref(),
        )
    }

    pub(super) fn start_steamos_install(&mut self) {
        if self.steamos.install.is_installing() {
            return;
        }
        let was_registered = self.steamos.install.is_registered();
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        let backend = Arc::clone(&self.backend);
        self.steamos.install = SteamOsInstall::Installing { rx, was_registered };
        std::thread::spawn(move || {
            let res = backend.steamos_install_self();
            let _ = tx.send(res);
            ctx.request_repaint();
        });
    }

    pub(super) fn poll_steamos_install(&mut self) {
        if let Some(rx) = &self.steamos.syncing {
            match rx.try_recv() {
                Ok(Some(Ok(version))) => {
                    self.steamos.syncing = None;
                    self.say(t!("steamos.auto_updated", version = version), true);
                }
                Ok(Some(Err(err))) => {
                    self.steamos.syncing = None;
                    eprintln!("peerparty: steamos auto-sync failed: {err}");
                }
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.steamos.syncing = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let SteamOsInstall::Installing { rx, was_registered } = &self.steamos.install else {
            return;
        };
        let was_registered = *was_registered;
        match rx.try_recv() {
            Ok(Ok(report)) => {
                self.steamos.install = SteamOsInstall::Registered;
                if self.settings.steamos_prompt_dismissed
                    || self.settings.steamos_prompt_dismissed_version.is_some()
                {
                    self.settings.steamos_prompt_dismissed = false;
                    self.settings.steamos_prompt_dismissed_version = None;
                    self.save_settings();
                }
                if report.profiles_updated > 0 {
                    self.say(t!("steamos.installed_steam"), true);
                } else {
                    self.say(t!("steamos.installed_desktop"), true);
                }
            }
            Ok(Err(err)) => {
                self.steamos.install = if was_registered {
                    SteamOsInstall::Registered
                } else {
                    SteamOsInstall::Unregistered
                };
                self.say(t!("steamos.install_failed", error = err), false);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.steamos.install = if was_registered {
                    SteamOsInstall::Registered
                } else {
                    SteamOsInstall::Unregistered
                };
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
}

fn embedded_now_playing_bar(
    ui: &mut egui::Ui,
    live_game_name: &str,
    live_players: usize,
    live_fps: f32,
    confirm_close: &mut bool,
    outcome: &mut LibraryPanelOutcome,
) {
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
}
