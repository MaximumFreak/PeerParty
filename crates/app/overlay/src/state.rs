//! Overlay state struct and selection/toast/notice helpers.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use egui::{Color32, Rect};
use peerparty_input::pad::Style;
use peerparty_protocol::ipc::Notice;
use peerparty_rt::game_state::{Firewall, GameState, notice_text};

use crate::types::{BlockState, Page, PlayersMode, Row, Seats, Toast, toast_duration};

/// Controller-first in-game overlay UI state and software renderer entry point.
pub struct Overlay {
    /// Currently visible page.
    pub page: Page,
    /// Intent under which the Players page was opened.
    pub players_mode: PlayersMode,
    pub(crate) sel: usize,
    pub(crate) scroll_to_sel: bool,
    /// The selected row's `Row::key`, to find it again after a state update.
    pub(crate) sel_key: Option<String>,
    /// When the selected row went away and the selection moved to its neighbour: Select
    /// waits a moment (`MOVED_HOLD`), a press meant for the row that went doesn't act on
    /// the one that took its place.
    pub(crate) sel_moved: Option<Instant>,
    /// Latest synchronized game state from the hook.
    pub state: GameState,
    /// Display name of the running game.
    pub game_name: String,
    /// Active corner toast notifications.
    pub toasts: VecDeque<Toast>,
    /// Earliest expiry among `toasts`, used to skip `retain` on unexpired frames.
    pub(crate) next_toast_expire: Option<Instant>,
    /// What closes the overlay besides B (the footer).
    pub hotkey_hint: String,
    /// Controller glyph style for button prompts.
    pub style: Style,
    /// Optional contextual tip shown with the current page or row.
    pub tip: Option<String>,
    /// What just happened (an invite that went or couldn't), shown under the panel.
    pub notice: Option<(String, Instant)>,
    /// The firewall warning (mod.rs checks it), if any.
    pub firewall: Option<Firewall>,
    /// Where the panel was drawn last, in points.
    pub(crate) panel: Option<Rect>,
    /// Whether `frame` paints the panel's background itself (the host draws it once
    /// and keeps it instead: see `background`).
    pub paints_background: bool,
    pub(crate) block_state: BlockState,
    /// A split-screen session's players on this PC, for the Players page (the host
    /// fills it in while the overlay is open).
    pub seats: Option<Seats>,
    /// Whether this pane's game audio is muted via `AudioMixer`.
    pub audio_muted: bool,
    /// Optional active audio output label shown in the compact overlay's Game Audio row (Linux).
    pub audio_output: Option<String>,
    /// Live per-copy FPS from `PerfMonitor`.
    pub fps: Option<f32>,
    /// Live per-copy frame time in milliseconds from `PerfMonitor`.
    pub frame_ms: Option<f32>,
    /// True in composited sessions so players on non-main or shared monitors have a
    /// 1-press escape hatch to the full Unified Shell (`ShellUi`).
    pub can_open_full_menu: bool,
    /// The session shows one copy, so the full menu has no Layout tab.
    pub single_copy: bool,
    /// Optional monitor badge (e.g. `"M2"`) when running across multiple monitors.
    pub monitor_label: Option<String>,
    /// Reusable scratch buffer for frame row construction.
    pub(crate) rows_buf: Vec<Row>,
}

impl Overlay {
    /// Creates a new overlay instance for `game_name`.
    pub fn new(game_name: String) -> Overlay {
        Overlay {
            page: Page::Players,
            players_mode: PlayersMode::Normal,
            sel: 0,
            scroll_to_sel: false,
            sel_key: None,
            sel_moved: None,
            state: GameState::default(),
            game_name,
            toasts: VecDeque::new(),
            next_toast_expire: None,
            hotkey_hint: "Esc".into(),
            style: Style::Xbox,
            tip: None,
            notice: None,
            firewall: None,
            panel: None,
            paints_background: true,
            block_state: BlockState::Idle,
            seats: None,
            audio_muted: false,
            audio_output: None,
            fps: None,
            frame_ms: None,
            can_open_full_menu: false,
            single_copy: false,
            monitor_label: None,
            rows_buf: Vec::new(),
        }
    }

    /// Returns `true` when the Players page was opened from the game's invite flow.
    pub fn invite_mode(&self) -> bool {
        self.players_mode == PlayersMode::Invite
    }

    /// Zero-based player slot for this overlay (used for accent color and `P{n}` badge).
    pub fn player_slot(&self) -> usize {
        self.seats
            .as_ref()
            .map_or(self.state.me_slot as usize, |s| s.me)
    }

    /// Distinct player accent color matching Layout Studio and Shell UI.
    pub fn player_accent(&self) -> Color32 {
        let colors = peerparty_ui_kit::theme::PLAYER_COLORS;
        colors
            .get(self.player_slot() % colors.len())
            .copied()
            .unwrap_or(Color32::WHITE)
    }

    /// Opens the overlay at `page`, optionally entering invite mode on the Players page.
    pub fn open(&mut self, page: Page, invite_mode: bool) {
        self.page = page;
        self.players_mode = if invite_mode {
            PlayersMode::Invite
        } else {
            PlayersMode::Normal
        };
        self.sel = 0;
        self.scroll_to_sel = true;
        self.sel_key = None;
        self.sel_moved = None;
    }

    /// Puts the selection back on its row after the rows changed under it (the hook's
    /// state adds and removes invites and problem rows above it). A row that is gone
    /// leaves the selection on the nearest one, for which Select waits a moment.
    pub(crate) fn follow_at(&mut self, rows: &[Row], now: Instant) {
        let Some(key) = self.sel_key.as_deref() else {
            return;
        };
        if rows
            .get(self.sel)
            .is_some_and(|r| r.selectable && r.key() == key)
        {
            return;
        }
        if let Some(i) = rows.iter().position(|r| r.selectable && r.key() == key) {
            self.sel = i;
        } else {
            let at = self.sel;
            if let Some(i) = rows
                .iter()
                .enumerate()
                .filter_map(|(i, r)| r.selectable.then_some(i))
                .min_by_key(|&i| i.abs_diff(at))
            {
                self.sel = i;
            }
            self.sel_moved = Some(now);
        }
        self.sel_key = rows.get(self.sel).filter(|r| r.selectable).map(Row::key);
        self.scroll_to_sel = true;
    }

    /// The hook's result to show (`note`).
    pub fn notice(&mut self, note: &Notice, visible: bool) {
        let (title, detail) = notice_text(note);
        self.note(title, detail, visible);
    }

    /// A result to show: under the panel while it's open, else as a notification.
    pub fn note(&mut self, title: String, detail: String, visible: bool) {
        if visible {
            let d = toast_duration(&title, &detail);
            self.notice = Some((format!("{title}: {detail}"), Instant::now() + d));
        } else {
            self.toast(title, detail);
        }
    }

    pub(crate) fn note_toast_expire(&mut self, at: Instant) {
        self.next_toast_expire = Some(match self.next_toast_expire {
            Some(cur) => cur.min(at),
            None => at,
        });
    }

    pub(crate) fn prune_toasts_at(&mut self, now: Instant) {
        if self.toasts.is_empty() {
            self.next_toast_expire = None;
            return;
        }
        if self.next_toast_expire.is_some_and(|t| now < t) {
            return;
        }
        let mut next: Option<Instant> = None;
        self.toasts.retain(|t| {
            let keep = t.until > now;
            if keep {
                next = Some(match next {
                    Some(cur) => cur.min(t.until),
                    None => t.until,
                });
            }
            keep
        });
        self.next_toast_expire = next;
    }

    /// Queues a transient corner notification (keeping at most 3 visible).
    pub fn toast(&mut self, title: impl Into<String>, detail: impl Into<String>) {
        let (title, detail) = (title.into(), detail.into());
        let d = toast_duration(&title, &detail);
        let now = Instant::now();
        self.prune_toasts_at(now);
        let until = now + d;
        self.toasts.push_back(Toast {
            title,
            detail,
            until,
        });
        self.note_toast_expire(until);
        if self.toasts.len() > 3 {
            self.toasts.pop_front();
        }
    }

    /// Toasts that couldn't be seen for `d` stay that much longer.
    pub fn delay_toasts(&mut self, d: Duration) {
        if self.toasts.is_empty() {
            self.next_toast_expire = None;
            return;
        }
        let mut next: Option<Instant> = None;
        for t in &mut self.toasts {
            t.until += d;
            next = Some(match next {
                Some(cur) => cur.min(t.until),
                None => t.until,
            });
        }
        self.next_toast_expire = next;
    }

    /// Returns `true` if any corner toast notification has not yet expired.
    pub fn has_toasts(&self) -> bool {
        if self.toasts.is_empty() {
            return false;
        }
        let now = Instant::now();
        if self.next_toast_expire.is_some_and(|t| now < t) {
            return true;
        }
        self.toasts.iter().any(|t| t.until > now)
    }
}
