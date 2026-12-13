//! Split screen as one window ("multi-window within a window"): a session's copies of
//! the game shown side by side, in panes of one top-level window the session host owns,
//! cut by a `LayoutPreset` and switched live (`set_layout`, `cycle_layout`, `focus_pane`,
//! `set_zoomed`).
//!
//! Each copy is told its pane (`sync_instances`: its `InstanceSpec`'s pane, and its
//! virtual screen the pane's size, so the game renders at the pane's own aspect), and is
//! shown in it:
//!
//! - On Windows, drawn by the window itself (gpu.rs) from the shared textures the copy's
//!   hook copies each frame into (`HookMsg::Surface`, `set_surface`): Direct3D 11 and 12,
//!   Vulkan and OpenGL games on the same graphics card as the window.
//! - Only when GPU frame capture fails for a pane (another adapter, handle duplication
//!   or device failure) or when the user explicitly selects `PEERPARTY_COMPOSITOR=dwm`,
//!   through a DWM thumbnail of the copy's window (`DwmRegisterThumbnail`, from dwmapi.dll
//!   in System32 only), which needs nothing from the game's graphics. Panes waiting for
//!   their first GPU frame never register a DWM thumbnail.
//! - Elsewhere, the layout alone, with the same API: under Gamescope the copies' frames
//!   come to this window through their hooks (not yet), since nothing shows over a game
//!   there.
//!
//! Panes are in physical pixels of the window's client area, which follows its monitor:
//! a 4K screen at 200% has 3840 x 2160 of them, and `MonitorBounds::scale` says how many
//! per point. Zooming shows the focused copy on the whole window and tells it so: its
//! pane (and so its resolution) is the whole window until the zoom ends, as a layout
//! change would; the others keep theirs, hidden.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use peerparty_protocol::session::{LayoutPreset, PaneFit, PaneRect, PaneSlot};

use crate::host::instance::InstanceConn;

use peerparty_launcher_gfx::geometry;
mod input_sync;
mod overlay;
#[cfg(test)]
mod tests;
#[cfg(windows)]
pub(crate) mod win;

pub use geometry::compute_fit_rotated_aspect;
#[cfg(any(windows, test))]
pub use geometry::effective_source_size;
#[cfg(any(windows, unix))]
pub use geometry::map_point_to_source_uv_rotated;
#[cfg(test)]
pub use geometry::{compute_fit, fit_aspect, map_point_to_source, map_point_to_source_uv};
pub use peerparty_launcher_rt::display::{MonitorBounds, MonitorInfo};

use geometry::{CYCLE, CYCLE_3, CYCLE_3_MULTI, CYCLE_MULTI, HIDDEN};

pub struct CompositorWindow {
    layout: LayoutPreset,
    /// Active session monitors (`monitors[0]` is the session's anchor/primary monitor;
    /// `monitors[1..]` are any additional connected displays).
    monitors: Vec<MonitorBounds>,
    /// Last raw display topology returned by OS monitor enumeration (XRandR / Win32),
    /// kept separate from `monitors` (which may be updated to realized `client_bounds()`)
    /// so `reconcile_monitors()` only recreates outputs on an actual topology change.
    last_enumerated_monitors: Vec<MonitorBounds>,
    /// Stable connector/device names parallel to `last_enumerated_monitors` (e.g. `eDP-1`,
    /// `HDMI-A-1`, `DISPLAY1`), used to preserve Monitor 0's anchor identity across dock/undock
    /// origin/DPI shifts.
    last_enumerated_names: Vec<Option<String>>,
    /// How many copies there are (one pane each).
    count: usize,
    /// The pane with the focus: the one the overlay serves and the keyboard goes to.
    focus: usize,
    /// The focused pane shown on the whole window.
    zoomed: bool,
    /// Each copy's pane, in its hosting monitor's client area.
    panes: Vec<PaneRect>,
    /// Each copy's normalized slot (fit, virtual aspect, monitor, Z-order).
    slots: Vec<PaneSlot>,
    /// Virtual render resolution percentage (`50..=100`; `100` = native pane size).
    render_scale: u8,
    /// Optional per-player resolution scale overrides (`None` = inherit global `render_scale`).
    pane_render_scales: Vec<Option<u8>>,
    /// Apply CAS sharpening in the GPU compositor when scaling a pane up.
    upscale: bool,
    /// Current VSync interval propagated to all outputs (including newly opened ones).
    sync_interval: u8,
    /// Explicit DWM thumbnail mode (`PEERPARTY_COMPOSITOR=dwm`): skips GPU frame capture
    /// while keeping `HostWindow.gpu` available for Layer 2 `ShellUi`.
    dwm_mode: bool,
    /// Window metadata for lazily opening secondary monitor outputs when panes move there.
    title: String,
    exe: PathBuf,
    open_windows: bool,
    /// Which output monitor currently owns copy `i`'s adopted window / surface.
    pane_owner: Vec<Option<usize>>,
    /// Which monitor currently hosts the active `ShellUi` overlay (if any); keeps that
    /// secondary monitor's output alive even while all panes are moved off it.
    shell_host_monitor: Option<usize>,
    /// Which monitor currently hosts a mirrored `stage_monitor` preview (if any).
    stage_host_monitor: Option<usize>,
    /// When the zoom-out shell on `stage_host_monitor` previews/edits another monitor `m`,
    /// `stage_host_monitor` temporarily composites `m`'s live panes into its stage viewport.
    stage_monitor: Option<usize>,
    /// Monitor indices whose output window was dropped/recreated during
    /// `reconcile_monitors()` so `SessionHost` can clear stale overlay/texture ownership.
    recreated_outputs: Vec<usize>,
    /// `old_m -> Option<new_m>` remap table from the most recent `reconcile_monitors_with_names()`
    /// call so `SessionHost` can remap `shell_monitor`, `active_monitor`, and overlay owners.
    last_monitor_remap: Option<Vec<Option<usize>>>,
    monitor_refresh_hz: Vec<u32>,
    refresh_hz_changed: bool,
    #[cfg(windows)]
    outputs: Vec<Option<win::HostWindow>>,
    #[cfg(windows)]
    cached_surfaces: Vec<(
        Option<Arc<crate::host::gpu::RingBlock>>,
        Option<Arc<crate::host::gpu::SharedSurface>>,
    )>,
    #[cfg(windows)]
    pane_toasts: Vec<Option<Arc<crate::host::gpu::PaneToast>>>,
    #[cfg(windows)]
    pane_huds: Vec<Option<Arc<crate::host::gpu::PaneToast>>>,
    #[cfg(unix)]
    outputs: Vec<Option<crate::host::x11::LinuxWindow>>,
    #[cfg(unix)]
    cached_pixels: Vec<(
        Option<Arc<crate::host::ring::RingBlock>>,
        Option<Arc<crate::host::ring::PixelFrames>>,
    )>,
    #[cfg(unix)]
    cached_dmabufs: Vec<Option<Arc<crate::host::dmabuf::DmabufReceiver>>>,
    #[cfg(unix)]
    unix_toast_keys: Vec<Option<u64>>,
    #[cfg(unix)]
    unix_toast_gpu_seeded: Vec<bool>,
    #[cfg(unix)]
    last_monitor_poll: std::time::Instant,
    #[cfg(unix)]
    unix_pressed_buttons: Vec<(u32, usize, i32, i32)>,
    #[cfg(unix)]
    unix_pressed_keys: Vec<(u8, usize)>,
}

impl CompositorWindow {
    /// The layout alone, for `count` copies on a single monitor `bounds` (no windows:
    /// tests, and where there's none to make).
    #[cfg_attr(not(test), allow(dead_code))]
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
            #[cfg(windows)]
            outputs: (0..n_mon).map(|_| None).collect(),
            #[cfg(windows)]
            cached_surfaces: Vec::new(),
            #[cfg(windows)]
            pane_toasts: Vec::new(),
            #[cfg(windows)]
            pane_huds: Vec::new(),
            #[cfg(unix)]
            outputs: (0..n_mon).map(|_| None).collect(),
            #[cfg(unix)]
            cached_pixels: Vec::new(),
            #[cfg(unix)]
            cached_dmabufs: Vec::new(),
            #[cfg(unix)]
            unix_toast_keys: vec![None; n_mon],
            #[cfg(unix)]
            unix_toast_gpu_seeded: vec![false; n_mon],
            #[cfg(unix)]
            last_monitor_poll: std::time::Instant::now(),
            #[cfg(unix)]
            unix_pressed_buttons: Vec::new(),
            #[cfg(unix)]
            unix_pressed_keys: Vec::new(),
        };
        c.recompute();
        c
    }

    /// Current quality & pacing getters (used by the live Performance tab).
    pub fn render_scale(&self) -> u8 {
        self.render_scale
    }

    /// Effective resolution scale (`MIN_RENDER_SCALE..=100`) for copy `i` (per-player override
    /// or global, resolving `RENDER_SCALE_AUTO` against copy `i`'s aspect-fitted virtual pane
    /// dimensions and active player count).
    pub fn pane_render_scale(&self, i: usize) -> u8 {
        let raw = self
            .pane_render_scales
            .get(i)
            .copied()
            .flatten()
            .unwrap_or(self.render_scale);
        if raw == peerparty_protocol::session::RENDER_SCALE_AUTO {
            if let Some((w, h)) = self.unscaled_virtual_size(i) {
                return peerparty_protocol::session::auto_low_power_render_scale_for(
                    w, h, self.count,
                );
            }
        }
        peerparty_protocol::session::resolve_render_scale_for(1280, 800, raw, self.count)
    }

    /// Explicit per-player resolution scale override for copy `i` (`None` = follows global).
    pub fn pane_render_scale_override(&self, i: usize) -> Option<u8> {
        self.pane_render_scales.get(i).copied().flatten()
    }

    /// Sets or clears copy `i`'s per-player resolution scale (`Some(MIN_RENDER_SCALE..=100)` or `None` = follow global).
    pub fn set_pane_render_scale(&mut self, i: usize, scale: Option<u8>) {
        if self.pane_render_scales.len() <= i {
            self.pane_render_scales.resize(i + 1, None);
        }
        self.pane_render_scales[i] = scale.map(|s| {
            if s == 0 || s >= 100 {
                100
            } else {
                s.clamp(peerparty_protocol::session::MIN_RENDER_SCALE, 100)
            }
        });
    }

    /// Clears all per-player resolution scale overrides so every player follows the global scale.
    pub fn clear_pane_render_scales(&mut self) {
        self.pane_render_scales.clear();
    }

    pub fn upscale(&self) -> bool {
        self.upscale
    }

    /// Returns whether monitor `m`'s DPI was resolved from a verified per-output source
    /// (Wayland `wp_fractional_scale_v1`/`zxdg_output_v1`, KDE `QT_SCREEN_SCALE_FACTORS`/
    /// `kwinoutputconfig.json`, or `XRRGetCrtcTransform`) rather than global `Xft.dpi`.
    #[cfg(unix)]
    pub fn monitor_has_per_output_dpi(&self, m: usize) -> bool {
        self.last_enumerated_names
            .get(m)
            .and_then(|n| n.as_deref())
            .is_some_and(crate::backend::linux::display::output_has_per_output_dpi)
    }

    /// Returns live per-surface Wayland fractional scale (`wp_fractional_scale_v1`) when
    /// monitor `m`'s output window is running natively on Wayland.
    #[cfg(unix)]
    pub fn monitor_live_scale(&self, m: usize) -> Option<f32> {
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .and_then(|w| w.live_scale())
    }

    /// True if pane `i`'s output window has an active GPU compositor capable of drawing
    /// per-pane corner toasts inside Layer 1 (under the Shell UI).
    #[cfg(windows)]
    pub fn has_gpu_toast(&self, i: usize) -> bool {
        let m = self.pane_monitor(i);
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .and_then(|w| w.gpu.as_ref())
            .is_some_and(|g| !g.device_failed())
    }

    /// Sets or clears pane `i`'s GPU corner toast (drawn inside pane `i` in Layer 1).
    #[cfg(windows)]
    pub fn set_pane_toast(&mut self, i: usize, toast: Option<Arc<crate::host::gpu::PaneToast>>) {
        if self.pane_toasts.len() <= i {
            self.pane_toasts.resize(i + 1, None);
        }
        let same = match (&self.pane_toasts[i], &toast) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.pane_toasts[i] = toast.clone();
        let m = self.pane_monitor(i);
        let hosting_other =
            self.stage_host_monitor == Some(m) && self.stage_monitor.is_some_and(|sm| sm != m);
        if !hosting_other
            && let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut)
            && w.set_pane_toast(i, toast.clone())
        {
            w.push_panes();
        }
        if let Some(hm) = self.stage_host_monitor
            && hm != m
            && self.stage_monitor == Some(m)
            && let Some(wh) = self.outputs.get_mut(hm).and_then(Option::as_mut)
            && wh.set_pane_toast(i, toast)
        {
            wh.push_panes();
        }
    }

    /// Sets or clears pane `i`'s top-left GPU performance HUD (drawn in Layer 1 during live play).
    #[cfg(windows)]
    pub fn set_pane_hud(&mut self, i: usize, hud: Option<Arc<crate::host::gpu::PaneToast>>) {
        if self.pane_huds.len() <= i {
            self.pane_huds.resize(i + 1, None);
        }
        let same = match (&self.pane_huds[i], &hud) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.pane_huds[i] = hud.clone();
        let m = self.pane_monitor(i);
        let hosting_other =
            self.stage_host_monitor == Some(m) && self.stage_monitor.is_some_and(|sm| sm != m);
        if !hosting_other
            && let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut)
            && w.set_pane_hud(i, hud.clone())
        {
            w.push_panes();
        }
        if let Some(hm) = self.stage_host_monitor
            && hm != m
            && self.stage_monitor == Some(m)
            && let Some(wh) = self.outputs.get_mut(hm).and_then(Option::as_mut)
            && wh.set_pane_hud(i, hud)
        {
            wh.push_panes();
        }
    }

    /// True if pane `i` is currently drawn directly by the GPU compositor (zero-copy
    /// shared texture on Windows or Vulkan pixel ring on Linux).
    pub fn is_gpu_live(&self, i: usize) -> bool {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            return self
                .outputs
                .get(m)
                .and_then(Option::as_ref)
                .and_then(|w| w.gpu.as_ref())
                .is_some_and(|g| g.live(i));
        }
        #[cfg(unix)]
        {
            let m = self.pane_monitor(i);
            return self
                .outputs
                .get(m)
                .and_then(Option::as_ref)
                .is_some_and(|w| w.live(i));
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = i;
            false
        }
    }

    /// True if pane `i` is actively showing through DWM thumbnail fallback (either explicit
    /// `PEERPARTY_COMPOSITOR=dwm` or after GPU capture failed for that pane).
    pub fn is_dwm_fallback(&self, i: usize) -> bool {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            return self
                .outputs
                .get(m)
                .and_then(Option::as_ref)
                .is_some_and(|w| w.is_dwm_fallback(i));
        }
        #[cfg(not(windows))]
        {
            let _ = i;
            false
        }
    }

    /// Enables or disables explicit DWM thumbnail mode (`PEERPARTY_COMPOSITOR=dwm`) across
    /// all active outputs (and any secondary outputs opened later).
    pub fn set_dwm_mode(&mut self, dwm: bool) {
        self.dwm_mode = dwm;
        #[cfg(windows)]
        for w in self.outputs.iter_mut().flatten() {
            w.set_dwm_mode(dwm);
        }
    }

    /// Sets the virtual render scale percentage (`MIN_RENDER_SCALE..=100` or `RENDER_SCALE_AUTO`)
    /// and whether CAS sharpening runs on upscaled panes.
    pub fn set_quality(&mut self, render_scale: u8, upscale: bool) {
        self.render_scale = if render_scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
            peerparty_protocol::session::RENDER_SCALE_AUTO
        } else if render_scale == 0 || render_scale >= 100 {
            100
        } else {
            render_scale.clamp(peerparty_protocol::session::MIN_RENDER_SCALE, 100)
        };
        self.upscale = upscale;
        #[cfg(windows)]
        for w in self.outputs.iter_mut().flatten() {
            w.set_upscale(upscale);
        }
        #[cfg(unix)]
        for w in self.outputs.iter().flatten() {
            w.set_upscale(upscale);
        }
    }

    /// Sets the compositor's VSync interval (`0` = unsynced / tearing when supported,
    /// `1` = full refresh, `2` = 1/2, `3` = 1/3) across all active monitor outputs.
    pub fn set_sync_interval(&mut self, interval: u8) {
        let interval = interval.min(4);
        self.sync_interval = interval;
        #[cfg(windows)]
        for w in self.outputs.iter_mut().flatten() {
            w.set_sync_interval(interval);
        }
        #[cfg(unix)]
        for w in self.outputs.iter().flatten() {
            w.set_sync_interval(interval);
        }
        #[cfg(not(any(windows, unix)))]
        let _ = interval;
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

    /// Seeds stable connector/device names and refresh rates for the currently tracked
    /// monitors from OS `MonitorInfo` so Monitor 0's anchor identity survives dock/undock
    /// origin shifts and per-display refresh rates stay accurate across in-place Hz switches.
    pub fn seed_monitor_names(&mut self, info: &[MonitorInfo]) {
        self.last_enumerated_names = self
            .last_enumerated_monitors
            .iter()
            .map(|b| {
                info.iter()
                    .find(|m| m.bounds == *b)
                    .or_else(|| info.iter().find(|m| m.bounds.x == b.x && m.bounds.y == b.y))
                    .filter(|m| !m.name.is_empty())
                    .map(|m| m.name.clone())
            })
            .collect();
        self.monitor_refresh_hz = self
            .last_enumerated_monitors
            .iter()
            .map(|b| {
                info.iter()
                    .find(|m| m.bounds == *b)
                    .or_else(|| info.iter().find(|m| m.bounds.x == b.x && m.bounds.y == b.y))
                    .map_or(60, |m| m.refresh_hz.max(30))
            })
            .collect();
    }

    /// Opens an output window for monitor `0` and any secondary monitor currently hosting
    /// ≥1 pane; closes secondary outputs (`m > 0`) that no longer host any pane.
    fn sync_outputs(&mut self) {
        if !self.open_windows {
            return;
        }
        let n_mon = self.monitors.len();
        if self.outputs.len() < n_mon {
            self.outputs.resize_with(n_mon, || None);
        }
        #[cfg(unix)]
        {
            if self.unix_toast_keys.len() < n_mon {
                self.unix_toast_keys.resize(n_mon, None);
            }
            if self.unix_toast_gpu_seeded.len() < n_mon {
                self.unix_toast_gpu_seeded.resize(n_mon, false);
            }
        }
        let mut needed = vec![false; n_mon];
        if n_mon > 0 {
            needed[0] = true;
        }
        for s in &self.slots {
            let m = usize::from(s.monitor);
            if m < n_mon {
                needed[m] = true;
            }
        }
        if let Some(m) = self.shell_host_monitor
            && m < n_mon
        {
            needed[m] = true;
        }
        if let Some(m) = self.stage_host_monitor
            && m < n_mon
        {
            needed[m] = true;
        }
        let mut bounds_changed = false;
        for m in 0..n_mon {
            if needed[m] && self.outputs[m].is_none() {
                #[cfg(windows)]
                {
                    let mut w = if m == 0 {
                        let persistent = crate::host::persistent_shell_hwnd();
                        if persistent != 0 {
                            win::HostWindow::attach_persistent(
                                m,
                                persistent as windows_sys::Win32::Foundation::HWND,
                                self.monitors[m],
                                &self.title,
                                &self.exe,
                            )
                            .or_else(|| {
                                win::HostWindow::create_for_monitor(
                                    m,
                                    self.monitors[m],
                                    &self.title,
                                    &self.exe,
                                    false,
                                )
                            })
                        } else {
                            win::HostWindow::create_for_monitor(
                                m,
                                self.monitors[m],
                                &self.title,
                                &self.exe,
                                false,
                            )
                        }
                    } else {
                        win::HostWindow::create_for_monitor(
                            m,
                            self.monitors[m],
                            &self.title,
                            &self.exe,
                            true,
                        )
                    };
                    if let Some(win) = w.as_mut() {
                        win.set_upscale(self.upscale);
                        win.set_sync_interval(self.sync_interval);
                        win.set_dwm_mode(self.dwm_mode);
                        if let Some(b) = win.client_bounds()
                            && b != self.monitors[m]
                        {
                            self.monitors[m] = b;
                            bounds_changed = true;
                        }
                    }
                    self.outputs[m] = w;
                }
                #[cfg(unix)]
                {
                    let out_name = self.last_enumerated_names.get(m).and_then(|n| n.as_deref());
                    let w = crate::host::x11::LinuxWindow::open_named(
                        m,
                        self.monitors[m],
                        out_name,
                        &self.title,
                    );
                    if let Some(win) = &w {
                        win.set_upscale(self.upscale);
                        win.set_sync_interval(self.sync_interval);
                        win.set_refresh_hz(self.monitor_refresh_hz.get(m).copied().unwrap_or(60));
                        let b = win.client_bounds();
                        if b != self.monitors[m] {
                            self.monitors[m] = b;
                            bounds_changed = true;
                        }
                    }
                    self.outputs[m] = w;
                    self.unix_toast_keys[m] = None;
                    self.unix_toast_gpu_seeded[m] = false;
                }
            } else if !needed[m] && m > 0 && self.outputs[m].is_some() {
                self.outputs[m] = None;
                #[cfg(unix)]
                {
                    if let Some(k) = self.unix_toast_keys.get_mut(m) {
                        *k = None;
                    }
                    if let Some(s) = self.unix_toast_gpu_seeded.get_mut(m) {
                        *s = false;
                    }
                }
                for owner in &mut self.pane_owner {
                    if *owner == Some(m) {
                        *owner = None;
                    }
                }
            }
        }
        if bounds_changed {
            self.recompute();
        }
    }

    /// Reconciles the session's monitor list against a freshly enumerated display topology
    /// (hotplug, Steam Deck dock/undock, or resolution change). Preserves Monitor 0's anchor
    /// identity when still connected, rescues and re-tiles panes stranded on disconnected
    /// monitors onto Monitor 0, and closes vanished secondary outputs cleanly.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn reconcile_monitors(&mut self, fresh: Vec<MonitorBounds>) -> bool {
        self.reconcile_monitors_with_names(fresh.into_iter().map(|b| (b, None, None)).collect())
    }

    /// Like `reconcile_monitors`, but preserves Monitor 0's anchor identity and remaps
    /// secondary monitor slots by stable connector/device name (`MonitorInfo::name`, e.g.
    /// `eDP-1` / `HDMI-A-1` / `DISPLAY1`) before falling back to bounds or `(x, y)`.
    pub fn reconcile_monitors_info(&mut self, fresh: Vec<MonitorInfo>) -> bool {
        self.reconcile_monitors_with_names(
            fresh
                .into_iter()
                .map(|m| {
                    (
                        m.bounds,
                        (!m.name.is_empty()).then_some(m.name),
                        Some(m.refresh_hz.max(30)),
                    )
                })
                .collect(),
        )
    }

    fn match_monitor_index(
        target_bounds: MonitorBounds,
        target_name: Option<&str>,
        fresh: &[(MonitorBounds, Option<String>, Option<u32>)],
        used: &[bool],
    ) -> Option<usize> {
        let name_ok = |n: &Option<String>| {
            target_name.is_none() || n.is_none() || target_name == n.as_deref()
        };
        target_name
            .and_then(|name| {
                let mut matches = fresh
                    .iter()
                    .enumerate()
                    .filter(|(i, (_, n, _))| !used[*i] && n.as_deref() == Some(name));
                let first = matches.next()?;
                if matches.next().is_none() {
                    Some(first.0)
                } else {
                    fresh
                        .iter()
                        .enumerate()
                        .find(|(i, (b, n, _))| {
                            !used[*i] && n.as_deref() == Some(name) && *b == target_bounds
                        })
                        .or_else(|| {
                            fresh.iter().enumerate().find(|(i, (b, n, _))| {
                                !used[*i]
                                    && n.as_deref() == Some(name)
                                    && b.x == target_bounds.x
                                    && b.y == target_bounds.y
                            })
                        })
                        .map(|(i, _)| i)
                        .or(Some(first.0))
                }
            })
            .or_else(|| {
                fresh
                    .iter()
                    .enumerate()
                    .find(|(i, (b, n, _))| !used[*i] && name_ok(n) && *b == target_bounds)
                    .map(|(i, _)| i)
            })
            .or_else(|| {
                fresh
                    .iter()
                    .enumerate()
                    .find(|(i, (b, n, _))| {
                        !used[*i] && name_ok(n) && b.x == target_bounds.x && b.y == target_bounds.y
                    })
                    .map(|(i, _)| i)
            })
    }

    fn reconcile_monitors_with_names(
        &mut self,
        mut fresh: Vec<(MonitorBounds, Option<String>, Option<u32>)>,
    ) -> bool {
        if fresh.is_empty() {
            return false;
        }
        // Keep the session's anchor monitor at index 0 if it is still connected: match by
        // stable connector/device name first (disambiguating duplicate model names), then
        // exact bounds, then (x, y) origin.
        if let Some(anchor) = self
            .last_enumerated_monitors
            .first()
            .copied()
            .or_else(|| self.monitors.first().copied())
        {
            let anchor_name = self
                .last_enumerated_names
                .first()
                .and_then(|n| n.as_deref());
            let none_used = vec![false; fresh.len()];
            if let Some(idx) = Self::match_monitor_index(anchor, anchor_name, &fresh, &none_used)
                && idx > 0
            {
                let m = fresh.remove(idx);
                fresh.insert(0, m);
            }
        }
        let fresh_bounds: Vec<MonitorBounds> = fresh.iter().map(|(b, _, _)| *b).collect();
        let fresh_names: Vec<Option<String>> = fresh.iter().map(|(_, n, _)| n.clone()).collect();
        let fresh_hz: Vec<Option<u32>> = fresh.iter().map(|(_, _, hz)| *hz).collect();
        if fresh_bounds == self.last_enumerated_monitors {
            if fresh_names.iter().any(Option::is_some) {
                self.last_enumerated_names = fresh_names;
            }
            if fresh_hz.iter().any(Option::is_some) {
                let next_hz: Vec<u32> = fresh_hz
                    .iter()
                    .enumerate()
                    .map(|(i, hz)| {
                        hz.unwrap_or_else(|| self.monitor_refresh_hz.get(i).copied().unwrap_or(60))
                    })
                    .collect();
                if next_hz != self.monitor_refresh_hz {
                    self.monitor_refresh_hz = next_hz;
                    self.refresh_hz_changed = true;
                    #[cfg(unix)]
                    for (m, win) in self.outputs.iter().enumerate() {
                        if let Some(w) = win {
                            w.set_refresh_hz(self.monitor_refresh_hz.get(m).copied().unwrap_or(60));
                        }
                    }
                }
            }
            return false;
        }
        // Map every previous monitor index to its new index by connector name (then bounds /
        // origin) so disconnecting a middle monitor in a 3+ monitor setup keeps surviving
        // secondary monitors' panes pinned to their physical display instead of shifting.
        let mut used = vec![false; fresh.len()];
        let mut remap: Vec<Option<usize>> = vec![None; self.last_enumerated_monitors.len()];
        for (old_m, old_b) in self.last_enumerated_monitors.iter().copied().enumerate() {
            let old_name = self
                .last_enumerated_names
                .get(old_m)
                .and_then(|n| n.as_deref());
            if let Some(new_m) = Self::match_monitor_index(old_b, old_name, &fresh, &used) {
                used[new_m] = true;
                remap[old_m] = Some(new_m);
            }
        }
        // Second pass: if a monitor wasn't matched by name/bounds/origin (e.g. unnamed
        // secondary monitor whose origin shifted when Monitor 0 changed resolution), keep
        // its same index when that slot is still unclaimed and connector names don't conflict.
        for (old_m, slot) in remap.iter_mut().enumerate() {
            if slot.is_none() && old_m < fresh.len() && !used[old_m] {
                let old_name = self
                    .last_enumerated_names
                    .get(old_m)
                    .and_then(|n| n.as_deref());
                let new_name = fresh[old_m].1.as_deref();
                if old_name.is_none() || new_name.is_none() || old_name == new_name {
                    used[old_m] = true;
                    *slot = Some(old_m);
                }
            }
        }
        self.last_enumerated_monitors = fresh_bounds.clone();
        self.last_enumerated_names = fresh_names;
        self.monitor_refresh_hz = fresh_hz
            .iter()
            .enumerate()
            .map(|(i, hz)| {
                hz.unwrap_or_else(|| self.monitor_refresh_hz.get(i).copied().unwrap_or(60))
            })
            .collect();
        let old_monitors = std::mem::replace(&mut self.monitors, fresh_bounds);
        let new_len = self.monitors.len();
        // Remap custom slots onto their surviving physical monitor; rescue only slots whose
        // monitor genuinely vanished onto Monitor 0 and re-tile Monitor 0 when panes from
        // multiple previous monitors collide there so rescued panes never stack invisibly.
        if let LayoutPreset::Slots(ref mut slots) = self.layout {
            let mut rescued = false;
            let mut zero_sources: Vec<usize> = Vec::new();
            for s in slots.iter_mut() {
                let old_m = usize::from(s.monitor);
                match remap.get(old_m).copied().flatten() {
                    Some(new_m) if new_m < new_len => s.monitor = new_m as u8,
                    _ => {
                        s.monitor = 0;
                        rescued = true;
                    }
                }
                if s.monitor == 0 && !zero_sources.contains(&old_m) {
                    zero_sources.push(old_m);
                }
            }
            if rescued && zero_sources.len() > 1 {
                let on_zero: Vec<usize> = slots
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| (s.monitor == 0).then_some(i))
                    .collect();
                let preset = match on_zero.len() {
                    0 | 1 => LayoutPreset::Single,
                    2 => LayoutPreset::Horizontal,
                    _ => LayoutPreset::Grid2x2,
                };
                let tiled = preset.to_slots_for(on_zero.len(), 1);
                for (idx, tile) in on_zero.into_iter().zip(tiled) {
                    slots[idx].rect = tile.rect;
                }
            }
        }
        let remap_mon = |m: usize| remap.get(m).copied().flatten().filter(|&nm| nm < new_len);
        self.shell_host_monitor = self.shell_host_monitor.and_then(remap_mon);
        let prev_stage_host = self.stage_host_monitor;
        let prev_stage_mon = self.stage_monitor;
        let next_stage_host = prev_stage_host.and_then(remap_mon);
        let next_stage_mon = prev_stage_mon.and_then(remap_mon);
        if next_stage_host.is_some()
            && next_stage_mon.is_some()
            && next_stage_host != next_stage_mon
        {
            self.stage_host_monitor = next_stage_host;
            self.stage_monitor = next_stage_mon;
        } else if prev_stage_host.is_some() || prev_stage_mon.is_some() {
            self.stage_host_monitor = None;
            self.stage_monitor = None;
            if let Some(prev_hm) = prev_stage_host {
                #[cfg(windows)]
                if let Some(w) = self.outputs.get_mut(prev_hm).and_then(Option::as_mut) {
                    for i in 0..self.cached_surfaces.len().max(self.count) {
                        w.set_surface(i, None, None);
                    }
                }
                for owner in &mut self.pane_owner {
                    if *owner == Some(prev_hm) {
                        *owner = None;
                    }
                }
            }
        }
        // Reposition Monitor 0 if its bounds changed (clearing stale overlay/stage/cursor
        // state and marking index 0 recreated if a different physical display took slot 0),
        // and close/reopen any secondary output that vanished, changed geometry, or changed
        // physical monitor identity so no window is stranded or carries stale overlays while
        // DPI-only updates keep same-identity secondary outputs alive.
        for m in 0..self.outputs.len() {
            let same_identity = remap.get(m).copied().flatten() == Some(m);
            #[cfg(unix)]
            let bounds_shifted = old_monitors.get(m) != self.monitors.get(m);
            let geom_shifted = match (old_monitors.get(m), self.monitors.get(m)) {
                (Some(a), Some(b)) => {
                    (a.x, a.y, a.width, a.height) != (b.x, b.y, b.width, b.height)
                }
                (None, None) => false,
                _ => true,
            };
            if m == 0 {
                if let Some(w) = self.outputs[0].as_mut() {
                    #[cfg(windows)]
                    if geom_shifted {
                        w.move_to_bounds(self.monitors[0]);
                    }
                    #[cfg(unix)]
                    if bounds_shifted {
                        w.move_to_bounds(self.monitors[0]);
                    }
                    #[cfg(unix)]
                    w.set_refresh_hz(self.monitor_refresh_hz.first().copied().unwrap_or(60));
                }
                if !same_identity {
                    self.clear_overlay_ui(0);
                    self.set_stage_transform(0, None);
                    self.set_shell_cursor_on(0, None);
                    #[cfg(unix)]
                    {
                        self.set_toast_pixels(0, None);
                        if let Some(k) = self.unix_toast_keys.get_mut(0) {
                            *k = None;
                        }
                        if let Some(s) = self.unix_toast_gpu_seeded.get_mut(0) {
                            *s = false;
                        }
                    }
                    if !self.recreated_outputs.contains(&0) {
                        self.recreated_outputs.push(0);
                    }
                }
                continue;
            }
            if m >= new_len || geom_shifted || !same_identity {
                #[cfg(windows)]
                if let Some(old_w) = self.outputs[m].as_mut() {
                    for (i, owner) in self.pane_owner.iter_mut().enumerate() {
                        if *owner == Some(m) {
                            old_w.release_pane(i);
                            *owner = None;
                        }
                    }
                }
                #[cfg(not(windows))]
                for owner in &mut self.pane_owner {
                    if *owner == Some(m) {
                        *owner = None;
                    }
                }
                self.outputs[m] = None;
                #[cfg(unix)]
                {
                    if let Some(k) = self.unix_toast_keys.get_mut(m) {
                        *k = None;
                    }
                    if let Some(s) = self.unix_toast_gpu_seeded.get_mut(m) {
                        *s = false;
                    }
                }
                if !self.recreated_outputs.contains(&m) {
                    self.recreated_outputs.push(m);
                }
            } else {
                #[cfg(unix)]
                if let Some(w) = self.outputs[m].as_ref() {
                    if bounds_shifted {
                        w.move_to_bounds(self.monitors[m]);
                    }
                    w.set_refresh_hz(self.monitor_refresh_hz.get(m).copied().unwrap_or(60));
                }
            }
        }
        if self.outputs.len() > new_len {
            self.outputs.truncate(new_len);
        }
        #[cfg(unix)]
        {
            if self.unix_toast_keys.len() > new_len {
                self.unix_toast_keys.truncate(new_len);
            }
            if self.unix_toast_gpu_seeded.len() > new_len {
                self.unix_toast_gpu_seeded.truncate(new_len);
            }
        }
        self.last_monitor_remap = Some(match self.last_monitor_remap.take() {
            Some(prev) => prev.into_iter().map(|m| m.and_then(remap_mon)).collect(),
            None => remap,
        });
        self.recompute();
        self.sync_outputs();
        true
    }

    /// Drains monitor indices whose output window was dropped/recreated during monitor
    /// reconciliation so `SessionHost` can reset per-monitor overlay ownership and force
    /// a fresh font-atlas / texture snapshot on the new `Gpu` or `LinuxWindow`.
    pub fn take_recreated_outputs(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.recreated_outputs)
    }

    /// Drains the `old_m -> Option<new_m>` remap table from the most recent monitor
    /// reconciliation so `SessionHost` can remap `shell_monitor`, `active_monitor`, and
    /// per-monitor overlay ownership across 3+ monitor hotplug events.
    pub fn take_monitor_remap(&mut self) -> Option<Vec<Option<usize>>> {
        self.last_monitor_remap.take()
    }

    /// Drains whether any monitor's refresh rate changed in place (without a bounds or
    /// topology change) during the most recent monitor reconciliation (e.g. Steam Deck
    /// Quick Access Menu 90 Hz -> 40 Hz or Windows Display Settings refresh rate switch).
    pub fn take_refresh_hz_changed(&mut self) -> bool {
        std::mem::take(&mut self.refresh_hz_changed)
    }

    #[cfg(test)]
    pub fn stage_monitor(&self) -> Option<usize> {
        self.stage_monitor
    }

    /// Pins (or unpins) the monitor currently hosting `ShellUi` so moving its last pane
    /// away in Layout Studio never closes the active Shell window and traps input.
    pub fn set_shell_host_monitor(&mut self, monitor: Option<usize>) {
        let next = monitor.filter(|&m| m < self.monitors.len());
        if self.shell_host_monitor != next {
            self.shell_host_monitor = next;
            self.sync_outputs();
        }
    }

    pub fn layout(&self) -> &LayoutPreset {
        &self.layout
    }

    /// Anchor (primary) monitor bounds.
    pub fn bounds(&self) -> MonitorBounds {
        self.monitors[0]
    }

    /// All monitors known to this session (`monitors[0]` is the anchor monitor).
    pub fn monitors(&self) -> &[MonitorBounds] {
        &self.monitors
    }

    /// Bounds of monitor `m` (clamped to `monitors[0]` if out of range).
    pub fn monitor_bounds(&self, m: usize) -> MonitorBounds {
        self.monitors.get(m).copied().unwrap_or(self.monitors[0])
    }

    /// 0-based monitor index hosting copy `i`.
    pub fn pane_monitor(&self, i: usize) -> usize {
        self.slots.get(i).map_or(0, |s| {
            usize::from(s.monitor).min(self.monitors.len().saturating_sub(1))
        })
    }

    /// Stable OS connector/device name for monitor `m` (e.g. `eDP-1`, `HDMI-A-1`).
    #[cfg(unix)]
    pub fn monitor_name(&self, m: usize) -> Option<&str> {
        self.last_enumerated_names.get(m).and_then(|n| n.as_deref())
    }

    /// Stable OS connector/device name for the monitor hosting copy `i`.
    #[cfg(unix)]
    pub fn pane_monitor_name(&self, i: usize) -> Option<&str> {
        self.monitor_name(self.pane_monitor(i))
    }

    /// Bounds of the monitor hosting copy `i`.
    pub fn pane_bounds(&self, i: usize) -> MonitorBounds {
        self.monitor_bounds(self.pane_monitor(i))
    }

    /// Refresh rate (Hz) of monitor `mon` (clamped to `30..=360`).
    pub fn monitor_refresh_hz(&self, mon: usize) -> u32 {
        self.monitor_refresh_hz
            .get(mon)
            .copied()
            .or_else(|| self.monitor_refresh_hz.first().copied())
            .unwrap_or(60)
            .clamp(30, 360)
    }

    /// Refresh rate (Hz) of the monitor hosting copy `i`.
    pub fn pane_refresh_hz(&self, i: usize) -> u32 {
        self.monitor_refresh_hz(self.pane_monitor(i))
    }

    /// Each copy's pane in its hosting monitor's client area (what the games are told the size of).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn panes(&self) -> &[PaneRect] {
        &self.panes
    }

    /// Each copy's normalized slot (fit, virtual aspect, monitor, Z-order).
    pub fn slots(&self) -> &[PaneSlot] {
        &self.slots
    }

    /// Unscaled aspect-fitted virtual size `(width, height)` for copy `i` before applying
    /// `render_scale`.
    fn unscaled_virtual_size(&self, i: usize) -> Option<(u32, u32)> {
        let pane = self.told_panes().get(i).copied()?;
        let mb = self.pane_bounds(i);
        let slot = self
            .slots
            .get(i)
            .copied()
            .unwrap_or_else(|| PaneSlot::new(peerparty_protocol::session::NormRect::FULL));
        Some(if self.zoomed && i == self.focus {
            if slot.is_quarter_turn() {
                (pane.height, pane.width)
            } else {
                (pane.width, pane.height)
            }
        } else if slot.is_quarter_turn() {
            slot.virtual_size_for(pane.width, pane.height, mb.width, mb.height)
        } else {
            slot.aspect.size_for(pane, slot.fit, mb.width, mb.height)
        })
    }

    /// The virtual render size `(width, height)` copy `i` is told for its pane (swapping
    /// dimensions when rotated 90°/270°, and applying `render_scale` when below 100%).
    pub fn virtual_size(&self, i: usize) -> Option<(u32, u32)> {
        let (w, h) = self.unscaled_virtual_size(i)?;
        let raw = self
            .pane_render_scale_override(i)
            .unwrap_or(self.render_scale);
        Some(peerparty_protocol::session::scale_dimensions_for(
            w, h, raw, self.count,
        ))
    }

    /// Pane `i` on the virtual desktop, as its copy is told it (`told_panes`).
    pub fn screen_pane(&self, i: usize) -> Option<PaneRect> {
        let mb = self.pane_bounds(i);
        self.told_panes().get(i).map(|p| PaneRect {
            x: p.x.saturating_add(mb.x),
            y: p.y.saturating_add(mb.y),
            ..*p
        })
    }

    /// The pane each copy is told (its window and resolution follow it): its layout pane
    /// in its hosting monitor's coordinates, or zoomed, the whole hosting monitor for the
    /// focused one.
    pub fn told_panes(&self) -> Vec<PaneRect> {
        let mut panes = self.panes.clone();
        if self.zoomed
            && let Some(p) = panes.get_mut(self.focus)
        {
            let mb = self.pane_bounds(self.focus);
            *p = PaneRect {
                x: 0,
                y: 0,
                width: mb.width,
                height: mb.height,
            };
        }
        panes
    }

    /// Where each copy is shown in its hosting monitor's client area: its pane, or zoomed,
    /// the focused one on its whole monitor and every other copy hidden.
    pub fn display_panes(&self) -> Vec<PaneRect> {
        if !self.zoomed {
            return self.panes.clone();
        }
        let mb = self.pane_bounds(self.focus);
        let whole = PaneRect {
            x: 0,
            y: 0,
            width: mb.width,
            height: mb.height,
        };
        (0..self.panes.len())
            .map(|i| if i == self.focus { whole } else { HIDDEN })
            .collect()
    }

    pub fn focused(&self) -> usize {
        self.focus
    }

    pub fn zoomed(&self) -> bool {
        self.zoomed
    }

    /// The pane under client point `(x, y)` on `monitor` (highest Z-order wins for
    /// overlapping Picture-in-Picture panes).
    pub fn pane_at_on(&self, monitor: usize, x: i32, y: i32) -> Option<usize> {
        let inside = |p: &PaneRect| {
            x >= p.x
                && y >= p.y
                && i64::from(x) < i64::from(p.x) + i64::from(p.width)
                && i64::from(y) < i64::from(p.y) + i64::from(p.height)
        };
        let panes = self.display_panes();
        let mut order: Vec<usize> = (0..panes.len())
            .filter(|&i| self.pane_monitor(i) == monitor)
            .collect();
        order.sort_by_key(|&i| (self.slots.get(i).map_or(0, |s| s.z), i));
        order.into_iter().rev().find(|&i| inside(&panes[i]))
    }

    /// The pane under a point of monitor 0's client area.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn pane_at(&self, x: i32, y: i32) -> Option<usize> {
        self.pane_at_on(0, x, y)
    }

    fn recompute(&mut self) {
        self.slots = self.layout.to_slots_for(self.count, self.monitors.len());
        self.panes = match &self.layout {
            LayoutPreset::Custom(_) => self.layout.compute_panes(
                self.monitors[0].width,
                self.monitors[0].height,
                self.count,
            ),
            _ => self
                .slots
                .iter()
                .map(|s| {
                    let mb = self.monitor_bounds(usize::from(s.monitor));
                    s.rect.to_pane_rect(mb.width, mb.height)
                })
                .collect(),
        };
        self.focus = self.focus.min(self.panes.len().saturating_sub(1));
    }

    /// Live preview during interactive drag in Layout Studio: updates every GPU
    /// compositor output's displayed rectangles, crop UVs, and Z-order immediately at
    /// 60+ fps without telling the game processes to rebuild swap chains mid-drag.
    pub fn preview_slots(&mut self, slots: Vec<PaneSlot>, instances: &[InstanceConn]) {
        self.zoomed = false;
        self.layout = LayoutPreset::Slots(slots);
        self.recompute();
        self.sync_outputs();
        #[cfg(windows)]
        {
            let shown = self.display_panes();
            let slot_meta: Vec<(
                PaneFit,
                u8,
                u8,
                peerparty_protocol::session::VirtualAspect,
                usize,
            )> = self
                .slots
                .iter()
                .map(|s| {
                    (
                        s.fit,
                        s.z,
                        s.rotation,
                        s.aspect,
                        usize::from(s.monitor).min(self.monitors.len().saturating_sub(1)),
                    )
                })
                .collect();
            for m in 0..self.outputs.len() {
                let Some(w) = self.outputs[m].as_mut() else {
                    continue;
                };
                let target_m = if self.stage_host_monitor == Some(m) {
                    self.stage_monitor.unwrap_or(m)
                } else {
                    m
                };
                for (i, inst) in instances.iter().enumerate() {
                    let (fit, z, rot, aspect, mon) = slot_meta.get(i).copied().unwrap_or((
                        PaneFit::Fit,
                        0,
                        0,
                        peerparty_protocol::session::VirtualAspect::MatchPane,
                        0,
                    ));
                    let on_target = mon == target_m;
                    let owned_here = self.pane_owner.get(i).copied().flatten() == Some(m);
                    if !owned_here || target_m != m {
                        if on_target && !inst.gone {
                            let (ring, surf) =
                                self.cached_surfaces.get(i).cloned().unwrap_or((None, None));
                            w.set_preview_surface(i, surf, ring);
                        } else {
                            w.set_preview_surface(i, None, None);
                        }
                    }
                    let display_pane = if on_target {
                        shown.get(i).copied().unwrap_or(HIDDEN)
                    } else {
                        HIDDEN
                    };
                    let vp = inst.viewport.as_ref().map(|v| (v.width, v.height));
                    w.preview_pane(i, display_pane, fit, z, rot, aspect, vp);
                }
                w.push_panes();
            }
        }
        #[cfg(unix)]
        {
            let shown = self.display_panes();
            let slot_meta: Vec<(
                PaneFit,
                u8,
                u8,
                peerparty_protocol::session::VirtualAspect,
                usize,
            )> = self
                .slots
                .iter()
                .map(|s| {
                    (
                        s.fit,
                        s.z,
                        s.rotation,
                        s.aspect,
                        usize::from(s.monitor).min(self.monitors.len().saturating_sub(1)),
                    )
                })
                .collect();
            for m in 0..self.outputs.len() {
                let Some(w) = self.outputs[m].as_mut() else {
                    continue;
                };
                let target_m = if self.stage_host_monitor == Some(m) {
                    self.stage_monitor.unwrap_or(m)
                } else {
                    m
                };
                for (i, inst) in instances.iter().enumerate() {
                    let mon = slot_meta.get(i).map_or(0, |s| s.4);
                    let on_target = mon == target_m;
                    let owned_here = self.pane_owner.get(i).copied().flatten() == Some(m);
                    if !owned_here || target_m != m {
                        if on_target && !inst.gone {
                            let (ring, frames) =
                                self.cached_pixels.get(i).cloned().unwrap_or((None, None));
                            w.set_preview_pixels(i, frames, ring);
                        } else {
                            w.set_preview_pixels(i, None, None);
                        }
                    }
                }
                let mon_panes: Vec<(PaneRect, [f32; 4], u8, u8)> = (0..shown.len())
                    .map(|i| {
                        let (fit, z, rot, aspect, mon) = slot_meta.get(i).copied().unwrap_or((
                            PaneFit::Fit,
                            0,
                            0,
                            peerparty_protocol::session::VirtualAspect::MatchPane,
                            0,
                        ));
                        if mon != target_m {
                            return (HIDDEN, [0.0, 0.0, 1.0, 1.0], z, rot);
                        }
                        let p = shown[i];
                        let (sw, sh) = self
                            .cached_dmabufs
                            .get(i)
                            .and_then(Option::as_ref)
                            .and_then(|d| d.surface())
                            .map(|s| (s.surface.width, s.surface.height))
                            .or_else(|| {
                                self.cached_pixels
                                    .get(i)
                                    .and_then(|(_, f)| f.as_ref())
                                    .map(|f| (f.width, f.height))
                            })
                            .or_else(|| {
                                instances
                                    .get(i)
                                    .and_then(|inst| inst.viewport.as_ref())
                                    .map(|v| (v.width, v.height))
                            })
                            .unwrap_or((0, 0));
                        let (dest, uv) = compute_fit_rotated_aspect(p, sw, sh, fit, rot, aspect);
                        (dest, uv, z, rot)
                    })
                    .collect();
                w.show_panes(mon_panes);
            }
        }
        #[cfg(not(any(windows, unix)))]
        let _ = instances;
    }

    /// Another layout, now.
    pub fn set_layout(&mut self, layout: LayoutPreset) {
        self.layout = layout;
        self.recompute();
        self.sync_outputs();
    }

    /// The next preset: side by side, one above the other, quarters, and when 2+ monitors
    /// are connected, across monitors too.
    pub fn cycle_layout(&mut self) -> &LayoutPreset {
        let multi = self.monitors.len() >= 2;
        let list: &[LayoutPreset] = match (self.count == 3, multi) {
            (true, true) => &CYCLE_3_MULTI,
            (true, false) => &CYCLE_3,
            (false, true) => &CYCLE_MULTI,
            (false, false) => &CYCLE,
        };
        let next = list
            .iter()
            .position(|l| *l == self.layout)
            .map_or(0, |i| (i + 1) % list.len());
        self.set_layout(list[next].clone());
        &self.layout
    }

    /// The focus goes to pane `i`; false for a pane there isn't.
    pub fn focus_pane(&mut self, i: usize) -> bool {
        if i >= self.panes.len() {
            return false;
        }
        self.focus = i;
        true
    }

    /// The focused copy on the whole window, or back to the layout.
    pub fn set_zoomed(&mut self, on: bool) {
        self.zoomed = on;
    }

    /// The anchor window moved, was resized or went to another monitor.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_bounds(&mut self, bounds: MonitorBounds) {
        if bounds != self.monitors[0] {
            self.monitors[0] = bounds;
            self.recompute();
        }
    }

    /// A copy more or fewer.
    pub fn set_count(&mut self, count: usize) {
        self.count = count;
        self.recompute();
        self.sync_outputs();
    }

    /// Primary output window handle (0: none).
    pub fn hwnd(&self) -> u64 {
        #[cfg(windows)]
        if let Some(w) = self.outputs.first().and_then(Option::as_ref) {
            return w.hwnd as u64;
        }
        #[cfg(unix)]
        if let Some(w) = self.outputs.first().and_then(Option::as_ref) {
            return w.xid();
        }
        0
    }

    /// Output window handle for monitor `m` (falling back to primary output).
    pub fn hwnd_for_monitor(&self, m: usize) -> u64 {
        #[cfg(windows)]
        {
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                return w.hwnd as u64;
            }
            return self.hwnd();
        }
        #[cfg(unix)]
        {
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                return w.xid();
            }
            return self.hwnd();
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = m;
            0
        }
    }

    /// Output window handle hosting copy `i` (falling back to primary output).
    pub fn hwnd_for_pane(&self, i: usize) -> u64 {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                return w.hwnd as u64;
            }
            return self.hwnd();
        }
        #[cfg(unix)]
        {
            let m = self.pane_monitor(i);
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                return w.xid();
            }
            return self.hwnd();
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = i;
            0
        }
    }

    /// Game window HWND currently adopted into pane `i` (if any).
    pub fn source_hwnd(&self, i: usize) -> Option<isize> {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            if let Some(h) = self
                .outputs
                .get(m)
                .and_then(Option::as_ref)
                .and_then(|w| w.source_hwnd(i))
            {
                return Some(h);
            }
            return self.outputs.iter().flatten().find_map(|w| w.source_hwnd(i));
        }
        #[cfg(not(windows))]
        {
            let _ = i;
            None
        }
    }

    /// Ref-counted Win32 event handle waking the GPU compositor thread hosting pane `i`.
    #[cfg(windows)]
    pub fn gpu_wake_handle_for(&self, i: usize) -> Option<Arc<crate::host::gpu::WakeHandle>> {
        let m = self.pane_monitor(i);
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .or_else(|| self.outputs.first().and_then(Option::as_ref))
            .and_then(|w| w.gpu.as_ref())
            .map(crate::host::gpu::Gpu::wake_handle)
    }
}

#[cfg(unix)]
impl Drop for CompositorWindow {
    fn drop(&mut self) {
        // Signal all output render threads to quit in parallel before `Vec<Option<LinuxWindow>>`
        // drops and joins them sequentially, so Monitor 1 begins tearing down immediately while
        // Monitor 0 exits.
        for w in self.outputs.iter().flatten() {
            w.request_quit();
        }
    }
}
