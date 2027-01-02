//! Linux / SteamOS multi-monitor & per-output fractional DPI discovery:
//!
//! 1. **Wayland (`wl_output` + `zxdg_output_v1`)**: on Wayland desktops (SteamOS Plasma 6
//!    Wayland, GNOME, Sway, Hyprland), queries exact physical modes, rotation, refresh rate,
//!    connector names, and exact per-output fractional scale (`physical / logical` snapped
//!    to `wp_fractional_scale_v1`'s 1/120th grid) — both for native Wayland presentation
//!    and to enrich XWayland XRandR outputs with true per-monitor DPI.
//! 2. **XRandR (`libXrandr.so.2`)**: enumerates all active CRTC outputs on X11 and XWayland
//!    with their exact virtual-desktop coordinates `(x, y, width, height)`, refresh rate,
//!    primary flag, connector name (`HDMI-A-1`, `DP-1`, `eDP-1`, ...), and per-output DPI
//!    resolved from Wayland `zxdg_output_v1` -> KDE `QT_SCREEN_SCALE_FACTORS` /
//!    `kdeglobals` -> Plasma 6 `kwinoutputconfig.json` -> `XRRGetCrtcTransform` -> clamped
//!    global `Xft.dpi`.
//! 3. **DRM sysfs (`/sys/class/drm/*/status` + `enabled` + `modes` + `edid`)**: fallback
//!    when neither Wayland nor XRandR is available, and physical connector/EDID discovery
//!    under Gamescope so SteamOS Gaming Mode can list connected displays by friendly name.
//! 4. **Gamescope awareness**: under SteamOS Gaming Mode (`GAMESCOPE_WAYLAND_DISPLAY`),
//!    queries the active XWayland screen size rather than assuming 1280x800, and exposes
//!    physical DRM displays for one-click multi-display session handoff.

mod drm;
mod scale;
#[cfg(test)]
mod tests;
#[cfg(unix)]
mod xrandr;

use std::path::{Path, PathBuf};

#[cfg(any(unix, test))]
use crate::display_types::MonitorBounds;
use crate::display_types::MonitorInfo;

#[cfg(test)]
use drm::read_drm_monitors_with_dpi;
pub use drm::{
    DrmDisplayInfo, clean_drm_connector, connected_drm_count, connected_drm_count_in,
    connected_drm_displays, parse_edid_ids, parse_edid_monitor_name, read_drm_displays_with_edid,
    read_drm_monitors,
};
#[cfg(unix)]
use scale::read_kde_scale_maps;
pub use scale::{
    effective_output_dpi, env_scale_dpi, lookup_connector_scale, output_has_per_output_dpi,
    parse_kdeglobals_screen_scales, parse_kwin_output_scales, parse_qt_screen_scale_factors,
    parse_xft_dpi, record_output_dpi_source, resolve_output_dpi, scale_to_dpi, snap_wayland_scale,
    wayland_fractional_scale, xrr_transform_scale,
};

/// Parses a `WxH` or `WxH@Hz` mode token (e.g. `"1920x1080"`, `"2560x1440@120"`),
/// returning `(width, height, refresh_hz)`.
pub fn parse_mode_line(line: &str) -> Option<(u32, u32, u32)> {
    let line = line.trim();
    let (dims, hz_str) = match line.split_once('@') {
        Some((d, h)) => (d, Some(h)),
        None => (line, None),
    };
    let (w, h) = dims.split_once('x').or_else(|| dims.split_once('X'))?;
    let w: u32 = w.trim().parse().ok().filter(|&n| n >= 320)?;
    let h: u32 = h.trim().parse().ok().filter(|&n| n >= 200)?;
    let hz: u32 = hz_str
        .and_then(|s| {
            s.trim()
                .trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse()
                .ok()
        })
        .filter(|&n| (24..=500).contains(&n))
        .unwrap_or(60);
    Some((w, h, hz))
}

/// Returns `true` for phantom kernel/compositor display outputs such as `simpledrm`'s
/// `Unknown-1` or XRandR's `None-1` that have no physical monitor attached.
pub fn is_phantom_output(name: &str) -> bool {
    let name = name.trim();
    name.eq_ignore_ascii_case("unknown")
        || name
            .as_bytes()
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"unknown-"))
        || name
            .as_bytes()
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"none-"))
}

/// Drops phantom `Unknown-*` / `None-*` outputs whenever at least one real output
/// remains, keeping them only when all outputs are phantom (e.g. headless/VM setups).
/// Reassigns `primary` deterministically to the top-leftmost remaining monitor if a
/// phantom output was marked primary.
pub fn filter_phantom_monitors(mut monitors: Vec<MonitorInfo>) -> Vec<MonitorInfo> {
    if monitors.iter().any(|m| !is_phantom_output(&m.name)) {
        monitors.retain(|m| !is_phantom_output(&m.name));
        if !monitors.iter().any(|m| m.primary)
            && let Some(top_left) = monitors.iter_mut().min_by(|a, b| {
                (a.bounds.x, a.bounds.y, a.name.as_str()).cmp(&(
                    b.bounds.x,
                    b.bounds.y,
                    b.name.as_str(),
                ))
            })
        {
            top_left.primary = true;
        }
    }
    monitors
}

/// Computes a display's refresh rate in Hz from an XRandR `XRRModeInfo` dotClock and
/// total raster size `(hTotal, vTotal)`.
pub fn xrr_mode_hz(dot_clock: u64, h_total: u32, v_total: u32) -> u32 {
    let denom = u64::from(h_total).saturating_mul(u64::from(v_total));
    if dot_clock == 0 || denom == 0 {
        return 60;
    }
    let hz = ((dot_clock + denom / 2) / denom) as u32;
    hz.clamp(24, 500)
}

/// Pure predicate deciding whether PeerParty's Linux session compositor should prefer native
/// Wayland (`VK_KHR_wayland_surface` + `wp_fractional_scale_v1` + `wp_viewporter`) over X11.
pub fn want_native_wayland(
    wayland_display: Option<&str>,
    gamescope: bool,
    backend_env: Option<&str>,
) -> bool {
    if let Some(raw) = backend_env {
        let t = raw.trim();
        if t.eq_ignore_ascii_case("x11") || t.eq_ignore_ascii_case("xwayland") {
            return false;
        }
        if t.eq_ignore_ascii_case("wayland") {
            return wayland_display.is_some_and(|v| !v.trim().is_empty());
        }
    }
    !gamescope && wayland_display.is_some_and(|v| !v.trim().is_empty())
}

/// Whether this Linux session should use native Wayland output discovery and presentation.
pub fn use_native_wayland() -> bool {
    let wl = std::env::var("WAYLAND_DISPLAY").ok();
    let backend = std::env::var(peerparty_protocol::env::BACKEND).ok();
    want_native_wayland(wl.as_deref(), in_gamescope(), backend.as_deref())
}

/// Collapses mirrored/cloned displays that occupy identical virtual-desktop rectangles
/// `(x, y, width, height)` into a single entry (preserving `primary` if either twin is
/// primary), so KDE/SteamOS "Unify Outputs" doesn't spawn stacked fullscreen windows.
pub fn dedupe_mirrored_monitors(monitors: Vec<MonitorInfo>) -> Vec<MonitorInfo> {
    let mut out: Vec<MonitorInfo> = Vec::with_capacity(monitors.len());
    for m in monitors {
        if let Some(existing) = out.iter_mut().find(|e| {
            e.bounds.x == m.bounds.x
                && e.bounds.y == m.bounds.y
                && e.bounds.width == m.bounds.width
                && e.bounds.height == m.bounds.height
        }) {
            if m.primary && !existing.primary {
                *existing = m;
            }
            continue;
        }
        out.push(m);
    }
    out
}

/// Pure predicate for Gamescope detection, resilient to stale `GAMESCOPE_WAYLAND_DISPLAY`
/// retained by `systemd --user` after switching from Gaming Mode into Plasma Desktop Mode.
pub fn is_gamescope_env(
    xdg_current_desktop: Option<&str>,
    gamescope_wl_display: Option<&str>,
    xdg_runtime_dir: Option<&Path>,
    socket_exists: impl Fn(&Path) -> bool,
) -> bool {
    is_gamescope_env_with_wayland(
        xdg_current_desktop,
        gamescope_wl_display,
        None,
        xdg_runtime_dir,
        socket_exists,
        |_, _| false,
    )
}

fn is_abs_socket_path(display: &str) -> bool {
    Path::new(display).is_absolute() || display.starts_with('/')
}

fn resolve_wayland_socket(display: &str, xdg_runtime_dir: Option<&Path>) -> PathBuf {
    let p = Path::new(display);
    if is_abs_socket_path(display) {
        return p.to_path_buf();
    }
    if let Some(rt) = xdg_runtime_dir.filter(|d| !d.as_os_str().is_empty()) {
        return rt.join(p);
    }
    p.to_path_buf()
}

/// Pure predicate for Gamescope detection that also cross-checks `WAYLAND_DISPLAY`
/// against `GAMESCOPE_WAYLAND_DISPLAY` (including `same_socket` dev/ino matching for
/// container bind mounts, and falling back to true when `WAYLAND_DISPLAY` is missing or
/// points to a non-existent socket).
pub fn is_gamescope_env_with_wayland(
    xdg_current_desktop: Option<&str>,
    gamescope_wl_display: Option<&str>,
    wayland_display: Option<&str>,
    xdg_runtime_dir: Option<&Path>,
    socket_exists: impl Fn(&Path) -> bool,
    same_socket: impl Fn(&Path, &Path) -> bool,
) -> bool {
    if let Some(desktop) = xdg_current_desktop.map(str::trim).filter(|s| !s.is_empty()) {
        if desktop
            .split(':')
            .any(|p| p.trim().eq_ignore_ascii_case("gamescope"))
        {
            return true;
        }
        // Known full desktop environments override a stale `GAMESCOPE_WAYLAND_DISPLAY`
        // inherited from a prior Gaming Mode session via `systemd --user`.
        let is_other_desktop = desktop.split(':').any(|p| {
            matches!(
                p.trim().to_ascii_lowercase().as_str(),
                "kde"
                    | "plasma"
                    | "gnome"
                    | "xfce"
                    | "cinnamon"
                    | "mate"
                    | "lxqt"
                    | "hyprland"
                    | "sway"
                    | "cosmic"
                    | "pantheon"
                    | "budgie"
                    | "river"
                    | "niri"
                    | "wayfire"
                    | "labwc"
            )
        });
        if is_other_desktop {
            return false;
        }
    }
    let Some(gs_wl) = gamescope_wl_display
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let gs_path = resolve_wayland_socket(gs_wl, xdg_runtime_dir);
    let has_runtime_dir = xdg_runtime_dir.is_some_and(|p| !p.as_os_str().is_empty());
    let can_probe_gs = is_abs_socket_path(gs_wl) || has_runtime_dir;
    if can_probe_gs && !socket_exists(&gs_path) {
        return false;
    }
    if let Some(wl) = wayland_display.map(str::trim).filter(|s| !s.is_empty()) {
        let wl_path = resolve_wayland_socket(wl, xdg_runtime_dir);
        let can_probe_wl = is_abs_socket_path(wl) || has_runtime_dir;
        if wl_path != gs_path
            && !same_socket(&gs_path, &wl_path)
            && can_probe_wl
            && socket_exists(&wl_path)
        {
            return false;
        }
    }
    true
}

/// Whether we are running inside SteamOS Gaming Mode (Gamescope nested compositor).
pub fn in_gamescope() -> bool {
    static IN_GAMESCOPE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IN_GAMESCOPE.get_or_init(|| {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
        let gs_wl = std::env::var("GAMESCOPE_WAYLAND_DISPLAY").ok();
        let wl = std::env::var("WAYLAND_DISPLAY").ok();
        let rt = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
        is_gamescope_env_with_wayland(
            desktop.as_deref(),
            gs_wl.as_deref(),
            wl.as_deref(),
            rt.as_deref(),
            |p| {
                #[cfg(unix)]
                {
                    std::os::unix::net::UnixStream::connect(p).is_ok()
                }
                #[cfg(not(unix))]
                {
                    p.exists()
                }
            },
            |a, b| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    match (std::fs::metadata(a), std::fs::metadata(b)) {
                        (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
                        _ => false,
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = (a, b);
                    false
                }
            },
        )
    })
}

/// Returns the unclamped global desktop logical DPI (`Xft.dpi` -> `QT_SCALE_FACTOR` /
/// `GDK_SCALE` -> `96`), matching the virtual-desktop scale factor used by `winit`/`eframe`
/// on X11 and XWayland.
#[cfg(unix)]
pub fn desktop_dpi() -> u32 {
    xrandr::x11_desktop_dpi()
        .or_else(|| {
            env_scale_dpi(
                std::env::var("QT_SCALE_FACTOR").ok().as_deref(),
                std::env::var("GDK_SCALE").ok().as_deref(),
            )
        })
        .unwrap_or(96)
}

#[cfg(unix)]
static WAYLAND_ENUMERATE_HOOK: std::sync::OnceLock<fn() -> Option<Vec<MonitorInfo>>> =
    std::sync::OnceLock::new();
#[cfg(unix)]
type WaylandScaleMapHook = fn() -> Vec<(String, f32)>;
#[cfg(unix)]
static WAYLAND_SCALE_MAP_HOOK: std::sync::OnceLock<WaylandScaleMapHook> =
    std::sync::OnceLock::new();

/// Registers the native Wayland output enumerator (`peerparty_display::wayland_outputs`)
/// so `peerparty_rt` stays free of `wayland-client` / `wayland-protocols` dependencies.
#[cfg(unix)]
pub fn register_wayland_output_hooks(
    enumerate: fn() -> Option<Vec<MonitorInfo>>,
    scale_map: fn() -> Vec<(String, f32)>,
) {
    let _ = WAYLAND_ENUMERATE_HOOK.set(enumerate);
    let _ = WAYLAND_SCALE_MAP_HOOK.set(scale_map);
}

#[cfg(unix)]
pub(super) fn probe_wayland_scale_map() -> Vec<(String, f32)> {
    WAYLAND_SCALE_MAP_HOOK.get().map_or_else(Vec::new, |f| f())
}

#[cfg(unix)]
fn probe_wayland_enumerate() -> Option<Vec<MonitorInfo>> {
    WAYLAND_ENUMERATE_HOOK.get().and_then(|f| f())
}

#[cfg(unix)]
pub(super) fn sort_monitors_with_primary(out_list: &mut [MonitorInfo]) {
    if !out_list.iter().any(|m| m.primary)
        && let Some(first) = out_list.first_mut()
    {
        first.primary = true;
    }
    out_list.sort_by_key(|m| (!m.primary, m.bounds.x, m.bounds.y));
}

/// Initializes Xlib thread safety and a non-fatal X11 error handler at process entry,
/// before any thread or `XOpenDisplay` call runs.
#[cfg(unix)]
pub fn init_x11_threads() {
    xrandr::init_x11_threads();
}

/// Enumerates all active monitors on Linux / SteamOS:
/// `PEERPARTY_SCREEN` override -> native Wayland (`wl_output` + `zxdg_output_v1`) ->
/// XRandR (enriched with Wayland/KDE/RandR per-output scales) -> X11 root screen ->
/// DRM sysfs -> 1280x800 default.
#[cfg(unix)]
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    if let Some((w, h, hz)) = std::env::var(peerparty_protocol::env::SCREEN)
        .ok()
        .as_deref()
        .and_then(parse_mode_line)
    {
        return vec![MonitorInfo {
            bounds: MonitorBounds {
                x: 0,
                y: 0,
                width: w,
                height: h,
                dpi: 96,
            },
            name: "Display 1".into(),
            refresh_hz: hz,
            primary: true,
        }];
    }
    if use_native_wayland()
        && let Some(wl) = probe_wayland_enumerate()
        && !wl.is_empty()
    {
        return wl;
    }
    if let Some(xrr) = xrandr::enumerate()
        && !xrr.is_empty()
    {
        return xrr;
    }
    if let Some((w, h)) = xrandr::x11_root_size() {
        let dpi = env_scale_dpi(
            std::env::var("QT_SCALE_FACTOR").ok().as_deref(),
            std::env::var("GDK_SCALE").ok().as_deref(),
        )
        .unwrap_or(96);
        let dpi = effective_output_dpi(dpi, w.min(h));
        return vec![MonitorInfo {
            bounds: MonitorBounds {
                x: 0,
                y: 0,
                width: w,
                height: h,
                dpi,
            },
            name: if in_gamescope() {
                "Gamescope".into()
            } else {
                "Display 1".into()
            },
            refresh_hz: 60,
            primary: true,
        }];
    }
    let drm = read_drm_monitors(Path::new("/sys/class/drm"));
    if !drm.is_empty() {
        return drm;
    }
    vec![MonitorInfo {
        bounds: MonitorBounds {
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
            dpi: 96,
        },
        name: "Display 1".into(),
        refresh_hz: 60,
        primary: true,
    }]
}
