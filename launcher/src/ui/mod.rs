//! PeerParty's launcher window, shown when peerparty.exe starts with no arguments: finds
//! the games installed on this PC (Steam, Epic, GOG, Xbox, the player's game folders,
//! programs they add, recent launches) and starts each through peerparty.exe itself,
//! with a command line.
//!
//! Three places, from the sidebar: the **Library** (pick a game, press Play; its panel
//! holds what's particular to it), **Play together** (who can join: people on this
//! network always, friends with a room code, anyone online) and **Settings** (the
//! overlay, the library's folders, languages, and everything advanced). A first run
//! opens a short setup over the library.
//!
//! Mouse, keyboard and controller all work everywhere: the controller's d-pad walks
//! the game grid, and elsewhere turns into the arrow keys, A into Enter, so it reaches
//! every control egui can focus.
//!
//! The window costs nothing while it waits: it draws only when something changes (no
//! timers while idle; controllers are read on their own thread, only while the window
//! is in front), it minimizes once a game starts (by default), and while a game it
//! started runs with the window behind, the process drops to background priority.

pub(crate) use peerparty_launcher_scan::compat;
pub use peerparty_launcher_ui_kit::fx;
mod game;
pub use peerparty_launcher_ui_kit::icons;
pub(crate) mod covers;
pub(crate) mod input_stage;
mod library;
pub use peerparty_launcher_scan::mainexe;
pub use peerparty_launcher_scan::scan;
pub(crate) use peerparty_launcher_ui_kit::nav;
pub mod settings;
pub use peerparty_launcher_ui_kit::shared;
mod saves;
pub(crate) mod shell_chrome;
#[cfg(windows)]
pub(crate) mod shell_win;
pub use peerparty_launcher_rt::store;
pub use peerparty_launcher_ui_kit::theme;
mod together;
mod updates;
mod welcome;
pub(crate) use peerparty_launcher_ui_kit::widgets;

mod app_actions;
mod app_chrome;
mod app_embedded;
mod icon_loader;
mod session_mgr;
mod settings_sync;
mod state;
mod system_checks;
#[cfg(test)]
mod tests;

pub(crate) use app_actions::{brand_mark, file_uri, source_name};
pub(crate) use app_chrome::{first_focus, hover_in};
pub(crate) use peerparty_launcher_shell_ui::{
    EmbeddedLibraryOutcome, SnackTone, SwitchGameRequest,
};

use icon_loader::*;
use library::state::*;
use session_mgr::*;
use settings_sync::*;
use state::*;
use system_checks::*;

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use eframe::egui;

#[cfg(not(windows))]
use crate::platform;
use crate::t;
use store::Settings;

/// `after_update`: started by an update (`--updated`), or after PeerParty's files moved
/// (`moved`, `--moved`), while the window before closes.
#[cfg(windows)]
pub fn run(after_update: bool, moved: bool) -> Result<(), String> {
    shell_win::run(after_update, moved)
}

/// Computes the physical viewport width in pixels from egui's logical content width and
/// `pixels_per_point`, invariant to `zoom_factor` so dynamic dock/undock scaling
/// never oscillates.
#[cfg(any(not(windows), test))]
pub(crate) fn couch_physical_width(logical_w: f32, pixels_per_point: f32) -> Option<f32> {
    let phys = logical_w * pixels_per_point;
    (phys.is_finite() && phys >= 320.0).then_some(phys)
}

/// Computes the physical viewport `(width, height)` in pixels from egui's logical content
/// rect and `pixels_per_point`, invariant to `zoom_factor`.
#[cfg(any(not(windows), test))]
pub(crate) fn couch_physical_size(
    logical: egui::Rect,
    pixels_per_point: f32,
) -> Option<(f32, f32)> {
    let w = couch_physical_width(logical.width(), pixels_per_point)?;
    let h = logical.height() * pixels_per_point;
    (h.is_finite() && h >= 240.0).then_some((w, h))
}

/// Computes the target `pixels_per_point` for handheld / 10-foot couch sessions on a
/// display of `physical_w x physical_h` physical pixels.
///
/// Honors an explicit `PEERPARTY_UI_SCALE` override (`0.5..=3.0`). Otherwise chooses a
/// crisp 10-foot scale (`1.0` at 720p/800p handheld so the entire library + details drawer
/// fits comfortably at 1:1 native pixels, `1.2` at 1080p, `1.4` at 1440p, `2.0` at 4K)
/// and clamps so the logical viewport never shrinks below `1100x640` points.
#[cfg(any(not(windows), test))]
pub(crate) use peerparty_launcher_rt::shell_state::couch_target_ppp;

/// Converts a desired absolute `target_ppp` into the `egui` `zoom_factor` needed to cancel
/// out `native_ppp` (preventing double-scaling when XWayland/Gamescope EDID physical-mm
/// heuristics report `native_ppp >= 2.0`).
#[cfg(any(not(windows), test))]
pub(crate) fn couch_zoom_for_native(target_ppp: f32, native_ppp: f32) -> f32 {
    let native = if native_ppp.is_finite() && native_ppp > 0.05 {
        native_ppp
    } else {
        1.0
    };
    (target_ppp / native).clamp(0.25, 4.0)
}

/// Legacy width-only wrapper retained for tests; assumes 16:10 height when height isn't passed.
#[cfg(test)]
pub(crate) fn handheld_zoom_for(couch: bool, physical_w: f32, env_override: Option<&str>) -> f32 {
    couch_target_ppp(couch, physical_w, physical_w * 0.625, env_override)
}

#[cfg(not(windows))]
pub(crate) fn want_couch_fullscreen() -> bool {
    peerparty_launcher_rt::shell_state::want_couch_fullscreen()
}

/// Minimum logical-point pointer travel required to leave controller mode, ignoring
/// synthetic initial `PointerMoved` events (winit/XWayland/Gamescope) and trackpad jitter.
#[cfg(test)]
pub(crate) use peerparty_launcher_ui_kit::shared::POINTER_EXIT_PAD_DIST;

/// Default non-maximized window size in logical points (fits comfortably at 1280x800).
const DEFAULT_WINDOW_SIZE: [f32; 2] = [1080.0, 700.0];

#[cfg(any(not(windows), test))]
const MIN_WINDOW_SIZE: [f32; 2] = [900.0, 560.0];

#[cfg(any(not(windows), test))]
fn configure_viewport(
    mut viewport: egui::ViewportBuilder,
    couch: bool,
    saved: Option<store::WindowPlace>,
    on_screen: impl FnOnce(f32, f32, Option<u32>) -> bool,
) -> (egui::ViewportBuilder, bool) {
    let mut centered = true;
    if couch {
        // Under Gamescope / SteamOS Game Mode, omit the large desktop minimum size so
        // winit never publishes an oversized X11 PMinSize (which causes Gamescope to
        // allocate a cropped/zoomed surface when native DPI heuristics exceed 1.0).
        viewport = viewport
            .with_inner_size(DEFAULT_WINDOW_SIZE)
            .with_min_inner_size([320.0, 240.0])
            .with_fullscreen(true)
            .with_decorations(false);
    } else {
        viewport = viewport
            .with_inner_size(DEFAULT_WINDOW_SIZE)
            .with_min_inner_size(MIN_WINDOW_SIZE);
        if let Some(w) = saved {
            viewport = viewport
                .with_inner_size([w.w.max(MIN_WINDOW_SIZE[0]), w.h.max(MIN_WINDOW_SIZE[1])])
                .with_maximized(w.maximized);
            // Its title bar has to be reachable: a monitor it was on may be gone.
            if on_screen(w.x + w.w / 2.0, w.y + 12.0, w.dpi) {
                viewport = viewport.with_position([w.x, w.y]);
                centered = false;
            } else {
                eprintln!(
                    "peerparty: window: its last place ({}, {}) isn't on a screen now: centred",
                    w.x, w.y
                );
            }
        } else {
            // First run: open maximized while keeping the 1080x700 fallback size for restore.
            viewport = viewport.with_maximized(true);
        }
    }
    (viewport, centered)
}

/// `after_update`: started by an update (`--updated`), or after PeerParty's files moved
/// (`moved`, `--moved`), while the window before closes.
#[cfg(not(windows))]
pub fn run(after_update: bool, moved: bool) -> Result<(), String> {
    if !platform::first_launcher(after_update) {
        return Ok(());
    }
    #[cfg(unix)]
    platform::ensure_desktop_entry();
    let settings = Settings::load();
    crate::i18n::set(&settings.prefs.language);
    theme::set_effects(settings.prefs.effects);
    let couch = want_couch_fullscreen();
    // Under Gamescope XWayland, `Xft.dpi` is unset and winit falls back to XRandR EDID
    // physical millimeters (producing 2.0x on Steam Deck and 3.0x-6.0x on TVs with stub
    // EDID dimensions). Pin winit's X11 scale factor to 1.0 before any threads start so
    // `couch_target_ppp` controls effective UI scale cleanly without double-scaling.
    #[cfg(unix)]
    if couch && std::env::var_os("WINIT_X11_SCALE_FACTOR").is_none() {
        unsafe { std::env::set_var("WINIT_X11_SCALE_FACTOR", "1") };
    }
    let base = egui::ViewportBuilder::default()
        .with_title("PeerParty")
        .with_app_id("peerparty")
        .with_icon(window_icon());
    let (viewport, centered) =
        configure_viewport(base, couch, settings.window, platform::on_screen);
    let options = eframe::NativeOptions {
        viewport,
        centered,
        ..Default::default()
    };
    eframe::run_native(
        "peerparty",
        options,
        Box::new(move |cc| {
            covers::install(&cc.egui_ctx);
            theme::install_fonts(&cc.egui_ctx);
            theme::apply(&cc.egui_ctx);
            #[cfg(unix)]
            let (screen_w, screen_h) = crate::backend::linux::display::enumerate_monitors()
                .first()
                .map_or((1280.0, 800.0), |m| (m.bounds.width as f32, m.bounds.height as f32));
            #[cfg(not(unix))]
            let (screen_w, screen_h) = (1280.0, 800.0);
            let env_scale = std::env::var(peerparty_protocol::env::UI_SCALE).ok();
            let native_ppp = cc.egui_ctx.native_pixels_per_point().unwrap_or(1.0);
            let target_ppp = couch_target_ppp(couch, screen_w, screen_h, env_scale.as_deref());
            let zoom = if couch || env_scale.is_some() {
                couch_zoom_for_native(target_ppp, native_ppp)
            } else {
                1.0
            };
            if (zoom - 1.0).abs() > 0.001 {
                cc.egui_ctx.set_zoom_factor(zoom);
            }
            if couch {
                eprintln!(
                    "peerparty: ui: couch scale init phys={}x{} native_ppp={native_ppp:.2} target_ppp={target_ppp:.2} zoom={zoom:.3}",
                    screen_w.round() as u32,
                    screen_h.round() as u32,
                );
            }
            let mut app = App::new(cc.egui_ctx.clone(), settings);
            app.window.couch_mode = couch;
            app.window.last_couch_phys_w = screen_w.round() as u32;
            app.window.last_couch_phys_h = screen_h.round() as u32;
            app.window.last_couch_native_milli = (native_ppp * 1000.0).round() as u32;
            app.window.last_couch_zoom = zoom;
            if couch || app.steamos.on_steamos {
                app.nav.pad_mode = true;
                widgets::set_nav_mode(true);
            }
            if moved {
                app.say(t!("settings.portable_moved", folder = platform::data_dir().display()), true);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}

/// Three linked nodes on a rounded tile: a party of peers (`icon_art`, which the exe's
/// icon is drawn from too).
#[cfg(not(windows))]
fn window_icon() -> egui::IconData {
    let n = 128;
    egui::IconData {
        rgba: crate::icon_art::icon_rgba(n),
        width: n as u32,
        height: n as u32,
    }
}

pub(crate) struct App {
    ctx: egui::Context,
    settings: Settings,
    settings_sync: SettingsSync,
    lib: LibraryState,
    sessions: SessionManager,
    icons: IconLoader,
    nav: InputNav,
    checks: SystemChecks,
    views: ViewState,
    modals: ModalState,
    /// Play together's state (the code being typed, the blocked players).
    together: together::State,
    /// The Saves card's state.
    saves_view: saves::SavesView,
    diag: DiagState,
    shell: ShellState,
    pub(crate) idle_shell: peerparty_launcher_shell_ui::IdleShellUi,
    window: WindowState,
    /// SteamOS / Linux Gaming Mode self-installation prompt and Settings card state.
    pub(super) steamos: SteamOsState,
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

impl App {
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

    fn new(ctx: egui::Context, settings: Settings) -> App {
        Self::with(ctx, settings, true)
    }

    /// The window's state; `scan` looks for installed games (tests show their own).
    fn with(ctx: egui::Context, settings: Settings, scan: bool) -> App {
        let welcome = (!settings.onboarded).then(|| welcome::Welcome::new(&settings.prefs));
        let lib = LibraryState::new(&ctx, settings.folders.clone(), scan);
        let steamos = SteamOsState::detect(scan, &ctx);
        let settings_sync = SettingsSync::new(settings.clone(), ctx.clone());
        let mut app = App {
            nav: InputNav::start(ctx.clone()),
            icons: IconLoader::start(ctx.clone()),
            sessions: SessionManager::new(),
            checks: SystemChecks::new(scan),
            lib,
            ctx,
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
            idle_shell: peerparty_launcher_shell_ui::IdleShellUi::new_desktop(),
            window: WindowState::new(),
            steamos,
        };
        app.rebuild();
        app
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
        let dismissed = crate::steamos::is_prompt_dismissed(
            self.settings.steamos_prompt_dismissed,
            self.settings.steamos_prompt_dismissed_version.as_deref(),
            &crate::steamos::current_build_id(),
        );
        crate::steamos::prompt_decision(
            self.steamos.on_steamos,
            self.steamos.install.is_registered(),
            dismissed,
        ) == crate::steamos::PromptDecision::Show
    }

    pub(super) fn start_steamos_install(&mut self) {
        if self.steamos.install.is_installing() {
            return;
        }
        let was_registered = self.steamos.install.is_registered();
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        self.steamos.install = SteamOsInstall::Installing { rx, was_registered };
        std::thread::spawn(move || {
            let res = crate::steamos::install_self();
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
