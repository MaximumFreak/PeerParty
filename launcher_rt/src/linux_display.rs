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

use peerparty_base::sync::Mutex;
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use crate::display::{MonitorBounds, MonitorInfo};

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

/// Cleans a DRM sysfs connector directory name (`card0-HDMI-A-1` -> `HDMI-A-1`).
pub fn clean_drm_connector(dir_name: &str) -> String {
    if let Some((_, rest)) = dir_name.split_once('-')
        && dir_name.starts_with("card")
    {
        return rest.to_string();
    }
    dir_name.to_string()
}

/// Returns `true` for phantom kernel/compositor display outputs such as `simpledrm`'s
/// `Unknown-1` or XRandR's `None-1` that have no physical monitor attached.
pub fn is_phantom_output(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "unknown" || lower.starts_with("unknown-") || lower.starts_with("none-")
}

/// Drops phantom `Unknown-*` / `None-*` outputs whenever at least one real output
/// remains, keeping them only when all outputs are phantom (e.g. headless/VM setups).
/// Reassigns `primary` deterministically to the top-leftmost remaining monitor if a
/// phantom output was marked primary.
pub fn filter_phantom_monitors(mut monitors: Vec<MonitorInfo>) -> Vec<MonitorInfo> {
    if monitors.iter().any(|m| !is_phantom_output(&m.name)) {
        monitors.retain(|m| !is_phantom_output(&m.name));
        if !monitors.iter().any(|m| m.primary)
            && let Some(top_left) = monitors
                .iter_mut()
                .min_by_key(|m| (m.bounds.x, m.bounds.y, m.name.clone()))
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

/// Parses `Xft.dpi` from an X11 `XResourceManagerString` dump (e.g. `"Xft.dpi:\t144"`).
/// Uses desktop-configured logical DPI rather than raw physical panel PPI so 7" handhelds
/// (215+ PPI) aren't scaled up to 2.2x+ while 4K living-room TVs drop to 1.0x.
pub fn parse_xft_dpi(rdb: &str) -> Option<u32> {
    for line in rdb.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Xft.dpi:")
            && let Ok(v) = rest.trim().parse::<f64>()
            && v.is_finite()
            && v >= 48.0
        {
            return Some((v.round() as u32).clamp(72, 384));
        }
    }
    None
}

/// Clamps a global X11 `Xft.dpi` value to a per-monitor logical DPI that fits `height`.
/// Used only as a last-resort fallback when no verified per-output scale is available
/// (Wayland `zxdg_output_v1`, KDE `QT_SCREEN_SCALE_FACTORS`, `kwinoutputconfig.json`, or
/// `XRRGetCrtcTransform`), so a docked 4K TV at 200% global `Xft.dpi` never overflows a
/// 1280x800 Steam Deck internal display.
pub fn effective_output_dpi(global_dpi: u32, height: u32) -> u32 {
    let max_scale = ((height as f32) / 640.0).clamp(1.0, 2.5);
    let max_dpi = ((96.0 * max_scale).round() as u32).max(96);
    global_dpi.min(max_dpi)
}

/// Converts a logical UI scale factor (`0.5..=4.0`) to logical DPI (`96` = 100%).
pub fn scale_to_dpi(scale: f32) -> u32 {
    let clamped = if scale.is_finite() {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    };
    (96.0 * clamped).round().clamp(48.0, 384.0) as u32
}

/// Snaps a physical/logical ratio onto Wayland `wp_fractional_scale_v1`'s exact 1/120th
/// grid so integer `xdg_output.logical_size` rounding (e.g. `3840 / 2194 = 1.7502`)
/// resolves cleanly to exact `1.75`.
pub fn snap_wayland_scale(ratio: f32) -> f32 {
    if !ratio.is_finite() || ratio <= 0.0 {
        return 1.0;
    }
    let clamped = ratio.clamp(0.5, 4.0);
    let num = (clamped * 120.0).round().clamp(60.0, 480.0);
    num / 120.0
}

/// Computes exact per-output fractional scale from `wl_output.mode` physical dimensions,
/// `wl_output.geometry` transform (`1|3|5|7` swap width/height for 90°/270° rotation),
/// `zxdg_output_v1.logical_size`, and integer `wl_output.scale`.
pub fn wayland_fractional_scale(
    phys_w: u32,
    phys_h: u32,
    transform: u32,
    log_w: i32,
    log_h: i32,
    int_scale: i32,
) -> f32 {
    let rotated = matches!(transform, 1 | 3 | 5 | 7);
    let (pw, ph) = if rotated {
        (phys_h, phys_w)
    } else {
        (phys_w, phys_h)
    };
    if pw > 0 && ph > 0 && log_w > 0 && log_h > 0 {
        let rx = pw as f32 / log_w as f32;
        let ry = ph as f32 / log_h as f32;
        // Prefer the larger axis (smaller integer rounding error in logical_size), or average
        // when both axes agree closely.
        let ratio = if (rx - ry).abs() <= 0.03 {
            (rx + ry) * 0.5
        } else if pw >= ph {
            rx
        } else {
            ry
        };
        if (0.5..=4.0).contains(&ratio) {
            return snap_wayland_scale(ratio);
        }
    }
    (int_scale.clamp(1, 4)) as f32
}

/// Parses KDE Plasma X11's `QT_SCREEN_SCALE_FACTORS` (or `kdeglobals` `ScreenScaleFactors`)
/// connector=scale list (e.g. `"eDP-1=1;HDMI-A-1=2;DP-1=1.25;"`).
pub fn parse_qt_screen_scale_factors(raw: &str) -> Vec<(String, f32)> {
    let mut out = Vec::new();
    for entry in raw.split(';') {
        let entry = entry.trim();
        let Some((name, val)) = entry.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        if let Ok(scale) = val.trim().parse::<f32>()
            && scale.is_finite()
            && (0.5..=4.0).contains(&scale)
        {
            out.push((name.to_string(), scale));
        }
    }
    out
}

/// Parses per-output scales from KDE `~/.config/kdeglobals` (`[KScreen]` `ScreenScaleFactors=...`).
pub fn parse_kdeglobals_screen_scales(text: &str) -> Vec<(String, f32)> {
    let mut in_kscreen = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_kscreen = trimmed.eq_ignore_ascii_case("[KScreen]");
            continue;
        }
        if in_kscreen && let Some(rest) = trimmed.strip_prefix("ScreenScaleFactors=") {
            return parse_qt_screen_scale_factors(rest);
        }
    }
    Vec::new()
}

/// Parses per-output fractional scales from KDE Plasma 6 `~/.config/kwinoutputconfig.json`.
pub fn parse_kwin_output_scales(json: &str) -> Vec<(String, f32)> {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(sections) = root.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for sec in sections {
        let sec_name = sec.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if !sec_name.eq_ignore_ascii_case("outputs") {
            continue;
        }
        let Some(items) = sec.get("data").and_then(|v| v.as_array()) else {
            continue;
        };
        for item in items {
            let Some(conn) = item
                .get("connectorName")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(scale) = item.get("scale").and_then(|v| v.as_f64()).map(|f| f as f32) else {
                continue;
            };
            if scale.is_finite() && (0.5..=4.0).contains(&scale) {
                if let Some(existing) = out
                    .iter_mut()
                    .find(|(n, _): &&mut (String, f32)| n.eq_ignore_ascii_case(conn))
                {
                    existing.1 = scale;
                } else {
                    out.push((conn.to_string(), scale));
                }
            }
        }
    }
    out
}

/// Looks up a connector's scale in a `(connector_name, scale)` list (case-insensitive).
pub fn lookup_connector_scale(scales: &[(String, f32)], connector: &str) -> Option<f32> {
    if connector.is_empty() {
        return None;
    }
    scales
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(connector))
        .map(|(_, s)| *s)
}

/// Extracts a per-CRTC fractional scale factor from an `XRRGetCrtcTransform` 3×3 XFixed
/// (`16.16` fixed-point) matrix when RandR scaling is active (`m00/m22 != 1.0`).
pub fn xrr_transform_scale(m00: i32, m11: i32, m22: i32) -> Option<f32> {
    if m22 == 0 || m00 <= 0 || m11 <= 0 {
        return None;
    }
    let sx = m00 as f64 / m22 as f64;
    let sy = m11 as f64 / m22 as f64;
    // Only treat as explicit fractional scaling when the transform is non-identity.
    if (sx - 1.0).abs() < 0.01 && (sy - 1.0).abs() < 0.01 {
        return None;
    }
    let avg = (sx + sy) * 0.5;
    if avg <= 0.0 {
        return None;
    }
    // RandR maps framebuffer coords -> physical output pixels, so scale-up UI (e.g. 1.25x)
    // is represented by a downscaling CRTC matrix (<1.0) or an upscaling inverse (>1.0).
    let factor = if avg < 1.0 {
        (1.0 / avg) as f32
    } else {
        avg as f32
    };
    (0.5..=4.0)
        .contains(&factor)
        .then(|| snap_wayland_scale(factor))
}

/// Resolves an output's `(logical_dpi, is_per_output_verified)` from the priority chain:
/// Wayland `zxdg_output_v1` -> KDE `QT_SCREEN_SCALE_FACTORS` / `kdeglobals` ->
/// Plasma 6 `kwinoutputconfig.json` -> `XRRGetCrtcTransform` -> clamped global `Xft.dpi`.
pub fn resolve_output_dpi(
    height: u32,
    wayland_scale: Option<f32>,
    qt_scale: Option<f32>,
    kwin_scale: Option<f32>,
    xrr_scale: Option<f32>,
    global_dpi: u32,
) -> (u32, bool) {
    for candidate in [wayland_scale, qt_scale, kwin_scale, xrr_scale]
        .into_iter()
        .flatten()
    {
        if candidate.is_finite() && (0.5..=4.0).contains(&candidate) {
            return (scale_to_dpi(candidate), true);
        }
    }
    (effective_output_dpi(global_dpi, height), false)
}

/// Parses a human-friendly monitor name from a raw VESA EDID 1.3/1.4 block (`>= 128` bytes):
/// prefers the Display Product Name descriptor (`0xFC`), falling back to the 3-letter PNP
/// manufacturer code when present.
pub fn parse_edid_monitor_name(edid: &[u8]) -> Option<String> {
    const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if edid.len() < 128 || edid[..8] != HEADER {
        return None;
    }
    for offset in [54usize, 72, 90, 108] {
        let block = &edid[offset..offset + 18];
        if block[0] == 0 && block[1] == 0 && block[2] == 0 && block[3] == 0xFC && block[4] == 0 {
            let raw = &block[5..18];
            let end = raw
                .iter()
                .position(|&b| b == 0x0A || b == 0x00)
                .unwrap_or(raw.len());
            let name: String = raw[..end]
                .iter()
                .copied()
                .filter(|b| b.is_ascii_graphic() || *b == b' ')
                .map(char::from)
                .collect();
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    // Fallback: 3-letter PNP manufacturer ID packed into bytes 8..10 (5 bits per letter).
    let mfg = u16::from_be_bytes([edid[8], edid[9]]);
    let c1 = ((mfg >> 10) & 0x1F) as u8;
    let c2 = ((mfg >> 5) & 0x1F) as u8;
    let c3 = (mfg & 0x1F) as u8;
    if (1..=26).contains(&c1) && (1..=26).contains(&c2) && (1..=26).contains(&c3) {
        let pnp = [b'@' + c1, b'@' + c2, b'@' + c3];
        if let Ok(s) = std::str::from_utf8(&pnp) {
            return Some(s.to_string());
        }
    }
    None
}

/// Extracts the raw EDID `(manufacture_id, product_id)` pair from bytes `8..12`
/// (matching the hex values exposed in `/proc/asound/card*/eld#*` for disambiguating
/// identical-name HDMI/DP monitors). Note: EDID bytes `8..10` are big-endian PNP ID
/// (same endianness as Linux's `eld` `manufacture_id` when read as little-endian u16?
/// Linux `snd_hdmi_eld` stores `manufacture_id = get_unaligned_le16(&buf[16])` and
/// `product_id = get_unaligned_le16(&buf[18])`, matching EDID bytes `8..10` and `10..12`
/// interpreted as little-endian `u16`).
pub fn parse_edid_ids(edid: &[u8]) -> Option<(u16, u16)> {
    const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if edid.len() < 128 || edid[..8] != HEADER {
        return None;
    }
    let mfg = u16::from_le_bytes([edid[8], edid[9]]);
    let prod = u16::from_le_bytes([edid[10], edid[11]]);
    if mfg == 0 && prod == 0 {
        return None;
    }
    Some((mfg, prod))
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

fn per_output_dpi_map() -> &'static Mutex<HashMap<String, bool>> {
    static MAP: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Records whether connector `name`'s last enumerated DPI came from a verified per-output
/// source (`true`) vs a global `Xft.dpi` fallback (`false`).
pub fn record_output_dpi_source(name: &str, per_output: bool) {
    if name.is_empty() {
        return;
    }
    let mut map = per_output_dpi_map().lock();
    map.insert(name.to_ascii_lowercase(), per_output);
}

/// Returns true if connector `name`'s last enumerated DPI came from a verified per-output
/// source (Wayland `zxdg_output_v1` / `wp_fractional_scale_v1`, KDE `QT_SCREEN_SCALE_FACTORS`
/// / `kwinoutputconfig.json`, or `XRRGetCrtcTransform`).
pub fn output_has_per_output_dpi(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let map = per_output_dpi_map().lock();
    map.get(&name.to_ascii_lowercase())
        .copied()
        .unwrap_or(false)
}

/// Reads KDE per-output scale maps from environment (`QT_SCREEN_SCALE_FACTORS`) and user
/// config (`~/.config/kdeglobals`, `~/.config/kwinoutputconfig.json`).
#[cfg(unix)]
type ScaleEntries = Vec<(String, f32)>;

#[cfg(unix)]
fn read_kde_scale_maps() -> (ScaleEntries, ScaleEntries) {
    let mut qt = std::env::var("QT_SCREEN_SCALE_FACTORS")
        .ok()
        .map(|raw| parse_qt_screen_scale_factors(&raw))
        .unwrap_or_default();
    let cfg_dir = crate::os::linux::xdg_dir("XDG_CONFIG_HOME", ".config");
    if qt.is_empty()
        && let Some(dir) = &cfg_dir
        && let Ok(text) = std::fs::read_to_string(dir.join("kdeglobals"))
    {
        qt = parse_kdeglobals_screen_scales(&text);
    }
    let kwin = cfg_dir
        .and_then(|dir| std::fs::read_to_string(dir.join("kwinoutputconfig.json")).ok())
        .map(|json| parse_kwin_output_scales(&json))
        .unwrap_or_default();
    (qt, kwin)
}

/// Derives logical DPI from desktop toolkit scale environment variables (`QT_SCALE_FACTOR`
/// or `GDK_SCALE`), returning `None` when unset or invalid.
pub fn env_scale_dpi(qt: Option<&str>, gdk: Option<&str>) -> Option<u32> {
    for raw in [qt, gdk].into_iter().flatten() {
        if let Ok(f) = raw.trim().parse::<f64>()
            && f.is_finite()
            && (0.5..=4.0).contains(&f)
        {
            return Some(((96.0 * f).round() as u32).clamp(72, 384));
        }
    }
    None
}

/// Rich physical DRM connector descriptor (including disabled outputs hidden by Gamescope
/// and friendly EDID monitor names).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrmDisplayInfo {
    pub connector: String,
    pub friendly_name: String,
    /// Optional raw EDID `(manufacture_id, product_id)` for ALSA ELD disambiguation.
    pub edid_ids: Option<(u16, u16)>,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub enabled: bool,
    pub is_internal: bool,
}

impl DrmDisplayInfo {
    /// Human-friendly display label for Game Options (e.g. `"LG TV (HDMI-A-1)"` or
    /// `"Steam Deck (eDP-1)"`).
    pub fn display_label(&self) -> String {
        if self.friendly_name.is_empty() || self.friendly_name.eq_ignore_ascii_case(&self.connector)
        {
            self.connector.clone()
        } else {
            format!("{} ({})", self.friendly_name, self.connector)
        }
    }
}

/// Reads all physically connected DRM displays from `drm_root` (normally `/sys/class/drm`),
/// including outputs currently disabled by Gamescope, with EDID product names and preferred
/// modes. External displays (HDMI/DP) are ordered ahead of internal panels (`eDP`).
pub fn read_drm_displays_with_edid(drm_root: &Path) -> Vec<DrmDisplayInfo> {
    let Ok(entries) = std::fs::read_dir(drm_root) else {
        return Vec::new();
    };
    let mut found: Vec<DrmDisplayInfo> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let status = std::fs::read_to_string(p.join("status")).unwrap_or_default();
        if status.trim() != "connected" {
            continue;
        }
        let enabled =
            std::fs::read_to_string(p.join("enabled")).map_or(true, |e| e.trim() != "disabled");
        let modes = std::fs::read_to_string(p.join("modes")).unwrap_or_default();
        let Some((w, h, hz)) = modes.lines().find_map(parse_mode_line) else {
            continue;
        };
        let raw_name = entry.file_name().to_string_lossy().into_owned();
        let connector = clean_drm_connector(&raw_name);
        let is_internal = connector.starts_with("eDP")
            || connector.starts_with("DSI")
            || connector.starts_with("LVDS");
        let (w, h) = if is_internal && h > w { (h, w) } else { (w, h) };
        let edid_bytes = std::fs::read(p.join("edid")).ok();
        let edid_name = edid_bytes.as_deref().and_then(parse_edid_monitor_name);
        let edid_ids = edid_bytes.as_deref().and_then(parse_edid_ids);
        let friendly_name = edid_name.unwrap_or_else(|| {
            if is_internal {
                "Internal Display".into()
            } else {
                connector.clone()
            }
        });
        found.push(DrmDisplayInfo {
            connector,
            friendly_name,
            edid_ids,
            width: w,
            height: h,
            refresh_hz: hz,
            enabled,
            is_internal,
        });
    }
    if found.iter().any(|d| !is_phantom_output(&d.connector)) {
        found.retain(|d| !is_phantom_output(&d.connector));
    }
    // Internal display (e.g. handheld/laptop screen) first so Player 1 stays on the
    // built-in screen and Player 2 gets the external TV/monitor; deterministic by name.
    found.sort_by(|a, b| {
        b.is_internal
            .cmp(&a.is_internal)
            .then_with(|| a.connector.cmp(&b.connector))
    });
    found
}

/// Reads all physically connected DRM displays on Linux (`/sys/class/drm`).
pub fn connected_drm_displays() -> Vec<DrmDisplayInfo> {
    #[cfg(unix)]
    {
        read_drm_displays_with_edid(Path::new("/sys/class/drm"))
    }
    #[cfg(not(unix))]
    {
        Vec::new()
    }
}

/// Reads enabled & connected monitors from a DRM sysfs root (normally `/sys/class/drm`).
/// Places internal panels (`eDP`/`DSI`/`LVDS`) ahead of external displays (`HDMI`/`DP`)
/// so Player 1 stays on the built-in handheld screen when both are active, laying them out
/// side-by-side cleanly when sysfs has no virtual-desktop coordinates.
pub fn read_drm_monitors(drm_root: &Path) -> Vec<MonitorInfo> {
    let env_dpi = env_scale_dpi(
        std::env::var("QT_SCALE_FACTOR").ok().as_deref(),
        std::env::var("GDK_SCALE").ok().as_deref(),
    )
    .unwrap_or(96);
    read_drm_monitors_with_dpi(drm_root, env_dpi)
}

fn read_drm_monitors_with_dpi(drm_root: &Path, env_dpi: u32) -> Vec<MonitorInfo> {
    let found: Vec<DrmDisplayInfo> = read_drm_displays_with_edid(drm_root)
        .into_iter()
        .filter(|d| d.enabled)
        .collect();
    let mut x = 0i32;
    found
        .into_iter()
        .enumerate()
        .map(|(idx, d)| {
            let b = MonitorBounds {
                x,
                y: 0,
                width: d.width,
                height: d.height,
                dpi: effective_output_dpi(env_dpi, d.width.min(d.height)),
            };
            x = x.saturating_add(d.width as i32);
            MonitorInfo {
                bounds: b,
                name: d.connector,
                refresh_hz: d.refresh_hz,
                primary: idx == 0,
            }
        })
        .collect()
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
    let Some(wl) = gamescope_wl_display
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let wl_path = Path::new(wl);
    if wl_path.is_absolute() {
        return socket_exists(wl_path);
    }
    if let Some(rt) = xdg_runtime_dir.filter(|p| !p.as_os_str().is_empty()) {
        return socket_exists(&rt.join(wl_path));
    }
    true
}

/// Whether we are running inside SteamOS Gaming Mode (Gamescope nested compositor).
pub fn in_gamescope() -> bool {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let wl = std::env::var("GAMESCOPE_WAYLAND_DISPLAY").ok();
    let rt = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
    is_gamescope_env(desktop.as_deref(), wl.as_deref(), rt.as_deref(), |p| {
        #[cfg(unix)]
        {
            std::os::unix::net::UnixStream::connect(p).is_ok()
        }
        #[cfg(not(unix))]
        {
            p.exists()
        }
    })
}

/// Counts physically connected DRM displays in `drm_root`, ignoring phantom
/// `Unknown-*` / `None-*` (`simpledrm`) connectors whenever at least one real
/// connected connector exists.
pub fn connected_drm_count_in(drm_root: &Path) -> usize {
    let mut real = 0usize;
    let mut phantom = 0usize;
    for entry in std::fs::read_dir(drm_root).into_iter().flatten().flatten() {
        let connected = std::fs::read_to_string(entry.path().join("status"))
            .is_ok_and(|s| s.trim() == "connected");
        if !connected {
            continue;
        }
        let raw_name = entry.file_name().to_string_lossy().into_owned();
        let connector = clean_drm_connector(&raw_name);
        if is_phantom_output(&connector) {
            phantom += 1;
        } else {
            real += 1;
        }
    }
    if real > 0 { real } else { phantom }
}

/// Counts physically connected DRM displays (even if Gamescope hides secondary ones).
pub fn connected_drm_count() -> usize {
    #[cfg(unix)]
    {
        connected_drm_count_in(Path::new("/sys/class/drm"))
    }
    #[cfg(not(unix))]
    {
        0
    }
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
        && let Some(wl) = wayland_outputs::enumerate()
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

#[cfg(unix)]
pub mod wayland_outputs {
    use wayland_client::protocol::{wl_output, wl_registry};
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
    use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};

    use super::{
        MonitorBounds, MonitorInfo, dedupe_mirrored_monitors, filter_phantom_monitors,
        record_output_dpi_source, scale_to_dpi, wayland_fractional_scale,
    };

    #[derive(Clone, Debug)]
    pub struct WaylandOutputInfo {
        pub wl: Option<wl_output::WlOutput>,
        pub xdg: Option<zxdg_output_v1::ZxdgOutputV1>,
        pub name: String,
        pub phys_w: u32,
        pub phys_h: u32,
        pub refresh_hz: u32,
        pub transform: u32,
        pub int_scale: i32,
        pub log_x: i32,
        pub log_y: i32,
        pub log_w: i32,
        pub log_h: i32,
        pub has_log_pos: bool,
        pub geo_x: i32,
        pub geo_y: i32,
    }

    impl Default for WaylandOutputInfo {
        fn default() -> Self {
            Self {
                wl: None,
                xdg: None,
                name: String::new(),
                phys_w: 0,
                phys_h: 0,
                refresh_hz: 60,
                transform: 0,
                int_scale: 1,
                log_x: 0,
                log_y: 0,
                log_w: 0,
                log_h: 0,
                has_log_pos: false,
                geo_x: 0,
                geo_y: 0,
            }
        }
    }

    impl WaylandOutputInfo {
        /// Applies a `wl_output` event and returns `true` when physical mode dimensions changed.
        pub fn apply_wl_output_event(&mut self, event: wl_output::Event) -> bool {
            let mut size_changed = false;
            match event {
                wl_output::Event::Geometry {
                    x, y, transform, ..
                } => {
                    self.geo_x = x;
                    self.geo_y = y;
                    if !self.has_log_pos && self.log_x == 0 && self.log_y == 0 {
                        self.log_x = x;
                        self.log_y = y;
                    }
                    self.transform = match transform {
                        WEnum::Value(v) => v as u32,
                        WEnum::Unknown(u) => u,
                    };
                }
                wl_output::Event::Mode {
                    flags,
                    width,
                    height,
                    refresh,
                } => {
                    let is_current = match flags {
                        WEnum::Value(m) => m.contains(wl_output::Mode::Current),
                        WEnum::Unknown(u) => (u & 1) != 0,
                    };
                    if is_current || self.phys_w == 0 {
                        if width > 0 && height > 0 {
                            let (w, h) = (width as u32, height as u32);
                            if self.phys_w != w || self.phys_h != h {
                                self.phys_w = w;
                                self.phys_h = h;
                                size_changed = true;
                            }
                        }
                        if refresh > 0 {
                            self.refresh_hz = ((refresh as u64 + 500) / 1000).clamp(24, 500) as u32;
                        }
                    }
                }
                wl_output::Event::Scale { factor } => {
                    if factor > 0 {
                        self.int_scale = factor;
                    }
                }
                wl_output::Event::Name { name } if !name.trim().is_empty() => {
                    self.name = name.trim().to_string();
                }
                _ => {}
            }
            size_changed
        }

        /// Applies a `zxdg_output_v1` event and returns `true` when logical dimensions changed.
        pub fn apply_xdg_output_event(&mut self, event: zxdg_output_v1::Event) -> bool {
            let mut size_changed = false;
            match event {
                zxdg_output_v1::Event::LogicalPosition { x, y } => {
                    self.log_x = x;
                    self.log_y = y;
                    self.has_log_pos = true;
                }
                zxdg_output_v1::Event::LogicalSize { width, height } => {
                    if width > 0 && height > 0 && (self.log_w != width || self.log_h != height) {
                        self.log_w = width;
                        self.log_h = height;
                        size_changed = true;
                    }
                }
                zxdg_output_v1::Event::Name { name }
                    if self.name.is_empty() && !name.trim().is_empty() =>
                {
                    self.name = name.trim().to_string();
                }
                _ => {}
            }
            size_changed
        }

        /// Returns physical `(width, height)` swapped for 90°/270° transforms.
        pub fn rotated_phys(&self) -> (u32, u32) {
            if matches!(self.transform, 1 | 3 | 5 | 7) {
                (self.phys_h, self.phys_w)
            } else {
                (self.phys_w, self.phys_h)
            }
        }
    }

    struct ProbeState {
        xdg_mgr: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
        outputs: Vec<WaylandOutputInfo>,
    }

    delegate_noop!(ProbeState: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);

    impl Dispatch<wl_registry::WlRegistry, ()> for ProbeState {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_output" => {
                        let idx = state.outputs.len();
                        let out = registry.bind::<wl_output::WlOutput, _, _>(
                            name,
                            version.min(4),
                            qh,
                            idx,
                        );
                        let xdg = state
                            .xdg_mgr
                            .as_ref()
                            .map(|m| m.get_xdg_output(&out, qh, idx));
                        state.outputs.push(WaylandOutputInfo {
                            wl: Some(out),
                            xdg,
                            ..Default::default()
                        });
                    }
                    "zxdg_output_manager_v1" => {
                        let mgr = registry
                            .bind::<zxdg_output_manager_v1::ZxdgOutputManagerV1, _, _>(
                                name,
                                version.min(3),
                                qh,
                                (),
                            );
                        for (idx, entry) in state.outputs.iter_mut().enumerate() {
                            if entry.xdg.is_none()
                                && let Some(wl) = &entry.wl
                            {
                                entry.xdg = Some(mgr.get_xdg_output(wl, qh, idx));
                            }
                        }
                        state.xdg_mgr = Some(mgr);
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<wl_output::WlOutput, usize> for ProbeState {
        fn event(
            state: &mut Self,
            _: &wl_output::WlOutput,
            event: wl_output::Event,
            &idx: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let Some(o) = state.outputs.get_mut(idx) {
                o.apply_wl_output_event(event);
            }
        }
    }

    impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for ProbeState {
        fn event(
            state: &mut Self,
            _: &zxdg_output_v1::ZxdgOutputV1,
            event: zxdg_output_v1::Event,
            &idx: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let Some(o) = state.outputs.get_mut(idx) {
                o.apply_xdg_output_event(event);
            }
        }
    }

    fn probe() -> Option<Vec<WaylandOutputInfo>> {
        if std::env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty()) {
            return None;
        }
        let conn = Connection::connect_to_env().ok()?;
        let mut queue = conn.new_event_queue::<ProbeState>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut state = ProbeState {
            xdg_mgr: None,
            outputs: Vec::new(),
        };
        queue.roundtrip(&mut state).ok()?;
        // Second roundtrip delivers wl_output + zxdg_output_v1 initial events.
        queue.roundtrip(&mut state).ok()?;
        for o in &state.outputs {
            if let Some(xdg) = &o.xdg {
                xdg.destroy();
            }
            if let Some(wl) = &o.wl
                && wl.version() >= 3
            {
                wl.release();
            }
        }
        if let Some(mgr) = &state.xdg_mgr {
            mgr.destroy();
        }
        let _ = conn.flush();
        (!state.outputs.is_empty()).then_some(state.outputs)
    }

    /// Queries `(connector_name, exact_fractional_scale)` for all active Wayland outputs.
    pub fn scale_map() -> Vec<(String, f32)> {
        let Some(entries) = probe() else {
            return Vec::new();
        };
        entries
            .into_iter()
            .filter(|o| !o.name.is_empty() && o.phys_w > 0 && o.phys_h > 0)
            .map(|o| {
                let scale = wayland_fractional_scale(
                    o.phys_w,
                    o.phys_h,
                    o.transform,
                    o.log_w,
                    o.log_h,
                    o.int_scale,
                );
                (o.name, scale)
            })
            .collect()
    }

    /// Enumerates all active Wayland outputs in native physical pixel dimensions with exact
    /// per-output fractional DPI from `wl_output.mode` + `zxdg_output_v1.logical_size`.
    pub fn enumerate() -> Option<Vec<MonitorInfo>> {
        let entries = probe()?;
        let mut out_list: Vec<MonitorInfo> = Vec::new();
        for (idx, o) in entries.into_iter().enumerate() {
            let rotated = matches!(o.transform, 1 | 3 | 5 | 7);
            let (pw, ph) = if rotated {
                (o.phys_h, o.phys_w)
            } else {
                (o.phys_w, o.phys_h)
            };
            let (w, h) = if pw > 0 && ph > 0 {
                (pw, ph)
            } else if o.log_w > 0 && o.log_h > 0 {
                (o.log_w as u32, o.log_h as u32)
            } else {
                continue;
            };
            let scale = wayland_fractional_scale(
                o.phys_w,
                o.phys_h,
                o.transform,
                o.log_w,
                o.log_h,
                o.int_scale,
            );
            let dpi = scale_to_dpi(scale);
            let name = if o.name.is_empty() {
                format!("Output {}", idx + 1)
            } else {
                o.name
            };
            record_output_dpi_source(&name, true);
            let (x, y) = if o.has_log_pos {
                (o.log_x, o.log_y)
            } else {
                (o.geo_x, o.geo_y)
            };
            let primary = x == 0 && y == 0;
            out_list.push(MonitorInfo {
                bounds: MonitorBounds {
                    x,
                    y,
                    width: w,
                    height: h,
                    dpi,
                },
                name,
                refresh_hz: o.refresh_hz.max(30),
                primary,
            });
        }
        let out_list = filter_phantom_monitors(out_list);
        let mut out_list = dedupe_mirrored_monitors(out_list);
        if out_list.is_empty() {
            return None;
        }
        if !out_list.iter().any(|m| m.primary) {
            out_list[0].primary = true;
        }
        out_list.sort_by_key(|m| (!m.primary, m.bounds.x, m.bounds.y));
        Some(out_list)
    }
}

#[cfg(unix)]
mod xrandr {
    use peerparty_base::sync::Mutex;
    use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_ushort, c_void};
    use std::sync::OnceLock;

    use super::{MonitorBounds, MonitorInfo, env_scale_dpi, parse_xft_dpi, xrr_mode_hz};

    type Display = c_void;
    type Window = c_ulong;
    type RROutput = c_ulong;
    type RRCrtc = c_ulong;
    type RRMode = c_ulong;
    type Time = c_ulong;

    const XA_RESOURCE_MANAGER: c_ulong = 23;
    const XA_STRING: c_ulong = 31;

    #[repr(C)]
    struct XRRModeInfo {
        id: RRMode,
        width: c_uint,
        height: c_uint,
        dot_clock: c_ulong,
        h_sync_start: c_uint,
        h_sync_end: c_uint,
        h_total: c_uint,
        h_skew: c_uint,
        v_sync_start: c_uint,
        v_sync_end: c_uint,
        v_total: c_uint,
        name: *mut c_char,
        name_length: c_uint,
        mode_flags: c_ulong,
    }

    #[repr(C)]
    struct XRRScreenResources {
        timestamp: Time,
        config_timestamp: Time,
        ncrtc: c_int,
        crtcs: *mut RRCrtc,
        noutput: c_int,
        outputs: *mut RROutput,
        nmode: c_int,
        modes: *mut XRRModeInfo,
    }

    #[repr(C)]
    struct XRRCrtcInfo {
        timestamp: Time,
        x: c_int,
        y: c_int,
        width: c_uint,
        height: c_uint,
        mode: RRMode,
        noutput: c_int,
        outputs: *mut RROutput,
        rotation: c_ushort,
        npossible: c_int,
        possible: *mut RROutput,
    }

    #[repr(C)]
    struct XRROutputInfo {
        timestamp: Time,
        crtc: RRCrtc,
        name: *mut c_char,
        name_len: c_int,
        mm_width: c_ulong,
        mm_height: c_ulong,
        connection: c_ushort,
        subpixel_order: c_ushort,
        ncrtc: c_int,
        crtcs: *mut RRCrtc,
        nclone: c_int,
        clones: *mut RROutput,
        nmode: c_int,
        npreferred: c_int,
        modes: *mut RRMode,
    }

    struct X11Fns {
        open: unsafe extern "C" fn(*const c_char) -> *mut Display,
        close: unsafe extern "C" fn(*mut Display) -> c_int,
        default_screen: unsafe extern "C" fn(*mut Display) -> c_int,
        width: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
        height: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
        root_win: unsafe extern "C" fn(*mut Display, c_int) -> Window,
        get_geometry: Option<
            unsafe extern "C" fn(
                *mut Display,
                Window,
                *mut Window,
                *mut c_int,
                *mut c_int,
                *mut c_uint,
                *mut c_uint,
                *mut c_uint,
                *mut c_uint,
            ) -> c_int,
        >,
        get_window_property: Option<XGetWindowPropertyFn>,
        xfree: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
        rdb_string: Option<unsafe extern "C" fn(*mut Display) -> *const c_char>,
    }

    type XGetWindowPropertyFn = unsafe extern "C" fn(
        *mut Display,
        Window,
        c_ulong,
        c_long,
        c_long,
        c_int,
        c_ulong,
        *mut c_ulong,
        *mut c_int,
        *mut c_ulong,
        *mut c_ulong,
        *mut *mut u8,
    ) -> c_int;

    #[repr(C)]
    struct XTransform {
        matrix: [[c_int; 3]; 3],
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct XRRCrtcTransformAttributes {
        pending_transform: XTransform,
        pending_filter: *mut c_char,
        pending_nparams: c_int,
        pending_params: *mut c_int,
        current_transform: XTransform,
        current_filter: *mut c_char,
        current_nparams: c_int,
        current_params: *mut c_int,
    }

    struct XrrFns {
        get_res: unsafe extern "C" fn(*mut Display, Window) -> *mut XRRScreenResources,
        free_res: unsafe extern "C" fn(*mut XRRScreenResources),
        get_out: unsafe extern "C" fn(
            *mut Display,
            *mut XRRScreenResources,
            RROutput,
        ) -> *mut XRROutputInfo,
        free_out: unsafe extern "C" fn(*mut XRROutputInfo),
        get_crtc:
            unsafe extern "C" fn(*mut Display, *mut XRRScreenResources, RRCrtc) -> *mut XRRCrtcInfo,
        free_crtc: unsafe extern "C" fn(*mut XRRCrtcInfo),
        get_primary: Option<unsafe extern "C" fn(*mut Display, Window) -> RROutput>,
        get_crtc_transform: Option<
            unsafe extern "C" fn(
                *mut Display,
                RRCrtc,
                *mut *mut XRRCrtcTransformAttributes,
            ) -> c_int,
        >,
    }

    fn dlopen_permanent(names: &[&CStr]) -> Option<*mut c_void> {
        names
            .iter()
            .map(|n| unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) })
            .find(|h| !h.is_null())
    }

    unsafe extern "C" fn ignore_x11_error(_dpy: *mut Display, _err: *mut c_void) -> c_int {
        0
    }

    unsafe extern "C" fn log_x11_io_error(_dpy: *mut Display) -> c_int {
        crate::logging::shell_note("x11: fatal X11 I/O error; libX11 is exiting");
        0
    }

    /// Initializes Xlib thread safety (`XInitThreads`) and installs non-fatal/diagnostic X11
    /// error handlers once, before the process's first `XOpenDisplay` call. Calling
    /// `XInitThreads` after an earlier `XOpenDisplay` leaves existing `Display*` connections
    /// with null lock tables and races libX11's global lock state across multi-monitor threads.
    pub fn init_x11_threads() {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            let Some(lib) = dlopen_permanent(&[c"libX11.so.6", c"libX11.so"]) else {
                return;
            };
            let init_p = unsafe { libc::dlsym(lib, c"XInitThreads".as_ptr()) };
            if !init_p.is_null() {
                let init_threads: unsafe extern "C" fn() -> c_int =
                    unsafe { std::mem::transmute(init_p) };
                unsafe { init_threads() };
            }
            let err_p = unsafe { libc::dlsym(lib, c"XSetErrorHandler".as_ptr()) };
            if !err_p.is_null() {
                let set_err: unsafe extern "C" fn(
                    Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>,
                ) -> *mut c_void = unsafe { std::mem::transmute(err_p) };
                unsafe { set_err(Some(ignore_x11_error)) };
            }
            let io_err_p = unsafe { libc::dlsym(lib, c"XSetIOErrorHandler".as_ptr()) };
            if !io_err_p.is_null() {
                let set_io_err: unsafe extern "C" fn(
                    Option<unsafe extern "C" fn(*mut Display) -> c_int>,
                ) -> *mut c_void = unsafe { std::mem::transmute(io_err_p) };
                unsafe { set_io_err(Some(log_x11_io_error)) };
            }
        });
    }

    fn x11_fns() -> Option<&'static X11Fns> {
        static FNS: OnceLock<Option<X11Fns>> = OnceLock::new();
        FNS.get_or_init(|| {
            init_x11_threads();
            let lib = dlopen_permanent(&[c"libX11.so.6", c"libX11.so"])?;
            macro_rules! sym {
                ($n:literal) => {{
                    let p = unsafe { libc::dlsym(lib, $n.as_ptr()) };
                    if p.is_null() {
                        return None;
                    }
                    unsafe { std::mem::transmute::<*mut c_void, _>(p) }
                }};
            }
            macro_rules! opt_sym {
                ($n:literal) => {{
                    let p = unsafe { libc::dlsym(lib, $n.as_ptr()) };
                    (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, _>(p) })
                }};
            }
            Some(X11Fns {
                open: sym!(c"XOpenDisplay"),
                close: sym!(c"XCloseDisplay"),
                default_screen: sym!(c"XDefaultScreen"),
                width: sym!(c"XDisplayWidth"),
                height: sym!(c"XDisplayHeight"),
                root_win: sym!(c"XRootWindow"),
                get_geometry: opt_sym!(c"XGetGeometry"),
                get_window_property: opt_sym!(c"XGetWindowProperty"),
                xfree: opt_sym!(c"XFree"),
                rdb_string: opt_sym!(c"XResourceManagerString"),
            })
        })
        .as_ref()
    }

    fn xrr_fns() -> Option<&'static XrrFns> {
        static FNS: OnceLock<Option<XrrFns>> = OnceLock::new();
        FNS.get_or_init(|| {
            let lib = dlopen_permanent(&[c"libXrandr.so.2", c"libXrandr.so"])?;
            macro_rules! sym {
                ($n:literal) => {{
                    let p = unsafe { libc::dlsym(lib, $n.as_ptr()) };
                    if p.is_null() {
                        return None;
                    }
                    unsafe { std::mem::transmute::<*mut c_void, _>(p) }
                }};
            }
            let get_primary = {
                let p = unsafe { libc::dlsym(lib, c"XRRGetOutputPrimary".as_ptr()) };
                (!p.is_null()).then(|| unsafe { std::mem::transmute(p) })
            };
            let get_crtc_transform = {
                let p = unsafe { libc::dlsym(lib, c"XRRGetCrtcTransform".as_ptr()) };
                (!p.is_null()).then(|| unsafe { std::mem::transmute(p) })
            };
            Some(XrrFns {
                get_res: sym!(c"XRRGetScreenResourcesCurrent"),
                free_res: sym!(c"XRRFreeScreenResources"),
                get_out: sym!(c"XRRGetOutputInfo"),
                free_out: sym!(c"XRRFreeOutputInfo"),
                get_crtc: sym!(c"XRRGetCrtcInfo"),
                free_crtc: sym!(c"XRRFreeCrtcInfo"),
                get_primary,
                get_crtc_transform,
            })
        })
        .as_ref()
    }

    /// Reuses a persistent mutex-guarded X11 `Display*` across periodic monitor polls so
    /// 2s/5s topology checks never `dlopen`/`XOpenDisplay`/`XCloseDisplay`/`dlclose` on
    /// the host main thread. Reopens once automatically if the X11 connection dropped.
    fn with_display<T>(x11: &X11Fns, mut f: impl FnMut(*mut Display) -> Option<T>) -> Option<T> {
        static CONN: Mutex<Option<usize>> = Mutex::new(None);
        let mut guard = CONN.lock();
        for attempt in 0..2 {
            let dpy = match *guard {
                Some(raw) => raw as *mut Display,
                None => {
                    let opened = unsafe { (x11.open)(std::ptr::null()) };
                    if opened.is_null() {
                        return None;
                    }
                    *guard = Some(opened as usize);
                    opened
                }
            };
            if let Some(res) = f(dpy) {
                return Some(res);
            }
            // Query failed (e.g. X11/XWayland server restarted): drop stale handle and retry once.
            *guard = None;
            unsafe { (x11.close)(dpy) };
            if attempt == 1 {
                return None;
            }
        }
        None
    }

    /// Reads the live root `RESOURCE_MANAGER` property so `Xft.dpi` updates (e.g. SteamOS
    /// KDE scaling changes on dock/undock) are picked up on the persistent `Display*`.
    fn read_resource_manager(x11: &X11Fns, dpy: *mut Display, root: Window) -> Option<String> {
        if let (Some(get_prop), Some(xfree)) = (x11.get_window_property, x11.xfree) {
            let mut actual_type: c_ulong = 0;
            let mut actual_format: c_int = 0;
            let mut nitems: c_ulong = 0;
            let mut bytes_after: c_ulong = 0;
            let mut prop: *mut u8 = std::ptr::null_mut();
            let status = unsafe {
                get_prop(
                    dpy,
                    root,
                    XA_RESOURCE_MANAGER,
                    0,
                    16_384,
                    0,
                    XA_STRING,
                    &mut actual_type,
                    &mut actual_format,
                    &mut nitems,
                    &mut bytes_after,
                    &mut prop,
                )
            };
            if status == 0 && !prop.is_null() {
                let s = (actual_format == 8 && nitems > 0).then(|| {
                    String::from_utf8_lossy(unsafe {
                        std::slice::from_raw_parts(prop, nitems as usize)
                    })
                    .into_owned()
                });
                unsafe { xfree(prop.cast()) };
                if s.is_some() {
                    return s;
                }
            }
        }
        x11.rdb_string.and_then(|f| {
            let ptr = unsafe { f(dpy) };
            (!ptr.is_null()).then(|| {
                unsafe { CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .into_owned()
            })
        })
    }

    pub fn x11_desktop_dpi() -> Option<u32> {
        let x11 = x11_fns()?;
        with_display(x11, |dpy| {
            let scr = unsafe { (x11.default_screen)(dpy) };
            let root = unsafe { (x11.root_win)(dpy, scr) };
            read_resource_manager(x11, dpy, root)
                .as_deref()
                .and_then(parse_xft_dpi)
        })
    }

    pub fn x11_root_size() -> Option<(u32, u32)> {
        let x11 = x11_fns()?;
        with_display(x11, |dpy| {
            let scr = unsafe { (x11.default_screen)(dpy) };
            if let Some(get_geom) = x11.get_geometry {
                let root = unsafe { (x11.root_win)(dpy, scr) };
                let (mut r, mut x, mut y, mut w, mut h, mut bw, mut depth) = (0, 0, 0, 0, 0, 0, 0);
                if unsafe {
                    get_geom(
                        dpy, root, &mut r, &mut x, &mut y, &mut w, &mut h, &mut bw, &mut depth,
                    )
                } != 0
                    && w > 0
                    && h > 0
                {
                    return Some((w, h));
                }
            }
            let w = unsafe { (x11.width)(dpy, scr) };
            let h = unsafe { (x11.height)(dpy, scr) };
            (w > 0 && h > 0).then_some((w as u32, h as u32))
        })
    }

    pub fn enumerate() -> Option<Vec<MonitorInfo>> {
        let x11 = x11_fns()?;
        let xrr = xrr_fns()?;
        with_display(x11, |dpy| {
            let scr = unsafe { (x11.default_screen)(dpy) };
            let root = unsafe { (x11.root_win)(dpy, scr) };
            let res = unsafe { (xrr.get_res)(dpy, root) };
            if res.is_null() {
                return None;
            }
            let desktop_dpi = read_resource_manager(x11, dpy, root)
                .as_deref()
                .and_then(parse_xft_dpi)
                .or_else(|| {
                    env_scale_dpi(
                        std::env::var("QT_SCALE_FACTOR").ok().as_deref(),
                        std::env::var("GDK_SCALE").ok().as_deref(),
                    )
                })
                .unwrap_or(96);
            let primary_out = xrr
                .get_primary
                .map(|f| unsafe { f(dpy, root) })
                .unwrap_or(0);
            let r = unsafe { &*res };
            let modes = if !r.modes.is_null() && r.nmode > 0 {
                unsafe { std::slice::from_raw_parts(r.modes, r.nmode as usize) }
            } else {
                &[]
            };
            let outputs = if !r.outputs.is_null() && r.noutput > 0 {
                unsafe { std::slice::from_raw_parts(r.outputs, r.noutput as usize) }
            } else {
                &[]
            };
            let wl_scales = if super::in_gamescope() {
                Vec::new()
            } else {
                super::wayland_outputs::scale_map()
            };
            let (qt_scales, kwin_scales) = super::read_kde_scale_maps();
            let mut out_list: Vec<MonitorInfo> = Vec::new();
            for &oid in outputs {
                let oi_ptr = unsafe { (xrr.get_out)(dpy, res, oid) };
                if oi_ptr.is_null() {
                    continue;
                }
                let oi = unsafe { &*oi_ptr };
                // connection == 0 is RR_Connected; crtc != 0 means actively driven.
                if oi.connection == 0 && oi.crtc != 0 {
                    let ci_ptr = unsafe { (xrr.get_crtc)(dpy, res, oi.crtc) };
                    if !ci_ptr.is_null() {
                        let ci = unsafe { &*ci_ptr };
                        if ci.width > 0 && ci.height > 0 {
                            let name = if !oi.name.is_null() && oi.name_len > 0 {
                                let bytes = unsafe {
                                    std::slice::from_raw_parts(
                                        oi.name.cast::<u8>(),
                                        oi.name_len as usize,
                                    )
                                };
                                String::from_utf8_lossy(bytes).trim().to_string()
                            } else {
                                format!("Output {}", out_list.len() + 1)
                            };
                            let hz = modes
                                .iter()
                                .find(|m| m.id == ci.mode)
                                .map_or(60, |m| xrr_mode_hz(m.dot_clock, m.h_total, m.v_total));
                            let primary = oid == primary_out;
                            let xrr_scale = if let (Some(get_tf), Some(xfree)) =
                                (xrr.get_crtc_transform, x11.xfree)
                            {
                                let mut attrs: *mut XRRCrtcTransformAttributes =
                                    std::ptr::null_mut();
                                let ok = unsafe { get_tf(dpy, oi.crtc, &mut attrs) } != 0
                                    && !attrs.is_null();
                                if ok {
                                    let m = unsafe { &(*attrs).current_transform.matrix };
                                    let s = super::xrr_transform_scale(m[0][0], m[1][1], m[2][2]);
                                    unsafe { xfree(attrs.cast()) };
                                    s
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            let wl_scale = super::lookup_connector_scale(&wl_scales, &name);
                            let qt_scale = super::lookup_connector_scale(&qt_scales, &name);
                            let kwin_scale = super::lookup_connector_scale(&kwin_scales, &name);
                            let (dpi, per_output) = super::resolve_output_dpi(
                                ci.width.min(ci.height),
                                wl_scale,
                                qt_scale,
                                kwin_scale,
                                xrr_scale,
                                desktop_dpi,
                            );
                            super::record_output_dpi_source(&name, per_output);
                            out_list.push(MonitorInfo {
                                bounds: MonitorBounds {
                                    x: ci.x,
                                    y: ci.y,
                                    width: ci.width,
                                    height: ci.height,
                                    dpi,
                                },
                                name,
                                refresh_hz: hz,
                                primary,
                            });
                        }
                        unsafe { (xrr.free_crtc)(ci_ptr) };
                    }
                }
                unsafe { (xrr.free_out)(oi_ptr) };
            }
            unsafe { (xrr.free_res)(res) };
            let out_list = super::filter_phantom_monitors(out_list);
            let mut out_list = super::dedupe_mirrored_monitors(out_list);
            if out_list.is_empty() {
                return None;
            }
            if !out_list.iter().any(|m| m.primary) {
                out_list[0].primary = true;
            }
            out_list.sort_by_key(|m| (!m.primary, m.bounds.x, m.bounds.y));
            Some(out_list)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_drm_and_mode_lines() {
        assert_eq!(parse_mode_line("1920x1080"), Some((1920, 1080, 60)));
        assert_eq!(parse_mode_line("2560x1440@144Hz"), Some((2560, 1440, 144)));
        assert_eq!(parse_mode_line("bad"), None);
        assert_eq!(clean_drm_connector("card0-HDMI-A-1"), "HDMI-A-1");
        assert_eq!(clean_drm_connector("card1-eDP-1"), "eDP-1");
        assert_eq!(xrr_mode_hz(148_500_000, 2200, 1125), 60);
        assert_eq!(xrr_mode_hz(594_000_000, 4400, 2250), 60);
        assert_eq!(
            parse_xft_dpi("Xcursor.size:\t24\nXft.dpi:\t144\n"),
            Some(144)
        );
        assert_eq!(parse_xft_dpi("Xft.dpi: 120.4\n"), Some(120));
        assert_eq!(parse_xft_dpi("Xcursor.size: 24\n"), None);
        assert_eq!(env_scale_dpi(Some("1.5"), None), Some(144));
        assert_eq!(env_scale_dpi(None, Some("2")), Some(192));
        assert_eq!(env_scale_dpi(Some("bad"), Some("0")), None);
        assert_eq!(
            effective_output_dpi(192, 2160),
            192,
            "4K TV keeps 200% KDE Xft.dpi"
        );
        assert_eq!(
            effective_output_dpi(192, 800),
            120,
            "Steam Deck 1280x800 clamps leaked 200% Xft.dpi"
        );
        assert_eq!(
            effective_output_dpi(96, 800),
            96,
            "100% DPI passes through unchanged"
        );
        assert_eq!(effective_output_dpi(144, 1080), 144, "1080p keeps 150% DPI");
        assert_eq!(
            effective_output_dpi(288, 2160),
            240,
            "ceiling caps at 2.5x (240 DPI)"
        );

        // Mock docked Steam Deck: portrait internal eDP-1 + external 1080p HDMI-A-1 + disabled DP-1.
        let dir = std::env::temp_dir().join(format!("peerparty-drm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("card0-eDP-1")).unwrap();
        std::fs::write(dir.join("card0-eDP-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card0-eDP-1/enabled"), "enabled\n").unwrap();
        std::fs::write(dir.join("card0-eDP-1/modes"), "800x1280\n").unwrap();

        std::fs::create_dir_all(dir.join("card0-HDMI-A-1")).unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/enabled"), "enabled\n").unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/modes"), "1920x1080\n1280x720\n").unwrap();

        std::fs::create_dir_all(dir.join("card0-DP-1")).unwrap();
        std::fs::write(dir.join("card0-DP-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card0-DP-1/enabled"), "disabled\n").unwrap();
        std::fs::write(dir.join("card0-DP-1/modes"), "3840x2160\n").unwrap();

        let mons = read_drm_monitors(&dir);
        assert_eq!(mons.len(), 2, "disabled DP-1 is skipped");
        assert_eq!(mons[0].name, "eDP-1");
        assert_eq!(
            (
                mons[0].bounds.x,
                mons[0].bounds.width,
                mons[0].bounds.height,
                mons[0].primary
            ),
            (0, 1280, 800, true)
        );
        assert_eq!(mons[1].name, "HDMI-A-1");
        assert_eq!(
            (
                mons[1].bounds.x,
                mons[1].bounds.width,
                mons[1].bounds.height,
                mons[1].primary
            ),
            (1280, 1920, 1080, false)
        );
        let _ = std::fs::remove_dir_all(&dir);

        // Mirrored outputs at identical (0, 0, 1920, 1080) collapse to one entry, keeping primary.
        let mirrored = vec![
            MonitorInfo {
                bounds: MonitorBounds {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                    dpi: 96,
                },
                name: "eDP-1".into(),
                refresh_hz: 60,
                primary: false,
            },
            MonitorInfo {
                bounds: MonitorBounds {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                    dpi: 96,
                },
                name: "HDMI-A-1".into(),
                refresh_hz: 60,
                primary: true,
            },
            MonitorInfo {
                bounds: MonitorBounds {
                    x: 1920,
                    y: 0,
                    width: 1280,
                    height: 800,
                    dpi: 96,
                },
                name: "DP-1".into(),
                refresh_hz: 60,
                primary: false,
            },
        ];
        let deduped = dedupe_mirrored_monitors(mirrored);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].name, "HDMI-A-1");
        assert!(deduped[0].primary);
        assert_eq!(deduped[1].name, "DP-1");
    }

    #[test]
    fn read_drm_monitors_clamps_high_dpi_on_small_panel() {
        let env_dpi = env_scale_dpi(Some("2"), None).unwrap_or(96);

        let dir =
            std::env::temp_dir().join(format!("peerparty-drm-dpi-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("card0-eDP-1")).unwrap();
        std::fs::write(dir.join("card0-eDP-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card0-eDP-1/enabled"), "enabled\n").unwrap();
        std::fs::write(dir.join("card0-eDP-1/modes"), "800x1280\n").unwrap();

        std::fs::create_dir_all(dir.join("card0-HDMI-A-1")).unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/enabled"), "enabled\n").unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/modes"), "3840x2160\n").unwrap();

        let mons = read_drm_monitors_with_dpi(&dir, env_dpi);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(mons.len(), 2);
        assert_eq!(mons[0].name, "eDP-1");
        assert_eq!(
            mons[0].bounds.dpi,
            effective_output_dpi(192, 800),
            "800p internal panel clamps leaked 200% DPI"
        );
        assert_eq!(mons[0].bounds.dpi, 120);
        assert_eq!(mons[1].name, "HDMI-A-1");
        assert_eq!(
            mons[1].bounds.dpi, 192,
            "4K external display keeps 200% QT_SCALE_FACTOR"
        );
    }

    #[test]
    fn per_output_fractional_dpi_and_edid_parsers() {
        // Wayland 1/120th snapping and rotation handling.
        assert!((wayland_fractional_scale(3840, 2160, 0, 2194, 1234, 2) - 1.75).abs() < 1e-4);
        assert!((wayland_fractional_scale(2560, 1440, 0, 2048, 1152, 2) - 1.25).abs() < 1e-4);
        assert!((wayland_fractional_scale(1920, 1080, 0, 1280, 720, 2) - 1.5).abs() < 1e-4);
        assert!((wayland_fractional_scale(1280, 800, 0, 1280, 800, 1) - 1.0).abs() < 1e-4);
        // Rotated portrait panel (800x1280 physical, 90° transform -> 1280x800 landscape).
        assert!((wayland_fractional_scale(800, 1280, 1, 1024, 640, 1) - 1.25).abs() < 1e-4);

        // KDE QT_SCREEN_SCALE_FACTORS & kdeglobals.
        let qt = parse_qt_screen_scale_factors("eDP-1=1;HDMI-A-1=2;DP-1=1.25;bad=xyz;=1.5");
        assert_eq!(lookup_connector_scale(&qt, "eDP-1"), Some(1.0));
        assert_eq!(lookup_connector_scale(&qt, "hdmi-a-1"), Some(2.0));
        assert_eq!(lookup_connector_scale(&qt, "DP-1"), Some(1.25));
        assert_eq!(lookup_connector_scale(&qt, "DP-2"), None);

        let kg = "[General]\nName=Plasma\n[KScreen]\nScreenScaleFactors=eDP-1=1;HDMI-A-1=1.75;\n[Other]\nFoo=1\n";
        let kg_scales = parse_kdeglobals_screen_scales(kg);
        assert_eq!(lookup_connector_scale(&kg_scales, "HDMI-A-1"), Some(1.75));
        assert_eq!(lookup_connector_scale(&kg_scales, "eDP-1"), Some(1.0));

        // Plasma 6 kwinoutputconfig.json.
        let kwin_json = r#"[
            {"name":"outputs","data":[
                {"connectorName":"eDP-1","scale":1.0},
                {"connectorName":"HDMI-A-1","scale":1.75},
                {"connectorName":"DP-1","scale":1.25}
            ]},
            {"name":"setups","data":[]}
        ]"#;
        let kwin_scales = parse_kwin_output_scales(kwin_json);
        assert_eq!(lookup_connector_scale(&kwin_scales, "HDMI-A-1"), Some(1.75));
        assert_eq!(lookup_connector_scale(&kwin_scales, "DP-1"), Some(1.25));

        // XRRGetCrtcTransform 16.16 fixed-point matrix.
        let one = 1 << 16;
        assert_eq!(xrr_transform_scale(one, one, one), None);
        let s125 =
            xrr_transform_scale((0.8 * 65536.0) as i32, (0.8 * 65536.0) as i32, one).unwrap();
        assert!((s125 - 1.25).abs() < 1e-3);

        // Priority chain: verified per-output scales bypass height clamping; global fallback clamps.
        assert_eq!(
            resolve_output_dpi(1080, Some(1.75), Some(2.0), None, None, 192),
            (168, true)
        );
        assert_eq!(
            resolve_output_dpi(800, None, Some(1.0), Some(1.5), None, 192),
            (96, true)
        );
        assert_eq!(
            resolve_output_dpi(1080, None, None, Some(1.5), None, 96),
            (144, true)
        );
        assert_eq!(
            resolve_output_dpi(1080, None, None, None, Some(1.25), 96),
            (120, true)
        );
        assert_eq!(
            resolve_output_dpi(800, None, None, None, None, 192),
            (120, false)
        );

        // Native Wayland backend selection predicate.
        assert!(want_native_wayland(Some("wayland-0"), false, None));
        assert!(
            !want_native_wayland(Some("wayland-0"), true, None),
            "Gamescope uses XWayland"
        );
        assert!(!want_native_wayland(Some("wayland-0"), false, Some("x11")));
        assert!(want_native_wayland(
            Some("wayland-0"),
            true,
            Some("wayland")
        ));
        assert!(!want_native_wayland(None, false, Some("wayland")));

        // EDID product name descriptor (0xFC) & PNP fallback.
        let mut edid = [0u8; 128];
        edid[..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        // Manufacturer "GSM" (7, 19, 13 -> (7<<10)|(19<<5)|13 = 0x1E6D)
        edid[8] = 0x1E;
        edid[9] = 0x6D;
        assert_eq!(parse_edid_monitor_name(&edid).as_deref(), Some("GSM"));
        edid[54..59].copy_from_slice(&[0, 0, 0, 0xFC, 0]);
        edid[59..70].copy_from_slice(b"LivingRoom\n");
        assert_eq!(
            parse_edid_monitor_name(&edid).as_deref(),
            Some("LivingRoom")
        );

        // Per-output DPI tracking table.
        record_output_dpi_source("HDMI-A-1", true);
        record_output_dpi_source("VGA-1", false);
        assert!(output_has_per_output_dpi("hdmi-a-1"));
        assert!(!output_has_per_output_dpi("VGA-1"));
        assert!(!output_has_per_output_dpi("UNKNOWN-9"));

        // Gamescope detection ignores stale GAMESCOPE_WAYLAND_DISPLAY left in systemd --user.
        let rt = Path::new("/run/user/1000");
        assert!(is_gamescope_env(Some("gamescope"), None, Some(rt), |_| {
            false
        }));
        assert!(is_gamescope_env(None, Some("gamescope-0"), Some(rt), |p| p
            == rt.join("gamescope-0")));
        assert!(
            !is_gamescope_env(None, Some("gamescope-0"), Some(rt), |_| false),
            "missing socket is stale"
        );
        assert!(
            !is_gamescope_env(Some("KDE"), Some("gamescope-0"), Some(rt), |_| true),
            "KDE desktop overrides stale env"
        );
        assert!(!is_gamescope_env(
            Some("KDE:Plasma"),
            Some("gamescope-0"),
            None,
            |_| true
        ));
        assert!(is_gamescope_env(
            Some("steamos"),
            Some("gamescope-0"),
            Some(rt),
            |p| p == rt.join("gamescope-0")
        ));
        assert!(!is_gamescope_env(None, None, Some(rt), |_| true));
    }

    #[test]
    fn filters_phantom_simpledrm_outputs() {
        assert!(is_phantom_output("Unknown-1"));
        assert!(is_phantom_output("UNKNOWN-2"));
        assert!(is_phantom_output("Unknown"));
        assert!(is_phantom_output("unknown"));
        assert!(is_phantom_output("None-1"));
        assert!(is_phantom_output("none-0"));
        assert!(!is_phantom_output("HDMI-A-1"));
        assert!(!is_phantom_output("DP-1"));
        assert!(!is_phantom_output("eDP-1"));
        assert!(!is_phantom_output("Output 1"));
        assert!(!is_phantom_output(""));

        let mk = |name: &str, x: i32, primary: bool| MonitorInfo {
            bounds: MonitorBounds {
                x,
                y: 0,
                width: 1920,
                height: 1080,
                dpi: 96,
            },
            name: name.into(),
            refresh_hz: 60,
            primary,
        };

        // Real + phantom outputs coexist, with phantom marked primary -> phantom dropped and
        // primary reassigned to a remaining real monitor.
        let mixed = vec![
            mk("Unknown-1", 0, true),
            mk("HDMI-A-1", 1024, false),
            mk("None-1", 2944, false),
        ];
        let filtered = filter_phantom_monitors(mixed);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "HDMI-A-1");
        assert!(filtered[0].primary);

        // Existing primary on a real output is preserved when phantom is dropped.
        let mixed_real_primary = vec![
            mk("eDP-1", 0, false),
            mk("Unknown-1", 1280, false),
            mk("HDMI-A-1", 2304, true),
        ];
        let filtered = filter_phantom_monitors(mixed_real_primary);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].name, "eDP-1");
        assert!(!filtered[0].primary);
        assert_eq!(filtered[1].name, "HDMI-A-1");
        assert!(filtered[1].primary);

        // Phantom-only setup (headless/VM) preserves the phantom output.
        let only_phantom = vec![mk("Unknown-1", 0, true)];
        let kept = filter_phantom_monitors(only_phantom);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].name, "Unknown-1");
        assert!(kept[0].primary);

        // DRM sysfs: real + phantom ignores phantom in both display list and count.
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("peerparty-drm-phantom-test-{pid}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("card0-HDMI-A-1")).unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/enabled"), "enabled\n").unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/modes"), "1920x1080\n").unwrap();

        std::fs::create_dir_all(dir.join("card1-Unknown-1")).unwrap();
        std::fs::write(dir.join("card1-Unknown-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card1-Unknown-1/enabled"), "enabled\n").unwrap();
        std::fs::write(dir.join("card1-Unknown-1/modes"), "1024x768\n").unwrap();

        let displays = read_drm_displays_with_edid(&dir);
        assert_eq!(displays.len(), 1);
        assert_eq!(displays[0].connector, "HDMI-A-1");
        assert_eq!(connected_drm_count_in(&dir), 1);
        let _ = std::fs::remove_dir_all(&dir);

        // DRM sysfs: phantom-only keeps the phantom output in both display list and count.
        let dir_only = std::env::temp_dir().join(format!("peerparty-drm-phantom-only-test-{pid}"));
        let _ = std::fs::remove_dir_all(&dir_only);
        std::fs::create_dir_all(dir_only.join("card0-Unknown-1")).unwrap();
        std::fs::write(dir_only.join("card0-Unknown-1/status"), "connected\n").unwrap();
        std::fs::write(dir_only.join("card0-Unknown-1/enabled"), "enabled\n").unwrap();
        std::fs::write(dir_only.join("card0-Unknown-1/modes"), "1024x768\n").unwrap();

        let displays = read_drm_displays_with_edid(&dir_only);
        assert_eq!(displays.len(), 1);
        assert_eq!(displays[0].connector, "Unknown-1");
        assert_eq!(connected_drm_count_in(&dir_only), 1);
        let _ = std::fs::remove_dir_all(&dir_only);
    }
}
