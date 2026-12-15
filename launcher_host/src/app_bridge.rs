//! Typed, scoped bridge between `peerparty_launcher_host` and the launcher binary's
//! `ui::App` implementation of `peerparty_launcher_shell_ui::EmbeddedApp`.
//!
//! Avoids a circular dependency from `launcher_host` back to `launcher` without using
//! process-global `OnceLock` registries, global stashed-app mutexes, or `Box<dyn Any>`
//! downcasting. Callers inject an [`EmbeddedAppFactory`] into `SessionHost` entrypoints
//! (and, for in-process unified shell sessions, bind a typed [`SessionHandoff`] on the
//! session thread).

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use eframe::egui;
use peerparty_core::sync::Mutex;
use peerparty_launcher_input::input_hub::KbmDeviceInfo;
use peerparty_launcher_input::pad::DeviceInfo;
use peerparty_launcher_rt::store::Prefs;
use peerparty_launcher_shell_ui::{
    EmbeddedApp, EmbeddedLibraryOutcome, NoopEmbeddedApp, SnackTone, SwitchGameRequest,
};

trait EmbeddedAppObject: Send + 'static {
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

impl<T: EmbeddedApp + Send + 'static> EmbeddedAppObject for T {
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

/// Typed handle delegating [`EmbeddedAppObject`] calls to a caller-owned `Box<A>` stored
/// inside a [`SessionHandoff`], allowing `SessionHost` to borrow the live desktop `App`
/// across one or more in-process sessions without `Box<dyn Any>` downcasting.
struct SharedEmbeddedApp<A: EmbeddedApp + Send + 'static>(Arc<Mutex<Option<Box<A>>>>);

impl<A: EmbeddedApp + Send + 'static> Drop for SharedEmbeddedApp<A> {
    fn drop(&mut self) {
        if let Some(app) = self.0.lock().as_mut() {
            app.detach_embedded();
        }
    }
}

impl<A: EmbeddedApp + Send + 'static> EmbeddedAppObject for SharedEmbeddedApp<A> {
    fn attach_embedded(&mut self, ctx: egui::Context, live_session: bool) {
        if let Some(app) = self.0.lock().as_mut() {
            app.attach_embedded(ctx, live_session);
        }
    }
    fn detach_embedded(&mut self) {
        if let Some(app) = self.0.lock().as_mut() {
            app.detach_embedded();
        }
    }
    fn sync_prefs_from_host(&mut self, prefs: &Prefs) {
        if let Some(app) = self.0.lock().as_mut() {
            app.sync_prefs_from_host(prefs);
        }
    }
    fn step_embedded(&mut self, ctx: &egui::Context) -> bool {
        self.0
            .lock()
            .as_mut()
            .is_some_and(|app| app.step_embedded(ctx))
    }
    fn has_embedded_modal(&self) -> bool {
        self.0
            .lock()
            .as_ref()
            .is_some_and(|app| app.has_embedded_modal())
    }
    fn dismiss_embedded_modal(&mut self) -> bool {
        self.0
            .lock()
            .as_mut()
            .is_some_and(|app| app.dismiss_embedded_modal())
    }
    fn has_input_stage_open(&self) -> bool {
        self.0
            .lock()
            .as_ref()
            .is_some_and(|app| app.has_input_stage_open())
    }
    fn input_stage_allows_scroll(&self) -> bool {
        self.0
            .lock()
            .as_ref()
            .is_some_and(|app| app.input_stage_allows_scroll())
    }
    fn set_embedded_pad_mode(&mut self, pad_mode: bool) {
        if let Some(app) = self.0.lock().as_mut() {
            app.set_embedded_pad_mode(pad_mode);
        }
    }
    fn set_embedded_pad_scroll(&mut self, vel: f32) {
        if let Some(app) = self.0.lock().as_mut() {
            app.set_embedded_pad_scroll(vel);
        }
    }
    fn focus_library_search(&mut self) {
        if let Some(app) = self.0.lock().as_mut() {
            app.focus_library_search();
        }
    }
    fn rescan_embedded(&mut self) {
        if let Some(app) = self.0.lock().as_mut() {
            app.rescan_embedded();
        }
    }
    fn request_embedded_focus(&mut self) {
        if let Some(app) = self.0.lock().as_mut() {
            app.request_embedded_focus();
        }
    }
    fn clear_cached_textures(&mut self) {
        if let Some(app) = self.0.lock().as_mut() {
            app.clear_cached_textures();
        }
    }
    fn library_count(&self) -> usize {
        self.0.lock().as_ref().map_or(0, |app| app.library_count())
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
        self.0
            .lock()
            .as_mut()
            .map_or_else(EmbeddedLibraryOutcome::default, |app| {
                app.draw_library_embedded(
                    ui,
                    live_game_name,
                    live_players,
                    live_fps,
                    confirm_close,
                    live_pads,
                    live_kbm,
                )
            })
    }
    fn draw_settings_embedded(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        self.0
            .lock()
            .as_mut()
            .and_then(|app| app.draw_settings_embedded(ui))
    }
    fn draw_together_embedded_sections(&mut self, ui: &mut egui::Ui) -> Option<(Prefs, Prefs)> {
        self.0
            .lock()
            .as_mut()
            .and_then(|app| app.draw_together_embedded_sections(ui))
    }
    fn take_embedded_snack(&mut self) -> Option<(String, SnackTone)> {
        self.0
            .lock()
            .as_mut()
            .and_then(|app| app.take_embedded_snack())
    }
}

/// Injected factory for constructing and configuring the launcher's [`EmbeddedApp`]
/// implementation on demand inside `SessionHost`'s `ShellUi`.
#[derive(Clone, Copy)]
pub struct EmbeddedAppFactory {
    new_embedded: fn(egui::Context) -> DynEmbeddedApp,
    install_image_loaders: fn(&egui::Context),
    version_tag: fn() -> String,
}

impl EmbeddedAppFactory {
    /// Creates a typed factory for a concrete [`EmbeddedApp`] implementation.
    pub fn for_type<A: EmbeddedApp + Send + 'static>() -> Self {
        Self {
            new_embedded: |ctx| DynEmbeddedApp(Box::new(A::new_embedded(ctx))),
            install_image_loaders: A::install_image_loaders,
            version_tag: A::version_tag,
        }
    }

    /// Fallback no-op factory used when no launcher `App` is injected (e.g. unit tests).
    pub fn noop() -> Self {
        Self::for_type::<NoopEmbeddedApp>()
    }
}

impl Default for EmbeddedAppFactory {
    fn default() -> Self {
        Self::noop()
    }
}

thread_local! {
    static ACTIVE_FACTORY: Cell<Option<EmbeddedAppFactory>> = const { Cell::new(None) };
    static ACTIVE_HANDOFF: RefCell<Option<ThreadHandoff>> = const { RefCell::new(None) };
}

/// RAII guard binding an [`EmbeddedAppFactory`] on the current session thread so
/// `ShellUi<DynEmbeddedApp>` associated functions dispatch to the injected type.
pub(crate) struct FactoryScope {
    prev: Option<EmbeddedAppFactory>,
}

impl FactoryScope {
    pub(crate) fn enter(factory: EmbeddedAppFactory) -> Self {
        let prev = ACTIVE_FACTORY.with(|cell| cell.replace(Some(factory)));
        Self { prev }
    }
}

impl Drop for FactoryScope {
    fn drop(&mut self) {
        ACTIVE_FACTORY.with(|cell| cell.set(self.prev));
    }
}

struct ThreadHandoff {
    make_app: Box<dyn Fn() -> Option<DynEmbeddedApp>>,
    pending_switch: Option<SwitchGameRequest>,
}

/// Scoped, typed session-thread handoff for sharing a live launcher `App` into one or
/// more in-process `SessionHost` runs and collecting any queued [`SwitchGameRequest`]
/// without process-global statics or `Box<dyn Any>` downcasting.
pub struct SessionHandoff<A: EmbeddedApp + Send + 'static> {
    slot: Arc<Mutex<Option<Box<A>>>>,
    prev: Option<ThreadHandoff>,
    _factory: FactoryScope,
}

impl<A: EmbeddedApp + Send + 'static> SessionHandoff<A> {
    /// Binds `app` and `A`'s [`EmbeddedAppFactory`] on the current thread until dropped.
    pub fn enter(app: Option<Box<A>>) -> Self {
        let factory = FactoryScope::enter(EmbeddedAppFactory::for_type::<A>());
        let slot = Arc::new(Mutex::new(app));
        let slot_for_make = Arc::clone(&slot);
        let handoff = ThreadHandoff {
            make_app: Box::new(move || {
                slot_for_make.lock().is_some().then(|| {
                    DynEmbeddedApp(Box::new(SharedEmbeddedApp(Arc::clone(&slot_for_make))))
                })
            }),
            pending_switch: None,
        };
        let prev = ACTIVE_HANDOFF.with(|cell| cell.borrow_mut().replace(handoff));
        Self {
            slot,
            prev,
            _factory: factory,
        }
    }

    /// Takes any "Switch Game" launch queued by the session that just finished.
    pub fn take_pending_switch(&self) -> Option<SwitchGameRequest> {
        peerparty_launcher_rt::shell_state::set_pending_split_switch(false);
        ACTIVE_HANDOFF.with(|cell| {
            cell.borrow_mut()
                .as_mut()
                .and_then(|h| h.pending_switch.take())
        })
    }

    /// Consumes the handoff guard and reclaims the typed `Box<A>` without downcasting.
    pub fn into_app(self) -> Option<Box<A>> {
        self.slot.lock().take()
    }
}

impl<A: EmbeddedApp + Send + 'static> Drop for SessionHandoff<A> {
    fn drop(&mut self) {
        let prev = self.prev.take();
        let is_outermost = prev.is_none();
        ACTIVE_HANDOFF.with(|cell| {
            *cell.borrow_mut() = prev;
        });
        if is_outermost {
            peerparty_launcher_rt::shell_state::set_pending_split_switch(false);
        }
    }
}

/// Borrows a handle to the active session-thread launcher `App`, if one was handed in.
pub(crate) fn take_handoff_app() -> Option<Box<DynEmbeddedApp>> {
    ACTIVE_HANDOFF.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|h| (h.make_app)())
            .map(Box::new)
    })
}

/// Records a "Switch Game" request for the active session-thread handoff.
pub(crate) fn set_pending_switch_game(req: SwitchGameRequest) {
    ACTIVE_HANDOFF.with(|cell| {
        if let Some(h) = cell.borrow_mut().as_mut() {
            h.pending_switch = Some(req);
        }
    });
}

/// Type-erased [`EmbeddedApp`] stored inside `SessionHost`'s `ShellUi`.
pub struct DynEmbeddedApp(Box<dyn EmbeddedAppObject>);

impl EmbeddedApp for DynEmbeddedApp {
    fn new_embedded(ctx: egui::Context) -> Self {
        let f = ACTIVE_FACTORY
            .with(Cell::get)
            .unwrap_or_else(EmbeddedAppFactory::noop);
        (f.new_embedded)(ctx)
    }

    fn install_image_loaders(ctx: &egui::Context) {
        if let Some(f) = ACTIVE_FACTORY.with(Cell::get) {
            (f.install_image_loaders)(ctx);
        }
    }

    fn version_tag() -> String {
        if let Some(f) = ACTIVE_FACTORY.with(Cell::get) {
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

#[cfg(test)]
mod tests {
    use super::*;

    struct MockApp {
        count: usize,
        rescans: usize,
        detaches: usize,
    }

    impl EmbeddedApp for MockApp {
        fn new_embedded(_ctx: egui::Context) -> Self {
            Self {
                count: 7,
                rescans: 0,
                detaches: 0,
            }
        }
        fn version_tag() -> String {
            "mock-1.0".into()
        }
        fn attach_embedded(&mut self, _ctx: egui::Context, _live_session: bool) {}
        fn detach_embedded(&mut self) {
            self.detaches += 1;
        }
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
        fn rescan_embedded(&mut self) {
            self.rescans += 1;
        }
        fn request_embedded_focus(&mut self) {}
        fn clear_cached_textures(&mut self) {}
        fn library_count(&self) -> usize {
            self.count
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
        fn draw_together_embedded_sections(
            &mut self,
            _ui: &mut egui::Ui,
        ) -> Option<(Prefs, Prefs)> {
            None
        }
        fn take_embedded_snack(&mut self) -> Option<(String, SnackTone)> {
            None
        }
    }

    #[test]
    fn factory_scope_binds_and_restores_previous_factory() {
        assert_eq!(
            DynEmbeddedApp::version_tag(),
            NoopEmbeddedApp::version_tag()
        );
        {
            let _scope = FactoryScope::enter(EmbeddedAppFactory::for_type::<MockApp>());
            assert_eq!(DynEmbeddedApp::version_tag(), "mock-1.0");
            let app = DynEmbeddedApp::new_embedded(egui::Context::default());
            assert_eq!(EmbeddedApp::library_count(&app), 7);
            {
                let _inner = FactoryScope::enter(EmbeddedAppFactory::noop());
                assert_eq!(
                    DynEmbeddedApp::version_tag(),
                    NoopEmbeddedApp::version_tag()
                );
            }
            assert_eq!(DynEmbeddedApp::version_tag(), "mock-1.0");
        }
        assert_eq!(
            DynEmbeddedApp::version_tag(),
            NoopEmbeddedApp::version_tag()
        );
    }

    #[test]
    fn session_handoff_shares_app_across_switches_and_reclaims_typed_box() {
        let handoff = SessionHandoff::enter(Some(Box::new(MockApp {
            count: 42,
            rescans: 0,
            detaches: 0,
        })));
        assert_eq!(DynEmbeddedApp::version_tag(), "mock-1.0");

        // First simulated session borrows the app, mutates it, and queues a game switch.
        {
            let mut app = take_handoff_app().expect("handoff app should be present");
            assert_eq!(EmbeddedApp::library_count(&*app), 42);
            EmbeddedApp::rescan_embedded(&mut *app);
            set_pending_switch_game(SwitchGameRequest {
                key: "k".into(),
                name: "Next".into(),
                args: vec!["--split".into()],
                split_players: 2,
            });
        }
        let req = handoff
            .take_pending_switch()
            .expect("switch request should be queued");
        assert_eq!(req.name, "Next");
        assert!(handoff.take_pending_switch().is_none());

        // Second simulated session (after split->split switch) borrows the same live app.
        {
            let mut app = take_handoff_app().expect("handoff app should persist across switches");
            EmbeddedApp::rescan_embedded(&mut *app);
        }

        let returned = handoff.into_app().expect("typed app should be reclaimed");
        assert_eq!(returned.count, 42);
        assert_eq!(returned.rescans, 2);
        assert_eq!(returned.detaches, 2);
        assert!(take_handoff_app().is_none());
    }

    #[test]
    fn session_handoff_drop_clears_pending_split_switch_flag() {
        {
            let _handoff = SessionHandoff::enter(Some(Box::new(MockApp {
                count: 1,
                rescans: 0,
                detaches: 0,
            })));
            peerparty_launcher_rt::shell_state::set_pending_split_switch(true);
            assert!(peerparty_launcher_rt::shell_state::has_pending_split_switch());
        }
        assert!(
            !peerparty_launcher_rt::shell_state::has_pending_split_switch(),
            "dropping SessionHandoff without take_pending_switch must clear pending_split_switch"
        );
        assert!(take_handoff_app().is_none());
        assert_eq!(
            DynEmbeddedApp::version_tag(),
            NoopEmbeddedApp::version_tag()
        );
    }
}
