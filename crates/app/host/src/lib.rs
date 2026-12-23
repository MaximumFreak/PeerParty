//! What peerparty.exe does while the game it started runs: it already waits for the
//! game (to hand its exit code to a .bat or Steam), so it also hosts the overlay.
//!
//! - The pipe to the hook (pipe.rs): the game's state comes in, commands go out.
//! - Opening: the stores' hotkeys (Shift+Tab, Shift+F3, ...) and the controller's
//!   Home / Xbox Guide button (any controller's) or View + Menu held, while the game is
//!   in front; or the game
//!   itself (its invite dialog, its friends button).
//! - While open: keyboard and mouse come from low-level hooks (input.rs), controllers are
//!   read here (pad.rs) and held back from the game by the hook; the pages (ui.rs) are
//!   drawn by egui into a software canvas (raster.rs), shown in a layered window over the
//!   game (window.rs) or, for exclusive fullscreen, inside the game's frames (frame.rs).
//! - Closed: nothing is drawn and nothing is hooked. Corner notifications (an invite, a
//!   player arriving) are drawn alone in a small window.
//!
//! The game's own frame rate is never touched: everything here runs in this process,
//! and while the overlay is closed this process only checks a few keys and controllers
//! 30 times a second while the game is in front.
//!
//! One loop hosts every copy of the game a run started (`SessionHost`): one alone
//! (`run`), or several sharing the screen (`run_session`). Its parts:
//!
//! - instance.rs (`InstanceConn`): each copy's connection, state, frame and input blocks.
//! - input_hub.rs (`InputHub`): the controllers, keyboards and mice, read once for all
//!   of them, and what each copy's virtual input block says.
//! - overlay_render.rs (`OverlayRenderer`): drawing the overlay and its notifications.
//! - firewall_watch.rs (`FirewallWatcher`) and prefs_sync.rs (`PrefsSync`): the firewall
//!   checks and fixes, and saving the overlay's settings changes.
//! - compositor.rs (`CompositorWindow`): split screen as panes of one window.
//!
//! Each copy has an overlay of its own (`PaneOverlay`): its own state, pages and
//! notifications, drawn over its own pane, and commands go to its own hook. In a
//! split-screen session each player opens and works theirs with the controller their
//! copy was given, while the others play on; the PC's keyboard and mouse work the
//! overlay of the copy in front (`focus`).
//!
//! The desktop around the game is desktop.rs's (the game's window, the foreground, the
//! keyboard). On Linux the game runs under Wine, usually in Gamescope: the overlay is
//! drawn inside its frames only, worked with controllers (evdev), and the keyboard
//! hooks, the window over the game and Game Bar are stand-ins (unix.rs).

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub mod session_handoff;
pub use session_handoff::SessionHandoff;
#[cfg(windows)]
pub mod shell_bridge;

pub(crate) use peerparty_sys::audio;
pub mod compositor;
pub(crate) use peerparty_display::desktop;
mod firewall_watch;
pub(crate) use peerparty_gfx::frame;
pub(crate) use peerparty_gfx::gpu_egui;
pub(crate) use peerparty_input::input_hub;
mod instance;
pub(crate) use peerparty_layout as layout_studio;
mod overlay_render;
pub(crate) use peerparty_input::pad;
pub mod perf;
mod platform;
mod tracked;
pub(crate) use peerparty_perf::hud as perf_hud;
pub(crate) use peerparty_shell_ui as shell_ui;
pub mod pipe;
mod prefs_sync;
pub(crate) use peerparty_gfx::raster;
mod render;
pub(crate) use peerparty_gfx::ring;
pub(crate) use peerparty_overlay as ui;

pub use platform::crate_exports::*;
pub use platform::exports::*;

use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

use eframe::egui;
use peerparty_protocol::ipc::{HookMsg, HostMsg};
use peerparty_protocol::session::{InputAssignment, InstanceId, InstanceSpec, PaneRect, PaneSlot};

pub use compositor::{CompositorWindow, MonitorBounds, MonitorInfo};
pub use desktop::Ended;
use desktop::Rect;
pub use input_hub::InputBlock;
pub use peerparty_protocol::session::LayoutPreset;
pub use ring::pixel_frames;

use audio::AudioMixer;
use firewall_watch::{FirewallEvent, FirewallWatcher};
use input_hub::InputHub;
use instance::{FocusHistory, InstanceConn, Surface, Viewport};
use layout_studio::{LayoutStudio, PlayerInfo, StudioAction, StudioInfo, StudioPad, StudioSync};
use overlay_render::{FRAME_GAP, OverlayRenderer, scale_for};
use peerparty_rt::launch_types::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding, SlotInput, StaggerMode,
};
use peerparty_rt::store::Prefs;
use peerparty_sys::firewall;
use prefs_sync::PrefsSync;
use tracked::Tracked;
use ui::{Cmd, Nav, Overlay, Page};

const VK_SHIFT: i32 = 0x10;
const VK_MENU: i32 = 0x12;
const VK_ESCAPE: i32 = 0x1B;
const VK_TAB: u32 = 0x09;
const VK_F1: u32 = 0x70;
const VK_F2: u32 = 0x71;
const VK_F3: u32 = 0x72;

/// Current OS mouse pointer coordinates relative to `mon` (physical pixels), if available.
fn current_cursor_rel_to(mon_idx: usize, mon: MonitorBounds) -> Option<(i32, i32)> {
    platform::current_cursor_rel_to(mon_idx, mon)
}

/// Whether `pid` belongs to Xbox Game Bar (which can momentarily take focus or overlay
/// the screen when the Xbox Guide button is pressed).
fn is_gamebar_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let Some(exe) = peerparty_rt::os::process_exe(pid) else {
        return false;
    };
    let Some(name) = exe.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.eq_ignore_ascii_case("gamebar.exe")
        || name.eq_ignore_ascii_case("xboxgamebarwidgets.exe")
        || name.eq_ignore_ascii_case("gamebarftserver.exe")
}

fn fg_process_label(pid: u32, none: bool) -> String {
    if none || pid == 0 {
        return "no foreground window".into();
    }
    if pid == std::process::id() {
        return "PeerParty".into();
    }
    peerparty_rt::os::process_exe(pid)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| format!("pid {pid}"))
}
pub const CHORD_HOLD: Duration = Duration::from_secs(1);
/// Controller buttons (not the d-pad or the stick folded into it) still down when the
/// overlay closes, the Start or B that closed it most often: the game's controllers stay
/// held back until they're up, or this long (the hook gives up after 2 s by itself).
const PAD_BUTTONS: u32 = !(pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT);
const PADS_HELD_MAX: Duration = Duration::from_secs(1);
/// `SessionHost::hotkeys`, by name.
const HOTKEY_NAMES: [&str; 4] = ["Shift+Tab", "Shift+F3", "Shift+F1", "Shift+F2"];
/// The store whose own in-game overlay opens on each of `HOTKEY_NAMES` (the hook's
/// `foreign` names), and its name for a player.
const HOTKEY_OWNERS: [(&str, &str); 4] = [
    ("steam", "Steam"),
    ("epic", "Epic"),
    ("ea", "EA"),
    ("ubisoft", "Ubisoft"),
];
/// A split-screen session's keys, with Ctrl+Alt held while its window or a copy is in
/// front: L the next layout, Z the focused copy on the whole window, 1 to 9 and 0 (the
/// number row's, then the number pad's) the focus to copies 1–10, E the live Layout
/// Studio, `[` / `]` to step focus across all copies (including 11–16), and P to cycle
/// the in-game performance HUD.
const SESSION_KEYS: [i32; 26] = [
    0x4C, 0x5A, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x61, 0x62, 0x63, 0x64, 0x65,
    0x66, 0x67, 0x68, 0x69, 0x45, 0x30, 0x60, 0xDB, 0xDD, 0x50,
];

/// Smart ready-gate launch staggering timings: wait for the previous copy to create its
/// window (plus a brief settle) or render its first frame, with a safety timeout.
const SMART_STAGGER_WINDOW_SETTLE: Duration = Duration::from_millis(500);
const SMART_STAGGER_MAX: Duration = Duration::from_secs(8);
const SMART_STAGGER_ABORT_WINDOW: Duration = Duration::from_secs(5);

mod session_actions;
mod session_host;
mod session_host_ui;
mod session_input;
mod session_input_seats;
mod session_ipc;
mod session_launch;
mod session_loop;
mod session_overlay;
mod session_shell;
mod session_shell_frame;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod session_tests_input;
#[cfg(test)]
mod session_tests_monitors;
#[cfg(test)]
mod session_tests_state;
mod session_util;

use session_host::{ShellPresentMode, prepare};
#[cfg(test)]
pub(crate) use session_util::should_open_full_shell_on_trigger;
pub(crate) use session_util::{
    COUCH_CHORD_HOLD, ctrl_alt, effective_chord, full_shell_monitor_on_trigger, guide_opens,
    should_open_launching_shell,
};
pub use session_util::{COUCH_DEFAULT_CHORD, is_couch_session, print_pads};
use session_util::{down, draws_inside, firewall_row, game_title, pads_let_go};

use session_launch::usable_hotkeys;
pub use session_launch::{
    PendingSpawner, PrewarmedInput, SessionLaunch, SessionLook, create_input_block_for_slot,
    initial_session_monitors, run, run_session,
};
pub use session_launch::{RECORD_FOR, SessionSpawnError};

pub use peerparty_rt::shell_state::{StopCopy, close_session};

/// How long the copies have to close (and save) after being asked before they're ended.
const CLOSE_WAIT: Duration = Duration::from_secs(6);
/// Hard cap after `terminate_instances` (`SIGKILL`/forced close) before the session loop
/// detaches any wedged child so SteamOS handoff can always return to Gaming Mode.
const FORCE_CLOSE_WAIT: Duration = Duration::from_secs(4);

/// Keys and mouse buttons pressed in a player's pane, with no controller of theirs, that
/// make them a keyboard player (`SessionHost::watch_keyboard`): one non-modifier keyboard
/// key (a player who presses a key before any controller expects to be the keyboard
/// player), or 4 combined key/mouse presses (more than a click or two focusing the pane).
const KBM_PLAYER_PRESSES: u64 = 4;
const KBM_PLAYER_KEY_PRESSES: u64 = 1;

/// Where the keyboard's presses were counted (`SessionHost::watch_keyboard`).
#[derive(Default)]
struct KbmSeen {
    /// `InputHub::kbm_presses` at the last tick.
    last: u64,
    /// `InputHub::kbm_key_presses` at the last tick.
    last_keys: u64,
    /// The pane they were counted for, and how many.
    pane: usize,
    count: u64,
    key_count: u64,
}

/// One copy's overlay: its pages and notifications, whether it's open, and how it's
/// worked and drawn. Each player in a split-screen session has their own: opened by
/// their own controller (or the PC's keyboard while their pane has the focus), drawn
/// over their own pane, and holding back their own copy's input alone while the others
/// play on.
struct PaneOverlay {
    overlay: Overlay,
    render: OverlayRenderer,
    visible: bool,
    nav: PaneNav,
    /// While its toasts wait for the game to come back to the front: when they last did.
    toasts_held: Option<Instant>,
    /// Last `HostMsg::Hotkeys` sent to this pane (None until first sync).
    sent_hotkeys: Option<Vec<u32>>,
}

impl PaneOverlay {
    fn new(game: String) -> PaneOverlay {
        PaneOverlay {
            overlay: Overlay::new(game),
            render: OverlayRenderer::new(),
            visible: false,
            nav: PaneNav::new(),
            toasts_held: None,
            sent_hotkeys: None,
        }
    }
}

/// Hold-chord edge tracker for opening a pane's overlay with a controller chord.
#[derive(Clone, Copy, Default)]
enum ChordState {
    #[default]
    Idle,
    Holding {
        since: Instant,
    },
    Fired,
}

/// A pane's overlay's own navigation while it's open, and the edges of what its
/// controller opens it with while it's closed: the pointer, a chord held or recorded.
struct PaneNav {
    cursor: egui::Pos2,
    /// Whether the overlay's pointer shows: only once the mouse moves or clicks after
    /// opening, and hidden again when the controller or keyboard navigates.
    pointer: bool,
    /// A click that only showed the pointer: its release is swallowed too (left or not).
    click_shown: Option<bool>,
    /// Its controller's buttons at the last tick (`SessionHost::pane_pad`).
    pad_prev: u32,
    /// The overlay closed with controller buttons down (`PAD_BUTTONS`), at this time; or,
    /// while it's open, it opened with them down (the game reads its HID controllers as
    /// they are until they're up, hook overlay.rs).
    pads_held: Option<Instant>,
    /// The page the game asked for since the overlay opened (`HookMsg::Open`): asked
    /// again, the overlay stays where its player has gone on it.
    game_asked: Option<String>,
    chord: ChordState,
    repeat: peerparty_ui_kit::shared::RepeatTimer,
}

impl PaneNav {
    fn new() -> PaneNav {
        PaneNav {
            cursor: egui::Pos2::new(400.0, 300.0),
            pointer: false,
            click_shown: None,
            pad_prev: 0,
            pads_held: None,
            game_asked: None,
            chord: ChordState::Idle,
            repeat: peerparty_ui_kit::shared::RepeatTimer::default(),
        }
    }
}

use peerparty_ui_kit::shared::{EdgeLatch, KeyEdges};

/// The PC's keyboard's edges, the same for every pane (it works the focused one's
/// overlay): the opening hotkeys, Shift, and a split-screen session's keys.
struct NavState {
    keys_down: KeyEdges<4>,
    /// Closing hotkeys (`HOTKEY_NAMES`) held at the last tick while the focused overlay
    /// is open (rising-edge fallback alongside the low-level keyboard hook).
    close_keys_down: KeyEdges<4>,
    /// Esc held at the last tick while the focused overlay is open (same fallback).
    esc_down: EdgeLatch,
    shift: bool,
    alt: bool,
    /// Opening hotkeys held at the last tick, seen whether or not they could open the
    /// overlay, so a press that couldn't says why in the game's log.
    diag_keys: KeyEdges<4>,
    /// Some controller's Home / Guide was down at the last tick, the same for Home.
    diag_home: EdgeLatch,
    /// A split-screen session's keys held at the last tick (`SESSION_KEYS`).
    session_keys: KeyEdges<{ SESSION_KEYS.len() }>,
    /// When Home last went down on a controller a copy was given (`real_homes`).
    given_home_at: Option<Instant>,
    /// Steam Deck Quick Access ("...") button held at the last tick (rising-edge latch).
    qam_down: EdgeLatch,
}

impl NavState {
    fn new() -> NavState {
        NavState {
            keys_down: KeyEdges::new(false),
            close_keys_down: KeyEdges::latched(),
            esc_down: EdgeLatch::latched(),
            shift: false,
            alt: false,
            diag_keys: KeyEdges::new(false),
            diag_home: EdgeLatch::latched(),
            session_keys: KeyEdges::latched(),
            given_home_at: None,
            qam_down: EdgeLatch::new(false),
        }
    }
}

/// Rising-edge poll for `Esc` and the active overlay hotkeys (e.g. Shift+Tab) while the
/// overlay is open, returning `(back, close)` and updating `esc_down` / `close_keys_down`.
/// Mirrors Layout Studio's Esc poll so dismissing works even when another low-level
/// keyboard hook ahead of ours handles or remaps keys, or when Shift stayed held from
/// opening the overlay.
fn poll_dismiss_keys(
    hotkeys: [(bool, u32); 4],
    shift: bool,
    alt: bool,
    esc_now: bool,
    keys_now: [bool; 4],
    esc_prev: &mut EdgeLatch,
    keys_prev: &mut KeyEdges<4>,
) -> (bool, bool) {
    let back = esc_prev.update(esc_now);
    let mut close = false;
    for (k, (on, _)) in hotkeys.iter().enumerate() {
        let rose = keys_prev.update(k, keys_now[k]);
        if *on && shift && !alt && rose {
            close = true;
        }
    }
    (back, close)
}

/// How long after Home on a controller a copy was given a Home on one no copy was is
/// the same press seen twice (`real_homes`).
const TWIN_HOME: Duration = Duration::from_millis(150);

/// This tick's Home presses, `(seat, name, given to a copy)`: the ones that open an
/// overlay, and the names of the ones that don't. One player's controller can be there
/// twice (a PlayStation pad, and the Xbox pad a remapper makes of it), one press showing
/// on both: a press on a controller no copy was given, with or just after one on a
/// controller a copy was, is that one's (opened on the focused copy, it would open a
/// second overlay on another player's pane).
fn real_homes(
    homes: Vec<(Option<usize>, String, bool)>,
    given_at: &mut Option<Instant>,
    now: Instant,
) -> (Vec<(Option<usize>, String)>, Vec<String>) {
    if homes.iter().any(|(_, _, given)| *given) {
        *given_at = Some(now);
    }
    let twin = given_at.is_some_and(|t| now.duration_since(t) < TWIN_HOME);
    let (mut keep, mut twins) = (Vec::new(), Vec::new());
    for (k, name, given) in homes {
        if !given && twin {
            twins.push(name);
        } else {
            keep.push((k, name));
        }
    }
    (keep, twins)
}

/// A controller's kind as the overlay names it.
fn style_word(s: pad::Style) -> &'static str {
    match s {
        pad::Style::Xbox => "Xbox",
        pad::Style::PlayStation => "PlayStation",
        pad::Style::Nintendo => "Nintendo",
    }
}

/// The controllers as this tick's one poll read them (a second poll would lose a Home
/// press): every controller's buttons together, each one's apart (`Pads::readings`
/// order), and the Home presses.
#[derive(Default)]
struct PadFrame {
    all: u32,
    per: Vec<u32>,
    /// The controllers in use that hold no seat (`Pads::spare`).
    spare: u32,
    homes: Vec<(Option<usize>, String)>,
}

/// Which `egui::Context` currently owns a monitor's GPU Layer 2 texture cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayOwner {
    Shell,
    Pane(usize),
}

/// Session shutdown / graceful close escalation state.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ClosePhase {
    #[default]
    Idle,
    /// Graceful close requested at `since`: copies still running after `CLOSE_WAIT` are
    /// terminated once.
    Waiting { since: Instant },
    /// Force-termination requested at `at`: remaining copies are detached after
    /// `FORCE_CLOSE_WAIT` so the session can exit.
    Escalated { at: Instant },
}

impl ClosePhase {
    fn is_closing(self) -> bool {
        !matches!(self, ClosePhase::Idle)
    }
}

/// Per-player input profile, seat mapping, Raw Input device cache, and KB/M routing state.
#[derive(Default)]
struct InputRoutingState {
    /// What each player plays with (`SessionLaunch::input`).
    inputs: Tracked<Vec<SlotInput>>,
    /// Expanded composable profiles matching `inputs` (independent KB, Mouse, and 0..=8 pads).
    profiles: Tracked<Vec<InstanceInputs>>,
    /// Maps `instance_idx -> Vec<flat_seat_idx>` in `Pads::seats` (`0..=8` ports per copy).
    seat_map: Tracked<Vec<Vec<usize>>>,
    /// Fingerprint of the last pushed `DirectRouting` table to avoid redundant RCU swaps.
    direct_sig: u64,
    direct_active: bool,
    /// Lightweight ~80ms cache of Raw Input keyboards & mice for `ShellTab::Inputs`.
    kbm_devices_cache: Vec<input_hub::KbmDeviceInfo>,
    kbm_devices_at: Option<Instant>,
    /// Keyboard and mouse are kept from reaching the games (controllers only); overlay
    /// and session hotkeys still work.
    kbm_off: Tracked<bool>,
    /// The mouse went to another player (`set_focus`): the pointer goes into its pane
    /// once no overlay is open (`update_pointer`).
    pointer_to_focus: bool,
    /// Each player seen playing with the keyboard and mouse before a controller of
    /// theirs was used (`watch_keyboard`): a controller goes to another player first.
    kbm_player: Vec<bool>,
    kbm_seen: KbmSeen,
}

impl InputRoutingState {
    fn view_rev(&self) -> u64 {
        self.inputs
            .rev()
            .wrapping_add(self.profiles.rev())
            .wrapping_add(self.seat_map.rev())
            .wrapping_add(self.kbm_off.rev())
    }
}

/// Cohesive input subsystem owning the physical/virtual `InputHub`, the current tick's
/// `PadFrame`, controller discovery log state, and per-player routing/seat mapping.
struct InputController {
    hub: InputHub,
    /// This tick's controllers (`poll_pads`).
    pads: PadFrame,
    /// The controllers last named in the game's log (none named yet: `None`).
    pads_logged: Option<Vec<String>>,
    routing: InputRoutingState,
}

impl InputController {
    fn new(count: usize) -> Self {
        let routing = InputRoutingState {
            inputs: Tracked::new(vec![SlotInput::Auto; count]),
            profiles: Tracked::new(vec![InstanceInputs::auto(); count]),
            seat_map: Tracked::new((0..count).map(|i| vec![i]).collect()),
            kbm_player: vec![false; count],
            ..InputRoutingState::default()
        };
        Self {
            hub: InputHub::new(),
            pads: PadFrame::default(),
            pads_logged: None,
            routing,
        }
    }

    fn view_rev(&self) -> u64 {
        self.routing.view_rev()
    }
}

/// Unified Zoom-Out Top-Tab Shell (`ShellUi`), interactive `LayoutStudio`, GPU Layer 2
/// ownership, and deferred post-close hook messages.
struct ShellState {
    /// Unified Zoom-Out Top-Tab Shell (`Library` · `Players` · `Settings` | `Layout` · `Inputs` · `Performance`).
    ui: shell_ui::ShellUi,
    /// Interactive Layout Studio canvas drawn live over the compositor panes.
    studio: LayoutStudio,
    /// Platform-specific Layout Studio monitor/overlay tracking state.
    studio_platform: platform::StudioPlatformState,
    /// Which monitor currently hosts `ShellUi` (set in `open_shell_on`, cleared in `finish_shell_close`).
    monitor: Option<usize>,
    /// Pane index that summoned `ShellUi`, if any.
    invoker: Option<usize>,
    /// Canonical CPU texture cache for `ShellUi` so retargeting to another monitor syncs the font atlas.
    tex_cache: gpu_egui::EguiTextureCache,
    /// Last GPU monitor index that received `ShellUi`'s texture deltas.
    last_gpu_mon: Option<usize>,
    /// Tracks which `egui::Context` (Shell vs Pane `i`) currently owns each monitor's
    /// GPU Layer 2 `EguiTextureCache` so owner switches push a fresh font-atlas snapshot.
    monitor_overlay_owner: Vec<Option<OverlayOwner>>,
    /// When the Unified Shell was last opened via Xbox / Guide button (used to detect
    /// concurrent Xbox Game Bar popups and avoid transient focus-loss auto-closes).
    opened_by_guide_at: Option<Instant>,
    /// True while the Unified Shell stays visible underneath a foreground popup (such as a
    /// startup dialog or splash screen): keyboard/mouse capture is released to that window.
    unfocused: bool,
    /// Hook messages queued until the Unified Shell finishes closing and releases input capture
    /// (e.g. `HostMsg::Paste` or code-invite `HostMsg::Accept` that type keys into the game).
    pending_after_close: Vec<(usize, HostMsg)>,
    /// Monotonic generation bumped only for external/non-tracked invalidations (monitor
    /// hotplug, pad hotplug/seating, and `shell_fast_sig` changes); combined with all
    /// `Tracked<T>` revisions in `SessionHost::view_gen()`.
    external_view_gen: u64,
    /// Last zero-allocation fast-state signature computed in `frame_shell_inner`.
    last_fast_sig: u64,
}

/// Live performance telemetry, in-game HUD rasterizer, FPS caps, and handheld fair-share pacing.
struct PerfState {
    /// Background ~2 Hz performance telemetry & issue detector for the `Performance` tab and HUD.
    monitor: perf::BackgroundPerfMonitor,
    /// Host-side 2 Hz software rasterizer for the optional In-Game Performance HUD.
    hud_renderer: perf_hud::HudRenderer,
    /// Platform-specific HUD/toast rendering state (Windows Layer 1 gen tracking / Unix GPU HUD).
    platform_hud: platform::PerfHudPlatformState,
    /// Per-player FPS cap overrides (`None` = inherit global `fps_cap`).
    pane_fps_caps: Tracked<Vec<Option<u16>>>,
    /// Whether `Share GPU memory budget` was active at session launch vs saved for next launch.
    vram_budget_at_launch: Tracked<bool>,
    vram_budget_saved: Tracked<bool>,
    /// Whether `Balance CPU cores` was active at launch vs live affinity state.
    cpu_balance_at_launch: Tracked<bool>,
    cpu_balance_live: Tracked<bool>,
    /// Live process priority + Windows EcoQoS opt-out boost across running copies.
    priority_boost: Tracked<bool>,
    /// Cached per-monitor refresh rates (indexed by compositor monitor) refreshed at most every 5s.
    monitor_refresh_hz: Vec<u32>,
    monitor_refresh_at: Option<Instant>,
    /// Compositor-locked frame pacing ("Sync games to screen", ON by default).
    sync_frames: Tracked<bool>,
    /// Per-copy frame rate cap (`Display`, `Divisor(2|3)`, or `Fixed(15..=240)`).
    fps_cap: Tracked<peerparty_rt::launch_types::FpsCap>,
    /// Closed-loop fair-share FPS cap applied automatically on SteamOS handhelds when
    /// `fps_cap == FpsCap::Display` and no per-player FPS overrides are set.
    auto_fps_cap: Tracked<Option<u16>>,
    /// Hysteresis controller driving `auto_fps_cap` from live GPU and per-copy FPS telemetry.
    auto_pacer: perf::AutoFairPacer,
    /// Last time the handheld fair-share pacer sampled live telemetry (throttled to ~1 Hz).
    auto_pace_at: Option<Instant>,
    /// True once the handheld auto-pacer has logged its armed status for this session.
    auto_pace_logged: bool,
}

impl PerfState {
    fn view_rev(&self) -> u64 {
        self.pane_fps_caps
            .rev()
            .wrapping_add(self.vram_budget_at_launch.rev())
            .wrapping_add(self.vram_budget_saved.rev())
            .wrapping_add(self.cpu_balance_at_launch.rev())
            .wrapping_add(self.cpu_balance_live.rev())
            .wrapping_add(self.priority_boost.rev())
            .wrapping_add(self.sync_frames.rev())
            .wrapping_add(self.fps_cap.rev())
            .wrapping_add(self.auto_fps_cap.rev())
    }
}

/// Smart ready-gate launch stagger queue and pending seat notifications.
struct StaggerState {
    /// Total planned copy count for this session (including staggered copies not spawned yet).
    total_count: Tracked<usize>,
    /// Controller-connected toasts queued for seats pre-seated before their staggered pane spawned.
    pending_seat_toasts: Vec<(usize, String)>,
    /// Copies waiting to be started by the smart ready-gate stagger queue.
    pending_spawns: VecDeque<u32>,
    spawner: Option<PendingSpawner>,
    mode: StaggerMode,
    last_spawned_at: Instant,
    ready_at: Option<Instant>,
}

impl StaggerState {
    fn view_rev(&self) -> u64 {
        self.total_count.rev()
    }
}

/// Session identity, graceful-close escalation, launch stagger queue, and event-loop
/// health/wake tracking.
struct SessionLifecycle {
    game_title: String,
    started: Instant,
    close: Tracked<ClosePhase>,
    /// The panes need telling to the copies again (a layout change, a copy's window
    /// reported).
    panes_stale: bool,
    pixels: bool,
    /// Ticks that panicked (each is caught; the first few go to the game's log).
    panics: u32,
    /// Last `pipe::hook_msg_seq()` observed by `SessionHost::step()` so incoming IPC messages
    /// wake the host loop immediately on a full tick even between idle wakeups.
    last_hook_msg_seq: u64,
    /// Deferred CLI args for an out-of-process "Switch Game" launch, spawned in
    /// `SessionHost::finish()` only after all current copies and the compositor have exited.
    pending_switch_args: Option<Vec<String>>,
    stagger: StaggerState,
}

impl SessionLifecycle {
    fn new(game_title: String, total_count: usize, panes_stale: bool) -> Self {
        Self {
            game_title,
            started: Instant::now(),
            close: Tracked::new(ClosePhase::Idle),
            panes_stale,
            pixels: false,
            panics: 0,
            last_hook_msg_seq: pipe::hook_msg_seq(),
            pending_switch_args: None,
            stagger: StaggerState {
                total_count: Tracked::new(total_count),
                pending_seat_toasts: Vec::new(),
                pending_spawns: VecDeque::new(),
                spawner: None,
                mode: StaggerMode::Smart,
                last_spawned_at: Instant::now(),
                ready_at: None,
            },
        }
    }

    fn view_rev(&self) -> u64 {
        self.close.rev().wrapping_add(self.stagger.view_rev())
    }
}

/// Reusable per-tick scratch buffers avoiding heap allocations on 60-1000 Hz host loops.
#[derive(Default)]
struct TickScratch {
    open: Vec<bool>,
    pads_held: Vec<bool>,
    pane_hwnds: Vec<u64>,
    can_click: Vec<bool>,
    pending: Vec<u32>,
}

/// Per-pane overlay instances, hotkey/navigation latches, system-overlay pause state
/// (Xbox Game Bar / Gamescope Steam UI), and one-shot overlay hints.
struct OverlayController {
    /// Each copy's overlay, by the same index as `SessionHost::instances`.
    panes: Vec<PaneOverlay>,
    /// PC keyboard/hotkey edges and split-screen session key latches.
    nav: NavState,
    /// Game Bar's overlay over the game (it never takes the foreground), and whether it
    /// was open at the last tick: the overlays leave the input to it meanwhile.
    gamebar: gamebar::GameBar,
    under_gamebar: bool,
    /// Gamescope's Steam system UI (Steam menu, Quick Access `...` menu, OSK, or Steam
    /// Home) currently owns focus over the session: pause all PeerParty UI and game input.
    under_steam_overlay: bool,
    /// A hotkey left to a store's overlay has been mentioned (once a run).
    key_left_told: bool,
    /// One-shot flag so the launch-time "PeerParty Menu" shortcut toast shows once per session.
    hint_shown: bool,
}

impl OverlayController {
    fn new(count: usize, title: &str) -> Self {
        Self {
            panes: (0..count)
                .map(|_| PaneOverlay::new(title.to_string()))
                .collect(),
            nav: NavState::new(),
            gamebar: gamebar::GameBar::new(),
            under_gamebar: false,
            under_steam_overlay: false,
            key_left_told: false,
            hint_shown: false,
        }
    }

    fn any_open(&self) -> bool {
        self.panes.iter().any(|p| p.visible)
    }

    fn is_open(&self, i: usize) -> bool {
        self.panes.get(i).is_some_and(|p| p.visible)
    }

    fn any_system_overlay(&self) -> bool {
        self.under_gamebar || self.under_steam_overlay
    }

    fn redraw_all(&mut self) {
        for p in &mut self.panes {
            p.render.dirty = true;
        }
    }

    /// Latches all opening hotkeys high so currently-held keys do not re-trigger an open.
    fn latch_open_keys(&mut self) {
        self.nav.keys_down.latch_all();
    }

    /// Latches Esc and closing hotkeys high so held keys do not trigger a false rising edge.
    fn latch_dismiss_keys(&mut self) {
        self.nav.esc_down.latch();
        self.nav.close_keys_down.latch_all();
    }

    /// Clears pane `i`'s transient notice banner if its deadline has passed, marking the
    /// pane dirty so the cleared state repaints.
    fn expire_notice(&mut self, i: usize, now: Instant) -> bool {
        let Some(p) = self.panes.get_mut(i) else {
            return false;
        };
        if p.overlay
            .notice
            .as_ref()
            .is_some_and(|(_, until)| *until <= now)
        {
            p.overlay.notice = None;
            p.render.dirty = true;
            true
        } else {
            false
        }
    }
}

/// Effective session preferences, `ui.json` hot-reload snapshot, and async disk saver.
struct PrefsState {
    key: String,
    current: Tracked<Prefs>,
    saver: PrefsSync,
    /// `ui.json`'s settings for this game as last read, when it was last changed, and
    /// when that was last looked at (`reload_prefs`).
    file_prefs: Prefs,
    file_seen: Option<std::time::SystemTime>,
    file_checked: Instant,
}

impl PrefsState {
    fn new(exe: &Path, prefs: Prefs) -> Self {
        let key = peerparty_rt::store::key_of(exe);
        let file = peerparty_rt::store::Settings::load();
        let file_prefs = file.prefs.effective_for(&file.options(&key));
        let saver = PrefsSync::start(&prefs);
        Self {
            key,
            current: Tracked::new(prefs),
            saver,
            file_prefs,
            file_seen: peerparty_rt::store::Settings::modified(),
            file_checked: Instant::now(),
        }
    }

    fn view_rev(&self) -> u64 {
        self.current.rev()
    }

    fn set(&mut self, value: Prefs) -> bool {
        self.current.set(value)
    }

    fn edit_if(&mut self, f: impl FnOnce(&mut Prefs) -> bool) -> bool {
        self.current.edit_if(f)
    }

    #[cfg(test)]
    fn get_mut(&mut self) -> &mut Prefs {
        self.current.get_mut()
    }

    fn save(&mut self) {
        self.saver.save(&self.key, &self.current);
    }

    fn finish(&mut self) {
        self.saver.finish();
    }

    fn mark_file_synced(&mut self, prefs: Prefs) {
        self.file_seen = peerparty_rt::store::Settings::modified();
        self.file_prefs = prefs;
    }
}

impl std::ops::Deref for PrefsState {
    type Target = Prefs;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.current
    }
}

/// Windows Firewall check/fix watcher and tracked UI mirror of its latest warning.
struct FirewallState {
    watcher: FirewallWatcher,
    /// Tracked mirror of the latest firewall warning shown in `ShellSessionView`.
    status: Tracked<Option<ui::Firewall>>,
}

impl FirewallState {
    fn new(exe: std::path::PathBuf, packaged: bool) -> Self {
        Self {
            watcher: FirewallWatcher::new(exe, packaged),
            status: Tracked::new(None),
        }
    }

    fn view_rev(&self) -> u64 {
        self.status.rev()
    }
}

/// Per-copy audio mute/output mixer and periodic session refresh timestamp.
struct AudioState {
    mixer: Tracked<AudioMixer>,
    refresh: Instant,
}

impl AudioState {
    fn new() -> Self {
        Self {
            mixer: Tracked::new(AudioMixer::new()),
            refresh: Instant::now(),
        }
    }

    fn view_rev(&self) -> u64 {
        self.mixer.rev()
    }

    fn get_mut(&mut self) -> &mut AudioMixer {
        self.mixer.get_mut()
    }
}

impl std::ops::Deref for AudioState {
    type Target = AudioMixer;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.mixer
    }
}

struct SessionHost {
    /// Every copy, in pane order; a copy that ended stays, `gone`.
    instances: Vec<InstanceConn>,
    /// A split-screen session's window (none for a copy alone).
    compositor: Option<CompositorWindow>,
    /// The copy in front, or the last one that was: the PC's keyboard and mouse work its
    /// overlay, and the log lines about the session as a whole go to it.
    focus: Tracked<usize>,
    /// Controllers, virtual input hub, seat mapping, Raw Input cache, and KB/M routing.
    input: InputController,
    /// Per-pane overlays, hotkey latches, system-overlay pause state, and launch hints.
    overlay: OverlayController,
    /// Unified Zoom-Out Top-Tab Shell (`ShellUi`), interactive `LayoutStudio`, and GPU Layer 2 ownership.
    shell: ShellState,
    /// Live performance telemetry, in-game HUD rasterizer, FPS caps, and handheld fair-share pacing.
    perf: PerfState,
    /// Per-copy audio mute/output controller and refresh schedule.
    audio: AudioState,
    /// Effective session preferences, `ui.json` hot-reload snapshot, and async disk saver.
    prefs: PrefsState,
    /// Windows Firewall check/fix watcher and tracked UI mirror of its latest warning.
    firewall: FirewallState,
    /// Session identity, shutdown escalation, launch stagger queue, and event-loop health state.
    lifecycle: SessionLifecycle,
    /// Reusable per-tick scratch buffers avoiding heap allocations on 60-1000 Hz host loops.
    scratch: TickScratch,
}
