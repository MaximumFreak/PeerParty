//! DRM sysfs connector discovery, EDID monitor identification, and fallback monitor enumeration.

use std::path::Path;

use crate::display::{MonitorBounds, MonitorInfo};

use super::{effective_output_dpi, env_scale_dpi, is_phantom_output, parse_mode_line};

/// Cleans a DRM sysfs connector directory name (`card0-HDMI-A-1` -> `HDMI-A-1`).
pub fn clean_drm_connector(dir_name: &str) -> String {
    if let Some((_, rest)) = dir_name.split_once('-')
        && dir_name.starts_with("card")
    {
        return rest.to_string();
    }
    dir_name.to_string()
}

/// Parses a human-friendly monitor name from a raw VESA EDID 1.3/1.4 block (`>= 128` bytes):
/// prefers the Display Product Name descriptor (`0xFC`), falling back to the 3-letter PNP
/// manufacturer code when present.
pub fn parse_edid_monitor_name(edid: &[u8]) -> Option<String> {
    const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if edid.len() < 128 || edid.get(..8) != Some(&HEADER[..]) {
        return None;
    }
    for offset in [54usize, 72, 90, 108] {
        let Some(block) = edid.get(offset..offset + 18) else {
            continue;
        };
        if let [0, 0, 0, 0xFC, 0, raw @ ..] = block {
            let end = raw
                .iter()
                .position(|&b| b == 0x0A || b == 0x00)
                .unwrap_or(raw.len());
            let name: String = raw
                .iter()
                .take(end)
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
    let (Some(&b8), Some(&b9)) = (edid.get(8), edid.get(9)) else {
        return None;
    };
    let mfg = u16::from_be_bytes([b8, b9]);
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
/// identical-name HDMI/DP monitors). Linux `snd_hdmi_eld` stores
/// `manufacture_id = get_unaligned_le16(&buf[16])` and
/// `product_id = get_unaligned_le16(&buf[18])`, matching EDID bytes `8..10` and `10..12`
/// interpreted as little-endian `u16`.
pub fn parse_edid_ids(edid: &[u8]) -> Option<(u16, u16)> {
    const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if edid.len() < 128 || edid.get(..8) != Some(&HEADER[..]) {
        return None;
    }
    let mfg = u16::from_le_bytes([*edid.get(8)?, *edid.get(9)?]);
    let prod = u16::from_le_bytes([*edid.get(10)?, *edid.get(11)?]);
    if mfg == 0 && prod == 0 {
        return None;
    }
    Some((mfg, prod))
}

/// Rich physical DRM connector descriptor (including disabled outputs hidden by Gamescope
/// and friendly EDID monitor names).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrmDisplayInfo {
    /// Cleaned DRM connector name (e.g. `"HDMI-A-1"`, `"eDP-1"`).
    pub connector: String,
    /// Friendly EDID product name, `"Internal Display"`, or connector fallback.
    pub friendly_name: String,
    /// Optional raw EDID `(manufacture_id, product_id)` for ALSA ELD disambiguation.
    pub edid_ids: Option<(u16, u16)>,
    /// Preferred mode width in pixels.
    pub width: u32,
    /// Preferred mode height in pixels.
    pub height: u32,
    /// Preferred mode refresh rate in hertz.
    pub refresh_hz: u32,
    /// Whether the DRM connector is currently enabled.
    pub enabled: bool,
    /// Whether the connector is an internal panel (`eDP`, `DSI`, or `LVDS`).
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
/// modes. Internal panels (`eDP`/`DSI`/`LVDS`) are ordered ahead of external displays (`HDMI`/`DP`).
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

pub(super) fn read_drm_monitors_with_dpi(drm_root: &Path, env_dpi: u32) -> Vec<MonitorInfo> {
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
