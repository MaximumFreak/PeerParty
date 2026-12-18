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

pub mod session_handoff;
pub use session_handoff::SessionHandoff;
#[cfg(windows)]
pub mod shell_bridge;

pub use peerparty_launcher_sys::audio;
pub mod compositor;
pub use peerparty_launcher_display::desktop;
mod firewall_watch;
pub use peerparty_launcher_gfx::frame;
pub use peerparty_launcher_gfx::gpu_egui;
pub use peerparty_launcher_input::input_hub;
mod instance;
pub use peerparty_launcher_layout as layout_studio;
mod overlay_render;
pub use peerparty_launcher_input::pad;
pub mod perf;
mod platform;
mod tracked;
pub use peerparty_launcher_perf::hud as perf_hud;
pub use peerparty_launcher_shell_ui as shell_ui;
pub mod pipe;
mod prefs_sync;
pub use peerparty_launcher_gfx::raster;
mod render;
pub use peerparty_launcher_gfx::ring;
pub use peerparty_launcher_overlay as ui;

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
use peerparty_launcher_rt::launch_types::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding, SlotInput, StaggerMode,
};
use peerparty_launcher_rt::store::Prefs;
use peerparty_launcher_sys::firewall;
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
    let Some(exe) = peerparty_launcher_rt::os::process_exe(pid) else {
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
    peerparty_launcher_rt::os::process_exe(pid)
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
mod session_input;
mod session_ipc;
mod session_launch;
mod session_loop;
mod session_overlay;
mod session_shell;
#[cfg(test)]
mod session_tests;

pub use session_launch::RECORD_FOR;
use session_launch::usable_hotkeys;
pub use session_launch::{
    PendingSpawner, PrewarmedInput, SessionLaunch, SessionLook, create_input_block_for_slot,
    initial_session_monitors, run, run_session,
};

pub use peerparty_launcher_rt::shell_state::{StopCopy, close_session};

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
    repeat: peerparty_launcher_ui_kit::shared::RepeatTimer,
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
            repeat: peerparty_launcher_ui_kit::shared::RepeatTimer::default(),
        }
    }
}

use peerparty_launcher_ui_kit::shared::{EdgeLatch, KeyEdges};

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
    fps_cap: Tracked<peerparty_launcher_rt::launch_types::FpsCap>,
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
        let key = peerparty_launcher_rt::store::key_of(exe);
        let file = peerparty_launcher_rt::store::Settings::load();
        let file_prefs = file.prefs.effective_for(&file.options(&key));
        let saver = PrefsSync::start(&prefs);
        Self {
            key,
            current: Tracked::new(prefs),
            saver,
            file_prefs,
            file_seen: peerparty_launcher_rt::store::Settings::modified(),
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
        self.file_seen = peerparty_launcher_rt::store::Settings::modified();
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

/// This process's part before a session starts: real pixels, the keyboard and mouse
/// hooks, the player's language and effects.
fn prepare(prefs: &Prefs) {
    desktop::dpi_aware();
    input::start();
    peerparty_launcher_rt::i18n::set(&prefs.language);
    peerparty_launcher_ui_kit::theme::set_effects(prefs.effects);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellPresentMode {
    Normal,
    WarmupOnly,
    AtomicHandoff,
}

impl SessionHost {
    fn new(
        instances: Vec<InstanceConn>,
        compositor: Option<CompositorWindow>,
        exe: &Path,
        prefs: Prefs,
        packaged: bool,
        backend: std::sync::Arc<dyn shell_ui::backend::LauncherBackend>,
    ) -> SessionHost {
        let name = exe
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let pid = instances.first().map_or(0, |i| i.pid);
        let title = game_title(exe, &name);
        let total_count = instances.len();
        let panes_stale = compositor.is_some();
        let overlay = OverlayController::new(total_count, &title);
        let mut host = SessionHost {
            instances,
            compositor,
            focus: Tracked::new(0),
            input: InputController::new(total_count),
            overlay,
            shell: ShellState {
                ui: shell_ui::ShellUi::new_with_backend(backend),
                studio: LayoutStudio::new(),
                studio_platform: platform::StudioPlatformState::new(),
                monitor: None,
                invoker: None,
                tex_cache: gpu_egui::EguiTextureCache::default(),
                last_gpu_mon: None,
                monitor_overlay_owner: Vec::new(),
                opened_by_guide_at: None,
                unfocused: false,
                pending_after_close: Vec::new(),
                external_view_gen: 0,
                last_fast_sig: 0,
            },
            perf: PerfState {
                monitor: perf::BackgroundPerfMonitor::default(),
                hud_renderer: perf_hud::HudRenderer::default(),
                platform_hud: platform::PerfHudPlatformState::default(),
                pane_fps_caps: Tracked::new(Vec::new()),
                vram_budget_at_launch: Tracked::new(true),
                vram_budget_saved: Tracked::new(true),
                cpu_balance_at_launch: Tracked::new(true),
                cpu_balance_live: Tracked::new(true),
                priority_boost: Tracked::new(false),
                monitor_refresh_hz: Vec::new(),
                monitor_refresh_at: None,
                sync_frames: Tracked::new(true),
                fps_cap: Tracked::new(peerparty_launcher_rt::launch_types::FpsCap::Display),
                auto_fps_cap: Tracked::new(None),
                auto_pacer: perf::AutoFairPacer::default(),
                auto_pace_at: None,
                auto_pace_logged: false,
            },
            audio: AudioState::new(),
            prefs: PrefsState::new(exe, prefs),
            firewall: FirewallState::new(
                peerparty_launcher_rt::os::process_exe(pid).unwrap_or_else(|| exe.to_path_buf()),
                packaged,
            ),
            lifecycle: SessionLifecycle::new(title, total_count, panes_stale),
            scratch: TickScratch::default(),
        };
        if let Some(slot) = crate::session_handoff::take_handoff_slot() {
            host.shell.ui.set_desktop_slot(slot);
            host.shell.ui.sync_prefs(&host.prefs);
        }
        host.refresh_hints();
        host
    }

    /// Monotonic view generation aggregated from every `Tracked<T>` UI-visible host field
    /// plus external invalidations (monitor/pad hotplug and `shell_fast_sig` deltas).
    /// Read-only access never changes this value; any state mutation automatically bumps it.
    pub(crate) fn view_gen(&self) -> u64 {
        let mut rev = self
            .shell
            .external_view_gen
            .wrapping_add(self.focus.rev())
            .wrapping_add(self.prefs.view_rev())
            .wrapping_add(self.lifecycle.view_rev())
            .wrapping_add(self.audio.view_rev())
            .wrapping_add(self.firewall.view_rev())
            .wrapping_add(self.input.view_rev())
            .wrapping_add(self.perf.view_rev())
            .wrapping_add(self.instances.len() as u64);
        for inst in &self.instances {
            rev = rev.wrapping_add(inst.view_rev());
        }
        rev
    }

    /// Records which UI layer currently owns monitor `mon`'s GPU Layer 2 texture cache.
    #[cfg_attr(all(windows, not(test)), allow(dead_code))]
    pub(crate) fn set_monitor_overlay_owner(&mut self, mon: usize, owner: Option<OverlayOwner>) {
        self.shell.set_monitor_overlay_owner(mon, owner);
    }

    /// Whether pane `i`'s game input is currently blocked by an open UI layer:
    /// its own compact overlay, standalone `LayoutStudio` on the same monitor, or
    /// `ShellUi` on the same monitor (or the pane that invoked `ShellUi` if moved off
    /// `shell_monitor`, or all panes if `shell_monitor` was emptied without a seated invoker).
    pub(crate) fn pane_blocked_by_ui(&self, i: usize) -> bool {
        if self.overlay.under_steam_overlay || self.overlay.is_open(i) {
            return true;
        }
        if self.shell.studio.active {
            let studio_mon = self.compositor.as_ref().map_or(0, |c| {
                self.shell
                    .studio
                    .active_monitor
                    .min(c.monitors().len().saturating_sub(1))
            });
            if self
                .compositor
                .as_ref()
                .is_none_or(|c| c.pane_monitor(i) == studio_mon)
            {
                return true;
            }
        }
        if !self.shell.ui.is_visible() {
            return false;
        }
        let shell_mon = self.shell.monitor.unwrap_or(0);
        if self
            .compositor
            .as_ref()
            .is_none_or(|c| c.pane_monitor(i) == shell_mon)
            || self.shell.invoker == Some(i)
        {
            return true;
        }
        self.shell.uses_all_pads_fallback(
            shell_mon,
            &self.instances,
            &self.input.routing,
            self.compositor.as_ref(),
            &self.input.pads,
        )
    }

    /// Refresh rate (Hz) of the monitor hosting copy `i` (`60` if no compositor).
    pub(crate) fn pane_refresh_hz(&self, i: usize) -> u32 {
        self.compositor
            .as_ref()
            .map_or(60, |c| c.pane_refresh_hz(i))
    }

    pub(crate) fn cur(&self) -> &InstanceConn {
        &self.instances[*self.focus]
    }

    pub(crate) fn in_front(&self) -> bool {
        session_loop::focus::front_copy(self.compositor.as_ref(), &self.instances)
            == Some(*self.focus)
    }

    pub(crate) fn shell_active(&self) -> bool {
        self.shell.is_active()
    }

    pub(crate) fn uses_compositor_overlay(&self, i: usize) -> bool {
        platform::uses_compositor_overlay(self.compositor.as_ref(), self.shell.monitor, i)
    }

    pub(crate) fn diag_context(&self) -> perf::DiagContext {
        self.perf
            .diag_context(self.compositor.as_ref(), &self.instances)
    }

    #[cfg(test)]
    pub(crate) fn effective_fps_cap_for(
        &self,
        i: usize,
    ) -> peerparty_launcher_rt::launch_types::FpsCap {
        self.perf.effective_fps_cap_for(i)
    }

    #[cfg(test)]
    pub(crate) fn clear_auto_fps_cap(&mut self, reason: &str) {
        self.perf.clear_auto_fps_cap(reason);
    }

    pub(crate) fn sync_all_fps_caps(&self) {
        self.perf
            .sync_all_fps_caps(&self.instances, self.compositor.as_ref());
    }

    pub(crate) fn cached_monitor_refresh_hz(&mut self, mon: usize) -> u32 {
        self.perf
            .cached_monitor_refresh_hz(mon, self.compositor.as_ref())
    }

    pub(crate) fn studio_sync(&self) -> StudioSync {
        self.perf.studio_sync()
    }

    pub(crate) fn pane_rect(&mut self, i: usize) -> Option<Rect> {
        session_loop::focus::pane_rect(self.compositor.as_ref(), &mut self.instances, i)
    }

    pub(crate) fn game_rect(&mut self) -> Option<Rect> {
        self.pane_rect(*self.focus)
    }

    pub(crate) fn canvas_size(&self, i: usize, r: &Rect) -> (usize, usize) {
        session_loop::focus::canvas_size(
            &self.instances[i],
            r,
            self.uses_compositor_overlay(i),
            session_overlay::use_ingame_for(&self.instances[i], &self.prefs),
        )
    }

    pub(crate) fn sync_audio_monitors(&mut self) {
        let total = self.lifecycle.stagger.total_count.max(self.instances.len());
        platform::sync_audio_monitors(&mut self.audio, self.compositor.as_ref(), total);
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) fn unix_shell_dpi_scale_ex(
        mon: MonitorBounds,
        per_output_dpi: bool,
        couch: bool,
        env_scale: Option<&str>,
    ) -> f32 {
        ShellState::unix_dpi_scale_ex(mon, per_output_dpi, couch, env_scale)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn unix_shell_dpi_scale(
        mon: MonitorBounds,
        couch: bool,
        env_scale: Option<&str>,
    ) -> f32 {
        ShellState::unix_dpi_scale(mon, couch, env_scale)
    }

    pub(crate) fn refresh_hints(&mut self) {
        self.overlay
            .refresh_hints(&self.prefs, *self.focus, self.compositor.is_some());
    }

    pub(crate) fn save_prefs(&mut self) {
        self.prefs.save();
    }

    pub(crate) fn maybe_show_overlay_hint_toast(&mut self) {
        self.overlay.maybe_show_hint_toast(
            &self.prefs,
            *self.focus,
            self.shell_active(),
            &self.instances,
            self.compositor.as_ref(),
            &self.input.pads,
        );
    }

    pub(crate) fn pane_pad(&self, i: usize) -> u32 {
        self.input
            .pane_pad(i, *self.focus, &self.instances, self.compositor.as_ref())
    }

    pub(crate) fn shell_pad(&mut self, target_mon: usize) -> StudioPad {
        session_shell::shell_pad(
            target_mon,
            *self.focus,
            &self.instances,
            self.compositor.as_ref(),
            &self.shell,
            &self.prefs,
            &mut self.input,
        )
    }

    pub(crate) fn seats(&mut self, me: usize) -> Option<ui::Seats> {
        self.input
            .seats(me, *self.focus, &self.instances, self.compositor.is_some())
    }

    pub(crate) fn multi_mouse_active(&self) -> bool {
        self.input
            .routing
            .multi_mouse_active(*self.focus, &self.instances)
    }

    pub(crate) fn has_unblocked_kbm_instance(&self) -> bool {
        self.input
            .routing
            .has_unblocked_kbm_instance(*self.focus, &self.instances, |i| {
                self.pane_blocked_by_ui(i)
            })
    }

    pub(crate) fn other_monitor_has_unblocked_pinned_kbm(&self) -> bool {
        let ui_mon = session_loop::focus::active_ui_monitor(
            &self.shell,
            &self.overlay,
            *self.focus,
            self.compositor.as_ref(),
        );
        self.input.routing.other_monitor_has_unblocked_pinned_kbm(
            ui_mon,
            &self.instances,
            self.compositor.as_ref(),
            |i| self.pane_blocked_by_ui(i),
        )
    }

    pub(crate) fn sync_direct_routing(&mut self, front: bool) {
        let shell_on = self.shell.ui.is_visible();
        let shell_mon = self.shell.monitor.unwrap_or(0);
        let focus = *self.focus;
        let blocked: Vec<bool> = (0..self.instances.len())
            .map(|i| self.pane_blocked_by_ui(i))
            .collect();
        self.input.sync_direct_routing(
            front,
            focus,
            shell_on,
            shell_mon,
            &mut self.instances,
            self.compositor.as_ref(),
            |i| blocked.get(i).copied().unwrap_or(false),
        );
    }

    pub(crate) fn set_kbm_off(&mut self, off: bool) {
        let focus = *self.focus;
        self.input.routing.set_kbm_off(off, &self.instances[focus]);
    }

    pub(crate) fn set_inputs(&mut self, inputs: Vec<SlotInput>) {
        if let Some(new_focus) =
            self.input
                .set_inputs(inputs, *self.lifecycle.stagger.total_count, &self.instances)
        {
            self.set_focus(new_focus);
        }
    }

    pub(crate) fn apply_live_profile(&mut self, k: usize, profile: InstanceInputs) {
        self.input.apply_live_profile(
            k,
            profile,
            *self.lifecycle.stagger.total_count,
            &self.instances,
        );
    }

    pub(crate) fn poll_pads(&mut self) {
        let outcome = self.input.poll_pads(
            *self.focus,
            *self.lifecycle.stagger.total_count,
            self.compositor.is_some(),
            self.prefs.toasts,
            &self.instances,
        );
        if outcome.view_changed {
            self.shell.bump_external_view();
        }
        for (inst_idx, name) in outcome.seat_toasts {
            if let Some(pane) = self.overlay.panes.get_mut(inst_idx) {
                pane.overlay.toast(
                    peerparty_launcher_rt::t!("toast.pad_connected", name = name),
                    peerparty_launcher_rt::t!("toast.pad_connected_detail", n = inst_idx + 1),
                );
            } else {
                self.lifecycle
                    .stagger
                    .pending_seat_toasts
                    .retain(|(s, _)| *s != inst_idx);
                self.lifecycle
                    .stagger
                    .pending_seat_toasts
                    .push((inst_idx, name));
            }
        }
    }

    pub(crate) fn focus_pane_projection(
        &self,
        focus: Option<usize>,
        front: bool,
    ) -> peerparty_protocol::input_shm::PaneProjection {
        session_loop::focus::focus_pane_projection(
            self.compositor.as_ref(),
            focus,
            front,
            self.overlay.any_open() || self.shell_active(),
            *self.input.routing.kbm_off,
        )
    }

    pub(crate) fn pane_compositor_hwnds(&self) -> Vec<u64> {
        session_loop::focus::pane_compositor_hwnds(self.compositor.as_ref(), self.instances.len())
    }

    pub(crate) fn update_pointer(&mut self, front: bool) {
        let focus = *self.focus;
        let focus_blocked = self.pane_blocked_by_ui(focus);
        self.input.routing.update_pointer(
            front,
            focus,
            focus_blocked,
            &self.instances,
            &mut self.compositor,
            &self.overlay,
            &self.shell,
        );
    }

    pub(crate) fn update_capture(&mut self) {
        let focus = *self.focus;
        let avoid_swallow = self.other_monitor_has_unblocked_pinned_kbm();
        let focus_blocked = self.pane_blocked_by_ui(focus);
        session_loop::focus::update_capture(
            focus,
            &self.overlay,
            &self.shell,
            self.compositor.as_ref(),
            avoid_swallow,
            focus_blocked,
        );
    }

    pub(crate) fn set_focus(&mut self, i: usize) {
        self.set_focus_inner(i, true);
    }

    pub(crate) fn set_focus_inner(&mut self, i: usize, activate: bool) {
        if i >= self.instances.len() || i == *self.focus {
            return;
        }
        let prev = *self.focus;
        self.focus.set(i);
        if let Some(exe) = peerparty_launcher_rt::os::process_exe(self.instances[i].pid) {
            self.firewall.watcher.set_exe(exe);
        }
        if let Some(c) = self.compositor.as_mut() {
            c.focus_pane(i);
            if activate {
                c.activate_pane(i, &self.instances);
            }
        }
        self.input.routing.pointer_to_focus = true;
        self.update_capture();
        if self.instances.len() > 1 {
            let text = format!(
                "session: keyboard and mouse focus moved from player {} to player {}",
                prev + 1,
                i + 1
            );
            self.instances[i].send(&HostMsg::Note { text });
        }
    }

    pub(crate) fn set_shell_unfocused(&mut self, unfocused: bool) {
        if self.shell.unfocused == unfocused {
            return;
        }
        self.shell.unfocused = unfocused;
        if !unfocused {
            let _ = input::take();
            let shell_mon = self.shell.monitor.unwrap_or(0);
            let pad_btns = self.shell_pad(shell_mon).buttons;
            self.shell.ui.sync_pad_held(pad_btns);
            if let Some(mon_bounds) = self.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
                c.monitors()
                    .get(shell_mon)
                    .copied()
                    .unwrap_or_else(|| c.bounds())
            }) {
                self.shell.ui.sync_cursor_rel(
                    (mon_bounds.width, mon_bounds.height),
                    current_cursor_rel_to(shell_mon, mon_bounds),
                );
            }
        }
        self.update_capture();
    }

    pub(crate) fn show(&mut self, i: usize, page: Page, invite_mode: bool, why: &str) {
        let rect = self.pane_rect(i);
        let canvas = rect.map(|r| self.canvas_size(i, &r));
        let pad = self.pane_pad(i);
        let focus = *self.focus;
        let opened = self.overlay.show_pane(
            i,
            page,
            invite_mode,
            why,
            focus,
            rect,
            canvas,
            pad,
            self.prefs.overlay_scale,
            &self.instances[i],
            self.compositor.as_mut(),
        );
        if opened {
            self.update_capture();
        }
    }

    pub(crate) fn hide(&mut self, i: usize) {
        let pad = self.pane_pad(i);
        let studio_mon = self
            .shell
            .studio
            .active
            .then_some(self.shell.studio.active_monitor);
        let outcome = self.overlay.hide_pane(
            i,
            pad,
            &mut self.instances[i],
            self.compositor.as_ref(),
            self.shell.monitor,
            studio_mon,
        );
        if outcome.was_open {
            if let Some(mon) = outcome.cleared_mon {
                self.shell.set_monitor_overlay_owner(mon, None);
            } else {
                platform::on_pane_overlay_hidden_fallback(self, i);
            }
            self.update_capture();
        }
    }

    pub(crate) fn reconcile_pane_overlay_monitors(&mut self) {
        let Some(c) = self.compositor.as_ref() else {
            return;
        };
        let shell_mon = self
            .shell
            .ui
            .is_visible()
            .then(|| self.shell.monitor.unwrap_or(0));
        let studio_mon = self
            .shell
            .studio
            .active
            .then_some(self.shell.studio.active_monitor);
        let to_hide = self
            .overlay
            .conflicting_pane_overlays(*self.focus, c, shell_mon, studio_mon);
        for i in to_hide {
            self.hide(i);
        }
        if let Some(c) = self.compositor.as_ref() {
            self.overlay
                .clear_stale_pane_owners(c, &mut self.shell, studio_mon);
        }
    }

    pub(crate) fn message(&mut self, i: usize, msg: HookMsg) {
        let effects = session_ipc::handle_message(
            i,
            msg,
            *self.focus,
            &mut self.instances,
            &mut self.overlay,
            &mut self.compositor,
            &mut self.audio,
            &mut self.firewall,
            &self.prefs,
        );
        if effects.panes_stale {
            self.lifecycle.panes_stale = true;
        }
        if let Some(pane) = effects.hide_pane {
            self.hide(pane);
        }
        if let Some(req) = effects.open_request {
            let asked = format!("{} {}", req.page, req.peer.as_deref().unwrap_or(""));
            let invite = req.page == "invite";
            let friend_add = req.page == "friendadd";
            let seats = self.seats(req.pane);
            let landing = self.overlay.landing(req.pane, seats);
            let page = match req.page.as_str() {
                "friends" | "invite" | "invites" | "friendadd" => Page::Players,
                "profile" => match req.peer {
                    Some(p) => Page::Profile(p),
                    None => Page::Players,
                },
                _ => landing,
            };
            let again = self.overlay.panes[req.pane].visible
                && self.overlay.panes[req.pane].nav.game_asked.as_deref() == Some(asked.as_str());
            if self.prefs.overlay && !again {
                self.show(req.pane, page, invite, "the game");
                if self.overlay.panes[req.pane].visible {
                    if friend_add {
                        self.overlay.panes[req.pane].overlay.players_mode =
                            ui::PlayersMode::FriendAdd;
                    }
                    self.overlay.panes[req.pane].render.dirty = true;
                    self.overlay.panes[req.pane].nav.game_asked = Some(asked);
                }
            }
        }
        if effects.refresh_hints {
            self.refresh_hints();
        }
    }

    pub(crate) fn open_shell_launching(&mut self) {
        session_shell::open_shell_launching(self);
    }

    pub(crate) fn open_shell_on(
        &mut self,
        target_mon: usize,
        invoker: Option<usize>,
        tab: shell_ui::ShellTab,
        why: &str,
        allow_toggle: bool,
        from_guide: bool,
    ) {
        session_shell::open_shell_on(
            self,
            target_mon,
            invoker,
            tab,
            why,
            allow_toggle,
            from_guide,
        );
    }

    pub(crate) fn open_layout_studio(&mut self) {
        session_shell::open_layout_studio(self);
    }

    pub(crate) fn keyboard_step(&mut self, d: i32) {
        if let Some(next) = self
            .input
            .routing
            .keyboard_step(d, *self.focus, &self.instances)
        {
            self.set_focus(next);
        }
    }

    pub(crate) fn apply_monitor_remap(
        &mut self,
        remap: Option<&[Option<usize>]>,
        mon_count: usize,
    ) -> (bool, bool) {
        self.shell.apply_monitor_remap(remap, mon_count)
    }

    pub(crate) fn reset_recreated_monitor_overlays(
        &mut self,
        recreated: &[usize],
        mon_count: usize,
    ) {
        self.shell.reset_recreated_monitor_overlays(
            recreated,
            mon_count,
            &mut self.overlay,
            self.compositor.as_ref(),
        );
    }

    pub(crate) fn gather(&mut self, i: usize, r: Rect) -> (Nav, Vec<egui::Event>, bool) {
        let hotkeys = self
            .overlay
            .hotkeys(&self.prefs, *self.focus, self.compositor.is_some());
        let pad = self.pane_pad(i);
        let style = session_loop::focus::pane_styles(
            &mut self.input.hub,
            &self.input.routing,
            self.instances.len(),
            self.overlay.panes.len(),
            self.compositor.is_some(),
        )
        .get(i)
        .copied();
        self.overlay
            .gather(i, r, i == *self.focus, hotkeys, pad, style)
    }

    pub(crate) fn landing(&mut self, i: usize) -> Page {
        let seats = self.seats(i);
        self.overlay.landing(i, seats)
    }

    pub(crate) fn collect_open_triggers(&mut self) -> Vec<(usize, String, bool, bool)> {
        self.overlay.collect_open_triggers(
            *self.focus,
            self.shell_active(),
            &self.prefs,
            &self.input.routing,
            &mut self.input.hub,
            &self.input.pads,
            &mut self.input.pads_logged,
            &self.instances,
            self.compositor.as_ref(),
        )
    }

    #[cfg(test)]
    pub(crate) fn apply_shell_actions(&mut self, actions: Vec<shell_ui::ShellAction>) {
        session_actions::apply_shell_actions(self, actions);
    }

    #[cfg(test)]
    pub(crate) fn build_studio_info(&self) -> StudioInfo {
        session_shell::build_studio_info(self)
    }

    #[cfg(test)]
    pub(crate) fn finish_shell_close(&mut self, why: &str) {
        session_shell::finish_shell_close(self, why);
    }

    #[cfg(test)]
    pub(crate) fn click_can_focus(&self, i: usize) -> bool {
        self.input.routing.click_can_focus(i)
    }

    #[cfg(test)]
    pub(crate) fn idle_compositor_deadline(&self, now: Instant) -> Option<Instant> {
        session_loop::pacing::idle_compositor_deadline(
            &self.overlay,
            &self.lifecycle,
            &self.perf,
            &self.prefs,
            now,
        )
    }

    #[cfg(test)]
    pub(crate) fn tick_wait_at(&self, open: bool, now: Instant, in_front: bool) -> u32 {
        session_loop::pacing::tick_wait_at(self, open, now, in_front)
    }

    #[cfg(test)]
    pub(crate) fn overlay_owns_mask(&self, ours: bool, hw_shell_cursor: bool) -> u64 {
        self.overlay
            .overlay_owns_mask(&self.shell, self.compositor.as_ref(), ours, hw_shell_cursor)
    }

    #[cfg(test)]
    pub(crate) fn pane_for_pad(&self, k: Option<usize>) -> usize {
        self.input
            .routing
            .pane_for_pad(k, *self.focus, &self.instances, self.compositor.as_ref())
    }

    #[cfg(test)]
    pub(crate) fn rebuild_seat_map(&mut self) {
        self.input
            .rebuild_seat_map(*self.lifecycle.stagger.total_count, self.instances.len());
    }

    #[cfg(test)]
    pub(crate) fn seat_open(&self) -> Option<Vec<pad::Open>> {
        self.input.routing.seat_open(
            *self.lifecycle.stagger.total_count,
            &self.instances,
            self.compositor.is_some(),
        )
    }

    #[cfg(all(windows, test))]
    pub(crate) fn use_ingame(&self) -> bool {
        session_overlay::use_ingame_for(&self.instances[*self.focus], &self.prefs)
    }
}

/// Whether to draw the overlay inside the game's frames rather than in a window over
/// them: always where no window shows over a game (`over_games` false: Gamescope) or the
/// hook would rather (`prefer_ingame`: Gamescope, `PEERPARTY_DRAW=ingame`); else as the
/// player set it (`draw`), automatically when the hook already draws there or the game
/// is in exclusive fullscreen, where a window over it can't show. (Whether the hook can
/// draw there isn't known until it has: `UNSEEN_FOR` in instance.rs.)
fn draws_inside(
    over_games: bool,
    prefer_ingame: bool,
    draw: &str,
    hook_draws: bool,
    exclusive: impl FnOnce() -> bool,
) -> bool {
    if !over_games || prefer_ingame {
        return true;
    }
    match draw {
        "window" => false,
        "ingame" => true,
        _ => hook_draws || exclusive(),
    }
}

/// A readable name for the game: its folder's, unless that's a generic one.
fn game_title(exe: &Path, stem: &str) -> String {
    let generic = [
        "bin", "binaries", "win64", "x64", "game", "content", "wingdk", "shipping",
    ];
    for dir in exe.ancestors().skip(1).take(4) {
        let n = dir
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !n.is_empty() && !generic.contains(&n.to_ascii_lowercase().as_str()) && !n.ends_with(':')
        {
            return n;
        }
    }
    stem.to_string()
}

/// `peerparty --pads`: every controller PeerParty reads for the overlay, and its buttons
/// as they change, for `seconds` (to see why a button doesn't open the overlay).
pub fn print_pads(seconds: u64) {
    let mut pads = pad::Pads::new();
    pads.poll();
    std::thread::sleep(Duration::from_millis(600));
    let start = Instant::now();
    let mut last: Vec<(String, u32)> = Vec::new();
    println!("Controllers peerparty reads for the overlay (press buttons; {seconds} s):");
    while start.elapsed() < Duration::from_secs(seconds) {
        pads.poll();
        let now = pads.describe();
        for (name, b) in &now {
            if !last.iter().any(|(n, _)| n == name) {
                println!("  found  {name}");
            }
            if last.iter().find(|(n, _)| n == name).map(|(_, x)| *x) != Some(*b) && *b != 0 {
                println!(
                    "  {:>5.1}s {name}: {}",
                    start.elapsed().as_secs_f32(),
                    pad::names(*b)
                );
            }
        }
        for (name, _) in &last {
            if !now.iter().any(|(n, _)| n == name) {
                println!("  gone   {name}");
            }
        }
        last = now;
        std::thread::sleep(Duration::from_millis(30));
    }
    if last.is_empty() {
        println!("  none: no controller peerparty can read (hidden by HidHide, or none connected)");
    }
}

fn down(vk: i32) -> bool {
    desktop::key_down(vk)
}

/// Ctrl+Alt for the session's keys, by `down` (each side's key: VK_LCONTROL ... VK_RMENU):
/// left Alt with either Ctrl, or right Alt with right Ctrl. AltGr is right Alt with a
/// left Ctrl Windows adds itself, and types characters on many keyboards (AltGr+Z is a
/// letter on a Polish one): it isn't the chord.
pub(crate) fn ctrl_alt(down: impl Fn(i32) -> bool) -> bool {
    let (lctrl, rctrl, lalt, ralt) = (down(0xA2), down(0xA3), down(0xA4), down(0xA5));
    (lalt && (lctrl || rctrl)) || (ralt && rctrl)
}

/// Default controller menu chord in SteamOS / couch mode when no custom chord is
/// configured (`View + Menu` / `Back + Start`), since Gamescope intercepts the Guide button.
pub const COUCH_DEFAULT_CHORD: u32 = pad::BACK | pad::START;
/// Snappier chord hold duration in SteamOS / couch mode: fires cleanly before Steam Deck
/// Desktop Mode's ~1 s Hold-Menu Action Set toggle intercepts Menu.
pub(crate) const COUCH_CHORD_HOLD: Duration = Duration::from_millis(250);

pub use peerparty_launcher_rt::shell_state::is_couch_session;

/// Effective controller menu chord: honors an explicit recorded chord first, otherwise
/// enables `COUCH_DEFAULT_CHORD` (`View + Menu`) in SteamOS / couch mode so controllers
/// always have a working way to open the Unified Shell even when Gamescope intercepts Guide.
pub(crate) fn effective_chord(prefs: &Prefs, couch: bool) -> u32 {
    if prefs.hotkeys.chord.count_ones() >= 2 {
        prefs.hotkeys.chord
    } else if couch {
        COUCH_DEFAULT_CHORD
    } else {
        0
    }
}

/// Whether `run_session` should immediately open `ShellUi` in launching mode.
/// On Windows this follows `UNIFIED_SHELL_MODE`; on Unix/SteamOS it opens automatically
/// whenever overlays and the Vulkan split-screen compositor are active.
pub(crate) fn should_open_launching_shell(
    unified_mode: bool,
    is_unix: bool,
    overlay: bool,
    has_compositor: bool,
) -> bool {
    unified_mode || (is_unix && overlay && has_compositor)
}

/// Whether an overlay open trigger on `target_mon` should open the full Unified Shell
/// (`ShellUi`) directly instead of a per-pane Compact Overlay.
/// Single-pane Monitor 0, global KBM hotkeys on Monitor 0, and SteamOS / couch sessions on
/// any monitor open `ShellUi` directly on `target_mon` so handheld/TV players always get
/// the full console UI on the invoking player's screen.
pub(crate) fn should_open_full_shell_on_trigger(
    shell_visible: bool,
    target_mon: usize,
    panes_on_mon: usize,
    from_global_kbm: bool,
    couch: bool,
) -> bool {
    !shell_visible && (couch || (target_mon == 0 && (panes_on_mon <= 1 || from_global_kbm)))
}

/// Which monitor (if any) should host the full Unified Shell (`ShellUi`) for an overlay
/// open trigger on `target_mon`. Returns `Some(target_mon)` (rather than hardcoded
/// Monitor 0) when triggered so secondary-monitor players open the shell on their own display.
pub(crate) fn full_shell_monitor_on_trigger(
    shell_visible: bool,
    target_mon: usize,
    panes_on_mon: usize,
    from_global_kbm: bool,
    couch: bool,
) -> Option<usize> {
    should_open_full_shell_on_trigger(
        shell_visible,
        target_mon,
        panes_on_mon,
        from_global_kbm,
        couch,
    )
    .then_some(target_mon)
}

/// Whether Home / Guide opens the overlay.
pub(crate) fn guide_opens(prefs: &Prefs) -> bool {
    prefs.hotkeys.guide
}

/// The Internet page's firewall row for a check's result.
fn firewall_row(v: &firewall::Verdict) -> Option<ui::Firewall> {
    use peerparty_launcher_rt::t;
    let (title, detail) = if v.block_all {
        (
            t!("overlay.fw_all").to_string(),
            t!("overlay.fw_all_detail").to_string(),
        )
    } else if v.blocked() {
        let title = if v.blocks.iter().all(|r| r.policy) {
            t!("overlay.fw_blocks_policy", exe = v.exe)
        } else {
            t!("overlay.fw_blocks", exe = v.exe)
        };
        (title, t!("overlay.fw_blocks_detail").to_string())
    } else if !v.allowed {
        (
            t!("overlay.fw_not_allowed", exe = v.exe),
            t!("overlay.fw_not_allowed_detail").to_string(),
        )
    } else {
        return None;
    };
    let detail = if v.public {
        t!("overlay.fw_public", detail = detail)
    } else {
        detail
    };
    Some(ui::Firewall { title, detail })
}

/// Whether the game can have its controllers back after the overlay closed with buttons
/// down at `since`: the buttons are up (the d-pad and stick don't count), or it's been
/// long enough.
fn pads_let_go(pad: u32, since: Instant, now: Instant) -> bool {
    pad & PAD_BUTTONS == 0 || now.duration_since(since) >= PADS_HELD_MAX
}
