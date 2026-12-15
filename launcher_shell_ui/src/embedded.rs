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

/// Snapshot of modal overlays currently open inside the embedded launcher `App`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EmbeddedModalState {
    pub modal_open: bool,
    pub input_stage_open: bool,
    pub input_stage_allows_scroll: bool,
}

/// Controller/navigation input state forwarded from `ShellUi` into the embedded `App`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EmbeddedInput {
    pub pad_mode: bool,
    pub pad_scroll_y: f32,
}

/// Discrete one-shot commands dispatched from `ShellUi` to the embedded `App`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddedCommand {
    FocusLibrarySearch,
    RescanLibrary,
    RequestFocus,
    ClearCachedTextures,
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

/// Narrow interface implemented by the launcher's `App` so `ShellUi` can embed the Library,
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
    fn embedded_modal_state(&self) -> EmbeddedModalState;
    fn dismiss_embedded_modal(&mut self) -> bool;
    fn sync_embedded_input(&mut self, input: EmbeddedInput);
    fn embedded_command(&mut self, cmd: EmbeddedCommand);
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

/// Default no-op [`EmbeddedApp`] used by Idle-mode `ShellUi` and standalone unit tests.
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
    fn embedded_modal_state(&self) -> EmbeddedModalState {
        EmbeddedModalState::default()
    }
    fn dismiss_embedded_modal(&mut self) -> bool {
        false
    }
    fn sync_embedded_input(&mut self, _input: EmbeddedInput) {}
    fn embedded_command(&mut self, _cmd: EmbeddedCommand) {}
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
