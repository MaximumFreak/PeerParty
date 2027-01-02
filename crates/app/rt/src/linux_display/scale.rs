//! DPI and per-output fractional scale parsing, KDE/KWin scale maps, and source tracking.

use std::collections::HashMap;
use std::sync::OnceLock;

use peerparty_base::sync::Mutex;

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
    map.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .is_some_and(|(_, &v)| v)
}

/// Reads KDE per-output scale maps from environment (`QT_SCREEN_SCALE_FACTORS`) and user
/// config (`~/.config/kdeglobals`, `~/.config/kwinoutputconfig.json`).
#[cfg(unix)]
type ScaleEntries = Vec<(String, f32)>;

#[cfg(unix)]
type FileStamp = (Option<std::time::SystemTime>, u64);

#[cfg(unix)]
struct CachedScaleFile {
    path: std::path::PathBuf,
    stamp: Option<FileStamp>,
    entries: ScaleEntries,
}

#[cfg(unix)]
fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

#[cfg(unix)]
fn read_cached_scale_file(
    slot: &mut Option<CachedScaleFile>,
    path: std::path::PathBuf,
    parse: fn(&str) -> ScaleEntries,
) -> ScaleEntries {
    let stamp = file_stamp(&path);
    if let Some(cached) = slot.as_ref()
        && cached.path == path
        && cached.stamp == stamp
    {
        return cached.entries.clone();
    }
    let entries = if stamp.is_some() {
        std::fs::read_to_string(&path)
            .map(|text| parse(&text))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    *slot = Some(CachedScaleFile {
        path,
        stamp,
        entries: entries.clone(),
    });
    entries
}

#[cfg(unix)]
pub(super) fn read_kde_scale_maps() -> (ScaleEntries, ScaleEntries) {
    type KdeCache = (Option<CachedScaleFile>, Option<CachedScaleFile>);
    static KDE_CACHE: OnceLock<Mutex<KdeCache>> = OnceLock::new();
    let mut qt = std::env::var("QT_SCREEN_SCALE_FACTORS")
        .ok()
        .map(|raw| parse_qt_screen_scale_factors(&raw))
        .unwrap_or_default();
    let Some(dir) = crate::os::linux::xdg_dir("XDG_CONFIG_HOME", ".config") else {
        return (qt, Vec::new());
    };
    let mut cache = KDE_CACHE.get_or_init(|| Mutex::new((None, None))).lock();
    if qt.is_empty() {
        qt = read_cached_scale_file(
            &mut cache.0,
            dir.join("kdeglobals"),
            parse_kdeglobals_screen_scales,
        );
    }
    let kwin = read_cached_scale_file(
        &mut cache.1,
        dir.join("kwinoutputconfig.json"),
        parse_kwin_output_scales,
    );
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
