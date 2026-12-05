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

use super::instance::InstanceConn;

/// Enriched display descriptor for monitor pickers, Layout Studio, and multi-monitor
/// sessions: physical pixel bounds, friendly display name, refresh rate, and primary flag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    pub bounds: MonitorBounds,
    pub name: String,
    pub refresh_hz: u32,
    pub primary: bool,
}

/// Where the window's client area is on screen, in physical pixels, and its monitor's
/// DPI (96 is 100%).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
}

impl MonitorBounds {
    /// Physical pixels per point (1.0 at 96 DPI, 2.0 at 192).
    #[allow(dead_code)]
    pub fn scale(&self) -> f32 {
        self.dpi.max(1) as f32 / 96.0
    }

    /// The size in points.
    #[allow(dead_code)]
    pub fn logical_size(&self) -> (u32, u32) {
        let s = self.scale();
        ((self.width as f32 / s).round() as u32, (self.height as f32 / s).round() as u32)
    }

    /// The primary monitor (where a session's window opens).
    #[cfg(windows)]
    pub fn primary() -> MonitorBounds {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() };
        MonitorBounds { x: 0, y: 0, width: w.max(1) as u32, height: h.max(1) as u32, dpi: if dpi == 0 { 96 } else { dpi } }
    }

    /// The screen: `PEERPARTY_SCREEN` (`1280x800`), else the Steam Deck's.
    #[cfg(unix)]
    pub fn primary() -> MonitorBounds {
        let (w, h) = std::env::var("PEERPARTY_SCREEN").ok().as_deref().and_then(super::desktop::landscape_mode).unwrap_or((1280, 800));
        MonitorBounds { x: 0, y: 0, width: w as u32, height: h as u32, dpi: 96 }
    }

    /// Every monitor, numbered as `--monitor` and the game page number them: the main one
    /// first, then the others left to right (top to bottom where they're level). Windows'
    /// own numbers aren't used: they don't follow where the monitors are, and change when
    /// one is plugged into another port.
    #[cfg(windows)]
    pub fn all() -> Vec<MonitorBounds> {
        use windows_sys::Win32::Foundation::{LPARAM, RECT};
        use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> i32 {
            let out = unsafe { &mut *(out as *mut Vec<(bool, MonitorBounds)>) };
            let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(m, &mut info) } == 0 {
                return 1;
            }
            let (mut dx, mut dy) = (0u32, 0u32);
            let dpi = if unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) } == 0 && dx != 0 { dx } else { 96 };
            let r = info.rcMonitor;
            let b = MonitorBounds { x: r.left, y: r.top, width: (r.right - r.left).max(1) as u32, height: (r.bottom - r.top).max(1) as u32, dpi };
            // MONITORINFOF_PRIMARY
            out.push((info.dwFlags & 1 != 0, b));
            1
        }
        let mut found: Vec<(bool, MonitorBounds)> = Vec::new();
        unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(each), &mut found as *mut _ as LPARAM) };
        let v = in_order(found);
        if v.is_empty() { vec![MonitorBounds::primary()] } else { v }
    }

    #[cfg(unix)]
    pub fn all() -> Vec<MonitorBounds> {
        let info = MonitorBounds::all_info();
        if info.is_empty() { vec![MonitorBounds::primary()] } else { info.into_iter().map(|m| m.bounds).collect() }
    }

    /// Every connected monitor with friendly display name, refresh rate, and primary flag.
    #[cfg(windows)]
    pub fn all_info() -> Vec<MonitorInfo> {
        use windows_sys::Win32::Foundation::{LPARAM, RECT};
        use windows_sys::Win32::Graphics::Gdi::{
            DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR,
            MONITORINFOEXW,
        };
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> i32 {
            let out = unsafe { &mut *(out as *mut Vec<MonitorInfo>) };
            let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(m, &mut info.monitorInfo) } == 0 {
                return 1;
            }
            let (mut dx, mut dy) = (0u32, 0u32);
            let dpi = if unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) } == 0 && dx != 0 { dx } else { 96 };
            let r = info.monitorInfo.rcMonitor;
            let bounds = MonitorBounds { x: r.left, y: r.top, width: (r.right - r.left).max(1) as u32, height: (r.bottom - r.top).max(1) as u32, dpi };
            let primary = info.monitorInfo.dwFlags & 1 != 0;
            let mut dm: DEVMODEW = unsafe { std::mem::zeroed() };
            dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            let refresh_hz = if unsafe { EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) } != 0 && dm.dmDisplayFrequency > 1 {
                dm.dmDisplayFrequency
            } else {
                60
            };
            let mut dd: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
            dd.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
            let mut name = if unsafe { EnumDisplayDevicesW(info.szDevice.as_ptr(), 0, &mut dd, 0) } != 0 {
                let len = dd.DeviceString.iter().position(|&c| c == 0).unwrap_or(dd.DeviceString.len());
                String::from_utf16_lossy(&dd.DeviceString[..len]).trim().to_string()
            } else {
                String::new()
            };
            if name.is_empty() || name.eq_ignore_ascii_case("Generic PnP Monitor") {
                let len = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
                name = String::from_utf16_lossy(&info.szDevice[..len]).trim_start_matches(r"\\.\").to_string();
            }
            out.push(MonitorInfo { bounds, name, refresh_hz, primary });
            1
        }
        let mut found: Vec<MonitorInfo> = Vec::new();
        unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(each), &mut found as *mut _ as LPARAM) };
        found.sort_by_key(|m| (!m.primary, m.bounds.x, m.bounds.y));
        if found.is_empty() {
            let b = MonitorBounds::primary();
            vec![MonitorInfo { bounds: b, name: "Display 1".into(), refresh_hz: 60, primary: true }]
        } else {
            found
        }
    }

    #[cfg(unix)]
    pub fn all_info() -> Vec<MonitorInfo> {
        let found = crate::backend::linux::display::enumerate_monitors();
        if found.is_empty() {
            let b = MonitorBounds::primary();
            vec![MonitorInfo { bounds: b, name: "Display 1".into(), refresh_hz: 60, primary: true }]
        } else {
            found
        }
    }

    /// Monitor `n` (from 1, as `all` numbers them), else the main one, with why when `n`
    /// wasn't there.
    pub fn numbered(n: Option<u32>) -> (MonitorBounds, Option<String>) {
        let all = MonitorBounds::all();
        match n {
            None | Some(1) => (all[0], None),
            Some(n) => match n.checked_sub(1).and_then(|i| all.get(i as usize)) {
                Some(b) => (*b, None),
                None => (all[0], Some(format!("monitor {n} was asked for, but this PC has {}: the session opens on the main one", all.len()))),
            },
        }
    }
}

/// Monitors (each with whether it's the main one) in `MonitorBounds::all`'s order.
#[allow(dead_code)]
fn in_order(mut found: Vec<(bool, MonitorBounds)>) -> Vec<MonitorBounds> {
    found.sort_by_key(|(main, b)| (!*main, b.x, b.y));
    found.into_iter().map(|(_, b)| b).collect()
}

/// The presets `cycle_layout` goes through, in order (for 3 copies, the 2+1 and 1+2
/// layouts come first so no quarter sits empty). When 2+ monitors are active, `MultiMonitor`
/// joins the cycle so `Ctrl+Alt+L` flips seamlessly between split-screen and one-per-screen.
const CYCLE: [LayoutPreset; 3] = [LayoutPreset::Horizontal, LayoutPreset::Vertical, LayoutPreset::Grid2x2];
const CYCLE_MULTI: [LayoutPreset; 4] = [LayoutPreset::Horizontal, LayoutPreset::Vertical, LayoutPreset::Grid2x2, LayoutPreset::MultiMonitor];
const CYCLE_3: [LayoutPreset; 5] = [LayoutPreset::TopTwo, LayoutPreset::BottomTwo, LayoutPreset::Horizontal, LayoutPreset::Vertical, LayoutPreset::Grid2x2];
const CYCLE_3_MULTI: [LayoutPreset; 6] = [LayoutPreset::TopTwo, LayoutPreset::BottomTwo, LayoutPreset::Horizontal, LayoutPreset::Vertical, LayoutPreset::Grid2x2, LayoutPreset::MultiMonitor];

/// An empty pane: a copy not shown.
const HIDDEN: PaneRect = PaneRect { x: 0, y: 0, width: 0, height: 0 };

/// Fits a `src_w x src_h` source image inside `pane` while preserving aspect ratio
/// (centered letterbox or pillarbox). Fills `pane` edge-to-edge when aspect ratios match
/// within 1% or source size is unknown.
pub fn fit_aspect(pane: PaneRect, src_w: u32, src_h: u32) -> PaneRect {
    if pane.width == 0 || pane.height == 0 || src_w == 0 || src_h == 0 {
        return pane;
    }
    let lhs = u64::from(src_w) * u64::from(pane.height);
    let rhs = u64::from(pane.width) * u64::from(src_h);
    if lhs.abs_diff(rhs) * 100 <= lhs.max(rhs) {
        return pane;
    }
    let (w, h) = if lhs > rhs {
        let h = ((u64::from(pane.width) * u64::from(src_h) + u64::from(src_w) / 2) / u64::from(src_w))
            .clamp(1, u64::from(pane.height)) as u32;
        (pane.width, h)
    } else {
        let w = ((u64::from(pane.height) * u64::from(src_w) + u64::from(src_h) / 2) / u64::from(src_h))
            .clamp(1, u64::from(pane.width)) as u32;
        (w, pane.height)
    };
    PaneRect {
        x: pane.x.saturating_add(((pane.width - w) / 2) as i32),
        y: pane.y.saturating_add(((pane.height - h) / 2) as i32),
        width: w,
        height: h,
    }
}

/// Picks the effective `(width, height)` aspect source for a pane: the hook's reported
/// backbuffer viewport when known, else the window's client rect, else DWM's reported
/// thumbnail source size.
pub fn effective_source_size(client: (u32, u32), dwm_src: (u32, u32), viewport: Option<(u32, u32)>) -> (u32, u32) {
    if let Some((w, h)) = viewport.filter(|&(w, h)| w > 0 && h > 0) {
        return (w, h);
    }
    if client.0 > 0 && client.1 > 0 {
        return client;
    }
    dwm_src
}

/// Computes `(dest_rect, uv_rect)` for drawing a `src_w x src_h` frame inside `pane`
/// according to `fit`:
/// - `Fit`: letterboxed/pillarboxed inside `pane` with full UVs `[0, 0, 1, 1]`.
/// - `Fill`: fills `pane` edge-to-edge with centered crop UVs (zero black bars, zero stretch).
/// - `Stretch`: fills `pane` edge-to-edge with full UVs.
pub fn compute_fit(pane: PaneRect, src_w: u32, src_h: u32, fit: PaneFit) -> (PaneRect, [f32; 4]) {
    const FULL: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
    if pane.width == 0 || pane.height == 0 || src_w == 0 || src_h == 0 {
        return (pane, FULL);
    }
    match fit {
        PaneFit::Fit => (fit_aspect(pane, src_w, src_h), FULL),
        PaneFit::Stretch => (pane, FULL),
        PaneFit::Fill => {
            let lhs = u64::from(src_w) * u64::from(pane.height);
            let rhs = u64::from(pane.width) * u64::from(src_h);
            if lhs.abs_diff(rhs) * 100 <= lhs.max(rhs) {
                return (pane, FULL);
            }
            if lhs > rhs {
                // Source is wider than pane: crop left and right equally.
                let keep = (rhs as f64 / lhs as f64).clamp(0.05, 1.0) as f32;
                let pad = (1.0 - keep) * 0.5;
                (pane, [pad, 0.0, 1.0 - pad, 1.0])
            } else {
                // Source is taller than pane: crop top and bottom equally.
                let keep = (lhs as f64 / rhs as f64).clamp(0.05, 1.0) as f32;
                let pad = (1.0 - keep) * 0.5;
                (pane, [0.0, pad, 1.0, 1.0 - pad])
            }
        }
    }
}

/// Computes `(dest_rect, uv_rect)` for a `src_w x src_h` frame inside `pane` with
/// clockwise 90° `rotation` (`0..=3`), swapping effective source dimensions and UV crop
/// axes on 90°/270° turns so Fill/Fit behave naturally on rotated panes.
pub fn compute_fit_rotated(pane: PaneRect, src_w: u32, src_h: u32, fit: PaneFit, rotation: u8) -> (PaneRect, [f32; 4]) {
    if (rotation & 3) % 2 == 1 {
        let (dest, uv) = compute_fit(pane, src_h, src_w, fit);
        (dest, [uv[1], uv[0], uv[3], uv[2]])
    } else {
        compute_fit(pane, src_w, src_h, fit)
    }
}

/// Maps a point `(cx, cy)` in compositor client coordinates inside fitted rect `dest`
/// (sampling source UV rectangle `uv = [u0, v0, u1, v1]` with clockwise 90° `rotation`)
/// to target window client coordinates `(gx, gy)` in `0..src_w` × `0..src_h`.
pub fn map_point_to_source_uv_rotated(cx: i32, cy: i32, dest: PaneRect, uv: [f32; 4], src_w: u32, src_h: u32, rotation: u8) -> Option<(i32, i32)> {
    if dest.width == 0 || dest.height == 0 || src_w == 0 || src_h == 0 {
        return None;
    }
    let rx = ((f64::from(cx) - f64::from(dest.x)) / f64::from(dest.width)).clamp(0.0, 1.0) as f32;
    let ry = ((f64::from(cy) - f64::from(dest.y)) / f64::from(dest.height)).clamp(0.0, 1.0) as f32;
    let (ru, rv) = PaneSlot::rotate_uv(rx, ry, rotation);
    let u = f64::from(uv[0]) + f64::from(ru) * f64::from(uv[2] - uv[0]);
    let v = f64::from(uv[1]) + f64::from(rv) * f64::from(uv[3] - uv[1]);
    let gx = (u * f64::from(src_w)).floor().clamp(0.0, f64::from(src_w - 1)) as i32;
    let gy = (v * f64::from(src_h)).floor().clamp(0.0, f64::from(src_h - 1)) as i32;
    Some((gx, gy))
}

/// Maps a point `(cx, cy)` in compositor client coordinates inside fitted rect `dest`
/// (sampling source UV rectangle `uv = [u0, v0, u1, v1]`) to target window client
/// coordinates `(gx, gy)` in `0..src_w` × `0..src_h`.
#[allow(dead_code)]
pub fn map_point_to_source_uv(cx: i32, cy: i32, dest: PaneRect, uv: [f32; 4], src_w: u32, src_h: u32) -> Option<(i32, i32)> {
    map_point_to_source_uv_rotated(cx, cy, dest, uv, src_w, src_h, 0)
}

/// Maps a point `(cx, cy)` in compositor client coordinates inside fitted thumbnail rect
/// `dest` to target window client coordinates `(gx, gy)` in `0..src_w` × `0..src_h`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn map_point_to_source(cx: i32, cy: i32, dest: PaneRect, src_w: u32, src_h: u32) -> Option<(i32, i32)> {
    map_point_to_source_uv(cx, cy, dest, [0.0, 0.0, 1.0, 1.0], src_w, src_h)
}

pub struct CompositorWindow {
    layout: LayoutPreset,
    /// Active session monitors (`monitors[0]` is the session's anchor/primary monitor;
    /// `monitors[1..]` are any additional connected displays).
    monitors: Vec<MonitorBounds>,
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
    /// When the zoom-out shell on monitor 0 previews/edits another monitor `m != 0`,
    /// monitor 0 temporarily composites `m`'s live panes into its stage viewport.
    stage_monitor: Option<usize>,
    #[cfg(windows)]
    outputs: Vec<Option<win::HostWindow>>,
    #[cfg(windows)]
    cached_surfaces: Vec<(Option<Arc<super::gpu::RingBlock>>, Option<Arc<super::gpu::SharedSurface>>)>,
    #[cfg(windows)]
    pane_toasts: Vec<Option<Arc<super::gpu::PaneToast>>>,
    #[cfg(unix)]
    outputs: Vec<Option<super::x11::LinuxWindow>>,
    #[cfg(unix)]
    cached_pixels: Vec<(Option<Arc<super::ring::RingBlock>>, Option<Arc<super::ring::PixelFrames>>)>,
}

impl CompositorWindow {
    /// The layout alone, for `count` copies on a single monitor `bounds` (no windows:
    /// tests, and where there's none to make).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(layout: LayoutPreset, bounds: MonitorBounds, count: usize) -> CompositorWindow {
        Self::new_multi(layout, vec![bounds], count)
    }

    /// The layout alone across `monitors` (non-empty; `monitors[0]` is the anchor monitor).
    pub fn new_multi(layout: LayoutPreset, mut monitors: Vec<MonitorBounds>, count: usize) -> CompositorWindow {
        if monitors.is_empty() {
            monitors.push(MonitorBounds::primary());
        }
        let n_mon = monitors.len();
        let mut c = CompositorWindow {
            layout,
            monitors,
            count,
            focus: 0,
            zoomed: false,
            panes: Vec::new(),
            slots: Vec::new(),
            render_scale: 100,
            upscale: true,
            sync_interval: 1,
            dwm_mode: false,
            title: String::new(),
            exe: PathBuf::new(),
            open_windows: false,
            pane_owner: Vec::new(),
            stage_monitor: None,
            #[cfg(windows)]
            outputs: (0..n_mon).map(|_| None).collect(),
            #[cfg(windows)]
            cached_surfaces: Vec::new(),
            #[cfg(windows)]
            pane_toasts: Vec::new(),
            #[cfg(unix)]
            outputs: (0..n_mon).map(|_| None).collect(),
            #[cfg(unix)]
            cached_pixels: Vec::new(),
        };
        c.recompute();
        c
    }

    /// Current quality & pacing getters (used by the live Performance tab).
    pub fn render_scale(&self) -> u8 {
        self.render_scale
    }

    pub fn upscale(&self) -> bool {
        self.upscale
    }

    #[allow(dead_code)]
    pub fn sync_interval(&self) -> u8 {
        self.sync_interval
    }

    /// True if pane `i`'s output window has an active GPU compositor capable of drawing
    /// per-pane corner toasts inside Layer 1 (under the Shell UI).
    #[cfg(windows)]
    pub fn has_gpu_toast(&self, i: usize) -> bool {
        let m = self.pane_monitor(i);
        self.outputs.get(m).and_then(Option::as_ref).and_then(|w| w.gpu.as_ref()).is_some_and(|g| !g.device_failed())
    }

    /// Sets or clears pane `i`'s GPU corner toast (drawn inside pane `i` in Layer 1).
    #[cfg(windows)]
    pub fn set_pane_toast(&mut self, i: usize, toast: Option<Arc<super::gpu::PaneToast>>) {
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
        if !(m == 0 && self.stage_monitor.is_some_and(|sm| sm != 0))
            && let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut)
            && w.set_pane_toast(i, toast.clone())
        {
            w.push_panes();
        }
        if m != 0
            && self.stage_monitor == Some(m)
            && let Some(w0) = self.outputs.first_mut().and_then(Option::as_mut)
            && w0.set_pane_toast(i, toast)
        {
            w0.push_panes();
        }
    }

    /// True if pane `i` is currently drawn directly by the GPU compositor (zero-copy
    /// shared texture on Windows or Vulkan pixel ring on Linux).
    pub fn is_gpu_live(&self, i: usize) -> bool {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            return self.outputs.get(m).and_then(Option::as_ref).and_then(|w| w.gpu.as_ref()).is_some_and(|g| g.live(i));
        }
        #[cfg(unix)]
        {
            let m = self.pane_monitor(i);
            return self.outputs.get(m).and_then(Option::as_ref).is_some_and(|w| w.live(i));
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = i;
            false
        }
    }

    /// True if pane `i` has an attached game window.
    #[allow(dead_code)]
    pub fn has_window(&self, i: usize) -> bool {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            return self.outputs.get(m).and_then(Option::as_ref).is_some_and(|w| w.has_window(i));
        }
        #[cfg(not(windows))]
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
            return self.outputs.get(m).and_then(Option::as_ref).is_some_and(|w| w.is_dwm_fallback(i));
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

    /// Sets the virtual render scale percentage (`50..=100`) and whether CAS sharpening
    /// runs on upscaled panes.
    pub fn set_quality(&mut self, render_scale: u8, upscale: bool) {
        self.render_scale = if render_scale == 0 || render_scale >= 100 { 100 } else { render_scale.clamp(50, 100) };
        self.upscale = upscale;
        #[cfg(windows)]
        for w in self.outputs.iter_mut().flatten() {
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
        #[cfg(not(windows))]
        let _ = interval;
    }

    /// The layout and its output window(s), anchored on `bounds` with any additional
    /// connected monitors available for multi-monitor layouts (`PaneSlot::monitor > 0`).
    #[allow(dead_code)]
    pub fn open(layout: LayoutPreset, bounds: MonitorBounds, count: usize, title: &str, exe: &Path) -> CompositorWindow {
        let mut monitors = vec![bounds];
        for m in MonitorBounds::all() {
            if !monitors.contains(&m) {
                monitors.push(m);
            }
        }
        CompositorWindow::open_multi(layout, monitors, count, title, exe)
    }

    /// Opens the compositor with an explicit ordered monitor list (`monitors[0]` is primary).
    pub fn open_multi(layout: LayoutPreset, monitors: Vec<MonitorBounds>, count: usize, title: &str, exe: &Path) -> CompositorWindow {
        let mut c = CompositorWindow::new_multi(layout, monitors, count);
        c.title = title.to_string();
        c.exe = exe.to_path_buf();
        c.open_windows = true;
        c.sync_outputs();
        c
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
                            .or_else(|| win::HostWindow::create_for_monitor(m, self.monitors[m], &self.title, &self.exe, false))
                        } else {
                            win::HostWindow::create_for_monitor(m, self.monitors[m], &self.title, &self.exe, false)
                        }
                    } else {
                        win::HostWindow::create_for_monitor(m, self.monitors[m], &self.title, &self.exe, true)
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
                    let w = super::x11::LinuxWindow::open(self.monitors[m], &self.title);
                    if let Some(win) = &w {
                        let b = win.client_bounds();
                        if b != self.monitors[m] {
                            self.monitors[m] = b;
                            bounds_changed = true;
                        }
                    }
                    self.outputs[m] = w;
                }
            } else if !needed[m] && m > 0 && self.outputs[m].is_some() {
                self.outputs[m] = None;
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
        self.slots.get(i).map_or(0, |s| usize::from(s.monitor).min(self.monitors.len().saturating_sub(1)))
    }

    /// Bounds of the monitor hosting copy `i`.
    pub fn pane_bounds(&self, i: usize) -> MonitorBounds {
        self.monitor_bounds(self.pane_monitor(i))
    }

    /// Each copy's pane in its hosting monitor's client area (what the games are told the size of).
    #[allow(dead_code)]
    pub fn panes(&self) -> &[PaneRect] {
        &self.panes
    }

    /// Each copy's normalized slot (fit, virtual aspect, monitor, Z-order).
    pub fn slots(&self) -> &[PaneSlot] {
        &self.slots
    }

    /// The virtual render size `(width, height)` copy `i` is told for its pane (swapping
    /// dimensions when rotated 90°/270°, and applying `render_scale` when below 100%).
    pub fn virtual_size(&self, i: usize) -> Option<(u32, u32)> {
        let pane = self.told_panes().get(i).copied()?;
        let mb = self.pane_bounds(i);
        let slot = self.slots.get(i).copied().unwrap_or_else(|| PaneSlot::new(peerparty_protocol::session::NormRect::FULL));
        let (w, h) = if self.zoomed && i == self.focus {
            if slot.is_quarter_turn() { (pane.height, pane.width) } else { (pane.width, pane.height) }
        } else if slot.is_quarter_turn() {
            slot.virtual_size_for(pane.width, pane.height, mb.width, mb.height)
        } else {
            slot.aspect.size_for(pane, slot.fit, mb.width, mb.height)
        };
        Some(peerparty_protocol::session::scale_dimensions(w, h, self.render_scale))
    }

    /// Pane `i` on the virtual desktop, as its copy is told it (`told_panes`).
    pub fn screen_pane(&self, i: usize) -> Option<PaneRect> {
        let mb = self.pane_bounds(i);
        self.told_panes().get(i).map(|p| PaneRect { x: p.x.saturating_add(mb.x), y: p.y.saturating_add(mb.y), ..*p })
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
            *p = PaneRect { x: 0, y: 0, width: mb.width, height: mb.height };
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
        let whole = PaneRect { x: 0, y: 0, width: mb.width, height: mb.height };
        (0..self.panes.len()).map(|i| if i == self.focus { whole } else { HIDDEN }).collect()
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
        let inside = |p: &PaneRect| x >= p.x && y >= p.y && i64::from(x) < i64::from(p.x) + i64::from(p.width) && i64::from(y) < i64::from(p.y) + i64::from(p.height);
        let panes = self.display_panes();
        let mut order: Vec<usize> = (0..panes.len()).filter(|&i| self.pane_monitor(i) == monitor).collect();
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
            LayoutPreset::Custom(_) => self.layout.compute_panes(self.monitors[0].width, self.monitors[0].height, self.count),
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
            let slot_meta: Vec<(PaneFit, u8, u8, usize)> = self
                .slots
                .iter()
                .map(|s| (s.fit, s.z, s.rotation, usize::from(s.monitor).min(self.monitors.len().saturating_sub(1))))
                .collect();
            for m in 0..self.outputs.len() {
                let Some(w) = self.outputs[m].as_mut() else { continue };
                let target_m = if m == 0 { self.stage_monitor.unwrap_or(0) } else { m };
                for (i, inst) in instances.iter().enumerate() {
                    let (fit, z, rot, mon) = slot_meta.get(i).copied().unwrap_or((PaneFit::Fit, 0, 0, 0));
                    let display_pane = if mon == target_m { shown.get(i).copied().unwrap_or(HIDDEN) } else { HIDDEN };
                    let vp = inst.viewport.as_ref().map(|v| (v.width, v.height));
                    w.preview_pane(i, display_pane, fit, z, rot, vp);
                }
                w.push_panes();
            }
        }
        #[cfg(unix)]
        {
            let shown = self.display_panes();
            let slot_meta: Vec<(PaneFit, u8, u8, usize)> = self
                .slots
                .iter()
                .map(|s| (s.fit, s.z, s.rotation, usize::from(s.monitor).min(self.monitors.len().saturating_sub(1))))
                .collect();
            for m in 0..self.outputs.len() {
                let Some(w) = self.outputs[m].as_mut() else { continue };
                let target_m = if m == 0 { self.stage_monitor.unwrap_or(0) } else { m };
                let mon_panes: Vec<(PaneRect, [f32; 4], u8, u8)> = (0..shown.len())
                    .map(|i| {
                        let (fit, z, rot, mon) = slot_meta.get(i).copied().unwrap_or((PaneFit::Fit, 0, 0, 0));
                        if mon != target_m {
                            return (HIDDEN, [0.0, 0.0, 1.0, 1.0], z, rot);
                        }
                        let p = shown[i];
                        let (sw, sh) = self
                            .cached_pixels
                            .get(i)
                            .and_then(|(_, f)| f.as_ref())
                            .map(|f| (f.width, f.height))
                            .or_else(|| instances.get(i).and_then(|inst| inst.viewport.as_ref()).map(|v| (v.width, v.height)))
                            .unwrap_or((0, 0));
                        let (dest, uv) = compute_fit_rotated(p, sw, sh, fit, rot);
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
        let next = list.iter().position(|l| *l == self.layout).map_or(0, |i| (i + 1) % list.len());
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

    /// Copy `i`'s new set of frames (`HookMsg::Surface`), and its ring block: cached on
    /// `CompositorWindow` so moving copy `i` across monitors hands the exact same textures
    /// to the destination monitor's GPU with zero restart.
    pub fn set_frames(&mut self, i: usize, m: &peerparty_protocol::SurfaceMsg, ring: Option<Arc<super::ring::RingBlock>>) -> bool {
        let mon = self.pane_monitor(i);
        #[cfg(windows)]
        {
            if !self.outputs.iter().any(Option::is_some) {
                return true;
            }
            let Some(s) = super::gpu::SharedSurface::duplicate(m) else {
                if let Some(w) = self.outputs.get_mut(mon).and_then(Option::as_mut) {
                    w.mark_surface_failed(i);
                }
                return false;
            };
            let surface = Arc::new(s);
            if self.cached_surfaces.len() <= i {
                self.cached_surfaces.resize(i + 1, (None, None));
            }
            self.cached_surfaces[i] = (ring.clone(), Some(surface.clone()));
            if let Some(w) = self.outputs.get_mut(mon).and_then(Option::as_mut) {
                w.set_surface(i, Some(surface), ring);
            }
            return true;
        }
        #[cfg(unix)]
        {
            if !self.outputs.iter().any(Option::is_some) {
                return true;
            }
            let Some(p) = super::ring::PixelFrames::open(m) else { return false };
            let frames = Arc::new(p);
            if self.cached_pixels.len() <= i {
                self.cached_pixels.resize(i + 1, (None, None));
            }
            self.cached_pixels[i] = (ring.clone(), Some(frames.clone()));
            if let Some(w) = self.outputs.get_mut(mon).and_then(Option::as_mut) {
                w.set_pixels(i, Some(frames), ring);
            }
            return true;
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (i, m, ring, mon);
            true
        }
    }

    /// Drops copy `i`'s shared frame surface across all outputs.
    pub fn clear_frames(&mut self, i: usize) {
        #[cfg(windows)]
        {
            if let Some(slot) = self.cached_surfaces.get_mut(i) {
                *slot = (None, None);
            }
            for w in self.outputs.iter_mut().flatten() {
                w.set_surface(i, None, None);
            }
        }
        #[cfg(unix)]
        {
            if let Some(slot) = self.cached_pixels.get_mut(i) {
                *slot = (None, None);
            }
            for w in self.outputs.iter_mut().flatten() {
                w.set_pixels(i, None, None);
            }
        }
        #[cfg(not(any(windows, unix)))]
        let _ = i;
    }

    /// The name of the event copy `i`'s hook sets after each frame (its hosting monitor's
    /// GPU event, falling back to monitor 0's).
    pub fn frame_event_for(&self, i: usize) -> Option<String> {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            return self
                .outputs
                .get(m)
                .and_then(Option::as_ref)
                .or_else(|| self.outputs.first().and_then(Option::as_ref))
                .and_then(|w| w.gpu.as_ref())
                .map(|g| g.event_name.clone());
        }
        #[cfg(not(windows))]
        {
            let _ = i;
            None
        }
    }

    /// The name of the primary monitor's frame event (backward-compatible helper).
    #[allow(dead_code)]
    pub fn frame_event(&self) -> Option<String> {
        self.frame_event_for(0)
    }

    /// What changed in each copy's pane since last asked (for the copies' logs).
    pub fn take_notes(&mut self) -> Vec<(usize, String)> {
        #[cfg(windows)]
        {
            let mut out = Vec::new();
            for w in self.outputs.iter_mut().flatten() {
                out.append(&mut w.notes);
            }
            out
        }
        #[cfg(not(windows))]
        Vec::new()
    }

    /// Whether any output window draws the copies' frames itself (so they should be shared).
    pub fn draws_frames(&self) -> bool {
        if self.dwm_mode {
            return false;
        }
        #[cfg(windows)]
        return self.outputs.iter().flatten().any(|w| w.gpu.is_some());
        #[cfg(unix)]
        return self.outputs.iter().any(Option::is_some);
    }

    /// Whether monitor `m`'s output can composite GPU `egui` UI layers directly on its swap chain.
    pub fn supports_gpu_overlay(&self, m: usize) -> bool {
        #[cfg(windows)]
        return self.outputs.get(m).and_then(Option::as_ref).is_some_and(|w| w.gpu.is_some());
        #[cfg(not(windows))]
        {
            let _ = m;
            false
        }
    }

    /// Pushes GPU Layer 2 (overlay / Layout Studio) to monitor `m` and clears it on all
    /// other monitors so only the active studio canvas displays overlays.
    pub fn set_overlay_ui(&self, m: usize, layer: Option<super::gpu_egui::EguiLayer>, mut delta: eframe::egui::TexturesDelta) {
        #[cfg(windows)]
        {
            let mut delivered = false;
            for (idx, out) in self.outputs.iter().enumerate() {
                let Some(gpu) = out.as_ref().and_then(|w| w.gpu.as_ref()) else { continue };
                if idx == m {
                    let d = std::mem::take(&mut delta);
                    gpu.set_overlay(layer.clone(), d);
                    delivered = true;
                } else {
                    gpu.clear_overlay();
                }
            }
            if !delivered {
                delta.clear();
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (m, layer);
            delta.clear();
        }
    }

    /// Sets or clears the GPU stage zoom transform on monitor `m` (mapping Layer 1 panes
    /// into the zoomed-out live stage frame without resizing the running games).
    pub fn set_stage_transform(&mut self, m: usize, stage: Option<([u32; 2], [f32; 4])>) {
        #[cfg(windows)]
        if let Some(w) = self.outputs.get_mut(m).and_then(Option::as_mut) {
            w.set_stage_transform(stage.map(|(src, dest_rect)| super::gpu::StageTransform { source_size: (src[0], src[1]), dest_rect }));
        }
        #[cfg(unix)]
        if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
            w.set_stage_transform(stage.map(|(src, dest_rect)| ((src[0], src[1]), dest_rect)));
        }
        #[cfg(not(any(windows, unix)))]
        let _ = (m, stage);
    }

    /// Switches which monitor's live panes are previewed inside monitor 0's zoomed-out
    /// Live Stage (`None` or `Some(0)` restores monitor 0's own panes; `Some(m)` with
    /// `m > 0` mirrors monitor `m`'s live GPU/pixel panes onto monitor 0 for single-screen
    /// multi-monitor editing).
    pub fn set_stage_monitor(&mut self, preview_mon: Option<usize>, instances: &[InstanceConn]) {
        let clamped = preview_mon.filter(|&m| m > 0 && m < self.monitors.len());
        if self.stage_monitor == clamped {
            return;
        }
        self.stage_monitor = clamped;
        let target_m = clamped.unwrap_or(0);
        let shown = self.display_panes();
        let pane_mons: Vec<usize> = (0..instances.len().max(shown.len())).map(|i| self.pane_monitor(i)).collect();
        #[cfg(windows)]
        if let Some(w0) = self.outputs.first_mut().and_then(Option::as_mut) {
            for (i, inst) in instances.iter().enumerate() {
                let on_target = pane_mons.get(i).copied().unwrap_or(0) == target_m;
                let (ring, surf) = if on_target {
                    self.cached_surfaces.get(i).cloned().unwrap_or((None, None))
                } else {
                    (None, None)
                };
                w0.set_surface(i, surf, ring);
                let toast = if on_target && !inst.gone { self.pane_toasts.get(i).cloned().flatten() } else { None };
                w0.set_pane_toast(i, toast);
                let slot = self.slots.get(i).copied().unwrap_or_else(|| PaneSlot::new(peerparty_protocol::session::NormRect::FULL));
                let display_pane = if on_target { shown.get(i).copied().unwrap_or(HIDDEN) } else { HIDDEN };
                let vp = inst.viewport.as_ref().map(|v| (v.width, v.height));
                w0.preview_pane(i, display_pane, slot.fit, slot.z, slot.rotation, vp);
            }
            w0.push_panes();
        }
        #[cfg(unix)]
        if let Some(w0) = self.outputs.first_mut().and_then(Option::as_mut) {
            let mut mon_panes = Vec::with_capacity(shown.len());
            for (i, &p) in shown.iter().enumerate() {
                let on_target = pane_mons.get(i).copied().unwrap_or(0) == target_m;
                let (ring, frames) = if on_target {
                    self.cached_pixels.get(i).cloned().unwrap_or((None, None))
                } else {
                    (None, None)
                };
                w0.set_pixels(i, frames.clone(), ring);
                let slot = self.slots.get(i).copied().unwrap_or_else(|| PaneSlot::new(peerparty_protocol::session::NormRect::FULL));
                if !on_target {
                    mon_panes.push((HIDDEN, [0.0, 0.0, 1.0, 1.0], slot.z, slot.rotation));
                    continue;
                }
                let (sw, sh) = frames
                    .as_ref()
                    .map(|f| (f.width, f.height))
                    .or_else(|| instances.get(i).and_then(|inst| inst.viewport.as_ref()).map(|v| (v.width, v.height)))
                    .unwrap_or((0, 0));
                let (dest, uv) = compute_fit_rotated(p, sw, sh, slot.fit, slot.rotation);
                mon_panes.push((dest, uv, slot.z, slot.rotation));
            }
            w0.show_panes(mon_panes);
        }
        #[cfg(not(any(windows, unix)))]
        let _ = (target_m, shown, instances);
    }

    /// Current DXGI `Present()` sequence number for monitor `m`.
    pub fn present_seq(&self, m: usize) -> u64 {
        #[cfg(windows)]
        if let Some(gpu) = self.outputs.get(m).and_then(|o| o.as_ref()).and_then(|o| o.gpu.as_ref()) {
            return gpu.present_seq();
        }
        #[cfg(not(windows))]
        let _ = m;
        0
    }

    /// Blocks until monitor `m`'s GPU compositor has presented at least one
    /// frame past `after` (or until `timeout` elapses).
    pub fn wait_for_present_since(&self, m: usize, after: u64, timeout: std::time::Duration) {
        #[cfg(windows)]
        if let Some(gpu) = self.outputs.get(m).and_then(|o| o.as_ref()).and_then(|o| o.gpu.as_ref()) {
            gpu.wait_for_present(after, timeout);
        }
        #[cfg(not(windows))]
        let _ = (m, after, timeout);
    }

    /// Queues an `egui` overlay texture delta in-order on monitor `m` without waking the
    /// render thread (used by offscreen warm-up passes prior to `swap_underlay_to_overlay`).
    pub fn queue_overlay_delta(&mut self, m: usize, mut delta: eframe::egui::TexturesDelta) {
        #[cfg(windows)]
        {
            if let Some(gpu) = self.outputs.get(m).and_then(|o| o.as_ref()).and_then(|o| o.gpu.as_ref()) {
                gpu.queue_overlay_delta(std::mem::take(&mut delta));
                return;
            }
        }
        #[cfg(not(windows))]
        let _ = m;
        delta.clear();
    }

    /// Atomically swaps Layer 0 (launcher underlay) out and installs Layer 2 (overlay) plus
    /// `stage` on monitor `m` in a single `Present()` with zero empty/black frame.
    pub fn swap_underlay_to_overlay(
        &mut self,
        m: usize,
        layer: Option<super::gpu_egui::EguiLayer>,
        mut delta: eframe::egui::TexturesDelta,
        stage: Option<([u32; 2], [f32; 4])>,
    ) {
        #[cfg(windows)]
        {
            let mut delivered = false;
            for (idx, out) in self.outputs.iter_mut().enumerate() {
                let Some(w) = out.as_mut() else { continue };
                if idx == m {
                    let st = stage.map(|(src, dest_rect)| super::gpu::StageTransform { source_size: (src[0], src[1]), dest_rect });
                    w.apply_stage_local(st);
                    if let Some(gpu) = w.gpu.as_ref() {
                        let d = std::mem::take(&mut delta);
                        gpu.swap_underlay_to_overlay(layer.clone(), d, st);
                        delivered = true;
                    }
                } else if let Some(gpu) = w.gpu.as_ref() {
                    gpu.clear_overlay();
                }
            }
            if !delivered {
                delta.clear();
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (m, layer, stage);
            delta.clear();
        }
    }

    /// Clears GPU Layer 0 (underlay / launcher shell) and evicts its texture cache across
    /// all monitor outputs once Layer 2 (`ShellUi`) is live.
    #[allow(dead_code)]
    pub fn clear_underlay_and_evict(&self) {
        #[cfg(windows)]
        for out in self.outputs.iter().flatten() {
            if let Some(gpu) = out.gpu.as_ref() {
                gpu.clear_underlay_and_evict();
            }
        }
    }

    /// Clears GPU Layer 2 (overlay / Layout Studio) across all monitor outputs.
    pub fn clear_overlay_ui(&self) {
        #[cfg(windows)]
        for out in self.outputs.iter().flatten() {
            if let Some(gpu) = out.gpu.as_ref() {
                gpu.clear_overlay();
            }
        }
        #[cfg(unix)]
        for out in self.outputs.iter().flatten() {
            out.set_overlay_pixels(None);
        }
    }

    /// Sets premultiplied RGBA8 overlay pixels on monitor `m` (Linux Vulkan compositor).
    #[cfg(unix)]
    pub fn set_overlay_pixels(&self, m: usize, overlay: Option<Arc<super::vkblit::OverlayPixels>>) {
        for (idx, out) in self.outputs.iter().enumerate() {
            let Some(w) = out.as_ref() else { continue };
            if idx == m {
                w.set_overlay_pixels(overlay.clone());
            } else {
                w.set_overlay_pixels(None);
            }
        }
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
            if let Some(h) = self.outputs.get(m).and_then(Option::as_ref).and_then(|w| w.source_hwnd(i)) {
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
    pub fn gpu_wake_handle_for(&self, i: usize) -> Option<Arc<super::gpu::WakeHandle>> {
        let m = self.pane_monitor(i);
        self.outputs
            .get(m)
            .and_then(Option::as_ref)
            .or_else(|| self.outputs.first().and_then(Option::as_ref))
            .and_then(|w| w.gpu.as_ref())
            .map(super::gpu::Gpu::wake_handle)
    }

    /// Ref-counted Win32 event handle waking monitor 0's GPU compositor thread.
    #[cfg(windows)]
    #[allow(dead_code)]
    pub fn gpu_wake_handle(&self) -> Option<Arc<super::gpu::WakeHandle>> {
        self.gpu_wake_handle_for(0)
    }

    /// Where the player last clicked across any output: `(monitor_idx, client_x, client_y)`.
    pub fn take_click_with_monitor(&mut self) -> Option<(usize, i32, i32)> {
        #[cfg(windows)]
        for (m, w) in self.outputs.iter_mut().enumerate() {
            if let Some((x, y)) = w.as_mut().and_then(|w| w.take_click()) {
                return Some((m, x, y));
            }
        }
        #[cfg(unix)]
        for (m, w) in self.outputs.iter().enumerate() {
            if let Some((x, y)) = w.as_ref().and_then(|w| w.take_click()) {
                return Some((m, x, y));
            }
        }
        None
    }

    /// Where the player last clicked on monitor 0 (backward-compatible helper).
    #[allow(dead_code)]
    pub fn take_click(&mut self) -> Option<(i32, i32)> {
        self.take_click_with_monitor().map(|(_, x, y)| (x, y))
    }

    /// Picks up any output window's resize/move/DPI changes. Returns whether panes changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        #[cfg(windows)]
        for m in 0..self.outputs.len() {
            let resized = self.outputs[m].as_mut().and_then(|w| w.take_resized()).is_some();
            if resized
                && let Some(b) = self.outputs[m].as_ref().and_then(|w| w.client_bounds())
                && b != self.monitors[m]
            {
                self.monitors[m] = b;
                changed = true;
            }
        }
        #[cfg(unix)]
        for m in 0..self.outputs.len() {
            if let Some(b) = self.outputs[m].as_ref().filter(|w| w.take_resized()).map(|w| w.client_bounds())
                && b != self.monitors[m]
            {
                self.monitors[m] = b;
                changed = true;
            }
        }
        if changed {
            self.recompute();
        }
        changed
    }

    /// Keeps adopted game windows tucked behind their hosting compositor output, syncs
    /// minimize/restore across monitors, and refreshes aspect-fitted DWM thumbnails.
    pub fn maintain(&mut self, instances: &[InstanceConn], pending: &[u32]) {
        #[cfg(windows)]
        {
            let shown = self.display_panes();
            let any_visible = shown.iter().any(|p| p.width > 0 && p.height > 0);
            for m in 0..self.outputs.len() {
                if self.outputs[m].is_none() {
                    continue;
                }
                let waiting: Vec<PaneRect> = shown
                    .iter()
                    .enumerate()
                    .skip(instances.len())
                    .map(|(i, &p)| if pending.contains(&(i as u32)) && self.pane_monitor(i) == m { p } else { HIDDEN })
                    .collect();
                let bounds = self.monitors[m];
                let w = self.outputs[m].as_mut().expect("checked");
                if let Some(gpu) = &w.gpu {
                    gpu.set_session_any_visible(any_visible);
                }
                w.maintain(bounds, instances, &waiting);
            }
        }
        #[cfg(not(windows))]
        let _ = (instances, pending);
    }

    /// Forwards queued keyboard and mouse messages from any compositor output window to
    /// the focused pane (or switches focus to the clicked pane first on any monitor).
    pub fn forward_input(&mut self, focus: usize, forward_kb: bool, forward_mouse: bool, can_click_focus: &[bool], instances: &[InstanceConn]) -> Option<usize> {
        #[cfg(windows)]
        {
            let events = win::drain_input();
            if events.is_empty() {
                return None;
            }
            let panes = self.display_panes();
            let mons: Vec<usize> = (0..panes.len()).map(|i| self.pane_monitor(i)).collect();
            let mut cur_focus = focus;
            let mut switched = None;
            for ev in events {
                if let win::ForwardedInput::ReleaseAll = ev {
                    for w in self.outputs.iter_mut().flatten() {
                        w.release_all_pressed(cur_focus);
                    }
                    continue;
                }
                let hit_mon = match ev {
                    win::ForwardedInput::Mouse { monitor, .. } => Some(monitor),
                    _ => None,
                };
                if let win::ForwardedInput::Mouse { monitor, cx, cy, is_button_down: true, .. } = ev
                    && forward_mouse
                    && let Some(hit) = self.pane_at_on(monitor, cx, cy)
                    && hit < instances.len()
                    && !instances[hit].gone
                    && hit != cur_focus
                    && can_click_focus.get(hit).copied().unwrap_or(true)
                {
                    cur_focus = hit;
                    switched = Some(hit);
                    if let Some(w) = self.outputs.get(monitor).and_then(Option::as_ref) {
                        if let Some(h) = w.source_hwnd(hit) {
                            win::notify_active(h as u64);
                        }
                    }
                }
                if let Some(held) = win::released(&ev) {
                    let mut handled = false;
                    for (m, w) in self.outputs.iter_mut().enumerate() {
                        let Some(w) = w.as_mut() else { continue };
                        if w.has_pressed(held) {
                            let is_focus_out = mons.get(cur_focus).copied().unwrap_or(0) == m && hit_mon.is_none_or(|hm| hm == m);
                            w.handle_release(ev, held, cur_focus, is_focus_out, forward_kb, forward_mouse, instances);
                            handled = true;
                            break;
                        }
                    }
                    if handled {
                        continue;
                    }
                }
                let target_mon = mons.get(cur_focus).copied().unwrap_or(0);
                if let Some(hm) = hit_mon
                    && hm != target_mon
                {
                    continue;
                }
                let allow = match ev {
                    win::ForwardedInput::Key { .. } => forward_kb,
                    win::ForwardedInput::Mouse { .. } => forward_mouse,
                    win::ForwardedInput::ReleaseAll => false,
                };
                if allow
                    && let Some(w) = self.outputs.get_mut(target_mon).and_then(Option::as_mut)
                {
                    w.forward_event(ev, cur_focus, instances);
                }
            }
            return switched;
        }
        #[cfg(not(windows))]
        {
            let _ = (focus, forward_kb, forward_mouse, can_click_focus, instances);
            None
        }
    }

    /// Puts the real pointer in the middle of pane `i` (on its hosting monitor) when it's elsewhere.
    pub fn pointer_into(&self, i: usize) -> bool {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                return w.pointer_into(i);
            }
        }
        let _ = i;
        false
    }

    pub fn cursor_screen(&self, i: usize) -> Option<(i32, i32)> {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                return w.cursor_for(i);
            }
        }
        let _ = i;
        None
    }

    /// Physical screen rect and UV crop of pane `i`'s drawn frames on its hosting monitor.
    pub fn pane_projection(&self, i: usize, live_os: bool, front: bool) -> peerparty_protocol::input_shm::PaneProjection {
        #[cfg(windows)]
        {
            let m = self.pane_monitor(i);
            if let Some(w) = self.outputs.get(m).and_then(Option::as_ref) {
                return w.pane_projection(i, live_os, front);
            }
        }
        let _ = (i, live_os, front);
        peerparty_protocol::input_shm::PaneProjection::default()
    }

    /// Whether any output received `WM_APP_CURSOR` since the last look.
    pub fn take_cursor_dirty(&self) -> bool {
        #[cfg(windows)]
        {
            let mut dirty = false;
            for w in self.outputs.iter().flatten() {
                if w.take_cursor_dirty() {
                    dirty = true;
                }
            }
            return dirty;
        }
        #[cfg(not(windows))]
        false
    }

    /// Keeps the real mouse inside pane `confine`'s frames (on its hosting monitor), and
    /// updates hardware pointer state across all active outputs.
    #[allow(clippy::too_many_arguments)]
    pub fn update_pointer(
        &mut self,
        focus: usize,
        confine: Option<usize>,
        clip_norm: Option<[f32; 4]>,
        overlay_owns: bool,
        game_hide: bool,
        idle_hide: bool,
        shape: u64,
        shape_gen: u32,
        cursor_bmp: Option<&peerparty_protocol::input_shm::CursorBitmapSlot>,
    ) -> bool {
        #[cfg(windows)]
        {
            let fm = self.pane_monitor(focus);
            for (m, w) in self.outputs.iter_mut().enumerate() {
                if m != fm
                    && let Some(w) = w.as_mut()
                {
                    w.clear_focused_dest();
                }
            }
            let confine_here = confine.filter(|&c| self.pane_monitor(c) == fm);
            if let Some(w) = self.outputs.get_mut(fm).and_then(Option::as_mut) {
                return w.update_pointer(focus, confine_here, clip_norm, overlay_owns, game_hide, idle_hide, shape, shape_gen, cursor_bmp);
            }
        }
        let _ = (focus, confine, clip_norm, overlay_owns, game_hide, idle_hide, shape, shape_gen, cursor_bmp);
        false
    }

    /// Sets (or clears) the native OS hardware cursor shape used while the Unified Shell
    /// overlay is active on monitor 0.
    pub fn set_shell_cursor(&mut self, icon: Option<eframe::egui::CursorIcon>) {
        #[cfg(windows)]
        if let Some(w) = self.outputs.first_mut().and_then(Option::as_mut) {
            w.set_shell_cursor(icon);
        }
        #[cfg(not(windows))]
        let _ = icon;
    }

    /// Whether the pointer hid (true) or showed (false) for idle/motion since the last look.
    pub fn take_pointer_change(&mut self) -> Option<(bool, u64)> {
        #[cfg(windows)]
        if let Some(w) = self.outputs.first_mut().and_then(Option::as_mut) {
            return w.take_pointer_change();
        }
        None
    }

    /// Notifies copy `i`'s window that it is active/focused without stealing Win32 foreground.
    pub fn activate_pane(&self, i: usize, instances: &[InstanceConn]) {
        #[cfg(windows)]
        if let Some(inst) = instances.get(i).filter(|inst| !inst.gone) {
            let h = inst.best_hwnd();
            if h != 0 {
                win::notify_active(h);
            }
        }
        #[cfg(not(windows))]
        let _ = (i, instances);
    }

    /// Whether the user asked to close ANY compositor window (Alt+F4 or taskbar Close).
    pub fn take_close_requested(&mut self) -> bool {
        #[cfg(windows)]
        for w in self.outputs.iter_mut().flatten() {
            if w.take_close_requested() {
                return true;
            }
        }
        #[cfg(unix)]
        for w in self.outputs.iter().flatten() {
            if w.take_close_requested() {
                return true;
            }
        }
        false
    }

    /// Asks each running copy to close as its close button would.
    pub fn close_instances(&self, instances: &[InstanceConn], why: &str) {
        for (i, inst) in instances.iter().enumerate().filter(|(_, inst)| !inst.gone) {
            let known = inst.best_hwnd();
            let asked = match inst.stop.as_ref() {
                Some(s) => s.ask(known),
                None => {
                    #[cfg(windows)]
                    win::post_close(known);
                    usize::from(known != 0)
                }
            };
            crate::launch::note(inst.pid, &format!("session: closing ({why}): player {}'s game was asked to close ({asked} window(s))", i + 1));
        }
    }

    /// Ends every copy still running, all of its programs, `why` said in its log.
    pub fn terminate_instances(&self, instances: &[InstanceConn], why: &str) {
        for (i, inst) in instances.iter().enumerate().filter(|(_, inst)| !inst.gone) {
            crate::launch::note(inst.pid, &format!("session: player {}'s game is ended ({why})", i + 1));
            eprintln!("peerparty: session: player {}'s game is ended ({why})", i + 1);
            match inst.stop.as_ref() {
                Some(s) => s.force(),
                None => {
                    #[cfg(windows)]
                    win::terminate(inst.pid);
                }
            }
        }
    }

    /// Each copy's spec as its pane and hosting monitor say: virtual-desktop position,
    /// virtual screen size, hosting monitor DPI, and focus spoofing. Also moves adopted
    /// windows and cached GPU surfaces seamlessly whenever a copy switches monitors.
    pub fn sync_instances(&mut self, instances: &mut [InstanceConn]) -> usize {
        if instances.len() > self.count {
            self.set_count(instances.len());
        }
        self.sync_outputs();
        let many = self.count > 1 || instances.len() > 1;
        let mut told = 0;
        let mut layout_sizes: Vec<PaneRect> = Vec::with_capacity(instances.len());
        let mut target_mons: Vec<usize> = Vec::with_capacity(instances.len());
        for (i, inst) in instances.iter_mut().enumerate() {
            let mon = self.pane_monitor(i);
            target_mons.push(mon);
            let mb = self.monitor_bounds(mon);
            let Some(pane) = self.screen_pane(i) else {
                layout_sizes.push(HIDDEN);
                continue;
            };
            let (vw, vh) = self.virtual_size(i).unwrap_or((pane.width, pane.height));
            let told_pane = PaneRect { x: pane.x, y: pane.y, width: vw, height: vh };
            layout_sizes.push(PaneRect { x: pane.x.saturating_sub(mb.x), y: pane.y.saturating_sub(mb.y), width: vw, height: vh });
            let mut spec = inst.spec.clone();
            spec.pane = Some(told_pane);
            spec.virtual_width = Some(vw);
            spec.virtual_height = Some(vh);
            spec.dpi = Some(mb.dpi);
            spec.focus_spoof = many;
            if spec != inst.spec {
                inst.spec = spec;
                if !inst.gone {
                    inst.send_instance();
                    told += 1;
                }
            }
        }
        if self.pane_owner.len() < instances.len() {
            self.pane_owner.resize(instances.len(), None);
        }
        let shown = self.display_panes();
        let any_visible = shown.iter().any(|p| p.width > 0 && p.height > 0);
        #[cfg(windows)]
        {
            let slot_meta: Vec<(PaneFit, u8, u8)> = self.slots.iter().map(|s| (s.fit, s.z, s.rotation)).collect();
            for (i, &mon) in target_mons.iter().enumerate() {
                if let Some(prev) = self.pane_owner[i]
                    && prev != mon
                {
                    if let Some(old_w) = self.outputs.get_mut(prev).and_then(Option::as_mut) {
                        old_w.release_pane(i);
                    }
                    if let Some(new_w) = self.outputs.get_mut(mon).and_then(Option::as_mut) {
                        if let Some((ring, surf)) = self.cached_surfaces.get(i).cloned() {
                            new_w.set_surface(i, surf, ring);
                        }
                        new_w.set_pane_toast(i, self.pane_toasts.get(i).cloned().flatten());
                    }
                }
                self.pane_owner[i] = Some(mon);
            }
            for m in 0..self.outputs.len() {
                let Some(w) = self.outputs[m].as_mut() else { continue };
                let bounds = self.monitors[m];
                if let Some(gpu) = &w.gpu {
                    gpu.set_session_any_visible(any_visible);
                }
                let previewing_other = m == 0 && self.stage_monitor.is_some_and(|sm| sm != 0);
                let display_mon = if previewing_other { self.stage_monitor.unwrap() } else { m };
                for (i, inst) in instances.iter().enumerate() {
                    let on_this = target_mons.get(i).copied().unwrap_or(0) == m;
                    let on_display = target_mons.get(i).copied().unwrap_or(0) == display_mon;
                    let source = if on_this && !inst.gone { inst.best_hwnd() } else { 0 };
                    let layout_pane = if on_this { layout_sizes.get(i).copied().unwrap_or(HIDDEN) } else { HIDDEN };
                    let display_pane = if on_display { shown.get(i).copied().unwrap_or(HIDDEN) } else { HIDDEN };
                    let (fit, z, rot) = slot_meta.get(i).copied().unwrap_or((PaneFit::Fit, 0, 0));
                    let vp = inst.viewport.as_ref().map(|v| (v.width, v.height));
                    if previewing_other {
                        let (ring, surf) = if on_display && !inst.gone {
                            self.cached_surfaces.get(i).cloned().unwrap_or((None, None))
                        } else {
                            (None, None)
                        };
                        w.set_surface(i, surf, ring);
                        let toast = if on_display && !inst.gone { self.pane_toasts.get(i).cloned().flatten() } else { None };
                        w.set_pane_toast(i, toast);
                        w.preview_pane(i, display_pane, fit, z, rot, vp);
                    } else {
                        let toast = if on_this && !inst.gone { self.pane_toasts.get(i).cloned().flatten() } else { None };
                        w.set_pane_toast(i, toast);
                        w.show(i, source, layout_pane, display_pane, fit, z, rot, bounds, vp);
                        if inst.gone {
                            w.set_surface(i, None, None);
                        }
                    }
                }
                w.push_panes();
            }
        }
        #[cfg(unix)]
        {
            let _ = any_visible;
            let slot_meta: Vec<(PaneFit, u8, u8)> = self.slots.iter().map(|s| (s.fit, s.z, s.rotation)).collect();
            for (i, &mon) in target_mons.iter().enumerate() {
                if let Some(prev) = self.pane_owner[i]
                    && prev != mon
                {
                    if let Some(old_w) = self.outputs.get_mut(prev).and_then(Option::as_mut) {
                        old_w.set_pixels(i, None, None);
                    }
                    if let Some((ring, frames)) = self.cached_pixels.get(i).cloned()
                        && let Some(new_w) = self.outputs.get_mut(mon).and_then(Option::as_mut)
                    {
                        new_w.set_pixels(i, frames, ring);
                    }
                }
                self.pane_owner[i] = Some(mon);
            }
            for m in 0..self.outputs.len() {
                let Some(w) = self.outputs[m].as_mut() else { continue };
                let display_mon = if m == 0 { self.stage_monitor.unwrap_or(0) } else { m };
                let mon_panes: Vec<(PaneRect, [f32; 4], u8, u8)> = shown
                    .iter()
                    .enumerate()
                    .map(|(i, &p)| {
                        let (fit, z, rot) = slot_meta.get(i).copied().unwrap_or((PaneFit::Fit, 0, 0));
                        if target_mons.get(i).copied().unwrap_or(0) != display_mon {
                            return (HIDDEN, [0.0, 0.0, 1.0, 1.0], z, rot);
                        }
                        let (sw, sh) = self
                            .cached_pixels
                            .get(i)
                            .and_then(|(_, f)| f.as_ref())
                            .map(|f| (f.width, f.height))
                            .or_else(|| instances.get(i).and_then(|inst| inst.viewport.as_ref()).map(|v| (v.width, v.height)))
                            .unwrap_or((0, 0));
                        let (dest, uv) = compute_fit_rotated(p, sw, sh, fit, rot);
                        (dest, uv, z, rot)
                    })
                    .collect();
                for (i, inst) in instances.iter().enumerate() {
                    if inst.gone {
                        w.set_pixels(i, None, None);
                    }
                }
                w.show_panes(mon_panes);
            }
        }
        told
    }

}

/// True when a DWM fallback thumbnail should be visible. DWM thumbnails are only allowed
/// when explicitly selected (`PEERPARTY_COMPOSITOR=dwm`) or after GPU capture fails for
/// that pane, and are suppressed whenever `stage_transform` is active (zoomed-out shell)
/// because DWM thumbnails composite above DirectComposition (`IDCompositionTarget`).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn dwm_thumbnail_visible(allow_dwm: bool, stage_active: bool, dest: PaneRect) -> bool {
    allow_dwm && !stage_active && dest.width > 0 && dest.height > 0
}

#[cfg(windows)]
pub(crate) mod win {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use peerparty_protocol::input_shm::{POINTER_COMPOSITOR_FRONT, POINTER_LIVE_OS, PaneProjection, WM_APP_CURSOR};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Graphics::Gdi::{BLACK_BRUSH, ClientToScreen, GetStockObject, HBRUSH, ScreenToClient};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_F4};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    use super::super::gpu::{FULL_UV, Gpu, PaneDraw, RingBlock, SharedSurface};
    use super::{InstanceConn, MonitorBounds, PaneFit, PaneRect, compute_fit_rotated, effective_source_size, map_point_to_source_uv_rotated};
    use std::sync::Arc;

    type Thumbnail = isize;

    /// `DWM_THUMBNAIL_PROPERTIES` (`dwmapi.h` wraps all structs in `#include <pshpack1.h>`).
    #[repr(C, packed(1))]
    struct ThumbnailProperties {
        flags: u32,
        destination: RECT,
        source: RECT,
        opacity: u8,
        visible: BOOL,
        client_area_only: BOOL,
    }

    const DWM_TNP_RECTDESTINATION: u32 = 0x1;
    const DWM_TNP_OPACITY: u32 = 0x4;
    const DWM_TNP_VISIBLE: u32 = 0x8;
    const DWM_TNP_SOURCECLIENTAREAONLY: u32 = 0x10;

    /// Borderless fullscreen style for the compositor window: zero non-client border.
    pub(crate) const COMPOSITOR_STYLE: u32 = WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;

    /// Chrome flags stripped from contained split-screen game windows.
    const GAME_CHROME: u32 = WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME | WS_MAXIMIZEBOX | WS_MINIMIZEBOX | WS_SYSMENU;

    /// dwmapi.dll's thumbnail calls, from System32 only (see `only_system_dlls` in
    /// main.rs): looked up when the first window is made.
    struct Dwm {
        register: unsafe extern "system" fn(HWND, HWND, *mut Thumbnail) -> i32,
        unregister: unsafe extern "system" fn(Thumbnail) -> i32,
        update: unsafe extern "system" fn(Thumbnail, *const ThumbnailProperties) -> i32,
        query_size: Option<unsafe extern "system" fn(Thumbnail, *mut SIZE) -> i32>,
    }

    fn dwm() -> Option<&'static Dwm> {
        static DWM: OnceLock<Option<Dwm>> = OnceLock::new();
        DWM.get_or_init(|| {
            let name: Vec<u16> = "dwmapi.dll".encode_utf16().chain(Some(0)).collect();
            let m = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
            if m.is_null() {
                return None;
            }
            let get = |f: &std::ffi::CStr| unsafe { GetProcAddress(m, f.as_ptr().cast()) };
            let (r, u, p) = (get(c"DwmRegisterThumbnail")?, get(c"DwmUnregisterThumbnail")?, get(c"DwmUpdateThumbnailProperties")?);
            let q = get(c"DwmQueryThumbnailSourceSize");
            // SAFETY: dwmapi's exports have these signatures (dwmapi.h).
            unsafe {
                Some(Dwm {
                    register: std::mem::transmute(r),
                    unregister: std::mem::transmute(u),
                    update: std::mem::transmute(p),
                    query_size: q.map(|f| std::mem::transmute(f)),
                })
            }
        })
        .as_ref()
    }

    /// Ends process `pid` with exit code 1 (ended, not finished).
    pub(super) fn terminate(pid: u32) {
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
        if pid == 0 {
            return;
        }
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !h.is_null() {
                TerminateProcess(h, 1);
                windows_sys::Win32::Foundation::CloseHandle(h);
            }
        }
    }

    pub(super) fn post_close(hwnd: u64) {
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
        }
    }

    /// Tells a contained game window that it is active/focused without stealing Win32
    /// foreground from the compositor window.
    pub(super) fn notify_active(hwnd: u64) {
        if hwnd == 0 {
            return;
        }
        let h = hwnd as HWND;
        unsafe {
            PostMessageW(h, WM_ACTIVATEAPP, 1, 0);
            PostMessageW(h, WM_ACTIVATE, 1, 0);
            PostMessageW(h, WM_SETFOCUS, 0, 0);
        }
    }

    #[derive(Clone, Copy)]
    pub(super) enum ForwardedInput {
        Mouse { monitor: usize, msg: u32, w: WPARAM, cx: i32, cy: i32, is_wheel: bool, is_button_down: bool },
        Key { msg: u32, w: WPARAM, l: LPARAM },
        /// The session's window lost the keyboard (Alt+Tab, a menu, a dialog): what's
        /// down in the games is let go, as its releases go elsewhere now.
        ReleaseAll,
    }

    /// The message that lets `held` go, for a game window it went down in with `lp`.
    fn release_of(held: Held, lp: LPARAM) -> (u32, WPARAM, LPARAM) {
        match held {
            // A key's release: the previous state and transition bits set.
            Held::Key(vk) => (WM_KEYUP, vk, lp | 0xC000_0000u32 as i32 as LPARAM | peerparty_protocol::session::FORWARDED_KEY),
            Held::Button(msg, x) => (msg, (x as WPARAM) << 16, lp),
        }
    }

    /// Whether client point `(x, y)` is on the frames drawn in `dest` (not in the bars
    /// beside them, or an empty grid cell).
    fn on_frames(dest: PaneRect, x: i32, y: i32) -> bool {
        x >= dest.x && y >= dest.y && i64::from(x) < i64::from(dest.x) + i64::from(dest.width) && i64::from(y) < i64::from(dest.y) + i64::from(dest.height)
    }

    /// Runs `f` with this thread's DPI awareness the game window `h`'s own, so window
    /// coordinates come out as the game counts them: a game that isn't DPI aware works
    /// in scaled pixels, and a mouse message or cursor position in real ones would land
    /// off where the player pointed.
    fn in_dpi_of<T>(h: HWND, f: impl FnOnce() -> T) -> T {
        use windows_sys::Win32::UI::HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext};
        let ctx = unsafe { GetWindowDpiAwarenessContext(h) };
        if ctx.is_null() {
            return f();
        }
        let was = unsafe { SetThreadDpiAwarenessContext(ctx) };
        let out = f();
        if !was.is_null() {
            unsafe { SetThreadDpiAwarenessContext(was) };
        }
        out
    }

    /// Per-window state attached to each compositor HWND via `GWLP_USERDATA` (or borrowed
    /// in `shell_win::ShellState` for the persistent primary window), eliminating
    /// single-window globals so multiple monitor outputs coexist cleanly.
    pub(crate) struct WindowData {
        monitor: usize,
        resized: AtomicBool,
        close_requested: AtomicBool,
        click: AtomicU64,
        cursor_dirty: AtomicBool,
        focused_dest: [AtomicI32; 4],
        last_move: AtomicU64,
        stage_active: AtomicBool,
        labels: Mutex<Vec<(usize, PaneRect, String)>>,
    }

    impl WindowData {
        pub(crate) fn new(monitor: usize) -> WindowData {
            WindowData {
                monitor,
                resized: AtomicBool::new(false),
                close_requested: AtomicBool::new(false),
                click: AtomicU64::new(NO_CLICK),
                cursor_dirty: AtomicBool::new(false),
                focused_dest: [const { AtomicI32::new(0) }; 4],
                last_move: AtomicU64::new(NO_CLICK),
                stage_active: AtomicBool::new(false),
                labels: Mutex::new(Vec::new()),
            }
        }
    }

    fn window_data<'a>(h: HWND) -> Option<&'a WindowData> {
        let p = unsafe { GetWindowLongPtrW(h, GWLP_USERDATA) } as *const WindowData;
        (!p.is_null()).then(|| unsafe { &*p })
    }

    /// Registry of active PeerParty compositor HWNDs so switching focus between Monitor 1
    /// and Monitor 2's compositor windows never emits `ReleaseAll`.
    fn compositor_hwnds() -> &'static Mutex<Vec<usize>> {
        static HWNDS: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();
        HWNDS.get_or_init(|| Mutex::new(Vec::new()))
    }

    fn is_peer_compositor(hwnd: usize) -> bool {
        hwnd != 0 && compositor_hwnds().lock().is_ok_and(|list| list.contains(&hwnd))
    }

    /// The focused game hid its cursor (`ShowCursor < 0`, `SetCursor(NULL)`, or
    /// recentering): hidden over the focused pane's drawn frames (other panes still get
    /// the normal arrow unless confined).
    static HIDE_POINTER: AtomicBool = AtomicBool::new(false);
    /// The overlay or Layout Studio owns the cursor (draws its own): hidden everywhere.
    static OVERLAY_OWNS_POINTER: AtomicBool = AtomicBool::new(false);
    /// The mouse sat idle while controllers play (or KBM off): hidden everywhere until moved.
    static IDLE_HIDE_POINTER: AtomicBool = AtomicBool::new(false);
    /// The real mouse is currently confined (`ClipCursor`) to the focused pane.
    static CONFINED_POINTER: AtomicBool = AtomicBool::new(false);
    /// The game itself hid the cursor (or the overlay owns it), so moving the mouse doesn't unhide it.
    static FORCE_HIDE_POINTER: AtomicBool = AtomicBool::new(false);
    /// When the mouse last moved or clicked over any session window (`mono_ms`; 0: never).
    static LAST_MOUSE_MS: AtomicU64 = AtomicU64::new(0);
    /// How long the mouse sits still before auto-hiding in controller/idle mode.
    const IDLE_HIDE_MS: u64 = 1500;
    /// Moves left out as not moving, since the pointer last showed or hid.
    static STILL_MOVES: AtomicU64 = AtomicU64::new(0);
    /// The pointer hid (1) or showed (2) for the mouse sitting idle or moving, since the
    /// last look (0: no change).
    static POINTER_CHANGED: AtomicU8 = AtomicU8::new(0);
    /// The cursor the focused pane's game set (`update_pointer`'s `shape`), copied for
    /// this window (`CopyIcon`; 0: the arrow), and the `(handle, shape_gen)` it came from.
    static GAME_CURSOR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static GAME_CURSOR_FROM: AtomicU64 = AtomicU64::new(0);
    static GAME_CURSOR_GEN: AtomicU32 = AtomicU32::new(0);
    /// Active native OS hardware cursor shape while the Unified Shell overlay is visible
    /// (0 = inactive, 1 = Arrow, 2 = Hand, 3 = SizeAll/Grabbing, 4 = IBeam, 5 = SizeWE,
    /// 6 = SizeNS, 7 = SizeNWSE, 8 = SizeNESW, 9 = Crosshair).
    static SHELL_CURSOR: AtomicU8 = AtomicU8::new(0);

    fn shell_cursor_code(icon: Option<eframe::egui::CursorIcon>) -> u8 {
        use eframe::egui::CursorIcon;
        match icon {
            None => 0,
            Some(CursorIcon::PointingHand | CursorIcon::Grab) => 2,
            Some(CursorIcon::Grabbing | CursorIcon::Move) => 3,
            Some(CursorIcon::Text) => 4,
            Some(CursorIcon::ResizeHorizontal | CursorIcon::ResizeEast | CursorIcon::ResizeWest | CursorIcon::ResizeColumn) => 5,
            Some(CursorIcon::ResizeVertical | CursorIcon::ResizeNorth | CursorIcon::ResizeSouth | CursorIcon::ResizeRow) => 6,
            Some(CursorIcon::ResizeNwSe | CursorIcon::ResizeNorthWest | CursorIcon::ResizeSouthEast) => 7,
            Some(CursorIcon::ResizeNeSw | CursorIcon::ResizeNorthEast | CursorIcon::ResizeSouthWest) => 8,
            Some(CursorIcon::Crosshair) => 9,
            Some(_) => 1,
        }
    }

    fn shell_cursor_handle(code: u8) -> HCURSOR {
        let id = match code {
            2 => IDC_HAND,
            3 => IDC_SIZEALL,
            4 => IDC_IBEAM,
            5 => IDC_SIZEWE,
            6 => IDC_SIZENS,
            7 => IDC_SIZENWSE,
            8 => IDC_SIZENESW,
            9 => IDC_CROSS,
            _ => IDC_ARROW,
        };
        unsafe { LoadCursorW(std::ptr::null_mut(), id) }
    }

    /// The pointer over the focused pane when visible: the game's cursor, else the arrow.
    fn shown_cursor() -> HCURSOR {
        match GAME_CURSOR.load(Ordering::Relaxed) {
            0 => unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
            c => c as HCURSOR,
        }
    }

    fn arrow_cursor() -> HCURSOR {
        unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) }
    }

    /// Whether the real pointer is currently over `hwnd`'s focused pane frames (or confined).
    fn pointer_over_focused(hwnd: HWND, wd: Option<&WindowData>) -> bool {
        let Some(d) = wd else { return false };
        let (x, y, w, h) = (
            d.focused_dest[0].load(Ordering::Relaxed),
            d.focused_dest[1].load(Ordering::Relaxed),
            d.focused_dest[2].load(Ordering::Relaxed),
            d.focused_dest[3].load(Ordering::Relaxed),
        );
        if w <= 0 || h <= 0 {
            return false;
        }
        if CONFINED_POINTER.load(Ordering::Relaxed) {
            return true;
        }
        let mut pt = POINT { x: 0, y: 0 };
        unsafe {
            GetCursorPos(&mut pt);
            ScreenToClient(hwnd, &mut pt);
        }
        on_frames(PaneRect { x, y, width: w as u32, height: h as u32 }, pt.x, pt.y)
    }

    /// The cursor to show over `hwnd`'s client area right now: hidden for overlay/idle,
    /// focused game's cursor/hide state over its drawn frames, and the standard arrow
    /// over other panes or letterbox bars.
    pub(crate) fn desired_cursor_at(hwnd: HWND, wd: Option<&WindowData>) -> HCURSOR {
        if OVERLAY_OWNS_POINTER.load(Ordering::Relaxed) {
            return std::ptr::null_mut();
        }
        let sc = SHELL_CURSOR.load(Ordering::Relaxed);
        if sc != 0 {
            return shell_cursor_handle(sc);
        }
        if IDLE_HIDE_POINTER.load(Ordering::Relaxed) {
            return std::ptr::null_mut();
        }
        if pointer_over_focused(hwnd, wd) {
            if HIDE_POINTER.load(Ordering::Relaxed) { std::ptr::null_mut() } else { shown_cursor() }
        } else {
            arrow_cursor()
        }
    }

    /// Reconstructs a native 32-bit BGRA Win32 `HCURSOR` in the compositor process from
    /// the hook's in-process captured `CursorBitmapSlot` (fallback whenever cross-process
    /// `CopyIcon` fails on custom game cursors).
    fn cursor_from_bitmap(slot: &peerparty_protocol::input_shm::CursorBitmapSlot) -> usize {
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};

        let mut pixels = Vec::new();
        let Some(meta) = slot.read_into(&mut pixels) else { return 0 };
        let (w, h) = (meta.width as i32, meta.height as i32);
        let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down DIB matching `CursorBitmapSlot`
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..unsafe { std::mem::zeroed() }
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = unsafe { CreateDIBSection(std::ptr::null_mut(), &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0) };
        if color.is_null() || bits.is_null() {
            if !color.is_null() {
                unsafe { DeleteObject(color) };
            }
            return 0;
        }
        unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len()) };
        // All-zero 1-bit mask lets Windows use the 32-bit DIB's alpha channel directly.
        let mask_stride = (((w as usize + 15) / 16) * 2).max(2);
        let mask_bytes = vec![0u8; mask_stride * h as usize];
        let mask = unsafe { CreateBitmap(w, h, 1, 1, mask_bytes.as_ptr().cast()) };
        if mask.is_null() {
            unsafe { DeleteObject(color) };
            return 0;
        }
        let info = ICONINFO {
            fIcon: 0, // cursor
            xHotspot: meta.hotspot_x.clamp(0, w - 1) as u32,
            yHotspot: meta.hotspot_y.clamp(0, h - 1) as u32,
            hbmMask: mask,
            hbmColor: color,
        };
        let hcur = unsafe { CreateIconIndirect(&info) } as usize;
        unsafe {
            DeleteObject(mask);
            DeleteObject(color);
        }
        hcur
    }

    /// Takes the game's cursor `(shape, shape_gen)` (`shape == 0`: none to take, the arrow
    /// then). Falls back to reconstructing a native `HCURSOR` from `cursor_bmp` whenever
    /// cross-process `CopyIcon` fails on custom cursors. Returns the replaced copy to destroy.
    fn take_game_cursor(shape: u64, shape_gen: u32, cursor_bmp: Option<&peerparty_protocol::input_shm::CursorBitmapSlot>) -> Option<usize> {
        let prev_shape = GAME_CURSOR_FROM.load(Ordering::Relaxed);
        let prev_gen = GAME_CURSOR_GEN.load(Ordering::Relaxed);
        if prev_shape == shape && prev_gen == shape_gen {
            return None;
        }
        GAME_CURSOR_FROM.store(shape, Ordering::Relaxed);
        GAME_CURSOR_GEN.store(shape_gen, Ordering::Relaxed);
        let mut copy = if shape == 0 { 0 } else { (unsafe { CopyIcon(shape as usize as HICON) }) as usize };
        if shape != 0 && copy == 0 {
            let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            if let Some(slot) = cursor_bmp {
                copy = cursor_from_bitmap(slot);
            }
            if copy != 0 {
                static TOLD_BMP: AtomicBool = AtomicBool::new(false);
                if !TOLD_BMP.swap(true, Ordering::Relaxed) {
                    eprintln!("peerparty: session: cross-process CopyIcon failed (error {err}); rebuilt hardware cursor from SHM bitmap");
                }
            } else {
                eprintln!("peerparty: session: the game's cursor 0x{shape:x} couldn't be copied (error {err}): the pointer stays the arrow");
            }
        }
        Some(GAME_CURSOR.swap(copy, Ordering::Relaxed))
    }

    fn drop_game_cursor(old: usize) {
        if old != 0 {
            unsafe { DestroyIcon(old as HICON) };
        }
    }

    /// Whether a mouse move to client `(x, y)` moved it.
    pub(super) fn moved(last: &AtomicU64, x: i32, y: i32) -> bool {
        last.swap(pack(x, y), Ordering::Relaxed) != pack(x, y)
    }

    fn mono_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
    }

    fn mouse_idle() -> bool {
        let last = LAST_MOUSE_MS.load(Ordering::Relaxed);
        last == 0 || mono_ms().saturating_sub(last) >= IDLE_HIDE_MS
    }

    /// A key or mouse button down in a game window, until it's let go.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Held {
        Key(usize),
        /// A mouse button, by the message that lets it go (and which X button).
        Button(u32, u16),
    }

    /// The mouse button a message is about, by the message that lets it go.
    fn button(msg: u32, w: WPARAM) -> Option<Held> {
        let x = ((w >> 16) & 0xffff) as u16;
        match msg {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP => Some(Held::Button(WM_LBUTTONUP, 0)),
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP => Some(Held::Button(WM_RBUTTONUP, 0)),
            WM_MBUTTONDOWN | WM_MBUTTONUP => Some(Held::Button(WM_MBUTTONUP, 0)),
            WM_XBUTTONDOWN | WM_XBUTTONUP => Some(Held::Button(WM_XBUTTONUP, x)),
            _ => None,
        }
    }

    /// What `ev` presses, if anything.
    fn pressed(ev: &ForwardedInput) -> Option<Held> {
        match *ev {
            ForwardedInput::Key { msg: WM_KEYDOWN | WM_SYSKEYDOWN, w, .. } => Some(Held::Key(w)),
            ForwardedInput::Mouse { msg, w, is_button_down: true, .. } => button(msg, w),
            ForwardedInput::Mouse { msg: msg @ (WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK), w, .. } => button(msg, w),
            _ => None,
        }
    }

    /// What `ev` lets go, if anything.
    pub(super) fn released(ev: &ForwardedInput) -> Option<Held> {
        match *ev {
            ForwardedInput::Key { msg: WM_KEYUP | WM_SYSKEYUP, w, .. } => Some(Held::Key(w)),
            ForwardedInput::Mouse { msg: msg @ (WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP), w, .. } => button(msg, w),
            _ => None,
        }
    }

    fn input_queue() -> &'static Mutex<Vec<ForwardedInput>> {
        static Q: OnceLock<Mutex<Vec<ForwardedInput>>> = OnceLock::new();
        Q.get_or_init(|| Mutex::new(Vec::new()))
    }

    fn push_input(ev: ForwardedInput) {
        if let Ok(mut q) = input_queue().lock()
            && q.len() < 256
        {
            q.push(ev);
        }
    }

    /// Drains and coalesces back-to-back `WM_MOUSEMOVE` events from all compositor outputs.
    pub(super) fn drain_input() -> Vec<ForwardedInput> {
        let events: Vec<ForwardedInput> = match input_queue().lock() {
            Ok(mut q) => std::mem::take(&mut *q),
            Err(_) => return Vec::new(),
        };
        if events.is_empty() {
            return events;
        }
        let mut coalesced: Vec<ForwardedInput> = Vec::with_capacity(events.len());
        for ev in events {
            if let (
                Some(ForwardedInput::Mouse { monitor: pm, msg: prev_msg, w: prev_w, .. }),
                ForwardedInput::Mouse { monitor, msg: WM_MOUSEMOVE, w, .. },
            ) = (coalesced.last_mut(), ev)
                && *pm == monitor
                && *prev_msg == WM_MOUSEMOVE
                && *prev_w == w
            {
                *coalesced.last_mut().unwrap() = ev;
                continue;
            }
            coalesced.push(ev);
        }
        coalesced
    }

    const NO_CLICK: u64 = u64::MAX;

    /// A click's position packed into `CLICK`, and back.
    pub(super) fn pack(x: i32, y: i32) -> u64 {
        u64::from(x as u32) | u64::from(y as u32) << 32
    }

    pub(super) fn unpack(v: u64) -> Option<(i32, i32)> {
        (v != NO_CLICK).then_some((v as u32 as i32, (v >> 32) as u32 as i32))
    }

    fn is_session_chord(vk: usize) -> bool {
        crate::host::ctrl_alt(|k| unsafe { GetKeyState(k) } < 0)
            && matches!(vk as u32, 0x45 | 0x4C | 0x5A | 0x30..=0x39 | 0x60..=0x69 | 0xDB | 0xDD)
    }

    unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { handle_session_msg(h, m, w, l, window_data(h)) }
    }

    /// Handles a compositor session Win32 message for either a standalone `HostWindow` or
    /// the persistent `shell_win` HWND while in `ShellMode::Session`.
    pub(crate) unsafe fn handle_session_msg(h: HWND, m: u32, w: WPARAM, l: LPARAM, wd: Option<&WindowData>) -> LRESULT {
        match m {
            WM_SIZE => {
                if w != SIZE_MINIMIZED as usize
                    && let Some(d) = wd
                {
                    d.resized.store(true, Ordering::Release);
                }
            }
            WM_MOVE | WM_DPICHANGED | WM_DISPLAYCHANGE => {
                if let Some(d) = wd {
                    d.resized.store(true, Ordering::Release);
                }
            }
            WM_KILLFOCUS => {
                if !is_peer_compositor(w) {
                    push_input(ForwardedInput::ReleaseAll);
                }
            }
            WM_CANCELMODE => push_input(ForwardedInput::ReleaseAll),
            WM_ACTIVATE if w & 0xffff == WA_INACTIVE as usize => {
                if !is_peer_compositor(l as usize) {
                    push_input(ForwardedInput::ReleaseAll);
                }
            }
            m if m == WM_APP_CURSOR => {
                if let Some(d) = wd {
                    d.cursor_dirty.store(true, Ordering::Release);
                }
                return 0;
            }
            WM_SETCURSOR if (l & 0xffff) as u32 == HTCLIENT => {
                unsafe { SetCursor(desired_cursor_at(h, wd)) };
                return 1;
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let (x, y) = (i32::from(l as u16 as i16), i32::from((l >> 16) as u16 as i16));
                let is_button_down = matches!(m, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN);
                if m == WM_MOUSEMOVE
                    && let Some(d) = wd
                    && !moved(&d.last_move, x, y)
                {
                    STILL_MOVES.fetch_add(1, Ordering::Relaxed);
                    return 0;
                }
                if m == WM_MOUSEMOVE || is_button_down {
                    LAST_MOUSE_MS.store(mono_ms(), Ordering::Relaxed);
                    if !FORCE_HIDE_POINTER.load(Ordering::Relaxed) && IDLE_HIDE_POINTER.swap(false, Ordering::Relaxed) {
                        POINTER_CHANGED.store(2, Ordering::Relaxed);
                        unsafe { SetCursor(desired_cursor_at(h, wd)) };
                    }
                }
                let monitor = wd.map_or(0, |d| d.monitor);
                if m == WM_LBUTTONDOWN
                    && let Some(d) = wd
                {
                    d.click.store(pack(x, y), Ordering::Release);
                }
                push_input(ForwardedInput::Mouse { monitor, msg: m, w, cx: x, cy: y, is_wheel: false, is_button_down });
                return 0;
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let mut pt = POINT { x: i32::from(l as u16 as i16), y: i32::from((l >> 16) as u16 as i16) };
                unsafe { ScreenToClient(h, &mut pt) };
                let monitor = wd.map_or(0, |d| d.monitor);
                push_input(ForwardedInput::Mouse { monitor, msg: m, w, cx: pt.x, cy: pt.y, is_wheel: true, is_button_down: false });
                return 0;
            }
            WM_KEYDOWN | WM_KEYUP | WM_CHAR => {
                if !is_session_chord(w) {
                    push_input(ForwardedInput::Key { msg: m, w, l });
                }
                return 0;
            }
            WM_SYSKEYDOWN | WM_SYSKEYUP => {
                // Keep Alt+F4 working through DefWindowProcW so it triggers WM_CLOSE.
                if w != usize::from(VK_F4) {
                    if !is_session_chord(w) {
                        push_input(ForwardedInput::Key { msg: m, w, l });
                    }
                    return 0;
                }
            }
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                if wd.is_some_and(|d| d.stage_active.load(Ordering::Acquire)) {
                    unsafe { windows_sys::Win32::Graphics::Gdi::ValidateRect(h, std::ptr::null()) };
                } else {
                    paint_labels(h, wd);
                }
                return 0;
            }
            // Ask the running game copies to close cleanly; the session ends with them.
            WM_CLOSE => {
                if let Some(d) = wd {
                    d.close_requested.store(true, Ordering::Release);
                }
                return 0;
            }
            _ => {}
        }
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    /// Paints the window's black background and each empty pane's label, centred in it.
    fn paint_labels(h: HWND, wd: Option<&WindowData>) {
        use windows_sys::Win32::Graphics::Gdi::{
            BeginPaint, CreateFontW, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FillRect, PAINTSTRUCT, SelectObject,
            SetBkMode, SetTextColor, TRANSPARENT,
        };
        let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
        let dc = unsafe { BeginPaint(h, &mut ps) };
        if dc.is_null() {
            return;
        }
        unsafe { FillRect(dc, &ps.rcPaint, GetStockObject(BLACK_BRUSH) as HBRUSH) };
        if wd.is_some_and(|d| d.stage_active.load(Ordering::Acquire)) {
            unsafe { EndPaint(h, &ps) };
            return;
        }
        let labels = wd.and_then(|d| d.labels.lock().ok().map(|l| l.clone())).unwrap_or_default();
        unsafe {
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00a0_a0a0);
        }
        let face: Vec<u16> = "Segoe UI".encode_utf16().chain(Some(0)).collect();
        for (_, p, text) in labels {
            let height = (p.height / 24).clamp(14, 40) as i32;
            let font = unsafe { CreateFontW(-height, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()) };
            let old = unsafe { SelectObject(dc, font) };
            let mut r = RECT { left: p.x, top: p.y, right: p.x + p.width as i32, bottom: p.y + p.height as i32 };
            let mut w: Vec<u16> = text.encode_utf16().collect();
            unsafe {
                DrawTextW(dc, w.as_mut_ptr(), w.len() as i32, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, old);
                DeleteObject(font);
            }
        }
        unsafe { EndPaint(h, &ps) };
    }

    /// Decides where foreground focus should go after one or more tracked game dialogs
    /// closed: to the first remaining open dialog `(hwnd, Some(pane))`, or back to the
    /// compositor `(compositor, None)` once the last dialog closes. Never steals focus from
    /// an unrelated app (`!fg_orphaned`).
    pub(super) fn dialog_closed_focus(
        had: &[usize],
        alive: &[(usize, usize)],
        fg: usize,
        fg_orphaned: bool,
        compositor: usize,
    ) -> Option<(usize, Option<usize>)> {
        let any_closed = had.iter().any(|d| !alive.iter().any(|(_, a)| a == d));
        if !any_closed {
            return None;
        }
        if let Some(&(pane, next)) = alive.first() {
            if alive.iter().any(|(_, a)| *a == fg) {
                return None;
            }
            if fg_orphaned || fg == compositor {
                return Some((next, Some(pane)));
            }
            return None;
        }
        if fg != compositor && fg_orphaned {
            Some((compositor, None))
        } else {
            None
        }
    }

    /// Whether foreground window `fg` is an orphaned focus target after a modal dialog
    /// dismissed: no window (`NULL`), one of our own game copies' windows, or the Windows
    /// desktop/taskbar (`Progman`, `WorkerW`, `Shell_TrayWnd` — not a File Explorer window).
    fn is_orphaned_foreground(fg: HWND, instances: &[InstanceConn]) -> (bool, bool) {
        if fg.is_null() {
            return (true, false);
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(fg, &mut pid) };
        if pid != 0 && instances.iter().any(|inst| !inst.gone && inst.pid == pid) {
            return (true, true);
        }
        let mut cls = [0u16; 64];
        let n = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW(fg, cls.as_mut_ptr(), cls.len() as i32) }.max(0) as usize;
        let name = String::from_utf16_lossy(&cls[..n]);
        let desktop = matches!(name.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd");
        (desktop, false)
    }

    /// Moves Windows foreground focus to `target` after a dialog dismissed. When focus is
    /// still held by one of our own hidden game windows (`own_game`), briefly attaches
    /// thread input so Windows grants the foreground switch reliably.
    fn restore_dialog_focus(target: HWND, fg: HWND, own_game: bool) {
        use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        if target.is_null() {
            return;
        }
        unsafe {
            if SetForegroundWindow(target) != 0 {
                return;
            }
            if own_game && !fg.is_null() {
                let fg_tid = GetWindowThreadProcessId(fg, std::ptr::null_mut());
                let my_tid = GetCurrentThreadId();
                if fg_tid != 0 && fg_tid != my_tid && AttachThreadInput(my_tid, fg_tid, 1) != 0 {
                    SetForegroundWindow(target);
                    AttachThreadInput(my_tid, fg_tid, 0);
                }
            }
        }
    }

    /// The window Windows would activate were `fg` to go: the next one down that's shown,
    /// enabled and can be activated (not a tool window, as the games' windows in their
    /// panes are), at most 256 looked at.
    fn next_activated_below(fg: HWND) -> HWND {
        let mut cur = unsafe { GetWindow(fg, GW_HWNDNEXT) };
        for _ in 0..256 {
            if cur.is_null() {
                break;
            }
            let style = unsafe { GetWindowLongW(cur, GWL_STYLE) } as u32;
            let ex = unsafe { GetWindowLongW(cur, GWL_EXSTYLE) } as u32;
            if unsafe { IsWindowVisible(cur) } != 0 && style & WS_DISABLED == 0 && ex & (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW) == 0 {
                return cur;
            }
            cur = unsafe { GetWindow(cur, GW_HWNDNEXT) };
        }
        std::ptr::null_mut()
    }

    /// A mouse button, Alt or a Windows key is down: the player may be switching programs.
    fn user_switching() -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_RWIN};
        [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_MENU, VK_LWIN, VK_RWIN].iter().any(|&k| unsafe { GetAsyncKeyState(i32::from(k)) } as u16 & 0x8000 != 0)
    }

    /// Where a dialog box of `size` goes in `pane` (client coordinates): centred, or at
    /// the pane's top left when it's bigger than the pane.
    pub(super) fn dialog_spot(pane: PaneRect, size: (i32, i32)) -> (i32, i32) {
        let free = |room: u32, n: i32| ((room as i32).saturating_sub(n) / 2).max(0);
        (pane.x + free(pane.width, size.0), pane.y + free(pane.height, size.1))
    }

    /// What a pane has to show.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(super) enum PaneState {
        /// Its game's window or frames.
        Game,
        /// Its copy ended.
        Closed,
        /// Its copy started, with no window or frames yet.
        Starting,
        /// A staggered start hasn't started its copy yet.
        Waiting,
    }

    /// Each pane's label: a copy that ended says so; one with nothing to show yet (no
    /// window, no frames) is starting, and one not started yet is starting soon. A pane
    /// hidden (another one zoomed) has none.
    pub(super) fn pane_labels(panes: &[(PaneRect, PaneState)]) -> Vec<(usize, PaneRect, String)> {
        panes
            .iter()
            .enumerate()
            .filter(|(_, (p, _))| p.width > 0 && p.height > 0)
            .filter_map(|(i, &(p, state))| {
                let n = i + 1;
                let text = match state {
                    PaneState::Game => return None,
                    PaneState::Closed => crate::t!("overlay.pane_closed", n = n),
                    PaneState::Starting => crate::t!("overlay.pane_starting", n = n),
                    PaneState::Waiting => crate::t!("overlay.pane_waiting", n = n),
                };
                Some((i, p, text))
            })
            .collect()
    }

    fn client_size(hwnd: HWND) -> (u32, u32) {
        let mut r: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetClientRect(hwnd, &mut r) } == 0 {
            return (0, 0);
        }
        ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32)
    }

    fn dwm_source_size(dwm: &Dwm, thumbnail: Thumbnail) -> (u32, u32) {
        let Some(query) = dwm.query_size else { return (0, 0) };
        let mut sz = SIZE { cx: 0, cy: 0 };
        if unsafe { query(thumbnail, &mut sz) } >= 0 {
            (sz.cx.max(0) as u32, sz.cy.max(0) as u32)
        } else {
            (0, 0)
        }
    }

    fn extract_icon(exe: &Path, size: i32) -> HICON {
        use std::os::windows::ffi::OsStrExt;
        let path: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut icon: HICON = std::ptr::null_mut();
        let mut id = 0u32;
        let n = unsafe { PrivateExtractIconsW(path.as_ptr(), 0, size, size, &mut icon, &mut id, 1, 0) };
        if n == 0 || n == u32::MAX { std::ptr::null_mut() } else { icon }
    }

    /// True if `candidate` sits above `anchor` in the Win32 Z-order.
    fn is_above(candidate: HWND, anchor: HWND) -> bool {
        let mut cur = unsafe { GetWindow(anchor, GW_HWNDPREV) };
        while !cur.is_null() {
            if cur == candidate {
                return true;
            }
            cur = unsafe { GetWindow(cur, GW_HWNDPREV) };
        }
        false
    }

    /// Strips chrome & taskbar/Alt+Tab presence from a game window, resizes it to its
    /// pane, and tucks it strictly behind `compositor`. The calls that wait on the game's
    /// window thread are asked of it without waiting (`ShowWindowAsync`,
    /// `SWP_ASYNCWINDOWPOS`): a game busy loading, or hung, mustn't stall the session's
    /// window, its overlays and every other player's input with it. A hung one isn't
    /// touched at all (its style changes would wait for it). False when it wasn't.
    fn contain_window(compositor: HWND, src: HWND, pane: PaneRect, bounds: MonitorBounds, hidden: bool) -> bool {
        if src.is_null() || unsafe { IsWindow(src) } == 0 || unsafe { IsHungAppWindow(src) } != 0 {
            return false;
        }
        // A window in front that's hidden, or tucked behind the session's, would hand the
        // foreground to the next window Windows finds when it goes, under the session's
        // (some other program): the session's takes it first.
        if !hidden && unsafe { GetForegroundWindow() } == src {
            restore_dialog_focus(compositor, src, true);
        }
        unsafe {
            let style = GetWindowLongW(src, GWL_STYLE) as u32;
            let want_style = (style & !GAME_CHROME) | WS_POPUP;
            let ex = GetWindowLongW(src, GWL_EXSTYLE) as u32;
            let want_ex = (ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & !WS_EX_APPWINDOW;
            let had_taskbar = (ex & WS_EX_TOOLWINDOW) == 0 || (ex & WS_EX_APPWINDOW) != 0;
            if had_taskbar && IsWindowVisible(src) != 0 {
                // Shell removes an existing taskbar button only across a hide/show transition.
                ShowWindowAsync(src, SW_HIDE);
            }
            if want_style != style {
                SetWindowLongW(src, GWL_STYLE, want_style as i32);
            }
            if want_ex != ex {
                SetWindowLongW(src, GWL_EXSTYLE, want_ex as i32);
            }
            // A topmost window stays above the session's whatever goes behind what: it's
            // made a plain one first.
            if ex & WS_EX_TOPMOST != 0 {
                SetWindowPos(src, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
            }
            if hidden {
                ShowWindowAsync(src, SW_HIDE);
                return true;
            }
            let iconic = IsIconic(src) != 0;
            if iconic {
                ShowWindowAsync(src, SW_RESTORE);
            }
            let (w, h) = (i32::try_from(pane.width).unwrap_or(i32::MAX), i32::try_from(pane.height).unwrap_or(i32::MAX));
            if w > 0 && h > 0 {
                SetWindowPos(
                    src,
                    compositor,
                    bounds.x.saturating_add(pane.x),
                    bounds.y.saturating_add(pane.y),
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
                );
            } else {
                SetWindowPos(
                    src,
                    compositor,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
                );
            }
            if iconic {
                SetForegroundWindow(compositor);
            }
        }
        notify_active(src as u64);
        true
    }

    /// Keeps `src` strictly behind `compositor` and inside `bounds` (without fighting a
    /// game that refuses to shrink below its minimum size).
    fn keep_behind(compositor: HWND, src: HWND, bounds: MonitorBounds) {
        if src.is_null() || unsafe { IsWindow(src) } == 0 || unsafe { IsHungAppWindow(src) } != 0 {
            return;
        }
        if unsafe { GetWindowLongW(src, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST != 0 {
            unsafe { SetWindowPos(src, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS) };
        }
        if unsafe { GetForegroundWindow() } == src {
            restore_dialog_focus(compositor, src, true);
        }
        unsafe {
            let mut wr: RECT = std::mem::zeroed();
            let have_rect = GetWindowRect(src, &mut wr) != 0;
            let actual_w = wr.right - wr.left;
            let actual_h = wr.bottom - wr.top;
            let max_x = bounds.x.saturating_add(bounds.width as i32).saturating_sub(actual_w).max(bounds.x);
            let max_y = bounds.y.saturating_add(bounds.height as i32).saturating_sub(actual_h).max(bounds.y);
            let clamped_x = wr.left.clamp(bounds.x, max_x);
            let clamped_y = wr.top.clamp(bounds.y, max_y);
            let needs_move = have_rect && (clamped_x != wr.left || clamped_y != wr.top);
            let above = is_above(src, compositor);
            if above {
                let fg = GetForegroundWindow();
                if fg == compositor || fg == src {
                    let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                    if GetWindowThreadProcessId(compositor, std::ptr::null_mut())
                        != windows_sys::Win32::System::Threading::GetCurrentThreadId()
                    {
                        flags |= SWP_ASYNCWINDOWPOS;
                    }
                    SetWindowPos(compositor, HWND_TOP, 0, 0, 0, 0, flags);
                }
            }
            if needs_move {
                SetWindowPos(src, compositor, clamped_x, clamped_y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
            } else if above {
                SetWindowPos(src, compositor, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
            }
        }
    }

    /// A copy shown in a pane: its window, thumbnail, layout pane, monitor bounds, and fitted rect.
    struct Shown {
        source: u64,
        thumbnail: Thumbnail,
        layout_pane: PaneRect,
        bounds: MonitorBounds,
        display_pane: PaneRect,
        dest: PaneRect,
        uv: [f32; 4],
        fit: PaneFit,
        z: u8,
        rotation: u8,
        src_size: (u32, u32),
        adopted_at: Instant,
        grace_retried: bool,
        /// The window draws its frames itself: its thumbnail is hidden.
        drawn: bool,
        /// Whether this pane is currently allowed to show a DWM fallback thumbnail.
        dwm_allowed: bool,
        /// Its window's style and extended style before it was put in its pane, given
        /// back when the session's window goes while it's still there.
        style: (u32, u32),
    }

    pub struct HostWindow {
        pub hwnd: HWND,
        /// True when `hwnd` and `gpu` are borrowed from `shell_win`'s single persistent
        /// window rather than owned/created by `create_for_monitor`.
        borrowed: bool,
        /// Heap-allocated per-window state stored in `GWLP_USERDATA` (or in `ShellState`
        /// when `borrowed == true`) and freed in `Drop`.
        wdata: *mut WindowData,
        shown: Vec<Option<Shown>>,
        /// Draws the copies' frames from their shared textures (gpu.rs).
        pub gpu: Option<Gpu>,
        /// Explicit DWM thumbnail mode (`PEERPARTY_COMPOSITOR=dwm`).
        dwm_mode: bool,
        /// Per copy: `SharedSurface::duplicate` failed so DWM fallback is allowed.
        surface_failed: Vec<bool>,
        /// Per copy: its ring block and textures, once its hook reported them.
        surfaces: Vec<(Option<Arc<RingBlock>>, Option<Arc<SharedSurface>>)>,
        /// Per copy: shared input mapping for GPU multi-mouse virtual cursor rendering.
        pane_inputs: Vec<Option<Arc<crate::host::input_hub::InputMapping>>>,
        /// Per copy: corner toast bitmap drawn inside its pane in Layer 1.
        pane_toasts: Vec<Option<Arc<super::super::gpu::PaneToast>>>,
        hidden_for_minimize: bool,
        icon_big: HICON,
        icon_small: HICON,
        /// Where the mouse last was over each copy's pane, on screen as that game counts
        /// it (`cursor_for`).
        cursor_screen: Vec<Option<(i32, i32)>>,
        /// Last coalesced `WM_MOUSEMOVE` sequence posted to each copy, and when.
        last_move_posted: Vec<u32>,
        last_move_at: Vec<Instant>,
        /// The real cursor is kept inside this copy's pane (`confine`).
        confined: Option<usize>,
        /// Each copy's display pane, fit, z, and rotation, as `show`/`preview_pane` last
        /// saw them (whether or not its window is known yet).
        display: Vec<(PaneRect, PaneFit, u8, u8)>,
        /// Keys and buttons down in a game window, where (and how) they went.
        pressed: Vec<(Held, isize, LPARAM)>,
        /// What changed in each copy's pane, for its log (`take_notes`).
        pub notes: Vec<(usize, String)>,
        /// Whether CAS sharpening is enabled for upscaled panes.
        upscale: bool,
        /// When the copies' dialog boxes were last looked for (`place_dialogs`).
        dialogs_checked: Option<Instant>,
        /// The dialog boxes put over their panes, already said in the copies' logs.
        dialogs: Vec<usize>,
        /// How often the session's window went under a dialog box (the first few logged).
        dialogs_sunk: u32,
        /// A copy's window in front that isn't its pane's (`keep_session_next`), the copy,
        /// and when it was last seen there.
        copy_front: Option<(usize, usize, Instant)>,
        /// When the session's window last went under a copy's window in front.
        docked_at: Option<Instant>,
        /// How often it went under one, and took the foreground back (the first few logged).
        docked: u32,
        reclaimed: u32,
        /// Current stage zoom transform applied to DWM fallback thumbnails as well as GPU panes.
        stage_transform: Option<crate::host::gpu::StageTransform>,
    }

    fn reset_session_pointer_statics() {
        HIDE_POINTER.store(false, Ordering::Relaxed);
        OVERLAY_OWNS_POINTER.store(false, Ordering::Relaxed);
        IDLE_HIDE_POINTER.store(false, Ordering::Relaxed);
        CONFINED_POINTER.store(false, Ordering::Relaxed);
        FORCE_HIDE_POINTER.store(false, Ordering::Relaxed);
        SHELL_CURSOR.store(0, Ordering::Relaxed);
        if let Some(old) = take_game_cursor(0, 0, None) {
            drop_game_cursor(old);
        }
        LAST_MOUSE_MS.store(0, Ordering::Relaxed);
        STILL_MOVES.store(0, Ordering::Relaxed);
        POINTER_CHANGED.store(0, Ordering::Relaxed);
        if let Ok(mut q) = input_queue().lock() {
            q.clear();
        }
    }

    impl HostWindow {
        /// Borrows the main thread's persistent `shell_win` window and its live `Gpu` for
        /// monitor 0, morphing it in-place to borderless fullscreen with the game's title
        /// and icon — zero window hide/recreate and zero D3D11 teardown.
        pub fn attach_persistent(monitor: usize, hwnd: HWND, bounds: MonitorBounds, title: &str, exe: &Path) -> Option<HostWindow> {
            if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
                return None;
            }
            let first_output = compositor_hwnds().lock().is_ok_and(|l| l.is_empty());
            if first_output {
                reset_session_pointer_statics();
            }
            let title_text = if title.trim().is_empty() { "PeerParty" } else { title.trim() };
            let title_w: Vec<u16> = title_text.encode_utf16().chain(Some(0)).collect();
            let hidden = std::env::var(peerparty_protocol::env::SESSION_HIDDEN).is_ok_and(|v| v.trim() == "1");
            let wdata_val = WindowData::new(monitor);
            if crate::host::is_unified_shell_mode() {
                wdata_val.stage_active.store(true, Ordering::Release);
            }
            let wdata = Box::into_raw(Box::new(wdata_val));
            if let Ok(mut list) = compositor_hwnds().lock() {
                list.push(hwnd as usize);
            }
            let icon_big = extract_icon(exe, 32);
            let icon_small = extract_icon(exe, 16);
            let mut params = crate::ui::shell_win::MorphParams {
                bounds,
                title: title_w,
                icon_big,
                icon_small,
                wdata,
                hidden,
                out_gpu: None,
                accepted: false,
            };
            unsafe {
                SendMessageW(
                    hwnd,
                    crate::ui::shell_win::WM_APP_MORPH_TO_SESSION,
                    0,
                    &mut params as *mut crate::ui::shell_win::MorphParams as LPARAM,
                );
            }
            if !params.accepted {
                if let Ok(mut list) = compositor_hwnds().lock() {
                    list.retain(|&h| h != hwnd as usize);
                }
                unsafe {
                    drop(Box::from_raw(wdata));
                    if !icon_big.is_null() {
                        DestroyIcon(icon_big);
                    }
                    if !icon_small.is_null() {
                        DestroyIcon(icon_small);
                    }
                }
                return None;
            }
            let gpu = params.out_gpu.take().or_else(|| Gpu::start(hwnd));
            Some(HostWindow {
                hwnd,
                borrowed: true,
                wdata,
                shown: Vec::new(),
                gpu,
                dwm_mode: false,
                surface_failed: Vec::new(),
                surfaces: Vec::new(),
                pane_inputs: Vec::new(),
                pane_toasts: Vec::new(),
                hidden_for_minimize: false,
                // Ownership of game icons transferred to `shell_win` so they are destroyed
                // safely only after PeerParty's own icons are restored.
                icon_big: std::ptr::null_mut(),
                icon_small: std::ptr::null_mut(),
                cursor_screen: Vec::new(),
                last_move_posted: Vec::new(),
                last_move_at: Vec::new(),
                confined: None,
                display: Vec::new(),
                pressed: Vec::new(),
                notes: Vec::new(),
                upscale: true,
                dialogs_checked: None,
                dialogs: Vec::new(),
                dialogs_sunk: 0,
                copy_front: None,
                docked_at: None,
                docked: 0,
                reclaimed: 0,
                stage_transform: None,
            })
        }

        /// A borderless fullscreen top-level window over `bounds` for `monitor` (secondary
        /// outputs use `WS_EX_TOOLWINDOW` so only the primary output shows on the taskbar).
        pub fn create_for_monitor(monitor: usize, bounds: MonitorBounds, title: &str, exe: &Path, secondary: bool) -> Option<HostWindow> {
            static CLASS: std::sync::Once = std::sync::Once::new();
            let class: Vec<u16> = "peerparty-compositor".encode_utf16().chain(Some(0)).collect();
            let title_text = if title.trim().is_empty() { "PeerParty" } else { title.trim() };
            let title_w: Vec<u16> = title_text.encode_utf16().chain(Some(0)).collect();
            let module = unsafe { GetModuleHandleW(std::ptr::null()) };
            CLASS.call_once(|| {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: module,
                    hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
                    hbrBackground: unsafe { GetStockObject(BLACK_BRUSH) } as HBRUSH,
                    lpszClassName: class.as_ptr(),
                    ..unsafe { std::mem::zeroed() }
                };
                unsafe { RegisterClassW(&wc) };
            });
            let first_output = compositor_hwnds().lock().is_ok_and(|l| l.is_empty());
            if first_output {
                reset_session_pointer_statics();
            }
            let (w, h) = (i32::try_from(bounds.width).unwrap_or(i32::MAX), i32::try_from(bounds.height).unwrap_or(i32::MAX));
            // A test's session stays out of sight (PEERPARTY_SESSION_HIDDEN).
            let hidden = std::env::var(peerparty_protocol::env::SESSION_HIDDEN).is_ok_and(|v| v.trim() == "1");
            let ex_style = if secondary { WS_EX_TOOLWINDOW } else { WS_EX_APPWINDOW };
            let hwnd = unsafe {
                CreateWindowExW(
                    ex_style,
                    class.as_ptr(),
                    title_w.as_ptr(),
                    if hidden { COMPOSITOR_STYLE & !WS_VISIBLE } else { COMPOSITOR_STYLE },
                    bounds.x,
                    bounds.y,
                    w,
                    h,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    module,
                    std::ptr::null(),
                )
            };
            if hwnd.is_null() {
                return None;
            }
            let wdata = Box::into_raw(Box::new(WindowData::new(monitor)));
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, wdata as isize) };
            if let Ok(mut list) = compositor_hwnds().lock() {
                list.push(hwnd as usize);
            }
            let icon_big = extract_icon(exe, 32);
            let icon_small = extract_icon(exe, 16);
            unsafe {
                if !icon_big.is_null() {
                    SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, icon_big as LPARAM);
                }
                if !icon_small.is_null() {
                    SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon_small as LPARAM);
                }
                if hidden {
                    SetWindowPos(hwnd, HWND_TOP, bounds.x, bounds.y, w, h, SWP_FRAMECHANGED | SWP_NOACTIVATE);
                    if !secondary {
                        eprintln!("peerparty: session: its window is hidden (PEERPARTY_SESSION_HIDDEN=1)");
                    }
                } else if secondary {
                    SetWindowPos(hwnd, HWND_TOP, bounds.x, bounds.y, w, h, SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_NOACTIVATE);
                } else {
                    SetWindowPos(hwnd, HWND_TOP, bounds.x, bounds.y, w, h, SWP_FRAMECHANGED | SWP_SHOWWINDOW);
                    SetForegroundWindow(hwnd);
                }
            }
            let gpu = Gpu::start(hwnd);
            Some(HostWindow {
                hwnd,
                borrowed: false,
                wdata,
                shown: Vec::new(),
                gpu,
                dwm_mode: false,
                surface_failed: Vec::new(),
                surfaces: Vec::new(),
                pane_inputs: Vec::new(),
                pane_toasts: Vec::new(),
                hidden_for_minimize: false,
                icon_big,
                icon_small,
                cursor_screen: Vec::new(),
                last_move_posted: Vec::new(),
                last_move_at: Vec::new(),
                confined: None,
                display: Vec::new(),
                pressed: Vec::new(),
                notes: Vec::new(),
                upscale: true,
                dialogs_checked: None,
                dialogs: Vec::new(),
                dialogs_sunk: 0,
                copy_front: None,
                docked_at: None,
                docked: 0,
                reclaimed: 0,
                stage_transform: None,
            })
        }

        fn data(&self) -> &WindowData {
            unsafe { &*self.wdata }
        }

        /// Clears this output's `focused_dest` when focus is on another monitor.
        pub fn clear_focused_dest(&mut self) {
            for slot in &self.data().focused_dest {
                slot.store(0, Ordering::Relaxed);
            }
            if self.confined.take().is_some() {
                unsafe { ClipCursor(std::ptr::null()) };
            }
        }

        /// Releases pane `i` from this monitor's output without restoring game chrome
        /// (used when pane `i` is moving seamlessly to another monitor's output).
        pub fn release_pane(&mut self, i: usize) {
            if let Some(old) = self.shown.get_mut(i).and_then(Option::take)
                && old.thumbnail != 0
                && let Some(dwm) = dwm()
            {
                unsafe { (dwm.unregister)(old.thumbnail) };
            }
            if let Some(slot) = self.surfaces.get_mut(i) {
                *slot = (None, None);
            }
            if let Some(f) = self.surface_failed.get_mut(i) {
                *f = false;
            }
            if let Some(d) = self.display.get_mut(i) {
                d.0 = super::HIDDEN;
            }
            if let Some(t) = self.pane_toasts.get_mut(i) {
                *t = None;
            }
            if self.confined == Some(i) {
                self.confined = None;
                unsafe { ClipCursor(std::ptr::null()) };
            }
            self.push_panes();
        }

        pub fn set_dwm_mode(&mut self, dwm: bool) {
            if self.dwm_mode != dwm {
                self.dwm_mode = dwm;
                for i in 0..self.shown.len() {
                    let allow = self.pane_allows_dwm(i);
                    if let Some(s) = self.shown[i].as_mut()
                        && s.dwm_allowed != allow
                    {
                        s.dwm_allowed = allow;
                        let (pane, src) = (s.display_pane, s.src_size);
                        self.update(i, pane, Some(src).filter(|s| s.0 > 0), true, true);
                    }
                }
                self.sync_transparency();
            }
        }

        fn pane_gpu_failed(&self, i: usize) -> bool {
            self.gpu.is_none()
                || self.surface_failed.get(i).copied().unwrap_or(false)
                || self.gpu.as_ref().is_some_and(|g| g.failed(i))
        }

        fn pane_allows_dwm(&self, i: usize) -> bool {
            self.dwm_mode || self.pane_gpu_failed(i)
        }

        pub fn is_dwm_fallback(&self, i: usize) -> bool {
            self.shown.get(i).and_then(Option::as_ref).is_some_and(|s| !s.drawn && self.pane_allows_dwm(i))
        }

        pub fn mark_surface_failed(&mut self, i: usize) {
            if self.surface_failed.len() <= i {
                self.surface_failed.resize(i + 1, false);
            }
            self.surface_failed[i] = true;
            let allow = self.pane_allows_dwm(i);
            if let Some(s) = self.shown.get_mut(i).and_then(Option::as_mut) {
                s.dwm_allowed = allow;
                let (pane, src) = (s.display_pane, s.src_size);
                self.update(i, pane, Some(src).filter(|s| s.0 > 0), true, true);
            }
            self.sync_transparency();
        }

        pub fn set_upscale(&mut self, on: bool) {
            if self.upscale != on {
                self.upscale = on;
                self.push_panes();
            }
        }

        pub fn set_sync_interval(&mut self, interval: u8) {
            if let Some(gpu) = &self.gpu {
                gpu.set_sync_interval(interval);
            }
        }

        pub fn source_hwnd(&self, i: usize) -> Option<isize> {
            self.shown.get(i).and_then(|s| s.as_ref()).map(|s| s.source as isize).filter(|&h| h != 0)
        }

        /// Where the mouse is in copy `i`'s window, on screen as the game counts it: where
        /// it last was over its pane, else the middle of its window (a pane given the
        /// keyboard and mouse by Ctrl+Alt+1-4 hasn't had the mouse over it yet).
        pub fn pointer_into(&self, i: usize) -> bool {
            let Some(d) = self.shown.get(i).and_then(|s| s.as_ref()).map(|s| s.dest).filter(|d| d.width > 0 && d.height > 0) else { return false };
            let mut tl = POINT { x: d.x, y: d.y };
            let mut at = POINT { x: 0, y: 0 };
            unsafe {
                ClientToScreen(self.hwnd, &mut tl);
                GetCursorPos(&mut at);
            }
            let (w, h) = (d.width as i32, d.height as i32);
            if (tl.x..tl.x.saturating_add(w)).contains(&at.x) && (tl.y..tl.y.saturating_add(h)).contains(&at.y) {
                return false;
            }
            unsafe { SetCursorPos(tl.x.saturating_add(w / 2), tl.y.saturating_add(h / 2)) };
            true
        }

        pub fn cursor_for(&self, i: usize) -> Option<(i32, i32)> {
            if let Some(p) = self.cursor_screen.get(i).copied().flatten() {
                return Some(p);
            }
            let src = self.shown.get(i)?.as_ref()?.source as HWND;
            Some(in_dpi_of(src, || {
                let (w, h) = client_size(src);
                let mut pt = POINT { x: (w / 2) as i32, y: (h / 2) as i32 };
                unsafe { ClientToScreen(src, &mut pt) };
                (pt.x, pt.y)
            }))
        }

        pub fn pane_projection(&self, i: usize, live_os: bool, front: bool) -> PaneProjection {
            let hwnd = self.hwnd as usize as u64;
            let Some(s) = self.shown.get(i).and_then(|s| s.as_ref()) else {
                return PaneProjection { compositor_hwnd: hwnd, ..Default::default() };
            };
            let d = s.dest;
            if d.width == 0 || d.height == 0 {
                return PaneProjection { compositor_hwnd: hwnd, ..Default::default() };
            }
            let mut tl = POINT { x: d.x, y: d.y };
            unsafe { ClientToScreen(self.hwnd, &mut tl) };
            let flags = if live_os { POINTER_LIVE_OS } else { 0 } | if front { POINTER_COMPOSITOR_FRONT } else { 0 };
            PaneProjection {
                dest_x: tl.x,
                dest_y: tl.y,
                dest_w: d.width,
                dest_h: d.height,
                uv_bits: PaneProjection::uv_to_bits(s.uv),
                compositor_hwnd: hwnd,
                flags,
            }
        }

        pub fn take_cursor_dirty(&self) -> bool {
            self.data().cursor_dirty.swap(false, Ordering::AcqRel)
        }

        /// Keeps the real cursor inside copy `confine`'s frames (mapped to `clip_norm` when
        /// provided; None: lets it go), and updates the hardware pointer over the focused
        /// pane's drawn frames (hiding when `overlay_owns`, `game_hide`, or idle; never
        /// force-hiding just because `ClipCursor` is active). Returns whether confinement changed.
        #[allow(clippy::too_many_arguments)]
        pub fn update_pointer(
            &mut self,
            focus: usize,
            confine: Option<usize>,
            clip_norm: Option<[f32; 4]>,
            overlay_owns: bool,
            game_hide: bool,
            idle_hide: bool,
            shape: u64,
            shape_gen: u32,
            cursor_bmp: Option<&peerparty_protocol::input_shm::CursorBitmapSlot>,
        ) -> bool {
            let focus_dest = self.shown.get(focus).and_then(|s| s.as_ref()).map(|s| s.dest).unwrap_or(super::HIDDEN);
            let d = self.data();
            let dest_changed = d.focused_dest[0].swap(focus_dest.x, Ordering::Relaxed) != focus_dest.x
                || d.focused_dest[1].swap(focus_dest.y, Ordering::Relaxed) != focus_dest.y
                || d.focused_dest[2].swap(focus_dest.width as i32, Ordering::Relaxed) != focus_dest.width as i32
                || d.focused_dest[3].swap(focus_dest.height as i32, Ordering::Relaxed) != focus_dest.height as i32;

            let replaced = take_game_cursor(shape, shape_gen, cursor_bmp);
            let confine_shown = confine.and_then(|i| self.shown.get(i)?.as_ref()).filter(|s| s.dest.width > 0 && s.dest.height > 0);
            let i = confine.filter(|_| confine_shown.is_some());
            if let Some(s) = confine_shown {
                let d = s.dest;
                let mut tl = POINT { x: d.x, y: d.y };
                unsafe { ClientToScreen(self.hwnd, &mut tl) };
                let full = RECT { left: tl.x, top: tl.y, right: tl.x.saturating_add(d.width as i32), bottom: tl.y.saturating_add(d.height as i32) };
                let proj = PaneProjection {
                    dest_x: tl.x,
                    dest_y: tl.y,
                    dest_w: d.width,
                    dest_h: d.height,
                    uv_bits: PaneProjection::uv_to_bits(s.uv),
                    compositor_hwnd: 0,
                    flags: 0,
                };
                // Map a sub-window clip rect when large enough to be a real visible cursor
                // confinement; tiny 1x1 mouselook clips keep the whole pane.
                let r = clip_norm
                    .and_then(|n| proj.project_clip_rect(n))
                    .filter(|c| c[2].saturating_sub(c[0]) >= 16 && c[3].saturating_sub(c[1]) >= 16)
                    .map_or(full, |c| RECT { left: c[0], top: c[1], right: c[2], bottom: c[3] });
                // Again every tick: Windows lets a clip go when another window takes the
                // foreground for a moment.
                unsafe { ClipCursor(&r) };
            }
            let confine_changed = i != self.confined;
            if confine_changed {
                if confine_shown.is_none() {
                    unsafe { ClipCursor(std::ptr::null()) };
                }
                self.confined = i;
            }
            CONFINED_POINTER.store(i.is_some(), Ordering::Relaxed);

            let force_hide = overlay_owns || game_hide;
            FORCE_HIDE_POINTER.store(force_hide, Ordering::Relaxed);
            let prev_overlay = OVERLAY_OWNS_POINTER.swap(overlay_owns, Ordering::Relaxed);
            let prev_hide = HIDE_POINTER.swap(game_hide, Ordering::Relaxed);
            let want_idle = !force_hide && idle_hide && mouse_idle();
            let prev_idle = IDLE_HIDE_POINTER.swap(want_idle, Ordering::Relaxed);
            if prev_idle != want_idle && !force_hide {
                POINTER_CHANGED.store(if want_idle { 1 } else { 2 }, Ordering::Relaxed);
            }
            let visual_changed = dest_changed || prev_overlay != overlay_owns || prev_hide != game_hide || prev_idle != want_idle || (replaced.is_some() && !game_hide && !overlay_owns);
            if visual_changed {
                if self.borrowed {
                    // `SetCursor` has Win32 thread affinity: post to the owning main thread
                    // so cursor changes take effect immediately without waiting for mouse move.
                    unsafe {
                        PostMessageW(self.hwnd, crate::ui::shell_win::WM_APP_UPDATE_CURSOR, usize::from(overlay_owns), 0);
                    }
                } else {
                    // Apply immediately on the compositor's thread without calling SetCursorPos
                    // (which nudges the live mouse and injects synthetic WM_MOUSEMOVE).
                    let mut pt = POINT { x: 0, y: 0 };
                    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                    unsafe {
                        if GetCursorPos(&mut pt) != 0 && ScreenToClient(self.hwnd, &mut pt) != 0 && GetClientRect(self.hwnd, &mut rc) != 0 {
                            let inside = pt.x >= rc.left && pt.y >= rc.top && pt.x < rc.right && pt.y < rc.bottom;
                            if inside || overlay_owns {
                                SetCursor(desired_cursor_at(self.hwnd, Some(self.data())));
                            }
                        }
                    }
                }
            }
            if let Some(old) = replaced {
                drop_game_cursor(old);
            }
            confine_changed
        }

        /// Sets (or clears) the native Win32 hardware cursor shape used while the Unified
        /// Shell overlay is active on this monitor.
        pub fn set_shell_cursor(&mut self, icon: Option<eframe::egui::CursorIcon>) {
            let code = shell_cursor_code(icon);
            if SHELL_CURSOR.swap(code, Ordering::Relaxed) != code {
                if self.borrowed {
                    unsafe {
                        PostMessageW(self.hwnd, crate::ui::shell_win::WM_APP_UPDATE_CURSOR, 0, 0);
                    }
                } else {
                    let mut pt = POINT { x: 0, y: 0 };
                    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                    unsafe {
                        if GetCursorPos(&mut pt) != 0 && ScreenToClient(self.hwnd, &mut pt) != 0 && GetClientRect(self.hwnd, &mut rc) != 0 {
                            if pt.x >= rc.left && pt.y >= rc.top && pt.x < rc.right && pt.y < rc.bottom {
                                SetCursor(desired_cursor_at(self.hwnd, Some(self.data())));
                            }
                        }
                    }
                }
            }
        }

        /// Whether the pointer hid (true) or showed (false) for the mouse sitting idle or
        /// moving since the last look, and the moves left out as not moving meanwhile.
        pub fn take_pointer_change(&mut self) -> Option<(bool, u64)> {
            let c = POINTER_CHANGED.swap(0, Ordering::Relaxed);
            (c != 0).then(|| (c == 1, STILL_MOVES.swap(0, Ordering::Relaxed)))
        }

        /// The client area on screen, with the window's monitor's DPI.
        pub fn client_bounds(&self) -> Option<MonitorBounds> {
            // Minimized, the window is parked off screen with no client area: panes of
            // 0x0 would let every copy out of its pane until it's restored (a game going
            // fullscreen meanwhile sizes itself to the whole monitor, or changes its mode).
            if unsafe { IsIconic(self.hwnd) } != 0 {
                return None;
            }
            let mut r: RECT = unsafe { std::mem::zeroed() };
            let mut tl = POINT { x: 0, y: 0 };
            if unsafe { GetClientRect(self.hwnd, &mut r) } == 0 {
                return None;
            }
            unsafe { ClientToScreen(self.hwnd, &mut tl) };
            let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(self.hwnd) };
            Some(MonitorBounds { x: tl.x, y: tl.y, width: (r.right - r.left).max(0) as u32, height: (r.bottom - r.top).max(0) as u32, dpi: if dpi == 0 { 96 } else { dpi } })
        }

        /// Whether it was resized or moved since the last look.
        pub fn take_resized(&mut self) -> Option<()> {
            self.data().resized.swap(false, Ordering::AcqRel).then_some(())
        }

        /// The last click since the last look.
        pub fn take_click(&mut self) -> Option<(i32, i32)> {
            unpack(self.data().click.swap(NO_CLICK, Ordering::AcqRel))
        }

        pub fn take_close_requested(&mut self) -> bool {
            self.data().close_requested.swap(false, Ordering::AcqRel)
        }

        /// Updates pane `i`'s visual destination, fit mode, Z-order, and rotation
        /// immediately for live Layout Studio dragging without touching the game window's Win32 bounds.
        pub fn preview_pane(&mut self, i: usize, display_pane: PaneRect, fit: PaneFit, z: u8, rotation: u8, viewport: Option<(u32, u32)>) {
            if self.display.len() <= i {
                self.display.resize(i + 1, (super::HIDDEN, PaneFit::Fit, 0, 0));
            }
            self.display[i] = (display_pane, fit, z, rotation);
            if let Some(Some(s)) = self.shown.get_mut(i) {
                s.fit = fit;
                s.z = z;
                s.rotation = rotation;
                self.update(i, display_pane, viewport, false, false);
            }
        }

        /// Shows window `source` (0: none) in pane `i` of the client area; a display pane
        /// of no size hides its thumbnail.
        #[allow(clippy::too_many_arguments)]
        pub fn show(&mut self, i: usize, source: u64, layout_pane: PaneRect, display_pane: PaneRect, fit: PaneFit, z: u8, rotation: u8, bounds: MonitorBounds, viewport: Option<(u32, u32)>) {
            if self.shown.len() <= i {
                self.shown.resize_with(i + 1, || None);
            }
            if self.display.len() <= i {
                self.display.resize(i + 1, (super::HIDDEN, PaneFit::Fit, 0, 0));
            }
            self.display[i] = (display_pane, fit, z, rotation);
            if self.shown[i].as_ref().is_some_and(|s| s.source != source) {
                let old = self.shown[i].take().expect("checked");
                if old.thumbnail != 0
                    && let Some(dwm) = dwm()
                {
                    unsafe { (dwm.unregister)(old.thumbnail) };
                }
            }
            if source == 0 {
                return;
            }
            let minimized = unsafe { IsIconic(self.hwnd) } != 0;
            if self.shown[i].is_none() {
                let src = source as HWND;
                let style = unsafe { (GetWindowLongW(src, GWL_STYLE) as u32, GetWindowLongW(src, GWL_EXSTYLE) as u32) };
                if !contain_window(self.hwnd, src, layout_pane, bounds, minimized) {
                    self.notes.push((i, format!("session: the game's window 0x{source:x} isn't answering (busy or hung): put in its pane once it does")));
                }
                let drawn = self.gpu.as_ref().is_some_and(|g| g.live(i));
                if drawn {
                    self.notes.push((i, format!("session: the game's window is now 0x{source:x}; its pane keeps drawing the frames it hands over")));
                }
                let dwm_allowed = self.pane_allows_dwm(i);
                self.shown[i] = Some(Shown {
                    source,
                    thumbnail: 0,
                    layout_pane,
                    bounds,
                    display_pane,
                    dest: super::HIDDEN,
                    uv: FULL_UV,
                    fit,
                    z,
                    rotation,
                    src_size: (0, 0),
                    adopted_at: Instant::now(),
                    grace_retried: false,
                    drawn,
                    dwm_allowed,
                    style,
                });
                self.update(i, display_pane, viewport, true, true);
                return;
            }
            if let Some(s) = self.shown[i].as_mut() {
                s.fit = fit;
                s.z = z;
                s.rotation = rotation;
            }
            if self.shown[i].as_ref().is_some_and(|s| s.layout_pane != layout_pane || s.bounds != bounds) {
                if let Some(s) = self.shown[i].as_mut() {
                    s.layout_pane = layout_pane;
                    s.bounds = bounds;
                }
                contain_window(self.hwnd, source as HWND, layout_pane, bounds, minimized);
            }
            self.update(i, display_pane, viewport, false, true);
        }

        /// Copy `i`'s textures and ring block (None: it has none, or ended).
        pub fn set_surface(&mut self, i: usize, surface: Option<Arc<SharedSurface>>, ring: Option<Arc<RingBlock>>) {
            if self.surfaces.len() <= i {
                self.surfaces.resize(i + 1, (None, None));
            }
            if surface.is_some()
                && let Some(f) = self.surface_failed.get_mut(i)
            {
                *f = false;
            }
            self.surfaces[i] = (ring, surface);
            // Fitted to the new frames' size before the drawing thread hears of them.
            if let Some((pane, src)) = self.shown.get(i).and_then(|s| s.as_ref()).map(|s| (s.display_pane, s.src_size)) {
                self.update(i, pane, Some(src).filter(|s| s.0 > 0), false, true);
            }
            self.push_panes();
        }

        /// Updates pane `i`'s corner toast bitmap; returns true if it changed.
        pub fn set_pane_toast(&mut self, i: usize, toast: Option<Arc<super::super::gpu::PaneToast>>) -> bool {
            if self.pane_toasts.len() <= i {
                self.pane_toasts.resize(i + 1, None);
            }
            let same = match (&self.pane_toasts[i], &toast) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if same {
                return false;
            }
            self.pane_toasts[i] = toast;
            true
        }

        /// Tells the drawing thread where each copy's frames go and from what, and hides
        /// the thumbnails of the panes it draws (shows them again when it stops).
        pub fn push_panes(&mut self) {
            let Some(gpu) = self.gpu.as_ref() else { return };
            let n = self.shown.len().max(self.surfaces.len()).max(self.display.len()).max(self.pane_toasts.len());
            let panes: Vec<PaneDraw> = (0..n)
                .map(|i| {
                    let (ring, surface) = self.surfaces.get(i).cloned().unwrap_or((None, None));
                    // Frames before the copy's window is known go in its pane too, fitted
                    // by their own size.
                    let (dest, uv, z, rotation) = match self.shown.get(i).and_then(|s| s.as_ref()) {
                        Some(s) => (s.dest, s.uv, s.z, s.rotation),
                        None => match (surface.as_ref().map(|s| s.size), self.display.get(i)) {
                            (Some((w, h)), Some(&(p, fit, z, rot))) if w > 0 && h > 0 => {
                                let (d, uv) = compute_fit_rotated(p, w, h, fit, rot);
                                (d, uv, z, rot)
                            }
                            _ => (super::HIDDEN, FULL_UV, self.display.get(i).map_or(0, |&(_, _, z, _)| z), 0),
                        },
                    };
                    let pane = self
                        .shown
                        .get(i)
                        .and_then(|s| s.as_ref())
                        .map(|s| s.display_pane)
                        .or_else(|| self.display.get(i).map(|&(p, _, _, _)| p))
                        .unwrap_or(super::HIDDEN);
                    let input = self.pane_inputs.get(i).cloned().flatten();
                    let accent = crate::host::layout_studio::player_accent_rgba(i);
                    let toast = self.pane_toasts.get(i).cloned().flatten();
                    PaneDraw { dest, pane, uv, z, rotation, sharpen: self.upscale, ring, surface, input, accent, toast }
                })
                .collect();
            gpu.set(panes);
            let states: Vec<(bool, bool)> = (0..self.shown.len()).map(|i| (gpu.live(i), self.pane_allows_dwm(i))).collect();
            for (i, (drawn, allow)) in states.into_iter().enumerate() {
                if let Some(s) = self.shown[i].as_mut()
                    && (s.drawn != drawn || s.dwm_allowed != allow)
                {
                    s.drawn = drawn;
                    s.dwm_allowed = allow;
                    let (pane, src) = (s.display_pane, s.src_size);
                    self.update(i, pane, Some(src).filter(|s| s.0 > 0), true, true);
                }
            }
            self.sync_transparency();
        }

        /// DirectComposition transparency is needed whenever a GDI pane label
        /// ("Starting...", "Waiting...", "Closed") is visible, any pane still relies on a
        /// fallback DWM thumbnail, or not all visible panes are GPU-drawn yet. Once every
        /// visible pane is GPU-drawn with zero labels or thumbnails, switching to an
        /// opaque HWND flip-model swap chain enables Independent Flip and tearing.
        fn sync_transparency(&self) {
            let Some(gpu) = self.gpu.as_ref() else { return };
            let has_labels = self.data().labels.lock().is_ok_and(|l| !l.is_empty());
            let mut any_drawn = false;
            let mut need_fallback = false;
            for (i, slot) in self.shown.iter().enumerate() {
                let Some(s) = slot.as_ref() else { continue };
                let visible = s.display_pane.width > 0 && s.display_pane.height > 0;
                if s.drawn {
                    if visible {
                        any_drawn = true;
                    }
                } else if s.thumbnail != 0 || (visible && self.pane_allows_dwm(i)) {
                    need_fallback = true;
                }
            }
            if !any_drawn {
                any_drawn = (0..self.surfaces.len()).any(|i| gpu.live(i));
            }
            gpu.set_transparency(has_labels || need_fallback || !any_drawn);
        }

        /// Periodic maintenance: syncs hide/show with compositor minimize, restores any
        /// game windows minimized by Win+D, keeps game windows behind the compositor,
        /// does one 1-second grace re-containment, and updates aspect-fitted thumbnails.
        pub fn maintain(&mut self, bounds: MonitorBounds, instances: &[InstanceConn], waiting: &[PaneRect]) {
            let minimized = unsafe { IsIconic(self.hwnd) } != 0;
            if minimized != self.hidden_for_minimize {
                self.hidden_for_minimize = minimized;
                for inst in instances.iter().filter(|inst| !inst.gone) {
                    crate::launch::note(
                        inst.pid,
                        if minimized {
                            "session: the window was minimized: the games' windows are hidden and keep their panes"
                        } else {
                            "session: the window was restored: the games' windows are shown in their panes again"
                        },
                    );
                }
                for s in self.shown.iter().flatten() {
                    if minimized {
                        unsafe { ShowWindowAsync(s.source as HWND, SW_HIDE) };
                    } else {
                        contain_window(self.hwnd, s.source as HWND, s.layout_pane, bounds, false);
                    }
                }
            }
            if minimized {
                return;
            }
            for i in 0..self.shown.len() {
                let Some(s) = self.shown[i].as_mut() else { continue };
                let src = s.source as HWND;
                let mut force_thumb = false;
                // Win+D can minimize background game windows without firing WM_SIZE on
                // us. Put back only while the session's window is in front: with the
                // desktop shown, putting them back fights Windows (and the player).
                if unsafe { IsIconic(src) != 0 || IsWindowVisible(src) == 0 } {
                    if unsafe { GetForegroundWindow() } == self.hwnd {
                        contain_window(self.hwnd, src, s.layout_pane, bounds, false);
                        force_thumb = true;
                    }
                } else if !s.grace_retried && s.adopted_at.elapsed() >= Duration::from_secs(1) {
                    s.grace_retried = true;
                    let (cw, ch) = client_size(src);
                    let ex = unsafe { GetWindowLongW(src, GWL_EXSTYLE) } as u32;
                    let needs_style = (ex & WS_EX_TOOLWINDOW) == 0 || (ex & WS_EX_APPWINDOW) != 0;
                    // Don't stretch a game window away from its own GPU backbuffer (for
                    // example an exclusive-fullscreen game running at a lower resolution
                    // inside the pane): keeping client == backbuffer keeps mouse
                    // coordinates 1:1 with the game's UI.
                    let matches_vp = instances
                        .get(i)
                        .and_then(|inst| inst.viewport.as_ref())
                        .is_some_and(|v| v.width > 0 && v.height > 0 && cw == v.width && ch == v.height);
                    let wrong_size = s.layout_pane.width > 0
                        && s.layout_pane.height > 0
                        && (cw != s.layout_pane.width || ch != s.layout_pane.height)
                        && !matches_vp;
                    if needs_style || wrong_size {
                        contain_window(self.hwnd, src, s.layout_pane, bounds, false);
                        force_thumb = true;
                    }
                }
                keep_behind(self.hwnd, src, bounds);
                let display_pane = s.display_pane;
                let vp = instances.get(i).and_then(|inst| inst.viewport.as_ref()).map(|v| (v.width, v.height));
                self.update(i, display_pane, vp, force_thumb, true);
            }
            if self.pane_inputs.len() != instances.len() {
                self.pane_inputs.resize(instances.len(), None);
            }
            for (slot, inst) in self.pane_inputs.iter_mut().zip(instances.iter()) {
                let next = inst.input.as_ref().map(|b| b.mapping());
                let same = match (&*slot, &next) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                };
                if !same {
                    *slot = next;
                }
            }
            self.push_panes();
            self.label_panes(instances, waiting);
            self.place_dialogs(bounds, instances);
            self.keep_session_next(instances);
        }

        /// A copy's own window in front that isn't its pane's (a splash screen, a launcher
        /// window): the session's window goes just under it. When the window in front
        /// closes or hides, Windows activates the next window down that can be activated,
        /// and the games' windows in their panes can't be: without this, that could be
        /// whatever program was behind the session (a folder window, an editor), and every
        /// game lost the keyboard. Should another program still get the foreground as the
        /// copy's window went, with no mouse button, Alt or Windows key down, the session's
        /// window takes it back. A program the player switches to doesn't follow a copy's
        /// window going, so it's never taken from; nor is a copy's window in front.
        fn keep_session_next(&mut self, instances: &[InstanceConn]) {
            let fg = unsafe { GetForegroundWindow() };
            if fg == self.hwnd {
                self.copy_front = None;
                return;
            }
            // Windows picks the next window a moment after the last one goes.
            if fg.is_null() {
                return;
            }
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(fg, &mut pid) };
            if let Some(k) = instances.iter().position(|i| !i.gone && i.pid == pid) {
                // A pane's own window is given the foreground back by `keep_behind`, a
                // dialog box is looked after by `place_dialogs`.
                let source = self.shown.iter().flatten().any(|s| s.source as HWND == fg);
                if source || super::super::desktop::is_dialog(fg) || unsafe { IsWindowVisible(fg) } == 0 {
                    self.copy_front = None;
                    return;
                }
                let new = self.copy_front.is_none_or(|(h, ..)| h != fg as usize);
                self.copy_front = Some((fg as usize, k, Instant::now()));
                let due = new || self.docked_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
                if due && next_activated_below(fg) != self.hwnd {
                    self.docked_at = Some(Instant::now());
                    // Put under a topmost window, the session's would be made topmost too:
                    // it goes to the top of the others instead, under every topmost one.
                    let topmost = unsafe { GetWindowLongW(fg, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST != 0;
                    let after = if topmost { HWND_TOP } else { fg };
                    unsafe { SetWindowPos(self.hwnd, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
                    self.docked += 1;
                    if self.docked <= 5 {
                        self.notes.push((
                            k,
                            format!(
                                "session: player {}'s window 0x{:x} is in front and isn't its pane's (a splash screen, say): the session's window went just under it, so it gets the foreground when that window goes ({} time(s))",
                                k + 1,
                                fg as usize,
                                self.docked
                            ),
                        ));
                    }
                }
                return;
            }
            let Some((h, k, seen)) = self.copy_front.take() else { return };
            let h = h as HWND;
            let went = unsafe { IsWindow(h) == 0 || IsWindowVisible(h) == 0 || IsIconic(h) != 0 };
            if !went || seen.elapsed() > Duration::from_millis(1500) || instances.get(k).is_none_or(|i| i.gone) || user_switching() {
                return;
            }
            let ok = unsafe { SetForegroundWindow(self.hwnd) } != 0;
            self.reclaimed += 1;
            if self.reclaimed <= 5 {
                let who = crate::platform::process_exe(pid)
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| "another program".into());
                self.notes.push((
                    k,
                    format!(
                        "session: player {}'s window in front went and Windows put {who} in front: {}",
                        k + 1,
                        if ok { "the session's window took the foreground back" } else { "taking it back for the session's window failed (Windows refused)" }
                    ),
                ));
            }
        }

        /// A copy's dialog boxes (a start-up prompt, a message box) aren't the game: they
        /// stay their own size, centred over the copy's pane and above the session's
        /// window, so the player answers them with the real mouse and keyboard. Looked for
        /// every quarter second.
        fn place_dialogs(&mut self, bounds: MonitorBounds, instances: &[InstanceConn]) {
            let interval = if self.dialogs.is_empty() { Duration::from_millis(250) } else { Duration::from_millis(100) };
            if self.dialogs_checked.is_some_and(|t| t.elapsed() < interval) {
                return;
            }
            self.dialogs_checked = Some(Instant::now());
            let mut alive: Vec<(usize, usize)> = Vec::new();
            for (i, inst) in instances.iter().enumerate() {
                if inst.gone {
                    continue;
                }
                let Some(&(pane, ..)) = self.display.get(i).filter(|d| d.0.width > 0 && d.0.height > 0) else { continue };
                for d in super::super::desktop::dialogs(inst.pid) {
                    alive.push((i, d as usize));
                    let mut r: RECT = unsafe { std::mem::zeroed() };
                    if unsafe { GetWindowRect(d, &mut r) } == 0 {
                        continue;
                    }
                    let (w, h) = (r.right - r.left, r.bottom - r.top);
                    let (x, y) = dialog_spot(pane, (w, h));
                    let (x, y) = (bounds.x.saturating_add(x), bounds.y.saturating_add(y));
                    let above = is_above(d, self.hwnd);
                    if (r.left, r.top) != (x, y) || !above {
                        unsafe {
                            SetWindowPos(d, HWND_TOP, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS);
                        }
                    }
                    // Windows doesn't let another program's window be raised over the
                    // active one (the session's, once a pane is clicked): the session's
                    // window goes just under the dialog instead, still active.
                    if !above && unsafe { GetForegroundWindow() } == self.hwnd {
                        unsafe { SetWindowPos(self.hwnd, d, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
                        self.dialogs_sunk += 1;
                        if self.dialogs_sunk <= 5 {
                            let line = format!("session: player {}'s dialog box was under the session's window: the window went under it ({} time(s))", i + 1, self.dialogs_sunk);
                            self.notes.push((i, line));
                        }
                    }
                    if !self.dialogs.contains(&(d as usize)) {
                        let mut title = [0u16; 128];
                        let n = unsafe { GetWindowTextW(d, title.as_mut_ptr(), title.len() as i32) }.max(0) as usize;
                        self.notes.push((
                            i,
                            format!(
                                "session: player {}'s game shows a dialog box {:?} ({w}x{h}): centred over its pane, above the session's window, for the player to answer",
                                i + 1,
                                String::from_utf16_lossy(&title[..n])
                            ),
                        ));
                    }
                }
            }
            if !self.dialogs.is_empty() {
                let fg = unsafe { GetForegroundWindow() };
                let (fg_orphaned, own_game) = is_orphaned_foreground(fg, instances);
                if let Some((target, next_pane)) = dialog_closed_focus(&self.dialogs, &alive, fg as usize, fg_orphaned, self.hwnd as usize) {
                    restore_dialog_focus(target as HWND, fg, own_game);
                    match next_pane {
                        Some(p) => self.notes.push((p, format!("session: startup dialog closed; focusing player {}'s remaining dialog box", p + 1))),
                        None => self.notes.push((0, "session: startup dialog closed; restored focus to the session's window".into())),
                    }
                }
            }
            self.dialogs = alive.into_iter().map(|(_, h)| h).collect();
        }

        /// Says in each empty pane what's going on there (`pane_labels`), repainted when
        /// that changes, and in the copy's log.
        fn label_panes(&mut self, instances: &[InstanceConn], waiting: &[PaneRect]) {
            let mut state: Vec<(PaneRect, PaneState)> = (0..instances.len())
                .map(|i| {
                    let pane = self.display.get(i).map(|d| d.0).unwrap_or(super::HIDDEN);
                    let shown = self.shown.get(i).and_then(Option::as_ref);
                    let window = shown.is_some();
                    let drawn = shown.is_some_and(|s| s.drawn) || self.gpu.as_ref().is_some_and(|g| g.live(i));
                    let what = if instances[i].gone {
                        PaneState::Closed
                    } else if drawn || (self.pane_allows_dwm(i) && window) {
                        PaneState::Game
                    } else {
                        PaneState::Starting
                    };
                    (pane, what)
                })
                .collect();
            state.extend(waiting.iter().map(|&p| (p, PaneState::Waiting)));
            let labels = pane_labels(&state);
            let mut new_notes = Vec::new();
            {
                let Ok(mut held) = self.data().labels.lock() else { return };
                if *held == labels {
                    return;
                }
                for (i, _, text) in &labels {
                    if !held.iter().any(|(j, _, t)| j == i && t == text) {
                        new_notes.push((*i, format!("session: player {}'s pane shows no game; it says {text:?}", i + 1)));
                    }
                }
                *held = labels;
            }
            self.notes.extend(new_notes);
            unsafe { windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, std::ptr::null(), 1) };
            self.sync_transparency();
        }

        /// Releases every key and mouse button currently held in game windows on this output.
        pub fn release_all_pressed(&mut self, focus: usize) {
            if !self.pressed.is_empty() {
                self.notes.push((focus, format!("session: the session's window lost the keyboard: {} key(s) and button(s) still down in the games let go", self.pressed.len())));
            }
            for (held, hwnd, lp) in self.pressed.drain(..) {
                let (msg, w, l) = release_of(held, lp);
                unsafe { PostMessageW(hwnd as HWND, msg, w, l) };
            }
        }

        pub(super) fn has_pressed(&self, held: Held) -> bool {
            self.pressed.iter().any(|(h, _, _)| *h == held)
        }

        /// Delivers a key/button release to whichever game window on this output got the press.
        #[allow(clippy::too_many_arguments)]
        pub(super) fn handle_release(&mut self, ev: ForwardedInput, held: Held, focus: usize, is_focus_out: bool, forward_kb: bool, forward_mouse: bool, instances: &[InstanceConn]) {
            let Some(i) = self.pressed.iter().position(|(h, _, _)| *h == held) else { return };
            let (_, hwnd, lp) = self.pressed.swap_remove(i);
            let here = self.shown.get(focus).and_then(|s| s.as_ref()).map(|s| s.source as isize);
            let allow = match ev {
                ForwardedInput::Key { .. } => forward_kb,
                ForwardedInput::Mouse { .. } => forward_mouse,
                ForwardedInput::ReleaseAll => false,
            };
            if allow && is_focus_out && here == Some(hwnd) && self.forward_event(ev, focus, instances) {
                return;
            }
            let (msg, w, lp) = match ev {
                ForwardedInput::Mouse { msg, w, .. } => (msg, w, lp),
                ForwardedInput::Key { msg, w, l } => (msg, w, l | peerparty_protocol::session::FORWARDED_KEY),
                ForwardedInput::ReleaseAll => return,
            };
            unsafe { PostMessageW(hwnd as HWND, msg, w, lp) };
        }

        /// Forwards a single keyboard or mouse event to pane `focus` hosted on this output.
        /// Returns false when nothing received the event.
        pub(super) fn forward_event(&mut self, ev: ForwardedInput, focus: usize, instances: &[InstanceConn]) -> bool {
            match ev {
                ForwardedInput::Mouse { msg, w, cx, cy, is_wheel, is_button_down, .. } => {
                    let Some(Some(s)) = self.shown.get(focus) else { return false };
                    let src = s.source as HWND;
                    // A click or wheel turn on the bars beside the frames, or on an empty
                    // grid cell, is on nothing of the game's: dropped, not moved onto the
                    // frames' edge.
                    let clicks = is_button_down || is_wheel || matches!(msg, WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK);
                    if clicks && !on_frames(s.dest, cx, cy) {
                        // The first few, for the log.
                        static TOLD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                        if TOLD.fetch_add(1, Ordering::Relaxed) < 3 {
                            let d = s.dest;
                            self.notes.push((focus, format!("session: a click at ({cx}, {cy}) beside the frames (drawn at {}x{} at ({}, {})) went to no game", d.width, d.height, d.x, d.y)));
                        }
                        return false;
                    }
                    let dest = s.dest;
                    let uv = s.uv;
                    let rot = s.rotation;
                    let Some((gx, gy, sx, sy)) = in_dpi_of(src, || {
                        let (cw, ch) = client_size(src);
                        let (gx, gy) = map_point_to_source_uv_rotated(cx, cy, dest, uv, cw, ch, rot)?;
                        let mut screen_pt = POINT { x: gx, y: gy };
                        unsafe { ClientToScreen(src, &mut screen_pt) };
                        Some((gx, gy, screen_pt.x, screen_pt.y))
                    }) else {
                        return false;
                    };
                    let screen_pt = POINT { x: sx, y: sy };
                    if self.cursor_screen.len() <= focus {
                        self.cursor_screen.resize(focus + 1, None);
                    }
                    self.cursor_screen[focus] = Some((screen_pt.x, screen_pt.y));
                    let lp = if is_wheel {
                        ((screen_pt.x as u16 as u32) | ((screen_pt.y as u16 as u32) << 16)) as LPARAM
                    } else {
                        ((gx as u16 as u32) | ((gy as u16 as u32) << 16)) as LPARAM
                    };
                    if let Some(held) = pressed(&ev) {
                        self.press(held, src as isize, lp);
                    }
                    // True QS_MOUSEMOVE-style coalescing: keep at most one WM_MOUSEMOVE in
                    // flight in the game's posted queue once its hook acknowledges moves;
                    // the hook refreshes lparam from the live hardware cursor on delivery.
                    if msg == WM_MOUSEMOVE
                        && let Some(ch) = instances.get(focus).and_then(|inst| inst.input.as_ref()).and_then(|b| b.cursor_channel())
                    {
                        let seq = ch.record_move(w as u32, gx, gy);
                        if self.last_move_posted.len() <= focus {
                            self.last_move_posted.resize(focus + 1, 0);
                            self.last_move_at.resize(focus + 1, Instant::now());
                        }
                        let last = self.last_move_posted[focus];
                        let in_flight = ch.coalescing_active()
                            && last != 0
                            && !ch.is_move_acked(last)
                            && self.last_move_at[focus].elapsed() < Duration::from_millis(16);
                        if in_flight {
                            return true;
                        }
                        self.last_move_posted[focus] = seq;
                        self.last_move_at[focus] = Instant::now();
                    }
                    unsafe { PostMessageW(src, msg, w, lp) };
                }
                ForwardedInput::Key { msg, w, l } => {
                    let Some(Some(s)) = self.shown.get(focus) else { return false };
                    let src = s.source as isize;
                    // This window's message loop already made the key's WM_CHAR, posted
                    // next: the mark keeps the game's TranslateMessage from making it
                    // again (the hook, window.rs `forwarded_key`).
                    let l = if msg == WM_CHAR { l } else { l | peerparty_protocol::session::FORWARDED_KEY };
                    if let Some(held) = pressed(&ev) {
                        self.press(held, src, l);
                    }
                    unsafe { PostMessageW(src as HWND, msg, w, l) };
                }
                ForwardedInput::ReleaseAll => return false,
            }
            true
        }

        /// `held` went down in the game window `hwnd` (with `lp`, for its release).
        fn press(&mut self, held: Held, hwnd: isize, lp: LPARAM) {
            self.pressed.retain(|(h, _, _)| *h != held);
            if self.pressed.len() < 64 {
                self.pressed.push((held, hwnd, lp));
            }
        }

        fn update(&mut self, i: usize, display_pane: PaneRect, viewport: Option<(u32, u32)>, force: bool, log: bool) {
            let dwm = dwm();
            // The frames the window draws itself are fitted by their own size: the game
            // may draw at a size its window and viewport don't say.
            let frames = self.surfaces.get(i).and_then(|(_, s)| s.as_ref()).map(|s| s.size).filter(|s| s.0 > 0 && s.1 > 0);
            let Some(s) = self.shown[i].as_mut() else { return };
            let client = client_size(s.source as HWND);
            let dwm_src = match dwm {
                Some(d) if s.thumbnail != 0 => dwm_source_size(d, s.thumbnail),
                _ => (0, 0),
            };
            let src_size = frames.unwrap_or_else(|| effective_source_size(client, dwm_src, viewport));
            let (dest, uv) = compute_fit_rotated(display_pane, src_size.0, src_size.1, s.fit, s.rotation);
            if !force && s.display_pane == display_pane && s.dest == dest && s.uv == uv && s.src_size == src_size {
                return;
            }
            if log && (s.dest != dest || s.uv != uv || s.src_size != src_size) {
                let from = match (frames, viewport) {
                    (Some(_), _) => "its frames".to_string(),
                    (None, Some(v)) if v == src_size => "the game's viewport".to_string(),
                    _ => format!("its window (client {}x{}, thumbnail {}x{})", client.0, client.1, dwm_src.0, dwm_src.1),
                };
                let d = dest;
                self.notes.push((
                    i,
                    format!(
                        "session: pane {}x{} at ({}, {}); {}x{} from {from}, drawn at {}x{} at ({}, {})",
                        display_pane.width, display_pane.height, display_pane.x, display_pane.y, src_size.0, src_size.1, d.width, d.height, d.x, d.y
                    ),
                ));
            }
            let allow_dwm = self.pane_allows_dwm(i);
            let Some(s) = self.shown[i].as_mut() else { return };
            s.display_pane = display_pane;
            s.dest = dest;
            s.uv = uv;
            s.src_size = src_size;
            s.dwm_allowed = allow_dwm;
            // Register DWM thumbnails only when explicitly requested (`PEERPARTY_COMPOSITOR=dwm`)
            // or after GPU capture fails for this pane; otherwise unregister any lingering handle.
            if s.drawn || !allow_dwm {
                if s.thumbnail != 0 {
                    if let Some(dwm) = dwm {
                        unsafe { (dwm.unregister)(s.thumbnail) };
                    }
                    s.thumbnail = 0;
                }
                return;
            }
            let visible = super::dwm_thumbnail_visible(allow_dwm, self.stage_transform.is_some(), dest);
            if visible && s.thumbnail == 0
                && let Some(dwm) = dwm
            {
                let mut thumb: Thumbnail = 0;
                if unsafe { (dwm.register)(self.hwnd, s.source as HWND, &mut thumb) } >= 0 {
                    s.thumbnail = thumb;
                }
            }
            let (w, h) = (i32::try_from(dest.width).unwrap_or(i32::MAX), i32::try_from(dest.height).unwrap_or(i32::MAX));
            let props = ThumbnailProperties {
                flags: DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY,
                destination: RECT { left: dest.x, top: dest.y, right: dest.x.saturating_add(w), bottom: dest.y.saturating_add(h) },
                source: RECT { left: 0, top: 0, right: 0, bottom: 0 },
                opacity: 255,
                visible: BOOL::from(visible),
                client_area_only: 1,
            };
            if let Some(dwm) = dwm.filter(|_| s.thumbnail != 0) {
                unsafe { (dwm.update)(s.thumbnail, &props) };
            }
        }

        #[allow(dead_code)]
        pub fn has_window(&self, i: usize) -> bool {
            self.shown.get(i).is_some_and(Option::is_some)
        }

        /// Updates local stage state and DWM thumbnail suppression without waking `Gpu`
        /// separately (used by `swap_underlay_to_overlay` for an atomic single-Present handoff).
        pub fn apply_stage_local(&mut self, stage: Option<crate::host::gpu::StageTransform>) {
            let changed = self.stage_transform != stage;
            self.stage_transform = stage;
            self.data().stage_active.store(stage.is_some(), Ordering::Release);
            if !changed {
                return;
            }
            if stage.is_none() {
                unsafe { windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, std::ptr::null(), 1) };
            }
            let Some(dwm) = dwm() else { return };
            for i in 0..self.shown.len() {
                let allow_dwm = self.pane_allows_dwm(i);
                let Some(s) = self.shown[i].as_mut() else { continue };
                s.dwm_allowed = allow_dwm;
                if s.drawn || !allow_dwm {
                    if s.thumbnail != 0 {
                        unsafe { (dwm.unregister)(s.thumbnail) };
                        s.thumbnail = 0;
                    }
                    continue;
                }
                let visible = super::dwm_thumbnail_visible(allow_dwm, stage.is_some(), s.dest);
                if visible && s.thumbnail == 0 {
                    let mut thumb: Thumbnail = 0;
                    if unsafe { (dwm.register)(self.hwnd, s.source as HWND, &mut thumb) } >= 0 {
                        s.thumbnail = thumb;
                    }
                }
                if s.thumbnail != 0 {
                    let (w, h) = (i32::try_from(s.dest.width).unwrap_or(i32::MAX), i32::try_from(s.dest.height).unwrap_or(i32::MAX));
                    let props = ThumbnailProperties {
                        flags: DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY,
                        destination: RECT { left: s.dest.x, top: s.dest.y, right: s.dest.x.saturating_add(w), bottom: s.dest.y.saturating_add(h) },
                        source: RECT { left: 0, top: 0, right: 0, bottom: 0 },
                        opacity: 255,
                        visible: BOOL::from(visible),
                        client_area_only: 1,
                    };
                    unsafe { (dwm.update)(s.thumbnail, &props) };
                }
            }
        }

        /// Updates the stage zoom transform for GPU panes, suppressing DWM fallback
        /// thumbnails while zoomed out so they cannot composite above DirectComposition.
        pub fn set_stage_transform(&mut self, stage: Option<crate::host::gpu::StageTransform>) {
            if let Some(gpu) = self.gpu.as_ref() {
                gpu.set_stage_transform(stage);
            }
            self.apply_stage_local(stage);
        }
    }

    impl Drop for HostWindow {
        fn drop(&mut self) {
            if self.confined.is_some() {
                unsafe { ClipCursor(std::ptr::null()) };
            }
            let last_output = if let Ok(mut list) = compositor_hwnds().lock() {
                list.retain(|&h| h != self.hwnd as usize);
                list.is_empty()
            } else {
                true
            };
            if last_output {
                HIDE_POINTER.store(false, Ordering::Relaxed);
                OVERLAY_OWNS_POINTER.store(false, Ordering::Relaxed);
                IDLE_HIDE_POINTER.store(false, Ordering::Relaxed);
                CONFINED_POINTER.store(false, Ordering::Relaxed);
                FORCE_HIDE_POINTER.store(false, Ordering::Relaxed);
                if let Some(old) = take_game_cursor(0, 0, None) {
                    if !self.borrowed {
                        unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW)) };
                    }
                    drop_game_cursor(old);
                }
            }
            if self.borrowed {
                // Keep the persistent window and its live `Gpu` alive: reset session panes
                // and overlay state, restore surviving game windows, and hand `Gpu` back to
                // `shell_win` synchronously before freeing `self.wdata`.
                if let Some(g) = self.gpu.as_ref() {
                    g.reset_for_launcher();
                }
                for s in self.shown.drain(..).flatten() {
                    if s.thumbnail != 0
                        && let Some(dwm) = dwm()
                    {
                        unsafe { (dwm.unregister)(s.thumbnail) };
                    }
                    let src = s.source as HWND;
                    if unsafe { IsWindow(src) } != 0 && unsafe { IsHungAppWindow(src) } == 0 {
                        unsafe {
                            let want_ex = (s.style.1 & !(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)) | WS_EX_APPWINDOW;
                            let visible = IsWindowVisible(src) != 0;
                            if visible {
                                ShowWindowAsync(src, SW_HIDE);
                            }
                            SetWindowLongW(src, GWL_STYLE, s.style.0 as i32);
                            SetWindowLongW(src, GWL_EXSTYLE, want_ex as i32);
                            SetWindowPos(src, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_ASYNCWINDOWPOS);
                            ShowWindowAsync(src, SW_SHOWNOACTIVATE);
                        }
                    }
                }
                let mut params = crate::ui::shell_win::RestoreParams {
                    gpu: self.gpu.take(),
                    keep_fullscreen: crate::host::has_pending_split_switch(),
                    defer_geometry: true,
                };
                unsafe {
                    SendMessageW(
                        self.hwnd,
                        crate::ui::shell_win::WM_APP_RESTORE_TO_LAUNCHER,
                        0,
                        &mut params as *mut crate::ui::shell_win::RestoreParams as LPARAM,
                    );
                }
                // If `SendMessageW` couldn't deliver (window already gone), drop `params.gpu` cleanly.
                drop(params.gpu.take());
                unsafe {
                    if !self.wdata.is_null() {
                        drop(Box::from_raw(self.wdata));
                        self.wdata = std::ptr::null_mut();
                    }
                }
                return;
            }
            // The drawing thread goes before the window it draws in; one that won't stop
            // keeps the window (hidden), rather than presenting to a destroyed one.
            let stopped = self.gpu.as_mut().is_none_or(|g| g.stop());
            self.gpu = None;
            for s in self.shown.drain(..).flatten() {
                if s.thumbnail != 0
                    && let Some(dwm) = dwm()
                {
                    unsafe { (dwm.unregister)(s.thumbnail) };
                }
                // A game still running gets its window back as it was: its frame, its
                // taskbar button, shown (it ends up on its own if the session's window
                // goes first).
                let src = s.source as HWND;
                if unsafe { IsWindow(src) } != 0 && unsafe { IsHungAppWindow(src) } == 0 {
                    unsafe {
                        // `s.style.1` may already carry `WS_EX_TOOLWINDOW` from the hook's
                        // `CreateWindowEx` containment: always clear it and toggle visibility
                        // so Windows Shell restores the game's taskbar button.
                        let want_ex = (s.style.1 & !(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)) | WS_EX_APPWINDOW;
                        let visible = IsWindowVisible(src) != 0;
                        if visible {
                            ShowWindowAsync(src, SW_HIDE);
                        }
                        SetWindowLongW(src, GWL_STYLE, s.style.0 as i32);
                        SetWindowLongW(src, GWL_EXSTYLE, want_ex as i32);
                        SetWindowPos(src, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_ASYNCWINDOWPOS);
                        ShowWindowAsync(src, SW_SHOWNOACTIVATE);
                    }
                }
            }
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                if stopped {
                    DestroyWindow(self.hwnd);
                } else {
                    ShowWindow(self.hwnd, SW_HIDE);
                }
                if !self.wdata.is_null() {
                    drop(Box::from_raw(self.wdata));
                    self.wdata = std::ptr::null_mut();
                }
                if !self.icon_big.is_null() {
                    DestroyIcon(self.icon_big);
                }
                if !self.icon_small.is_null() {
                    DestroyIcon(self.icon_small);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_mouse_move_that_doesnt_move_is_left_out() {
            let last = AtomicU64::new(NO_CLICK);
            assert!(moved(&last, 1146, 816), "the first move moves");
            assert!(!moved(&last, 1146, 816), "Windows' move to where it is");
            assert!(moved(&last, 1147, 816));
            assert!(moved(&last, -3, 816), "a move left of the window");
            assert!(!moved(&last, -3, 816));
        }

        #[test]
        fn the_thumbnail_properties_are_dwms() {
            assert_eq!(std::mem::size_of::<ThumbnailProperties>(), 45);
            assert_eq!(std::mem::offset_of!(ThumbnailProperties, opacity), 36);
            assert_eq!(std::mem::offset_of!(ThumbnailProperties, visible), 37);
            assert_eq!(std::mem::offset_of!(ThumbnailProperties, client_area_only), 41);
            assert!(dwm().is_some(), "dwmapi.dll's thumbnail calls, from System32");
        }

        #[test]
        fn compositor_style_has_zero_border() {
            let mut r = RECT { left: 0, top: 0, right: 3440, bottom: 1440 };
            assert_ne!(unsafe { AdjustWindowRectEx(&mut r, COMPOSITOR_STYLE, 0, WS_EX_APPWINDOW) }, 0);
            assert_eq!((r.left, r.top, r.right, r.bottom), (0, 0, 3440, 1440));
        }

        #[test]
        fn clicks_pack_with_their_sign() {
            for (x, y) in [(0, 0), (1919, 1079), (-5, 7), (32767, -32768)] {
                assert_eq!(unpack(pack(x, y)), Some((x, y)));
            }
            assert_eq!(unpack(NO_CLICK), None);
        }

        /// A release is paired with its press: the same key, the same mouse button.
        #[test]
        fn presses_and_releases_pair_up() {
            let key = |msg, w| ForwardedInput::Key { msg, w, l: 0 };
            let mouse = |msg, w, down| ForwardedInput::Mouse { monitor: 0, msg, w, cx: 0, cy: 0, is_wheel: false, is_button_down: down };
            assert_eq!(pressed(&key(WM_KEYDOWN, 0x57)), Some(Held::Key(0x57)));
            assert_eq!(released(&key(WM_KEYUP, 0x57)), Some(Held::Key(0x57)));
            assert_eq!(pressed(&key(WM_SYSKEYDOWN, 0x12)), released(&key(WM_SYSKEYUP, 0x12)));
            assert_eq!(pressed(&key(WM_CHAR, 0x61)), None);
            assert_eq!(released(&key(WM_KEYDOWN, 0x57)), None);
            assert_eq!(pressed(&mouse(WM_LBUTTONDOWN, 0, true)), released(&mouse(WM_LBUTTONUP, 0, false)));
            assert_eq!(pressed(&mouse(WM_RBUTTONDBLCLK, 0, false)), released(&mouse(WM_RBUTTONUP, 0, false)), "a double click presses too");
            assert_ne!(pressed(&mouse(WM_XBUTTONDOWN, 1 << 16, true)), released(&mouse(WM_XBUTTONUP, 2 << 16, false)), "X1 isn't X2");
            assert_eq!(pressed(&mouse(WM_MOUSEMOVE, 0, false)), None);
            assert_eq!(released(&mouse(WM_MOUSEMOVE, 0, false)), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::ipc::HostMsg;
    use peerparty_protocol::session::{InstanceId, InstanceSpec};

    fn r(x: i32, y: i32, width: u32, height: u32) -> PaneRect {
        PaneRect { x, y, width, height }
    }

    const HD: MonitorBounds = MonitorBounds { x: 0, y: 0, width: 1920, height: 1080, dpi: 96 };

    /// `--monitor`'s numbers: the main monitor 1, the rest left to right, then top down.
    #[test]
    fn monitors_numbered_main_first_then_left_to_right() {
        let at = |x: i32, y: i32| MonitorBounds { x, y, ..HD };
        let found = vec![(false, at(1920, 0)), (false, at(-1920, 0)), (true, at(0, 0)), (false, at(0, -1080))];
        let v = in_order(found);
        assert_eq!(v.iter().map(|b| (b.x, b.y)).collect::<Vec<_>>(), [(0, 0), (-1920, 0), (0, -1080), (1920, 0)]);
        assert!(!MonitorBounds::all().is_empty(), "always one, the main one at least");
        let (main, why) = MonitorBounds::numbered(Some(99));
        assert_eq!(main, MonitorBounds::all()[0]);
        assert!(why.is_some_and(|w| w.contains("monitor 99")));
        assert_eq!(MonitorBounds::numbered(None), (MonitorBounds::all()[0], None));
    }

    #[test]
    fn layouts_switch_live() {
        let mut c = CompositorWindow::new(LayoutPreset::Horizontal, HD, 2);
        assert_eq!(c.panes(), [r(0, 0, 960, 1080), r(960, 0, 960, 1080)]);
        c.set_layout(LayoutPreset::Vertical);
        assert_eq!(c.panes(), [r(0, 0, 1920, 540), r(0, 540, 1920, 540)]);
        assert_eq!(c.cycle_layout(), &LayoutPreset::Grid2x2);
        assert_eq!(c.panes(), [r(0, 0, 960, 540), r(960, 0, 960, 540)]);
        assert_eq!(c.cycle_layout(), &LayoutPreset::Horizontal, "round again");
        assert_eq!(c.cycle_layout(), &LayoutPreset::Vertical);
        c.set_layout(LayoutPreset::Custom(vec![r(0, 0, 1280, 1080), r(1280, 0, 640, 360)]));
        assert_eq!(c.panes()[1], r(1280, 0, 640, 360));
        assert_eq!(c.cycle_layout(), &LayoutPreset::Horizontal, "a custom layout goes on to side by side");
        c.set_layout(LayoutPreset::Single);
        assert_eq!(c.panes(), [r(0, 0, 1920, 1080); 2]);
        c.set_count(3);
        c.set_layout(LayoutPreset::TopTwo);
        assert_eq!(c.panes(), [r(0, 0, 960, 540), r(960, 0, 960, 540), r(0, 540, 1920, 540)]);
        assert_eq!(c.cycle_layout(), &LayoutPreset::BottomTwo);
        assert_eq!(c.panes(), [r(0, 0, 1920, 540), r(0, 540, 960, 540), r(960, 540, 960, 540)]);
        assert_eq!(c.cycle_layout(), &LayoutPreset::Horizontal);
        c.set_count(4);
        c.set_layout(LayoutPreset::Grid2x2);
        assert_eq!(c.panes().len(), 4);
        assert_eq!(c.panes()[3], r(960, 540, 960, 540));
    }

    /// The focused pane: chosen, kept within the panes, zoomed onto the whole window, and
    /// told the whole window while zoomed (the others keep their panes).
    #[test]
    fn focus_and_zoom() {
        let mut c = CompositorWindow::new(LayoutPreset::Grid2x2, HD, 4);
        assert_eq!(c.focused(), 0);
        assert!(c.focus_pane(3));
        assert!(!c.focus_pane(4), "no fifth pane");
        assert_eq!(c.focused(), 3);
        assert_eq!(c.pane_at(1000, 600), Some(3));
        assert_eq!(c.pane_at(10, 10), Some(0));
        assert_eq!(c.pane_at(1920, 10), None, "right of the window");
        c.set_zoomed(true);
        assert!(c.zoomed());
        assert_eq!(c.display_panes(), [HIDDEN, HIDDEN, HIDDEN, r(0, 0, 1920, 1080)]);
        assert_eq!(c.panes()[3], r(960, 540, 960, 540), "the layout stays");
        assert_eq!(c.told_panes()[3], r(0, 0, 1920, 1080), "the zoomed game is told the whole window");
        assert_eq!(c.told_panes()[0], c.panes()[0], "the others keep theirs");
        assert_eq!(c.pane_at(10, 10), Some(3), "zoomed, the whole window is its");
        c.set_zoomed(false);
        assert_eq!(c.display_panes(), c.panes());
        assert_eq!(c.told_panes(), c.panes());
        c.set_count(2);
        assert_eq!(c.focused(), 1, "the focus stays on a pane there is");
    }

    /// Panes are physical pixels: a 4K monitor at 200% has twice the 1080p one's, and
    /// a monitor left of the main one puts them at negative x on screen.
    #[test]
    fn panes_follow_the_monitor_and_its_scale() {
        let uhd = MonitorBounds { x: -3840, y: 0, width: 3840, height: 2160, dpi: 192 };
        assert_eq!((uhd.scale(), uhd.logical_size()), (2.0, (1920, 1080)));
        let qhd = MonitorBounds { x: 0, y: 0, width: 2560, height: 1440, dpi: 144 };
        assert_eq!((qhd.scale(), qhd.logical_size()), (1.5, (1707, 960)));
        assert_eq!(HD.scale(), 1.0);
        let mut c = CompositorWindow::new(LayoutPreset::Horizontal, HD, 2);
        c.set_bounds(uhd);
        assert_eq!(c.panes(), [r(0, 0, 1920, 2160), r(1920, 0, 1920, 2160)]);
        assert_eq!(c.screen_pane(1), Some(r(-1920, 0, 1920, 2160)));
        assert_eq!(c.screen_pane(2), None);
        c.set_bounds(qhd);
        c.set_layout(LayoutPreset::Grid2x2);
        assert_eq!(c.panes()[1], r(1280, 0, 1280, 720));
        assert!(!c.tick(), "no window, nothing of its own changed");
        assert_eq!(c.hwnd(), 0);
    }

    /// Each copy is told its pane and a virtual screen its size, once; a layout change
    /// tells them again, and a copy that ended isn't sent anything.
    #[test]
    fn copies_are_told_their_panes() {
        let mut instances: Vec<InstanceConn> = (0..2).map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i))).collect();
        let mut c = CompositorWindow::new(LayoutPreset::Horizontal, MonitorBounds { x: 100, y: 0, width: 1920, height: 1080, dpi: 120 }, 2);
        assert_eq!(c.sync_instances(&mut instances), 2);
        let s = &instances[1].spec;
        assert_eq!((s.pane, s.virtual_width, s.virtual_height, s.dpi, s.focus_spoof), (Some(r(1060, 0, 960, 1080)), Some(960), Some(1080), Some(120), true));
        assert_eq!(c.sync_instances(&mut instances), 0, "nothing changed");
        c.set_layout(LayoutPreset::Vertical);
        instances[0].end();
        assert_eq!(c.sync_instances(&mut instances), 1, "the copy still running");
        assert_eq!(instances[0].spec.pane, Some(r(100, 0, 1920, 540)), "the ended one's spec follows anyway");
        assert_eq!(HostMsg::Instance(instances[1].spec.clone()).to_json().get("spec").get("virtual_height").as_u64(), Some(540));
        // A copy alone has no one to hide its focus from.
        let mut one = vec![InstanceConn::detached(InstanceSpec::solo(InstanceId(0), 0))];
        let mut c = CompositorWindow::new(LayoutPreset::Single, HD, 1);
        c.sync_instances(&mut one);
        assert!(!one[0].spec.focus_spoof);
        assert_eq!(one[0].spec.pane, Some(r(0, 0, 1920, 1080)));
        // Instances added: a pane each.
        one.push(InstanceConn::detached(InstanceSpec::solo(InstanceId(1), 1)));
        c.set_layout(LayoutPreset::Horizontal);
        c.sync_instances(&mut one);
        assert_eq!(c.panes().len(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn a_dialog_box_sits_in_the_middle_of_its_pane() {
        // The right half of a 3440x1440 window, a 300x130 prompt.
        assert_eq!(win::dialog_spot(r(1720, 0, 1720, 1440), (300, 130)), (1720 + 710, 655));
        // Bigger than its pane: from the pane's top left, never outside it to the left.
        assert_eq!(win::dialog_spot(r(100, 50, 200, 100), (300, 130)), (100, 50));
    }

    #[cfg(windows)]
    #[test]
    fn closing_a_dialog_focuses_next_dialog_or_restores_compositor() {
        const COMP: usize = 0x9999;
        // No dialog closed -> no focus change.
        assert_eq!(win::dialog_closed_focus(&[0x10], &[(0, 0x10)], 0, true, COMP), None);
        // Pane 0's dialog closed while pane 1 still has a dialog open -> focus pane 1's dialog.
        assert_eq!(win::dialog_closed_focus(&[0x10, 0x20], &[(1, 0x20)], 0, true, COMP), Some((0x20, Some(1))));
        assert_eq!(win::dialog_closed_focus(&[0x10, 0x20], &[(1, 0x20)], COMP, false, COMP), Some((0x20, Some(1))));
        // Remaining dialog already focused -> no redundant change.
        assert_eq!(win::dialog_closed_focus(&[0x10, 0x20], &[(1, 0x20)], 0x20, false, COMP), None);
        // Last dialog closed with orphaned foreground (NULL / desktop / hidden game) -> compositor.
        assert_eq!(win::dialog_closed_focus(&[0x20], &[], 0, true, COMP), Some((COMP, None)));
        // User deliberately Alt+Tabbed to another app -> never steal focus.
        assert_eq!(win::dialog_closed_focus(&[0x20], &[], 0xBEEF, false, COMP), None);
        assert_eq!(win::dialog_closed_focus(&[0x10, 0x20], &[(1, 0x20)], 0xBEEF, false, COMP), None);
    }

    #[cfg(windows)]
    #[test]
    fn empty_panes_say_why() {
        let p = r(0, 0, 100, 100);
        let q = r(100, 0, 100, 100);
        let hidden = r(0, 0, 0, 0);
        use win::PaneState::*;
        // Showing a game, ended, starting, ended while another pane is zoomed, and not
        // started yet.
        let got = win::pane_labels(&[(p, Game), (q, Closed), (p, Starting), (hidden, Closed), (q, Waiting)]);
        assert_eq!(got.iter().map(|(i, rect, _)| (*i, *rect)).collect::<Vec<_>>(), vec![(1, q), (2, p), (4, q)]);
        assert!(got[0].2.contains('2') && got[1].2.contains('3') && got[2].2.contains('5'), "{got:?}");
        assert_ne!(got[0].2, got[1].2);
        assert_ne!(got[1].2, got[2].2);
    }

    #[test]
    fn thumbnails_preserve_aspect_without_stretching() {
        // Matching aspect fills edge-to-edge.
        let half = r(0, 0, 1720, 1440);
        assert_eq!(fit_aspect(half, 1720, 1440), half);
        // 16:9 inside a tall side-by-side pane: letterboxed vertically, centered.
        let fitted = fit_aspect(r(0, 0, 960, 1080), 1920, 1080);
        assert_eq!(fitted, r(0, 270, 960, 540));
        // 16:9 inside a super-wide top/bottom ultrawide pane (3440x720): pillarboxed horizontally, centered.
        let fitted = fit_aspect(r(0, 720, 3440, 720), 1920, 1080);
        assert_eq!(fitted, r(1080, 720, 1280, 720));
        // Unknown source size falls back to filling the pane.
        assert_eq!(fit_aspect(half, 0, 0), half);
        // Effective source size prefers reported backbuffer viewport, then client, then DWM.
        assert_eq!(effective_source_size((1720, 1440), (1720, 1440), Some((1280, 720))), (1280, 720));
        assert_eq!(effective_source_size((1698, 1097), (1720, 1440), None), (1698, 1097));
        assert_eq!(effective_source_size((0, 0), (1280, 720), None), (1280, 720));
        // Point mapping maps compositor client coords inside a letterboxed thumbnail back to game client coords.
        let letterboxed = r(1720, 236, 1720, 968);
        assert_eq!(map_point_to_source(1720, 236, letterboxed, 1280, 720), Some((0, 0)));
        assert_eq!(map_point_to_source(2580, 720, letterboxed, 1280, 720), Some((640, 360)));
        assert_eq!(map_point_to_source(1720, 0, letterboxed, 1280, 720), Some((0, 0)), "clamped from top bar");

        // Fill mode crops evenly without distortion, and inverse UV mapping lands in the visible middle.
        let (dest, uv) = compute_fit(r(0, 0, 960, 1080), 1920, 1080, PaneFit::Fill);
        assert_eq!(dest, r(0, 0, 960, 1080));
        assert!((uv[0] - 0.25).abs() < 0.001 && (uv[2] - 0.75).abs() < 0.001);
        assert_eq!(uv[1], 0.0);
        assert_eq!(uv[3], 1.0);
        assert_eq!(map_point_to_source_uv(0, 0, dest, uv, 1920, 1080), Some((480, 0)));
        assert_eq!(map_point_to_source_uv(480, 540, dest, uv, 1920, 1080), Some((960, 540)));

        // Z-ordered hit-testing: PiP inset on top of full-screen pane wins hits inside it.
        let mut pip = CompositorWindow::new(LayoutPreset::Slots(LayoutPreset::pip_slots(2)), HD, 2);
        assert_eq!(pip.pane_at(100, 100), Some(0));
        assert_eq!(pip.pane_at(1600, 900), Some(1), "PiP pane on top wins click");
        // Virtual aspect override changes what virtual size the copy is told.
        let mut slots = pip.slots().to_vec();
        slots[0].aspect = peerparty_protocol::session::VirtualAspect::Ratio { num: 4, den: 3 };
        pip.set_layout(LayoutPreset::Slots(slots));
        assert_eq!(pip.virtual_size(0), Some((1440, 1080)));
    }

    #[test]
    fn multi_monitor_splits_panes_across_monitors_with_independent_bounds_and_dpi() {
        let tv = MonitorBounds { x: 0, y: 0, width: 3840, height: 2160, dpi: 192 };
        let deck = MonitorBounds { x: 3840, y: 400, width: 1280, height: 800, dpi: 96 };
        let mut c = CompositorWindow::new_multi(LayoutPreset::MultiMonitor, vec![tv, deck], 3);
        assert_eq!(c.monitors().len(), 2);
        // 3 players across 2 monitors: 2 on TV (side by side), 1 full-screen on Deck.
        assert_eq!(c.pane_monitor(0), 0);
        assert_eq!(c.pane_monitor(1), 0);
        assert_eq!(c.pane_monitor(2), 1);
        assert_eq!(c.panes()[0], r(0, 0, 1920, 2160));
        assert_eq!(c.panes()[1], r(1920, 0, 1920, 2160));
        assert_eq!(c.panes()[2], r(0, 0, 1280, 800));
        assert_eq!(c.screen_pane(2), Some(r(3840, 400, 1280, 800)));
        assert_eq!(c.pane_at_on(0, 2000, 500), Some(1));
        assert_eq!(c.pane_at_on(1, 500, 500), Some(2));
        assert_eq!(c.pane_at_on(1, 2000, 500), None);
        // Syncing instances sends each copy its hosting monitor's screen rect and DPI.
        let mut instances: Vec<InstanceConn> = (0..3).map(|i| InstanceConn::detached(InstanceSpec::solo(InstanceId(i), i))).collect();
        assert_eq!(c.sync_instances(&mut instances), 3);
        assert_eq!(instances[0].spec.dpi, Some(192));
        assert_eq!(instances[2].spec.dpi, Some(96));
        assert_eq!(instances[2].spec.pane, Some(r(3840, 400, 1280, 800)));
        // Zooming pane 2 fills monitor 1 and hides panes on monitor 0.
        c.focus_pane(2);
        c.set_zoomed(true);
        assert_eq!(c.display_panes(), [HIDDEN, HIDDEN, r(0, 0, 1280, 800)]);
        assert_eq!(c.pane_at_on(0, 500, 500), None);
        assert_eq!(c.pane_at_on(1, 500, 500), Some(2));
        // Cycling layouts includes MultiMonitor when >= 2 monitors are present.
        c.set_zoomed(false);
        c.set_layout(LayoutPreset::Vertical);
        assert_eq!(c.cycle_layout(), &LayoutPreset::Grid2x2);
        assert_eq!(c.cycle_layout(), &LayoutPreset::MultiMonitor);
        assert_eq!(c.cycle_layout(), &LayoutPreset::TopTwo);
        assert_eq!(c.cycle_layout(), &LayoutPreset::BottomTwo);
        assert_eq!(c.cycle_layout(), &LayoutPreset::Horizontal);
    }

    #[test]
    fn dwm_thumbnails_require_explicit_or_failure_allowance_and_hide_during_stage() {
        let pane = r(0, 0, 960, 1080);
        let empty = r(0, 0, 0, 0);
        // Default loading pane (`allow_dwm == false`): never shows a DWM thumbnail.
        assert!(!dwm_thumbnail_visible(false, false, pane));
        assert!(!dwm_thumbnail_visible(false, true, pane));
        // Explicit `PEERPARTY_COMPOSITOR=dwm` or GPU failure (`allow_dwm == true`):
        // visible in fullscreen gameplay iff dest has area.
        assert!(dwm_thumbnail_visible(true, false, pane));
        assert!(!dwm_thumbnail_visible(true, false, empty));
        // Zoomed-out shell (`stage_transform == Some(_)`): always suppressed so DWM
        // thumbnails never composite above DirectComposition shell UI.
        assert!(!dwm_thumbnail_visible(true, true, pane));
        assert!(!dwm_thumbnail_visible(true, true, empty));

        // Explicit DWM mode skips GPU frame capture (`draws_frames == false`).
        let mut c = CompositorWindow::new(LayoutPreset::Horizontal, HD, 2);
        c.set_dwm_mode(true);
        assert!(!c.draws_frames());
        assert!(!c.is_dwm_fallback(0));
    }
}
