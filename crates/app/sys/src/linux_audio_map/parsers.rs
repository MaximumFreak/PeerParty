//! Pure parsers for ALSA ELD, `pactl`, and `pw-dump` outputs.

use super::{AlsaEld, AudioSink, FilterChainSink, SinkInput};

/// Error returned when parsing `pactl --format=json` output fails.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct PactlParseError(#[from] pub serde_json::Error);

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
pub fn parse_pactl_sinks_json(text: &str) -> Result<Vec<AudioSink>, PactlParseError> {
    let arr: Vec<serde_json::Value> = serde_json::from_str(text)?;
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
        let prop_str = |k: &str| {
            props
                .and_then(|m| m.get(k))
                .and_then(|v| v.as_str())
                .unwrap_or("")
        };
        let prop = |k: &str| -> String { prop_str(k).to_string() };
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
        let node_lower = node_name.to_ascii_lowercase();
        let is_filter_chain = factory_name.contains("filter")
            || prop_str("filter.smart").eq_ignore_ascii_case("true")
            || prop_str("node.virtual").eq_ignore_ascii_case("true")
            || node_lower.contains("filter_chain")
            || node_lower.contains("filter-chain")
            || node_lower.starts_with("effect_input.");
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
            if !s.active_port.is_empty() {
                if let Some((_, avail)) = port_avail.iter().find(|(p, _)| p == &s.active_port) {
                    s.active_port_available = *avail;
                }
            } else if !port_avail.is_empty() {
                s.active_port_available = port_avail.iter().any(|(_, avail)| *avail);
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
                let avail = !super::contains_ascii_ci(rest, b"not available");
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
                "node.virtual" | "filter.smart" if val.eq_ignore_ascii_case("true") => {
                    s.is_filter_chain = true;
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
pub fn parse_pactl_sink_inputs_json(text: &str) -> Result<Vec<SinkInput>, PactlParseError> {
    let arr: Vec<serde_json::Value> = serde_json::from_str(text)?;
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
