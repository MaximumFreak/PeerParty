//! Connector name validation and kscreen-doctor 60Hz mode selection.

use super::*;

/// Validates a DRM connector name before passing it to `kscreen-doctor` (alphanumeric,
/// `-`, `_`, `.` only — rejects whitespace or shell/arg-injection characters).
pub fn is_safe_connector_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// Strips ANSI SGR color escape sequences from `kscreen-doctor -o` output.
pub(super) fn strip_ansi_escapes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for nc in chars.by_ref() {
                if nc.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub(super) fn is_internal_connector_name(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    up.starts_with("EDP") || up.starts_with("DSI") || up.starts_with("LVDS")
}

/// Mode override chosen for an external connector during handheld multi-display handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KscreenModeOverride {
    /// DRM connector name (e.g. `HDMI-A-1`).
    pub connector: String,
    /// Mode ID reported by `kscreen-doctor -o`.
    pub mode_id: String,
    /// Human-readable mode specification (e.g. `1920x1080@60`).
    pub label: String,
    /// Mode horizontal resolution in pixels.
    pub width: u32,
}

/// Parses `kscreen-doctor -o` output and selects a `1920x1080@~60Hz` mode for any external
/// `>1080p` connector whose active/preferred mode is capped at `<= 35 Hz` (such as a 4K TV
/// running at `3840x2160@30Hz` over a USB-C HDMI 1.4 dock). Halves display scanout latency
/// (`33 ms -> 16.6 ms`) while leaving internal panels and 60+ Hz external displays untouched.
pub fn select_preferred_60hz_modes(
    kscreen_output: &str,
    connectors: &[ConnectorTarget],
) -> Vec<KscreenModeOverride> {
    let clean = strip_ansi_escapes(kscreen_output);
    let wanted: Vec<&str> = connectors
        .iter()
        .filter(|c| is_safe_connector_name(&c.name) && !is_internal_connector_name(&c.name))
        .map(|c| c.name.as_str())
        .collect();
    if wanted.is_empty() {
        return Vec::new();
    }

    let mut cur_output: Option<String> = None;
    let mut in_modes = false;
    let mut mode_entries: Vec<(String, String, u32, u32, f32, bool, bool)> = Vec::new();
    let mut overrides = Vec::new();

    let flush = |out_name: &Option<String>,
                 entries: &mut Vec<(String, String, u32, u32, f32, bool, bool)>,
                 overrides: &mut Vec<KscreenModeOverride>| {
        if let Some(name) = out_name
            && wanted.contains(&name.as_str())
            && !entries.is_empty()
        {
            // Current (`*`), else preferred (`!`), else first listed mode.
            let active = entries
                .iter()
                .find(|e| e.5)
                .or_else(|| entries.iter().find(|e| e.6))
                .or_else(|| entries.first());
            if let Some((_, _, cur_w, cur_h, cur_hz, _, _)) = active
                && u64::from(*cur_w) * u64::from(*cur_h) > 1920 * 1080
                && *cur_hz <= 35.0
            {
                // Pick the 1920x1080 mode >= 55 Hz closest to 60 Hz (e.g. 60 or 59.94).
                let best = entries
                    .iter()
                    .filter(|(_, _, w, h, hz, _, _)| *w == 1920 && *h == 1080 && *hz >= 55.0)
                    .min_by(|a, b| {
                        let da = (a.4 - 60.0).abs();
                        let db = (b.4 - 60.0).abs();
                        da.total_cmp(&db)
                    });
                if let Some((id, label, w, _, _, _, _)) = best {
                    overrides.push(KscreenModeOverride {
                        connector: name.clone(),
                        mode_id: id.clone(),
                        label: label.clone(),
                        width: *w,
                    });
                }
            }
        }
        entries.clear();
    };

    for line in clean.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Output:") {
            flush(&cur_output, &mut mode_entries, &mut overrides);
            let name = rest.split_whitespace().nth(1).map(str::to_string);
            cur_output = name;
            in_modes = false;
            continue;
        }
        let tokens_str = if let Some(rest) = trimmed.strip_prefix("Modes:") {
            in_modes = true;
            rest
        } else if in_modes
            && !trimmed.is_empty()
            && trimmed.chars().next().is_some_and(|c| c.is_ascii_digit())
        {
            trimmed
        } else {
            if !trimmed.is_empty() {
                in_modes = false;
            }
            continue;
        };
        for tok in tokens_str.split_whitespace() {
            let Some((id, spec_raw)) = tok.split_once(':') else {
                continue;
            };
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                continue;
            }
            let is_cur = spec_raw.contains('*');
            let is_pref = spec_raw.contains('!');
            let spec = spec_raw.trim_end_matches(['*', '!']);
            let Some((wh, hz_s)) = spec.split_once('@') else {
                continue;
            };
            let Some((w_s, h_s)) = wh.split_once('x') else {
                continue;
            };
            let (Ok(w), Ok(h), Ok(hz)) =
                (w_s.parse::<u32>(), h_s.parse::<u32>(), hz_s.parse::<f32>())
            else {
                continue;
            };
            if w > 0 && h > 0 && hz.is_finite() && hz > 0.0 {
                mode_entries.push((id.to_string(), spec.to_string(), w, h, hz, is_cur, is_pref));
            }
        }
    }
    flush(&cur_output, &mut mode_entries, &mut overrides);
    overrides
}

/// Builds the `kscreen-doctor` argument list to enable and lay out `connectors` side by
/// side from left to right, applying any `mode_overrides` and marking `connectors[0]`
/// primary at `(0, 0)` so `--monitor` and `PaneSlot::monitor` indices match Gaming Mode.
pub fn build_kscreen_doctor_args_with_modes(
    connectors: &[ConnectorTarget],
    mode_overrides: &[KscreenModeOverride],
) -> Vec<String> {
    let mut args = Vec::new();
    let mut x = 0u32;
    let mut valid_idx = 0usize;
    for c in connectors {
        if !is_safe_connector_name(&c.name) || c.width == 0 || c.height == 0 {
            continue;
        }
        args.push(format!("output.{}.enable", c.name));
        let eff_w = if let Some(ov) = mode_overrides.iter().find(|m| m.connector == c.name) {
            args.push(format!("output.{}.mode.{}", c.name, ov.mode_id));
            ov.width
        } else {
            c.width
        };
        args.push(format!("output.{}.position.{x},0", c.name));
        if valid_idx == 0 {
            args.push(format!("output.{}.primary", c.name));
        }
        x = x.saturating_add(eff_w);
        valid_idx += 1;
    }
    args
}

/// Builds the `kscreen-doctor` argument list to enable and lay out `connectors` side by
/// side from left to right, marking `connectors[0]` primary at `(0, 0)` so `--monitor`
/// and `PaneSlot::monitor` indices match Gaming Mode's preview 1:1.
#[cfg(test)]
pub fn build_kscreen_doctor_args(connectors: &[ConnectorTarget]) -> Vec<String> {
    build_kscreen_doctor_args_with_modes(connectors, &[])
}
