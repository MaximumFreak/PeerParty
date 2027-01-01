//! Live Unix `/proc/asound`, `pactl`, and `pw-dump` probes for display-to-sink mapping.

use std::path::Path;
use std::process::{Command, Stdio};

use super::{
    AlsaEld, AudioSink, LiveAudioSnapshot, SinkInput, annotate_filter_sinks, parse_eld,
    parse_pactl_sink_inputs_json, parse_pactl_sink_inputs_text, parse_pactl_sinks_json,
    parse_pactl_sinks_text, parse_pw_dump_filter_sinks, resolve_all_display_sinks,
};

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

/// Lists active playback streams via `pactl`.
pub fn list_sink_inputs() -> Vec<SinkInput> {
    run_cmd_stdout("pactl", &["--format=json", "list", "sink-inputs"])
        .and_then(|json| parse_pactl_sink_inputs_json(&json).ok())
        .or_else(|| {
            run_cmd_stdout("pactl", &["list", "sink-inputs"])
                .map(|txt| parse_pactl_sink_inputs_text(&txt))
        })
        .unwrap_or_default()
}

/// Reads all `/proc/asound/card*/eld#*` entries sorted by card and filename.
pub fn read_alsa_elds() -> Vec<AlsaEld> {
    let mut out = Vec::new();
    let Ok(cards) = std::fs::read_dir(Path::new("/proc/asound")) else {
        return out;
    };
    for entry in cards.flatten() {
        let raw_name = entry.file_name();
        let name = raw_name.to_string_lossy();
        let Some(card_str) = name.strip_prefix("card") else {
            continue;
        };
        let Ok(card_num) = card_str.parse::<u32>() else {
            continue;
        };
        let card_path = entry.path();
        let Ok(files) = std::fs::read_dir(&card_path) else {
            continue;
        };
        let mut hdmi_pcms: Option<Option<Vec<u32>>> = None;
        for f in files.flatten() {
            let raw_fname = f.file_name();
            let fname = raw_fname.to_string_lossy();
            if !fname.starts_with("eld#") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(f.path()) else {
                continue;
            };
            if let Some(mut eld) = parse_eld(card_num, &fname, &text) {
                // Best-effort PCM device hint from eld#0.<idx> if matching pcm*p exists.
                if let Some(idx) = fname
                    .rsplit_once('.')
                    .and_then(|(_, n)| n.parse::<u32>().ok())
                {
                    let pcms = hdmi_pcms.get_or_insert_with(|| list_hdmi_pcms(&card_path));
                    if let Some(dev_idx) = pcms
                        .as_deref()
                        .and_then(|list| list.get(idx as usize).copied())
                    {
                        eld.pcm_device = Some(dev_idx);
                    }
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

fn contains_ascii_icase(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

fn list_hdmi_pcms(card_dir: &Path) -> Option<Vec<u32>> {
    let mut hdmi_pcms: Vec<u32> = std::fs::read_dir(card_dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let raw_name = e.file_name();
            let n = raw_name.to_string_lossy();
            let dev = n
                .strip_prefix("pcm")?
                .strip_suffix('p')?
                .parse::<u32>()
                .ok()?;
            let info = std::fs::read_to_string(e.path().join("info")).ok()?;
            let bytes = info.as_bytes();
            (contains_ascii_icase(bytes, b"hdmi") || contains_ascii_icase(bytes, b"displayport"))
                .then_some(dev)
        })
        .collect();
    hdmi_pcms.sort_unstable();
    Some(hdmi_pcms)
}

/// Captures a fresh snapshot of sinks, ALSA ELDs, DRM displays, and resolved routes.
pub fn resolve_live_snapshot() -> LiveAudioSnapshot {
    let default_sink = default_sink_name();
    let sinks = enumerate_sinks(default_sink.as_deref());
    let elds = read_alsa_elds();
    let displays = peerparty_rt::linux_display::connected_drm_displays();
    let routes = resolve_all_display_sinks(&displays, &sinks, &elds);
    LiveAudioSnapshot {
        default_sink,
        sinks,
        elds,
        displays,
        routes,
    }
}
