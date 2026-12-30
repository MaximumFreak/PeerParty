//! Unified Idle-mode chrome, keyboard/pointer navigation, and toast lifecycle for [`ShellUi`].
//!
//! Used by both Windows (`shell_win`) and Linux/SteamOS (`eframe`) desktop/couch launchers
//! so out-of-game and in-game share ONE top bar, ONE bottom hint bar, ONE toast/snack
//! renderer, ONE tab transition engine, and ONE pointer/pad mode state machine.

use std::sync::Arc;
use std::time::Instant;

use eframe::egui::{self, Key};

use crate::app::{IdleShellUi, ShellUi};
use crate::backend::{AppBackend, NoopAppBackend};
use crate::desktop::DesktopState;
use crate::desktop_slot::DesktopSlot;
use crate::idle_bars::snack_style;
use crate::idle_types::IdleShortcutResult;
use crate::state::ShellToast;
use crate::types::{ShellMode, ShellTab, SnackTone};
use peerparty_rt::store::Settings;
use peerparty_ui_kit::nav;
use peerparty_ui_kit::shared::POINTER_EXIT_PAD_DIST;
use peerparty_ui_kit::widgets;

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
    #[expect(
        clippy::panic,
        reason = "documented panicking accessor; callers should use try_desktop for fallible access"
    )]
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
    #[expect(
        clippy::panic,
        reason = "documented panicking accessor; callers should use try_desktop_mut for fallible access"
    )]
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
                        widgets::set_nav_mode(&self.ctx, false);
                        *pad_mode = false;
                        self.input.last_nav_was_pad = false;
                    }
                }
                egui::Event::PointerButton { pos, .. } | egui::Event::Touch { pos, .. } => {
                    self.pointer.pad_pointer_anchor = Some(*pos);
                    widgets::set_nav_mode(&self.ctx, false);
                    *pad_mode = false;
                    self.input.last_nav_was_pad = false;
                }
                egui::Event::MouseWheel { .. } => {
                    widgets::set_nav_mode(&self.ctx, false);
                    *pad_mode = false;
                    self.input.last_nav_was_pad = false;
                }
                egui::Event::Key {
                    key: Key::Tab | Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight,
                    pressed: true,
                    ..
                } => {
                    widgets::set_nav_mode(&self.ctx, true);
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
                    widgets::set_nav_mode(ctx, true);
                    res.switched_tab = Some((next, true));
                }
            }
            for (k, tab) in [
                (Key::Num1, ShellTab::Library),
                (Key::Num2, ShellTab::Players),
                (Key::Num3, ShellTab::Settings),
            ] {
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, k)) {
                    widgets::set_nav_mode(ctx, true);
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
        crate::osk::can_open_osk_for(pad_mode, on_steamos)
    }

    /// Unified SteamOS on-screen keyboard trigger with 600 ms debounce using an explicit
    /// `on_steamos` flag (so callers owning `SteamOsState` stay in sync with `can_open_osk_for`).
    /// Returns `true` when OSK mode is active so callers suppress `Key::Enter` unfocus.
    pub fn trigger_osk_for_state(
        osk_last_at: &mut Option<Instant>,
        pad_mode: bool,
        on_steamos: bool,
    ) -> bool {
        crate::osk::trigger_osk_for_state(osk_last_at, pad_mode, on_steamos)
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
}
