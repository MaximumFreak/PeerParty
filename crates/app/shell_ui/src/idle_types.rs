//! Leaf data types for Idle-mode chrome and keyboard shortcuts.
//!
//! Extracted from `idle.rs` so `desktop::chrome` and other modules do not import back into
//! `idle` (breaking the `app -> state -> desktop -> chrome -> idle -> app` cycle).

use std::sync::Arc;

use eframe::egui::{self, Color32, Rect};

use crate::types::ShellTab;
use peerparty_input::pad::Style;
use peerparty_ui_kit::shell_chrome::WindowChromeAction;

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
    pub pad_tooltip: Arc<str>,
    /// Short room connection status summary.
    pub room_summary: Arc<str>,
    /// Optional status dot color for the room pill.
    pub room_dot: Option<Color32>,
    /// Formatted app version string.
    pub version_tag: &'static str,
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

/// Actions and widget metadata emitted by [`crate::ShellUi::draw_idle_top_bar`].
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
    pub version_tag: &'static str,
    /// Focus and selection flags.
    pub focus: IdleBottomBarFocus,
    /// Whether pressing Start can launch the selected game.
    pub can_start_play: bool,
    /// Whether to show the page-scroll trigger hint.
    pub show_page_hint: bool,
    /// Open modal flags.
    pub modals: IdleBottomBarModals,
}

/// Global keyboard shortcuts resolved by [`crate::ShellUi::handle_idle_shortcuts`].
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
