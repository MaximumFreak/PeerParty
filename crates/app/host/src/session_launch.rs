use std::time::{Duration, Instant};

use peerparty_protocol::session::LayoutPreset;

use super::*;
use peerparty_rt::launch_types::InstanceInputs;
use peerparty_rt::store::Prefs;

/// Error returned by a [`PendingSpawner`] callback when spawning a staggered session copy fails.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct SessionSpawnError(pub String);

/// Spawns copy `slot` (1..N) when the session host's launch stagger gate fires.
pub type PendingSpawner = Box<
    dyn FnMut(
        u32,
        Option<PaneRect>,
        Option<(u32, u32)>,
        Option<peerparty_protocol::input_shm::InputSnapshot>,
    ) -> Result<SessionLaunch, SessionSpawnError>,
>;

/// Whether controller seats are opened ahead of a first press: always with several
/// players, and for one alone only when it has several ports to seat them in.
pub(super) fn seats_held_open(players: usize, profiles: &[InstanceInputs]) -> bool {
    players > 1 || profiles.iter().any(|p| p.pads.len() > 1)
}

/// Pre-launch scanned controller hub and seat layout built before starting copy 0,
/// so every pre-created `InputBlock` carries its real pre-seated pad (including its
/// correlated `&IG_` `hid_key`) or cloaked standby anchor before instruction 0.
pub struct PrewarmedInput {
    input: InputHub,
    profiles: Vec<InstanceInputs>,
    seat_map: Vec<Vec<usize>>,
}

impl PrewarmedInput {
    /// Scans connected controllers and prepares the initial seat layout for all slots.
    pub fn prepare(all_inputs: &[SlotInput]) -> PrewarmedInput {
        let profiles: Vec<InstanceInputs> = all_inputs.iter().map(SlotInput::to_profile).collect();
        let any_multi = profiles.iter().any(|p| p.pads.len() > 1);
        let mut seat_map: Vec<Vec<usize>> = Vec::with_capacity(profiles.len());
        let mut pins: Vec<Option<pad::DevicePin>> = Vec::new();
        let mut explicit: Vec<bool> = Vec::new();
        let mut open: Vec<pad::Open> = Vec::new();
        if !any_multi {
            for prof in &profiles {
                let idx = pins.len();
                let is_watch = prof.mode == InstanceInputMode::WatchOnly;
                match prof.pads.first().copied() {
                    Some(PadPortBinding::Auto) => {
                        seat_map.push(vec![idx]);
                        pins.push(None);
                        explicit.push(false);
                        open.push(if is_watch {
                            pad::Open::No
                        } else {
                            pad::Open::Yes
                        });
                    }
                    Some(PadPortBinding::AnyPad) => {
                        seat_map.push(vec![idx]);
                        pins.push(None);
                        explicit.push(true);
                        open.push(if is_watch {
                            pad::Open::No
                        } else {
                            pad::Open::Yes
                        });
                    }
                    Some(PadPortBinding::Pinned(pin)) => {
                        seat_map.push(vec![idx]);
                        pins.push(Some(pin));
                        explicit.push(true);
                        open.push(if is_watch {
                            pad::Open::No
                        } else {
                            pad::Open::Yes
                        });
                    }
                    None => {
                        seat_map.push(Vec::new());
                        pins.push(None);
                        explicit.push(false);
                        open.push(pad::Open::No);
                    }
                }
            }
        } else {
            for prof in &profiles {
                let is_watch = prof.mode == InstanceInputMode::WatchOnly;
                let mut ports = Vec::with_capacity(prof.pads.len());
                for binding in prof
                    .pads
                    .iter()
                    .take(peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE)
                {
                    let flat = pins.len();
                    ports.push(flat);
                    match *binding {
                        PadPortBinding::Auto => {
                            pins.push(None);
                            explicit.push(false);
                            open.push(if is_watch {
                                pad::Open::No
                            } else {
                                pad::Open::Yes
                            });
                        }
                        PadPortBinding::AnyPad => {
                            pins.push(None);
                            explicit.push(true);
                            open.push(if is_watch {
                                pad::Open::No
                            } else {
                                pad::Open::Yes
                            });
                        }
                        PadPortBinding::Pinned(pin) => {
                            pins.push(Some(pin));
                            explicit.push(true);
                            open.push(if is_watch {
                                pad::Open::No
                            } else {
                                pad::Open::Yes
                            });
                        }
                    }
                }
                seat_map.push(ports);
            }
        }
        let mut input = InputHub::new();
        {
            let pads = input.pads();
            pads.set_pins(pins);
            pads.set_explicit_pads(explicit);
            if seats_held_open(profiles.len(), &profiles) {
                pads.set_open(open);
            }
            pads.scan_initial(Duration::from_millis(300));
        }
        PrewarmedInput {
            input,
            profiles,
            seat_map,
        }
    }

    /// Builds the initial `InputSnapshot` for `slot` from the pre-scanned controllers.
    pub fn initial_snapshot(
        &mut self,
        slot: usize,
    ) -> peerparty_protocol::input_shm::InputSnapshot {
        self.input
            .initial_snapshot_for_slot(slot, &self.profiles, &self.seat_map)
    }
}

/// Which of the hotkeys that are on (`on`) open the overlay in a game with `foreign`
/// store overlays loaded. A key a loaded store overlay opens on is left to it (a game
/// started from Steam with peerparty in its launch options has Steam's overlay, and
/// one press opened both), unless nothing else would open PeerParty's: no other key,
/// and no controller button or chord (`other`).
pub(super) fn usable_hotkeys(on: [bool; 4], foreign: &[String], other: bool) -> [bool; 4] {
    let free: [bool; 4] =
        std::array::from_fn(|i| on[i] && !foreign.iter().any(|f| f == HOTKEY_OWNERS[i].0));
    if free.contains(&true) || other {
        free
    } else {
        on
    }
}
/// Recording a chord gives up after this long with no chord held.
pub const RECORD_FOR: Duration = Duration::from_secs(10);

/// Creates a virtual input block for split-screen slot `slot` before the game process
/// starts, matching `pipe`'s transport so `PEERPARTY_INPUT_SHM` can be passed in the
/// child environment before `main()` runs.
pub fn create_input_block_for_slot(slot: u32, pipe: &pipe::Pipe) -> Option<InputBlock> {
    platform::create_input_block_for_slot(&pipe.endpoint, slot)
}

/// One copy of the game for `run_session`: what signals its end, its process, the
/// connection its hook makes, and its place in the session (its slot, identity and
/// input; its pane is the layout's).
pub struct SessionLaunch {
    /// Handle or flag signaling when the game process has exited.
    pub process: Ended,
    /// Process ID of the launched game instance.
    pub pid: u32,
    /// IPC pipe connected to the game's injected hook.
    pub pipe: pipe::Pipe,
    /// Session identity, slot, and layout spec for this copy.
    pub spec: InstanceSpec,
    /// What the player plays with (their spec's `input_assignment` says it to the hook).
    pub input: SlotInput,
    /// Virtual input block created before launch so `PEERPARTY_INPUT_SHM` is present at
    /// process start (None falls back to creating one when the host starts).
    pub input_block: Option<InputBlock>,
    /// Zero-copy DMA-BUF frame receiver created before launch on Linux/Unix.
    #[cfg(unix)]
    pub dmabuf: Option<std::sync::Arc<super::dmabuf::DmabufReceiver>>,
    /// What closes this copy, every program of it (a starter's game too).
    pub stop: Option<Box<dyn StopCopy>>,
}

/// Runs until the game has ended: `process` says so then (on Windows the game's process,
/// or tree.rs's event for the game's programs; on Linux the flag the thread waiting for
/// it sets). Returns when it has.
pub fn run(
    process: Ended,
    pid: u32,
    pipe: pipe::Pipe,
    exe: &Path,
    prefs: Prefs,
    packaged: bool,
    backend: std::sync::Arc<dyn shell_ui::backend::AppBackend>,
) {
    prepare(&prefs);
    let copy = InstanceConn::new(InstanceSpec::solo(InstanceId(0), 0), process, pid, pipe);
    let host = SessionHost::new(vec![copy], None, exe, prefs, packaged, backend);
    host.run();
}

/// Enables DPI awareness and measures all connected monitors for a split-screen session,
/// placing the requested `--monitor` (1-based, else primary) at index 0 while keeping the
/// rest available for multi-monitor layouts and live Layout Studio monitor moves.
pub fn initial_session_monitors(monitor: Option<u32>) -> Vec<MonitorBounds> {
    desktop::dpi_aware();
    let all = MonitorBounds::all();
    let (chosen, why) = MonitorBounds::numbered(monitor);
    let n = if why.is_some() {
        1
    } else {
        monitor.unwrap_or(1)
    };
    if let Some(why) = why {
        eprintln!("peerparty: {why}");
    }
    eprintln!(
        "peerparty: split screen on monitor {n} of {}: {}x{} at ({}, {}), {}% scale",
        all.len(),
        chosen.width,
        chosen.height,
        chosen.x,
        chosen.y,
        chosen.dpi * 100 / 96
    );
    let mut ordered = Vec::with_capacity(all.len().max(1));
    ordered.push(chosen);
    for b in all {
        if b != chosen {
            ordered.push(b);
        }
    }
    ordered
}

/// Performance and quality settings for a split-screen session.
pub struct SessionPerf {
    /// Whether VSync frame pacing is enabled.
    pub sync: bool,
    /// Virtual render resolution scale percentage (`50..=100`, or `RENDER_SCALE_AUTO`).
    pub render_scale: u8,
    /// Whether CAS sharpening is enabled when upscaling panes.
    pub upscale: bool,
    /// Target frame-rate cap for the session.
    pub fps: peerparty_rt::launch_types::FpsCap,
    /// Whether VRAM budgeting is enabled at launch.
    pub vram_budget: bool,
    /// Whether automatic CPU core balancing is enabled at launch.
    pub cpu_balance: bool,
}

/// How a split-screen session's window looks: its layout, where it opens (the bounds
/// `initial_session_monitors` gave the copies' panes), whether the copies' frames come
/// as pixels (`ring::pixel_frames`), KBM lockout, launch staggering, and total copy count.
pub struct SessionLook {
    /// Initial split-screen layout preset.
    pub layout: LayoutPreset,
    /// Anchor monitor bounds where the session opens.
    pub bounds: MonitorBounds,
    /// Ordered monitors available to the compositor (index 0 is the primary/chosen one).
    pub monitors: Vec<MonitorBounds>,
    /// Whether to force DWM thumbnail compositing instead of GPU shared surfaces.
    pub dwm: bool,
    /// Whether game frames are transferred via CPU pixel ring buffers.
    pub pixels: bool,
    /// Whether keyboard and mouse input forwarding is disabled.
    pub no_kbm: bool,
    /// Launch staggering policy for additional copies.
    pub stagger: StaggerMode,
    /// Frame pacing, upscaling, FPS cap, and resource-balancing options.
    pub perf: SessionPerf,
    /// Total planned number of game copies in the session.
    pub total_count: usize,
    /// Configured input mode for every planned slot `0..total_count` so pre-seating and
    /// pins are known before staggered copies finish launching.
    pub all_inputs: Vec<SlotInput>,
    /// Optional pre-launch scanned controller hub prepared before spawning copy 0.
    pub prewarmed_input: Option<PrewarmedInput>,
    /// Route each copy's audio to the PipeWire sink linked to its display (Unix).
    pub audio_per_display: bool,
    /// Optional per-player audio output override tokens (Unix).
    pub audio_outputs: Vec<String>,
    /// Start Companion Screen virtual Display 2 streaming automatically at session launch.
    pub companion: bool,
    /// Injected backend for constructing/configuring `DesktopState` in `ShellUi`.
    pub backend: std::sync::Arc<dyn shell_ui::backend::AppBackend>,
}

/// Runs a split-screen session until every copy in it has ended: one window shows them
/// in panes cut by `layout` (each copy told its pane and given a virtual input block),
/// and each copy has an overlay of its own, as `run` gives one. Copies beyond the initial
/// batch are started lazily via `spawner` according to `look.stagger`.
pub fn run_session(
    instances: Vec<SessionLaunch>,
    look: SessionLook,
    spawner: Option<PendingSpawner>,
    exe: &Path,
    prefs: Prefs,
    packaged: bool,
) {
    if instances.is_empty() {
        return;
    }
    prepare(&prefs);
    let inputs: Vec<SlotInput> = instances.iter().map(|l| l.input.clone()).collect();
    let copies: Vec<InstanceConn> = instances
        .into_iter()
        .map(InstanceConn::from_launch)
        .collect();
    let total = look.total_count.max(copies.len());
    if !peerparty_rt::shell_state::is_unified_shell_mode() {
        peerparty_rt::shell_state::reset_close_asked();
    } else if peerparty_rt::shell_state::take_close_asked() {
        // User clicked Cancel Launch while hooks/copy 0 were preparing: tear down cleanly
        // without opening a compositor window.
        for c in &copies {
            if let Some(stop) = &c.stop {
                stop.force();
            }
        }
        return;
    }
    let name = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title = game_title(exe, &name);
    // The window(s) are made on this thread, which hands them their messages (desktop::wait).
    let monitors = if look.monitors.is_empty() {
        vec![look.bounds]
    } else {
        look.monitors
    };
    let mut compositor = CompositorWindow::open_multi(look.layout, monitors, total, &title, exe);
    compositor.set_dwm_mode(look.dwm);
    compositor.set_quality(look.perf.render_scale, look.perf.upscale);
    compositor.set_sync_interval(if look.perf.sync {
        look.perf.fps.sync_divisor()
    } else {
        0
    });
    let mut host = SessionHost::new(copies, Some(compositor), exe, prefs, packaged, look.backend);
    let want_companion = look.companion
        || peerparty_protocol::env::env_bool(peerparty_protocol::env::COMPANION).unwrap_or(false);
    if want_companion && total >= 2 {
        let title = host.lifecycle.game_title.clone();
        if let Err(err) = host.companion.start(host.compositor.as_mut(), &title, true) {
            peerparty_rt::logging::shell_note(&format!("companion: {err}"));
        }
    }
    if let Some(pre) = look.prewarmed_input {
        host.input.hub = pre.input;
    }
    host.lifecycle.stagger.total_count.set(total);
    // Linux keeps its panes' controls as they are.
    host.set_single_copy(cfg!(windows) && total == 1);
    host.input.routing.kbm_player.resize(total, false);
    host.lifecycle.pixels = look.pixels;
    host.perf.sync_frames.set(look.perf.sync);
    host.perf.fps_cap.set(look.perf.fps);
    host.perf.vram_budget_at_launch.set(look.perf.vram_budget);
    host.perf.vram_budget_saved.set(look.perf.vram_budget);
    host.perf.cpu_balance_at_launch.set(look.perf.cpu_balance);
    host.perf.cpu_balance_live.set(look.perf.cpu_balance);
    host.lifecycle.stagger.mode = look.stagger;
    if let Some(sp) = spawner {
        let start = host.instances.len() as u32;
        for slot in start..total as u32 {
            host.lifecycle.stagger.pending_spawns.push_back(slot);
        }
        host.lifecycle.stagger.spawner = Some(sp);
        host.lifecycle.stagger.last_spawned_at = Instant::now();
    }
    let all_inputs = if look.all_inputs.is_empty() {
        inputs
    } else {
        look.all_inputs
    };
    host.set_inputs(all_inputs);
    host.set_kbm_off(look.no_kbm);
    platform::configure_session_audio(
        &mut host,
        look.audio_per_display,
        &look.audio_outputs,
        total,
    );
    let draws = host.compositor.as_ref().is_some_and(|c| c.draws_frames());
    for i in 0..host.instances.len() {
        let event = host.compositor.as_ref().and_then(|c| c.frame_event_for(i));
        let hz = host.pane_refresh_hz(i);
        let inst = &mut host.instances[i];
        inst.make_input_block();
        // A copy whose frames the session's window draws itself (not through its window's
        // thumbnail) copies them into shared textures, or pixels in a file, said in its
        // ring block.
        if draws {
            inst.make_ring(look.pixels);
            inst.set_sync(*host.perf.sync_frames);
            inst.set_fps_cap(*host.perf.fps_cap, *host.perf.sync_frames, hz);
            inst.send_capture(event.as_deref());
        }
        inst.attach_dmabuf(host.compositor.as_mut(), i, draws);
    }
    // Poll and publish once immediately so pre-launched InputBlocks carry any pinned or
    // boot-pre-seated controllers before the game finishes its startup enumeration.
    host.poll_pads();
    let open = vec![false; host.instances.len()];
    let initial_held = host.shell.ui.single_copy() && !host.in_front();
    let pads_held = vec![initial_held; host.instances.len()];
    let virtual_cursors = host.multi_mouse_active();
    let focus_pane = host.focus_pane_projection(None, false);
    let pane_hwnds = host.pane_compositor_hwnds();
    host.input.hub.publish_session_profiles(
        &mut host.instances,
        &host.input.routing.profiles,
        &host.input.routing.seat_map,
        &open,
        &pads_held,
        None,
        virtual_cursors,
        None,
        focus_pane,
        &pane_hwnds,
    );
    if should_open_launching_shell(
        peerparty_rt::shell_state::is_unified_shell_mode(),
        cfg!(unix),
        host.prefs.overlay,
        host.compositor.as_ref().is_some_and(|c| c.hwnd() != 0),
    ) {
        host.open_shell_launching();
    } else {
        platform::dismiss_launch_curtain();
    }
    host.run();
}
