//! Core launcher UI state enums and focused sub-structs extracted from `ui/mod.rs`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use eframe::egui;
use peerparty_launcher_scan::compat;
use peerparty_launcher_ui_kit::{padgate, pads, shared};

use super::icons::Icon;
use super::scan::Source;
use super::{SnackTone, SwitchGameRequest, input_stage, saves, settings, store, welcome};
use crate::t;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum View {
    Library,
    Together,
    Settings,
}

impl View {
    pub(crate) const ALL: [View; 3] = [View::Library, View::Together, View::Settings];

    pub(crate) fn name(self) -> &'static str {
        match self {
            View::Library => t!("nav.library"),
            View::Together => t!("nav.together"),
            View::Settings => t!("nav.settings"),
        }
    }

    pub(crate) fn icon(self) -> Icon {
        match self {
            View::Library => Icon::Library,
            View::Together => Icon::People,
            View::Settings => Icon::Settings,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Category {
    All,
    Recent,
    Multiplayer,
    Source(Source),
    Hidden,
}

pub(crate) enum Action {
    Select(String),
    Play(String),
    Hide(String, bool),
    Reveal(PathBuf),
    MakeBat(String),
    /// Let the game through Windows Firewall (and on public networks too).
    FixFirewall(PathBuf, bool),
    /// The Saves card's (saves.rs).
    Saves(String, saves::Op),
    /// Start a one-click GitHub Gist log upload and jump to Settings > Help.
    UploadLogs,
    /// Dismiss the post-run diagnostic banner for a game.
    DismissDiag(String),
}

/// Destructive two-step confirmation buttons protected by controller hold-to-confirm.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DangerConfirm {
    CloseAll = 0,
    LeaveRoom = 1,
    UnblockAll = 2,
}

impl DangerConfirm {
    pub(crate) const ALL: [DangerConfirm; 3] = [
        DangerConfirm::CloseAll,
        DangerConfirm::LeaveRoom,
        DangerConfirm::UnblockAll,
    ];
}

/// A short message at the bottom of the window.
pub(crate) struct Snack {
    pub(crate) text: String,
    pub(crate) tone: SnackTone,
    pub(crate) at: Instant,
}

impl Snack {
    /// How long it shows. A problem stays until it's dismissed (or another snack takes
    /// its place): some are instructions to follow, like the firewall fix's.
    pub(crate) fn lasts(&self) -> Option<Duration> {
        match self.tone {
            SnackTone::Ok => Some(Duration::from_secs(5)),
            SnackTone::PadConnected | SnackTone::PadDisconnected => Some(Duration::from_secs(4)),
            SnackTone::Error => None,
        }
    }
}

/// Static compatibility scan request for one game, off the UI thread.
pub(crate) struct CompatJob {
    pub(crate) key: String,
    pub(crate) exe: PathBuf,
    pub(crate) dir: PathBuf,
}

pub(crate) struct CompatDone {
    pub(crate) key: String,
    pub(crate) exe: PathBuf,
    pub(crate) info: compat::CompatInfo,
}

/// Pending background post-run diagnostic job.
pub(crate) struct PendingDiag {
    pub(crate) key: String,
    pub(crate) players: u8,
    pub(crate) run_duration: Duration,
    pub(crate) rx: Receiver<crate::diagnostics::RunDiagnosis>,
}

/// Async per-game folder program list (`mainexe::programs`), loaded off the UI thread
/// when the program picker menu opens.
#[derive(Default)]
pub(crate) enum ProgramsState {
    #[default]
    Empty,
    Loading(String, Vec<PathBuf>, Receiver<Vec<PathBuf>>),
    Ready(String, Vec<PathBuf>),
}

/// Async root-folder executable scan (`mainexe::root_programs`), loaded off the UI thread
/// when viewing a folder game whose auto-picked program lives in a subfolder.
#[derive(Default)]
pub(crate) enum RootExesState {
    #[default]
    Empty,
    Loading(String, Receiver<Vec<PathBuf>>),
    Ready(String, Vec<PathBuf>),
}

/// Controller & keyboard navigation state.
pub(crate) struct InputNav {
    /// Controllers, for picking a game from the couch.
    pub(crate) pads: pads::PadThread,
    /// Which presses count (only while this window is in front).
    pub(crate) pad_gate: padgate::PadGate,
    pub(crate) repeat: shared::RepeatTimer,
    /// Hold-to-repeat timer for LT/RT Library page-jump navigation.
    pub(crate) trig_repeat: shared::RepeatTimer,
    /// Controller presses for the game grid, from the input hook.
    pub(crate) pad_fire: u32,
    /// Page-jump delta (`-1` LT, `+1` RT) queued for the Library grid/list.
    pub(crate) pad_page_jump: i32,
    /// Smooth vertical scroll delta (egui points/frame) from right-stick deflection.
    pub(crate) pad_scroll_y: f32,
    /// The controller was the last thing used (its hints show).
    pub(crate) pad_mode: bool,
    /// Anchor pointer position used to ignore synthetic startup/refocus `PointerMoved`
    /// events and sub-threshold jitter while `pad_mode` is active.
    pub(crate) last_pointer_pos: Option<egui::Pos2>,
    /// The first control of the page just opened takes the focus (controller, keyboard).
    pub(crate) focus_first: bool,
    /// The game panel's Play button takes the focus.
    pub(crate) focus_play: bool,
    /// Returns focus to `Configure…` in the game drawer after closing `InputStage`.
    pub(crate) focus_configure: bool,
    /// Focus saved before opening a modal (e.g. `InputStage`) so dismissal restores it.
    pub(crate) saved_focus: Option<egui::Id>,
    /// Interactive control IDs inside `unified_top_bar` this frame.
    pub(crate) shell_bar_ids: HashSet<egui::Id>,
    /// Debounce timestamp for explicit `A`-press Steam OSK invocation (prevents spam).
    pub(crate) osk_last_at: Option<Instant>,
    /// Snapshot of connected controllers (`(id, label)`) and generation counter for toasts.
    pub(crate) known_pads: Vec<(String, String)>,
    pub(crate) known_pads_gen: u64,
    /// Startup timestamp so initial controller enumeration never triggers a connect toast.
    pub(crate) started_at: Instant,
    /// Focus-delta haptic tracking: fires `Haptic::Tick` only when focus or a focused
    /// control's value actually changes after forwarding directional controller keys.
    pub(crate) nav_haptic_armed: bool,
    pub(crate) nav_prev_focus: Option<egui::Id>,
    /// Active destructive confirmation button IDs indexed by `DangerConfirm as usize` + hold state.
    pub(crate) danger_confirm_btns: [Option<egui::Id>; 3],
    pub(crate) close_hold: shared::HoldConfirm,
    /// Recording the overlay's controller chord (Settings > Overlay): when it began, the
    /// buttons held, and since when. The controller doesn't navigate meanwhile.
    pub(crate) recording: Option<(Instant, u32, Instant)>,
    /// Detecting a physical device for a split-screen player: `(game_key, player_slot, armed)`.
    /// While active, controller presses bind that player instead of navigating the launcher.
    pub(crate) binding_input: Option<(String, usize, bool)>,
}

impl InputNav {
    pub(crate) fn start(ctx: egui::Context) -> InputNav {
        InputNav {
            pads: pads::PadThread::start(ctx),
            pad_gate: padgate::PadGate::default(),
            repeat: shared::RepeatTimer::default(),
            trig_repeat: shared::RepeatTimer::with_cadence(
                Duration::from_millis(360),
                Duration::from_millis(240),
            ),
            pad_fire: 0,
            pad_page_jump: 0,
            pad_scroll_y: 0.0,
            pad_mode: false,
            last_pointer_pos: None,
            focus_first: false,
            focus_play: false,
            focus_configure: false,
            saved_focus: None,
            shell_bar_ids: HashSet::new(),
            osk_last_at: None,
            known_pads: Vec::new(),
            known_pads_gen: 0,
            started_at: Instant::now(),
            nav_haptic_armed: false,
            nav_prev_focus: None,
            danger_confirm_btns: [None; 3],
            close_hold: shared::HoldConfirm::default(),
            recording: None,
            binding_input: None,
        }
    }
}

/// Active top-level view, Settings sub-tab, and slide/drawer transition timers.
pub(crate) struct ViewState {
    pub(crate) current: View,
    pub(crate) anim_at: Option<Instant>,
    pub(crate) slide_dir: f32,
    pub(crate) details_anim_at: Option<Instant>,
    /// Settings' open section.
    pub(crate) settings_tab: settings::Tab,
    pub(crate) settings_tab_anim_at: Option<Instant>,
    pub(crate) settings_tab_slide_dir: f32,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            current: View::Library,
            anim_at: None,
            slide_dir: 0.0,
            details_anim_at: None,
            settings_tab: settings::Tab::General,
            settings_tab_anim_at: None,
            settings_tab_slide_dir: 0.0,
        }
    }
}

/// Active modal dialogs and transient snackbar/toast overlays.
#[derive(Default)]
pub(crate) struct ModalState {
    pub(crate) snack: Option<Snack>,
    /// The first-run setup, while it shows.
    pub(crate) welcome: Option<welcome::Welcome>,
    /// The visual Input Stage modal for split-screen devices, while open.
    pub(crate) input_stage: Option<input_stage::InputStage>,
    /// Pending confirmation to close the current live session and launch another game.
    pub(crate) pending_switch_game: Option<SwitchGameRequest>,
}

/// In-memory post-run diagnostic results and background diagnostic receivers.
#[derive(Default)]
pub(crate) struct DiagState {
    /// In-memory post-run diagnostic results keyed by `store::key_of(&g.exe)`.
    pub(crate) results: HashMap<String, crate::diagnostics::RunDiagnosis>,
    /// Background post-run diagnostic jobs awaiting completion.
    pub(crate) pending: Vec<PendingDiag>,
}

/// Unified GPU Shell & embedded live-session launch and deferred-scan coordination.
pub(crate) struct ShellState {
    /// True inside the native Unified GPU Shell: split-screen launches run in-process
    /// rather than spawning a separate window/process.
    pub(crate) inprocess_split_enabled: bool,
    /// Queued in-process split-screen launch `(key, name, cli_args, players)` picked up by
    /// the Unified GPU Shell loop after cover art has been evicted.
    pub(crate) pending_inprocess_split: Option<(String, String, Vec<String>, u8)>,
    /// True while this `App` is embedded inside a live in-game `ShellUi` session.
    pub(crate) embedded_live_session: bool,
    /// Whether `lib` has already kicked off a disk scan (embedded CLI launches defer it
    /// until the user actually opens the Library tab).
    pub(crate) library_scan_started: bool,
}

impl ShellState {
    pub(crate) fn new(scan: bool) -> Self {
        Self {
            inprocess_split_enabled: false,
            pending_inprocess_split: None,
            embedded_live_session: false,
            library_scan_started: scan,
        }
    }
}

/// Window placement debounce, custom Win32 chrome, couch/Gamescope scaling, and suspend tracking.
pub(crate) struct WindowState {
    /// The window's new place and since when it's been there, saved once it settles
    /// (not on every step of a drag).
    pub(crate) settling: Option<(store::WindowPlace, Instant)>,
    /// True when hosted inside `shell_win`'s borderless custom-chrome window (not couch fullscreen).
    pub(crate) custom_chrome: bool,
    /// Current OS maximized state (for custom title-bar Maximize/Restore glyph & toggle).
    pub(crate) maximized: bool,
    /// Empty top-bar spacer rect (logical points) exposed to `shell_win` for native `HTCAPTION` drag.
    #[cfg(windows)]
    pub(crate) titlebar_drag_rect: Option<egui::Rect>,
    /// True when running in Linux / SteamOS couch fullscreen mode (drives dynamic dock/undock zoom).
    #[cfg(not(windows))]
    pub(crate) couch_mode: bool,
    /// Last physical viewport width (pixels) used to compute couch zoom.
    #[cfg(not(windows))]
    pub(crate) last_couch_phys_w: u32,
    /// Last physical viewport height (pixels) used to compute couch zoom.
    #[cfg(not(windows))]
    pub(crate) last_couch_phys_h: u32,
    /// Last observed `native_pixels_per_point * 1000` used to cancel native DPI double-scaling.
    #[cfg(not(windows))]
    pub(crate) last_couch_native_milli: u32,
    /// Last applied couch zoom factor (avoids redundant `set_zoom_factor` calls).
    #[cfg(not(windows))]
    pub(crate) last_couch_zoom: f32,
    /// True while the Gamescope launcher window is hidden so a child session owns the screen.
    #[cfg(unix)]
    pub(crate) hidden_for_session: bool,
    /// Last observed Linux kernel suspend offset (`CLOCK_BOOTTIME - CLOCK_MONOTONIC`)
    /// so waking a Steam Deck from sleep forces a Gamescope viewport zoom resync.
    #[cfg(target_os = "linux")]
    pub(crate) last_suspend_secs: u64,
}

impl WindowState {
    pub(crate) fn new() -> Self {
        Self {
            settling: None,
            custom_chrome: false,
            maximized: false,
            #[cfg(windows)]
            titlebar_drag_rect: None,
            #[cfg(not(windows))]
            couch_mode: false,
            #[cfg(not(windows))]
            last_couch_phys_w: 0,
            #[cfg(not(windows))]
            last_couch_phys_h: 0,
            #[cfg(not(windows))]
            last_couch_native_milli: 0,
            #[cfg(not(windows))]
            last_couch_zoom: 1.0,
            #[cfg(unix)]
            hidden_for_session: false,
            #[cfg(target_os = "linux")]
            last_suspend_secs: crate::backend::linux::pads::suspend_secs(),
        }
    }

    #[cfg(not(windows))]
    pub(crate) fn invalidate_couch_zoom(&mut self) {
        self.last_couch_phys_w = 0;
        self.last_couch_phys_h = 0;
        self.last_couch_native_milli = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snack_lasts_matches_tone() {
        let now = Instant::now();
        let ok = Snack {
            text: "ok".into(),
            tone: SnackTone::Ok,
            at: now,
        };
        let pad_in = Snack {
            text: "pad".into(),
            tone: SnackTone::PadConnected,
            at: now,
        };
        let pad_out = Snack {
            text: "pad".into(),
            tone: SnackTone::PadDisconnected,
            at: now,
        };
        let err = Snack {
            text: "err".into(),
            tone: SnackTone::Error,
            at: now,
        };
        assert_eq!(ok.lasts(), Some(Duration::from_secs(5)));
        assert_eq!(pad_in.lasts(), Some(Duration::from_secs(4)));
        assert_eq!(pad_out.lasts(), Some(Duration::from_secs(4)));
        assert_eq!(err.lasts(), None);
    }

    #[test]
    fn view_state_and_shell_state_defaults() {
        let views = ViewState::default();
        assert_eq!(views.current, View::Library);
        assert_eq!(views.settings_tab, settings::Tab::General);
        assert!(views.anim_at.is_none());
        assert!(views.details_anim_at.is_none());

        let shell_scan = ShellState::new(true);
        assert!(shell_scan.library_scan_started);
        assert!(!shell_scan.embedded_live_session);
        assert!(!shell_scan.inprocess_split_enabled);

        let shell_deferred = ShellState::new(false);
        assert!(!shell_deferred.library_scan_started);
    }
}
