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

pub(crate) use peerparty_launcher_sys::audio;
pub(crate) mod compositor;
pub(crate) use peerparty_launcher_display::desktop;
#[cfg(unix)]
pub(crate) use peerparty_launcher_gfx::dmabuf;
mod firewall_watch;
pub(crate) use peerparty_launcher_gfx::frame;
#[cfg(windows)]
mod gamebar;
#[cfg(windows)]
pub(crate) use peerparty_launcher_gfx::gpu;
pub(crate) use peerparty_launcher_gfx::gpu_egui;
#[cfg(windows)]
pub(crate) use peerparty_launcher_input::input;
pub(crate) use peerparty_launcher_input::input_hub;
mod instance;
pub(crate) use peerparty_launcher_layout as layout_studio;
mod overlay_render;
pub(crate) use peerparty_launcher_input::pad;
pub(crate) mod perf;
mod tracked;
pub(crate) use peerparty_launcher_perf::hud as perf_hud;
pub(crate) use peerparty_launcher_shell_ui as shell_ui;
pub mod pipe;
mod prefs_sync;
pub(crate) use peerparty_launcher_gfx::raster;
mod render;
pub(crate) use peerparty_launcher_gfx::ring;
// The Linux window's drawing (tested on Windows too, where Vulkan is).
#[cfg(unix)]
pub(crate) use peerparty_launcher_display::unix;
#[cfg(windows)]
use peerparty_launcher_display::window;
#[cfg(unix)]
pub(crate) use peerparty_launcher_display::x11;
#[cfg(any(unix, test))]
#[cfg_attr(not(unix), allow(unused_imports))]
pub(crate) use peerparty_launcher_gfx::vkblit;
pub(crate) use peerparty_launcher_overlay as ui;
#[cfg(unix)]
use unix::{gamebar, input, window};
#[cfg(unix)]
pub(crate) use x11::set_gamescope_launcher_focus;

use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

use eframe::egui;
#[cfg(test)]
use peerparty_protocol::ipc::HookMsg;
use peerparty_protocol::ipc::HostMsg;
use peerparty_protocol::session::{InputAssignment, InstanceId, InstanceSpec, PaneRect, PaneSlot};

pub use compositor::{CompositorWindow, MonitorBounds, MonitorInfo};
pub use desktop::Ended;
use desktop::Rect;
#[cfg(unix)]
pub use desktop::notify_ended;
pub use input_hub::InputBlock;
pub use peerparty_protocol::session::LayoutPreset;
pub use ring::pixel_frames;

use crate::firewall;
use crate::launch::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding, SlotInput, StaggerMode,
};
use crate::ui::store::Prefs;
use audio::AudioMixer;
use firewall_watch::{FirewallEvent, FirewallWatcher};
use input_hub::InputHub;
use instance::{FocusHistory, InstanceConn, Surface, Viewport};
use layout_studio::{LayoutStudio, PlayerInfo, StudioAction, StudioInfo, StudioPad, StudioSync};
use overlay_render::{FRAME_GAP, OverlayRenderer, scale_for};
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
fn current_cursor_rel_to(mon: MonitorBounds) -> Option<(i32, i32)> {
    #[cfg(windows)]
    {
        let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) } != 0 {
            return Some((p.x - mon.x, p.y - mon.y));
        }
        None
    }
    #[cfg(not(windows))]
    {
        let (x, y) = unix::input::last_cursor_pos()?;
        let right = mon
            .x
            .saturating_add(i32::try_from(mon.width).unwrap_or(i32::MAX));
        let bottom = mon
            .y
            .saturating_add(i32::try_from(mon.height).unwrap_or(i32::MAX));
        (x >= mon.x && x < right && y >= mon.y && y < bottom).then_some((x - mon.x, y - mon.y))
    }
}

/// Whether `pid` belongs to Xbox Game Bar (which can momentarily take focus or overlay
/// the screen when the Xbox Guide button is pressed).
fn is_gamebar_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let Some(exe) = crate::platform::process_exe(pid) else {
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
    crate::platform::process_exe(pid)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| format!("pid {pid}"))
}
pub(crate) const CHORD_HOLD: Duration = Duration::from_secs(1);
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

pub(crate) use session_launch::RECORD_FOR;
use session_launch::{PENDING_SWITCH_GAME, STASHED_APP, usable_hotkeys};
pub use session_launch::{
    PendingSpawner, PrewarmedInput, SessionLaunch, SessionLook, create_input_block_for_slot,
    initial_session_monitors, run, run_session,
};
#[cfg(windows)]
pub(crate) use session_launch::{
    clear_persistent_shell, has_pending_split_switch, is_unified_shell_mode, persistent_shell_hwnd,
    register_persistent_shell, stash_launcher_app, take_pending_switch_game,
    take_returned_launcher_app,
};
#[cfg(windows)]
pub use session_launch::{
    desktop_dpi_aware, initial_session_bounds, primary_monitor_bounds, set_unified_shell_mode,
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
    repeat: crate::ui::shared::RepeatTimer,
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
            repeat: crate::ui::shared::RepeatTimer::default(),
        }
    }
}

/// The PC's keyboard's edges, the same for every pane (it works the focused one's
/// overlay): the opening hotkeys, Shift, and a split-screen session's keys.
struct NavState {
    keys_down: [bool; 4],
    /// Closing hotkeys (`HOTKEY_NAMES`) held at the last tick while the focused overlay
    /// is open (rising-edge fallback alongside the low-level keyboard hook).
    close_keys_down: [bool; 4],
    /// Esc held at the last tick while the focused overlay is open (same fallback).
    esc_down: bool,
    shift: bool,
    alt: bool,
    /// Opening hotkeys held at the last tick, seen whether or not they could open the
    /// overlay, so a press that couldn't says why in the game's log.
    diag_keys: [bool; 4],
    /// Some controller's Home / Guide was down at the last tick, the same for Home.
    diag_home: bool,
    /// A split-screen session's keys held at the last tick (`SESSION_KEYS`).
    session_keys: [bool; SESSION_KEYS.len()],
    /// When Home last went down on a controller a copy was given (`real_homes`).
    given_home_at: Option<Instant>,
    /// Steam Deck Quick Access ("...") button held at the last tick (rising-edge latch).
    qam_down: bool,
}

impl NavState {
    fn new() -> NavState {
        NavState {
            keys_down: [false; 4],
            close_keys_down: [true; 4],
            esc_down: true,
            shift: false,
            alt: false,
            diag_keys: [false; 4],
            diag_home: true,
            session_keys: [true; SESSION_KEYS.len()],
            given_home_at: None,
            qam_down: false,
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
    esc_prev: &mut bool,
    keys_prev: &mut [bool; 4],
) -> (bool, bool) {
    let back = esc_now && !*esc_prev;
    *esc_prev = esc_now;
    let mut close = false;
    for (k, (on, _)) in hotkeys.iter().enumerate() {
        let d = keys_now[k];
        if *on && shift && !alt && d && !keys_prev[k] {
            close = true;
        }
        keys_prev[k] = d;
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
pub(super) enum OverlayOwner {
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

/// Unified Zoom-Out Top-Tab Shell (`ShellUi`) hosting, GPU Layer 2 ownership, and deferred messages.
struct ShellState {
    /// Unified Zoom-Out Top-Tab Shell (`Library` · `Players` · `Settings` | `Layout` · `Inputs` · `Performance`).
    ui: shell_ui::ShellUi<crate::ui::App>,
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
    /// Native GPU `egui` context & canonical texture mirror for Linux/SteamOS Performance
    /// HUD and corner toasts (used whenever `supports_gpu_overlay(mon)` is true).
    #[cfg(unix)]
    unix_toast_gpu: session_overlay::UnixToastHudRenderer,
    /// Snapshot generation of the last Windows in-game HUD bitmap push (`None` forces redraw).
    #[cfg(windows)]
    hud_gen: Option<u64>,
    /// True when any pane currently has a live in-game HUD bitmap attached (so turning Off clears once).
    #[cfg(windows)]
    hud_pushed: bool,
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
    fps_cap: Tracked<crate::launch::FpsCap>,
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
        self.nav.keys_down = [true; 4];
    }

    /// Latches Esc and closing hotkeys high so held keys do not trigger a false rising edge.
    fn latch_dismiss_keys(&mut self) {
        self.nav.esc_down = true;
        self.nav.close_keys_down = [true; 4];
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
        let key = crate::ui::store::key_of(exe);
        let file = crate::ui::store::Settings::load();
        let file_prefs = file.prefs.effective_for(&file.options(&key));
        let saver = PrefsSync::start(&prefs);
        Self {
            key,
            current: Tracked::new(prefs),
            saver,
            file_prefs,
            file_seen: crate::ui::store::Settings::modified(),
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
        self.file_seen = crate::ui::store::Settings::modified();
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
    /// Per-pane overlays, hotkey latches, system-overlay pause state, and launch hints.
    overlay: OverlayController,
    /// The copy in front, or the last one that was: the PC's keyboard and mouse work its
    /// overlay, and the log lines about the session as a whole go to it.
    focus: Tracked<usize>,
    input: InputHub,
    /// This tick's controllers (`poll_pads`).
    pads: PadFrame,
    firewall: FirewallState,
    /// A split-screen session's window (none for a copy alone).
    compositor: Option<CompositorWindow>,
    /// The panes need telling to the copies again (a layout change, a copy's window
    /// reported).
    panes_stale: bool,
    close: Tracked<ClosePhase>,
    prefs: PrefsState,
    started: Instant,
    /// The controllers last named in the game's log (none named yet: `None`).
    pads_logged: Option<Vec<String>>,
    /// Ticks that panicked (each is caught; the first few go to the game's log).
    panics: u32,
    routing: InputRoutingState,
    /// Interactive Layout Studio canvas drawn live over the compositor panes.
    layout_studio: LayoutStudio,
    /// Last monitor that received standalone `LayoutStudio` overlay pixels on Unix/Vulkan.
    #[cfg(unix)]
    studio_last_unix_mon: Option<usize>,
    shell: ShellState,
    perf: PerfState,
    /// Per-copy audio mute/output controller and refresh schedule.
    audio: AudioState,
    stagger: StaggerState,
    pixels: bool,
    /// Last `pipe::hook_msg_seq()` observed by `SessionHost::step()` so incoming IPC messages
    /// wake the host loop immediately on a full tick even between idle wakeups.
    last_hook_msg_seq: u64,
    game_title: String,
    scratch: TickScratch,
}

impl Drop for SessionHost {
    fn drop(&mut self) {
        if peerparty_launcher_rt::shell_state::is_unified_shell_mode()
            && let Some(app) = self.shell.ui.take_app()
        {
            *STASHED_APP.lock() = Some(app);
        }
    }
}

/// This process's part before a session starts: real pixels, the keyboard and mouse
/// hooks, the player's language and effects.
fn prepare(prefs: &Prefs) {
    desktop::dpi_aware();
    input::start();
    crate::i18n::set(&prefs.language);
    crate::ui::theme::set_effects(prefs.effects);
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
    ) -> SessionHost {
        let name = exe
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let pid = instances.first().map_or(0, |i| i.pid);
        let title = game_title(exe, &name);
        let total_count = instances.len();
        let overlay = OverlayController::new(total_count, &title);
        let mut host = SessionHost {
            instances,
            overlay,
            focus: Tracked::new(0),
            input: InputHub::new(),
            pads: PadFrame::default(),
            firewall: FirewallState::new(
                crate::platform::process_exe(pid).unwrap_or_else(|| exe.to_path_buf()),
                packaged,
            ),
            panes_stale: compositor.is_some(),
            close: Tracked::new(ClosePhase::Idle),
            compositor,
            prefs: PrefsState::new(exe, prefs),
            started: Instant::now(),
            pads_logged: None,
            panics: 0,
            routing: InputRoutingState::default(),
            layout_studio: LayoutStudio::new(),
            #[cfg(unix)]
            studio_last_unix_mon: None,
            shell: ShellState {
                ui: shell_ui::ShellUi::new(
                    peerparty_launcher_rt::shell_state::is_unified_shell_mode(),
                ),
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
                #[cfg(unix)]
                unix_toast_gpu: session_overlay::UnixToastHudRenderer::default(),
                #[cfg(windows)]
                hud_gen: None,
                #[cfg(windows)]
                hud_pushed: false,
                pane_fps_caps: Tracked::new(Vec::new()),
                vram_budget_at_launch: Tracked::new(true),
                vram_budget_saved: Tracked::new(true),
                cpu_balance_at_launch: Tracked::new(true),
                cpu_balance_live: Tracked::new(true),
                priority_boost: Tracked::new(false),
                monitor_refresh_hz: Vec::new(),
                monitor_refresh_at: None,
                sync_frames: Tracked::new(true),
                fps_cap: Tracked::new(crate::launch::FpsCap::Display),
                auto_fps_cap: Tracked::new(None),
                auto_pacer: perf::AutoFairPacer::default(),
                auto_pace_at: None,
                auto_pace_logged: false,
            },
            audio: AudioState::new(),
            stagger: StaggerState {
                total_count: Tracked::new(total_count),
                pending_seat_toasts: Vec::new(),
                pending_spawns: VecDeque::new(),
                spawner: None,
                mode: StaggerMode::Smart,
                last_spawned_at: Instant::now(),
                ready_at: None,
            },
            pixels: false,
            last_hook_msg_seq: pipe::hook_msg_seq(),
            game_title: title,
            scratch: TickScratch::default(),
        };
        host.routing.inputs = Tracked::new(vec![SlotInput::Auto; host.instances.len()]);
        host.routing.profiles = Tracked::new(vec![InstanceInputs::auto(); host.instances.len()]);
        host.routing.seat_map = Tracked::new((0..host.instances.len()).map(|i| vec![i]).collect());
        host.routing.kbm_player = vec![false; host.instances.len()];
        if let Some(app) = STASHED_APP.lock().take() {
            host.shell.ui.set_app(app);
            host.shell.ui.sync_prefs(&host.prefs);
        }
        host.refresh_hints();
        host
    }

    /// Monotonic view generation aggregated from every `Tracked<T>` UI-visible host field
    /// plus external invalidations (monitor/pad hotplug and `shell_fast_sig` deltas).
    /// Read-only access never changes this value; any state mutation automatically bumps it.
    pub(super) fn view_gen(&self) -> u64 {
        let mut rev = self
            .shell
            .external_view_gen
            .wrapping_add(self.focus.rev())
            .wrapping_add(self.prefs.view_rev())
            .wrapping_add(self.close.rev())
            .wrapping_add(self.audio.view_rev())
            .wrapping_add(self.firewall.view_rev())
            .wrapping_add(self.routing.view_rev())
            .wrapping_add(self.perf.view_rev())
            .wrapping_add(self.stagger.view_rev())
            .wrapping_add(self.instances.len() as u64);
        for inst in &self.instances {
            rev = rev.wrapping_add(inst.view_rev());
        }
        rev
    }

    /// Marks external (non-`Tracked`) host state feeding `ShellSessionView` / `StudioInfo`
    /// as changed (e.g., monitor topology hotplug, pad hotplug/seating, or `shell_fast_sig`).
    pub(super) fn bump_external_view(&mut self) {
        self.shell.external_view_gen = self.shell.external_view_gen.wrapping_add(1);
    }

    /// Records which UI layer currently owns monitor `mon`'s GPU Layer 2 texture cache.
    pub(super) fn set_monitor_overlay_owner(&mut self, mon: usize, owner: Option<OverlayOwner>) {
        if self.shell.monitor_overlay_owner.len() <= mon {
            self.shell.monitor_overlay_owner.resize(mon + 1, None);
        }
        self.shell.monitor_overlay_owner[mon] = owner;
    }

    /// Whether pane `i`'s game input is currently blocked by an open UI layer:
    /// its own compact overlay, standalone `LayoutStudio` on the same monitor, or
    /// `ShellUi` on the same monitor (or the pane that invoked `ShellUi` if moved off
    /// `shell_monitor`, or all panes if `shell_monitor` was emptied without a seated invoker).
    pub(super) fn pane_blocked_by_ui(&self, i: usize) -> bool {
        if self.overlay.under_steam_overlay {
            return true;
        }
        if self.overlay.is_open(i) {
            return true;
        }
        if self.layout_studio.active {
            let studio_mon = self.compositor.as_ref().map_or(0, |c| {
                self.layout_studio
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
        {
            return true;
        }
        if self.shell.invoker == Some(i) {
            return true;
        }
        self.shell_uses_all_pads_fallback(shell_mon)
    }

    /// Whether `ShellUi` on `target_mon` has no running pane left on `target_mon` and no
    /// live controller-seated invoker (nor spare controller), so controller navigation
    /// falls back to all pads and all panes stay blocked to prevent input leaks.
    pub(super) fn shell_uses_all_pads_fallback(&self, target_mon: usize) -> bool {
        if !self.shell.ui.is_visible()
            || self.shell.monitor != Some(target_mon)
            || self.has_running_pane_on(target_mon)
        {
            return false;
        }
        let invoker_has_seat = self.shell.invoker.is_some_and(|inv| {
            self.instances.get(inv).is_some_and(|c| !c.is_gone())
                && (self
                    .routing
                    .seat_map
                    .get(inv)
                    .is_some_and(|p| !p.is_empty())
                    || matches!(
                        self.instances[inv].spec.input_assignment,
                        InputAssignment::Controller { .. }
                    ))
        });
        !invoker_has_seat && self.pads.spare == 0
    }

    /// Whether at least one running (non-gone) pane currently lives on `target_mon`.
    pub(super) fn has_running_pane_on(&self, target_mon: usize) -> bool {
        self.instances.iter().enumerate().any(|(i, inst)| {
            !inst.is_gone()
                && self
                    .compositor
                    .as_ref()
                    .is_none_or(|c| c.pane_monitor(i) == target_mon)
        })
    }

    /// Refresh rate (Hz) of the monitor hosting copy `i` (`60` if no compositor).
    pub(super) fn pane_refresh_hz(&self, i: usize) -> u32 {
        self.compositor
            .as_ref()
            .map_or(60, |c| c.pane_refresh_hz(i))
    }

    /// Builds diagnostic context flags for `PerfMonitor::sample`.
    pub(super) fn diag_context(&self) -> perf::DiagContext {
        let render_scale = match self.compositor.as_ref() {
            Some(c) if c.render_scale() == peerparty_protocol::session::RENDER_SCALE_AUTO => self
                .instances
                .iter()
                .enumerate()
                .filter(|(_, inst)| !inst.is_gone())
                .map(|(i, _)| c.pane_render_scale(i))
                .max()
                .unwrap_or(100),
            Some(c) => c.render_scale(),
            None => 100,
        };
        perf::DiagContext {
            vram_budget_on: *self.perf.vram_budget_saved,
            cpu_balance_on: *self.perf.cpu_balance_live,
            priority_boost_on: *self.perf.priority_boost,
            render_scale,
        }
    }

    /// Effective FPS cap for copy `i` (per-player override if set, else global `self.perf.fps_cap`,
    /// falling back to `self.perf.auto_fps_cap` when global cap is `Display`).
    pub(super) fn effective_fps_cap_for(&self, i: usize) -> crate::launch::FpsCap {
        match self.perf.pane_fps_caps.get(i).copied().flatten() {
            Some(fps) if fps > 0 => crate::launch::FpsCap::Fixed(fps.clamp(15, 240)),
            _ if *self.perf.fps_cap != crate::launch::FpsCap::Display => *self.perf.fps_cap,
            _ => self
                .perf
                .auto_fps_cap
                .map_or(*self.perf.fps_cap, crate::launch::FpsCap::Fixed),
        }
    }

    /// Resets any active handheld auto-pace cap when the player manually changes FPS or sync.
    pub(super) fn clear_auto_fps_cap(&mut self, reason: &str) {
        if let Some(prev) = self.perf.auto_fps_cap.take() {
            crate::launch::shell_note(&format!(
                "perf: handheld auto-pace {prev} FPS -> off ({reason})"
            ));
        }
        self.perf.auto_pacer.reset_with_settle(Instant::now());
    }

    /// Re-applies the active FPS cap / VSync divisor to every running copy using its
    /// per-player override (when set) and hosting monitor's current refresh rate.
    pub(super) fn sync_all_fps_caps(&self) {
        for (i, inst) in self.instances.iter().enumerate() {
            if !inst.is_gone() {
                inst.set_fps_cap(
                    self.effective_fps_cap_for(i),
                    *self.perf.sync_frames,
                    self.pane_refresh_hz(i),
                );
            }
        }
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
pub(crate) const COUCH_DEFAULT_CHORD: u32 = pad::BACK | pad::START;
/// Snappier chord hold duration in SteamOS / couch mode: fires cleanly before Steam Deck
/// Desktop Mode's ~1 s Hold-Menu Action Set toggle intercepts Menu.
pub(super) const COUCH_CHORD_HOLD: Duration = Duration::from_millis(250);

pub(crate) use peerparty_launcher_rt::shell_state::is_couch_session;

/// Effective controller menu chord: honors an explicit recorded chord first, otherwise
/// enables `COUCH_DEFAULT_CHORD` (`View + Menu`) in SteamOS / couch mode so controllers
/// always have a working way to open the Unified Shell even when Gamescope intercepts Guide.
pub(super) fn effective_chord(prefs: &Prefs, couch: bool) -> u32 {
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
pub(super) fn should_open_launching_shell(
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
pub(super) fn should_open_full_shell_on_trigger(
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
pub(super) fn full_shell_monitor_on_trigger(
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
pub(super) fn guide_opens(prefs: &Prefs) -> bool {
    prefs.hotkeys.guide
}

/// The Internet page's firewall row for a check's result.
fn firewall_row(v: &firewall::Verdict) -> Option<ui::Firewall> {
    use crate::t;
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
