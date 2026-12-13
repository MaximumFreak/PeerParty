//! Trait boundary and shared DTOs connecting `ShellUi` to the launcher's embedded `App`
//! (Library, Play Together, and Settings) without introducing a circular crate dependency.

use eframe::egui;
use peerparty_launcher_input::input_hub::KbmDeviceInfo;
use peerparty_launcher_input::pad::DeviceInfo;
use peerparty_launcher_rt::store::Prefs;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SnackTone {
    Ok,
    Error,
    PadConnected,
    PadDisconnected,
}

impl SnackTone {
    pub fn is_error(self) -> bool {
        matches!(self, SnackTone::Error)
    }
}

#[derive(Clone, Debug)]
pub struct SwitchGameRequest {
    pub key: String,
    pub name: String,
    pub args: Vec<String>,
    pub split_players: u8,
}

#[derive(Default)]
pub struct EmbeddedLibraryOutcome {
    pub resume: bool,
    pub close_session: bool,
    pub switch_game: Option<SwitchGameRequest>,
}

/// Interface implemented by the launcher's `App` so `ShellUi` can embed the Library,
/// Play Together, and Settings panels without depending on the `launcher` binary crate.
pub trait EmbeddedApp {
    fn new_embedded(ctx: egui::Context) -> Self;

    fn install_image_loaders(_ctx: &egui::Context) {}

    fn version_tag() -> String {
        format!("v{}", env!("CARGO_PKG_VERSION"))
    }

    fn attach_embedded(&mut self, ctx: egui::Context, live_session: bool);
    fn detach_embedded(&mut self);
    fn sync_prefs_from_host(&mut self, prefs: &Prefs);
    fn step_embedded(&mut self, ctx: &egui::Context) -> bool;
    fn has_embedded_modal(&self) -> bool;
    fn dismiss_embedded_modal(&mut self) -> bool;
    fn has_input_stage_open(&self) -> bool;
    fn input_stage_allows_scroll(&self) -> bool;
    fn set_embedded_pad_mode(&mut self, pad_mode: bool);
    fn set_embedded_pad_scroll(&mut self, vel: f32);
    fn focus_library_search(&mut self);
    fn rescan_embedded(&mut self);
    fn request_embedded_focus(&mut self);
    fn clear_cached_textures(&mut self);
    fn library_count(&self) -> usize;

    #[allow(clippy::too_many_arguments)]
    fn draw_library_embedded(
        &mut self,
        ui: &mut egui::Ui,
        live_game_name: &str,
        live_players: usize,
        live_fps: f32,
        confirm_close: &mut bool,
        live_pads: &[DeviceInfo],
        live_kbm: &[KbmDeviceInfo],
    ) -> EmbeddedLibraryOutcome;

    fn draw_settings_embedded(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)>;
    fn draw_together_embedded_sections(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)>;
    fn take_embedded_snack(&mut self) -> Option<(String, SnackTone)>;
}

/// Default no-op [`EmbeddedApp`] used by standalone `ShellUi` unit tests.
#[derive(Default)]
pub struct NoopEmbeddedApp;

impl EmbeddedApp for NoopEmbeddedApp {
    fn new_embedded(_ctx: egui::Context) -> Self {
        NoopEmbeddedApp
    }

    fn attach_embedded(&mut self, _ctx: egui::Context, _live_session: bool) {}
    fn detach_embedded(&mut self) {}
    fn sync_prefs_from_host(&mut self, _prefs: &Prefs) {}
    fn step_embedded(&mut self, _ctx: &egui::Context) -> bool {
        false
    }
    fn has_embedded_modal(&self) -> bool {
        false
    }
    fn dismiss_embedded_modal(&mut self) -> bool {
        false
    }
    fn has_input_stage_open(&self) -> bool {
        false
    }
    fn input_stage_allows_scroll(&self) -> bool {
        false
    }
    fn set_embedded_pad_mode(&mut self, _pad_mode: bool) {}
    fn set_embedded_pad_scroll(&mut self, _vel: f32) {}
    fn focus_library_search(&mut self) {}
    fn rescan_embedded(&mut self) {}
    fn request_embedded_focus(&mut self) {}
    fn clear_cached_textures(&mut self) {}
    fn library_count(&self) -> usize {
        0
    }
    fn draw_library_embedded(
        &mut self,
        _ui: &mut egui::Ui,
        _live_game_name: &str,
        _live_players: usize,
        _live_fps: f32,
        _confirm_close: &mut bool,
        _live_pads: &[DeviceInfo],
        _live_kbm: &[KbmDeviceInfo],
    ) -> EmbeddedLibraryOutcome {
        EmbeddedLibraryOutcome::default()
    }
    fn draw_settings_embedded(&mut self, _ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        None
    }
    fn draw_together_embedded_sections(&mut self, _ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        None
    }
    fn take_embedded_snack(&mut self) -> Option<(String, SnackTone)> {
        None
    }
}
