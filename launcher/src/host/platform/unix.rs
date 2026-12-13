//! Unix / Linux / SteamOS host backend implementation for `launcher/src/host`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Instant;

use eframe::egui;
use peerparty_protocol::ipc::HostMsg;
use peerparty_protocol::transport::IpcEndpoint;

use crate::host::compositor::{CompositorWindow, MonitorBounds};
use crate::host::desktop::{self, Rect};
use crate::host::input_hub::{self, InputBlock};
use crate::host::instance::Viewport;
use crate::host::layout_studio::{LayoutStudio, StudioSync};
use crate::host::pipe::{Current, Pipe};
use crate::host::session_launch::SessionLaunch;
use crate::host::session_overlay::{UnixToastHudRenderer, unix_toast_hud};
use crate::host::{
    AudioState, OverlayOwner, SessionHost, audio, frame, overlay_render, perf, ring, shell_ui,
};

pub mod exports {
    pub use peerparty_launcher_display::desktop::notify_ended;
}

pub(crate) mod crate_exports {
    pub(crate) use peerparty_launcher_display::unix;
    pub(crate) use peerparty_launcher_display::unix::{gamebar, input, window};
    pub(crate) use peerparty_launcher_display::x11;
    pub(crate) use peerparty_launcher_display::x11::set_gamescope_launcher_focus;
    pub(crate) use peerparty_launcher_gfx::dmabuf;
    pub(crate) use peerparty_launcher_gfx::vkblit;
}

// ---------------------------------------------------------------------------
// IPC pipe transport (loopback TCP + cross-thread Commands)
// ---------------------------------------------------------------------------

pub(crate) struct PipeWakeup(SocketAddr);

impl PipeWakeup {
    pub(crate) fn tcp(addr: SocketAddr) -> Self {
        Self(addr)
    }

    pub(crate) fn wake(&self) {
        let _ =
            std::net::TcpStream::connect_timeout(&self.0, std::time::Duration::from_millis(200));
    }
}

pub(crate) struct PipePlatformState {
    pub(crate) current: Current,
}

impl PipePlatformState {
    pub(crate) fn new(current: Current) -> Self {
        Self { current }
    }
}

/// Commands to the hook from another thread than the one reading `rx` (Linux's
/// `--invite`, backend/linux/control.rs).
pub struct Commands {
    tx: Sender<String>,
    current: Current,
}

impl Commands {
    /// Sends `msg` to the newest connection; whether there is one.
    pub fn send(&self, msg: &HostMsg) -> bool {
        let connected = self.current.lock().is_some();
        connected && self.tx.send(msg.to_line()).is_ok()
    }
}

pub(crate) fn pipe_for_game(_ipc: Option<&std::ffi::OsStr>) -> Option<Pipe> {
    Pipe::create_tcp()
}

impl Pipe {
    /// A handle for sending commands from another thread.
    pub fn commands(&self) -> Commands {
        Commands {
            tx: self.tx.clone(),
            current: self.platform.current.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Instance & shared-memory allocation
// ---------------------------------------------------------------------------

pub(crate) struct InstancePlatform {
    /// Original Linux host PID spawned for this copy (preserved even when a Proton/Wine
    /// hook later reports its Windows PID via `follow_pid`).
    pub(crate) launch_pid: u32,
    /// Zero-copy DMA-BUF receiver for this copy on Linux/Unix (if active).
    pub(crate) dmabuf: Option<Arc<crate_exports::dmabuf::DmabufReceiver>>,
}

impl InstancePlatform {
    pub(crate) fn new(pid: u32) -> Self {
        Self {
            launch_pid: pid,
            dmabuf: None,
        }
    }

    pub(crate) fn detached() -> Self {
        Self {
            launch_pid: 0,
            dmabuf: None,
        }
    }

    pub(crate) fn launch_pid(&self) -> u32 {
        self.launch_pid
    }

    pub(crate) fn active_perf_pid(&self, pid: u32) -> u32 {
        if self.launch_pid != 0 {
            self.launch_pid
        } else {
            pid
        }
    }

    pub(crate) fn has_dmabuf_surface(&self) -> bool {
        self.dmabuf.as_ref().is_some_and(|d| d.surface().is_some())
    }

    pub(crate) fn take_from_launch(&mut self, launch: &mut SessionLaunch) {
        self.dmabuf = launch.dmabuf.take();
    }

    pub(crate) fn attach_dmabuf(
        &self,
        comp: Option<&mut CompositorWindow>,
        slot: usize,
        draws: bool,
        ring: &Option<Arc<ring::RingBlock>>,
    ) {
        if draws
            && let Some(dmabuf) = self.dmabuf.clone()
            && let Some(comp) = comp
        {
            comp.set_dmabuf(slot, Some(dmabuf), ring.clone());
        }
    }
}

pub(crate) fn prefer_viewport_game_rect(viewport: Option<&Viewport>) -> Option<Rect> {
    let v = viewport.filter(|v| v.width > 100 && v.height > 100)?;
    let (w, h) = (
        i32::try_from(v.width).unwrap_or(i32::MAX),
        i32::try_from(v.height).unwrap_or(i32::MAX),
    );
    Some(Rect {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    })
}

pub(crate) fn create_ring_block(pid: u32, pixels: bool) -> Option<Arc<ring::RingBlock>> {
    if pixels {
        ring::RingBlock::create_file(&desktop::frame_dir(), pid)
    } else {
        None
    }
}

pub(crate) fn create_frame_shared(
    endpoint: &IpcEndpoint,
    pid: u32,
    pixels: usize,
) -> Option<frame::Shared> {
    match endpoint {
        IpcEndpoint::TcpToken { .. } => {
            frame::Shared::create_file(&desktop::frame_dir(), pid, pixels)
        }
        IpcEndpoint::WinPipe { .. } => None,
    }
}

pub(crate) fn create_input_block(endpoint: &IpcEndpoint, pid: u32) -> Option<InputBlock> {
    match endpoint {
        IpcEndpoint::TcpToken { .. } => InputBlock::create_file(&desktop::frame_dir(), pid),
        IpcEndpoint::WinPipe { .. } => None,
    }
}

pub(crate) fn create_input_block_for_slot(endpoint: &IpcEndpoint, slot: u32) -> Option<InputBlock> {
    match endpoint {
        IpcEndpoint::TcpToken { .. } => {
            InputBlock::create_file_for_slot(&desktop::frame_dir(), slot)
        }
        IpcEndpoint::WinPipe { .. } => None,
    }
}

// ---------------------------------------------------------------------------
// Cursor, DPI & launch handoff
// ---------------------------------------------------------------------------

/// Current OS mouse pointer coordinates relative to `mon` (physical pixels), if available.
pub(crate) fn current_cursor_rel_to(mon: MonitorBounds) -> Option<(i32, i32)> {
    let (x, y) = crate_exports::unix::input::last_cursor_pos()?;
    let right = mon
        .x
        .saturating_add(i32::try_from(mon.width).unwrap_or(i32::MAX));
    let bottom = mon
        .y
        .saturating_add(i32::try_from(mon.height).unwrap_or(i32::MAX));
    (x >= mon.x && x < right && y >= mon.y && y < bottom).then_some((x - mon.x, y - mon.y))
}

pub(crate) fn shell_dpi_scale(
    compositor: Option<&CompositorWindow>,
    mon_idx: usize,
    mon: MonitorBounds,
) -> f32 {
    let env_scale = std::env::var(peerparty_protocol::env::UI_SCALE).ok();
    let couch = crate::ui::want_couch_fullscreen();
    let live_scale = compositor.and_then(|c| c.monitor_live_scale(mon_idx));
    let per_output =
        live_scale.is_some() || compositor.is_some_and(|c| c.monitor_has_per_output_dpi(mon_idx));
    let effective_mon = if let Some(s) = live_scale {
        MonitorBounds {
            dpi: crate::backend::linux::display::scale_to_dpi(s),
            ..mon
        }
    } else {
        mon
    };
    SessionHost::unix_shell_dpi_scale_ex(effective_mon, per_output, couch, env_scale.as_deref())
}

pub(crate) fn finish_launching_handoff(
    compositor: Option<&CompositorWindow>,
    mon0: MonitorBounds,
    dpi_scale: f32,
    warmup_ms: u128,
    present_ms: u128,
) {
    if compositor.is_some() {
        crate::backend::linux::handoff::signal_curtain_dismiss();
    }
    crate::launch::shell_note(&format!(
        "open_shell_launching presented (unix {}x{} dpi_scale={dpi_scale:.2} warmup={warmup_ms}ms present={present_ms}ms)",
        mon0.width, mon0.height,
    ));
}

pub(crate) fn dismiss_launch_curtain() {
    crate::backend::linux::handoff::signal_curtain_dismiss();
}

// ---------------------------------------------------------------------------
// System overlay, input capture & direct mouse routing
// ---------------------------------------------------------------------------

pub(crate) fn is_steam_overlay_active() -> bool {
    crate_exports::x11::gamescope_steam_overlay_active()
}

pub(crate) fn quick_access_button_allowed() -> bool {
    !crate::backend::linux::display::in_gamescope()
}

pub(crate) fn apply_input_capture(
    want_capture: bool,
    _ui_wants_capture: bool,
    _avoid_swallow: bool,
    target_mon: Option<usize>,
    focus_blocked_by_ui: bool,
) {
    if want_capture {
        crate_exports::input::set_capture_monitor(target_mon);
    }
    crate_exports::input::capture(want_capture);
    if want_capture && focus_blocked_by_ui {
        input_hub::linux_raw::release_x11_fallback();
    }
}

pub(crate) fn clear_input_capture_state() {}

pub(crate) fn gpu_wake_raw(_compositor: Option<&CompositorWindow>, _i: usize) -> usize {
    0
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_direct_mouse_target(
    _compositor: Option<&CompositorWindow>,
    _i: usize,
    block: &InputBlock,
    hwnd: isize,
    client_w: u32,
    client_h: u32,
    virtual_cursor: bool,
    active: bool,
) -> input_hub::DirectMouseTarget {
    input_hub::DirectMouseTarget {
        mapping: block.mapping(),
        hwnd,
        client_w,
        client_h,
        virtual_cursor,
        active,
    }
}

// ---------------------------------------------------------------------------
// PipeWire per-display audio routing
// ---------------------------------------------------------------------------

pub(crate) fn configure_session_audio(
    host: &mut SessionHost,
    audio_per_display: bool,
    audio_outputs: &[String],
    total: usize,
) {
    let targets: Vec<audio::SlotAudioTarget> = (0..total)
        .map(|slot| {
            let raw = audio_outputs.get(slot).map(String::as_str).unwrap_or("");
            audio::SlotAudioTarget::from_token(raw, audio_per_display)
        })
        .collect();
    host.audio
        .get_mut()
        .configure_routing(audio_per_display, targets);
    for i in 0..host.instances.len() {
        let mon_name = host
            .compositor
            .as_ref()
            .and_then(|c| c.pane_monitor_name(i))
            .map(str::to_string);
        let lpid = host.instances[i].launch_pid();
        host.audio.get_mut().register_slot(i, lpid, mon_name);
    }
}

pub(crate) fn register_audio_slot(
    audio_state: &mut AudioState,
    compositor: Option<&CompositorWindow>,
    seat_idx: usize,
    launch_pid: u32,
) {
    let mon_name = compositor
        .and_then(|c| c.pane_monitor_name(seat_idx))
        .map(str::to_string);
    audio_state
        .get_mut()
        .register_slot(seat_idx, launch_pid, mon_name);
}

pub(crate) fn take_audio_fallback_toast(audio_mixer: &mut audio::AudioMixer) -> Option<String> {
    audio_mixer.take_fallback_toast()
}

pub(crate) fn sync_audio_monitors(
    audio_state: &mut AudioState,
    compositor: Option<&CompositorWindow>,
    total: usize,
) {
    if let Some(c) = compositor {
        let mons: Vec<Option<String>> = (0..total)
            .map(|i| c.pane_monitor_name(i).map(str::to_string))
            .collect();
        audio_state.get_mut().update_slot_monitors(mons);
    }
}

pub(crate) fn set_audio_per_display(host: &mut SessionHost, on: bool) {
    host.audio.get_mut().set_per_display(on);
    host.sync_audio_monitors();
}

pub(crate) fn cycle_player_audio_sink(host: &mut SessionHost, i: usize) {
    let next = host.audio.get_mut().cycle_slot_target(i);
    let lbl = host.audio.slot_output_label(i);
    if let Some(inst) = host.instances.get(i) {
        inst.send(&HostMsg::Note {
            text: format!("session: player {} audio output -> {lbl} ({next:?})", i + 1),
        });
    }
}

pub(crate) fn shell_audio_state(
    audio_state: &AudioState,
    total_players: usize,
) -> (bool, Vec<audio::AudioSinkOption>, Vec<String>) {
    (
        audio_state.per_display_enabled(),
        audio_state.available_sinks(),
        (0..total_players)
            .map(|i| audio_state.slot_output_label(i))
            .collect(),
    )
}

pub(crate) fn pane_audio_output_label(
    audio_state: &AudioState,
    compositor: Option<&CompositorWindow>,
    i: usize,
) -> Option<String> {
    (audio_state.per_display_enabled() || compositor.is_some_and(|c| c.monitors().len() > 1))
        .then(|| audio_state.slot_output_label(i))
}

// ---------------------------------------------------------------------------
// Studio, Shell, Overlay & Perf HUD platform hooks
// ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct StudioPlatformState {
    pub(crate) last_mon: Option<usize>,
}

impl StudioPlatformState {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn reset(&mut self) {
        self.last_mon = None;
    }

    pub(crate) fn clear_other_monitor(
        &mut self,
        compositor: Option<&CompositorWindow>,
        active_mon: usize,
    ) {
        if let Some(c) = compositor {
            if let Some(prev_mon) = self.last_mon.take()
                && prev_mon != active_mon
            {
                c.clear_overlay_ui(prev_mon);
            }
        } else {
            self.last_mon = None;
        }
    }

    pub(crate) fn clear_if_changed(
        &mut self,
        compositor: Option<&CompositorWindow>,
        active_mon: usize,
        studio: &mut LayoutStudio,
    ) {
        if let Some(prev_mon) = self.last_mon
            && prev_mon != active_mon
        {
            if let Some(c) = compositor {
                c.clear_overlay_ui(prev_mon);
            }
            self.last_mon = None;
            studio.mark_dirty();
        }
    }

    pub(crate) fn record_gpu_monitor(&mut self, active_mon: usize) {
        self.last_mon = Some(active_mon);
    }

    pub(crate) fn on_monitor_recreated(&mut self, mon: usize, studio: &mut LayoutStudio) {
        if self.last_mon == Some(mon) {
            self.last_mon = None;
            if studio.active {
                studio.mark_dirty();
            }
        }
    }

    pub(crate) fn remap_monitors(&mut self, map_mon: impl Fn(usize) -> Option<usize>) {
        self.last_mon = self.last_mon.and_then(map_mon);
    }

    pub(crate) fn present_software_studio(
        &mut self,
        compositor: Option<&CompositorWindow>,
        active_mon: usize,
        monitor_count: usize,
        studio: &mut LayoutStudio,
    ) {
        let target_mon = studio.active_monitor.min(monitor_count.saturating_sub(1));
        if let Some(prev_mon) = self.last_mon
            && prev_mon != target_mon
        {
            if let Some(c) = compositor {
                c.set_overlay_pixels(prev_mon, None);
            }
            self.last_mon = None;
            studio.mark_dirty();
        }
        if target_mon != active_mon {
            // Monitor changed mid-tick (e.g., pressing `M`); redraw next tick against
            // the new monitor's bounds and avoid uploading old-monitor pixels to it.
            studio.mark_dirty();
        } else if let Some(ov) = studio.take_overlay_pixels()
            && let Some(c) = compositor
        {
            c.set_overlay_pixels(target_mon, Some(ov));
            self.last_mon = Some(target_mon);
        }
    }
}

#[derive(Default)]
pub(crate) struct PerfHudPlatformState {
    pub(crate) unix_toast_gpu: UnixToastHudRenderer,
}

impl PerfHudPlatformState {
    pub(crate) fn invalidate_hud(&mut self) {}
}

pub(crate) fn mark_shell_dirty_if_needed(
    ui: &mut shell_ui::ShellUi<crate::ui::App>,
    use_gpu: bool,
    need_snapshot: bool,
) {
    if !use_gpu && need_snapshot {
        ui.mark_dirty();
    }
}

pub(crate) fn present_shell_frame(
    c: &mut CompositorWindow,
    ui: &mut shell_ui::ShellUi<crate::ui::App>,
    shell_mon: usize,
    use_gpu: bool,
    gpu_frame: Option<(
        crate::host::gpu_egui::EguiLayer,
        eframe::egui::TexturesDelta,
    )>,
    stage_arg: Option<([u32; 2], [f32; 4])>,
) -> bool {
    if use_gpu {
        if let Some((layer, delta)) = gpu_frame {
            c.set_overlay_ui_and_stage(shell_mon, Some(layer), delta, stage_arg);
        } else {
            c.set_stage_transform(shell_mon, stage_arg);
        }
        false
    } else if let Some(ov) = ui.take_overlay_pixels() {
        c.set_overlay_and_stage(shell_mon, Some(ov), stage_arg);
        true
    } else {
        c.set_stage_transform(shell_mon, stage_arg);
        false
    }
}

pub(crate) fn clear_pane_toast(_compositor: Option<&mut CompositorWindow>, _i: usize) {}

/// Whether copy `i`'s Compact Overlay composites directly onto its Linux/SteamOS
/// Vulkan compositor window rather than depending on in-game frame injection.
pub(crate) fn uses_compositor_overlay(
    compositor: Option<&CompositorWindow>,
    shell_monitor: Option<usize>,
    i: usize,
) -> bool {
    compositor
        .filter(|c| c.hwnd() != 0)
        .is_some_and(|c| shell_monitor != Some(c.pane_monitor(i)))
}

pub(crate) fn needs_software_recomposite(host: &SessionHost, i: usize) -> bool {
    host.uses_compositor_overlay(i)
        && host.compositor.as_ref().is_some_and(|c| {
            let mon = c.pane_monitor(i);
            matches!(
                host.shell.monitor_overlay_owner.get(mon).copied().flatten(),
                None | Some(OverlayOwner::Shell)
            )
        })
}

/// Blits all open pane canvases on pane `i`'s monitor into a monitor-sized RGBA buffer
/// for the Unix Vulkan compositor fallback path, returning the target monitor index.
pub(crate) fn present_composited_panes(host: &SessionHost, i: usize) -> Option<usize> {
    if !host.uses_compositor_overlay(i) {
        return None;
    }
    let c = host.compositor.as_ref()?;
    let mon = c.pane_monitor(i);
    let mon_b = c.monitors().get(mon).copied().unwrap_or_else(|| c.bounds());
    let (mw, mh) = (mon_b.width as usize, mon_b.height as usize);
    if mw == 0 || mh == 0 {
        return None;
    }
    let mut rgba = vec![0u8; mw * mh * 4];
    let display_panes = c.display_panes();
    for (k, pane_ov) in host.overlay.panes.iter().enumerate() {
        if pane_ov.visible
            && c.pane_monitor(k) == mon
            && let Some(pr) = display_panes.get(k)
        {
            unix_toast_hud::blit_canvas_into_monitor_rgba(
                &mut rgba,
                mw,
                mh,
                &pane_ov.render.render.canvas,
                pr.x,
                pr.y,
            );
        }
    }
    let ov = Arc::new(crate_exports::vkblit::OverlayPixels {
        width: mon_b.width,
        height: mon_b.height,
        rgba,
    });
    c.set_overlay_pixels(mon, Some(ov));
    Some(mon)
}

pub(crate) fn on_pane_overlay_hidden_fallback(host: &mut SessionHost, i: usize) {
    if let Some(mon) = host.compositor.as_ref().map(|c| c.pane_monitor(i))
        && host.shell.monitor != Some(mon)
        && !(host.layout_studio.active && host.layout_studio.active_monitor == mon)
    {
        host.set_monitor_overlay_owner(mon, None);
    }
}

/// Composites lightweight corner toasts (and optional 2 Hz RTSS performance HUDs)
/// directly onto each active Linux/SteamOS Vulkan compositor monitor whenever no full
/// `ShellUi`, `LayoutStudio`, or Compact Overlay owns that monitor.
pub(crate) fn frame_compositor_toasts_pre(host: &mut SessionHost, scale: f32, time: f64) {
    let hud_mode = perf::PerfHudMode::from_pref(&host.prefs.perf_hud);
    let hud_active = hud_mode != perf::PerfHudMode::Off;
    let (hud_tick, perf_snap) = sample_unix_hud_snapshot(host, hud_active);
    let Some((monitors, display_panes, pane_monitors, upscale)) =
        host.compositor.as_ref().map(|c| {
            let mons = c.monitors().to_vec();
            let panes = c.display_panes();
            let p_mons: Vec<usize> = (0..host.overlay.panes.len())
                .map(|i| c.pane_monitor(i))
                .collect();
            (mons, panes, p_mons, c.upscale())
        })
    else {
        return;
    };
    let mon_count = monitors.len();
    let studio_mon = host.layout_studio.active.then(|| {
        host.layout_studio
            .active_monitor
            .min(mon_count.saturating_sub(1))
    });
    let sync = host.studio_sync();
    let global_cap = match *host.perf.fps_cap {
        crate::launch::FpsCap::Fixed(n) => n,
        _ => 0,
    };
    let show_graph = host.prefs.perf_hud_graph;
    for (mon, mon_b) in monitors.iter().enumerate() {
        let Some(use_gpu_egui) = host
            .compositor
            .as_ref()
            .filter(|c| c.has_unix_toast_output(mon))
            .map(|c| c.supports_gpu_overlay(mon))
        else {
            continue;
        };
        let owner = host.shell.monitor_overlay_owner.get(mon).copied().flatten();
        let (mw, mh) = (mon_b.width as usize, mon_b.height as usize);
        let allowed =
            unix_toast_hud::unix_monitor_allows_toast(mon, host.shell.monitor, studio_mon, owner)
                && mw > 0
                && mh > 0;
        let (active_panes, hud_panes) = collect_unix_monitor_toast_panes(
            host,
            mon,
            allowed,
            hud_active,
            &pane_monitors,
            &display_panes,
        );
        let key = unix_toast_hud::unix_monitor_toast_key_with_hud(
            mon_b.width,
            mon_b.height,
            scale,
            &active_panes,
            if hud_panes.is_empty() {
                None
            } else {
                hud_tick.map(|t| (t, hud_mode as u8, u8::from(show_graph)))
            },
            use_gpu_egui,
        );
        let changed = host
            .compositor
            .as_mut()
            .is_some_and(|c| c.update_unix_toast_key(mon, key));
        if !changed {
            continue;
        }
        if key.is_none() {
            if let Some(c) = host.compositor.as_ref() {
                c.set_toast_pixels(mon, None);
            }
            continue;
        }
        if use_gpu_egui {
            render_unix_monitor_toasts_gpu(
                host,
                mon,
                mon_b.width,
                mon_b.height,
                scale,
                time,
                &hud_panes,
                perf_snap.as_deref(),
                global_cap,
                sync,
                hud_mode,
                show_graph,
                upscale,
                &active_panes,
            );
            continue;
        }
        render_unix_monitor_toasts_cpu(
            host,
            mon,
            mon_b.width,
            mon_b.height,
            scale,
            time,
            &hud_panes,
            perf_snap.as_deref(),
            global_cap,
            sync,
            hud_mode,
            show_graph,
            upscale,
            &active_panes,
        );
    }
}

pub(crate) fn try_compositor_pane_toast(
    host: &mut SessionHost,
    i: usize,
    _scale: f32,
    _time: f64,
) -> bool {
    if host
        .compositor
        .as_ref()
        .is_some_and(|c| c.has_unix_toast_output(c.pane_monitor(i)))
    {
        host.overlay.panes[i].toasts_held = None;
        if let Some(f) = host.instances[i].frame.as_mut() {
            f.hide();
        }
        true
    } else {
        false
    }
}

pub(crate) fn frame_perf_hud(_host: &mut SessionHost) {}

fn sample_unix_hud_snapshot(
    host: &mut SessionHost,
    hud_active: bool,
) -> (Option<u64>, Option<Arc<perf::PerfSnapshot>>) {
    if !hud_active {
        return (None, None);
    }
    if host
        .perf
        .monitor
        .needs_sample(host.instances.len(), perf::SampleMode::Full, Instant::now())
    {
        let target_hz = host.cached_monitor_refresh_hz(0);
        let diag = host.diag_context();
        perf::sample_instances(
            &mut host.perf.monitor,
            &host.instances,
            host.compositor.as_ref(),
            target_hz,
            &host.perf.monitor_refresh_hz,
            diag,
            perf::SampleMode::Full,
        );
    }
    let (snap_gen, snap) = host.perf.monitor.snapshot_with_gen();
    (Some(snap_gen), Some(snap))
}

fn collect_unix_monitor_toast_panes(
    host: &mut SessionHost,
    mon: usize,
    allowed: bool,
    hud_active: bool,
    pane_monitors: &[usize],
    display_panes: &[peerparty_protocol::session::PaneRect],
) -> (
    Vec<(
        usize,
        peerparty_protocol::session::PaneRect,
        Vec<(String, String)>,
    )>,
    Vec<(usize, peerparty_protocol::session::PaneRect)>,
) {
    let mut active_panes = Vec::new();
    let mut hud_panes = Vec::new();
    if !allowed {
        return (active_panes, hud_panes);
    }
    for (i, pane_ov) in host.overlay.panes.iter_mut().enumerate() {
        if pane_monitors.get(i).copied() != Some(mon)
            || pane_ov.visible
            || host.instances[i].is_gone()
        {
            continue;
        }
        let Some(pr) = display_panes
            .get(i)
            .copied()
            .filter(|p| p.width > 0 && p.height > 0)
        else {
            continue;
        };
        if hud_active && pr.width >= 120 && pr.height >= 60 {
            hud_panes.push((i, pr));
        }
        if pane_ov.overlay.has_toasts() {
            let list = pane_ov.overlay.toast_list();
            if !list.is_empty() {
                active_panes.push((i, pr, list));
            }
        }
    }
    (active_panes, hud_panes)
}

#[allow(clippy::too_many_arguments)]
fn render_unix_monitor_toasts_gpu(
    host: &mut SessionHost,
    mon: usize,
    mon_w: u32,
    mon_h: u32,
    scale: f32,
    time: f64,
    hud_panes: &[(usize, peerparty_protocol::session::PaneRect)],
    perf_snap: Option<&perf::PerfSnapshot>,
    global_cap: u16,
    sync: StudioSync,
    hud_mode: perf::PerfHudMode,
    show_graph: bool,
    upscale: bool,
    active_panes: &[(
        usize,
        peerparty_protocol::session::PaneRect,
        Vec<(String, String)>,
    )],
) {
    let need_snapshot = host
        .compositor
        .as_ref()
        .is_none_or(|c| c.needs_unix_toast_gpu_snapshot(mon));
    let toast_rects: Vec<(usize, peerparty_protocol::session::PaneRect)> =
        active_panes.iter().map(|&(i, pr, _)| (i, pr)).collect();
    let panes = &mut host.overlay.panes;
    let (layer, mut out_delta, raw_delta_non_empty) =
        host.perf.platform_hud.unix_toast_gpu.render_monitor(
            mon_w,
            mon_h,
            scale,
            time,
            hud_panes,
            perf_snap,
            &host.perf.pane_fps_caps,
            global_cap,
            sync,
            hud_mode,
            show_graph,
            upscale,
            &toast_rects,
            |i, ui| panes[i].overlay.toasts_frame(ui),
            need_snapshot,
        );
    if let Some(c) = host.compositor.as_mut() {
        c.set_toast_ui(mon, layer, out_delta);
        c.mark_unix_toast_gpu_seeded(mon, true);
        if raw_delta_non_empty {
            c.invalidate_other_unix_toast_gpu_seeds(mon);
        }
    } else {
        out_delta.clear();
    }
}

/// CPU OverlayPixels fallback strictly when the Vulkan swap chain lacks native GPU egui.
#[allow(clippy::too_many_arguments)]
fn render_unix_monitor_toasts_cpu(
    host: &mut SessionHost,
    mon: usize,
    mon_w: u32,
    mon_h: u32,
    scale: f32,
    time: f64,
    hud_panes: &[(usize, peerparty_protocol::session::PaneRect)],
    perf_snap: Option<&perf::PerfSnapshot>,
    global_cap: u16,
    sync: StudioSync,
    hud_mode: perf::PerfHudMode,
    show_graph: bool,
    upscale: bool,
    active_panes: &[(
        usize,
        peerparty_protocol::session::PaneRect,
        Vec<(String, String)>,
    )],
) {
    if let Some(c) = host.compositor.as_mut() {
        c.mark_unix_toast_gpu_seeded(mon, false);
    }
    let (mw, mh) = (mon_w as usize, mon_h as usize);
    let mut rgba = vec![0u8; mw * mh * 4];
    let mut any_drawn = false;
    if let Some(snap) = perf_snap {
        for &(i, pr) in hud_panes {
            let Some(copy) = snap.copies.get(i) else {
                continue;
            };
            let cap = host
                .perf
                .pane_fps_caps
                .get(i)
                .copied()
                .flatten()
                .unwrap_or(global_cap);
            let tfps = if cap > 0 {
                f32::from(cap)
            } else {
                let hz = copy.monitor_hz.max(30) as f32;
                match sync {
                    StudioSync::Half => hz * 0.5,
                    StudioSync::Third => hz / 3.0,
                    _ => hz,
                }
            };
            if let Some((ox, oy, _, _)) = host.perf.hud_renderer.rasterize_pane(
                pr.width, pr.height, scale, time, copy, tfps, hud_mode, show_graph, upscale,
            ) {
                unix_toast_hud::blend_canvas_into_monitor_rgba(
                    &mut rgba,
                    mw,
                    mh,
                    host.perf.hud_renderer.canvas(),
                    pr.x + ox,
                    pr.y + oy,
                );
                any_drawn = true;
            }
        }
    }
    for &(i, pr, _) in active_panes {
        let p = &mut host.overlay.panes[i];
        p.render.fonts();
        let (w, h) = (pr.width as f32, pr.height as f32);
        let ppp = overlay_render::scale_for(h, scale);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(w / ppp, h / ppp),
            )),
            time: Some(time),
            ..Default::default()
        };
        p.render.ctx.set_pixels_per_point(ppp);
        let mut area = None;
        let out = p
            .render
            .ctx
            .run_ui(input, |ui| area = p.overlay.toasts_frame(ui));
        p.render.render.textures.apply(out.textures_delta);
        p.render.render.invalidate();
        if let Some(area) = area {
            let prims = p.render.ctx.tessellate(out.shapes, out.pixels_per_point);
            let x0 = (area.min.x * ppp).floor().max(0.0);
            let y0 = (area.min.y * ppp).floor().max(0.0);
            let cw = ((area.max.x * ppp).ceil() - x0).max(1.0) as usize;
            let ch = ((area.max.y * ppp).ceil() - y0).max(1.0) as usize;
            let mut canvas = crate::host::raster::Canvas::new(cw, ch);
            canvas.clear(egui::Color32::TRANSPARENT);
            p.render
                .render
                .textures
                .draw(&mut canvas, &prims, out.pixels_per_point, (x0, y0));
            unix_toast_hud::blend_canvas_into_monitor_rgba(
                &mut rgba,
                mw,
                mh,
                &canvas,
                pr.x + x0 as i32,
                pr.y + y0 as i32,
            );
            any_drawn = true;
        }
    }
    let ov = any_drawn.then(|| {
        Arc::new(crate_exports::vkblit::OverlayPixels {
            width: mon_w,
            height: mon_h,
            rgba,
        })
    });
    if let Some(c) = host.compositor.as_ref() {
        c.set_toast_pixels(mon, ov);
    }
}
