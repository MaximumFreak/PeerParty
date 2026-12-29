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
#[cfg(windows)]
use std::sync::Arc;

#[cfg(any(windows, test))]
use peerparty_protocol::session::PaneFit;
use peerparty_protocol::session::{LayoutPreset, PaneRect, PaneSlot};

use crate::instance::InstanceConn;

use peerparty_gfx::geometry;
mod input_sync;
mod monitors;
mod overlay;
mod surface;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_ext;
#[cfg(test)]
mod tests_monitors;
/// Windows compositor backend (Win32 windows, DWM, cursor, and swap-chain presentation).
#[cfg(windows)]
pub mod win;

use surface::{CachedPane, CompositorOutput, MonitorSyncContext, OutputOpenConfig, PlatformState};

pub use geometry::compute_fit_rotated_aspect;
#[cfg(any(windows, test))]
pub use geometry::effective_source_size;
#[cfg(any(windows, unix))]
pub use geometry::map_point_to_source_uv_rotated;
#[cfg(test)]
pub use geometry::{compute_fit, fit_aspect, map_point_to_source, map_point_to_source_uv};
pub use input_sync::PointerUpdate;
pub use peerparty_rt::display::{MonitorBounds, MonitorInfo};

use geometry::{CYCLE, CYCLE_3, CYCLE_3_MULTI, CYCLE_MULTI, HIDDEN};

/// Multi-monitor split-screen compositor owning pane layouts and OS output windows.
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
    /// Optional 0-based index of the virtual Companion Screen display inside `monitors`.
    /// Never opens a native OS output window; frames are tapped directly by `CompanionServer`.
    companion_monitor: Option<usize>,
    outputs: Vec<Option<CompositorOutput>>,
    cached_panes: Vec<CachedPane>,
    platform: PlatformState,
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
        if raw == peerparty_protocol::session::RENDER_SCALE_AUTO
            && let Some((w, h)) = self.unscaled_virtual_size(i)
        {
            return peerparty_protocol::session::auto_low_power_render_scale_for(w, h, self.count);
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
        if let Some(slot) = self.pane_render_scales.get_mut(i) {
            *slot = scale.map(|s| {
                if s == 0 || s >= 100 {
                    100
                } else {
                    s.clamp(peerparty_protocol::session::MIN_RENDER_SCALE, 100)
                }
            });
        }
    }

    /// Clears all per-player resolution scale overrides so every player follows the global scale.
    pub fn clear_pane_render_scales(&mut self) {
        self.pane_render_scales.clear();
    }

    /// Whether CAS sharpening is enabled when upscaling panes.
    pub fn upscale(&self) -> bool {
        self.upscale
    }

    /// True when monitor `m` is currently mirroring another monitor's live panes
    /// inside its zoomed-out stage viewport.
    pub(super) fn is_previewing_other_monitor(&self, m: usize) -> bool {
        self.stage_host_monitor == Some(m) && self.stage_monitor.is_some_and(|sm| sm != m)
    }

    /// Which monitor's panes are currently displayed on output `m` (either `m` itself,
    /// or `stage_monitor` when `m` is hosting a cross-monitor stage preview).
    pub(super) fn stage_target_monitor(&self, m: usize) -> usize {
        if self.is_previewing_other_monitor(m) {
            self.stage_monitor.unwrap_or(m)
        } else {
            m
        }
    }

    /// If another monitor `hm != mon` is currently mirroring `mon` in its live stage,
    /// returns `Some(hm)`.
    pub(super) fn preview_host_for(&self, mon: usize) -> Option<usize> {
        let hm = self.stage_host_monitor?;
        (hm != mon && self.stage_monitor == Some(mon)).then_some(hm)
    }

    /// True if pane `i` is currently drawn directly by the GPU compositor (zero-copy
    /// shared texture on Windows or Vulkan pixel ring on Linux), or actively captured for
    /// the virtual Companion Screen display.
    pub fn is_gpu_live(&self, i: usize) -> bool {
        let m = self.pane_monitor(i);
        if self.companion_monitor == Some(m) {
            return self.cached_panes.get(i).is_some_and(CachedPane::has_frame);
        }
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .is_some_and(|w| w.is_gpu_live(i))
    }

    /// Returns the 0-based virtual monitor index reserved for Companion Screen, if attached.
    pub fn companion_monitor(&self) -> Option<usize> {
        self.companion_monitor
    }

    /// True if monitor `m` is the virtual Companion Screen display.
    pub fn is_companion_monitor(&self, m: usize) -> bool {
        self.companion_monitor == Some(m)
    }

    /// Returns all pane indices currently assigned to the virtual Companion Screen display.
    pub fn companion_panes(&self) -> Vec<usize> {
        let Some(cm) = self.companion_monitor else {
            return Vec::new();
        };
        (0..self.count)
            .filter(|&i| self.pane_monitor(i) == cm)
            .collect()
    }

    /// Extracts the live [`peerparty_companion::CompanionSource`] for `pane` when it is
    /// hosted on the Companion Screen display.
    ///
    /// Companion always owns the ring for panes on the virtual display — even while Monitor 0
    /// shows a Live Stage mirror (`preview = true`), because preview mirrors explicitly perform
    /// non-owning peeks without asserting `FLAG_COMPOSITOR_LIVE` or releasing frames.
    pub fn companion_source_for(
        &self,
        pane: usize,
    ) -> Option<peerparty_companion::CompanionSource> {
        let cm = self.companion_monitor?;
        if self.pane_monitor(pane) != cm {
            return None;
        }
        self.cached_panes.get(pane)?.companion_source(pane, true)
    }

    /// True if pane `i` is actively showing through DWM thumbnail fallback (either explicit
    /// `PEERPARTY_COMPOSITOR=dwm` or after GPU capture failed for that pane).
    pub fn is_dwm_fallback(&self, i: usize) -> bool {
        let m = self.pane_monitor(i);
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .is_some_and(|w| w.is_dwm_fallback(i))
    }

    /// Enables or disables explicit DWM thumbnail mode (`PEERPARTY_COMPOSITOR=dwm`) across
    /// all active outputs (and any secondary outputs opened later).
    pub fn set_dwm_mode(&mut self, dwm: bool) {
        self.dwm_mode = dwm;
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
        for w in self.outputs.iter_mut().flatten() {
            w.set_upscale(upscale);
        }
    }

    /// Sets the compositor's VSync interval (`0` = unsynced / tearing when supported,
    /// `1` = full refresh, `2` = 1/2, `3` = 1/3) across all active monitor outputs.
    pub fn set_sync_interval(&mut self, interval: u8) {
        let interval = interval.min(4);
        self.sync_interval = interval;
        for w in self.outputs.iter_mut().flatten() {
            w.set_sync_interval(interval);
        }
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

    /// Returns the monitor index currently hosting the staging surface, if any.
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

    /// Returns the active split-screen layout preset.
    pub fn layout(&self) -> &LayoutPreset {
        &self.layout
    }

    /// Anchor (primary) monitor bounds.
    pub fn bounds(&self) -> MonitorBounds {
        self.monitors.first().copied().unwrap_or(MonitorBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            dpi: 96,
        })
    }

    /// All monitors known to this session (`monitors[0]` is the anchor monitor).
    pub fn monitors(&self) -> &[MonitorBounds] {
        &self.monitors
    }

    /// Bounds of monitor `m` (clamped to `monitors[0]` if out of range).
    pub fn monitor_bounds(&self, m: usize) -> MonitorBounds {
        self.monitors
            .get(m)
            .or_else(|| self.monitors.first())
            .copied()
            .unwrap_or(MonitorBounds {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                dpi: 96,
            })
    }

    /// 0-based monitor index hosting copy `i`.
    pub fn pane_monitor(&self, i: usize) -> usize {
        self.slots.get(i).map_or(0, |s| {
            usize::from(s.monitor).min(self.monitors.len().saturating_sub(1))
        })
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

    /// Single-pane equivalent of `display_panes().get(i).copied()` without allocating.
    pub(super) fn display_pane(&self, i: usize) -> Option<PaneRect> {
        if !self.zoomed {
            return self.panes.get(i).copied();
        }
        if i >= self.panes.len() {
            return None;
        }
        if i == self.focus {
            let mb = self.pane_bounds(self.focus);
            Some(PaneRect {
                x: 0,
                y: 0,
                width: mb.width,
                height: mb.height,
            })
        } else {
            Some(HIDDEN)
        }
    }

    /// Index of the currently focused pane.
    pub fn focused(&self) -> usize {
        self.focus
    }

    /// Whether the focused pane is currently zoomed to fill its monitor.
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
        (0..panes.len())
            .filter(|&i| self.pane_monitor(i) == monitor && panes.get(i).is_some_and(inside))
            .max_by_key(|&i| (self.slots.get(i).map_or(0, |s| s.z), i))
    }

    pub(crate) fn enforce_single_companion_pane(
        slots: &mut [PaneSlot],
        cm: usize,
        mon_count: usize,
    ) -> bool {
        if mon_count < 2 || cm >= mon_count {
            return false;
        }
        let on_cm: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| (usize::from(s.monitor).min(mon_count - 1) == cm).then_some(i))
            .collect();
        if on_cm.len() <= 1 {
            return false;
        }
        for extra in on_cm.into_iter().skip(1) {
            let dest = (0..mon_count)
                .filter(|&m| m != cm)
                .min_by_key(|&m| {
                    slots
                        .iter()
                        .filter(|s| usize::from(s.monitor).min(mon_count - 1) == m)
                        .count()
                })
                .unwrap_or(0);
            peerparty_layout::move_pane_to_monitor(slots, extra, dest, mon_count);
        }
        true
    }

    /// The pane under a point of monitor 0's client area.
    pub fn pane_at(&self, x: i32, y: i32) -> Option<usize> {
        self.pane_at_on(0, x, y)
    }

    fn recompute(&mut self) {
        self.slots = self.layout.to_slots_for(self.count, self.monitors.len());
        if let Some(cm) = self.companion_monitor
            && Self::enforce_single_companion_pane(&mut self.slots, cm, self.monitors.len())
            && matches!(self.layout, LayoutPreset::Slots(_))
        {
            // Keep `LayoutPreset::Slots` in sync with post-eviction monitor assignments so
            // `detach_companion_monitor()` and display hotplug never act on stale `cm` entries.
            self.layout = LayoutPreset::Slots(self.slots.clone());
        }
        self.panes = match &self.layout {
            LayoutPreset::Custom(_) => {
                let mon0 = self.bounds();
                self.layout
                    .compute_panes(mon0.width, mon0.height, self.count)
            }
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
        let shown = self.display_panes();
        let pane_mons: Vec<usize> = (0..shown.len().max(instances.len()))
            .map(|i| self.pane_monitor(i))
            .collect();
        let ctx = MonitorSyncContext {
            instances,
            target_mons: &pane_mons,
            layout_sizes: &[],
            shown: &shown,
            slots: &self.slots,
            cached_panes: &self.cached_panes,
        };
        for m in 0..self.outputs.len() {
            let target_m = self.stage_target_monitor(m);
            let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut) else {
                continue;
            };
            w.preview_monitor_panes(m, target_m, &self.pane_owner, &ctx);
        }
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
        if let Some(preset) = list.get(next) {
            self.set_layout(preset.clone());
        }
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
    pub fn set_bounds(&mut self, bounds: MonitorBounds) {
        if let Some(mon0) = self.monitors.first_mut()
            && bounds != *mon0
        {
            *mon0 = bounds;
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
        self.outputs
            .first()
            .and_then(Option::as_ref)
            .map_or(0, CompositorOutput::window_handle)
    }

    /// Output window handle for monitor `m` (falling back to primary output).
    pub fn hwnd_for_monitor(&self, m: usize) -> u64 {
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .map(CompositorOutput::window_handle)
            .unwrap_or_else(|| self.hwnd())
    }

    /// Output window handle hosting copy `i` (falling back to primary output).
    pub fn hwnd_for_pane(&self, i: usize) -> u64 {
        self.hwnd_for_monitor(self.pane_monitor(i))
    }

    /// Game window HWND currently adopted into pane `i` (if any).
    pub fn source_hwnd(&self, i: usize) -> Option<isize> {
        let m = self.pane_monitor(i);
        if let Some(h) = self
            .outputs
            .get(m)
            .and_then(Option::as_ref)
            .and_then(|w| w.source_hwnd(i))
        {
            return Some(h);
        }
        self.outputs.iter().flatten().find_map(|w| w.source_hwnd(i))
    }
}

#[cfg(windows)]
impl CompositorWindow {
    /// True if pane `i`'s output window has an active GPU compositor capable of drawing
    /// per-pane corner toasts inside Layer 1 (under the Shell UI).
    pub fn has_gpu_toast(&self, i: usize) -> bool {
        let m = self.pane_monitor(i);
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .is_some_and(CompositorOutput::has_gpu_toast)
    }

    /// Sets or clears pane `i`'s GPU corner toast (drawn inside pane `i` in Layer 1).
    pub fn set_pane_toast(&mut self, i: usize, toast: Option<Arc<crate::gpu::PaneToast>>) {
        if self.cached_panes.len() <= i {
            self.cached_panes.resize_with(i + 1, CachedPane::default);
        }
        let Some(slot) = self.cached_panes.get_mut(i) else {
            return;
        };
        if !slot.set_toast(toast.clone()) {
            return;
        }
        let m = self.pane_monitor(i);
        if !self.is_previewing_other_monitor(m)
            && let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut)
        {
            w.set_pane_toast_and_push(i, toast.clone());
        }
        if let Some(hm) = self.preview_host_for(m)
            && let Some(wh) = self.outputs.get_mut(hm).and_then(Option::as_mut)
        {
            wh.set_pane_toast_and_push(i, toast);
        }
    }

    /// Sets or clears pane `i`'s top-left GPU performance HUD (drawn in Layer 1 during live play).
    pub fn set_pane_hud(&mut self, i: usize, hud: Option<Arc<crate::gpu::PaneToast>>) {
        if self.cached_panes.len() <= i {
            self.cached_panes.resize_with(i + 1, CachedPane::default);
        }
        let Some(slot) = self.cached_panes.get_mut(i) else {
            return;
        };
        if !slot.set_hud(hud.clone()) {
            return;
        }
        let m = self.pane_monitor(i);
        if !self.is_previewing_other_monitor(m)
            && let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut)
        {
            w.set_pane_hud_and_push(i, hud.clone());
        }
        if let Some(hm) = self.preview_host_for(m)
            && let Some(wh) = self.outputs.get_mut(hm).and_then(Option::as_mut)
        {
            wh.set_pane_hud_and_push(i, hud);
        }
    }

    /// Ref-counted Win32 event handle waking the GPU compositor thread hosting pane `i`.
    pub fn gpu_wake_handle_for(&self, i: usize) -> Option<Arc<crate::gpu::WakeHandle>> {
        let m = self.pane_monitor(i);
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .or_else(|| self.outputs.first().and_then(Option::as_ref))
            .and_then(CompositorOutput::gpu_wake_handle)
    }
}

#[cfg(unix)]
impl CompositorWindow {
    /// Returns whether monitor `m`'s DPI was resolved from a verified per-output source
    /// (Wayland `wp_fractional_scale_v1`/`zxdg_output_v1`, KDE `QT_SCREEN_SCALE_FACTORS`/
    /// `kwinoutputconfig.json`, or `XRRGetCrtcTransform`) rather than global `Xft.dpi`.
    pub fn monitor_has_per_output_dpi(&self, m: usize) -> bool {
        self.last_enumerated_names
            .get(m)
            .and_then(|n| n.as_deref())
            .is_some_and(peerparty_rt::linux_display::output_has_per_output_dpi)
    }

    /// Returns live per-surface Wayland fractional scale (`wp_fractional_scale_v1`) when
    /// monitor `m`'s output window is running natively on Wayland.
    pub fn monitor_live_scale(&self, m: usize) -> Option<f32> {
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .and_then(|w| w.raw().live_scale())
    }

    /// Stable OS connector/device name for monitor `m` (e.g. `eDP-1`, `HDMI-A-1`).
    pub fn monitor_name(&self, m: usize) -> Option<&str> {
        self.last_enumerated_names.get(m).and_then(|n| n.as_deref())
    }

    /// Stable OS connector/device name for the monitor hosting copy `i`.
    pub fn pane_monitor_name(&self, i: usize) -> Option<&str> {
        self.monitor_name(self.pane_monitor(i))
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
