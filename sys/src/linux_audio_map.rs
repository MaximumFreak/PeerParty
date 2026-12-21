//! Linux / SteamOS PipeWire & ALSA display-to-audio-sink discovery and matching.
//!
//! Pure parsers (`parse_eld`, `parse_pactl_sinks_json`, `parse_pactl_sinks_text`,
//! `parse_pw_dump_filter_sinks`, `parse_pactl_sink_inputs_json`, `parse_pactl_sink_inputs_text`,
//! `map_display_to_sink`) compile and run unit tests on every OS; live `/proc/asound` and
//! `pactl` / `pw-dump` probes are `#[cfg(unix)]`.

use std::collections::HashSet;

use peerparty_rt::linux_display::DrmDisplayInfo;

#[cfg(unix)]
mod live;
mod parsers;
#[cfg(test)]
mod tests;

#[cfg(unix)]
pub use live::{list_sink_inputs, resolve_live_snapshot};
pub use parsers::{
    annotate_filter_sinks, parse_eld, parse_pactl_sink_inputs_json, parse_pactl_sink_inputs_text,
    parse_pactl_sinks_json, parse_pactl_sinks_text, parse_pw_dump_filter_sinks,
};

/// One PipeWire / PulseAudio output sink discovered via `pactl list sinks`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioSink {
    pub index: u32,
    pub name: String,
    pub description: String,
    pub state: String,
    pub active_port: String,
    pub active_port_available: bool,
    pub alsa_card: Option<u32>,
    pub alsa_device: Option<u32>,
    pub alsa_card_name: String,
    pub device_bus_path: String,
    pub device_api: String,
    pub media_class: String,
    pub node_name: String,
    pub factory_name: String,
    pub is_filter_chain: bool,
    pub is_default: bool,
}

impl AudioSink {
    pub fn is_hdmi_or_dp(&self) -> bool {
        let lower_name = self.name.to_ascii_lowercase();
        let lower_port = self.active_port.to_ascii_lowercase();
        let lower_desc = self.description.to_ascii_lowercase();
        lower_name.contains("hdmi")
            || lower_name.contains("displayport")
            || lower_port.contains("hdmi")
            || lower_port.contains("displayport")
            || lower_desc.contains("hdmi")
            || lower_desc.contains("displayport")
    }

    pub fn is_bluetooth_or_usb(&self) -> bool {
        let lower = self.name.to_ascii_lowercase();
        let api = self.device_api.to_ascii_lowercase();
        lower.starts_with("bluez_output.")
            || lower.contains("bluez")
            || lower.contains(".usb-")
            || api.contains("bluez")
    }

    pub fn is_internal_card(&self) -> bool {
        if self.is_hdmi_or_dp() || self.is_bluetooth_or_usb() {
            return false;
        }
        let lower_name = self.name.to_ascii_lowercase();
        let lower_card = self.alsa_card_name.to_ascii_lowercase();
        let lower_desc = self.description.to_ascii_lowercase();
        lower_name.contains("acp5x")
            || lower_name.contains("sof-")
            || lower_name.contains("nau8821")
            || lower_name.contains("analog")
            || lower_name.contains("speaker")
            || lower_name.contains("headphone")
            || lower_card.contains("acp5x")
            || lower_card.contains("sof")
            || lower_card.contains("hda")
            || lower_desc.contains("speaker")
            || lower_desc.contains("headphone")
            || lower_desc.contains("built-in")
    }

    pub fn is_internal_headphones_active(&self) -> bool {
        if !self.is_internal_card() || !self.active_port_available {
            return false;
        }
        let lower_port = self.active_port.to_ascii_lowercase();
        let lower_name = self.name.to_ascii_lowercase();
        let lower_desc = self.description.to_ascii_lowercase();
        lower_port.contains("headphone")
            || lower_port.contains("headset")
            || lower_name.contains("headphone")
            || lower_desc.contains("headphone")
    }

    pub fn is_internal_speaker_filter(&self) -> bool {
        if !self.is_filter_chain || self.is_hdmi_or_dp() || self.is_bluetooth_or_usb() {
            return false;
        }
        let lower_name = self.name.to_ascii_lowercase();
        let lower_desc = self.description.to_ascii_lowercase();
        lower_name.contains("filter")
            || lower_name.contains("speaker")
            || lower_name.contains("deck")
            || lower_desc.contains("speaker")
            || lower_desc.contains("filter")
            || lower_desc.contains("steam deck")
    }
}

/// One active PipeWire `filter-chain` virtual `Audio/Sink` node found via `pw-dump`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilterChainSink {
    pub node_name: String,
    pub node_description: String,
    pub target_hint: String,
}

/// One parsed `/proc/asound/card*/eld#*` entry from Linux's HDMI/DP audio driver.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlsaEld {
    pub card: u32,
    pub eld_name: String,
    pub pcm_device: Option<u32>,
    pub monitor_present: bool,
    pub eld_valid: bool,
    pub monitor_name: String,
    pub manufacture_id: Option<u16>,
    pub product_id: Option<u16>,
    pub connection_type: String,
}

/// One active playback stream (`sink-input`) discovered via `pactl list sink-inputs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SinkInput {
    pub index: u32,
    pub sink_index: u32,
    pub muted: bool,
    pub app_name: String,
    pub process_id: Option<u32>,
    pub peerparty_session: Option<u32>,
    pub peerparty_slot: Option<usize>,
}

/// Resolved audio target for one physical DRM display connector.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayAudioRoute {
    pub connector: String,
    pub display_name: String,
    pub is_internal: bool,
    pub sink_name: Option<String>,
    pub sink_description: Option<String>,
    pub sink_index: Option<u32>,
    pub reason: String,
}

/// Complete point-in-time snapshot of PipeWire sinks, ALSA ELDs, DRM displays, and
/// resolved display→sink routes (used both by the live router and for `[audio-route]` logs).
#[derive(Clone, Debug, Default)]
pub struct LiveAudioSnapshot {
    pub default_sink: Option<String>,
    pub sinks: Vec<AudioSink>,
    pub elds: Vec<AlsaEld>,
    pub displays: Vec<DrmDisplayInfo>,
    pub routes: Vec<DisplayAudioRoute>,
}

/// Resolves a single physical DRM display to its corresponding PipeWire `AudioSink`.
pub fn map_display_to_sink(
    display: &DrmDisplayInfo,
    all_displays: &[DrmDisplayInfo],
    sinks: &[AudioSink],
    elds: &[AlsaEld],
    claimed_sinks: &HashSet<String>,
) -> DisplayAudioRoute {
    let base = DisplayAudioRoute {
        connector: display.connector.clone(),
        display_name: display.display_label(),
        is_internal: display.is_internal,
        sink_name: None,
        sink_description: None,
        sink_index: None,
        reason: String::new(),
    };

    if display.is_internal {
        // 1. Active 3.5 mm headphones on internal Deck/laptop card take priority so
        //    plugging earbuds into the Deck routes Player 1 to earbuds automatically.
        if let Some(s) = sinks.iter().find(|s| s.is_internal_headphones_active()) {
            return DisplayAudioRoute {
                sink_name: Some(s.name.clone()),
                sink_description: Some(s.description.clone()),
                sink_index: Some(s.index),
                reason: format!("internal-headphones(port={})", s.active_port),
                ..base
            };
        }
        // 2. SteamOS internal speaker DSP filter-chain virtual sink preserves Valve's
        //    EQ/limiter and hardware volume sync instead of bypassing to raw acp5x/sof.
        if let Some(s) = sinks
            .iter()
            .find(|s| s.is_internal_speaker_filter() && s.active_port_available)
        {
            return DisplayAudioRoute {
                sink_name: Some(s.name.clone()),
                sink_description: Some(s.description.clone()),
                sink_index: Some(s.index),
                reason: "internal-filter-chain-dsp".into(),
                ..base
            };
        }
        // 3. Fallback to internal PCI/platform ALSA analog/speaker sink.
        if let Some(s) = sinks
            .iter()
            .find(|s| s.is_internal_card() && s.active_port_available && !s.is_filter_chain)
            .or_else(|| sinks.iter().find(|s| s.is_internal_card()))
        {
            return DisplayAudioRoute {
                sink_name: Some(s.name.clone()),
                sink_description: Some(s.description.clone()),
                sink_index: Some(s.index),
                reason: format!(
                    "internal-alsa(card={:?},port={})",
                    s.alsa_card, s.active_port
                ),
                ..base
            };
        }
        return DisplayAudioRoute {
            reason: "no-internal-sink-found".into(),
            ..base
        };
    }

    // External HDMI/DP display (including USB-C DP-Alt-Mode docks):
    // Tier 1: Exact EDID <-> ALSA ELD match.
    let valid_elds: Vec<&AlsaEld> = elds
        .iter()
        .filter(|e| e.monitor_present && e.eld_valid)
        .collect();
    let matched_eld = valid_elds
        .iter()
        .copied()
        .find(|e| {
            let ids_match = match (display.edid_ids, e.manufacture_id, e.product_id) {
                (Some((dm, dp)), Some(em), Some(ep)) => {
                    (dm == em || dm.swap_bytes() == em) && dp == ep
                }
                _ => false,
            };
            let name_match = !e.monitor_name.is_empty()
                && e.monitor_name.eq_ignore_ascii_case(&display.friendly_name);
            ids_match && (name_match || e.monitor_name.is_empty())
        })
        .or_else(|| {
            valid_elds.iter().copied().find(|e| {
                !e.monitor_name.is_empty()
                    && e.monitor_name.eq_ignore_ascii_case(&display.friendly_name)
            })
        });

    if let Some(eld) = matched_eld {
        let sink = sinks
            .iter()
            .find(|s| {
                s.alsa_card == Some(eld.card)
                    && eld.pcm_device.is_some_and(|d| s.alsa_device == Some(d))
                    && s.is_hdmi_or_dp()
                    && s.active_port_available
                    && !claimed_sinks.contains(&s.name)
            })
            .or_else(|| {
                sinks.iter().find(|s| {
                    s.alsa_card == Some(eld.card)
                        && s.is_hdmi_or_dp()
                        && s.active_port_available
                        && !claimed_sinks.contains(&s.name)
                })
            });
        if let Some(s) = sink {
            return DisplayAudioRoute {
                sink_name: Some(s.name.clone()),
                sink_description: Some(s.description.clone()),
                sink_index: Some(s.index),
                reason: format!(
                    "edid-eld-match(card={},eld={},pcm={:?},mon={:?})",
                    eld.card, eld.eld_name, eld.pcm_device, eld.monitor_name
                ),
                ..base
            };
        }
        return DisplayAudioRoute {
            reason: format!(
                "eld-found-no-active-sink(card={},eld={},mon={:?})",
                eld.card, eld.eld_name, eld.monitor_name
            ),
            ..base
        };
    }

    // Tier 2: Deterministic 1:1 external fallback when EDID/ELD names are omitted
    // and there is exactly 1 external display and 1 available unclaimed HDMI/DP sink.
    let external_count = all_displays.iter().filter(|d| !d.is_internal).count();
    let avail_hdmi: Vec<&AudioSink> = sinks
        .iter()
        .filter(|s| {
            s.is_hdmi_or_dp() && s.active_port_available && !claimed_sinks.contains(&s.name)
        })
        .collect();
    if external_count == 1 && avail_hdmi.len() == 1 {
        let s = avail_hdmi[0];
        return DisplayAudioRoute {
            sink_name: Some(s.name.clone()),
            sink_description: Some(s.description.clone()),
            sink_index: Some(s.index),
            reason: "single-external-1to1-fallback".into(),
            ..base
        };
    }

    // Tier 3: No display audio sink available (e.g. speakerless monitor or shared GPU profile).
    DisplayAudioRoute {
        reason: format!(
            "no-display-audio(ext_displays={external_count},avail_hdmi_sinks={},valid_elds={})",
            avail_hdmi.len(),
            valid_elds.len()
        ),
        ..base
    }
}

/// Resolves all connected displays to their audio routes without double-claiming a single
/// GPU HDMI sink across two external displays.
pub fn resolve_all_display_sinks(
    displays: &[DrmDisplayInfo],
    sinks: &[AudioSink],
    elds: &[AlsaEld],
) -> Vec<DisplayAudioRoute> {
    let mut claimed = HashSet::new();
    let mut routes = Vec::with_capacity(displays.len());
    for d in displays {
        let r = map_display_to_sink(d, displays, sinks, elds, &claimed);
        if !d.is_internal
            && let Some(sn) = &r.sink_name
        {
            claimed.insert(sn.clone());
        }
        routes.push(r);
    }
    routes
}

/// Compact human-friendly label for a sink in pill buttons and pre-launch previews.
pub fn short_sink_label(sink: &AudioSink) -> String {
    if sink.is_internal_headphones_active() {
        return "Headphones".into();
    }
    if sink.is_internal_speaker_filter() || (sink.is_internal_card() && !sink.is_hdmi_or_dp()) {
        let d = sink.description.to_ascii_lowercase();
        if d.contains("steam deck")
            || sink.name.to_ascii_lowercase().contains("acp5x")
            || sink.name.to_ascii_lowercase().contains("nau8821")
        {
            return "Deck Speakers".into();
        }
        return "Speakers".into();
    }
    if sink.is_bluetooth_or_usb() {
        let trimmed = sink.description.trim();
        if !trimmed.is_empty() {
            return truncate_label(trimmed, 18);
        }
    }
    if sink.is_hdmi_or_dp() {
        let trimmed = sink.description.trim();
        // PipeWire HDMI/DP descriptions on SteamOS/Linux often end with the EDID monitor
        // name in brackets, e.g. "Radeon High Definition Audio Controller ... [LG TV SSCR2]".
        if let Some(bracketed) = trimmed
            .rsplit_once('[')
            .and_then(|(_, rest)| rest.strip_suffix(']'))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return truncate_label(bracketed, 18);
        }
        if !trimmed.is_empty() {
            return truncate_label(trimmed, 18);
        }
        return "HDMI / TV".into();
    }
    truncate_label(sink.description.trim(), 18)
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", head.trim_end())
    } else {
        head
    }
}

/// Formats a multi-line `[audio-route]` diagnostic dump of the current snapshot so the
/// user can verify sinks, SteamOS `filter-chain` detection, ALSA ELDs, DRM connectors,
/// and resolved mappings directly from PeerParty's session log after a Steam Deck run.
pub fn format_snapshot_diagnostics(snap: &LiveAudioSnapshot) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "[audio-route] snapshot: default_sink={:?} sinks={} elds={} displays={}",
        snap.default_sink.as_deref().unwrap_or("<none>"),
        snap.sinks.len(),
        snap.elds.len(),
        snap.displays.len()
    ));
    for s in &snap.sinks {
        lines.push(format!(
            "[audio-route]   sink #{}: name={:?} desc={:?} state={} port={:?}(avail={}) card={:?} dev={:?} filter_chain={} internal={} hdmi={} default={}",
            s.index,
            s.name,
            s.description,
            s.state,
            s.active_port,
            s.active_port_available,
            s.alsa_card,
            s.alsa_device,
            s.is_filter_chain,
            s.is_internal_card(),
            s.is_hdmi_or_dp(),
            s.is_default
        ));
    }
    for e in &snap.elds {
        lines.push(format!(
            "[audio-route]   eld card{}/{}: present={} valid={} mon={:?} mfg={:?} prod={:?} conn={} pcm={:?}",
            e.card,
            e.eld_name,
            e.monitor_present,
            e.eld_valid,
            e.monitor_name,
            e.manufacture_id.map(|v| format!("{v:#06x}")),
            e.product_id.map(|v| format!("{v:#06x}")),
            e.connection_type,
            e.pcm_device
        ));
    }
    for d in &snap.displays {
        lines.push(format!(
            "[audio-route]   drm {}: name={:?} internal={} enabled={} mode={}x{}@{}Hz edid_ids={:?}",
            d.connector,
            d.friendly_name,
            d.is_internal,
            d.enabled,
            d.width,
            d.height,
            d.refresh_hz,
            d.edid_ids.map(|(m, p)| format!("({m:#06x},{p:#06x})"))
        ));
    }
    for r in &snap.routes {
        lines.push(format!(
            "[audio-route]   map {} ({}) -> {} [{}]",
            r.connector,
            r.display_name,
            r.sink_name.as_deref().unwrap_or("<System Default>"),
            r.reason
        ));
    }
    lines
}
