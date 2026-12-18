//! Host configuration and SDK detection for the Prism Ray Online Services (PROS / Hydra) stand-in.
//!
//! PROS / Hydra titles bootstrap against `global-eds.prismray.io` and route gRPC and Push
//! WebSocket traffic across `*.prismray.io` and `*.hydrapi.net`. Custom deployments can be
//! added via `PEERPARTY_PROS_HOSTS` or `%LOCALAPPDATA%\peerparty\pros\<game>\config.json`
//! (`{"hosts": [...]}`).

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

/// Built-in cloud suffixes covering PROS and Hydra 5 endpoints.
const BUILTIN_SUFFIXES: &[&str] = &[".prismray.io", ".hydrapi.net"];

/// Known PROS / Hydra SDK DLL prefixes beside the game executable or in `*_Data/Managed`.
const SDK_MARKER_PREFIXES: &[&str] = &["pros.sdk", "prossdk", "hydra5", "redstonesocket"];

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
        if out.len() >= MAX_HOSTS {
            break;
        }
        if let Some(raw) = item.as_str()
            && let Some(pat) = sanitize_pattern(raw)
            && !out.contains(&pat)
        {
            out.push(pat);
        }
    }
    out
}

/// Directory holding this game's PROS config and local AbstractData storage.
pub fn store_dir() -> Option<PathBuf> {
    HookConfig::global()
        .pros_dir()
        .or_else(|| local_store::game_dir("pros"))
}

fn load_custom_hosts() -> Vec<String> {
    let mut hosts = Vec::new();
    for raw in &HookConfig::global().sdk.pros_hosts {
        if hosts.len() >= MAX_HOSTS {
            break;
        }
        if let Some(pat) = sanitize_pattern(raw)
            && !hosts.contains(&pat)
        {
            hosts.push(pat);
        }
    }
    if let Some(dir) = store_dir() {
        let path = dir.join("config.json");
        if let Ok(meta) = std::fs::metadata(&path)
            && meta.len() <= MAX_CONFIG_BYTES as u64
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            for pat in parse_config_hosts(&text) {
                if hosts.len() >= MAX_HOSTS {
                    break;
                }
                if !hosts.contains(&pat) {
                    hosts.push(pat);
                }
            }
        }
    }
    hosts
}

/// Custom hosts from `PEERPARTY_PROS_HOSTS` and `config.json`, cached once per process.
pub fn custom_hosts() -> &'static [String] {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS.get_or_init(load_custom_hosts)
}

/// Whether `host` belongs to a PROS / Hydra service (built-in suffix or custom hosts).
pub fn is_host_with(host: &str, custom: &[String]) -> bool {
    let h = normalize_host(host);
    if h.is_empty() {
        return false;
    }
    if BUILTIN_SUFFIXES
        .iter()
        .any(|suf| h.len() > suf.len() && h.ends_with(suf))
    {
        return true;
    }
    custom.iter().any(|p| matches_pattern(&h, p))
}

/// Whether `host` is a PROS / Hydra host for this process.
pub fn is_host(host: &str) -> bool {
    is_host_with(host, custom_hosts())
}

fn dir_has_sdk_marker(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".dll") && SDK_MARKER_PREFIXES.iter().any(|p| name.starts_with(p)) {
            return true;
        }
    }
    false
}

/// Scans the game folder (and Unity `*_Data/Managed` if present) for PROS / Hydra SDK DLLs.
pub fn sdk_detected() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let Some(dir) = exe.parent() else {
            return false;
        };
        if dir_has_sdk_marker(dir) {
            return true;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.ends_with("_data") {
                let managed = entry.path().join("Managed");
                if dir_has_sdk_marker(&managed) {
                    return true;
                }
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_matches_builtin_and_custom_hosts() {
        let custom = parse_config_hosts(
            r#"{"hosts":["pros.example.test:443","*.private-pros.test","bad host","*.tld"]}"#,
        );
        assert_eq!(custom, ["pros.example.test", "*.private-pros.test"]);
        assert!(is_host_with("global-eds.prismray.io:443", &custom));
        assert!(is_host_with("local.prismray.io", &custom));
        assert!(is_host_with("eu-west.hydrapi.net:443", &custom));
        assert!(!is_host_with("prismray.io", &custom));
        assert!(!is_host_with("hydrapi.net", &custom));
        assert!(is_host_with("PROS.EXAMPLE.TEST:443", &custom));
        assert!(is_host_with("eu.private-pros.test.", &custom));
        assert!(!is_host_with("private-pros.test", &custom));
        assert!(!is_host_with("www.example.com", &custom));
    }

    #[test]
    fn rejects_oversized_or_malformed_config() {
        let huge = format!(r#"{{"hosts":["{}"]}}"#, "a".repeat(MAX_CONFIG_BYTES + 16));
        assert!(parse_config_hosts(&huge).is_empty());
        assert!(parse_config_hosts("not json").is_empty());
        assert_eq!(sanitize_pattern(""), None);
        assert_eq!(sanitize_pattern("*.bad.*.host"), None);
        assert_eq!(sanitize_pattern("bad/path.test"), None);
    }
}
