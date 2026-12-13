use std::time::{Duration, Instant};

use peerparty_protocol::session::LayoutPreset;

use super::*;
use crate::launch::InstanceInputs;
use crate::ui::store::Prefs;

/// Spawns copy `slot` (1..N) when the session host's launch stagger gate fires.
pub type PendingSpawner = Box<
    dyn FnMut(
        u32,
        Option<PaneRect>,
        Option<(u32, u32)>,
        Option<peerparty_protocol::input_shm::InputSnapshot>,
    ) -> Result<SessionLaunch, String>,
>;

/// Pre-launch scanned controller hub and seat layout built before starting copy 0,
/// so every pre-created `InputBlock` carries its real pre-seated pad (including its
/// correlated `&IG_` `hid_key`) or cloaked standby anchor before instruction 0.
pub struct PrewarmedInput {
    input: InputHub,
    profiles: Vec<InstanceInputs>,
    seat_map: Vec<Vec<usize>>,
}

impl PrewarmedInput {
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
            if profiles.len() > 1 {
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
pub(crate) const RECORD_FOR: Duration = Duration::from_secs(10);

/// Creates a virtual input block for split-screen slot `slot` before the game process
/// starts, matching `pipe`'s transport so `PEERPARTY_INPUT_SHM` can be passed in the
/// child environment before `main()` runs.
pub fn create_input_block_for_slot(slot: u32, pipe: &pipe::Pipe) -> Option<InputBlock> {
    match pipe.endpoint {
        peerparty_protocol::transport::IpcEndpoint::TcpToken { .. } => {
            InputBlock::create_file_for_slot(&desktop::frame_dir(), slot)
        }
        #[cfg(windows)]
        peerparty_protocol::transport::IpcEndpoint::WinPipe { .. } => {
            InputBlock::create_for_slot(slot)
        }
        #[cfg(not(windows))]
        peerparty_protocol::transport::IpcEndpoint::WinPipe { .. } => None,
    }
}

/// One copy of the game for `run_session`: what signals its end, its process, the
/// connection its hook makes, and its place in the session (its slot, identity and
/// input; its pane is the layout's).
pub struct SessionLaunch {
    pub process: Ended,
    pub pid: u32,
    pub pipe: pipe::Pipe,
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

pub(super) static STASHED_APP: peerparty_core::sync::Mutex<Option<Box<crate::ui::App>>> =
    peerparty_core::sync::Mutex::new(None);
pub(super) static PENDING_SWITCH_GAME: peerparty_core::sync::Mutex<
    Option<crate::ui::SwitchGameRequest>,
> = peerparty_core::sync::Mutex::new(None);

/// Marks whether `SessionHost` is running inside the unified GPU shell process.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn set_unified_shell_mode(on: bool) {
    peerparty_launcher_rt::shell_state::set_unified_shell_mode(on);
}

#[cfg(windows)]
pub(crate) fn is_unified_shell_mode() -> bool {
    peerparty_launcher_rt::shell_state::is_unified_shell_mode()
}

/// Registers the main thread's persistent shell `HWND` so `CompositorWindow` adopts it
/// for monitor 0 (morphing it in-place to borderless fullscreen and reusing its live
/// `Gpu`) instead of creating a second window. Resets `CLOSE_ASKED` up front so an early
/// Cancel Launch is preserved rather than wiped when `run_session()` starts.
#[cfg(windows)]
pub(crate) fn register_persistent_shell(hwnd: usize) {
    peerparty_launcher_rt::shell_state::register_persistent_shell(hwnd);
}

/// Unregisters the persistent shell `HWND` before `shell_win` exits.
#[cfg(windows)]
pub(crate) fn clear_persistent_shell() {
    peerparty_launcher_rt::shell_state::clear_persistent_shell();
}

/// Returns the registered persistent shell `HWND` (or `0` for headless / CLI sessions).
#[cfg(windows)]
pub(crate) fn persistent_shell_hwnd() -> usize {
    peerparty_launcher_rt::shell_state::persistent_shell_hwnd()
}

/// True when a split-to-split game switch is queued, so dropping the current session's
/// `HostWindow` keeps the persistent window in borderless fullscreen with zero desktop flash.
#[cfg(windows)]
pub(crate) fn has_pending_split_switch() -> bool {
    peerparty_launcher_rt::shell_state::has_pending_split_switch()
}

/// Hands the desktop shell's live `App` into the in-process split-screen session so the
/// in-game Unified Shell reuses the exact same scanned Library, Play Together, and Settings.
#[cfg(windows)]
pub(crate) fn stash_launcher_app(app: Box<crate::ui::App>) {
    *STASHED_APP.lock() = Some(app);
}

/// Reclaims the live `App` after an in-process split-screen session ends.
#[cfg(windows)]
pub(crate) fn take_returned_launcher_app() -> Option<Box<crate::ui::App>> {
    STASHED_APP.lock().take()
}

/// Takes any "Switch Game" launch queued from the in-game Library tab before the session closed.
#[cfg(windows)]
pub(crate) fn take_pending_switch_game() -> Option<crate::ui::SwitchGameRequest> {
    peerparty_launcher_rt::shell_state::set_pending_split_switch(false);
    PENDING_SWITCH_GAME.lock().take()
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn desktop_dpi_aware() {
    desktop::dpi_aware();
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn primary_monitor_bounds() -> MonitorBounds {
    MonitorBounds::primary()
}

/// Runs until the game has ended: `process` says so then (on Windows the game's process,
/// or tree.rs's event for the game's programs; on Linux the flag the thread waiting for
/// it sets). Returns when it has.
pub fn run(process: Ended, pid: u32, pipe: pipe::Pipe, exe: &Path, prefs: Prefs, packaged: bool) {
    prepare(&prefs);
    let copy = InstanceConn::new(InstanceSpec::solo(InstanceId(0), 0), process, pid, pipe);
    let host = SessionHost::new(vec![copy], None, exe, prefs, packaged);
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

/// Enables DPI awareness and measures the primary monitor a split-screen session opens on
/// (`--monitor`'s number, else the main one) before the copies start.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn initial_session_bounds(monitor: Option<u32>) -> MonitorBounds {
    initial_session_monitors(monitor)
        .into_iter()
        .next()
        .unwrap_or(MonitorBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            dpi: 96,
        })
}

/// How a split-screen session's window looks: its layout, where it opens (the bounds
/// `initial_session_monitors` gave the copies' panes), whether the copies' frames come
/// as pixels (`ring::pixel_frames`), KBM lockout, launch staggering, and total copy count.
#[expect(
    clippy::struct_excessive_bools,
    reason = "orthogonal split-screen launch configuration flags"
)]
pub struct SessionLook {
    pub layout: LayoutPreset,
    pub bounds: MonitorBounds,
    /// Ordered monitors available to the compositor (index 0 is the primary/chosen one).
    pub monitors: Vec<MonitorBounds>,
    pub dwm: bool,
    pub pixels: bool,
    pub no_kbm: bool,
    pub stagger: StaggerMode,
    pub sync: bool,
    pub render_scale: u8,
    pub upscale: bool,
    pub fps: crate::launch::FpsCap,
    pub vram_budget: bool,
    pub cpu_balance: bool,
    pub total_count: usize,
    /// Configured input mode for every planned slot `0..total_count` so pre-seating and
    /// pins are known before staggered copies finish launching.
    pub all_inputs: Vec<SlotInput>,
    /// Optional pre-launch scanned controller hub prepared before spawning copy 0.
    pub prewarmed_input: Option<PrewarmedInput>,
    /// Route each copy's audio to the PipeWire sink linked to its display (Unix).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub audio_per_display: bool,
    /// Optional per-player audio output override tokens (Unix).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub audio_outputs: Vec<String>,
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
        .map(|l| {
            let mut c = InstanceConn::new(l.spec, l.process, l.pid, l.pipe);
            c.input = l.input_block;
            #[cfg(unix)]
            {
                c.dmabuf = l.dmabuf;
            }
            c.stop = l.stop;
            c
        })
        .collect();
    let total = look.total_count.max(copies.len());
    if !peerparty_launcher_rt::shell_state::is_unified_shell_mode() {
        peerparty_launcher_rt::shell_state::reset_close_asked();
    } else if peerparty_launcher_rt::shell_state::is_close_asked() {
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
    compositor.set_quality(look.render_scale, look.upscale);
    compositor.set_sync_interval(if look.sync {
        look.fps.sync_divisor()
    } else {
        0
    });
    let mut host = SessionHost::new(copies, Some(compositor), exe, prefs, packaged);
    if let Some(pre) = look.prewarmed_input {
        host.input = pre.input;
    }
    host.stagger.total_count.set(total);
    host.routing.kbm_player.resize(total, false);
    host.pixels = look.pixels;
    host.perf.sync_frames.set(look.sync);
    host.perf.fps_cap.set(look.fps);
    host.perf.vram_budget_at_launch.set(look.vram_budget);
    host.perf.vram_budget_saved.set(look.vram_budget);
    host.perf.cpu_balance_at_launch.set(look.cpu_balance);
    host.perf.cpu_balance_live.set(look.cpu_balance);
    host.stagger.mode = look.stagger;
    if let Some(sp) = spawner {
        let start = host.instances.len() as u32;
        for slot in start..total as u32 {
            host.stagger.pending_spawns.push_back(slot);
        }
        host.stagger.spawner = Some(sp);
        host.stagger.last_spawned_at = Instant::now();
    }
    let all_inputs = if look.all_inputs.is_empty() {
        inputs
    } else {
        look.all_inputs
    };
    host.set_inputs(all_inputs);
    host.set_kbm_off(look.no_kbm);
    #[cfg(unix)]
    {
        let targets: Vec<audio::SlotAudioTarget> = (0..total)
            .map(|slot| {
                let raw = look
                    .audio_outputs
                    .get(slot)
                    .map(String::as_str)
                    .unwrap_or("");
                audio::SlotAudioTarget::from_token(raw, look.audio_per_display)
            })
            .collect();
        host.audio
            .get_mut()
            .configure_routing(look.audio_per_display, targets);
        for i in 0..host.instances.len() {
            let mon_name = host
                .compositor
                .as_ref()
                .and_then(|c| c.pane_monitor_name(i))
                .map(str::to_string);
            let lpid = host.instances[i].launch_pid;
            host.audio.get_mut().register_slot(i, lpid, mon_name);
        }
    }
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
        #[cfg(unix)]
        if draws && let Some(dmabuf) = inst.dmabuf.clone() {
            let ring = inst.ring.clone();
            if let Some(comp) = host.compositor.as_mut() {
                comp.set_dmabuf(i, Some(dmabuf), ring);
            }
        }
    }
    // Poll and publish once immediately so pre-launched InputBlocks carry any pinned or
    // boot-pre-seated controllers before the game finishes its startup enumeration.
    host.poll_pads();
    let open = vec![false; host.instances.len()];
    let pads_held = vec![false; host.instances.len()];
    let virtual_cursors = host.multi_mouse_active();
    let focus_pane = host.focus_pane_projection(None, false);
    let pane_hwnds = host.pane_compositor_hwnds();
    host.input.publish_session_profiles(
        &mut host.instances,
        &host.routing.profiles,
        &host.routing.seat_map,
        &open,
        &pads_held,
        None,
        virtual_cursors,
        None,
        focus_pane,
        &pane_hwnds,
    );
    if should_open_launching_shell(
        peerparty_launcher_rt::shell_state::is_unified_shell_mode(),
        cfg!(unix),
        host.prefs.overlay,
        host.compositor.as_ref().is_some_and(|c| c.hwnd() != 0),
    ) {
        host.open_shell_launching();
    } else {
        #[cfg(unix)]
        crate::backend::linux::handoff::signal_curtain_dismiss();
    }
    host.run();
}
