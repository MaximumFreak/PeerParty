//! Windows host backend implementation for `peerparty_host`.

use std::net::SocketAddr;
use std::os::windows::io::FromRawHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::Instant;

use peerparty_protocol::ipc::HookMsg;
use peerparty_protocol::transport::{IpcEndpoint, pipe_name};
use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_INBOUND,
    PIPE_ACCESS_OUTBOUND,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

use peerparty_display::desktop::{self, Rect};
use peerparty_gfx::{frame, ring};
use peerparty_input::input_hub::{self, InputBlock};
use peerparty_layout::{LayoutStudio, StudioSync};
use peerparty_shell_ui as shell_ui;

use crate::compositor::{CompositorWindow, MonitorBounds};
use crate::instance::Viewport;
use crate::pipe::{Pipe, PipeWriter, reader};
use crate::session_launch::{SessionLaunch, initial_session_monitors};
use crate::{AudioState, SessionHost, perf};
use peerparty_rt::os::windows::owner_only;

pub mod exports {
    pub use super::{
        desktop_dpi_aware, initial_session_bounds, primary_monitor_bounds, set_unified_shell_mode,
    };
}

pub mod crate_exports {
    pub use peerparty_display::window;
    pub use peerparty_gfx::gpu;
    pub use peerparty_input::input;

    pub use super::{
        clear_persistent_shell, has_pending_split_switch, is_unified_shell_mode,
        persistent_shell_hwnd, register_persistent_shell,
    };
}

// ---------------------------------------------------------------------------
// Unified shell bridge (Windows persistent shell HWND & App handoff)
// ---------------------------------------------------------------------------

/// Marks whether `SessionHost` is running inside the unified GPU shell process.
pub fn set_unified_shell_mode(on: bool) {
    peerparty_rt::shell_state::set_unified_shell_mode(on);
}

/// Returns whether `SessionHost` is running inside the unified GPU shell process.
pub fn is_unified_shell_mode() -> bool {
    peerparty_rt::shell_state::is_unified_shell_mode()
}

/// Registers the main thread's persistent shell `HWND` so `CompositorWindow` adopts it
/// for monitor 0 (morphing it in-place to borderless fullscreen and reusing its live
/// `Gpu`) instead of creating a second window. Resets `CLOSE_ASKED` up front so an early
/// Cancel Launch is preserved rather than wiped when `run_session()` starts.
pub fn register_persistent_shell(hwnd: usize) {
    peerparty_rt::shell_state::register_persistent_shell(hwnd);
}

/// Unregisters the persistent shell `HWND` before `shell_win` exits.
pub fn clear_persistent_shell() {
    peerparty_rt::shell_state::clear_persistent_shell();
}

/// Returns the registered persistent shell `HWND` (or `0` for headless / CLI sessions).
pub fn persistent_shell_hwnd() -> usize {
    peerparty_rt::shell_state::persistent_shell_hwnd()
}

/// True when a split-to-split game switch is queued, so dropping the current session's
/// `HostWindow` keeps the persistent window in borderless fullscreen with zero desktop flash.
pub fn has_pending_split_switch() -> bool {
    peerparty_rt::shell_state::has_pending_split_switch()
}

/// Enables per-monitor DPI awareness for the current process.
pub fn desktop_dpi_aware() {
    desktop::dpi_aware();
}

/// Returns the bounds of the primary display monitor.
pub fn primary_monitor_bounds() -> MonitorBounds {
    MonitorBounds::primary()
}

/// Enables DPI awareness and measures the primary monitor a split-screen session opens on
/// (`--monitor`'s number, else the main one) before the copies start.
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

// ---------------------------------------------------------------------------
// IPC pipe transport (Win32 named pipes + TCP fallback)
// ---------------------------------------------------------------------------

pub(crate) enum PipeWakeup {
    WinPipe(String),
    Tcp(SocketAddr),
}

impl PipeWakeup {
    pub(crate) fn tcp(addr: SocketAddr) -> Self {
        Self::Tcp(addr)
    }

    pub(crate) fn wake(&self) {
        match self {
            Self::WinPipe(name) => {
                // Non-blocking poke of both pipe ends to unblock ConnectNamedPipe;
                // CreateFileW returns immediately if no server instance is waiting.
                poke_named_pipe(&format!("{name}-up"), GENERIC_WRITE);
                poke_named_pipe(&format!("{name}-down"), GENERIC_READ);
            }
            Self::Tcp(addr) => {
                let _ = std::net::TcpStream::connect_timeout(
                    addr,
                    std::time::Duration::from_millis(200),
                );
            }
        }
    }
}

pub(crate) struct PipePlatformState;

impl PipePlatformState {
    pub(crate) fn new(_connected_id: Arc<AtomicU64>) -> Self {
        Self
    }
}

pub(crate) fn pipe_for_game(ipc: Option<&std::ffi::OsStr>) -> Option<Pipe> {
    let tcp = ipc.is_some_and(|v| v.to_string_lossy().trim().eq_ignore_ascii_case("tcp"));
    if tcp {
        Pipe::create_tcp().or_else(Pipe::create)
    } else {
        Pipe::create()
    }
}

struct PipePair {
    up: usize,
    down: usize,
}

impl PipePair {
    fn into_raw(mut self) -> (usize, usize) {
        let pair = (self.up, self.down);
        self.up = 0;
        self.down = 0;
        pair
    }
}

impl Drop for PipePair {
    fn drop(&mut self) {
        if self.up != 0 {
            // SAFETY: `self.up` is an owned non-zero pipe handle not yet closed or moved out.
            unsafe { CloseHandle(self.up as _) };
            self.up = 0;
        }
        if self.down != 0 {
            // SAFETY: `self.down` is an owned non-zero pipe handle not yet closed or moved out.
            unsafe { CloseHandle(self.down as _) };
            self.down = 0;
        }
    }
}

fn make_pair(name: &str, first: bool) -> Option<PipePair> {
    let up = make(&format!("{name}-up"), PIPE_ACCESS_INBOUND, first)?;
    let Some(down) = make(&format!("{name}-down"), PIPE_ACCESS_OUTBOUND, first) else {
        // SAFETY: `up` is an owned pipe handle just created by `make` and not wrapped in `PipePair`.
        unsafe { CloseHandle(up as _) };
        return None;
    };
    Some(PipePair { up, down })
}

impl Pipe {
    /// Creates the first pair of named pipes (so the name exists before the game starts)
    /// and waits for the hook in background threads.
    pub fn create() -> Option<Pipe> {
        let name = pipe_name(
            std::process::id(),
            &peerparty_core::inet::crypto::random_array::<8>(),
        );
        let first = make_pair(&name, true)?;
        let endpoint = IpcEndpoint::WinPipe { name: name.clone() };
        let wakeup = PipeWakeup::WinPipe(name.clone());
        Pipe::start(endpoint, wakeup, move |tx, writer, shutdown| {
            listen(name, first, tx, writer, shutdown);
        })
    }
}

/// A raw pipe handle as a usize, so it can move to its thread. `first`: fails if a pipe
/// of that name exists already (later instances join the one we made).
fn make(name: &str, access: u32, first: bool) -> Option<usize> {
    let wide = peerparty_rt::os::windows::wide(name);
    let open = access
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    let mode = PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let sd = owner_only()?;
    let sa = sd.attributes();
    // SAFETY: `wide` is NUL-terminated UTF-16 and `sa` points to a valid `SECURITY_ATTRIBUTES`
    // whose security descriptor `sd` stays alive for the duration of the call.
    let h = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            open,
            mode,
            PIPE_UNLIMITED_INSTANCES,
            65536,
            65536,
            0,
            &sa,
        )
    };
    (h != INVALID_HANDLE_VALUE).then_some(h as usize)
}

fn connect(h: usize) -> std::fs::File {
    // Fails with ERROR_PIPE_CONNECTED when the client was quicker; that's connected too.
    // SAFETY: `h` is a valid owned named-pipe server handle created by `make`.
    unsafe { ConnectNamedPipe(h as _, std::ptr::null_mut()) };
    // SAFETY: Transfers unique ownership of the valid handle `h` into `std::fs::File`.
    unsafe { std::fs::File::from_raw_handle(h as _) }
}

fn poke_named_pipe(name: &str, access: u32) {
    let wide = peerparty_rt::os::windows::wide(name);
    // SAFETY: `wide` is NUL-terminated UTF-16; optional pointer arguments are null.
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h != INVALID_HANDLE_VALUE {
        // SAFETY: `h` is a valid handle just returned by `CreateFileW`.
        unsafe { CloseHandle(h) };
    }
}

/// Accepts connections one after another, each on a new pair of instances.
fn listen(
    name: String,
    first: PipePair,
    tx: Sender<HookMsg>,
    writer: PipeWriter,
    shutdown: Arc<AtomicBool>,
) {
    let mut pair = Some(first);
    while !shutdown.load(Ordering::SeqCst) {
        let Some(p) = pair.take().or_else(|| make_pair(&name, false)) else {
            return;
        };
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        let (up, down) = p.into_raw();
        // The hook opens -up, then -down.
        let up = connect(up);
        if shutdown.load(Ordering::SeqCst) {
            // SAFETY: `down` is an owned pipe handle extracted via `into_raw` and not yet wrapped.
            unsafe { CloseHandle(down as _) };
            return;
        }
        let down = connect(down);
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        writer.replace(Box::new(down));
        let tx = tx.clone();
        let _ = std::thread::Builder::new()
            .name("peerparty-pipe-in".into())
            .spawn(move || reader(up, tx));
    }
}

// ---------------------------------------------------------------------------
// Instance & shared-memory allocation
// ---------------------------------------------------------------------------

pub(crate) struct InstancePlatform;

impl InstancePlatform {
    pub(crate) fn new(_pid: u32) -> Self {
        Self
    }

    pub(crate) fn detached() -> Self {
        Self
    }

    pub(crate) fn launch_pid(&self) -> u32 {
        0
    }

    pub(crate) fn active_perf_pid(&self, pid: u32) -> u32 {
        pid
    }

    pub(crate) fn has_dmabuf_surface(&self) -> bool {
        false
    }

    pub(crate) fn take_from_launch(&mut self, _launch: &mut SessionLaunch) {}

    pub(crate) fn attach_dmabuf(
        &self,
        _comp: Option<&mut CompositorWindow>,
        _slot: usize,
        _draws: bool,
        _ring: &Option<Arc<ring::RingBlock>>,
    ) {
    }
}

pub(crate) fn prefer_viewport_game_rect(_viewport: Option<&Viewport>) -> Option<Rect> {
    None
}

pub(crate) fn create_ring_block(pid: u32, pixels: bool) -> Option<Arc<ring::RingBlock>> {
    if pixels {
        ring::RingBlock::create_file(&desktop::frame_dir(), pid)
    } else {
        ring::RingBlock::create(pid)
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
        IpcEndpoint::WinPipe { .. } => frame::Shared::create(pid, pixels),
    }
}

pub(crate) fn create_input_block(endpoint: &IpcEndpoint, pid: u32) -> Option<InputBlock> {
    match endpoint {
        IpcEndpoint::TcpToken { .. } => InputBlock::create_file(&desktop::frame_dir(), pid),
        IpcEndpoint::WinPipe { .. } => InputBlock::create(pid),
    }
}

pub(crate) fn create_input_block_for_slot(endpoint: &IpcEndpoint, slot: u32) -> Option<InputBlock> {
    match endpoint {
        IpcEndpoint::TcpToken { .. } => {
            InputBlock::create_file_for_slot(&desktop::frame_dir(), slot)
        }
        IpcEndpoint::WinPipe { .. } => InputBlock::create_for_slot(slot),
    }
}

// ---------------------------------------------------------------------------
// Cursor, DPI & launch handoff
// ---------------------------------------------------------------------------

/// Current OS mouse pointer coordinates relative to `mon` (physical pixels), if available.
pub(crate) fn current_cursor_rel_to(_mon_idx: usize, mon: MonitorBounds) -> Option<(i32, i32)> {
    let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    // SAFETY: `&mut p` is a valid writable `POINT` for the duration of `GetCursorPos`.
    if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) } != 0 {
        return Some((p.x - mon.x, p.y - mon.y));
    }
    None
}

/// Computes monitor DPI scale for `mon_idx` matching `shell_win.rs` (`dpi / 96.0`) so
/// launching, retargeting across monitors, and closing a session have zero UI scale jump.
pub(crate) fn shell_dpi_scale(
    compositor: Option<&CompositorWindow>,
    mon_idx: usize,
    mon: MonitorBounds,
) -> f32 {
    let hwnd = compositor.map_or(0usize, |c| c.hwnd_for_monitor(mon_idx) as usize);
    let dpi = if hwnd != 0 {
        // SAFETY: `hwnd` is a non-zero compositor window handle returned by `CompositorWindow`.
        let d = unsafe {
            windows_sys::Win32::UI::HiDpi::GetDpiForWindow(
                hwnd as windows_sys::Win32::Foundation::HWND,
            )
        };
        if d >= 96 { d } else { mon.dpi }
    } else {
        mon.dpi
    };
    (dpi.max(96) as f32) / 96.0
}

pub(crate) fn finish_launching_handoff(
    compositor: Option<&CompositorWindow>,
    _mon0: MonitorBounds,
    _dpi_scale: f32,
    warmup_ms: u128,
    present_ms: u128,
) {
    if let Some(c) = compositor {
        crate::shell_bridge::finish_session_morph_transition(
            c.hwnd() as windows_sys::Win32::Foundation::HWND
        );
    }
    peerparty_rt::logging::shell_note(&format!(
        "open_shell_launching handoff presented: t+{}ms (warmup={warmup_ms}ms present={present_ms}ms)",
        crate::shell_bridge::launch_elapsed_ms(),
    ));
}

pub(crate) fn dismiss_launch_curtain() {}

// ---------------------------------------------------------------------------
// System overlay, input capture & direct mouse routing
// ---------------------------------------------------------------------------

pub(crate) fn is_steam_overlay_active() -> bool {
    false
}

pub(crate) fn quick_access_button_allowed() -> bool {
    false
}

pub(crate) fn apply_input_capture(
    want_capture: bool,
    ui_wants_capture: bool,
    avoid_swallow: bool,
    target_mon: Option<usize>,
    _focus_blocked_by_ui: bool,
) {
    crate_exports::input::set_local_fallback_monitor(if ui_wants_capture && avoid_swallow {
        target_mon
    } else {
        None
    });
    crate_exports::input::capture(want_capture);
}

pub(crate) fn clear_input_capture_state() {
    crate_exports::input::set_local_fallback_monitor(None);
}

pub(crate) fn gpu_wake_raw(compositor: Option<&CompositorWindow>, i: usize) -> usize {
    compositor
        .and_then(|c| c.gpu_wake_handle_for(i))
        .map_or(0usize, |w| w.raw())
}

pub(crate) fn make_direct_mouse_target(
    compositor: Option<&CompositorWindow>,
    i: usize,
    block: &InputBlock,
    hwnd: isize,
    size: (u32, u32),
    virtual_cursor: bool,
    active: bool,
) -> input_hub::DirectMouseTarget {
    let (client_w, client_h) = size;
    input_hub::DirectMouseTarget {
        mapping: block.mapping(),
        hwnd,
        client_w,
        client_h,
        virtual_cursor,
        wake_event: compositor.and_then(|c| c.gpu_wake_handle_for(i)),
        active,
    }
}

// ---------------------------------------------------------------------------
// Audio routing (Unix PipeWire per-display hooks are no-ops on Windows)
// ---------------------------------------------------------------------------

pub(crate) fn configure_session_audio(
    _host: &mut SessionHost,
    _audio_per_display: bool,
    _audio_outputs: &[String],
    _total: usize,
) {
}

pub(crate) fn register_audio_slot(
    _audio: &mut AudioState,
    _compositor: Option<&CompositorWindow>,
    _seat_idx: usize,
    _launch_pid: u32,
) {
}

pub(crate) fn take_audio_fallback_toast(
    _audio: &mut peerparty_sys::audio::AudioMixer,
) -> Option<String> {
    None
}

pub(crate) fn sync_audio_monitors(
    _audio: &mut AudioState,
    _compositor: Option<&CompositorWindow>,
    _total: usize,
) {
}

pub(crate) fn shell_audio_state(
    _audio: &AudioState,
    _total_players: usize,
) -> (
    bool,
    Vec<peerparty_sys::audio::AudioSinkOption>,
    Vec<String>,
) {
    (false, Vec::new(), Vec::new())
}

pub(crate) fn pane_audio_output_label(
    _audio: &AudioState,
    _compositor: Option<&CompositorWindow>,
    _i: usize,
) -> Option<String> {
    None
}

// ---------------------------------------------------------------------------
// Studio, Shell, Overlay & Perf HUD platform hooks
// ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct StudioPlatformState;

impl StudioPlatformState {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn reset(&mut self) {}

    pub(crate) fn clear_other_monitor(
        &mut self,
        _compositor: Option<&CompositorWindow>,
        _active_mon: usize,
    ) {
    }

    pub(crate) fn clear_if_changed(
        &mut self,
        _compositor: Option<&CompositorWindow>,
        _active_mon: usize,
        _studio: &mut LayoutStudio,
    ) {
    }

    pub(crate) fn record_gpu_monitor(&mut self, _active_mon: usize) {}

    pub(crate) fn on_monitor_recreated(&mut self, _mon: usize, _studio: &mut LayoutStudio) {}

    pub(crate) fn remap_monitors(&mut self, _map_mon: impl Fn(usize) -> Option<usize>) {}

    pub(crate) fn present_software_studio(
        &mut self,
        _compositor: Option<&CompositorWindow>,
        _active_mon: usize,
        _monitor_count: usize,
        _studio: &mut LayoutStudio,
    ) {
    }
}

#[derive(Default)]
pub(crate) struct PerfHudPlatformState {
    pub(crate) hud_gen: Option<u64>,
    pub(crate) hud_pushed: bool,
}

impl PerfHudPlatformState {
    pub(crate) fn invalidate_hud(&mut self) {
        self.hud_gen = None;
    }
}

pub(crate) fn mark_shell_dirty_if_needed(
    _ui: &mut shell_ui::ShellUi,
    _use_gpu: bool,
    _need_snapshot: bool,
) {
}

pub(crate) fn present_shell_frame(
    c: &mut CompositorWindow,
    _ui: &mut shell_ui::ShellUi,
    shell_mon: usize,
    use_gpu: bool,
    gpu_frame: Option<(
        peerparty_gfx::gpu_egui::EguiLayer,
        eframe::egui::TexturesDelta,
    )>,
    stage_arg: Option<([u32; 2], [f32; 4])>,
) -> bool {
    c.set_stage_transform(shell_mon, stage_arg);
    if use_gpu && let Some((layer, delta)) = gpu_frame {
        c.set_overlay_ui(shell_mon, Some(layer), delta);
    }
    false
}

pub(crate) fn clear_pane_toast(compositor: Option<&mut CompositorWindow>, i: usize) {
    if let Some(c) = compositor {
        c.set_pane_toast(i, None);
    }
}

pub(crate) fn uses_compositor_overlay(
    _compositor: Option<&CompositorWindow>,
    _shell_monitor: Option<usize>,
    _i: usize,
) -> bool {
    false
}

pub(crate) fn needs_software_recomposite(_host: &SessionHost, _i: usize) -> bool {
    false
}

pub(crate) fn present_composited_panes(_host: &SessionHost, _i: usize) -> Option<usize> {
    None
}

pub(crate) fn on_pane_overlay_hidden_fallback(_host: &mut SessionHost, _i: usize) {}

pub(crate) fn frame_compositor_toasts_pre(_host: &mut SessionHost, _scale: f32, _time: f64) {}

pub(crate) fn try_compositor_pane_toast(
    host: &mut SessionHost,
    i: usize,
    scale: f32,
    time: f64,
) -> bool {
    // In composited split screen, draw toasts inside each pane in Layer 1 so they
    // scale with the pane and stay under the Shell UI / Layout Studio.
    if !host.compositor.as_ref().is_some_and(|c| c.has_gpu_toast(i)) {
        return false;
    }
    let Some(p) = host.overlay.panes.get_mut(i) else {
        return true;
    };
    p.toasts_held = None;
    let Some(r) = host.pane_rect(i) else {
        if let Some(p) = host.overlay.panes.get_mut(i) {
            p.render.hide_toast_window();
        }
        if let Some(c) = host.compositor.as_mut() {
            c.set_pane_toast(i, None);
        }
        return true;
    };
    let update = {
        let Some(p) = host.overlay.panes.get_mut(i) else {
            return true;
        };
        p.render.toasts_compositor(&mut p.overlay, r, scale, time)
    };
    if let Some(update) = update
        && let Some(c) = host.compositor.as_mut()
    {
        c.set_pane_toast(i, update);
    }
    true
}

/// Updates optional RTSS-style top-left per-pane Performance HUDs during live play
/// at 2 Hz on Windows Layer 1 GPU quads. Does zero sampling or allocation when `Off`.
pub(crate) fn frame_perf_hud(host: &mut SessionHost) {
    let mode = perf::PerfHudMode::from_pref(&host.prefs.perf_hud);
    if mode == perf::PerfHudMode::Off {
        if host.perf.platform_hud.hud_pushed {
            host.perf.platform_hud.hud_pushed = false;
            host.perf.platform_hud.hud_gen = None;
            if let Some(c) = host.compositor.as_mut() {
                for i in 0..host.instances.len() {
                    c.set_pane_hud(i, None);
                }
            }
        }
        return;
    }
    if host.compositor.as_ref().is_none_or(|c| c.hwnd() == 0) {
        return;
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
    if snap_gen == 0 || host.perf.platform_hud.hud_gen == Some(snap_gen) {
        return;
    }
    host.perf.platform_hud.hud_gen = Some(snap_gen);
    let scale = host.prefs.overlay_scale;
    let time = host.lifecycle.started.elapsed().as_secs_f64();
    let show_graph = host.prefs.ui.perf_hud_graph;
    let sync = host.studio_sync();
    let global_cap = match *host.perf.fps_cap {
        peerparty_rt::launch_types::FpsCap::Fixed(n) => n,
        _ => 0,
    };
    let Some((display_panes, upscale)) = host
        .compositor
        .as_ref()
        .map(|c| (c.display_panes(), c.upscale()))
    else {
        return;
    };
    let mut updates: Vec<(usize, Option<Arc<crate_exports::gpu::PaneToast>>)> =
        Vec::with_capacity(host.instances.len());
    for (i, inst) in host.instances.iter().enumerate() {
        if inst.is_gone() || host.overlay.panes.get(i).is_some_and(|p| p.visible) {
            updates.push((i, None));
            continue;
        }
        let Some(pr) = display_panes
            .get(i)
            .copied()
            .filter(|p| p.width >= 120 && p.height >= 60)
        else {
            updates.push((i, None));
            continue;
        };
        let Some(copy) = snap.copies.get(i) else {
            updates.push((i, None));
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
        let hud = host
            .perf
            .hud_renderer
            .render_win_hud(peerparty_perf::hud::HudRenderArgs {
                pane_w: pr.width,
                pane_h: pr.height,
                scale,
                time,
                copy,
                target_fps: tfps,
                mode,
                show_graph,
                upscale,
            });
        updates.push((i, hud));
    }
    if let Some(c) = host.compositor.as_mut() {
        for (i, hud) in updates {
            c.set_pane_hud(i, hud);
        }
    }
    host.perf.platform_hud.hud_pushed = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipe::tests::exchange;

    #[test]
    fn a_pipe_name_is_taken_once() {
        let random = peerparty_core::inet::crypto::random_array::<8>;
        let name = pipe_name(std::process::id(), &random());
        assert!(
            name.starts_with(r"\\.\pipe\peerparty-")
                && name.ends_with(|c: char| c.is_ascii_hexdigit()),
            "{name}"
        );
        assert_ne!(
            name,
            pipe_name(std::process::id(), &random()),
            "two runs, two names"
        );
        // SAFETY: Test helper closes handles returned by `make` above.
        let close = |h: usize| unsafe { windows_sys::Win32::Foundation::CloseHandle(h as _) };
        let up = format!("{name}-up");
        let a = make(&up, PIPE_ACCESS_INBOUND, true).expect("the first instance");
        // Someone else claiming to be first is refused; another instance of ours isn't.
        assert!(make(&up, PIPE_ACCESS_INBOUND, true).is_none());
        let b = make(&up, PIPE_ACCESS_INBOUND, false).expect("a second instance");
        close(a);
        close(b);
    }

    /// Messages go both ways over the named pipes, as the hook opens them (-up, then
    /// -down).
    #[test]
    fn messages_cross_the_named_pipes() {
        let pipe = Pipe::create().expect("the pipes");
        let IpcEndpoint::WinPipe { name } = &pipe.endpoint else {
            panic!("{:?}", pipe.endpoint)
        };
        assert_eq!(pipe.env_key(), "PEERPARTY_PIPE");
        assert_eq!(
            IpcEndpoint::parse(&pipe.endpoint.to_env_string()),
            Some(pipe.endpoint.clone())
        );
        let mut up = std::fs::OpenOptions::new()
            .write(true)
            .open(format!("{name}-up"))
            .unwrap();
        let down = std::fs::OpenOptions::new()
            .read(true)
            .open(format!("{name}-down"))
            .unwrap();
        exchange(&pipe, &mut up, down);
    }
}
