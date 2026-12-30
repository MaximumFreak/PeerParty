use std::path::{Path, PathBuf};

use peerparty_protocol::session::{LayoutPreset, PaneRect, PaneSlot};
use peerparty_rt::display::MonitorBounds;

use super::surface::{CachedPane, CompositorOutput, PlatformState};

/// Multi-monitor split-screen compositor owning pane layouts and OS output windows.
pub struct CompositorWindow {
    pub(super) layout: LayoutPreset,
    /// Active session monitors (`monitors[0]` is the session's anchor/primary monitor;
    /// `monitors[1..]` are any additional connected displays).
    pub(super) monitors: Vec<MonitorBounds>,
    /// Last raw display topology returned by OS monitor enumeration (XRandR / Win32),
    /// kept separate from `monitors` (which may be updated to realized `client_bounds()`)
    /// so `reconcile_monitors()` only recreates outputs on an actual topology change.
    pub(super) last_enumerated_monitors: Vec<MonitorBounds>,
    /// Stable connector/device names parallel to `last_enumerated_monitors` (e.g. `eDP-1`,
    /// `HDMI-A-1`, `DISPLAY1`), used to preserve Monitor 0's anchor identity across dock/undock
    /// origin/DPI shifts.
    pub(super) last_enumerated_names: Vec<Option<String>>,
    /// How many copies there are (one pane each).
    pub(super) count: usize,
    /// The pane with the focus: the one the overlay serves and the keyboard goes to.
    pub(super) focus: usize,
    /// The focused pane shown on the whole window.
    pub(super) zoomed: bool,
    /// Each copy's pane, in its hosting monitor's client area.
    pub(super) panes: Vec<PaneRect>,
    /// Each copy's normalized slot (fit, virtual aspect, monitor, Z-order).
    pub(super) slots: Vec<PaneSlot>,
    /// Virtual render resolution percentage (`50..=100`; `100` = native pane size).
    pub(super) render_scale: u8,
    /// Optional per-player resolution scale overrides (`None` = inherit global `render_scale`).
    pub(super) pane_render_scales: Vec<Option<u8>>,
    /// Apply CAS sharpening in the GPU compositor when scaling a pane up.
    pub(super) upscale: bool,
    /// Current VSync interval propagated to all outputs (including newly opened ones).
    pub(super) sync_interval: u8,
    /// Explicit DWM thumbnail mode (`PEERPARTY_COMPOSITOR=dwm`): skips GPU frame capture
    /// while keeping `HostWindow.gpu` available for Layer 2 `ShellUi`.
    pub(super) dwm_mode: bool,
    /// Window metadata for lazily opening secondary monitor outputs when panes move there.
    pub(super) title: String,
    pub(super) exe: PathBuf,
    pub(super) open_windows: bool,
    /// Which output monitor currently owns copy `i`'s adopted window / surface.
    pub(super) pane_owner: Vec<Option<usize>>,
    /// Which monitor currently hosts the active `ShellUi` overlay (if any); keeps that
    /// secondary monitor's output alive even while all panes are moved off it.
    pub(super) shell_host_monitor: Option<usize>,
    /// Which monitor currently hosts a mirrored `stage_monitor` preview (if any).
    pub(super) stage_host_monitor: Option<usize>,
    /// When the zoom-out shell on `stage_host_monitor` previews/edits another monitor `m`,
    /// `stage_host_monitor` temporarily composites `m`'s live panes into its stage viewport.
    pub(super) stage_monitor: Option<usize>,
    /// Monitor indices whose output window was dropped/recreated during
    /// `reconcile_monitors()` so `SessionHost` can clear stale overlay/texture ownership.
    pub(super) recreated_outputs: Vec<usize>,
    /// `old_m -> Option<new_m>` remap table from the most recent `reconcile_monitors_with_names()`
    /// call so `SessionHost` can remap `shell_monitor`, `active_monitor`, and overlay owners.
    pub(super) last_monitor_remap: Option<Vec<Option<usize>>>,
    pub(super) monitor_refresh_hz: Vec<u32>,
    pub(super) refresh_hz_changed: bool,
    /// Optional 0-based index of the virtual Companion Screen display inside `monitors`.
    /// Never opens a native OS output window; frames are tapped directly by `CompanionServer`.
    pub(super) companion_monitor: Option<usize>,
    pub(super) outputs: Vec<Option<CompositorOutput>>,
    pub(super) cached_panes: Vec<CachedPane>,
    pub(super) platform: PlatformState,
}

impl CompositorWindow {
    /// The layout alone, for `count` copies on a single monitor `bounds` (no windows:
    /// tests, and where there's none to make).
    pub fn new(layout: LayoutPreset, bounds: MonitorBounds, count: usize) -> CompositorWindow {
        Self::new_multi(layout, vec![bounds], count)
    }

    /// The layout alone across `monitors` (non-empty; `monitors[0]` is the anchor monitor).
    pub fn new_multi(
        layout: LayoutPreset,
        mut monitors: Vec<MonitorBounds>,
        count: usize,
    ) -> CompositorWindow {
        if monitors.is_empty() {
            monitors.push(MonitorBounds::primary());
        }
        let n_mon = monitors.len();
        let last_enumerated_monitors = monitors.clone();
        let mut c = CompositorWindow {
            layout,
            monitors,
            last_enumerated_monitors,
            last_enumerated_names: vec![None; n_mon],
            count,
            focus: 0,
            zoomed: false,
            panes: Vec::new(),
            slots: Vec::new(),
            render_scale: 100,
            pane_render_scales: Vec::new(),
            upscale: true,
            sync_interval: 1,
            dwm_mode: false,
            title: String::new(),
            exe: PathBuf::new(),
            open_windows: false,
            pane_owner: Vec::new(),
            shell_host_monitor: None,
            stage_host_monitor: None,
            stage_monitor: None,
            recreated_outputs: Vec::new(),
            last_monitor_remap: None,
            monitor_refresh_hz: vec![60; n_mon],
            refresh_hz_changed: false,
            companion_monitor: None,
            outputs: (0..n_mon).map(|_| None).collect(),
            cached_panes: Vec::new(),
            platform: PlatformState::new(n_mon),
        };
        c.recompute();
        c
    }

    /// Opens the compositor with an explicit ordered monitor list (`monitors[0]` is primary).
    pub fn open_multi(
        layout: LayoutPreset,
        monitors: Vec<MonitorBounds>,
        count: usize,
        title: &str,
        exe: &Path,
    ) -> CompositorWindow {
        let mut c = CompositorWindow::new_multi(layout, monitors, count);
        c.seed_monitor_names(&MonitorBounds::all_info());
        c.title = title.to_string();
        c.exe = exe.to_path_buf();
        c.open_windows = true;
        c.sync_outputs();
        c
    }
}

impl Drop for CompositorWindow {
    fn drop(&mut self) {
        // Signal all output render threads to quit in parallel before `Vec<Option<CompositorOutput>>`
        // drops and joins them sequentially, so Monitor 1 begins tearing down immediately while
        // Monitor 0 exits.
        for w in self.outputs.iter().flatten() {
            w.request_quit();
        }
    }
}
