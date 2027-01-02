//! Session host state structs extracted from the `peerparty_host` composition root.

use std::collections::VecDeque;
use std::path::Path;
use std::time::Instant;

use eframe::egui;
use peerparty_protocol::ipc::HostMsg;
use peerparty_rt::launch_types::{InstanceInputs, SlotInput, StaggerMode};
use peerparty_rt::store::Prefs;
use peerparty_ui_kit::shared::{EdgeLatch, KeyEdges};

use peerparty_gfx::gpu_egui;
use peerparty_input::input_hub::{self, InputHub};
use peerparty_layout::LayoutStudio;
use peerparty_overlay::{self as ui, Overlay};
use peerparty_perf::hud as perf_hud;
use peerparty_shell_ui as shell_ui;
use peerparty_sys::audio::AudioMixer;

use crate::firewall_watch::FirewallWatcher;
use crate::gamebar;
use crate::overlay_render::OverlayRenderer;
use crate::perf;
use crate::pipe;
use crate::platform;
use crate::prefs_sync::PrefsSync;
use crate::session_launch::PendingSpawner;
use crate::tracked::Tracked;

/// A split-screen session's keys, with Ctrl+Alt held while its window or a copy is in
/// front: L the next layout, Z the focused copy on the whole window, 1 to 9 and 0 (the
/// number row's, then the number pad's) the focus to copies 1–10, E the live Layout
/// Studio, `[` / `]` to step focus across all copies (including 11–16), and P to cycle
/// the in-game performance HUD.
pub(crate) const SESSION_KEYS: [i32; 26] = [
    0x4C, 0x5A, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x61, 0x62, 0x63, 0x64, 0x65,
    0x66, 0x67, 0x68, 0x69, 0x45, 0x30, 0x60, 0xDB, 0xDD, 0x50,
];

/// Where the keyboard's presses were counted (`SessionHost::watch_keyboard`).
#[derive(Default)]
pub(crate) struct KbmSeen {
    /// `InputHub::kbm_presses` at the last tick.
    pub(crate) last: u64,
    /// `InputHub::kbm_key_presses` at the last tick.
    pub(crate) last_keys: u64,
    /// The pane they were counted for, and how many.
    pub(crate) pane: usize,
    pub(crate) count: u64,
    pub(crate) key_count: u64,
}

/// One copy's overlay: its pages and notifications, whether it's open, and how it's
/// worked and drawn. Each player in a split-screen session has their own: opened by
/// their own controller (or the PC's keyboard while their pane has the focus), drawn
/// over their own pane, and holding back their own copy's input alone while the others
/// play on.
pub(crate) struct PaneOverlay {
    pub(crate) overlay: Overlay,
    pub(crate) render: OverlayRenderer,
    pub(crate) visible: bool,
    pub(crate) nav: PaneNav,
    /// While its toasts wait for the game to come back to the front: when they last did.
    pub(crate) toasts_held: Option<Instant>,
    /// True once a toast has been rendered for this pane until hidden/cleared.
    pub(crate) toast_live: bool,
    /// Last `HostMsg::Hotkeys` sent to this pane (None until first sync).
    pub(crate) sent_hotkeys: Option<Vec<u32>>,
}

impl PaneOverlay {
    pub(crate) fn new(game: String) -> PaneOverlay {
        PaneOverlay {
            overlay: Overlay::new(game),
            render: OverlayRenderer::new(),
            visible: false,
            nav: PaneNav::new(),
            toasts_held: None,
            toast_live: false,
            sent_hotkeys: None,
        }
    }
}

/// Hold-chord edge tracker for opening a pane's overlay with a controller chord.
#[derive(Clone, Copy, Default)]
pub(crate) enum ChordState {
    #[default]
    Idle,
    Holding {
        since: Instant,
    },
    Fired,
}

/// A pane's overlay's own navigation while it's open, and the edges of what its
/// controller opens it with while it's closed: the pointer, a chord held or recorded.
pub(crate) struct PaneNav {
    pub(crate) cursor: egui::Pos2,
    /// Whether the overlay's pointer shows: only once the mouse moves or clicks after
    /// opening, and hidden again when the controller or keyboard navigates.
    pub(crate) pointer: bool,
    /// A click that only showed the pointer: its release is swallowed too (left or not).
    pub(crate) click_shown: Option<bool>,
    /// Its controller's buttons at the last tick (`SessionHost::pane_pad`).
    pub(crate) pad_prev: u32,
    /// The overlay closed with controller buttons down (`PAD_BUTTONS`), at this time; or,
    /// while it's open, it opened with them down (the game reads its HID controllers as
    /// they are until they're up, hook overlay.rs).
    pub(crate) pads_held: Option<Instant>,
    /// The page the game asked for since the overlay opened (`HookMsg::Open`): asked
    /// again, the overlay stays where its player has gone on it.
    pub(crate) game_asked: Option<String>,
    pub(crate) chord: ChordState,
    pub(crate) repeat: peerparty_ui_kit::shared::RepeatTimer,
}

impl PaneNav {
    pub(crate) fn new() -> PaneNav {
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

/// The PC's keyboard's edges, the same for every pane (it works the focused one's
/// overlay): the opening hotkeys, Shift, and a split-screen session's keys.
pub(crate) struct NavState {
    pub(crate) keys_down: KeyEdges<4>,
    /// Closing hotkeys (`HOTKEY_NAMES`) held at the last tick while the focused overlay
    /// is open (rising-edge fallback alongside the low-level keyboard hook).
    pub(crate) close_keys_down: KeyEdges<4>,
    /// Esc held at the last tick while the focused overlay is open (same fallback).
    pub(crate) esc_down: EdgeLatch,
    pub(crate) shift: bool,
    pub(crate) alt: bool,
    /// Opening hotkeys held at the last tick, seen whether or not they could open the
    /// overlay, so a press that couldn't says why in the game's log.
    pub(crate) diag_keys: KeyEdges<4>,
    /// Some controller's Home / Guide was down at the last tick, the same for Home.
    pub(crate) diag_home: EdgeLatch,
    /// A split-screen session's keys held at the last tick (`SESSION_KEYS`).
    pub(crate) session_keys: KeyEdges<{ SESSION_KEYS.len() }>,
    /// When Home last went down on a controller a copy was given (`real_homes`).
    pub(crate) given_home_at: Option<Instant>,
    /// Steam Deck Quick Access ("...") button held at the last tick (rising-edge latch).
    pub(crate) qam_down: EdgeLatch,
}

impl NavState {
    pub(crate) fn new() -> NavState {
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

/// The controllers as this tick's one poll read them (a second poll would lose a Home
/// press): every controller's buttons together, each one's apart (`Pads::readings`
/// order), and the Home presses.
#[derive(Default)]
pub(crate) struct PadFrame {
    pub(crate) all: u32,
    pub(crate) per: Vec<u32>,
    /// The controllers in use that hold no seat (`Pads::spare`).
    pub(crate) spare: u32,
    pub(crate) homes: Vec<(Option<usize>, String)>,
}

/// Which `egui::Context` currently owns a monitor's GPU Layer 2 texture cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayOwner {
    Shell,
    Pane(usize),
}

/// Session shutdown / graceful close escalation state.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ClosePhase {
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
    pub(crate) fn is_closing(self) -> bool {
        !matches!(self, ClosePhase::Idle)
    }
}

/// Per-player input profile, seat mapping, Raw Input device cache, and KB/M routing state.
#[derive(Default)]
pub(crate) struct InputRoutingState {
    /// What each player plays with (`SessionLaunch::input`).
    pub(crate) inputs: Tracked<Vec<SlotInput>>,
    /// Expanded composable profiles matching `inputs` (independent KB, Mouse, and 0..=8 pads).
    pub(crate) profiles: Tracked<Vec<InstanceInputs>>,
    /// Maps `instance_idx -> Vec<flat_seat_idx>` in `Pads::seats` (`0..=8` ports per copy).
    pub(crate) seat_map: Tracked<Vec<Vec<usize>>>,
    /// Fingerprint of the last pushed `DirectRouting` table to avoid redundant RCU swaps.
    pub(crate) direct_sig: u64,
    pub(crate) direct_active: bool,
    /// Reused routing buffer whose `HashMap` allocations are recycled on steady-state swaps.
    pub(crate) direct_routing_buf: input_hub::DirectRouting,
    /// Lightweight ~80ms cache of Raw Input keyboards & mice for `ShellTab::Inputs`.
    pub(crate) kbm_devices_cache: Vec<input_hub::KbmDeviceInfo>,
    pub(crate) kbm_devices_at: Option<Instant>,
    /// Keyboard and mouse are kept from reaching the games (controllers only); overlay
    /// and session hotkeys still work.
    pub(crate) kbm_off: Tracked<bool>,
    /// The mouse went to another player (`set_focus`): the pointer goes into its pane
    /// once no overlay is open (`update_pointer`).
    pub(crate) pointer_to_focus: bool,
    /// Each player seen playing with the keyboard and mouse before a controller of
    /// theirs was used (`watch_keyboard`): a controller goes to another player first.
    pub(crate) kbm_player: Vec<bool>,
    pub(crate) kbm_seen: KbmSeen,
    /// Reusable seat-openness buffer passed to `Pads::set_open_slice` each tick.
    pub(crate) open_buf: Vec<peerparty_input::pad::Open>,
}

impl InputRoutingState {
    pub(crate) fn view_rev(&self) -> u64 {
        self.inputs
            .rev()
            .wrapping_add(self.profiles.rev())
            .wrapping_add(self.seat_map.rev())
            .wrapping_add(self.kbm_off.rev())
    }
}

/// Cohesive input subsystem owning the physical/virtual `InputHub`, the current tick's
/// `PadFrame`, controller discovery log state, and per-player routing/seat mapping.
pub(crate) struct InputController {
    pub(crate) hub: InputHub,
    /// This tick's controllers (`poll_pads`).
    pub(crate) pads: PadFrame,
    /// The controllers last named in the game's log (none named yet: `None`).
    pub(crate) pads_logged: Option<Vec<String>>,
    /// Set when pad polling reports a device or seat change so `log_pads` re-checks promptly.
    pub(crate) pads_log_dirty: bool,
    /// Last time `log_pads` checked `input.pads().found()` after the initial scan.
    pub(crate) pads_log_at: Option<Instant>,
    pub(crate) routing: InputRoutingState,
}

impl InputController {
    pub(crate) fn new(count: usize) -> Self {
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
            pads_log_dirty: false,
            pads_log_at: None,
            routing,
        }
    }

    pub(crate) fn view_rev(&self) -> u64 {
        self.routing.view_rev()
    }
}

/// Unified Zoom-Out Top-Tab Shell (`ShellUi`), interactive `LayoutStudio`, GPU Layer 2
/// ownership, and deferred post-close hook messages.
pub(crate) struct ShellState {
    /// Unified Zoom-Out Top-Tab Shell (`Library` · `Players` · `Settings` | `Layout` · `Inputs` · `Performance`).
    pub(crate) ui: shell_ui::ShellUi,
    /// Interactive Layout Studio canvas drawn live over the compositor panes.
    pub(crate) studio: LayoutStudio,
    /// Platform-specific Layout Studio monitor/overlay tracking state.
    pub(crate) studio_platform: platform::StudioPlatformState,
    /// Which monitor currently hosts `ShellUi` (set in `open_shell_on`, cleared in `finish_shell_close`).
    pub(crate) monitor: Option<usize>,
    /// Pane index that summoned `ShellUi`, if any.
    pub(crate) invoker: Option<usize>,
    /// Canonical CPU texture cache for `ShellUi` so retargeting to another monitor syncs the font atlas.
    pub(crate) tex_cache: gpu_egui::EguiTextureCache,
    /// Last GPU monitor index that received `ShellUi`'s texture deltas.
    pub(crate) last_gpu_mon: Option<usize>,
    /// Tracks which `egui::Context` (Shell vs Pane `i`) currently owns each monitor's
    /// GPU Layer 2 `EguiTextureCache` so owner switches push a fresh font-atlas snapshot.
    pub(crate) monitor_overlay_owner: Vec<Option<OverlayOwner>>,
    /// When the Unified Shell was last opened via Xbox / Guide button (used to detect
    /// concurrent Xbox Game Bar popups and avoid transient focus-loss auto-closes).
    pub(crate) opened_by_guide_at: Option<Instant>,
    /// True while the Unified Shell stays visible underneath a foreground popup (such as a
    /// startup dialog or splash screen): keyboard/mouse capture is released to that window.
    pub(crate) unfocused: bool,
    /// Hook messages queued until the Unified Shell finishes closing and releases input capture
    /// (e.g. `HostMsg::Paste` or code-invite `HostMsg::Accept` that type keys into the game).
    pub(crate) pending_after_close: Vec<(usize, HostMsg)>,
    /// Monotonic generation bumped only for external/non-tracked invalidations (monitor
    /// hotplug, pad hotplug/seating, and `shell_fast_sig` changes); combined with all
    /// `Tracked<T>` revisions in `SessionHost::view_gen()`.
    pub(crate) external_view_gen: u64,
    /// Last zero-allocation fast-state signature computed in `frame_shell_inner`.
    pub(crate) last_fast_sig: u64,
    /// Reused scratch buffers for `LayoutStudio`'s per-tick `StudioInfo` snapshot.
    pub(crate) studio_players: Vec<peerparty_layout::PlayerInfo>,
    pub(crate) studio_pictures: Vec<Option<(u32, u32)>>,
}

/// Live performance telemetry, in-game HUD rasterizer, FPS caps, and handheld fair-share pacing.
pub(crate) struct PerfState {
    /// Background ~2 Hz performance telemetry & issue detector for the `Performance` tab and HUD.
    pub(crate) monitor: perf::BackgroundPerfMonitor,
    /// Host-side 2 Hz software rasterizer for the optional In-Game Performance HUD.
    pub(crate) hud_renderer: perf_hud::HudRenderer,
    /// Platform-specific HUD/toast rendering state (Windows Layer 1 gen tracking / Unix GPU HUD).
    pub(crate) platform_hud: platform::PerfHudPlatformState,
    /// Per-player FPS cap overrides (`None` = inherit global `fps_cap`).
    pub(crate) pane_fps_caps: Tracked<Vec<Option<u16>>>,
    /// Whether `Share GPU memory budget` was active at session launch vs saved for next launch.
    pub(crate) vram_budget_at_launch: Tracked<bool>,
    pub(crate) vram_budget_saved: Tracked<bool>,
    /// Whether `Balance CPU cores` was active at launch vs live affinity state.
    pub(crate) cpu_balance_at_launch: Tracked<bool>,
    pub(crate) cpu_balance_live: Tracked<bool>,
    /// Live process priority + Windows EcoQoS opt-out boost across running copies.
    pub(crate) priority_boost: Tracked<bool>,
    /// Cached per-monitor refresh rates (indexed by compositor monitor) refreshed at most every 5s.
    pub(crate) monitor_refresh_hz: Vec<u32>,
    pub(crate) monitor_refresh_at: Option<Instant>,
    /// Compositor-locked frame pacing ("Sync games to screen", ON by default).
    pub(crate) sync_frames: Tracked<bool>,
    /// Per-copy frame rate cap (`Display`, `Divisor(2|3)`, or `Fixed(15..=240)`).
    pub(crate) fps_cap: Tracked<peerparty_rt::launch_types::FpsCap>,
    /// Closed-loop fair-share FPS cap applied automatically on SteamOS handhelds when
    /// `fps_cap == FpsCap::Display` and no per-player FPS overrides are set.
    pub(crate) auto_fps_cap: Tracked<Option<u16>>,
    /// Hysteresis controller driving `auto_fps_cap` from live GPU and per-copy FPS telemetry.
    pub(crate) auto_pacer: perf::AutoFairPacer,
    /// Last time the handheld fair-share pacer sampled live telemetry (throttled to ~1 Hz).
    pub(crate) auto_pace_at: Option<Instant>,
    /// True once the handheld auto-pacer has logged its armed status for this session.
    pub(crate) auto_pace_logged: bool,
}

impl PerfState {
    pub(crate) fn view_rev(&self) -> u64 {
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
pub(crate) struct StaggerState {
    /// Total planned copy count for this session (including staggered copies not spawned yet).
    pub(crate) total_count: Tracked<usize>,
    /// Controller-connected toasts queued for seats pre-seated before their staggered pane spawned.
    pub(crate) pending_seat_toasts: Vec<(usize, String)>,
    /// Copies waiting to be started by the smart ready-gate stagger queue.
    pub(crate) pending_spawns: VecDeque<u32>,
    pub(crate) spawner: Option<PendingSpawner>,
    pub(crate) mode: StaggerMode,
    pub(crate) last_spawned_at: Instant,
    pub(crate) ready_at: Option<Instant>,
}

impl StaggerState {
    pub(crate) fn view_rev(&self) -> u64 {
        self.total_count.rev()
    }
}

/// Session identity, graceful-close escalation, launch stagger queue, and event-loop
/// health/wake tracking.
pub(crate) struct SessionLifecycle {
    pub(crate) game_title: String,
    pub(crate) started: Instant,
    pub(crate) close: Tracked<ClosePhase>,
    /// The panes need telling to the copies again (a layout change, a copy's window
    /// reported).
    pub(crate) panes_stale: bool,
    pub(crate) pixels: bool,
    /// Ticks that panicked (each is caught; the first few go to the game's log).
    pub(crate) panics: u32,
    /// Last `pipe::hook_msg_seq()` observed by `SessionHost::step()` so incoming IPC messages
    /// wake the host loop immediately on a full tick even between idle wakeups.
    pub(crate) last_hook_msg_seq: u64,
    /// Deferred CLI args for an out-of-process "Switch Game" launch, spawned in
    /// `SessionHost::finish()` only after all current copies and the compositor have exited.
    pub(crate) pending_switch_args: Option<Vec<String>>,
    pub(crate) stagger: StaggerState,
}

impl SessionLifecycle {
    pub(crate) fn new(game_title: String, total_count: usize, panes_stale: bool) -> Self {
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

    pub(crate) fn view_rev(&self) -> u64 {
        self.close.rev().wrapping_add(self.stagger.view_rev())
    }
}

/// Reusable per-tick scratch buffers avoiding heap allocations on 60-1000 Hz host loops.
#[derive(Default)]
pub(crate) struct TickScratch {
    pub(crate) open: Vec<bool>,
    pub(crate) blocked: Vec<bool>,
    pub(crate) pads_held: Vec<bool>,
    pub(crate) pane_hwnds: Vec<u64>,
    pub(crate) can_click: Vec<bool>,
    pub(crate) pending: Vec<u32>,
    pub(crate) msgs: Vec<peerparty_protocol::ipc::HookMsg>,
}

/// Per-pane overlay instances, hotkey/navigation latches, system-overlay pause state
/// (Xbox Game Bar / Gamescope Steam UI), and one-shot overlay hints.
pub(crate) struct OverlayController {
    /// Each copy's overlay, by the same index as `SessionHost::instances`.
    pub(crate) panes: Vec<PaneOverlay>,
    /// PC keyboard/hotkey edges and split-screen session key latches.
    pub(crate) nav: NavState,
    /// Game Bar's overlay over the game (it never takes the foreground), and whether it
    /// was open at the last tick: the overlays leave the input to it meanwhile.
    pub(crate) gamebar: gamebar::GameBar,
    pub(crate) under_gamebar: bool,
    /// Gamescope's Steam system UI (Steam menu, Quick Access `...` menu, OSK, or Steam
    /// Home) currently owns focus over the session: pause all PeerParty UI and game input.
    pub(crate) under_steam_overlay: bool,
    /// A hotkey left to a store's overlay has been mentioned (once a run).
    pub(crate) key_left_told: bool,
    /// One-shot flag so the launch-time "PeerParty Menu" shortcut toast shows once per session.
    pub(crate) hint_shown: bool,
}

impl OverlayController {
    pub(crate) fn new(count: usize, title: &str) -> Self {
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

    pub(crate) fn any_open(&self) -> bool {
        self.panes.iter().any(|p| p.visible)
    }

    pub(crate) fn is_open(&self, i: usize) -> bool {
        self.panes.get(i).is_some_and(|p| p.visible)
    }

    pub(crate) fn any_system_overlay(&self) -> bool {
        self.under_gamebar || self.under_steam_overlay
    }

    pub(crate) fn redraw_all(&mut self) {
        for p in &mut self.panes {
            p.render.dirty = true;
        }
    }

    /// Latches all opening hotkeys high so currently-held keys do not re-trigger an open.
    pub(crate) fn latch_open_keys(&mut self) {
        self.nav.keys_down.latch_all();
    }

    /// Latches Esc and closing hotkeys high so held keys do not trigger a false rising edge.
    pub(crate) fn latch_dismiss_keys(&mut self) {
        self.nav.esc_down.latch();
        self.nav.close_keys_down.latch_all();
    }

    /// Clears pane `i`'s transient notice banner if its deadline has passed, marking the
    /// pane dirty so the cleared state repaints.
    pub(crate) fn expire_notice(&mut self, i: usize, now: Instant) -> bool {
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
pub(crate) struct PrefsState {
    pub(crate) key: String,
    pub(crate) current: Tracked<Prefs>,
    pub(crate) saver: PrefsSync,
    /// `ui.json`'s settings for this game as last read, when it was last changed, and
    /// when that was last looked at (`reload_prefs`).
    pub(crate) file_prefs: Prefs,
    pub(crate) file_seen: Option<std::time::SystemTime>,
    pub(crate) file_checked: Instant,
}

impl PrefsState {
    pub(crate) fn new(exe: &Path, prefs: Prefs) -> Self {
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

    pub(crate) fn view_rev(&self) -> u64 {
        self.current.rev()
    }

    pub(crate) fn set(&mut self, value: Prefs) -> bool {
        self.current.set(value)
    }

    pub(crate) fn edit_if(&mut self, f: impl FnOnce(&mut Prefs) -> bool) -> bool {
        self.current.edit_if(f)
    }

    #[cfg(test)]
    pub(crate) fn get_mut(&mut self) -> &mut Prefs {
        self.current.get_mut()
    }

    pub(crate) fn save(&mut self) {
        self.saver.save(&self.key, &self.current);
    }

    pub(crate) fn finish(&mut self) {
        self.saver.finish();
    }

    pub(crate) fn mark_file_synced(&mut self, prefs: Prefs) {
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
pub(crate) struct FirewallState {
    pub(crate) watcher: FirewallWatcher,
    /// Tracked mirror of the latest firewall warning shown in `ShellSessionView`.
    pub(crate) status: Tracked<Option<ui::Firewall>>,
}

impl FirewallState {
    pub(crate) fn new(exe: std::path::PathBuf, packaged: bool) -> Self {
        Self {
            watcher: FirewallWatcher::new(exe, packaged),
            status: Tracked::new(None),
        }
    }

    pub(crate) fn view_rev(&self) -> u64 {
        self.status.rev()
    }
}

/// Per-copy audio mute/output mixer and periodic session refresh timestamp.
pub(crate) struct AudioState {
    pub(crate) mixer: Tracked<AudioMixer>,
    pub(crate) refresh: Instant,
}

impl AudioState {
    pub(crate) fn new() -> Self {
        Self {
            mixer: Tracked::new(AudioMixer::new()),
            refresh: Instant::now(),
        }
    }

    pub(crate) fn view_rev(&self) -> u64 {
        self.mixer.rev()
    }

    pub(crate) fn get_mut(&mut self) -> &mut AudioMixer {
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
