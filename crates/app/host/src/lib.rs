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

use firewall_watch::FirewallEvent;
use input_hub::InputHub;
use instance::{FocusHistory, InstanceConn, Surface, Viewport};
use layout_studio::{LayoutStudio, PlayerInfo, StudioAction, StudioInfo, StudioPad, StudioSync};
use overlay_render::{FRAME_GAP, scale_for};
use peerparty_rt::launch_types::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding, SlotInput, StaggerMode,
};
use peerparty_rt::store::Prefs;
use peerparty_sys::firewall;
use tracked::Tracked;
use ui::{Cmd, Nav, Page};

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

mod state;

pub(crate) use state::{
    AudioState, ChordState, ClosePhase, FirewallState, InputController, InputRoutingState,
    OverlayController, OverlayOwner, PadFrame, PaneOverlay, PerfState, PrefsState,
    SessionLifecycle, ShellState, StaggerState, TickScratch,
};

use peerparty_ui_kit::shared::{EdgeLatch, KeyEdges};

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
