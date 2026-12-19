//! Host configuration and SDK detection for the Beamable local LAN stand-in.
//!
//! Beamable Cloud traffic targets `api.beamable.com` (plus `*.beamable.com`
//! staging/dev/websocket endpoints). Custom self-hosted or private deployments can
//! be added via `PEERPARTY_BEAMABLE_HOSTS` or
//! `%LOCALAPPDATA%\peerparty\beamable\<game>\config.json` (`{"hosts": [...]}`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::config::HookConfig;
use crate::util::json::Json;
use crate::util::local_store;

/// Maximum size of `config.json` read from disk.
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;
/// Maximum number of custom host patterns accepted from config + env.
pub const MAX_HOSTS: usize = 64;
/// Maximum length of a single host pattern (RFC 1035 hostname cap + wildcard prefix).
const MAX_HOST_LEN: usize = 255;

/// Built-in cloud apex and suffix covering Beamable Cloud endpoints.
const BUILTIN_APEX: &str = "beamable.com";
const BUILTIN_SUFFIX: &str = ".beamable.com";

/// Known Beamable Unity/Unreal/.NET SDK assembly/module prefixes beside the game
/// executable or in `*_Data/Managed` / Unreal plugin binaries.
const SDK_MARKER_PREFIXES: &[&str] = &[
    "beamable.runtime",
    "beamable.common",
    "beamable.platform",
    "beamablecore",
    "unrealengine-beamable",
    "beamable.dll",
];

/// Normalizes a Host header or hostname: trims whitespace, strips `:port`, strips
/// trailing dots, and lowercases ASCII.
pub fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_port = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or(trimmed)
    } else {
        trimmed.split(':').next().unwrap_or(trimmed)
    };
    without_port.trim_end_matches('.').to_ascii_lowercase()
}

/// Validates and normalizes a configured host pattern (exact hostname or `*.suffix`).
pub fn sanitize_pattern(raw: &str) -> Option<String> {
    let mut s = normalize_host(raw);
    if s.is_empty() || s.len() > MAX_HOST_LEN {
        return None;
    }
    if let Some(rest) = s.strip_prefix("*.") {
        if rest.is_empty() || rest.contains('*') || !rest.contains('.') {
            return None;
        }
        if !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return None;
        }
        s = format!("*.{rest}");
    } else {
        if s.contains('*') {
            return None;
        }
        if !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return None;
        }
    }
    Some(s)
}

/// Whether `host` matches a sanitized pattern (exact or `*.suffix`).
pub fn matches_pattern(host: &str, pattern: &str) -> bool {
    if let Some(suffix) = pattern.strip_prefix("*.") {
        host.len() > suffix.len()
            && host.ends_with(suffix)
            && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
    } else {
        host == pattern
    }
}

/// Parses bounded custom host patterns from a `config.json` text.
pub fn parse_config_hosts(text: &str) -> Vec<String> {
    if text.len() > MAX_CONFIG_BYTES {
        return Vec::new();
    }
    let Some(root) = Json::parse(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in root.get("hosts").as_arr() {
        if let Some(raw) = item.as_str()
            && let Some(pat) = sanitize_pattern(raw)
            && !out.contains(&pat)
        {
            out.push(pat);
            if out.len() >= MAX_HOSTS {
                break;
            }
        }
    }
    out
}

/// Root directory for per-game Beamable storage (`config.json`, stats, cloud saves).
pub fn storage_dir() -> PathBuf {
    HookConfig::global()
        .beamable_dir()
        .or_else(|| local_store::game_dir("beamable"))
        .unwrap_or_else(|| std::env::temp_dir().join("peerparty-beamable"))
}

/// Cached list of custom host patterns from `PEERPARTY_BEAMABLE_HOSTS` and `config.json`.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let mut out = Vec::new();
        for raw in &HookConfig::global().sdk.beamable_hosts {
            if let Some(pat) = sanitize_pattern(raw)
                && !out.contains(&pat)
                && out.len() < MAX_HOSTS
            {
                out.push(pat);
            }
        }
        let cfg_path = storage_dir().join("config.json");
        if let Ok(meta) = std::fs::metadata(&cfg_path)
            && meta.len() <= MAX_CONFIG_BYTES as u64
            && let Ok(text) = std::fs::read_to_string(&cfg_path)
        {
            for pat in parse_config_hosts(&text) {
                if !out.contains(&pat) && out.len() < MAX_HOSTS {
                    out.push(pat);
                }
            }
        }
        out
    })
}

/// Whether `host` belongs to Beamable Cloud (`beamable.com` / `*.beamable.com`) or a
/// configured custom Beamable deployment.
pub fn is_host(host: &str) -> bool {
    let norm = normalize_host(host);
    if norm.is_empty() {
        return false;
    }
    if norm == BUILTIN_APEX || norm.ends_with(BUILTIN_SUFFIX) {
        return true;
    }
    custom_hosts().iter().any(|pat| matches_pattern(&norm, pat))
        || crate::https::learn::is_learned("beamable", &norm)
}

fn dir_has_sdk_marker(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten().take(256) {
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_ascii_lowercase();
        if SDK_MARKER_PREFIXES.iter().any(|p| lower.starts_with(p)) {
            return true;
        }
    }
    false
}

/// Checks whether Beamable SDK assemblies exist beside the running game executable.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let Some(root) = exe.parent() else {
            return false;
        };
        if dir_has_sdk_marker(root) {
            return true;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            return false;
        };
        for entry in entries.flatten().take(64) {
            let name = entry.file_name();
            let lower = name.to_string_lossy().to_ascii_lowercase();
            if lower.ends_with("_data") && dir_has_sdk_marker(&entry.path().join("Managed")) {
                return true;
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_builtin_and_custom_hosts() {
        assert!(is_host("api.beamable.com"));
        assert!(is_host("API.BEAMABLE.COM:443"));
        assert!(is_host("staging-api.beamable.com"));
        assert!(is_host("beamable.com."));
        assert!(!is_host("notbeamable.com"));
        assert!(!is_host("example.org"));
    }

    #[test]
    fn sanitizes_and_matches_custom_patterns() {
        assert_eq!(
            sanitize_pattern(" *.Beam.Local:443 "),
            Some("*.beam.local".to_string())
        );
        assert_eq!(sanitize_pattern("*"), None);
        assert_eq!(sanitize_pattern("*.localhost"), None);
        assert!(matches_pattern("api.beam.local", "*.beam.local"));
        assert!(!matches_pattern("beam.local", "*.beam.local"));
    }

    #[test]
    fn parses_config_hosts_safely() {
        let hosts = parse_config_hosts(r#"{"hosts":["api.custom.test","*.beam.lan","bad host"]}"#);
        assert_eq!(hosts, vec!["api.custom.test", "*.beam.lan"]);
    }
}
