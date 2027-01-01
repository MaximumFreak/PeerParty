//! Bounded startup config-file scanning for self-hosted BaaS host auto-discovery.

use std::path::{Path, PathBuf};

use super::learn_match::{sanitize_learned_host, split_http_url};
use super::{MAX_SCAN_FILE_BYTES, MAX_SCAN_FILES, Service};

fn is_text_config_ext(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    const EXTS: &[&str] = &[
        "json",
        "ini",
        "cfg",
        "xml",
        "yaml",
        "yml",
        "toml",
        "env",
        "properties",
        "txt",
    ];
    EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

fn collect_config_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if out.len() >= MAX_SCAN_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_SCAN_FILES {
            break;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            if is_text_config_ext(&path)
                && entry
                    .metadata()
                    .is_ok_and(|m| m.len() > 0 && m.len() <= MAX_SCAN_FILE_BYTES)
            {
                out.push(path);
            }
        } else if ft.is_dir() && depth > 0 {
            let os_name = entry.file_name();
            let name = os_name.to_string_lossy();
            let bytes = name.as_bytes();
            // Only descend into standard config/asset folders (skip huge runtime/save/cache trees).
            if name.eq_ignore_ascii_case("config")
                || name.eq_ignore_ascii_case("streamingassets")
                || bytes
                    .last_chunk::<5>()
                    .is_some_and(|c| c.eq_ignore_ascii_case(b"_data"))
                || bytes
                    .first_chunk::<5>()
                    .is_some_and(|c| c.eq_ignore_ascii_case(b"data_"))
            {
                collect_config_files(&path, depth - 1, out);
            } else if depth >= 2 {
                // Unreal games often keep `<GameName>/Config/*.ini` one level below the root.
                let nested_config = path.join("Config");
                if nested_config.is_dir() {
                    collect_config_files(&nested_config, 1, out);
                }
            }
        }
    }
}

/// Extracts candidate self-hosted BaaS `(Service, host)` pairs from a single text config file.
pub fn extract_hosts_from_config_text(
    file_name_lower: &str,
    text: &str,
    active: &[Service],
) -> Vec<(Service, String)> {
    let mut out = Vec::new();
    let mut section_service: Option<Service> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(';')
            || line.starts_with("//")
        {
            continue;
        }
        // Track INI section headers like `[/Script/AccelByteUe4Sdk.AccelByteSettings]` or `[Nakama]`.
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line.to_ascii_lowercase();
            section_service = active.iter().copied().find(|s| sec.contains(s.name()));
            continue;
        }

        let mut consider = |raw_key: &str, raw_val: &str| {
            let key = raw_key
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_ascii_lowercase();
            if key.is_empty() || key.len() > 64 {
                return;
            }
            let val = raw_val
                .trim()
                .trim_end_matches(',')
                .trim()
                .trim_matches(|c| c == '"' || c == '\'');
            if val.is_empty() || val.len() > 512 {
                return;
            }
            let Some(svc) = match_config_key(file_name_lower, section_service, &key, active) else {
                return;
            };
            let candidate = if let Some((h, _)) = split_http_url(val) {
                h
            } else {
                val
            };
            if let Some(clean) = sanitize_learned_host(candidate)
                && !out.iter().any(|(s, h)| *s == svc && h == &clean)
            {
                out.push((svc, clean));
            }
        };

        // Handle JSON lines (including single-line/minified and nested JSON objects) first.
        let mut matched_json = false;
        if line.contains('"') && line.contains(':') {
            for (k, v) in extract_json_string_pairs(line) {
                matched_json = true;
                consider(k, v);
            }
        }
        if !matched_json && let Some((raw_key, raw_val)) = split_kv(line) {
            consider(raw_key, raw_val);
        }
    }
    out
}

/// Extracts `"key": "value"` string pairs from a JSON line (including minified or nested objects).
fn extract_json_string_pairs(line: &str) -> Vec<(&str, &str)> {
    let mut pairs = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(k_open) = bytes
            .get(i..)
            .and_then(|s| s.iter().position(|&b| b == b'"'))
        else {
            break;
        };
        let k_start = i + k_open + 1;
        let Some(k_end) = find_json_string_end(bytes, k_start) else {
            break;
        };
        let key = &line[k_start..k_end];
        let mut j = k_end + 1;
        while bytes.get(j).is_some_and(u8::is_ascii_whitespace) {
            j += 1;
        }
        if bytes.get(j) == Some(&b':') {
            j += 1;
            while bytes.get(j).is_some_and(u8::is_ascii_whitespace) {
                j += 1;
            }
            if bytes.get(j) == Some(&b'"') {
                let v_start = j + 1;
                if let Some(v_end) = find_json_string_end(bytes, v_start) {
                    pairs.push((key, &line[v_start..v_end]));
                    i = v_end + 1;
                    continue;
                }
                break;
            }
        }
        i = j;
    }
    pairs
}

fn find_json_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    while let Some(&b) = bytes.get(i) {
        if b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'"' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn split_kv(line: &str) -> Option<(&str, &str)> {
    // Prefer `=` for INI/env/properties unless a JSON `"key": "value"` comes first.
    let eq = line.find('=');
    let colon = line.find(':');
    match (eq, colon) {
        (Some(e), Some(c)) => {
            if c < e && line[..c].contains('"') {
                Some((&line[..c], &line[c + 1..]))
            } else {
                Some((&line[..e], &line[e + 1..]))
            }
        }
        (Some(e), None) => Some((&line[..e], &line[e + 1..])),
        (None, Some(c)) => Some((&line[..c], &line[c + 1..])),
        (None, None) => None,
    }
}

fn is_generic_host_key(key: &str) -> bool {
    matches!(
        key,
        "host"
            | "hostname"
            | "serverhost"
            | "server_host"
            | "serverurl"
            | "server_url"
            | "baseurl"
            | "base_url"
            | "apiurl"
            | "api_url"
            | "endpoint"
            | "url"
            | "routingurl"
            | "backendaddress"
            | "backend_address"
            | "socialbackend"
            | "gamebackend"
    )
}

fn match_config_key(
    file_name_lower: &str,
    section_service: Option<Service>,
    key: &str,
    active: &[Service],
) -> Option<Service> {
    // 1. Explicit service-specific key names (work in any config file).
    for &svc in active {
        let hit = match svc {
            Service::Nakama => {
                matches!(
                    key,
                    "nakamahost"
                        | "nakama_host"
                        | "nakamaurl"
                        | "nakama_url"
                        | "nakamaserver"
                        | "nakama_server"
                        | "nakamaendpoint"
                )
            }
            Service::AccelByte => {
                matches!(
                    key,
                    "iamserverurl"
                        | "lobbyserverurl"
                        | "sessionserverurl"
                        | "matchmakingserverurl"
                        | "accelbyteurl"
                        | "accelbyte_url"
                        | "accelbytebaseurl"
                )
            }
            Service::Colyseus => {
                matches!(
                    key,
                    "colyseusurl"
                        | "colyseus_url"
                        | "colyseushost"
                        | "colyseus_host"
                        | "colyseusendpoint"
                        | "colyseus_endpoint"
                        | "colyseusserver"
                )
            }
            Service::BrainCloud => {
                matches!(key, "braincloudurl" | "braincloud_url" | "braincloudhost")
            }
            Service::Beamable => {
                matches!(
                    key,
                    "beamableurl" | "beamable_url" | "beamablehost" | "beamable_host"
                )
            }
            Service::LootLocker => {
                matches!(
                    key,
                    "lootlockerurl" | "lootlocker_url" | "lootlockerhost" | "lootlocker_host"
                )
            }
            Service::Pragma => {
                matches!(
                    key,
                    "pragmaurl"
                        | "pragma_url"
                        | "pragmahost"
                        | "socialbackend"
                        | "gamebackend"
                        | "backendaddress"
                )
            }
        };
        if hit {
            return Some(svc);
        }
    }

    // 2. Generic host/URL key inside a service-named INI section or service-named config file.
    if is_generic_host_key(key) {
        if let Some(svc) = section_service {
            return Some(svc);
        }
        if let Some(svc) = active
            .iter()
            .copied()
            .find(|s| file_name_lower.contains(s.name()))
        {
            return Some(svc);
        }
    }

    None
}

/// Scans bounded text config files in `game_dir` for self-hosted BaaS hostnames.
pub fn scan_game_dir_configs(game_dir: &Path, active: &[Service]) -> Vec<(Service, String)> {
    let mut files = Vec::new();
    collect_config_files(game_dir, 2, &mut files);
    let mut out = Vec::new();
    for path in files {
        let Ok(text) = crate::util::local_store::read_to_string_bounded(&path, MAX_SCAN_FILE_BYTES)
        else {
            continue;
        };
        let fname = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        for (svc, host) in extract_hosts_from_config_text(&fname, &text, active) {
            if !out.iter().any(|(s, h)| *s == svc && h == &host) {
                out.push((svc, host));
            }
        }
    }
    out
}
