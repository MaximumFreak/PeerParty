//! Type-erased bridge between `peerparty_launcher_host` and the launcher binary's
//! `ui::App` implementation of `peerparty_launcher_shell_ui::EmbeddedApp`.
//!
//! Keeps `SessionHost` and `STASHED_APP` non-generic while avoiding a circular dependency
//! from `launcher_host` back to `launcher`.

#[cfg(windows)]
use std::any::Any;
use std::sync::OnceLock;

use eframe::egui;
use peerparty_launcher_input::input_hub::KbmDeviceInfo;
use peerparty_launcher_input::pad::DeviceInfo;
use peerparty_launcher_rt::store::Prefs;
use peerparty_launcher_shell_ui::{
    EmbeddedApp, EmbeddedLibraryOutcome, NoopEmbeddedApp, SnackTone,
};

trait EmbeddedAppObject: Send + 'static {
    #[cfg(windows)]
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send>;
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

impl<T: EmbeddedApp + Send + 'static> EmbeddedAppObject for T {
    #[cfg(windows)]
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }
    fn attach_embedded(&mut self, ctx: egui::Context, live_session: bool) {
        EmbeddedApp::attach_embedded(self, ctx, live_session);
    }
    fn detach_embedded(&mut self) {
        EmbeddedApp::detach_embedded(self);
    }
    fn sync_prefs_from_host(&mut self, prefs: &Prefs) {
        EmbeddedApp::sync_prefs_from_host(self, prefs);
    }
    fn step_embedded(&mut self, ctx: &egui::Context) -> bool {
        EmbeddedApp::step_embedded(self, ctx)
    }
    fn has_embedded_modal(&self) -> bool {
        EmbeddedApp::has_embedded_modal(self)
    }
    fn dismiss_embedded_modal(&mut self) -> bool {
        EmbeddedApp::dismiss_embedded_modal(self)
    }
    fn has_input_stage_open(&self) -> bool {
        EmbeddedApp::has_input_stage_open(self)
    }
    fn input_stage_allows_scroll(&self) -> bool {
        EmbeddedApp::input_stage_allows_scroll(self)
    }
    fn set_embedded_pad_mode(&mut self, pad_mode: bool) {
        EmbeddedApp::set_embedded_pad_mode(self, pad_mode);
    }
    fn set_embedded_pad_scroll(&mut self, vel: f32) {
        EmbeddedApp::set_embedded_pad_scroll(self, vel);
    }
    fn focus_library_search(&mut self) {
        EmbeddedApp::focus_library_search(self);
    }
    fn rescan_embedded(&mut self) {
        EmbeddedApp::rescan_embedded(self);
    }
    fn request_embedded_focus(&mut self) {
        EmbeddedApp::request_embedded_focus(self);
    }
    fn clear_cached_textures(&mut self) {
        EmbeddedApp::clear_cached_textures(self);
    }
    fn library_count(&self) -> usize {
        EmbeddedApp::library_count(self)
    }
    fn draw_library_embedded(
        &mut self,
        ui: &mut egui::Ui,
        live_game_name: &str,
        live_players: usize,
        live_fps: f32,
        confirm_close: &mut bool,
        live_pads: &[DeviceInfo],
        live_kbm: &[KbmDeviceInfo],
    ) -> EmbeddedLibraryOutcome {
        EmbeddedApp::draw_library_embedded(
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
    fn draw_settings_embedded(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        EmbeddedApp::draw_settings_embedded(self, ui)
    }
    fn draw_together_embedded_sections(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        EmbeddedApp::draw_together_embedded_sections(self, ui)
    }
    fn take_embedded_snack(&mut self) -> Option<(String, SnackTone)> {
        EmbeddedApp::take_embedded_snack(self)
    }
}

struct EmbeddedAppFactory {
    new_embedded: fn(egui::Context) -> Box<dyn EmbeddedAppObject>,
    install_image_loaders: fn(&egui::Context),
    version_tag: fn() -> String,
}

static FACTORY: OnceLock<EmbeddedAppFactory> = OnceLock::new();

/// Registers the launcher binary's concrete [`EmbeddedApp`] type so `ShellUi` can construct
/// and configure embedded Library/Settings instances on demand (both Windows and Linux).
pub fn register_embedded_app<A: EmbeddedApp + Send + 'static>() {
    let _ = FACTORY.set(EmbeddedAppFactory {
        new_embedded: |ctx| Box::new(A::new_embedded(ctx)),
        install_image_loaders: A::install_image_loaders,
        version_tag: A::version_tag,
    });
}

/// Type-erased [`EmbeddedApp`] stored inside `SessionHost`'s `ShellUi` and `STASHED_APP`.
pub struct DynEmbeddedApp(Box<dyn EmbeddedAppObject>);

impl DynEmbeddedApp {
    #[cfg(windows)]
    pub(crate) fn from_boxed<A: EmbeddedApp + Send + 'static>(app: Box<A>) -> Self {
        register_embedded_app::<A>();
        Self(app)
    }

    #[cfg(windows)]
    pub(crate) fn into_boxed<A: EmbeddedApp + Send + 'static>(self) -> Option<Box<A>> {
        self.0.into_any().downcast::<A>().ok()
    }
}

impl EmbeddedApp for DynEmbeddedApp {
    fn new_embedded(ctx: egui::Context) -> Self {
        if let Some(f) = FACTORY.get() {
            Self((f.new_embedded)(ctx))
        } else {
            Self(Box::new(NoopEmbeddedApp::new_embedded(ctx)))
        }
    }

    fn install_image_loaders(ctx: &egui::Context) {
        if let Some(f) = FACTORY.get() {
            (f.install_image_loaders)(ctx);
        }
    }

    fn version_tag() -> String {
        if let Some(f) = FACTORY.get() {
            (f.version_tag)()
        } else {
            NoopEmbeddedApp::version_tag()
        }
    }

    fn attach_embedded(&mut self, ctx: egui::Context, live_session: bool) {
        self.0.attach_embedded(ctx, live_session);
    }
    fn detach_embedded(&mut self) {
        self.0.detach_embedded();
    }
    fn sync_prefs_from_host(&mut self, prefs: &Prefs) {
        self.0.sync_prefs_from_host(prefs);
    }
    fn step_embedded(&mut self, ctx: &egui::Context) -> bool {
        self.0.step_embedded(ctx)
    }
    fn has_embedded_modal(&self) -> bool {
        self.0.has_embedded_modal()
    }
    fn dismiss_embedded_modal(&mut self) -> bool {
        self.0.dismiss_embedded_modal()
    }
    fn has_input_stage_open(&self) -> bool {
        self.0.has_input_stage_open()
    }
    fn input_stage_allows_scroll(&self) -> bool {
        self.0.input_stage_allows_scroll()
    }
    fn set_embedded_pad_mode(&mut self, pad_mode: bool) {
        self.0.set_embedded_pad_mode(pad_mode);
    }
    fn set_embedded_pad_scroll(&mut self, vel: f32) {
        self.0.set_embedded_pad_scroll(vel);
    }
    fn focus_library_search(&mut self) {
        self.0.focus_library_search();
    }
    fn rescan_embedded(&mut self) {
        self.0.rescan_embedded();
    }
    fn request_embedded_focus(&mut self) {
        self.0.request_embedded_focus();
    }
    fn clear_cached_textures(&mut self) {
        self.0.clear_cached_textures();
    }
    fn library_count(&self) -> usize {
        self.0.library_count()
    }
    fn draw_library_embedded(
        &mut self,
        ui: &mut egui::Ui,
        live_game_name: &str,
        live_players: usize,
        live_fps: f32,
        confirm_close: &mut bool,
        live_pads: &[DeviceInfo],
        live_kbm: &[KbmDeviceInfo],
    ) -> EmbeddedLibraryOutcome {
        self.0.draw_library_embedded(
            ui,
            live_game_name,
            live_players,
            live_fps,
            confirm_close,
            live_pads,
            live_kbm,
        )
    }
    fn draw_settings_embedded(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        self.0.draw_settings_embedded(ui)
    }
    fn draw_together_embedded_sections(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        self.0.draw_together_embedded_sections(ui)
    }
    fn take_embedded_snack(&mut self) -> Option<(String, SnackTone)> {
        self.0.take_embedded_snack()
    }
}
