//! PeerParty's launcher UI entrypoint and OS/scan/update backend wiring.
//!
//! All desktop and in-game shell panels (`Library`, `Play Together`, `Settings`, `Welcome`,
//! `Input Stage`, `Game Details`, `Saves`, `Updates`) live in `peerparty_shell_ui`.

pub(crate) mod backend_impl;
pub(crate) mod covers;
pub(crate) mod shell_chrome;
#[cfg(windows)]
pub(crate) mod shell_win;
#[cfg(test)]
mod tests;

pub(crate) use backend_impl::backend;
pub use peerparty_rt::store;
pub(crate) use peerparty_shell_ui::IdleShellUi;
#[cfg(windows)]
pub(crate) use peerparty_shell_ui::SwitchGameRequest;
#[cfg(windows)]
pub(crate) use peerparty_shell_ui::desktop::DesktopState;
#[cfg(any(not(windows), test))]
pub use peerparty_shell_ui::desktop::{DEFAULT_WINDOW_SIZE, MIN_WINDOW_SIZE};
pub use peerparty_ui_kit::theme;

#[cfg(not(windows))]
use crate::platform;
#[cfg(any(not(windows), test))]
use eframe::egui;
#[cfg(not(windows))]
use peerparty_rt::t;
#[cfg(not(windows))]
use store::Settings;

/// `after_update`: started by an update (`--updated`), or after PeerParty's files moved
/// (`moved`, `--moved`), while the window before closes.
#[cfg(windows)]
pub fn run(after_update: bool, moved: bool) -> Result<(), shell_win::ShellError> {
    shell_win::run(after_update, moved)
}

#[cfg(any(not(windows), test))]
pub(crate) use peerparty_shell_ui::desktop::{couch_target_ppp, couch_zoom_for_native};

#[cfg(not(windows))]
pub(crate) fn want_couch_fullscreen() -> bool {
    peerparty_rt::shell_state::want_couch_fullscreen()
}

#[cfg(any(not(windows), test))]
fn configure_viewport(
    mut viewport: egui::ViewportBuilder,
    couch: bool,
    saved: Option<store::WindowPlace>,
    on_screen: impl FnOnce(f32, f32, Option<u32>) -> bool,
) -> (egui::ViewportBuilder, bool) {
    let mut centered = true;
    if couch {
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
            viewport = viewport.with_maximized(true);
        }
    }
    (viewport, centered)
}

/// Error returned when the native desktop UI fails to start or run.
#[cfg(not(windows))]
#[derive(Debug, thiserror::Error)]
pub enum UiError {
    /// `eframe` failed to create or run the native window.
    #[error("{0}")]
    Eframe(String),
}

/// `after_update`: started by an update (`--updated`), or after PeerParty's files moved
/// (`moved`, `--moved`), while the window before closes.
#[cfg(not(windows))]
pub fn run(after_update: bool, moved: bool) -> Result<(), UiError> {
    if !platform::first_instance(after_update) {
        return Ok(());
    }
    crate::update::clean_up();
    crate::hooks::clean_up();
    #[cfg(unix)]
    platform::ensure_desktop_entry();
    let settings = Settings::load();
    peerparty_rt::i18n::set(&settings.prefs.language);
    theme::set_effects(settings.prefs.ui.effects);
    let couch = want_couch_fullscreen();
    #[cfg(unix)]
    if couch && std::env::var_os("WINIT_X11_SCALE_FACTOR").is_none() {
        // SAFETY: Called during UI startup before winit initializes or spawns worker threads.
        unsafe { std::env::set_var("WINIT_X11_SCALE_FACTOR", "1") };
    }
    #[cfg(unix)]
    let (screen_w, screen_h, monitor_bounds) = {
        let monitors = crate::backend::linux::display::enumerate_monitors();
        let (w, h) = monitors.first().map_or((1280.0, 800.0), |m| {
            (m.bounds.width as f32, m.bounds.height as f32)
        });
        let bounds: Vec<peerparty_host::MonitorBounds> =
            monitors.into_iter().map(|m| m.bounds).collect();
        (w, h, bounds)
    };
    #[cfg(not(unix))]
    let (screen_w, screen_h) = (1280.0, 800.0);
    let base = egui::ViewportBuilder::default()
        .with_title("PeerParty")
        .with_app_id("peerparty")
        .with_icon(window_icon());
    #[cfg(unix)]
    let (viewport, centered) = configure_viewport(base, couch, settings.window, |x, y, dpi| {
        platform::on_screen(x, y, dpi, &monitor_bounds)
    });
    #[cfg(not(unix))]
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
            let mut shell = IdleShellUi::new_desktop_with(cc.egui_ctx.clone(), settings, backend());
            shell.desktop_mut().set_couch_mode(
                couch,
                screen_w.round() as u32,
                screen_h.round() as u32,
                (native_ppp * 1000.0).round() as u32,
                zoom,
            );
            if moved {
                shell.desktop_mut().say_public(
                    t!(
                        "settings.portable_moved",
                        folder = platform::data_dir().display()
                    ),
                    true,
                );
            }
            Ok(Box::new(shell))
        }),
    )
    .map_err(|e| UiError::Eframe(e.to_string()))
}

#[cfg(not(windows))]
fn window_icon() -> egui::IconData {
    let n = 128;
    egui::IconData {
        rgba: peerparty_rt::icon_art::icon_rgba(n),
        width: n as u32,
        height: n as u32,
    }
}
