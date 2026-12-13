//! Linux / SteamOS PipeWire & ALSA display-to-audio-sink discovery and matching.
//!
//! Pure parsers (`parse_eld`, `parse_pactl_sinks_json`, `parse_pactl_sinks_text`,
//! `parse_pw_dump_filter_sinks`, `parse_pactl_sink_inputs_json`, `parse_pactl_sink_inputs_text`,
//! `map_display_to_sink`) compile and run unit tests on every OS; live `/proc/asound` and
//! `pactl` / `pw-dump` probes are `#[cfg(unix)]`.

use std::collections::HashSet;

use peerparty_launcher_rt::linux_display::DrmDisplayInfo;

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
    #[allow(dead_code)]
    pub device_bus_path: String,
    pub device_api: String,
    #[allow(dead_code)]
    pub media_class: String,
    pub node_name: String,
    #[allow(dead_code)]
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
    #[allow(dead_code)]
    pub node_description: String,
    #[allow(dead_code)]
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
    #[allow(dead_code)]
    pub is_internal: bool,
    pub sink_name: Option<String>,
    #[allow(dead_code)]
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

/// Parses a hex or decimal `u16` from `/proc/asound/card*/eld#*` (e.g. `0x1e6d` or `7789`).
fn parse_u16_auto(raw: &str) -> Option<u16> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u16>().ok()
    }
}

/// Parses `/proc/asound/card<card>/<eld_name>` into an `AlsaEld` descriptor.
pub fn parse_eld(card: u32, eld_name: &str, text: &str) -> Option<AlsaEld> {
    let mut eld = AlsaEld {
        card,
        eld_name: eld_name.to_string(),
        ..AlsaEld::default()
    };
    let mut saw_any = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, |c: char| c.is_ascii_whitespace());
        let key = parts.next().unwrap_or("").trim();
        let val = parts.next().unwrap_or("").trim();
        match key {
            "monitor_present" => {
                saw_any = true;
                eld.monitor_present = val == "1";
            }
            "eld_valid" => {
                saw_any = true;
                eld.eld_valid = val == "1";
            }
            "monitor_name" => {
                saw_any = true;
                eld.monitor_name = val.to_string();
            }
            "manufacture_id" => {
                saw_any = true;
                eld.manufacture_id = parse_u16_auto(val);
            }
            "product_id" => {
                saw_any = true;
                eld.product_id = parse_u16_auto(val);
            }
            "connection_type" => {
                saw_any = true;
                eld.connection_type = val.to_string();
            }
            _ => {}
        }
    }
    saw_any.then_some(eld)
}

/// Parses `pactl --format=json list sinks` output into `Vec<AudioSink>`.
pub fn parse_pactl_sinks_json(text: &str) -> Result<Vec<AudioSink>, String> {
    let arr: Vec<serde_json::Value> = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let index = item.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            continue;
        }
        let description = item
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or(&name)
            .to_string();
        let state = item
            .get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let active_port = item
            .get("active_port")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut active_port_available = true;
        if let Some(ports) = item.get("ports").and_then(|v| v.as_array()) {
            if !active_port.is_empty() {
                if let Some(p) = ports
                    .iter()
                    .find(|p| p.get("name").and_then(|n| n.as_str()) == Some(active_port.as_str()))
                {
                    let avail = p
                        .get("availability")
                        .and_then(|v| v.as_str())
                        .unwrap_or("available");
                    active_port_available = !avail.eq_ignore_ascii_case("not available");
                }
            } else if !ports.is_empty() {
                active_port_available = ports.iter().any(|p| {
                    !p.get("availability")
                        .and_then(|v| v.as_str())
                        .unwrap_or("available")
                        .eq_ignore_ascii_case("not available")
                });
            }
        }
        let props = item.get("properties").and_then(|v| v.as_object());
        let prop = |k: &str| -> String {
            props
                .and_then(|m| m.get(k))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let alsa_card = prop("alsa.card").parse::<u32>().ok();
        let alsa_device = prop("alsa.device").parse::<u32>().ok();
        let alsa_card_name = prop("alsa.card_name");
        let device_bus_path = prop("device.bus_path");
        let device_api = prop("device.api");
        let media_class = prop("media.class");
        let node_name = {
            let n = prop("node.name");
            if n.is_empty() { name.clone() } else { n }
        };
        let factory_name = prop("factory.name");
        let is_filter_chain = factory_name.contains("filter")
            || prop("filter.smart").eq_ignore_ascii_case("true")
            || prop("node.virtual").eq_ignore_ascii_case("true")
            || node_name.to_ascii_lowercase().contains("filter_chain")
            || node_name.to_ascii_lowercase().contains("filter-chain")
            || node_name.to_ascii_lowercase().starts_with("effect_input.");
        out.push(AudioSink {
            index,
            name,
            description,
            state,
            active_port,
            active_port_available,
            alsa_card,
            alsa_device,
            alsa_card_name,
            device_bus_path,
            device_api,
            media_class,
            node_name,
            factory_name,
            is_filter_chain,
            is_default: false,
        });
    }
    Ok(out)
}

/// Plain-text fallback parser for `pactl list sinks`.
pub fn parse_pactl_sinks_text(text: &str) -> Vec<AudioSink> {
    let mut out = Vec::new();
    let mut cur: Option<AudioSink> = None;
    let mut port_avail: Vec<(String, bool)> = Vec::new();
    let flush = |out: &mut Vec<AudioSink>,
                 cur: &mut Option<AudioSink>,
                 port_avail: &mut Vec<(String, bool)>| {
        if let Some(mut s) = cur.take() {
            if !s.active_port.is_empty()
                && let Some((_, avail)) = port_avail.iter().find(|(p, _)| p == &s.active_port)
            {
                s.active_port_available = *avail;
            }
            if s.node_name.is_empty() {
                s.node_name = s.name.clone();
            }
            if !s.name.is_empty() {
                out.push(s);
            }
        }
        port_avail.clear();
    };
    let mut in_ports = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Sink #") {
            flush(&mut out, &mut cur, &mut port_avail);
            in_ports = false;
            if let Ok(idx) = rest.trim().parse::<u32>() {
                cur = Some(AudioSink {
                    index: idx,
                    active_port_available: true,
                    ..AudioSink::default()
                });
            }
            continue;
        }
        let Some(s) = cur.as_mut() else { continue };
        if trimmed == "Ports:" {
            in_ports = true;
            continue;
        }
        if trimmed.starts_with("Active Port:") {
            in_ports = false;
            s.active_port = trimmed
                .trim_start_matches("Active Port:")
                .trim()
                .to_string();
            continue;
        }
        if trimmed == "Properties:" || trimmed == "Formats:" {
            in_ports = false;
            continue;
        }
        if in_ports {
            if let Some((port_name, rest)) = trimmed.split_once(':') {
                let avail = !rest.to_ascii_lowercase().contains("not available");
                port_avail.push((port_name.trim().to_string(), avail));
            }
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("Name:") {
            s.name = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("Description:") {
            s.description = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("State:") {
            s.state = v.trim().to_string();
        } else if let Some((k, v)) = trimmed.split_once(" = ") {
            let val = v.trim().trim_matches('"');
            match k.trim() {
                "alsa.card" => s.alsa_card = val.parse().ok(),
                "alsa.device" => s.alsa_device = val.parse().ok(),
                "alsa.card_name" => s.alsa_card_name = val.to_string(),
                "device.bus_path" => s.device_bus_path = val.to_string(),
                "device.api" => s.device_api = val.to_string(),
                "media.class" => s.media_class = val.to_string(),
                "node.name" => s.node_name = val.to_string(),
                "factory.name" => {
                    s.factory_name = val.to_string();
                    if val.contains("filter") {
                        s.is_filter_chain = true;
                    }
                }
                "node.virtual" | "filter.smart" => {
                    if val.eq_ignore_ascii_case("true") {
                        s.is_filter_chain = true;
                    }
                }
                _ => {}
            }
        }
    }
    flush(&mut out, &mut cur, &mut port_avail);
    out
}

/// Parses `pw-dump` JSON output to identify SteamOS `filter-chain` virtual `Audio/Sink` nodes
/// (such as Valve's Steam Deck speaker EQ/limiter DSP sink).
pub fn parse_pw_dump_filter_sinks(text: &str) -> Vec<FilterChainSink> {
    let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for obj in arr {
        if obj.get("type").and_then(|v| v.as_str()) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(props) = obj
            .get("info")
            .and_then(|i| i.get("props"))
            .and_then(|p| p.as_object())
        else {
            continue;
        };
        let media_class = props
            .get("media.class")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if media_class != "Audio/Sink" {
            continue;
        }
        let node_name = props
            .get("node.name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if node_name.is_empty() {
            continue;
        }
        let is_virtual = props
            .get("node.virtual")
            .and_then(|v| {
                v.as_bool()
                    .or_else(|| v.as_str().map(|s| s.eq_ignore_ascii_case("true")))
            })
            .unwrap_or(false);
        let factory = props
            .get("factory.name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let lower = node_name.to_ascii_lowercase();
        let is_filter = is_virtual
            || factory.contains("filter")
            || lower.contains("filter_chain")
            || lower.contains("filter-chain")
            || lower.starts_with("effect_input.");
        if !is_filter {
            continue;
        }
        let node_description = props
            .get("node.description")
            .and_then(|v| v.as_str())
            .unwrap_or(node_name)
            .to_string();
        let target_hint = props
            .get("node.target")
            .or_else(|| props.get("target.object"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        out.push(FilterChainSink {
            node_name: node_name.to_string(),
            node_description,
            target_hint,
        });
    }
    out
}

/// Applies `pw-dump` filter-chain metadata onto `sinks` so `is_filter_chain` is accurate
/// even when `pactl` hides `node.virtual` or `factory.name`.
pub fn annotate_filter_sinks(sinks: &mut [AudioSink], filter_sinks: &[FilterChainSink]) {
    for sink in sinks.iter_mut() {
        if filter_sinks
            .iter()
            .any(|f| f.node_name == sink.name || f.node_name == sink.node_name)
        {
            sink.is_filter_chain = true;
        }
    }
}

/// Parses `pactl --format=json list sink-inputs` into `Vec<SinkInput>`.
pub fn parse_pactl_sink_inputs_json(text: &str) -> Result<Vec<SinkInput>, String> {
    let arr: Vec<serde_json::Value> = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(index) = item.get("index").and_then(|v| v.as_u64()).map(|n| n as u32) else {
            continue;
        };
        let sink_index = item.get("sink").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let muted = item.get("mute").and_then(|v| v.as_bool()).unwrap_or(false);
        let props = item.get("properties").and_then(|v| v.as_object());
        let prop =
            |k: &str| -> Option<&str> { props.and_then(|m| m.get(k)).and_then(|v| v.as_str()) };
        let app_name = prop("application.name")
            .or_else(|| prop("media.name"))
            .unwrap_or("")
            .to_string();
        let process_id = prop("application.process.id").and_then(|s| s.trim().parse::<u32>().ok());
        let peerparty_session =
            prop("peerparty.session").and_then(|s| s.trim().parse::<u32>().ok());
        let peerparty_slot = prop("peerparty.slot").and_then(|s| s.trim().parse::<usize>().ok());
        out.push(SinkInput {
            index,
            sink_index,
            muted,
            app_name,
            process_id,
            peerparty_session,
            peerparty_slot,
        });
    }
    Ok(out)
}

/// Plain-text fallback parser for `pactl list sink-inputs`.
pub fn parse_pactl_sink_inputs_text(text: &str) -> Vec<SinkInput> {
    let mut out = Vec::new();
    let mut cur: Option<SinkInput> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Sink Input #") {
            if let Some(s) = cur.take() {
                out.push(s);
            }
            if let Ok(index) = rest.trim().parse::<u32>() {
                cur = Some(SinkInput {
                    index,
                    ..SinkInput::default()
                });
            }
            continue;
        }
        let Some(s) = cur.as_mut() else { continue };
        if let Some(rest) = trimmed.strip_prefix("Sink:") {
            if let Ok(si) = rest.trim().parse::<u32>() {
                s.sink_index = si;
            }
        } else if let Some(rest) = trimmed.strip_prefix("Mute:") {
            s.muted = rest.trim().eq_ignore_ascii_case("yes");
        } else if let Some((k, v)) = trimmed.split_once(" = ") {
            let val = v.trim().trim_matches('"');
            match k.trim() {
                "application.name" => s.app_name = val.to_string(),
                "media.name" if s.app_name.is_empty() => s.app_name = val.to_string(),
                "application.process.id" => s.process_id = val.parse::<u32>().ok(),
                "peerparty.session" => s.peerparty_session = val.parse::<u32>().ok(),
                "peerparty.slot" => s.peerparty_slot = val.parse::<usize>().ok(),
                _ => {}
            }
        }
    }
    if let Some(s) = cur.take() {
        out.push(s);
    }
    out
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

#[cfg(unix)]
mod live {
    use std::path::Path;
    use std::process::{Command, Stdio};

    use super::*;

    fn run_cmd_stdout(bin: &str, args: &[&str]) -> Option<String> {
        let out = Command::new(bin)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn default_sink_name() -> Option<String> {
        let s = run_cmd_stdout("pactl", &["get-default-sink"])?;
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    fn enumerate_sinks(default_sink: Option<&str>) -> Vec<AudioSink> {
        let mut sinks = run_cmd_stdout("pactl", &["--format=json", "list", "sinks"])
            .and_then(|json| parse_pactl_sinks_json(&json).ok())
            .or_else(|| {
                run_cmd_stdout("pactl", &["list", "sinks"]).map(|txt| parse_pactl_sinks_text(&txt))
            })
            .unwrap_or_default();
        if let Some(dump) = run_cmd_stdout("pw-dump", &[]) {
            let filters = parse_pw_dump_filter_sinks(&dump);
            annotate_filter_sinks(&mut sinks, &filters);
        }
        if let Some(def) = default_sink {
            for s in &mut sinks {
                s.is_default = s.name == def;
            }
        }
        sinks
    }

    pub fn list_sink_inputs() -> Vec<SinkInput> {
        run_cmd_stdout("pactl", &["--format=json", "list", "sink-inputs"])
            .and_then(|json| parse_pactl_sink_inputs_json(&json).ok())
            .or_else(|| {
                run_cmd_stdout("pactl", &["list", "sink-inputs"])
                    .map(|txt| parse_pactl_sink_inputs_text(&txt))
            })
            .unwrap_or_default()
    }

    pub fn read_alsa_elds() -> Vec<AlsaEld> {
        let mut out = Vec::new();
        let Ok(cards) = std::fs::read_dir(Path::new("/proc/asound")) else {
            return out;
        };
        for entry in cards.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(card_str) = name.strip_prefix("card") else {
                continue;
            };
            let Ok(card_num) = card_str.parse::<u32>() else {
                continue;
            };
            let Ok(files) = std::fs::read_dir(entry.path()) else {
                continue;
            };
            for f in files.flatten() {
                let fname = f.file_name().to_string_lossy().into_owned();
                if !fname.starts_with("eld#") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(f.path()) else {
                    continue;
                };
                if let Some(mut eld) = parse_eld(card_num, &fname, &text) {
                    // Best-effort PCM device hint from eld#0.<idx> if matching pcm*p exists.
                    if let Some(dev_idx) = fname
                        .rsplit_once('.')
                        .and_then(|(_, n)| n.parse::<u32>().ok())
                        .and_then(|idx| find_hdmi_pcm_for_eld(entry.path().as_path(), idx))
                    {
                        eld.pcm_device = Some(dev_idx);
                    }
                    out.push(eld);
                }
            }
        }
        out.sort_by(|a, b| {
            a.card
                .cmp(&b.card)
                .then_with(|| a.eld_name.cmp(&b.eld_name))
        });
        out
    }

    fn find_hdmi_pcm_for_eld(card_dir: &Path, eld_idx: u32) -> Option<u32> {
        let mut hdmi_pcms: Vec<u32> = std::fs::read_dir(card_dir)
            .ok()?
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                let dev = n
                    .strip_prefix("pcm")?
                    .strip_suffix('p')?
                    .parse::<u32>()
                    .ok()?;
                let info = std::fs::read_to_string(e.path().join("info")).ok()?;
                let lower = info.to_ascii_lowercase();
                (lower.contains("hdmi") || lower.contains("displayport")).then_some(dev)
            })
            .collect();
        hdmi_pcms.sort_unstable();
        hdmi_pcms.get(eld_idx as usize).copied()
    }

    pub fn resolve_live_snapshot() -> LiveAudioSnapshot {
        let default_sink = default_sink_name();
        let sinks = enumerate_sinks(default_sink.as_deref());
        let elds = read_alsa_elds();
        let displays = peerparty_launcher_rt::linux_display::connected_drm_displays();
        let routes = resolve_all_display_sinks(&displays, &sinks, &elds);
        LiveAudioSnapshot {
            default_sink,
            sinks,
            elds,
            displays,
            routes,
        }
    }
}

#[cfg(unix)]
pub use live::{list_sink_inputs, resolve_live_snapshot};

#[cfg(test)]
mod tests {
    use super::*;

    fn drm_display(
        connector: &str,
        name: &str,
        is_internal: bool,
        edid_ids: Option<(u16, u16)>,
    ) -> DrmDisplayInfo {
        DrmDisplayInfo {
            connector: connector.into(),
            friendly_name: name.into(),
            edid_ids,
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            enabled: true,
            is_internal,
        }
    }

    #[test]
    fn parse_eld_extracts_hdmi_fields() {
        let sample = "\
monitor_present\t\t1
eld_valid\t\t1
monitor_name\t\tLG TV SSCR2
connection_type\t\tHDMI
eld_version\t\t[0x2] CEA-861D or below
edid_version\t\t[0x3] CEA-861-B, C or D
manufacture_id\t\t0x1e6d
product_id\t\t0x7705
";
        let eld = parse_eld(0, "eld#0.0", sample).expect("parsed eld");
        assert!(eld.monitor_present);
        assert!(eld.eld_valid);
        assert_eq!(eld.monitor_name, "LG TV SSCR2");
        assert_eq!(eld.connection_type, "HDMI");
        assert_eq!(eld.manufacture_id, Some(0x1e6d));
        assert_eq!(eld.product_id, Some(0x7705));
    }

    #[test]
    fn deck_prefers_filter_chain_and_maps_tv_via_eld() {
        let sinks_json = r#"[
            {
                "index": 41,
                "name": "alsa_output.pci-0000_04_00.5-platform-acp5x_mach.0.HiFi__hw_acp5x_1__sink",
                "description": "ACP/ACP3X/ACP6x Audio Coprocessor Speaker",
                "state": "IDLE",
                "active_port": "[Out] Speaker",
                "ports": [{"name": "[Out] Speaker", "availability": "available"}],
                "properties": {"alsa.card": "1", "alsa.device": "1", "alsa.card_name": "acp5x"}
            },
            {
                "index": 42,
                "name": "filter_chain_steam_deck_speakers",
                "description": "Steam Deck Speakers",
                "state": "RUNNING",
                "active_port": "",
                "ports": [],
                "properties": {"media.class": "Audio/Sink", "node.name": "filter_chain_steam_deck_speakers", "factory.name": "support.null-audio-sink"}
            },
            {
                "index": 43,
                "name": "alsa_output.pci-0000_04_00.1.hdmi-stereo",
                "description": "Rembrandt Radeon High Definition Audio Controller Digital Stereo (HDMI)",
                "state": "IDLE",
                "active_port": "hdmi-output-0",
                "ports": [{"name": "hdmi-output-0", "availability": "available"}],
                "properties": {"alsa.card": "0", "alsa.device": "3", "alsa.card_name": "HDA ATI HDMI"}
            }
        ]"#;
        let mut sinks = parse_pactl_sinks_json(sinks_json).unwrap();
        let pw_dump = r#"[
            {
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Audio/Sink",
                        "node.name": "filter_chain_steam_deck_speakers",
                        "node.description": "Steam Deck Speakers",
                        "node.virtual": true
                    }
                }
            }
        ]"#;
        annotate_filter_sinks(&mut sinks, &parse_pw_dump_filter_sinks(pw_dump));
        assert!(sinks[1].is_filter_chain);

        let displays = vec![
            drm_display("eDP-1", "ANX7530 U", true, None),
            drm_display("DP-1", "LG TV SSCR2", false, Some((0x1e6d, 0x7705))),
        ];
        let elds = vec![AlsaEld {
            card: 0,
            eld_name: "eld#0.0".into(),
            pcm_device: Some(3),
            monitor_present: true,
            eld_valid: true,
            monitor_name: "LG TV SSCR2".into(),
            manufacture_id: Some(0x1e6d),
            product_id: Some(0x7705),
            connection_type: "HDMI".into(),
        }];

        let routes = resolve_all_display_sinks(&displays, &sinks, &elds);
        assert_eq!(routes.len(), 2);
        assert_eq!(
            routes[0].sink_name.as_deref(),
            Some("filter_chain_steam_deck_speakers")
        );
        assert_eq!(
            routes[1].sink_name.as_deref(),
            Some("alsa_output.pci-0000_04_00.1.hdmi-stereo")
        );
    }

    #[test]
    fn internal_headphones_override_deck_speaker_filter_chain() {
        let sinks = vec![
            AudioSink {
                index: 10,
                name: "filter_chain_steam_deck_speakers".into(),
                description: "Steam Deck Speakers".into(),
                active_port_available: true,
                is_filter_chain: true,
                ..AudioSink::default()
            },
            AudioSink {
                index: 11,
                name: "alsa_output.pci-0000_04_00.5.HiFi__Headphones__sink".into(),
                description: "Steam Deck Headphones".into(),
                active_port: "[Out] Headphones".into(),
                active_port_available: true,
                alsa_card: Some(1),
                alsa_card_name: "sof-nau8821-max".into(),
                ..AudioSink::default()
            },
        ];
        let displays = vec![drm_display("eDP-1", "Internal Display", true, None)];
        let routes = resolve_all_display_sinks(&displays, &sinks, &[]);
        assert_eq!(
            routes[0].sink_name.as_deref(),
            Some("alsa_output.pci-0000_04_00.5.HiFi__Headphones__sink")
        );
    }

    #[test]
    fn speakerless_monitor_falls_back_to_none() {
        let sinks = vec![AudioSink {
            index: 10,
            name: "alsa_output.pci-0000_04_00.5.analog-stereo".into(),
            description: "Built-in Audio".into(),
            active_port_available: true,
            ..AudioSink::default()
        }];
        let displays = vec![
            drm_display("eDP-1", "Internal Display", true, None),
            drm_display("DP-1", "DELL U2415", false, None),
        ];
        let routes = resolve_all_display_sinks(&displays, &sinks, &[]);
        assert_eq!(
            routes[0].sink_name.as_deref(),
            Some("alsa_output.pci-0000_04_00.5.analog-stereo")
        );
        assert_eq!(routes[1].sink_name, None);
    }

    #[test]
    fn identical_monitor_names_disambiguated_by_edid_ids() {
        let sinks = vec![
            AudioSink {
                index: 20,
                name: "alsa_output.pci-0000_04_00.1.hdmi-0".into(),
                description: "HDMI 0".into(),
                active_port: "hdmi-output-0".into(),
                active_port_available: true,
                alsa_card: Some(0),
                alsa_device: Some(3),
                ..AudioSink::default()
            },
            AudioSink {
                index: 21,
                name: "alsa_output.pci-0000_04_00.1.hdmi-1".into(),
                description: "HDMI 1".into(),
                active_port: "hdmi-output-1".into(),
                active_port_available: true,
                alsa_card: Some(0),
                alsa_device: Some(7),
                ..AudioSink::default()
            },
        ];
        let displays = vec![
            drm_display("HDMI-A-1", "SAMSUNG", false, Some((0x4c2d, 0x0001))),
            drm_display("DP-1", "SAMSUNG", false, Some((0x4c2d, 0x0002))),
        ];
        let elds = vec![
            AlsaEld {
                card: 0,
                eld_name: "eld#0.0".into(),
                pcm_device: Some(3),
                monitor_present: true,
                eld_valid: true,
                monitor_name: "SAMSUNG".into(),
                manufacture_id: Some(0x4c2d),
                product_id: Some(0x0002),
                connection_type: "DisplayPort".into(),
            },
            AlsaEld {
                card: 0,
                eld_name: "eld#0.1".into(),
                pcm_device: Some(7),
                monitor_present: true,
                eld_valid: true,
                monitor_name: "SAMSUNG".into(),
                manufacture_id: Some(0x4c2d),
                product_id: Some(0x0001),
                connection_type: "HDMI".into(),
            },
        ];
        let routes = resolve_all_display_sinks(&displays, &sinks, &elds);
        assert_eq!(
            routes[0].sink_name.as_deref(),
            Some("alsa_output.pci-0000_04_00.1.hdmi-1")
        );
        assert_eq!(
            routes[1].sink_name.as_deref(),
            Some("alsa_output.pci-0000_04_00.1.hdmi-0")
        );
    }

    #[test]
    fn parse_pactl_sink_inputs_extracts_peerparty_tags_and_pid() {
        let json = r#"[
            {
                "index": 88,
                "sink": 43,
                "mute": false,
                "properties": {
                    "application.name": "wine64-preloader",
                    "application.process.id": "12345",
                    "peerparty.session": "9999",
                    "peerparty.slot": "1"
                }
            }
        ]"#;
        let parsed = parse_pactl_sink_inputs_json(json).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].index, 88);
        assert_eq!(parsed[0].sink_index, 43);
        assert_eq!(parsed[0].process_id, Some(12345));
        assert_eq!(parsed[0].peerparty_session, Some(9999));
        assert_eq!(parsed[0].peerparty_slot, Some(1));
    }

    #[test]
    fn short_sink_label_extracts_bracketed_hdmi_monitor_name() {
        let tv = AudioSink {
            name: "alsa_output.pci-0000_04_00.1.hdmi-stereo-extra2".into(),
            description:
                "Radeon High Definition Audio Controller Digital Stereo (HDMI 3) [LG TV SSCR2]"
                    .into(),
            active_port: "hdmi-output-2".into(),
            active_port_available: true,
            ..AudioSink::default()
        };
        assert_eq!(short_sink_label(&tv), "LG TV SSCR2");

        let deck = AudioSink {
            name: "alsa_output.pci-0000_04_00.5-platform-nau8821-max.HiFi__Speaker__sink".into(),
            description: "Audio Coprocessor Speaker".into(),
            active_port: "[Out] Speaker".into(),
            active_port_available: true,
            ..AudioSink::default()
        };
        assert_eq!(short_sink_label(&deck), "Deck Speakers");
    }
}
