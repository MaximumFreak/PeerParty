//! Unified Idle-mode chrome, keyboard/pointer navigation, and toast lifecycle for [`ShellUi`].
//!
//! Used by both Windows (`shell_win`) and Linux/SteamOS (`eframe`) desktop/couch launchers
//! so out-of-game and in-game share ONE top bar, ONE bottom hint bar, ONE toast/snack
//! renderer, ONE tab transition engine, and ONE pointer/pad mode state machine.

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Key, Margin, Rect, Sense, vec2};

use crate::app::{IdleShellUi, ShellUi};
use crate::backend::{AppBackend, NoopAppBackend};
use crate::desktop::DesktopState;
use crate::state::{DesktopSlot, ShellToast};
use crate::types::{ShellMode, ShellTab, SnackTone};
use peerparty_input::pad::Style;
use peerparty_rt::store::Settings;
use peerparty_rt::t;
use peerparty_ui_kit::icons::{self, Glyph, Icon};
use peerparty_ui_kit::nav;
use peerparty_ui_kit::shared::POINTER_EXIT_PAD_DIST;
use peerparty_ui_kit::shell_chrome::{self, ToastSpec, WindowChromeAction};
use peerparty_ui_kit::theme::{self, ACCENT, BAD, GOOD, TEXT2, WARN};
use peerparty_ui_kit::widgets;

/// Pending staggered non-split game launch shown in the Idle top bar.
pub struct IdlePendingLaunch {
    /// Canonical game key.
    pub key: String,
    /// Display name of the game.
    pub name: String,
    /// One-based player slot waiting to launch.
    pub player: u8,
    /// Seconds remaining before auto-launch.
    pub secs_left: u64,
}

/// Snapshot of launcher state needed to render the unified Idle-mode top bar.
pub struct IdleTopBarState {
    /// Number of discovered games in the library.
    pub library_count: usize,
    /// Whether controller navigation mode is active.
    pub pad_mode: bool,
    /// Active controller glyph style.
    pub pad_style: Style,
    /// Number of connected controllers.
    pub pad_count: usize,
    /// Tooltip text listing connected controllers.
    pub pad_tooltip: String,
    /// Short room connection status summary.
    pub room_summary: String,
    /// Optional status dot color for the room pill.
    pub room_dot: Option<Color32>,
    /// Formatted app version string.
    pub version_tag: String,
    /// Whether custom frameless window chrome is enabled.
    pub custom_chrome: bool,
    /// Whether the window is currently maximized.
    pub maximized: bool,
    /// Whether the launcher is embedded in a live session.
    pub embedded_live_session: bool,
    /// Number of active game sessions.
    pub running_sessions: usize,
    /// Whether close-all confirmation is armed.
    pub confirm_close: bool,
    /// Whether to focus the cancel button on close confirmation.
    pub focus_close_cancel: bool,
    /// Hold-to-confirm progress (`0.0..=1.0`).
    pub close_hold_progress: f32,
    /// Optional pending staggered launch countdown.
    pub pending_launch: Option<IdlePendingLaunch>,
}

/// Actions and widget metadata emitted by [`ShellUi::draw_idle_top_bar`].
#[derive(Default)]
pub struct IdleTopBarOutput {
    /// Tab switched by the user, if any.
    pub switched_tab: Option<ShellTab>,
    /// Window control action clicked, if any.
    pub window_action: Option<WindowChromeAction>,
    /// Draggable title-bar region for custom chrome.
    pub drag_rect: Option<Rect>,
    /// Widget IDs belonging to the top bar for focus navigation.
    pub bar_ids: Vec<egui::Id>,
    /// Widget ID of the armed close-confirm button, if visible.
    pub close_confirm_btn_id: Option<egui::Id>,
    /// Request to arm close-all confirmation (bool = from pad nav).
    pub arm_close_confirm: Option<bool>,
    /// Whether to cancel close-all confirmation.
    pub cancel_close_confirm: bool,
    /// Whether to invite everyone to the active session.
    pub invite_everyone: bool,
    /// Whether to close all running sessions.
    pub close_all: bool,
    /// Game key to launch immediately from pending countdown.
    pub start_pending: Option<String>,
    /// Game key whose pending launch should be cancelled.
    pub cancel_pending: Option<String>,
    /// Whether the room pill was clicked.
    pub open_room: bool,
}

/// Modal-visibility state for the unified Idle-mode bottom hint bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IdleBottomBarModals {
    /// Whether the welcome modal is open.
    pub welcome_open: bool,
    /// Whether the Input Stage modal is open.
    pub input_stage_open: bool,
    /// Whether the update modal is open.
    pub update_modal_open: bool,
    /// Whether the app is restarting to install an update.
    pub update_restarting: bool,
}

/// Focus and selection state for the unified Idle-mode bottom hint bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IdleBottomBarFocus {
    /// Whether a game is selected in the library.
    pub has_selected_game: bool,
    /// Whether the search box contains text.
    pub search_non_empty: bool,
    /// Whether focus is currently inside the library grid.
    pub in_grid: bool,
    /// Whether a text input currently has focus.
    pub typing: bool,
    /// Whether Steam's on-screen keyboard can be opened.
    pub can_open_osk: bool,
    /// Whether focus is on a hold-to-confirm destructive action.
    pub on_danger_confirm: bool,
}

/// Snapshot of launcher state needed to render the unified Idle-mode bottom hint bar.
pub struct IdleBottomBarState {
    /// Whether controller navigation mode is active.
    pub pad_mode: bool,
    /// Active controller glyph style.
    pub pad_style: Style,
    /// Number of visible library entries.
    pub visible_count: usize,
    /// Whether a library scan is currently running.
    pub scanning: bool,
    /// Formatted app version string.
    pub version_tag: String,
    /// Focus and selection flags.
    pub focus: IdleBottomBarFocus,
    /// Whether pressing Start can launch the selected game.
    pub can_start_play: bool,
    /// Whether to show the page-scroll trigger hint.
    pub show_page_hint: bool,
    /// Open modal flags.
    pub modals: IdleBottomBarModals,
}

/// Global keyboard shortcuts resolved by [`ShellUi::handle_idle_shortcuts`].
#[derive(Default)]
pub struct IdleShortcutResult {
    /// Target tab and whether to focus its first control.
    pub switched_tab: Option<(ShellTab, bool)>,
    /// Whether to focus the library search box.
    pub focus_search: bool,
    /// Whether to trigger a library rescan.
    pub rescan: bool,
    /// Whether Escape was pressed.
    pub esc_pressed: bool,
}

impl ShellUi {
    /// Creates a unified shell starting in [`ShellMode::Idle`] on [`ShellTab::Library`].
    pub fn new_idle() -> ShellUi {
        Self::init_idle(
            peerparty_layout::LayoutStudio::new(),
            Arc::new(NoopAppBackend),
        )
    }

    /// Transitions from [`ShellMode::Session`] back to [`ShellMode::Idle`], resetting
    /// session-only state and clamping session-only tabs back to [`ShellTab::Library`].
    pub fn exit_session(&mut self) {
        self.close_now();
        self.mode = ShellMode::Idle;
        self.active = true;
        if self.tab.is_session_only() {
            self.tab = ShellTab::Library;
            self.cache.last_tab = ShellTab::Library;
        }
        self.tab_anim_at = None;
        self.tab_slide_dir = 0.0;
    }
}

impl IdleShellUi {
    /// Creates a `Send`-safe desktop Idle-mode shell (without a session `LayoutStudio`).
    pub fn new_desktop() -> Self {
        Self::init_idle((), Arc::new(NoopAppBackend))
    }

    /// Creates a `Send`-safe desktop Idle-mode shell owning a live [`DesktopState`].
    pub fn new_desktop_with(
        ctx: egui::Context,
        settings: Settings,
        backend: Arc<dyn AppBackend>,
    ) -> Self {
        Self::new_desktop_with_scan(ctx, settings, true, backend)
    }

    /// Creates a `Send`-safe desktop Idle-mode shell with configurable initial library scan.
    pub fn new_desktop_with_scan(
        ctx: egui::Context,
        settings: Settings,
        scan: bool,
        backend: Arc<dyn AppBackend>,
    ) -> Self {
        let mut s = Self::init_idle((), Arc::clone(&backend));
        s.ctx = ctx.clone();
        s.desktop = DesktopSlot::Owned(Box::new(DesktopState::with(ctx, settings, scan, backend)));
        s
    }

    /// Returns a shared reference to the owned [`DesktopState`], if present.
    pub fn try_desktop(&self) -> Option<&DesktopState> {
        match &self.desktop {
            DesktopSlot::Owned(d) => Some(d),
            DesktopSlot::Empty | DesktopSlot::Shared(_) => None,
        }
    }

    /// Returns a mutable reference to the owned [`DesktopState`], if present.
    pub fn try_desktop_mut(&mut self) -> Option<&mut DesktopState> {
        match &mut self.desktop {
            DesktopSlot::Owned(d) => Some(d),
            DesktopSlot::Empty | DesktopSlot::Shared(_) => None,
        }
    }

    /// Returns a shared reference to the owned [`DesktopState`].
    ///
    /// Prefer [`Self::try_desktop`] when the slot may have been taken via
    /// [`Self::take_desktop`] or constructed with [`Self::new_desktop`].
    ///
    /// # Panics
    ///
    /// Panics if the slot is empty or unexpectedly shared.
    pub fn desktop(&self) -> &DesktopState {
        match &self.desktop {
            DesktopSlot::Owned(d) => d,
            DesktopSlot::Empty => {
                panic!(
                    "IdleShellUi::desktop called while DesktopState is empty (uninitialized or taken)"
                )
            }
            DesktopSlot::Shared(_) => {
                panic!("IdleShellUi::desktop called while DesktopState is shared; expected owned")
            }
        }
    }

    /// Returns a mutable reference to the owned [`DesktopState`], lazily initializing
    /// an embedded fallback if the slot is currently empty.
    ///
    /// Prefer [`Self::try_desktop_mut`] when the caller does not want implicit
    /// initialization after [`Self::take_desktop`].
    ///
    /// # Panics
    ///
    /// Panics if the slot is unexpectedly shared.
    pub fn desktop_mut(&mut self) -> &mut DesktopState {
        if matches!(self.desktop, DesktopSlot::Empty) {
            self.desktop = DesktopSlot::Owned(Box::new(DesktopState::new_embedded(
                self.ctx.clone(),
                Arc::clone(&self.backend),
            )));
        }
        match &mut self.desktop {
            DesktopSlot::Owned(d) => d,
            DesktopSlot::Shared(_) => {
                panic!(
                    "IdleShellUi::desktop_mut called while DesktopState is shared; expected owned"
                )
            }
            DesktopSlot::Empty => {
                panic!("IdleShellUi::desktop_mut failed to initialize empty DesktopState")
            }
        }
    }

    /// Temporarily takes ownership of the embedded [`DesktopState`], if owned.
    pub fn take_desktop(&mut self) -> Option<Box<DesktopState>> {
        match std::mem::take(&mut self.desktop) {
            DesktopSlot::Owned(d) => Some(d),
            other => {
                self.desktop = other;
                None
            }
        }
    }

    /// Restores ownership of a previously taken [`DesktopState`].
    pub fn put_desktop(&mut self, d: Box<DesktopState>) {
        self.ctx = d.ctx.clone();
        self.desktop = DesktopSlot::Owned(d);
    }
}

impl<S> ShellUi<S> {
    pub(crate) fn init_idle(studio: S, backend: Arc<dyn AppBackend>) -> Self {
        let mut s = Self::new_with_studio(studio, backend);
        s.mode = ShellMode::Idle;
        s.tab = ShellTab::Library;
        s.active = true;
        s.cache.last_tab = ShellTab::Library;
        s
    }

    /// Current operating mode ([`ShellMode::Idle`] vs [`ShellMode::Session`]).
    pub fn mode(&self) -> ShellMode {
        self.mode
    }

    /// Cycles the active top-level tab by `delta` (`+1` next, `-1` prev) within the active
    /// mode's tab set (`IDLE` in Idle mode, `ALL` in Session mode). Returns `true` if the
    /// tab changed.
    pub fn cycle_tab(&mut self, delta: i32, focus_panel: bool) -> bool {
        let tabs = self.tabs();
        if let Some(&next) = nav::cycle_slice(tabs, &self.tab, delta)
            && next != self.tab
        {
            self.switch_tab(next, focus_panel);
            return true;
        }
        false
    }

    /// Computes `(ease, slide_px)` for the current tab transition animation (120 ms cubic
    /// ease-out), clearing `tab_anim_at` once settled. Shared between Idle and Session modes.
    pub fn tab_transition(&mut self, ctx: &egui::Context, animations: bool) -> (f32, f32) {
        let t = if animations {
            self.tab_anim_at.map_or(1.0, |at| {
                (at.elapsed().as_secs_f32() / 0.12).clamp(0.0, 1.0)
            })
        } else {
            1.0
        };
        if t < 1.0 {
            ctx.request_repaint();
            let ease = 1.0 - (1.0 - t).powi(3);
            (ease, self.tab_slide_dir * 10.0 * (1.0 - ease))
        } else {
            self.tab_anim_at = None;
            (1.0, 0.0)
        }
    }

    /// Clears the cached Idle-mode pointer anchor (e.g. when returning from a session).
    pub fn reset_idle_pointer(&mut self) {
        self.pointer.pad_pointer_anchor = None;
    }

    /// True if Steam's OSK has been invoked at least once on this shell instance.
    pub fn osk_triggered(&self) -> bool {
        self.input.osk_last_at.is_some()
    }

    /// Applies the unified pointer-vs-pad mode filter (`POINTER_EXIT_PAD_DIST`) to an
    /// Idle-mode `egui::RawInput` event stream, keeping `pad_mode` and `widgets::nav_mode`
    /// synchronized identically to In-Session mode.
    pub fn process_idle_raw_events(&mut self, raw: &egui::RawInput, pad_mode: &mut bool) {
        if !raw.focused {
            self.pointer.pad_pointer_anchor = None;
        }
        for e in &raw.events {
            match e {
                egui::Event::PointerMoved(pos) => {
                    if !raw.focused && *pad_mode {
                        continue;
                    }
                    let deliberate = if *pad_mode {
                        match self.pointer.pad_pointer_anchor {
                            None => {
                                self.pointer.pad_pointer_anchor = Some(*pos);
                                false
                            }
                            Some(anchor) if anchor.distance(*pos) >= POINTER_EXIT_PAD_DIST => {
                                self.pointer.pad_pointer_anchor = Some(*pos);
                                true
                            }
                            Some(_) => false,
                        }
                    } else {
                        self.pointer.pad_pointer_anchor = Some(*pos);
                        true
                    };
                    if deliberate {
                        widgets::set_nav_mode(false);
                        *pad_mode = false;
                        self.input.last_nav_was_pad = false;
                    }
                }
                egui::Event::PointerButton { pos, .. } | egui::Event::Touch { pos, .. } => {
                    self.pointer.pad_pointer_anchor = Some(*pos);
                    widgets::set_nav_mode(false);
                    *pad_mode = false;
                    self.input.last_nav_was_pad = false;
                }
                egui::Event::MouseWheel { .. } => {
                    widgets::set_nav_mode(false);
                    *pad_mode = false;
                    self.input.last_nav_was_pad = false;
                }
                egui::Event::Key {
                    key: Key::Tab | Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight,
                    pressed: true,
                    ..
                } => {
                    widgets::set_nav_mode(true);
                    *pad_mode = false;
                    self.input.last_nav_was_pad = false;
                }
                _ => {}
            }
        }
    }

    /// Handles Idle-mode global keyboard shortcuts (`Ctrl+F`, `Ctrl+Tab`, `Ctrl+Shift+Tab`,
    /// `Ctrl+1..3`, `F5`/`Ctrl+R`, `/`, `Esc`) using the unified `ShellTab` set.
    pub fn handle_idle_shortcuts(
        &mut self,
        ctx: &egui::Context,
        modal_open: bool,
        popup_open: bool,
        typing: bool,
        can_rescan: bool,
    ) -> IdleShortcutResult {
        let mut res = IdleShortcutResult::default();
        if !modal_open && !popup_open {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::F)) {
                res.switched_tab = Some((ShellTab::Library, false));
                res.focus_search = true;
            }
            let prev_tab = ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers {
                        command: true,
                        shift: true,
                        ..egui::Modifiers::NONE
                    },
                    Key::Tab,
                )
            });
            let next_tab =
                !prev_tab && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Tab));
            if prev_tab || next_tab {
                let delta = if prev_tab { -1 } else { 1 };
                if let Some(&next) = nav::cycle_slice(&ShellTab::IDLE, &self.tab, delta) {
                    widgets::set_nav_mode(true);
                    res.switched_tab = Some((next, true));
                }
            }
            for (k, tab) in [
                (Key::Num1, ShellTab::Library),
                (Key::Num2, ShellTab::Players),
                (Key::Num3, ShellTab::Settings),
            ] {
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, k)) {
                    widgets::set_nav_mode(true);
                    res.switched_tab = Some((tab, true));
                    break;
                }
            }
            if self.tab == ShellTab::Library
                && can_rescan
                && ctx.input_mut(|i| {
                    i.consume_key(egui::Modifiers::NONE, Key::F5)
                        || i.consume_key(egui::Modifiers::COMMAND, Key::R)
                })
            {
                res.rescan = true;
            }
        }
        if !modal_open
            && !typing
            && !popup_open
            && self.tab == ShellTab::Library
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Slash))
        {
            res.focus_search = true;
        }
        if !modal_open && !popup_open && ctx.input(|i| i.key_pressed(Key::Escape)) {
            res.esc_pressed = true;
        }
        res
    }

    /// Returns `true` when Steam's native on-screen keyboard should be offered for a focused
    /// text field given `pad_mode` and `on_steamos`.
    pub fn can_open_osk_for(pad_mode: bool, on_steamos: bool) -> bool {
        #[cfg(unix)]
        let in_gamescope = peerparty_rt::linux_display::in_gamescope();
        #[cfg(not(unix))]
        let in_gamescope = false;
        peerparty_rt::steamos::should_open_steam_keyboard(pad_mode, in_gamescope, on_steamos, true)
    }

    /// Unified SteamOS on-screen keyboard trigger with 600 ms debounce using an explicit
    /// `on_steamos` flag (so callers owning `SteamOsState` stay in sync with `can_open_osk_for`).
    /// Returns `true` when OSK mode is active so callers suppress `Key::Enter` unfocus.
    pub fn trigger_osk_for_state(
        osk_last_at: &mut Option<Instant>,
        pad_mode: bool,
        on_steamos: bool,
    ) -> bool {
        #[cfg(unix)]
        let in_gamescope = peerparty_rt::linux_display::in_gamescope();
        #[cfg(not(unix))]
        let in_gamescope = false;
        if !peerparty_rt::steamos::should_open_steam_keyboard(
            pad_mode,
            in_gamescope,
            on_steamos,
            true,
        ) {
            return false;
        }
        let now = Instant::now();
        if osk_last_at
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(600))
        {
            *osk_last_at = Some(now);
            peerparty_rt::steamos::open_steam_keyboard(in_gamescope);
        }
        true
    }

    /// Triggers the SteamOS on-screen keyboard using this shell's internal debounce timer.
    pub fn trigger_osk_for(&mut self, pad_mode: bool, on_steamos: bool) -> bool {
        Self::trigger_osk_for_state(&mut self.input.osk_last_at, pad_mode, on_steamos)
    }

    /// Unified SteamOS on-screen keyboard trigger with 600 ms debounce.
    /// Returns `true` when OSK mode is active so callers suppress `Key::Enter` unfocus.
    pub fn trigger_osk(&mut self, pad_mode: bool) -> bool {
        self.trigger_osk_for(pad_mode, self.on_steamos)
    }

    /// Shows a unified snackbar/toast with [`SnackTone`] semantics (5s for `Ok`, 4s for
    /// pad connect/disconnect, persistent + dismissible for `Error`).
    pub fn show_snack(&mut self, text: impl Into<String>, tone: SnackTone) {
        let (color, icon, duration) = snack_style(tone);
        self.toast = Some(ShellToast {
            text: text.into(),
            color,
            icon,
            at: Instant::now(),
            duration,
            dismissible: tone.is_error(),
        });
        self.cache.dirty = true;
    }

    /// True if a persistent error toast is currently displayed.
    pub fn has_error_toast(&self) -> bool {
        self.toast.as_ref().is_some_and(|t| t.dismissible)
    }

    /// True if any toast is currently active.
    pub fn has_toast(&self) -> bool {
        self.toast.is_some()
    }

    /// Dismisses the active toast (if any); returns `true` if one was cleared.
    pub fn dismiss_toast(&mut self) -> bool {
        let had = self.toast.take().is_some();
        if had {
            self.cache.dirty = true;
        }
        had
    }

    /// Renders the unified Idle-mode 52 px top navigation bar using the exact same
    /// `shell_chrome` primitives and `TabStrip` as In-Session mode.
    pub fn draw_idle_top_bar(
        &mut self,
        ui: &mut egui::Ui,
        state: &IdleTopBarState,
    ) -> IdleTopBarOutput {
        let mut out = IdleTopBarOutput::default();
        let full = ui.max_rect();
        shell_chrome::top_bar_backdrop(ui, full, 255);
        egui::Frame::new()
            .inner_margin(Margin::symmetric(16, 0))
            .show(ui, |ui| {
                ui.set_min_height(shell_chrome::TOP_BAR_H);
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    shell_chrome::brand_header(ui, "PeerParty", false);
                    ui.add_space(10.0);
                    let mut tab_strip = shell_chrome::TabStrip::begin(ui, "shell-top-tabs");
                    for &tab in &ShellTab::IDLE {
                        let active = self.tab == tab;
                        let badge = match tab {
                            ShellTab::Library if state.library_count > 0 => {
                                Some(state.library_count.to_string())
                            }
                            _ => None,
                        };
                        let tab_r = shell_chrome::tab_pill_in_strip(
                            ui,
                            &mut tab_strip,
                            Some(tab.icon()),
                            tab.label(),
                            badge.as_deref(),
                            false,
                            active,
                        );
                        out.bar_ids.push(tab_r.id);
                        if tab_r.clicked() {
                            out.switched_tab = Some(tab);
                        }
                    }
                    tab_strip.finish(ui);
                    if state.pad_mode {
                        let gw = icons::glyph_width(Glyph::North);
                        let (gr, _) = ui.allocate_exact_size(vec2(gw + 4.0, 20.0), Sense::hover());
                        icons::glyph_alpha(
                            ui.painter(),
                            gr.center(),
                            Glyph::North,
                            state.pad_style,
                            0.85,
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if state.custom_chrome && !state.embedded_live_session {
                            out.window_action = shell_chrome::window_controls(ui, state.maximized);
                            ui.add_space(6.0);
                        }
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if state.running_sessions > 0 || state.pending_launch.is_some() {
                            Self::draw_idle_running_controls(ui, state, &mut out);
                        } else {
                            Self::draw_idle_status_pills(ui, state, &mut out);
                        }
                        if state.custom_chrome && !state.embedded_live_session {
                            let mut drag_rect = ui.available_rect_before_wrap();
                            drag_rect.min.y = full.min.y;
                            drag_rect.max.y = full.max.y;
                            if drag_rect.width() > 4.0 {
                                out.drag_rect = Some(drag_rect);
                            }
                        }
                    });
                });
            });
        out
    }

    fn draw_idle_running_controls(
        ui: &mut egui::Ui,
        state: &IdleTopBarState,
        out: &mut IdleTopBarOutput,
    ) {
        if state.running_sessions > 0 {
            ui.push_id("top-bar-close-all", |ui| {
                if state.confirm_close {
                    let r = widgets::button(
                        ui,
                        Some(Icon::Close),
                        t!("nav.close_all_confirm"),
                        widgets::Kind::Danger,
                    );
                    out.bar_ids.push(r.id);
                    out.close_confirm_btn_id = Some(r.id);
                    if state.pad_mode && widgets::is_focused(&r) {
                        widgets::paint_hold_confirm_overlay(
                            ui,
                            r.rect,
                            8.0,
                            state.close_hold_progress,
                            state.pad_style,
                        );
                    }
                    let clicked_close = r.clicked();
                    let cancel =
                        widgets::button(ui, None, t!("common.cancel"), widgets::Kind::Ghost);
                    out.bar_ids.push(cancel.id);
                    if state.focus_close_cancel {
                        cancel.request_focus();
                    }
                    if clicked_close {
                        out.close_all = true;
                        out.cancel_close_confirm = true;
                    } else if cancel.clicked() {
                        out.cancel_close_confirm = true;
                    }
                } else {
                    let r = widgets::button(
                        ui,
                        Some(Icon::Close),
                        t!("nav.close_all"),
                        widgets::Kind::Secondary,
                    );
                    out.bar_ids.push(r.id);
                    if r.clicked() {
                        out.arm_close_confirm = Some(widgets::nav_mode());
                    }
                }
            });
            ui.push_id("top-bar-invite", |ui| {
                let inv_r = widgets::button(
                    ui,
                    Some(Icon::People),
                    t!("nav.invite_everyone"),
                    widgets::Kind::Secondary,
                )
                .on_hover_text(t!("nav.invite_everyone_tip"));
                out.bar_ids.push(inv_r.id);
                if inv_r.clicked() {
                    out.invite_everyone = true;
                }
            });
        }
        ui.push_id("top-bar-pending", |ui| {
            if let Some(pend) = &state.pending_launch {
                let r_cancel = widgets::icon_button(ui, Icon::Close, t!("common.cancel"));
                out.bar_ids.push(r_cancel.id);
                if r_cancel.clicked() {
                    out.cancel_pending = Some(pend.key.to_string());
                }
                let r_start =
                    widgets::button(ui, None, t!("nav.start_now"), widgets::Kind::Primary);
                out.bar_ids.push(r_start.id);
                if r_start.clicked() {
                    out.start_pending = Some(pend.key.to_string());
                }
                ui.label(
                    egui::RichText::new(t!(
                        "nav.instance_in",
                        game = pend.name,
                        player = pend.player,
                        n = pend.secs_left
                    ))
                    .size(12.0)
                    .color(TEXT2),
                );
            } else {
                shell_chrome::status_pill(
                    ui,
                    &t!("shell.n_running", n = state.running_sessions),
                    Some(GOOD),
                    false,
                );
            }
        });
    }

    fn draw_idle_status_pills(
        ui: &mut egui::Ui,
        state: &IdleTopBarState,
        out: &mut IdleTopBarOutput,
    ) {
        ui.push_id("top-bar-idle-pills", |ui| {
            let ver_w = shell_chrome::status_pill_width(ui, &state.version_tag, false);
            let pad_w = (state.pad_count > 0)
                .then(|| shell_chrome::gamepad_pill_width(ui, state.pad_count));
            let room_w = (!state.room_summary.is_empty())
                .then(|| shell_chrome::status_pill_width(ui, &state.room_summary, true));
            let (show_ver, show_pad, show_room) = shell_chrome::fit_idle_top_bar_pills(
                ui.available_width(),
                ver_w,
                pad_w,
                room_w,
                ui.spacing().item_spacing.x,
            );
            if show_ver {
                shell_chrome::status_pill(ui, &state.version_tag, None, false);
            }
            if show_pad {
                let gp = shell_chrome::gamepad_pill(ui, state.pad_count, state.pad_mode);
                if gp.hovered() && !state.pad_tooltip.is_empty() {
                    gp.on_hover_text(&state.pad_tooltip);
                }
            }
            if show_room {
                ui.push_id("top-bar-room-pill", |ui| {
                    let pill_r = shell_chrome::status_pill(
                        ui,
                        &state.room_summary,
                        state.room_dot.or(Some(ACCENT)),
                        true,
                    );
                    out.bar_ids.push(pill_r.id);
                    if pill_r.clicked() {
                        out.open_room = true;
                    }
                });
            }
        });
    }

    /// Renders the unified Idle-mode 34 px bottom hint bar.
    pub fn draw_idle_bottom_bar(&self, ui: &mut egui::Ui, state: &IdleBottomBarState) -> usize {
        let right = if self.tab == ShellTab::Library {
            if state.scanning {
                t!("library.scanning").to_string()
            } else {
                t!("library.count", n = state.visible_count)
            }
        } else {
            format!("PeerParty {}", state.version_tag)
        };
        if state.pad_mode {
            let next = ShellTab::IDLE[(ShellTab::IDLE
                .iter()
                .position(|&t| t == self.tab)
                .unwrap_or(0)
                + 1)
                % ShellTab::IDLE.len()]
            .label();
            let mut hints: [(Option<Glyph>, &str, &str); 8] = [(None, "", ""); 8];
            let mut len = 0usize;
            let mut push = |g, k, l| {
                hints[len] = (g, k, l);
                len += 1;
            };
            if state.modals.update_modal_open {
                if !state.modals.update_restarting {
                    push(Some(Glyph::South), "", t!("hint.select"));
                    push(Some(Glyph::East), "", t!("hint.back"));
                }
            } else if state.modals.input_stage_open {
                push(Some(Glyph::South), "", t!("hint.select"));
                push(Some(Glyph::East), "", t!("hint.back"));
                push(Some(Glyph::RStick), "", t!("hint.scroll"));
            } else if state.focus.typing {
                if state.focus.can_open_osk {
                    push(Some(Glyph::South), "", t!("hint.select"));
                }
                push(Some(Glyph::East), "", t!("hint.back"));
            } else if state.focus.in_grid {
                push(Some(Glyph::South), "", t!("hint.play"));
                if state.focus.has_selected_game {
                    push(Some(Glyph::West), "", t!("hint.options"));
                }
                if state.focus.search_non_empty {
                    push(Some(Glyph::East), "", t!("common.clear"));
                }
                push(Some(Glyph::North), "", next);
                push(Some(Glyph::Lb), "", t!("hint.filter"));
                push(Some(Glyph::Back), "", t!("shell.hint_search"));
                if state.show_page_hint {
                    push(Some(Glyph::Rt), "", t!("hint.page"));
                }
                push(Some(Glyph::RStick), "", t!("hint.scroll"));
            } else {
                push(
                    Some(Glyph::South),
                    "",
                    if state.focus.on_danger_confirm {
                        t!("hint.hold_confirm")
                    } else {
                        t!("hint.select")
                    },
                );
                push(Some(Glyph::East), "", t!("hint.back"));
                if state.can_start_play {
                    push(Some(Glyph::Start), "", t!("hint.play"));
                }
                if !state.modals.welcome_open {
                    push(Some(Glyph::North), "", next);
                }
                if self.tab == ShellTab::Settings {
                    push(Some(Glyph::Lb), "", t!("hint.section"));
                }
                if !state.modals.welcome_open {
                    push(Some(Glyph::RStick), "", t!("hint.scroll"));
                }
            }
            shell_chrome::bottom_hint_bar(ui, &hints[..len], state.pad_style, &right)
        } else {
            let mut hints: [(Option<Glyph>, &str, &str); 8] = [(None, "", ""); 8];
            let mut len = 0usize;
            let mut push = |g, k, l| {
                hints[len] = (g, k, l);
                len += 1;
            };
            match self.tab {
                ShellTab::Library => {
                    push(None, "Ctrl+F", t!("shell.hint_search"));
                    push(None, "Ctrl+Tab", t!("shell.hint_switch_tab"));
                    if state.focus.has_selected_game {
                        if ui.ctx().memory(|m| m.focused()).is_none() {
                            push(None, "Enter", t!("hint.play"));
                        }
                        push(None, "Esc", t!("shell.win_close"));
                    }
                }
                _ => {
                    push(None, "Ctrl+Tab", t!("shell.hint_switch_tab"));
                    push(None, "Esc", t!("hint.back"));
                }
            }
            shell_chrome::bottom_hint_bar(ui, &hints[..len], state.pad_style, &right)
        }
    }

    /// Renders a unified snackbar/toast inside `area` (used by Idle mode).
    /// Returns `Some((rect, dismissed))` when a toast was painted.
    pub fn draw_snack_pill(
        ctx: &egui::Context,
        area: Rect,
        text: &str,
        tone: SnackTone,
        at: Instant,
        duration: Option<Duration>,
    ) -> Option<(Rect, bool)> {
        let age = at.elapsed().as_secs_f32();
        let left = duration.map_or(f32::MAX, |l| l.as_secs_f32() - age);
        if left <= 0.0 {
            return None;
        }
        let fade = (age / 0.18).min(1.0).min(left / 0.3).clamp(0.0, 1.0);
        if fade < 1.0 && theme::effects() {
            ctx.request_repaint();
        }
        let (color, icon, _) = snack_style(tone);
        let (rect, dismissed) = shell_chrome::draw_toast_pill(
            ctx,
            area,
            34.0,
            (1.0 - fade) * 10.0,
            ToastSpec {
                text,
                color,
                icon,
                fade,
                dismissible: tone.is_error(),
                font_size: 13.5,
                strong_font: false,
                layer_salt: "snack",
            },
        );
        Some((rect, dismissed))
    }
}

pub(crate) fn snack_style(tone: SnackTone) -> (Color32, Icon, Option<Duration>) {
    match tone {
        SnackTone::Ok => (GOOD, Icon::Check, Some(Duration::from_secs(5))),
        SnackTone::Error => (BAD, Icon::Warning, None),
        SnackTone::PadConnected => (GOOD, Icon::Gamepad, Some(Duration::from_secs(4))),
        SnackTone::PadDisconnected => (WARN, Icon::Gamepad, Some(Duration::from_secs(4))),
    }
}
